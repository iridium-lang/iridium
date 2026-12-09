//! Stage 5 (self-compilation) slice tests.
//!
//! **5a** opens the stage with a plumbing fix the os.* builtins
//! depend on: the MIR interpreter used to buffer every print line
//! and forward them after the run — reordering them against
//! `io.stderr` writes and `os.run` child output (both of which reach
//! the process stdio mid-run). `streamed_print_order_matches_every_
//! tier` pins the merged stdout+stderr ORDER on all three tiers
//! (tree, MIR, native), the property the fix restores.
//!
//! The 5a battery proper (os.run/os.getenv/os.getpid/os.remove)
//! lands with the builtins commit of this slice: every function will
//! run on all three tiers in the same scratch directory, with stdout,
//! stderr and exit code agreeing byte for byte — the stage0.rs
//! model, plus exact-string assertions (never `contains`) and
//! non-triviality checks (a stub or an off-by-one implementation
//! must fail the battery).
//!
//! **Quick mode.** Nothing is gated yet: the 5a tests are fast (no
//! corpus, no self-source runs). Later slices (5c-5f) grow the
//! slow differentials here and gate them behind `STAGE5_FULL=1`
//! exactly like stage4.rs; the hook is in place so they can.

use std::path::{Path, PathBuf};
use std::process::Command;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

/// The full-mode switch for the slices to come (see the module doc).
fn _full_mode() -> bool {
    std::env::var("STAGE5_FULL").map(|v| v == "1").unwrap_or(false)
}

/// Unique scratch dir per test, removed on success.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!(
            "irr_stage5_{tag}_{}_{}",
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

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let p = self.0.join(name);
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

/// Run `ir` with `args`, cwd pinned to `dir`.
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

/// `ir run` on one interpreter tier.
fn run_interp(dir: &Path, src: &str, mir: bool, prog_args: &[&str]) -> RunOut {
    let mut args: Vec<&str> = vec!["run", src];
    if mir {
        args.push("--backend=mir");
    }
    if !prog_args.is_empty() {
        args.push("--");
        args.extend_from_slice(prog_args);
    }
    run_ir(dir, &args)
}

/// `ir build` the source, run the exe with `prog_args`, return its
/// output. Build artifacts land in `dir` and are removed.
fn run_native(dir: &Path, src: &str, prog_args: &[&str]) -> RunOut {
    let out_name = format!("stage5_native_{}", src.replace('.', "_"));
    let build = run_ir(dir, &["build", src, &format!("--out={out_name}")]);
    assert!(
        build.code == 0,
        "ir build failed for {src}:\n{}{}",
        build.stdout,
        build.stderr
    );
    let exe = dir.join(&out_name);
    let out = Command::new(&exe)
        .args(prog_args)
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

/// Run a command with stdout AND stderr redirected into one log file
/// (two handles to the same file share the offset), so the merged
/// WRITE ORDER is observable. Returns (merged text, exit code).
fn run_merged(cmd: &mut Command) -> (String, i32) {
    let log = std::env::temp_dir().join(format!(
        "irr_stage5_merged_{}_{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("t").replace('-', "_")
    ));
    let _ = std::fs::remove_file(&log);
    let f = std::fs::File::create(&log).expect("create merged log");
    let e = f.try_clone().expect("clone handle");
    let status = cmd
        .stdout(std::process::Stdio::from(f))
        .stderr(std::process::Stdio::from(e))
        .status()
        .expect("run merged command");
    let merged = norm(&std::fs::read_to_string(&log).expect("read merged log"));
    let _ = std::fs::remove_file(&log);
    (merged, status.code().unwrap_or(-1))
}

// ---------------------------------------------------------------------------
// 5a, part 0: the MIR print-streaming fix
// ---------------------------------------------------------------------------

/// stdout and stderr must interleave in WRITE ORDER on every tier.
/// Before the fix the MIR runner buffered print lines until after
/// the run, so its merged stream held both io.stderr writes first,
/// then the prints — reordered against tree/native.
#[test]
fn streamed_print_order_matches_every_tier() {
    let dir = Dir::new("stream");
    dir.write(
        "prog.ir",
        r#"-- print and io.stderr interleave in write order
print("line one")
io.stderr("err one\n")
print("line two")
io.stderr("err two")
"#,
    );
    let expect = "line one\nerr one\nline two\nerr two";

    let mut c = Command::new(ir_binary());
    c.arg("run").arg("prog.ir").current_dir(dir.path()).env("NO_COLOR", "1");
    let (tree, code) = run_merged(&mut c);
    assert_eq!(code, 0);
    assert_eq!(tree, expect, "tree tier merged stream");

    let mut c = Command::new(ir_binary());
    c.arg("run")
        .arg("prog.ir")
        .arg("--backend=mir")
        .current_dir(dir.path())
        .env("NO_COLOR", "1");
    let (mir, code) = run_merged(&mut c);
    assert_eq!(code, 0);
    assert_eq!(mir, expect, "MIR tier merged stream (streaming fix)");

    let build = run_ir(dir.path(), &["build", "prog.ir", "--out=stream_native"]);
    assert_eq!(build.code, 0, "build stderr: {}", build.stderr);
    let mut c = Command::new(dir.path().join("stream_native"));
    c.current_dir(dir.path()).env("NO_COLOR", "1");
    let (native, code) = run_merged(&mut c);
    assert_eq!(code, 0);
    assert_eq!(native, expect, "native tier merged stream");
    let _ = std::fs::remove_file(dir.path().join("stream_native"));
    let _ = std::fs::remove_file(dir.path().join("stream_native.o"));

    // non-triviality: the pre-fix MIR runner produced exactly this
    // merged stream (both stderr writes during the run, all buffered
    // prints after) — it differs from the pin, so without the fix the
    // MIR leg of this test fails rather than passing vacuously
    let pre_fix_mir = "err one\nerr twoline one\nline two\n";
    assert_ne!(pre_fix_mir, expect);
}
