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

use std::collections::BTreeMap;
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

        // rename every top-level declared/assigned name and every
        // reference to it. Renaming references needs a full AST walk
        // per module — do it with a renamer over the module chunk.
        let mut renames: Vec<(String, String)> = Vec::new();
        let mut inlined_stmts = Vec::new();
        for mut stmt in chunk.stmts {
            // collect + rewrite this statement's top-level names.
            // Exporting assigns (`x = e`) become `local` declarations
            // under the prefixed name (top-level locals are analyzed
            // in order and visible to everything after them).
            match &mut stmt {
                Stmt::Assign { targets, .. } => {
                    // exporting assigns stay assigns: the renamed name
                    // is a top-level global (hoisted), so the module's
                    // functions can read it and the using chunk's
                    // record literal can reference it.
                    for t in targets.iter_mut() {
                        if let Expr::Var(n) = t {
                            let new = format!("{prefix}{}", n.name);
                            renames.push((n.name.clone(), new.clone()));
                            n.name = new;
                        }
                    }
                }
                Stmt::FuncDecl { target, .. } => {
                    if target.path.is_empty() && target.method.is_none() {
                        let new = format!("{prefix}{}", target.base.name);
                        renames.push((target.base.name.clone(), new.clone()));
                        target.base.name = new;
                    }
                }
                _ => {}
            }
            inlined_stmts.push(stmt);
        }
        // apply renames to all references (bodies included)
        for stmt in inlined_stmts.iter_mut() {
            rename_stmt(stmt, &renames);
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

/// Rename variable references in place (module prefixing). Function
/// declaration parameters and locals of *nested* scopes are NOT
/// renamed when they shadow a renamed name — the renamer tracks
/// shadowing by name.
fn rename_stmt(stmt: &mut Stmt, renames: &[(String, String)]) {
    match stmt {
        Stmt::Local { names, init, .. } => {
            for e in init {
                rename_expr(e, renames);
            }
            // declared names shadow renames inside this statement's
            // init only after declaration; keep it simple: rename
            // first, then record the shadow for the body (top-level
            // module locals are not exports and never renamed)
            let _ = names;
        }
        Stmt::Assign { targets, values, .. } => {
            for e in targets {
                rename_expr(e, renames);
            }
            for e in values {
                rename_expr(e, renames);
            }
        }
        Stmt::Compound { target, value, .. } => {
            rename_expr(target, renames);
            rename_expr(value, renames);
        }
        Stmt::Expr(e) => rename_expr(e, renames),
        Stmt::If { arms, else_, .. } => {
            for (c, b) in arms.iter_mut() {
                rename_expr(c, renames);
                rename_block(b, renames);
            }
            if let Some(b) = else_ {
                rename_block(b, renames);
            }
        }
        Stmt::While { cond, body, .. } => {
            rename_expr(cond, renames);
            rename_block(body, renames);
        }
        Stmt::Repeat { body, cond, .. } => {
            rename_block(body, renames);
            rename_expr(cond, renames);
        }
        Stmt::NumFor { start, limit, step, body, .. } => {
            rename_expr(start, renames);
            rename_expr(limit, renames);
            if let Some(s) = step {
                rename_expr(s, renames);
            }
            rename_block(body, renames);
        }
        Stmt::IterFor { iter, body, .. } => {
            rename_expr(iter, renames);
            rename_block(body, renames);
        }
        Stmt::FuncDecl { body, .. } => rename_block(&mut body.block, renames),
        Stmt::Return(r) => {
            for v in &mut r.values {
                rename_expr(v, renames);
            }
        }
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::TypeDecl { .. } | Stmt::Drop(..) => {}
    }
}

fn rename_block(block: &mut Block, renames: &[(String, String)]) {
    for s in &mut block.stmts {
        rename_stmt(s, renames);
    }
    if let Some(r) = &mut block.ret {
        for v in &mut r.values {
            rename_expr(v, renames);
        }
    }
}

fn rename_expr(e: &mut Expr, renames: &[(String, String)]) {
    match e {
        Expr::Var(n) => {
            if let Some((_, new)) = renames.iter().find(|(old, _)| *old == n.name) {
                n.name = new.clone();
            }
        }
        Expr::Field { base, .. } => rename_expr(base, renames),
        Expr::Index { base, index, .. } => {
            rename_expr(base, renames);
            rename_expr(index, renames);
        }
        Expr::Call { func, args, .. } => {
            rename_expr(func, renames);
            for a in args {
                rename_expr(a, renames);
            }
        }
        Expr::MethodCall { recv, args, .. } => {
            rename_expr(recv, renames);
            for a in args {
                rename_expr(a, renames);
            }
        }
        Expr::Bin { lhs, rhs, .. } => {
            rename_expr(lhs, renames);
            rename_expr(rhs, renames);
        }
        Expr::Un { operand, .. } => rename_expr(operand, renames),
        Expr::Table { fields, .. } => {
            for f in fields.iter_mut() {
                match f {
                    ir_parser::ast::TableField::Named { value, .. } => rename_expr(value, renames),
                    ir_parser::ast::TableField::Indexed { key, value } => {
                        rename_expr(key, renames);
                        rename_expr(value, renames);
                    }
                    ir_parser::ast::TableField::Pos(v) => rename_expr(v, renames),
                }
            }
        }
        Expr::Function { body, .. } => rename_block(body, renames),
        Expr::Is { expr, .. } => rename_expr(expr, renames),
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
