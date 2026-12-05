//! Stage 0 (self-hosting enablement) feature tests.
//!
//! Every Stage 0 builtin must behave identically on all three tiers:
//! the tree-walking interpreter (`ir run`), the MIR interpreter
//! (`ir run --backend=mir`) and the native build (`ir build` +
//! execute). Each test stages a scratch directory, runs the program
//! on every tier with the same working directory and arguments, and
//! asserts stdout, stderr and exit code match across tiers.

use std::path::{Path, PathBuf};
use std::process::Command;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

/// Unique scratch dir per test (and per run), removed on success.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!(
            "irr_stage0_{tag}_{}",
            std::process::id()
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
    // normalize the exe path the native runtime embeds in diagnostics
    // ("main.ir") vs the interpreter's real path — same trick as
    // diff_native.rs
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

/// Run `ir run` on `src` (relative name inside `dir`) with the given
/// program arguments after `--`, on one interpreter tier.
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

/// `ir build` the source, run the resulting executable with
/// `prog_args`, return its output. The exe lands in `dir`.
fn run_native(dir: &Path, src: &str, prog_args: &[&str]) -> RunOut {
    let out_name = format!("stage0_native_{}", src.replace('.', "_"));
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

/// All three tiers must agree on stdout, stderr and exit code.
fn assert_tiers_agree(tree: &RunOut, mir: &RunOut, native: &RunOut) {
    assert_eq!(
        tree.code, mir.code,
        "tree/mir exit codes differ:\n--tree--\n{:?}\n--mir--\n{:?}",
        tree, mir
    );
    assert_eq!(
        tree.code, native.code,
        "tree/native exit codes differ:\n--tree--\n{:?}\n--native--\n{:?}",
        tree, native
    );
    assert_eq!(
        tree.stdout, mir.stdout,
        "tree/mir stdout differs:\n--tree--\n{}\n--mir--\n{}",
        tree.stdout, mir.stdout
    );
    assert_eq!(
        tree.stdout, native.stdout,
        "tree/native stdout differs:\n--tree--\n{}\n--native--\n{}",
        tree.stdout, native.stdout
    );
    assert_eq!(
        tree.stderr, mir.stderr,
        "tree/mir stderr differs:\n--tree--\n{}\n--mir--\n{}",
        tree.stderr, mir.stderr
    );
    assert_eq!(
        tree.stderr, native.stderr,
        "tree/native stderr differs:\n--tree--\n{}\n--native--\n{}",
        tree.stderr, native.stderr
    );
}

/// Convenience: run `src` on all three tiers and require agreement.
fn three_tiers(dir: &Dir, src: &str, prog_args: &[&str]) -> (RunOut, RunOut, RunOut) {
    let tree = run_interp(dir.path(), src, false, prog_args);
    let mir = run_interp(dir.path(), src, true, prog_args);
    let native = run_native(dir.path(), src, prog_args);
    assert_tiers_agree(&tree, &mir, &native);
    (tree, mir, native)
}

// ---------------------------------------------------------------------------
// io.read_file
// ---------------------------------------------------------------------------

#[test]
fn io_read_file_matches_across_tiers() {
    let dir = Dir::new("io_read");
    dir.write(
        "data.txt",
        "héllo wörld\nsecond line",
    );
    dir.write(
        "prog.ir",
        r#"-- io.read_file: string? — nil on any error
local ok = io.read_file("data.txt")
if ok == nil then
    print("unexpected nil")
else
    print(ok)
end
print(io.read_file("missing-file.txt") == nil)
local bad: int = 0
print(io.read_file("data.txt") == nil or bad == 0)
"#,
    );
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(
        tree.stdout,
        "héllo wörld\nsecond line\ntrue\ntrue\n"
    );
}

#[test]
fn io_read_file_type_and_arity_errors() {
    let dir = Dir::new("io_read_err");
    dir.write(
        "prog.ir",
        r#"local a = io.read_file()
local b = io.read_file(42)
local c: int = io.read_file("x")
"#,
    );
    // compile errors: identical diagnostics on both tiers, exit 1
    let tree = run_ir(dir.path(), &["run", "prog.ir"]);
    let mir = run_ir(dir.path(), &["run", "prog.ir", "--backend=mir"]);
    assert_eq!(tree.code, 1);
    assert_eq!(tree.code, mir.code);
    assert_eq!(tree.stderr, mir.stderr);
    // the three mistakes are all flagged
    let err = tree.stderr;
    assert!(err.contains("io.read_file"), "missing io.read_file mention:\n{err}");
    assert!(err.matches("error[").count() >= 3, "expected 3 errors:\n{err}");
}

// ---------------------------------------------------------------------------
// io.write_file
// ---------------------------------------------------------------------------

#[test]
fn io_write_file_roundtrip_across_tiers() {
    let dir = Dir::new("io_write");
    dir.write(
        "prog.ir",
        r#"-- io.write_file: create-or-truncate, bool result
print(io.write_file("out.txt", "line one\nline two\n"))
local back = io.read_file("out.txt")
if back == nil then
    print("unexpected nil")
else
    print(back)
end
-- truncate: shorter content replaces longer
print(io.write_file("out.txt", "x"))
local short = io.read_file("out.txt")
if short == nil then
    print("unexpected nil")
else
    print(short)
    print(#short)
end
-- failure is false (a path inside a missing directory)
print(io.write_file("no-such-dir/out.txt", "y"))
"#,
    );
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    // note: `back` is "line one\nline two\n" and print appends its own
    // newline — hence the blank line before the second `true`
    assert_eq!(
        tree.stdout,
        "true\nline one\nline two\n\ntrue\nx\n1\nfalse\n"
    );
}

#[test]
fn io_write_file_signature_is_checked() {
    let dir = Dir::new("io_write_err");
    dir.write(
        "prog.ir",
        r#"local a = io.write_file("x")
local b = io.write_file("x", 42)
"#,
    );
    let tree = run_ir(dir.path(), &["check", "prog.ir"]);
    assert_eq!(tree.code, 1);
    assert!(tree.stderr.contains("io.write_file"), "stderr:\n{}", tree.stderr);
    assert!(tree.stderr.matches("error[").count() >= 2);
}

// ---------------------------------------------------------------------------
// io.stderr
// ---------------------------------------------------------------------------

#[test]
fn io_stderr_writes_raw_text_across_tiers() {
    let dir = Dir::new("io_stderr");
    dir.write(
        "prog.ir",
        r#"-- io.stderr: raw write, no newline added by the builtin
print("out1")
io.stderr("err: ")
io.stderr("bad things\n")
io.stderr("no trailing newline")
print("out2")
"#,
    );
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0);
    // stdout and stderr stay separate; stderr is byte-exact (the
    // caller owns newlines: "err: " + "bad things\n" join, the last
    // write deliberately has no newline)
    assert_eq!(tree.stdout, "out1\nout2\n");
    assert_eq!(tree.stderr, "err: bad things\nno trailing newline");
}

// ---------------------------------------------------------------------------
// os.args
// ---------------------------------------------------------------------------

#[test]
fn os_args_across_tiers() {
    let dir = Dir::new("os_args");
    dir.write(
        "prog.ir",
        r#"-- os.args(): program arguments as string[]
local args = os.args()
print(#args)
for i, v in ipairs(args) do
    print(tostring(i) .. ": " .. v)
end
"#,
    );
    // with arguments: `ir run prog.ir -- a "b c" d` and native exe
    // `prog a "b c" d` must produce identical output
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &["a", "b c", "d"]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(tree.stdout, "3\n1: a\n2: b c\n3: d\n");

    // without `--`: no arguments at all (empty array)
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0);
    assert_eq!(tree.stdout, "0\n");

    // arity is checked (os.args takes nothing)
    dir.write("bad.ir", "local a = os.args(1)\n");
    let check = run_ir(dir.path(), &["check", "bad.ir"]);
    assert_eq!(check.code, 1);
    assert!(check.stderr.contains("os.args"), "stderr:\n{}", check.stderr);
}

// ---------------------------------------------------------------------------
// os.exit
// ---------------------------------------------------------------------------

#[test]
fn os_exit_across_tiers() {
    let dir = Dir::new("os_exit");
    dir.write(
        "prog.ir",
        r#"-- os.exit(code): terminate immediately, code passed through
print("before")
if #os.args() > 0 then
    os.exit(7)
end
print("after")
os.exit(3)
"#,
    );
    // no args: falls through to os.exit(3); "after" is printed
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 3, "exit code must pass through");
    assert_eq!(tree.stdout, "before\nafter\n");
    assert_eq!(tree.stderr, "");

    // one arg: exits 7 mid-program, "after" never runs
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &["stop"]);
    assert_eq!(tree.code, 7);
    assert_eq!(tree.stdout, "before\n");
    assert_eq!(tree.stderr, "");
}

#[test]
fn os_exit_from_inside_a_function_across_tiers() {
    // os.exit must unwind through calls on every tier (the MIR
    // interpreter buffers print lines — they must still come out)
    let dir = Dir::new("os_exit_fn");
    dir.write(
        "prog.ir",
        r#"function die(code: int)
    print("dying")
    os.exit(code)
end
print("a")
die(9)
print("never")
"#,
    );
    let (tree, _, _) = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 9);
    assert_eq!(tree.stdout, "a\ndying\n");
    assert_eq!(tree.stderr, "");
}

#[test]
fn os_exit_signature_is_checked() {
    let dir = Dir::new("os_exit_err");
    dir.write("prog.ir", "os.exit()\nos.exit(\"x\")\n");
    let check = run_ir(dir.path(), &["check", "prog.ir"]);
    assert_eq!(check.code, 1);
    assert!(check.stderr.contains("os.exit"), "stderr:\n{}", check.stderr);
    assert!(check.stderr.matches("error[").count() >= 2);
}

// ---------------------------------------------------------------------------
// --max-steps / --max-depth
// ---------------------------------------------------------------------------

#[test]
fn max_steps_is_configurable_on_both_interpreters() {
    let dir = Dir::new("max_steps");
    dir.write("prog.ir", "while true do end\n");
    for backend in ["--backend=tree", "--backend=mir"] {
        let out = run_ir(
            dir.path(),
            &["run", "prog.ir", backend, "--max-steps", "500"],
        );
        assert_eq!(out.code, 101, "{backend}: budget must be a runtime panic");
        assert!(
            out.stderr.contains("500 steps"),
            "{backend}: message must show the configured budget:\n{}",
            out.stderr
        );
        // a small legal program runs fine within the same budget
        dir.write("ok.ir", "print(1 + 1)\n");
        let ok = run_ir(dir.path(), &["run", "ok.ir", backend, "--max-steps", "500"]);
        assert_eq!(ok.code, 0, "{backend}: {}", ok.stderr);
        assert_eq!(ok.stdout, "2\n");
    }
}

#[test]
fn max_depth_is_configurable_on_both_interpreters() {
    let dir = Dir::new("max_depth");
    dir.write(
        "prog.ir",
        "function rec(n)\n    return rec(n + 1)\nend\nprint(rec(1))\n",
    );
    for backend in ["--backend=tree", "--backend=mir"] {
        let out = run_ir(
            dir.path(),
            &["run", "prog.ir", backend, "--max-depth", "64"],
        );
        assert_eq!(out.code, 101, "{backend}: depth must be a runtime panic");
        assert!(
            out.stderr.contains("more than 64 times"),
            "{backend}: message must show the configured depth:\n{}",
            out.stderr
        );
    }
}

#[test]
fn budget_flags_are_validated() {
    let dir = Dir::new("budget_flags");
    dir.write("prog.ir", "print(1)\n");
    for bad in [
        "--max-steps=0",
        "--max-steps=abc",
        "--max-depth=0",
        "--max-depth=100001",
    ] {
        let out = run_ir(dir.path(), &["run", "prog.ir", bad]);
        assert_eq!(out.code, 2, "{bad} must be a CLI error, got {}", out.code);
        assert!(out.stderr.contains("error:"), "{bad}:\n{}", out.stderr);
    }
    // depth up to the cap is accepted
    let out = run_ir(dir.path(), &["run", "prog.ir", "--max-depth=100000"]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
}

// ---------------------------------------------------------------------------
// Stage 0 acceptance: bootstrap-smoke
// ---------------------------------------------------------------------------

/// The Stage 0 gate: one program using every Stage 0 capability,
/// passing on all three tiers with identical stdout/stderr/exit code.
#[test]
fn bootstrap_smoke_passes_on_all_three_tiers() {
    let dir = Dir::new("smoke");
    let smoke = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/selfhost/bootstrap-smoke.ir"),
    )
    .expect("tests/selfhost/bootstrap-smoke.ir exists");
    dir.write("bootstrap-smoke.ir", &smoke);
    let (tree, mir, native) = three_tiers(&dir, "bootstrap-smoke.ir", &[]);
    assert_eq!(tree.code, 0, "tree failed:\nstdout:\n{}\nstderr:\n{}", tree.stdout, tree.stderr);
    assert_eq!(tree.stdout, "bootstrap-smoke: ok\n");
    assert_eq!(tree.stderr, "bootstrap-smoke: stderr ok\n");
    // three_tiers already proved the tiers agree; assert explicitly
    // anyway so a failure names the acceptance gate
    assert_eq!(mir.code, 0);
    assert_eq!(native.code, 0);
}
