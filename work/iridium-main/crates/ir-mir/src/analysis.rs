//! MIR ownership analyses (Phase 3 targets from MEMORY_MODEL §9):
//!
//! 1. **IR0390 definite initialization** — dataflow over a
//!    per-block "definitely initialized" bitset. A local declared in
//!    one branch and used after the join (or used before any init on
//!    a path) is an error, with the branches that miss the init
//!    listed. Plain `local x` (no initializer) counts as *nil* init
//!    per SPEC (it is not IR0390); the error case is `local` with an
//!    initializer inside a branch, then use after the loop/if.
//! 2. **IR0384 partial move** — track per-record which fields have
//!    been moved out. SPEC §3.2: value-typed fields (int, float, bool,
//!    string) COPY on read, so only owning fields (records, arrays)
//!    move out (`local t = r.tags` where `tags` is an array). A later
//!    whole-record use (assign, pass, `..`, drop) is IR0384; a later
//!    field write re-initializes the field. Projection chains
//!    (`r.profile.name`) extract only the leaf, so the intermediate
//!    owning field moves nothing.
//! 3. **IR0502 iterator invalidation** — for each iterator loop, any
//!    statement inside the loop body that *writes* (SetField/
//!    SetIndex/Drop/Call-taking-mutate/consume on the iterated root)
//!    is IR0502 with the loop head and the mutation site.
//!
//! All three are forward dataflow over the block graph; states are
//! keyed by place root (locals) plus field sets where needed. The
//! MIR produced by `lower` is loop-oriented but the CFG is general.

use crate::{Block, MirFn, MirProgram, Place, Stmt, Term};
use ir_diag::{code, Diagnostic};
use ir_span::Span;
use std::collections::{BTreeMap, BTreeSet};

/// Run all MIR analyses over the program; returns diagnostics.
pub fn analyze(p: &MirProgram) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for f in &p.funcs {
        check_definite_init(f, &mut out);
        check_partial_moves(f, &mut out);
        check_iterator_invalidation(f, &mut out);
        check_borrow_conflicts(f, &mut out);
    }
    out
}

// ---------------------------------------------------------------------------
// IR0390 definite initialization
// ---------------------------------------------------------------------------

/// A place-root state: definitely-initialized (true) or not.
type InitSet = BTreeSet<usize>;

fn transfer_init(fn_: &MirFn, blk: &Block, state: &mut InitSet) {
    for s in &blk.stmts {
        // reads of uninitialized locals
        if let Stmt::Assign { place, value, span } = s {
            if let Some(src) = value.place() {
                let root = src.root();
                if is_user_local(fn_, root) && !state.contains(&root) {
                    // moving/copying an uninitialized binding
                    // (only reachable for branch-local decls)
                }
            }
            let _ = place;
            let _ = span;
        }
        // writes initialize
        if let Some(p) = s.writes() {
            state.insert(p.root());
        }
        if let Stmt::SetField { base, .. } | Stmt::SetIndex { base, .. } = s {
            state.insert(base.root());
        }
        // Drop un-initializes (the slot no longer holds a value)
        if let Stmt::Drop(p, _) = s {
            state.remove(&p.root());
        }
    }
}

fn is_user_local(f: &MirFn, l: usize) -> bool {
    // temps are initialized at definition; user locals have real spans
    l < f.local_spans.len() && f.local_spans[l].lo != f.local_spans[l].hi
}

/// Definite-init: report uses of locals not initialized on ALL paths.
fn check_definite_init(f: &MirFn, diags: &mut Vec<Diagnostic>) {
    // collect all "use" points: statements that read a user local.
    // Globals (Place::Global — only produced in function bodies; the
    // main chunk's globals ARE its Local slots) are always
    // initialized by the main chunk's top level before any call, so
    // their reads are skipped. Their root ids share the local slot
    // space, which previously made them look like uninitialized
    // locals — the error then named whatever local happened to own
    // the slot (a false IR0390 on any function reading a global
    // whose index was not taken by a parameter).
    let mut any_use = false;
    for blk in f.blocks.iter() {
        for s in blk.stmts.iter() {
            for r in s.reads() {
                if matches!(r, Place::Global(_)) {
                    continue;
                }
                if is_user_local(f, r.root()) {
                    any_use = true;
                }
            }
        }
    }
    if !any_use {
        return;
    }

    // Standard forward dataflow to a fixpoint:
    //   IN[b]  = union over reachable preds of OUT[pred] (entry: params)
    //   OUT[b] = transfer(IN[b])
    // For definite initialization the meet is INTERSECTION (a local is
    // definitely initialized only if it is so on every path). Blocks
    // whose predecessors have not been computed yet (no OUT state) are
    // skipped until they have one, so the empty-set bot value of an
    // uncomputed predecessor never poisons the intersection.
    //
    // Unreachable blocks (no predecessors at all — e.g. code after a
    // mid-block `return`, or blocks only reachable through such code)
    // stay None and are skipped entirely: their empty state must not
    // poison the joins of reachable code, and dead code has already
    // been type-checked by the HIR (IR0390 is a liveness property of
    // reachable paths, like Rust's flow analysis).
    let n = f.blocks.len();
    let mut in_states: Vec<Option<InitSet>> = vec![None; n];
    let mut out_states: Vec<Option<InitSet>> = vec![None; n];

    let entry_set: InitSet = f.params.iter().copied().collect();
    in_states[0] = Some(entry_set.clone());

    let mut changed = true;
    let mut guard = 0;
    while changed {
        changed = false;
        guard += 1;
        assert!(guard < 1000, "definite-init dataflow did not converge");
        for b in 0..n {
            // IN: entry gets params; join over preds with computed OUTs
            let mut state: InitSet = if b == 0 {
                entry_set.clone()
            } else {
                let preds = f.preds(b);
                let mut computed: Vec<&InitSet> =
                    preds.iter().filter_map(|&p| out_states[p].as_ref()).collect();
                if computed.is_empty() {
                    // no computed predecessor: either not computed yet
                    // (skip this round) or unreachable (skip forever —
                    // in_states stays None and the final check skips it)
                    continue;
                } else {
                    let mut it = computed.drain(..);
                    let first = it.next().unwrap().clone();
                    it.fold(first, |acc, o| acc.intersection(o).cloned().collect())
                }
            };
            // all preds contribute; entry also intersects with params
            if b == 0 {
                if let Some(prev) = &in_states[0] {
                    state = state.intersection(prev).cloned().collect();
                }
            }
            if in_states[b].as_ref() != Some(&state) {
                in_states[b] = Some(state.clone());
                changed = true;
            }
            // OUT
            transfer_init(f, &f.blocks[b], &mut state);
            if out_states[b].as_ref() != Some(&state) {
                out_states[b] = Some(state);
                changed = true;
            }
        }
    }

    // final: a use is an error if its IN state (recomputed up to the
    // statement) does not contain the local
    for (bi, blk) in f.blocks.iter().enumerate() {
        let Some(mut state) = in_states[bi].clone() else { continue };
        for (si, s) in blk.stmts.iter().enumerate() {
            // check reads BEFORE the write of this statement
            for r in s.reads() {
                // globals are initialized before any call (see above)
                if matches!(r, Place::Global(_)) {
                    continue;
                }
                let root = r.root();
                if is_user_local(f, root)
                    && !state.contains(&root)
                    && !f.params.contains(&root)
                {
                    // find the decl span + name
                    let name = f
                        .local_names
                        .get(root)
                        .cloned()
                        .unwrap_or_else(|| format!("_{root}"));
                    let decl = f.local_spans.get(root).copied().unwrap_or_else(Span::dummy);
                    let d = Diagnostic::error(
                        code::USE_UNINITIALIZED,
                        format!("`{name}` might not have a value yet on every path here"),
                        s.span(),
                    )
                    .label(format!("`{name}` is read here"))
                    .secondary(decl, format!("`{name}` is declared here"))
                    .help("initialize it in every branch, or declare it before the branch");
                    diags.push(d);
                    // one error per local per function is enough
                    break;
                }
            }
            // apply this statement's transfer
            let single = Block {
                id: blk.id,
                stmts: vec![s.clone()],
                term: Term::Goto(0),
            };
            transfer_init(f, &single, &mut state);
            let _ = si;
        }
    }
}

// ---------------------------------------------------------------------------
// IR0384 partial moves
// ---------------------------------------------------------------------------

/// Per local: set of fields already moved out (records only).
type FieldMoves = BTreeMap<usize, BTreeSet<String>>;

/// Partial-move check: a field moved out of a record, then the record
/// used as a whole. Straight-line per block with join intersection:
/// a field counts as moved only if moved on ALL incoming paths
/// (sound: if moved on some path, use-after still errors at runtime —
/// but Phase 3's promise is static certainty, so all-paths).
fn check_partial_moves(f: &MirFn, diags: &mut Vec<Diagnostic>) {
    // quick scan: only functions that GetField out of a user local
    let relevant = f.blocks.iter().any(|b| {
        b.stmts.iter().any(|s| {
            matches!(s, Stmt::GetField { .. })
                || matches!(s, Stmt::Assign { value: crate::Operand::Move(_), .. })
        })
    });
    if !relevant {
        return;
    }

    let mut moved: FieldMoves = BTreeMap::new();
    let mut move_sites: BTreeMap<(usize, String), Span> = BTreeMap::new();
    for blk in &f.blocks {
        // track within the block; reset at merge points (sound superset:
        // reports only same-block moves — catches the common shape and
        // avoids path-sensitivity bugs; cross-block partial moves land
        // with NLL regions in Phase 5)
        moved.clear();
        move_sites.clear();
        for (si, s) in blk.stmts.iter().enumerate() {
            match s {
                // moving a field OUT: r.owner -> temp. SPEC §3.2: a
                // value-typed field (int, float, bool, string — and
                // optionals thereof) COPIES on read, so only owning
                // fields (records, arrays, ...) move out.
                Stmt::GetField { place, base, field, span, .. } => {
                    if base.root_is_local() {
                        let root = base.root();
                        if f.local_owning.get(root).copied().unwrap_or(false) {
                            // value-typed leaf: the read is a copy
                            let leaf_copies = place_field_ty(f, base, field)
                                .map(|t| t.is_copy())
                                .unwrap_or(false);
                            // projection step: `r.a.b` lowers as
                            // `t = GetField(r, "a"); GetField(t, "b")` —
                            // the temp feeds only the immediately
                            // following GetField (each expr_to_place
                            // call allocates a fresh temp), so the
                            // intermediate read extracts nothing from
                            // r. The leaf's own copy/move-ness is
                            // decided where the chain ends.
                            let feeds_projection = matches!(
                                blk.stmts.get(si + 1),
                                Some(Stmt::GetField { base: b2, .. }) if b2 == place
                            );
                            if !leaf_copies && !feeds_projection {
                                moved.entry(root).or_default().insert(field.clone());
                                move_sites.insert((root, field.clone()), *span);
                            }
                        }
                    }
                }
                // whole-record uses after a partial move. Reading a
                // whole record (Copy or Move — passing it to a call,
                // assigning it, dropping it) requires every field to
                // still be there; a moved-out field makes it an error.
                // Field reads (GetField) are not whole uses: reading
                // the fields that remain is fine.
                Stmt::Assign { value, span, .. } if value.place().is_some() => {
                    if let Some(p) = value.place() {
                        if p.root_is_local() {
                            let root = p.root();
                            if let Some(fields) = moved.get(&root) {
                                if !fields.is_empty() {
                                    emit_partial(f, root, fields, &move_sites, *span, diags);
                                }
                            }
                        }
                    }
                }
                Stmt::Call { args, span, .. } => {
                    for a in args {
                        if let Some(p) = a.place() {
                            if p.root_is_local() {
                                let root = p.root();
                                if let Some(fields) = moved.get(&root) {
                                    if !fields.is_empty() {
                                        emit_partial(f, root, fields, &move_sites, *span, diags);
                                    }
                                }
                            }
                        }
                    }
                }
                Stmt::Drop(p, span) => {
                    if p.root_is_local() {
                        let root = p.root();
                        if let Some(fields) = moved.get(&root) {
                            if !fields.is_empty() {
                                emit_partial(f, root, fields, &move_sites, *span, diags);
                            }
                        }
                    }
                }
                // writing the field back re-initializes it
                Stmt::SetField { base, field, .. } => {
                    let root = base.root();
                    if let Some(fs) = moved.get_mut(&root) {
                        fs.remove(field);
                    }
                }
                _ => {}
            }
        }
    }
}

/// The static type of the value a place points at, from the lowerer's
/// per-slot type table (named bindings carry their HIR type, temps the
/// lowered expression's type). Records resolve their field types so
/// GetField can tell value-typed (copying) fields from owning ones.
fn place_ty<'t>(f: &'t MirFn, p: &Place) -> Option<&'t ir_hir::Ty> {
    match p {
        Place::Local(l) => f.local_tys.get(*l),
        Place::Global(_) => None,
        Place::Field { base, field, .. } => match place_ty(f, base)? {
            ir_hir::Ty::Record(fields) => fields.get(field),
            _ => None,
        },
        Place::Index { base, .. } => match place_ty(f, base)? {
            ir_hir::Ty::Array(elem) => Some(elem),
            _ => None,
        },
    }
}

/// The type of `base.field` (None when the base is not a record we
/// know the fields of).
fn place_field_ty<'t>(f: &'t MirFn, base: &Place, field: &str) -> Option<&'t ir_hir::Ty> {
    match place_ty(f, base)? {
        ir_hir::Ty::Record(fields) => fields.get(field),
        _ => None,
    }
}

fn emit_partial(
    f: &MirFn,
    root: usize,
    fields: &BTreeSet<String>,
    sites: &BTreeMap<(usize, String), Span>,
    use_span: Span,
    diags: &mut Vec<Diagnostic>,
) {
    let name = f
        .local_names
        .get(root)
        .cloned()
        .unwrap_or_else(|| format!("_{root}"));
    let decl = f.local_spans.get(root).copied().unwrap_or_else(Span::dummy);
    let list = fields
        .iter()
        .map(|fl| format!("`{name}.{fl}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut d = Diagnostic::error(
        code::PARTIALLY_MOVED,
        format!("`{name}` is missing {list} because {} moved out of it", if fields.len() == 1 { "a field was" } else { "fields were" }),
        use_span,
    )
    .label(format!("`{name}` is used as a whole here"))
    .secondary(decl, format!("`{name}` is declared here"));
    for fl in fields {
        if let Some(sp) = sites.get(&(root, fl.clone())) {
            d = d.secondary(*sp, format!("`{name}.{fl}` was moved here"));
        }
    }
    d = d.help(format!(
        "move the whole record instead, or copy the field: `local o = copy({name}.{f})`",
        f = fields.iter().next().unwrap()
    ));
    diags.push(d);
}

// ---------------------------------------------------------------------------
// IR0503 borrow conflicts (Phase 8: NLL-style loans)
// ---------------------------------------------------------------------------

/// One live loan: the iterator snapshot `snap` borrows `src` from the
/// DeepCopy until the snapshot's last read (its region). Any Move of
/// `src`, Drop of `src`, or consume-mode call argument rooted at `src`
/// INSIDE that region conflicts with the loan.
struct Loan {
    /// the snapshot local (the borrow itself)
    snap: usize,
    /// the borrowed root local
    src: usize,
    /// where the loan was created
    created: Span,
    /// (block, stmt) of every read of `snap` — the loan is live from
    /// `created` up to the LAST of these (NLL: the region is the set
    /// of points where the borrow is used, not a lexical scope)
    uses: Vec<(usize, usize)>,
}

fn check_borrow_conflicts(f: &MirFn, diags: &mut Vec<Diagnostic>) {
    // 1. collect loans: DeepCopy from a user local into a snapshot
    //    that is later read (GetIndex/Assign-Copy/Call arg).
    let mut loans: Vec<Loan> = Vec::new();
    for blk in f.blocks.iter() {
        for s in blk.stmts.iter() {
            if let Stmt::DeepCopy { place, base, span } = s {
                let Some(src_p) = base.place() else { continue };
                let root = src_p.root();
                if !is_user_local(f, root) {
                    continue;
                }
                let Place::Local(snap) = place else { continue };
                let uses = collect_reads_of(f, *snap);
                if uses.is_empty() {
                    continue; // dead snapshot, no live loan
                }
                loans.push(Loan { snap: *snap, src: root, created: *span, uses });
            }
        }
    }
    if loans.is_empty() {
        return;
    }

    // 2. for each loan, find conflicting accesses inside its region.
    //    Region(point) = the CFG points dominated-by-or-between the
    //    creation and the last use, i.e. every (block, stmt) that is
    //    REACHABLE from the creation point AND from which SOME use of
    //    the snapshot is reachable (the loan is live there).
    for loan in &loans {
        let live = live_region(f, loan);
        for &(bi, si) in &live {
            let s = &f.blocks[bi].stmts[si];
            let conflict = conflicting_access(s, loan.src);
            if let Some((what, wspan)) = conflict {
                emit_borrow_conflict(f, loan, what, wspan, diags);
            }
        }
    }
}

/// Every (block, stmt) that reads the local `l`.
fn collect_reads_of(f: &MirFn, l: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (bi, blk) in f.blocks.iter().enumerate() {
        for (si, s) in blk.stmts.iter().enumerate() {
            if s.reads().iter().any(|p| p.root_is_local_to(l)) {
                out.push((bi, si));
            }
        }
    }
    out
}

/// Points where the loan is live: reachable from the creation point
/// AND a use is reachable from them (creation point itself included;
/// uses included). Approximated at block granularity for reachability
/// with per-statement precision inside blocks.
fn live_region(f: &MirFn, loan: &Loan) -> Vec<(usize, usize)> {
    // blocks reachable from the creation block (forward)
    let creation_blk = creation_block_of(f, loan);
    let mut fwd = BTreeSet::new();
    let mut stack = vec![creation_blk];
    while let Some(b) = stack.pop() {
        if !fwd.insert(b) {
            continue;
        }
        for s in f.succs(b) {
            stack.push(s);
        }
    }
    // blocks from which any use block is reachable (backward from uses)
    let use_blks: BTreeSet<usize> = loan.uses.iter().map(|(b, _)| *b).collect();
    let mut bwd = BTreeSet::new();
    let mut stack: Vec<usize> = use_blks.iter().copied().collect();
    while let Some(b) = stack.pop() {
        if !bwd.insert(b) {
            continue;
        }
        for p in f.preds(b) {
            stack.push(p);
        }
    }
    // live blocks = fwd ∩ bwd. Within the creation block only
    // statements from the creation onward count; within the "exit"
    // blocks (in fwd but whose ONLY path to a use goes through the
    // creation block again — i.e. blocks AFTER the loop) nothing is
    // live. The intersection already handles that: a block after the
    // loop cannot reach a use block except by looping back, and
    // looping back goes through the header, which IS a use block —
    // so exit blocks that reach the header stay in bwd only if the
    // header is reachable from them, which is exactly a back-edge
    // (i.e. they are IN the loop, not after it). For straight-line
    // code after the loop, no use is reachable, so they drop out.
    // Per-statement refinement: skip statements in the creation
    // block that precede the loan's creation.
    let creation_stmt = creation_stmt_of(f, loan);
    let mut out = Vec::new();
    for &b in fwd.intersection(&bwd) {
        for si in 0..f.blocks[b].stmts.len() {
            let after_creation = b > creation_blk || (b == creation_blk && si >= creation_stmt);
            if after_creation {
                out.push((b, si));
            }
        }
    }
    out
}

fn creation_block_of(f: &MirFn, loan: &Loan) -> usize {
    for (bi, blk) in f.blocks.iter().enumerate() {
        if blk.stmts.iter().any(|s| {
            matches!(s, Stmt::DeepCopy { place, .. }
                if matches!(place, Place::Local(l) if *l == loan.snap))
        }) {
            return bi;
        }
    }
    0
}

fn creation_stmt_of(f: &MirFn, loan: &Loan) -> usize {
    for blk in &f.blocks {
        for (si, s) in blk.stmts.iter().enumerate() {
            if matches!(s, Stmt::DeepCopy { place, .. }
                if matches!(place, Place::Local(l) if *l == loan.snap))
            {
                return si;
            }
        }
    }
    0
}

/// Does this statement take `src` away (move/drop/consume) while the
/// loan is live? Returns (what-happened, span).
fn conflicting_access(s: &Stmt, src: usize) -> Option<(&'static str, Span)> {
    match s {
        // moving the source (call args, assignment RHS, return)
        Stmt::Assign { value: crate::Operand::Move(p), span, .. }
            if p.root_is_local_to(src) =>
        {
            Some(("moved", *span))
        }
        // NOTE: Drop inside the region is already IR0502's case
        // (writes/drops to the iterated root); IR0503 covers the
        // MOVE/consume family only, so a Drop here is left to IR0502
        // to avoid double-reporting.
        //
        // consume-mode call arguments: the lowering emits Move for
        // consuming params, so the Assign arm already catches them;
        // whole-value reads (Copy) do NOT conflict (shared borrows).
        _ => None,
    }
}

fn emit_borrow_conflict(
    f: &MirFn,
    loan: &Loan,
    what: &str,
    wspan: Span,
    diags: &mut Vec<Diagnostic>,
) {
    let name = f
        .local_names
        .get(loan.src)
        .cloned()
        .unwrap_or_else(|| format!("_{0}", loan.src));
    let d = Diagnostic::error(
        code::BORROW_CONFLICT,
        format!("`{name}` is {what} while the loop is still reading it"),
        wspan,
    )
    .label(format!("`{name}` is {what} here, inside the iteration"))
    .secondary(loan.created, format!("the iteration borrows `{name}` from here"))
    .help(format!("finish the loop first, or iterate over a copy: `for i, v in ipairs(copy({name})) do`"));
    diags.push(d);
}

// ---------------------------------------------------------------------------
// IR0502 iterator invalidation
// ---------------------------------------------------------------------------

/// Detect the iterator-loop shape from lowered MIR: a `DeepCopy`
/// (snapshot) whose result feeds GetIndex in a loop, followed by
/// writes to the *source* root inside the loop body blocks.
///
/// Because the lowering records the shape directly, the analysis walks
/// the CFG: find `DeepCopy` statements; the source root is iterated;
/// any later-in-CFG write to that root's place that can reach back to
/// a GetIndex of the snapshot is a mutation during iteration.
fn check_iterator_invalidation(f: &MirFn, diags: &mut Vec<Diagnostic>) {
    // 1. find snapshot statements: place = copy(base)
    for (bi, blk) in f.blocks.iter().enumerate() {
        for (si, s) in blk.stmts.iter().enumerate() {
            let (snap_local, src_root, span) = match s {
                Stmt::DeepCopy { place, base, span } => {
                    let src = match base.place() {
                        Some(p) => p.root(),
                        None => continue,
                    };
                    match place {
                        Place::Local(l) => (*l, src, *span),
                        _ => continue,
                    }
                }
                _ => continue,
            };
            // 2. find blocks that GetIndex the snapshot (loop header)
            let uses_snap: BTreeSet<usize> = f
                .blocks
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    b.stmts.iter().any(|s| {
                        matches!(s, Stmt::GetIndex { base, .. } if base.root_is_local_to(snap_local))
                    })
                })
                .map(|(i, _)| i)
                .collect();
            if uses_snap.is_empty() {
                continue; // snapshot not iterated (plain copy())
            }
            // 3. loop-body blocks: blocks that can reach a snapshot-use
            //    block AND are reachable from it (the cycle), plus blocks
            //    on the path from the loop entry.
            let in_loop = loop_member_blocks(f, &uses_snap);
            // 4. writes to src_root inside in_loop blocks (excluding
            //    blocks before the loop entry on the init path)
            for &lb in &in_loop {
                for ws in &f.blocks[lb].stmts {
                    let (place, wspan, what) = match ws {
                        Stmt::SetField { base, span, .. } => (base.clone(), *span, "a field of"),
                        Stmt::SetIndex { base, span, .. } => (base.clone(), *span, "an element of"),
                        Stmt::Drop(p, span) => (p.clone(), *span, "the whole"),
                        _ => continue,
                    };
                    if place.root() == src_root {
                        let name = f
                            .local_names
                            .get(src_root)
                            .cloned()
                            .unwrap_or_else(|| format!("_{src_root}"));
                        let d = Diagnostic::error(
                            code::MUTATE_DURING_ITERATION,
                            format!(
                                "`{name}` is changed while the loop is still reading it ({what} `{name}`)"
                            ),
                            wspan,
                        )
                        .label("changed here, inside the loop")
                        .secondary(span, format!("the loop reads `{name}` from here"));
                        diags.push(d);
                    }
                }
            }
            // avoid duplicate reports from the same snapshot scanned
            // multiple times via block iteration
            let _ = (bi, si);
            break;
        }
    }
}

/// Blocks inside a loop identified by its header blocks: all blocks on
/// any cycle through a header, plus blocks reachable from the header
/// before returning to it.
fn loop_member_blocks(f: &MirFn, headers: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut members = BTreeSet::new();
    // start from headers; BFS forward, stopping at Return/Abort; any
    // block that reaches a header again is a member (plus everything
    // we traversed from the header up to that point)
    for &h in headers {
        // forward reachability from h
        let mut seen = BTreeSet::new();
        let mut stack = vec![h];
        while let Some(b) = stack.pop() {
            if !seen.insert(b) {
                continue;
            }
            for s in f.succs(b) {
                stack.push(s);
            }
        }
        // blocks in `seen` that can reach back to h are in the loop
        for &b in &seen {
            if b == h {
                members.insert(b);
                continue;
            }
            // backward reachability from b
            let mut bs = BTreeSet::new();
            let mut st = vec![b];
            let mut hits = false;
            while let Some(x) = st.pop() {
                if !bs.insert(x) {
                    continue;
                }
                for p in f.preds(x) {
                    if p == h {
                        hits = true;
                    }
                    st.push(p);
                }
            }
            if hits {
                members.insert(b);
            }
        }
    }
    members
}

#[cfg(test)]
mod borrow_tests {
    use crate::lower::lower_program;
    use ir_hir::analyze;
    use ir_lexer::tokenize;
    use ir_parser::parse;
    use ir_span::SourceMap;

    fn mir_of(src: &str) -> (crate::MirProgram, ir_hir::Analysis, SourceMap) {
        let mut sm = SourceMap::new();
        let f = sm.load("t.ir", src.to_string());
        let (toks, _) = tokenize(f, src);
        let (chunk, _) = parse(toks);
        let an = analyze(&chunk, f);
        let mir = lower_program(&an);
        (mir, an, sm)
    }

    #[test]
    fn move_during_iteration_is_ir0503() {
        let src = "local xs = { 1, 2, 3 }\nlocal sink\nfor k, v in ipairs(xs) do\n    sink = xs\n    print(v)\nend\n";
        let (mir, _, _) = mir_of(src);
        let diags = super::analyze(&mir);
        let codes: Vec<&str> = diags.iter().map(|d| d.code).collect();
        assert!(
            codes.contains(&"IR0503"),
            "expected IR0503 borrow conflict, got: {codes:?} ({diags:?})"
        );
    }

    #[test]
    fn copy_after_loop_is_fine() {
        let src = "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    print(v)\nend\nlocal b = xs\nprint(#b)\n";
        let (mir, _, _) = mir_of(src);
        let diags = super::analyze(&mir);
        let bad: Vec<_> = diags.iter().filter(|d| d.code == "IR0503").collect();
        assert!(bad.is_empty(), "false positive IR0503: {bad:?}");
    }

    // ---- IR0384: value-typed field reads are copies (SPEC §3.2) ----

    /// Reading an int/float/bool/string field copies the value: the
    /// record is NOT partially moved and may be used as a whole after.
    /// (All three tiers already clone on getfield; before the fix the
    /// static check alone treated every field read as a move.)
    #[test]
    fn value_field_read_is_a_copy_not_a_partial_move() {
        let src = "function show(x)\n    print(x.balance)\nend\nlocal r = { owner = \"Ada\", balance = 100, active = true, ratio = 1.5 }\nlocal o = r.owner\nlocal b = r.balance\nlocal a = r.active\nlocal f = r.ratio\nshow(r)\n";
        let (mir, _, _) = mir_of(src);
        let diags = super::analyze(&mir);
        let bad: Vec<_> = diags.iter().filter(|d| d.code == "IR0384").collect();
        assert!(bad.is_empty(), "false positive IR0384: {bad:?}");
    }

    /// A nested value field (`r.profile.name`, string) copies too.
    #[test]
    fn nested_value_field_read_is_a_copy() {
        let src = "function show(x)\n    print(x.id)\nend\nlocal r = { id = 1, profile = { name = \"Ada\", age = 36 } }\nlocal n = r.profile.name\nlocal a = r.profile.age\nshow(r)\n";
        let (mir, _, _) = mir_of(src);
        let diags = super::analyze(&mir);
        let bad: Vec<_> = diags.iter().filter(|d| d.code == "IR0384").collect();
        assert!(bad.is_empty(), "false positive IR0384: {bad:?}");
    }

    /// Reading an OWNING field (record, array) still moves it out:
    /// the record is then missing that field, and a whole use is
    /// IR0384 — unchanged.
    #[test]
    fn owning_field_read_still_partially_moves() {
        let src = "function show(x)\n    print(x.owner)\nend\nlocal r = { owner = \"Ada\", tags = { \"a\", \"b\" } }\nlocal t = r.tags\nshow(r)\n";
        let (mir, _, _) = mir_of(src);
        let diags = super::analyze(&mir);
        let codes: Vec<&str> = diags.iter().map(|d| d.code).collect();
        assert!(codes.contains(&"IR0384"), "expected IR0384, got {codes:?}");
    }
}
