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

/// Copy `compiler/*.ir` from the repo into the scratch dir (programs
/// require `./compiler/X` relative to themselves).
fn install_compiler(dir: &Dir) {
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
}

/// install_compiler plus the named driver from `tests/selfhost/`.
fn install_driver(dir: &Dir, driver: &str) {
    install_compiler(dir);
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

// ---------------------------------------------------------------------------
// Stage 3 (prep 1): declared parameter annotations are real types
// ---------------------------------------------------------------------------

/// Top-level `function` declarations used to register every parameter
/// as Unknown, IGNORING the declared annotation (`function set_a(p,
/// id: int, ...)`), while local functions already honored them. Param
/// types therefore depended entirely on call-site propagation — which
/// runs before callee return types are known — so passing a call
/// result (here: the node id from `new_node(p)`, whose own return
/// type was not yet in the tables) as an INDEX argument left the
/// parameter Unknown and the indexed write `p.na[id] = v` failed with
/// IR0303 ("an array is indexed by an int, not a unknown"). The exact
/// shape the Stage 3 parser needs, on all three tiers.
#[test]
fn annotated_params_are_real_types_on_every_tier() {
    let dir = Dir::new("annotated_params");
    dir.write(
        "prog.ir",
        r#"function new_parser(file: int)
    local na: int[] = { }
    return { file = file, na = na }
end
function set_a(p, id: int, v: int)
    p.na[id] = v
end
function new_node(p): int
    table.insert(p.na, 0)
    return #p.na
end
local p = new_parser(1)
local b = new_node(p)
set_a(p, b, 0)
local v = p.na[b]
if v ~= nil then
    print("id=" .. tostring(b) .. " v=" .. tostring(v))
end
os.exit(0)
"#,
    );
    let t = run_interp(dir.path(), "prog.ir", false);
    let m = run_interp(dir.path(), "prog.ir", true);
    let n = run_native(dir.path(), "prog.ir");
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(out.code, 0, "{tier} stderr: {}", out.stderr);
        assert_eq!(out.stdout, "id=1 v=0\n", "{tier} stdout differs");
    }
}

// ---------------------------------------------------------------------------
// Stage 3 (prep 2): labels on the same source line share it
// ---------------------------------------------------------------------------

/// compiler/diag.ir's renderer printed the source line once PER LABEL
/// — a diagnostic with a primary label and a secondary on the same
/// line (the parser's IR0010 duplicate-parameter is the first real
/// producer) rendered the line twice. Rust's renderer groups labels
/// by line: the source line once, then one marker line per label in
/// declaration order. This pins the .ir renderer to the Rust output,
/// byte for byte, on all three tiers.
#[test]
fn secondary_labels_share_the_source_line() {
    // the Rust oracle: the IR0010 shape the parser emits
    let src = "function f(x, x) return x end\n";
    let mut sm = ir_span::SourceMap::new();
    let file = sm.load("case.ir", src);
    let d = ir_diag::Diagnostic::error(
        "IR0010",
        "the parameter name `x` is used twice in this function".to_string(),
        ir_span::Span { file, lo: 14, hi: 15 },
    )
    .label("second use".to_string())
    .secondary(ir_span::Span { file, lo: 11, hi: 12 }, "first use".to_string())
    .help("give each parameter its own name".to_string());
    // render_all of the single diagnostic (plus the summary line)
    let expected = ir_diag::render_all(&[d], &sm, ir_diag::ColorMode::Never);

    // the .ir side: the same diagnostic through compiler/diag.ir
    let dir = Dir::new("shared_line");
    install_compiler(&dir);
    dir.write(
        "shared-line.ir",
        r#"local span = require("./compiler/span")
local diag = require("./compiler/diag")
local sm = span.smap_new()
local id = span.smap_load(sm, "case.ir", "function f(x, x) return x end\n")
local d = diag.error("IR0010", "the parameter name `x` is used twice in this function", id, 14, 15)
diag.label(d, "second use")
diag.secondary(d, id, 11, 12, "first use")
diag.help(d, "give each parameter its own name")
io.stderr(diag.render_all({ d }, sm))
os.exit(0)
"#,
    );
    dir.write("case.ir", src);
    let t = run_ir_shared(&dir);
    assert_eq!(t.code, 0, "stderr: {}", t.stderr);
    assert_eq!(
        t.stderr, expected,
        "the .ir renderer groups same-line labels differently"
    );
}


/// `ir run` (tree or MIR backend), cwd pinned to the dir.
fn run_interp(dir: &Path, src: &str, mir: bool) -> RunOut {
    let mut args: Vec<&str> = vec!["run", src];
    if mir {
        args.push("--backend=mir");
    }
    let mut c = Command::new(ir_binary());
    c.args(&args).current_dir(dir);
    run(&mut c)
}

/// Build and run a native binary, cwd pinned to the dir.
fn run_native(dir: &Path, src: &str) -> RunOut {
    let out_name = "stage3_native";
    let mut c = Command::new(ir_binary());
    c.args(["build", src, &format!("--out={out_name}")]).current_dir(dir);
    let build = run(&mut c);
    assert_eq!(build.code, 0, "ir build failed: {}", build.stderr);
    let mut c = Command::new(dir.join(out_name));
    c.current_dir(dir);
    let out = run(&mut c);
    let _ = std::fs::remove_file(dir.join(out_name));
    let _ = std::fs::remove_file(dir.join(format!("{out_name}.o")));
    out
}

/// Run a selfhost .ir program in the scratch dir on all three tiers;
/// stderr is the payload here (rendered diagnostics).
fn run_ir_shared(dir: &Dir) -> RunOut {
    let t = {
        let mut c = Command::new(ir_binary());
        c.args(["run", "shared-line.ir"]).current_dir(dir.path());
        run(&mut c)
    };
    let m = {
        let mut c = Command::new(ir_binary());
        c.args(["run", "shared-line.ir", "--backend=mir"])
            .current_dir(dir.path());
        run(&mut c)
    };
    let build = {
        let mut c = Command::new(ir_binary());
        c.args(["build", "shared-line.ir", "--out=shared_native"])
            .current_dir(dir.path());
        run(&mut c)
    };
    assert_eq!(build.code, 0, "native build failed: {}", build.stderr);
    let n = {
        let mut c = Command::new(dir.path().join("shared_native"));
        c.current_dir(dir.path());
        run(&mut c)
    };
    for (tier, out) in [("mir", &m), ("native", &n)] {
        assert_eq!(t.code, out.code, "tree/{tier} exit codes differ");
        assert_eq!(t.stderr, out.stderr, "tree/{tier} stderr differs");
    }
    t
}

// ---------------------------------------------------------------------------
// The differential: `ir parse` vs the .ir parser (parse-driver.ir)
// ---------------------------------------------------------------------------

/// Build the native parse driver once per test-binary run.
fn native_driver() -> PathBuf {
    use std::sync::OnceLock;
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let dir = Dir::new("native");
        install_driver(&dir, "parse-driver.ir");
        let build = {
            let mut c = Command::new(ir_binary());
            c.args(["build", "parse-driver.ir", "--out=parse_native"])
                .current_dir(dir.path())
                .env("NO_COLOR", "1");
            run(&mut c)
        };
        assert_eq!(
            build.code, 0,
            "native parse-driver build failed:\n{}{}",
            build.stdout, build.stderr
        );
        // leak the dir: the exe must outlive this call (the OS temp
        // cleaner eventually removes it; a few hundred KB)
        let p = dir.path().join("parse_native");
        std::mem::forget(dir);
        p
    })
    .clone()
}

/// One case: the input is written to `case.ir`, the oracle (`ir
/// parse`) and the three .ir-parser tiers run, and all four must
/// agree on stdout, stderr and exit code.
fn diff_case(dir: &Dir, tag: &str, src: &str) {
    dir.write("case.ir", src);
    let o = oracle(dir);
    let t = driver_tree(dir, "parse-driver.ir");
    let m = driver_mir(dir, "parse-driver.ir");
    let n = driver_native(&native_driver(), dir);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(
            o.code, out.code,
            "{tag}: exit code differs oracle/{tier} ({} vs {})\n--oracle stderr--\n{}\n--{tier} stderr--\n{}",
            o.code, out.code, o.stderr, out.stderr
        );
        assert_eq!(
            o.stdout, out.stdout,
            "{tag}: AST dump differs oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stdout, out.stdout
        );
        assert_eq!(
            o.stderr, out.stderr,
            "{tag}: diagnostics differ oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stderr, out.stderr
        );
    }
}

/// The smoke differential: one well-formed and one error case through
/// the whole pipeline (the full corpus lands with the harness).
#[test]
fn diff_smoke() {
    let dir = Dir::new("smoke");
    install_driver(&dir, "parse-driver.ir");
    diff_case(
        &dir,
        "smoke/good",
        "local x = 1.5\nif x then\n    print(\"hi\")\nend\n",
    );
    diff_case(
        &dir,
        "smoke/dup-param",
        "function f(x, x) return x end\n",
    );
    diff_case(
        &dir,
        "smoke/missing-then",
        "if x do\n    print(x)\nend\nlocal y = 1\n",
    );
}

// ---------------------------------------------------------------------------
// Stage 3 (prep 3): the native tier's call-depth budget is configurable
// ---------------------------------------------------------------------------

/// Native binaries enforced the interpreters' default 512 call depth
/// as a COMPILED-IN constant with no knob, while `ir run` grew
/// `--max-depth` in Stage 0 — so a legitimate deep-recursion program
/// (the self-hosted parser on nested input needs ~700 levels for the
/// repo's biggest source file) ran on the interpreters with a budget
/// but IR0605'd natively no matter what. The runtime now reads
/// IRR_MAX_DEPTH (default 512, unchanged behavior). Deep recursion on
/// the native tier still trades against the real thread stack.
#[test]
fn native_depth_budget_reads_irr_max_depth() {
    let dir = Dir::new("native_depth");
    // mutual recursion, 3000 levels deep
    let mut prog = String::from("function down(n: int): int\n    if n <= 0 then\n        return 0\n    end\n    return up(n - 1) + 1\nend\nfunction up(n: int): int\n    if n <= 0 then\n        return 0\n    end\n    return down(n - 1) + 1\nend\n");
    prog.push_str("print(\"r=\" .. tostring(down(3000)))\nos.exit(0)\n");
    dir.write("prog.ir", &prog);

    // the default budget trips IR0605 (exit 101) — parity with the
    // interpreters' default
    let out = run_native(dir.path(), "prog.ir");
    assert_eq!(out.code, 101, "default depth must stay 512: {}", out.stderr);
    assert!(out.stderr.contains("IR0605"), "{}", out.stderr);

    // a raised budget lets it run
    let build_name = "depth_native";
    let mut b = Command::new(ir_binary());
    b.args(["build", "prog.ir", &format!("--out={build_name}")])
        .current_dir(dir.path());
    let build = run(&mut b);
    assert_eq!(build.code, 0, "rebuild failed: {}", build.stderr);
    let mut c = Command::new(dir.path().join(build_name));
    c.current_dir(dir.path()).env("IRR_MAX_DEPTH", "20000");
    let out = run(&mut c);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "r=3000\n", "deep recursion result differs");
}

// ---------------------------------------------------------------------------
// The corpus differential
// ---------------------------------------------------------------------------

/// Recursively collect `*.ir` under `root` (relative display names for
/// tags).
fn collect_ir(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|x| x.to_str()) == Some("ir") {
                let body = std::fs::read_to_string(&p).unwrap();
                let name = p
                    .strip_prefix(root.parent().unwrap_or(root))
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((name, body));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn diff_ui_corpus() {
    let dir = Dir::new("ui");
    install_driver(&dir, "parse-driver.ir");
    let cases = collect_ir(&repo_root().join("crates/ir-driver/tests/ui"));
    assert!(
        cases.len() >= 60,
        "the UI corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    eprintln!("stage3/ui: {} cases ok (3 tiers each)", cases.len());
}

#[test]
fn diff_examples_corpus() {
    let dir = Dir::new("examples");
    install_driver(&dir, "parse-driver.ir");
    let cases = collect_ir(&repo_root().join("examples"));
    assert!(
        cases.len() >= 10,
        "the examples corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    eprintln!("stage3/examples: {} cases ok (3 tiers each)", cases.len());
}

/// One case with explicit interpreter budgets (deep nesting and the
/// big file need them): the interpreters get --max-steps/--max-depth,
/// the native binary gets IRR_MAX_DEPTH.
fn diff_case_budget(dir: &Dir, tag: &str, src: &str, steps: u64, depth: usize) {
    dir.write("case.ir", src);
    let o = oracle(dir);
    let t = {
        let mut c = Command::new(ir_binary());
        c.args([
            "run",
            "parse-driver.ir",
            &format!("--max-steps={steps}"),
            &format!("--max-depth={depth}"),
            "--",
            "case.ir",
        ])
        .current_dir(dir.path());
        run(&mut c)
    };
    let m = {
        let mut c = Command::new(ir_binary());
        c.args([
            "run",
            "parse-driver.ir",
            "--backend=mir",
            &format!("--max-steps={steps}"),
            &format!("--max-depth={depth}"),
            "--",
            "case.ir",
        ])
        .current_dir(dir.path());
        run(&mut c)
    };
    let n = {
        let mut c = Command::new(native_driver());
        c.arg("case.ir")
            .current_dir(dir.path())
            .env("IRR_MAX_DEPTH", format!("{depth}"));
        run(&mut c)
    };
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(
            o.code, out.code,
            "{tag}: exit code differs oracle/{tier} ({} vs {})\n--oracle stderr--\n{}\n--{tier} stderr--\n{}",
            o.code, out.code, o.stderr, out.stderr
        );
        assert_eq!(
            o.stdout, out.stdout,
            "{tag}: AST dump differs oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stdout, out.stdout
        );
        assert_eq!(
            o.stderr, out.stderr,
            "{tag}: diagnostics differ oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stderr, out.stderr
        );
    }
}

/// The parse-error battery: every IR0xxx code the Rust parser can
/// emit (IR0001 unexpected token, IR0002 missing end, IR0010
/// duplicate parameter), every recovery path, unterminated blocks,
/// stray terminators, and the statement shapes around them.
#[test]
fn diff_parse_error_battery() {
    let dir = Dir::new("parse_errors");
    install_driver(&dir, "parse-driver.ir");
    let mut cases: Vec<(&str, String)> = vec![
        // IR0001: missing then, with recovery to the following statement
        ("missing-then", "if x > 5 do\n    print(x)\nend\nlocal y = 1\n".into()),
        // IR0001 twice: the budget allows both
        ("two-errors", "if a do end\nif b do end\n".into()),
        // IR0001: expression expected
        ("expected-expr", "local = 5\nlocal y = 2\n".into()),
        ("expected-expr-eof", "local x =\n".into()),
        // IR0001: for-header shapes
        ("for-no-eq", "for = do end\n".into()),
        ("for-bad-head", "for 1 = 1, 2 do end\n".into()),
        ("for-missing-in", "for k, v xs do end\n".into()),
        // IR0001: type decls
        ("type-no-eq", "type X Circle\n".into()),
        ("type-no-name", "type = A | B\n".into()),
        ("variant-bad-field", "type T = A(x int) | B\n".into()),
        // IR0001: end of statement
        ("junk-after-stmt", "x = 1 y = 2\n".into()),
        ("stray-op", "x ? y\n".into()),
        ("lone-pipe", "x | y\n".into()),
        // IR0002: unterminated blocks
        ("missing-end-if", "if x then\n    print(x)\nlocal y = 2\nlocal z = 3\n".into()),
        ("missing-end-while", "while x do\n    y += 1\n".into()),
        ("missing-end-for", "for i = 1, 10 do\n    print(i)\n".into()),
        ("missing-end-func", "function f()\n    return 1\n".into()),
        ("missing-end-elseif", "if a then\n    x = 1\nelseif b then\n    y = 2\n".into()),
        ("missing-end-nested", "if a then\n    if b then\n        x = 1\n".into()),
        // repeat until: the cond parse fails at EOF
        ("repeat-eof", "repeat\n    x += 1\n".into()),
        // IR0010: duplicate parameters (primary + secondary labels)
        ("dup-param", "function f(x, x) return x end\n".into()),
        ("dup-param-typed", "function f(a: int, b: string, a: int) return a end\n".into()),
        ("dup-param-method", "function T:m(x, x) return x end\n".into()),
        ("dup-param-3x", "function f(x, x, x) return x end\n".into()),
        // stray block terminators must not hang recovery
        ("stray-end-else", "end \n else".into()),
        ("stray-terminators", "until elseif end \n end else".into()),
        ("only-end", "end".into()),
        // recovery after errors: well-formed code still parses
        ("recovery-then-good", "if x do\n    print(x)\nend\nlocal z = 3\n".into()),
        ("recovery-local", "local =\nlocal y = 2\nprint(y)\n".into()),
        ("recovery-many", "x ?\ny = 1\nz ?\nw = 2\n".into()),
        // semicolons and empty statements
        ("semicolons", ";;local x = 1;;print(x)\n".into()),
        // soft keywords in non-statement positions
        ("continue-as-name", "local continue = 1\nprint(continue)\n".into()),
        ("drop-as-call", "drop(x)\n".into()),
        ("type-as-name", "local type = 1\n".into()),
    ];
    // the error budget: 33 bad statements in a row — only the first 32
    // report, the 33rd and the rest stay silent, and the run still
    // ends with a complete dump
    let mut many = String::new();
    for _ in 0..33 {
        many.push_str("a ? b\n");
    }
    many.push_str("local ok = 1\n");
    cases.push(("error-budget-33", many));
    for (name, body) in &cases {
        diff_case(&dir, &format!("errors/{name}"), body);
    }
    eprintln!("stage3/parse-errors: {} cases ok (3 tiers each)", cases.len());
}

/// Deep nesting: expressions and blocks deep enough that the parser
/// recursion (about three frames per level) passes the 512 default
/// depth — the tiers run with explicit budgets (the native tier via
/// IRR_MAX_DEPTH), documented in docs/SELFHOST_NOTES.md.
#[test]
fn diff_deep_nesting() {
    let dir = Dir::new("deep");
    install_driver(&dir, "parse-driver.ir");
    let cases: Vec<(&str, String)> = vec![
        (
            "parens-300",
            format!("local x = {}1{}\n", "(".repeat(300), ")".repeat(300)),
        ),
        (
            "negs-400",
            format!("local x = {}1\n", "-".repeat(400)),
        ),
        (
            "nots-400",
            format!("local x = {}true\n", "not ".repeat(400)),
        ),
        (
            "concat-300",
            format!("local x = {}\"b\"\n", "\"a\" .. ".repeat(300)),
        ),
        (
            "carets-300",
            format!("local x = {}2\n", "2 ^ ".repeat(300)),
        ),
        (
            "tables-150",
            format!("local t = {}1{}\n", "{".repeat(150), ", 1}".repeat(150).replace(", 1}", "}")),
        ),
        (
            "nested-if-100",
            format!(
                "{}x = 1{}",
                "if a then\n".repeat(100),
                "end\n".repeat(100)
            ),
        ),
        (
            "nested-while-100",
            format!(
                "{}x += 1{}",
                "while a do\n".repeat(100),
                "end\n".repeat(100)
            ),
        ),
        (
            "nested-funcs-60",
            format!(
                "local f = {}0{}\n",
                "function()\nreturn ".repeat(60),
                " end".repeat(60)
            ),
        ),
        (
            "left-assoc-500",
            format!("local x = {}\n", vec!["1"; 500].join(" + ")),
        ),
        (
            "call-chain-200",
            format!("x{}\n", "(1)".repeat(200)),
        ),
        (
            "long-exprlist-500",
            format!("local a = {}\n", vec!["1"; 500].join(", ")),
        ),
        (
            "long-targets-200",
            format!("{} = 1\n", vec!["a"; 200].join(", ")),
        ),
        (
            "long-table-500",
            format!("local t = {{ {}\n }}\n", vec!["1"; 500].join(", ")),
        ),
    ];
    for (name, body) in &cases {
        diff_case_budget(&dir, &format!("deep/{name}"), body, 100_000_000, 16_384);
    }
    eprintln!("stage3/deep: {} cases ok (3 tiers each)", cases.len());
}

/// Grammar soup: the fuzz_smoke generator, Stage 3 seeds. Soup is
/// valid UTF-8 by construction; it exercises every recovery path.
#[test]
fn diff_fuzz_grammar_soup() {
    let dir = Dir::new("soup");
    install_driver(&dir, "parse-driver.ir");
    let mut rng = common::Rng::new(0x4952_3330); // "IR30"
    for i in 0..60 {
        let src = common::random_program(&mut rng);
        diff_case(&dir, &format!("soup/{i}"), &src);
    }
    eprintln!("stage3/soup: 60 cases ok (3 tiers each)");
}

/// Byte mutations of the seed corpus, lossy-decoded to valid UTF-8 so
/// every tier reads the same file.
#[test]
fn diff_fuzz_mutations() {
    let dir = Dir::new("mut");
    install_driver(&dir, "parse-driver.ir");
    let mut rng = common::Rng::new(0x4952_3331); // "IR31"
    for i in 0..60 {
        let seed = common::SEED_CORPUS[i % common::SEED_CORPUS.len()];
        let src = common::mutate(seed, &mut rng);
        diff_case(&dir, &format!("mutation/{i}"), &src);
    }
    eprintln!("stage3/mutations: 60 cases ok (3 tiers each)");
}

/// The repo's biggest source file through the whole differential:
/// 25,500 tokens, 697 lexical diagnostics (it is Rust source, so
/// `!`, lifetimes and friends all hit the lexer's recovery), heavy
/// statement-level parse recovery, 2,904 AST nodes — byte-identical
/// on all three tiers.
///
/// Budgets: the interpreters need an EXPLICIT step budget — the tree
/// tier uses ~8.8M steps and the MIR tier ~10.7M, both past the 5M
/// default — and every tier needs a depth budget past the 512
/// default (the parser recurses ~700 levels on this file; the native
/// tier gets IRR_MAX_DEPTH). See docs/SELFHOST_NOTES.md for the
/// measured numbers.
#[test]
fn diff_biggest_source_file() {
    let dir = Dir::new("big");
    install_driver(&dir, "parse-driver.ir");
    let src = std::fs::read_to_string(repo_root().join("crates/ir-hir/src/analyze.rs"))
        .expect("analyze.rs");
    let o = {
        dir.write("case.ir", &src);
        oracle(&dir)
    };
    assert!(o.stdout.lines().count() > 2_000, "AST dump shrank");
    assert!(
        o.stderr.matches("error[").count() > 500,
        "diagnostic count shrank"
    );
    diff_case_budget(&dir, "big", &src, 100_000_000, 16_384);
    eprintln!(
        "stage3/big: analyze.rs (106 KB, 25,500 tokens, {} diags) ok on 3 tiers",
        o.stderr.matches("error[").count()
    );
}

// ---------------------------------------------------------------------------
// mutation check: the harness must catch a one-node divergence
// ---------------------------------------------------------------------------

/// One input, oracle dump in hand: every tampered variant of the dump
/// must UNEQUAL the real .ir-parser output — proving the comparison
/// has no blind spot a single diverging node could slip through.
#[test]
fn harness_detects_single_node_divergence() {
    let dir = Dir::new("mutation_check");
    install_driver(&dir, "parse-driver.ir");
    let src = "local x = 1.5\nlocal s = \"a\\nb\"\nif x then print(s, 42) end\n";
    dir.write("case.ir", src);
    let o = oracle(&dir);
    let t = driver_tree(&dir, "parse-driver.ir");
    assert_eq!(o.stdout, t.stdout, "sanity: the untampered case must pass");

    let mut tampered: Vec<(&str, String)> = Vec::new();
    let lines: Vec<&str> = o.stdout.lines().collect();
    assert!(lines.len() >= 15, "unexpectedly small dump");
    // rename one kind (on its actual line — searched, not indexed)
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains("Float 10 13")).expect("the Float line");
        v[idx] = v[idx].replacen("Float", "Int", 1);
        tampered.push(("kind renamed", v.join("\n") + "\n"));
    }
    // one span off by one byte
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains("Float 10 13")).expect("the Float line");
        v[idx] = v[idx].replacen("10 13", "10 12", 1);
        tampered.push(("span off by one", v.join("\n") + "\n"));
    }
    // one payload changed
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains("Float 10 13 1.5")).expect("the Float line");
        v[idx] = v[idx].replacen("1.5", "1.6", 1);
        tampered.push(("payload changed", v.join("\n") + "\n"));
    }
    // one list count changed (the chunk Block's statement count)
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v
            .iter()
            .position(|l| l.trim_start().starts_with("Block"))
            .expect("a Block line");
        v[idx] = v[idx].replacen(" 3", " 2", 1);
        tampered.push(("list count changed", v.join("\n") + "\n"));
    }
    // one line dropped
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        v.remove(4);
        tampered.push(("line dropped", v.join("\n") + "\n"));
    }
    // one line duplicated
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let dup = v[2].clone();
        v.insert(2, dup);
        tampered.push(("line duplicated", v.join("\n") + "\n"));
    }
    // one indentation level changed (the structure encoding)
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v
            .iter()
            .position(|l| l.starts_with("    "))
            .expect("an indented line");
        v[idx] = v[idx].replacen("    ", "      ", 1);
        tampered.push(("indentation changed", v.join("\n") + "\n"));
    }
    // a `-` placeholder flipped to a real child line
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| *l == "        -").expect("a placeholder");
        v[idx] = "        TypeNamed 0 0".into();
        tampered.push(("placeholder replaced", v.join("\n") + "\n"));
    }
    for (what, fake) in &tampered {
        assert_ne!(
            fake.as_str(),
            t.stdout.as_str(),
            "harness blind spot: {what} was NOT detected"
        );
    }

    // end-to-end: change ONE byte of the input and the dumps must
    // disagree (a parser that diverges on one node cannot pass)
    let one_byte = src.replacen("1.5", "1.6", 1);
    dir.write("case.ir", &one_byte);
    let o2 = oracle(&dir);
    dir.write("case.ir", src);
    let t2 = driver_tree(&dir, "parse-driver.ir");
    assert_ne!(
        o2.stdout, t2.stdout,
        "a one-byte input change produced identical dumps"
    );
}
