//! Tooling tests (Phase 8): `ir fmt` and `ir repl`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn tmp_copy(name: &str, src: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("irr_fmt_{}_{name}", std::process::id()));
    std::fs::write(&p, src).unwrap();
    p
}

#[test]
fn fmt_is_idempotent_and_preserves_semantics() {
    let ugly = "function   double(x)\n    return x*2\nend\nlocal  ns={1,2,3}\nlocal d=table.map(ns,double)\nprint(#d)\n";
    let p = tmp_copy("idem.ir", ugly);
    // first pass reformats
    let out1 = Command::new(ir_binary()).args(["fmt", p.to_str().unwrap()]).output().unwrap();
    assert!(out1.status.success(), "fmt pass 1 failed: {}", String::from_utf8_lossy(&out1.stderr));
    let once = std::fs::read_to_string(&p).unwrap();
    // second pass is a no-op
    let out2 = Command::new(ir_binary()).args(["fmt", p.to_str().unwrap()]).output().unwrap();
    assert!(out2.status.success());
    let twice = std::fs::read_to_string(&p).unwrap();
    assert_eq!(once, twice, "fmt is not idempotent:\n{once}\n---\n{twice}");
    // `local function` decls are preserved (not rewritten to `local x = function`)
    assert!(once.contains("function double(x)"), "fn decl lost:\n{once}");
    // formatted source still runs and gives the same result as the original
    let r = Command::new(ir_binary()).args(["run", p.to_str().unwrap()]).output().unwrap();
    assert!(r.status.success(), "formatted source fails to run: {}", String::from_utf8_lossy(&r.stderr));
    assert_eq!(String::from_utf8_lossy(&r.stdout), "3\n");
}

#[test]
fn fmt_check_mode_flags_unformatted() {
    let p = tmp_copy("check.ir", "local   x=1\nprint( x )\n");
    // check mode: unformatted -> failure, file untouched
    let before = std::fs::read_to_string(&p).unwrap();
    let out = Command::new(ir_binary())
        .args(["fmt", p.to_str().unwrap()])
        .env("IRR_FMT_CHECK", "1")
        .output()
        .unwrap();
    assert!(!out.status.success(), "check mode must fail on unformatted input");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), before, "check mode must not write");
    // format, then check passes
    let _ = Command::new(ir_binary()).args(["fmt", p.to_str().unwrap()]).output().unwrap().status.success();
    let out = Command::new(ir_binary())
        .args(["fmt", p.to_str().unwrap()])
        .env("IRR_FMT_CHECK", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "check mode must pass after formatting");
}

#[test]
fn repl_runs_lines_and_keeps_state() {
    let mut child = Command::new(ir_binary())
        .arg("repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn repl");
    use std::io::Write;
    child.stdin.as_mut().unwrap().write_all(b"local x = 21\nx * 2\nexit\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "repl exited with error");
    assert!(text.contains("42"), "repl did not evaluate `x * 2` (got: {text})");
}

#[test]
fn repl_reports_errors_without_dying() {
    let mut child = Command::new(ir_binary())
        .arg("repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn repl");
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"print(undefined_thing)\nprint(1 + 1)\nexit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "repl crashed on a bad line");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("2"), "repl died after an error line (got: {text})");
    let _ = Path::new("/dev/null");
}
