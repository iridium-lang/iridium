//! F0 integration tests — the hygiene slice, end to end.
//!
//! F0-2 owns this file: `tonumber(s, base)` (SPEC §2.4's base form)
//! through tree, MIR and native. One program prints a battery of
//! base-form cases (the parse edges, the nil paths, the 1-arg
//! regression pins); the three tiers must agree byte for byte AND
//! match the hand-computed expected output. The analyzer typing and
//! the 2-arg native entry (`irrt_tonumber2`, selected only when argc
//! is 2) are exercised by the same run: a mistyped case would fail
//! `ir check`, a wrong entry would diverge from the interpreters.
//!
//! Local verification policy (the standing rule): the three-tier
//! agreement here is the F0-2 Rust-commit test; the .ir front end's
//! tonumbe-base port is pinned later by the corpus (l6-* cases in the
//! port commit), and rt/runtime.c's `irrt_tonumber2` — unreachable
//! from `ir build`, which links the Rust ir-rt — is pinned by the
//! same corpus through the cc leg.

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
            "irr_f0_{}_{}",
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
    let out_name = format!("f0_native_{}", src.replace('.', "_"));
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

/// The tonumber battery: every base-form edge plus the 1-arg
/// regression pins, one print per line.
const PROGRAM: &str = r#"-- tonumber(s, base) — the F0 base form (SPEC 2.4)
-- every case prints one line; nil paths print "nil"
print(tonumber("42", 10))
print(tonumber("ff", 16))
print(tonumber("FF", 16))
print(tonumber("777", 8))
print(tonumber("1010", 2))
print(tonumber("z", 36))
print(tonumber("zZ", 36))
print(tonumber("+42", 10))
print(tonumber("-42", 10))
print(tonumber("-9223372036854775808", 10))
print(tonumber("9223372036854775807", 10))
print(tonumber("+9223372036854775808", 10))
print(tonumber("9223372036854775808", 10))
print(tonumber("-9223372036854775809", 10))
print(tonumber("2", 2))
print(tonumber(" 1", 10))
print(tonumber("1 ", 10))
print(tonumber("", 10))
print(tonumber("-", 10))
print(tonumber("0x10", 16))
print(tonumber("1_0", 10))
print(tonumber("1.5", 10))
print(tonumber("hello", 36))
print(tonumber("42", "10"))
print(tonumber(42, 10))
print(tonumber("1", 1))
print(tonumber("1", 37))
print(tonumber("1", 0))
print(tonumber("1", -10))
-- the 1-arg form is unchanged (F0 must not move it)
print(tonumber("42"))
print(tonumber(42))
print(tonumber("  7 ") == 7.0)
print(tonumber("nope") == nil)
print(tonumber(true) == nil)
-- the base form's result is int?: narrowing keeps int arithmetic
local v = tonumber("21", 10)
if v ~= nil then
    print(v * 2)
end
"#;

/// The expected output, hand-computed from the from_str_radix
/// grammar (the shared parse_int_radix parity battery pins the
/// parse itself in ir-hir's stdexec tests).
const EXPECTED: &str = "\
42
255
255
511
10
35
1295
42
-42
-9223372036854775808
9223372036854775807
nil
nil
nil
nil
nil
nil
nil
nil
nil
nil
nil
29234652
nil
nil
nil
nil
nil
nil
42.0
42
true
true
true
42
";

#[test]
fn tonumber_base_form_three_tiers() {
    let dir = Dir::new("tonumber2");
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

/// F0-3: module-local namespacing, end to end on the Rust tiers
/// (tree, MIR, native — no .ir driver involved; the modbat battery
/// carries the .ir-parity legs and is red until the port commit).
///
/// The language's scoping shapes the fixtures: function bodies see
/// only the hoisted globals, so module TOP-LEVEL LOCALS are observed
/// through top-level funnels (assignments into exports), and the
/// shadow cases shadow an EXPORT (the function-visible kind of
/// module name). Covered: the T collision across two modules and
/// the using chunk (different record shapes — the pre-F0
/// one-binding shape-collision class), same-named same-valued
/// locals in two modules (independent bindings), scope-aware
/// shadows (a parameter, a nested local, a loop variable), the
/// `local function` sugar with self-recursion, drop of a module
/// local, and the collision fallback (an export literally named
/// `L_x` versus a local `x`).
const NAMESP_IR: &str = r#"-- module-local namespacing (F0-3)
local T = { tag = "tok" }
local A = "aux"

-- the `local function` sugar: recursion through the self binding
local function fact(n: int): int
    if n < 2 then
        return 1
    end
    return n * fact(n - 1)
end

-- top-level funnels: locals are visible to the top level only
tagged = T.tag
combined = T.tag .. "/" .. A
fact5 = fact(5)

-- a same-name local, mutated at the top level, then funneled
local c = 1
c += 1
counter = c

-- the collision fallback: the export L_x takes mod0_L_x, so the
-- local x falls back to mod0_L_x2
L_x = "export-L_x"
local x = "local-x"
xval = x

-- drop of a module local must drop the RENAMED binding
local sink = { 1, 2 }
drop(sink)

-- scope-aware shadows over an EXPORT (function-visible): a
-- parameter, a nested local and a loop variable all win
S = "outer"
function shadow_param(S)
    return S
end

function shadow_block(): string
    local S = "inner"
    local out = S
    for k = 1, 2 do
        out ..= tostring(k)
    end
    return out
end

function shadow_loop(): string
    local out = ""
    for S = 1, 2 do
        out ..= tostring(S)
    end
    return out
end
"#;

const NAMESP2_IR: &str = r#"-- the second module: a same-named local with a DIFFERENT record
-- shape (the pre-F0 one-binding shape-collision class) and a
-- same-named same-valued int local (an independent binding)
local T = { label = "tok2" }
local c = 1
tagged = T.label
counter = c
"#;

const NAMESP_MAIN: &str = r#"-- the using chunk's own T must not collide with the modules'
local T = { tag = "main" }
local ns = require("./namesp")
local ns2 = require("./namesp2")
print(T.tag)
print(ns.combined)
print(ns.tagged)
print(ns.fact5)
print(ns.counter)
print(ns2.counter)
print(ns2.tagged)
print(ns.xval)
print(ns.L_x)
print(ns.shadow_param("param"))
print(ns.shadow_block())
print(ns.shadow_loop())
print(ns.S)
"#;

const NAMESP_EXPECTED: &str = "\
main
tok/aux
tok
120
2
1
tok2
local-x
export-L_x
param
inner12
12
outer
";

#[test]
fn module_local_namespacing_three_tiers() {
    let dir = Dir::new("namesp");
    dir.write("namesp.ir", NAMESP_IR);
    dir.write("namesp2.ir", NAMESP2_IR);
    dir.write("main.ir", NAMESP_MAIN);
    let expected = NAMESP_EXPECTED;
    let tree = run_tree(dir.path(), "main.ir");
    let mir = run_mir(dir.path(), "main.ir");
    let native = run_native(dir.path(), "main.ir");
    for (tier, out) in [("tree", &tree), ("mir", &mir), ("native", &native)] {
        assert_eq!(out.code, 0, "{tier} failed:\n{}{}", out.stdout, out.stderr);
        assert_eq!(out.stdout, expected, "{tier} output mismatch");
        assert!(out.stderr.is_empty(), "{tier} stderr: {}", out.stderr);
    }
}
