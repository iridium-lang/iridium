//! HIR -> MIR lowering, with drop elaboration.
//!
//! Shape decisions (matching docs/MEMORY_MODEL.md §3.2):
//!
//! - Expressions flatten into single-def temps (`t0`, `t1`, ...). A
//!   bare variable used by value lowers to `Copy(place)` if the HIR
//!   type is copy, else `Move(place)` — so the partial-move analysis
//!   sees the move exactly where the source says it happens.
//! - `x = e` lowers to `e -> temp; x = move temp` — moves on
//!   assignment RHS are explicit operands.
//! - Structured control flow becomes blocks:
//!   - `if` -> diamond (cond, then, else, join)
//!   - `while` -> header (cond branch) / body / exit
//!   - `repeat` -> body / cond / exit
//!   - numeric `for` -> init / header (cond+branch) / body(+step) / exit
//!   - iterator `for` over `ipairs(xs)` -> init snapshot + header with
//!     counter + body + increment, and the **iterated place is
//!     recorded** on the loop blocks so IR0502 can see mutations of it.
//! - **Drop elaboration**: at the end of every block that leaves a
//!   scope (loop exit, function return), and at explicit `drop(x)`,
//!   `Drop(place)` statements are inserted for locals declared in that
//!   scope that still own a value. Locals are per-function and
//!   unconditionally killed at `Return`, so the interesting drops are
//!   loop-body locals (re-dropped each iteration) and explicit drops.
//!   Later phases (MIR interpreter, Phase 4) execute these; here they
//!   are what makes "use after drop" checkable.

use crate::{Block, BlockId, Callee, Const, MirFn, Operand, Place, Stmt, Term};
use ir_hir::{Analysis, Builtin, Mode, Res, Ty};
use ir_parser::ast::Name;
use ir_parser::{ast as a, BinOp, UnOp};
use ir_span::Span;
use std::collections::BTreeMap;

/// The whole lowered program.
#[derive(Debug, Clone)]
pub struct MirProgram {
    pub funcs: Vec<MirFn>,
    /// Function id -> MIR function index (identical order, but main is
    /// appended last as `funcs[len]`).
    pub main: usize,
    /// Number of chunk globals (the main chunk's slots 0..N).
    /// Function bodies address them as `Place::Global(i)`; the main
    /// chunk's execution view (see [`main_for_execution`]) rewrites
    /// its own global slots to `Global` places too, so every tier
    /// addresses the one runtime store. Phase 8.
    pub n_globals: usize,
}

/// The main chunk's EXECUTION view: a copy of the lowered chunk in
/// which every `Place::Local(i)` with `i < n_globals` is rewritten to
/// `Place::Global(i)`, recursively through field/index projections
/// and copy/move operands.
///
/// Why a rewrite instead of lowering globals as `Global` places from
/// the start: the MIR analyses (partial moves, borrow conflicts,
/// iterator invalidation, drop elaboration, definite init) reason
/// about the chunk's globals as its `Local` slots — the lowering
/// keeps that shape, the analyses run on it, and only the executors
/// (the MIR interpreter and the native backend) swap in this view.
/// `--emit=mir` prints the un-rewritten program.
///
/// This closes a three-tier divergence: main-chunk writes used to
/// live in main's frame slots and were *mirrored* into the global
/// store (one direction only), so a function mutating a global was
/// invisible to the chunk and vice versa, and a move out of a global
/// poisoned the slot but not the store — while the tree interpreter
/// has always treated the globals table as the single source of
/// truth. After the rewrite all three tiers do exactly that.
pub fn main_for_execution(prog: &MirProgram) -> MirFn {
    let mut f = prog.funcs[prog.main].clone();
    let n = prog.n_globals;
    for blk in f.blocks.iter_mut() {
        for s in blk.stmts.iter_mut() {
            rewrite_stmt_places(s, n);
        }
        match &mut blk.term {
            Term::Branch { cond, .. } => rewrite_operand(cond, n),
            Term::Return(Some(v), _) => rewrite_operand(v, n),
            Term::Goto(..) | Term::Return(None, _) | Term::Abort(..) => {}
        }
    }
    f
}

/// Rewrite one statement's places (write targets, read bases,
/// operands). The match is exhaustive so a future `Stmt` variant
/// fails the build until it is taught to the execution view.
fn rewrite_stmt_places(s: &mut Stmt, n_globals: usize) {
    match s {
        Stmt::Assign { place, value, .. } => {
            rewrite_place(place, n_globals);
            rewrite_operand(value, n_globals);
        }
        Stmt::GetField { place, base, .. } => {
            rewrite_place(place, n_globals);
            rewrite_place(base, n_globals);
        }
        Stmt::GetIndex { place, base, index, .. } => {
            rewrite_place(place, n_globals);
            rewrite_place(base, n_globals);
            rewrite_operand(index, n_globals);
        }
        Stmt::SetField { base, value, .. } => {
            rewrite_place(base, n_globals);
            rewrite_operand(value, n_globals);
        }
        Stmt::SetIndex { base, index, value, .. } => {
            rewrite_place(base, n_globals);
            rewrite_operand(index, n_globals);
            rewrite_operand(value, n_globals);
        }
        Stmt::Bin { place, lhs, rhs, .. }
        | Stmt::Concat { place, lhs, rhs, .. }
        | Stmt::Cmp { place, lhs, rhs, .. } => {
            rewrite_place(place, n_globals);
            rewrite_operand(lhs, n_globals);
            rewrite_operand(rhs, n_globals);
        }
        Stmt::Un { place, operand, .. } | Stmt::Len { place, operand, .. } => {
            rewrite_place(place, n_globals);
            rewrite_operand(operand, n_globals);
        }
        Stmt::DeepCopy { place, base, .. } => {
            rewrite_place(place, n_globals);
            rewrite_operand(base, n_globals);
        }
        Stmt::Array { place, items, .. } => {
            rewrite_place(place, n_globals);
            for o in items.iter_mut() {
                rewrite_operand(o, n_globals);
            }
        }
        Stmt::Record { place, fields, .. } => {
            rewrite_place(place, n_globals);
            for (_, o) in fields.iter_mut() {
                rewrite_operand(o, n_globals);
            }
        }
        Stmt::Drop(p, _) => rewrite_place(p, n_globals),
        Stmt::Call { place, args, .. } => {
            rewrite_place(place, n_globals);
            for o in args.iter_mut() {
                rewrite_operand(o, n_globals);
            }
        }
        Stmt::Use(o, _) => rewrite_operand(o, n_globals),
    }
}

fn rewrite_place(p: &mut Place, n_globals: usize) {
    match p {
        Place::Local(l) if *l < n_globals => *p = Place::Global(*l),
        Place::Local(_) => {}
        Place::Global(_) => {}
        Place::Field { base, .. } => rewrite_place(base, n_globals),
        Place::Index { base, index, .. } => {
            rewrite_place(base, n_globals);
            rewrite_place(index, n_globals);
        }
    }
}

fn rewrite_operand(o: &mut Operand, n_globals: usize) {
    match o {
        Operand::Copy(p) | Operand::Move(p) => rewrite_place(p, n_globals),
        Operand::Const(_) => {}
    }
}

/// Lower every function plus the top-level chunk. Panics are turned
/// into IR0900 ICE diagnostics by the caller if lowering itself fails;
/// lowering assumes the HIR is error-free (checked before).
pub fn lower_program(an: &Analysis) -> MirProgram {
    let mut funcs = Vec::new();
    for (fid, f) in an.program.funcs.iter().enumerate() {
        funcs.push(lower_fn(
            an,
            &f.name,
            &f.locals,
            &f.params,
            &f.body,
            &format!("{fid}"),
        ));
    }
    // main chunk: globals act as locals
    let main = lower_chunk(an);
    let main_idx = funcs.len();
    funcs.push(main);
    MirProgram { funcs, main: main_idx, n_globals: an.program.globals.len() }
}

/// Map from an AST span key to the resolution — same keying the
/// interpreter uses.
fn res_of(an: &Analysis, span: Span) -> Option<Res> {
    an.resolutions.get(&span.key()).cloned()
}

fn ty_of(an: &Analysis, span: Span) -> Ty {
    an.types.get(&span.key()).cloned().unwrap_or(Ty::Unknown)
}

/// A local-slot allocator: source locals get stable ids, temps get
/// fresh ones after.
struct Slots {
    names: Vec<String>,
    spans: Vec<Span>,
    owning: Vec<bool>,
    /// Phase 5: the static type of each slot (from HIR for named
    /// bindings, from the lowered expression for temps). The native
    /// backend uses this to keep int/float/bool slots unboxed; the
    /// interpreter ignores it.
    tys: Vec<ir_hir::Ty>,
    /// span-key -> local id, for named bindings
    by_decl: BTreeMap<ir_span::SpanKey, usize>,
    next_temp: usize,
}

impl Slots {
    fn new() -> Slots {
        Slots {
            names: Vec::new(),
            spans: Vec::new(),
            owning: Vec::new(),
            tys: Vec::new(),
            by_decl: BTreeMap::new(),
            next_temp: 0,
        }
    }

    /// Declare a source-named slot (params and locals). Re-declaring
    /// the same span reuses the slot (analysis rounds may re-record).
    fn named(&mut self, name: &str, span: Span, owning: bool, ty: ir_hir::Ty) -> usize {
        let key = span.key();
        if let Some(&i) = self.by_decl.get(&key) {
            return i;
        }
        let id = self.names.len();
        self.names.push(name.to_string());
        self.spans.push(span);
        self.owning.push(owning);
        self.tys.push(ty);
        self.by_decl.insert(key, id);
        id
    }

    fn temp(&mut self, ty: ir_hir::Ty) -> usize {
        let id = self.names.len();
        self.names.push(format!("t{id}"));
        self.spans.push(Span::dummy());
        self.owning.push(false);
        self.tys.push(ty);
        self.next_temp += 1;
        id
    }
}

/// Lower one function body. `fn_tag` disambiguates names in dumps.
fn lower_fn(
    an: &Analysis,
    name: &str,
    locals: &[ir_hir::LocalInfo],
    params: &[ir_hir::LocalIdx],
    body: &a::Block,
    fn_tag: &str,
) -> MirFn {
    let _ = fn_tag;
    let mut slots = Slots::new();
    // Allocate ALL HIR locals first, in HIR order, so that a slot id
    // ALWAYS equals the HIR local index: `Res::Local(_, idx)` then
    // maps directly to the right MIR place. Params come first in the
    // HIR table too (they do — the analysis pushes them in order).
    for info in locals {
        slots.named(&info.name, info.span, info.ty.is_owning(), info.ty.clone());
    }
    // Temp ids continue after the last HIR local.
    let param_ids: Vec<usize> = params.to_vec();
    let mut b = Builder::new(an, slots, name.to_string(), param_ids);
    b.block(body, ROOT);
    b.finish()
}

/// The top-level chunk: globals are its locals (the analyses reason
/// about them as `Local` slots). For EXECUTION, the executors swap in
/// [`main_for_execution`]'s view, where those slots become
/// `Place::Global` — the runtime global store — exactly how function
/// bodies address them. No prologue is needed: the chunk's own
/// assignments initialize the store through the same places.
fn lower_chunk(an: &Analysis) -> MirFn {
    let mut slots = Slots::new();
    let mut param_ids: Vec<usize> = Vec::new();
    for g in &an.program.globals {
        slots.named(&g.name, g.span, g.ty.is_owning(), g.ty.clone());
    }
    let _ = &mut param_ids;
    let mut b = Builder::new_main(an, slots, "main".to_string(), Vec::new());
    b.block(&an.program.main, ROOT);
    b.finish()
}

/// Lexical scope id inside a function body (for drop elaboration).
type ScopeId = usize;

const ROOT: ScopeId = 0;

struct Builder<'a> {
    an: &'a Analysis,
    slots: Slots,
    fname: String,
    params: Vec<usize>,
    /// True while lowering the top-level chunk: global resolutions
    /// map to plain `Local` slots there (main's slots 0..N ARE the
    /// globals). Function bodies use `Place::Global` instead.
    is_main: bool,
    blocks: Vec<Block>,
    /// Current block being filled.
    cur: Vec<Stmt>,
    cur_id: BlockId,
    /// Declared bindings per lexical scope: (scope -> Vec<(local id,
    /// owning, span)>), for scope-exit drops.
    scopes: Vec<Vec<(usize, bool, Span)>>,
    /// Stack of (scope id) currently open.
    scope_stack: Vec<ScopeId>,
    /// Blocks that already have a terminator (break/continue/return
    /// sealed them mid-construction). Emitting after a seal goes into
    /// a fresh continuation block so the sealed term is never
    /// overwritten.
    sealed: std::collections::BTreeSet<BlockId>,
    /// Loop context stack: (continue target, break target, iterated
    /// place root for IR0502, loop scope ids).
    loops: Vec<LoopCx>,
    /// All places that name a local, used by analysis (span -> slot).
    #[allow(dead_code)]
    break_blks: Vec<BlockId>,
    #[allow(dead_code)]
    cont_blks: Vec<BlockId>,
    /// Callee fid of the call currently being lowered (for param-mode
    /// aware argument lowering).
    pending_callee: Option<usize>,
}

struct LoopCx {
    /// Block to jump to on `continue`.
    cont: BlockId,
    /// Block to jump to on `break`.
    brk: BlockId,
    /// Root local of the iterated table, if this is an iterator loop.
    #[allow(dead_code)]
    iterated: Option<usize>,
    /// The loop body's scope (for re-dropping body locals).
    body_scope: ScopeId,
}

impl<'a> Builder<'a> {
    fn new(an: &'a Analysis, slots: Slots, fname: String, params: Vec<usize>) -> Builder<'a> {
        // the entry block (bb0) is allocated immediately so that
        // every later new_block() id is > 0 and cur_id==0 is always
        // the entry while it is open
        let entry = Block {
            id: 0,
            stmts: Vec::new(),
            term: Term::Goto(0), // placeholder, replaced by finish()
        };
        Builder {
            an,
            slots,
            fname,
            params,
            is_main: false,
            blocks: vec![entry],
            cur: Vec::new(),
            cur_id: 0,
            scopes: vec![Vec::new()],
            scope_stack: vec![ROOT],
            loops: Vec::new(),
            break_blks: Vec::new(),
            cont_blks: Vec::new(),
            sealed: std::collections::BTreeSet::new(),
            pending_callee: None,
        }
    }

    /// The main chunk's builder: global references stay direct slots.
    fn new_main(an: &'a Analysis, slots: Slots, fname: String, params: Vec<usize>) -> Builder<'a> {
        let mut b = Builder::new(an, slots, fname, params);
        b.is_main = true;
        b
    }

    fn push_stmt(&mut self, s: Stmt) {
        self.continue_after_seal();
        self.cur.push(s);
    }

    /// Allocate a new (empty) block id. Placeholder blocks are pushed
    /// immediately so block id == index in `self.blocks`.
    fn new_block(&mut self) -> BlockId {
        let id = self.blocks.len();
        self.blocks.push(Block {
            id,
            stmts: Vec::new(),
            term: Term::Goto(id), // placeholder term, replaced by seal_into
        });
        id
    }

    /// Seal the CURRENT open statements into block `id` with `term`.
    fn seal_into(&mut self, id: BlockId, term: Term) {
        let stmts = std::mem::take(&mut self.cur);
        self.blocks[id] = Block { id, stmts, term };
        self.sealed.insert(id);
    }

    /// After a mid-block seal (break/continue/return), continue
    /// emitting into a fresh block: the sealed block is already
    /// terminated, so nothing more may be appended to it.
    fn continue_after_seal(&mut self) {
        if self.sealed.contains(&self.cur_id) {
            let nb = self.new_block();
            self.switch_to(nb);
        }
    }

    /// Finish a loop: seal its exit block as a fall-through into a
    /// fresh continuation block and make that the current block. The
    /// exit block otherwise risks keeping its placeholder self-loop
    /// terminator when the loop is the last statement of an arm (its
    /// real continuation — a join or enclosing loop step — is only
    /// known by whoever seals the *continuation*).
    fn loop_exit_to(&mut self, exit: BlockId) {
        let cont = self.new_block();
        self.seal_into(exit, Term::Goto(cont));
        self.switch_to(cont);
    }

    /// Seal the current block: entry (id 0) or the block started by
    /// `switch_to`. Returns the sealed id.
    fn seal(&mut self, term: Term) -> BlockId {
        self.seal_into(self.cur_id, term);
        self.cur_id
    }

    /// Continue emitting into an already-allocated block.
    fn switch_to(&mut self, id: BlockId) {
        self.cur_id = id;
    }

    fn finish(mut self) -> MirFn {
        // Terminate with an implicit return. If the current block is
        // already sealed (an explicit return ended it), open a fresh
        // tail block instead of overwriting it — the sealed block's
        // statements must survive.
        let span = self
            .blocks
            .last()
            .map(|b| b.term.span())
            .unwrap_or_else(Span::dummy);
        if self.sealed.contains(&self.cur_id) {
            let tail = self.new_block();
            self.seal_into(tail, Term::Return(None, span));
        } else {
            self.seal_into(self.cur_id, Term::Return(None, span));
        }

        let local_names = self.slots.names;
        let local_spans = self.slots.spans;
        let local_owning = self.slots.owning;
        let local_tys = self.slots.tys;

        MirFn {
            name: self.fname,
            local_names,
            params: self.params,
            blocks: self.blocks,
            local_spans,
            local_owning,
            local_tys,
        }
    }

    fn cur_scope(&self) -> ScopeId {
        *self.scope_stack.last().unwrap()
    }

    fn open_scope(&mut self) -> ScopeId {
        let id = self.scopes.len();
        self.scopes.push(Vec::new());
        self.scope_stack.push(id);
        id
    }

    fn close_scope(&mut self, id: ScopeId) {
        self.scope_stack.pop();
        // elaborate drops for this scope's owning locals
        let decls = self.scopes[id].clone();
        for (local, owning, span) in decls {
            if owning {
                self.push_stmt(Stmt::Drop(Place::local(local), span));
            }
        }
    }

    /// Resolve a name-use span to a place. Function locals map to
    /// `Local(idx)` (slot ids mirror the HIR tables exactly, so a
    /// resolution index IS a slot id). Globals map to `Local(idx)` in
    /// the main chunk (its slots ARE the globals) and to
    /// `Global(idx)` inside function bodies — Phase 8: the function's
    /// own frame must not be addressed by a global index. Returns
    /// None when unresolved.
    fn place_for(&self, span: Span) -> Option<Place> {
        // Slot ids are allocated to mirror the HIR tables exactly
        // (function locals in HIR order; chunk globals in table
        // order), so a resolution index IS a slot id.
        let res = self.an.resolutions.get(&span.key())?;
        match res {
            Res::Local(_, idx) => Some(Place::Local(*idx)),
            Res::Global(idx) if self.is_main => Some(Place::Local(*idx)),
            Res::Global(idx) => Some(Place::Global(*idx)),
            _ => None,
        }
    }

    // ---------- expressions ----------

    /// Lower an expression to an operand: either a constant or a
    /// place (fresh temp holding the value).
    /// Lower an expression for a MOVING use (call args, assignments
    /// RHS, return values): owning values read as `move`.
    fn expr(&mut self, e: &a::Expr) -> Operand {
        self.expr_kind(e, false)
    }

    /// Lower an expression for a BORROWING use (`#xs`, `xs[i]` read,
    /// `r.f` read, `copy(x)`): owning values read as `copy` — these
    /// expressions do not take ownership (they only look).
    fn expr_borrow(&mut self, e: &a::Expr) -> Operand {
        self.expr_kind(e, true)
    }

    fn expr_kind(&mut self, e: &a::Expr, borrow: bool) -> Operand {
        match e {
            a::Expr::Nil(_) => Operand::Const(Const::Nil),
            a::Expr::Bool(_, b) => Operand::Const(Const::Bool(*b)),
            a::Expr::Int(_, i) => Operand::Const(Const::Int(*i)),
            a::Expr::Float(_, f) => Operand::Const(Const::Float(*f)),
            a::Expr::Str(_, s) => Operand::Const(Const::Str(s.clone())),
            a::Expr::Var(n) => {
                // A top-level function used as a VALUE (`local g = f`,
                // `table.map(xs, double)`, `print(f)`): resolves to
                // its fid — no storage involved, exactly how the
                // tree-walker resolves these at read time. (Phase 8;
                // previously this produced nil.)
                match res_of(self.an, n.span) {
                    Some(Res::NsFunc(ns, name)) if ns.is_empty() => {
                        let fid = name.parse().unwrap_or(usize::MAX);
                        return Operand::Const(Const::Func(fid));
                    }
                    // function-typed local/global used as a value
                    Some(Res::Local(of, idx)) => {
                        let ty = self
                            .an
                            .program
                            .funcs
                            .get(of)
                            .and_then(|f_| f_.locals.get(idx))
                            .map(|l| l.ty.clone())
                            .unwrap_or(Ty::Unknown);
                        if let Ty::Func(fid) = ty {
                            return Operand::Const(Const::Func(fid));
                        }
                    }
                    Some(Res::Global(idx)) => {
                        let ty = self
                            .an
                            .program
                            .globals
                            .get(idx)
                            .map(|g| g.ty.clone())
                            .unwrap_or(Ty::Unknown);
                        if let Ty::Func(fid) = ty {
                            return Operand::Const(Const::Func(fid));
                        }
                    }
                    _ => {}
                }
                let ty = ty_of(self.an, n.span);
                if let Some(p) = self.place_for(n.span) {
                    if ty.is_copy() || borrow {
                        Operand::Copy(p)
                    } else {
                        Operand::Move(p)
                    }
                } else {
                    // unresolved (builtin name etc.) — constant nil
                    Operand::Const(Const::Nil)
                }
            }
            other => {
                // complex expression: lower to a temp
                let p = self.expr_to_place(other);
                Operand::Copy(p)
            }
        }
    }

    /// Lower an expression, materializing it into a fresh temp place.
    fn expr_to_place(&mut self, e: &a::Expr) -> Place {
        match e {
            // constants and bare vars go through expr() -> operand,
            // then materialize into a temp so callers get a place
            a::Expr::Nil(_)
            | a::Expr::Bool(..)
            | a::Expr::Int(..)
            | a::Expr::Float(..)
            | a::Expr::Str(..)
            | a::Expr::Var(_) => {
                let o = self.expr(e);
                match o {
                    Operand::Copy(p) | Operand::Move(p) => p,
                    Operand::Const(c) => {
                        let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                        self.push_stmt(Stmt::Assign {
                            place: out.clone(),
                            value: Operand::Const(c),
                            span: e.span(),
                        });
                        out
                    }
                }
            }
            a::Expr::Field { base, field, span } => {
                // math.pi / math.e: namespace constants, not fields
                if let a::Expr::Var(bn) = &**base {
                    if bn.name == "math" && res_of(self.an, bn.span).is_none() {
                        if let Some((_, v)) = ir_hir::StdFn::VALUE
                            .iter()
                            .find(|(n, _)| *n == field.name.as_str())
                        {
                            // same shape as a Float literal: assign the
                            // constant into a fresh temp place
                            let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                            self.push_stmt(Stmt::Assign {
                                place: out.clone(),
                                value: Operand::Const(Const::Float(*v)),
                                span: *span,
                            });
                            return out;
                        }
                    }
                }
                let bp = self.expr_to_place(base);
                let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                self.push_stmt(Stmt::GetField {
                    place: out.clone(),
                    base: bp,
                    field: field.name.clone(),
                    span: *span,
                });
                out
            }
            a::Expr::Index { base, index, span } => {
                let bp = self.expr_to_place(base);
                let idx = self.expr(index);
                let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                self.push_stmt(Stmt::GetIndex {
                    place: out.clone(),
                    base: bp,
                    index: idx,
                    span: *span,
                });
                out
            }
            a::Expr::Call { func, args, span } => {
                // builtin or user function
                let (callee, argv): (Callee, Vec<Operand>) = match &**func {
                    a::Expr::Field { base, field, .. } if {
                        // string.upper(s) / math.sqrt(x) — std namespace
                        // (only when the analyzer resolved it to Std)
                        let r = res_of(self.an, func.span());
                        matches!(r, Some(ir_hir::Res::Std(_)))
                    } => {
                        let f = match res_of(self.an, func.span()) {
                            Some(ir_hir::Res::Std(f)) => f,
                            _ => unreachable!("guarded above"),
                        };
                        let argv = self.plain_args(args);
                        (Callee::Std(f), argv)
                    }
                    a::Expr::Var(f) => match res_of(self.an, f.span) {
                        // plain top-level functions resolve to
                        // NsFunc("", "<fid>") (the hoist encodes the id)
                        Some(Res::NsFunc(ns, name)) if ns.is_empty() => {
                            let fid = name.parse().unwrap_or(usize::MAX);
                            self.pending_callee = (fid != usize::MAX).then_some(fid);
                            let argv = self.plain_args(args);
                            self.pending_callee = None;
                            (Callee::Func(fid), argv)
                        }
                        // a function-typed local/global binding: the
                        // fid comes from the binding's type in the HIR
                        // tables (the use span itself is untyped)
                        Some(Res::Local(of, idx)) => {
                            let ty = self
                                .an
                                .program
                                .funcs
                                .get(of)
                                .and_then(|f_| f_.locals.get(idx))
                                .map(|l| l.ty.clone())
                                .unwrap_or(Ty::Unknown);
                            let fid = match ty {
                                Ty::Func(fid) => fid,
                                _ => usize::MAX,
                            };
                            self.pending_callee = (fid != usize::MAX).then_some(fid);
                            let argv = self.plain_args(args);
                            self.pending_callee = None;
                            (Callee::Func(fid), argv)
                        }
                        Some(Res::Global(idx)) => {
                            let ty = self
                                .an
                                .program
                                .globals
                                .get(idx)
                                .map(|g| g.ty.clone())
                                .unwrap_or(Ty::Unknown);
                            let fid = match ty {
                                Ty::Func(fid) => fid,
                                _ => usize::MAX,
                            };
                            self.pending_callee = (fid != usize::MAX).then_some(fid);
                            let argv = self.plain_args(args);
                            self.pending_callee = None;
                            (Callee::Func(fid), argv)
                        }
                        Some(Res::Builtin(b)) => {
                            let argv = match b {
                                // copy(x) only looks at x
                                Builtin::Copy => {
                                    args.iter().map(|a| self.expr_borrow(a)).collect()
                                }
                                _ => self.args(args, *span, b),
                            };
                            (Callee::Builtin(b), argv)
                        }
                        _ => (Callee::Func(usize::MAX), self.plain_args(args)),
                    },
                    a::Expr::Field { base, field, .. } => {
                        // std namespace? (string.upper — res says Std)
                        if let Some(ir_hir::Res::Std(f)) = res_of(self.an, func.span()) {
                            let argv = self.plain_args(args);
                            (Callee::Std(f), argv)
                        } else if let a::Expr::Var(bn) = &**base {
                            if let Some(&fid) = self
                                .an
                                .program
                                .namespaces
                                .get(&bn.name)
                                .and_then(|m| m.get(&field.name))
                            {
                                self.pending_callee = Some(fid);
                                let argv = self.plain_args(args);
                                self.pending_callee = None;
                                (Callee::Func(fid), argv)
                            } else {
                                // function-valued record field
                                // (`u.greet` from a module exports record)
                                let fid = ty_of(self.an, func.span());
                                let fid = match fid {
                                    ir_hir::Ty::Func(f) => f,
                                    _ => usize::MAX,
                                };
                                self.pending_callee = (fid != usize::MAX).then_some(fid);
                                let argv = self.plain_args(args);
                                self.pending_callee = None;
                                (Callee::Func(fid), argv)
                            }
                        } else {
                            (Callee::Func(usize::MAX), self.plain_args(args))
                        }
                    }
                    _ => (Callee::Func(usize::MAX), self.plain_args(args)),
                };
                let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                self.push_stmt(Stmt::Call {
                    place: out.clone(),
                    callee,
                    args: argv,
                    span: *span,
                });
                out
            }
            a::Expr::MethodCall { recv, method, args, span } => {
                // std method sugar: s.upper() / xs.insert(v)
                if let Some(ir_hir::Res::Std(f)) = res_of(self.an, *span) {
                    let recv_op = self.expr_borrow(recv);
                    let mut argv = vec![recv_op];
                    argv.extend(self.plain_args(args));
                    let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                    self.push_stmt(Stmt::Call {
                        place: out.clone(),
                        callee: Callee::Std(f),
                        args: argv,
                        span: *span,
                    });
                    return out;
                }
                // resolve like the interpreter: namespace function
                let fid = self
                    .an
                    .program
                    .namespaces
                    .iter()
                    .find(|(_, ms)| ms.contains_key(&method.name))
                    .and_then(|(_, ms)| ms.get(&method.name))
                    .copied()
                    .unwrap_or(usize::MAX);
                self.pending_callee = (fid != usize::MAX).then_some(fid);
                // self is a mutate-style param (borrow) for methods —
                // the receiver is passed by reference
                let recv_op = self.expr_borrow(recv);
                let mut argv = vec![recv_op];
                argv.extend(self.plain_args(args));
                self.pending_callee = None;
                let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                self.push_stmt(Stmt::Call {
                    place: out.clone(),
                    callee: Callee::Func(fid),
                    args: argv,
                    span: *span,
                });
                out
            }
            a::Expr::Bin { op, lhs, rhs, span } => {
                // and/or short-circuit through control flow and must
                // own the lowering of BOTH operands: lowering them
                // eagerly here first would emit their statements twice
                // and, when an operand is itself an and/or, interleave
                // two short_circuit block sequences into one scrambled
                // CFG (self-looping blocks, branches on the wrong
                // temp). Dispatch before touching the operands.
                if matches!(op, BinOp::And | BinOp::Or) {
                    return self.short_circuit(*op, lhs, rhs, *span);
                }
                let borrow = matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
                );
                let (l, r) = if borrow {
                    (self.expr_borrow(lhs), self.expr_borrow(rhs))
                } else {
                    (self.expr(lhs), self.expr(rhs))
                };
                let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                let stmt = match op {
                    BinOp::Concat => Stmt::Concat {
                        place: out.clone(),
                        lhs: l,
                        rhs: r,
                        span: *span,
                    },
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        Stmt::Cmp {
                            place: out.clone(),
                            op: *op,
                            lhs: l,
                            rhs: r,
                            span: *span,
                        }
                    }
                    _ => Stmt::Bin {
                        place: out.clone(),
                        op: *op,
                        lhs: l,
                        rhs: r,
                        span: *span,
                    },
                };
                self.push_stmt(stmt);
                out
            }
            a::Expr::Un { op, operand, span } => {
                // `#xs` borrows: read owning places as copy
                let v = self.expr_borrow(operand);
                let out = Place::local(self.slots.temp(ty_of(self.an, e.span())));
                if matches!(op, UnOp::Len) {
                    self.push_stmt(Stmt::Len { place: out.clone(), operand: v, span: *span });
                } else {
                    self.push_stmt(Stmt::Un {
                        place: out.clone(),
                        op: *op,
                        operand: v,
                        span: *span,
                    });
                }
                out
            }
            a::Expr::Table { fields, span } => {
                let ty = ty_of(self.an, *span);
                let out = Place::local(self.slots.temp(ty.clone()));
                let mut positional = Vec::new();
                let mut named: Vec<(String, Operand)> = Vec::new();
                for f in fields {
                    match f {
                        // The tree tier's Table constructor evaluates
                        // field values with a BORROWING read (eval →
                        // Rc clone; ir-interp's Expr::Table arm) — the
                        // source stays usable after the literal. The
                        // moving reads here poisoned the source on
                        // MIR/native for owning values: `local t = {a
                        // = x}` left x unusable on those tiers while
                        // tree printed `#x` fine. (The move shape was
                        // unreachable until 5c's global type-flow fix
                        // started typing table-literal globals; the
                        // module-export tables then poisoned every
                        // multi-required module's globals — the
                        // Stage 5c corpus caught the divergence.)
                        a::TableField::Pos(v) => positional.push(self.expr_borrow(v)),
                        a::TableField::Named { name, value } => {
                            named.push((name.name.clone(), self.expr_borrow(value)))
                        }
                        a::TableField::Indexed { key, value } => {
                            // sparse array literal: lower as named with
                            // numeric key note; Phase 3 MVP treats these
                            // as positional in order
                            let _ = key;
                            positional.push(self.expr_borrow(value));
                        }
                    }
                }
                if matches!(ty, Ty::Record(_)) && !named.is_empty() {
                    self.push_stmt(Stmt::Record {
                        place: out.clone(),
                        fields: named,
                        span: *span,
                    });
                } else {
                    self.push_stmt(Stmt::Array {
                        place: out.clone(),
                        items: positional,
                        span: *span,
                    });
                }
                out
            }
            a::Expr::Function { span, .. } => {
                // A function VALUE (`local g = f` where f is a top-level
                // function, or the record literal `{ greet = mod0_greet }`
                // of a module's exports). The fid comes from the use
                // site's HIR type (Ty::Func) or the resolution
                // (NsFunc("", "<fid>") for top-level declarations).
                let fid = match ty_of(self.an, *span) {
                    Ty::Func(f) => f,
                    _ => match res_of(self.an, *span) {
                        Some(Res::NsFunc(ns, name)) if ns.is_empty() => {
                            name.parse().unwrap_or(usize::MAX)
                        }
                        _ => usize::MAX,
                    },
                };
                let out = Place::local(self.slots.temp(Ty::Func(fid)));
                self.push_stmt(Stmt::Assign {
                    place: out.clone(),
                    value: Operand::Const(Const::Func(fid)),
                    span: *span,
                });
                out
            }
            a::Expr::Is { expr, ty, span } => {
                // `x is T`: type-test on the runtime tag. Lowered as
                // `t = type_of(x); out = t == "T"` — the tag names
                // match the tree-walker's `x is T` exactly for
                // int/float/string/bool/nil.
                let v = self.expr(expr);
                let tag = Place::local(self.slots.temp(Ty::Str));
                self.push_stmt(Stmt::Call {
                    place: tag.clone(),
                    callee: Callee::Builtin(Builtin::TypeOf),
                    args: vec![v],
                    span: *span,
                });
                let out = Place::local(self.slots.temp(Ty::Bool));
                self.push_stmt(Stmt::Cmp {
                    place: out.clone(),
                    op: BinOp::Eq,
                    lhs: Operand::Copy(tag),
                    rhs: Operand::Const(Const::Str(ty.name.clone())),
                    span: *span,
                });
                out
            }
        }
    }

    /// Call arguments: matching HIR parameter modes (MEMORY_MODEL §2)
    /// — `read`/`mutate` params take the value by reference-semantics
    /// (Copy operand: no move), only `consume` params move. The callee
    /// is known statically at every direct call site.
    fn plain_args(&mut self, args: &[a::Expr]) -> Vec<Operand> {
        self.args_for(self.pending_callee, args)
    }

    /// Like [`plain_args`], for a callee resolved before the args.
    fn args_for(&mut self, callee: Option<usize>, args: &[a::Expr]) -> Vec<Operand> {
        let modes: Option<Vec<Mode>> = callee.and_then(|fid| {
            self.an
                .program
                .funcs
                .get(fid)
                .map(|f| f.param_modes.clone())
        });
        let modes = modes.unwrap_or_default();
        args.iter()
            .enumerate()
            .map(|(i, a)| {
                let consume = matches!(modes.get(i), Some(Mode::Consume));
                if consume {
                    self.expr(a) // moving
                } else {
                    self.expr_borrow(a)
                }
            })
            .collect()
    }

    /// `ipairs(xs)` args: the table is READ by the loop (snapshot at
    /// entry is the Phase-2 approximation; IR0502 makes mutation an
    /// error, so read is the right mode).
    fn args(&mut self, args: &[a::Expr], _span: Span, _b: Builtin) -> Vec<Operand> {
        self.plain_args(args)
    }

    /// Short-circuit `and`/`or` via control flow.
    fn short_circuit(&mut self, op: BinOp, lhs: &a::Expr, rhs: &a::Expr, span: Span) -> Place {
        // `a and b` / `a or b` yield one of the operands' values — the
        // unified operand type (HIR's And/Or rule). F1 or-fallback:
        // the temp holds the LHS's value transiently — for
        // `x or default` (x: T?) that value may be nil, and the truthy
        // test that routes the branch is a TAG read. An unboxed scalar
        // temp (native slot_kind Int/Float/Bool) drops the tag on the
        // first Assign — a nil lhs would re-box as the scalar zero
        // (int 0 is truthy!) and skip the default. Box the temp
        // (allocate it as `T?`) exactly when the fallback shape is
        // present — lhs nil-able, result non-opt. Bool `or`/`and`
        // temps and same-ty value ors keep the pre-F1 unboxed slots,
        // so their emission is byte-identical; the MIR interpreter is
        // Value-based (no slot kinds) and the C backend's slots are
        // uniform Vals, so only the native tier needed this.
        let ty = ty_of(self.an, span);
        let temp_ty = if matches!(op, BinOp::Or) {
            let lt = ty_of(self.an, lhs.span());
            if matches!(lt, Ty::Opt(_)) && !matches!(ty, Ty::Opt(_)) {
                Ty::Opt(Box::new(ty))
            } else {
                ty
            }
        } else {
            ty
        };
        let out = Place::local(self.slots.temp(temp_ty));
        let l = self.expr(lhs);
        // out = l; if l truthy (and) / falsy (or) -> out = rhs
        self.push_stmt(Stmt::Assign { place: out.clone(), value: l, span });
        let cur = self.cur_id;
        let rhs_blk = self.new_block();
        let join = self.new_block();
        let cond = Operand::Copy(out.clone());
        let (t, e) = if matches!(op, BinOp::And) {
            (rhs_blk, join)
        } else {
            (join, rhs_blk)
        };
        self.seal_into(cur, Term::Branch { cond, then_blk: t, else_blk: e, span });
        // rhs block. The rhs may itself contain and/or: its lowering
        // seals rhs_blk with the nested branch structure and leaves
        // `cur` wherever the rhs evaluation really ends (the nested
        // join). Continue from THERE — re-sealing the stale rhs_blk
        // would clobber the nested blocks (lost statements, joins
        // keeping their self-loop placeholder). Same discipline as
        // if_chain's "the arm's real tail block is whatever cur is
        // after lowering its body".
        self.switch_to(rhs_blk);
        let r = self.expr(rhs);
        self.push_stmt(Stmt::Assign { place: out.clone(), value: r, span });
        let end = self.cur_id;
        self.seal_into(end, Term::Goto(join));
        // join stays open as the new current block
        self.switch_to(join);
        out
    }

    // ---------- statements ----------

    fn block(&mut self, b: &a::Block, scope: ScopeId) {
        let _ = scope;
        for s in &b.stmts {
            self.stmt(s);
        }
        if let Some(ret) = &b.ret {
            self.stmt(&a::Stmt::Return(ret.clone()));
        }
    }

    fn stmt(&mut self, s: &a::Stmt) {
        use a::Stmt as S;
        match s {
            S::Local { names, init, .. } => {
                for (i, (n, _)) in names.iter().enumerate() {
                    let ty = ty_of(self.an, n.span);
                    // decl spans resolve through the HIR table; fall
                    // back to allocating (unresolved = earlier error).
                    // Function bodies: Res::Local -> Local slot. Main
                    // chunk: top-level `local` = a global, but is_main
                    // maps it to its Local slot (main's slots ARE the
                    // globals). A Global place here would mean a
                    // function-body decl resolving to a chunk global —
                    // impossible by the analysis rules; allocate fresh.
                    let slot = match self.place_for(n.span) {
                        Some(Place::Local(l)) => l,
                        _ => self.slots.named(&n.name, n.span, ty.is_owning(), ty.clone()),
                    };
                    let value = match init.get(i) {
                        Some(e) => self.expr(e),
                        None => Operand::Const(Const::Nil),
                    };
                    // declared-but-uninitialized: no assign emitted;
                    // IR0390 catches uses. Nil init emits the assign.
                    if init.get(i).is_some() || true {
                        // Iridium `local x` (no init) = declared nil?
                        // SPEC: `local x` declares possibly-nil — the
                        // analysis wants the *declaration* visible, so
                        // always emit the slot binding; a missing init
                        // lowers to nil constant so 0390 does not fire
                        // on plain `local x = nil`-style decls. True
                        // IR0390 cases come from `local` inside
                        // branches (see If arm).
                        self.push_stmt(Stmt::Assign {
                            place: Place::local(slot),
                            value,
                            span: n.span,
                        });
                    }
                    let sc = self.cur_scope();
                    self.scopes[sc].push((slot, ty.is_owning(), n.span));
                }
            }
            S::Assign { targets, values, .. } => {
                for (t, v) in targets.iter().zip(values.iter()) {
                    self.assign_one(t, v);
                }
            }
            S::Compound { target, op, value, span } => {
                // desugar: tmp = target op value; target = tmp
                let cur = self.expr(target);
                let rhs = self.expr(value);
                let tmp = Place::local(self.slots.temp(ty_of(self.an, *span)));
                let stmt = match op {
                    BinOp::Concat => Stmt::Concat {
                        place: tmp.clone(),
                        lhs: cur,
                        rhs,
                        span: *span,
                    },
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        Stmt::Cmp {
                            place: tmp.clone(),
                            op: *op,
                            lhs: cur,
                            rhs,
                            span: *span,
                        }
                    }
                    _ => Stmt::Bin {
                        place: tmp.clone(),
                        op: *op,
                        lhs: cur,
                        rhs,
                        span: *span,
                    },
                };
                self.push_stmt(stmt);
                self.store(target, Operand::Move(tmp), *span);
            }
            S::Expr(e) => {
                match e {
                    a::Expr::Call { .. } | a::Expr::MethodCall { .. } => {
                        let p = self.expr_to_place(e);
                        self.push_stmt(Stmt::Use(Operand::Copy(p), e.span()));
                    }
                    _ => {
                        // side-effect-free: still lower for analysis
                        // visibility of reads (e.g. `x` alone)
                        let o = self.expr(e);
                        if let Some(p) = o.place() {
                            self.push_stmt(Stmt::Use(Operand::Copy(p.clone()), e.span()));
                        }
                    }
                }
            }
            S::If { arms, else_, .. } => {
                self.if_chain(arms, else_);
            }
            S::While { cond, body, .. } => {
                let header = self.new_block();
                let body_blk = self.new_block();
                let exit = self.new_block();
                self.seal(Term::Goto(header));
                // header: cond branch
                self.switch_to(header);
                // the condition only *looks* at the value (truthiness
                // test) — it borrows, matching the tree-walker (which
                // never moves on test). `if t then`/`while t do` must
                // leave `t` usable afterwards.
                let c = self.expr_borrow(cond);
                self.seal(Term::Branch {
                    cond: c,
                    then_blk: body_blk,
                    else_blk: exit,
                    span: cond.span(),
                });
                // body with its own scope (loop locals re-drop)
                let sc = self.open_scope();
                let loop_cx = LoopCx {
                    cont: header,
                    brk: exit,
                    iterated: None,
                    body_scope: sc,
                };
                self.loops.push(loop_cx);
                self.switch_to(body_blk);
                self.block(body, sc);
                // continue target = header (cond re-check)
                self.close_scope(sc);
                if !self.sealed.contains(&self.cur_id) {
                    let b = self.cur_id;
                    self.seal_into(b, Term::Goto(header));
                }
                self.loops.pop();
                self.loop_exit_to(exit);
            }
            S::Repeat { body, cond, .. } => {
                let body_blk = self.new_block();
                let cond_blk = self.new_block();
                let exit = self.new_block();
                self.seal(Term::Goto(body_blk));
                let sc = self.open_scope();
                self.loops.push(LoopCx {
                    cont: cond_blk,
                    brk: exit,
                    iterated: None,
                    body_scope: sc,
                });
                self.switch_to(body_blk);
                self.block(body, sc);
                self.close_scope(sc);
                if !self.sealed.contains(&self.cur_id) {
                    let b = self.cur_id;
                    self.seal_into(b, Term::Goto(cond_blk));
                }
                self.switch_to(cond_blk);
                // truthiness test borrows (see While): `repeat ... until t`
                // leaves `t` usable afterwards, like the tree-walker.
                let c = self.expr_borrow(cond);
                // `repeat body until cond` EXITS when cond is true:
                // then = exit, else = the body. (The original lowering
                // had the arms swapped — repeat degenerated into a
                // while-do — found by Stage 5c's C backend differential
                // on `repeat ... until true`; the corpus had no repeat
                // loop, so every tier-differential missed it. The tree
                // interpreter (ir-interp Repeat) was always right.)
                self.seal(Term::Branch {
                    cond: c,
                    then_blk: exit,
                    else_blk: body_blk,
                    span: cond.span(),
                });
                self.loops.pop();
                self.loop_exit_to(exit);
            }
            S::NumFor { var, start, limit, step, body, .. } => {
                let init = self.new_block();
                let header = self.new_block();
                let body_blk = self.new_block();
                let step_blk = self.new_block();
                let exit = self.new_block();
                // init: i = start; step_temp = step (constant)
                self.seal(Term::Goto(init));
                self.switch_to(init);
                // the loop var is always a fresh function-local (the
                // analysis declares it in the loop's scope), so
                // place_for gives Local; a Global only in main (where
                // it is a direct slot)
                let ivar_place = self
                    .place_for(var.span)
                    .unwrap_or_else(|| Place::local(self.slots.named(&var.name, var.span, false, ty_of(self.an, var.span))));
                let ivar = match ivar_place {
                    Place::Local(l) => l,
                    _ => self.slots.named(&var.name, var.span, false, ty_of(self.an, var.span)),
                };
                let sv = self.expr(start);
                self.push_stmt(Stmt::Assign {
                    place: Place::local(ivar),
                    value: sv,
                    span: var.span,
                });
                let limit_op = self.expr(limit);
                let limit_ty = ty_of(self.an, limit.span());
                // the sign comparison's zero-const kind: the STEP
                // SLOT's type (the limit's — see the temp below); the
                // loop var's own type is not reliably Float at
                // lowering time
                let step_is_float = limit_ty == Ty::Float;
                let limit_slot = self.slots.temp(limit_ty);
                self.push_stmt(Stmt::Assign {
                    place: Place::local(limit_slot),
                    value: limit_op,
                    span: var.span,
                });
                let step_slot = self.slots.temp(ty_of(self.an, limit.span()));
                let step_val = match step {
                    Some(e) => self.expr(e),
                    None => Operand::Const(Const::Int(1)),
                };
                // the step's static sign: a literal step picks the
                // comparison direction at lowering; a runtime step
                // gets a sign-branch CFG. Found by Stage 5c's C-backend
                // differential: the header ALWAYS tested `i <= limit`,
                // so a negative step never iterated on the MIR/native
                // tiers (the tree interpreter branches on the sign and
                // was the only correct tier — the corpus had no
                // negative-step loop).
                let step_sign: Option<i32> = match &step_val {
                    Operand::Const(Const::Int(i)) => Some(if *i > 0 {
                        1
                    } else if *i < 0 {
                        -1
                    } else {
                        0
                    }),
                    Operand::Const(Const::Float(f)) => Some(if *f > 0.0 {
                        1
                    } else if *f < 0.0 {
                        -1
                    } else {
                        0
                    }),
                    _ => None,
                };
                self.push_stmt(Stmt::Assign {
                    place: Place::local(step_slot),
                    value: step_val,
                    span: var.span,
                });

                // the direction rule (the tree interpreter's):
                //   up (step > 0)   : i <= limit
                //   down (step < 0) : i >= limit
                // an INT step of 0 is the IR0604 step-0 panic (the
                // tree's, at the step's span); a FLOAT 0/-0.0 step
                // runs zero iterations. The step-0 abort is Term::
                // Abort's first producer.
                let var_is_float = step_is_float;
                let zero_msg = "the `for` step is 0; the loop would never end".to_string();
                let zero_span = step
                    .as_ref()
                    .map(|e| e.span())
                    .unwrap_or(var.span);
                match step_sign {
                    // (sign values are only -1/0/1; the guards keep
                    // the match exhaustive for any sign encoding)
                    Some(s) if s > 0 => {
                        self.seal(Term::Goto(header));
                        self.switch_to(header);
                        let cmp = Place::local(self.slots.temp(Ty::Bool));
                        self.push_stmt(Stmt::Cmp {
                            place: cmp.clone(),
                            op: BinOp::Le,
                            lhs: Operand::Copy(Place::local(ivar)),
                            rhs: Operand::Copy(Place::local(limit_slot)),
                            span: var.span,
                        });
                        self.seal(Term::Branch {
                            cond: Operand::Copy(cmp),
                            then_blk: body_blk,
                            else_blk: exit,
                            span: var.span,
                        });
                    }
                    Some(s) if s < 0 => {
                        self.seal(Term::Goto(header));
                        self.switch_to(header);
                        let cmp = Place::local(self.slots.temp(Ty::Bool));
                        self.push_stmt(Stmt::Cmp {
                            place: cmp.clone(),
                            op: BinOp::Ge,
                            lhs: Operand::Copy(Place::local(ivar)),
                            rhs: Operand::Copy(Place::local(limit_slot)),
                            span: var.span,
                        });
                        self.seal(Term::Branch {
                            cond: Operand::Copy(cmp),
                            then_blk: body_blk,
                            else_blk: exit,
                            span: var.span,
                        });
                    }
                    Some(_) => {
                        // a literal 0 step: int → the step-0 abort
                        // before the loop (the body lowers into
                        // unreachable blocks); float → zero iterations
                        if var_is_float {
                            self.seal(Term::Goto(exit));
                        } else {
                            let z = self.new_block();
                            self.seal(Term::Goto(z));
                            self.switch_to(z);
                            self.seal(Term::Abort(zero_msg, zero_span));
                        }
                    }
                    None => {
                        // a runtime step: branch on the sign at run
                        // time. header tests `step > 0`; the middle
                        // block tests `step < 0`; the leftover block
                        // is the zero case (int: abort; float: exit —
                        // a -0.0 step runs zero iterations, like the
                        // tree).
                        let up_blk = self.new_block();
                        let mid_blk = self.new_block();
                        let down_blk = self.new_block();
                        let rest_blk = self.new_block();
                        let zero_const = if var_is_float {
                            Operand::Const(Const::Float(0.0))
                        } else {
                            Operand::Const(Const::Int(0))
                        };
                        self.seal(Term::Goto(header));
                        self.switch_to(header);
                        let pos = Place::local(self.slots.temp(Ty::Bool));
                        self.push_stmt(Stmt::Cmp {
                            place: pos.clone(),
                            op: BinOp::Gt,
                            lhs: Operand::Copy(Place::local(step_slot)),
                            rhs: zero_const.clone(),
                            span: var.span,
                        });
                        self.seal(Term::Branch {
                            cond: Operand::Copy(pos),
                            then_blk: up_blk,
                            else_blk: mid_blk,
                            span: var.span,
                        });
                        self.switch_to(mid_blk);
                        let neg = Place::local(self.slots.temp(Ty::Bool));
                        self.push_stmt(Stmt::Cmp {
                            place: neg.clone(),
                            op: BinOp::Lt,
                            lhs: Operand::Copy(Place::local(step_slot)),
                            rhs: zero_const,
                            span: var.span,
                        });
                        self.seal(Term::Branch {
                            cond: Operand::Copy(neg),
                            then_blk: down_blk,
                            else_blk: rest_blk,
                            span: var.span,
                        });
                        self.switch_to(rest_blk);
                        if var_is_float {
                            self.seal(Term::Goto(exit));
                        } else {
                            self.seal(Term::Abort(zero_msg, zero_span));
                        }
                        self.switch_to(up_blk);
                        let c1 = Place::local(self.slots.temp(Ty::Bool));
                        self.push_stmt(Stmt::Cmp {
                            place: c1.clone(),
                            op: BinOp::Le,
                            lhs: Operand::Copy(Place::local(ivar)),
                            rhs: Operand::Copy(Place::local(limit_slot)),
                            span: var.span,
                        });
                        self.seal(Term::Branch {
                            cond: Operand::Copy(c1),
                            then_blk: body_blk,
                            else_blk: exit,
                            span: var.span,
                        });
                        self.switch_to(down_blk);
                        let c2 = Place::local(self.slots.temp(Ty::Bool));
                        self.push_stmt(Stmt::Cmp {
                            place: c2.clone(),
                            op: BinOp::Ge,
                            lhs: Operand::Copy(Place::local(ivar)),
                            rhs: Operand::Copy(Place::local(limit_slot)),
                            span: var.span,
                        });
                        self.seal(Term::Branch {
                            cond: Operand::Copy(c2),
                            then_blk: body_blk,
                            else_blk: exit,
                            span: var.span,
                        });
                    }
                }

                // body
                let sc = self.open_scope();
                self.loops.push(LoopCx {
                    cont: step_blk,
                    brk: exit,
                    iterated: None,
                    body_scope: sc,
                });
                self.switch_to(body_blk);
                self.block(body, sc);
                self.close_scope(sc);
                if !self.sealed.contains(&self.cur_id) {
                    let b = self.cur_id;
                    self.seal_into(b, Term::Goto(step_blk));
                }

                // step: i += step
                self.switch_to(step_blk);
                self.push_stmt(Stmt::Bin {
                    place: Place::local(ivar),
                    op: BinOp::Add,
                    lhs: Operand::Copy(Place::local(ivar)),
                    rhs: Operand::Copy(Place::local(step_slot)),
                    span: var.span,
                });
                self.seal(Term::Goto(header));
                self.loops.pop();
                self.loop_exit_to(exit);
            }
            S::IterFor { names, iter, body, span } => {
                // `for k, v in ipairs(xs)`: snapshot + counter loop.
                // The iterated table root is recorded for IR0502.
                let mut iterated: Option<usize> = None;
                let mut items_place: Option<Place> = None;
                if let a::Expr::Call { func, args, .. } = iter {
                    if let a::Expr::Var(f) = &**func {
                        if (f.name == "ipairs" || f.name == "pairs") && args.len() == 1 {
                            if let Some(root_src) = self.place_for(args[0].span()) {
                                // snapshot: items = copy(xs). The root
                                // may be a Global place (iterating a
                                // chunk global from inside a function)
                                // — DeepCopy reads it fine either way.
                                let snap_ty = ty_of(self.an, args[0].span());
                                let snap = self.slots.temp(snap_ty);
                                self.push_stmt(Stmt::DeepCopy {
                                    place: Place::local(snap),
                                    base: Operand::Copy(root_src.clone()),
                                    span: args[0].span(),
                                });
                                items_place = Some(Place::local(snap));
                                // IR0502 keys off the ROOT local; a
                                // Global root cannot be a loop-local
                                // mutation candidate.
                                iterated = match root_src {
                                    Place::Local(l) => Some(l),
                                    _ => None,
                                };
                            } else {
                                // expression table (e.g. ipairs({1,2})):
                                // lower it to a temp
                                let p = self.expr_to_place(&args[0]);
                                items_place = Some(p);
                            }
                        }
                    }
                }
                let items = items_place.unwrap_or_else(|| {
                    // non-ipairs iterator (Phase 4): lower as plain expr
                    let p = self.expr_to_place(iter);
                    p
                });
                let _ = span;

                // k = 0 counter; loop: k += 1; v = items[k]; if v ~= nil
                let counter = self.slots.temp(Ty::Int);
                self.push_stmt(Stmt::Assign {
                    place: Place::local(counter),
                    value: Operand::Const(Const::Int(0)),
                    span: iter.span(),
                });
                // k/v bindings (loop-scoped: always function locals; a
                // Global place only in main, where it is a direct slot)
                let to_local = |b: &mut Self, n: &Name, owning: bool| -> usize {
                    match b.place_for(n.span) {
                        Some(Place::Local(l)) => l,
                        _ => b.slots.named(&n.name, n.span, owning, ty_of(b.an, n.span)),
                    }
                };
                let kvar = names.first().map(|n| to_local(self, n, false));
                let vvar = names.get(1).map(|n| to_local(self, n, true));

                let header = self.new_block();
                let body_blk = self.new_block();
                let step_blk = self.new_block();
                let exit = self.new_block();
                self.seal(Term::Goto(header));

                // header: k+1; v = items[k+1]; v ~= nil ?
                self.switch_to(header);
                let next_k = self.slots.temp(Ty::Int);
                self.push_stmt(Stmt::Bin {
                    place: Place::local(next_k),
                    op: BinOp::Add,
                    lhs: Operand::Copy(Place::local(counter)),
                    rhs: Operand::Const(Const::Int(1)),
                    span: iter.span(),
                });
                if let (Some(k), Some(vp)) = (kvar, vvar) {
                    self.push_stmt(Stmt::GetIndex {
                        place: Place::local(vp),
                        base: items.clone(),
                        index: Operand::Copy(Place::local(next_k)),
                        span: iter.span(),
                    });
                    self.push_stmt(Stmt::Assign {
                        place: Place::local(k),
                        value: Operand::Copy(Place::local(next_k)),
                        span: iter.span(),
                    });
                }
                // counter = next_k happens in step block; header tests
                // the element instead of length (works for nil-holes):
                // cond = v ~= nil (only when v exists)
                if let Some(vp) = vvar {
                    let cond = self.slots.temp(Ty::Bool);
                    self.push_stmt(Stmt::Cmp {
                        place: Place::local(cond),
                        op: BinOp::Ne,
                        lhs: Operand::Copy(Place::local(vp)),
                        rhs: Operand::Const(Const::Nil),
                        span: iter.span(),
                    });
                    self.seal(Term::Branch {
                        cond: Operand::Copy(Place::local(cond)),
                        then_blk: body_blk,
                        else_blk: exit,
                        span: iter.span(),
                    });
                } else {
                    self.seal(Term::Goto(body_blk));
                }

                // body
                let sc = self.open_scope();
                self.loops.push(LoopCx {
                    cont: step_blk,
                    brk: exit,
                    iterated,
                    body_scope: sc,
                });
                self.switch_to(body_blk);
                self.block(body, sc);
                self.close_scope(sc);
                if !self.sealed.contains(&self.cur_id) {
                    let b = self.cur_id;
                    self.seal_into(b, Term::Goto(step_blk));
                }

                // step: counter = next_k
                self.switch_to(step_blk);
                self.push_stmt(Stmt::Assign {
                    place: Place::local(counter),
                    value: Operand::Copy(Place::local(next_k)),
                    span: iter.span(),
                });
                self.seal(Term::Goto(header));
                self.loops.pop();
                self.loop_exit_to(exit);
            }
            S::FuncDecl { .. } | S::TypeDecl { .. } => {
                // already collected by HIR; nothing to lower
            }
            S::Return(r) => {
                let value = r.values.first().map(|e| self.expr(e));
                // elaborate drops for ALL open scopes on return
                let mut all: Vec<(usize, bool, Span)> = Vec::new();
                for sc in &self.scope_stack {
                    all.extend(self.scopes[*sc].iter().copied());
                }
                for (local, owning, span) in all {
                    if owning {
                        self.push_stmt(Stmt::Drop(Place::local(local), span));
                    }
                }
                self.seal(Term::Return(value, r.span));
            }
            S::Break(_) => {
                let cx = self.loops.last().expect("`break` outside loop (checked in HIR)");
                let target = cx.brk;
                // drops for scopes inside the loop
                let body_scope = cx.body_scope;
                let mut all: Vec<(usize, bool, Span)> = Vec::new();
                let inside = self
                    .scope_stack
                    .iter()
                    .any(|s| *s == body_scope);
                if inside {
                    for &s in &self.scope_stack {
                        all.extend(self.scopes[s].iter().copied());
                        if s == body_scope {
                            break;
                        }
                    }
                }
                for (local, owning, span) in all {
                    if owning {
                        self.push_stmt(Stmt::Drop(Place::local(local), span));
                    }
                }
                self.seal(Term::Goto(target));
            }
            S::Continue(_) => {
                let cx = self.loops.last().expect("`continue` outside loop (checked in HIR)");
                let target = cx.cont;
                let body_scope = cx.body_scope;
                let mut all: Vec<(usize, bool, Span)> = Vec::new();
                let inside = self
                    .scope_stack
                    .iter()
                    .any(|s| *s == body_scope);
                if inside {
                    for &s in &self.scope_stack {
                        all.extend(self.scopes[s].iter().copied());
                        if s == body_scope {
                            break;
                        }
                    }
                }
                for (local, owning, span) in all {
                    if owning {
                        self.push_stmt(Stmt::Drop(Place::local(local), span));
                    }
                }
                self.seal(Term::Goto(target));
            }
            S::Drop(n, sp) => {
                if let Some(place) = self.place_for(n.span) {
                    self.push_stmt(Stmt::Drop(place, *sp));
                }
            }
        }
    }

    fn assign_one(&mut self, target: &a::Expr, value: &a::Expr) {
        let _span = target.span().to(value.span());
        match target {
            a::Expr::Var(n) => {
                if let Some(place) = self.place_for(n.span) {
                    let v = self.expr(value);
                    self.push_stmt(Stmt::Assign {
                        place,
                        value: v,
                        span: n.span,
                    });
                }
            }
            a::Expr::Field { base, field, span: fspan } => {
                let bp = self.expr_to_place(base);
                let v = self.expr(value);
                self.push_stmt(Stmt::SetField {
                    base: bp,
                    field: field.name.clone(),
                    value: v,
                    span: *fspan,
                });
            }
            a::Expr::Index { base, index, span: tspan } => {
                let bp = self.expr_to_place(base);
                let idx = self.expr(index);
                let v = self.expr(value);
                self.push_stmt(Stmt::SetIndex {
                    base: bp,
                    index: idx,
                    value: v,
                    span: *tspan,
                });
            }
            _ => {}
        }
    }

    /// Store an operand into a target place (compound-assign tail).
    fn store(&mut self, target: &a::Expr, value: Operand, span: Span) {
        match target {
            a::Expr::Var(n) => {
                if let Some(place) = self.place_for(n.span) {
                    self.push_stmt(Stmt::Assign {
                        place,
                        value,
                        span,
                    });
                }
            }
            a::Expr::Field { base, field, .. } => {
                let bp = self.expr_to_place(base);
                self.push_stmt(Stmt::SetField {
                    base: bp,
                    field: field.name.clone(),
                    value,
                    span,
                });
            }
            a::Expr::Index { base, index, .. } => {
                let bp = self.expr_to_place(base);
                let idx = self.expr(index);
                self.push_stmt(Stmt::SetIndex {
                    base: bp,
                    index: idx,
                    value,
                    span,
                });
            }
            _ => {}
        }
    }

    fn if_chain(&mut self, arms: &[(a::Expr, a::Block)], else_: &Option<a::Block>) {
        if arms.is_empty() {
            if let Some(b) = else_ {
                self.block(b, self.cur_scope());
            }
            return;
        }
        let (cond, then_b) = &arms[0];
        let then_blk = self.new_block();
        let else_blk = self.new_block();
        let join = self.new_block();

        // the condition only *looks* (truthiness) — it borrows, like
        // While/Repeat conditions; `if t then` must not move `t`.
        let c = self.expr_borrow(cond);
        self.seal(Term::Branch {
            cond: c,
            then_blk,
            else_blk,
            span: cond.span(),
        });

        // then. The arm's real tail block is whatever `cur` is after
        // lowering its body (continuation chains from nested loops or
        // sealed sub-blocks may have moved it past then_blk itself).
        self.switch_to(then_blk);
        let sc = self.open_scope();
        self.block(then_b, sc);
        self.close_scope(sc);
        if !self.sealed.contains(&self.cur_id) {
            let b = self.cur_id;
            self.seal_into(b, Term::Goto(join));
        }

        // else: remaining arms or final else
        self.switch_to(else_blk);
        let sc2 = self.open_scope();
        let rest: Vec<(a::Expr, a::Block)> = arms[1..].to_vec();
        if rest.is_empty() {
            if let Some(b) = else_ {
                self.block(b, sc2);
            }
        } else {
            self.if_chain(&rest, else_);
        }
        self.close_scope(sc2);
        if !self.sealed.contains(&self.cur_id) {
            let b = self.cur_id;
            self.seal_into(b, Term::Goto(join));
        }

        self.switch_to(join);
    }
}
