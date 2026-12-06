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
