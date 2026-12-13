//! Phase 7 modules (SPEC §9): `local M = require("./util")`.
//!
//! A file is a module. Everything at its top level is **exported**
//! unless declared `local` (SYNTAX.md Q8 — exactly Lua's shape).
//! `require` takes a statically-known path string; no dynamic
//! requires (§11).
//!
//! Implementation: a source-to-source pass over the parsed AST,
//! before analysis, so type checking, MIR and all three execution
//! tiers handle modules without any tier-specific code.
//!
//! For each module textually required from a chunk we:
//!
//! 1. load + lex + parse it (recursively loading its own requires,
//!    with a load stack for cycle detection — IR0105-class error),
//! 2. inline its top-level statements into the using chunk under a
//!    fresh `mod_<n>_` prefix (no collisions between modules or with
//!    user names),
//! 3. replace the `require("path")` expression with a record literal
//!    `{ export = mod_<n>_export, ... }` referencing those globals.
//!
//! **Memoization (SPEC §9)**: modules are keyed by canonical path.
//! The FIRST require of a file inlines and runs it; every later
//! require — from the same chunk or any other file, diamond
//! dependencies included — reuses that inlined copy: the require
//! expression becomes a record literal over the SAME renamed
//! globals, so all sites observe one module instance (one set of
//! values, functions and shared state). The module's top level runs
//! exactly once per program, at its first require site.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ir_diag::{code, Diagnostic};
use ir_parser::ast::{Block, Expr, Name, Stmt};
use ir_span::Span;

/// One loaded module (its wrapped AST + the export list we found).
#[allow(dead_code)]
struct LoadedModule {
    /// `__ir_mod_<n>` — the hoisted wrapper function name.
    fname: String,
    /// the wrapper declaration to hoist into the using chunk
    decl: Stmt,
}

/// Errors are returned as diagnostics with the span of the require
/// call that caused them.
pub type ModResult<T> = Result<T, Diagnostic>;

/// Rewrite a parsed chunk so every `require("path")` expression
/// becomes a record literal of the module's exports.
///
/// Plan B (v0.3): the module's top-level statements are **inlined
/// into the using chunk's top level**, with every top-level name
/// prefixed `mod_<n>_` (no collisions between modules or with user
/// names). The require expression becomes
/// `{ export = mod_<n>_export, ... }` — a plain record literal, so
/// type inference, all executors and diagnostics handle modules
/// without tier-specific code. This mirrors Lua's sequential chunk
/// semantics with memoization: a module inlines and runs at its
/// FIRST require site (hoisted statements run first, like Lua's
/// top-level); later requires reuse the same instance (SPEC §9).
pub fn expand_requires(
    chunk: &mut Block,
    root: &Path,
    sm: &mut ir_span::SourceMap,
    src_loader: &dyn Fn(&Path) -> Result<String, String>,
) -> ModResult<()> {
    let mut st = Loader {
        root: root.to_path_buf(),
        src_loader,
        stack: Vec::new(),
        next_id: 0,
        inlined: Vec::new(),
        sm,
        export_decls: BTreeMap::new(),
        memo: BTreeMap::new(),
    };
    st.expand_block(chunk)?;
    // prepend the inlined module statements. `inlined` collected
    // outermost-first; insert(0) reverses, so reverse once more to
    // keep source order (a module's locals run before the code that
    // follows them, including function bodies that read them).
    for stmt in std::mem::take(&mut st.inlined).into_iter().rev() {
        chunk.stmts.insert(0, stmt);
    }
    Ok(())
}

struct Loader<'a> {
    root: PathBuf,
    src_loader: &'a dyn Fn(&Path) -> Result<String, String>,
    /// module files currently being expanded (cycle detection)
    stack: Vec<PathBuf>,
    next_id: usize,
    /// top-level statements to prepend to the using chunk
    inlined: Vec<Stmt>,
    /// the driver's source map: module files are loaded into it so
    /// module spans are real, unique and render correctly
    sm: &'a mut ir_span::SourceMap,
    /// export name -> declaration span of the module being expanded
    export_decls: BTreeMap<String, Span>,
    /// Memoized modules (SPEC §9): canonical path -> the require
    /// record's fields built at the module's FIRST require site. A
    /// later require of the same file clones these fields instead of
    /// inlining the module again — one inlined copy, one module
    /// instance, shared by every require site in the program.
    memo: BTreeMap<PathBuf, Vec<ir_parser::ast::TableField>>,
}

impl<'a> Loader<'a> {
    fn expand_block(&mut self, block: &mut Block) -> ModResult<()> {
        for stmt in &mut block.stmts {
            self.expand_stmt(stmt)?;
        }
        if let Some(ret) = &mut block.ret {
            for v in &mut ret.values {
                self.expand_expr(v)?;
            }
        }
        Ok(())
    }

    fn expand_stmt(&mut self, stmt: &mut Stmt) -> ModResult<()> {
        match stmt {
            Stmt::Local { init, .. } => {
                for e in init {
                    self.expand_expr(e)?;
                }
            }
            Stmt::Assign { targets, values, .. } => {
                for e in targets {
                    self.expand_expr(e)?;
                }
                for e in values {
                    self.expand_expr(e)?;
                }
            }
            Stmt::Compound { target, value, .. } => {
                self.expand_expr(target)?;
                self.expand_expr(value)?;
            }
            Stmt::Expr(e) => self.expand_expr(e)?,
            Stmt::If { arms, else_, .. } => {
                for (c, b) in arms.iter_mut() {
                    self.expand_expr(c)?;
                    self.expand_block(b)?;
                }
                if let Some(b) = else_ {
                    self.expand_block(b)?;
                }
            }
            Stmt::While { cond, body, .. } => {
                self.expand_expr(cond)?;
                self.expand_block(body)?;
            }
            Stmt::Repeat { body, cond, .. } => {
                self.expand_block(body)?;
                self.expand_expr(cond)?;
            }
            Stmt::NumFor { start, limit, step, body, .. } => {
                self.expand_expr(start)?;
                self.expand_expr(limit)?;
                if let Some(s) = step {
                    self.expand_expr(s)?;
                }
                self.expand_block(body)?;
            }
            Stmt::IterFor { iter, body, .. } => {
                self.expand_expr(iter)?;
                self.expand_block(body)?;
            }
            Stmt::FuncDecl { body, .. } => {
                self.expand_block(&mut body.block)?;
            }
            Stmt::Return(r) => {
                for v in &mut r.values {
                    self.expand_expr(v)?;
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::TypeDecl { .. } | Stmt::Drop(..) => {}
        }
        Ok(())
    }

    fn expand_expr(&mut self, e: &mut Expr) -> ModResult<()> {
        match e {
            Expr::Call { func, args, span } => {
                if let Expr::Var(n) = &**func {
                    if n.name == "require" && args.len() == 1 {
                        if let Expr::Str(_, path) = &args[0] {
                            let sp = *span;
                            let path = path.clone();
                            *e = self.require_expr(&path, sp)?;
                            return Ok(());
                        }
                    }
                }
                self.expand_expr(func)?;
                for a in args {
                    self.expand_expr(a)?;
                }
            }
            Expr::Field { base, .. } => self.expand_expr(base)?,
            Expr::Index { base, index, .. } => {
                self.expand_expr(base)?;
                self.expand_expr(index)?;
            }
            Expr::MethodCall { recv, args, .. } => {
                self.expand_expr(recv)?;
                for a in args {
                    self.expand_expr(a)?;
                }
            }
            Expr::Bin { lhs, rhs, .. } => {
                self.expand_expr(lhs)?;
                self.expand_expr(rhs)?;
            }
            Expr::Un { operand, .. } => self.expand_expr(operand)?,
            Expr::Table { fields, .. } => {
                for f in fields.iter_mut() {
                    match f {
                        ir_parser::ast::TableField::Named { value, .. } => self.expand_expr(value)?,
                        ir_parser::ast::TableField::Indexed { key, value } => {
                            self.expand_expr(key)?;
                            self.expand_expr(value)?;
                        }
                        ir_parser::ast::TableField::Pos(v) => self.expand_expr(v)?,
                    }
                }
            }
            Expr::Function { body, .. } => self.expand_block(body)?,
            Expr::Is { expr, .. } => self.expand_expr(expr)?,
            Expr::Var(_) | Expr::Nil(_) | Expr::Bool(..) | Expr::Int(..) | Expr::Float(..)
            | Expr::Str(..) => {}
        }
        Ok(())
    }

    /// Load a module and produce the record literal of its exports.
    fn require_expr(&mut self, path_str: &str, at: Span) -> ModResult<Expr> {
        // A require inside a module resolves relative to that module's
        // *directory* (the stack holds the module's file path — e.g.
        // `compiler/diag.ir` requiring `./span` means
        // `compiler/span.ir`, not `compiler/diag.ir/span.ir`).
        let base = self
            .stack
            .last()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.root.to_path_buf());
        let mut path = PathBuf::from(path_str);
        if !path.is_absolute() {
            path = base.join(path);
        }
        if path.extension().is_none() {
            path.set_extension("ir");
        }
        let canonical = normalize(&path);

        if self.stack.iter().any(|p| *p == canonical) {
            return Err(Diagnostic::error(
                code::ASSIGN_UNDECLARED,
                format!("circular require: `{path_str}` is already being loaded"),
                at,
            )
            .help("break the cycle by moving the shared code into a third module"));
        }

        // Memoization (SPEC §9): the module is already inlined (its
        // first require site put it there) — reuse that copy. The
        // cloned fields reference the same renamed globals, so this
        // site observes the same module instance: same values, same
        // functions, same shared state, top level already run once.
        // (Checked AFTER the cycle test: a require of a module that is
        // still being loaded is a cycle, not a memo hit.)
        if let Some(fields) = self.memo.get(&canonical) {
            return Ok(Expr::Table { fields: fields.clone(), span: at });
        }

        let src = (self.src_loader)(&canonical).map_err(|e| {
            Diagnostic::error(
                code::ASSIGN_UNDECLARED,
                format!("cannot load module `{path_str}`: {e}"),
                at,
            )
        })?;
        let (mut chunk, diags) = {
            let file = self.sm.load(&canonical.to_string_lossy().to_string(), &src);
            let (toks, mut diags) = ir_lexer::tokenize(file, &src);
            let (chunk, pdiags) = ir_parser::parse(toks);
            diags.extend(pdiags);
            (chunk.block, diags)
        };
        if let Some(d) = diags.into_iter().find(|d| d.level != ir_diag::Level::Warning) {
            return Err(d);
        }

        let id = self.next_id;
        self.next_id += 1;
        let prefix = format!("mod{id}_");

        // expand the module's own requires (nested), then collect its
        // top-level exports and rename them
        self.stack.push(canonical.clone());
        let r = self.expand_block(&mut chunk);
        self.stack.pop();
        r?;

        // exports: top-level names assigned without `local`, plus
        // non-dotted top-level `function name()` declarations
        let mut exports: Vec<String> = Vec::new();
        let mut export_decls: BTreeMap<String, Span> = BTreeMap::new();
        for stmt in &chunk.stmts {
            match stmt {
                Stmt::Assign { targets, .. } => {
                    for t in targets {
                        if let Expr::Var(n) = t {
                            if !exports.contains(&n.name) {
                                exports.push(n.name.clone());
                                export_decls.insert(n.name.clone(), n.span);
                            }
                        }
                    }
                }
                Stmt::FuncDecl { target, .. } => {
                    if target.path.is_empty() && target.method.is_none()
                        && !exports.contains(&target.base.name)
                    {
                        exports.push(target.base.name.clone());
                        export_decls.insert(target.base.name.clone(), target.base.span);
                    }
                }
                _ => {}
            }
        }
        self.export_decls = export_decls;
        if exports.is_empty() {
            return Err(Diagnostic::error(
                code::ASSIGN_UNDECLARED,
                format!(
                    "module `{path_str}` has no exports (top-level `local` items are private; assign without `local` to export)"
                ),
                at,
            )
            .help("e.g. `version = \"1.0\"` or `function greet() ... end`"));
        }
        exports.sort();

        // ---- the rename maps (F0-3) ----
        //
        // Exports keep the pre-F0 names: `mod<n>_<name>`, position-
        // insensitive (the documented rename quirk — a local named
        // like an export has its references renamed to the export's
        // global; exports-first precedence). Top-level locals get
        // their OWN namespace now: `mod<n>_L_<name>` (the merged-
        // chunk collision class dies). A local whose name is already
        // an export is not renamed at all — pre-F0 behavior,
        // preserved exactly. Both maps are position-insensitive to
        // the reference walk: the analyzer pre-declares every
        // chunk-level local into the top scope, so a use above the
        // declaration resolved to the SAME binding pre-F0, and
        // renaming every reference keeps that resolution identical.
        let mut occupied: BTreeSet<String> = BTreeSet::new();
        for e in &exports {
            occupied.insert(e.clone()); // the raw export name stays in the chunk
            occupied.insert(format!("{prefix}{e}"));
        }
        for stmt in &chunk.stmts {
            if let Stmt::Local { names, .. } = stmt {
                for (n, _) in names {
                    occupied.insert(n.name.clone()); // raw local names stay too
                }
            }
        }
        let names = ModNames {
            exports: exports
                .iter()
                .map(|e| (e.clone(), format!("{prefix}{e}")))
                .collect(),
            locals: BTreeMap::new(),
        };

        // pass 1: allocate each top-level local's `mod<n>_L_<name>`
        // (exports-first: a local named like an export is skipped)
        // and rewrite the declaration names in place. One binding
        // per name: the analyzer's pre-pass declares a chunk-level
        // local name once (a second `local x` reuses the binding),
        // so repeated names reuse the first allocation.
        let mut names = names;
        for stmt in &mut chunk.stmts {
            if let Stmt::Local { names: decls, .. } = stmt {
                for (n, _) in decls.iter_mut() {
                    if names.exports.contains_key(&n.name) {
                        continue; // the export wins; keep pre-F0 behavior
                    }
                    if let Some(existing) = names.locals.get(&n.name) {
                        n.name = existing.clone();
                        continue;
                    }
                    let new = alloc_local_name(&prefix, &n.name, &mut occupied);
                    names.locals.insert(n.name.clone(), new.clone());
                    n.name = new;
                }
            }
        }

        // pass 2: rewrite every reference through the scoped
        // resolver (shadow stack: nested locals, parameters and loop
        // variables win over both maps)
        let mut cx = RenameCtx { names: &names, scopes: Vec::new() };
        let mut inlined_stmts = Vec::new();
        for mut stmt in chunk.stmts {
            match &mut stmt {
                // a top-level local's initializer is NOT inside a
                // nested scope: its references resolve against the
                // two maps directly (the `local function` sugar's
                // own name is in the locals map, so its body's
                // self-references rename correctly — recursion)
                Stmt::Local { init, .. } => {
                    for e in init {
                        rw_expr(e, &mut cx);
                    }
                }
                _ => rw_stmt(&mut stmt, &mut cx),
            }
            inlined_stmts.push(stmt);
        }
        self.inlined.extend(inlined_stmts);

        // the require expression: { export = mod_<n>_export, ... }.
        // Field names reuse the module's original declaration spans
        // (they render correctly in errors). The synthesized Var for
        // each export's value needs a span that cannot collide with
        // any node of the module body: resolutions and the lowerer's
        // decl tables are keyed by (file, lo, hi), and a collision
        // cross-wires two names (observed with a module of 60
        // one-line globals: export i's span shifted by i landed
        // exactly on declaration i+1's name, so the assign wrote the
        // wrong global slot). Real nodes live below the file's byte
        // length, so one-byte spans past the end — one per export,
        // indexed — are collision-free by construction.
        let export_spans: BTreeMap<String, Span> = self.export_decls.clone();
        let past_end = src.len() as u32;
        let fields: Vec<ir_parser::ast::TableField> = exports
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let base = export_spans.get(x).copied().unwrap_or(at);
                let sp = Span::new(
                    base.file,
                    (past_end + 1 + i as u32) as usize,
                    (past_end + 2 + i as u32) as usize,
                );
                ir_parser::ast::TableField::Named {
                    name: Name { name: x.clone(), span: base },
                    value: Expr::Var(Name { name: format!("{prefix}{x}"), span: sp }),
                }
            })
            .collect();
        // memoize: every later require of this file (any chunk in the
        // program) reuses these exact fields — the same synthesized
        // spans are fine because they resolve to the same globals
        self.memo.insert(canonical.clone(), fields.clone());
        Ok(Expr::Table { fields, span: at })
    }
}

// ---- the scoped renamer (F0-3) ----
//
// One pass over an inlined module's chunk with a shadow stack:
//
//   * inner scopes (function bodies with their parameters, loop
//     variables, nested `local`s) SHADOW both rename maps — nested
//     locals, params and loop variables win, which the pre-F0
//     flat renamer got wrong (it renamed param references too);
//   * exports win over locals at module level (the documented
//     pre-F0 rename quirk, preserved: a module local named like an
//     export has its references renamed to the export's global);
//   * module top-level locals rename to `mod<n>_L_<name>`, so the
//     merged chunk's top level has one namespace per module.

/// The two module-level rename maps for one inlined module.
struct ModNames {
    /// export name -> `mod<n>_<name>` (position-insensitive)
    exports: BTreeMap<String, String>,
    /// top-level local name -> `mod<n>_L_<name>` (position-
    /// insensitive: the analyzer pre-declares every chunk-level
    /// local into the top scope, so every reference resolves to the
    /// one binding, above or below the declaration)
    locals: BTreeMap<String, String>,
}

/// Renaming state: the maps plus the shadow stack of inner scopes
/// (innermost last; each scope's names in declaration order).
struct RenameCtx<'a> {
    names: &'a ModNames,
    scopes: Vec<Vec<String>>,
}

impl<'a> RenameCtx<'a> {
    /// The replacement for one `Var` reference, or None to keep it.
    fn rename(&self, name: &str) -> Option<&str> {
        // innermost scope first: a nested local, parameter or loop
        // variable shadows everything and is never renamed
        if self.scopes.iter().rev().any(|s| s.iter().any(|n| n == name)) {
            return None;
        }
        if let Some(new) = self.names.exports.get(name) {
            return Some(new.as_str()); // exports-first (the pre-F0 quirk)
        }
        self.names.locals.get(name).map(|s| s.as_str())
    }

    fn rename_name(&self, n: &mut Name) {
        if let Some(new) = self.rename(&n.name) {
            n.name = new.to_string();
        }
    }
}

/// Allocate `mod<n>_L_<name>`, appending 2, 3, ... while the name
/// is taken (the collision fallback). `occupied` holds everything
/// the inlined chunk will contain: export renames, raw export
/// names, raw local names and the local renames already allocated.
fn alloc_local_name(prefix: &str, name: &str, occupied: &mut BTreeSet<String>) -> String {
    let base = format!("{prefix}L_{name}");
    if occupied.insert(base.clone()) {
        return base;
    }
    let mut k = 2u32;
    loop {
        let cand = format!("{base}{k}");
        if occupied.insert(cand.clone()) {
            return cand;
        }
        k += 1;
    }
}

/// Rewrite a NESTED block (an if arm, loop or function body): pushes
/// one scope for the block's own `local`s.
fn rw_block(b: &mut Block, cx: &mut RenameCtx) {
    cx.scopes.push(Vec::new());
    for s in &mut b.stmts {
        rw_stmt(s, cx);
    }
    if let Some(r) = &mut b.ret {
        for v in &mut r.values {
            rw_expr(v, cx);
        }
    }
    cx.scopes.pop();
}

/// Rewrite one statement of a NESTED block (top-level statements are
/// handled by `require_expr` itself: their `local`s are module
/// locals, allocated in pass 1).
fn rw_stmt(s: &mut Stmt, cx: &mut RenameCtx) {
    match s {
        Stmt::Local { names, init, .. } => {
            // `local f = function ... end` (one AST with the
            // `local function` sugar): f is in scope inside its own
            // body, so the shadow is recorded before the initializer
            // is walked (recursion renames correctly)
            let sugar = names.len() == 1
                && init.len() == 1
                && matches!(init[0], Expr::Function { .. });
            if sugar {
                cx.scopes
                    .last_mut()
                    .expect("nested local in a scope")
                    .push(names[0].0.name.clone());
            }
            for e in init.iter_mut() {
                rw_expr(e, cx);
            }
            if !sugar {
                let scope = cx.scopes.last_mut().expect("nested local in a scope");
                for (n, _) in names.iter() {
                    scope.push(n.name.clone());
                }
            }
        }
        Stmt::Assign { targets, values, .. } => {
            for e in targets {
                rw_expr(e, cx);
            }
            for e in values {
                rw_expr(e, cx);
            }
        }
        Stmt::Compound { target, value, .. } => {
            rw_expr(target, cx);
            rw_expr(value, cx);
        }
        Stmt::Expr(e) => rw_expr(e, cx),
        Stmt::If { arms, else_, .. } => {
            for (c, b) in arms.iter_mut() {
                rw_expr(c, cx);
                rw_block(b, cx);
            }
            if let Some(b) = else_ {
                rw_block(b, cx);
            }
        }
        Stmt::While { cond, body, .. } => {
            rw_expr(cond, cx);
            rw_block(body, cx);
        }
        Stmt::Repeat { body, cond, .. } => {
            // like the analyzer: the body's scope closes before the
            // condition is checked (repeat-until does not see body
            // locals here, unlike Lua)
            rw_block(body, cx);
            rw_expr(cond, cx);
        }
        Stmt::NumFor { var, start, limit, step, body, .. } => {
            rw_expr(start, cx);
            rw_expr(limit, cx);
            if let Some(s) = step {
                rw_expr(s, cx);
            }
            // the loop variable shadows inside the body only
            cx.scopes.push(vec![var.name.clone()]);
            rw_block(body, cx);
            cx.scopes.pop();
        }
        Stmt::IterFor { names, iter, body, .. } => {
            rw_expr(iter, cx);
            let vars: Vec<String> = names.iter().map(|n| n.name.clone()).collect();
            cx.scopes.push(vars);
            rw_block(body, cx);
            cx.scopes.pop();
        }
        Stmt::FuncDecl { target, body, .. } => {
            // the base name is a reference (an export, a module
            // local, or an outer name); dotted path entries and
            // method names are field names, never renamed
            cx.rename_name(&mut target.base);
            // parameters shadow the module's names inside the body
            let params: Vec<String> =
                body.params.iter().map(|p| p.name.name.clone()).collect();
            cx.scopes.push(params);
            rw_block(&mut body.block, cx);
            cx.scopes.pop();
        }
        Stmt::Return(r) => {
            for v in &mut r.values {
                rw_expr(v, cx);
            }
        }
        // drop of a module local must drop the RENAMED binding
        Stmt::Drop(name, _) => cx.rename_name(name),
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::TypeDecl { .. } => {}
    }
}

fn rw_expr(e: &mut Expr, cx: &mut RenameCtx) {
    match e {
        Expr::Var(n) => cx.rename_name(n),
        Expr::Field { base, .. } => rw_expr(base, cx),
        Expr::Index { base, index, .. } => {
            rw_expr(base, cx);
            rw_expr(index, cx);
        }
        Expr::Call { func, args, .. } => {
            rw_expr(func, cx);
            for a in args {
                rw_expr(a, cx);
            }
        }
        Expr::MethodCall { recv, args, .. } => {
            rw_expr(recv, cx);
            for a in args {
                rw_expr(a, cx);
            }
        }
        Expr::Bin { lhs, rhs, .. } => {
            rw_expr(lhs, cx);
            rw_expr(rhs, cx);
        }
        Expr::Un { operand, .. } => rw_expr(operand, cx),
        Expr::Table { fields, .. } => {
            for f in fields.iter_mut() {
                match f {
                    ir_parser::ast::TableField::Named { value, .. } => rw_expr(value, cx),
                    ir_parser::ast::TableField::Indexed { key, value } => {
                        rw_expr(key, cx);
                        rw_expr(value, cx);
                    }
                    ir_parser::ast::TableField::Pos(v) => rw_expr(v, cx),
                }
            }
        }
        Expr::Function { params, body, .. } => {
            let pnames: Vec<String> = params.iter().map(|p| p.name.name.clone()).collect();
            cx.scopes.push(pnames);
            rw_block(body, cx);
            cx.scopes.pop();
        }
        Expr::Is { expr, .. } => rw_expr(expr, cx),
        Expr::Nil(_) | Expr::Bool(..) | Expr::Int(..) | Expr::Float(..) | Expr::Str(..) => {}
    }
}

/// Lexical path normalization (no filesystem access, keeps `..`).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}
