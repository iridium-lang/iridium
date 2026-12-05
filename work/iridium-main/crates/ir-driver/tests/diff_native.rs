//! Native differential testing (Phase 5): every UI run-pass/panics
//! case and example compiles with `ir build` (debug profile, leak
//! tracking ON) and must produce byte-identical stdout and exit code
//! to the interpreter (`ir run`).
//!
//! stderr comparison: native runtime diagnostics use the same
//! renderer; file paths in the compiled binary read "main.ir" (the
//! embedded source name) while the interpreter uses the real temp
//! path — so stderr is compared modulo the file-name line.

use std::path::{Path, PathBuf};

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn run_interp(src: &Path) -> (String, String, i32) {
    let out = std::process::Command::new(ir_binary())
        .args(["run", src.to_str().unwrap()])
        .env("NO_COLOR", "1")
        .output()
        .expect("run ir");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn run_native(src: &Path) -> (String, String, i32) {
    // absolute output path: `ir build` writes the .o and exe next to
    // the output name — pin to the temp dir so the harness cwd
    // doesn't matter.
    // unique per-process (three #[test]s run in parallel threads and
    // same-stem files across directories would collide).
    // `.exe` suffix on Windows: the OS needs it to spawn the file.
    let exe_name = if cfg!(windows) {
        format!(
            "irr_nd_{}_{}.exe",
            std::process::id(),
            src.file_stem().unwrap().to_string_lossy()
        )
    } else {
        format!(
            "irr_nd_{}_{}",
            std::process::id(),
            src.file_stem().unwrap().to_string_lossy()
        )
    };
    let exe = std::env::temp_dir().join(exe_name);
    let out = std::process::Command::new(ir_binary())
        .args([
            "build",
            src.to_str().unwrap(),
            &format!("--out={}", exe.display()),
        ])
        .output()
        .expect("ir build");
    // The build step's diagnostics are the native tier's
    // "compile-time" output; the program's are its "runtime" output.
    // Concatenate so the comparison covers whichever point detects an
    // error (e.g. `10 / c` with c a tracked zero: interp flags it at
    // compile time, native at run time — both must produce the same
    // rendered diagnostic text).
    let build_err = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        eprintln!(
            "[harness] ir build failed for {} (exit {:?}):\n{}\nstdout: {}",
            src.display(),
            out.status.code(),
            build_err,
            String::from_utf8_lossy(&out.stdout)
        );
        return (String::new(), build_err, out.status.code().unwrap_or(-2));
    }
    let run = std::process::Command::new(&exe)
        .env("NO_COLOR", "1")
        .output()
        .expect("run native prog");
    let _ = std::fs::remove_file(&exe);
    // the object is `<exe name>.o` (build() appends .o to the full name)
    let _ = std::fs::remove_file({
        let mut o = exe.clone().into_os_string();
        o.push(".o");
        std::path::PathBuf::from(o)
    });
    let stderr = if build_err.trim().is_empty() {
        String::from_utf8_lossy(&run.stderr).to_string()
    } else {
        format!(
            "{build_err}{}",
            String::from_utf8_lossy(&run.stderr)
        )
    };
    (
        String::from_utf8_lossy(&run.stdout).to_string(),
        stderr,
        run.status.code().unwrap_or(-1),
    )
}

/// Normalize a rendered diagnostic: strip the `--> path:line:col`
/// path (native embeds "main.ir", interp uses a temp path).
fn norm_stderr(s: &str) -> String {
    s.lines()
        .filter(|l| {
            let t = l.trim_start();
            // the file path differs (native embeds "main.ir")
            !t.starts_with("--> ")
                // interp-only compile-failure summary
                && !t.starts_with("error: could not compile")
        })
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn check_case(src: &Path) {
    let (o_i, e_i, c_i) = run_interp(src);
    let (o_n, e_n, c_n) = run_native(src);
    if std::env::var_os("IRR_DIFF_DEBUG").is_some() {
        eprintln!(
            "[dbg] {}:\n  interp: code={} out={:?} err={:?}\n  native: code={} out={:?} err={:?}",
            src.display(), c_i, o_i, e_i, c_n, o_n, e_n
        );
    }
    assert_eq!(
        c_i, c_n,
        "exit codes differ for {}: interp={} native={}",
        src.display(),
        c_i, c_n
    );
    assert_eq!(
        o_i, o_n,
        "stdout differs for {}:\n--interp--\n{o_i}\n--native--\n{o_n}",
        src.display()
    );
    assert_eq!(
        norm_stderr(&e_i),
        norm_stderr(&e_n),
        "stderr differs (modulo path) for {}:\n--interp--\n{e_i}\n--native--\n{e_n}",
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
fn native_matches_interpreter_run_pass() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/run-pass");
    let mut checked = 0;
    let mut skipped = Vec::new();
    for src in collect(&root) {
        let text = std::fs::read_to_string(&src).unwrap();
        if text.contains("-- skip-native") {
            skipped.push(src.file_name().unwrap().to_string_lossy().to_string());
            continue;
        }
        check_case(&src);
        checked += 1;
    }
    eprintln!("run-pass native-diff: {checked} checked, {} skipped", skipped.len());
}

#[test]
fn native_matches_interpreter_panics() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/panics");
    let mut checked = 0;
    let mut skipped = Vec::new();
    for src in collect(&root) {
        let text = std::fs::read_to_string(&src).unwrap();
        if text.contains("-- skip-native") {
            skipped.push(src.file_name().unwrap().to_string_lossy().to_string());
            continue;
        }
        // recursion-too-deep diverges by design: the MIR interp has a
        // different frame budget note (documented Phase 4). Skip until
        // the depth note matches byte-for-byte.
        if src.file_name().unwrap().to_string_lossy().contains("recursion") {
            skipped.push(src.file_name().unwrap().to_string_lossy().to_string());
            continue;
        }
        check_case(&src);
        checked += 1;
    }
    eprintln!("panics native-diff: {checked} checked, {} skipped", skipped.len());
}

#[test]
fn native_matches_interpreter_examples() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut checked = 0;
    let mut skipped = Vec::new();
    for src in collect(&root) {
        let text = std::fs::read_to_string(&src).unwrap();
        if text.contains("-- skip-native") {
            skipped.push(src.file_name().unwrap().to_string_lossy().to_string());
            continue;
        }
        check_case(&src);
        checked += 1;
    }
    eprintln!("examples native-diff: {checked} checked, {} skipped", skipped.len());
}

#[test]
fn native_matches_interpreter_modules() {
    // Phase 8: modules go through the global store on the MIR/native
    // paths (`Place::Global`) — this is the regression net for the
    // slot-aliasing bug fixed in Phase 8 (exported globals read the
    // wrong slot in function bodies).
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/modules");
    let mut checked = 0;
    for src in collect(&root) {
        check_case(&src);
        checked += 1;
    }
    assert!(checked > 0, "no module UI cases found");
    eprintln!("modules native-diff: {checked} checked");
}
