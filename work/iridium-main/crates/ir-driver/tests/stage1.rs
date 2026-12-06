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
