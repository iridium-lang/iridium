//! Stage 4 (self-hosted HIR / semantic analysis) differential tests.
//!
//! Slice 4a ports name resolution and scopes: `compiler/analyze.ir`
//! (the analyzer's data layer + the main-chunk/function checking that
//! produces IR0101, IR0008, IR0009 and the resolution table),
//! `compiler/modules.ir` (require expansion: IR0102, renaming,
//! memoization, cycles) and `compiler/stdfn.ir` (the std-function
//! name table used to resolve `string.upper`-style callees).
//!
//! The oracle is `ir check FILE --emit=resolve-stable` (the stable
//! resolution dump, ir-hir's `dump` module — see docs/USAGE.md). Every
//! corpus below runs on the Rust compiler AND on the .ir analyzer on
//! ALL THREE TIERS — tree interpreter, MIR interpreter, native build.
//!
//! What slice 4a compares, precisely (the .ir side implements only the
//! 4a surface; later slices widen it):
//!
//! * **stdout** — the resolve-stable dump, with one documented
//!   carve-out: rows keyed by a METHOD_CALL node's own span are
//!   dropped from BOTH sides before comparing. Those rows (method-call
//!   sugar resolving to `std string.upper` and friends) are the only
//!   resolution rows whose value depends on inferred types — slice
//!   4b's surface. Slice 4b removes the filter.
//! * **stderr** — the rendered diagnostics, filtered to the codes the
//!   slice owns (the lex/parse codes, which Stages 2/3 already pin,
//!   plus IR0101, IR0102, IR0008, IR0009), with the trailing summary
//!   line recomputed from the surviving blocks. Non-4a analysis
//!   diagnostics (IR03xx/IR04xx/IR05xx/IR06xx-static) are dropped from
//!   the oracle side; the .ir side never emits them.
//! * **exit code** — the .ir side must exit 1 exactly when the
//!   filtered diagnostics contain an error; the oracle's own exit code
//!   is asserted against its unfiltered output.
//!
//! The Rust analyzer stays the default everywhere (the plan's
//! amendment): the .ir analysis lives only behind this harness and the
//! self-host drivers.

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
            "irr_stage4_{tag}_{}_{}",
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

// ---------------------------------------------------------------------------
// Stage 4 prep: the two data-structure patterns, probed on all three
// tiers before any analyzer code is written (the Stage 3 discipline)
// ---------------------------------------------------------------------------

/// The span-keyed bucket table: rows in flat parallel arrays, an
/// index by byte offset chaining same-offset rows across files,
/// set-overwrite semantics, lazy bucket growth. The expected output
/// below is hand-derived from the operations in
/// `selfhost/stage4-probe-bucket.ir`.
#[test]
fn probe_bucket_table_on_every_tier() {
    let expected = "\
rows=6
get(0,5,8)=301
get(1,5,9)=200
get(0,3,4)=400
get(2,5,8)=500
get(0,0,1)=600
get(1,0,1)=700
get(9,5,8)=-1
get(0,5,7)=-1
row 1: 0 5 8 301
row 2: 1 5 9 200
row 3: 0 3 4 400
row 4: 2 5 8 500
row 5: 0 0 1 600
row 6: 1 0 1 700
";
    let dir = Dir::new("probe_bucket");
    let body = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/selfhost/stage4-probe-bucket.ir"),
    )
    .unwrap();
    dir.write("probe.ir", &body);
    let run_one = |tier: &str, mir: bool| -> RunOut {
        let mut c = Command::new(ir_binary());
        let mut args = vec!["run".to_string(), "probe.ir".to_string()];
        if mir {
            args.push("--backend=mir".to_string());
        }
        c.args(&args).current_dir(dir.path());
        run(&mut c)
    };
    let t = run_one("tree", false);
    let m = run_one("mir", true);
    // native build
    let mut b = Command::new(ir_binary());
    b.args(["build", "probe.ir", "--out=probe_native"])
        .current_dir(dir.path());
    let build = run(&mut b);
    assert_eq!(build.code, 0, "native build failed: {}", build.stderr);
    let mut c = Command::new(dir.path().join("probe_native"));
    c.current_dir(dir.path());
    let n = run(&mut c);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(out.code, 0, "{tier} exit: {}", out.stderr);
        assert_eq!(out.stdout, expected, "{tier} output differs");
    }
}

/// The sorted scope frames: name-sorted rows in one flat store, frame
/// boundaries as row counts (push records, pop truncates), sorted
/// declare with same-frame overwrite (BTreeMap insert semantics), and
/// innermost-first lookup with sorted early exit.
#[test]
fn probe_sorted_frames_on_every_tier() {
    let expected = "\
top: a=2,b=1,c=3
top+inner: a=2,b=1,c=3,a=99,b=20,x=10
lookup a=99
lookup c=3
lookup z=-1
after pop: a=2,b=1,c=3
lookup a=2
overwrite in top: a=7,b=1,c=3
nested push/pop: a=7,b=1,c=3
";
    let dir = Dir::new("probe_frames");
    let body = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/selfhost/stage4-probe-frames.ir"),
    )
    .unwrap();
    dir.write("probe.ir", &body);
    let t = {
        let mut c = Command::new(ir_binary());
        c.args(["run", "probe.ir"]).current_dir(dir.path());
        run(&mut c)
    };
    let m = {
        let mut c = Command::new(ir_binary());
        c.args(["run", "probe.ir", "--backend=mir"])
            .current_dir(dir.path());
        run(&mut c)
    };
    let mut b = Command::new(ir_binary());
    b.args(["build", "probe.ir", "--out=probe_native"])
        .current_dir(dir.path());
    let build = run(&mut b);
    assert_eq!(build.code, 0, "native build failed: {}", build.stderr);
    let mut c = Command::new(dir.path().join("probe_native"));
    c.current_dir(dir.path());
    let n = run(&mut c);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(out.code, 0, "{tier} exit: {}", out.stderr);
        assert_eq!(out.stdout, expected, "{tier} output differs");
    }
}

// ---------------------------------------------------------------------------
// The 4a differential: `ir check --emit=resolve-stable` vs the .ir
// analyzer (check-driver.ir) on all three tiers
// ---------------------------------------------------------------------------

use ir_hir::{Builtin, Res};
use ir_lexer::tokenize;
use ir_parser::{ast as a, parse};
use ir_span::SourceMap;

/// The oracle: `ir check case.ir --emit=resolve-stable`, cwd pinned to
/// the scratch dir.
fn oracle(dir: &Dir) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["check", "case.ir", "--emit=resolve-stable"])
        .current_dir(dir.path());
    run(&mut c)
}

/// Build the native check driver once per test-binary run.
fn native_driver() -> PathBuf {
    use std::sync::OnceLock;
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let dir = Dir::new("native");
        install_driver(&dir, "check-driver.ir");
        let build = {
            let mut c = Command::new(ir_binary());
            c.args(["build", "check-driver.ir", "--out=check_native"])
                .current_dir(dir.path())
                .env("NO_COLOR", "1");
            run(&mut c)
        };
        assert_eq!(
            build.code, 0,
            "native check-driver build failed:\n{}{}",
            build.stdout, build.stderr
        );
        let p = dir.path().join("check_native");
        std::mem::forget(dir);
        p
    })
    .clone()
}

/// The (lo, hi) spans of METHOD_CALL nodes in the main file. Method
/// sugar resolving to a std function is the one resolution whose value
/// depends on the receiver's INFERRED TYPE (slice 4b's surface), so
/// RES rows at those spans are dropped from BOTH sides until 4b lands.
/// The spans come from parsing the input here; module-file colon calls
/// would not be filtered (none exist in the corpus — a divergence
/// there fails the diff loudly and extends this filter).
fn method_call_spans(src: &str) -> Vec<(usize, usize)> {
    // deeply nested inputs (the big file) overflow a default test
    // stack in debug builds — the parse and the walk run on a
    // big-stack thread, exactly like the CLI runs programs
    let src = src.to_string();
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(move || method_call_spans_impl(&src))
        .expect("spawn")
        .join()
        .expect("join")
}

fn method_call_spans_impl(src: &str) -> Vec<(usize, usize)> {
    let mut sm = SourceMap::new();
    let file = sm.load("case.ir", src);
    let (toks, _) = tokenize(file, src);
    let (chunk, _) = parse(toks);
    let mut out = Vec::new();
    fn walk_expr(e: &a::Expr, out: &mut Vec<(usize, usize)>) {
        match e {
            a::Expr::MethodCall { recv, args, .. } => {
                let sp = e.span();
                out.push((sp.lo, sp.hi));
                walk_expr(recv, out);
                for a_ in args {
                    walk_expr(a_, out);
                }
            }
            a::Expr::Field { base, .. } => walk_expr(base, out),
            a::Expr::Index { base, index, .. } => {
                walk_expr(base, out);
                walk_expr(index, out);
            }
            a::Expr::Call { func, args, .. } => {
                walk_expr(func, out);
                for a_ in args {
                    walk_expr(a_, out);
                }
            }
            a::Expr::Bin { lhs, rhs, .. } => {
                walk_expr(lhs, out);
                walk_expr(rhs, out);
            }
            a::Expr::Un { operand, .. } => walk_expr(operand, out),
            a::Expr::Table { fields, .. } => {
                for f in fields {
                    match f {
                        a::TableField::Named { value, .. } | a::TableField::Pos(value) => {
                            walk_expr(value, out)
                        }
                        a::TableField::Indexed { key, value } => {
                            walk_expr(key, out);
                            walk_expr(value, out);
                        }
                    }
                }
            }
            a::Expr::Is { expr, .. } => walk_expr(expr, out),
            _ => {}
        }
    }
    fn walk_block(b: &a::Block, out: &mut Vec<(usize, usize)>) {
        for s in &b.stmts {
            walk_stmt(s, out);
        }
        if let Some(r) = &b.ret {
            for v in &r.values {
                walk_expr(v, out);
            }
        }
    }
    fn walk_stmt(s: &a::Stmt, out: &mut Vec<(usize, usize)>) {
        match s {
            a::Stmt::Local { init, .. } => {
                for e in init {
                    walk_expr(e, out)
                }
            }
            a::Stmt::Assign { targets, values, .. } => {
                for e in targets {
                    walk_expr(e, out)
                }
                for e in values {
                    walk_expr(e, out)
                }
            }
            a::Stmt::Compound { target, value, .. } => {
                walk_expr(target, out);
                walk_expr(value, out);
            }
            a::Stmt::Expr(e) => walk_expr(e, out),
            a::Stmt::If { arms, else_, .. } => {
                for (c, b) in arms {
                    walk_expr(c, out);
                    walk_block(b, out);
                }
                if let Some(b) = else_ {
                    walk_block(b, out);
                }
            }
            a::Stmt::While { cond, body, .. } => {
                walk_expr(cond, out);
                walk_block(body, out);
            }
            a::Stmt::Repeat { body, cond, .. } => {
                walk_block(body, out);
                walk_expr(cond, out);
            }
            a::Stmt::NumFor { start, limit, step, body, .. } => {
                walk_expr(start, out);
                walk_expr(limit, out);
                if let Some(s) = step {
                    walk_expr(s, out);
                }
                walk_block(body, out);
            }
            a::Stmt::IterFor { iter, body, .. } => {
                walk_expr(iter, out);
                walk_block(body, out);
            }
            a::Stmt::Return(r) => {
                for e in &r.values {
                    walk_expr(e, out)
                }
            }
            _ => {}
        }
    }
    walk_block(&chunk.block, &mut out);
    out
}

/// Drop the method-sugar rows (see method_call_spans) from a dump —
/// but only the `std`-shaped ones: a method call resolving to a USER
/// namespace (`ns Account.deposit`) is name resolution and 4a produces
/// it; only the std-function sugar depends on the receiver's type.
fn filter_dump(out: &str, spans: &[(usize, usize)]) -> String {
    // the header count must match the surviving rows
    let dropped = out
        .lines()
        .filter(|l| {
            if l.starts_with("RES 0 ") {
                let parts: Vec<&str> = l.split(' ').collect();
                if parts.len() >= 5 {
                    if let (Ok(lo), Ok(hi)) = (parts[2].parse::<usize>(), parts[3].parse::<usize>()) {
                        return spans.contains(&(lo, hi)) && parts[4] == "std";
                    }
                }
            }
            false
        })
        .count();
    let mut kept = String::new();
    let mut header_done = false;
    for line in out.lines() {
        let mut drop = false;
        if line.starts_with("RES 0 ") {
            let parts: Vec<&str> = line.split(' ').collect();
            // RES FILE LO HI SHAPE...
            if parts.len() >= 5 {
                if let (Ok(lo), Ok(hi)) = (parts[2].parse::<usize>(), parts[3].parse::<usize>()) {
                    if spans.contains(&(lo, hi)) && parts[4] == "std" {
                        drop = true;
                    }
                }
            }
        }
        if !drop {
            if !header_done && line.starts_with("resolutions ") {
                let n: usize = line["resolutions ".len()..].trim().parse().unwrap_or(0);
                kept.push_str(&format!("resolutions {}", n.saturating_sub(dropped)));
                kept.push('\n');
                header_done = true;
            } else {
                kept.push_str(line);
                kept.push('\n');
            }
        } else {
            header_done = true;
        }
    }
    kept
}

/// Keep only the 4a-surface blocks: everything the lexer and parser
/// emit (IR00xx — Stages 2/3 already pin those) plus the name family
/// this slice owns (IR0101, IR0102). Returns the filtered stderr WITH
/// a recomputed summary line (so the .ir side's summary is still
/// compared), and the exit code the .ir side must produce.
fn keep_4a_stderr(err: &str) -> (String, i32) {
    // split into (block text, code, is_error); the summary line is not
    // part of any block
    let mut blocks: Vec<(String, String, bool)> = Vec::new();
    for line in err.lines() {
        let starts_block =
            (line.starts_with("error[") || line.starts_with("warning[")) && line.contains("]: ");
        if starts_block {
            let code = line
                .split('[')
                .nth(1)
                .and_then(|rest| rest.split(']').next())
                .unwrap_or("")
                .to_string();
            blocks.push((String::new(), code, line.starts_with("error")));
        }
        if line.starts_with("error: could not compile") || line.starts_with("warning: `") {
            continue; // the old summary — recomputed below
        }
        if let Some(last) = blocks.last_mut() {
            if !last.0.is_empty() {
                last.0.push('\n');
            }
            last.0.push_str(line);
        }
    }

    let mut out = String::new();
    let mut errors = 0usize;
    let mut warnings = 0usize;
    for (text, code, is_error) in &blocks {
        if !(code.starts_with("IR00") || code.starts_with("IR01")) {
            continue;
        }
        if *is_error {
            errors += 1;
        } else {
            warnings += 1;
        }
        out.push_str(text);
        out.push('\n');
    }
    if errors > 0 {
        let plural = if errors == 1 { "" } else { "s" };
        out.push_str(&format!(
            "error: could not compile due to {errors} previous error{plural}\n"
        ));
    } else if warnings > 0 {
        let plural = if warnings == 1 { "" } else { "s" };
        out.push_str(&format!("warning: `{warnings}` warning{plural} emitted\n"));
    }
    let exit = if errors > 0 { 1 } else { 0 };
    (out, exit)
}

/// One case: the input is written to `case.ir`, the oracle
/// (`ir check --emit=resolve-stable`) and the three .ir-analyzer tiers
/// run; the 4a surface must agree byte for byte (dump modulo the
/// method-sugar rows, stderr modulo the not-yet-ported codes, exit
/// code modulo non-4a errors), and the oracle's own exit code must
/// match its unfiltered output.
fn diff_case(dir: &Dir, tag: &str, src: &str) {
    dir.write("case.ir", src);
    let o = oracle(dir);
    // the oracle's exit: 1 exactly when its unfiltered stderr holds an
    // error block (warnings do not deny the run)
    let oracle_should_fail = o.stderr.contains("error[");
    assert_eq!(
        o.code,
        if oracle_should_fail { 1 } else { 0 },
        "{tag}: oracle exit code disagrees with its own diagnostics:\n{}",
        o.stderr
    );

    let spans = method_call_spans(src);
    let filtered_oracle_dump = filter_dump(&o.stdout, &spans);
    let (filtered_oracle_err, expected_code) = keep_4a_stderr(&o.stderr);

    let t = driver_tree(dir, "check-driver.ir");
    let m = driver_mir(dir, "check-driver.ir");
    let n = driver_native(&native_driver(), dir);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(
            expected_code, out.code,
            "{tag}: exit code differs expected/{tier} ({} vs {})\n--expected stderr--\n{}\n--{tier} stderr--\n{}",
            expected_code, out.code, filtered_oracle_err, out.stderr
        );
        assert_eq!(
            filtered_oracle_dump, out.stdout,
            "{tag}: resolve dump differs oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            filtered_oracle_dump, out.stdout
        );
        assert_eq!(
            filtered_oracle_err, out.stderr,
            "{tag}: diagnostics differ oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            filtered_oracle_err, out.stderr
        );
    }
}

/// A smoke differential through the whole 4a pipeline.
#[test]
fn diff_smoke() {
    let dir = Dir::new("smoke");
    install_driver(&dir, "check-driver.ir");
    diff_case(
        &dir,
        "smoke/good",
        "local x = 1.5\nif x then\n    print(\"hi\")\nend\n",
    );
    diff_case(
        &dir,
        "smoke/undefined",
        "local score = 10\nprint(scroe)\n",
    );
    diff_case(
        &dir,
        "smoke/loops",
        "break\ncontinue\n",
    );
}

/// The kind tables: Res kinds and builtin ids pinned to the Rust enums
/// (exhaustive matches — adding a variant fails the compile until the
/// .ir tables are updated).
#[test]
fn res_and_builtin_tables_match_rust() {
    // Res -> (kind number, needs-a, needs-b, needs-s)
    fn res_row(r: &Res) -> i64 {
        match r {
            Res::Global(_) => 1,
            Res::Local(_, _) => 2,
            Res::Builtin(_) => 3,
            Res::NsFunc(_, _) => 4,
            Res::Std(_) => 5,
            Res::Error => 6,
        }
    }
    let _ = res_row(&Res::Global(0));
    let _ = res_row(&Res::Local(0, 0));
    let _ = res_row(&Res::Builtin(Builtin::Print));
    let _ = res_row(&Res::NsFunc(String::new(), String::new()));
    let _ = res_row(&Res::Std(ir_hir::StdFn::StringLen));
    let _ = res_row(&Res::Error);

    // Builtin -> (id, from_name, name) — the from_name alias pairs
    // ("ipairs" and "pairs" both map to Iter) are listed explicitly
    fn builtin_row(b: &Builtin) -> (i64, &'static str) {
        match b {
            Builtin::Print => (1, "print"),
            Builtin::ToString => (2, "tostring"),
            Builtin::ToNumber => (3, "tonumber"),
            Builtin::Copy => (4, "copy"),
            Builtin::TypeOf => (5, "type_of"),
            Builtin::Iter => (6, "ipairs"),
        }
    }
    let mut expected = String::new();
    use std::fmt::Write as _;
    for b in [
        Builtin::Print,
        Builtin::ToString,
        Builtin::ToNumber,
        Builtin::Copy,
        Builtin::TypeOf,
        Builtin::Iter,
    ] {
        let (id, name) = builtin_row(&b);
        writeln!(expected, "{name}\u{1f}{id}").unwrap();
    }
    writeln!(expected, "pairs\u{1f}6").unwrap(); // the from_name alias
    writeln!(expected, "ipairs-alias\u{1f}6").unwrap();

    // StdFn::ALL -> the stdfn.ir name table, in discriminant order
    for (i, f) in ir_hir::stdfn::ALL.iter().enumerate() {
        writeln!(expected, "std\u{1f}{}\u{1f}{}", i, f.full_name()).unwrap();
    }

    let dir = Dir::new("tables");
    install_driver(&dir, "stage4-tables.ir");
    let t = driver_tree(&dir, "stage4-tables.ir");
    assert_eq!(t.code, 0, "tree stderr: {}", t.stderr);
    assert_eq!(
        t.stdout, expected,
        "self-hosted tables differ from the Rust enums"
    );
}

// ---------------------------------------------------------------------------
// Slice 4b, unit 1: the ty.ir type arena, golden against Rust
// ---------------------------------------------------------------------------

/// compiler/ty.ir (the self-hosted type arena) must agree with the
/// Rust `Ty` enum — kind numbers (pinned by the exhaustive match
/// below), show text, structural equality, unify and is_copy — on the
/// fixed battery built by `tests/selfhost/ty-driver.ir`. The expected
/// lines are COMPUTED here from `ir_hir::Ty`, never hand-written, so
/// any Rust-side change (or ty.ir divergence) fails the test. Runs on
/// all three tiers.
#[test]
fn ty_arena_matches_rust() {
    use ir_hir::Ty;
    use std::collections::BTreeMap;

    // The exhaustive kind pin: adding a Ty variant fails this test's
    // compile until compiler/ty.ir's table is updated.
    fn ty_kind(t: &Ty) -> i64 {
        match t {
            Ty::Int => 1,
            Ty::Float => 2,
            Ty::Bool => 3,
            Ty::Str => 4,
            Ty::Nil => 5,
            Ty::Unknown => 6,
            Ty::Opt(_) => 7,
            Ty::Array(_) => 8,
            Ty::Record(_) => 9,
            Ty::Func(_) => 10,
            Ty::Enum(_) => 11,
        }
    }
    let _ = ty_kind(&Ty::Int);

    fn rec(pairs: &[(&str, Ty)]) -> Ty {
        let mut m = BTreeMap::new();
        for (k, v) in pairs {
            m.insert(k.to_string(), v.clone());
        }
        Ty::Record(m)
    }

    // the battery — mirrors ty-driver.ir's constructions exactly
    let optint = Ty::Opt(Box::new(Ty::Int));
    let optoptint = Ty::Opt(Box::new(optint.clone()));
    let arrint = Ty::Array(Box::new(Ty::Int));
    let arrstr = Ty::Array(Box::new(Ty::Str));
    let arroptint = Ty::Array(Box::new(optint.clone()));
    let optarrint = Ty::Opt(Box::new(arrint.clone()));
    let rec1 = rec(&[("a", Ty::Int)]);
    let rec2 = rec(&[("a", Ty::Int), ("b", Ty::Str)]);
    // same map, inserted in the other order (ty-driver's rec2swapped)
    let rec2swapped = {
        let mut m = BTreeMap::new();
        m.insert("b".to_string(), Ty::Str);
        m.insert("a".to_string(), Ty::Int);
        Ty::Record(m)
    };
    let rec3 = rec(&[("a", Ty::Int), ("b", Ty::Int)]);
    let rec4 = rec(&[("a", optint.clone())]);
    let rec5 = rec(&[("z", Ty::Unknown)]);
    let recnest = rec(&[("inner", rec1.clone()), ("n", Ty::Int)]);
    let optrec = Ty::Opt(Box::new(rec2.clone()));
    let func0 = Ty::Func(0);
    let func1 = Ty::Func(1);
    let color = Ty::Enum("Color".into());
    let shape = Ty::Enum("Shape".into());
    // duplicate field insert: the second value wins (BTreeMap insert)
    let recdup = rec(&[("a", Ty::Float)]);

    let mut types: Vec<(&str, Ty)> = vec![
        ("int", Ty::Int),
        ("float", Ty::Float),
        ("bool", Ty::Bool),
        ("str", Ty::Str),
        ("nil", Ty::Nil),
        ("unknown", Ty::Unknown),
        ("optint", optint.clone()),
        ("optoptint", optoptint.clone()),
        ("arrint", arrint.clone()),
        ("arrstr", arrstr.clone()),
        ("arroptint", arroptint.clone()),
        ("optarrint", optarrint.clone()),
        ("rec1", rec1.clone()),
        ("rec2", rec2.clone()),
        ("rec2swapped", rec2swapped.clone()),
        ("rec3", rec3.clone()),
        ("rec4", rec4.clone()),
        ("rec5", rec5.clone()),
        ("recnest", recnest.clone()),
        ("optrec", optrec.clone()),
        ("func0", func0.clone()),
        ("func1", func1.clone()),
        ("color", color.clone()),
        ("shape", shape.clone()),
        ("recdup", recdup.clone()),
    ];
    let get = |name: &str| -> Ty {
        types
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, t)| t.clone())
            .unwrap()
    };

    let mut expected = String::new();
    use std::fmt::Write as _;
    for (name, t) in &types {
        writeln!(expected, "kind {name} {}", ty_kind(t)).unwrap();
        writeln!(expected, "show {name} {}", t.show()).unwrap();
        writeln!(expected, "copy {name} {}", if t.is_copy() { "true" } else { "false" }).unwrap();
    }
    for (a, b) in [
        ("int", "int"),
        ("int", "float"),
        ("float", "float"),
        ("str", "str"),
        ("nil", "nil"),
        ("unknown", "unknown"),
        ("unknown", "int"),
        ("optint", "optint"),
        ("optint", "int"),
        ("optint", "optoptint"),
        ("arrint", "arrint"),
        ("arrint", "arrstr"),
        ("arroptint", "arroptint"),
        ("rec1", "rec1"),
        ("rec1", "rec2"),
        ("rec2", "rec2swapped"),
        ("rec2", "rec3"),
        ("rec2", "rec4"),
        ("recnest", "recnest"),
        ("recnest", "rec2"),
        ("func0", "func0"),
        ("func0", "func1"),
        ("color", "color"),
        ("color", "shape"),
        ("color", "str"),
        ("recdup", "rec1"),
        ("recdup", "recdup"),
    ] {
        writeln!(
            expected,
            "eq {a} {b} {}",
            if get(a) == get(b) { "true" } else { "false" }
        )
        .unwrap();
    }
    for (a, b) in [
        ("int", "int"),
        ("int", "float"),
        ("unknown", "int"),
        ("int", "unknown"),
        ("unknown", "unknown"),
        ("nil", "optint"),
        ("optint", "nil"),
        ("nil", "int"),
        ("optint", "optint"),
        ("int", "optint"),
        ("optint", "float"),
        ("optint", "optoptint"),
        ("optrec", "rec2"),
        ("rec2", "optrec"),
        ("optrec", "rec1"),
        ("rec1", "rec1"),
        ("rec1", "rec2"),
        ("rec2", "rec2swapped"),
        ("rec2", "rec3"),
        ("rec2", "rec4"),
        ("rec4", "optint"),
        ("rec5", "rec1"),
        ("rec1", "rec5"),
        ("arrint", "arrint"),
        ("arrint", "arrstr"),
        ("arroptint", "arrint"),
        ("func0", "func0"),
        ("func0", "func1"),
        ("func0", "int"),
        ("color", "color"),
        ("color", "shape"),
        ("color", "int"),
        ("recdup", "recdup"),
        ("str", "str"),
        ("str", "int"),
    ] {
        let u = Ty::unify(&get(a), &get(b));
        let text = u.map(|t| t.show()).unwrap_or_else(|| "none".into());
        writeln!(expected, "unify {a} {b} {text}").unwrap();
    }
    types.clear(); // silence the unused-mut style lint on the vec

    // the driver, all three tiers
    let dir = Dir::new("ty_golden");
    install_driver(&dir, "ty-driver.ir");
    let t = driver_tree(&dir, "ty-driver.ir");
    assert_eq!(t.code, 0, "tree stderr: {}", t.stderr);
    assert_eq!(t.stdout, expected, "tree tier differs from the Rust Ty battery");
    let m = driver_mir(&dir, "ty-driver.ir");
    assert_eq!(m.code, 0, "mir stderr: {}", m.stderr);
    assert_eq!(m.stdout, expected, "mir tier differs from the Rust Ty battery");
    let mut b = Command::new(ir_binary());
    b.args(["build", "ty-driver.ir", "--out=ty_native"])
        .current_dir(dir.path());
    let build = run(&mut b);
    assert_eq!(build.code, 0, "native build failed: {}", build.stderr);
    let mut c = Command::new(dir.path().join("ty_native"));
    c.current_dir(dir.path());
    let n = run(&mut c);
    assert_eq!(n.code, 0, "native stderr: {}", n.stderr);
    assert_eq!(n.stdout, expected, "native tier differs from the Rust Ty battery");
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

/// The whole UI tree. Every case is just an input to `ir check`:
/// run-pass and panic cases type-check the same way. The modules/
/// cases need their sibling module files, so they run through
/// diff_module_case; everything else is a single file.
#[test]
fn diff_ui_corpus() {
    let dir = Dir::new("ui");
    install_driver(&dir, "check-driver.ir");
    let mut cases: Vec<(String, String)> = Vec::new();
    for sub in ["compile-fail", "run-pass", "memory", "panics"] {
        cases.extend(collect_ir(
            &repo_root().join("crates/ir-driver/tests/ui").join(sub),
        ));
    }
    assert!(
        cases.len() >= 40,
        "the UI corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    // the modules cases with their data trees
    let ui = repo_root().join("crates/ir-driver/tests/ui/modules");
    for main in ["modules.ir", "diamond.ir"] {
        let body = std::fs::read_to_string(ui.join(main)).unwrap();
        let mut files: Vec<(String, String)> = Vec::new();
        for p in collect_ir(&ui.join("data")) {
            files.push((format!("data/{}", p.1.trim_start_matches("modules/")), p.1));
        }
        // collect_ir returns (repo-relative-name, body); rebuild the
        // data/ relative names
        files.clear();
        for entry in std::fs::read_dir(ui.join("data")).unwrap().flatten() {
            let p = entry.path();
            if p.extension().and_then(|x| x.to_str()) == Some("ir") {
                let name = format!("data/{}", p.file_name().unwrap().to_string_lossy());
                files.push((name.clone(), std::fs::read_to_string(&p).unwrap()));
            }
        }
        diff_module_case(&dir, &format!("modules/{main}"), &files, &body);
    }
    eprintln!("stage4/ui: {} single cases + modules ok (3 tiers each)", cases.len());
}

#[test]
fn diff_examples_corpus() {
    let dir = Dir::new("examples");
    install_driver(&dir, "check-driver.ir");
    let cases = collect_ir(&repo_root().join("examples"));
    let cases: Vec<(String, String)> = cases
        .into_iter()
        .filter(|(name, _)| !name.starts_with("examples/modules/"))
        .collect();
    assert!(
        cases.len() >= 9,
        "the examples corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    // the modules example: main.ir requires ./util
    let memod = repo_root().join("examples/modules");
    let main = std::fs::read_to_string(memod.join("main.ir")).unwrap();
    let util = std::fs::read_to_string(memod.join("util.ir")).unwrap();
    diff_module_case(
        &dir,
        "examples/modules/main.ir",
        &[("util.ir".to_string(), util)],
        &main,
    );
    eprintln!("stage4/examples: {} cases ok (3 tiers each)", cases.len());
}

/// A module case: `main` becomes case.ir and every (rel-path, body)
/// sibling is written at its relative path, so requires resolve inside
/// the scratch dir exactly like the corpus checkout.
fn diff_module_case(dir: &Dir, tag: &str, files: &[(String, String)], main: &str) {
    for (rel, body) in files {
        dir.write(rel, body);
    }
    diff_case(dir, tag, main);
}

/// The slice-4a battery: every behavior this slice owns, with the
/// tricky corners called out. Each case runs through diff_case (the
/// oracle vs all three tiers).
#[test]
fn diff_4a_battery() {
    let dir = Dir::new("battery");
    install_driver(&dir, "check-driver.ir");
    let cases: Vec<(&str, String)> = vec![
        // IR0101 with and without a suggestion
        ("undef-suggest", "local score = 10\nprint(scroe)\n".into()),
        ("undef-no-suggest", "print(zzzzzzzzzz)\n".into()),
        ("undef-plain", "print(total)\n".into()),
        // suggestion tie-break: ab and ac are both distance 1 from ad;
        // the first name in scope order (sorted within the frame) wins
        (
            "suggest-tiebreak",
            "local ab = 1\nlocal ac = 2\nprint(ad)\n".into(),
        ),
        // shadowing: inner blocks, loop variables, params over globals
        (
            "shadow-inner-block",
            "local x = 1\nif true then\n    local x = 2\n    print(x)\nend\nprint(x)\n".into(),
        ),
        (
            "shadow-loop-var",
            "local i = 1\nfor i = 1, 3 do\n    print(i)\nend\nprint(i)\n".into(),
        ),
        (
            "param-shadows-global",
            "g = 1\nfunction f(g)\n    return g\nend\nprint(f(2))\n".into(),
        ),
        // a second top-level `local v` reuses the hoisted global slot
        // (the FIRST declaration's span is the slot's)
        ("two-local-same-name", "local v = 1\nlocal v = 2\nprint(v)\n".into()),
        // top-level locals are hoisted: a use BEFORE the line resolves
        ("use-before-local-decl", "print(x)\nlocal x = 1\n".into()),
        // assignment targets at the top level hoist as globals too
        ("use-before-assign", "print(x)\nx = 1\n".into()),
        // drop: resolved res row, and undefined with NO help line
        ("drop-ok-and-undef", "local x = 1\ndrop x\ndrop y\n".into()),
        // break/continue outside loops, inside each loop form, inside
        // an if inside a loop
        ("break-continue-outside", "break\ncontinue\n".into()),
        (
            "break-continue-inside",
            "while true do\n    break\nend\nfor i = 1, 2 do\n    continue\nend\nrepeat\n    break\nuntil false\n".into(),
        ),
        (
            "break-in-if-in-loop",
            "while true do\n    if true then\n        break\n    end\nend\n".into(),
        ),
        // diagnostic order: function bodies in fid order, then main
        (
            "diag-order-fns-then-main",
            "function a()\n    return aa\nend\nfunction b()\n    return bb\nend\nprint(cc)\n".into(),
        ),
        // local functions: self-recursion, params, the empty scope
        // (a local function CANNOT see globals — the Rust quirk), and
        // one local function inside a function body
        (
            "local-fn-selfrec",
            "local function fact(n)\n    if n <= 1 then\n        return 1\n    end\n    return n * fact(n - 1)\nend\nprint(fact(5))\n".into(),
        ),
        (
            "local-fn-no-globals",
            "g = 5\nlocal function f()\n    return g\nend\n".into(),
        ),
        (
            "local-fn-in-fn",
            "function outer()\n    local function inner(x)\n        return x\n    end\n    return inner(1)\nend\nprint(outer())\n".into(),
        ),
        (
            "local-fn-params",
            "local function f(a, b, c)\n    return a + b + c\nend\nprint(f(1, 2, 3))\n".into(),
        ),
        // namespaces: methods (implicit self on the BASE span), dotted
        // declarations, two namespaces with the same method (the first
        // in sorted order wins), an unknown method (IR0440 filtered,
        // but the visits and rows must agree)
        (
            "ns-methods",
            "local Account = {}\nfunction Account:new(o)\n    return { owner = o }\nend\nfunction Account:hi()\n    return self.owner\nend\nlocal a = Account:new(\"x\")\nprint(a:hi())\n".into(),
        ),
        (
            "ns-dotted-decl",
            "local A = {}\nfunction A.f()\n    return 1\nend\nprint(A.f())\n".into(),
        ),
        (
            "ns-two-same-method",
            "local A = {}\nlocal B = {}\nfunction A:run()\n    return 1\nend\nfunction B:run()\n    return 2\nend\nlocal a = {}\nprint(a:run())\n".into(),
        ),
        ("method-unknown", "local a = {}\nprint(a:nope())\n".into()),
        // std namespaces: dotted calls resolve; a local shadowing the
        // namespace name suppresses the std path (falls to the field
        // path with its IR0410 — filtered, but the row set must agree)
        ("dotted-std", "local s = string.upper(\"a\")\nprint(s)\n".into()),
        ("std-shadowed-by-local", "local string = 1\nprint(string.upper(\"a\"))\n".into()),
        // math.pi / math.e short-circuit before the base is checked
        ("math-pi", "local x = math.pi\nprint(x)\n".into()),
        ("math-pi-shadowed", "local math = 1\nlocal x = math.pi\n".into()),
        // builtins, including ipairs referenced as a value (the Iter
        // misuse diagnostic IR0304 is 4b's — filtered)
        (
            "builtins",
            "print(1)\nlocal s = tostring(1)\nlocal n = tonumber(\"1\")\nlocal c = copy(s)\nlocal t = type_of(s)\n".into(),
        ),
        ("ipairs-as-value", "local it = ipairs({1})\n".into()),
        // iterfor: both ipairs and pairs forms (pairs resolves to the
        // same Iter builtin)
        (
            "iterfor-pairs",
            "local xs = { \"a\" }\nfor k, v in ipairs(xs) do\n    print(k)\nend\nfor k, v in pairs(xs) do\n    print(k)\nend\n".into(),
        ),
        // `is` with a known and an unknown type (the unknown one's
        // help text carries Rust's literal `{}` quirk)
        (
            "is-known-and-unknown",
            "type Color = Red | Green\nlocal x = 1\nif x is Color then\n    print(x)\nend\nif x is Foo then\n    print(x)\nend\n".into(),
        ),
        // a re-declared type name replaces the variant list
        (
            "typedecl-redeclared",
            "type T = A | B\ntype T = C\nlocal x = 1\nif x is T then\n    print(x)\nend\n".into(),
        ),
        // the double IR0101 quirk: x.y(1) with x undefined checks the
        // base twice
        ("double-visit-field-call", "local a = undef.f(1)\n".into()),
        // an undefined assignment target inside a function body reads
        // as an undefined variable
        ("undef-assign-in-fn", "function f()\n    y = 1\nend\n".into()),
        ("call-of-undefined", "g(1)\n".into()),
        // nested blocks with locals at several levels
        (
            "nested-scopes",
            "local a = 1\nif a then\n    local b = 2\n    if b then\n        local c = 3\n        print(c)\n    end\n    print(b)\nend\nprint(a)\n".into(),
        ),
        // recovery cascades: an error-recovered AST still resolves
        // (IR0101s after parse errors)
        (
            "recovery-cascade",
            "if x do\n    print(x)\nend\nprint(zzz)\nlocal y = 1\nprint(y)\n".into(),
        ),
    ];
    for (name, body) in &cases {
        diff_case(&dir, &format!("battery/{name}"), body);
    }
    eprintln!("stage4/battery: {} cases ok (3 tiers each)", cases.len());
}

/// Grammar soup and byte mutations (the Stage 3 generators, Stage 4
/// seeds — the generators cannot produce `require`, so no module
/// loading happens here).
#[test]
fn diff_fuzz_grammar_soup() {
    let dir = Dir::new("soup");
    install_driver(&dir, "check-driver.ir");
    let mut rng = common::Rng::new(0x4952_3430); // "IR40"
    for i in 0..60 {
        let src = common::random_program(&mut rng);
        diff_case(&dir, &format!("soup/{i}"), &src);
    }
    eprintln!("stage4/soup: 60 cases ok (3 tiers each)");
}

#[test]
fn diff_fuzz_mutations() {
    let dir = Dir::new("mut");
    install_driver(&dir, "check-driver.ir");
    let mut rng = common::Rng::new(0x4952_3431); // "IR41"
    for i in 0..60 {
        let seed = common::SEED_CORPUS[i % common::SEED_CORPUS.len()];
        let src = common::mutate(seed, &mut rng);
        diff_case(&dir, &format!("mutation/{i}"), &src);
    }
    eprintln!("stage4/mutations: 60 cases ok (3 tiers each)");
}

// ---------------------------------------------------------------------------
// Mutation check: the harness must catch a single diverging row
// ---------------------------------------------------------------------------

/// One input, the real .ir output in hand: every tampered variant of
/// the dump or the diagnostics must UNEQUAL the real output — proving
/// the comparison has no blind spot a single diverging row could slip
/// through.
#[test]
fn harness_detects_single_row_divergence() {
    let dir = Dir::new("mutation_check");
    install_driver(&dir, "check-driver.ir");
    let src = "local score = 10\nprint(scroe)\nfunction f(a)\n    return a\nend\nprint(f(1))\n";
    dir.write("case.ir", src);
    let o = oracle(&dir);
    let spans = method_call_spans(src);
    let dump = filter_dump(&o.stdout, &spans);
    let t = driver_tree(&dir, "check-driver.ir");
    assert_eq!(t.stdout, dump, "sanity: the untampered case must pass");
    assert_eq!(t.stderr, keep_4a_stderr(&o.stderr).0, "sanity: stderr");

    // tampered dumps: every one must differ from the real .ir output
    let lines: Vec<&str> = dump.lines().collect();
    assert!(lines.len() >= 10, "unexpectedly small dump");
    let mut tampered: Vec<(&str, String)> = Vec::new();
    {
        // one resolution shape changed
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains(" error")).expect("the error row");
        v[idx] = v[idx].replacen(" error", " global 0", 1);
        tampered.push(("res shape changed", v.join("\n") + "\n"));
    }
    {
        // one span off by one
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains(" error")).expect("the error row");
        v[idx] = v[idx].replacen("25 30", "25 29", 1);
        tampered.push(("res span off by one", v.join("\n") + "\n"));
    }
    {
        // one suggestion changed in the stderr (the help line)
        let mut e = t.stderr.clone();
        e = e.replace("did you mean `score`?", "did you mean `scores`?");
        tampered.push(("suggestion changed", e));
    }
    {
        // the summary count off by one
        let mut e = t.stderr.clone();
        e = e.replace("due to 1 previous error", "due to 2 previous errors");
        tampered.push(("summary count wrong", e));
    }
    {
        // one diagnostic block dropped
        let mut e = String::new();
        let mut skipping = false;
        for line in t.stderr.lines() {
            if line.starts_with("error[") || line.starts_with("warning[") {
                skipping = !skipping;
                if skipping {
                    continue;
                }
            }
            if skipping {
                continue;
            }
            e.push_str(line);
            e.push('\n');
        }
        tampered.push(("a diagnostic dropped", e));
    }
    {
        // one GLOBAL row renamed
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains("GLOBAL 0")).expect("the global row");
        v[idx] = v[idx].replacen("score", "scorf", 1);
        tampered.push(("global renamed", v.join("\n") + "\n"));
    }
    for (what, fake) in &tampered {
        let matches_dump = *fake == t.stdout;
        let matches_err = *fake == t.stderr;
        assert!(
            !(matches_dump && what.contains("dump") || (matches_err && !what.contains("dump"))),
            "harness blind spot: {what} was NOT detected"
        );
    }

    // end-to-end: change the input and the .ir output must disagree
    // with the old oracle output. A same-length typo change is
    // legitimately invisible in the DUMP (error rows carry only spans
    // and shapes) but must surface in the rendered diagnostics (the
    // message names the variable); a length-changing edit must surface
    // in the dump itself (the spans move).
    let one_byte = src.replacen("scroe", "scrof", 1);
    dir.write("case.ir", &one_byte);
    let o2 = oracle(&dir);
    let dump2 = filter_dump(&o2.stdout, &spans);
    let (err2, _) = keep_4a_stderr(&o2.stderr);
    let t2 = driver_tree(&dir, "check-driver.ir");
    assert_eq!(dump2, t2.stdout, "the changed input must still pass");
    assert_eq!(err2, t2.stderr, "the changed input must still pass");
    assert_ne!(
        err2, t.stderr,
        "a one-byte input change produced identical diagnostics"
    );

    let longer = src.replacen("local score = 10", "local scored = 10", 1);
    dir.write("case.ir", &longer);
    let o3 = oracle(&dir);
    let dump3 = filter_dump(&o3.stdout, &spans);
    let t3 = driver_tree(&dir, "check-driver.ir");
    assert_ne!(
        dump3, t.stdout,
        "a length-changing input edit produced an identical dump"
    );
    assert_eq!(dump3, t3.stdout, "the edited input must still pass");
}

// ---------------------------------------------------------------------------
// The big file: native only, with the explicit budgets
// ---------------------------------------------------------------------------

/// The repo's biggest source file (106 KB, 25,500 tokens, 2,904 AST
/// nodes, 1,711 diagnostics through `ir check` — 579 of them IR0101,
/// each with a closest() scan over the scope names) through the whole
/// 4a differential on the NATIVE tier. The interpreters skip it (the
/// Stage 3 numbers: the parser alone needs ~8-10M steps there; the
/// analyzer adds its own passes) — native-only, exactly like Stage 3,
/// with an explicit depth budget via IRR_MAX_DEPTH.
#[test]
fn diff_biggest_source_file() {
    let dir = Dir::new("big");
    install_driver(&dir, "check-driver.ir");
    let src = std::fs::read_to_string(repo_root().join("crates/ir-hir/src/analyze.rs"))
        .expect("analyze.rs");
    dir.write("case.ir", &src);
    let o = oracle(&dir);
    assert!(
        o.stderr.matches("error[").count() > 1_000,
        "diagnostic count shrank: {}",
        o.stderr.matches("error[").count()
    );
    // analyze.rs-as-input parses into recovery statements: 557
    // resolution rows, 66 globals, no functions — the dump is ~630
    // lines. The bounds guard against shrinkage, not size.
    assert!(
        o.stdout.lines().count() > 600,
        "resolve dump shrank: {} lines",
        o.stdout.lines().count()
    );
    assert!(
        o.stdout.lines().filter(|l| l.starts_with("RES ")).count() > 550,
        "resolution rows shrank"
    );
    let spans = method_call_spans(&src);
    let filtered = filter_dump(&o.stdout, &spans);
    let (filtered_err, expected_code) = keep_4a_stderr(&o.stderr);
    assert_eq!(expected_code, 1);
    let n = {
        let mut c = Command::new(native_driver());
        c.arg("case.ir")
            .current_dir(dir.path())
            .env("IRR_MAX_DEPTH", "16384");
        run(&mut c)
    };
    assert_eq!(
        n.code, expected_code,
        "big: exit code differs ({} vs {})\n--head of stderr--\n{}",
        expected_code,
        n.code,
        &n.stderr[..n.stderr.len().min(2000)]
    );
    assert_eq!(filtered, n.stdout, "big: resolve dump differs");
    assert_eq!(filtered_err, n.stderr, "big: diagnostics differ");
    eprintln!(
        "stage4/big: analyze.rs (106 KB, {} diags, {} dump lines) ok on native",
        o.stderr.matches("error[").count(),
        o.stdout.lines().count()
    );
}

/// The module battery: every slice-4a module behavior — expansion,
/// renaming, memoization, cycles, load failures, no-exports, nested
/// requires, the rename quirk, and error recovery.
#[test]
fn diff_4a_modules_battery() {
    let dir = Dir::new("modbat");
    install_driver(&dir, "check-driver.ir");
    // the shared fixtures
    dir.write(
        "util.ir",
        "-- module: exports are top-level non-local\nversion = \"1.0\"\nlocal secret = \"hidden\"\n\nfunction greet(name)\n    return \"hello, \" .. name .. \" (v\" .. version .. \")\"\nend\n\nfunction shout(name)\n    return string.upper(greet(name))\nend\n",
    );
    dir.write("onlylocal.ir", "local secret = 1\n");
    dir.write("withexp.ir", "x = 1\n");
    dir.write(
        "cyc-a.ir",
        "a = require(\"./cyc-b\")\n",
    );
    dir.write(
        "cyc-b.ir",
        "b = require(\"./cyc-a\")\n",
    );
    dir.write("sub/nest.ir", "y = require(\"../withexp\")\n");
    dir.write("broken.ir", "x = 1\nlocal bad = = 2\n");
    // a module local named like an export: the renamer's documented
    // simplification renames the local's REFERENCES too
    dir.write("shadowy.ir", "y = 5\nlocal y2 = 1\nprint(y2)\n");

    let cases: Vec<(&str, String)> = vec![
        ("simple", "local util = require(\"./util\")\nprint(util.version)\nprint(util.greet(\"ada\"))\nprint(util.shout(\"ada\"))\n".into()),
        ("cycle", "a = require(\"./cyc-a\")\n".into()),
        ("load-fail", "local m = require(\"./nope\")\n".into()),
        ("no-exports", "local m = require(\"./onlylocal\")\n".into()),
        ("module-parse-error", "local m = require(\"./broken\")\n".into()),
        ("nested-require", "local n = require(\"./sub/nest\")\nprint(n.y)\n".into()),
        // the same module twice in one chunk: one inlined copy, one
        // module instance (the memoized table has the same spans)
        (
            "double-require",
            "local u1 = require(\"./util\")\nlocal u2 = require(\"./util\")\nprint(u1.version == u2.version)\n".into(),
        ),
        // require shapes that are NOT the literal form flow into the
        // analyzer as undefined names
        ("non-const-path", "local p = \"./util\"\nlocal u = require(p)\n".into()),
        ("require-no-args", "local u = require()\n".into()),
        // the require result used without locals: fields on the record
        (
            "bare-require",
            "print(require(\"./util\").version)\n".into(),
        ),
        // a module local whose name matches an export: references to
        // the LOCAL get renamed to the export's global (Rust's
        // documented renamer simplification)
        ("rename-quirk", "local s = require(\"./shadowy\")\nprint(s.y)\n".into()),
        // relative paths with dots and redundant separators
        (
            "dotty-path",
            "local u = require(\"./sub/../util\")\nprint(u.version)\n".into(),
        ),
        // requiring the MAIN file (self-require, not a cycle: the main
        // chunk is not on the stack)
        ("require-main", "local m = require(\"./case.ir\")\n".into()),
    ];
    for (name, body) in &cases {
        diff_case(&dir, &format!("modbat/{name}"), body);
    }
    eprintln!("stage4/modules-battery: {} cases ok (3 tiers each)", cases.len());
}
