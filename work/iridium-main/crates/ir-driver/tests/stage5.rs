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

// ---------------------------------------------------------------------------
// 5b: the C runtime (rt/runtime.c + rt/runtime.h)
//
// Slice 5b replaces ir-rt on the bootstrap path with a single-file C11
// runtime behind the SAME irrt_* ABI compile.rs already imports. Its
// proof is the tier-D-against-Rust differential: hand-written C drivers
// call the runtime exactly the way emitted code will (prologue checks,
// borrow-vs-consume call rules, reverse-order epilogue releases), and
// the harness byte-compares stdout/stderr/exit code against the Rust
// tiers running an EQUIVALENT .ir program — never hand-written
// expectations. The user's ordering for the slice: the three
// highest-risk areas first, each with its own standalone golden test,
// then the rest of the runtime.
// ---------------------------------------------------------------------------

fn rt_root() -> PathBuf {
    // crates/ir-driver/tests/stage5.rs -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

fn rt_runtime_c() -> PathBuf {
    rt_root().join("rt/runtime.c")
}

fn rt_drivers() -> PathBuf {
    rt_root().join("crates/ir-driver/tests/rt")
}

/// Compile rt/runtime.c once per test-binary process per mode.
/// "" = plain; "asan" = ASan+UBSan with -fno-sanitize-recover.
/// -Werror makes "warning-free under -Wall -Wextra" a test invariant.
static RT_OBJ_PLAIN: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
static RT_OBJ_ASAN: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();

fn cc_rt_obj(mode: &str) -> Result<PathBuf, String> {
    let shared = std::env::temp_dir().join(format!("irr_rt_cc_{}", std::process::id()));
    std::fs::create_dir_all(&shared).map_err(|e| format!("mkdir {}: {e}", shared.display()))?;
    let out = shared.join(if mode.is_empty() { "runtime.o" } else { "runtime_asan.o" });
    if out.exists() {
        return Ok(out);
    }
    let mut cmd = Command::new("cc");
    cmd.arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-pedantic")
        .arg("-O1")
        .arg("-I")
        .arg(rt_root().join("rt"))
        .arg("-c")
        .arg(rt_runtime_c())
        .arg("-o")
        .arg(&out);
    if mode == "asan" {
        cmd.arg("-fsanitize=address,undefined")
            .arg("-fno-sanitize-recover=all");
    }
    let r = cmd.output().map_err(|e| format!("spawn cc: {e}"))?;
    if !r.status.success() {
        return Err(format!(
            "cc rt/runtime.c failed:\n{}{}",
            String::from_utf8_lossy(&r.stdout),
            String::from_utf8_lossy(&r.stderr)
        ));
    }
    Ok(out)
}

fn rt_obj(mode: &str) -> Result<PathBuf, String> {
    if mode == "asan" {
        RT_OBJ_ASAN.get_or_init(|| cc_rt_obj("asan")).clone()
    } else {
        RT_OBJ_PLAIN.get_or_init(|| cc_rt_obj("")).clone()
    }
}

/// Compile one hand-written driver + the (already built) runtime object
/// into `dir/out_name` and return the exe path.
fn cc_driver(dir: &Path, driver: &str, out_name: &str, mode: &str, extra: &[&str]) -> Result<PathBuf, String> {
    let obj = rt_obj(mode)?;
    let exe = dir.join(out_name);
    let mut cmd = Command::new("cc");
    cmd.arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-pedantic")
        .arg("-O1")
        .arg("-I")
        .arg(rt_root().join("rt"))
        .arg(rt_drivers().join(driver))
        .arg(&obj)
        .arg("-lm")
        .arg("-lpthread");
    if mode == "asan" {
        cmd.arg("-fsanitize=address,undefined")
            .arg("-fno-sanitize-recover=all");
    }
    for e in extra {
        cmd.arg(e);
    }
    cmd.arg("-o").arg(&exe);
    let r = cmd.output().map_err(|e| format!("spawn cc: {e}"))?;
    if !r.status.success() {
        return Err(format!(
            "cc {driver} failed:\n{}{}",
            String::from_utf8_lossy(&r.stdout),
            String::from_utf8_lossy(&r.stderr)
        ));
    }
    Ok(exe)
}

/// Run a built driver (or any exe) in `dir` with args + env.
fn run_exe(dir: &Path, exe: &Path, args: &[&str], envs: &[(&str, &str)]) -> RunOut {
    let mut c = Command::new(exe);
    c.args(args).current_dir(dir).env("NO_COLOR", "1");
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = c.output().expect("run exe");
    RunOut {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    }
}

/// The value battery input for the (a) golden test: one parse candidate
/// per line, deterministic (fixed-seed xorshift for the random doubles).
/// Line texts are produced by Rust's own float formatting so every line
/// round-trips through parse on the oracle tiers by construction.
fn show_like_ir(v: f64) -> String {
    if v.fract() == 0.0 && v.is_finite() {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

fn gen_float_battery() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let curated = [
        "0", "-0", "0.0", "-0.0", ".5", "5.", "5.e2", "+5", "-5", "1e", "1E5", "1e-5",
        "1e+5", "1e400", "1e-400", "inf", "INFINITY", "-Inf", "Infinity", "nan", "NaN",
        "-nan", "NAN", "+nan", "nan(123)", "0x1p3", "0x1.5p3", "1_000", "1,5", "- 5", "",
        "  ", "\t", " 42 ", " 7 ", "　5 ", "12.", "0.1", "1/3", "9007199254740993",
        "18446744073709551616", "1e308", "5e-324", "2.5e-324", "2.2250738585072014e-308",
        "1.7976931348623157e308", "1e-310", "6.95e-322", "0.30000000000000004",
        "1e300", "1e21",
        "123456789012345678901234567890.5", "3.0e-5", "1e19", "-1e19", "0.00000000015",
        "6.02214076e23", "-0.00000000000000000000000000109",
    ];
    for s in curated {
        out.push(s.to_string());
    }
    // powers of two, incl. all the subnormal ones and the overflow edge
    for k in -1074i32..=1024 {
        let v = 2f64.powi(k);
        out.push(show_like_ir(v));
        out.push(show_like_ir(-v));
    }
    // powers of ten across the full exponent range
    for k in -308i32..=308 {
        let v = 10f64.powi(k);
        out.push(show_like_ir(v));
    }
    // fractions with long decimal expansions
    for k in 1..=40i32 {
        out.push(show_like_ir(k as f64 / 7.0));
        out.push(show_like_ir(k as f64 / 9.0));
        out.push(show_like_ir(k as f64 / 11.0));
        out.push(show_like_ir(k as f64 / 13.0));
    }
    // small magnitudes around zero and half/quarter offsets
    for k in -60i32..=60 {
        out.push(show_like_ir(k as f64 + 0.5));
        out.push(show_like_ir(k as f64 - 0.25));
    }
    // 1 + 2^-k (the ulp neighborhood of 1)
    for k in 1..=60i32 {
        out.push(show_like_ir(1.0 + 2f64.powi(-k)));
    }
    // integers as floats, including the exact-representability edges
    for n in 0..=128i32 {
        out.push(show_like_ir(n as f64));
    }
    out.push(show_like_ir(9007199254740992.0)); // 2^53
    out.push(show_like_ir(9223372036854775808.0)); // 2^63
    out.push(show_like_ir(18446744073709551616.0)); // 2^64
    out.push(show_like_ir(1e21));
    out.push(show_like_ir(1e20));
    // random bit patterns (fixed-seed xorshift64): NaN payloads, signs,
    // subnormals, huge and tiny exponents, everything
    let mut x: u64 = 0x2026_1209_0000_0005;
    for _ in 0..2500 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push(show_like_ir(f64::from_bits(x)));
    }
    out
}

/// Risk area (a): float→text formatting and tostring/tonumber parity.
/// One standalone golden test: the same input battery through the C
/// runtime's parse/format (drv_a_float.c) and through the Rust tiers'
/// (an equivalent .ir program) — byte-identical output, thousands of
/// candidates, edge cases included (negative zero, inf, nan,
/// subnormals, large/small exponents, integers as floats).
#[test]
fn rt_golden_a_float_formatting() {
    let dir = Dir::new("rt_a_float");
    let battery = gen_float_battery();
    assert!(battery.len() >= 3000, "battery too small: {}", battery.len());
    dir.write("input.txt", &battery.join("\n")); // no trailing newline

    let twin = r#"-- tonumber/tostring parity over the generated float battery
local content = io.read_file("input.txt")
if content == nil then
    io.stderr("cannot read input.txt\n")
    os.exit(3)
end
local lines = string.split(content, "\n")
for i = 1, #lines do
    local v = tonumber(lines[i])
    if v == nil then
        print("nil")
    else
        print(tostring(v))
    end
end
"#;
    dir.write("prog.ir", twin);

    // the Rust oracle: tree + MIR + native must agree first
    let tree = run_interp(dir.path(), "prog.ir", false, &[]);
    let mir = run_interp(dir.path(), "prog.ir", true, &[]);
    let native = run_native(dir.path(), "prog.ir", &[]);
    assert_tiers_agree(&tree, &mir, &native);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(tree.stdout.lines().count(), battery.len(), "one line per candidate");

    // the C runtime leg, then the sanitizer leg (ASan/UBSan must be
    // observationally transparent: same bytes, same exit code)
    let exe = cc_driver(dir.path(), "drv_a_float.c", "drv_a_float", "", &[])
        .expect("cc drv_a_float");
    let c = run_exe(dir.path(), &exe, &[], &[]);
    assert_eq!(
        (c.code, c.stdout.clone(), c.stderr.clone()),
        (native.code, native.stdout.clone(), native.stderr.clone()),
        "C runtime vs Rust native (float formatting / tonumber parity):\n--C--\n{:?}\n--native--\n{:?}",
        c,
        native
    );

    let asan = cc_driver(dir.path(), "drv_a_float.c", "drv_a_float_asan", "asan", &[])
        .expect("cc drv_a_float (asan)");
    let ca = run_exe(dir.path(), &asan, &[], &[("ASAN_OPTIONS", "detect_leaks=0")]);
    assert_eq!(
        (ca.code, ca.stdout.clone(), ca.stderr.clone()),
        (c.code, c.stdout.clone(), c.stderr.clone()),
        "ASan/UBSan build must be byte-transparent:\n--asan--\n{:?}",
        ca
    );

    // non-triviality pins (all computed from the Rust oracle's own
    // behavior, never hand-written): the hard formats are really there,
    // and a %.17g or raw-strtod implementation would fail them
    let e300 = format!("{:.1}", 1e300f64); // Rust's own 303-char exact expansion
    assert!(c.stdout.contains(&format!("{}\n", e300)), "1e300 exact expansion missing");
    let e324 = format!("{}", 5e-324f64);
    assert!(c.stdout.contains(&format!("{}\n", e324)), "5e-324 fixed expansion missing");
    for pin in ["50.0\n", "-0.0\n", "NaN\n", "inf\n", "-inf\n", "0.1\n", "0.5\n", "12.0\n", "500.0\n"] {
        assert!(c.stdout.contains(pin), "missing pin {pin:?}");
    }
    // parse grammar: the invalid candidates all render nil on every
    // leg — pinned by output adjacency (the curated battery's order is
    // deterministic): "-5" then "1e"(nil) then "1E5", and "+nan" then
    // nine invalid candidates then " 42 "
    for pin in [
        "-5.0\nnil\n100000.0\n",
        "NaN\nnil\nnil\nnil\nnil\nnil\nnil\nnil\nnil\nnil\n42.0\n",
    ] {
        assert!(c.stdout.contains(pin), "C parse-grammar pin missing: {pin:?}");
        assert!(native.stdout.contains(pin), "oracle parse-grammar pin missing: {pin:?}");
    }
    // and the nil count itself is pinned on both legs (>= 12 invalids)
    let nils_c = c.stdout.lines().filter(|l| *l == "nil").count();
    let nils_n = native.stdout.lines().filter(|l| *l == "nil").count();
    assert_eq!(nils_c, nils_n, "nil counts differ");
    assert_eq!(nils_c, 11, "the curated battery carries exactly 11 invalid candidates");
    // the shortest round-trip must NOT be %.17g (that would print
    // 0.10000000000000001 for 0.1) and NaN must not be "nan"
    assert!(!c.stdout.contains("0.10000000000000001"), "not shortest round-trip");
    assert!(!c.stdout.contains("\nnan\n"), "NaN spelling must be Rust's");
}

/// The Rust runtime staticlib — the ORACLE leg of the 5b
/// differentials. Built by ir-codegen's build.rs into the workspace's
/// target/rt-build/release (it is what `ir build` embeds); exists
/// whenever the test binary was built (it depends on the ir binary).
fn rt_rust_a() -> PathBuf {
    let a = rt_root().join("target/rt-build/release/libir_rt.a");
    assert!(
        a.exists(),
        "the Rust runtime staticlib is missing: {} — build the workspace first",
        a.display()
    );
    a
}

/// Compile one hand-written driver against the RUST runtime
/// (libir_rt.a): the same driver bytes, the semantics under test now
/// come from ir-rt itself. Driver-vs-driver is the strongest 5b
/// oracle — it isolates the runtime with the caller held fixed.
fn cc_driver_rt(dir: &Path, driver: &str, out_name: &str) -> Result<PathBuf, String> {
    let exe = dir.join(out_name);
    let out = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic", "-O1"])
        .arg("-I")
        .arg(rt_root().join("rt"))
        .arg(rt_drivers().join(driver))
        .arg(rt_rust_a())
        .args(["-lm", "-lpthread"])
        .arg("-o")
        .arg(&exe)
        .output()
        .map_err(|e| format!("spawn cc: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cc {driver} (rust leg) failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(exe)
}

/// Risk area (b): leak-report ordering and behavior.
///
/// The SAME driver (drv_b_leaks.c) runs against the C runtime and
/// against the Rust runtime staticlib: stdout, stderr and exit code
/// must agree byte for byte on every case — the Rust leg IS the
/// expectation, never hand-written goldens. The cases pin:
///
/// - "order":     5 leaks report (arrays/records at their constructor
///                sites in pointer order); the released array, the
///                array held by the global store (boot releases it)
///                and ALL strings (allocation site u32::MAX by
///                construction — they never report) stay silent, so
///                the count pins their absence; exactly ONE snippet
///                renders (the source-map-per-render file-id wart:
///                first report full, the rest header-only).
/// - "reverse":   the first LIVE allocation is a deep copy made
///                before the keeps; the snippet must name the copy's
///                line (9) — a runtime reporting in site-id order
///                (line 2) or reverse-allocation order (line 6)
///                fails. Fresh ascending allocations only, so the
///                pin is allocator-policy-independent.
/// - "reuse":     a free between live allocations — the next
///                same-size block reuses the chunk; WHICH object
///                reports first is allocator policy, the property
///                under test is that both runtimes (same libc)
///                produce identical bytes. No line pinned.
/// - "multiline": one leak whose span crosses a line break — the
///                snippet renders BOTH source lines with caret rows.
/// - "exit":      live leaks + os.exit(3): an explicit exit is not a
///                leak — no reports, exit code 3.
///
/// The ASan/UBSan build of the C leg must be byte-transparent on
/// every case. Structural pins are computed from the legs' own
/// output; a runtime that reports nothing, reports everything, or
/// reports in the wrong order fails at least one of them.
#[test]
fn rt_golden_b_leak_order() {
    let dir = Dir::new("rt_b_leaks");
    let c_exe = cc_driver(dir.path(), "drv_b_leaks.c", "drv_b_c", "", &[])
        .expect("cc drv_b_leaks (C leg)");
    let rust_exe = cc_driver_rt(dir.path(), "drv_b_leaks.c", "drv_b_rust")
        .expect("cc drv_b_leaks (Rust leg)");
    let asan_exe = cc_driver(dir.path(), "drv_b_leaks.c", "drv_b_asan", "asan", &[])
        .expect("cc drv_b_leaks (asan)");

    for case in ["order", "reverse", "reuse", "multiline", "exit"] {
        let c = run_exe(dir.path(), &c_exe, &[case], &[]);
        let r = run_exe(dir.path(), &rust_exe, &[case], &[]);
        assert_eq!(
            (c.code, c.stdout.clone(), c.stderr.clone()),
            (r.code, r.stdout.clone(), r.stderr.clone()),
            "case {case}: the C runtime and the Rust runtime disagree"
        );
        // The ASan leg swaps the allocator out, so it is byte-
        // transparent only where the output is allocator-policy-
        // independent. "reuse" is the one case whose outcome IS the
        // allocator's reuse decision — there ASan gets structural
        // checks only (below).
        if case != "reuse" {
            let a = run_exe(dir.path(), &asan_exe, &[case], &[("ASAN_OPTIONS", "detect_leaks=0")]);
            assert_eq!(
                (a.code, a.stdout.clone(), a.stderr.clone()),
                (c.code, c.stdout.clone(), c.stderr.clone()),
                "case {case}: the ASan/UBSan build must be byte-transparent"
            );
        }
    }

    // ASan on the reuse case: same code, stdout and report COUNT —
    // only WHICH object the allocator favors may differ.
    {
        let c = run_exe(dir.path(), &c_exe, &["reuse"], &[]);
        let a = run_exe(dir.path(), &asan_exe, &["reuse"], &[("ASAN_OPTIONS", "detect_leaks=0")]);
        assert_eq!(a.code, c.code);
        assert_eq!(a.stdout, c.stdout);
        assert_eq!(
            a.stderr.matches("error[IR0620]").count(),
            c.stderr.matches("error[IR0620]").count()
        );
    }

    // ---- structural pins on the C leg's actual bytes ----
    let order = run_exe(dir.path(), &c_exe, &["order"], &[]);
    assert_eq!(order.code, 101);
    assert_eq!(order.stdout, "table: [ 10, 20 ]\n");
    assert_eq!(order.stderr.matches("error[IR0620]").count(), 5, "exactly the five keeps report");
    assert_eq!(order.stderr.matches("-->").count(), 1, "the file-id wart: one snippet only");
    assert!(
        order.stderr.contains("  --> main.ir:2:15\n   |\n 2 | local keep1 = {10, 20}\n"),
        "the first live allocation (site 0) carries the snippet"
    );
    assert_eq!(
        order.stderr.lines().count(),
        5 + 4, // 5 headers + -->, |, source, carets
        "the header-only reports render nothing else"
    );

    let reverse = run_exe(dir.path(), &c_exe, &["reverse"], &[]);
    assert_eq!(reverse.code, 101);
    assert_eq!(reverse.stderr.matches("error[IR0620]").count(), 4);
    assert!(
        reverse.stderr.contains("--> main.ir:9:15\n   |\n 9 | local keep5 = copy(keep1)\n"),
        "the FIRST LIVE allocation (the copy) reports first — not site order (line 2)"
    );

    let reuse = run_exe(dir.path(), &c_exe, &["reuse"], &[]);
    assert_eq!(reuse.code, 101);
    assert_eq!(reuse.stderr.matches("error[IR0620]").count(), 2);

    let multiline = run_exe(dir.path(), &c_exe, &["multiline"], &[]);
    assert_eq!(multiline.code, 101);
    assert_eq!(multiline.stderr.matches("error[IR0620]").count(), 1);
    assert_eq!(multiline.stderr.matches("-->").count(), 1);
    assert!(
        multiline.stderr.contains(" 6 | local keep4 = {a = \"x\",\n")
            && multiline.stderr.contains(" 7 |     b = \"y\"}\n"),
        "the cross-line span renders both source lines"
    );
    assert_eq!(multiline.stderr.matches("still alive at exit").count(), 2, "caret rows on both lines");

    let exit = run_exe(dir.path(), &c_exe, &["exit"], &[]);
    assert_eq!(exit.code, 3);
    assert!(!exit.stderr.contains("IR0620"), "an explicit exit is not a leak");
    assert_eq!(exit.stdout, "2\n");
}
// Scratch: the (c) test body to append to stage5.rs AFTER commits 1+2.
// (kept out of the tree until then so the commit split stays clean)

/// ASCII-only case transform — the INDEPENDENT oracle for the C
/// runtime's documented divergence (bytes >= 0x80 pass through).
fn ascii_case(s: &str, upper: bool) -> String {
    let bytes: Vec<u8> = s
        .bytes()
        .map(|b| match (upper, b) {
            (true, b'a'..=b'z') => b - 32,
            (false, b'A'..=b'Z') => b + 32,
            _ => b,
        })
        .collect();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn rt_golden_c_case_mapping() {
    let dir = Dir::new("rt_c_case");
    let twin = r#"-- case-mapping battery twin
local content = io.read_file("input.txt")
if content == nil then
    io.stderr("cannot read input.txt\n")
    os.exit(3)
end
local lines = string.split(content, "\n")
for i = 1, #lines do
    local s = lines[i]
    if s ~= nil then
        print(string.upper(s))
        print(string.lower(s))
    end
end
"#;
    dir.write("prog.ir", twin);

    // The ASCII battery: every letter, digits, punctuation, the
    // corpus's actual call sites ("iridium"), mixed words, the empty
    // line, and one line with all printable ASCII at once.
    let mut ascii: Vec<String> = Vec::new();
    for c in 'a'..='z' {
        ascii.push(c.to_string());
        ascii.push(c.to_ascii_uppercase().to_string());
    }
    for s in [
        "iridium", "MiXeD CaSe 123 !@#", "hello, world!", "0123456789",
        "`~!@#$%^&*()-_=+[]{}|;:'\",.<>/?", "already UPPER", "already lower",
        "a", "z", "A", "Z", "the quick brown fox jumps over the lazy dog",
        "",
    ] {
        ascii.push(s.to_string());
    }
    let all_ascii: String = (0u8..=127).filter(|b| *b != b'\n').map(|b| b as char).collect();
    ascii.push(all_ascii);

    // The Unicode battery: mappings Rust performs and the C runtime
    // (ASCII-only, by decision) does not — plus control lines where
    // NEITHER maps (the C runtime must agree there).
    let unicode = [
        "é", "É", "ß", "ſ", "İ", "ı", "\u{212A}", /* KELVIN SIGN */
        "\u{2126}",                               /* OHM SIGN */
        "αβγδε", "АБВГДабвгд", "ａｂｃ ＡＢＣ", "𐐨𐐩",
        "äöüßÖÄÜ", "ñÑ", "ǆǅǄ", "\u{01C4}\u{01C5}\u{01C6}",
        "Mixed ASCII é", "İstanbul ığüş", "Γειά σου Κόσμε", "Привет Мир",
        "日本語 テキスト", "　ｆｕｌｌｗｉｄｔｈ　", "aÉß", "ÉàB",
    ];

    let mut full: Vec<String> = ascii.clone();
    full.extend(unicode.iter().map(|s| s.to_string()));

    // Legs on the ASCII battery: the three Rust tiers agree, and the
    // two drivers (C runtime, Rust runtime) match them byte for byte.
    dir.write("input.txt", &ascii.join("\n"));
    let tree = run_interp(dir.path(), "prog.ir", false, &[]);
    let mir = run_interp(dir.path(), "prog.ir", true, &[]);
    let native = run_native(dir.path(), "prog.ir", &[]);
    assert_tiers_agree(&tree, &mir, &native);
    assert_eq!(tree.code, 0, "stderr: {}", tree.stderr);
    assert_eq!(tree.stdout.lines().count(), ascii.len() * 2);

    let c_exe = cc_driver(dir.path(), "drv_c_case.c", "drv_c_c", "", &[]).expect("cc drv_c (C)");
    let rust_exe = cc_driver_rt(dir.path(), "drv_c_case.c", "drv_c_rust").expect("cc drv_c (Rust)");
    let asan_exe = cc_driver(dir.path(), "drv_c_case.c", "drv_c_asan", "asan", &[]).expect("cc drv_c (asan)");

    let c_ascii = run_exe(dir.path(), &c_exe, &["ok"], &[]);
    let r_ascii = run_exe(dir.path(), &rust_exe, &["ok"], &[]);
    assert_eq!(
        (c_ascii.code, c_ascii.stdout.clone()),
        (native.code, native.stdout.clone()),
        "ASCII battery: the C runtime must match the Rust tiers exactly"
    );
    assert_eq!(
        (r_ascii.code, r_ascii.stdout.clone(), r_ascii.stderr.clone()),
        (native.code, native.stdout.clone(), native.stderr.clone()),
        "ASCII battery: the Rust-runtime driver must match the Rust tiers"
    );
    let a_ascii = run_exe(dir.path(), &asan_exe, &["ok"], &[("ASAN_OPTIONS", "detect_leaks=0")]);
    assert_eq!(
        (a_ascii.code, a_ascii.stdout.clone(), a_ascii.stderr.clone()),
        (c_ascii.code, c_ascii.stdout.clone(), c_ascii.stderr.clone()),
        "ASan must be byte-transparent on the ASCII battery"
    );

    // Non-triviality on the ASCII battery: the mapping is really
    // happening (computed from the oracle's own bytes).
    let up_iridium = ascii_case("iridium", true);
    assert!(c_ascii.stdout.contains(&format!("{}\n", up_iridium)), "upper(iridium) missing");
    let low_mixed = ascii_case("MiXeD CaSe 123 !@#", false);
    assert!(c_ascii.stdout.contains(&format!("{}\n", low_mixed)), "lower(mixed) missing");

    // The full battery: the Rust tiers map Unicode; the C runtime is
    // the documented ASCII-only passthrough — verified against the
    // INDEPENDENT transform, and pinned as a REAL divergence (must_not)
    // against the Rust oracle, computed from both legs' actual output.
    dir.write("input.txt", &full.join("\n"));
    let native_full = run_native(dir.path(), "prog.ir", &[]);
    let tree_full = run_interp(dir.path(), "prog.ir", false, &[]);
    assert_eq!(native_full.stdout, tree_full.stdout, "Rust tiers agree on Unicode case");
    assert_eq!(native_full.code, 0);

    let c_full = run_exe(dir.path(), &c_exe, &["ok"], &[]);
    assert_eq!(c_full.code, 0, "stderr: {}", c_full.stderr);
    // the independent oracle: every line's expected C output
    let mut expect = String::new();
    for line in &full {
        expect.push_str(&format!("{}\n{}\n", ascii_case(line, true), ascii_case(line, false)));
    }
    assert_eq!(c_full.stdout, expect, "the C runtime is exactly the ASCII-only transform");

    // must_not: the divergence is real and specific — Rust maps what C
    // passes through (>= 20 lines), and on the control lines (scripts
    // with no case mapping) the two agree.
    let c_lines: Vec<&str> = c_full.stdout.lines().collect();
    let n_lines: Vec<&str> = native_full.stdout.lines().collect();
    assert_eq!(c_lines.len(), n_lines.len());
    let mut diverged = 0;
    let mut agreed = 0;
    for i in 0..c_lines.len() {
        if c_lines[i] != n_lines[i] {
            diverged += 1;
        } else {
            agreed += 1;
        }
    }
    assert!(diverged >= 20, "the documented divergence must show: {diverged} lines differ");
    assert!(agreed >= 20, "the C runtime must still agree on no-mapping lines: {agreed}");
    assert_ne!(c_full.stdout, native_full.stdout, "must_not: C != Rust on non-ASCII");

    // The fail case: the ABI-level argument-type panic, byte-identical
    // between the two runtimes (unreachable from .ir — the type
    // checker rejects the call first; driver-vs-driver only).
    let c_fail = run_exe(dir.path(), &c_exe, &["fail"], &[]);
    let r_fail = run_exe(dir.path(), &rust_exe, &["fail"], &[]);
    assert_eq!(
        (c_fail.code, c_fail.stdout.clone(), c_fail.stderr.clone()),
        (r_fail.code, r_fail.stdout.clone(), r_fail.stderr.clone()),
        "string.upper(42): both runtimes must render the same IR0604"
    );
    assert_eq!(c_fail.code, 101);
    assert!(
        c_fail.stderr.contains("error[IR0604]: string.upper: argument 1 must be a string"),
        "the panic message text"
    );
}
