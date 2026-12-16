//! MIR interpreter: executes the lowered [`MirProgram`] directly.
//!
//! This is the Phase 4 execution tier (docs/ARCHITECTURE.md §7): the
//! same checked-memory semantics as the Phase 2 tree-walker, but over
//! the MIR CFG. It exists for two reasons:
//!
//! 1. **Differential testing** — every corpus program and every clean
//!    fuzz program runs on BOTH backends; stdout and exit status must
//!    match byte-for-byte. This is how the lowering is validated.
//! 2. It is the stepping stone to codegen: drops are explicit
//!    statements here, so the runtime model that Cranelift will need
//!    is already exercised.
//!
//! Semantics mirror `ir-interp` exactly (the differential harness
//! enforces it):
//!
//! - **Values**: same shapes — `Rc<RefCell<...>>` arrays/records,
//!    `Moved(Span)` poisoning after a move.
//! - **Arithmetic**: checked int ops (IR0601), zero divisor for
//!    `/`/`//`/`%` on int (IR0602), IEEE floats, `int/int = int`.
//! - **Indexing**: 1-based. READ out of range yields `nil` (SPEC
//!    §2.5), read of `xs[0]` panics (IR0603), WRITE out of range
//!    panics, write at `len+1` appends. `s[i]` on strings yields the
//!    i-th code point.
//! - **Moves**: `Operand::Move` of a whole array/record poisons the
//!    source slot with `Moved(span)`; any later read is IR0382.
//!    Field/index reads of a moved cell also panic (IR0382), and
//!    moving a field poisons the field (matching the tree-walker's
//!    partial-move runtime check).
//! - **Drops**: `Drop(place)` overwrites the slot with `Nil` (the
//!    value is released); a later use of a dropped local is IR0382
//!    with the drop site — the elaborated drops make this observable.
//! - **Budget**: 5M executed statements and a 200_000-frame call
//!    depth (the MIR frame is small and heap-allocated).
//!
//! The interpreter itself never panics; every failure is a
//! `Diagnostic` rendered rustc-style.

use crate::{lower::MirProgram, Callee, Const, MirFn, Operand, Place, Stmt, Term};
use ir_diag::{code, Diagnostic};
use ir_hir::stdexec::{self, std_cmp_vals, StdHost};
use ir_hir::{Analysis, Builtin};
use ir_span::Span;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

/// Execution outcome, mirroring `ir_interp::Outcome`.
#[derive(Debug)]
pub enum Outcome {
    Ok,
    Panic(Diagnostic),
    /// `os.exit(code)`: prints have already streamed per line (like
    /// the tree tier); the process exits with `code` (the driver
    /// performs the exit).
    Exit(i32),
}

/// Default budgets. The call depth matches the tree-walker (512) so
/// differential testing sees identical IR0605 behavior; the MIR
/// interpreter recurses natively (like the tree-walker), so the same
/// native-stack safety margin applies. A heap-allocated frame stack
/// (raising this) comes with the Phase 5 codegen tier.
pub const MAX_STEPS: u64 = 5_000_000;
pub const MAX_CALL_DEPTH: usize = 512;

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
    /// A function value (Phase 8): function-typed globals/locals/
    /// record fields print as `function` and call by fid.
    Func(usize),
    /// A local slot that was moved out of.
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

/// Creation site of an allocation, for IR0603 notes (mirrors
/// ir-interp's AllocSite).
#[derive(Debug, Clone, Copy)]
struct AllocSite {
    span: Span,
    len_at_creation: Option<usize>,
}

// ---------- display (byte-identical to the tree-walker) ----------

fn show(v: &Value) -> String {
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
        Value::Array(a) => {
            let items: Vec<String> = a.borrow().iter().map(show).collect();
            format!("table: [ {} ]", items.join(", "))
        }
        Value::Record(r) => {
            let items: Vec<String> = r
                .borrow()
                .iter()
                .map(|(k, v)| format!("{k} = {}", show(v)))
                .collect();
            format!("table: {{ {} }}", items.join(", "))
        }
        Value::Func(_) => "function".into(),
        Value::Moved(_) => "<moved>".into(),
    }
}

// ---------- frames ----------

/// One activation: slot values indexed by local id. MIR locals are
/// pre-allocated per function (HIR locals + temps), so a frame is a
/// flat Vec.
struct Frame {
    slots: Vec<Value>,
}

// ---------- the machine ----------

pub struct MirVm<'a> {
    prog: &'a MirProgram,
    #[allow(dead_code)]
    an: &'a Analysis,
    /// The main chunk's EXECUTION view (`lower::main_for_execution`):
    /// its global slots are rewritten to `Place::Global`, so the
    /// chunk addresses the store below exactly like function bodies
    /// do. The analyses ran on the un-rewritten lowering.
    main_fn: MirFn,
    print: RefCell<&'a mut dyn FnMut(&str)>,
    /// The chunk-global store (Phase 8) — the ONE storage for chunk
    /// globals on this tier: the main chunk and every function body
    /// read and write it through `Place::Global(i)`, exactly like the
    /// tree interpreter's globals table.
    globals: RefCell<Vec<Value>>,
    alloc_sites: RefCell<BTreeMap<usize, AllocSite>>,
    steps: Cell<u64>,
    max_steps: u64,
    depth: Cell<usize>,
    /// Call-depth budget; default MAX_CALL_DEPTH (see `run_full`).
    max_depth: usize,
    /// Program arguments (`os.args()`): `ir run f.ir -- a b`.
    args: Vec<String>,
    /// Set by `os.exit(code)`; the sentinel error it returns is
    /// dropped by the runner in favor of [`Outcome::Exit`].
    exit_code: Cell<Option<i32>>,
}

impl<'a> MirVm<'a> {
    pub fn new(
        prog: &'a MirProgram,
        an: &'a Analysis,
        print: &'a mut dyn FnMut(&str),
    ) -> MirVm<'a> {
        let main_fn = crate::lower::main_for_execution(prog);
        MirVm {
            prog,
            an,
            main_fn,
            print: RefCell::new(print),
            globals: RefCell::new(vec![Value::Nil; prog.n_globals]),
            alloc_sites: RefCell::new(BTreeMap::new()),
            steps: Cell::new(0),
            max_steps: MAX_STEPS,
            depth: Cell::new(0),
            max_depth: MAX_CALL_DEPTH,
            args: Vec::new(),
            exit_code: Cell::new(None),
        }
    }

    pub fn with_budget(mut self, budget: u64) -> Self {
        self.max_steps = budget;
        self
    }

    /// Map a run result to an [`Outcome`], honoring a pending
    /// `os.exit(code)` (its sentinel error is dropped).
    fn finish(&self, r: Outcome) -> Outcome {
        if let Some(code) = self.exit_code.get() {
            return Outcome::Exit(code);
        }
        r
    }

    /// Run the top-level chunk.
    pub fn run(&self) -> Outcome {
        let main = self.prog.main;
        match self.exec_fn(main, Vec::new(), Span::dummy()) {
            Ok(_) => Outcome::Ok,
            Err(d) => Outcome::Panic(d),
        }
    }

    // ---- diagnostics (identical text to ir-interp) ----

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

    #[allow(dead_code)]
    fn dropped_panic(&self, dropped_at: Span, use_at: Span, name: &str) -> Diagnostic {
        Diagnostic::error(
            code::USE_AFTER_MOVE,
            format!("`{name}` was dropped and can no longer be used"),
            use_at,
        )
        .label("used here after the drop")
        .secondary(dropped_at, "dropped here")
        .help("values are released by `drop(x)` or at the end of their scope")
    }

    fn overflow_panic(&self, what: &str, expr: String, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::OVERFLOW,
            format!("arithmetic overflow: {expr} does not fit in an int ({what})"),
            span,
        )
        .help("use `math.wrapping_add(...)`-style functions if wrapping is intended (Phase 6)")
    }

    fn div_zero_panic(&self, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::DIVIDE_BY_ZERO,
            "attempt to divide by zero".to_string(),
            span,
        )
        .help("check the divisor first: `if count ~= 0 then ... end`")
    }

    fn bad_op(&self, op: &str, l: &Value, r: &Value, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::BAD_OPERATION,
            format!(
                "`{op}` cannot be applied to {} and {}",
                l.type_name(),
                r.type_name()
            ),
            span,
        )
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

    fn not_a_function(&self, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::NOT_A_FUNCTION,
            "this function could not be resolved".to_string(),
            span,
        )
    }

    fn recursion_panic(&self, name: &str, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::RECURSION_TOO_DEEP,
            format!("`{name}` called itself more than {} times without returning", self.max_depth),
            span,
        )
        .help("look for a missing base case in the recursion")
        .note(format!("nested call depth: {}", self.depth.get()))
    }

    fn budget_panic(&self, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::RECURSION_TOO_DEEP,
            format!(
                "this program ran too long without finishing ({} steps)",
                self.max_steps
            ),
            span,
        )
        .help("check for a loop that never exits")
    }

    fn wrong_argc(&self, name: &str, want: usize, got: usize, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::WRONG_ARG_TYPE,
            format!(
                "`{name}` takes {want} argument{}, but {got} {} given",
                if want == 1 { "" } else { "s" },
                if got == 1 { "was" } else { "were" }
            ),
            span,
        )
    }

    fn unknown_field(&self, v: &Value, field: &str, span: Span) -> Diagnostic {
        Diagnostic::error(
            code::UNKNOWN_FIELD,
            format!("a {} has no field `{field}`", v.type_name()),
            span,
        )
    }

    // ---- allocation-site bookkeeping ----

    fn track(&self, v: &Value, site: AllocSite) {
        let key = match v {
            Value::Array(a) => Rc::as_ptr(a) as usize,
            Value::Record(r) => Rc::as_ptr(r) as usize,
            _ => return,
        };
        self.alloc_sites.borrow_mut().insert(key, site);
    }

    fn site_of(&self, v: &Value) -> Option<AllocSite> {
        let key = match v {
            Value::Array(a) => Rc::as_ptr(a) as usize,
            Value::Record(r) => Rc::as_ptr(r) as usize,
            _ => return None,
        };
        self.alloc_sites.borrow().get(&key).copied()
    }

    // ---- operand evaluation ----

    /// Read an operand. `Move` poisons the source slot (whole
    /// arrays/records only — copy types just clone).
    fn eval_operand(&self, op: &Operand, f: &mut Frame, fn_: &MirFn) -> Result<Value, Diagnostic> {
        match op {
            Operand::Const(c) => Ok(match c {
                Const::Nil => Value::Nil,
                Const::Bool(b) => Value::Bool(*b),
                Const::Int(i) => Value::Int(*i),
                Const::Float(x) => Value::Float(*x),
                Const::Str(s) => Value::Str(Rc::new(s.clone())),
                Const::Func(f) => Value::Func(*f),
            }),
            Operand::Copy(p) => self.read_place(p, f, fn_),
            Operand::Move(p) => {
                let v = self.read_place(p, f, fn_)?;
                if matches!(v, Value::Array(_) | Value::Record(_)) {
                    let span = p
                        .span()
                        .or_else(|| fn_.local_spans.get(p.root()).copied())
                        .unwrap_or_else(Span::dummy);
                    self.write_place(p, Value::Moved(span), f, fn_)?;
                }
                Ok(v)
            }
        }
    }

    /// Read a place (local, global, field, or index). OOB read yields
    /// nil; `xs[0]` read panics; moved cells panic.
    fn read_place(&self, p: &Place, f: &mut Frame, fn_: &MirFn) -> Result<Value, Diagnostic> {
        match p {
            Place::Local(l) => {
                let v = f.slots.get(*l).cloned().unwrap_or(Value::Nil);
                if let Value::Moved(sp) = v {
                    // reading a moved local: IR0382 at the read
                    let name = fn_.local_names.get(*l).cloned().unwrap_or_default();
                    let use_at = fn_
                        .local_spans
                        .get(*l)
                        .copied()
                        .unwrap_or_else(Span::dummy);
                    if name.is_empty() {
                        return Err(self.moved_panic(sp, use_at));
                    }
                    return Err(self.moved_panic(sp, use_at));
                }
                Ok(v)
            }
            Place::Global(i) => {
                let v = self.globals.borrow().get(*i).cloned().unwrap_or(Value::Nil);
                if let Value::Moved(sp) = v {
                    return Err(self.moved_panic(sp, Span::dummy()));
                }
                Ok(v)
            }
            Place::Field { base, field, span } => {
                let b = self.read_place(base, f, fn_)?;
                match b {
                    Value::Record(r) => {
                        let m = r.borrow();
                        match m.get(field) {
                            Some(Value::Moved(sp)) => {
                                Err(self.moved_panic(*sp, *span))
                            }
                            Some(v) => Ok(v.clone()),
                            None => {
                                let d = Diagnostic::error(
                                    code::UNKNOWN_FIELD,
                                    format!("this record has no field `{field}`"),
                                    *span,
                                );
                                Err(d)
                            }
                        }
                    }
                    other => Err(self.unknown_field(&other, field, *span)),
                }
            }
            Place::Index { base, index, span } => {
                let b = self.read_place(base, f, fn_)?;
                let idx = self.read_place(index, f, fn_)?;
                match (b, idx) {
                    (Value::Array(arr), Value::Int(i)) => {
                        let a_ = arr.borrow();
                        if i >= 1 && (i as usize) <= a_.len() {
                            match &a_[(i - 1) as usize] {
                                Value::Moved(sp) => Err(self.moved_panic(*sp, *span)),
                                v => Ok(v.clone()),
                            }
                        } else if i == 0 {
                            let site = self.site_of(&Value::Array(arr.clone()));
                            Err(self.oob_panic(0, a_.len(), *span, site))
                        } else {
                            Ok(Value::Nil) // T? per SPEC §2.5
                        }
                    }
                    (Value::Str(s), Value::Int(i)) => {
                        // 1-based code point, no whole-string collect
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
                            format!(
                                "cannot index a {} with a {}",
                                b.type_name(),
                                idx.type_name()
                            ),
                            *span,
                        );
                        Err(d)
                    }
                }
            }
        }
    }

    /// Write a value into a place. OOB write panics; `len+1` appends.
    fn write_place(
        &self,
        p: &Place,
        v: Value,
        f: &mut Frame,
        fn_: &MirFn,
    ) -> Result<(), Diagnostic> {
        match p {
            Place::Local(l) => {
                if *l >= f.slots.len() {
                    f.slots.resize(*l + 1, Value::Nil);
                }
                f.slots[*l] = v;
                Ok(())
            }
            Place::Global(i) => {
                let mut g = self.globals.borrow_mut();
                if *i >= g.len() {
                    g.resize(*i + 1, Value::Nil);
                }
                g[*i] = v;
                Ok(())
            }
            Place::Field { base, field, span } => {
                let b = self.read_place(base, f, fn_)?;
                match b {
                    Value::Record(r) => {
                        r.borrow_mut().insert(field.clone(), v);
                        Ok(())
                    }
                    other => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!("cannot set field `{field}` on this value"),
                            *span,
                        );
                        let _ = other;
                        Err(d)
                    }
                }
            }
            Place::Index { base, index, span } => {
                let b = self.read_place(base, f, fn_)?;
                let idx = self.read_place(index, f, fn_)?;
                match (b, idx) {
                    (Value::Array(arr), Value::Int(i)) => {
                        let mut a_ = arr.borrow_mut();
                        let n = a_.len();
                        if i == 0 || i as usize > n + 1 {
                            let site = self.site_of(&Value::Array(arr.clone()));
                            return Err(self.oob_panic(i as usize, n, *span, site));
                        }
                        if i as usize == n + 1 {
                            a_.push(v);
                        } else {
                            a_[(i - 1) as usize] = v;
                        }
                        Ok(())
                    }
                    (Value::Record(_), _) => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            "records are indexed by field name, not position".to_string(),
                            *span,
                        )
                        .help("use `.field` for records; `[i]` is for arrays");
                        Err(d)
                    }
                    (b, idx) => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!(
                                "cannot index a {} with a {}",
                                b.type_name(),
                                idx.type_name()
                            ),
                            *span,
                        );
                        Err(d)
                    }
                }
            }
        }
    }

    /// `place = base[index]` with the index as an OPERAND (constant
    /// indexes never become places; they are evaluated here).
    fn read_index(
        &self,
        base: &Place,
        index: &Operand,
        span: Span,
        f: &mut Frame,
        fn_: &MirFn,
    ) -> Result<Value, Diagnostic> {
        let b = self.read_place(base, f, fn_)?;
        let i = self.eval_operand(index, f, fn_)?;
        match (b, i) {
            (Value::Array(arr), Value::Int(i)) => {
                let a_ = arr.borrow();
                if i >= 1 && (i as usize) <= a_.len() {
                    match &a_[(i - 1) as usize] {
                        Value::Moved(sp) => Err(self.moved_panic(*sp, span)),
                        v => Ok(v.clone()),
                    }
                } else if i == 0 {
                    let site = self.site_of(&Value::Array(arr.clone()));
                    Err(self.oob_panic(0, a_.len(), span, site))
                } else {
                    Ok(Value::Nil) // T? per SPEC §2.5
                }
            }
            (Value::Str(s), Value::Int(i)) => {
                // 1-based code point, no whole-string collect
                let cp = s.chars().nth((i - 1).max(0) as usize);
                if i >= 1 && cp.is_some() {
                    Ok(Value::Str(Rc::new(cp.unwrap().to_string())))
                } else {
                    Ok(Value::Nil)
                }
            }
            (b, idx) => {
                let d = Diagnostic::error(
                    code::BAD_OPERATION,
                    format!(
                        "cannot index a {} with a {}",
                        b.type_name(),
                        idx.type_name()
                    ),
                    span,
                );
                Err(d)
            }
        }
    }

    /// `base[index] = value` (append at len+1, OOB panics).
    fn write_index(
        &self,
        base: &Place,
        index: &Operand,
        v: Value,
        span: Span,
        f: &mut Frame,
        fn_: &MirFn,
    ) -> Result<(), Diagnostic> {
        let b = self.read_place(base, f, fn_)?;
        let i = self.eval_operand(index, f, fn_)?;
        match (b, i) {
            (Value::Array(arr), Value::Int(i)) => {
                let mut a_ = arr.borrow_mut();
                let n = a_.len();
                if i == 0 || i as usize > n + 1 {
                    let site = self.site_of(&Value::Array(arr.clone()));
                    return Err(self.oob_panic(i as usize, n, span, site));
                }
                if i as usize == n + 1 {
                    a_.push(v);
                } else {
                    a_[(i - 1) as usize] = v;
                }
                Ok(())
            }
            (Value::Record(_), _) => {
                let d = Diagnostic::error(
                    code::BAD_OPERATION,
                    "records are indexed by field name, not position".to_string(),
                    span,
                )
                .help("use `.field` for records; `[i]` is for arrays");
                Err(d)
            }
            (b, idx) => {
                let d = Diagnostic::error(
                    code::BAD_OPERATION,
                    format!(
                        "cannot index a {} with a {}",
                        b.type_name(),
                        idx.type_name()
                    ),
                    span,
                );
                Err(d)
            }
        }
    }

    // ---- operators (identical semantics to ir-interp) ----

    fn binop(&self, op: ir_parser::BinOp, l: Value, r: Value, span: Span) -> Result<Value, Diagnostic> {
        use ir_parser::BinOp::*;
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
                (l, r) => Err(self.bad_op(op_text(op), &l, &r, span)),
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
                (l, r) => Err(self.bad_op(op_text(op), &l, &r, span)),
            },
            Pow => match (l, r) {
                (Value::Int(a), Value::Int(b)) if b >= 0 && b < 32 => {
                    Ok(Value::Float((a as f64).powi(b as i32)))
                }
                (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a.powi(b as i32))),
                (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a.powf(b))),
                (Value::Int(a), Value::Int(b)) => Ok(Value::Float((a as f64).powf(b as f64))),
                (l, r) => Err(self.bad_op(op_text(op), &l, &r, span)),
            },
            Concat => match (l, r) {
                (Value::Str(a), Value::Str(b)) => {
                    let mut s = String::with_capacity(a.len() + b.len());
                    s.push_str(&a);
                    s.push_str(&b);
                    Ok(Value::Str(Rc::new(s)))
                }
                (l, r) => Err(self.bad_op("..", &l, &r, span)),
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
                let ord = ord.ok_or_else(|| self.bad_op(op_text(op), &l, &r, span))?;
                use std::cmp::Ordering::*;
                let b = match op {
                    Lt => ord == Less,
                    Gt => ord == Greater,
                    Le => ord != Greater,
                    Ge => ord != Less,
                    _ => unreachable!(),
                };
                Ok(Value::Bool(b))
            }
            And | Or => unreachable!("short-circuit lowered to control flow"),
        }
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

    // ---- calls ----

    fn exec_fn(&self, fid: usize, argv: Vec<Value>, call_span: Span) -> Result<Value, Diagnostic> {
        if fid == usize::MAX || fid >= self.prog.funcs.len() {
            return Err(self.not_a_function(call_span));
        }
        if self.depth.get() >= self.max_depth {
            let name = if fid < self.prog.funcs.len() {
                self.prog.funcs[fid].name.clone()
            } else {
                "this function".into()
            };
            return Err(self.recursion_panic(&name, call_span));
        }
        // the main chunk runs from its EXECUTION view (global slots as
        // Place::Global — see lower::main_for_execution)
        let fn_: &MirFn = if fid == self.prog.main {
            &self.main_fn
        } else {
            &self.prog.funcs[fid]
        };
        let mut frame = Frame {
            slots: vec![Value::Nil; fn_.local_names.len()],
        };
        for (i, &p) in fn_.params.iter().enumerate() {
            frame.slots[p] = argv.get(i).cloned().unwrap_or(Value::Nil);
        }

        self.depth.set(self.depth.get() + 1);
        let r = self.exec_blocks(fn_, &mut frame, call_span);
        self.depth.set(self.depth.get() - 1);
        r
    }

    /// Walk the CFG from block 0.
    fn exec_blocks(
        &self,
        fn_: &MirFn,
        f: &mut Frame,
        call_span: Span,
    ) -> Result<Value, Diagnostic> {
        let mut cur: usize = 0;
        loop {
            self.steps.set(self.steps.get() + 1);
            if self.steps.get() > self.max_steps {
                return Err(self.budget_panic(call_span));
            }
            let blk = &fn_.blocks[cur];
            for s in &blk.stmts {
                self.exec_stmt(s, f, fn_)?;
            }
            match &blk.term {
                Term::Goto(b) => cur = *b,
                Term::Branch { cond, then_blk, else_blk, .. } => {
                    let c = self.eval_operand(cond, f, fn_)?;
                    cur = if c.truthy() { *then_blk } else { *else_blk };
                }
                Term::Return(v, _) => {
                    let rv = match v {
                        Some(op) => self.eval_operand(op, f, fn_)?,
                        None => Value::Nil,
                    };
                    return Ok(rv);
                }
                Term::Abort(msg, span) => {
                    let d = Diagnostic::error(
                        code::BAD_OPERATION,
                        msg.clone(),
                        *span,
                    );
                    return Err(d);
                }
            }
        }
    }

    // ---- statements ----

    fn exec_stmt(&self, s: &Stmt, f: &mut Frame, fn_: &MirFn) -> Result<(), Diagnostic> {
        match s {
            Stmt::Assign { place, value, .. } => {
                let v = self.eval_operand(value, f, fn_)?;
                self.write_place(place, v, f, fn_)?;
            }
            Stmt::GetField { place, base, field, span } => {
                let b = self.read_place(base, f, fn_)?;
                match b {
                    Value::Record(r) => {
                        let m = r.borrow();
                        match m.get(field) {
                            Some(Value::Moved(sp)) => return Err(self.moved_panic(*sp, *span)),
                            Some(v) => {
                                let v = v.clone();
                                drop(m);
                                self.write_place(place, v, f, fn_)?;
                            }
                            None => {
                                let d = Diagnostic::error(
                                    code::UNKNOWN_FIELD,
                                    format!("this record has no field `{field}`"),
                                    *span,
                                );
                                return Err(d);
                            }
                        }
                    }
                    other => return Err(self.unknown_field(&other, field, *span)),
                }
            }
            Stmt::GetIndex { place, base, index, span } => {
                let v = self.read_index(base, index, *span, f, fn_)?;
                self.write_place(place, v, f, fn_)?;
            }
            Stmt::SetField { base, field, value, span } => {
                let v = self.eval_operand(value, f, fn_)?;
                let b = self.read_place(base, f, fn_)?;
                match b {
                    Value::Record(r) => {
                        r.borrow_mut().insert(field.clone(), v);
                    }
                    other => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!("cannot set field `{field}` on this value"),
                            *span,
                        );
                        let _ = other;
                        return Err(d);
                    }
                }
            }
            Stmt::SetIndex { base, index, value, span } => {
                let v = self.eval_operand(value, f, fn_)?;
                self.write_index(base, index, v, *span, f, fn_)?;
            }
            Stmt::Bin { place, op, lhs, rhs, span } => {
                let l = self.eval_operand(lhs, f, fn_)?;
                let r = self.eval_operand(rhs, f, fn_)?;
                let v = self.binop(*op, l, r, *span)?;
                self.write_place(place, v, f, fn_)?;
            }
            Stmt::Un { place, op, operand, span } => {
                let v = self.eval_operand(operand, f, fn_)?;
                let out = match (op, v) {
                    (ir_parser::UnOp::Neg, Value::Int(i)) => i
                        .checked_neg()
                        .map(Value::Int)
                        .ok_or_else(|| self.overflow_panic("negation", i.to_string(), *span))?,
                    (ir_parser::UnOp::Neg, Value::Float(x)) => Value::Float(-x),
                    (ir_parser::UnOp::Not, v) => Value::Bool(!v.truthy()),
                    (ir_parser::UnOp::Len, Value::Str(s)) => {
                        Value::Int(s.chars().count() as i64)
                    }
                    (ir_parser::UnOp::Len, Value::Array(a)) => {
                        Value::Int(a.borrow().len() as i64)
                    }
                    (op, v) => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!(
                                "`{}` cannot be applied to a {}",
                                if *op == ir_parser::UnOp::Neg { "-" } else { "not" },
                                v.type_name()
                            ),
                            *span,
                        );
                        return Err(d);
                    }
                };
                self.write_place(place, out, f, fn_)?;
            }
            Stmt::Concat { place, lhs, rhs, span } => {
                let l = self.eval_operand(lhs, f, fn_)?;
                let r = self.eval_operand(rhs, f, fn_)?;
                let v = self.binop(ir_parser::BinOp::Concat, l, r, *span)?;
                self.write_place(place, v, f, fn_)?;
            }
            Stmt::Cmp { place, op, lhs, rhs, span } => {
                let l = self.eval_operand(lhs, f, fn_)?;
                let r = self.eval_operand(rhs, f, fn_)?;
                let v = self.binop(*op, l, r, *span)?;
                self.write_place(place, v, f, fn_)?;
            }
            Stmt::DeepCopy { place, base, span } => {
                let v = self.eval_operand(base, f, fn_)?;
                let _ = span;
                self.write_place(place, deep_copy(&v), f, fn_)?;
            }
            Stmt::Array { place, items, span } => {
                let mut vals = Vec::with_capacity(items.len());
                for o in items {
                    vals.push(self.eval_operand(o, f, fn_)?);
                }
                let arr = Value::Array(Rc::new(RefCell::new(vals)));
                self.track(&arr, AllocSite { span: *span, len_at_creation: Some(items.len()) });
                self.write_place(place, arr, f, fn_)?;
            }
            Stmt::Record { place, fields, span } => {
                let mut m = BTreeMap::new();
                for (k, o) in fields {
                    m.insert(k.clone(), self.eval_operand(o, f, fn_)?);
                }
                let rec = Value::Record(Rc::new(RefCell::new(m)));
                self.track(&rec, AllocSite { span: *span, len_at_creation: Some(fields.len()) });
                self.write_place(place, rec, f, fn_)?;
            }
            Stmt::Len { place, operand, span } => {
                let v = self.eval_operand(operand, f, fn_)?;
                let out = match v {
                    Value::Str(s) => Value::Int(s.chars().count() as i64),
                    Value::Array(a) => Value::Int(a.borrow().len() as i64),
                    v => {
                        let d = Diagnostic::error(
                            code::BAD_OPERATION,
                            format!("`#` cannot be applied to a {}", v.type_name()),
                            *span,
                        );
                        return Err(d);
                    }
                };
                self.write_place(place, out, f, fn_)?;
            }
            Stmt::Drop(p, span) => {
                // Release the value. A later read of this local is
                // IR0382 with the drop site (elaborated drops make
                // use-after-drop observable).
                let name = fn_.local_names.get(p.root()).cloned().unwrap_or_default();
                match p {
                    Place::Local(l) => {
                        let old = f.slots.get(*l).cloned().unwrap_or(Value::Nil);
                        if matches!(old, Value::Moved(_)) {
                            // double drop: nothing to release
                        }
                        f.slots[*l] = Value::Moved(*span);
                        let _ = name;
                    }
                    Place::Global(i) => {
                        let mut g = self.globals.borrow_mut();
                        if let Some(slot) = g.get_mut(*i) {
                            *slot = Value::Moved(*span);
                        }
                    }
                    Place::Field { base, field, .. } => {
                        let b = self.read_place(base, f, fn_)?;
                        if let Value::Record(r) = b {
                            r.borrow_mut().insert(field.clone(), Value::Moved(*span));
                        }
                    }
                    Place::Index { base, index, .. } => {
                        let b = self.read_place(base, f, fn_)?;
                        let i = self.read_place(index, f, fn_)?;
                        if let (Value::Array(a), Value::Int(i)) = (b, i) {
                            let mut a_ = a.borrow_mut();
                            if i >= 1 && (i as usize) <= a_.len() {
                                a_[(i - 1) as usize] = Value::Moved(*span);
                            }
                        }
                    }
                }
            }
            Stmt::Call { place, callee, args, span } => {
                let mut argv = Vec::with_capacity(args.len());
                for a in args {
                    argv.push(self.eval_operand(a, f, fn_)?);
                }
                let v = self.call(callee, argv, *span, fn_)?;
                self.write_place(place, v, f, fn_)?;
            }
            Stmt::Use(o, _) => {
                // value discarded; evaluate for side effects (moves!)
                self.eval_operand(o, f, fn_)?;
            }
        }
        Ok(())
    }

    fn call(
        &self,
        callee: &Callee,
        argv: Vec<Value>,
        span: Span,
        _fn_: &MirFn,
    ) -> Result<Value, Diagnostic> {
        match callee {
            Callee::Func(fid) => {
                // arity check like the tree-walker
                if *fid != usize::MAX && *fid < self.prog.funcs.len() {
                    let want = self.prog.funcs[*fid].params.len();
                    if argv.len() != want {
                        let name = self.prog.funcs[*fid].name.clone();
                        return Err(self.wrong_argc(&name, want, argv.len(), span));
                    }
                }
                self.exec_fn(*fid, argv, span)
            }
            Callee::Builtin(b) => self.call_builtin(*b, argv, span),
            Callee::Std(f) => self.call_std(*f, argv, span),
        }
    }

    fn call_std(&self, f: ir_hir::StdFn, argv: Vec<Value>, span: Span) -> Result<Value, Diagnostic> {
        // os.exit never returns: record the code and unwind with a
        // sentinel error; the runner turns it into Outcome::Exit and
        // the driver flushes + exits. Without this, buffered print
        // lines would be lost (process::exit inside the VM would skip
        // the line forwarding).
        if matches!(f, ir_hir::StdFn::OsExit) {
            let code = match argv.first() {
                Some(Value::Int(i)) => *i as i32,
                _ => {
                    return Err(Diagnostic::error(
                        ir_diag::code::BAD_OPERATION,
                        "os.exit: the exit code must be an int".to_string(),
                        span,
                    ))
                }
            };
            self.exit_code.set(Some(code));
            return Err(Diagnostic::error(
                ir_diag::code::BAD_OPERATION,
                "os.exit".to_string(),
                Span::dummy(),
            ));
        }
        // os.args is host state: the arguments the driver passed
        // after `--` (native binaries read their own argv[1..]).
        if matches!(f, ir_hir::StdFn::OsArgs) {
            let items: Vec<Value> = self
                .args
                .iter()
                .map(|a| Value::Str(std::rc::Rc::new(a.clone())))
                .collect();
            return Ok(Value::Array(std::rc::Rc::new(std::cell::RefCell::new(
                items,
            ))));
        }
        // table.map/filter are higher-order: call back into Iridium
        // functions (Phase 8) — same element-at-a-time semantics as
        // the tree-walker's call_hof.
        if matches!(f, ir_hir::StdFn::TableMap | ir_hir::StdFn::TableFilter) {
            let name = f.full_name();
            let arr = match argv.first() {
                Some(Value::Array(a)) => a.clone(),
                _ => {
                    return Err(Diagnostic::error(
                        ir_diag::code::BAD_OPERATION,
                        format!("{name}: the first argument must be an array"),
                        span,
                    ))
                }
            };
            let fid = match argv.get(1) {
                Some(Value::Func(fid)) => *fid,
                _ => {
                    return Err(Diagnostic::error(
                        ir_diag::code::BAD_OPERATION,
                        format!("{name}: the second argument must be a function"),
                        span,
                    ))
                }
            };
            let items = arr.borrow().clone();
            let mut out: Vec<Value> = Vec::new();
            for v in items {
                let keep = v.clone();
                let r = self.exec_fn(fid, vec![v], span)?;
                match f {
                    ir_hir::StdFn::TableFilter => {
                        if r.truthy() {
                            out.push(keep);
                        }
                    }
                    _ => out.push(r),
                }
            }
            return Ok(Value::Array(Rc::new(RefCell::new(out))));
        }
        stdexec::call_std(&MirHost, f, &argv).map_err(|msg| {
            Diagnostic::error(
                ir_diag::code::BAD_OPERATION,
                format!("{}: {}", f.full_name(), msg),
                span,
            )
        })
    }

    fn call_builtin(&self, b: Builtin, argv: Vec<Value>, span: Span) -> Result<Value, Diagnostic> {
        match b {
            Builtin::Print => {
                let line = argv.iter().map(show).collect::<Vec<_>>().join("\t");
                (self.print.borrow_mut())(&line);
                Ok(Value::Nil)
            }
            Builtin::ToString => {
                let v = argv.first().cloned().unwrap_or(Value::Nil);
                Ok(Value::Str(Rc::new(show(&v))))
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
                    return Ok(match v {
                        Value::Str(s) => {
                            match ir_hir::stdexec::parse_int_radix(&s, base) {
                                Some(i) => Value::Int(i),
                                None => Value::Nil,
                            }
                        }
                        _ => Value::Nil,
                    });
                }
                Ok(match v {
                    Value::Int(i) => Value::Int(i),
                    Value::Float(f) => Value::Float(f),
                    Value::Str(s) => {
                        // strings parse to a float (SPEC §2.4): the
                        // declared float? is true on every path
                        let t = s.trim();
                        match t.parse::<f64>() {
                            Ok(f) => Value::Float(f),
                            Err(_) => Value::Nil,
                        }
                    }
                    _ => Value::Nil,
                })
            }
            Builtin::Copy => {
                let v = argv.first().cloned().unwrap_or(Value::Nil);
                Ok(deep_copy(&v))
            }
            Builtin::TypeOf => {
                let v = argv.first().cloned().unwrap_or(Value::Nil);
                let t = match v {
                    Value::Nil => "nil",
                    Value::Bool(_) => "bool",
                    Value::Int(_) => "int",
                    Value::Float(_) => "float",
                    Value::Str(_) => "string",
                    Value::Array(_) => "array",
                    Value::Record(_) => "record",
                    Value::Func(_) => "function",
                    Value::Moved(_) => "moved",
                };
                Ok(Value::Str(Rc::new(t.to_string())))
            }
            Builtin::Iter => {
                // ipairs as a value: not callable directly (matches
                // the tree-walker, which only accepts it in for-in)
                let d = Diagnostic::error(
                    code::BAD_OPERATION,
                    "ipairs is only valid in `for ... in`".to_string(),
                    span,
                );
                Err(d)
            }
        }
    }
}

/// Native stack for the interpreter thread. The call-depth budget is
/// 512 (matching the tree-walker's semantics); debug-build frames are
/// heavy enough that a default 2-8MB thread stack cannot hold 512
/// Iridium frames, so execution happens on a dedicated thread with a
/// large stack. The budget still aborts deep recursion with IR0605
/// before the native stack is at risk.
const NATIVE_STACK: usize = 256 * 1024 * 1024;

/// Run a program end-to-end (helper mirroring `ir_interp::run`).
/// Executes on a dedicated large-stack thread (see [`NATIVE_STACK`]).
/// The print callback must be `Send`: it is moved into the
/// interpreter thread and called per line (see [`run_full`]).
pub fn run(
    prog: &MirProgram,
    an: &Analysis,
    print: &mut (dyn FnMut(&str) + Send),
) -> Outcome {
    run_with_budget(prog, an, MAX_STEPS, print)
}

/// Like [`run`] with the program arguments for `os.args()`
/// (`ir run FILE.ir -- a b` passes `["a", "b"]`).
pub fn run_with_args(
    prog: &MirProgram,
    an: &Analysis,
    args: &[String],
    print: &mut (dyn FnMut(&str) + Send),
) -> Outcome {
    run_full(prog, an, args, MAX_STEPS, MAX_CALL_DEPTH, print)
}

/// Fully configured run: program arguments plus the resource budgets
/// (`ir run --max-steps N --max-depth N --backend=mir`).
///
/// Print lines STREAM per line across the thread boundary: the
/// `Send` callback is moved into the interpreter thread and invoked
/// as each line is produced. Until Stage 5 this runner buffered all
/// lines in a Vec and forwarded them after the run — harmless while
/// nothing else wrote to the process stdio mid-run, but wrong the
/// moment something can: `io.stderr` writes immediately, and an
/// `os.run` child inherits stdio and writes while the parent is
/// still executing. Buffered prints would land AFTER that output on
/// this tier, reordered against the tree and native tiers.
/// Per-line streaming makes all three agree.
pub fn run_full(
    prog: &MirProgram,
    an: &Analysis,
    args: &[String],
    max_steps: u64,
    max_depth: usize,
    print: &mut (dyn FnMut(&str) + Send),
) -> Outcome {
    run_on_thread(prog, an, args.to_vec(), max_steps, max_depth, print)
}

/// Budgeted variant for tests/fuzzing. Print lines stream per line
/// (see [`run_full`]).
pub fn run_with_budget(
    prog: &MirProgram,
    an: &Analysis,
    budget: u64,
    print: &mut (dyn FnMut(&str) + Send),
) -> Outcome {
    run_on_thread(prog, an, Vec::new(), budget, MAX_CALL_DEPTH, print)
}

/// The shared runner body: execute on a [`NATIVE_STACK`] thread,
/// streaming each print line through `print` as it is produced.
fn run_on_thread(
    prog: &MirProgram,
    an: &Analysis,
    args: Vec<String>,
    max_steps: u64,
    max_depth: usize,
    print: &mut (dyn FnMut(&str) + Send),
) -> Outcome {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .stack_size(NATIVE_STACK)
            .spawn_scoped(scope, move || {
                let mut vm = MirVm::new(prog, an, print);
                vm.args = args;
                vm.max_steps = max_steps;
                vm.max_depth = max_depth;
                vm.finish(vm.run())
            })
            .expect("spawn interpreter thread");
        handle.join().expect("interpreter thread panicked")
    })
}

fn op_text(op: ir_parser::BinOp) -> &'static str {
    use ir_parser::BinOp::*;
    match op {
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        IntDiv => "//",
        Mod => "%",
        Pow => "^",
        Concat => "..",
        Eq => "==",
        Ne => "~=",
        Lt => "<",
        Gt => ">",
        Le => "<=",
        Ge => ">=",
        And => "and",
        Or => "or",
    }
}

/// StdHost adapter for the MIR interpreter's Value.
struct MirHost;

impl StdHost for MirHost {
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
                // stable insertion sort through the shared total order
                for i in 1..xs.len() {
                    let mut j = i;
                    while j > 0 && std_cmp_vals(&MirHost, &xs[j - 1], &xs[j])? == std::cmp::Ordering::Greater {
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
        show(v)
    }
    fn val_eq(&self, a: &Value, b: &Value) -> bool {
        deep_eq(a, b)
    }
}

/// Deep structural equality (records/arrays by content, like `==`).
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
