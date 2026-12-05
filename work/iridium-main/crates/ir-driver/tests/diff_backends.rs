//! Differential testing (Phase 4): every run-pass UI case and every
//! example runs on BOTH backends (tree-walker and MIR interpreter);
//! stdout, exit code, and panic code must match exactly. This is the
//! contract that makes the MIR lowering trustworthy — any divergence
//! is a bug in one of the two tiers.

use std::path::{Path, PathBuf};

fn ir_binary() -> PathBuf {
    // The bin's own path is exposed by cargo for integration tests.
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn run_backend(src: &Path, mir: bool) -> (String, i32) {
    let out = std::process::Command::new(ir_binary())
        .arg("run")
        .arg(src)
        .arg(if mir { "--backend=mir" } else { "--backend=tree" })
        .env("NO_COLOR", "1")
        .output()
        .expect("run ir");
    let code = out.status.code().unwrap_or(-1);
    // compare stdout AND the first line of stderr (panic vs clean)
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    // normalize source paths in diagnostics (same file both runs, so
    // they cancel; keep them)
    (format!("{stdout}\n--stderr--\n{stderr}"), code)
}

fn check_pair(src: &Path) {
    let (tree, tcode) = run_backend(src, false);
    let (mir, mcode) = run_backend(src, true);
    assert_eq!(
        tcode, mcode,
        "exit codes differ for {}: tree={tcode} mir={mcode}",
        src.display()
    );
    assert_eq!(
        tree, mir,
        "output differs for {}:\n--- tree ---\n{tree}\n--- mir ---\n{mir}",
        src.display()
    );
}

fn collect(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "ir").unwrap_or(false) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn diff_ui_run_pass() {
    for src in collect(Path::new("tests/ui/run-pass")) {
        check_pair(&src);
    }
}

#[test]
fn diff_ui_panics() {
    for src in collect(Path::new("tests/ui/panics")) {
        check_pair(&src);
    }
}

#[test]
fn diff_examples() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    for src in collect(&base) {
        check_pair(&src);
    }
}

#[test]
fn diff_ui_modules() {
    // Phase 8 regression net: module exports are chunk globals; the
    // MIR tier reads them through Place::Global (function bodies) —
    // tree and MIR must agree byte-for-byte.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/modules");
    let cases = collect(&base);
    assert!(!cases.is_empty(), "no module UI cases found");
    for src in cases {
        check_pair(&src);
    }
}
