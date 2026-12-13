//! Stage 5 (slice 5f) — the bootstrap: stage1 -> stage2 -> stage3,
//! the fixpoint. Stage 5 COMPLETE.
//!
//! The whole point of the C backend: after ONE Rust-built stage, the
//! compiler compiles ITSELF through its own C pipeline, and the
//! result must be a fixpoint — the same compiler, byte for byte, no
//! matter which tier compiled the compiler.
//!
//! * **stage1** = `ir build` (Rust, Cranelift) of cgen-driver.ir over
//!   compiler/*.ir — the one Rust binary in the loop, built once. It
//!   is exactly the driver stage5c's gauntlet already validated
//!   against all four tiers on the whole corpus.
//! * **stage2** = stage1's `irc build cgen-driver.ir`: D1 runs the
//!   whole self-hosted front end on the compiler's own source and
//!   cgen.ir emits `stage2-driver.c`; cc links it into D2 — the
//!   compiler compiled by the compiler, no Cranelift anywhere in the
//!   loop, the produced binary runs on rt/runtime.c alone.
//! * **stage3** = stage2's `irc build cgen-driver.ir` again: D2 emits
//!   `stage3-driver.c`, cc links D3.
//!
//! Acceptance (the plan's 5f criteria, as harness pins):
//!
//! * **the fixpoint**: stage2.c and stage3.c are byte-identical —
//!   the emitted C is a pure function of the source, so an emitter
//!   compiled by Cranelift (D1) and the same emitter compiled by cc
//!   (D2) must agree exactly. The first-divergence line is reported
//!   in the failure message. This is the plan's "stage2's and
//!   stage3's emitted C are byte-identical".
//! * **wrapper fidelity + stage3 re-checks the compiler source
//!   clean**: D3 invoked DIRECTLY (the documented `cgen-driver FILE`
//!   interface, same cwd, same argument irc passed) emits exactly
//!   stage3.c — proving the .c irc wrote is the driver's own stdout,
//!   uncorrupted; and the farthest bootstrapped compiler re-checks
//!   the whole 16k-line module graph clean (the driver only emits
//!   after a fully clean front end, so exit 0 IS the clean check).
//! * **the big C is warning-clean**: one cc -Wall -Wextra -Werror
//!   -pedantic -O1 pass over the compiler's own C — the first
//!   strict-flags compile of the full-size emission (the layer
//!   corpus pins -Werror only on small programs).
//! * **corpus agreement**: every l1-l5 case is emitted by D1, D2 and
//!   D3 directly — three byte-identical texts (the fixpoint
//!   generalized off the compiler's own source) — then D3's text is
//!   compiled and run through the four-way differential against the
//!   tree and native oracles (the 5c walk rule: the C tier's contract
//!   is the Rust native tier, strict; the interpreter joins only
//!   when it already agrees with native).
//! * **the timing report**: per-stage wall times, C bytes/lines,
//!   binary sizes — printed to the test's stderr (`-- --nocapture`
//!   or the CI log), the Stage 4 reporting habit.
//!
//! The ungated leg is the bootstrap plus the layer corpus;
//! the whole UI walk (run-pass, panics, memory, both module trees,
//! the examples) rides behind STAGE5_FULL=1 like every full-mode leg
//! before it. The layout is the documented milestone shape
//! throughout (irc, cgen-driver and rt/ side by side, no env
//! overrides — the exe-dir lookups are part of what gets pinned),
//! and every stage's emission runs from the SAME home with the SAME
//! argument, so the only variable across stages is the driver binary
//! itself.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Instant;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn irc_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_irc"))
}

fn repo_root() -> PathBuf {
    // crates/ir-driver/tests/stage5f.rs -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

// ---------------------------------------------------------------------------
// process plumbing
// ---------------------------------------------------------------------------

struct Out {
    stdout: String,
    stderr: String,
    code: i32,
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Spawn with the harness's hermeticity: NO_COLOR pinned, the bless
/// override removed, and every `irc` env override (IRC_CGEN, IRC_RT,
/// IRR_CC, …) stripped so the exe-dir lookups are what run — the l6
/// discipline.
fn spawn(cmd: &mut Command) -> Out {
    let out = cmd
        .env_remove("IRR_UI_BLESS")
        .env_remove("IRC_CGEN")
        .env_remove("IRC_RT")
        .env_remove("IRR_CC")
        .env_remove("IRR_CFLAGS")
        .env_remove("IRC_FRONTEND")
        .env_remove("IRC_FRONTEND_TIER")
        .env_remove("IRC_IR")
        .env("NO_COLOR", "1")
        .output()
        .expect("spawn");
    Out {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    }
}

/// Normalize a rendered diagnostic: the compiled binary (and the Rust
/// native tier) embed the source as "main.ir", the interpreter tiers
/// use the real path — the `--> path:line:col` line is stripped on
/// every leg, like diff_native.rs.
fn norm_stderr(s: &str) -> String {
    s.lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.starts_with("--> ") && !t.starts_with("error: could not compile")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Run one driver binary directly on `file` (the documented
/// `cgen-driver FILE` interface), the way `irc` invokes it: the
/// raised depth budget, diagnostics uncolored.
fn emit_direct(driver: &Path, file: &Path, cwd: &Path) -> Out {
    spawn(
        Command::new(driver)
            .arg(file)
            .env("IRR_MAX_DEPTH", "16384")
            .current_dir(cwd),
    )
}

fn run_prog(exe: &Path, cwd: &Path) -> Out {
    spawn(Command::new(exe).current_dir(cwd))
}

/// cc an emitted translation unit into `exe` under the gauntlet's
/// strict flags. The scratch .c is named after the exe (unique per
/// case, so parallel legs never share one) and kept on failure for
/// inspection — under the CI artifact glob (`*.c.gen`). Its `.gen`
/// suffix is why the cc line spells the language out: cc picks a
/// file's language from its extension and hands unrecognized ones
/// to the LINKER as objects, where ld dies parsing C text as a
/// linker script (CI run 2's failure, on this leg's first case).
/// `-x c` claims the file for C; `-x none` restores extension
/// detection for the runtime that follows.
fn compile_c(c_text: &str, exe: &Path) -> Result<(), String> {
    let src = exe.with_extension("c.gen");
    std::fs::write(&src, c_text).unwrap();
    let out = Command::new("cc")
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-pedantic")
        .arg("-O1")
        .arg("-I")
        .arg(repo_root().join("rt"))
        .arg("-x")
        .arg("c")
        .arg(&src)
        .arg("-x")
        .arg("none")
        .arg(repo_root().join("rt/runtime.c"))
        .arg("-lm")
        .arg("-lpthread")
        .arg("-o")
        .arg(exe)
        .env_remove("IRR_UI_BLESS")
        .output()
        .map_err(|e| format!("cannot run cc: {e}"))?;
    if out.status.success() {
        let _ = std::fs::remove_file(&src);
        return Ok(());
    }
    let _ = std::fs::remove_file(exe);
    Err(format!(
        "cc failed (the C was kept at {}):\n{}",
        src.display(),
        String::from_utf8_lossy(&out.stderr)
    ))
}

fn full() -> bool {
    std::env::var("STAGE5_FULL").map(|v| v == "1").unwrap_or(false)
}

// ---------------------------------------------------------------------------
// the milestone home: compiler/ + cgen-driver.ir + corpus/ + rt/ + irc
// ---------------------------------------------------------------------------

/// Build the scratch home (no driver yet — stage1 builds it). Mirrors
/// stage5c's CgenHome layout so the driver's requires and the wrapper's
/// exe-dir lookups resolve exactly as documented.
fn make_home() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("irr_stage5f_home_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("compiler")).unwrap();
    std::fs::create_dir_all(dir.join("corpus")).unwrap();

    // compiler/*.ir — the self-hosted compiler's own source
    let mut names: Vec<String> = std::fs::read_dir(repo_root().join("compiler"))
        .expect("compiler/ dir")
        .filter_map(|e| {
            let p = e.ok()?.path();
            if p.extension().and_then(|e| e.to_str()) == Some("ir") {
                Some(p.file_name().unwrap().to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no compiler/*.ir modules found");
    for n in &names {
        let body = std::fs::read_to_string(repo_root().join("compiler").join(n)).unwrap();
        std::fs::write(dir.join("compiler").join(n), body).unwrap();
    }

    // the driver
    std::fs::write(
        dir.join("cgen-driver.ir"),
        std::fs::read_to_string(
            repo_root()
                .join("crates/ir-driver/tests/selfhost/cgen-driver.ir"),
        )
        .unwrap(),
    )
    .unwrap();

    // the layer corpus (l1-* .. l5-* plus their require targets)
    for entry in std::fs::read_dir(repo_root().join("crates/ir-driver/tests/cgen"))
        .expect("tests/cgen dir")
        .filter_map(|e| Some(e.ok()?.path()))
    {
        if entry.extension().and_then(|e| e.to_str()) == Some("ir") {
            let name = entry.file_name().unwrap().to_string_lossy().into_owned();
            let body = std::fs::read_to_string(&entry).unwrap();
            std::fs::write(dir.join("corpus").join(name), body).unwrap();
        }
    }

    // rt/ — the C runtime, at the documented lookup spot
    let rt = dir.join("rt");
    std::fs::create_dir_all(&rt).unwrap();
    for f in ["runtime.c", "runtime.h"] {
        std::fs::copy(repo_root().join("rt").join(f), rt.join(f)).unwrap();
    }

    // the wrapper
    std::fs::copy(irc_binary(), dir.join("irc")).unwrap();

    dir
}

/// The l1-l5 layer corpus, sorted (the same cases the 5c gauntlet
/// runs; every case checks clean).
fn l_cases(home: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(home.join("corpus"))
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            p.extension().and_then(|e| e.to_str()) == Some("ir")
                && (n.starts_with("l1-")
                    || n.starts_with("l2-")
                    || n.starts_with("l3-")
                    || n.starts_with("l4-")
                    || n.starts_with("l5-")
                    || n.starts_with("l6-"))
        })
        .collect();
    v.sort();
    assert!(!v.is_empty(), "no l1-*/l5-*/l6-* corpus cases found");
    v
}

fn collect_ir(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ir"))
        .collect();
    v.sort();
    v
}

// ---------------------------------------------------------------------------
// the driver slot
// ---------------------------------------------------------------------------

/// Locate a built executable: the bare name, else the `.exe` variant
/// (Windows appends it at build time).
fn exe_exists(p: &Path) -> Option<PathBuf> {
    if p.is_file() {
        return Some(p.to_path_buf());
    }
    let e = p.with_extension("exe");
    if e.is_file() {
        return Some(e);
    }
    None
}

/// Install `stem`'s build into the documented driver slot
/// (`cgen-driver` next to the irc binary — the exe-dir lookup target),
/// clearing any stale variant first. A same-file install (stage1's
/// `ir build` already wrote the slot) is a no-op. Returns the build's
/// OWN stable path, not the slot: every install overwrites the slot,
/// so by corpus time it holds only the latest driver — the per-stage
/// stems are what later legs must invoke, or the "three-driver"
/// parity would quietly compare the final binary with itself.
fn install_driver(home: &Path, stem: &str) -> PathBuf {
    let src = exe_exists(&home.join(stem))
        .unwrap_or_else(|| panic!("the built driver `{stem}` is missing"));
    let bare = home.join("cgen-driver");
    let exe = home.join("cgen-driver.exe");
    let dst = if src.extension().and_then(|e| e.to_str()) == Some("exe") {
        exe.clone()
    } else {
        bare.clone()
    };
    if src == dst {
        // already at the slot; just make sure no sibling variant lingers
        let other = if dst == bare { &exe } else { &bare };
        let _ = std::fs::remove_file(other);
        return src;
    }
    let _ = std::fs::remove_file(&bare);
    let _ = std::fs::remove_file(&exe);
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("install {}: {e}", src.display()));
    src
}

// ---------------------------------------------------------------------------
// the bootstrap: stage1 -> stage2 -> stage3
// ---------------------------------------------------------------------------

struct Fix {
    home: PathBuf,
    /// stage1: the Rust (Cranelift) build — the reference driver.
    d1: PathBuf,
    /// stage2: compiled by D1 through the C pipeline (cc).
    d2: PathBuf,
    /// stage3: compiled by D2 through the C pipeline (cc).
    d3: PathBuf,
}

static FIX: OnceLock<Fix> = OnceLock::new();

fn fix() -> &'static Fix {
    FIX.get_or_init(|| run_bootstrap(&make_home()))
}

/// The first line at which two texts diverge (1-based), for the
/// fixpoint's failure message.
fn first_divergence(a: &str, b: &str) -> Option<(usize, String, String)> {
    if a == b {
        return None;
    }
    let la: Vec<&str> = a.lines().collect();
    let lb: Vec<&str> = b.lines().collect();
    let mut i = 0;
    while i < la.len().min(lb.len()) && la[i] == lb[i] {
        i += 1;
    }
    Some((
        i + 1,
        la.get(i).unwrap_or(&"<eof>").to_string(),
        lb.get(i).unwrap_or(&"<eof>").to_string(),
    ))
}

fn read_c(path: &Path, stage: &str) -> String {
    let t = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{stage}: cannot read {}: {e}", path.display()));
    assert!(!t.is_empty(), "{stage}: {} is empty", path.display());
    t
}

/// Shape and size sanity on the compiler's own C: a real translation
/// unit of the whole 16k-line graph, not a stub.
fn sanity_c(text: &str, stage: &str) {
    assert!(text.contains("irr_main"), "{stage}: no irr_main in the emitted C");
    assert!(text.contains("IRR_SRC"), "{stage}: no IRR_SRC (the embedded source) in the emitted C");
    assert!(
        text.len() > 100_000,
        "{stage}: the compiler's own C is implausibly small ({} bytes)",
        text.len()
    );
    assert!(
        text.lines().count() > 1_000,
        "{stage}: the compiler's own C is implausibly short ({} lines)",
        text.lines().count()
    );
}

/// One cc pass of the compiler's own C under the strict flags — the
/// first -Werror compile of the full-size emission.
fn cc_strict(home: &Path, c_path: &Path) {
    let obj = home.join("stage5f_strict.o");
    let out = Command::new("cc")
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-pedantic")
        .arg("-O1")
        .arg("-I")
        .arg(repo_root().join("rt"))
        .arg(c_path)
        .arg("-c")
        .arg("-o")
        .arg(&obj)
        .env_remove("IRR_UI_BLESS")
        .output()
        .expect("cannot run cc");
    assert!(
        out.status.success(),
        "the compiler's own C is not warning-clean under -Wall -Wextra -Werror -pedantic:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_file(&obj);
}

fn run_bootstrap(home: &Path) -> Fix {
    let irc = home.join("irc");

    // -- stage1: the one Rust-built driver (Cranelift) -------------
    // (its own stem, like the other stages: the slot is overwritten
    // by every install, so each driver keeps a stable path of its own)
    let t1 = Instant::now();
    let s1 = spawn(
        Command::new(ir_binary())
            .args(["build", "cgen-driver.ir", "--out=stage1-driver"])
            .env("IRR_MAX_DEPTH", "16384")
            .current_dir(home),
    );
    assert_eq!(
        s1.code, 0,
        "stage1: ir build of the cgen-driver failed:\n{}{}",
        s1.stdout, s1.stderr
    );
    let d1 = install_driver(home, "stage1-driver");
    let t1 = t1.elapsed().as_secs_f64();

    // -- stage2: D1 emits the compiler's own C; cc links D2 ---------
    let t2 = Instant::now();
    let s2 = spawn(
        Command::new(&irc)
            .arg("build")
            .arg("cgen-driver.ir")
            .arg("--out=stage2-driver")
            .current_dir(home),
    );
    assert_eq!(
        s2.code, 0,
        "stage2: irc build via the stage1 driver failed:\n{}{}",
        s2.stdout, s2.stderr
    );
    assert!(s2.stdout.starts_with("built "), "stage2: no built line: {}", s2.stdout);
    let c2_text = read_c(&home.join("stage2-driver.c"), "stage2");
    sanity_c(&c2_text, "stage2");
    let d2 = install_driver(home, "stage2-driver");
    let t2 = t2.elapsed().as_secs_f64();

    // -- stage3: D2 does it again ----------------------------------
    let t3 = Instant::now();
    let s3 = spawn(
        Command::new(&irc)
            .arg("build")
            .arg("cgen-driver.ir")
            .arg("--out=stage3-driver")
            .current_dir(home),
    );
    assert_eq!(
        s3.code, 0,
        "stage3: irc build via the stage2 driver failed:\n{}{}",
        s3.stdout, s3.stderr
    );
    assert!(s3.stdout.starts_with("built "), "stage3: no built line: {}", s3.stdout);
    let c3_text = read_c(&home.join("stage3-driver.c"), "stage3");
    sanity_c(&c3_text, "stage3");
    let d3 = install_driver(home, "stage3-driver");
    let t3 = t3.elapsed().as_secs_f64();

    // -- the fixpoint ----------------------------------------------
    let div = first_divergence(&c2_text, &c3_text);
    assert_eq!(
        c2_text, c3_text,
        "fixpoint FAILED: stage2.c (emitted by the Cranelift-built D1) differs from \
         stage3.c (emitted by the cc-built D2) — the bootstrap is not a fixpoint{}",
        div.map(|(i, a, b)| {
            format!("\nfirst divergence at line {i}:\n  stage2.c: {a:?}\n  stage3.c: {b:?}")
        })
        .unwrap_or_default()
    );

    // the big C is warning-clean (strict flags, object only)
    let strict = Instant::now();
    cc_strict(home, &home.join("stage2-driver.c"));
    let strict = strict.elapsed().as_secs_f64();

    // wrapper fidelity + stage3 re-checks the compiler source clean:
    // D3 directly, same cwd, the same argument irc passed — must
    // reproduce stage3.c byte for byte
    let direct = emit_direct(&d3, Path::new("cgen-driver.ir"), home);
    assert_eq!(
        direct.code, 0,
        "the stage3 driver failed on the compiler's own source:\n{}",
        direct.stderr
    );
    assert_eq!(
        direct.stdout, c3_text,
        "the stage3 driver's direct emission differs from stage3-driver.c — either \
         irc's wrapper mangled the text it wrote, or D3 is not the same compiler as D2"
    );

    // -- the report -------------------------------------------------
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let lines = c2_text.lines().count();
    eprintln!("stage5f bootstrap report (this machine):");
    eprintln!(
        "  stage1  ir build (Cranelift):          {:6.1}s  -> stage1-driver, {} bytes",
        t1,
        size(&d1)
    );
    eprintln!(
        "  stage2  irc build via D1 (emit + cc):  {:6.1}s  -> stage2.c, {} bytes / {} lines; binary {} bytes",
        t2,
        c2_text.len(),
        lines,
        size(&d2)
    );
    eprintln!(
        "  stage3  irc build via D2 (emit + cc):  {:6.1}s  -> stage3.c == stage2.c (fixpoint); binary {} bytes",
        t3,
        size(&d3)
    );
    eprintln!(
        "  cc -Werror -pedantic of the compiler C: {:.1}s, clean",
        strict
    );
    eprintln!("  fixpoint: stage2.c == stage3.c, {lines} lines / {} bytes", c2_text.len());

    Fix {
        home: home.to_path_buf(),
        d1,
        d2,
        d3,
    }
}

// ---------------------------------------------------------------------------
// the corpus legs
// ---------------------------------------------------------------------------

/// The ungated leg: the layer corpus through all three
/// drivers — byte-identical emission from D1, D2 and D3 (the fixpoint
/// generalized), then D3's text compiled, run, and diffed against the
/// tree and native oracles (the 5c walk rule).
fn corpus_agreement(f: &Fix) {
    let cases = l_cases(&f.home);
    let n = cases.len();
    for case in cases {
        let name = case.file_name().unwrap().to_string_lossy().into_owned();
        let stem = case.file_stem().unwrap().to_string_lossy().into_owned();

        // three-driver emission parity
        let e1 = emit_direct(&f.d1, &case, &f.home);
        let e2 = emit_direct(&f.d2, &case, &f.home);
        let e3 = emit_direct(&f.d3, &case, &f.home);
        assert_eq!(e1.code, 0, "{name}: the stage1 driver rejected the case:\n{}", e1.stderr);
        assert_eq!(e2.code, 0, "{name}: the stage2 driver rejected the case:\n{}", e2.stderr);
        assert_eq!(e3.code, 0, "{name}: the stage3 driver rejected the case:\n{}", e3.stderr);
        assert_eq!(
            e1.stdout, e2.stdout,
            "{name}: stage2's emission differs from stage1's — the fixpoint does not generalize"
        );
        assert_eq!(
            e1.stdout, e3.stdout,
            "{name}: stage3's emission differs from stage1's — the fixpoint does not generalize"
        );

        // the behavioral leg: compile D3's text, run, four-way diff
        let exe = f.home.join(format!("irr_5f_{}_{}", std::process::id(), stem));
        compile_c(&e3.stdout, &exe).unwrap_or_else(|e| panic!("{name}: {e}"));
        let c_run = run_prog(&exe, &f.home);
        let _ = std::fs::remove_file(&exe);

        let o_tree = spawn(
            Command::new(ir_binary())
                .args(["run"])
                .arg(&case)
                .current_dir(&f.home),
        );
        let obin = f.home.join(format!("irr_5f_o_{}_{}", std::process::id(), stem));
        let o_build = spawn(
            Command::new(ir_binary())
                .args(["build"])
                .arg(&case)
                .arg(format!("--out={}", obin.display()))
                .current_dir(&f.home),
        );
        assert_eq!(o_build.code, 0, "{name}: oracle ir build failed:\n{}", o_build.stderr);
        let o_nat = run_prog(&obin, &f.home);
        let _ = std::fs::remove_file(&obin);

        // native is the strict contract (span shapes, leak reports);
        // the interpreter joins PER STREAM, only when it already agrees
        // with native on that stream — the native tier has documented
        // divergences (the depth panic's span is the fn DECL site while
        // the interpreters report the recursion CALL site, and a cycle
        // alive at exit reports IR0620 and exits 101 while the
        // interpreters have no exit-time report) and the C tier follows
        // the native shape every time (see stage5c.rs check_case)
        assert_eq!(
            c_run.code, o_nat.code,
            "{name}: exit differs C({}) vs native({})",
            c_run.code, o_nat.code
        );
        assert_eq!(
            c_run.stdout, o_nat.stdout,
            "{name}: stdout differs C vs native\n--C--\n{}\n--native--\n{}",
            c_run.stdout, o_nat.stdout
        );
        assert_eq!(
            norm_stderr(&c_run.stderr),
            norm_stderr(&o_nat.stderr),
            "{name}: stderr differs C vs native\n--C--\n{}\n--native--\n{}",
            c_run.stderr, o_nat.stderr
        );
        assert_eq!(
            c_run.stdout, o_tree.stdout,
            "{name}: stdout differs C vs tree\n--C--\n{}\n--tree--\n{}",
            c_run.stdout, o_tree.stdout
        );
        if o_tree.code == o_nat.code {
            assert_eq!(c_run.code, o_tree.code, "{name}: exit differs C vs tree");
        }
        if norm_stderr(&o_tree.stderr) == norm_stderr(&o_nat.stderr) {
            assert_eq!(
                norm_stderr(&c_run.stderr),
                norm_stderr(&o_tree.stderr),
                "{name}: stderr differs C vs tree\n--C--\n{}\n--tree--\n{}",
                c_run.stderr, o_tree.stderr
            );
        }
    }
    eprintln!("stage5f corpus agreement: {n} l-cases, three-driver emission parity + the four-way diff");
}

/// One full-walk case through the stage3 driver: emit; a rejected
/// program compares the front end's diagnostics against `ir run`'s
/// (the check-fail pin), a clean one compiles, runs and diffs against
/// the tree and native oracles.
fn walk_case_5f(f: &Fix, src: &Path, tag: &str) {
    let name = src.file_name().unwrap().to_string_lossy().into_owned();
    let stem = src.file_stem().unwrap().to_string_lossy().into_owned();
    let emit = emit_direct(&f.d3, src, &f.home);
    if emit.code != 0 {
        let oracle = spawn(
            Command::new(ir_binary())
                .args(["run"])
                .arg(src)
                .current_dir(&f.home),
        );
        assert_eq!(emit.code, oracle.code, "{tag}/{name}: driver exit differs from ir run");
        assert_eq!(emit.stdout, "", "{tag}/{name}: driver printed stdout on a rejected program");
        assert_eq!(
            norm_stderr(&emit.stderr),
            norm_stderr(&oracle.stderr),
            "{tag}/{name}: check diagnostics differ from ir run's"
        );
        return;
    }
    let exe = f.home.join(format!("irr_5fw_{}_{}", std::process::id(), stem));
    compile_c(&emit.stdout, &exe).unwrap_or_else(|e| panic!("{tag}/{name}: {e}"));
    let c_run = run_prog(&exe, &f.home);
    let _ = std::fs::remove_file(&exe);

    let o_tree = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(src)
            .current_dir(&f.home),
    );
    let obin = f.home.join(format!("irr_5fw_o_{}_{}", std::process::id(), stem));
    let o_build = spawn(
        Command::new(ir_binary())
            .args(["build"])
            .arg(src)
            .arg(format!("--out={}", obin.display()))
            .current_dir(&f.home),
    );
    assert_eq!(o_build.code, 0, "{tag}/{name}: oracle ir build failed:\n{}", o_build.stderr);
    let o_nat = run_prog(&obin, &f.home);
    let _ = std::fs::remove_file(&obin);

    assert_eq!(c_run.code, o_nat.code, "{tag}/{name}: exit differs C({}) vs native({})", c_run.code, o_nat.code);
    assert_eq!(c_run.stdout, o_nat.stdout, "{tag}/{name}: stdout differs C vs native");
    assert_eq!(
        norm_stderr(&c_run.stderr),
        norm_stderr(&o_nat.stderr),
        "{tag}/{name}: stderr differs C vs native\n--C--\n{}\n--native--\n{}",
        c_run.stderr, o_nat.stderr
    );
    assert_eq!(c_run.stdout, o_tree.stdout, "{tag}/{name}: stdout differs C vs tree");
    // the interpreter joins per stream, only when it already agrees
    // with native there (the depth-panic span and the exit-time cycle
    // report are the documented divergences) — stage5c.rs check_case
    if o_tree.code == o_nat.code {
        assert_eq!(c_run.code, o_tree.code, "{tag}/{name}: exit differs C vs tree");
    }
    if norm_stderr(&o_tree.stderr) == norm_stderr(&o_nat.stderr) {
        assert_eq!(
            norm_stderr(&c_run.stderr),
            norm_stderr(&o_tree.stderr),
            "{tag}/{name}: stderr differs C vs tree"
        );
    }
}

// ---------------------------------------------------------------------------
// the tests
// ---------------------------------------------------------------------------

/// The bootstrap: stage1 -> stage2 -> stage3 with the fixpoint, the
/// strict-flags pass, wrapper fidelity, the timing report — then the
/// layer corpus through all three drivers (emission parity +
/// the four-way behavioral diff). Runs in CI on every push.
#[test]
fn bootstrap_fixpoint_and_corpus_agreement() {
    let f = fix();
    corpus_agreement(f);
}

/// The whole UI walk through the stage3 driver (STAGE5_FULL=1):
/// run-pass, panics, memory, both module trees and the examples —
/// the plan's "stage2 and stage3 binaries agree on the whole corpus
/// differential", full size.
#[test]
fn bootstrap_corpus_walk_full() {
    if !full() {
        return;
    }
    let f = fix();
    let ui = repo_root().join("crates/ir-driver/tests/ui");
    let mut n = 0usize;

    for sub in ["run-pass", "panics", "memory"] {
        for src in collect_ir(&ui.join(sub)) {
            walk_case_5f(f, &src, sub);
            n += 1;
        }
    }
    for tree in [ui.join("modules"), repo_root().join("examples/modules")] {
        for src in collect_ir(&tree) {
            walk_case_5f(f, &src, "modules");
            n += 1;
        }
    }
    for src in collect_ir(&repo_root().join("examples")) {
        walk_case_5f(f, &src, "examples");
        n += 1;
    }
    eprintln!("stage5f full walk: {n} cases through the stage3 driver");
}
