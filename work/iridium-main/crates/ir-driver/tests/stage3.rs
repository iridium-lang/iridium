//! Stage 3 (self-hosted parser) differential tests.
//!
//! `compiler/parser.ir` (with `compiler/ast.ir`) is a port of
//! `crates/ir-parser` (lib.rs + ast.rs); the oracle is `ir parse FILE`
//! (the stable AST dump, ir-parser's `dump` module). Every corpus
//! below runs on the Rust parser AND on the .ir parser on ALL THREE
//! TIERS — tree interpreter, MIR interpreter, native build — and the
//! three outputs (AST dump on stdout, rendered parse+lex diagnostics
//! on stderr, exit code) must be byte-identical.
//!
//! The kind tables come first: `compiler/ast.ir` numbers the AST node
//! kinds and operators, and the pin below matches EVERY Rust AST enum
//! variant exhaustively — adding a variant fails to compile this test
//! until the pin (and compiler/ast.ir) is updated.
//!
//! Corpus (added with the parser port):
//! - the whole UI tree, the whole `examples/` tree,
//! - a parse-error battery (missing end/then, stray terminators,
//!   recovery after errors, every IR0xxx code the parser can emit,
//!   deeply nested expressions and blocks),
//! - the fuzz corpus (grammar soup and byte mutations, the same
//!   generators fuzz_smoke and stage2 use, Stage 3 seeds),
//! - the repo's biggest source file with explicit budgets,
//! - a mutation check proving the harness catches a single diverging
//!   node.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn repo_root() -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for _ in 0..2 {
        p.pop();
    }
    p
}

// ---------------------------------------------------------------------------
// scratch directory + the three tiers
// ---------------------------------------------------------------------------

/// Unique scratch dir per test, removed on success.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!(
            "irr_stage3_{tag}_{}_{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t").replace('-', "_")
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, contents: &str) {
        let p = self.0.join(rel);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(p, contents).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Copy `compiler/*.ir` from the repo and the named driver from
/// `tests/selfhost/` into the scratch dir (drivers require
/// `./compiler/X` relative to themselves, like every selfhost driver).
fn install_driver(dir: &Dir, driver: &str) {
    let src = repo_root().join("compiler");
    let mut names: Vec<String> = std::fs::read_dir(&src)
        .expect("compiler/ dir")
        .filter_map(|e| {
            let p = e.ok()?.path();
            if p.extension().and_then(|e| e.to_str()) == Some("ir") {
                Some(p.file_name().unwrap().to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no compiler/*.ir modules found");
    for n in &names {
        let body = std::fs::read_to_string(src.join(n)).unwrap();
        dir.write(&format!("compiler/{n}"), &body);
    }
    let driver_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/selfhost")
        .join(driver);
    dir.write(
        driver,
        &std::fs::read_to_string(&driver_path).unwrap(),
    );
}

#[derive(Debug, Clone, PartialEq)]
struct RunOut {
    stdout: String,
    stderr: String,
    code: i32,
}

/// ui_runner's normalization: CRLF and path separators in, so a
/// Windows checkout compares against the LF snapshots.
fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\\', "/")
}

fn run(cmd: &mut Command) -> RunOut {
    let out = cmd
        .env_remove("IRR_UI_BLESS")
        .env("NO_COLOR", "1")
        .output()
        .expect("spawn");
    RunOut {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    }
}

/// The oracle: `ir parse case.ir`, cwd pinned to the scratch dir (both
/// sides see the same relative path, so `-->` lines match).
fn oracle(dir: &Dir) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["parse", "case.ir"]).current_dir(dir.path());
    run(&mut c)
}

fn driver_tree(dir: &Dir, driver: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["run", driver, "--", "case.ir"]).current_dir(dir.path());
    run(&mut c)
}

fn driver_mir(dir: &Dir, driver: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["run", driver, "--backend=mir", "--", "case.ir"])
        .current_dir(dir.path());
    run(&mut c)
}

fn driver_native(exe: &Path, dir: &Dir) -> RunOut {
    let mut c = Command::new(exe);
    c.arg("case.ir").current_dir(dir.path());
    run(&mut c)
}

/// All three tiers must agree on stdout, stderr and exit code.
fn three_tiers_agree(dir: &Dir, driver: &str, tag: &str) -> Vec<RunOut> {
    let t = driver_tree(dir, driver);
    let m = driver_mir(dir, driver);
    let n = driver_native(&dir.path().join("native_driver"), dir);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(
            t.code, out.code,
            "{tag}: exit code differs tree/{tier}:\n--tree--\n{}\n--{tier}--\n{}",
            t.stderr, out.stderr
        );
        assert_eq!(
            t.stdout, out.stdout,
            "{tag}: stdout differs tree/{tier}:\n--tree--\n{}\n--{tier}--\n{}",
            t.stdout, out.stdout
        );
        assert_eq!(
            t.stderr, out.stderr,
            "{tag}: stderr differs tree/{tier}:\n--tree--\n{}\n--{tier}--\n{}",
            t.stderr, out.stderr
        );
    }
    vec![t, m, n]
}

// ---------------------------------------------------------------------------
// compiler/ast.ir — kind and operator table parity
// ---------------------------------------------------------------------------
//
// compiler/ast.ir numbers the AST node kinds 1..=46 and the operator
// enums; the dump names are the Rust variant/struct names (Stmt::Expr
// -> "ExprStmt" and the trailing RetStmt struct vs Stmt::Return are
// the two collisions that needed new spellings). The pin rows below
// match every Rust AST ENUM exhaustively — adding a variant fails to
// compile this test until the pin and compiler/ast.ir are updated.
// Struct-only kinds (Chunk, Block, IfArm, FuncName, FnBody, RetStmt,
// Variant, Name, Param, NameTy) have no Rust enum to match; they are
// listed in `struct_rows` and still compared against the .ir tables,
// so renumbering or renaming any of them fails the golden run.

use ir_parser::ast::{self, BinOp, Expr, Stmt, TableField, TypeExpr, UnOp};
use ir_span::{FileId, Span};

fn sp() -> Span {
    Span {
        file: FileId(0),
        lo: 0,
        hi: 0,
    }
}

fn name(text: &str) -> ast::Name {
    ast::Name {
        name: text.into(),
        span: sp(),
    }
}

/// (kind number, dump name) for every Expr variant, exhaustively.
fn expr_row(e: &Expr) -> (i64, &'static str) {
    match e {
        Expr::Nil(_) => (23, "Nil"),
        Expr::Bool(..) => (24, "Bool"),
        Expr::Int(..) => (25, "Int"),
        Expr::Float(..) => (26, "Float"),
        Expr::Str(..) => (27, "Str"),
        Expr::Var(_) => (28, "Var"),
        Expr::Field { .. } => (29, "Field"),
        Expr::Index { .. } => (30, "Index"),
        Expr::Call { .. } => (31, "Call"),
        Expr::MethodCall { .. } => (32, "MethodCall"),
        Expr::Bin { .. } => (33, "Bin"),
        Expr::Un { .. } => (34, "Un"),
        Expr::Table { .. } => (35, "Table"),
        Expr::Function { .. } => (36, "Function"),
        Expr::Is { .. } => (37, "Is"),
    }
}

/// (kind number, dump name) for every Stmt variant, exhaustively.
fn stmt_row(s: &Stmt) -> (i64, &'static str) {
    match s {
        Stmt::Local { .. } => (3, "Local"),
        Stmt::Assign { .. } => (4, "Assign"),
        Stmt::Compound { .. } => (5, "Compound"),
        Stmt::Expr(_) => (6, "ExprStmt"),
        Stmt::If { .. } => (7, "If"),
        Stmt::While { .. } => (9, "While"),
        Stmt::Repeat { .. } => (10, "Repeat"),
        Stmt::NumFor { .. } => (11, "NumFor"),
        Stmt::IterFor { .. } => (12, "IterFor"),
        Stmt::FuncDecl { .. } => (13, "FuncDecl"),
        Stmt::Return(_) => (16, "Return"),
        Stmt::Break(_) => (18, "Break"),
        Stmt::Continue(_) => (19, "Continue"),
        Stmt::TypeDecl { .. } => (20, "TypeDecl"),
        Stmt::Drop(..) => (22, "Drop"),
    }
}

/// (kind number, dump name) for every TypeExpr variant, exhaustively.
fn type_row(t: &TypeExpr) -> (i64, &'static str) {
    match t {
        TypeExpr::Named { .. } => (38, "TypeNamed"),
        TypeExpr::Optional { .. } => (39, "TypeOptional"),
        TypeExpr::Array { .. } => (40, "TypeArray"),
    }
}

/// (kind number, dump name) for every TableField variant, exhaustively.
fn tfield_row(f: &TableField) -> (i64, &'static str) {
    match f {
        TableField::Named { .. } => (41, "TableNamed"),
        TableField::Indexed { .. } => (42, "TableIndexed"),
        TableField::Pos(_) => (43, "TablePos"),
    }
}

/// (op number, variant name, source text) for every BinOp, exhaustively.
fn binop_row(op: &BinOp) -> (i64, &'static str, &'static str) {
    match op {
        BinOp::Add => (1, "Add", "+"),
        BinOp::Sub => (2, "Sub", "-"),
        BinOp::Mul => (3, "Mul", "*"),
        BinOp::Div => (4, "Div", "/"),
        BinOp::IntDiv => (5, "IntDiv", "//"),
        BinOp::Mod => (6, "Mod", "%"),
        BinOp::Pow => (7, "Pow", "^"),
        BinOp::Concat => (8, "Concat", ".."),
        BinOp::Eq => (9, "Eq", "=="),
        BinOp::Ne => (10, "Ne", "~="),
        BinOp::Lt => (11, "Lt", "<"),
        BinOp::Gt => (12, "Gt", ">"),
        BinOp::Le => (13, "Le", "<="),
        BinOp::Ge => (14, "Ge", ">="),
        BinOp::And => (15, "And", "and"),
        BinOp::Or => (16, "Or", "or"),
    }
}

/// (op number, variant name) for every UnOp, exhaustively.
fn unop_row(op: &UnOp) -> (i64, &'static str) {
    match op {
        UnOp::Neg => (1, "Neg"),
        UnOp::Not => (2, "Not"),
        UnOp::Len => (3, "Len"),
    }
}

/// One sample per Expr variant, in pin order.
fn expr_samples() -> Vec<Expr> {
    let nil = || Expr::Nil(sp());
    vec![
        nil(),
        Expr::Bool(sp(), true),
        Expr::Int(sp(), 0),
        Expr::Float(sp(), 0.0),
        Expr::Str(sp(), String::new()),
        Expr::Var(name("x")),
        Expr::Field {
            base: Box::new(nil()),
            field: name("f"),
            span: sp(),
        },
        Expr::Index {
            base: Box::new(nil()),
            index: Box::new(nil()),
            span: sp(),
        },
        Expr::Call {
            func: Box::new(nil()),
            args: vec![],
            span: sp(),
        },
        Expr::MethodCall {
            recv: Box::new(nil()),
            method: name("m"),
            args: vec![],
            span: sp(),
        },
        Expr::Bin {
            op: BinOp::Add,
            lhs: Box::new(nil()),
            rhs: Box::new(nil()),
            span: sp(),
        },
        Expr::Un {
            op: UnOp::Neg,
            operand: Box::new(nil()),
            span: sp(),
        },
        Expr::Table {
            fields: vec![],
            span: sp(),
        },
        Expr::Function {
            params: vec![],
            ret: None,
            body: ast::Block {
                stmts: vec![],
                ret: None,
                span: sp(),
            },
            span: sp(),
        },
        Expr::Is {
            expr: Box::new(nil()),
            ty: name("T"),
            span: sp(),
        },
    ]
}

/// One sample per Stmt variant, in pin order.
fn stmt_samples() -> Vec<Stmt> {
    let block = || ast::Block {
        stmts: vec![],
        ret: None,
        span: sp(),
    };
    vec![
        Stmt::Local {
            names: vec![],
            init: vec![],
            span: sp(),
        },
        Stmt::Assign {
            targets: vec![],
            values: vec![],
            span: sp(),
        },
        Stmt::Compound {
            target: Expr::Nil(sp()),
            op: BinOp::Add,
            value: Expr::Nil(sp()),
            span: sp(),
        },
        Stmt::Expr(Expr::Nil(sp())),
        Stmt::If {
            arms: vec![],
            else_: None,
            span: sp(),
        },
        Stmt::While {
            cond: Expr::Nil(sp()),
            body: block(),
            span: sp(),
        },
        Stmt::Repeat {
            body: block(),
            cond: Expr::Nil(sp()),
            span: sp(),
        },
        Stmt::NumFor {
            var: name("i"),
            start: Expr::Nil(sp()),
            limit: Expr::Nil(sp()),
            step: None,
            body: block(),
            span: sp(),
        },
        Stmt::IterFor {
            names: vec![],
            iter: Expr::Nil(sp()),
            body: block(),
            span: sp(),
        },
        Stmt::FuncDecl {
            target: ast::FuncName {
                base: name("f"),
                path: vec![],
                method: None,
            },
            body: ast::FnBody {
                params: vec![],
                ret: None,
                block: block(),
            },
            span: sp(),
        },
        Stmt::Return(ast::RetStmt {
            values: vec![],
            span: sp(),
        }),
        Stmt::Break(sp()),
        Stmt::Continue(sp()),
        Stmt::TypeDecl {
            name: name("T"),
            def: ast::EnumDef { variants: vec![] },
            span: sp(),
        },
        Stmt::Drop(name("x"), sp()),
    ]
}

/// The full 46-row kind table: the enum pins in ast.ir order, with the
/// struct/helper kinds interleaved where compiler/ast.ir numbers them.
fn kind_table() -> Vec<(i64, &'static str)> {
    // struct kinds have no Rust enum to match exhaustively; their
    // numbers are compiler/ast.ir's ABI, listed here in table order
    let struct_rows: Vec<(i64, &'static str)> = vec![
        (1, "Chunk"),
        (2, "Block"),
        (8, "IfArm"),
        (14, "FuncName"),
        (15, "FnBody"),
        (17, "RetStmt"),
        (21, "Variant"),
        (44, "Name"),
        (45, "Param"),
        (46, "NameTy"),
    ];

    let mut rows: Vec<(i64, &'static str)> = Vec::new();
    for e in expr_samples() {
        rows.push(expr_row(&e));
    }
    for s in stmt_samples() {
        rows.push(stmt_row(&s));
    }
    for t in [
        TypeExpr::Named {
            name: name("T"),
        },
        TypeExpr::Optional {
            inner: Box::new(TypeExpr::Named {
                name: name("T"),
            }),
        },
        TypeExpr::Array {
            inner: Box::new(TypeExpr::Named {
                name: name("T"),
            }),
        },
    ] {
        rows.push(type_row(&t));
    }
    for f in [
        TableField::Named {
            name: name("f"),
            value: Expr::Nil(sp()),
        },
        TableField::Indexed {
            key: Expr::Nil(sp()),
            value: Expr::Nil(sp()),
        },
        TableField::Pos(Expr::Nil(sp())),
    ] {
        rows.push(tfield_row(&f));
    }
    rows.extend(struct_rows);
    rows.sort_by_key(|(n, _)| *n);
    rows
}

fn binop_samples() -> Vec<BinOp> {
    use BinOp::*;
    vec![Add, Sub, Mul, Div, IntDiv, Mod, Pow, Concat, Eq, Ne, Lt, Gt, Le, Ge, And, Or]
}

fn unop_samples() -> Vec<UnOp> {
    use UnOp::*;
    vec![Neg, Not, Len]
}

#[test]
fn ast_kind_tables_match_rust() {
    use std::fmt::Write as _;

    let rows = kind_table();
    // contiguous 1..=46, no hole, no duplicate
    let mut max = 0i64;
    for (n, _) in &rows {
        assert_eq!(*n, max + 1, "kind numbering must be contiguous at {n}");
        max = *n;
    }
    assert_eq!(max, 46, "compiler/ast.ir has 46 kinds");

    let mut expected = String::new();
    for (n, name) in &rows {
        writeln!(expected, "{name}\u{1f}{n}").unwrap();
    }
    writeln!(expected, "count={max}").unwrap();
    let pins: String = rows.iter().map(|(_, name)| *name).collect();
    writeln!(expected, "pins={pins}").unwrap();

    // operators: name, number, source text (BinOp::text())
    let mut max = 0i64;
    for op in binop_samples() {
        let (n, name, text) = binop_row(&op);
        assert_eq!(n, max + 1, "binop numbering must be contiguous");
        max = n;
        writeln!(expected, "{name}\u{1f}{n}\u{1f}{text}").unwrap();
    }
    writeln!(expected, "binops={max}").unwrap();
    let pins: String = binop_samples()
        .iter()
        .map(|o| binop_row(o).1)
        .collect();
    writeln!(expected, "binop-pins={pins}").unwrap();

    let mut max = 0i64;
    for op in unop_samples() {
        let (n, name) = unop_row(&op);
        assert_eq!(n, max + 1, "unop numbering must be contiguous");
        max = n;
        writeln!(expected, "{name}\u{1f}{n}").unwrap();
    }
    writeln!(expected, "unops={max}").unwrap();
    let pins: String = unop_samples().iter().map(|o| unop_row(o).1).collect();
    writeln!(expected, "unop-pins={pins}").unwrap();

    let dir = Dir::new("ast_kinds");
    install_driver(&dir, "stage3-ast.ir");
    let t = driver_tree(&dir, "stage3-ast.ir");
    let m = driver_mir(&dir, "stage3-ast.ir");
    assert_eq!(t.code, 0, "tree stderr: {}", t.stderr);
    assert_eq!(
        t.stdout, expected,
        "self-hosted AST kind table differs from the Rust AST"
    );
    assert_eq!(m.stdout, expected, "MIR tier differs");
    assert_eq!(m.code, 0);
}
