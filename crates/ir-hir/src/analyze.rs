//! The Phase 1 analysis engine: name resolution, type inference,
//! parameter-mode inference, and the use-after-move check.
//!
//! Design (docs/ARCHITECTURE.md): a single pass per function that
//!   1. builds scopes (block-structured),
//!   2. infers types bottom-up (whole-function, local constraint
//!      solving — simple unification on the MVP subset),
//!   3. records each parameter's use (read / write / escape) to infer
//!      its mode,
//!   4. tracks ownership of locals (moved-out or not) per statement to
//!      catch use-after-move on owning types.
//!
//! Known Phase 1 simplifications (documented wrong-rejects, see
//! MEMORY_MODEL.md §9): modes are computed per function without
//! interprocedural summaries beyond direct calls; borrows-across-loops
//! (IR0502) needs MIR and lands in Phase 3; closures are parsed but
//! rejected as not-yet-implemented (IR0001-style message says so).

use crate::*;
use ir_diag::{code, Diagnostic};
use ir_parser::{ast as a, BinOp};
use ir_span::Span;
use std::collections::BTreeMap;

pub fn analyze(chunk: &a::Chunk, file: ir_span::FileId) -> Analysis {
    let mut cx = Cx {
        loop_depth: 0,
        funcs: Vec::new(),
        globals: Vec::new(),
        namespaces: BTreeMap::new(),
        enum_types: BTreeMap::new(),
        resolutions: BTreeMap::new(),
        types: BTreeMap::new(),
        diags: Vec::new(),
        scopes: vec![Scope::default()],
        top_scope: Scope::default(),
        cur_fn: None,
        file,
        local_fn_decls: BTreeMap::new(),
        narrow: Vec::new(),
    };

    // Pass A: register all top-level function declarations (hoisted,
    // like Lua) and type declarations.
    hoist_toplevel(&mut cx, &chunk.block);

    // Snapshot of the hoisted top-level scope (functions, globals,
    // builtins-in-scope): every per-function and main-chunk scope stack
    // starts from a copy of it.
    let top_scope = cx.scopes[0].clone();
    cx.top_scope = top_scope.clone();
    // Globals after hoisting; intermediate rounds append loop-var and
    // local-fn globals per round, so the final rounds start from this
    // exact table (indices in the resolution table must stay stable).
    let hoisted_globals = cx.globals.len();

    // Pass B: analyze each function, twice: the first round records the
    // inferred types of arguments at call sites; the second round uses
    // them as parameter types (a poor man's fixpoint, sufficient for
    // non-recursive Phase 1 programs; recursion keeps Unknown).
    let func_ids: Vec<usize> = (0..cx.funcs.len()).collect();
    for i in func_ids.clone() {
        analyze_fn_body(&mut cx, i);
    }
    // propagate call-site arg types into params, then re-analyze with
    // concrete param types. Main-chunk call sites are only typed after
    // a first pass C, so: check main once (recording arg types),
    // propagate again, and run the final rounds.
    propagate_arg_types(&mut cx, &chunk.block, &top_scope);

    // Pass C0: type-check main once so call-site argument types exist.
    cx.scopes = vec![top_scope.clone()];
    check_block(&mut cx, &chunk.block);
    propagate_arg_types(&mut cx, &chunk.block, &top_scope);

    // Discard round-1/C0 diagnostics (they used Unknown types and
    // would only duplicate the final rounds), then run the final
    // rounds: functions with concrete param types, then main.
    let _ = std::mem::take(&mut cx.diags);
    // Body locals were appended once per analysis round; keep only the
    // params (they live at the front) so the final round's indices are
    // the only ones. Globals get the same treatment relative to the
    // hoisted table (rounds append loop vars / local fns each pass).
    for i in 0..cx.funcs.len() {
        let keep = cx.funcs[i].params.last().map(|p| p + 1).unwrap_or(0);
        cx.funcs[i].locals.truncate(keep);
    }
    cx.globals.truncate(hoisted_globals);
    // Re-snapshot the top scope so resolutions created below index
    // into the truncated table.
    let mut top_scope2 = top_scope.clone();
    top_scope2
        .names
        .retain(|_, res| !matches!(res, Res::Global(i) if *i >= hoisted_globals));
    let top_scope = top_scope2;

    for i in func_ids.clone() {
        analyze_fn_body(&mut cx, i);
    }
    cx.scopes = vec![top_scope.clone()];
    check_block(&mut cx, &chunk.block);
    moveck_block(&mut cx, &chunk.block);

    Analysis {
        program: Program {
            funcs: cx.funcs,
            globals: cx.globals,
            main: chunk.block.clone(),
            namespaces: cx.namespaces,
            enum_types: cx.enum_types,
            diags: Vec::new(),
        },
        resolutions: cx.resolutions,
        types: cx.types,
        diags: cx.diags,
    }
}

// ---------- context ----------

#[derive(Default, Clone)]
struct Scope {
    /// name -> resolution
    names: BTreeMap<String, Res>,
    /// moved-out names in this scope (name -> span of the move)
    moved: BTreeMap<String, Span>,
}

struct Cx {
    /// Loop nesting depth, for break/continue legality.
    loop_depth: usize,
    funcs: Vec<FnInfo>,
    globals: Vec<LocalInfo>,
    namespaces: BTreeMap<String, BTreeMap<String, FuncId>>,
    enum_types: BTreeMap<String, Vec<String>>,
    resolutions: ResTable,
    types: TypeTable,
    diags: Vec<Diagnostic>,
    scopes: Vec<Scope>,
    /// The hoisted top-level scope (functions, globals, builtins in
    /// scope), captured once after hoisting: every per-function and
    /// main-chunk scope stack starts from a copy of IT — never from
    /// the current `scopes[0]`, which a previous function's analysis
    /// may have left its parameters in (the cross-function parameter
    /// leak: a later function could see an earlier function's — with
    /// modules, a MODULE function's — parameter names, shadowing
    /// same-named globals; parameters are locals of their own
    /// function, SPEC §2).
    top_scope: Scope,
    /// None = main chunk.
    cur_fn: Option<FuncId>,
    #[allow(dead_code)]
    file: ir_span::FileId,
    /// `local function` declarations by decl-span key (idempotency
    /// across analysis rounds: each FnInfo is pushed exactly once,
    /// so function ids stay stable).
    local_fn_decls: BTreeMap<ir_span::SpanKey, FuncId>,
    /// Flow narrowing (SPEC §2.5): inside `if x ~= nil then`, `x`'s
    /// type is `T` instead of `T?`. Two kinds of frames, same stack:
    /// scope frames (pushed by check_stmt's If/While/Repeat arms,
    /// popped when the arm ends) and rest-of-block frames (pushed by
    /// check_block after an early-exit guard `if x == nil then return
    /// end`, popped when the enclosing block ends). Assigning to or
    /// re-declaring a binding removes its entry from every frame
    /// (the "not nil here" fact is about the old value).
    narrow: Vec<BTreeMap<(Option<FuncId>, LocalIdx), Ty>>,
}

impl Cx {
    fn push_scope(&mut self) {
        self.scopes.push(Scope::default());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn declare(&mut self, name: &str, res: Res, span: Span) {
        self.scopes
            .last_mut()
            .expect("scope stack")
            .names
            .insert(name.to_string(), res);
        let _ = span;
    }

    fn lookup(&self, name: &str) -> Option<Res> {
        for s in self.scopes.iter().rev() {
            if let Some(r) = s.names.get(name) {
                return Some(r.clone());
            }
        }
        None
    }

    fn lookup_global(&self, name: &str) -> Option<Res> {
        // top scope holds globals
        self.scopes.first().and_then(|s| s.names.get(name)).cloned()
    }

    fn is_moved(&self, name: &str) -> Option<Span> {
        for s in self.scopes.iter().rev() {
            if let Some(sp) = s.moved.get(name) {
                return Some(*sp);
            }
            if s.names.contains_key(name) {
                return None; // shadowed by a fresh binding
            }
        }
        None
    }

    fn mark_moved(&mut self, name: &str, span: Span) {
        self.scopes
            .last_mut()
            .expect("scope stack")
            .moved
            .insert(name.to_string(), span);
    }

    fn unmark_moved(&mut self, name: &str) {
        // re-assignment revives the binding
        self.scopes
            .last_mut()
            .expect("scope stack")
            .moved
            .remove(name);
    }

    /// Drop all flow narrowing (SPEC §2.5) for the binding `res`.
    /// Assigning to a variable, or re-declaring its slot, replaces the
    /// value: the old "not nil here" fact no longer holds, and the
    /// binding is back to its declared (maybe nil-able) type.
    fn clear_narrow(&mut self, res: &Res) {
        let key = match res {
            Res::Local(f, i) => (Some(*f), *i),
            Res::Global(i) => (None, *i),
            _ => return,
        };
        for frame in &mut self.narrow {
            frame.remove(&key);
        }
    }

    fn key(&self, span: Span) -> ir_span::SpanKey {
        span.key()
    }

    fn set_res(&mut self, span: Span, res: Res) {
        self.resolutions.insert(self.key(span), res);
    }

    fn set_ty(&mut self, span: Span, ty: Ty) {
        self.types.insert(self.key(span), ty);
    }

    fn get_ty(&self, span: Span) -> Option<&Ty> {
        self.types.get(&self.key(span))
    }

    fn get_res(&self, span: Span) -> Option<&Res> {
        self.resolutions.get(&self.key(span))
    }

    fn err(&mut self, d: Diagnostic) {
        self.diags.push(d);
    }
}

// ---------- pass A: hoisting ----------

fn hoist_toplevel(cx: &mut Cx, block: &a::Block) {
    for stmt in &block.stmts {
        match stmt {
            a::Stmt::FuncDecl { target, body, span } => {
                // function A.b() / function A:b() -> namespace method
                if !target.path.is_empty() || target.method.is_some() {
                    let method_name = target
                        .method
                        .as_ref()
                        .or_else(|| target.path.last())
                        .map(|n| n.name.clone())
                        .unwrap_or_default();
                    let ns = cx
                        .namespaces
                        .entry(target.base.name.clone())
                        .or_default();
                    // register with a placeholder; filled below
                    let fid = cx.funcs.len();
                    ns.insert(method_name.clone(), fid);
                    cx.funcs.push(FnInfo {
                        name: format!("{}.{}", target.base.name, method_name),
                        params: Vec::new(),
                        ret: Ty::Unknown,
                        locals: Vec::new(),
                        param_modes: Vec::new(),
                        span: *span,
                        body: body.block.clone(),
                    });
                    // self param for methods
                    if let Some(m) = &target.method {
                        let _ = m;
                        cx.funcs[fid].locals.push(LocalInfo {
                            name: "self".to_string(),
                            ty: Ty::Unknown,
                            span: target.base.span,
                            mode: Mode::Read,
                            is_param: true,
                        });
                        cx.funcs[fid].params.push(0);
                        for p in &body.params {
                            // declared annotations are REAL types, not
                            // suggestions: honor them here (as local
                            // functions already do), so a parameter never
                            // depends on call-site propagation to be
                            // non-Unknown — the propagation rounds run
                            // before callee return types are known, and a
                            // call whose argument is such a result used to
                            // leave the param Unknown (IR0303 on
                            // `arr[that_param] = v`).
                            let pty = p.ty.as_ref().map(|t| resolve_type_ann(cx, t)).unwrap_or(Ty::Unknown);
                            cx.funcs[fid].locals.push(LocalInfo {
                                name: p.name.name.clone(),
                                ty: pty,
                                span: p.name.span,
                                mode: Mode::Read,
                                is_param: true,
                            });
                            let nlocals = cx.funcs[fid].locals.len();
                        cx.funcs[fid].params.push(nlocals - 1);
                        }
                    } else {
                        for p in &body.params {
                            let pty = p.ty.as_ref().map(|t| resolve_type_ann(cx, t)).unwrap_or(Ty::Unknown);
                            cx.funcs[fid].locals.push(LocalInfo {
                                name: p.name.name.clone(),
                                ty: pty,
                                span: p.name.span,
                                mode: Mode::Read,
                                is_param: true,
                            });
                            let nlocals = cx.funcs[fid].locals.len();
                        cx.funcs[fid].params.push(nlocals - 1);
                        }
                    }
                    continue;
                }
                // plain top-level function
                let fid = cx.funcs.len();
                cx.funcs.push(FnInfo {
                    name: target.base.name.clone(),
                    params: Vec::new(),
                    ret: Ty::Unknown,
                    locals: Vec::new(),
                    param_modes: Vec::new(),
                    span: *span,
                    body: body.block.clone(),
                });
                for p in &body.params {
                    let pty = p.ty.as_ref().map(|t| resolve_type_ann(cx, t)).unwrap_or(Ty::Unknown);
                    cx.funcs[fid].locals.push(LocalInfo {
                        name: p.name.name.clone(),
                        ty: pty,
                        span: p.name.span,
                        mode: Mode::Read,
                        is_param: true,
                    });
                    let n = cx.funcs[fid].locals.len();
                    cx.funcs[fid].params.push(n - 1);
                }
                // declare it globally (hoisted)
                cx.scopes[0]
                    .names
                    .insert(target.base.name.clone(), Res::Global(usize::MAX)); // patched below
                // store fid by encoding: use NsFunc hack? cleaner: keep a side map
                *cx.scopes[0]
                    .names
                    .get_mut(&target.base.name)
                    .unwrap() = Res::NsFunc(String::new(), format!("{fid}"));
            }
            a::Stmt::TypeDecl { name, def, .. } => {
                cx.enum_types
                    .insert(name.name.clone(), def.variants.iter().map(|v| v.name.name.clone()).collect());
            }
            // Top-level assignment without `local` = a global binding
            // (Lua's shape; SPEC §9 modules export this way). Hoist the
            // name so it resolves before the assignment statement runs.
            a::Stmt::Assign { targets, .. } => {
                for t in targets {
                    if let a::Expr::Var(n) = t {
                        if cx.lookup_global(&n.name).is_none() {
                            let idx = cx.globals.len();
                            cx.globals.push(LocalInfo {
                                name: n.name.clone(),
                                ty: Ty::Unknown,
                                span: n.span,
                                mode: Mode::Read,
                                is_param: false,
                            });
                            cx.scopes[0].names.insert(n.name.clone(), Res::Global(idx));
                        }
                    }
                }
            }
            a::Stmt::Local { names, .. } => {
                // local f = function() ... end : declare now (used before
                // analysis of the body)
                for (n, _) in names {
                    if cx.lookup_global(&n.name).is_none() {
                        let idx = cx.globals.len();
                        cx.globals.push(LocalInfo {
                            name: n.name.clone(),
                            ty: Ty::Unknown,
                            span: n.span,
                            mode: Mode::Read,
                            is_param: false,
                        });
                        cx.scopes[0].names.insert(n.name.clone(), Res::Global(idx));
                    }
                }
            }
            _ => {}
        }
    }
}

/// Analyze a `local function`'s body: fresh scope from top, declare
/// params, check, infer modes and return type.
/// `self_res`: the binding for the function's own name (`local
/// function f` declares f before the body is analyzed, so the body
/// can call itself). Top-level `function f` uses the hoisted globals
/// scope instead, which already contains f.
fn analyze_local_fn_with_self(cx: &mut Cx, fid: FuncId, self_res: Option<Res>) {
    let saved_fn = cx.cur_fn;
    let saved_scopes = std::mem::take(&mut cx.scopes);
    cx.scopes = vec![Scope::default()];
    cx.cur_fn = Some(fid);
    if let Some(res) = self_res {
        let name = cx.funcs[fid].name.clone();
        cx.declare(&name, res, Span::dummy());
    }
    for &pidx in cx.funcs[fid].params.clone().iter() {
        let name = cx.funcs[fid].locals[pidx].name.clone();
        cx.declare(&name, Res::Local(fid, pidx), Span::dummy());
    }
    let body = cx.funcs[fid].body.clone();
    check_block(cx, &body);
    moveck_fn(cx, fid, &body);
    infer_fn_modes(cx, fid);
    let ret = collect_ret_ty(cx, fid, &body);
    if let Some(rt) = ret {
        cx.funcs[fid].ret = rt;
    }
    cx.cur_fn = saved_fn;
    cx.scopes = saved_scopes;
}

// ---------- pass B: function bodies ----------

fn analyze_fn_body(cx: &mut Cx, fid: FuncId) {
    cx.cur_fn = Some(fid);
    // from the HOISTED top scope (cx.top_scope) — not the current
    // scopes[0], which previous functions' analyses left their
    // parameters in (see Cx::top_scope).
    cx.scopes = vec![cx.top_scope.clone()];
    // declare params
    for &pidx in cx.funcs[fid].params.clone().iter() {
        let name = cx.funcs[fid].locals[pidx].name.clone();
        cx.declare(&name, Res::Local(fid, pidx), Span::dummy());
    }
    let body = cx.funcs[fid].body.clone();
    check_block(cx, &body);
    moveck_fn(cx, fid, &body);
    infer_fn_modes(cx, fid);
    // Return-type inference: unify the types of all `return` values
    // (found in the type table by span), unless an annotation exists.
    let ret = collect_ret_ty(cx, fid, &body);
    if let Some(rt) = ret {
        cx.funcs[fid].ret = rt;
    }
    cx.cur_fn = None;
}

/// Unify the inferred types of every `return expr` in the body.
fn collect_ret_ty(cx: &Cx, fid: FuncId, body: &a::Block) -> Option<Ty> {
    let mut acc: Option<Ty> = None;
    fn walk(cx: &Cx, b: &a::Block, acc: &mut Option<Ty>) {
        for s in &b.stmts {
            walk_stmt(cx, s, acc);
        }
        if let Some(r) = &b.ret {
            for e in &r.values {
                if let Some(t) = cx.types.get(&e.span().key()).cloned() {
                    *acc = Some(match acc.take() {
                        None => t,
                        Some(prev) => Ty::unify(&prev, &t).unwrap_or(prev),
                    });
                }
            }
        }
    }
    fn walk_stmt(cx: &Cx, s: &a::Stmt, acc: &mut Option<Ty>) {
        use a::Stmt as S;
        match s {
            S::If { arms, else_, .. } => {
                for (_, b) in arms { walk(cx, b, acc); }
                if let Some(b) = else_ { walk(cx, b, acc); }
            }
            S::While { body, .. } | S::Repeat { body, .. } => walk(cx, body, acc),
            S::NumFor { body, .. } | S::IterFor { body, .. } => walk(cx, body, acc),
            _ => {}
        }
    }
    let _ = fid;
    walk(cx, body, &mut acc);
    acc
}

/// Record call-site argument types onto callee parameter locals so the
/// second analysis round sees concrete types.
fn propagate_arg_types(cx: &mut Cx, block: &a::Block, top_scope: &Scope) {
    let mut bodies: Vec<(FuncId, a::Block)> = (0..cx.funcs.len())
        .map(|i| (i, cx.funcs[i].body.clone()))
        .collect();
    bodies.push((usize::MAX, block.clone()));
    for (fid, body) in &bodies {
        cx.cur_fn = if *fid == usize::MAX { None } else { Some(*fid) };
        cx.scopes = vec![top_scope.clone()];
        if let Some(f) = cx.cur_fn {
            for &pidx in cx.funcs[f].params.clone().iter() {
                let name = cx.funcs[f].locals[pidx].name.clone();
                cx.declare(&name, Res::Local(f, pidx), Span::dummy());
            }
        }
        walk_calls(cx, body);
    }
    cx.cur_fn = None;
}

fn walk_calls(cx: &mut Cx, block: &a::Block) {
    for s in &block.stmts {
        walk_calls_stmt(cx, s);
    }
}

fn walk_calls_stmt(cx: &mut Cx, s: &a::Stmt) {
    use a::Stmt as S;
    match s {
        S::Local { init, .. } => for e in init { walk_calls_expr(cx, e) },
        S::Assign { targets, values, .. } => {
            for e in targets { walk_calls_expr(cx, e) }
            for e in values { walk_calls_expr(cx, e) }
        }
        S::Compound { target, value, .. } => { walk_calls_expr(cx, target); walk_calls_expr(cx, value); }
        S::Expr(e) => walk_calls_expr(cx, e),
        S::If { arms, else_, .. } => {
            for (c, b) in arms { walk_calls_expr(cx, c); walk_calls(cx, b) }
            if let Some(b) = else_ { walk_calls(cx, b) }
        }
        S::While { cond, body, .. } => { walk_calls_expr(cx, cond); walk_calls(cx, body) }
        S::Repeat { body, cond, .. } => { walk_calls(cx, body); walk_calls_expr(cx, cond) }
        S::NumFor { start, limit, step, body, .. } => {
            walk_calls_expr(cx, start); walk_calls_expr(cx, limit);
            if let Some(st) = step { walk_calls_expr(cx, st) }
            walk_calls(cx, body);
        }
        S::IterFor { iter, body, .. } => { walk_calls_expr(cx, iter); walk_calls(cx, body) }
        S::Return(r) => for e in &r.values { walk_calls_expr(cx, e) },
        _ => {}
    }
}

fn walk_calls_expr(cx: &mut Cx, e: &a::Expr) {
    match e {
        a::Expr::Call { func, args, .. } => {
            let fid = match &**func {
                a::Expr::Var(n) => match cx.lookup(&n.name) {
                    Some(Res::NsFunc(ns, name)) if ns.is_empty() => name.parse::<usize>().ok(),
                    Some(Res::NsFunc(ns, name)) => Some(find_ns_func(cx, ns.as_str(), name.as_str())),
                    _ => None,
                },
                a::Expr::Field { base, field, .. } => {
                    if let a::Expr::Var(bn) = &**base {
                        if cx.namespaces.contains_key(&bn.name) {
                            cx.namespaces[&bn.name].get(&field.name).copied()
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };
            match fid {
                Some(f) if f != usize::MAX => {
                    for a_ in args {
                        walk_calls_expr(cx, a_);
                    }
                    let params = cx.funcs[f].params.clone();
                    for (i, arg) in args.iter().enumerate() {
                        if let Some(&pidx) = params.get(i) {
                            let at = arg_type_via_tables(cx, arg);
                            if let Some(at) = at {
                                if cx.funcs[f].locals[pidx].ty == Ty::Unknown {
                                    cx.funcs[f].locals[pidx].ty = at;
                                }
                            }
                        }
                    }
                }
                _ => {
                    walk_calls_expr(cx, func);
                    for a_ in args {
                        walk_calls_expr(cx, a_);
                    }
                }
            }
        }
        a::Expr::MethodCall { recv, method, args, .. } => {
            walk_calls_expr(cx, recv);
            for a_ in args {
                walk_calls_expr(cx, a_);
            }
            for (_ns, methods) in cx.namespaces.clone() {
                if methods.contains_key(&method.name) {
                    let fid = methods[&method.name];
                    let params = cx.funcs[fid].params.clone();
                    if let Some(&pidx) = params.first() {
                        let at = arg_type_via_tables(cx, recv);
                        if let Some(at) = at {
                            if cx.funcs[fid].locals[pidx].ty == Ty::Unknown {
                                cx.funcs[fid].locals[pidx].ty = at;
                            }
                        }
                    }
                    for (i, arg) in args.iter().enumerate() {
                        if let Some(&pidx) = params.get(i + 1) {
                            let at = arg_type_via_tables(cx, arg);
                            if let Some(at) = at {
                                if cx.funcs[fid].locals[pidx].ty == Ty::Unknown {
                                    cx.funcs[fid].locals[pidx].ty = at;
                                }
                            }
                        }
                    }
                }
            }
        }
        a::Expr::Field { base, .. } => walk_calls_expr(cx, base),
        a::Expr::Index { base, index, .. } => {
            walk_calls_expr(cx, base);
            walk_calls_expr(cx, index);
        }
        a::Expr::Bin { lhs, rhs, .. } => { walk_calls_expr(cx, lhs); walk_calls_expr(cx, rhs); }
        a::Expr::Un { operand, .. } => walk_calls_expr(cx, operand),
        a::Expr::Table { fields, .. } => {
            for f in fields {
                match f {
                    a::TableField::Named { value, .. } | a::TableField::Pos(value) => walk_calls_expr(cx, value),
                    a::TableField::Indexed { key, value } => { walk_calls_expr(cx, key); walk_calls_expr(cx, value); }
                }
            }
        }
        _ => {}
    }
}

/// Best-effort arg type: from the type table (populated in round 1).
fn arg_type_via_tables(cx: &Cx, arg: &a::Expr) -> Option<Ty> {
    cx.types.get(&arg.span().key()).cloned()
}

// ---------- pass C helpers: statement checking ----------

fn check_block(cx: &mut Cx, block: &a::Block) {
    cx.push_scope();
    // Narrowing frames pushed by early-exit guards (SPEC §2.5:
    // `if x == nil then return end` and friends) stay live for the
    // REST of this block: reaching past the guard means the condition
    // was false, so x is not nil below it. Popped when the block ends.
    let mut held_narrow_frames = 0usize;
    for stmt in &block.stmts {
        check_stmt(cx, stmt);
        if let Some(n) = early_exit_narrowing(cx, stmt) {
            cx.narrow.push(n);
            held_narrow_frames += 1;
        }
    }
    if let Some(ret) = &block.ret {
        for v in &ret.values {
            check_expr(cx, v);
        }
    }
    for _ in 0..held_narrow_frames {
        cx.narrow.pop();
    }
    cx.pop_scope();
}

/// Does executing this statement never fall through to the next one?
/// `return`, `break` and `continue` leave the enclosing construct;
/// `os.exit(code)` terminates the process (SPEC §13). Code after such
/// a statement is dead but still checked, so the whole block cannot
/// reach its end.
fn stmt_unconditionally_exits(cx: &Cx, s: &a::Stmt) -> bool {
    use a::Stmt as S;
    match s {
        S::Return(_) | S::Break(_) | S::Continue(_) => true,
        // `os.exit` never returns — but only the real std function
        // counts: a user record field or local named `os.exit` is an
        // ordinary call that may return.
        S::Expr(a::Expr::Call { func, .. }) => {
            matches!(cx.get_res(func.span()), Some(Res::Std(StdFn::OsExit)))
        }
        _ => false,
    }
}

/// Can this block complete and fall through to whatever follows it?
/// False when any top-level statement (or the trailing `return`, kept
/// in `Block::ret`) unconditionally exits.
fn block_unconditionally_exits(cx: &Cx, block: &a::Block) -> bool {
    if block.ret.is_some() {
        return true;
    }
    block.stmts.iter().any(|s| stmt_unconditionally_exits(cx, s))
}

/// SPEC §2.5 flow narrowing after an early-exit guard: an `if` whose
/// first arm tests `x == nil` (or `not (x ~= nil)`) and whose first
/// arm cannot fall through (it returns, breaks, continues or calls
/// os.exit) proves `x ~= nil` for the rest of the enclosing block —
/// control only reaches past the `end` when the condition was false.
fn early_exit_narrowing(
    cx: &Cx,
    s: &a::Stmt,
) -> Option<BTreeMap<(Option<FuncId>, LocalIdx), Ty>> {
    if let a::Stmt::If { arms, .. } = s {
        if let Some((c, b)) = arms.first() {
            if block_unconditionally_exits(cx, b) {
                // the INVERSE of the condition holds past the `if`:
                // x == nil is false, so x is the inner type T.
                return narrow_from_cond(cx, c, true);
            }
        }
    }
    None
}

fn check_stmt(cx: &mut Cx, stmt: &a::Stmt) {
    use a::Stmt as S;
    match stmt {
        S::Local { names, init, .. } => {
            // `local function name(...) body end` sugar: bind a named
            // function value instead of rejecting the closure.
            if names.len() == 1 && init.len() == 1 {
                if let a::Expr::Function { params, ret, body: fbody, span: fspan } = &init[0] {
                    let (n, _) = &names[0];
                    // Analysis rounds re-run check_stmt on the main
                    // chunk; only the first round pushes the FnInfo
                    // (later rounds would duplicate the entry and
                    // desync every function id).
                    let key = cx.key(n.span);
                    if let Some(&existing) = cx.local_fn_decls.get(&key) {
                        // Re-declare this round's binding + resolutions
                        // against the one true fid, then stop.
                        let res = match cx.cur_fn {
                            Some(f) => {
                                let mut idx = None;
                                for (i, l) in cx.funcs[f].locals.iter().enumerate() {
                                    if cx.key(l.span) == key {
                                        idx = Some(i);
                                        break;
                                    }
                                }
                                let idx = match idx {
                                    Some(i) => i,
                                    // the final rounds truncate body locals
                                    // to params only; re-declare the
                                    // binding so its index is valid
                                    None => {
                                        let i = cx.funcs[f].locals.len();
                                        cx.funcs[f].locals.push(LocalInfo {
                                            name: n.name.clone(),
                                            ty: Ty::Func(existing),
                                            span: n.span,
                                            mode: Mode::Read,
                                            is_param: false,
                                        });
                                        i
                                    }
                                };
                                Res::Local(f, idx)
                            }
                            None => {
                                let mut idx = None;
                                for (i, g) in cx.globals.iter().enumerate() {
                                    if cx.key(g.span) == key {
                                        idx = Some(i);
                                        break;
                                    }
                                }
                                let idx = match idx {
                                    Some(i) => i,
                                    // A `local function` nested in a block
                                    // (an if arm, a loop body) was never
                                    // hoisted, so the final rounds' globals
                                    // truncation removed its round-1 row:
                                    // re-declare the binding as a fresh
                                    // global so the index is valid — the
                                    // same fresh-row push the local path
                                    // above does. (The old fallback
                                    // `Global(globals.len())` indexed one
                                    // past the end and panicked at the
                                    // call site.)
                                    None => {
                                        let i = cx.globals.len();
                                        cx.globals.push(LocalInfo {
                                            name: n.name.clone(),
                                            ty: Ty::Func(existing),
                                            span: n.span,
                                            mode: Mode::Read,
                                            is_param: false,
                                        });
                                        i
                                    }
                                };
                                Res::Global(idx)
                            }
                        };
                        cx.set_res(n.span, res.clone());
                        cx.set_ty(n.span, Ty::Func(existing));
                        cx.declare(&n.name, res.clone(), n.span);
                        // re-run the body analysis so the (truncated)
                        // local table is repopulated for this round —
                        // but do NOT push a second FnInfo. The body sees
                        // its own name (self-recursion) and its params.
                        let saved_scopes = std::mem::take(&mut cx.scopes);
                        let saved_fn = cx.cur_fn;
                        cx.scopes = vec![Scope::default()];
                        cx.cur_fn = Some(existing);
                        cx.declare(&n.name, res.clone(), n.span);
                        for &pidx in cx.funcs[existing].params.clone().iter() {
                            if pidx < cx.funcs[existing].locals.len() {
                                let pname = cx.funcs[existing].locals[pidx].name.clone();
                                cx.declare(&pname, Res::Local(existing, pidx), Span::dummy());
                            }
                        }
                        let body = cx.funcs[existing].body.clone();
                        check_block(cx, &body);
                        cx.cur_fn = saved_fn;
                        cx.scopes = saved_scopes;
                        return;
                    }
                    let fid = cx.funcs.len();
                    cx.local_fn_decls.insert(key, fid);
                    let mut locals = Vec::new();
                    let mut param_ids = Vec::new();
                    for p_ in params {
                        locals.push(LocalInfo {
                            name: p_.name.name.clone(),
                            ty: resolve_type_ann(cx, &p_.ty.clone().unwrap_or(a::TypeExpr::Named {
                                name: a::Name { name: "unknown".into(), span: p_.name.span },
                            })),
                            span: p_.name.span,
                            mode: Mode::Read,
                            is_param: true,
                        });
                        param_ids.push(locals.len() - 1);
                    }
                    cx.funcs.push(FnInfo {
                        name: n.name.clone(),
                        params: param_ids,
                        ret: ret.as_ref().map(|_| Ty::Unknown).unwrap_or(Ty::Unknown),
                        locals,
                        param_modes: Vec::new(),
                        span: *fspan,
                        body: fbody.clone(),
                    });
                    // declare the binding as a function value
                    let res = match cx.cur_fn {
                        Some(f) => {
                            let idx = cx.funcs[f].locals.len();
                            cx.funcs[f].locals.push(LocalInfo {
                                name: n.name.clone(),
                                ty: Ty::Func(fid),
                                span: n.span,
                                mode: Mode::Read,
                                is_param: false,
                            });
                            Res::Local(f, idx)
                        }
                        None => {
                            if let Some(Res::Global(idx)) = cx.lookup_global(&n.name) {
                                cx.globals[idx].ty = Ty::Func(fid);
                                Res::Global(idx)
                            } else {
                                let idx = cx.globals.len();
                                cx.globals.push(LocalInfo {
                                    name: n.name.clone(),
                                    ty: Ty::Func(fid),
                                    span: n.span,
                                    mode: Mode::Read,
                                    is_param: false,
                                });
                                Res::Global(idx)
                            }
                        }
                    };
                    cx.set_res(n.span, res.clone());
                    cx.set_ty(n.span, Ty::Func(fid));
                    cx.declare(&n.name, res.clone(), n.span);
                    // analyze the function body (params + body checks);
                    // the body sees `f` itself (self-recursion)
                    analyze_local_fn_with_self(cx, fid, Some(res));
                    return;
                }
            }
            for e in init {
                check_expr(cx, e);
            }
            for (i, (n, ann)) in names.iter().enumerate() {
                let ty = if let Some(e) = init.get(i) {
                    let mut t = cx.expr_ty(e).unwrap_or(Ty::Unknown);
                    // `local x: T = e` : unify with annotation
                    if let Some(ann) = ann {
                        let at = resolve_type_ann(cx, ann);
                        if let Some(u) = Ty::unify(&at, &t) {
                            t = u;
                        } else {
                            let d = Diagnostic::error(
                                code::WRONG_RETURN_TYPE,
                                format!(
                                    "`{}` is declared as {} but the value is {}",
                                    n.name,
                                    at.show(),
                                    t.show()
                                ),
                                n.span,
                            )
                            .label("declared type")
                            .secondary(e.span(), "this value")
                            .help("change the annotation or the value");
                            cx.err(d);
                            t = at;
                        }
                    }
                    t
                } else if let Some(ann) = ann {
                    // declared without init: the annotation is the type;
                    // initialization state is tracked by moveck.
                    resolve_type_ann(cx, ann)
                } else if init.is_empty() {
                    Ty::Unknown
                } else {
                    Ty::Unknown
                };
                // declare
                let res = match cx.cur_fn {
                    Some(f) => {
                        let idx = cx.funcs[f].locals.len();
                        cx.funcs[f].locals.push(LocalInfo {
                            name: n.name.clone(),
                            ty: ty.clone(),
                            span: n.span,
                            mode: Mode::Read,
                            is_param: false,
                        });
                        Res::Local(f, idx)
                    }
                    None => {
                        // main chunk: reuse the hoisted global if present
                        if let Some(Res::Global(idx)) = cx.lookup_global(&n.name) {
                            // the slot is re-bound (a second top-level
                            // `local v` shadows the first): any flow
                            // narrowing on the old value is stale —
                            // the new value may be nil again.
                            cx.clear_narrow(&Res::Global(idx));
                            cx.globals[idx].ty = ty.clone();
                            Res::Global(idx)
                        } else {
                            let idx = cx.globals.len();
                            cx.globals.push(LocalInfo {
                                name: n.name.clone(),
                                ty: ty.clone(),
                                span: n.span,
                                mode: Mode::Read,
                                is_param: false,
                            });
                            Res::Global(idx)
                        }
                    }
                };
                cx.set_res(n.span, res.clone());
                cx.declare(&n.name, res, n.span);
            }
        }
        S::Assign { targets, values, .. } => {
            for v in values {
                check_expr(cx, v);
            }
            for (ti, t) in targets.iter().enumerate() {
                check_expr(cx, t);
                // type-flow: assignment updates the local's type if Unknown
                if let a::Expr::Var(n) = t {
                    if let Some(res) = cx.lookup(&n.name) {
                        // assignment replaces the value: any flow
                        // narrowing ("x is not nil here") on the old
                        // value is gone — the new one may be nil again
                        cx.clear_narrow(&res);
                        // record-shape check (SPEC §4: reassignment
                        // keeps the declared type): a record-typed
                        // binding cannot be reassigned to a record of
                        // a different shape. Only fires when both
                        // shapes are known (concrete record types) —
                        // Unknown sides are re-analyzed in later
                        // rounds anyway.
                        let (declared, decl_span) = match &res {
                            Res::Local(f, i) => {
                                (cx.funcs[*f].locals[*i].ty.clone(), cx.funcs[*f].locals[*i].span)
                            }
                            Res::Global(i) => {
                                (cx.globals[*i].ty.clone(), cx.globals[*i].span)
                            }
                            _ => (Ty::Unknown, n.span),
                        };
                        if let (Ty::Record(_), Some(v)) = (&declared, values.get(ti)) {
                            if let Ty::Record(_) = cx.expr_ty(v).unwrap_or(Ty::Unknown) {
                                let vt = cx.expr_ty(v).unwrap_or(Ty::Unknown);
                                if Ty::unify(&declared, &vt).is_none() {
                                    let d = Diagnostic::error(
                                        code::WRONG_RECORD_SHAPE,
                                        format!(
                                            "`{}` is declared as {}, but this value is {}",
                                            n.name,
                                            declared.show(),
                                            vt.show()
                                        ),
                                        v.span(),
                                    )
                                    .label(format!("a {}", vt.show()))
                                    .secondary(decl_span, format!("`{}` is declared here", n.name))
                                    .secondary(n.span, "reassigned here")
                                    .help("reassign with the same fields, or bind a fresh `local` for the other shape");
                                    cx.err(d);
                                }
                            }
                        }
                        if let Res::Local(f, idx) = res {
                            if let Some(v) = values.first() {
                                let vt = cx.expr_ty(v).unwrap_or(Ty::Unknown);
                                if cx.funcs[f].locals[idx].ty == Ty::Unknown {
                                    cx.funcs[f].locals[idx].ty = vt;
                                }
                            }
                        }
                        // ...and an Unknown GLOBAL takes the first
                        // value's type too (Stage 5c): a function-valued
                        // global used to stay Unknown forever, so calling
                        // it lowered to the unresolved-callee sentinel —
                        // the MIR tier panicked IR0304 ("could not be
                        // resolved"), the native tier failed to LINK
                        // (irrt_not_a_function is C-runtime-only), and
                        // only the tree tier worked. Found by Stage 5c's
                        // C-backend corpus (l3-drop calling G(20)).
                        if let Res::Global(idx) = res {
                            if let Some(v) = values.first() {
                                let vt = cx.expr_ty(v).unwrap_or(Ty::Unknown);
                                if cx.globals[idx].ty == Ty::Unknown {
                                    cx.globals[idx].ty = vt;
                                }
                            }
                        }
                    }
                }
            }
        }
        S::Compound { target, value, .. } => {
            check_expr(cx, target);
            check_expr(cx, value);
        }
        S::Expr(e) => {
            check_expr(cx, e);
        }
        S::If { arms, else_, .. } => {
            // Flow narrowing (SPEC §2.5): `if x ~= nil then` sees `x`
            // as `T` inside the arm; `if x == nil then` narrows in the
            // ELSE arm instead. Only the first arm's direct pattern is
            // handled (documented limitation — see SYNTAX.md).
            for (i, (c, b)) in arms.iter().enumerate() {
                check_expr(cx, c);
                let narrowed = if i == 0 { narrow_from_cond(cx, c, false) } else { None };
                if let Some(n) = narrowed {
                    cx.narrow.push(n);
                    check_block(cx, b);
                    cx.narrow.pop();
                } else {
                    check_block(cx, b);
                }
            }
            // else arm: narrow on the INVERSE of the first condition
            if let Some(b) = else_ {
                if let Some((c, _)) = arms.first() {
                    let inv = narrow_from_cond(cx, c, true);
                    if let Some(n) = inv {
                        cx.narrow.push(n);
                        check_block(cx, b);
                        cx.narrow.pop();
                        return;
                    }
                }
                check_block(cx, b);
            }
        }
        S::While { cond, body, .. } => {
            check_expr(cx, cond);
            cx.loop_depth += 1;
            check_block(cx, body);
            cx.loop_depth -= 1;
        }
        S::Repeat { body, cond, .. } => {
            cx.loop_depth += 1;
            check_block(cx, body);
            cx.loop_depth -= 1;
            check_expr(cx, cond);
        }
        S::NumFor { var, start, limit, step, body, .. } => {
            check_expr(cx, start);
            check_expr(cx, limit);
            if let Some(s) = step {
                check_expr(cx, s);
            }
            let st = cx.expr_ty(start).unwrap_or(Ty::Int);
            let lt = cx.expr_ty(limit).unwrap_or(Ty::Int);
            let it = if st == Ty::Float || lt == Ty::Float { Ty::Float } else { Ty::Int };
            let res = match cx.cur_fn {
                Some(f) => {
                    let idx = cx.funcs[f].locals.len();
                    cx.funcs[f].locals.push(LocalInfo {
                        name: var.name.clone(),
                        ty: it,
                        span: var.span,
                        mode: Mode::Read,
                        is_param: false,
                    });
                    Res::Local(f, idx)
                }
                None => {
                    let idx = cx.globals.len();
                    cx.globals.push(LocalInfo {
                        name: var.name.clone(),
                        ty: it,
                        span: var.span,
                        mode: Mode::Read,
                        is_param: false,
                    });
                    Res::Global(idx)
                }
            };
            cx.set_res(var.span, res.clone());
            cx.declare(&var.name, res, var.span);
            cx.loop_depth += 1;
            check_block(cx, body);
            cx.loop_depth -= 1;
        }
        S::IterFor { names, iter, body, .. } => {
            // `ipairs(xs)` / `pairs(xs)` are legal here: check only the
            // argument, not the call itself.
            if let a::Expr::Call { func, args, .. } = iter {
                if let a::Expr::Var(f) = &**func {
                    if f.name == "ipairs" || f.name == "pairs" {
                        for arg in args {
                            check_expr(cx, arg);
                        }
                        // record resolution for the interpreter
                        let b = if f.name == "ipairs" { Builtin::Iter } else { Builtin::Iter };
                        cx.set_res(func.span(), Res::Builtin(b));
                        cx.set_ty(iter.span(), Ty::Unknown);
                        // fall through to body setup below with iter typed
                        check_iterfor_body(cx, names, args, body);
                        return;
                    }
                }
            }
            check_expr(cx, iter);
            let elem = Ty::Unknown;
            check_iterfor_body(cx, names, &[], body);
            let _ = elem;
        }
        S::FuncDecl { target, .. } => {
            // already hoisted; nothing to do (body analyzed in pass B)
            let _ = target;
        }
        S::TypeDecl { .. } => {}
        S::Return(r) => {
            for v in &r.values {
                check_expr(cx, v);
            }
        }
        S::Break(sp) => {
            if cx.loop_depth == 0 {
                let d = Diagnostic::error(
                    code::BREAK_OUTSIDE_LOOP,
                    "`break` is not inside a loop".to_string(),
                    *sp,
                )
                .label("nothing to break out of here")
                .help("move it inside a `for` or `while` block, or use `return` to leave the function");
                cx.err(d);
            }
        }
        S::Continue(sp) => {
            if cx.loop_depth == 0 {
                let d = Diagnostic::error(
                    code::CONTINUE_OUTSIDE_LOOP,
                    "`continue` is not inside a loop".to_string(),
                    *sp,
                )
                .label("nothing to skip to here")
                .help("move it inside a `for` or `while` block");
                cx.err(d);
            }
        }
        S::Drop(n, sp) => {
            if let Some(res) = cx.lookup(&n.name) {
                cx.set_res(n.span, res);
            }
            if cx.lookup(&n.name).is_none() {
                let d = Diagnostic::error(
                    code::UNDEFINED_VARIABLE,
                    format!("`{}` is not defined", n.name),
                    *sp,
                )
                .label("nothing with this name is in scope");
                cx.err(d);
            }
        }
    }
}


/// Declare `for k, v in ipairs(xs)` loop variables and check the body.
/// `args` is the ipairs argument list (empty for generic iterators).
fn check_iterfor_body(cx: &mut Cx, names: &[a::Name], args: &[a::Expr], body: &a::Block) {
    let elem = args
        .first()
        .and_then(|arg| cx.expr_ty(arg))
        .and_then(|t| match t {
            Ty::Array(e) => Some(*e),
            Ty::Unknown => Some(Ty::Unknown),
            _ => None,
        })
        .unwrap_or(Ty::Unknown);
    for (i, n) in names.iter().enumerate() {
        // value variables are `Opt(elem)`: the MIR protocol assigns the
        // raw element read (nil terminates), so the SLOT can be nil on
        // the exiting iteration even though the body never sees it.
        let ty = if i == 0 {
            Ty::Int
        } else {
            Ty::Opt(Box::new(elem.clone()))
        };
        let res = match cx.cur_fn {
            Some(f) => {
                let idx = cx.funcs[f].locals.len();
                cx.funcs[f].locals.push(LocalInfo {
                    name: n.name.clone(),
                    ty,
                    span: n.span,
                    mode: Mode::Read,
                    is_param: false,
                });
                Res::Local(f, idx)
            }
            None => {
                let idx = cx.globals.len();
                cx.globals.push(LocalInfo {
                    name: n.name.clone(),
                    ty,
                    span: n.span,
                    mode: Mode::Read,
                    is_param: false,
                });
                Res::Global(idx)
            }
        };
        cx.set_res(n.span, res.clone());
        cx.declare(&n.name, res, n.span);
    }
    cx.loop_depth += 1;
    // Inside the body the value variables are guaranteed non-nil (the
    // exit branch skips the body) — narrow Opt(elem) to elem so `p+1`
    // typechecks like before.
    let narrow: BTreeMap<(Option<FuncId>, LocalIdx), Ty> = names
        .iter()
        .enumerate()
        .filter(|(i, _)| *i > 0)
        .filter_map(|(_, n)| {
            let res = cx.lookup(&n.name)?;
            match res {
                Res::Local(f, idx) if elem != Ty::Unknown => {
                    Some(((Some(f), idx), elem.clone()))
                }
                Res::Global(idx) if elem != Ty::Unknown => {
                    Some(((None, idx), elem.clone()))
                }
                _ => None,
            }
        })
        .collect();
    if !narrow.is_empty() {
        cx.narrow.push(narrow);
        check_block(cx, body);
        cx.narrow.pop();
    } else {
        check_block(cx, body);
    }
    cx.loop_depth -= 1;
}

// ---------- expression checking ----------

impl Cx {
    fn expr_ty(&self, e: &a::Expr) -> Option<Ty> {
        self.get_ty(e.span()).cloned()
    }
}

/// Extract `x ~= nil` / `x == nil` narrowing from a condition.
/// `invert` flips the sense (for else arms).
/// Returns a map of (fn, local-idx) -> narrowed type for the block.
fn narrow_from_cond(cx: &Cx, cond: &a::Expr, invert: bool) -> Option<BTreeMap<(Option<FuncId>, LocalIdx), Ty>> {
    // unwrap `not (...)` (double inversion)
    let mut c = cond;
    let mut neg = invert;
    if let a::Expr::Un { op: UnOp::Not, operand, .. } = c {
        c = operand;
        neg = !neg;
    }
    // `A and B` in a THEN arm proves BOTH (short-circuit: the body
    // runs only when every operand was truthy), so every operand's
    // own nil-test narrows. Under inversion nothing individual is
    // proven (`not (A and B)` is `not A or not B`), so the chain
    // still narrows nothing there. (Added in 5c: the sole-comparison
    // pattern was all that worked; the compiler's own sources never
    // noticed because their and-chain locals were Unknown-typed,
    // which wildcards every use — stdfn.ir's std_full hit it the
    // moment global type-flow started typing STD_NS/STD_NAME.)
    if let a::Expr::Bin { op: BinOp::And, lhs, rhs, .. } = c {
        if neg {
            return None;
        }
        let mut m = BTreeMap::new();
        if let Some(a) = narrow_from_cond(cx, lhs, false) {
            m.extend(a);
        }
        if let Some(b) = narrow_from_cond(cx, rhs, false) {
            m.extend(b);
        }
        if m.is_empty() {
            return None;
        }
        return Some(m);
    }
    if let a::Expr::Bin { op, lhs, rhs, .. } = c {
        let (var, is_eq) = match (op, lhs.as_ref(), rhs.as_ref()) {
            (BinOp::Ne, v, a::Expr::Nil(_)) => (v, false),
            (BinOp::Eq, v, a::Expr::Nil(_)) => (v, true),
            (BinOp::Ne, a::Expr::Nil(_), v) => (v, false),
            (BinOp::Eq, a::Expr::Nil(_), v) => (v, true),
            _ => return None,
        };
        if let a::Expr::Var(n) = var {
            // resolve the variable
            let res = cx.lookup(&n.name)?;
            let (key, base) = match res {
                Res::Local(f, idx) => ((Some(f), idx), cx.funcs[f].locals[idx].ty.clone()),
                Res::Global(idx) => ((None, idx), cx.globals[idx].ty.clone()),
                _ => return None,
            };
            let inner = match &base {
                Ty::Opt(t) => (**t).clone(),
                _ => return None, // not nil-able: nothing to narrow
            };
            // `x ~= nil` (or inverted `not (x == nil)`): THEN arm sees T.
            // `x == nil`: THEN arm knows nothing useful (it IS nil);
            //             the ELSE arm sees T.
            let narrows = is_eq == neg;
            if !narrows {
                return None;
            }
            let mut m = BTreeMap::new();
            m.insert(key, inner);
            return Some(m);
        }
    }
    None
}

fn check_expr(cx: &mut Cx, e: &a::Expr) {
    let span = e.span();
    // `math.pi` / `math.e`: namespace constants (float). Checked first
    // so they do not fall into record-field typing.
    if let a::Expr::Field { base, field, .. } = e {
        if let a::Expr::Var(bn) = &**base {
            if cx.lookup(&bn.name).is_none() && bn.name == "math" {
                if StdFn::VALUE.iter().any(|(n, _)| *n == field.name.as_str()) {
                    cx.set_ty(span, Ty::Float);
                    return;
                }
            }
        }
    }
    let ty = match e {
        a::Expr::Nil(_) => Ty::Nil,
        a::Expr::Bool(_, _) => Ty::Bool,
        a::Expr::Int(_, _) => Ty::Int,
        a::Expr::Float(_, _) => Ty::Float,
        a::Expr::Str(_, _) => Ty::Str,
        a::Expr::Var(n) => {
            match cx.lookup(&n.name) {
                Some(Res::Local(f, idx)) => {
                    cx.set_res(n.span, Res::Local(f, idx));
                    // narrowed inside `if x ~= nil then ...`?
                    let mut t = cx.funcs[f].locals[idx].ty.clone();
                    for frame in cx.narrow.iter().rev() {
                        if let Some(nt) = frame.get(&(Some(f), idx)) {
                            t = nt.clone();
                            break;
                        }
                    }
                    t
                }
                Some(Res::Global(idx)) => {
                    cx.set_res(n.span, Res::Global(idx));
                    let mut t = cx.globals[idx].ty.clone();
                    for frame in cx.narrow.iter().rev() {
                        if let Some(nt) = frame.get(&(None, idx)) {
                            t = nt.clone();
                            break;
                        }
                    }
                    t
                }
                Some(Res::Std(f)) => {
                    // `string.upper` referenced as a value (not called):
                    // function values for std fns are not first-class
                    // in this phase; the Call case handles them. Typing
                    // it Unknown keeps field access from cascading.
                    let _ = f;
                    cx.set_res(n.span, Res::Std(f));
                    Ty::Unknown
                }
                Some(Res::NsFunc(ns, name)) => {
                    if ns.is_empty() {
                        // encoded top-level function fid
                        let fid: usize = name.parse().unwrap_or(usize::MAX);
                        cx.set_res(n.span, Res::NsFunc(String::new(), format!("{fid}")));
                        Ty::Func(fid)
                    } else {
                        cx.set_res(n.span, Res::NsFunc(ns.clone(), name.clone()));
                        let fid = find_ns_func(cx, ns.as_str(), name.as_str());
                        if fid != usize::MAX { cx.funcs[fid].ret.clone() } else { Ty::Unknown }
                    }
                }
                Some(Res::Builtin(b)) => {
                    cx.set_res(n.span, Res::Builtin(b));
                    Ty::Unknown
                }
                Some(Res::Error) | None => {
                    if let Some(b) = Builtin::from_name(&n.name) {
                        cx.set_res(n.span, Res::Builtin(b));
                        Ty::Unknown
                    } else {
                        // undefined variable: suggest close names
                        let candidates = cx.all_names();
                        let suggestion = closest(&n.name, &candidates);
                        let mut d = Diagnostic::error(
                            code::UNDEFINED_VARIABLE,
                            format!("`{}` is not defined", n.name),
                            n.span,
                        )
                        .label("not defined before this line");
                        if let Some(s) = suggestion {
                            d = d.help(format!("did you mean `{s}`?"));
                        } else {
                            d = d.help("define it first with `local`".to_string());
                        }
                        cx.err(d);
                        cx.set_res(n.span, Res::Error);
                        Ty::Unknown
                    }
                }
            }
        }
        a::Expr::Field { base, field, .. } => {
            check_expr(cx, base);
            let bt = cx.expr_ty(base).unwrap_or(Ty::Unknown);
            match &bt {
                Ty::Record(fields) => match fields.get(&field.name) {
                    Some(t) => t.clone(),
                    None => {
                        // unknown field + suggestion
                        let mut names: Vec<&String> = fields.keys().collect();
                        names.sort();
                        let suggestion = closest(&field.name, &names.iter().map(|s| s.as_str()).collect::<Vec<_>>());
                        let mut d = Diagnostic::error(
                            code::UNKNOWN_FIELD,
                            format!("this record has no field `{}`", field.name),
                            field.span,
                        )
                        .label(format!("no field `{}`", field.name))
                        .secondary(base.span(), format!("this value is a {}", bt.show()));
                        if let Some(s) = suggestion {
                            d = d.help(format!("did you mean `{s}`?"));
                        }
                        let list = names.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join(", ");
                        d = d.note(format!("fields: {list}"));
                        cx.err(d);
                        Ty::Unknown
                    }
                },
                Ty::Unknown => Ty::Unknown,
                other => {
                    let d = Diagnostic::error(
                        code::UNKNOWN_FIELD,
                        format!("a {} has no fields", other.show()),
                        field.span,
                    )
                    .label("field access on this value")
                    .secondary(base.span(), format!("this value is a {}", other.show()));
                    cx.err(d);
                    Ty::Unknown
                }
            }
        }
        a::Expr::Index { base, index, .. } => {
            check_expr(cx, base);
            check_expr(cx, index);
            let bt = cx.expr_ty(base).unwrap_or(Ty::Unknown);
            let it = cx.expr_ty(index).unwrap_or(Ty::Int);
            match (&bt, &it) {
                (Ty::Array(elem), Ty::Int) => Ty::Opt(Box::new((**elem).clone())),
                (Ty::Str, Ty::Int) => Ty::Opt(Box::new(Ty::Str)),
                (Ty::Array(_), t) => {
                    let d = Diagnostic::error(
                        code::WRONG_ARG_TYPE,
                        format!("an array is indexed by an int, not a {}", t.show()),
                        index.span(),
                    )
                    .label("this index")
                    .secondary(base.span(), "the array");
                    cx.err(d);
                    Ty::Unknown
                }
                (Ty::Record(_), _) => {
                    let d = Diagnostic::error(
                        code::UNKNOWN_FIELD,
                        "records are indexed by field name, not position".to_string(),
                        index.span(),
                    )
                    .help("use `.field` for records; `[i]` is for arrays");
                    cx.err(d);
                    Ty::Unknown
                }
                (Ty::Unknown, _) => Ty::Unknown,
                (b, _) => {
                    let d = Diagnostic::error(
                        code::BAD_OPERATION,
                        format!("a {} cannot be indexed", b.show()),
                        span,
                    );
                    cx.err(d);
                    Ty::Unknown
                }
            }
        }
        a::Expr::Call { func, args, .. } => {
            check_call(cx, func, args, span)
        }
        a::Expr::MethodCall { recv, method, args, .. } => {
            check_expr(cx, recv);
            for a_ in args {
                check_expr(cx, a_);
            }
            // resolve Account.method(recv, args)
            let rt = cx.expr_ty(recv).unwrap_or(Ty::Unknown);
            // std method sugar first: s.upper() / xs.insert(v) /
            // x.abs(). A user namespace method of the same name wins
            // (it was declared explicitly).
            let user_has = cx
                .namespaces
                .values()
                .any(|ms| ms.contains_key(&method.name));
            if !user_has {
                if let Some(f) = StdFn::method_for(&rt, &method.name) {
                    cx.set_res(span, Res::Std(f));
                    let ty = check_std_call_recv(cx, f, recv, args, span);
                    cx.set_ty(span, ty);
                    return;
                }
            }
            // find namespace by method name across namespaces (Phase 1:
            // single class idiom; the receiver's record shape must match
            // the namespace's constructor return)
            let mut found: Option<(String, String)> = None;
            for (ns, methods) in &cx.namespaces {
                if methods.contains_key(&method.name) {
                    found = Some((ns.clone(), method.name.clone()));
                    break;
                }
            }
            match found {
                Some((ns, m)) => {
                    // check the receiver type matches the namespace's record shape
                    let ctor = cx.namespaces[&ns].get("new").copied();
                    if let Some(ctor_fid) = ctor {
                        let want = cx.funcs[ctor_fid].ret.clone();
                        if let Ty::Record(want_fields) = &want {
                            if let Ty::Record(have_fields) = &rt {
                                if want_fields.keys().ne(have_fields.keys()) {
                                    let d = Diagnostic::error(
                                        code::WRONG_ARG_TYPE,
                                        format!("`{}` expects a {} receiver", method.name, want.show()),
                                        recv.span(),
                                    )
                                    .label(format!("this is a {}", rt.show()));
                                    cx.err(d);
                                }
                            }
                        }
                    }
                    let fid = find_ns_func(cx, &ns, &m);
                    check_arg_modes(cx, fid, std::iter::once(&**recv).chain(args.iter()), span);
                    let ret = cx.funcs[fid].ret.clone();
                    cx.set_res(span, Res::NsFunc(ns, m));
                    ret
                }
                None => {
                    let mut methods: Vec<String> = Vec::new();
                    for ms in cx.namespaces.values() {
                        methods.extend(ms.keys().cloned());
                    }
                    methods.sort();
                    methods.dedup();
                    let suggestion = closest(&method.name, &methods.iter().map(|s| s.as_str()).collect::<Vec<_>>());
                    let mut d = Diagnostic::error(
                        code::UNKNOWN_METHOD,
                        format!("no method `{}` is defined", method.name),
                        method.span,
                    )
                    .label("no method with this name");
                    if let Some(ref s) = suggestion {
                        d = d.help(format!("did you mean `{s}`?"));
                    }
                    if !methods.is_empty() {
                        let list = methods.iter().map(|m| format!("`{m}`")).collect::<Vec<_>>().join(", ");
                        d = d.note(format!("defined methods: {list}"));
                        if !matches!(suggestion, Some(_)) {
                            d = d.help(format!("use one of the defined methods: {list}"));
                        }
                    }
                    cx.err(d);
                    Ty::Unknown
                }
            }
        }
        a::Expr::Bin { op, lhs, rhs, .. } => {
            check_expr(cx, lhs);
            // F1 (SPEC §2.5): the and-chain's earlier nil-tests narrow
            // the RIGHT operand's own typing — `x ~= nil and x.f` needs
            // x as T inside the rhs. The guarded body already narrows
            // (narrow_from_cond's 5c chain arm); this is the same
            // frame pushed around the rhs instead. `or` never narrows:
            // its rhs runs only when the lhs was falsy.
            let rhs_narrow = if *op == BinOp::And {
                narrow_from_cond(cx, lhs, false)
            } else {
                None
            };
            if let Some(m) = rhs_narrow {
                cx.narrow.push(m);
                check_expr(cx, rhs);
                cx.narrow.pop();
            } else {
                check_expr(cx, rhs);
            }
            let lt = cx.expr_ty(lhs).unwrap_or(Ty::Unknown);
            let rt = cx.expr_ty(rhs).unwrap_or(Ty::Unknown);
            match binop_result_ty(*op, &lt, &rt) {
                Some(t) => t,
                None => {
                    // specialize diagnostics
                    match op {
                        BinOp::Add | BinOp::Sub | BinOp::Mul if (lt == Ty::Int && rt == Ty::Float) || (lt == Ty::Float && rt == Ty::Int) => {
                            let d = Diagnostic::error(
                                code::INT_FLOAT_MIX,
                                "`int` and `float` cannot be combined directly".to_string(),
                                span,
                            )
                            .label(format!("this is a {}", lt.show()))
                            .secondary(rhs.span(), format!("this is a {}", rt.show()))
                            .help("make both the same kind: `1.0 + 1.5` (float)".to_string());
                            cx.err(d);
                        }
                        BinOp::Concat if lt != Ty::Str || rt != Ty::Str => {
                            let d = Diagnostic::error(
                                code::BAD_OPERATION,
                                format!("`..` joins strings, but one side is not a string"),
                                span,
                            )
                            .label(format!("this is a {}", lt.show()))
                            .secondary(rhs.span(), format!("this is a {}", rt.show()))
                            .help(format!("convert first: `tostring(x) .. \" ...\"`"));
                            cx.err(d);
                        }
                        BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge if lt != rt => {
                            let d = Diagnostic::error(
                                code::BAD_COMPARISON,
                                format!("cannot compare {} with {} using `{}`", lt.show(), rt.show(), op.text()),
                                span,
                            )
                            .help("compare like with like, or convert first".to_string());
                            cx.err(d);
                        }
                        _ => {
                            let d = Diagnostic::error(
                                code::BAD_OPERATION,
                                format!("`{}` cannot be applied to {} and {}", op.text(), lt.show(), rt.show()),
                                span,
                            );
                            cx.err(d);
                        }
                    }
                    Ty::Unknown
                }
            }
        }
        a::Expr::Un { op, operand, .. } => {
            check_expr(cx, operand);
            let t = cx.expr_ty(operand).unwrap_or(Ty::Unknown);
            match unop_result_ty(*op, &t) {
                Some(t) => t,
                None => {
                    let d = Diagnostic::error(
                        code::BAD_OPERATION,
                        format!("`{}` cannot be applied to a {}", if *op == UnOp::Len { "#" } else if *op == UnOp::Not { "not" } else { "-" }, t.show()),
                        span,
                    );
                    cx.err(d);
                    Ty::Unknown
                }
            }
        }
        a::Expr::Table { fields, .. } => {
            let mut rec = BTreeMap::new();
            let mut arr_elem: Option<Ty> = None;
            let mut is_record = false;
            for f in fields {
                match f {
                    a::TableField::Named { name, value } => {
                        check_expr(cx, value);
                        rec.insert(name.name.clone(), cx.expr_ty(value).unwrap_or(Ty::Unknown));
                        is_record = true;
                    }
                    a::TableField::Indexed { key, value } => {
                        check_expr(cx, key);
                        check_expr(cx, value);
                        // dynamic key: not a record; treat as array-ish unknown
                    }
                    a::TableField::Pos(value) => {
                        check_expr(cx, value);
                        let t = cx.expr_ty(value).unwrap_or(Ty::Unknown);
                        match &arr_elem {
                            None => arr_elem = Some(t),
                            Some(prev) => {
                                if let Some(u) = Ty::unify(prev, &t) {
                                    arr_elem = Some(u);
                                } else {
                                    let d = Diagnostic::error(
                                        code::BAD_OPERATION,
                                        "array elements must all have the same type".to_string(),
                                        value.span(),
                                    )
                                    .label(format!("this is a {}", t.show()))
                                    .secondary(
                                        fields.iter().find_map(|f2| match f2 {
                                            a::TableField::Pos(v2) if Some(&t) != cx.get_ty(v2.span()) && Ty::unify(prev, &cx.expr_ty(v2).unwrap_or(Ty::Unknown)).is_none() => Some(v2.span()),
                                            _ => None,
                                        }).unwrap_or(value.span()),
                                        format!("this is a {}", prev.show()),
                                    )
                                    .help("arrays hold one kind of value; use a record for different kinds");
                                    cx.err(d);
                                }
                            }
                        }
                    }
                }
            }
            if is_record {
                Ty::Record(rec)
            } else {
                // positional-only constructors (including `{}`) are arrays
                Ty::Array(Box::new(arr_elem.unwrap_or(Ty::Unknown)))
            }
        }
        a::Expr::Function { .. } => {
            let d = Diagnostic::error(
                code::UNEXPECTED_TOKEN,
                "function expressions (closures) are not implemented in Phase 1".to_string(),
                span,
            )
            .label("this function value")
            .help("Phase 2 adds closures; for now use a top-level `function name() ... end`");
            cx.err(d);
            Ty::Unknown
        }
        a::Expr::Is { expr, ty, .. } => {
            check_expr(cx, expr);
            let known = cx.enum_types.contains_key(&ty.name);
            if !known {
                let d = Diagnostic::error(
                    code::UNDEFINED_VARIABLE,
                    format!("`{}` is not a known type", ty.name),
                    ty.span,
                )
                .help("declare it with `type {} = ...`");
                cx.err(d);
            }
            Ty::Bool
        }
    };
    cx.set_ty(span, ty);
}

fn find_ns_func(cx: &Cx, ns: &str, method: &str) -> FuncId {
    cx.namespaces
        .get(ns)
        .and_then(|m| m.get(method))
        .copied()
        .unwrap_or(usize::MAX)
}

fn check_call(cx: &mut Cx, func: &a::Expr, args: &[a::Expr], span: Span) -> Ty {
    for a_ in args {
        check_expr(cx, a_);
    }
    match func {
        a::Expr::Var(n) => {
            // builtins & top-level functions
            match cx.lookup(&n.name) {
                Some(Res::NsFunc(ns, name)) if ns.is_empty() => {
                    let fid: usize = name.parse().unwrap_or(usize::MAX);
                    cx.set_res(n.span, Res::NsFunc(String::new(), format!("{fid}")));
                    check_user_call(cx, fid, args, span)
                }
                Some(Res::NsFunc(ns, name)) => {
                    cx.set_res(n.span, Res::NsFunc(ns.clone(), name.clone()));
                    let fid = find_ns_func(cx, ns.as_str(), name.as_str());
                    check_user_call(cx, fid, args, span)
                }
                Some(Res::Builtin(b)) => {
                    cx.set_res(n.span, Res::Builtin(b));
                    check_builtin_call(cx, b, args, span, n.span)
                }
                Some(Res::Local(f, idx)) => {
                    cx.set_res(n.span, Res::Local(f, idx));
                    let t = cx.funcs[f].locals[idx].ty.clone();
                    if let Ty::Func(fid) = t {
                        check_user_call(cx, fid, args, span)
                    } else {
                        let d = Diagnostic::error(
                            code::NOT_A_FUNCTION,
                            format!("`{}` is a {}, not a function", n.name, t.show()),
                            span,
                        )
                        .label("called like a function here")
                        .secondary(n.span, "declared here");
                        cx.err(d);
                        Ty::Unknown
                    }
                }
                Some(Res::Global(idx)) => {
                    cx.set_res(n.span, Res::Global(idx));
                    let t = cx.globals[idx].ty.clone();
                    if let Ty::Func(fid) = t {
                        check_user_call(cx, fid, args, span)
                    } else if t == Ty::Unknown {
                        Ty::Unknown
                    } else {
                        let d = Diagnostic::error(
                            code::NOT_A_FUNCTION,
                            format!("`{}` is a {}, not a function", n.name, t.show()),
                            span,
                        );
                        cx.err(d);
                        Ty::Unknown
                    }
                }
                _ => {
                    if let Some(b) = Builtin::from_name(&n.name) {
                        cx.set_res(n.span, Res::Builtin(b));
                        check_builtin_call(cx, b, args, span, n.span)
                    } else {
                        // undefined
                        check_expr(cx, &a::Expr::Var(n.clone()));
                        Ty::Unknown
                    }
                }
            }
        }
        a::Expr::Field { base, field, .. } => {
            // string.upper(s) / math.sqrt(x) / table.insert(xs, v) —
            // std namespaces resolve BEFORE the base is type-checked
            // (the namespace name itself is not a variable)
            if let a::Expr::Var(bn) = &**base {
                if cx.lookup(&bn.name).is_none() {
                    if let Some(f) = StdFn::from_parts(&bn.name, &field.name) {
                        cx.set_res(n_span(func), Res::Std(f));
                        return check_std_call(cx, f, args, span);
                    }
                }
            }
            // Account.new(...) — user namespace
            check_expr(cx, base);
            if let a::Expr::Var(bn) = &**base {
                if let Some(ms) = cx.namespaces.get(&bn.name) {
                    if let Some(&fid) = ms.get(&field.name) {
                        cx.set_res(n_span(func), Res::NsFunc(bn.name.clone(), field.name.clone()));
                        return check_user_call(cx, fid, args, span);
                    }
                }
            }
            // Field access that yields a function value
            check_expr(cx, func);
            match cx.expr_ty(func) {
                Some(Ty::Func(fid)) => check_user_call(cx, fid, args, span),
                _ => {
                    let d = Diagnostic::error(
                        code::NOT_A_FUNCTION,
                        "this value cannot be called".to_string(),
                        span,
                    );
                    cx.err(d);
                    Ty::Unknown
                }
            }
        }
        other => {
            check_expr(cx, other);
            match cx.expr_ty(other) {
                Some(Ty::Func(fid)) => check_user_call(cx, fid, args, span),
                _ => {
                    let d = Diagnostic::error(
                        code::NOT_A_FUNCTION,
                        "this expression cannot be called".to_string(),
                        span,
                    );
                    cx.err(d);
                    Ty::Unknown
                }
            }
        }
    }
}

fn n_span(e: &a::Expr) -> Span {
    e.span()
}

/// Type-check a stdlib call in dotted form: `string.sub(s, 1, 2)`.
/// Receiver-form calls go through [`check_std_call_recv`].
fn check_std_call(cx: &mut Cx, f: StdFn, args: &[a::Expr], span: Span) -> Ty {
    let refs: Vec<&a::Expr> = args.iter().collect();
    check_std_args(cx, f, &refs, span);
    f.ret_ty()
}

/// Type-check a stdlib call in method form: `s:sub(1, 2)` /
/// `xs.insert(v)`. The receiver is argument 1; arities account for it
/// exactly like a plain call of the same total shape.
fn check_std_call_recv(
    cx: &mut Cx,
    f: StdFn,
    recv: &a::Expr,
    args: &[a::Expr],
    span: Span,
) -> Ty {
    let mut all: Vec<&a::Expr> = Vec::with_capacity(args.len() + 1);
    all.push(recv);
    all.extend(args.iter());
    check_std_args(cx, f, &all, span);
    f.ret_ty()
}

/// Shared arity + parameter-shape check. `args` includes the receiver
/// for method-form calls. Mutating std functions (`table.insert`,
/// `table.remove`, `table.sort`, `table.reverse`) take their array by
/// exclusive borrow — a `copy()` call or a moved value is rejected.
fn check_std_args(cx: &mut Cx, f: StdFn, args: &[&a::Expr], span: Span) {
    let full = f.full_name();
    let min = f.min_arity();
    let max = f.max_arity();
    let n = args.len();
    if n < min {
        arity_err(cx, &full, min, n, span);
    } else if max != usize::MAX && n > max {
        arity_err(cx, &full, max, n, span);
    }
    for (i, arg) in args.iter().enumerate() {
        if let Some(p) = f.params().get(i) {
            let t = cx.expr_ty(*arg).unwrap_or(Ty::Unknown);
            if !p.accepts(&t) {
                let d = Diagnostic::error(
                    code::WRONG_ARG_TYPE,
                    format!("`{}` expects {} for argument {}, found {}", full, p.show(), i + 1, t.show()),
                    arg.span(),
                )
                .label(format!("this is a {}", t.show()));
                cx.err(d);
            }
        } else if f.arity() != usize::MAX {
            // extra argument past the declared signature (variadic
            // string.format/string.char accept extras silently)
        }
    }
    // mutating table functions need an assignable array
    if matches!(
        f,
        StdFn::TableInsert | StdFn::TableRemove | StdFn::TableSort | StdFn::TableReverse
    ) {
        if let Some(first) = args.first() {
            if let a::Expr::Call { .. } = first {
                let d = Diagnostic::error(
                    code::WRONG_ARG_TYPE,
                    format!("`{}` needs a variable to modify; this argument is a temporary", full),
                    first.span(),
                )
                .help(format!("store it first: `local xs = ...` then `{full}(xs, ...)`"));
                cx.err(d);
            }
        }
    }
}

fn check_builtin_call(cx: &mut Cx, b: Builtin, args: &[a::Expr], span: Span, name_span: Span) -> Ty {
    match b {
        Builtin::Print => {
            Ty::Nil
        }
        Builtin::ToString => {
            if args.len() != 1 {
                arity_err(cx, "tostring", 1, args.len(), span);
            }
            Ty::Str
        }
        Builtin::ToNumber => {
            match args.len() {
                1 => {
                    // Runtime is identity on numbers: int stays int,
                    // float stays float. Strings parse to a float
                    // (SPEC §2.4), so the declared type is true on
                    // every path. The return is refined by the
                    // argument type; anything but a known number type
                    // yields float?.
                    let t = cx.expr_ty(&args[0]).unwrap_or(Ty::Unknown);
                    match t {
                        Ty::Int => Ty::Opt(Box::new(Ty::Int)),
                        Ty::Float => Ty::Opt(Box::new(Ty::Float)),
                        _ => Ty::Opt(Box::new(Ty::Float)),
                    }
                }
                2 => {
                    // F0 (SPEC §2.4): tonumber(s, base) — the base
                    // form is int? on every path. Strings only: any
                    // other first argument, a non-int base, a base
                    // outside 2..=36, or a parse failure is nil at
                    // runtime (errors are values here, not checks).
                    Ty::Opt(Box::new(Ty::Int))
                }
                got => {
                    // 0 or 3+: the fixed arity of both forms is 1-2
                    let d = Diagnostic::error(
                        code::WRONG_ARG_TYPE,
                        format!(
                            "`tonumber` takes 1 or 2 arguments, but {got} {} given",
                            if got == 1 { "was" } else { "were" }
                        ),
                        span,
                    );
                    cx.err(d);
                    Ty::Opt(Box::new(Ty::Float))
                }
            }
        }
        Builtin::Copy => {
            if args.len() != 1 {
                arity_err(cx, "copy", 1, args.len(), span);
                return Ty::Unknown;
            }
            let t = cx.expr_ty(&args[0]).unwrap_or(Ty::Unknown);
            if t.is_copy() {
                let d = Diagnostic::error(
                    code::COPY_OF_COPY_TYPE,
                    format!("`copy` is not needed: {}s are always copied", t.show()),
                    args[0].span(),
                )
                .label(format!("this is a {}", t.show()))
                .secondary(name_span, "`copy` here")
                .help("assignment already copies it; write the value directly")
                .suggest(name_span.to(args[0].span()), args[0].span().lo.to_string(), ir_diag::Applicability::MaybeIncorrect, "remove the `copy(...)`");
                cx.err(d);
            }
            t
        }
        Builtin::TypeOf => {
            Ty::Str
        }
        Builtin::Iter => {
            // only meaningful in `for ... in`, checked at IterFor; a
            // direct call is a misuse
            let d = Diagnostic::error(
                code::NOT_A_FUNCTION,
                "`ipairs` can only be used in `for ... in ipairs(xs) do`".to_string(),
                span,
            )
            .help("write `for i, v in ipairs(xs) do ... end`");
            cx.err(d);
            Ty::Unknown
        }
    }
}

fn arity_err(cx: &mut Cx, name: &str, want: usize, got: usize, span: Span) {
    let d = Diagnostic::error(
        code::WRONG_ARG_TYPE,
        format!("`{name}` takes {want} argument{}, but {got} {} given", if want == 1 { "" } else { "s" }, if got == 1 { "was" } else { "were" }),
        span,
    );
    cx.err(d);
}

fn check_user_call(cx: &mut Cx, fid: FuncId, args: &[a::Expr], span: Span) -> Ty {
    if fid == usize::MAX {
        return Ty::Unknown;
    }
    let want = cx.funcs[fid].params.len();
    if want != args.len() {
        let fname = cx.funcs[fid].name.clone();
        let d = Diagnostic::error(
            code::WRONG_ARG_TYPE,
            format!("`{fname}` takes {want} argument{}, but {} {} given", if want == 1 { "" } else { "s" }, args.len(), if args.len() == 1 { "was" } else { "were" }),
            span,
        )
        .secondary(cx.funcs[fid].span, format!("`{fname}` is defined here"));
        cx.err(d);
    }
    // per-argument type check
    let params = cx.funcs[fid].params.clone();
    for (i, arg) in args.iter().enumerate() {
        if let Some(&pidx) = params.get(i) {
            let want_ty = cx.funcs[fid].locals[pidx].ty.clone();
            let got_ty = cx.expr_ty(arg).unwrap_or(Ty::Unknown);
            if want_ty != Ty::Unknown && got_ty != Ty::Unknown {
                if Ty::unify(&want_ty, &got_ty).is_none() {
                    // find the use site of the param for a good secondary span
                    let fname = cx.funcs[fid].name.clone();
                    let use_span = find_param_use_span(cx, fid, pidx);
                    let mut d = Diagnostic::error(
                        code::WRONG_ARG_TYPE,
                        format!("`{fname}` uses parameter {} as a {}, but this argument is a {}", cx.funcs[fid].locals[pidx].name, want_ty.show(), got_ty.show()),
                        arg.span(),
                    )
                    .label(format!("a {}", got_ty.show()))
                    .secondary(cx.funcs[fid].locals[pidx].span, "the parameter")
                    .secondary(use_span, format!("used as a {} here", want_ty.show()))
                    .help("convert the value or fix the call");
                    if want_ty == Ty::Str && got_ty != Ty::Str {
                        d = d.help("convert it: `tostring(x)`".to_string());
                    }
                    cx.err(d);
                }
            }
        }
    }
    // move checking at the call site for consume-mode params
    check_arg_modes(cx, fid, args.iter(), span);
    cx.funcs[fid].ret.clone()
}

fn find_param_use_span(cx: &Cx, fid: FuncId, pidx: LocalIdx) -> Span {
    let name = &cx.funcs[fid].locals[pidx].name;
    // scan the body for the first use (very small programs only)
    fn walk(b: &a::Block, name: &str, out: &mut Option<Span>) {
        for s in &b.stmts {
            walk_stmt(s, name, out);
        }
    }
    fn walk_expr(e: &a::Expr, name: &str, out: &mut Option<Span>) {
        if out.is_some() { return; }
        match e {
            a::Expr::Var(n) if n.name == *name => *out = Some(n.span),
            a::Expr::Field { base, .. } => walk_expr(base, name, out),
            a::Expr::Index { base, index, .. } => {
                walk_expr(base, name, out);
                walk_expr(index, name, out);
            }
            a::Expr::Call { func, args, .. } => {
                walk_expr(func, name, out);
                for a_ in args { walk_expr(a_, name, out); }
            }
            a::Expr::MethodCall { recv, args, .. } => {
                walk_expr(recv, name, out);
                for a_ in args { walk_expr(a_, name, out); }
            }
            a::Expr::Bin { lhs, rhs, .. } => { walk_expr(lhs, name, out); walk_expr(rhs, name, out); }
            a::Expr::Un { operand, .. } => walk_expr(operand, name, out),
            a::Expr::Table { fields, .. } => {
                for f in fields {
                    match f {
                        a::TableField::Named { value, .. } | a::TableField::Pos(value) => walk_expr(value, name, out),
                        a::TableField::Indexed { key, value } => { walk_expr(key, name, out); walk_expr(value, name, out); }
                    }
                }
            }
            _ => {}
        }
    }
    fn walk_stmt(s: &a::Stmt, name: &str, out: &mut Option<Span>) {
        if out.is_some() { return; }
        match s {
            a::Stmt::Local { init, .. } => for e in init { walk_expr(e, name, out) },
            a::Stmt::Assign { targets, values, .. } => {
                for e in targets { walk_expr(e, name, out) }
                for e in values { walk_expr(e, name, out) }
            }
            a::Stmt::Compound { target, value, .. } => { walk_expr(target, name, out); walk_expr(value, name, out); }
            a::Stmt::Expr(e) => walk_expr(e, name, out),
            a::Stmt::If { arms, else_, .. } => {
                for (c, b) in arms { walk_expr(c, name, out); walk(b, name, out) }
                if let Some(b) = else_ { walk(b, name, out) }
            }
            a::Stmt::While { cond, body, .. } => { walk_expr(cond, name, out); walk(body, name, out) }
            a::Stmt::Repeat { body, cond, .. } => { walk(body, name, out); walk_expr(cond, name, out) }
            a::Stmt::NumFor { start, limit, step, body, .. } => {
                walk_expr(start, name, out); walk_expr(limit, name, out);
                if let Some(s) = step { walk_expr(s, name, out) }
                walk(body, name, out);
            }
            a::Stmt::IterFor { iter, body, .. } => { walk_expr(iter, name, out); walk(body, name, out) }
            a::Stmt::Return(r) => for e in &r.values { walk_expr(e, name, out) },
            _ => {}
        }
    }
    let mut out = None;
    walk(&cx.funcs[fid].body, name, &mut out);
    out.unwrap_or(cx.funcs[fid].locals[pidx].span)
}

/// Check that arguments passed to consume-mode parameters are not
/// used afterwards (at the call site); called after modes are known —
/// Phase 1 approximates: recompute modes on demand.
fn check_arg_modes<'i>(cx: &mut Cx, fid: FuncId, args: impl Iterator<Item = &'i a::Expr>, span: Span) {
    let modes = compute_modes(cx, fid);
    for (i, arg) in args.enumerate() {
        if let Some(m) = modes.get(i) {
            if *m == Mode::Consume {
                if let a::Expr::Var(n) = arg {
                    mark_arg_moved(cx, n, span);
                }
            }
        }
    }
}

fn mark_arg_moved(cx: &mut Cx, n: &a::Name, call_span: Span) {
    // record: this name is moved at call_span; moveck reports uses
    cx.scopes
        .last_mut()
        .expect("scope")
        .moved
        .insert(n.name.clone(), call_span);
}

// ---------- type annotations ----------

fn resolve_type_ann(cx: &Cx, ann: &a::TypeExpr) -> Ty {
    match ann {
        a::TypeExpr::Named { name } => match name.name.as_str() {
            "number" | "float" => Ty::Float,
            "int" | "integer" => Ty::Int,
            "string" => Ty::Str,
            "bool" | "boolean" => Ty::Bool,
            other => {
                if cx.enum_types.contains_key(other) {
                    Ty::Enum(other.to_string())
                } else {
                    Ty::Unknown
                }
            }
        },
        a::TypeExpr::Optional { inner } => Ty::Opt(Box::new(resolve_type_ann(cx, inner))),
        a::TypeExpr::Array { inner } => Ty::Array(Box::new(resolve_type_ann(cx, inner))),
    }
}

// ---------- mode inference ----------

fn infer_fn_modes(cx: &mut Cx, fid: FuncId) {
    let modes = compute_modes(cx, fid);
    cx.funcs[fid].param_modes = modes;
}

fn compute_modes(cx: &Cx, fid: FuncId) -> Vec<Mode> {
    let f = &cx.funcs[fid];
    let mut modes = vec![Mode::Read; f.params.len()];
    for (i, &pidx) in f.params.iter().enumerate() {
        modes[i] = param_mode(&f.body, &f.locals[pidx].name);
    }
    modes
}

fn param_mode(body: &a::Block, name: &str) -> Mode {
    let mut m = Mode::Read;
    scan_block(body, name, &mut m);
    m
}

fn scan_block(b: &a::Block, name: &str, m: &mut Mode) {
    for s in &b.stmts {
        scan_stmt(s, name, m);
    }
    if let Some(r) = &b.ret {
        for e in &r.values {
            scan_escape(e, name, m);
        }
    }
}

fn scan_stmt(s: &a::Stmt, name: &str, m: &mut Mode) {
    use a::Stmt as S;
    match s {
        S::Local { init, .. } => for e in init { scan_expr(e, name, m) },
        S::Assign { targets, values, .. } => {
            for t in targets {
                // `p.field = v` mutates p; `p = v` doesn't (rebinding)
                match t {
                    a::Expr::Field { base, .. } | a::Expr::Index { base, .. } => {
                        scan_expr_assign(base, name, m)
                    }
                    _ => scan_expr(t, name, m),
                }
            }
            for v in values {
                scan_expr(v, name, m);
            }
        }
        S::Compound { target, value, .. } => {
            scan_expr(target, name, m);
            scan_expr(value, name, m);
        }
        S::Expr(e) => scan_expr(e, name, m),
        S::If { arms, else_, .. } => {
            for (c, b) in arms {
                scan_expr(c, name, m);
                scan_block(b, name, m);
            }
            if let Some(b) = else_ {
                scan_block(b, name, m);
            }
        }
        S::While { cond, body, .. } => {
            scan_expr(cond, name, m);
            scan_block(body, name, m);
        }
        S::Repeat { body, cond, .. } => {
            scan_block(body, name, m);
            scan_expr(cond, name, m);
        }
        S::NumFor { start, limit, step, body, .. } => {
            scan_expr(start, name, m);
            scan_expr(limit, name, m);
            if let Some(st) = step {
                scan_expr(st, name, m);
            }
            scan_block(body, name, m);
        }
        S::IterFor { iter, body, .. } => {
            scan_expr(iter, name, m);
            scan_block(body, name, m);
        }
        S::Return(r) => for e in &r.values { scan_escape(e, name, m) },
        S::FuncDecl { .. } | S::TypeDecl { .. } => {}
        S::Break(_) | S::Continue(_) => {}
        S::Drop(n, _) => {
            if n.name == name {
                *m = Mode::Consume;
            }
        }
    }
}

fn scan_expr(e: &a::Expr, name: &str, m: &mut Mode) {
    match e {
        a::Expr::Var(n) if n.name == name => {
            // read use; stays Read (or keeps current)
        }
        a::Expr::Field { base, .. } => scan_expr(base, name, m),
        a::Expr::Index { base, index, .. } => {
            scan_expr(base, name, m);
            scan_expr(index, name, m);
        }
        a::Expr::Call { func, args, .. } => {
            // passing to another function: Phase 1 treats unknown
            // callees as reads (builtins) — user functions handled via
            // their own modes in Phase 3. Conservative: read.
            scan_expr(func, name, m);
            for a_ in args {
                scan_expr(a_, name, m);
            }
        }
        a::Expr::MethodCall { recv, args, .. } => {
            scan_expr(recv, name, m);
            for a_ in args {
                scan_expr(a_, name, m);
            }
        }
        a::Expr::Bin { lhs, rhs, .. } => {
            scan_expr(lhs, name, m);
            scan_expr(rhs, name, m);
        }
        a::Expr::Un { operand, .. } => scan_expr(operand, name, m),
        a::Expr::Table { fields, .. } => {
            // a value stored into a table escapes its owner
            for f in fields {
                match f {
                    a::TableField::Named { value, .. } | a::TableField::Pos(value) => {
                        scan_escape(value, name, m)
                    }
                    a::TableField::Indexed { key, value } => {
                        scan_expr(key, name, m);
                        scan_escape(value, name, m);
                    }
                }
            }
        }
        a::Expr::Function { .. } => {
            // closure capture: Phase 2; if the name appears it would
            // be a capture (consume-ish); Phase 1 rejects closures.
        }
        a::Expr::Is { expr, .. } => scan_expr(expr, name, m),
        _ => {}
    }
}

/// `v` stored somewhere (table field, return value, call arg that
/// consumes): the parameter escapes, so its mode is Consume.
fn scan_escape(e: &a::Expr, name: &str, m: &mut Mode) {
    if let a::Expr::Var(n) = e {
        if n.name == name {
            *m = Mode::Consume;
            return;
        }
    }
    scan_expr(e, name, m);
}

/// `p.field = v`: base is mutated.
fn scan_expr_assign(e: &a::Expr, name: &str, m: &mut Mode) {
    if let a::Expr::Var(n) = e {
        if n.name == name && *m == Mode::Read {
            *m = Mode::Mutate;
        }
    } else {
        scan_expr(e, name, m);
    }
}

// ---------- move checking ----------

/// Track moved-out locals statement by statement; report use-after-move.
fn moveck_block(cx: &mut Cx, block: &a::Block) {
    for stmt in &block.stmts {
        moveck_stmt(cx, stmt);
    }
}

fn moveck_stmt(cx: &mut Cx, stmt: &a::Stmt) {
    use a::Stmt as S;
    match stmt {
        S::Local { names, init, .. } => {
            for e in init {
                moveck_expr_reads(cx, e);
            }
            // owning-type init moves the source var; F1: an
            // or-fallback init moves its selected operand — every
            // owning Var leaf of the or is marked (either operand
            // may be the selected one)
            for e in init {
                mark_or_moves(cx, e);
            }
            for (n, _) in names {
                cx.unmark_moved(&n.name);
            }
        }
        S::Assign { targets, values, .. } => {
            for v in values {
                moveck_expr_reads(cx, v);
            }
            for v in values {
                // F1: or-fallback values move their selected operand
                // (mark_or_moves covers the plain-Var case too)
                mark_or_moves(cx, v);
            }
            for t in targets {
                if let a::Expr::Var(n) = t {
                    cx.unmark_moved(&n.name);
                }
                // nested target reads (a[i] reads a)
                moveck_expr_reads(cx, t);
            }
        }
        S::Compound { target, value, .. } => {
            moveck_expr_reads(cx, value);
            moveck_expr_reads(cx, target);
        }
        S::Expr(e) => moveck_expr_reads(cx, e),
        S::If { arms, else_, .. } => {
            for (c, b) in arms {
                moveck_expr_reads(cx, c);
                // conservatively: check branch bodies with the same
                // moved-state (no merge; Phase 3 does dataflow on MIR)
                moveck_block(cx, b);
            }
            if let Some(b) = else_ {
                moveck_block(cx, b);
            }
        }
        S::While { cond, body, .. } => {
            moveck_expr_reads(cx, cond);
            moveck_block(cx, body);
        }
        S::Repeat { body, cond, .. } => {
            moveck_block(cx, body);
            moveck_expr_reads(cx, cond);
        }
        S::NumFor { start, limit, step, body, .. } => {
            moveck_expr_reads(cx, start);
            moveck_expr_reads(cx, limit);
            if let Some(s) = step {
                moveck_expr_reads(cx, s);
            }
            moveck_block(cx, body);
        }
        S::IterFor { iter, body, .. } => {
            moveck_expr_reads(cx, iter);
            moveck_block(cx, body);
        }
        S::Return(r) => {
            for e in &r.values {
                moveck_expr_reads(cx, e);
            }
        }
        S::FuncDecl { .. } | S::TypeDecl { .. } => {}
        S::Break(_) | S::Continue(_) => {}
        S::Drop(n, sp) => {
            if let Some(prev) = cx.is_moved(&n.name) {
                let d = Diagnostic::error(
                    code::PARTIALLY_MOVED,
                    format!("`{}` was already moved, so it cannot be dropped here", n.name),
                    *sp,
                )
                .label("dropped again here")
                .secondary(prev, "moved here");
                cx.err(d);
            } else if cx.lookup(&n.name).is_some() {
                cx.mark_moved(&n.name, *sp);
            }
        }
    }
}


/// Resolve the callee of a call expression to a function id, using the
/// resolution table filled by check_expr.
fn callee_of(cx: &Cx, func: &a::Expr) -> Option<FuncId> {
    match cx.get_res(func.span()) {
        Some(Res::NsFunc(ns, name)) if ns.is_empty() => name.parse::<usize>().ok(),
        Some(Res::NsFunc(ns, name)) => Some(find_ns_func(cx, ns.as_str(), name.as_str())),
        Some(Res::Local(f, idx)) => match &cx.funcs[*f].locals[*idx].ty {
            Ty::Func(fid) => Some(*fid),
            _ => None,
        },
        Some(Res::Global(idx)) => match &cx.globals[*idx].ty {
            Ty::Func(fid) => Some(*fid),
            _ => None,
        },
        _ => None,
    }
}

fn res_ty(cx: &Cx, res: Res) -> Option<Ty> {
    match res {
        Res::Local(f, i) => cx.funcs.get(f).map(|f| f.locals[i].ty.clone()),
        Res::Global(i) => cx.globals.get(i).map(|g| g.ty.clone()),
        _ => None,
    }
}

fn moveck_expr_reads(cx: &mut Cx, e: &a::Expr) {
    // first recurse
    match e {
        a::Expr::Var(n) => {
            if let Some(move_span) = cx.is_moved(&n.name) {
                if cx.lookup(&n.name).is_some() {
                    let d = Diagnostic::error(
                        code::USE_AFTER_MOVE,
                        format!("`{}` was moved and can no longer be used", n.name),
                        n.span,
                    )
                    .label(format!("`{}` is used here after the move", n.name))
                    .secondary(move_span, "moved here (tables are not copied automatically)")
                    .help(format!("if you need both, copy it: `local b = copy({})`", n.name));
                    cx.err(d);
                }
            }
        }
        a::Expr::Field { base, .. } => moveck_expr_reads(cx, base),
        a::Expr::Index { base, index, .. } => {
            moveck_expr_reads(cx, base);
            moveck_expr_reads(cx, index);
        }
        a::Expr::Call { func, args, .. } => {
            moveck_expr_reads(cx, func);
            // consume-mode parameters move their arguments
            if let Some(fid) = callee_of(cx, func) {
                if fid != usize::MAX {
                    let modes = compute_modes(cx, fid);
                    for (i, a_) in args.iter().enumerate() {
                        if modes.get(i) == Some(&Mode::Consume) {
                            // F1: an or-fallback argument moves its
                            // selected operand (mark_or_moves covers
                            // the plain-Var case too)
                            mark_or_moves(cx, a_);
                        }
                    }
                }
            }
            for a_ in args {
                moveck_expr_reads(cx, a_);
            }
        }
        a::Expr::MethodCall { recv, args, .. } => {
            moveck_expr_reads(cx, recv);
            // method call: Account.m(recv, args...); recv is param 0
            if let Some(a::Expr::Var(mn)) = Some(&**recv) {
                let _ = mn;
            }
            for a_ in args {
                moveck_expr_reads(cx, a_);
            }
        }
        a::Expr::Bin { lhs, rhs, .. } => {
            moveck_expr_reads(cx, lhs);
            moveck_expr_reads(cx, rhs);
        }
        a::Expr::Un { operand, .. } => moveck_expr_reads(cx, operand),
        a::Expr::Table { fields, .. } => {
            for f in fields {
                match f {
                    a::TableField::Named { value, .. } | a::TableField::Pos(value) => moveck_expr_reads(cx, value),
                    a::TableField::Indexed { key, value } => {
                        moveck_expr_reads(cx, key);
                        moveck_expr_reads(cx, value);
                    }
                }
            }
        }
        a::Expr::Is { expr, .. } => moveck_expr_reads(cx, expr),
        _ => {}
    }
}

/// F1 or-fallback move pin (SPEC §2.5): the nil check READS x (a tag
/// read, never a move); the SELECTED value follows the normal move
/// rules. Statically either operand may be the selected one and the
/// checker cannot prove which, so an `or` consumed by a moving
/// context (local init, assignment value, consume-mode call arg)
/// marks every OWNING-type Var leaf of the tree moved-from — using
/// either operand afterwards is USE_AFTER_MOVE until the binding is
/// re-assigned. Copy-type leaves (int/float/bool/string, `T?` of
/// those) keep the copy rule: nothing is marked. Pre-F1, `z = a or b`
/// marked NOTHING even for owning a/b (an unsound hole: the selected
/// value did move); F1 closes it for every or in a moving context.
fn mark_or_moves(cx: &mut Cx, e: &a::Expr) {
    match e {
        a::Expr::Bin { op: BinOp::Or, lhs, rhs, .. } => {
            mark_or_moves(cx, lhs);
            mark_or_moves(cx, rhs);
        }
        a::Expr::Var(n) => {
            if let Some(res) = cx.lookup(&n.name) {
                let t = res_ty(cx, res);
                if t.map(|t| t.is_owning()).unwrap_or(false) {
                    cx.mark_moved(&n.name, e.span());
                }
            }
        }
        _ => {}
    }
}

/// Moveck for function bodies (per function scope).
fn moveck_fn(cx: &mut Cx, fid: FuncId, body: &a::Block) {
    let _ = fid;
    moveck_block(cx, body);
}

// ---------- suggestions ----------

impl Cx {
    fn all_names(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for s in &self.scopes {
            for n in s.names.keys() {
                if !n.is_empty() && !n.chars().all(|c| c.is_ascii_digit()) {
                    out.push(n);
                }
            }
        }
        for g in &self.globals {
            out.push(&g.name);
        }
        out
    }
}

/// Edit distance for "did you mean" suggestions.
pub fn closest(name: &str, candidates: &[&str]) -> Option<String> {
    let mut best: Option<(usize, &str)> = None;
    for c in candidates {
        let d = edit_distance(name, c);
        if d <= 3 && best.map(|(bd, _)| d < bd).unwrap_or(true) {
            best = Some((d, c));
        }
    }
    best.map(|(_, c)| c.to_string())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut dp: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut prev = dp[0];
        dp[0] = i;
        for j in 1..=b.len() {
            let tmp = dp[j];
            dp[j] = (dp[j] + 1).min(dp[j - 1] + 1).min(prev + if a[i - 1] == b[j - 1] { 0 } else { 1 });
            prev = tmp;
        }
    }
    dp[b.len()]
}
