//! Stage 1 (self-hosted foundation) tests.
//!
//! Stage 1 ports the compiler's leaf crates to Iridium itself:
//! `compiler/span.ir`, `compiler/diag.ir`, `compiler/token.ir`
//! (one commit per file). This file holds
//!
//! - regression tests for the two multi-module bugs whose fixes were
//!   prerequisites (a module's own `require`s resolved against the
//!   module's *file path* instead of its directory; analyzer tables
//!   keyed spans by `(lo, hi)` without the file id, so same-range
//!   spans in different files cross-wired resolution and types), and
//! - golden tests that run the self-hosted modules on all three
//!   tiers (tree, MIR, native) and compare their output against the
//!   Rust implementation computed live in this test process.
//!
//! Known limitation (documented, deliberately not fixed in Stage 1):
//! requiring the same module from two different sites inlines it
//! twice under different prefixes, and the two copies' renamed
//! declarations still share the original spans, so the two copies
//! cross-wire the same span-keyed tables. Every module here is
//! required from exactly one site.

use std::path::{Path, PathBuf};
use std::process::Command;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

/// Unique scratch dir per test, removed on success.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!(
            "irr_stage1_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&p, contents).unwrap();
        p
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RunOut {
    stdout: String,
    stderr: String,
    code: i32,
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Run `ir` with `args`, cwd pinned to `dir`, colors off.
fn run_ir(dir: &Path, args: &[&str]) -> RunOut {
    let out = Command::new(ir_binary())
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .expect("run ir");
    RunOut {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_interp(dir: &Path, src: &str, mir: bool) -> RunOut {
    let mut args: Vec<&str> = vec!["run", src];
    if mir {
        args.push("--backend=mir");
    }
    run_ir(dir, &args)
}

fn run_native(dir: &Path, src: &str) -> RunOut {
    let out_name = format!("stage1_native_{}", src.replace('.', "_"));
    let build = run_ir(dir, &["build", src, &format!("--out={out_name}")]);
    assert!(
        build.code == 0,
        "ir build failed for {src}:\n{}{}",
        build.stdout,
        build.stderr
    );
    let exe = dir.join(&out_name);
    let out = Command::new(&exe)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .expect("run native exe");
    let r = RunOut {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    };
    let _ = std::fs::remove_file(&exe);
    let _ = std::fs::remove_file(dir.join(format!("{out_name}.o")));
    r
}

/// All three tiers must agree on stdout, stderr and exit code, and
/// the process must have succeeded (checked by the caller).
fn three_tiers(dir: &Dir, src: &str) -> (RunOut, RunOut, RunOut) {
    let tree = run_interp(dir.path(), src, false);
    let mir = run_interp(dir.path(), src, true);
    let native = run_native(dir.path(), src);
    for (a, b) in [("tree", &tree), ("mir", &mir), ("native", &native)] {
        assert_eq!(tree.code, b.code, "tree/{a} exit codes differ:\n--tree--\n{:?}\n--{a}--\n{:?}", tree, b);
        assert_eq!(tree.stdout, b.stdout, "tree/{a} stdout differs:\n--tree--\n{}\n--{a}--\n{}", tree.stdout, b.stdout);
        assert_eq!(tree.stderr, b.stderr, "tree/{a} stderr differs:\n--tree--\n{}\n--{a}--\n{}", tree.stderr, b.stderr);
    }
    (tree, mir, native)
}

// ---------------------------------------------------------------------------
// Prep: multi-module prerequisites (fixed before compiler/span.ir)
// ---------------------------------------------------------------------------

/// A module's own `require("./sibling")` must resolve relative to the
/// module's directory, not its file path. Before the fix this failed
/// with `cannot load module './b': Not a directory`.
#[test]
fn nested_require_resolves_relative_to_module_dir() {
    let dir = Dir::new("nested_require");
    dir.write(
        "compiler/leaf.ir",
        "-- the innermost module: exports one function\nfunction leaf_value()\n    return 42\nend\n",
    );
    dir.write(
        "compiler/mid.ir",
        "-- requires a SIBLING module (same directory)\nlocal leaf = require(\"./leaf\")\n\nfunction mid_value()\n    return leaf.leaf_value() * 2\nend\n",
    );
    dir.write(
        "prog.ir",
        "local mid = require(\"./compiler/mid\")\nprint(mid.mid_value())\n",
    );
    let (tree, _, _) = three_tiers(&dir, "prog.ir");
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(tree.stdout, "84\n");
}

/// Analyzer tables must key spans by (file, lo, hi). Before the fix,
/// a `local` in the driver whose name span `(lo, hi)` coincided with
/// a `local` in a *different file* cross-wired the multi-round
/// analysis: calls through the module record failed with IR0304
/// ("this value cannot be called") or phantom IR0390 ("might not have
/// a value yet"). `local S` below sits at the same byte range as
/// `local b` in `collide.ir`, exactly reproducing the original bug.
#[test]
fn span_keys_are_file_scoped_across_modules() {
    let dir = Dir::new("span_keys");
    // `local b` name span is bytes 6..7 — the same as `local S` in
    // prog.ir below. Do not reformat either file: the collision is
    // the point.
    dir.write(
        "collide.ir",
        "local b = require(\"./leaf2\")\n\nfunction use_b()\n    return b.leaf_value() + 1\nend\n",
    );
    dir.write(
        "leaf2.ir",
        "function leaf_value()\n    return 41\nend\n",
    );
    dir.write(
        "prog.ir",
        "local S = require(\"./collide\")\nprint(S.use_b())\n",
    );
    let (tree, _, _) = three_tiers(&dir, "prog.ir");
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(tree.stdout, "42\n");
}

// ---------------------------------------------------------------------------
// compiler/span.ir — golden line/column tests
// ---------------------------------------------------------------------------
//
// The driver `tests/selfhost/stage1-span.ir` runs the self-hosted
// span module over an input file and prints its facts. The expected
// output is computed HERE, live, with crates/ir-span — the Rust
// implementation is the oracle, so any divergence in line/column
// computation, line text, source-map bookkeeping or span algebra
// fails the test on every tier.

/// Copy the self-hosted compiler modules (`compiler/*.ir` at the repo
/// root) into a scratch dir, so driver programs can
/// `require("./compiler/span")` from there.
fn stage1_compiler_dir(dir: &Dir) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compiler");
    for entry in std::fs::read_dir(&root).expect("compiler/ dir exists") {
        let p = entry.expect("dir entry").path();
        if p.extension().and_then(|e| e.to_str()) == Some("ir") {
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            dir.write(
                &format!("compiler/{name}"),
                &std::fs::read_to_string(&p).unwrap(),
            );
        }
    }
}

/// Read a driver program from `tests/selfhost/` into the scratch dir.
fn selfhost_driver(dir: &Dir, name: &str) {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/selfhost")
        .join(name);
    dir.write(name, &std::fs::read_to_string(&p).unwrap());
}

/// The oracle: the same output the .ir driver must produce, computed
/// with the Rust span crate. Mirrors stage1-span.ir line for line.
fn span_golden(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut sm = ir_span::SourceMap::new();
    let id = sm.load("main.ir", text);
    let f = sm.get(id).unwrap();
    writeln!(out, "count={}", f.line_count()).unwrap();
    let (l, c) = f.line_col(0);
    writeln!(out, "off=0 {l}:{c}").unwrap();
    let mut byte = 0usize;
    for ch in text.chars() {
        byte += ch.len_utf8();
        let (l, c) = f.line_col(byte);
        writeln!(out, "off={byte} {l}:{c}").unwrap();
    }
    let (l, c) = f.line_col(999_999);
    writeln!(out, "off=999999 {l}:{c}").unwrap();
    let n = f.line_count();
    for l in 0..=(n + 1) {
        writeln!(out, "line={l} [{}]", f.line_text(l)).unwrap();
    }
    writeln!(out, "name={}", sm.name(id)).unwrap();
    let missing = sm.get(ir_span::FileId(99));
    writeln!(out, "missing={}", missing.is_none()).unwrap();
    writeln!(out, "unknown-name={}", sm.name(ir_span::FileId(99))).unwrap();
    let id2 = sm.load("main.ir", "reload with other content");
    writeln!(out, "dedup={}", id2 == id).unwrap();
    let a = ir_span::Span::new(id, 2, 5);
    let b = ir_span::Span::new(id, 10, 20);
    let j1 = a.to(b);
    writeln!(out, "join={}-{}", j1.lo, j1.hi).unwrap();
    let j2 = b.to(a);
    writeln!(out, "join={}-{}", j2.lo, j2.hi).unwrap();
    let d = ir_span::Span::dummy();
    writeln!(out, "dummy={} fresh={}", d.is_dummy(), a.is_dummy()).unwrap();
    writeln!(out, "bytes={}", text.len()).unwrap();
    out
}

/// Run stage1-span.ir over `text` on all three tiers and require the
/// self-hosted output to equal the Rust oracle byte for byte.
fn run_span_golden(tag: &str, text: &str) {
    let dir = Dir::new(tag);
    stage1_compiler_dir(&dir);
    selfhost_driver(&dir, "stage1-span.ir");
    dir.write("input.txt", text);
    let (tree, _, _) = three_tiers(&dir, "stage1-span.ir");
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(
        tree.stdout,
        span_golden(text),
        "self-hosted span output differs from the Rust implementation"
    );
}

#[test]
fn span_golden_stress_source() {
    // ASCII, 2-byte (é ö), 3-byte (中) and 4-byte (😀) characters,
    // a CRLF line ending, a tab, empty lines, and no trailing
    // newline at EOF.
    run_span_golden(
        "span_stress",
        "local a = { 1, 2, 3 }\nlocal s = \"héllo wörld\"\n-- comment 😀 and 中文 chars\n\nlocal \ttab = a\nprint(s)\r\nlast line, no newline",
    );
}

#[test]
fn span_golden_empty_source() {
    run_span_golden("span_empty", "");
}

#[test]
fn span_golden_newlines_only() {
    run_span_golden("span_newlines", "\n\n\n");
}

// ---------------------------------------------------------------------------
// compiler/diag.ir — golden diagnostic-rendering tests
// ---------------------------------------------------------------------------
//
// tests/selfhost/stage1-diag.ir builds a fixed set of diagnostics
// (labels, secondary labels, child snippets, suggestions, ICEs,
// multi-line spans, far-apart gaps, warnings) against three sources
// and prints render_all for five groups. The expected output is
// computed HERE, live, with crates/ir-diag (ColorMode::Never) — the
// Rust implementation is the oracle, so any divergence in the
// rendered text or the summary lines fails on every tier.

/// The oracle: the same output the .ir driver must produce, computed
/// with the Rust diag crate. Mirrors stage1-diag.ir group for group.
fn diag_golden() -> String {
    use ir_diag::{Applicability, ColorMode, Diagnostic, Level};

    let src_a = "local a = { 1, 2, 3 }\nlocal b = a\nprint(a[1])\n";
    let src_b = "if x then\n  y()\nend\n";
    let src_c = "l1\nl2\nl3\nl4\nl5\nl6\n";
    let mut sm = ir_span::SourceMap::new();
    let fa = sm.load("main.ir", src_a);
    let fb = sm.load("m.ir", src_b);
    let fc = sm.load("g.ir", src_c);

    let mut out = String::new();

    // group 1: four errors together (plural summary)
    let d1 = Diagnostic::error(
        ir_diag::code::USE_AFTER_MOVE,
        "`a` was moved to `b` and can no longer be used",
        ir_span::Span::new(fa, 40, 41),
    )
    .label("`a` is used here after the move")
    .secondary(
        ir_span::Span::new(fa, 32, 33),
        "`a` is moved here (tables are not copied automatically)",
    )
    .help("if you need both, copy it: `local b = copy(a)`");
    let d2 = Diagnostic::error(
        ir_diag::code::USE_AFTER_MOVE,
        "moved",
        ir_span::Span::new(fa, 40, 41),
    )
    .help("copy it")
    .suggest(
        ir_span::Span::new(fa, 32, 33),
        "copy(a)",
        Applicability::MachineApplicable,
        "use `copy(a)`",
    );
    let d3 = Diagnostic::error(
        ir_diag::code::UNDEFINED_VARIABLE,
        "`x` is not defined",
        ir_span::Span::new(fa, 0, 1),
    )
    .child(ir_span::Span::new(fa, 22, 27), "`b` is declared here");
    let mut d4 = Diagnostic::error(
        ir_diag::code::ICE,
        "unexpected token kind",
        ir_span::Span::new(fa, 12, 13),
    );
    d4.level = Level::Ice;
    out.push_str(&ir_diag::render_all(&[d1, d2, d3, d4], &sm, ColorMode::Never));
    out.push('\n'); // print() appends exactly one newline

    // group 2: one error (singular summary) — the multi-line span
    let d5 = Diagnostic::error(
        ir_diag::code::MISSING_END,
        "test",
        ir_span::Span::new(fb, 0, 20),
    );
    out.push_str(&ir_diag::render_all(&[d5], &sm, ColorMode::Never));
    out.push('\n');

    // group 3: labels six lines apart — the `...` gap line
    let d6 = Diagnostic::error(
        ir_diag::code::UNEXPECTED_TOKEN,
        "far apart",
        ir_span::Span::new(fc, 15, 16),
    )
    .secondary(ir_span::Span::new(fc, 0, 1), "starts here");
    out.push_str(&ir_diag::render_all(&[d6], &sm, ColorMode::Never));
    out.push('\n');

    // group 4: two warnings only (plural warning summary)
    let w1 = Diagnostic::warning(
        ir_diag::code::UNUSED_VARIABLE,
        "`x` is assigned but never used",
        ir_span::Span::new(fa, 6, 7),
    );
    let w2 = Diagnostic::warning(
        ir_diag::code::UNREACHABLE_CODE,
        "unreachable code after `return`",
        ir_span::Span::new(fa, 34, 39),
    );
    out.push_str(&ir_diag::render_all(&[w1, w2], &sm, ColorMode::Never));
    out.push('\n');

    // group 5: one warning (singular warning summary)
    let w3 = Diagnostic::warning(
        ir_diag::code::SHADOWED_VARIABLE,
        "`a` shadows an outer binding",
        ir_span::Span::new(fb, 6, 7),
    );
    out.push_str(&ir_diag::render_all(&[w3], &sm, ColorMode::Never));
    out.push('\n');

    out
}

#[test]
fn diag_golden_rendering_matches_rust() {
    let dir = Dir::new("diag_golden");
    stage1_compiler_dir(&dir);
    selfhost_driver(&dir, "stage1-diag.ir");
    let (tree, _, _) = three_tiers(&dir, "stage1-diag.ir");
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(
        tree.stdout,
        diag_golden(),
        "self-hosted diagnostic rendering differs from the Rust implementation"
    );
}
