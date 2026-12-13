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
                        || n.starts_with("l4-")
                        || n.starts_with("l5-")
                        || n.starts_with("l6-"))
            })
            .collect();
        v.sort();
        assert!(!v.is_empty(), "no l1-*/l2-*/l3-*/l4-*/l5-*/l6-* corpus cases found");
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
    // strictly on all three streams incl. the exit code. The
    // interpreter tiers are compared strictly on stdout; their exit
    // code and stderr join only when they already agree with
    // native's — the native tier has documented divergences there:
    // the depth panic's span is the fn DECL site (irrt_check_depth's
    // argument) while the interpreters report the recursion CALL
    // site, and a reference cycle alive at exit reports IR0620 and
    // exits 101 while the interpreters have no exit-time report
    // (exit 0). The C tier follows the native shape every time.
    assert_eq!(
        c_run.code, o_nat.code,
        "{name}/{tag}: exit code differs C({}) vs native({})",
        c_run.code, o_nat.code
    );
    if o_tree.code == o_nat.code {
        assert_eq!(
            c_run.code, o_tree.code,
            "{name}/{tag}: exit code differs C({}) vs tree({})",
            c_run.code, o_tree.code
        );
        assert_eq!(
            c_run.code, o_mir.code,
            "{name}/{tag}: exit code differs C vs mir"
        );
    }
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

// ---------------------------------------------------------------------------
// L5: the corpus-wide walk (STAGE5_FULL=1)
// ---------------------------------------------------------------------------

/// One walk case, native-tier emission only (the layer corpus already
/// pins three-tier TEXT parity; the walk's budget goes to breadth):
/// emit with the natively built driver, compile -Werror, run, and
/// compare stdout/stderr-modulo-path/exit against the tree
/// interpreter and the Rust native tier. Check-fail cases (any
/// driver exit != 0) compare the front end's diagnostics instead —
/// the same check-driver pipeline stage4 has pinned for five
/// releases, re-pinned here through the cgen driver.
fn walk_case(home: &CgenHome, src: &Path, tag: &str) {
    let name = src.file_name().unwrap().to_string_lossy().into_owned();
    let emit = home.emit("native", src);
    if emit.code != 0 {
        // check-fail: the front end's diagnostics must equal `ir run`'s
        // compile output (stdout empty, exit 1)
        let oracle = spawn(
            Command::new(ir_binary())
                .args(["run"])
                .arg(src)
                .current_dir(&home.dir),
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
    let exe = home.dir.join(format!(
        "irr_walk_{}_{}",
        std::process::id(),
        tag.replace('-', "_")
    ));
    compile_c(&emit.stdout, &exe, &[]).unwrap_or_else(|e| panic!("{tag}/{name}: {e}"));
    let c_run = run_prog(&exe, &home.dir);
    let _ = std::fs::remove_file(&exe);

    let o_tree = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(src)
            .current_dir(&home.dir),
    );
    let obin = home.dir.join(format!("irr_walk_o_{}_{}", std::process::id(), tag.replace('-', "_")));
    let o_build = spawn(
        Command::new(ir_binary())
            .args(["build"])
            .arg(src)
            .arg(format!("--out={}", obin.display()))
            .current_dir(&home.dir),
    );
    assert_eq!(o_build.code, 0, "{tag}/{name}: oracle ir build failed:\n{}", o_build.stderr);
    let o_nat = run_prog(&obin, &home.dir);
    let _ = std::fs::remove_file(&obin);

    // native is the strict contract (span shapes, leak reports); the
    // interpreter joins when it agrees with native (see check_case)
    assert_eq!(c_run.code, o_nat.code, "{tag}/{name}: exit differs C({}) vs native({})", c_run.code, o_nat.code);
    assert_eq!(c_run.stdout, o_nat.stdout, "{tag}/{name}: stdout differs C vs native");
    assert_eq!(
        norm_stderr(&c_run.stderr),
        norm_stderr(&o_nat.stderr),
        "{tag}/{name}: stderr differs C vs native\n--C--\n{}\n--native--\n{}",
        c_run.stderr, o_nat.stderr
    );
    assert_eq!(c_run.stdout, o_tree.stdout, "{tag}/{name}: stdout differs C vs tree");
    if o_tree.code == o_nat.code {
        assert_eq!(c_run.code, o_tree.code, "{tag}/{name}: exit differs C vs tree");
        assert_eq!(
            norm_stderr(&c_run.stderr),
            norm_stderr(&o_tree.stderr),
            "{tag}/{name}: stderr differs C vs tree"
        );
    }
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

/// The corpus-wide C-tier walk (STAGE5_FULL=1): the whole UI corpus
/// (run-pass, panics, memory, modules trees), the examples, and a
/// seeded grammar-soup fuzz leg — the tier-D differential requirement
/// of slice 5c. Emission is native-only with an explicit budget
/// (this test runs ~4 minutes; the layer corpus carries the
/// three-tier text parity and the mutation checks).
#[test]
fn l5_corpus_walk_full() {
    if std::env::var("STAGE5_FULL").map(|v| v == "1").unwrap_or(false) {
        let home = CgenHome::get();
        let ui = repo_root().join("crates/ir-driver/tests/ui");
        let mut n = 0usize;

        for sub in ["run-pass", "panics", "memory"] {
            for src in collect_ir(&ui.join(sub)) {
                walk_case(home, &src, sub);
                n += 1;
            }
        }
        for tree in [ui.join("modules"), repo_root().join("examples/modules")] {
            for src in collect_ir(&tree) {
                walk_case(home, &src, "modules");
                n += 1;
            }
        }
        for src in collect_ir(&repo_root().join("examples")) {
            walk_case(home, &src, "examples");
            n += 1;
        }
        eprintln!("corpus walk: {n} cases green");

        // the fuzz leg: 150 seeded grammar-soup programs; those that
        // check clean go through the C tier vs tree+native (the soup
        // mostly fails to parse — the front end's robustness is
        // fuzz_smoke's job; this leg pins the EMITTER on whatever
        // shapes get through)
        let dir = home.dir.join("fuzz");
        std::fs::create_dir_all(&dir).unwrap();
        let mut rng = crate_rng(0x5eed_5eed_5eed_5eed);
        let mut built = 0usize;
        for i in 0..150 {
            let prog = fuzz_program(&mut rng);
            let src = dir.join(format!("soup{i}.ir"));
            std::fs::write(&src, &prog).unwrap();
            let emit = home.emit("native", &src);
            let oracle = spawn(
                Command::new(ir_binary())
                    .args(["run"])
                    .arg(&src)
                    .current_dir(&home.dir),
            );
            if emit.code != 0 {
                // rejected: front-end parity (like the memory cases)
                assert_eq!(emit.code, oracle.code, "soup{i}: exit differs");
                assert_eq!(
                    norm_stderr(&emit.stderr),
                    norm_stderr(&oracle.stderr),
                    "soup{i}: check diagnostics differ"
                );
                continue;
            }
            assert_eq!(oracle.code, 0, "soup{i}: driver accepted what ir run rejected");
            let exe = dir.join(format!("soup{i}.bin"));
            compile_c(&emit.stdout, &exe, &[]).unwrap_or_else(|e| panic!("soup{i}: {e}"));
            let c_run = run_prog(&exe, &dir);
            let _ = std::fs::remove_file(&exe);
            let obin = dir.join(format!("soup{i}.o.bin"));
            let o_build = spawn(
                Command::new(ir_binary())
                    .args(["build"])
                    .arg(&src)
                    .arg(format!("--out={}", obin.display()))
                    .current_dir(&home.dir),
            );
            assert_eq!(o_build.code, 0, "soup{i}: oracle build failed");
            let o_nat = run_prog(&obin, &dir);
            let _ = std::fs::remove_file(&obin);
            assert_eq!(c_run.code, o_nat.code, "soup{i}: exit differs C vs native");
            assert_eq!(c_run.stdout, o_nat.stdout, "soup{i}: stdout differs C vs native");
            assert_eq!(
                norm_stderr(&c_run.stderr),
                norm_stderr(&o_nat.stderr),
                "soup{i}: stderr differs C vs native"
            );
            assert_eq!(c_run.stdout, oracle.stdout, "soup{i}: stdout differs C vs tree");
            built += 1;
        }
        eprintln!("fuzz leg: {built} clean soup programs through the C tier");
    }
}

// The xorshift64* PRNG and the grammar-soup sampler, mirroring
// tests/common (a local copy: tests/common's random_program is not
// reachable from this test binary without a module dance).
fn crate_rng(seed: u64) -> u64 {
    seed | 1
}

fn fuzz_program(state: &mut u64) -> String {
    const PIECES: &[&str] = &[
        "local", "function", "end", "if", "then", "else", "elseif", "while", "do", "for", "in",
        "return", "break", "continue", "drop", "type", "x", "y", "xs", "self", "print", "ipairs",
        "copy", "tostring", "0", "1", "42", "3.14", "\"str\"", "+", "-", "*", "/", "//", "%", "^",
        "..", "==", "~=", "<", ">", "<=", ">=", "=", "+=", "(", ")", "{", "}", "[", "]", ",",
        ":", ".", "#", "and", "or", "not", "nil", "true", "false", "\n", "\n", " ",
    ];
    let mut next = || {
        let mut x = *state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *state = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    };
    let n = (next() % 120) as usize;
    let mut out = String::new();
    for _ in 0..n {
        out.push_str(PIECES[(next() as usize) % PIECES.len()]);
        out.push(' ');
    }
    out
}

// ---------------------------------------------------------------------------
// L6: the irc build / irc run wiring (the milestone layout)
// ---------------------------------------------------------------------------

/// `irc build` / `irc run` through the natively built cgen-driver +
/// cc against rt/runtime.c: the self-hosted compile pipeline end to
/// end, no Rust compiler and no Cranelift in the produced binary.
/// The layout is the documented milestone shape: irc, cgen-driver
/// and rt/ side by side (IRC_CGEN/IRC_RT/IRR_CC all unset — the
/// exe-dir lookup is part of what this pins).
#[test]
fn l6_irc_build_and_run_wiring() {
    let home = CgenHome::get();
    // the milestone layout additions: irc, rt/ and the driver under
    // its documented name (`cgen-driver` — CgenHome builds it as
    // cgen-native for its own legs) side by side
    let irc_src = PathBuf::from(env!("CARGO_BIN_EXE_irc"));
    let irc = home.dir.join("irc");
    std::fs::copy(&irc_src, &irc).unwrap();
    std::fs::copy(home.dir.join("cgen-native"), home.dir.join("cgen-driver")).unwrap();
    let rt = home.dir.join("rt");
    let _ = std::fs::remove_dir_all(&rt);
    std::fs::create_dir_all(&rt).unwrap();
    for f in ["runtime.c", "runtime.h"] {
        std::fs::copy(repo_root().join("rt").join(f), rt.join(f)).unwrap();
    }

    // 1. irc build: exit 0, "built ..." on stdout, the binary runs
    //    with the oracle's output
    let hello = home.dir.join("corpus/l1-hello.ir");
    let out = home.dir.join("hello-out");
    let b = spawn(
        Command::new(&irc)
            .arg("build")
            .arg(&hello)
            .arg(format!("--out={}", out.display()))
            .current_dir(&home.dir),
    );
    assert_eq!(b.code, 0, "irc build failed:\n{}", b.stderr);
    assert!(out.is_file(), "the executable was not produced");
    assert!(b.stdout.starts_with("built "), "stdout: {}", b.stdout);
    let run = spawn(Command::new(&out).current_dir(&home.dir));
    let oracle = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(&hello)
            .current_dir(&home.dir),
    );
    assert_eq!(run.code, oracle.code);
    assert_eq!(run.stdout, oracle.stdout);
    assert!(run.stderr.is_empty(), "the built binary was not clean:\n{}", run.stderr);
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(home.dir.join("hello-out.c"));

    // 2. a check-fail program: the front end's diagnostics verbatim,
    //    exit 1, no C emitted
    let bad = home.dir.join("bad.ir");
    std::fs::write(&bad, "local x: int = \"not an int\"\n").unwrap();
    let b = spawn(Command::new(&irc).arg("build").arg(&bad).current_dir(&home.dir));
    assert_eq!(b.code, 1, "a rejected program must exit 1");
    assert!(b.stderr.contains("error[IR"), "the diagnostics did not come through:\n{}", b.stderr);
    assert!(!b.stdout.contains("built"), "no build line on a rejected program");

    // 3. irc run on a runtime-panic case: exit 101, the IR0601
    //    rendered by the C runtime, temp artifacts cleaned up
    let panic_case = home.dir.join("corpus/l2-arith-panic.ir");
    let r = spawn(Command::new(&irc).arg("run").arg(&panic_case).current_dir(&home.dir));
    let oracle = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(&panic_case)
            .current_dir(&home.dir),
    );
    assert_eq!(r.code, 101, "the panic case must exit 101");
    assert_eq!(r.stdout, oracle.stdout);
    assert!(r.stderr.contains("error[IR0601]"), "no IR0601 through the C runtime:\n{}", r.stderr);
    let leftovers: Vec<_> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&format!("irr_cgen_run_{}", std::process::id()))
        })
        .collect();
    assert!(leftovers.is_empty(), "irc run leaked temp artifacts: {leftovers:?}");

    // 4. irc run forwards program arguments (os.args sees them)
    let args_case = home.dir.join("args.ir");
    std::fs::write(&args_case, "local t = os.args()\nprint(#t)\n").unwrap();
    let r = spawn(
        Command::new(&irc)
            .arg("run")
            .arg(&args_case)
            .arg("--")
            .args(["one", "two", "three"])
            .current_dir(&home.dir),
    );
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    assert_eq!(r.stdout.trim(), "3");

    // 5. a broken IRR_CC is a clean error, not a panic
    let b = spawn(
        Command::new(&irc)
            .arg("build")
            .arg(&hello)
            .arg("-o")
            .arg("cc-fail-out")
            .env("IRR_CC", "/no/such/compiler")
            .current_dir(&home.dir),
    );
    assert_eq!(b.code, 1);
    assert!(b.stderr.contains("cannot run /no/such/compiler"), "stderr: {}", b.stderr);
    let _ = std::fs::remove_file(home.dir.join("cc-fail-out.c"));

    // 6. the built binary is the C runtime's: byte-identical output
    //    to the interpreter on a container case
    let case = home.dir.join("corpus/l4-record.ir");
    let out = home.dir.join("rec-bin");
    let b = spawn(
        Command::new(&irc)
            .arg("build")
            .arg(&case)
            .arg(format!("--out={}", out.display()))
            .current_dir(&home.dir),
    );
    assert_eq!(b.code, 0, "stderr: {}", b.stderr);
    let via_irc = spawn(Command::new(&out).current_dir(&home.dir));
    let oracle = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(&case)
            .current_dir(&home.dir),
    );
    assert_eq!(via_irc.stdout, oracle.stdout, "irc-built binary differs from the interpreter");
    assert_eq!(via_irc.code, oracle.code);
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(home.dir.join("rec-bin.c"));

    // 7. --release (Stage 6 P0): the profile flag — the emitted C
    //    differs from the default build in EXACTLY the irr_boot
    //    argument (leak tracking off), and the built binary still
    //    runs with the oracle's output
    let dbg_out = home.dir.join("hello-dbg");
    let rel_out = home.dir.join("hello-rel");
    for (flag, out) in [(None, &dbg_out), (Some("--release"), &rel_out)] {
        let mut cmd = Command::new(&irc);
        cmd.arg("build").arg(&hello).arg(format!("--out={}", out.display()));
        if let Some(f) = flag {
            cmd.arg(f);
        }
        let b = spawn(cmd.current_dir(&home.dir));
        assert_eq!(b.code, 0, "irc build {} failed:\n{}", flag.unwrap_or(""), b.stderr);
    }
    let dbg_c = std::fs::read_to_string(home.dir.join("hello-dbg.c")).unwrap();
    let rel_c = std::fs::read_to_string(home.dir.join("hello-rel.c")).unwrap();
    let dbg_lines: Vec<&str> = dbg_c.lines().collect();
    let rel_lines: Vec<&str> = rel_c.lines().collect();
    assert_eq!(dbg_lines.len(), rel_lines.len(), "the profiles changed the emitted line count");
    let diffs: Vec<usize> = (0..dbg_lines.len())
        .filter(|&i| dbg_lines[i] != rel_lines[i])
        .collect();
    assert_eq!(
        diffs.len(),
        1,
        "the profiles must differ in exactly the irr_boot argument line, at {diffs:?}"
    );
    let boot_at = diffs[0];
    assert!(
        dbg_lines[boot_at].contains("irr_boot_thunk, (void *)(intptr_t)1)"),
        "the default boot line is not tracking-on: {}",
        dbg_lines[boot_at]
    );
    assert!(
        rel_lines[boot_at].contains("irr_boot_thunk, (void *)(intptr_t)0)"),
        "the release boot line is not tracking-off: {}",
        rel_lines[boot_at]
    );
    let run = spawn(Command::new(&rel_out).current_dir(&home.dir));
    let oracle = spawn(
        Command::new(ir_binary())
            .args(["run"])
            .arg(&hello)
            .current_dir(&home.dir),
    );
    assert_eq!(run.code, oracle.code);
    assert_eq!(run.stdout, oracle.stdout);
    assert!(run.stderr.is_empty(), "the release binary was not clean:\n{}", run.stderr);
    for p in [&dbg_out, &rel_out, &home.dir.join("hello-dbg.c"), &home.dir.join("hello-rel.c")] {
        let _ = std::fs::remove_file(p);
    }

    // 8. --release on a leaking program: the profile's SEMANTICS — no
    //    exit-time leak report (the debug build of the same case
    //    reports IR0620 and exits 101, the corpus's pinned behavior)
    let leak_case = home.dir.join("corpus/l5-cycle-leak.ir");
    let mut dbg_run = None;
    let mut rel_run = None;
    for (flag, slot) in [(None, &mut dbg_run), (Some("--release"), &mut rel_run)] {
        let out = home.dir.join("leak-bin");
        let mut cmd = Command::new(&irc);
        cmd.arg("build").arg(&leak_case).arg(format!("--out={}", out.display()));
        if let Some(f) = flag {
            cmd.arg(f);
        }
        let b = spawn(cmd.current_dir(&home.dir));
        assert_eq!(b.code, 0, "irc build of the leak case failed:\n{}", b.stderr);
        *slot = Some(spawn(Command::new(&out).current_dir(&home.dir)));
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(home.dir.join("leak-bin.c"));
    }
    let dbg_run = dbg_run.unwrap();
    let rel_run = rel_run.unwrap();
    assert_eq!(dbg_run.code, 101, "the debug build of the leak case must exit 101");
    assert!(dbg_run.stderr.contains("IR0620"), "the debug build must report the leak:\n{}", dbg_run.stderr);
    assert_eq!(
        rel_run.code, 0,
        "the release build must not fail on a leak (no tracking, no report)"
    );
    assert!(
        !rel_run.stderr.contains("IR0620"),
        "the release build must not report a leak:\n{}",
        rel_run.stderr
    );
    assert_eq!(dbg_run.stdout, rel_run.stdout, "the profiles must not change the program's output");
}
