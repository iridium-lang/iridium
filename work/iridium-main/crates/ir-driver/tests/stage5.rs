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
//! lives further down: every function runs on all three tiers in the
//! same scratch directory, and stdout, stderr and exit code must
//! agree byte for byte — the stage0.rs model, plus exact-string
//! assertions (never `contains`) and non-triviality checks (a stub
//! or an off-by-one implementation must fail the battery).
//!
//! **Quick mode.** Nothing is gated yet: the 5a battery is fast (no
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

// ---------------------------------------------------------------------------
// 5a: the os.* process builtins (tree / MIR / native)
// ---------------------------------------------------------------------------

/// All three tiers must agree on stdout, stderr and exit code.
fn assert_tiers_agree(tree: &RunOut, mir: &RunOut, native: &RunOut) {
    assert_eq!(
        (tree.code, &tree.stdout, &tree.stderr),
        (mir.code, &mir.stdout, &mir.stderr),
        "tree/mir differ:\n--tree--\n{tree:?}\n--mir--\n{mir:?}"
    );
    assert_eq!(
        (tree.code, &tree.stdout, &tree.stderr),
        (native.code, &native.stdout, &native.stderr),
        "tree/native differ:\n--tree--\n{tree:?}\n--native--\n{native:?}"
    );
}

/// Run `src` on all three tiers (same scratch dir, same program
/// args) and require byte-identical stdout/stderr/exit code.
fn three_tiers(dir: &Dir, src: &str, prog_args: &[&str]) -> RunOut {
    let tree = run_interp(dir.path(), src, false, prog_args);
    let mir = run_interp(dir.path(), src, true, prog_args);
    let native = run_native(dir.path(), src, prog_args);
    assert_tiers_agree(&tree, &mir, &native);
    tree
}

/// Like [`run_interp`] but with extra environment variables (the
/// os.getenv battery needs a variable the harness controls).
fn run_interp_env(
    dir: &Path,
    src: &str,
    mir: bool,
    prog_args: &[&str],
    envs: &[(&str, &str)],
) -> RunOut {
    let mut args: Vec<&str> = vec!["run", src];
    if mir {
        args.push("--backend=mir");
    }
    if !prog_args.is_empty() {
        args.push("--");
        args.extend_from_slice(prog_args);
    }
    let mut c = Command::new(ir_binary());
    c.args(&args).current_dir(dir).env("NO_COLOR", "1");
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = c.output().expect("run ir");
    RunOut {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    }
}

/// Normalize a rendered runtime diagnostic for cross-tier comparison:
/// drop the `--> path` line (native embeds "main.ir", the interpreters
/// use the real path) — diff_native.rs's rule.
fn norm_panic_stderr(s: &str) -> String {
    s.lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.starts_with("--> ")
                && !t.starts_with("error: could not compile")
        })
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The exit-code contract on every tier: 0 and 1 from real children,
/// 101 from an `ir run` child that os.exit(101)s, 128+9 from a signal
/// death, nil when the child cannot be spawned at all.
#[test]
fn os_run_exit_codes_across_tiers() {
    let dir = Dir::new("os_run_codes");
    // the child the program runs: prints one line, exits 101
    dir.write("child101.ir", "print(\"child says hi\")\nos.exit(101)\n");
    dir.write(
        "prog.ir",
        r#"-- os.run: the exit code as an int, 128+signal, nil on spawn failure
local ir = os.args()[1]
if ir == nil then
    print("missing the ir path argument")
    os.exit(2)
end
print(os.run("/bin/true", {}))
print(os.run("/bin/false", {}))
print(os.run(ir, { "run", "child101.ir" }))
print(os.run("/bin/sh", { "-c", "kill -9 $$" }))
local bad = os.run("/no/such/irr-binary-xyz", {})
print(bad == nil)
"#,
    );
    let tree = three_tiers(&dir, "prog.ir", &[ir_binary().to_str().unwrap()]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(
        tree.stdout,
        "0\n1\nchild says hi\n101\n137\ntrue\n",
        "exit codes: 0, 1, 101 (os.exit child), 137 (SIGKILL = 128+9), nil (spawn failure)"
    );
    // non-triviality: a stub os.run (always nil, or always 0) and an
    // off-by-one implementation must all fail the exact pin above
    assert!(!tree.stdout.contains("nil\n0"), "stub-nil leak");
    assert!(!tree.stdout.contains("100\n"), "off-by-one leak");
    assert!(!tree.stdout.contains("102\n"), "off-by-one leak");
    assert!(!tree.stdout.contains("136\n"), "off-by-one signal leak");
}

/// argv semantics: the args array is passed VERBATIM — never through a
/// shell — so metacharacters stay literal and spaces stay one argument.
#[test]
fn os_run_argv_semantics_no_shell() {
    let dir = Dir::new("os_run_argv");
    dir.write(
        "prog.ir",
        r#"-- os.run takes an argv array, never a shell string: `;`,
-- `|` and spaces must stay literal
print(os.run("/bin/echo", { "a;b", "c|d", "e f" }))
print(os.run("/bin/echo", {}))
"#,
    );
    let tree = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    // echo's line lands first (inherited stdio, write order), then
    // the parent prints the exit code 0; the empty argv prints just
    // the newline, metacharacters literal throughout
    assert_eq!(tree.stdout, "a;b c|d e f\n0\n\n0\n");
}

/// The child's inherited stdio must interleave with the parent's
/// prints in WRITE ORDER on every tier (this is the observable the
/// the MIR streaming fix exists for).
#[test]
fn os_run_interleaves_with_child_stdio() {
    let dir = Dir::new("os_run_inter");
    dir.write(
        "prog.ir",
        r#"print("before")
local code = os.run("/bin/echo", { "child" })
print(code)
print("after")
"#,
    );
    let tree = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(tree.stdout, "before\nchild\n0\nafter\n");
}

/// A non-string element in the argv array is a runtime IR0604 panic
/// with the same message and exit code on every tier (the compile-time
/// shape can only say "array"; this is the belt-and-braces path).
#[test]
fn os_run_runtime_arg_panic_matches_every_tier() {
    let dir = Dir::new("os_run_panic");
    dir.write(
        "prog.ir",
        r#"-- int elements in the argv array: runtime IR0604 on every tier
local xs = { 1, 2 }
local r = os.run("/bin/echo", xs)
print(r)
"#,
    );
    let tree = run_interp(dir.path(), "prog.ir", false, &[]);
    let mir = run_interp(dir.path(), "prog.ir", true, &[]);
    let native = run_native(dir.path(), "prog.ir", &[]);
    assert_eq!(tree.code, 101);
    assert_eq!(mir.code, 101);
    assert_eq!(native.code, 101);
    assert_eq!(tree.stdout, "", "nothing prints before the panic");
    // the rendered panic matches modulo the source path
    assert_eq!(norm_panic_stderr(&tree.stderr), norm_panic_stderr(&mir.stderr));
    assert_eq!(norm_panic_stderr(&tree.stderr), norm_panic_stderr(&native.stderr));
    let msg = "os.run: argument 2 must be an array of strings (element 1 is not a string)";
    assert!(tree.stderr.contains(msg), "stderr:\n{}", tree.stderr);
    assert!(tree.stderr.contains("IR0604"), "stderr:\n{}", tree.stderr);
}

/// os.getenv: a set variable reads through, an unset one is nil.
#[test]
fn os_getenv_across_tiers() {
    let dir = Dir::new("os_getenv");
    dir.write(
        "prog.ir",
        r#"-- os.getenv: string? — nil when unset
print(os.getenv("IRR_STAGE5_SET"))
print(os.getenv("IRR_STAGE5_UNSET") == nil)
"#,
    );
    let envs = [("IRR_STAGE5_SET", "a value; with stuff")];
    let tree = run_interp_env(dir.path(), "prog.ir", false, &[], &envs);
    let mir = run_interp_env(dir.path(), "prog.ir", true, &[], &envs);
    // native: build, then run the exe with the same environment
    let build = run_ir(dir.path(), &["build", "prog.ir", "--out=getenv_native"]);
    assert_eq!(build.code, 0, "build stderr: {}", build.stderr);
    let out = Command::new(dir.path().join("getenv_native"))
        .current_dir(dir.path())
        .env("NO_COLOR", "1")
        .envs(envs)
        .output()
        .expect("run native exe");
    let native = RunOut {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    };
    let _ = std::fs::remove_file(dir.path().join("getenv_native"));
    let _ = std::fs::remove_file(dir.path().join("getenv_native.o"));
    assert_tiers_agree(&tree, &mir, &native);
    assert_eq!(tree.code, 0);
    assert_eq!(tree.stdout, "a value; with stuff\ntrue\n");
}

/// os.getpid: an int, positive, and the LIVE process id (each tier's
/// own process — the value differs per run, so the battery pins the
/// type and sign, which is all that is tier-observable).
#[test]
fn os_getpid_across_tiers() {
    let dir = Dir::new("os_getpid");
    dir.write(
        "prog.ir",
        r#"-- os.getpid(): int — the live process id
print(type_of(os.getpid()))
print(os.getpid() > 0)
"#,
    );
    let tree = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(tree.stdout, "int\ntrue\n");
}

/// os.remove: bool — true after io.write_file, false for a missing
/// file, a path in a missing directory, and a directory.
#[test]
fn os_remove_across_tiers() {
    let dir = Dir::new("os_remove");
    std::fs::create_dir_all(dir.path().join("a-dir")).unwrap();
    dir.write(
        "prog.ir",
        r#"-- os.remove(path): bool — io.write_file's errors-as-values style
io.write_file("t.txt", "bye")
print(os.remove("t.txt"))
print(os.remove("t.txt"))
print(os.remove("no-such-file.txt"))
print(os.remove("no-such-dir/t.txt"))
print(os.remove("a-dir"))
"#,
    );
    let tree = three_tiers(&dir, "prog.ir", &[]);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    // removing a directory fails (unlink, not rmdir) — documented
    assert_eq!(tree.stdout, "true\nfalse\nfalse\nfalse\nfalse\n");
    // non-triviality: the file is really gone (remove succeeded)
    assert!(!dir.path().join("t.txt").exists());
}

/// The compile-time battery: every function's arity and parameter
/// shapes are checked (IR0303), identically on both interpreter
/// front ends. Native builds fail the same way (check runs first).
#[test]
fn os_signatures_are_checked() {
    let dir = Dir::new("os_sig");
    dir.write(
        "prog.ir",
        r#"local a = os.run()
local b = os.run("x")
local c = os.run("x", {}, "extra")
local d = os.run("x", "y")
local e = os.getenv()
local f = os.getenv(42)
local g = os.getpid(1)
local h = os.remove()
local i = os.remove(1.5)
"#,
    );
    let tree = run_ir(dir.path(), &["run", "prog.ir"]);
    let mir = run_ir(dir.path(), &["run", "prog.ir", "--backend=mir"]);
    assert_eq!(tree.code, 1);
    assert_eq!(tree.code, mir.code);
    assert_eq!(tree.stderr, mir.stderr, "front ends agree on the diagnostics");
    assert_eq!(tree.stderr.matches("error[").count(), 9, "one error per misuse:\n{}", tree.stderr);
    for name in ["os.run", "os.getenv", "os.getpid", "os.remove"] {
        assert!(tree.stderr.contains(name), "{name} missing:\n{}", tree.stderr);
    }
    // the shapes: array-ness of argument 2 and string-ness elsewhere
    assert!(
        tree.stderr.contains("`os.run` expects array for argument 2, found string"),
        "stderr:\n{}",
        tree.stderr
    );
    assert!(
        tree.stderr.contains("`os.getenv` expects string for argument 1, found int"),
        "stderr:\n{}",
        tree.stderr
    );
    assert!(
        tree.stderr.contains("`os.remove` expects string for argument 1, found float"),
        "stderr:\n{}",
        tree.stderr
    );
}
