//! Stage 5 (slice 5c) — the C backend: compiler/cgen.ir + the
//! cgen-driver + the tier-D differential.
//!
//! The emitter is a consumer of the self-hosted MIR arena that
//! translates compile.rs's lowering decisions arm for arm into C text
//! against rt/runtime.c's irrt_* ABI. Two properties are pinned here:
//!
//! * **Emitter text parity (L1)**: the cgen-driver run through all
//!   three tiers of the .ir implementation (`ir run`, `ir run
//!   --backend=mir`, and the natively built driver) must emit
//!   byte-identical C for every corpus case — the stage4 discipline
//!   applied to the emitter itself.
//!
//! * **Tier-D differential**: the compiled C program (cc -std=c11
//!   -Wall -Wextra -Werror -pedantic against rt/runtime.c) must match
//!   the three Rust tiers (`ir run` tree/MIR + `ir build` native) on
//!   stdout, stderr (modulo the `--> path` line: the compiled binary
//!   embeds "main.ir" like the Rust native tier) and exit code.
//!
//! Plus the 5b mutation discipline, both directions: a patched
//! emitter (the string-constant length off by one) and a patched
//! artifact (one flipped payload byte) must each be CAUGHT by the
//! differential — proving the comparison inspects real bytes, not
//! just exit codes.
//!
//! The corpus is layered (l1-*/l2-* now; later slices add l3-* …
//! cases and widen the walk). L1 covers: constants of every kind
//! (incl. the hex-float bit-exactness battery), string escaping,
//! locals and globals, if/while/repeat control flow, break, and the
//! print-family builtins. L2 covers: the arithmetic fast paths
//! (checked int ops, raw float arithmetic, floor-div/mod sign
//! tables, i64::MIN edges), the checked-arith panic paths through
//! the C renderer (IR0601 overflow, IR0602 divide-by-zero — exact
//! spans and exit 101), all six comparisons (eq/ne without a site
//! argument; string ordering; 1 == 1.0 cross-kind), concat chains,
//! # on strings (code-point lengths), the typed not/neg unaries, and
//! bool-typed and/or short-circuiting. Programs needing later
//! layers hit the loud `cgen: … not implemented in this layer`
//! abort instead of a silent wrong answer.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn repo_root() -> PathBuf {
    // crates/ir-driver/tests/stage5c.rs -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

// ---------------------------------------------------------------------------
// scratch home: compiler/ + cgen-driver.ir + corpus + the native driver
// ---------------------------------------------------------------------------

struct Out {
    stdout: String,
    stderr: String,
    code: i32,
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n")
}

fn spawn(cmd: &mut Command) -> Out {
    let out = cmd
        .env_remove("IRR_UI_BLESS")
        .env("NO_COLOR", "1")
        .output()
        .expect("spawn");
    Out {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    }
}

/// The persistent scratch tree: `compiler/*.ir`, `cgen-driver.ir`,
/// `corpus/*.ir` and the natively built `cgen-native`, laid out side
/// by side like the stage4 milestone home (the driver's requires
/// resolve against its own directory).
struct CgenHome {
    dir: PathBuf,
}

impl CgenHome {
    fn get() -> &'static CgenHome {
        static HOME: OnceLock<CgenHome> = OnceLock::new();
        HOME.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("irr_stage5c_home_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("compiler")).unwrap();
            std::fs::create_dir_all(dir.join("corpus")).unwrap();

            // compiler/*.ir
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

            // the driver + the corpus
            std::fs::write(
                dir.join("cgen-driver.ir"),
                std::fs::read_to_string(
                    repo_root().join("crates/ir-driver/tests/selfhost/cgen-driver.ir"),
                )
                .unwrap(),
            )
            .unwrap();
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

            // the native driver, built once (the front end needs the
            // raised depth budget like irc's native tier)
            let build = spawn(
                Command::new(ir_binary())
                    .args(["build", "cgen-driver.ir", "--out=cgen-native"])
                    .env("IRR_MAX_DEPTH", "16384")
                    .current_dir(&dir),
            );
            assert_eq!(
                build.code, 0,
                "native cgen-driver build failed:\n{}{}",
                build.stdout, build.stderr
            );
            assert!(dir.join("cgen-native").is_file());
            std::mem::forget(dir.clone()); // one home per test-binary process
            CgenHome { dir }
        })
    }

    fn cases(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.dir.join("corpus"))
            .unwrap()
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy().into_owned();
                p.extension().and_then(|e| e.to_str()) == Some("ir")
                    && (n.starts_with("l1-")
                        || n.starts_with("l2-")
                        || n.starts_with("l3-")
                        || n.starts_with("l4-"))
            })
            .collect();
        v.sort();
        assert!(!v.is_empty(), "no l1-*/l2-*/l3-*/l4-* corpus cases found");
        v
    }

    /// The emitter text on one tier. `tier` is "tree" | "mir" |
    /// "native".
    fn emit(&self, tier: &str, case: &Path) -> Out {
        match tier {
            "tree" => spawn(
                Command::new(ir_binary())
                    .args(["run", "cgen-driver.ir", "--max-depth", "16384", "--"])
                    .arg(case)
                    .current_dir(&self.dir),
            ),
            "mir" => spawn(
                Command::new(ir_binary())
                    .args([
                        "run",
                        "cgen-driver.ir",
                        "--backend=mir",
                        "--max-depth",
                        "16384",
                        "--",
                    ])
                    .arg(case)
                    .current_dir(&self.dir),
            ),
            _ => spawn(
                Command::new("./cgen-native")
                    .env("IRR_MAX_DEPTH", "16384")
                    .arg(case)
                    .current_dir(&self.dir),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// the differential core
// ---------------------------------------------------------------------------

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

fn compile_c(c_text: &str, exe: &Path, extra: &[&str]) -> Result<(), String> {
    let dir = exe.parent().unwrap();
    let src = dir.join("gen.c");
    std::fs::write(&src, c_text).unwrap();
    let out = Command::new("cc")
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-pedantic")
        .arg("-O1")
        .args(extra)
        .arg("-I")
        .arg(repo_root().join("rt"))
        .arg(&src)
        .arg(repo_root().join("rt/runtime.c"))
        .arg("-lm")
        .arg("-lpthread")
        .arg("-o")
        .arg(exe)
        .env_remove("IRR_UI_BLESS")
        .output()
        .map_err(|e| format!("cannot run cc: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "cc failed for {}:\n{}",
        exe.display(),
        String::from_utf8_lossy(&out.stderr)
    ))
}

fn run_prog(exe: &Path, cwd: &Path) -> Out {
    spawn(Command::new(exe).current_dir(cwd))
}

/// One case through the whole L1 gauntlet: three-tier emitter text
/// parity, -Werror compile, and the four-way behavioral diff.
fn check_case(home: &CgenHome, case: &Path, tag: &str) {
    let name = case.file_name().unwrap().to_string_lossy().into_owned();

    // 1. emitter text parity across the three tiers
    let t_tree = home.emit("tree", case);
    let t_mir = home.emit("mir", case);
    let t_nat = home.emit("native", case);
    assert_eq!(t_tree.code, 0, "{name}/{tag}: tree-tier driver failed:\n{}", t_tree.stderr);
    assert_eq!(t_mir.code, 0, "{name}/{tag}: mir-tier driver failed:\n{}", t_mir.stderr);
    assert_eq!(t_nat.code, 0, "{name}/{tag}: native driver failed:\n{}", t_nat.stderr);
    assert!(
        !t_tree.stdout.is_empty(),
        "{name}/{tag}: the driver emitted no C text"
    );
    assert_eq!(
        t_tree.stdout, t_mir.stdout,
        "{name}/{tag}: emitter text differs tree vs mir"
    );
    assert_eq!(
        t_tree.stdout, t_nat.stdout,
        "{name}/{tag}: emitter text differs tree vs native"
    );
    // non-triviality: the text is a real translation unit of THIS
    // program (the source bytes are embedded verbatim)
    assert!(t_tree.stdout.contains("irr_main"), "{name}/{tag}: no irr_main");
    assert!(t_tree.stdout.contains("IRR_SRC"), "{name}/{tag}: no IRR_SRC");

    // 2. compile (-Wall -Wextra -Werror -pedantic) and run
    let exe = home.dir.join(format!(
        "irr_c_{}_{}",
        std::process::id(),
        case.file_stem().unwrap().to_string_lossy()
    ));
    compile_c(&t_tree.stdout, &exe, &[]).unwrap_or_else(|e| panic!("{name}/{tag}: {e}"));
    let c_run = run_prog(&exe, &home.dir);

    // 3. the Rust oracles: tree, mir, native
    let o_tree = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(case)
            .current_dir(&home.dir),
    );
    let o_mir = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(case)
            .arg("--backend=mir")
            .current_dir(&home.dir),
    );
    let obin = home.dir.join(format!(
        "irr_o_{}_{}",
        std::process::id(),
        case.file_stem().unwrap().to_string_lossy()
    ));
    let o_build = spawn(
        Command::new(ir_binary())
            .args(["build"])
            .arg(case)
            .arg(format!("--out={}", obin.display()))
            .current_dir(&home.dir),
    );
    assert_eq!(o_build.code, 0, "{name}/{tag}: oracle ir build failed:\n{}", o_build.stderr);
    let o_nat = run_prog(&obin, &home.dir);
    let _ = std::fs::remove_file(&obin);
    let _ = std::fs::remove_file(&exe);

    // 4. the four-way diff. The C tier's CONTRACT is the Rust native
    // tier (it is compile.rs arm for arm), so native is compared
    // strictly on all three streams. The interpreter tiers are
    // compared strictly on stdout + exit; their stderr joins only
    // when it already agrees with native's — the native tier has a
    // documented divergence there (the depth panic's span is the fn
    // DECL site, irrt_check_depth's argument, while the interpreters
    // report the recursion CALL site — SELFHOST_NOTES 5c layer 3),
    // and the C tier follows the native shape.
    assert_eq!(
        c_run.code, o_tree.code,
        "{name}/{tag}: exit code differs C({}) vs tree({})",
        c_run.code, o_tree.code
    );
    assert_eq!(
        c_run.code, o_mir.code,
        "{name}/{tag}: exit code differs C vs mir"
    );
    assert_eq!(
        c_run.code, o_nat.code,
        "{name}/{tag}: exit code differs C vs native"
    );
    assert_eq!(
        c_run.stdout, o_tree.stdout,
        "{name}/{tag}: stdout differs C vs tree\n--C--\n{}\n--tree--\n{}",
        c_run.stdout, o_tree.stdout
    );
    assert_eq!(c_run.stdout, o_mir.stdout, "{name}/{tag}: stdout differs C vs mir");
    assert_eq!(c_run.stdout, o_nat.stdout, "{name}/{tag}: stdout differs C vs native");
    assert_eq!(
        norm_stderr(&c_run.stderr),
        norm_stderr(&o_nat.stderr),
        "{name}/{tag}: stderr differs C vs native\n--C--\n{}\n--native--\n{}",
        c_run.stderr, o_nat.stderr
    );
    if norm_stderr(&o_tree.stderr) == norm_stderr(&o_nat.stderr) {
        assert_eq!(
            norm_stderr(&c_run.stderr),
            norm_stderr(&o_tree.stderr),
            "{name}/{tag}: stderr differs C vs tree\n--C--\n{}\n--tree--\n{}",
            c_run.stderr, o_tree.stderr
        );
        assert_eq!(
            norm_stderr(&c_run.stderr),
            norm_stderr(&o_mir.stderr),
            "{name}/{tag}: stderr differs C vs mir"
        );
    }
    // non-triviality: every corpus case prints something
    assert!(
        !o_tree.stdout.is_empty(),
        "{name}/{tag}: the oracle printed nothing (bad corpus case)"
    );
}

// ---------------------------------------------------------------------------
// the tests
// ---------------------------------------------------------------------------

/// The L1 gauntlet over the whole corpus.
#[test]
fn l1_emitter_parity_and_tier_differential() {
    let home = CgenHome::get();
    for case in home.cases() {
        check_case(home, &case, "l1");
    }
}

/// ASan/UBSan transparency on representative cases (the most
/// control flow; and an L2 checked-arithmetic panic — the renderer
/// and exit path under the sanitizers): the sanitized builds must
/// behave identically to the oracle.
#[test]
fn l1_asan_ubsan_leg() {
    let home = CgenHome::get();
    for name in ["l1-flow.ir", "l2-arith-panic.ir"] {
    let case = home
        .dir
        .join(format!("corpus/{name}"));
    assert!(case.is_file(), "{name} missing from the corpus");
    let text = home.emit("tree", &case);
    assert_eq!(text.code, 0, "driver failed: {}", text.stderr);
    let exe = home.dir.join(format!("irr_c_asan_{}", std::process::id()));
    compile_c(
        &text.stdout,
        &exe,
        &["-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-O1"],
    )
    .expect("ASan/UBSan compile failed");
    let run = run_prog(&exe, &home.dir);
    let _ = std::fs::remove_file(&exe);
    let oracle = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(&case)
            .current_dir(&home.dir),
    );
    assert_eq!(run.code, oracle.code, "{name}: ASan exit differs");
    assert_eq!(run.stdout, oracle.stdout, "{name}: ASan stdout differs");
    assert_eq!(
        norm_stderr(&run.stderr),
        norm_stderr(&oracle.stderr),
        "{name}: ASan stderr differs"
    );
    // the panic case legitimately renders IR0601 to stderr; a clean
    // run must print NO sanitizer noise at all
    assert!(
        !run.stderr.contains("AddressSanitizer") && !run.stderr.contains("runtime error:"),
        "{name}: sanitizer noise:\n{}",
        run.stderr
    );
    }
}

/// Mutation check, emitter direction: patch compiler/cgen.ir in a
/// scratch copy (the string-constant length off by one — `sizeof`
/// includes the NUL the emitter must subtract) and the differential
/// must CATCH it. All three tiers run the SAME patched emitter, so
/// the text-parity leg stays green by construction — the BEHAVIORAL
/// leg is what fires (stdout carries an extra NUL byte).
#[test]
fn l1_mutation_check_cgen_len() {
    let home = CgenHome::get();
    let case = home.dir.join("corpus/l1-hello.ir");

    // a patched compiler tree next to the driver
    let mdir = std::env::temp_dir().join(format!("irr_stage5c_mut_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&mdir);
    std::fs::create_dir_all(mdir.join("compiler")).unwrap();
    for entry in std::fs::read_dir(home.dir.join("compiler")).unwrap() {
        let p = entry.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let body = std::fs::read_to_string(&p).unwrap();
        std::fs::write(mdir.join("compiler").join(name), body).unwrap();
    }
    std::fs::write(
        mdir.join("cgen-driver.ir"),
        std::fs::read_to_string(&mdir.join("compiler/../cgen-driver.ir")).unwrap_or_else(|_| {
            std::fs::read_to_string(
                repo_root().join("crates/ir-driver/tests/selfhost/cgen-driver.ir"),
            )
            .unwrap()
        }),
    )
    .unwrap();
    let cgen = mdir.join("compiler/cgen.ir");
    let src = std::fs::read_to_string(&cgen).unwrap();
    let needle = ", sizeof IRR_STR_\" .. tostring(si - 1) .. \" - 1, &\" .. t .. \");\")";
    let patched = src.replacen(
        needle,
        ", sizeof IRR_STR_\" .. tostring(si - 1) .. \", &\" .. t .. \");\")",
        1,
    );
    assert_ne!(
        &patched, &src,
        "the mutation needle no longer matches cgen.ir — update the mutation"
    );
    std::fs::write(&cgen, patched).unwrap();

    // tree-tier emit with the patched emitter
    let out = spawn(
        Command::new(ir_binary())
            .args(["run", "cgen-driver.ir", "--max-depth", "16384", "--"])
            .arg(&case)
            .current_dir(&mdir),
    );
    assert_eq!(out.code, 0, "patched driver failed:\n{}", out.stderr);
    let exe = mdir.join(format!("irr_mut_{}", std::process::id()));
    compile_c(&out.stdout, &exe, &[]).expect("patched C failed to compile");
    let run = run_prog(&exe, &mdir);
    let _ = std::fs::remove_file(&exe);
    let _ = std::fs::remove_dir_all(&mdir);

    // the oracle
    let oracle = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(&case)
            .current_dir(&home.dir),
    );
    // the differential must detect the mutation: the extra NUL byte
    // shifts the output (or breaks it outright) — either way, NOT
    // byte-equal to the oracle
    assert_ne!(
        run.stdout, oracle.stdout,
        "the cgen length mutation was NOT caught — the differential is not inspecting bytes"
    );
}

/// Mutation check, artifact direction: flip one payload byte in an
/// otherwise-green emitted translation unit — the compiled program's
/// output must diverge from the oracle (the harness's stdout
/// comparison inspects real bytes, not just exit codes).
#[test]
fn l1_mutation_check_artifact() {
    let home = CgenHome::get();
    let case = home.dir.join("corpus/l1-hello.ir");
    let text = home.emit("tree", &case);
    assert_eq!(text.code, 0);
    let mutated = text.stdout.replacen("hello, world", "xello, world", 1);
    assert_ne!(&mutated, &text.stdout, "artifact mutation found nothing to flip");
    let exe = home.dir.join(format!("irr_mut_art_{}", std::process::id()));
    compile_c(&mutated, &exe, &[]).expect("mutated C failed to compile");
    let run = run_prog(&exe, &home.dir);
    let _ = std::fs::remove_file(&exe);
    let oracle = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(&case)
            .current_dir(&home.dir),
    );
    assert_eq!(run.code, oracle.code, "mutated exit differs (expected same)");
    assert_ne!(
        run.stdout, oracle.stdout,
        "the artifact mutation was NOT caught — the differential is not inspecting bytes"
    );
}
