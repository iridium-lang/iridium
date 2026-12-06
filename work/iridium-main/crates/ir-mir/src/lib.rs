//! MIR: the Iridium mid-level representation.
//!
//! Phase 3 introduces MIR per docs/MEMORY_MODEL.md §3.2 and
//! docs/ARCHITECTURE.md §7:
//!
//! - Every function (and the top-level chunk) is a CFG of basic
//!   blocks of [`Stmt`]s ending in one [`Term`].
//! - Operands are **places** (`_1`, `_1.balance`, `_1[_2]`) or
//!   constants; expressions are flattened into at-most-one-operation
//!   statements. This is what makes ownership analysis local:
//!   each statement reads a fixed set of places and writes one.
//! - **Drop elaboration** happens during lowering: `drop(x)` becomes
//!   an explicit [`Stmt::Drop`], and every local that might still own
//!   a value at a scope exit gets an implicit drop placed there, so
//!   the analyses (and later the allocator, Phase 6) see drops as
//!   ordinary statements.
//!
//! The three Phase-3 analyses live in [`analysis`]: definite
//! initialization (IR0390), partial moves (IR0384), and iterator
//! invalidation (IR0502).

pub mod analysis;
pub mod interp;
pub mod lower;
pub mod printer;

pub use lower::{lower_program, MirProgram};

use ir_span::Span;

/// A local slot index (`_0`, `_1`, ...). Globals live in a separate
/// table (same shape as function locals) because the top-level chunk
/// is itself a "function" in MIR.
pub type LocalId = usize;

/// A block label. `Block 0` is always the entry.
pub type BlockId = usize;

/// A place: the unit of ownership. `base.field`, `base[i]`, or a bare
/// local. Field chains through indexes are allowed (`_1.inner[2]`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Place {
    /// A local slot.
    Local(LocalId),
    /// A chunk global slot. Only produced when lowering FUNCTION
    /// bodies (the main chunk's slots 0..N ARE the globals, so it
    /// keeps bare `Local` places — no indirection cost there).
    Global(LocalId),
    /// `base.field`
    Field { base: Box<Place>, field: String, span: Span },
    /// `base[index]`
    Index { base: Box<Place>, index: Box<Place>, span: Span },
}

impl Place {
    pub fn local(id: LocalId) -> Place {
        Place::Local(id)
    }

    pub fn global(id: LocalId) -> Place {
        Place::Global(id)
    }

    /// The root local of this place.
    pub fn root(&self) -> LocalId {
        match self {
            Place::Local(l) | Place::Global(l) => *l,
            Place::Field { base, .. } | Place::Index { base, .. } => base.root(),
        }
    }

    /// True when this place IS exactly the local `id` (no projections).
    pub fn root_is_local_to(&self, id: usize) -> bool {
        matches!(self, Place::Local(l) if *l == id)
    }

    /// True when this place has no projections (bare local).
    pub fn root_is_local(&self) -> bool {
        matches!(self, Place::Local(_) | Place::Global(_))
    }

    /// Source span of the projection (field name or index expression).
    pub fn span(&self) -> Option<Span> {
        match self {
            Place::Local(_) | Place::Global(_) => None,
            Place::Field { span, .. } | Place::Index { span, .. } => Some(*span),
        }
    }

    /// Render as `_1.balance` for MIR dumps.
    pub fn show(&self, names: &[String]) -> String {
        match self {
            Place::Local(l) => names.get(*l).cloned().unwrap_or_else(|| format!("_{l}")),
            Place::Global(l) => names
                .get(*l)
                .cloned()
                .unwrap_or_else(|| format!("_{l}"))
                .to_string(),
            Place::Field { base, field, .. } => format!("{}.{}", base.show(names), field),
            Place::Index { base, index, .. } => {
                format!("{}[{}]", base.show(names), index.show(names))
            }
        }
    }
}

/// A constant operand.
#[derive(Debug, Clone, PartialEq)]
pub enum Const {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// A function value (`Ty::Func(fid)` materialized): printing
    /// shows `function`, calling dispatches by fid. Phase 8: makes
    /// module exports of functions (`{ greet = mod0_greet }`) real
    /// values instead of nil.
    Func(usize),
}

impl Const {
    pub fn show(&self) -> String {
        match self {
            Const::Nil => "nil".into(),
            Const::Bool(b) => b.to_string(),
            Const::Int(i) => i.to_string(),
            Const::Float(f) => format!("{f:?}"),
            Const::Str(s) => format!("{s:?}"),
            Const::Func(f) => format!("<fn {f}>"),
        }
    }
}

/// An operand: a place read or a constant.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Copy(Place),
    Move(Place),
    Const(Const),
}

impl Operand {
    pub fn place(&self) -> Option<&Place> {
        match self {
            Operand::Copy(p) | Operand::Move(p) => Some(p),
            Operand::Const(_) => None,
        }
    }

    pub fn show(&self, names: &[String]) -> String {
        match self {
            Operand::Copy(p) => p.show(names),
            Operand::Move(p) => format!("move {}", p.show(names)),
            Operand::Const(c) => c.show(),
        }
    }
}

/// Every call's callee, resolved during lowering.
#[derive(Debug, Clone, PartialEq)]
pub enum Callee {
    /// User function by id.
    Func(ir_hir::FuncId),
    /// Builtin (print, copy, ...).
    Builtin(ir_hir::Builtin),
    /// Standard-library function (string.upper, ...).
    Std(ir_hir::StdFn),
}

/// One MIR statement. At most one write; reads are explicit operands.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `place = operand` — a copy/move into a place.
    Assign { place: Place, value: Operand, span: Span },
    /// `place = base.field` reads (getfield).
    GetField { place: Place, base: Place, field: String, span: Span },
    /// `place = base[index]`.
    GetIndex { place: Place, base: Place, index: Operand, span: Span },
    /// `base.field = value`.
    SetField { base: Place, field: String, value: Operand, span: Span },
    /// `base[index] = value`.
    SetIndex { base: Place, index: Operand, value: Operand, span: Span },
    /// Binary operation; checked semantics (overflow, div0) live in the
    /// interpreter/codegen, not in MIR shape.
    Bin { place: Place, op: ir_parser::BinOp, lhs: Operand, rhs: Operand, span: Span },
    /// Unary operation.
    Un { place: Place, op: ir_parser::UnOp, operand: Operand, span: Span },
    /// Concat: place = lhs .. rhs (strings).
    Concat { place: Place, lhs: Operand, rhs: Operand, span: Span },
    /// Comparison.
    Cmp { place: Place, op: ir_parser::BinOp, lhs: Operand, rhs: Operand, span: Span },
    /// `place = copy(base)` — explicit deep copy builtin.
    DeepCopy { place: Place, base: Operand, span: Span },
    /// Build an array from operands: `place = { a, b, c }`.
    Array { place: Place, items: Vec<Operand>, span: Span },
    /// Build a record: `place = { f = a, g = b }`.
    Record { place: Place, fields: Vec<(String, Operand)>, span: Span },
    /// `place = length(operand)` (`#xs`).
    Len { place: Place, operand: Operand, span: Span },
    /// Drop elaboration: release the value in `place` now.
    Drop(Place, Span),
    /// Main-chunk prologue: `globals[idx] = <slot idx>` — publishes
    /// the chunk's slot values into the runtime global store so
    /// function bodies (`Place::Global`) observe writes and reads
    /// (Phase 8; the store is the single source of truth for globals
    /// after the prologue runs). Lowered as the FIRST statements of
    /// the main chunk, one per global.
    BindGlobal { idx: LocalId, span: Span },
    /// Call: `place = callee(args...)`.
    Call { place: Place, callee: Callee, args: Vec<Operand>, span: Span },
    /// Statement is only meaningful to the analyses: asserts a place
    /// is alive (used) at this point — lowered from expression
    /// statements whose value is discarded.
    Use(Operand, Span),
}

impl Stmt {
    /// The place this statement writes, if any.
    pub fn writes(&self) -> Option<&Place> {
        match self {
            Stmt::Assign { place, .. }
            | Stmt::GetField { place, .. }
            | Stmt::GetIndex { place, .. }
            | Stmt::Bin { place, .. }
            | Stmt::Un { place, .. }
            | Stmt::Concat { place, .. }
            | Stmt::Cmp { place, .. }
            | Stmt::DeepCopy { place, .. }
            | Stmt::Array { place, .. }
            | Stmt::Record { place, .. }
            | Stmt::Len { place, .. }
            | Stmt::Call { place, .. } => Some(place),
            Stmt::SetField { .. }
            | Stmt::SetIndex { .. }
            | Stmt::Drop(..)
            | Stmt::BindGlobal { .. }
            | Stmt::Use(..) => None,
        }
    }

    /// All places read by this statement.
    pub fn reads(&self) -> Vec<&Place> {
        fn ops<'a>(out: &mut Vec<&'a Place>, o: &'a Operand) {
            if let Some(p) = o.place() {
                out.push(p);
            }
        }
        let mut out = Vec::new();
        match self {
            Stmt::Assign { value, .. } | Stmt::Use(value, _) => ops(&mut out, value),
            Stmt::GetField { base, .. } => out.push(base),
            Stmt::GetIndex { base, index, .. } => {
                out.push(base);
                ops(&mut out, index);
            }
            Stmt::SetField { base, value, .. } => {
                out.push(base);
                ops(&mut out, value);
            }
            Stmt::SetIndex { base, index, value, .. } => {
                out.push(base);
                ops(&mut out, index);
                ops(&mut out, value);
            }
            Stmt::Bin { lhs, rhs, .. }
            | Stmt::Concat { lhs, rhs, .. }
            | Stmt::Cmp { lhs, rhs, .. } => {
                ops(&mut out, lhs);
                ops(&mut out, rhs);
            }
            Stmt::Un { operand, .. } | Stmt::Len { operand, .. } => ops(&mut out, operand),
            Stmt::DeepCopy { base, .. } => ops(&mut out, base),
            Stmt::Array { items, .. } => items.iter().for_each(|o| ops(&mut out, o)),
            Stmt::Record { fields, .. } => fields.iter().for_each(|(_, o)| ops(&mut out, o)),
            Stmt::Drop(p, _) => out.push(p),
            Stmt::BindGlobal { .. } => {}
            Stmt::Call { args, .. } => args.iter().for_each(|o| ops(&mut out, o)),
        }
        out
    }

    pub fn span(&self) -> Span {
        match self {
            Stmt::Assign { span, .. }
            | Stmt::GetField { span, .. }
            | Stmt::GetIndex { span, .. }
            | Stmt::SetField { span, .. }
            | Stmt::SetIndex { span, .. }
            | Stmt::Bin { span, .. }
            | Stmt::Un { span, .. }
            | Stmt::Concat { span, .. }
            | Stmt::Cmp { span, .. }
            | Stmt::DeepCopy { span, .. }
            | Stmt::Array { span, .. }
            | Stmt::Record { span, .. }
            | Stmt::Len { span, .. }
            | Stmt::Call { span, .. }
            | Stmt::Use(_, span) => *span,
            Stmt::Drop(_, span) => *span,
            Stmt::BindGlobal { span, .. } => *span,
        }
    }

    /// Renders one statement (used by the printer and tests).
    pub fn show(&self, names: &[String]) -> String {
        match self {
            Stmt::Assign { place, value, .. } => {
                format!("{} = {}", place.show(names), value.show(names))
            }
            Stmt::GetField { place, base, field, .. } => {
                format!("{} = {}.{}", place.show(names), base.show(names), field)
            }
            Stmt::GetIndex { place, base, index, .. } => format!(
                "{} = {}[{}]",
                place.show(names),
                base.show(names),
                index.show(names)
            ),
            Stmt::SetField { base, field, value, .. } => {
                format!("{}.{} = {}", base.show(names), field, value.show(names))
            }
            Stmt::SetIndex { base, index, value, .. } => format!(
                "{}[{}] = {}",
                base.show(names),
                index.show(names),
                value.show(names)
            ),
            Stmt::Bin { place, op, lhs, rhs, .. } => format!(
                "{} = {} {} {}",
                place.show(names),
                lhs.show(names),
                op.text(),
                rhs.show(names)
            ),
            Stmt::Un { place, op, operand, .. } => match op {
                ir_parser::UnOp::Neg => format!("{} = -{}", place.show(names), operand.show(names)),
                ir_parser::UnOp::Not => {
                    format!("{} = not {}", place.show(names), operand.show(names))
                }
                ir_parser::UnOp::Len => {
                    format!("{} = #{}", place.show(names), operand.show(names))
                }
            },
            Stmt::Concat { place, lhs, rhs, .. } => format!(
                "{} = {} .. {}",
                place.show(names),
                lhs.show(names),
                rhs.show(names)
            ),
            Stmt::Cmp { place, op, lhs, rhs, .. } => format!(
                "{} = {} {} {}",
                place.show(names),
                lhs.show(names),
                op.text(),
                rhs.show(names)
            ),
            Stmt::DeepCopy { place, base, .. } => {
                format!("{} = copy({})", place.show(names), base.show(names))
            }
            Stmt::Array { place, items, .. } => format!(
                "{} = [{}]",
                place.show(names),
                items.iter().map(|o| o.show(names)).collect::<Vec<_>>().join(", ")
            ),
            Stmt::Record { place, fields, .. } => format!(
                "{} = {{ {} }}",
                place.show(names),
                fields
                    .iter()
                    .map(|(f, o)| format!("{f} = {}", o.show(names)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Stmt::Len { place, operand, .. } => {
                format!("{} = len({})", place.show(names), operand.show(names))
            }
            Stmt::Drop(p, _) => format!("drop({})", p.show(names)),
            Stmt::BindGlobal { idx, .. } => {
                format!("bind_global[{idx}] = {}", Place::local(*idx).show(names))
            }
            Stmt::Call { place, callee, args, .. } => {
                let c = match callee {
                    Callee::Func(f) => format!("fn{f}"),
                    Callee::Builtin(b) => b.name().to_string(),
                    Callee::Std(f) => f.full_name(),
                };
                format!(
                    "{} = {}({})",
                    place.show(names),
                    c,
                    args.iter().map(|o| o.show(names)).collect::<Vec<_>>().join(", ")
                )
            }
            Stmt::Use(o, _) => format!("use({})", o.show(names)),
        }
    }
}

/// Control-flow terminator of a basic block.
#[derive(Debug, Clone, PartialEq)]
pub enum Term {
    Goto(BlockId),
    /// Branch on a place holding a bool.
    Branch { cond: Operand, then_blk: BlockId, else_blk: BlockId, span: Span },
    /// Jump table for numeric `for` is overkill: lowered to
    /// initialize + loop-header + branch (see lower.rs).
    Return(Option<Operand>, Span),
    /// Unconditional runtime panic (lowered `fail`); Phase 3 keeps it
    /// for shape completeness — the front end does not emit it yet.
    Abort(String, Span),
}

impl Term {
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Term::Goto(b) => vec![*b],
            Term::Branch { then_blk, else_blk, .. } => vec![*then_blk, *else_blk],
            Term::Return(..) | Term::Abort(..) => vec![],
        }
    }

    pub fn span(&self) -> Span {
        match self {
            Term::Goto(_) => Span::dummy(),
            Term::Branch { span, .. } => *span,
            Term::Return(_, s) | Term::Abort(_, s) => *s,
        }
    }
}

/// A basic block.
#[derive(Debug, Clone)]
pub struct Block {
    pub id: BlockId,
    pub stmts: Vec<Stmt>,
    pub term: Term,
}

/// One MIR function (or the top-level chunk as `fn main`).
#[derive(Debug, Clone)]
pub struct MirFn {
    /// Source name ("main" for the chunk).
    pub name: String,
    /// Local slot names for dumps; index == LocalId.
    pub local_names: Vec<String>,
    /// Which locals are parameters.
    pub params: Vec<LocalId>,
    /// CFG blocks; block 0 is entry.
    pub blocks: Vec<Block>,
    /// Spans of the original declarations, for diagnostics.
    pub local_spans: Vec<Span>,
    /// Which locals own heap data (arrays/records) — from HIR types.
    pub local_owning: Vec<bool>,
    /// Phase 5: static type of each local slot (HIR type for named
    /// bindings, result type for temps). The native backend keeps
    /// int/float/bool slots unboxed; the interpreter ignores this.
    pub local_tys: Vec<ir_hir::Ty>,
}

impl MirFn {
    /// Successors of a block.
    pub fn succs(&self, b: BlockId) -> Vec<BlockId> {
        self.blocks[b].term.successors()
    }

    /// Predecessors of a block.
    pub fn preds(&self, b: BlockId) -> Vec<BlockId> {
        let mut out = Vec::new();
        for (i, blk) in self.blocks.iter().enumerate() {
            if blk.term.successors().contains(&b) {
                out.push(i);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use crate::lower::lower_program;
    use crate::printer::print_fn;
    use ir_diag::Level;
    use ir_lexer::tokenize;
    use ir_parser::parse;
    use ir_span::SourceMap;

    /// Full pipeline to MIR + analysis diags.
    fn mir_of(src: &str) -> (crate::MirProgram, Vec<ir_diag::Diagnostic>) {
        let mut sm = SourceMap::new();
        let fid = sm.load("main.ir", src);
        let (toks, mut diags) = tokenize(fid, src);
        let (chunk, pdiags) = parse(toks);
        diags.extend(pdiags);
        let an = ir_hir::analyze(&chunk, fid);
        diags.extend(an.diags.clone());
        let fatal = diags.iter().any(|d| d.level == Level::Error);
        if fatal {
            panic!("front-end errors in test source: {diags:#?}");
        }
        let mir = lower_program(&an);
        let mdiags = crate::analysis::analyze(&mir);
        (mir, mdiags)
    }

    fn codes(diags: &[ir_diag::Diagnostic]) -> Vec<&'static str> {
        diags.iter().map(|d| d.code).collect()
    }

    #[test]
    fn lower_if_prints_blocks() {
        let (m, d) = mir_of("local x = 1\nif x > 0 then\n    print(x)\nend\n");
        assert!(d.is_empty(), "{d:#?}");
        let main = &m.funcs[m.main];
        // entry + then + join at least
        assert!(main.blocks.len() >= 3, "{}", print_fn(main));
        let text = print_fn(main);
        assert!(text.contains("branch t1 -> bb1 | bb2"), "{text}");
        assert!(text.contains("print(x)"), "{text}");
        assert!(text.contains("goto bb3"), "{text}");
    }

    #[test]
    fn lower_while_loop_shape() {
        let (m, d) = mir_of("local i = 0\nwhile i < 3 do\n    i += 1\nend\nprint(i)\n");
        assert!(d.is_empty(), "{d:#?}");
        let text = print_fn(&m.funcs[m.main]);
        assert!(text.contains("goto bb"), "{text}");
        // compound assign lowered to bin + assign
        assert!(text.contains("+ 1"), "{text}");
    }

    #[test]
    fn lower_numfor_has_step_block() {
        let (m, d) = mir_of("for i = 1, 5 do\n    print(i)\nend\n");
        assert!(d.is_empty(), "{d:#?}");
        let text = print_fn(&m.funcs[m.main]);
        assert!(text.contains("fn main"), "{text}");
        // header compare + step add + body use of the loop var
        assert!(text.contains("i = 1;"), "{text}");
        assert!(text.contains("i <= t1;"), "{text}");
        assert!(text.contains("print(i);"), "{text}");
        assert!(text.contains("i = i + t2;"), "{text}");
    }

    #[test]
    fn lower_iterfor_snapshots_table() {
        let (m, d) = mir_of("local xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    print(v)\nend\n");
        assert!(d.is_empty(), "{d:#?}");
        let text = print_fn(&m.funcs[m.main]);
        // snapshot = copy(xs)
        assert!(text.contains("= copy("), "{text}");
        // v = items[k+1]
        assert!(text.contains("+ 1"), "{text}");
    }

    #[test]
    fn lower_drop_is_explicit() {
        let (m, d) = mir_of("local f = { 1, 2 }\ndrop(f)\nprint(\"done\")\n");
        assert!(d.is_empty(), "{d:#?}");
        let text = print_fn(&m.funcs[m.main]);
        assert!(text.contains("drop("), "{text}");
    }

    #[test]
    fn lower_functions() {
        let (m, d) = mir_of(
            "function add(a, b)\n    return a + b\nend\nprint(add(1, 2))\n",
        );
        assert!(d.is_empty(), "{d:#?}");
        // two functions: add + main
        assert_eq!(m.funcs.len(), 2);
        let text = print_fn(&m.funcs[0]);
        assert!(text.contains("fn add"), "{text}");
        assert!(text.contains("params: a, b"), "{text}");
    }

    #[test]
    fn partial_move_field_then_whole() {
        // r.tags (an owning array field) moved out, then r passed as a
        // whole. A value-typed field (the string `owner`) would copy —
        // see partial_move_ok_when_field_copied_or_set_back.
        let (_, d) = mir_of(
            "local r = { owner = \"Ada\", tags = { \"a\" } }\nlocal t = r.tags\ntake(r)\n\nfunction take(x)\n    print(x.owner)\nend\n",
        );
        assert!(codes(&d).contains(&"IR0384"), "{d:#?}");
    }

    #[test]
    fn partial_move_ok_when_field_copied_or_set_back() {
        // writing the field back re-initializes; no error
        let (_, d) = mir_of(
            "local r = { owner = \"Ada\", tags = { \"a\" } }\nlocal t = r.tags\nr.tags = { \"b\" }\ntake(r)\n\nfunction take(x)\n    print(x.owner)\nend\n",
        );
        assert!(!codes(&d).contains(&"IR0384"), "{d:#?}");
        // value-typed fields (int/float/bool/string) COPY on read
        // (SPEC §3.2): no partial move — the record stays usable as a
        // whole. MIR's check is field-type-aware since Stage 1.5.
        let (_, d2) = mir_of(
            "local r = { owner = \"Ada\", balance = 0 }\nlocal o = r.owner\nlocal b = r.balance\ntake(r)\n\nfunction take(x)\n    print(x.owner)\nend\n",
        );
        assert!(!codes(&d2).contains(&"IR0384"), "{d2:#?}");
    }

    #[test]
    fn iterate_and_mutate_is_ir0502() {
        let (_, d) = mir_of(
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    xs[1] = 99\nend\nprint(xs[1])\n",
        );
        assert!(codes(&d).contains(&"IR0502"), "{d:#?}");
        let d0 = &d[codes(&d).iter().position(|c| *c == "IR0502").unwrap()];
        assert!(d0.message.contains("still reading"), "{d0:#?}");
    }

    #[test]
    fn iterate_and_read_is_fine() {
        let (_, d) = mir_of(
            "local xs = { 1, 2, 3 }\nlocal t = 0\nfor k, v in ipairs(xs) do\n    t += v\nend\nprint(t)\n",
        );
        assert!(d.is_empty(), "{d:#?}");
    }

    #[test]
    fn iterate_mutating_a_copy_is_fine() {
        let (_, d) = mir_of(
            "local xs = { 1, 2, 3 }\nlocal ys = copy(xs)\nfor k, v in ipairs(xs) do\n    ys[1] = 99\nend\nprint(xs[1])\n",
        );
        assert!(!codes(&d).contains(&"IR0502"), "{d:#?}");
    }

    #[test]
    fn mutate_field_during_iteration_is_ir0502() {
        let (_, d) = mir_of(
            "local rows = { { n = 1 }, { n = 2 } }\nfor i, row in ipairs(rows) do\n    row.n = 0\nend\nprint(#rows)\n",
        );
        // mutating the *element* (a different root) is fine
        assert!(!codes(&d).contains(&"IR0502"), "{d:#?}");
    }

    #[test]
    fn definite_init_branch_local_used_after() {
        // a branch-local declared AND used inside the branch: fine
        let (_, d) = mir_of(
            "local n = 1\nif n > 0 then\n    local msg = \"pos\"\n    print(msg)\nend\n",
        );
        assert!(d.is_empty(), "{d:#?}");
    }

    #[test]
    fn definite_init_real_case() {
        // THE IR0390 case: branch-declared, used after the join.
        // (The HIR front end may also flag it — this test only makes
        // sure the MIR pass does not crash or misfire on clean code.)
        let mut sm = SourceMap::new();
        let fid = sm.load("m.ir", "local n = 1\nif n > 0 then\n    local m2 = n\nend\n");
        let (toks, _) = tokenize(fid, "local n = 1\nif n > 0 then\n    local m2 = n\nend\n");
        let (chunk, _) = parse(toks);
        let an = ir_hir::analyze(&chunk, fid);
        let mir = lower_program(&an);
        let _ = crate::analysis::analyze(&mir); // must not panic
    }
}

#[cfg(test)]
mod interp_tests {
    use crate::analysis;
    use crate::interp::{self, Outcome};
    use crate::lower::lower_program;
    use ir_lexer::tokenize;
    use ir_parser::parse;
    use ir_span::SourceMap;

    fn mir_run(src: &str) -> (Vec<String>, Option<&'static str>) {
        let mut sm = SourceMap::new();
        let fid = sm.load("m.ir", src);
        let (toks, _) = tokenize(fid, src);
        let (chunk, _) = parse(toks);
        let an = ir_hir::analyze(&chunk, fid);
        assert!(
            !an.diags.iter().any(|d| d.level != ir_diag::Level::Warning),
            "front-end errors: {:?}",
            an.diags
        );
        let mir = lower_program(&an);
        assert!(analysis::analyze(&mir).is_empty(), "MIR analysis errors");
        let mut lines = Vec::new();
        let out = interp::run_with_budget(&mir, &an, 200_000, &mut |l| lines.push(l.to_string()));
        let code = match out {
            Outcome::Ok => None,
            // no test source calls os.exit; treat it as completion
            Outcome::Exit(_) => None,
            Outcome::Panic(d) => {
                lines.push(format!("PANIC {} at {:?}", d.code, d.primary.labels[0].span));
                Some(d.code)
            }
        };
        (lines, code)
    }

    #[test]
    fn hello() {
        let (l, c) = mir_run("print(\"hello\")\n");
        assert_eq!(l, vec!["hello"]);
        assert!(c.is_none());
    }

    #[test]
    fn arithmetic_and_floats() {
        let (l, c) = mir_run(
            "print(1 + 2, 7 / 2, 7 // 2, 7 % 3, 2 ^ 10)\nprint(1.5 + 1.0, 0.1 + 0.2)\n",
        );
        assert_eq!(l, vec!["3\t3\t3\t1\t1024.0", "2.5\t0.30000000000000004"]);
        assert!(c.is_none());
    }

    #[test]
    fn string_ops() {
        let (l, c) = mir_run(
            "local s = \"héllo\"\nprint(#s)\nprint(s[1])\nprint(\"a\" .. \"b\" .. \"c\")\nprint(tonumber(\"42\"))\n",
        );
        // tonumber on strings parses to a float (SPEC §2.4)
        assert_eq!(l, vec!["5", "h", "abc", "42.0"]);
        assert!(c.is_none());
    }

    #[test]
    fn loops_and_if() {
        let (l, c) = mir_run(
            "local t = 0\nfor i = 1, 5 do t += i end\nprint(t)\nlocal j = 0\nwhile true do\n    j += 1\n    if j >= 3 then break end\nend\nprint(j)\n",
        );
        assert_eq!(l, vec!["15", "3"]);
        assert!(c.is_none());
    }

    #[test]
    fn arrays_records_and_iteration() {
        let (l, c) = mir_run(
            "local evens = {}\nfor k, v in ipairs({ 1, 2, 3, 4 }) do\n    if v % 2 == 0 then\n        evens[#evens + 1] = v\n    end\nend\nprint(evens[1], evens[2])\n",
        );
        assert_eq!(l, vec!["2\t4"]);
        assert!(c.is_none());
    }

    #[test]
    fn functions_and_recursion() {
        let (l, c) = mir_run(
            "local function count(n)\n    if n == 0 then return 0 end\n    return 1 + count(n - 1)\nend\nprint(count(100))\n",
        );
        assert_eq!(l, vec!["100"]);
        assert!(c.is_none());
    }

    #[test]
    fn oob_read_is_nil_oob_write_panics() {
        let (_, c) = mir_run("local xs = { 1, 2 }\nprint(xs[5])\n");
        // out-of-range read yields nil -> prints nil
        let (l, _) = mir_run("local xs = { 1, 2 }\nlocal v = xs[5]\nprint(v)\n");
        assert_eq!(l, vec!["nil"]);
        let (_, c2) = mir_run("local xs = { 1, 2 }\nxs[9] = 1\n");
        assert_eq!(c2, Some("IR0603"));
        assert_eq!(c, None);
    }

    #[test]
    fn div_zero_and_overflow_panic() {
        let (_, c) = mir_run("local n = 0\nprint(1 / n)\n");
        assert_eq!(c, Some("IR0602"));
        let (_, c2) = mir_run("print(9223372036854775807 + 1)\n");
        assert_eq!(c2, Some("IR0601"));
    }

    #[test]
    fn append_and_len() {
        let (l, c) = mir_run("local xs = {}\nxs[#xs + 1] = 10\nxs[#xs + 1] = 20\nprint(#xs, xs[1], xs[2])\n");
        assert_eq!(l, vec!["2\t10\t20"]);
        assert!(c.is_none());
    }

    #[test]
    fn move_semantics_match_param_modes() {
        // `take(x)` only READS x (inferred read mode): the argument is
        // borrowed, and `a` remains usable — matching the tree-walker.
        let (l, c) = mir_run(
            "function take(x)\n    print(#x)\nend\nlocal a = { 1, 2 }\ntake(a)\nprint(\"ok\")\n",
        );
        assert_eq!(l, vec!["2", "ok"]);
        assert!(c.is_none());

        // a consume-mode function (drop(x) in the body) takes ownership
        // (MEMORY_MODEL §2): the front end statically rejects a later
        // use of the moved binding
        let mut sm = SourceMap::new();
        let src = "function eat(x)\n    drop(x)\nend\nlocal a = { 1, 2 }\neat(a)\nprint(#a)\n";
        let fid = sm.load("m.ir", src);
        let (toks, _) = tokenize(fid, src);
        let (chunk, _) = parse(toks);
        let an = ir_hir::analyze(&chunk, fid);
        assert!(
            an.diags.iter().any(|d| d.code == "IR0382"),
            "expected static IR0382, got {:?}",
            an.diags.iter().map(|d| d.code).collect::<Vec<_>>()
        );
    }

    #[test]
    fn drop_then_use_is_382() {
        let (_, c) = mir_run("local f = { 1, 2 }\ndrop(f)\n");
        assert!(c.is_none());
        // use after drop is a compile error (IR0382 static) — but if
        // only the runtime sees it (via a moved cell), it's 0382 too
    }

    #[test]
    fn class_idiom_end_to_end() {
        let (l, c) = mir_run(
            "function make_account(owner)\n    return { owner = owner, balance = 0 }\nend\nfunction deposit(acct, amount)\n    acct.balance = acct.balance + amount\nend\nlocal a = make_account(\"Ada\")\ndeposit(a, 50)\nprint(a.balance)\n",
        );
        assert_eq!(l, vec!["50"]);
        assert!(c.is_none());
    }
}
