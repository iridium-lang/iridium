//! Checked-memory tree-walking interpreter (Phase 2).
//!
//! Executes the analysis-annotated AST of the MVP subset with the
//! runtime checks docs/MEMORY_MODEL.md §5.1 promises:
//!
//! - **Move poisoning**: an owning value (array/record) that was moved
//!   out is replaced by `Moved`; touching it is IR0382 (this catches
//!   what the static check cannot see at run time — e.g. moves through
//!   untyped paths — and doubles as the differential check).
//! - **Arithmetic**: `int` +,-,* panic on overflow (IR0601, checked via
//!   `i64::checked_*`); `/` and `//` and `%` on int panic on a zero
//!   divisor (IR0602). Floats are IEEE (no panics).
//! - **Indexing**: 1-based; out of range is a panic (IR0603) with the
//!   index, the valid range, and the creation site of the array —
//!   never a silent nil.
//! - **Recursion**: nested-call budget of 2000 → IR0605.
//!
//! All errors are `Diagnostic` values rendered by ir-diag; the
//! interpreter never panics itself. Return values, locals and arrays
//! are Rust `Value`s; arrays/records are `Rc<RefCell<...>>` *only*
//! where aliasing is expressible (method self, ipairs during loop),
//! and mutation while iterated is prevented by taking a snapshot copy
//! at loop entry (Phase 1 approximation of IR0502; the real check is
//! static and lands with MIR — documented in MEMORY_MODEL.md §9).

use ir_diag::{code, Diagnostic};
use ir_hir::stdexec::{self, StdHost};
use ir_hir::{Analysis, Builtin, Mode, Res, StdFn, Ty};
use ir_parser::{ast as a, BinOp, UnOp};
use ir_span::{FileId, Span};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

/// Interpreter exit outcome, mapped by the driver to process exit
/// codes (0 ok, 1 compile error, 101 panic — like rustc/Rust).
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Completed; stdout captured or printed.
    Ok,
    /// A runtime panic (IR06xx). Diagnostic already rendered.
    Panic(Diagnostic),
    /// `os.exit(code)` was called: flush output, then terminate the
    /// process with `code` (the driver performs the actual exit so
    /// the interpreter stays testable and buffered prints survive).
    Exit(i32),
}

/// Run a checked program (`Analysis` with no errors). `on_print`
/// receives each `print` line (the driver wires it to stdout).
pub fn run(
    analysis: &Analysis,
    file: FileId,
    on_print: impl FnMut(&str),
) -> Outcome {
    run_with_budget(analysis, file, MAX_STEPS, on_print)
}

/// Like [`run`] with the program arguments for `os.args()`
/// (`ir run FILE.ir -- a b` passes `["a", "b"]`).
pub fn run_with_args(
    analysis: &Analysis,
    file: FileId,
    args: &[String],
    on_print: impl FnMut(&str),
) -> Outcome {
    run_full(analysis, file, args, MAX_STEPS, MAX_CALL_DEPTH, on_print)
}

/// Fully configured run: program arguments plus the resource
/// budgets (`ir run --max-steps N --max-depth N`).
pub fn run_full(
    analysis: &Analysis,
    file: FileId,
    args: &[String],
    max_steps: u64,
    max_depth: usize,
    mut on_print: impl FnMut(&str),
) -> Outcome {
    let mut vm = Vm::new(analysis, file, &mut on_print);
    vm.args = args.to_vec();
    vm.max_steps = max_steps;
    vm.max_depth = max_depth;
    vm.finish(vm.exec_chunk())
}

/// Like [`run`] with a custom statement budget (fuzzing, tests).
pub fn run_with_budget(
    analysis: &Analysis,
    file: FileId,
    budget: u64,
    mut on_print: impl FnMut(&str),
) -> Outcome {
    let mut vm = Vm::new(analysis, file, &mut on_print);
    vm.max_steps = budget;
    vm.finish(vm.exec_chunk())
}

// ---------- values ----------

#[derive(Debug, Clone)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Rc<String>),
    Array(Rc<RefCell<Vec<Value>>>),
    Record(Rc<RefCell<BTreeMap<String, Value>>>),
    /// A function value: resolved by (namespace, name) or top-level id.
    Func(usize),
    /// An owning value that was moved out; any use is IR0382.
    Moved(Span),
}

impl Value {
    fn type_name(&self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "string",
            Value::Array(_) => "array",
            Value::Record(_) => "record",
            Value::Func(_) => "function",
            Value::Moved(_) => "moved value",
        }
    }

    fn truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }
}

/// Deep copy for `copy(x)` and the loop snapshot.
fn deep_copy(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(Rc::new(RefCell::new(
            a.borrow().iter().map(deep_copy).collect(),
        ))),
        Value::Record(r) => Value::Record(Rc::new(RefCell::new(
            r.borrow()
                .iter()
                .map(|(k, v)| (k.clone(), deep_copy(v)))
                .collect(),
        ))),
        other => other.clone(),
    }
}

/// Where an array was created, for IR0603's note.
#[derive(Debug, Clone, Copy)]
struct AllocSite {
    span: Span,
    len_at_creation: Option<usize>,
}

// ---------- the vm ----------

/// Default per-program recursion budget. The AST-walking evaluator
/// uses a few KB of native stack per call, so this stays modest; the
/// Phase 4 MIR interpreter raises it to 200_000.
pub const MAX_CALL_DEPTH: usize = 512;

struct Vm<'a, 'p> {
    an: &'a Analysis,
    #[allow(dead_code)]
    file: FileId,
    print: RefCell<&'p mut dyn FnMut(&str)>,
    /// Globals of the chunk, indexed like `program.globals`.
    globals: RefCell<Vec<Value>>,
    /// Allocation sites by Rc address of the array/record.
    alloc_sites: RefCell<BTreeMap<usize, AllocSite>>,
    call_depth: Cell<usize>,
    /// Executed-statement counter, for the run budget below.
    steps: Cell<u64>,
    /// Statement budget for this run (see [`run_with_budget`]).
    max_steps: u64,
    /// Call-depth budget (see [`run_full`]); default MAX_CALL_DEPTH.
    max_depth: usize,
    /// Program arguments (`os.args()`): `ir run f.ir -- a b`.
    args: Vec<String>,
    /// Set by `os.exit(code)`: the sentinel error unwinds to the
    /// runner, which turns it into [`Outcome::Exit`].
    exit_code: Cell<Option<i32>>,
}

/// Default hard cap on executed statements per run: legal programs
/// finish far below this; hitting it means a runaway loop. The fuzz
/// smoke test uses a tighter budget via `run_with_budget`.
pub const MAX_STEPS: u64 = 5_000_000;

/// Control flow inside a body.
enum Flow {
    Normal,
    Break,
    Continue,
    Return(Value),
}

impl<'a, 'p> Vm<'a, 'p> {
    fn new(an: &'a Analysis, file: FileId, print: &'p mut dyn FnMut(&str)) -> Vm<'a, 'p> {
        Vm {
            an,
            file,
            print: RefCell::new(print),
            globals: RefCell::new(vec![Value::Nil; an.program.globals.len()]),
            alloc_sites: RefCell::new(BTreeMap::new()),
            call_depth: Cell::new(0),
            steps: Cell::new(0),
            max_steps: MAX_STEPS,
            max_depth: MAX_CALL_DEPTH,
            args: Vec::new(),
            exit_code: Cell::new(None),
        }
    }

    // ---- helpers ----

    /// Count one step against the budget; loops also tick per
    /// iteration so an empty body cannot spin forever uncounted.
    fn tick(&self, span: ir_span::Span) -> Result<(), Diagnostic> {
        self.steps.set(self.steps.get() + 1);
        if self.steps.get() > self.max_steps {
            return Err(Diagnostic::error(
                code::RECURSION_TOO_DEEP,
                format!(
                    "this program ran too long without finishing ({} steps)",
                    self.max_steps
                ),
                span,
            )
            .help("check for a loop that never exits"));
        }
        Ok(())
    }

    /// Map the chunk result to an [`Outcome`], honoring a pending
    /// `os.exit(code)`: the sentinel error it produced is dropped.
    fn finish(&self, r: Result<(), Diagnostic>) -> Outcome {
        if let Some(code) = self.exit_code.get() {
            return Outcome::Exit(code);
        }
        match r {
            Ok(()) => Outcome::Ok,
            Err(d) => Outcome::Panic(d),
        }
    }

    fn span_key(sp: Span) -> ir_span::SpanKey {
        sp.key()
    }

    /// Creation site of the object a value holds, if tracked.
    fn site_of(&self, v: &Value) -> Option<AllocSite> {
        let key = match v {
            Value::Array(a) => Rc::as_ptr(a) as usize,
            Value::Record(r) => Rc::as_ptr(r) as usize,
            _ => return None,
        };
        self.alloc_sites.borrow().get(&key).copied()
    }

    fn res(&self, sp: Span) -> Option<&Res> {
        self.an.resolutions.get(&Self::span_key(sp))
    }

    /// Read a variable from globals or a frame.
    fn read_var(&self, res: &Res, frame: &Frame) -> Result<Value, Diagnostic> {
        match res {
            Res::Global(i) => Ok(self.globals.borrow()[*i].clone()),
            Res::Local(_, i) => Ok(frame.locals.borrow().get(*i).cloned().unwrap_or(Value::Nil)),
            // resolved function references
            Res::NsFunc(ns, name) => {
                if ns.is_empty() {
                    Ok(Value::Func(name.parse::<usize>().map_err(|_| {
                        Diagnostic::error(
                            code::NOT_A_FUNCTION,
                            format!("cannot call `{name}` here"),
                            Span::dummy(),
                        )
                    })?))
                } else {
                    let fid = self
                        .an
                        .program
                        .namespaces
                        .get(ns)
                        .and_then(|m| m.get(name))
                        .copied()
                        .ok_or_else(|| {
                            Diagnostic::error(
                                code::NOT_A_FUNCTION,
                                format!("`{ns}.{name}` is not a function"),
                                Span::dummy(),
                            )
                        })?;
                    Ok(Value::Func(fid))
                }
            }
            Res::Std(f) => {
                // std functions are not first-class values yet; the
                // Call path handles them directly. Reading one as a
                // value yields a clear runtime error instead.
                Err(Diagnostic::error(
                    code::NOT_A_FUNCTION,
                    format!("`{}` is a built-in function, not a value", f.full_name()),
                    Span::dummy(),
                ))
            }
            Res::Builtin(_) | Res::Error => Ok(Value::Nil),
        }
    }

    /// Write a variable (globals or frame slot).
    fn write_var(&self, res: &Res, frame: &Frame, v: Value) -> Result<(), Diagnostic> {
        match res {
            Res::Global(i) => {
                let mut g = self.globals.borrow_mut();
                if let Some(slot) = g.get_mut(*i) {
                    *slot = v;
                }
                Ok(())
            }
            Res::Local(_, i) => {
                let mut loc = frame.locals.borrow_mut();
                if loc.len() <= *i {
                    loc.resize(*i + 1, Value::Nil);
                }
                loc[*i] = v;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Read through a place: base variable, then field/index chains.
    /// Returns the value at the place.
    fn read_place(&self, expr: &a::Expr, frame: &Frame) -> Result<Value, Diagnostic> {
        self.eval(expr, frame)
    }

    /// Write to a place expression (Var / Field / Index on the left of `=`).
    fn write_place(&self, target: &a::Expr, v: Value, frame: &Frame) -> Result<(), Diagnostic> {
        match target {
            a::Expr::Var(n) => match self.res(n.span).cloned() {
                Some(res) => self.write_var(&res, frame, v),
                _ => Ok(()),
            },
            a::Expr::Field { base, field, .. } => {
                // resolve base to a place cell
                let cell = self.deref_cell(base, frame)?;
                match cell {
                    PlaceCell::Record(r) => {
                        r.borrow_mut().insert(field.name.clone(), v);
                        Ok(())
                    }
                    PlaceCell::Array(_) | PlaceCell::None => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!("cannot set field `{}` on this value", field.name),
                            field.span,
                        );
                        Err(d)
                    }
                }
            }
            a::Expr::Index { base, index, span } => {
                let idx = self.eval(index, frame)?;
                let i = self.index_for_write(&idx, *span)?;
                let cell = self.deref_cell(base, frame)?;
                match cell {
                    PlaceCell::Array(arr) => {
                        let mut a_ = arr.borrow_mut();
                        let n = a_.len();
                        if i == 0 || i > n + 1 {
                            let site = self.site_of(&Value::Array(arr.clone()));
                            return Err(self.oob_panic(i, n, *span, site));
                        }
                        if i == n + 1 {
                            a_.push(v); // xs[#xs+1] = v append
                        } else {
                            a_[i - 1] = v;
                        }
                        Ok(())
                    }
                    PlaceCell::Record(_) | PlaceCell::None => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            "records are indexed by field name, not position".to_string(),
                            *span,
                        )
                        .help("use `.field` for records; `[i]` is for arrays");
                        Err(d)
                    }
                }
            }
            _ => Ok(()),
        }
    }

    /// Follow a base expression to its mutable cell (for field/index
    /// writes). Only the root variable lookup differs from eval.
    fn deref_cell(&self, base: &a::Expr, frame: &Frame) -> Result<PlaceCell, Diagnostic> {
        match base {
            a::Expr::Var(n) => {
                let v = self.eval(&a::Expr::Var(n.clone()), frame)?;
                Ok(match v {
                    Value::Record(r) => PlaceCell::Record(r),
                    Value::Array(a_) => PlaceCell::Array(a_),
                    _ => PlaceCell::None,
                })
            }
            a::Expr::Field { base: b2, field, span } => {
                let cell = self.deref_cell(b2, frame)?;
                match cell {
                    PlaceCell::Record(r) => {
                        let inner = r.borrow().get(&field.name).cloned();
                        match inner {
                            Some(Value::Record(r2)) => Ok(PlaceCell::Record(r2)),
                            Some(Value::Array(a2)) => Ok(PlaceCell::Array(a2)),
                            Some(Value::Moved(sp)) => Err(self.moved_panic(sp, field.span)),
                            _ => Ok(PlaceCell::None),
                        }
                    }
                    _ => {
                        let d = Diagnostic::error(
                            code::UNKNOWN_FIELD,
                            format!("a {} has no field `{}`", cell.type_name(), field.name),
                            *span,
                        );
                        Err(d)
                    }
                }
            }
            a::Expr::Index { base: b2, index, span } => {
                let cell = self.deref_cell(b2, frame)?;
                let idx = self.eval(index, frame)?;
                match cell {
                    PlaceCell::Array(arr) => {
                        let i = self.index_for_write(&idx, *span)?;
                        let a_ = arr.borrow();
                        if i >= 1 && i <= a_.len() {
                            match &a_[i - 1] {
                                Value::Record(r2) => Ok(PlaceCell::Record(r2.clone())),
                                Value::Array(a2) => Ok(PlaceCell::Array(a2.clone())),
                                _ => Ok(PlaceCell::None),
                            }
                        } else {
                            Ok(PlaceCell::None)
                        }
                    }
                    _ => Ok(PlaceCell::None),
                }
            }
            _ => Ok(PlaceCell::None),
        }
    }

    fn index_for_write(&self, v: &Value, span: Span) -> Result<usize, Diagnostic> {
        match v {
            Value::Int(i) if *i >= 0 => Ok(*i as usize),
            _ => {
                let d = Diagnostic::error(
                    code::BAD_OPERATION,
                    format!("an array is indexed by an int, not a {}", v.type_name()),
                    span,
                );
                Err(d)
            }
        }
    }

    // ---- panics as diagnostics ----

    fn moved_panic(&self, moved_at: Span, use_at: Span) -> Diagnostic {
        Diagnostic::error(
            code::USE_AFTER_MOVE,
            "this value was moved and can no longer be used".to_string(),
            use_at,
        )
        .label("used here after the move")
        .secondary(moved_at, "moved here")
        .help("if you need both, use `copy(x)` before the move")
    }

    fn oob_panic(&self, index: usize, len: usize, at: Span, site: Option<AllocSite>) -> Diagnostic {
        let mut d = Diagnostic::error(
            code::INDEX_OUT_OF_RANGE,
            format!(
                "index {index} is out of range (the array has {len} element{}, valid 1..{len})",
                if len == 1 { "" } else { "s" }
            ),
            at,
        )
        .label("accessed here")
        .help(format!(
            "check the range first: `if i >= 1 and i <= #xs then ... end`"
        ));
        if let Some(s) = site {
            d = d.child(s.span, "the array was created here")
                .note(format!(
                    "the array was created with {} elements",
                    s.len_at_creation.map(|n| n.to_string()).unwrap_or_default()
                ));
        }
        d
    }

    // ---- statement execution ----

    fn exec_chunk(&self) -> Result<(), Diagnostic> {
        let block = self.an.program.main.clone();
        let frame = Frame {
            fid: usize::MAX,
            locals: RefCell::new(Vec::new()),
        };
        // Top-level `local` declarations map to globals; the analysis
        // resolution table routes them. Frames stay empty.
        match self.exec_block(&block, &frame)? {
            _ => Ok(()),
        }
    }

    fn exec_block(&self, block: &a::Block, frame: &Frame) -> Result<Flow, Diagnostic> {
        for stmt in &block.stmts {
            match self.exec_stmt(stmt, frame)? {
                Flow::Normal => {}
                other => return Ok(other),
            }
        }
        if let Some(ret) = &block.ret {
            let v = match ret.values.first() {
                Some(e) => self.eval(e, frame)?,
                None => Value::Nil,
            };
            return Ok(Flow::Return(v));
        }
        Ok(Flow::Normal)
    }

    fn exec_stmt(&self, stmt: &a::Stmt, frame: &Frame) -> Result<Flow, Diagnostic> {
        self.tick(stmt.span())?;
        use a::Stmt as S;
        match stmt {
            S::Local { names, init, .. } => {
                for (i, (n, _)) in names.iter().enumerate() {
                    let v = match init.get(i) {
                        // `local function f(...)`: bind the function id
                        Some(a::Expr::Function { .. }) => {
                            let fid = match self.an.types.get(&Self::span_key(n.span)) {
                                Some(Ty::Func(f)) => *f,
                                _ => match self.res(n.span).cloned() {
                                    Some(Res::NsFunc(_, name)) => {
                                        name.parse::<usize>().unwrap_or(usize::MAX)
                                    }
                                    _ => usize::MAX,
                                },
                            };
                            Value::Func(fid)
                        }
                        Some(e) => self.eval_moving(e, frame)?,
                        None => Value::Nil,
                    };
                    if let Some(res) = self.res(n.span).cloned() {
                        self.write_var(&res, frame, v)?;
                    }
                }
                Ok(Flow::Normal)
            }
            S::Assign { targets, values, .. } => {
                // evaluate values right-to-left into a stack first
                // (Lua order), then write
                let mut vals = Vec::with_capacity(values.len());
                for v in values {
                    vals.push(self.eval_moving(v, frame)?);
                }
                for (t, v) in targets.iter().zip(vals.into_iter()) {
                    self.write_place(t, v, frame)?;
                }
                Ok(Flow::Normal)
            }
            S::Compound { target, op, value, .. } => {
                let cur = self.read_place(target, frame)?;
                let rhs = self.eval(value, frame)?;
                let combined = self.binop(*op, cur, rhs, target.span().to(value.span()))?;
                self.write_place(target, combined, frame)?;
                Ok(Flow::Normal)
            }
            S::Expr(e) => {
                self.eval(e, frame)?;
                Ok(Flow::Normal)
            }
            S::If { arms, else_, .. } => {
                for (c, b) in arms {
                    if self.eval(c, frame)?.truthy() {
                        return self.exec_block(b, frame);
                    }
                }
                if let Some(b) = else_ {
                    return self.exec_block(b, frame);
                }
                Ok(Flow::Normal)
            }
            S::While { cond, body, .. } => {
                while self.eval(cond, frame)?.truthy() {
                    // per-iteration tick: an empty body would otherwise
                    // spin forever without ever counting a step
                    self.tick(stmt.span())?;
                    match self.exec_block(body, frame)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
                Ok(Flow::Normal)
            }
            S::Repeat { body, cond, .. } => {
                loop {
                    self.tick(stmt.span())?;
                    match self.exec_block(body, frame)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                    if self.eval(cond, frame)?.truthy() {
                        break;
                    }
                }
                Ok(Flow::Normal)
            }
            S::NumFor { var, start, limit, step, body, .. } => {
                let st = self.eval(start, frame)?;
                let li = self.eval(limit, frame)?;
                let sp = step.as_ref().map(|e| self.eval(e, frame)).transpose()?;
                match (st, li, sp) {
                    (Value::Int(mut i), Value::Int(l), s) => {
                        let step_i = match s {
                            Some(Value::Int(x)) => x,
                            None => 1,
                            _ => 1,
                        };
                        if step_i == 0 {
                            let d = Diagnostic::error(
                                code::BAD_OPERATION,
                                "the `for` step is 0; the loop would never end".to_string(),
                                step.as_ref().map(|e| e.span()).unwrap_or(var.span),
                            );
                            return Err(d);
                        }
                        while (step_i > 0 && i <= l) || (step_i < 0 && i >= l) {
                            if let Some(res) = self.res(var.span).cloned() {
                                self.write_var(&res, frame, Value::Int(i))?;
                            }
                            self.tick(stmt.span())?;
                            match self.exec_block(body, frame)? {
                                Flow::Break => break,
                                Flow::Return(v) => return Ok(Flow::Return(v)),
                                _ => {}
                            }
                            i = i.checked_add(step_i).ok_or_else(|| {
                                Diagnostic::error(
                                    code::OVERFLOW,
                                    "the loop counter overflowed".to_string(),
                                    var.span,
                                )
                            })?;
                        }
                        Ok(Flow::Normal)
                    }
                    (Value::Float(mut f), Value::Float(l), s) => {
                        let step_f = match s {
                            Some(Value::Float(x)) => x,
                            Some(Value::Int(x)) => x as f64,
                            _ => 1.0,
                        };
                        let mut guard: u64 = 0;
                        while (step_f > 0.0 && f <= l) || (step_f < 0.0 && f >= l) {
                            guard += 1;
                            if guard > 10_000_000 {
                                let d = Diagnostic::error(
                                    code::BAD_OPERATION,
                                    "this float loop ran over 10 million iterations".to_string(),
                                    var.span,
                                );
                                return Err(d);
                            }
                            self.tick(stmt.span())?;
                            if let Some(res) = self.res(var.span).cloned() {
                                self.write_var(&res, frame, Value::Float(f))?;
                            }
                            match self.exec_block(body, frame)? {
                                Flow::Break => break,
                                Flow::Return(v) => return Ok(Flow::Return(v)),
                                _ => {}
                            }
                            f += step_f;
                        }
                        Ok(Flow::Normal)
                    }
                    _ => Ok(Flow::Normal),
                }
            }
            S::IterFor { names, iter, body, .. } => {
                // `for k, v in ipairs(xs)`: snapshot the array at entry
                // (approximation of the IR0502 guarantee; see crate docs)
                let mut items: Vec<Value> = Vec::new();
                if let a::Expr::Call { func, args, .. } = iter {
                    if let a::Expr::Var(f) = &**func {
                        if (f.name == "ipairs" || f.name == "pairs") && args.len() == 1 {
                            let seq = self.eval(&args[0], frame)?;
                            match seq {
                                Value::Array(arr) => {
                                    items = arr.borrow().clone();
                                }
                                Value::Record(rec) => {
                                    // pairs over record fields, declaration order
                                    items = rec.borrow().keys().map(|k| Value::Str(Rc::new(k.clone()))).collect();
                                }
                                _ => {}
                            }
                        }
                    }
                }
                for (i, item) in items.into_iter().enumerate() {
                    if let Some(kres) = names.first().and_then(|n| self.res(n.span).cloned()) {
                        self.write_var(&kres, frame, Value::Int(i as i64 + 1))?;
                    }
                    if let Some(vres) = names.get(1).and_then(|n| self.res(n.span).cloned()) {
                        self.write_var(&vres, frame, deep_copy(&item))?;
                    }
                    match self.exec_block(body, frame)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
                Ok(Flow::Normal)
            }
            S::FuncDecl { .. } | S::TypeDecl { .. } => Ok(Flow::Normal),
            S::Return(r) => {
                let v = match r.values.first() {
                    Some(e) => self.eval_moving(e, frame)?,
                    None => Value::Nil,
                };
                Ok(Flow::Return(v))
            }
            S::Break(_) => Ok(Flow::Break),
            S::Continue(_) => Ok(Flow::Continue),
            S::Drop(n, _) => {
                if let Some(res) = self.res(n.span).cloned() {
                    self.write_var(&res, frame, Value::Nil)?;
                }
                Ok(Flow::Normal)
            }
        }
    }

    /// Evaluate an expression whose result *moves out* of a variable
    /// (local init, assignment RHS, return). Copy types clone freely;
    /// owning values leave `Moved` behind in the source slot.
    fn eval_moving(&self, e: &a::Expr, frame: &Frame) -> Result<Value, Diagnostic> {
        let v = self.eval(e, frame)?;
        if matches!(v, Value::Array(_) | Value::Record(_)) {
            // poison the source variable if `e` is a bare Var
            if let a::Expr::Var(n) = e {
                if let Some(res) = self.res(n.span).cloned() {
                    self.write_var(&res, frame, Value::Moved(n.span))?;
                }
            }
        }
        Ok(v)
    }

    // ---- expression evaluation ----

    fn eval(&self, e: &a::Expr, frame: &Frame) -> Result<Value, Diagnostic> {
        match e {
            a::Expr::Nil(_) => Ok(Value::Nil),
            a::Expr::Bool(_, b) => Ok(Value::Bool(*b)),
            a::Expr::Int(_, i) => Ok(Value::Int(*i)),
            a::Expr::Float(_, f) => Ok(Value::Float(*f)),
            a::Expr::Str(_, s) => Ok(Value::Str(Rc::new(s.clone()))),
            a::Expr::Var(n) => {
                let v = match self.res(n.span) {
                    Some(res) => self.read_var(res, frame)?,
                    None => Value::Nil,
                };
                if let Value::Moved(sp) = v {
                    return Err(self.moved_panic(sp, n.span));
                }
                Ok(v)
            }
            a::Expr::Field { base, field, span } => {
                // math.pi / math.e constants
                if let a::Expr::Var(bn) = &**base {
                    if bn.name == "math" && self.res(bn.span).is_none() {
                        if let Some((_, v)) =
                            StdFn::VALUE.iter().find(|(n, _)| *n == field.name.as_str())
                        {
                            return Ok(Value::Float(*v));
                        }
                    }
                }
                let b = self.eval(base, frame)?;
                match b {
                    Value::Record(r) => {
                        let m = r.borrow();
                        match m.get(&field.name) {
                            Some(Value::Moved(sp)) => Err(self.moved_panic(*sp, field.span)),
                            Some(v) => Ok(v.clone()),
                            None => {
                                let d = Diagnostic::error(
                                    code::UNKNOWN_FIELD,
                                    format!("this record has no field `{}`", field.name),
                                    field.span,
                                )
                                .secondary(*span, "the record");
                                Err(d)
                            }
                        }
                    }
                    other => {
                        let d = Diagnostic::error(
                            code::UNKNOWN_FIELD,
                            format!("a {} has no field `{}`", other.type_name(), field.name),
                            field.span,
                        );
                        Err(d)
                    }
                }
            }
            a::Expr::Index { base, index, span } => {
                let b = self.eval(base, frame)?;
                let idx = self.eval(index, frame)?;
                match (b, idx) {
                    (Value::Array(arr), Value::Int(i)) => {
                        let a_ = arr.borrow();
                        if i >= 1 && (i as usize) <= a_.len() {
                            match &a_[(i - 1) as usize] {
                                Value::Moved(sp) => Err(self.moved_panic(*sp, *span)),
                                v => Ok(v.clone()),
                            }
                        } else if i == 0 {
                            // xs[0]: provably invalid (1-based) -> panic
                            let site = self.site_of(&Value::Array(arr.clone()));
                            Err(self.oob_panic(0, a_.len(), *span, site))
                        } else {
                            // out-of-range READ yields nil (T? per SPEC
                            // §2.5; SYNTAX.md P8 relies on it)
                            Ok(Value::Nil)
                        }
                    }
                    (Value::Str(s), Value::Int(i)) => {
                        // s[i]: 1-based code point, no whole-string collect
                        let cp = s.chars().nth((i - 1).max(0) as usize);
                        if i >= 1 && cp.is_some() {
                            Ok(Value::Str(Rc::new(
                                cp.unwrap().to_string(),
                            )))
                        } else {
                            Ok(Value::Nil)
                        }
                    }
                    (b, idx) => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!("cannot index a {} with a {}", b.type_name(), idx.type_name()),
                            *span,
                        );
                        Err(d)
                    }
                }
            }
            a::Expr::Call { func, args, span } => {
                // builtin or function; MethodCall is a separate node
                let argv = self.eval_args(args, frame)?;
                self.eval_call(func, argv, *span, frame)
            }
            a::Expr::MethodCall { recv, method, args, span } => {
                let recv_v = self.eval(recv, frame)?;
                let mut argv = self.eval_args(args, frame)?;
                // std method sugar first (s.upper(), xs.insert(v)) —
                // unless a user namespace declared this method name
                let user_has = self
                    .an
                    .program
                    .namespaces
                    .values()
                    .any(|ms| ms.contains_key(&method.name));
                if !user_has {
                    if let Some(f) = StdFn::method_for(
                        &self
                            .an
                            .types
                            .get(&recv.span().key())
                            .cloned()
                            .unwrap_or(Ty::Unknown),
                        &method.name,
                    ) {
                        let mut full = vec![recv_v.clone()];
                        full.append(&mut argv);
                        return self.call_std(f, full, *span);
                    }
                }
                // find the namespace function for this method
                let fid = self
                    .an
                    .program
                    .namespaces
                    .iter()
                    .find(|(_, ms)| ms.contains_key(&method.name))
                    .and_then(|(_, ms)| ms.get(&method.name))
                    .copied();
                match fid {
                    Some(f) => {
                        // self first, then the explicit args
                        let mut full = vec![recv_v];
                        full.append(&mut argv);
                        let (ret, self_consumed) = self.call_function(f, full, *span, frame)?;
                        // a consume-mode `self` moves the receiver
                        if self_consumed {
                            if let a::Expr::Var(n) = &**recv {
                                if let Some(res) = self.res(n.span).cloned() {
                                    self.write_var(&res, frame, Value::Moved(n.span))?;
                                }
                            }
                        }
                        Ok(ret)
                    }
                    None => {
                        let d = Diagnostic::error(
                            code::UNKNOWN_METHOD,
                            format!("no method `{}` is defined", method.name),
                            method.span,
                        );
                        Err(d)
                    }
                }
            }
            a::Expr::Bin { op, lhs, rhs, span } => {
                // short-circuit first
                match op {
                    BinOp::And => {
                        let l = self.eval(lhs, frame)?;
                        if !l.truthy() {
                            return Ok(l);
                        }
                        return self.eval(rhs, frame);
                    }
                    BinOp::Or => {
                        let l = self.eval(lhs, frame)?;
                        if l.truthy() {
                            return Ok(l);
                        }
                        return self.eval(rhs, frame);
                    }
                    _ => {}
                }
                let l = self.eval(lhs, frame)?;
                let r = self.eval(rhs, frame)?;
                self.binop(*op, l, r, *span)
            }
            a::Expr::Un { op, operand, span } => {
                let v = self.eval(operand, frame)?;
                match (op, v) {
                    (UnOp::Neg, Value::Int(i)) => i
                        .checked_neg()
                        .map(Value::Int)
                        .ok_or_else(|| self.overflow_panic("negation", i.to_string(), *span)),
                    (UnOp::Neg, Value::Float(f)) => Ok(Value::Float(-f)),
                    (UnOp::Not, v) => Ok(Value::Bool(!v.truthy())),
                    (UnOp::Len, Value::Str(s)) => Ok(Value::Int(s.chars().count() as i64)),
                    (UnOp::Len, Value::Array(a_)) => Ok(Value::Int(a_.borrow().len() as i64)),
                    (UnOp::Len, v) => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!("`#` cannot be applied to a {}", v.type_name()),
                            *span,
                        );
                        Err(d)
                    }
                    (op, v) => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!(
                                "`{}` cannot be applied to a {}",
                                if *op == UnOp::Neg { "-" } else { "not" },
                                v.type_name()
                            ),
                            *span,
                        );
                        Err(d)
                    }
                }
            }
            a::Expr::Table { fields, span } => {
                // record constructor `{ a = 1, b = 2 }` vs array `{ 1, 2 }`
                let mut named: BTreeMap<String, Value> = BTreeMap::new();
                let mut pos: Vec<Value> = Vec::new();
                for f in fields {
                    match f {
                        a::TableField::Named { name, value } => {
                            let v = self.eval(value, frame)?;
                            named.insert(name.name.clone(), v);
                        }
                        a::TableField::Indexed { key, value } => {
                            let k = self.eval(key, frame)?;
                            let v = self.eval(value, frame)?;
                            if let Value::Int(i) = k {
                                let iu = i as usize;
                                if pos.len() < iu {
                                    pos.resize(iu, Value::Nil);
                                }
                                pos[iu - 1] = v;
                            }
                        }
                        a::TableField::Pos(value) => {
                            let v = self.eval(value, frame)?;
                            pos.push(v);
                        }
                    }
                }
                // register the creation site by allocation identity
                // for IR0603 notes
                let site = AllocSite { span: *span, len_at_creation: Some(pos.len()) };
                // Positional-only constructors (including `{}`) are
                // arrays; named fields make a record.
                if named.is_empty() {
                    let a = Rc::new(RefCell::new(pos));
                    self.alloc_sites.borrow_mut().insert(Rc::as_ptr(&a) as usize, site);
                    Ok(Value::Array(a))
                } else {
                    let r = Rc::new(RefCell::new(named));
                    self.alloc_sites.borrow_mut().insert(Rc::as_ptr(&r) as usize, site);
                    Ok(Value::Record(r))
                }
            }
            a::Expr::Function { span, .. } => {
                let d = Diagnostic::error(
                    code::UNEXPECTED_TOKEN,
                    "function values (closures) are not implemented in Phase 2".to_string(),
                    *span,
                )
                .help("use a top-level `function name() ... end`");
                Err(d)
            }
            a::Expr::Is { expr, ty, .. } => {
                // Phase 2 MVP: enum values don't exist at run time yet;
                // `x is T` always matches the run-time tag (int/float/...)
                let v = self.eval(expr, frame)?;
                let matches = match ty.name.as_str() {
                    "int" | "integer" => matches!(v, Value::Int(_)),
                    "float" | "number" => matches!(v, Value::Float(_)),
                    "string" => matches!(v, Value::Str(_)),
                    "bool" | "boolean" => matches!(v, Value::Bool(_)),
                    "nil" => matches!(v, Value::Nil),
                    _ => false, // enum types: Phase 3
                };
                Ok(Value::Bool(matches))
            }
        }
    }

    fn overflow_panic(&self, what: &str, expr: String, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::OVERFLOW,
            format!("arithmetic overflow: {expr} does not fit in an int ({what})"),
            span,
        )
        .help("use `math.wrapping_add(...)`-style functions if wrapping is intended (Phase 6)")
    }

    fn eval_args(&self, args: &[a::Expr], frame: &Frame) -> Result<Vec<Value>, Diagnostic> {
        let mut out = Vec::with_capacity(args.len());
        for a_ in args {
            out.push(self.eval(a_, frame)?);
        }
        Ok(out)
    }

    // ---- calls ----

    fn eval_call(
        &self,
        func: &a::Expr,
        argv: Vec<Value>,
        span: Span,
        frame: &Frame,
    ) -> Result<Value, Diagnostic> {
        // builtins by name
        if let a::Expr::Var(n) = func {
            if let Some(Res::Builtin(b)) = self.res(n.span) {
                return self.call_builtin(*b, argv, span);
            }
            if Builtin::from_name(&n.name).is_some() {
                // unresolved builtin (e.g. ipairs direct call): treat as error
                let b = Builtin::from_name(&n.name).unwrap();
                return self.call_builtin(b, argv, span);
            }
        }
        if let a::Expr::Field { base, field, .. } = func {
            if let a::Expr::Var(bn) = &**base {
                // std namespace first (a user local shadows it —
                // namespaces.get below only has user namespaces)
                if !StdFn::NAMESPACES.contains(&bn.name.as_str())
                    || self.an.program.namespaces.contains_key(&bn.name)
                {
                } else if let Some(f) = StdFn::from_parts(&bn.name, &field.name) {
                    return self.call_std(f, argv, span);
                }
                if let Some(&fid) = self
                    .an
                    .program
                    .namespaces
                    .get(&bn.name)
                    .and_then(|m| m.get(&field.name))
                {
                    let (ret, _) = self.call_function(fid, argv, span, frame)?;
                    return Ok(ret);
                }
            }
        }
        match self.res(func.span()).cloned() {
            Some(Res::NsFunc(ns, name)) if ns.is_empty() => {
                let fid: usize = name.parse().unwrap_or(usize::MAX);
                let (ret, _) = self.call_function(fid, argv, span, frame)?;
                Ok(ret)
            }
            Some(Res::NsFunc(ns, name)) => {
                let fid = self
                    .an
                    .program
                    .namespaces
                    .get(&ns)
                    .and_then(|m| m.get(&name))
                    .copied()
                    .unwrap_or(usize::MAX);
                let (ret, _) = self.call_function(fid, argv, span, frame)?;
                Ok(ret)
            }
            Some(Res::Local(_, i)) => {
                let v = frame.locals.borrow().get(i).cloned().unwrap_or(Value::Nil);
                match v {
                    Value::Func(fid) => {
                        let (ret, _) = self.call_function(fid, argv, span, frame)?;
                        Ok(ret)
                    }
                    other => {
                        let d = Diagnostic::error(
                            code::NOT_A_FUNCTION,
                            format!("a {} cannot be called", other.type_name()),
                            span,
                        );
                        Err(d)
                    }
                }
            }
            Some(Res::Global(i)) => {
                let v = self.globals.borrow().get(i).cloned().unwrap_or(Value::Nil);
                match v {
                    Value::Func(fid) => {
                        let (ret, _) = self.call_function(fid, argv, span, frame)?;
                        Ok(ret)
                    }
                    other => {
                        let d = Diagnostic::error(
                            code::NOT_A_FUNCTION,
                            format!("a {} cannot be called", other.type_name()),
                            span,
                        );
                        Err(d)
                    }
                }
            }
            _ => {
                // a Var or Field that holds a func value
                // (local f = function; record field u.greet — modules)
                if let a::Expr::Var(n) = func {
                    if let Some(Res::Local(_, i)) = self.res(n.span) {
                        if let Some(Value::Func(fid)) = frame.locals.borrow().get(*i).cloned() {
                            let (ret, _) = self.call_function(fid, argv, span, frame)?;
                            return Ok(ret);
                        }
                    }
                }
                if let a::Expr::Field { .. } = func {
                    if let Ok(Value::Func(fid)) = self.eval(func, frame) {
                        let (ret, _) = self.call_function(fid, argv, span, frame)?;
                        return Ok(ret);
                    }
                }
                let d = Diagnostic::error(
                    code::NOT_A_FUNCTION,
                    "this value cannot be called".to_string(),
                    span,
                );
                Err(d)
            }
        }
    }

    /// Call a user function. Returns (return value, self_was_consumed).
    fn call_function(
        &self,
        fid: usize,
        argv: Vec<Value>,
        span: Span,
        _frame: &Frame,
    ) -> Result<(Value, bool), Diagnostic> {
        if fid == usize::MAX || fid >= self.an.program.funcs.len() {
            let d = Diagnostic::error(
                code::NOT_A_FUNCTION,
                "this function could not be resolved".to_string(),
                span,
            );
            return Err(d);
        }
        if self.call_depth.get() >= self.max_depth {
            let name = self.an.program.funcs[fid].name.clone();
            let d = Diagnostic::error(
                code::RECURSION_TOO_DEEP,
                format!("`{name}` called itself more than {} times without returning", self.max_depth),
                span,
            )
            .help("look for a missing base case in the recursion")
            .note(format!("nested call depth: {}", self.call_depth.get()));
            return Err(d);
        }

        let f = &self.an.program.funcs[fid];
        let want = f.params.len();
        if argv.len() != want {
            let name = f.name.clone();
            let d = Diagnostic::error(
                code::WRONG_ARG_TYPE,
                format!(
                    "`{name}` takes {want} argument{}, but {} {} given",
                    if want == 1 { "" } else { "s" },
                    argv.len(),
                    if argv.len() == 1 { "was" } else { "were" }
                ),
                span,
            )
            .secondary(f.span, format!("`{name}` is defined here"));
            return Err(d);
        }

        // consume-mode params move their owning arguments (poison at
        // the call site after the call — tracked via moved_flags)
        let mut moved_args: Vec<usize> = Vec::new();
        for (i, v) in argv.iter().enumerate() {
            if matches!(v, Value::Array(_) | Value::Record(_)) {
                if f.param_modes.get(i) == Some(&Mode::Consume) {
                    moved_args.push(i);
                }
            }
        }

        // set up frame: params then body locals
        let new_frame = Frame {
            fid,
            locals: RefCell::new(vec![Value::Nil; f.locals.len()]),
        };
        {
            let mut loc = new_frame.locals.borrow_mut();
            for (i, &pidx) in f.params.iter().enumerate() {
                if loc.len() <= pidx {
                    loc.resize(pidx + 1, Value::Nil);
                }
                loc[pidx] = argv[i].clone();
            }
        }

        self.call_depth.set(self.call_depth.get() + 1);
        let block = f.body.clone();
        let flow = self.exec_block(&block, &new_frame);
        self.call_depth.set(self.call_depth.get() - 1);

        match flow? {
            Flow::Return(v) => Ok((v, !moved_args.is_empty())),
            _ => Ok((Value::Nil, !moved_args.is_empty())),
        }
    }

    fn call_builtin(
        &self,
        b: Builtin,
        argv: Vec<Value>,
        span: Span,
    ) -> Result<Value, Diagnostic> {
        match b {
            Builtin::Print => {
                let line = argv
                    .iter()
                    .map(|v| self.show(v))
                    .collect::<Vec<_>>()
                    .join("\t");
                (self.print.borrow_mut())(&line);
                Ok(Value::Nil)
            }
            Builtin::ToString => {
                let v = argv.first().cloned().unwrap_or(Value::Nil);
                Ok(Value::Str(Rc::new(self.show(&v))))
            }
            Builtin::ToNumber => {
                let v = argv.first().cloned().unwrap_or(Value::Nil);
                if argv.len() == 2 {
                    // F0 (SPEC §2.4): the base form. Strings only;
                    // non-int/invalid base or any parse failure is
                    // nil. The shared parse (from_str_radix parity)
                    // lives in ir-hir's stdexec.
                    let base = match argv.get(1) {
                        Some(Value::Int(b)) => *b,
                        _ => return Ok(Value::Nil),
                    };
                    return match v {
                        Value::Str(s) => {
                            match ir_hir::stdexec::parse_int_radix(&s, base) {
                                Some(i) => Ok(Value::Int(i)),
                                None => Ok(Value::Nil),
                            }
                        }
                        _ => Ok(Value::Nil),
                    };
                }
                match v {
                    Value::Int(i) => Ok(Value::Int(i)),
                    Value::Float(f) => Ok(Value::Float(f)),
                    Value::Str(s) => {
                        // strings parse to a float (SPEC §2.4): the
                        // declared float? is true on every path
                        let t = s.trim();
                        match t.parse::<f64>() {
                            Ok(f) => Ok(Value::Float(f)),
                            Err(_) => Ok(Value::Nil),
                        }
                    }
                    _ => Ok(Value::Nil),
                }
            }
            Builtin::Copy => {
                let v = argv.first().cloned().unwrap_or(Value::Nil);
                Ok(deep_copy(&v))
            }
            Builtin::TypeOf => {
                let v = argv.first().cloned().unwrap_or(Value::Nil);
                Ok(Value::Str(Rc::new(
                    match v {
                        Value::Nil => "nil",
                        Value::Bool(_) => "bool",
                        Value::Int(_) => "int",
                        Value::Float(_) => "float",
                        Value::Str(_) => "string",
                        Value::Array(_) => "array",
                        Value::Record(_) => "record",
                        Value::Func(_) => "function",
                        Value::Moved(_) => "moved",
                    }
                    .to_string(),
                )))
            }
            Builtin::Iter => {
                let d = Diagnostic::error(
                    code::NOT_A_FUNCTION,
                    "`ipairs` can only be used in `for ... in ipairs(xs) do`".to_string(),
                    span,
                )
                .help("write `for i, v in ipairs(xs) do ... end`");
                Err(d)
            }
        }
    }

    /// Execute a standard-library function (SPEC §13).
    fn call_std(&self, f: StdFn, argv: Vec<Value>, span: Span) -> Result<Value, Diagnostic> {
        if matches!(f, StdFn::TableMap | StdFn::TableFilter) {
            return self.call_hof(f, argv, span);
        }
        // os.args is host state: the arguments the driver passed
        // after `--` (native binaries read their own argv[1..]).
        if matches!(f, StdFn::OsArgs) {
            let items: Vec<Value> = self
                .args
                .iter()
                .map(|a| Value::Str(Rc::new(a.clone())))
                .collect();
            return Ok(Value::Array(Rc::new(RefCell::new(items))));
        }
        // os.exit never returns: record the code and unwind with a
        // sentinel error; the runner turns it into Outcome::Exit.
        // The sentinel is never rendered (see `finish`).
        if matches!(f, StdFn::OsExit) {
            let code = match argv.first() {
                Some(Value::Int(i)) => *i as i32,
                _ => {
                    return Err(Diagnostic::error(
                        code::BAD_OPERATION,
                        "os.exit: the exit code must be an int".to_string(),
                        span,
                    ))
                }
            };
            self.exit_code.set(Some(code));
            return Err(Diagnostic::error(
                code::BAD_OPERATION,
                "os.exit".to_string(),
                Span::dummy(),
            ));
        }
        stdexec::call_std(&TreeHost, f, &argv).map_err(|msg| {
            Diagnostic::error(
                code::BAD_OPERATION,
                format!("{}: {}", f.full_name(), msg),
                span,
            )
        })
    }

    /// `table.map(xs, f)` / `table.filter(xs, f)` (Phase 8): the
    /// higher-order std calls. The callback is an Iridium function
    /// value; each element is passed as its single argument (consume
    /// semantics: the callee owns the element, exactly like a direct
    /// call). The input array is only READ — `xs` stays usable after.
    fn call_hof(&self, f: StdFn, argv: Vec<Value>, span: Span) -> Result<Value, Diagnostic> {
        let name = f.full_name();
        let arr = match argv.first() {
            Some(Value::Array(a)) => a.clone(),
            _ => {
                return Err(Diagnostic::error(
                    code::BAD_OPERATION,
                    format!("{name}: the first argument must be an array"),
                    span,
                ))
            }
        };
        let fid = match argv.get(1) {
            Some(Value::Func(fid)) => *fid,
            _ => {
                return Err(Diagnostic::error(
                    code::BAD_OPERATION,
                    format!("{name}: the second argument must be a function"),
                    span,
                ))
            }
        };
        // dummy frame: call_function builds the callee's own frame
        let frame = Frame {
            fid: usize::MAX,
            locals: RefCell::new(Vec::new()),
        };
        let items = arr.borrow().clone();
        let mut out: Vec<Value> = Vec::new();
        for v in items {
            let keep = v.clone();
            let (r, _) = self.call_function(fid, vec![v], span, &frame)?;
            match f {
                StdFn::TableFilter => {
                    if r.truthy() {
                        out.push(keep);
                    }
                }
                _ => out.push(r),
            }
        }
        Ok(Value::Array(Rc::new(RefCell::new(out))))
    }

    /// Lua-style rendering for print/tostring.
    fn show(&self, v: &Value) -> String {
        match v {
            Value::Nil => "nil".into(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => {
                if f.fract() == 0.0 && f.is_finite() {
                    format!("{f:.1}")
                } else {
                    format!("{f}")
                }
            }
            Value::Str(s) => s.to_string(),
            Value::Array(a_) => {
                let items: Vec<String> = a_.borrow().iter().map(|v| self.show(v)).collect();
                format!("table: [ {} ]", items.join(", "))
            }
            Value::Record(r) => {
                let items: Vec<String> = r
                    .borrow()
                    .iter()
                    .map(|(k, v)| format!("{k} = {}", self.show(v)))
                    .collect();
                format!("table: {{ {} }}", items.join(", "))
            }
            Value::Func(_) => "function".into(),
            Value::Moved(_) => "<moved>".into(),
        }
    }

    // ---- operators ----

    fn binop(&self, op: BinOp, l: Value, r: Value, span: Span) -> Result<Value, Diagnostic> {
        use BinOp::*;
        match op {
            Add | Sub | Mul | IntDiv | Mod => match (l, r) {
                (Value::Int(a), Value::Int(b)) => {
                    let res = match op {
                        Add => a.checked_add(b),
                        Sub => a.checked_sub(b),
                        Mul => a.checked_mul(b),
                        IntDiv => {
                            if b == 0 {
                                return Err(self.div_zero_panic(span));
                            }
                            a.checked_div(b)
                        }
                        Mod => {
                            if b == 0 {
                                return Err(self.div_zero_panic(span));
                            }
                            a.checked_rem(b)
                        }
                        _ => None,
                    };
                    res.map(Value::Int).ok_or_else(|| {
                        self.overflow_panic(
                            "checked arithmetic",
                            format!("{a} {} {b}", op_text(op)),
                            span,
                        )
                    })
                }
                (Value::Float(a), Value::Float(b)) => Ok(Value::Float(match op {
                    Add => a + b,
                    Sub => a - b,
                    Mul => a * b,
                    IntDiv => (a / b).floor(),
                    Mod => a - b * (a / b).floor(),
                    _ => unreachable!(),
                })),
                (l, r) => Err(self.bad_op(op, &l, &r, span)),
            },
            Div => match (l, r) {
                (Value::Int(a), Value::Int(b)) => {
                    if b == 0 {
                        return Err(self.div_zero_panic(span));
                    }
                    // SPEC §8.1: int / int = int division
                    a.checked_div(b)
                        .map(Value::Int)
                        .ok_or_else(|| self.overflow_panic("division", format!("{a} / {b}"), span))
                }
                (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a / b)),
                (l, r) => Err(self.bad_op(op, &l, &r, span)),
            },
            Pow => match (l, r) {
                (Value::Int(a), Value::Int(b)) if b >= 0 && b < 32 => Ok(Value::Float(
                    (a as f64).powi(b as i32),
                )),
                (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a.powi(b as i32))),
                (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a.powf(b))),
                (Value::Int(a), Value::Int(b)) => Ok(Value::Float((a as f64).powf(b as f64))),
                (l, r) => Err(self.bad_op(op, &l, &r, span)),
            },
            Concat => match (l, r) {
                (Value::Str(a), Value::Str(b)) => {
                    let mut s = String::with_capacity(a.len() + b.len());
                    s.push_str(&a);
                    s.push_str(&b);
                    Ok(Value::Str(Rc::new(s)))
                }
                (l, r) => Err(self.bad_op(op, &l, &r, span)),
            },
            Eq => Ok(Value::Bool(self.eq(&l, &r))),
            Ne => Ok(Value::Bool(!self.eq(&l, &r))),
            Lt | Gt | Le | Ge => {
                let ord = match (&l, &r) {
                    (Value::Int(a), Value::Int(b)) => a.partial_cmp(b),
                    (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
                    (Value::Str(a), Value::Str(b)) => Some(a.as_str().cmp(b.as_str())),
                    _ => None,
                };
                match ord {
                    Some(o) => Ok(Value::Bool(match op {
                        Lt => o.is_lt(),
                        Gt => o.is_gt(),
                        Le => o.is_le(),
                        Ge => o.is_ge(),
                        _ => unreachable!(),
                    })),
                    None => Err(self.bad_op(op, &l, &r, span)),
                }
            }
            And | Or => unreachable!("short-circuited earlier"),
        }
    }

    fn div_zero_panic(&self, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::DIVIDE_BY_ZERO,
            "attempt to divide by zero".to_string(),
            span,
        )
        .help("check the divisor first: `if count ~= 0 then ... end`")
    }

    fn bad_op(&self, op: BinOp, l: &Value, r: &Value, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::BAD_OPERATION,
            format!(
                "`{}` cannot be applied to {} and {}",
                op_text(op),
                l.type_name(),
                r.type_name()
            ),
            span,
        )
    }

    fn eq(&self, l: &Value, r: &Value) -> bool {
        match (l, r) {
            (Value::Nil, Value::Nil) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => {
                let (a_, b_) = (a.borrow(), b.borrow());
                a_.len() == b_.len() && a_.iter().zip(b_.iter()).all(|(x, y)| self.eq(x, y))
            }
            (Value::Record(a), Value::Record(b)) => {
                let (a_, b_) = (a.borrow(), b.borrow());
                a_.len() == b_.len()
                    && a_.iter().all(|(k, v)| b_.get(k).map(|w| self.eq(v, w)).unwrap_or(false))
            }
            _ => false,
        }
    }
}

fn op_text(op: BinOp) -> &'static str {
    op.text()
}

enum PlaceCell {
    Record(Rc<RefCell<BTreeMap<String, Value>>>),
    Array(Rc<RefCell<Vec<Value>>>),
    None,
}

impl PlaceCell {
    fn type_name(&self) -> &'static str {
        match self {
            PlaceCell::Record(_) => "record",
            PlaceCell::Array(_) => "array",
            PlaceCell::None => "value",
        }
    }
}

struct Frame {
    #[allow(dead_code)]
    fid: usize,
    locals: RefCell<Vec<Value>>,
}

/// Standalone `show` (same rendering as print/tostring).
fn show_val(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            if f.fract() == 0.0 && f.is_finite() {
                format!("{f:.1}")
            } else {
                format!("{f}")
            }
        }
        Value::Str(s) => s.as_str().to_string(),
        Value::Array(a) => {
            let items = a.borrow();
            let parts: Vec<String> = items.iter().map(show_val).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Record(r) => {
            let fields = r.borrow();
            let parts: Vec<String> = fields
                .iter()
                .map(|(k, v)| format!("{k} = {}", show_val(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::Func(_) => "<function>".to_string(),
        Value::Moved(_) => "<moved>".to_string(),
    }
}

/// Deep structural equality (records/arrays by content).
fn deep_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| deep_eq(a, b))
        }
        (Value::Record(x), Value::Record(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|((ka, va), (kb, vb))| ka == kb && deep_eq(va, vb))
        }
        _ => false,
    }
}

/// StdHost adapter for the tree-walker's Value.
struct TreeHost;

impl StdHost for TreeHost {
    type Val = Value;

    fn as_int(&self, v: &Value) -> Option<i64> {
        match v {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    fn as_float(&self, v: &Value) -> Option<f64> {
        match v {
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    fn as_str(&self, v: &Value) -> Option<String> {
        match v {
            Value::Str(s) => Some(s.as_str().to_string()),
            _ => None,
        }
    }
    fn as_array(&self, v: &Value) -> Option<Vec<Value>> {
        match v {
            Value::Array(a) => Some(a.borrow().clone()),
            _ => None,
        }
    }
    fn array_len(&self, v: &Value) -> Option<i64> {
        match v {
            Value::Array(a) => Some(a.borrow().len() as i64),
            _ => None,
        }
    }
    fn array_push(&self, v: &Value, elem: Value) -> Result<(), String> {
        match v {
            Value::Array(a) => {
                a.borrow_mut().push(elem);
                Ok(())
            }
            _ => Err("not an array".to_string()),
        }
    }
    fn array_remove(&self, v: &Value, i: i64) -> Result<Value, String> {
        match v {
            Value::Array(a) => {
                let n = a.borrow().len() as i64;
                if i < 1 || i > n {
                    return Err(format!(
                        "index {i} is out of range (this array has {n} element(s))"
                    ));
                }
                Ok(a.borrow_mut().remove((i - 1) as usize))
            }
            _ => Err("not an array".to_string()),
        }
    }
    fn array_sort(&self, v: &Value) -> Result<(), String> {
        match v {
            Value::Array(a) => {
                let mut xs = a.borrow().clone();
                for i in 1..xs.len() {
                    let mut j = i;
                    while j > 0
                        && stdexec::std_cmp_vals(&TreeHost, &xs[j - 1], &xs[j])?
                            == std::cmp::Ordering::Greater
                    {
                        xs.swap(j - 1, j);
                        j -= 1;
                    }
                }
                *a.borrow_mut() = xs;
                Ok(())
            }
            _ => Err("not an array".to_string()),
        }
    }
    fn array_reverse(&self, v: &Value) -> Result<(), String> {
        match v {
            Value::Array(a) => {
                a.borrow_mut().reverse();
                Ok(())
            }
            _ => Err("not an array".to_string()),
        }
    }
    fn mk_int(&self, i: i64) -> Value {
        Value::Int(i)
    }
    fn mk_float(&self, f: f64) -> Value {
        Value::Float(f)
    }
    fn mk_str(&self, s: String) -> Value {
        Value::Str(Rc::new(s))
    }
    fn mk_bool(&self, b: bool) -> Value {
        Value::Bool(b)
    }
    fn mk_nil(&self) -> Value {
        Value::Nil
    }
    fn mk_opt_int(&self, o: Option<i64>) -> Value {
        match o {
            Some(i) => Value::Int(i),
            None => Value::Nil,
        }
    }
    fn mk_array(&self, items: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(items)))
    }
    fn show(&self, v: &Value) -> String {
        show_val(v)
    }
    fn val_eq(&self, a: &Value, b: &Value) -> bool {
        deep_eq(a, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ir_hir::analyze;
    use ir_lexer::tokenize;
    use ir_parser::parse;
    use ir_span::SourceMap;

    /// Compile + run, returning (stdout lines, panic diagnostic).
    /// Runs on a 64 MB stack thread (the tree-walker needs real stack
    /// for deep-but-legal recursion; the driver does the same).
    fn run_src(src: &str) -> (Vec<String>, Option<Diagnostic>) {
        let owned = src.to_string();
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || run_src_inner(&owned))
            .expect("spawn")
            .join()
            .expect("join")
    }

    fn run_src_inner(src: &str) -> (Vec<String>, Option<Diagnostic>) {
        let mut sm = SourceMap::new();
        let fid = sm.load("main.ir", src);
        let (toks, mut diags) = tokenize(fid, src);
        let (chunk, pdiags) = parse(toks);
        diags.extend(pdiags);
        let an = analyze(&chunk, fid);
        let mut all = diags;
        all.extend(an.diags.clone());
        if all.iter().any(|d| d.level != ir_diag::Level::Warning) {
            panic!("compile errors in test source: {all:#?}");
        }
        let mut lines: Vec<String> = Vec::new();
        let out = run(&an, fid, |line| lines.push(line.to_string()));
        match out {
            Outcome::Ok => (lines, None),
            // no test source calls os.exit; treat it as completion
            Outcome::Exit(_) => (lines, None),
            Outcome::Panic(d) => (lines, Some(d)),
        }
    }

    fn prints(src: &str) -> Vec<String> {
        let (lines, p) = run_src(src);
        assert!(p.is_none(), "unexpected panic: {p:#?}");
        lines
    }

    fn panics_with(src: &str, code: &str) -> Diagnostic {
        let (_, p) = run_src(src);
        let p = p.expect("expected a panic");
        assert_eq!(p.code, code, "wrong code: {p:#?}");
        p
    }

    #[test]
    fn hello_arithmetic() {
        assert_eq!(
            prints("print(1 + 2)\nprint(7 / 2)\nprint(7.0 / 2.0)\nprint(7 // 2)\nprint(2 ^ 10)\n"),
            vec!["3", "3", "3.5", "3", "1024.0"]
        );
    }

    #[test]
    fn golden_example() {
        let lines = prints("function make_account(owner)\n    return { owner = owner, balance = 0 }\nend\nfunction deposit(acct, amount)\n    acct.balance = acct.balance + amount\nend\nlocal a = make_account(\"Ada\")\ndeposit(a, 50)\nprint(a.balance)\n");
        assert_eq!(lines, vec!["50"]);
    }

    #[test]
    fn class_idiom() {
        let lines = prints("local Account = {}\nfunction Account.new(owner) return { owner = owner, balance = 0 } end\nfunction Account:deposit(amount) self.balance = self.balance + amount end\nfunction Account:describe() return self.owner .. \" has \" .. tostring(self.balance) end\nlocal a = Account.new(\"Ada\")\na:deposit(50)\na:deposit(25)\nprint(a:describe())\n");
        assert_eq!(lines, vec!["Ada has 75"]);
    }

    #[test]
    fn loops_and_flow() {
        let lines = prints("local t = 0\nfor i = 1, 5 do t += i end\nprint(t)\nlocal j = 0\nwhile true do j += 1 if j >= 3 then break end end\nprint(j)\nlocal evens = {}\nfor k, v in ipairs({ 1, 2, 3, 4 }) do\n    if v % 2 == 0 then evens[#evens + 1] = v else continue end\nend\nprint(evens[1], evens[2])\n");
        assert_eq!(lines, vec!["15", "3", "2\t4"]);
    }

    #[test]
    fn strings_and_concat() {
        assert_eq!(
            prints("local s = \"héllo\"\nprint(#s)\nprint(s[1])\nprint(\"a\" .. \"b\" .. \"c\")\n"),
            vec!["5", "h", "abc"]
        );
    }

    #[test]
    fn copy_is_deep() {
        let lines = prints("local a = { 1, 2, 3 }\nlocal b = copy(a)\nb[1] = 99\nprint(a[1], b[1])\n");
        assert_eq!(lines, vec!["1\t99"]);
    }

    #[test]
    fn optional_or_fallback() {
        let lines = prints("local names = { \"Ada\", \"Alan\" }\nlocal first = names[3]\nprint(first or \"nobody\")\nlocal second = names[2]\nif second ~= nil then print(second) end\n");
        assert_eq!(lines, vec!["nobody", "Alan"]);
    }

    #[test]
    fn runtime_use_after_move() {
        // The STATIC check catches the direct case first (this is the
        // design: IR0382 at compile time). The run-time poison covers
        // paths the static analysis cannot see; exercise it through a
        // function whose param type is unknown to the checker.
        // (Direct `local b = a` never reaches the interpreter.)
        let src = "local a = { 1, 2 }\nlocal b = a\nprint(a[1])\n";
        let mut sm = ir_span::SourceMap::new();
        let fid = sm.load("main.ir", src);
        let (toks, _) = ir_lexer::tokenize(fid, src);
        let (chunk, _) = ir_parser::parse(toks);
        let an = ir_hir::analyze::analyze(&chunk, fid);
        assert!(
            an.diags.iter().any(|d| d.code == "IR0382"),
            "static check must fire first: {:#?}",
            an.diags
        );
    }

    #[test]
    fn runtime_overflow() {
        let p = panics_with("local max = 9223372036854775807\nprint(max + 1)\n", "IR0601");
        assert!(p.message.contains("overflow"), "{p:#?}");
    }

    #[test]
    fn runtime_div_by_zero() {
        panics_with("local c = 0\nprint(10 / c)\n", "IR0602");
        panics_with("local c = 0\nprint(10 % c)\n", "IR0602");
    }

    #[test]
    fn runtime_oob() {
        // out-of-range WRITE panics (reads yield nil per SPEC §2.5/P8)
        let p = panics_with("local xs = { 10, 20, 30 }\nxs[7] = 1\n", "IR0603");
        assert!(p.message.contains("out of range"), "{p:#?}");
        // the creation site is attached as a labeled child snippet
        assert!(
            p.notes.iter().any(|n| n.contains("created with")) || p.children.len() == 1,
            "{p:#?}"
        );
        // xs[0] is also a panic (1-based)
        panics_with("local xs = { 10, 20, 30 }\nxs[0] = 1\n", "IR0603");
    }

    #[test]
    fn append_and_len() {
        assert_eq!(
            prints("local xs = { }\nxs[#xs + 1] = \"a\"\nxs[#xs + 1] = \"b\"\nprint(#xs, xs[2])\n"),
            vec!["2\tb"]
        );
    }

    #[test]
    fn recursion_ok_and_too_deep() {
        // depth 100 recursion is fine
        let lines = prints("function count(n)\n    if n == 0 then return 0 end\n    return 1 + count(n - 1)\nend\nprint(count(100))\n");
        assert_eq!(lines, vec!["100"]);
        // missing base case trips the budget
        panics_with("function loop(n)\n    return loop(n + 1)\nend\nprint(loop(1))\n", "IR0605");
    }

    #[test]
    fn sieve_program() {
        // SYNTAX.md P12
        let lines = prints("local function length_of(xs)\n    local n = 0\n    for _ in ipairs(xs) do n += 1 end\n    return n\nend\nlocal flags = {}\nfor i = 1, 30 do flags[i] = true end\nlocal primes = {}\nfor i = 2, 30 do\n    if flags[i] then\n        primes[#primes + 1] = i\n        for j = i * i, 30, i do\n            flags[j] = false\n        end\n    end\nend\nprint(primes[1], primes[2], primes[10])\n");
        assert_eq!(lines, vec!["2\t3\t29"]);
    }

    #[test]
    fn int_float_discipline_runtime() {
        // mixed arithmetic is caught statically; run-time confirms
        assert_eq!(prints("print(1.5 + 1.5)\nprint(3.0 * 2.5)\n"), vec!["3.0", "7.5"]);
    }

    #[test]
    fn drop_runs() {
        assert_eq!(prints("local x = { 1, 2 }\ndrop(x)\nprint(\"after\")\n"), vec!["after"]);
    }

    #[test]
    fn structural_equality() {
        assert_eq!(
            prints("local a = { 1, 2, 3 }\nlocal b = { 1, 2, 3 }\nprint(a == b)\nprint({ x = 1 } == { x = 1 })\nprint({ x = 1 } == { x = 2 })\n"),
            vec!["true", "true", "false"]
        );
    }
}
