//! UI snapshot tests (rustc's tests/ui model).
//!
//! Each case is `tests/ui/<name>/<name>.ir` plus expectations:
//! - `<name>.stderr`  — expected rendered diagnostics (compile-fail)
//! - `<name>.out`     — expected stdout of `ir run` (run-pass), first
//!                      line may be `// exit: N` (default 0; 101 for
//!                      runtime panics, whose rendered panic is
//!                      checked against `.stderr` too).
//!
//! Set `IRR_UI_BLESS=1` to (re)generate the expectation files.
//!
//! Cases live in subdirectories: `compile-fail/`, `run-pass/`,
//! `panics/`, `memory/` (one memory bug per file, phase-tagged).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = crates/ir-driver -> repo root is 2 up
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for _ in 0..2 {
        p.pop();
    }
    p
}

fn ir_binary() -> PathBuf {
    // Cargo points this at the exact binary built for the profile and
    // target under test (including `--target <triple>` and `.exe`).
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

struct Case {
    name: String,
    src: PathBuf,
}

fn collect_cases(dir: &str) -> Vec<Case> {
    let root = repo_root().join("crates/ir-driver/tests/ui").join(dir);
    if !root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&root).expect("read ui dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("ir") {
            let name = path.file_stem().unwrap().to_string_lossy().to_string();
            out.push(Case { name: format!("{dir}/{name}"), src: path });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn bless() -> bool {
    std::env::var_os("IRR_UI_BLESS").is_some()
}

fn norm(s: &str) -> String {
    // Normalize paths so snapshots are machine-independent. The source
    // paths in `-->` lines are printed exactly as passed to the CLI,
    // so strip the repo-root prefix (and any home-dir prefix as a
    // fallback for symlinked checkouts).
    //
    // Snapshots are stored with LF and `/` separators, but a Windows
    // checkout may hand us CRLF and the CLI prints `\`-joined paths,
    // so normalize both before comparing.
    let s = s.replace("\r\n", "\n").replace('\\', "/");
    let root = repo_root().to_string_lossy().replace('\\', "/");
    let bin = ir_binary().to_string_lossy().replace('\\', "/");
    let mut out = s.replace(&bin, "<ir>");
    out = out.replace(&format!("{root}/"), "");
    if let Some(home) = std::env::var_os("HOME") {
        let home = home.to_string_lossy().replace('\\', "/");
        out = out.replace(&format!("{home}/"), "");
    }
    out
}

fn run_case(case: &Case, mode: &str) {
    let bin = ir_binary();
    let output = Command::new(&bin)
        .arg(mode)
        .arg(&case.src)
        .env_remove("IRR_UI_BLESS")
        .output()
        .expect("run ir");

    let stdout = norm(&String::from_utf8_lossy(&output.stdout));
    let stderr = norm(&String::from_utf8_lossy(&output.stderr));
    let code = output.status.code().unwrap_or(-1);

    // --- stderr snapshot ---
    let stderr_path = case.src.with_extension("stderr");
    if bless() {
        if !stderr.trim().is_empty() || stderr_path.exists() {
            fs::write(&stderr_path, &stderr).unwrap();
        }
        if mode == "run" {
            let out_path = case.src.with_extension("out");
            let body = if stdout.trim().is_empty() {
                format!("// exit: {code}\n")
            } else {
                format!("// exit: {code}\n{stdout}")
            };
            fs::write(&out_path, body).unwrap();
        }
        return;
    }

    // --- verify stderr ---
    if stderr_path.exists() {
        let expected = norm(&fs::read_to_string(&stderr_path).unwrap());
        assert_eq!(
            stderr.trim_end(),
            expected.trim_end(),
            "stderr mismatch for {} (bless with IRR_UI_BLESS=1)",
            case.name
        );
    } else {
        assert!(
            stderr.trim().is_empty(),
            "{}: unexpected diagnostics:\n{stderr}",
            case.name
        );
    }

    // --- verify run output ---
    if mode == "run" {
        let out_path = case.src.with_extension("out");
        let expected_code;
        let expected_out;
        if out_path.exists() {
            let raw = fs::read_to_string(&out_path).unwrap();
            let mut lines = raw.lines();
            let first = lines.next().unwrap_or("");
            if let Some(c) = first.strip_prefix("// exit: ") {
                expected_code = c.trim().parse::<i32>().unwrap_or(0);
                expected_out = lines.collect::<Vec<_>>().join("\n");
            } else {
                expected_code = 0;
                expected_out = raw.trim_end().to_string();
            }
        } else {
            expected_code = 0;
            expected_out = String::new();
        }
        assert_eq!(code, expected_code, "{}: exit code mismatch", case.name);
        assert_eq!(
            stdout.trim_end(),
            expected_out.trim_end(),
            "{}: stdout mismatch (bless with IRR_UI_BLESS=1)",
            case.name
        );
    }
}

fn run_dir(dir: &str, mode: &str) {
    let cases = collect_cases(dir);
    assert!(
        !cases.is_empty(),
        "no UI cases found in tests/ui/{dir} — did the corpus get deleted?"
    );
    for case in &cases {
        run_case(case, mode);
    }
    eprintln!("ui/{dir}: {} cases ok", cases.len());
}

#[test]
fn ui_compile_fail() {
    run_dir("compile-fail", "check");
}

#[test]
fn ui_run_pass() {
    run_dir("run-pass", "run");
}

#[test]
fn ui_panics() {
    run_dir("panics", "run");
}

#[test]
fn ui_memory() {
    run_dir("memory", "check");
}

/// Module cases run like run-pass (stdout checked against `.out`,
/// first line `// exit: N`) — the only place where a module program's
/// observable load-time behavior (e.g. SPEC §9 memoization: a module
/// top level runs exactly once, diamond dependencies share one
/// instance) is pinned by an expectation file rather than only
/// cross-tier agreement.
#[test]
fn ui_modules() {
    run_dir("modules", "run");
}
