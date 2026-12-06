//! The stable AST dump format (`ir parse`).
//!
//! `--emit=ast` prints Rust `Debug` — not a stable format, and the
//! Stage 3 self-hosted parser (`compiler/parser.ir`) could never
//! match it. The dump is therefore specified once, here, and the .ir
//! driver (`crates/ir-driver/tests/selfhost/parse-driver.ir`)
//! implements the same spec; a differential test holds them
//! byte-for-byte equal on every tier.
//!
//! Format — one line per node, LF endings, pre-order (parent first),
//! indented two spaces per depth level:
//!
//! ```text
//! KIND LO HI [FIELDS...]
//! ```
//!
//! * `KIND` — the node kind name (46 kinds; see `compiler/ast.ir`'s
//!   `KIND_NAMES`, pinned to the Rust AST by stage3.rs). The two Rust
//!   name collisions are resolved: `Stmt::Expr` prints `ExprStmt`,
//!   and the trailing `RetStmt` struct is distinct from
//!   `Stmt::Return` (which wraps one).
//! * `LO`, `HI` — decimal byte offsets of the node's half-open span
//!   in the file's UTF-8 bytes, the same offsets the diagnostics
//!   renderer uses. Rust AST nodes that carry no span of their own
//!   (the tuple/struct helpers) print a documented derivation:
//!   - `NameTy` (a `(Name, Option<TypeExpr>)` tuple) — the name's
//!     span;
//!   - `IfArm` (an `(Expr, Block)` tuple) — `cond.lo .. block.hi`;
//!   - `FuncName` — `base.lo .. (method | last path | base).hi`;
//!   - `FnBody` — `(first param name | ret | block).lo .. block.hi`;
//!   - `Param` — `name.lo .. (type | name).hi`;
//!   - `Variant` — `name.lo .. (last field type | name).hi`;
//!   - `Chunk` — the block's span.
//! * `FIELDS` — payloads and list counts, space-separated:
//!   - `Bool` — `true` / `false`;
//!   - `Int` — the i64 in decimal;
//!   - `Float` — the f64 in `tostring` form (ir-lexer's
//!     `stable_float`: integral finite floats keep `.0`);
//!   - `Str` — the value double-quoted and escaped (ir-lexer's
//!     `stable_escape`);
//!   - `Name` — the text, raw (identifier characters only);
//!   - `Bin` / `Un` / `Compound` — the operator's variant name
//!     (`Add`, `Concat`, `And`, `Neg`, ...);
//!   - list-carrying kinds print one count per list, in child order:
//!     `Block N` (stmts), `Local N M` (names, init), `Assign N M`
//!     (targets, values), `If N` (arms), `IterFor N` (names),
//!     `FnBody N` / `Function N` (params), `FuncName N` (path
//!     segments), `RetStmt N` (values), `Call N` / `MethodCall N`
//!     (args), `Table N` (fields), `TypeDecl N` (variants),
//!     `Variant N` (fields).
//! * Children follow on the next lines, one deeper, in a fixed order
//!   per kind (the order below). An ABSENT optional child prints a
//!   single `-` placeholder line at the child's depth, so the child
//!   position is always visible: `Block`'s trailing return, `If`'s
//!   else block, `NumFor`'s step, `FnBody`/`Function`'s return type,
//!   `FuncName`'s method, `Param`/`NameTy`'s type. Empty LISTS print
//!   nothing (their count is 0).
//!
//! Example — `local x = 1.5\n`:
//!
//! ```text
//! Chunk 0 13
//!   Block 0 13 1
//!     Local 0 13 1 1
//!       NameTy 6 7
//!         Name 6 7 x
//!         -
//!       Float 10 13 1.5
//!     -
//! ```
//!
//! Parse diagnostics are not part of the dump: the driver prints them
//! (after any lexical ones) to stderr through the standard renderer,
//! exactly like `ir check`, and exits 1 when any of them is an error.

use crate::ast::*;
use ir_lexer::{stable_escape, stable_float};

/// The whole chunk as one dump string (LF endings, trailing newline).
pub fn stable_dump(chunk: &Chunk) -> String {
    let mut d = Dumper { out: String::new(), depth: 0 };
    d.chunk(chunk);
    d.out
}

/// The variant name of a binary operator (the dump field for `Bin`
/// and `Compound` nodes; also pinned by stage3.rs against
/// compiler/ast.ir's BINOP_NAMES).
pub fn binop_name(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add => "Add",
        BinOp::Sub => "Sub",
        BinOp::Mul => "Mul",
        BinOp::Div => "Div",
        BinOp::IntDiv => "IntDiv",
        BinOp::Mod => "Mod",
        BinOp::Pow => "Pow",
        BinOp::Concat => "Concat",
        BinOp::Eq => "Eq",
        BinOp::Ne => "Ne",
        BinOp::Lt => "Lt",
        BinOp::Gt => "Gt",
        BinOp::Le => "Le",
        BinOp::Ge => "Ge",
        BinOp::And => "And",
        BinOp::Or => "Or",
    }
}

/// The variant name of a unary operator (the dump field for `Un`
/// nodes; also pinned by stage3.rs against compiler/ast.ir's
/// UNOP_NAMES).
pub fn unop_name(op: &UnOp) -> &'static str {
    match op {
        UnOp::Neg => "Neg",
        UnOp::Not => "Not",
        UnOp::Len => "Len",
    }
}

struct Dumper {
    out: String,
    depth: usize,
}

impl Dumper {
    fn line(&mut self, text: &str) {
        for _ in 0..self.depth {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn down(&mut self) {
        self.depth += 1;
    }

    fn up(&mut self) {
        self.depth -= 1;
    }

    fn absent(&mut self) {
        self.line("-");
    }

    // ---- structure ----

    fn chunk(&mut self, c: &Chunk) {
        self.line(&format!("Chunk {} {}", c.block.span.lo, c.block.span.hi));
        self.down();
        self.block(&c.block);
        self.up();
    }

    fn block(&mut self, b: &Block) {
        self.line(&format!("Block {} {} {}", b.span.lo, b.span.hi, b.stmts.len()));
        self.down();
        for s in &b.stmts {
            self.stmt(s);
        }
        match &b.ret {
            Some(r) => self.ret_stmt(r),
            None => self.absent(),
        }
        self.up();
    }

    fn ret_stmt(&mut self, r: &RetStmt) {
        self.line(&format!("RetStmt {} {} {}", r.span.lo, r.span.hi, r.values.len()));
        self.down();
        for v in &r.values {
            self.expr(v);
        }
        self.up();
    }

    fn name(&mut self, n: &Name) {
        self.line(&format!("Name {} {} {}", n.span.lo, n.span.hi, n.name));
    }

    /// A `(Name, Option<TypeExpr>)` pair — span is the name's.
    fn name_ty(&mut self, n: &Name, ty: &Option<TypeExpr>) {
        self.line(&format!("NameTy {} {}", n.span.lo, n.span.hi));
        self.down();
        self.name(n);
        match ty {
            Some(t) => self.type_expr(t),
            None => self.absent(),
        }
        self.up();
    }

    fn param(&mut self, p: &Param) {
        let hi = p
            .ty
            .as_ref()
            .map(|t| t.span().hi)
            .unwrap_or(p.name.span.hi);
        self.line(&format!("Param {} {}", p.name.span.lo, hi));
        self.down();
        self.name(&p.name);
        match &p.ty {
            Some(t) => self.type_expr(t),
            None => self.absent(),
        }
        self.up();
    }

    // ---- statements ----

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Local { names, init, span } => {
                self.line(&format!(
                    "Local {} {} {} {}",
                    span.lo,
                    span.hi,
                    names.len(),
                    init.len()
                ));
                self.down();
                for (n, t) in names {
                    self.name_ty(n, t);
                }
                for e in init {
                    self.expr(e);
                }
                self.up();
            }
            Stmt::Assign { targets, values, span } => {
                self.line(&format!(
                    "Assign {} {} {} {}",
                    span.lo,
                    span.hi,
                    targets.len(),
                    values.len()
                ));
                self.down();
                for t in targets {
                    self.expr(t);
                }
                for v in values {
                    self.expr(v);
                }
                self.up();
            }
            Stmt::Compound { target, op, value, span } => {
                self.line(&format!(
                    "Compound {} {} {}",
                    span.lo,
                    span.hi,
                    binop_name(op)
                ));
                self.down();
                self.expr(target);
                self.expr(value);
                self.up();
            }
            Stmt::Expr(e) => {
                self.line(&format!("ExprStmt {} {}", e.span().lo, e.span().hi));
                self.down();
                self.expr(e);
                self.up();
            }
            Stmt::If { arms, else_, span } => {
                self.line(&format!("If {} {} {}", span.lo, span.hi, arms.len()));
                self.down();
                for (c, b) in arms {
                    // an arm's extent: cond.lo .. block.hi
                    self.line(&format!("IfArm {} {}", c.span().lo, b.span.hi));
                    self.down();
                    self.expr(c);
                    self.block(b);
                    self.up();
                }
                match else_ {
                    Some(b) => self.block(b),
                    None => self.absent(),
                }
                self.up();
            }
            Stmt::While { cond, body, span } => {
                self.line(&format!("While {} {}", span.lo, span.hi));
                self.down();
                self.expr(cond);
                self.block(body);
                self.up();
            }
            Stmt::Repeat { body, cond, span } => {
                self.line(&format!("Repeat {} {}", span.lo, span.hi));
                self.down();
                self.block(body);
                self.expr(cond);
                self.up();
            }
            Stmt::NumFor { var, start, limit, step, body, span } => {
                self.line(&format!("NumFor {} {}", span.lo, span.hi));
                self.down();
                self.name(var);
                self.expr(start);
                self.expr(limit);
                match step {
                    Some(e) => self.expr(e),
                    None => self.absent(),
                }
                self.block(body);
                self.up();
            }
            Stmt::IterFor { names, iter, body, span } => {
                self.line(&format!(
                    "IterFor {} {} {}",
                    span.lo,
                    span.hi,
                    names.len()
                ));
                self.down();
                for n in names {
                    self.name(n);
                }
                self.expr(iter);
                self.block(body);
                self.up();
            }
            Stmt::FuncDecl { target, body, span } => {
                self.line(&format!("FuncDecl {} {}", span.lo, span.hi));
                self.down();
                self.func_name(target);
                self.fn_body(body);
                self.up();
            }
            Stmt::Return(r) => {
                self.line(&format!("Return {} {}", r.span.lo, r.span.hi));
                self.down();
                self.ret_stmt(r);
                self.up();
            }
            Stmt::Break(span) => {
                self.line(&format!("Break {} {}", span.lo, span.hi));
            }
            Stmt::Continue(span) => {
                self.line(&format!("Continue {} {}", span.lo, span.hi));
            }
            Stmt::TypeDecl { name, def, span } => {
                self.line(&format!(
                    "TypeDecl {} {} {}",
                    span.lo,
                    span.hi,
                    def.variants.len()
                ));
                self.down();
                self.name(name);
                for v in &def.variants {
                    let hi = v
                        .fields
                        .last()
                        .map(|(_, t)| t.span().hi)
                        .unwrap_or(v.name.span.hi);
                    self.line(&format!("Variant {} {} {}", v.name.span.lo, hi, v.fields.len()));
                    self.down();
                    self.name(&v.name);
                    for (n, t) in &v.fields {
                        self.name_ty(n, &Some(t.clone()));
                    }
                    self.up();
                }
                self.up();
            }
            Stmt::Drop(n, span) => {
                self.line(&format!("Drop {} {}", span.lo, span.hi));
                self.down();
                self.name(n);
                self.up();
            }
        }
    }

    fn func_name(&mut self, f: &FuncName) {
        let hi = f
            .method
            .as_ref()
            .or(f.path.last())
            .unwrap_or(&f.base)
            .span
            .hi;
        self.line(&format!("FuncName {} {} {}", f.base.span.lo, hi, f.path.len()));
        self.down();
        self.name(&f.base);
        for p in &f.path {
            self.name(p);
        }
        match &f.method {
            Some(m) => self.name(m),
            None => self.absent(),
        }
        self.up();
    }

    fn fn_body(&mut self, b: &FnBody) {
        let lo = b
            .params
            .first()
            .map(|p| p.name.span.lo)
            .or_else(|| b.ret.as_ref().map(|t| t.span().lo))
            .unwrap_or(b.block.span.lo);
        self.line(&format!("FnBody {} {} {}", lo, b.block.span.hi, b.params.len()));
        self.down();
        for p in &b.params {
            self.param(p);
        }
        match &b.ret {
            Some(t) => self.type_expr(t),
            None => self.absent(),
        }
        self.block(&b.block);
        self.up();
    }

    // ---- expressions ----

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Nil(s) => self.line(&format!("Nil {} {}", s.lo, s.hi)),
            Expr::Bool(s, v) => self.line(&format!(
                "Bool {} {} {}",
                s.lo,
                s.hi,
                if *v { "true" } else { "false" }
            )),
            Expr::Int(s, v) => self.line(&format!("Int {} {} {}", s.lo, s.hi, v)),
            Expr::Float(s, v) => {
                self.line(&format!("Float {} {} {}", s.lo, s.hi, stable_float(*v)))
            }
            Expr::Str(s, v) => self.line(&format!(
                "Str {} {} \"{}\"",
                s.lo,
                s.hi,
                stable_escape(v)
            )),
            Expr::Var(n) => {
                self.line(&format!("Var {} {}", n.span.lo, n.span.hi));
                self.down();
                self.name(n);
                self.up();
            }
            Expr::Field { base, field, span } => {
                self.line(&format!("Field {} {}", span.lo, span.hi));
                self.down();
                self.expr(base);
                self.name(field);
                self.up();
            }
            Expr::Index { base, index, span } => {
                self.line(&format!("Index {} {}", span.lo, span.hi));
                self.down();
                self.expr(base);
                self.expr(index);
                self.up();
            }
            Expr::Call { func, args, span } => {
                self.line(&format!("Call {} {} {}", span.lo, span.hi, args.len()));
                self.down();
                self.expr(func);
                for a in args {
                    self.expr(a);
                }
                self.up();
            }
            Expr::MethodCall { recv, method, args, span } => {
                self.line(&format!(
                    "MethodCall {} {} {}",
                    span.lo,
                    span.hi,
                    args.len()
                ));
                self.down();
                self.expr(recv);
                self.name(method);
                for a in args {
                    self.expr(a);
                }
                self.up();
            }
            Expr::Bin { op, lhs, rhs, span } => {
                self.line(&format!("Bin {} {} {}", span.lo, span.hi, binop_name(op)));
                self.down();
                self.expr(lhs);
                self.expr(rhs);
                self.up();
            }
            Expr::Un { op, operand, span } => {
                self.line(&format!("Un {} {} {}", span.lo, span.hi, unop_name(op)));
                self.down();
                self.expr(operand);
                self.up();
            }
            Expr::Table { fields, span } => {
                self.line(&format!("Table {} {} {}", span.lo, span.hi, fields.len()));
                self.down();
                for f in fields {
                    self.table_field(f);
                }
                self.up();
            }
            Expr::Function { params, ret, body, span } => {
                self.line(&format!("Function {} {} {}", span.lo, span.hi, params.len()));
                self.down();
                for p in params {
                    self.param(p);
                }
                match ret {
                    Some(t) => self.type_expr(t),
                    None => self.absent(),
                }
                self.block(body);
                self.up();
            }
            Expr::Is { expr, ty, span } => {
                self.line(&format!("Is {} {}", span.lo, span.hi));
                self.down();
                self.expr(expr);
                self.name(ty);
                self.up();
            }
        }
    }

    fn table_field(&mut self, f: &TableField) {
        match f {
            TableField::Named { name, value } => {
                self.line(&format!("TableNamed {} {}", name.span.lo, name.span.hi));
                self.down();
                self.name(name);
                self.expr(value);
                self.up();
            }
            TableField::Indexed { key, value } => {
                self.line(&format!("TableIndexed {} {}", key.span().lo, value.span().hi));
                self.down();
                self.expr(key);
                self.expr(value);
                self.up();
            }
            TableField::Pos(e) => {
                self.line(&format!("TablePos {} {}", e.span().lo, e.span().hi));
                self.down();
                self.expr(e);
                self.up();
            }
        }
    }

    fn type_expr(&mut self, t: &TypeExpr) {
        match t {
            TypeExpr::Named { name } => {
                self.line(&format!("TypeNamed {} {}", name.span.lo, name.span.hi));
                self.down();
                self.name(name);
                self.up();
            }
            TypeExpr::Optional { inner } => {
                self.line(&format!("TypeOptional {} {}", inner.span().lo, t.span().hi));
                self.down();
                self.type_expr(inner);
                self.up();
            }
            TypeExpr::Array { inner } => {
                self.line(&format!("TypeArray {} {}", inner.span().lo, t.span().hi));
                self.down();
                self.type_expr(inner);
                self.up();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;
    use ir_lexer::tokenize;
    use ir_span::FileId;

    fn dump(src: &str) -> String {
        let (toks, _) = tokenize(FileId(0), src);
        let (chunk, _) = parse(toks);
        stable_dump(&chunk)
    }

    #[test]
    fn stable_dump_shape() {
        assert_eq!(
            dump("local x = 1.5\n"),
            "Chunk 0 13\n  \
             Block 0 13 1\n    \
             Local 0 13 1 1\n      \
             NameTy 6 7\n        \
             Name 6 7 x\n        \
             -\n      \
             Float 10 13 1.5\n    \
             -\n"
        );
    }

    #[test]
    fn stable_dump_empty_file() {
        // no statements, no trailing return
        assert_eq!(dump(""), "Chunk 0 0\n  Block 0 0 0\n    -\n");
    }

    #[test]
    fn stable_dump_operators_and_precedence() {
        // right-assoc ^, tighter * — the tree shape shows in the dump
        let out = dump("local y = 1 + 2 * 3 ^ 4\n");
        assert!(out.contains("Bin 10 23 Add\n"), "{out}");
        assert!(out.contains("  Int 10 11 1\n"), "{out}");
        assert!(out.contains("Bin 14 23 Mul\n"), "{out}");
        assert!(out.contains("Bin 18 23 Pow\n"), "{out}");
        // .. is right-assoc
        let out = dump("local s = \"a\" .. \"b\" .. \"c\"\n");
        assert!(out.contains("Bin 10 27 Concat\n"), "{out}");
        assert!(out.contains("Bin 17 27 Concat\n"), "{out}");
    }

    #[test]
    fn stable_dump_payloads() {
        let out = dump("local a = true\nlocal b = false\nlocal c = \"x\\n\"\nlocal d = 42\n");
        assert!(out.contains("Bool 10 14 true\n"), "{out}");
        assert!(out.contains("Bool 25 30 false\n"), "{out}");
        // string payload: escaped like the token dump
        assert!(out.contains("Str 41 46 \"x\\n\"\n"), "{out}");
        assert!(out.contains("Int 57 59 42\n"), "{out}");
    }

    #[test]
    fn stable_dump_control_flow_and_optionals() {
        let src = "if a then\n    return\nend\n";
        let out = dump(src);
        // one arm, no else; empty trailing return values
        assert!(out.contains("If 0 24 1\n"), "{out}");
        assert!(out.contains("IfArm 3 21\n"), "{out}");
        assert!(out.contains("  Block 9 21 0\n"), "{out}");
        assert!(out.contains("    RetStmt 14 20 0\n"), "{out}");
        assert!(out.contains("  -\n"), "{out}"); // no else
        // NumFor without a step prints the placeholder
        let out = dump("for i = 1, 10 do\nend\n");
        assert!(out.contains("NumFor 0 20\n"), "{out}");
        assert!(out.contains("    -\n"), "{out}");
        // with a step
        let out = dump("for i = 1, 10, 2 do\nend\n");
        assert!(out.contains("NumFor 0 23\n"), "{out}");
        assert!(out.contains("    Int 15 16 2\n"), "{out}");
    }

    #[test]
    fn stable_dump_functions_and_types() {
        let src = "function f(a: int, b): string\n    return a\nend\n";
        let out = dump(src);
        assert!(out.contains("FuncDecl 0 46\n"), "{out}");
        assert!(out.contains("FuncName 9 10 0\n"), "{out}");
        assert!(out.contains("  Name 9 10 f\n"), "{out}");
        assert!(out.contains("    -\n"), "{out}"); // no method
        assert!(out.contains("FnBody 11 43 2\n"), "{out}");
        assert!(out.contains("Param 11 17\n"), "{out}");
        assert!(out.contains("  TypeNamed 14 17\n"), "{out}");
        assert!(out.contains("Param 19 20\n"), "{out}");
        assert!(out.contains("  TypeNamed 23 29\n"), "{out}"); // ret
        // local function sugar + typed local
        let out = dump("local function g(x: number?): int[]\n    return x\nend\n");
        assert!(out.contains("Function 0 52 1\n"), "{out}");
        assert!(out.contains("Param 17 26\n"), "{out}");
        assert!(out.contains("TypeOptional 20 26\n"), "{out}");
        assert!(out.contains("TypeArray 30 33\n"), "{out}");
    }

    #[test]
    fn stable_dump_calls_and_tables() {
        let out = dump("a.b:c(1, 2)\n");
        assert!(out.contains("MethodCall 0 11 2\n"), "{out}");
        assert!(out.contains("Field 0 3\n"), "{out}");
        let out = dump("local t = { x = 1, [k] = 2, 3 }\n");
        assert!(out.contains("Table 10 31 3\n"), "{out}");
        assert!(out.contains("TableNamed 12 13\n"), "{out}");
        assert!(out.contains("TableIndexed 20 26\n"), "{out}");
        assert!(out.contains("TablePos 28 29\n"), "{out}");
        // f "str" and f { ... } call sugar
        let out = dump("f \"s\"\n");
        assert!(out.contains("Call 0 5 1\n"), "{out}");
    }

    #[test]
    fn stable_dump_type_decls() {
        let out = dump("type Shape = Circle(r: number) | Rect\n");
        assert!(out.contains("TypeDecl 0 37 2\n"), "{out}");
        assert!(out.contains("Variant 13 29 1\n"), "{out}");
        assert!(out.contains("Variant 33 37 0\n"), "{out}");
    }

    #[test]
    fn stable_dump_recovery_keeps_going() {
        // missing then: IR0001, recovery parses the rest — the dump
        // shows the if with an arm and the following local
        let out = dump("if x do\n    print(x)\nend\nlocal y = 1\n");
        assert!(out.contains("Local 25 36 1 1\n"), "{out}");
        assert!(out.contains("If 0 24 1\n"), "{out}");
        assert!(out.contains("IfArm 3 24\n"), "{out}");
        assert!(out.contains("  Block 20 24 0\n"), "{out}");
    }
}


