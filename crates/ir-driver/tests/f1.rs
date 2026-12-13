//! F1 integration tests — or-fallback + and-chain narrowing (SPEC
//! §2.5), end to end.
//!
//! Two programs through tree, MIR and native: the fallback battery
//! (value-select on int/float/string/record/array shapes, chains, the
//! copy-binding survival, bool-or untouched) and the and-chain battery
//! (the rhs typed under the lhs's nil-tests — shapes that were
//! BAD_OPERATION / "a record? has no fields" before F1). The three
//! tiers must agree byte for byte AND match the hand-computed
//! expected output: a mistyped case would fail `ir check`/`ir build`,
//! a wrong value would diverge from the others.
//!
//! The move interaction (the SPEC §2.5 pin) is pinned through
//! `ir check`: the fallback's selected value moves (either operand
//! may be it), so using x or y after `z = x or y` is USE_AFTER_MOVE —
//! for a local init and a consume-mode call argument, on records and
//! on arrays; and the nil check READS x, so an already-moved lhs is
//! use-after-move too.
//!
//! Local verification policy (the standing rule): this file is the
//! F1 Rust-commit test; the .ir front end's port is pinned later by
//! the corpus (l6-* cases in the port commit).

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
            "irr_f1_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.0.join(name), content).unwrap();
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RunOut {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(cmd: &mut Command) -> RunOut {
    let out = cmd.output().expect("spawn");
    RunOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn run_ir(dir: &Path, args: &[&str]) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(args).current_dir(dir).env("NO_COLOR", "1");
    run(&mut c)
}

/// `ir run` on the tree interpreter.
fn run_tree(dir: &Path, src: &str) -> RunOut {
    run_ir(dir, &["run", src])
}

/// `ir run --backend=mir`.
fn run_mir(dir: &Path, src: &str) -> RunOut {
    run_ir(dir, &["run", src, "--backend=mir"])
}

/// `ir build` + run the exe.
fn run_native(dir: &Path, src: &str) -> RunOut {
    let out_name = format!("f1_native_{}", src.replace('.', "_"));
    let build = run_ir(dir, &["build", src, &format!("--out={out_name}")]);
    assert!(
        build.code == 0,
        "ir build failed for {src}:\n{}{}",
        build.stdout,
        build.stderr
    );
    let exe = dir.join(&out_name);
    let mut c = Command::new(&exe);
    c.current_dir(dir).env("NO_COLOR", "1");
    let out = run(&mut c);
    let _ = std::fs::remove_file(&exe);
    out
}

/// The fallback battery: value-select on every shape, the chains, the
/// copy-binding survival, bool-or untouched. One print per line.
const PROGRAM: &str = r#"-- F1: the or-fallback (SPEC 2.5) — `x or default` types as T
-- when x is T?. Every case prints one line; nil paths take the default.
local xs = { 10, 20 }
local a = xs[1] or 0
local b = xs[3] or 0
print(a, b)
print(xs[1] or 99, xs[3] or 99)
local n = tonumber("x", 10) or -1
local m = tonumber("21", 10) or -1
print(n, m)
local e = xs[3]
print(xs[3] or e or 7)
print(xs[1] or e or 7)
local fs = { 1.5, 2.5 }
print(fs[1] or 0.5, fs[3] or 0.5)
print(true or false, false or true)
function gs(i: int)
    if i == 1 then
        return "one"
    end
    return nil
end
local s = gs(2) or "none"
print(s, #s)
print(gs(1) or "none")
-- records: the selected value moves; both bindings are statically
-- moved-from after the fallback, so neither is used again here.
function fr(i: int)
    if i == 1 then
        return { tag = "r1" }
    end
    return nil
end
local r1 = fr(1)
local r2 = { tag = "dflt" }
local r = r1 or r2
print(r.tag)
local r3 = fr(2)
local r4 = { tag = "other" }
local r5 = r3 or r4
print(r5.tag)
-- arrays: the same select on array values
function fa(i: int)
    if i == 1 then
        return { 5, 6 }
    end
    return nil
end
local a1 = fa(1)
local a2 = { 9 }
local av = a1 or a2
print(#av, av[1])
local a3 = fa(2)
local a4 = { 9 }
local av2 = a3 or a4
print(#av2, av2[1])
"#;

/// Hand-computed: nil paths take the default; truthy lhs wins; the
/// T? or T? chain composes to the final `or 7`/`or 0` step.
const EXPECTED: &str = "\
10\t0
10\t99
-1\t21
7
10
1.5\t0.5
true\ttrue
none\t4
one
r1
other
2\t5
1\t9
";

#[test]
fn or_fallback_three_tiers() {
    let dir = Dir::new("orfallback");
    dir.write("prog.ir", PROGRAM);
    let tree = run_tree(dir.path(), "prog.ir");
    let mir = run_mir(dir.path(), "prog.ir");
    let native = run_native(dir.path(), "prog.ir");
    for (tier, out) in [("tree", &tree), ("mir", &mir), ("native", &native)] {
        assert_eq!(out.code, 0, "{tier} failed:\n{}{}", out.stdout, out.stderr);
        assert_eq!(out.stdout, EXPECTED, "{tier} output mismatch");
        assert!(out.stderr.is_empty(), "{tier} stderr: {}", out.stderr);
    }
}

/// The and-chain battery: the rhs is typed under the lhs's nil-tests.
const CHAIN: &str = r#"-- F1: the and-chain's rhs is typed under the lhs's nil-tests
-- (SPEC 2.5) — `x ~= nil and x.f` needs x as T INSIDE the rhs:
-- BAD_OPERATION / "a record? has no fields" before F1.
local xs = { 10, 20 }
local q = xs[3]
if q ~= nil and q + 1 > 5 then
    print("never")
end
local q2 = xs[1]
if q2 ~= nil and q2 + 1 > 5 then
    print("q2", q2 + 1)
end
function find(i: int)
    if i == 1 then
        return { name = "one", n = 1 }
    end
    return nil
end
local p = find(1)
if p ~= nil and p.name ~= "zzz" and p.n > 0 then
    print(p.name, p.n)
end
local p2 = find(2)
if p2 ~= nil and p2.name ~= "zzz" then
    print("never")
end
-- a four-operand chain with a non-narrowing middle
local w = xs[1]
local rr = find(1)
if w ~= nil and w > 5 and rr ~= nil and rr.name ~= "x" then
    print(w, rr.name)
end
"#;

const CHAIN_EXPECTED: &str = "\
q2\t11
one\t1
10\tone
";

#[test]
fn and_chain_rhs_narrows_three_tiers() {
    let dir = Dir::new("andchain");
    dir.write("prog.ir", CHAIN);
    let tree = run_tree(dir.path(), "prog.ir");
    let mir = run_mir(dir.path(), "prog.ir");
    let native = run_native(dir.path(), "prog.ir");
    for (tier, out) in [("tree", &tree), ("mir", &mir), ("native", &native)] {
        assert_eq!(out.code, 0, "{tier} failed:\n{}{}", out.stdout, out.stderr);
        assert_eq!(out.stdout, CHAIN_EXPECTED, "{tier} output mismatch");
        assert!(out.stderr.is_empty(), "{tier} stderr: {}", out.stderr);
    }
}

// ---------- the move-check interaction, pinned through `ir check` ----------

const MOVE_LHS: &str = r#"-- F1 move pin: using the LHS after the fallback is use-after-move
function fr(i: int)
    if i == 1 then
        return { tag = "r1" }
    end
    return nil
end
local r1 = fr(1)
local r2 = { tag = "dflt" }
local r = r1 or r2
print(r1.tag)
"#;

const MOVE_RHS: &str = r#"-- F1 move pin: using the RHS after the fallback is use-after-move
function fr(i: int)
    if i == 1 then
        return { tag = "r1" }
    end
    return nil
end
local r1 = fr(1)
local r2 = { tag = "dflt" }
local r = r1 or r2
print(r2.tag)
"#;

const MOVE_ARRAY: &str = r#"-- F1 move pin: the same on arrays
function fa(i: int)
    if i == 1 then
        return { 5, 6 }
    end
    return nil
end
local a1 = fa(1)
local a2 = { 9 }
local av = a1 or a2
print(#a1)
"#;

const MOVE_ARG: &str = r#"-- F1 move pin: the fallback as a consume-mode call argument
-- (returning the param — the escape that makes it Consume)
function keep(r)
    return r
end
function fr(i: int)
    if i == 1 then
        return { tag = "r1" }
    end
    return nil
end
local r1 = fr(1)
local r2 = { tag = "dflt" }
keep(r1 or r2)
print(r1.tag)
"#;

const READ_MOVED_LHS: &str = r#"-- F1 read pin: the nil check READS x — an already-moved lhs is
-- use-after-move inside the or
local b = { tag = "b" }
local c = { tag = "c" }
local t = b
local z = b or c
print(t.tag)
"#;

const MISMATCH: &str = r#"-- F1 typing pin: a mismatched fallback stays rejected
local xs = { 10 }
local v = xs[1] or 1.5
print(v)
"#;

fn check_rejected(dir: &Dir) -> RunOut {
    run_ir(dir.path(), &["check", "prog.ir"])
}

#[test]
fn or_fallback_mismatch_rejected() {
    let dir = Dir::new("f1mm");
    dir.write("prog.ir", MISMATCH);
    let out = check_rejected(&dir);
    assert_ne!(out.code, 0, "mismatched fallback must not type");
    assert!(
        out.stderr.contains("`or` cannot be applied to"),
        "expected the `or` diagnostic, stderr:\n{}",
        out.stderr
    );
}

#[test]
fn move_after_fallback_lhs_rejected() {
    let dir = Dir::new("f1ml");
    dir.write("prog.ir", MOVE_LHS);
    let out = run_ir(dir.path(), &["check", "prog.ir"]);
    assert_ne!(out.code, 0, "using the lhs after the fallback must be rejected");
    assert!(
        out.stderr.contains("was moved and can no longer be used"),
        "expected USE_AFTER_MOVE, stderr:\n{}",
        out.stderr
    );
}

#[test]
fn move_after_fallback_rhs_rejected() {
    let dir = Dir::new("f1mr");
    dir.write("prog.ir", MOVE_RHS);
    let out = run_ir(dir.path(), &["check", "prog.ir"]);
    assert_ne!(out.code, 0, "using the rhs after the fallback must be rejected");
    assert!(
        out.stderr.contains("was moved and can no longer be used"),
        "expected USE_AFTER_MOVE, stderr:\n{}",
        out.stderr
    );
}

#[test]
fn move_after_fallback_array_rejected() {
    let dir = Dir::new("f1ma");
    dir.write("prog.ir", MOVE_ARRAY);
    let out = run_ir(dir.path(), &["check", "prog.ir"]);
    assert_ne!(out.code, 0, "using an array operand after the fallback must be rejected");
    assert!(
        out.stderr.contains("was moved and can no longer be used"),
        "expected USE_AFTER_MOVE, stderr:\n{}",
        out.stderr
    );
}

#[test]
fn move_after_fallback_call_arg_rejected() {
    let dir = Dir::new("f1mc");
    dir.write("prog.ir", MOVE_ARG);
    let out = run_ir(dir.path(), &["check", "prog.ir"]);
    assert_ne!(out.code, 0, "using the lhs after a consume-arg fallback must be rejected");
    assert!(
        out.stderr.contains("was moved and can no longer be used"),
        "expected USE_AFTER_MOVE, stderr:\n{}",
        out.stderr
    );
}

#[test]
fn fallback_reads_lhs_so_moved_lhs_rejected() {
    let dir = Dir::new("f1rd");
    dir.write("prog.ir", READ_MOVED_LHS);
    let out = run_ir(dir.path(), &["check", "prog.ir"]);
    assert_ne!(out.code, 0, "the or's nil check reads x — a moved lhs must be rejected");
    assert!(
        out.stderr.contains("was moved and can no longer be used"),
        "expected USE_AFTER_MOVE, stderr:\n{}",
        out.stderr
    );
}
