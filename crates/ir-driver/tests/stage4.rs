//! Stage 4 (self-hosted HIR / semantic analysis) differential tests.
//!
//! Slice 4a ports name resolution and scopes: `compiler/analyze.ir`
//! (the analyzer's data layer + the main-chunk/function checking that
//! produces IR0101, IR0008, IR0009 and the resolution table),
//! `compiler/modules.ir` (require expansion: IR0102, renaming,
//! memoization, cycles) and `compiler/stdfn.ir` (the std-function
//! name table used to resolve `string.upper`-style callees).
//!
//! The oracle is `ir check FILE --emit=resolve-stable` (the stable
//! resolution dump, ir-hir's `dump` module — see docs/USAGE.md). Every
//! corpus below runs on the Rust compiler AND on the .ir analyzer on
//! ALL THREE TIERS — tree interpreter, MIR interpreter, native build.
//!
//! What slice 4a compared at the time (its carve-outs died slice by
//! slice — 4b removed the method-call resolution-row filter, 4c the
//! narrowing-region filter, 4d the std-shape filter, 4e the MIR-code
//! filters and 4f the moveck filters; nothing of this remains):
//! stdout was the resolve-stable dump minus the METHOD_CALL-span rows,
//! stderr was filtered to the lex/parse codes plus IR0101, IR0102,
//! IR0008 and IR0009, and the exit codes were only self-checked.
//!
//! Slices 4a+4b+4c are ported: name resolution, scopes and module
//! expansion (4a); types and inference (4b) — the type table, the
//! multi-round fixpoint, call typing (user calls, builtins, dotted
//! std calls, colon method sugar), std return types, the 4b
//! diagnostics; and FLOW NARROWING (4c, SPEC §2.5) — cond-derived
//! if-arm-0/else frames, rest-of-block frames after early-exit
//! guards (return/break/continue/os.exit, the trailing return
//! value included), ipairs value-variable frames, and the
//! clear-on-assign / clear-on-redeclare invalidation. The 4a/4b
//! harness's narrowing-region filter is GONE: narrowing inputs are
//! compared in full like everything else (narrowing is visible
//! through the TY rows of narrowed uses; the oracle's behavior is
//! pinned by the dump.rs goldens).
//!
//! Slice 4d adds STDLIB VALIDATION: every dotted and method-sugar
//! std call is arity- and parameter-checked against the pinned
//! stdfn tables (check_std_args), the four mutating table functions
//! reject temporaries, and the two builtin misuse shapes land
//! (IR0383 copy-of-copy with its suggestion, the IR0304
//! ipairs/pairs misuse). The 4d std-shape carve-out is GONE.
//!
//! Slice 4f completes the front end: the HIR MOVE CHECKS and the
//! PARAMETER-MODE INFERENCE (crates/ir-hir's moveck pass + modes) —
//! the moved-out row sets framed like the scopes, the per-parameter
//! mode scans (read/mutate/consume, escapes through returns and
//! table fields), consume-mode call-site moves (check_arg_modes at
//! user calls and method receivers), IR0382 and the drop half of
//! IR0384, and the --show-modes dump. With it the LAST carve-outs
//! die (see below): the comparison is now the FULL stdout, stderr
//! and exit code with no code-based filters and no phantom rule.
//!
//! The oracles are `ir check FILE --emit=resolve-stable` AND
//! `ir check FILE --emit=types-stable` (ir-hir's `dump` module — see
//! docs/USAGE.md). The check-driver prints BOTH dumps in one run; the
//! harness splits its stdout at the `types N` header. Every corpus
//! runs on the Rust compiler AND on the .ir analyzer on ALL THREE
//! TIERS — tree interpreter, MIR interpreter, native build.
//!
//! What the comparison covers, precisely — since slice 4f the FULL
//! surface, with no code-based carve-outs anywhere:
//!
//! * **stdout** — `ir check FILE --emit=resolve-stable` followed by
//!   `ir check FILE --emit=types-stable --show-modes`: the driver
//!   prints the resolve dump, then the types dump, then (clean runs
//!   only, exactly like the CLI) the inferred-parameter-modes section
//!   — the concatenation of the two oracle runs, compared byte for
//!   byte. The harness splits the driver's stdout at the `types N`
//!   header; the modes ride in the types half.
//! * **stderr** — the rendered diagnostics IN FULL. The last filters
//!   (IR0382 + the HIR half of IR0384, both 4f's moveck, and the
//!   never-emitted IR0510) are gone: both sides implement every
//!   diagnostic `ir check` can emit after parsing, so nothing is
//!   dropped from either side. The registered-but-never-emitted codes
//!   (IR0420, IR0421, IR0510, IRW01xx, IR0099 — emitted by neither
//!   side) and the runtime-only IR06xx codes (Stage 5) never appear
//!   in a check run, so no rule is needed for them either.
//! * **exit code** — each side must exit 1 exactly when its own
//!   stderr holds an error, AND the two sides' codes must be equal
//!   (the full-stderr equality implies it; both assertions stay as
//!   loud self-checks).
//! * **the phantom rule is GONE.** It existed because the .ir front
//!   end did not implement the 4f moveck: an input whose only errors
//!   were moveck codes left the oracle refusing to lower while the
//!   .ir side lowered anyway and emitted MIR-analysis diagnostics the
//!   real pipeline never reaches. Since 4f the two front ends agree
//!   on cleanliness everywhere the corpus reaches — which is exactly
//!   what the full-stderr comparison now pins — so there is nothing
//!   left to equalize. The documented ENOENT divergence for an
//!   unreadable module file is the one platform-dependent text: the
//!   .ir expander hardcodes Linux's "No such file or directory (os
//!   error 2)", which is what this harness's platform produces, so
//!   even that needs no normalization here (docs/SELFHOST_NOTES.md).
//!
//! The Rust analyzer stays the default everywhere (the plan's
//! amendment): the .ir analysis lives only behind this harness and the
//! self-host drivers.
//!
//! **Quick mode.** By default this suite runs REDUCED: the four fuzz
//! tests generate 12 cases each instead of 60, and the two slowest
//! self-source runs — `diff_mir_self_source` (12 native mir-driver
//! pipelines over the compiler's own sources, each tens of seconds)
//! and `diff_analyzer_on_itself` (the 25 s self-check) — are skipped
//! with a note. Set `STAGE4_FULL=1` to run everything at full size
//! (the full run is the gate that must pass before any slice's final
//! commit; the quick mode is for inner-loop development only).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn repo_root() -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for _ in 0..2 {
        p.pop();
    }
    p
}

/// The quick-mode switch: unset (or not "1") runs the reduced suite
/// (12 fuzz cases per generator, the slowest self-source runs
/// skipped); `STAGE4_FULL=1` runs everything. See the module doc.
fn full_mode() -> bool {
    std::env::var("STAGE4_FULL").map(|v| v == "1").unwrap_or(false)
}

/// The fuzz case count for this mode.
fn fuzz_count() -> usize {
    if full_mode() {
        60
    } else {
        12
    }
}

// ---------------------------------------------------------------------------
// scratch directory + the three tiers
// ---------------------------------------------------------------------------

/// Unique scratch dir per test, removed on success.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!(
            "irr_stage4_{tag}_{}_{}",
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

    fn write(&self, rel: &str, contents: &str) {
        let p = self.0.join(rel);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(p, contents).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Copy `compiler/*.ir` from the repo into the scratch dir (programs
/// require `./compiler/X` relative to themselves).
fn install_compiler(dir: &Dir) {
    let src = repo_root().join("compiler");
    let mut names: Vec<String> = std::fs::read_dir(&src)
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
        let body = std::fs::read_to_string(src.join(n)).unwrap();
        dir.write(&format!("compiler/{n}"), &body);
    }
}

/// install_compiler plus the named driver from `tests/selfhost/`.
fn install_driver(dir: &Dir, driver: &str) {
    install_compiler(dir);
    let driver_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/selfhost")
        .join(driver);
    dir.write(
        driver,
        &std::fs::read_to_string(&driver_path).unwrap(),
    );
}

#[derive(Debug, Clone, PartialEq)]
struct RunOut {
    stdout: String,
    stderr: String,
    code: i32,
}

/// ui_runner's normalization: CRLF and path separators in, so a
/// Windows checkout compares against the LF snapshots.
///
/// `main.ir` (the self-hosted side) hardcodes Linux's module-load
/// ENOENT text — a divergence documented in `irc.rs` and
/// `docs/SELFHOST_NOTES.md`. Fold Windows' wording onto Linux's so
/// that documented difference does not read as a stage-4 divergence.
fn norm(s: &str) -> String {
    let s = s.replace("\r\n", "\n").replace('\\', "/");
    s.replace(
        "The system cannot find the file specified. (os error 2)",
        "No such file or directory (os error 2)",
    )
}

fn run(cmd: &mut Command) -> RunOut {
    let out = cmd
        .env_remove("IRR_UI_BLESS")
        .env("NO_COLOR", "1")
        .output()
        .expect("spawn");
    RunOut {
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        code: out.status.code().unwrap_or(-1),
    }
}

fn driver_tree(dir: &Dir, driver: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["run", driver, "--", "case.ir", "--show-modes"])
        .current_dir(dir.path());
    run(&mut c)
}

fn driver_mir(dir: &Dir, driver: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args([
        "run",
        driver,
        "--backend=mir",
        "--",
        "case.ir",
        "--show-modes",
    ])
    .current_dir(dir.path());
    run(&mut c)
}

fn driver_native(exe: &Path, dir: &Dir) -> RunOut {
    let mut c = Command::new(exe);
    c.args(["case.ir", "--show-modes"]).current_dir(dir.path());
    run(&mut c)
}

// ---------------------------------------------------------------------------
// Stage 4 prep: the two data-structure patterns, probed on all three
// tiers before any analyzer code is written (the Stage 3 discipline)
// ---------------------------------------------------------------------------

/// The span-keyed bucket table: rows in flat parallel arrays, an
/// index by byte offset chaining same-offset rows across files,
/// set-overwrite semantics, lazy bucket growth. The expected output
/// below is hand-derived from the operations in
/// `selfhost/stage4-probe-bucket.ir`.
#[test]
fn probe_bucket_table_on_every_tier() {
    let expected = "\
rows=6
get(0,5,8)=301
get(1,5,9)=200
get(0,3,4)=400
get(2,5,8)=500
get(0,0,1)=600
get(1,0,1)=700
get(9,5,8)=-1
get(0,5,7)=-1
row 1: 0 5 8 301
row 2: 1 5 9 200
row 3: 0 3 4 400
row 4: 2 5 8 500
row 5: 0 0 1 600
row 6: 1 0 1 700
";
    let dir = Dir::new("probe_bucket");
    let body = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/selfhost/stage4-probe-bucket.ir"),
    )
    .unwrap();
    dir.write("probe.ir", &body);
    let run_one = |tier: &str, mir: bool| -> RunOut {
        let mut c = Command::new(ir_binary());
        let mut args = vec!["run".to_string(), "probe.ir".to_string()];
        if mir {
            args.push("--backend=mir".to_string());
        }
        c.args(&args).current_dir(dir.path());
        run(&mut c)
    };
    let t = run_one("tree", false);
    let m = run_one("mir", true);
    // native build
    let mut b = Command::new(ir_binary());
    b.args(["build", "probe.ir", "--out=probe_native"])
        .current_dir(dir.path());
    let build = run(&mut b);
    assert_eq!(build.code, 0, "native build failed: {}", build.stderr);
    let mut c = Command::new(dir.path().join("probe_native"));
    c.current_dir(dir.path());
    let n = run(&mut c);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(out.code, 0, "{tier} exit: {}", out.stderr);
        assert_eq!(out.stdout, expected, "{tier} output differs");
    }
}

/// The sorted scope frames: name-sorted rows in one flat store, frame
/// boundaries as row counts (push records, pop truncates), sorted
/// declare with same-frame overwrite (BTreeMap insert semantics), and
/// innermost-first lookup with sorted early exit.
#[test]
fn probe_sorted_frames_on_every_tier() {
    let expected = "\
top: a=2,b=1,c=3
top+inner: a=2,b=1,c=3,a=99,b=20,x=10
lookup a=99
lookup c=3
lookup z=-1
after pop: a=2,b=1,c=3
lookup a=2
overwrite in top: a=7,b=1,c=3
nested push/pop: a=7,b=1,c=3
";
    let dir = Dir::new("probe_frames");
    let body = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/selfhost/stage4-probe-frames.ir"),
    )
    .unwrap();
    dir.write("probe.ir", &body);
    let t = {
        let mut c = Command::new(ir_binary());
        c.args(["run", "probe.ir"]).current_dir(dir.path());
        run(&mut c)
    };
    let m = {
        let mut c = Command::new(ir_binary());
        c.args(["run", "probe.ir", "--backend=mir"])
            .current_dir(dir.path());
        run(&mut c)
    };
    let mut b = Command::new(ir_binary());
    b.args(["build", "probe.ir", "--out=probe_native"])
        .current_dir(dir.path());
    let build = run(&mut b);
    assert_eq!(build.code, 0, "native build failed: {}", build.stderr);
    let mut c = Command::new(dir.path().join("probe_native"));
    c.current_dir(dir.path());
    let n = run(&mut c);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(out.code, 0, "{tier} exit: {}", out.stderr);
        assert_eq!(out.stdout, expected, "{tier} output differs");
    }
}

// ---------------------------------------------------------------------------
// The 4a+4b+4c differential: `ir check --emit=resolve-stable` and
// `--emit=types-stable` vs the .ir analyzer (check-driver.ir) on all
// three tiers
// ---------------------------------------------------------------------------

use ir_hir::{Builtin, Res};

/// The oracle with a chosen dump, cwd pinned to the scratch dir. The
/// types-stable run always carries `--show-modes`: the modes section
/// is part of the compared surface since 4f (it prints after the
/// types dump, so the driver's split-based comparisons stay
/// aligned — on error inputs the CLI denies the print, and so does
/// the driver).
fn oracle(dir: &Dir, emit: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["check", "case.ir", &format!("--emit={emit}")]);
    if emit == "types-stable" {
        c.arg("--show-modes");
    }
    c.current_dir(dir.path());
    run(&mut c)
}

/// The oracle on an arbitrary input path inside the scratch dir (the
/// self-check's input lives in compiler/ so its requires resolve).
/// Same --show-modes rule for the types dump.
fn oracle_file(dir: &Dir, file: &str, emit: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["check", file, &format!("--emit={emit}")]);
    if emit == "types-stable" {
        c.arg("--show-modes");
    }
    c.current_dir(dir.path());
    run(&mut c)
}

/// Build the native check driver once per test-binary run.
fn native_driver() -> PathBuf {
    use std::sync::OnceLock;
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let dir = Dir::new("native");
        install_driver(&dir, "check-driver.ir");
        let build = {
            let mut c = Command::new(ir_binary());
            c.args(["build", "check-driver.ir", "--out=check_native"])
                .current_dir(dir.path())
                .env("NO_COLOR", "1");
            run(&mut c)
        };
        assert_eq!(
            build.code, 0,
            "native check-driver build failed:\n{}{}",
            build.stdout, build.stderr
        );
        let p = dir.path().join("check_native");
        std::mem::forget(dir);
        p
    })
    .clone()
}

// --- the comparison core (no filters — see the module doc) ---

/// One case: the input is written to `case.ir`; the oracle runs both
/// dumps (the types run with --show-modes); the three .ir-analyzer
/// tiers run the check-driver (its stdout holds BOTH dumps plus the
/// modes section on clean runs); everything must agree byte for byte
/// — both dumps, the modes, the FULL stderr (both sides implement
/// every post-parse diagnostic `ir check` emits since 4f), and the
/// exit codes.
fn diff_case(dir: &Dir, tag: &str, src: &str) {
    dir.write("case.ir", src);
    let o_res = oracle(dir, "resolve-stable");
    let o_typ = oracle(dir, "types-stable");
    // the oracle's exit: 1 exactly when its unfiltered stderr holds an
    // error block (warnings do not deny the run) — both oracle runs
    // saw the same program, so assert them against each other too
    let oracle_should_fail = o_res.stderr.contains("error[");
    for (emit, o) in [
        ("resolve-stable", &o_res),
        ("types-stable+show-modes", &o_typ),
    ] {
        assert_eq!(
            o.code,
            if oracle_should_fail { 1 } else { 0 },
            "{tag}: oracle ({emit}) exit code disagrees with its own diagnostics:\n{}",
            o.stderr
        );
    }
    assert_eq!(
        o_res.stderr, o_typ.stderr,
        "{tag}: the two oracle runs disagree on stderr"
    );

    let t = driver_tree(dir, "check-driver.ir");
    let m = driver_mir(dir, "check-driver.ir");
    let n = driver_native(&native_driver(), dir);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        compare_one_tier(tag, tier, out, &o_res, &o_typ);
    }
}

/// The per-tier comparison core of diff_case (also used by the
/// native-only self-check): the resolve dump, the types dump + the
/// modes section, the FULL stderr, and the exit-code assertions
/// (self-consistent AND equal to the oracle's).
fn compare_one_tier(tag: &str, tier: &str, out: &RunOut, o_res: &RunOut, o_typ: &RunOut) {
    // the driver prints resolve-dump then types-dump (+ modes on
    // clean runs); split at the types header
    let split = out.stdout.find("\ntypes ").map(|i| i + 1);
    let (d_res, d_typ) = match split {
        Some(i) => (&out.stdout[..i], &out.stdout[i..]),
        None => panic!(
            "{tag}: {tier} driver output has no types header:\n\
             exit code: {}\n--stderr--\n{}\n--stdout--\n{}",
            out.code,
            &out.stderr[..out.stderr.len().min(4000)],
            &out.stdout[..out.stdout.len().min(2000)]
        ),
    };
    // resolve dump: FULL comparison (narrowing cannot change
    // resolutions)
    assert_eq!(
        o_res.stdout, d_res,
        "{tag}: resolve dump differs oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
        o_res.stdout, d_res
    );
    // types dump + the modes section (the oracle's types run carries
    // --show-modes, so this half matches byte for byte too)
    assert_eq!(
        o_typ.stdout, d_typ,
        "{tag}: types dump + modes differ oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
        o_typ.stdout, d_typ
    );
    // stderr: FULL comparison, no filters, no phantom rule
    assert_eq!(
        o_res.stderr, out.stderr,
        "{tag}: diagnostics differ oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
        o_res.stderr, out.stderr
    );
    // exit: self-consistency, and agreement with the oracle
    let self_should_fail = out.stderr.contains("error[");
    assert_eq!(
        out.code,
        if self_should_fail { 1 } else { 0 },
        "{tag}: {tier} exit code disagrees with its own diagnostics:\n{}",
        out.stderr
    );
    assert_eq!(
        out.code, o_res.code,
        "{tag}: {tier} exit code differs from the oracle's ({} vs {})\n{}",
        out.code, o_res.code, out.stderr
    );
}

/// A smoke differential through the whole 4a pipeline.
#[test]
fn diff_smoke() {
    let dir = Dir::new("smoke");
    install_driver(&dir, "check-driver.ir");
    diff_case(
        &dir,
        "smoke/good",
        "local x = 1.5\nif x then\n    print(\"hi\")\nend\n",
    );
    diff_case(
        &dir,
        "smoke/undefined",
        "local score = 10\nprint(scroe)\n",
    );
    diff_case(
        &dir,
        "smoke/loops",
        "break\ncontinue\n",
    );
}

/// The kind tables: Res kinds and builtin ids pinned to the Rust enums
/// (exhaustive matches — adding a variant fails the compile until the
/// .ir tables are updated).
#[test]
fn res_and_builtin_tables_match_rust() {
    // Res -> (kind number, needs-a, needs-b, needs-s)
    fn res_row(r: &Res) -> i64 {
        match r {
            Res::Global(_) => 1,
            Res::Local(_, _) => 2,
            Res::Builtin(_) => 3,
            Res::NsFunc(_, _) => 4,
            Res::Std(_) => 5,
            Res::Error => 6,
        }
    }
    let _ = res_row(&Res::Global(0));
    let _ = res_row(&Res::Local(0, 0));
    let _ = res_row(&Res::Builtin(Builtin::Print));
    let _ = res_row(&Res::NsFunc(String::new(), String::new()));
    let _ = res_row(&Res::Std(ir_hir::StdFn::StringLen));
    let _ = res_row(&Res::Error);

    // Builtin -> (id, from_name, name) — the from_name alias pairs
    // ("ipairs" and "pairs" both map to Iter) are listed explicitly
    fn builtin_row(b: &Builtin) -> (i64, &'static str) {
        match b {
            Builtin::Print => (1, "print"),
            Builtin::ToString => (2, "tostring"),
            Builtin::ToNumber => (3, "tonumber"),
            Builtin::Copy => (4, "copy"),
            Builtin::TypeOf => (5, "type_of"),
            Builtin::Iter => (6, "ipairs"),
        }
    }
    let mut expected = String::new();
    use std::fmt::Write as _;
    for b in [
        Builtin::Print,
        Builtin::ToString,
        Builtin::ToNumber,
        Builtin::Copy,
        Builtin::TypeOf,
        Builtin::Iter,
    ] {
        let (id, name) = builtin_row(&b);
        writeln!(expected, "{name}\u{1f}{id}").unwrap();
    }
    writeln!(expected, "pairs\u{1f}6").unwrap(); // the from_name alias
    writeln!(expected, "ipairs-alias\u{1f}6").unwrap();

    // StdFn::ALL -> the stdfn.ir name table, in discriminant order,
    // then (slice 4b) each function's RETURN TYPE -> the STD_RET
    // shape table, in Ty::show's vocabulary (same order)
    for (i, f) in ir_hir::stdfn::ALL.iter().enumerate() {
        writeln!(expected, "std\u{1f}{}\u{1f}{}", i, f.full_name()).unwrap();
    }
    for (i, f) in ir_hir::stdfn::ALL.iter().enumerate() {
        writeln!(expected, "stdret\u{1f}{}\u{1f}{}", i, f.ret_ty().show()).unwrap();
    }
    // (slice 4d) the arity triple and the parameter shapes. The
    // Param encoding is pinned by an exhaustive match on the enum;
    // usize::MAX (variadic arity / no max ceiling) prints as -1.
    fn param_char(p: &ir_hir::stdfn::Param) -> char {
        use ir_hir::stdfn::Param::*;
        match p {
            Str => 's',
            Int => 'i',
            OptInt => 'o',
            Num => 'n',
            Arr => 'a',
            Any => 'y',
        }
    }
    fn arity_i64(n: usize) -> i64 {
        if n == usize::MAX {
            -1
        } else {
            n as i64
        }
    }
    fn mutates(f: &ir_hir::stdfn::StdFn) -> bool {
        use ir_hir::stdfn::StdFn::*;
        matches!(f, TableInsert | TableRemove | TableSort | TableReverse)
    }
    for (i, f) in ir_hir::stdfn::ALL.iter().enumerate() {
        writeln!(
            expected,
            "stdarity\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
            i,
            arity_i64(f.arity()),
            arity_i64(f.min_arity()),
            arity_i64(f.max_arity()),
        )
        .unwrap();
    }
    for (i, f) in ir_hir::stdfn::ALL.iter().enumerate() {
        let shapes: String = f.params().iter().map(|p| param_char(p)).collect();
        writeln!(expected, "stdparams\u{1f}{i}\u{1f}{shapes}").unwrap();
    }
    for (i, f) in ir_hir::stdfn::ALL.iter().enumerate() {
        for (j, p) in f.params().iter().enumerate() {
            // stdfn.ir's kind ids are the Param discriminant order + 1
            let id = match p {
                ir_hir::stdfn::Param::Str => 1,
                ir_hir::stdfn::Param::Int => 2,
                ir_hir::stdfn::Param::OptInt => 3,
                ir_hir::stdfn::Param::Num => 4,
                ir_hir::stdfn::Param::Arr => 5,
                ir_hir::stdfn::Param::Any => 6,
            };
            writeln!(
                expected,
                "stdparam\u{1f}{i}\u{1f}{}\u{1f}{id}\u{1f}{}",
                j + 1,
                p.show(),
            )
            .unwrap();
        }
        let n = f.params().len();
        writeln!(expected, "stdparam\u{1f}{i}\u{1f}{}\u{1f}0\u{1f}none", n + 1).unwrap();
    }
    for (i, f) in ir_hir::stdfn::ALL.iter().enumerate() {
        writeln!(
            expected,
            "stdmut\u{1f}{i}\u{1f}{}",
            if mutates(f) { 1 } else { 0 }
        )
        .unwrap();
    }

    let dir = Dir::new("tables");
    install_driver(&dir, "stage4-tables.ir");
    let t = driver_tree(&dir, "stage4-tables.ir");
    assert_eq!(t.code, 0, "tree stderr: {}", t.stderr);
    assert_eq!(
        t.stdout, expected,
        "self-hosted tables differ from the Rust enums"
    );
}

// ---------------------------------------------------------------------------
// Slice 4b, unit 1: the ty.ir type arena, golden against Rust
// ---------------------------------------------------------------------------

/// compiler/ty.ir (the self-hosted type arena) must agree with the
/// Rust `Ty` enum — kind numbers (pinned by the exhaustive match
/// below), show text, structural equality, unify and is_copy — on the
/// fixed battery built by `tests/selfhost/ty-driver.ir`. The expected
/// lines are COMPUTED here from `ir_hir::Ty`, never hand-written, so
/// any Rust-side change (or ty.ir divergence) fails the test. Runs on
/// all three tiers.
#[test]
fn ty_arena_matches_rust() {
    use ir_hir::Ty;
    use std::collections::BTreeMap;

    // The exhaustive kind pin: adding a Ty variant fails this test's
    // compile until compiler/ty.ir's table is updated.
    fn ty_kind(t: &Ty) -> i64 {
        match t {
            Ty::Int => 1,
            Ty::Float => 2,
            Ty::Bool => 3,
            Ty::Str => 4,
            Ty::Nil => 5,
            Ty::Unknown => 6,
            Ty::Opt(_) => 7,
            Ty::Array(_) => 8,
            Ty::Record(_) => 9,
            Ty::Func(_) => 10,
            Ty::Enum(_) => 11,
        }
    }
    let _ = ty_kind(&Ty::Int);

    fn rec(pairs: &[(&str, Ty)]) -> Ty {
        let mut m = BTreeMap::new();
        for (k, v) in pairs {
            m.insert(k.to_string(), v.clone());
        }
        Ty::Record(m)
    }

    // the battery — mirrors ty-driver.ir's constructions exactly
    let optint = Ty::Opt(Box::new(Ty::Int));
    let optoptint = Ty::Opt(Box::new(optint.clone()));
    let arrint = Ty::Array(Box::new(Ty::Int));
    let arrstr = Ty::Array(Box::new(Ty::Str));
    let arroptint = Ty::Array(Box::new(optint.clone()));
    let optarrint = Ty::Opt(Box::new(arrint.clone()));
    let rec1 = rec(&[("a", Ty::Int)]);
    let rec2 = rec(&[("a", Ty::Int), ("b", Ty::Str)]);
    // same map, inserted in the other order (ty-driver's rec2swapped)
    let rec2swapped = {
        let mut m = BTreeMap::new();
        m.insert("b".to_string(), Ty::Str);
        m.insert("a".to_string(), Ty::Int);
        Ty::Record(m)
    };
    let rec3 = rec(&[("a", Ty::Int), ("b", Ty::Int)]);
    let rec4 = rec(&[("a", optint.clone())]);
    let rec5 = rec(&[("z", Ty::Unknown)]);
    let recnest = rec(&[("inner", rec1.clone()), ("n", Ty::Int)]);
    let optrec = Ty::Opt(Box::new(rec2.clone()));
    let func0 = Ty::Func(0);
    let func1 = Ty::Func(1);
    let color = Ty::Enum("Color".into());
    let shape = Ty::Enum("Shape".into());
    // duplicate field insert: the second value wins (BTreeMap insert)
    let recdup = rec(&[("a", Ty::Float)]);

    let mut types: Vec<(&str, Ty)> = vec![
        ("int", Ty::Int),
        ("float", Ty::Float),
        ("bool", Ty::Bool),
        ("str", Ty::Str),
        ("nil", Ty::Nil),
        ("unknown", Ty::Unknown),
        ("optint", optint.clone()),
        ("optoptint", optoptint.clone()),
        ("arrint", arrint.clone()),
        ("arrstr", arrstr.clone()),
        ("arroptint", arroptint.clone()),
        ("optarrint", optarrint.clone()),
        ("rec1", rec1.clone()),
        ("rec2", rec2.clone()),
        ("rec2swapped", rec2swapped.clone()),
        ("rec3", rec3.clone()),
        ("rec4", rec4.clone()),
        ("rec5", rec5.clone()),
        ("recnest", recnest.clone()),
        ("optrec", optrec.clone()),
        ("func0", func0.clone()),
        ("func1", func1.clone()),
        ("color", color.clone()),
        ("shape", shape.clone()),
        ("recdup", recdup.clone()),
    ];
    let get = |name: &str| -> Ty {
        types
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, t)| t.clone())
            .unwrap()
    };

    let mut expected = String::new();
    use std::fmt::Write as _;
    for (name, t) in &types {
        writeln!(expected, "kind {name} {}", ty_kind(t)).unwrap();
        writeln!(expected, "show {name} {}", t.show()).unwrap();
        writeln!(expected, "copy {name} {}", if t.is_copy() { "true" } else { "false" }).unwrap();
    }
    for (a, b) in [
        ("int", "int"),
        ("int", "float"),
        ("float", "float"),
        ("str", "str"),
        ("nil", "nil"),
        ("unknown", "unknown"),
        ("unknown", "int"),
        ("optint", "optint"),
        ("optint", "int"),
        ("optint", "optoptint"),
        ("arrint", "arrint"),
        ("arrint", "arrstr"),
        ("arroptint", "arroptint"),
        ("rec1", "rec1"),
        ("rec1", "rec2"),
        ("rec2", "rec2swapped"),
        ("rec2", "rec3"),
        ("rec2", "rec4"),
        ("recnest", "recnest"),
        ("recnest", "rec2"),
        ("func0", "func0"),
        ("func0", "func1"),
        ("color", "color"),
        ("color", "shape"),
        ("color", "str"),
        ("recdup", "rec1"),
        ("recdup", "recdup"),
    ] {
        writeln!(
            expected,
            "eq {a} {b} {}",
            if get(a) == get(b) { "true" } else { "false" }
        )
        .unwrap();
    }
    for (a, b) in [
        ("int", "int"),
        ("int", "float"),
        ("unknown", "int"),
        ("int", "unknown"),
        ("unknown", "unknown"),
        ("nil", "optint"),
        ("optint", "nil"),
        ("nil", "int"),
        ("optint", "optint"),
        ("int", "optint"),
        ("optint", "float"),
        ("optint", "optoptint"),
        ("optrec", "rec2"),
        ("rec2", "optrec"),
        ("optrec", "rec1"),
        ("rec1", "rec1"),
        ("rec1", "rec2"),
        ("rec2", "rec2swapped"),
        ("rec2", "rec3"),
        ("rec2", "rec4"),
        ("rec4", "optint"),
        ("rec5", "rec1"),
        ("rec1", "rec5"),
        ("arrint", "arrint"),
        ("arrint", "arrstr"),
        ("arroptint", "arrint"),
        ("func0", "func0"),
        ("func0", "func1"),
        ("func0", "int"),
        ("color", "color"),
        ("color", "shape"),
        ("color", "int"),
        ("recdup", "recdup"),
        ("str", "str"),
        ("str", "int"),
    ] {
        let u = Ty::unify(&get(a), &get(b));
        let text = u.map(|t| t.show()).unwrap_or_else(|| "none".into());
        writeln!(expected, "unify {a} {b} {text}").unwrap();
    }
    types.clear(); // silence the unused-mut style lint on the vec

    // the driver, all three tiers
    let dir = Dir::new("ty_golden");
    install_driver(&dir, "ty-driver.ir");
    let t = driver_tree(&dir, "ty-driver.ir");
    assert_eq!(t.code, 0, "tree stderr: {}", t.stderr);
    assert_eq!(t.stdout, expected, "tree tier differs from the Rust Ty battery");
    let m = driver_mir(&dir, "ty-driver.ir");
    assert_eq!(m.code, 0, "mir stderr: {}", m.stderr);
    assert_eq!(m.stdout, expected, "mir tier differs from the Rust Ty battery");
    let mut b = Command::new(ir_binary());
    b.args(["build", "ty-driver.ir", "--out=ty_native"])
        .current_dir(dir.path());
    let build = run(&mut b);
    assert_eq!(build.code, 0, "native build failed: {}", build.stderr);
    let mut c = Command::new(dir.path().join("ty_native"));
    c.current_dir(dir.path());
    let n = run(&mut c);
    assert_eq!(n.code, 0, "native stderr: {}", n.stderr);
    assert_eq!(n.stdout, expected, "native tier differs from the Rust Ty battery");
}

// ---------------------------------------------------------------------------
// The corpus differential
// ---------------------------------------------------------------------------

/// Recursively collect `*.ir` under `root` (relative display names for
/// tags).
fn collect_ir(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|x| x.to_str()) == Some("ir") {
                let body = std::fs::read_to_string(&p).unwrap();
                let name = p
                    .strip_prefix(root.parent().unwrap_or(root))
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((name, body));
            }
        }
    }
    out.sort();
    out
}

/// The whole UI tree. Every case is just an input to `ir check`:
/// run-pass and panic cases type-check the same way. The modules/
/// cases need their sibling module files, so they run through
/// diff_module_case; everything else is a single file.
#[test]
fn diff_ui_corpus() {
    let dir = Dir::new("ui");
    install_driver(&dir, "check-driver.ir");
    let mut cases: Vec<(String, String)> = Vec::new();
    for sub in ["compile-fail", "run-pass", "memory", "panics"] {
        cases.extend(collect_ir(
            &repo_root().join("crates/ir-driver/tests/ui").join(sub),
        ));
    }
    assert!(
        cases.len() >= 40,
        "the UI corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    // the modules cases with their data trees
    let ui = repo_root().join("crates/ir-driver/tests/ui/modules");
    for main in ["modules.ir", "diamond.ir"] {
        let body = std::fs::read_to_string(ui.join(main)).unwrap();
        let mut files: Vec<(String, String)> = Vec::new();
        for p in collect_ir(&ui.join("data")) {
            files.push((format!("data/{}", p.1.trim_start_matches("modules/")), p.1));
        }
        // collect_ir returns (repo-relative-name, body); rebuild the
        // data/ relative names
        files.clear();
        for entry in std::fs::read_dir(ui.join("data")).unwrap().flatten() {
            let p = entry.path();
            if p.extension().and_then(|x| x.to_str()) == Some("ir") {
                let name = format!("data/{}", p.file_name().unwrap().to_string_lossy());
                files.push((name.clone(), std::fs::read_to_string(&p).unwrap()));
            }
        }
        diff_module_case(&dir, &format!("modules/{main}"), &files, &body);
    }
    eprintln!("stage4/ui: {} single cases + modules ok (3 tiers each)", cases.len());
}

#[test]
fn diff_examples_corpus() {
    let dir = Dir::new("examples");
    install_driver(&dir, "check-driver.ir");
    let cases = collect_ir(&repo_root().join("examples"));
    let cases: Vec<(String, String)> = cases
        .into_iter()
        .filter(|(name, _)| !name.starts_with("examples/modules/"))
        .collect();
    assert!(
        cases.len() >= 9,
        "the examples corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    // the modules example: main.ir requires ./util
    let memod = repo_root().join("examples/modules");
    let main = std::fs::read_to_string(memod.join("main.ir")).unwrap();
    let util = std::fs::read_to_string(memod.join("util.ir")).unwrap();
    diff_module_case(
        &dir,
        "examples/modules/main.ir",
        &[("util.ir".to_string(), util)],
        &main,
    );
    eprintln!("stage4/examples: {} cases ok (3 tiers each)", cases.len());
}

/// A module case: `main` becomes case.ir and every (rel-path, body)
/// sibling is written at its relative path, so requires resolve inside
/// the scratch dir exactly like the corpus checkout.
fn diff_module_case(dir: &Dir, tag: &str, files: &[(String, String)], main: &str) {
    for (rel, body) in files {
        dir.write(rel, body);
    }
    diff_case(dir, tag, main);
}

/// The slice-4a battery: every behavior this slice owns, with the
/// tricky corners called out. Each case runs through diff_case (the
/// oracle vs all three tiers).
#[test]
fn diff_4a_battery() {
    let dir = Dir::new("battery");
    install_driver(&dir, "check-driver.ir");
    let cases: Vec<(&str, String)> = vec![
        // IR0101 with and without a suggestion
        ("undef-suggest", "local score = 10\nprint(scroe)\n".into()),
        ("undef-no-suggest", "print(zzzzzzzzzz)\n".into()),
        ("undef-plain", "print(total)\n".into()),
        // suggestion tie-break: ab and ac are both distance 1 from ad;
        // the first name in scope order (sorted within the frame) wins
        (
            "suggest-tiebreak",
            "local ab = 1\nlocal ac = 2\nprint(ad)\n".into(),
        ),
        // shadowing: inner blocks, loop variables, params over globals
        (
            "shadow-inner-block",
            "local x = 1\nif true then\n    local x = 2\n    print(x)\nend\nprint(x)\n".into(),
        ),
        (
            "shadow-loop-var",
            "local i = 1\nfor i = 1, 3 do\n    print(i)\nend\nprint(i)\n".into(),
        ),
        (
            "param-shadows-global",
            "g = 1\nfunction f(g)\n    return g\nend\nprint(f(2))\n".into(),
        ),
        // a second top-level `local v` reuses the hoisted global slot
        // (the FIRST declaration's span is the slot's)
        ("two-local-same-name", "local v = 1\nlocal v = 2\nprint(v)\n".into()),
        // top-level locals are hoisted: a use BEFORE the line resolves
        ("use-before-local-decl", "print(x)\nlocal x = 1\n".into()),
        // assignment targets at the top level hoist as globals too
        ("use-before-assign", "print(x)\nx = 1\n".into()),
        // drop: resolved res row, and undefined with NO help line
        ("drop-ok-and-undef", "local x = 1\ndrop x\ndrop y\n".into()),
        // break/continue outside loops, inside each loop form, inside
        // an if inside a loop
        ("break-continue-outside", "break\ncontinue\n".into()),
        (
            "break-continue-inside",
            "while true do\n    break\nend\nfor i = 1, 2 do\n    continue\nend\nrepeat\n    break\nuntil false\n".into(),
        ),
        (
            "break-in-if-in-loop",
            "while true do\n    if true then\n        break\n    end\nend\n".into(),
        ),
        // diagnostic order: function bodies in fid order, then main
        (
            "diag-order-fns-then-main",
            "function a()\n    return aa\nend\nfunction b()\n    return bb\nend\nprint(cc)\n".into(),
        ),
        // local functions: self-recursion, params, the empty scope
        // (a local function CANNOT see globals — the Rust quirk), and
        // one local function inside a function body
        (
            "local-fn-selfrec",
            "local function fact(n)\n    if n <= 1 then\n        return 1\n    end\n    return n * fact(n - 1)\nend\nprint(fact(5))\n".into(),
        ),
        (
            "local-fn-no-globals",
            "g = 5\nlocal function f()\n    return g\nend\n".into(),
        ),
        (
            "local-fn-in-fn",
            "function outer()\n    local function inner(x)\n        return x\n    end\n    return inner(1)\nend\nprint(outer())\n".into(),
        ),
        (
            "local-fn-params",
            "local function f(a, b, c)\n    return a + b + c\nend\nprint(f(1, 2, 3))\n".into(),
        ),
        // namespaces: methods (implicit self on the BASE span), dotted
        // declarations, two namespaces with the same method (the first
        // in sorted order wins), an unknown method (IR0440)
        (
            "ns-methods",
            "local Account = {}\nfunction Account:new(o)\n    return { owner = o }\nend\nfunction Account:hi()\n    return self.owner\nend\nlocal a = Account:new(\"x\")\nprint(a:hi())\n".into(),
        ),
        (
            "ns-dotted-decl",
            "local A = {}\nfunction A.f()\n    return 1\nend\nprint(A.f())\n".into(),
        ),
        (
            "ns-two-same-method",
            "local A = {}\nlocal B = {}\nfunction A:run()\n    return 1\nend\nfunction B:run()\n    return 2\nend\nlocal a = {}\nprint(a:run())\n".into(),
        ),
        ("method-unknown", "local a = {}\nprint(a:nope())\n".into()),
        // std namespaces: dotted calls resolve; a local shadowing the
        // namespace name suppresses the std path (falls to the field
        // path with its IR0410)
        ("dotted-std", "local s = string.upper(\"a\")\nprint(s)\n".into()),
        ("std-shadowed-by-local", "local string = 1\nprint(string.upper(\"a\"))\n".into()),
        // math.pi / math.e short-circuit before the base is checked
        ("math-pi", "local x = math.pi\nprint(x)\n".into()),
        ("math-pi-shadowed", "local math = 1\nlocal x = math.pi\n".into()),
        // builtins, including ipairs referenced as a value (the Iter
        // misuse diagnostic IR0304 is compared since 4d)
        (
            "builtins",
            "print(1)\nlocal s = tostring(1)\nlocal n = tonumber(\"1\")\nlocal c = copy(s)\nlocal t = type_of(s)\n".into(),
        ),
        ("ipairs-as-value", "local it = ipairs({1})\n".into()),
        // iterfor: both ipairs and pairs forms (pairs resolves to the
        // same Iter builtin)
        (
            "iterfor-pairs",
            "local xs = { \"a\" }\nfor k, v in ipairs(xs) do\n    print(k)\nend\nfor k, v in pairs(xs) do\n    print(k)\nend\n".into(),
        ),
        // `is` with a known and an unknown type (the unknown one's
        // help text carries Rust's literal `{}` quirk)
        (
            "is-known-and-unknown",
            "type Color = Red | Green\nlocal x = 1\nif x is Color then\n    print(x)\nend\nif x is Foo then\n    print(x)\nend\n".into(),
        ),
        // a re-declared type name replaces the variant list
        (
            "typedecl-redeclared",
            "type T = A | B\ntype T = C\nlocal x = 1\nif x is T then\n    print(x)\nend\n".into(),
        ),
        // the double IR0101 quirk: x.y(1) with x undefined checks the
        // base twice
        ("double-visit-field-call", "local a = undef.f(1)\n".into()),
        // an undefined assignment target inside a function body reads
        // as an undefined variable
        ("undef-assign-in-fn", "function f()\n    y = 1\nend\n".into()),
        ("call-of-undefined", "g(1)\n".into()),
        // nested blocks with locals at several levels
        (
            "nested-scopes",
            "local a = 1\nif a then\n    local b = 2\n    if b then\n        local c = 3\n        print(c)\n    end\n    print(b)\nend\nprint(a)\n".into(),
        ),
        // recovery cascades: an error-recovered AST still resolves
        // (IR0101s after parse errors)
        (
            "recovery-cascade",
            "if x do\n    print(x)\nend\nprint(zzz)\nlocal y = 1\nprint(y)\n".into(),
        ),
    ];
    for (name, body) in &cases {
        diff_case(&dir, &format!("battery/{name}"), body);
    }
    eprintln!("stage4/battery: {} cases ok (3 tiers each)", cases.len());
}

/// The slice-4b battery: every typing behavior this slice owns — each
/// diagnostic code (all its message shapes), the optional/array/
/// record mismatch families, annotation errors, return-type
/// unification, the multi-round fixpoint, recursion and mutual
/// recursion, shadowing, Unknown propagation, method sugar, builtin
/// refinement, and the round-structure quirks (discarded round-1
/// diagnostics, the local-function return quirk, the fixed
/// cross-function parameter isolation). Each case runs through
/// diff_case (both dumps + filtered stderr + exit codes, three tiers).
#[test]
fn diff_4b_battery() {
    let dir = Dir::new("battery4b");
    install_driver(&dir, "check-driver.ir");
    let cases: Vec<(&str, String)> = vec![
        // ---- IR0301: int/float cannot be combined directly
        ("int-float-mix", "local x = 1 + 1.5\n".into()),
        ("float-int-mix", "local x = 1.5 - 1\n".into()),
        ("int-float-mul", "local x = 2 * 2.5\n".into()),
        ("int-float-cmp-ok", "local x = 1 < 2\nlocal y = 1.5 < 2.5\n".into()),
        // ---- IR0302: comparison mismatch
        ("cmp-int-string", "local x = 1 < \"a\"\n".into()),
        ("cmp-string-int", "local x = \"a\" <= 1\n".into()),
        ("cmp-int-float", "local x = 1 > 1.5\n".into()),
        // ---- IR0303: user-call shapes
        (
            "user-arity-few",
            "function f(a, b)\n    return a\nend\nlocal x = f(1)\n".into(),
        ),
        (
            "user-arity-many",
            "function f(a)\n    return a\nend\nlocal x = f(1, 2)\n".into(),
        ),
        (
            "user-arity-one",
            "function f(a)\n    return a\nend\nlocal x = f()\n".into(),
        ),
        (
            "user-arg-type",
            "function f(n: int)\n    return n + 1\nend\nlocal x = f(\"s\")\n".into(),
        ),
        (
            // the string-parameter help variant
            "user-arg-str-help",
            "function greet(who: string)\n    return \"hi \" .. who\nend\ngreet(42)\n".into(),
        ),
        (
            // propagated parameter types meet a wrong argument
            "user-arg-propagated",
            "function add(a, b)\n    return a + b\nend\nlocal x = add(1, 2)\nlocal y = add(1, \"s\")\n".into(),
        ),
        (
            // record argument mismatch (propagated record param)
            "user-arg-record",
            "function get(p)\n    return p.x\nend\nlocal a = get({ x = 1, y = 2 })\nlocal b = get({ z = 3 })\n".into(),
        ),
        // ---- IR0303: array index type
        (
            "index-non-int",
            "local xs = { 1, 2 }\nlocal v = xs[\"a\"]\n".into(),
        ),
        // ---- IR0303: method receiver shape (the namespace's `new`)
        (
            "method-recv-shape",
            "local Account = {}\nfunction Account:new(o)\n    return { owner = o, balance = 0 }\nend\nfunction Account:hi()\n    return self.owner\nend\nlocal p = { x = 1 }\nprint(p:hi())\n".into(),
        ),
        // ---- IR0303: builtin arity (4b owns the fixed-arity builtins)
        ("tostring-arity-0", "local s = tostring()\n".into()),
        ("tostring-arity-2", "local s = tostring(1, 2)\n".into()),
        ("tonumber-arity-2", "local n = tonumber(\"1\", 2)\n".into()),
        ("copy-arity-0", "local c = copy()\n".into()),
        // ---- IR0304: callee not a function
        (
            "local-not-a-fn",
            "function f()\n    local x = 1\n    return x()\nend\n".into(),
        ),
        (
            "global-not-a-fn",
            "x = 1\nlocal y = x()\n".into(),
        ),
        (
            "field-not-a-fn",
            "local t = { n = 1 }\nlocal y = t.n()\n".into(),
        ),
        (
            "expr-not-a-fn",
            "local xs = { 1 }\nlocal y = xs[1]()\n".into(),
        ),
        // ---- IR0305: annotation vs init
        ("ann-int-float", "local x: int = 1.5\n".into()),
        ("ann-string-int", "local s: string = 42\n".into()),
        ("ann-array-int", "local a: int[] = 1\n".into()),
        ("ann-opt-ok", "local xs = { 1 }\nlocal v: int? = xs[1]\n".into()),
        ("ann-opt-bad", "local xs = { \"s\" }\nlocal v: int? = xs[1]\n".into()),
        // ---- IR0306: record shape reassignment
        ("shape-rename", "local p = { x = 1, y = 2 }\np = { a = 1, b = 2 }\n".into()),
        ("shape-one-renamed", "local p = { x = 1, y = 2 }\np = { x = 1, z = 2 }\n".into()),
        ("shape-field-type", "local p = { x = 1, y = 2 }\np = { x = 1.5, y = 2 }\n".into()),
        ("shape-extra-field", "local p = { x = 1, y = 2 }\np = { x = 1, y = 2, z = 3 }\n".into()),
        ("shape-same-ok", "local p = { x = 1, y = 2 }\np = { y = 3, x = 4 }\nprint(p.x)\n".into()),
        (
            "shape-in-fn",
            "function f()\n    local p = { x = 1 }\n    p = { y = 2 }\nend\n".into(),
        ),
        (
            // Unknown sides are skipped (recursion keeps Unknown)
            "shape-unknown-skip",
            "function mk(x)\n    if x > 0 then\n        return { x = x, y = 0 }\n    end\n    return { x = 0, y = 0 }\nend\nlocal p = mk(1)\np = mk(2)\nprint(p.x)\n".into(),
        ),
        // ---- IR0410: fields
        (
            "field-missing-suggest",
            "local a = { owner = \"Ada\", balance = 0 }\nprint(a.balnce)\n".into(),
        ),
        ("field-missing-note", "local a = { zz = 1 }\nprint(a.nothinglikethis)\n".into()),
        ("field-on-int", "local n = 1\nprint(n.x)\n".into()),
        ("field-on-string", "local s = \"x\"\nprint(s.x)\n".into()),
        ("field-on-array", "local xs = { 1 }\nprint(xs.x)\n".into()),
        ("record-by-position", "local p = { x = 1 }\nprint(p[1])\n".into()),
        // ---- IR0440: methods
        (
            "method-unknown-suggest",
            "local A = {}\nfunction A:deposit(v)\n    return v\nend\nlocal a = {}\nprint(a:deposot(1))\n".into(),
        ),
        (
            "method-unknown-list",
            "local A = {}\nfunction A:deposit(v)\n    return v\nend\nlocal a = {}\nprint(a:zzzzzzzz(1))\n".into(),
        ),
        ("method-no-methods", "local a = {}\nprint(a:anything())\n".into()),
        // ---- IR0604: static bad operations
        ("bin-generic", "local x = \"a\" - 1\n".into()),
        ("bin-bool-plus", "local x = true + 1\n".into()),
        ("concat-int", "local s = 1 .. \"a\"\n".into()),
        ("concat-int-left", "local s = \"a\" .. 1\n".into()),
        ("un-neg-bool", "local x = -true\n".into()),
        ("un-len-record", "local p = { x = 1 }\nlocal n = #p\n".into()),
        ("index-int", "local n = 1\nlocal v = n[1]\n".into()),
        ("index-bool", "local b = true\nlocal v = b[0]\n".into()),
        ("table-heterogeneous", "local xs = { 1, \"a\" }\n".into()),
        ("table-hetero-three", "local xs = { 1, \"a\", true }\n".into()),
        ("table-same-unify", "local xs = { 1, 2, 3 }\nprint(xs[1])\n".into()),
        // ---- IR0001: closures
        ("closure", "local f = function(x)\n    return x\nend\n".into()),
        // ---- typing behaviors
        ("index-int-opt", "local xs = { 1, 2 }\nlocal v = xs[1]\nprint(v)\n".into()),
        ("index-str-opt", "local s = \"abc\"\nlocal c = s[1]\nprint(c)\n".into()),
        ("numfor-var-int", "for i = 1, 3 do\n    print(i)\nend\n".into()),
        ("numfor-var-float", "for i = 1.0, 3 do\n    print(i)\nend\n".into()),
        (
            // mid-block `return` does not contribute to the collected
            // return type (the Rust quirk): only trailing rets count
            "ret-midblock-quirk",
            "function f(c)\n    if c then\n        return 5\n        print(1)\n    end\n    print(2)\nend\nlocal x = f(1)\n".into(),
        ),
        (
            // return unification: int and int? unify to int?
            "ret-unify-opt",
            "function f(xs)\n    if xs then\n        return 1\n    end\n    return xs[0]\nend\nlocal x = f(1)\n".into(),
        ),
        (
            // failed return unification keeps the FIRST type
            "ret-unify-fail-keeps-first",
            "function f(c)\n    if c then\n        return 1\n    end\n    return 1.5\nend\nlocal x = f(1)\n".into(),
        ),
        (
            // multi-round: propagation through two functions
            "propagate-chain",
            "function g(n)\n    return n + 1\nend\nfunction f(n)\n    return g(n) * 2\nend\nlocal x = f(3)\nprint(x)\n".into(),
        ),
        (
            // recursion keeps Unknown (no fixpoint)
            "recursion-unknown",
            "function fact(n)\n    if n <= 1 then\n        return 1\n    end\n    return n * fact(n - 1)\nend\nlocal x = fact(5)\nprint(x)\n".into(),
        ),
        (
            // mutual recursion: both rets Unknown
            "mutual-recursion",
            "function is_even(n)\n    if n == 0 then\n        return true\n    end\n    return is_odd(n - 1)\nend\nfunction is_odd(n)\n    if n == 0 then\n        return false\n    end\n    return is_even(n - 1)\nend\nprint(is_even(4))\n".into(),
        ),
        (
            // shadowing: param over global, block over param
            "shadow-typing",
            "g = 1\nfunction f(g)\n    local x = g\n    if x then\n        local g = \"s\"\n        print(g)\n    end\n    return g\nend\nlocal r = f(2)\nprint(r)\n".into(),
        ),
        (
            // a second top-level `local v` reuses the hoisted slot
            "two-locals-same-slot",
            "local v = 1\nlocal v = \"s\"\nprint(v)\n".into(),
        ),
        (
            // assignment type-flow into an Unknown local
            "assign-type-flow",
            "function f()\n    local v\n    v = 1\n    return v + 1\nend\nprint(f())\n".into(),
        ),
        (
            // the FIXED cross-function parameter isolation (the
            // scopes[0] leak this slice repaired in Rust)
            "param-isolation",
            "function f(a)\n    return 1\nend\nfunction g()\n    return a\nend\n".into(),
        ),
        // ---- method sugar and std typing
        ("sugar-string-upper", "local s = \"hi\"\nprint(s:upper())\n".into()),
        ("sugar-array-insert", "local xs = { 1 }\nxs:insert(2)\nprint(xs[1])\n".into()),
        ("sugar-append-alias", "local xs = { 1 }\nxs:append(2)\nprint(#xs)\n".into()),
        ("sugar-math-abs", "local n = (-2.5):abs()\nprint(n)\n".into()),
        ("sugar-opt-recv", "local xs = { 1 }\nlocal v = xs[1]\nprint(v:abs())\n".into()),
        ("dotted-std-typing", "local n = math.sqrt(2.0)\nlocal s = string.upper(\"x\")\nlocal b = io.write_file(\"/tmp/none\", \"x\")\nprint(n, s, b)\n".into()),
        (
            // string.format's minimum is one argument — legal, no
            // diagnostics (the variadic extras are 4d-tested too)
            "dotted-std-format-min",
            "local s = string.format(\"x\")\nprint(s)\n".into(),
        ),
        ("tonumber-refine-str", "local n = tonumber(\"1\")\nprint(n)\n".into()),
        (
            "tonumber-refine-int",
            "function f(x)\n    return x\nend\nlocal i = f(1)\nlocal n = tonumber(i)\nprint(n)\n".into(),
        ),
        ("tostring-str", "local s = tostring(1)\nprint(s .. \"!\")\n".into()),
        ("typeof-str", "local s = type_of(1)\nprint(s)\n".into()),
        ("math-pi-e", "local x = math.pi\nlocal y = math.e\nprint(x + y)\n".into()),
        ("math-shadowed", "local math = 1\nlocal x = math.pi\n".into()),
        (
            // namespace classes end to end (the lib.rs golden shape)
            "namespace-class-full",
            "local Account = {}\nfunction Account.new(owner)\n    return { owner = owner, balance = 0 }\nend\nfunction Account:deposit(amount)\n    self.balance = self.balance + amount\nend\nfunction Account:describe()\n    return self.owner .. \" has \" .. tostring(self.balance)\nend\nlocal a = Account.new(\"Ada\")\na:deposit(50)\na:deposit(25)\nprint(a:describe())\n".into(),
        ),
        (
            // `is` types (known + unknown) and enum annotations
            "is-and-enums",
            "type Color = Red | Green\nlocal x = 1\nif x is Color then\n    print(x)\nend\nif x is Foo then\n    print(x)\nend\n".into(),
        ),
        (
            // enum-typed annotations resolve through the hoisted
            // `type` table (declared AFTER use stays unknown — the
            // incremental hoist)
            "enum-ann-order",
            "function f(c: Color)\n    return c\nend\ntype Color = Red | Green\nlocal x = f(1)\n".into(),
        ),
        (
            // and/or unify their arm types
            "and-or-typing",
            "local a = true and false\nlocal xs = { 1 }\nlocal v = xs[1]\nlocal b = v or 0\nprint(a, b)\n".into(),
        ),
        (
            // round-structure fidelity: round-1/C0 diagnostics are
            // discarded (an error that only exists with Unknown types
            // must not survive into the final output)
            "round-discard",
            "function f(a)\n    return a + 1\nend\nlocal x = f(1)\nprint(x)\n".into(),
        ),
        (
            // `local function`: the binding is a function value; the
            // return type is collected on the FIRST analysis only
            // (later rounds re-check the body but never re-collect —
            // the Rust quirk, pinned by the types dump)
            "local-fn-ret-quirk",
            "local function inc(x)\n    return x + 1\nend\nlocal y = inc(1)\nprint(y)\n".into()),
        (
            "local-fn-selfrec",
            "local function fact(n)\n    if n <= 1 then\n        return 1\n    end\n    return n * fact(n - 1)\nend\nprint(fact(5))\n".into(),
        ),
        (
            "local-fn-annotated",
            "local function f(x: int): int\n    return x * 2\nend\nprint(f(21))\n".into(),
        ),
        (
            // ipairs/pairs loop variables: index int, value T?
            "iterfor-typing",
            "local xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    print(k)\nend\nfor k, v in pairs(xs) do\n    print(v)\nend\n".into(),
        ),
        (
            // generic iterators keep the value Unknown
            "iterfor-generic",
            "local xs = { 1 }\nfor k, v in xs do\n    print(v)\nend\n".into(),
        ),
        (
            // compound assignment does no type flow
            "compound-no-flow",
            "function f()\n    local v\n    v += 1\n    return v\nend\n".into(),
        ),
    ];
    for (name, body) in &cases {
        diff_case(&dir, &format!("battery4b/{name}"), body);
    }
    eprintln!("stage4/battery4b: {} cases ok (3 tiers each)", cases.len());
}

/// The slice-4c battery: every narrowing shape. The MUST-narrow side
/// (arm, else-arm, each early-exit kind, nested frames, ipairs value
/// variables, the propagation of narrowed types into params) and the
/// must-NOT-narrow side (or/and chains, elseif arms, while/repeat
/// bodies, fields and index expressions, non-Opt slots, function
/// boundaries, user `exit` fields) — each pinned with the exact
/// diagnostics Rust emits (the suppressed IR0604s are as much the
/// contract as the kept ones).
#[test]
fn diff_4c_battery() {
    let dir = Dir::new("battery4c");
    install_driver(&dir, "check-driver.ir");
    let cases: Vec<(&str, String)> = vec![
        // ---- arms ----
        // the basic then-arm: x narrows to int, no diagnostic
        (
            "arm-basic",
            "local x: int? = nil\nif x ~= nil then\n    local a = x + 1\n    print(a)\nend\n".into(),
        ),
        // operand order: nil on the left narrows the right var
        (
            "arm-reversed",
            "local x: int? = nil\nif nil ~= x then\n    local a = x + 1\n    print(a)\nend\n".into(),
        ),
        // one `not` unwrap by double inversion
        (
            "arm-not-eq",
            "local x: int? = nil\nif not (x == nil) then\n    local a = x + 1\n    print(a)\nend\n".into(),
        ),
        // the then-arm of `x == nil` knows nothing (x IS nil there):
        // the IR0604 stays
        (
            "arm-eq-nil-side",
            "local x: int? = nil\nif x == nil then\n    local a = x + 1\nend\n".into(),
        ),
        // the else arm narrows on the inverse of the condition
        (
            "else-of-eq",
            "local x: int? = nil\nif x == nil then\n    print(\"nil\")\nelse\n    local a = x + 1\nend\n".into(),
        ),
        // ...and the else arm of `x ~= nil` is the nil side: no narrow
        (
            "else-of-ne",
            "local x: int? = nil\nif x ~= nil then\n    print(\"some\")\nelse\n    local a = x + 1\nend\n".into(),
        ),
        // `not (x ~= nil)` then-arm is the nil side
        (
            "arm-not-ne",
            "local x: int? = nil\nif not (x ~= nil) then\n    local a = x + 1\nend\n".into(),
        ),
        // ---- must NOT narrow: shapes ----
        // or-chains and and-chains narrow nothing
        (
            "or-chain-no",
            "local x: int? = nil\nif x ~= nil or x == 5 then\n    local a = x + 1\nend\n".into(),
        ),
        (
            "and-chain-no",
            "local x: int? = nil\nif x ~= nil and x > 2 then\n    local a = x + 1\nend\n".into(),
        ),
        // elseif arms never narrow (only arm 0)
        (
            "elseif-no",
            "local x: int? = nil\nif 1 == 2 then\n    print(\"a\")\nelseif x ~= nil then\n    local a = x + 1\nend\n".into(),
        ),
        // the else arm of an if with elseifs narrows on the inverse of
        // the FIRST condition (sound: reaching else means arm 0 was
        // false) — even though the elseif was in between
        (
            "else-with-elseif",
            "local x: int? = nil\nif x == nil then\n    print(\"n\")\nelseif 1 == 2 then\n    print(\"e\")\nelse\n    local a = x + 1\nend\n".into(),
        ),
        // while bodies and repeat bodies never narrow
        (
            "while-no",
            "local x: int? = nil\nwhile x ~= nil do\n    local a = x + 1\n    break\nend\n".into(),
        ),
        (
            "repeat-no",
            "local x: int? = 1\nrepeat\n    x += 0\nuntil x == nil\nprint(x)\n".into(),
        ),
        // fields and index expressions are not narrowable (only plain
        // vars): the IR0604s stay
        (
            "field-no",
            "local t = { f = 1 }\nif t.f ~= nil then\n    local a = t.f\n    print(a)\nend\n".into(),
        ),
        (
            "index-no",
            "local xs = { 1 }\nif xs[1] ~= nil then\n    local a = xs[1] + 1\n    print(a)\nend\n".into(),
        ),
        // a non-Opt slot has nothing to narrow (int ~= nil: fine, no
        // change, no crash)
        (
            "non-opt-no",
            "local i = 1\nif i ~= nil then\n    local a = i + 1\n    print(a)\nend\n".into(),
        ),
        // ---- early-exit guards: every exit kind ----
        // the lib.rs battery, verbatim
        (
            "guard-return",
            "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nprint(v + 1)\n".into(),
        ),
        // a trailing `return <value>` is a Block::ret — narrows the
        // same way, and the trailing `return v * 2` is checked while
        // the frame is still held
        (
            "guard-return-value",
            "function first_or(xs: int[]): int\n    local v = xs[3]\n    if v == nil then\n        return -1\n    end\n    return v * 2\nend\nprint(first_or({ 1, 2 }))\n".into(),
        ),
        // os.exit never returns (the REAL std one)
        (
            "guard-os-exit",
            "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    os.exit(3)\nend\nprint(v + 1)\n".into(),
        ),
        // break/continue guards narrow the rest of the loop body
        (
            "guard-break",
            "local xs = { 1, 2 }\nlocal i = 1\nwhile i <= 3 do\n    local v = xs[i]\n    if v == nil then\n        break\n    end\n    print(v + 1)\n    i += 1\nend\n".into(),
        ),
        (
            "guard-continue",
            "local xs = { 1, 2 }\nlocal sum = 0\nfor j = 1, 4 do\n    local v = xs[j]\n    if v == nil then\n        continue\n    end\n    sum += v\nend\nprint(sum)\n".into(),
        ),
        // a guard that only prints narrows nothing (IR0604 stays)
        (
            "guard-non-exiting",
            "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    print(\"nil\")\nend\nprint(v + 1)\n".into(),
        ),
        // a user record field named `exit` is NOT os.exit: no narrow,
        // IR0304 on the call, IR0604 after it
        (
            "guard-user-exit-field",
            "local os = { exit = 1 }\nlocal x: int? = nil\nif x == nil then\n    os.exit(3)\nend\nprint(x + 1)\n".into(),
        ),
        // a local function named exit is not os.exit either
        (
            "guard-local-exit-fn",
            "local function exit()\n    return 1\nend\nlocal x: int? = nil\nif x == nil then\n    exit()\nend\nprint(x + 1)\n".into(),
        ),
        // a guard whose arm condition is x ~= nil proves x IS nil
        // after it — Opt stays, nothing narrows
        (
            "guard-neq-arm",
            "local x: int? = nil\nif x ~= nil then\n    return\nend\nprint(x + 1)\n".into(),
        ),
        // two guards in a row: both frames live for the rest
        (
            "guard-two-vars",
            "local x: int? = nil\nlocal y: int? = nil\nif x == nil then\n    return\nend\nif y == nil then\n    return\nend\nprint(x + y)\n".into(),
        ),
        // a guard INSIDE an if arm narrows the rest of that arm
        (
            "guard-inside-arm",
            "local x: int? = nil\nlocal y: int? = nil\nif x ~= nil then\n    if y == nil then\n        return\n    end\n    print(x + y)\nend\n".into(),
        ),
        // ---- invalidation ----
        // assignment after the guard: the new value may be nil again
        (
            "invalidate-assign-after",
            "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nv = xs[3]\nprint(v + 1)\n".into(),
        ),
        // assignment inside the arm: the frame entry leaves
        (
            "invalidate-assign-in-arm",
            "local x: int? = nil\nif x ~= nil then\n    x = nil\n    local a = x + 1\nend\n".into(),
        ),
        // assignment in ONE branch after a guard clears it too (the
        // clear is unconditional at the assign statement)
        (
            "invalidate-assign-in-branch",
            "local y: int? = nil\nif y == nil then\n    return\nend\nif 1 == 2 then\n    y = nil\nend\nprint(y + 1)\n".into(),
        ),
        // a call between guard and use does NOT invalidate (Rust
        // clears on assignment and re-declaration only)
        (
            "no-invalidate-on-call",
            "function maybe()\n    return 1\nend\nlocal x: int? = nil\nif x == nil then\n    return\nend\nmaybe()\nlocal a = x + 1\nprint(a)\n".into(),
        ),
        // a second top-level `local v` re-binds the used global slot:
        // the new value's Opt-ness wins (lib.rs)
        (
            "invalidate-redeclare",
            "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nlocal v = xs[2]\nprint(v + 1)\n".into(),
        ),
        // shadowing INSIDE the arm re-binds the main-chunk global slot
        // (main-chunk locals are hoisted globals) and clears the frame
        (
            "invalidate-shadow-in-arm",
            "local x: int? = nil\nif x ~= nil then\n    local x = tonumber(\"9\")\n    local a = x + 1\n    print(a)\nend\n".into(),
        ),
        // a shadowing local in a FUNCTION is a fresh slot: the outer
        // param's narrowing is untouched
        (
            "shadow-fresh-slot-in-fn",
            "function f(x: int?)\n    if x == nil then\n        return 0\n    end\n    if 1 == 2 then\n        local x = nil\n    end\n    return x + 1\nend\nprint(f(1))\n".into(),
        ),
        // ---- frames and nesting ----
        // innermost frame wins; outer frames stay live after the inner
        (
            "nested-frames",
            "local x: int? = nil\nlocal y: int? = nil\nif x ~= nil then\n    if y ~= nil then\n        print(x + y)\n    end\n    print(x + 1)\n    print(y + 1)\nend\n".into(),
        ),
        // the arm's frame is gone after the arm ends (the use after
        // the `end` is un-narrowed)
        (
            "frame-ends-with-arm",
            "local x: int? = nil\nif x ~= nil then\n    print(x + 1)\nend\nprint(x + 1)\n".into(),
        ),
        // ---- function boundaries ----
        // narrowing inside a module-level function: the param's guard
        // narrows the rest of ITS body, the trailing return included
        (
            "fn-param-guard",
            "function g(x: int?)\n    if x == nil then\n        return 0\n    end\n    return x + 1\nend\nprint(g(2))\n".into(),
        ),
        // a local function's body sees its own params narrowed the
        // same way (empty starting scope, same machinery)
        (
            "local-fn-param-guard",
            "local function g(x: int?)\n    if x == nil then\n        return 0\n    end\n    return x + 1\nend\nprint(g(2))\n".into(),
        ),
        // narrowing does not cross INTO a local function declared
        // inside an arm: its body starts from an empty scope (the
        // outer names are not even visible — IR0101)
        (
            "local-fn-in-arm-boundary",
            "local x: int? = nil\nif x ~= nil then\n    local function inner()\n        return x + 1\n    end\n    inner()\nend\n".into(),
        ),
        // ---- ipairs value variables ----
        // int[] elements narrow to int (the classic nil-safety shape)
        (
            "ipairs-int",
            "local xs = { 1, 2 }\nfor i, v in ipairs(xs) do\n    print(v + 1)\nend\n".into(),
        ),
        // int?[] elements narrow to int? — still not int (IR0604)
        (
            "ipairs-opt-elem",
            "local ws: int?[] = { nil }\nfor i, w in ipairs(ws) do\n    local b = w + 1\nend\n".into(),
        ),
        // unknown-typed iterables narrow nothing
        (
            "ipairs-unknown",
            "function head(xs)\n    for i, v in ipairs(xs) do\n        return v\n    end\n    return nil\nend\nprint(head({ 1 }))\n".into(),
        ),
        // assigning the value variable inside the body invalidates
        // its narrowing for the rest of the body
        (
            "ipairs-assign-invalidates",
            "local xs = { 1, 2 }\nfor i, v in ipairs(xs) do\n    v = xs[3]\n    print(v + 1)\nend\n".into(),
        ),
        // ---- narrowing's reach through the fixpoint ----
        // a narrowed argument's type propagates into an Unknown param
        (
            "narrowed-arg-propagates",
            "function add(a, b)\n    return a + b\nend\nlocal x: int? = nil\nif x == nil then\n    return\nend\nprint(add(x, 2))\n".into(),
        ),
        // a narrowed string? receiver gets the string method sugar
        // inside the arm — the sugar itself is arity-checked like any
        // dotted call since 4d (this call is well-formed)
        (
            "narrowed-string-method",
            "local s: string? = nil\nif s ~= nil then\n    local t = s:upper()\n    print(t)\nend\n".into(),
        ),
        // a narrowed record value (an Opt record from array indexing):
        // field reads inside the arm are fine, the slot stays Opt
        (
            "narrowed-record-use",
            "local rs = { { a = 1 } }\nlocal r = rs[1]\nif r ~= nil then\n    print(r.a + 1)\nend\nprint(r)\n".into(),
        ),
        // the mid-block return quirk under a guard: an arm return
        // followed by dead code does not collect a ret type, narrowed
        // or not (f's ret stays int from `return 3`)
        (
            "guard-midblock-ret-quirk",
            "function f(x: int?)\n    if x == nil then\n        return\n    end\n    if 1 == 2 then\n        return x + 1\n        print(\"dead\")\n    end\n    return 3\nend\nprint(f(1))\n".into(),
        ),
        // global narrowing in the main chunk with a second global
        // narrowed through a chain of guards
        (
            "global-guard-chain",
            "local a: int? = nil\nlocal b: int? = nil\nif a == nil then\n    if b == nil then\n        return\n    end\n    print(b + 1)\nend\nprint(a + b)\n".into(),
        ),
    ];
    for (name, body) in &cases {
        diff_case(&dir, &format!("battery4c/{name}"), body);
    }
    eprintln!("stage4/battery4c: {} cases ok (3 tiers each)", cases.len());
}

/// The slice-4d battery: every std function's validation edges. The
/// GENERATED half walks ir_hir::stdfn::ALL (the same pinned tables
/// the .ir side reads) and builds, per function: the right call at
/// min arity, at declared arity when that differs, one past the
/// declared shapes (variadic extras are silently un-param-checked),
/// too-few (min-1) and too-many (max+1) calls, and a wrong-typed
/// argument in every non-Any slot. The HAND-WRITTEN half covers what
/// generation cannot: method-sugar receivers as argument 1 (arity and
/// param checks through `s:upper(1)` / `xs:remove("x")`), the
/// append→insert alias, temporary receivers of the mutating table
/// functions, optional (Opt/nil) values against non-optional slots
/// and the optional-int slot, narrowed and unnarrowed optional
/// receivers, io.*/os.* including os.exit, results fed into further
/// expressions (checked_add's int? narrowed, read_file's string?
/// narrowed then method-sugared), copy() of every copy type (the
/// IR0383 family, Unknown and Opt included), the ipairs/pairs misuse
/// and its legal for-in uses, and namespace misuse (unknown methods,
/// constants called). Each case runs through diff_case (both dumps +
/// filtered stderr + exit codes, three tiers).
#[test]
fn diff_4d_battery() {
    let dir = Dir::new("battery4d");
    install_driver(&dir, "check-driver.ir");
    let mut cases: Vec<(String, String)> = Vec::new();

    // ---- generated: every std function, from the pinned tables ----
    {
        use ir_hir::stdfn::Param;
        fn param_char(p: &Param) -> char {
            use ir_hir::stdfn::Param::*;
            match p {
                Str => 's',
                Int => 'i',
                OptInt => 'o',
                Num => 'n',
                Arr => 'a',
                Any => 'y',
            }
        }
        let lit = |c: char| -> &'static str {
            match c {
                's' => "\"x\"",
                'i' => "7",
                'o' => "nil",
                'n' => "2.5",
                'a' => "xs",
                _ => "1",
            }
        };
        let wrong = |c: char| -> &'static str {
            if c == 's' {
                "42" // a string slot wants a non-string
            } else {
                "\"s\"" // every other shape rejects a string
            }
        };
        for f in ir_hir::stdfn::ALL.iter() {
            let ns = f.ns();
            let name = f.name();
            let shapes: Vec<char> = f.params().iter().map(|p| param_char(p)).collect();
            let min = f.min_arity();
            let arity = f.arity();
            let max = f.max_arity();
            // n literal arguments, shaped where declared
            let args_of = |n: usize| -> String {
                (0..n)
                    .map(|i| if i < shapes.len() { lit(shapes[i]) } else { "1" })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut lines: Vec<String> = vec!["local xs = { 1, 2 }".into()];
            let mut push_call = |args: &str, lines: &mut Vec<String>| {
                lines.push(format!("local v = {ns}.{name}({args})"));
            };
            push_call(&args_of(min), &mut lines); // the minimum call
            if arity != usize::MAX && arity > min {
                push_call(&args_of(arity), &mut lines); // full shape
            }
            if max == usize::MAX {
                // one past every declared shape: no arity ceiling, and
                // the extra argument is never parameter-checked
                push_call(&args_of(shapes.len() + 1), &mut lines);
            }
            if min >= 1 {
                push_call(&args_of(min - 1), &mut lines); // too few
            }
            if max != usize::MAX {
                push_call(&args_of(max + 1), &mut lines); // too many
            }
            for (i, &c) in shapes.iter().enumerate() {
                if c == 'y' {
                    continue; // Any accepts everything
                }
                let n = std::cmp::max(min, i + 1);
                let mut a: Vec<&str> = (0..n)
                    .map(|j| if j < shapes.len() { lit(shapes[j]) } else { "1" })
                    .collect();
                a[i] = wrong(c);
                push_call(&a.join(", "), &mut lines);
            }
            lines.push("print(v)".into());
            cases.push((format!("gen/{ns}.{name}"), lines.join("\n") + "\n"));
        }
    }

    // ---- hand-written: the shapes generation cannot reach ----
    let hand: Vec<(&str, &str)> = vec![
        // method sugar: the receiver is argument 1 of the same shape
        ("sugar-upper-ok", "local s = \"hi\"\nlocal t = s:upper()\nprint(t)\n"),
        ("sugar-upper-arity", "local s = \"hi\"\nlocal t = s:upper(1)\n"),
        ("sugar-rep-too-few", "local s = \"hi\"\nlocal t = s:rep()\n"),
        (
            "sugar-sub-optional-slot",
            "local s = \"abc\"\nlocal a = s:sub(1)\nlocal b = s:sub(1, 2)\nlocal c = s:sub(1, nil)\nlocal d = s:sub()\n",
        ),
        ("sugar-sub-wrong-slot", "local s = \"abc\"\nlocal t = s:sub(\"x\")\n"),
        (
            "sugar-insert-append-alias",
            "local xs = { 1 }\nxs:append(2)\nxs:insert(2)\nprint(#xs)\n",
        ),
        ("sugar-remove-wrong", "local xs = { 1 }\nxs:remove(\"x\")\n"),
        ("sugar-remove-too-few", "local xs = { 1 }\nxs:remove()\n"),
        (
            // temporary receivers of the mutating table functions
            "sugar-temp-recv",
            "local function mk()\n    return { 1 }\nend\nmk():sort()\nmk():insert(1)\nmk():remove(1)\nmk():reverse()\n",
        ),
        (
            // dotted temporaries of the same four
            "dotted-temp-first-arg",
            "local function mk()\n    return { 1 }\nend\ntable.sort(mk())\ntable.insert(mk(), 1)\n",
        ),
        // an Opt receiver keeps the sugar (method_for unwraps one
        // layer) — no diagnostic, narrowed or not
        ("sugar-opt-recv-ok", "local s: string? = nil\nlocal t = s:upper()\nprint(t)\n"),
        (
            "sugar-narrowed-recv-arity",
            "local s: string? = nil\nif s ~= nil then\n    local t = s:upper(1)\nend\n",
        ),
        // math sugar on int and float receivers; bool has no namespace
        ("sugar-math-abs-ok", "local n = 2.5\nlocal a = n:abs()\nlocal i = 3\nlocal b = i:abs()\nprint(a, b)\n"),
        ("sugar-math-abs-arity", "local n = 2.5\nlocal a = n:abs(1)\n"),
        ("sugar-bool-recv", "local b = true\nb:abs()\n"),
        ("sugar-int-wrong-method", "local n = 5\nn:upper()\n"),
        // io.* and os.* end to end
        (
            "io-os-right",
            "local c = io.read_file(\"f\")\nlocal ok = io.write_file(\"f\", \"data\")\nio.stderr(\"msg\")\nlocal a = os.args()\nlocal e = os.exit(0)\nprint(c, ok, a, e)\n",
        ),
        (
            "io-os-wrong",
            "local a = io.read_file(42)\nlocal b = io.read_file(\"a\", \"b\")\nlocal c = io.write_file(\"f\")\nlocal d = io.stderr()\nlocal e = io.stderr(1)\nlocal f = os.exit(\"x\")\nlocal g = os.args(1)\n",
        ),
        ("os-args-index-use", "local a = os.args()\nlocal first = a[1]\nprint(first)\n"),
        // namespace misuse: no such std function, constants as callees
        ("ns-unknown-method", "string.nope(1)\n"),
        ("ns-wrong-namespace", "math.upper(\"a\")\ntable.len({ 1 })\n"),
        ("ns-constant-called", "local x = math.pi(1)\n"),
        // results used in further expressions
        (
            "results-used",
            "local n = string.len(\"abc\") + 1\nif string.starts(\"ab\", \"a\") then\n    print(\"y\")\nend\nlocal ys = string.split(\"a,b\", \",\")\nprint(#ys)\nlocal m = math.max(1.5, 2.5) + 0.5\nprint(m)\n",
        ),
        (
            // checked_add's int? narrowed before use (4c x 4d)
            "checked-add-narrowed",
            "local c = math.checked_add(1, 2)\nif c ~= nil then\n    print(c + 1)\nend\n",
        ),
        (
            // read_file's string? narrowed, then method-sugared
            "read-file-narrowed-sugar",
            "local t = io.read_file(\"f\")\nif t ~= nil then\n    print(t:upper())\nend\n",
        ),
        (
            // nested std results as arguments
            "std-results-as-args",
            "local s = string.rep(string.trim(\"  a  \"), 2)\nlocal b = table.contains(string.split(\"a,b\", \",\"), \"a\")\nprint(s, b)\n",
        ),
        (
            "format-variadic",
            "local s = string.format(\"%d-%d\", 1, 2)\nprint(s)\n",
        ),
        // optional-typed values against non-optional slots
        (
            "opt-value-against-int-slot",
            "local xs = { 1 }\nlocal v = xs[1]\nstring.rep(\"a\", v)\n",
        ),
        (
            // ...and the narrowed form passes
            "narrowed-value-against-int-slot",
            "local xs = { 1 }\nlocal v = xs[1]\nif v ~= nil then\n    string.rep(\"a\", v)\nend\n",
        ),
        (
            // explicit nil against Int/Num/Arr slots (fine in the
            // optional-int slot only)
            "nil-slots",
            "string.rep(\"a\", nil)\nmath.sqrt(nil)\ntable.sort(nil)\nstring.sub(\"a\", 1, nil)\n",
        ),
        // the IR0383 family: every copy type names its plural
        (
            "copy-of-copy-types",
            "local a = copy(1)\nlocal b = copy(\"s\")\nlocal c = copy(1.5)\nlocal d = copy(true)\nlocal e = copy(nil)\n",
        ),
        (
            // Unknown is a copy type too — the parameter of an
            // unannotated function
            "copy-of-unknown",
            "function f(x)\n    return copy(x)\nend\n",
        ),
        (
            // Opt of a copy type is still copy ("int?s are always
            // copied"); arrays are not
            "copy-of-opt-and-array",
            "local xs = { 1 }\nlocal v = xs[1]\nlocal w = copy(v)\nlocal ys = copy(xs)\nprint(ys[1])\n",
        ),
        // ipairs/pairs misuse and the legal forms
        ("ipairs-as-value", "local it = ipairs({ 1 })\n"),
        ("ipairs-called", "ipairs()\n"),
        ("pairs-as-value", "print(pairs({ 1 }))\n"),
        (
            "iterfor-legal",
            "for i, v in ipairs({ 1 }) do\n    print(i)\nend\nfor k, v in pairs({ 1 }) do\n    print(k)\nend\n",
        ),
        (
            // the ipairs argument is only EXPRESSION-checked in the
            // for-in position — no std validation there
            "iterfor-arg-not-validated",
            "for i, v in ipairs(42) do\n    print(i)\nend\n",
        ),
    ];
    for (name, body) in &hand {
        cases.push((format!("hand/{name}"), body.to_string()));
    }

    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    eprintln!("stage4/battery4d: {} cases ok (3 tiers each)", cases.len());
}

/// The self-referential check: the .ir analyzer analyzing ITS OWN
/// source — compiler/analyze.ir TOGETHER WITH its whole module graph
/// (the input's `require("./parser")` & co. expand parser.ir, lexer.ir,
/// token.ir, span.ir, ast.ir, diag.ir, stdfn.ir, ty.ir into the same
/// analysis arena; ~10 k lines of AST), native tier only with explicit
/// budgets (the interpreters need tens of millions of steps at this
/// size). The input narrows (its funnel helpers guard `if v ~= nil
/// then`) and, since 4d, is full of std calls (string.sub in stdfn.ir,
/// table.insert everywhere) — both compared in full. The input is
/// written INTO the compiler directory (as `compiler/selfcheck-case.ir`,
/// a copy of analyze.ir) so its relative requires actually resolve:
/// writing it to the scratch root silently skipped the whole expansion
/// (both sides failing the same IR0102 — byte-identical, but testing
/// only the single file; found and fixed in 4d).
#[test]
fn diff_analyzer_on_itself() {
    if !full_mode() {
        eprintln!("stage4/self-check: SKIPPED (quick mode — set STAGE4_FULL=1)");
        return;
    }
    let dir = Dir::new("selfcheck");
    install_driver(&dir, "check-driver.ir");
    let src =
        std::fs::read_to_string(repo_root().join("compiler/analyze.ir")).expect("analyze.ir");
    dir.write("compiler/selfcheck-case.ir", &src);
    let o_res = oracle_file(&dir, "compiler/selfcheck-case.ir", "resolve-stable");
    let o_typ = oracle_file(&dir, "compiler/selfcheck-case.ir", "types-stable");
    // the input narrows: its funnel helpers guard `if v ~= nil`, and
    // the 4c port must agree with Rust on every narrowed row
    assert!(
        o_typ.stdout.lines().any(|l| l.starts_with("TY ") && l.ends_with(" int")),
        "the analyzer's own source must still produce narrowed rows"
    );
    // ...and its graph must actually have expanded (the harness bug
    // this test once had: a failed require left a single-file arena at
    // ~7.8k rows; the expanded graph is ~16k)
    assert!(
        o_res.stdout.lines().filter(|l| l.starts_with("RES ")).count() > 14_000,
        "the self-check lost its module graph ({} res rows)",
        o_res.stdout.lines().filter(|l| l.starts_with("RES ")).count()
    );
    let n = {
        let mut c = Command::new(native_driver());
        c.arg("compiler/selfcheck-case.ir")
            .arg("--show-modes")
            .current_dir(dir.path())
            .env("IRR_MAX_DEPTH", "16384");
        run(&mut c)
    };
    compare_one_tier("selfcheck", "native", &n, &o_res, &o_typ);
    eprintln!(
        "stage4/self-check: compiler/analyze.ir ({} lines + its module graph, {} res rows, {} ty rows — narrowing and std validation included) byte-identical on native",
        src.lines().count(),
        o_res.stdout.lines().filter(|l| l.starts_with("RES ")).count(),
        o_typ.stdout.lines().filter(|l| l.starts_with("TY ")).count(),
    );
}


// ---------------------------------------------------------------------------
// Mutation check: the harness must catch a single diverging row
// ---------------------------------------------------------------------------

/// One input, the real .ir output in hand: every tampered variant of
/// the dumps or the diagnostics must UNEQUAL the real output — proving
/// the comparison has no blind spot a single diverging row could slip
/// through. Covers both dumps: a flipped resolution shape, a flipped
/// TY row, a flipped slot type, a flipped return type, a dropped TY
/// row, a dropped diagnostic block, and a tampered summary count.
#[test]
fn harness_detects_single_row_divergence() {
    let dir = Dir::new("mutation_check");
    install_driver(&dir, "check-driver.ir");
    let src = "local score = 10\nprint(scroe)\nfunction add(a, b)\n    return a + b\nend\nlocal s = add(1, 2)\nprint(s)\n";
    dir.write("case.ir", src);
    let o_res = oracle(&dir, "resolve-stable");
    let o_typ = oracle(&dir, "types-stable");
    let t = driver_tree(&dir, "check-driver.ir");
    let split = t.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    let (d_res, d_typ) = (&t.stdout[..split], &t.stdout[split..]);
    assert_eq!(o_res.stdout, d_res, "sanity: the untampered case must pass");
    assert_eq!(o_typ.stdout, d_typ, "sanity: types dump");
    assert_eq!(o_res.stderr, t.stderr, "sanity: stderr");

    let lines: Vec<&str> = o_res.stdout.lines().collect();
    assert!(lines.len() >= 8, "unexpectedly small dump");
    let mut tampered: Vec<(&str, String, bool)> = Vec::new(); // (what, fake, is_stderr)
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains(" error")).expect("the error row");
        v[idx] = v[idx].replacen(" error", " global 0", 1);
        tampered.push(("res shape changed", v.join("\n") + "\n", false));
    }
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains("GLOBAL 0")).expect("the global row");
        v[idx] = v[idx].replacen("score", "scorf", 1);
        tampered.push(("global renamed", v.join("\n") + "\n", false));
    }
    let tlines: Vec<&str> = o_typ.stdout.lines().collect();
    {
        let mut v: Vec<String> = tlines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.starts_with("TY ") && l.ends_with(" int")).expect("an int row");
        v[idx] = v[idx].replace(" int", " float");
        tampered.push(("ty row flipped", v.join("\n") + "\n", false));
    }
    {
        let mut v: Vec<String> = tlines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.contains(" 1 a ")).expect("param a's row");
        v[idx] = v[idx].replace(" 1 a int", " 1 a float");
        tampered.push(("param type flipped", v.join("\n") + "\n", false));
    }
    {
        let mut v: Vec<String> = tlines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.starts_with("FUNC ")).expect("the func row");
        v[idx] = v[idx].replace(" 2 int", " 2 float");
        tampered.push(("ret type flipped", v.join("\n") + "\n", false));
    }
    {
        let mut v: Vec<String> = tlines.iter().map(|s| s.to_string()).collect();
        let idx = v.iter().position(|l| l.starts_with("TY ")).expect("a ty row");
        v.remove(idx);
        tampered.push(("ty row dropped", v.join("\n") + "\n", false));
    }
    {
        let mut e = t.stderr.clone();
        e = e.replace("did you mean `score`?", "did you mean `scores`?");
        tampered.push(("suggestion changed", e, true));
    }
    {
        let mut e = t.stderr.clone();
        e = e.replace("due to 1 previous error", "due to 2 previous errors");
        tampered.push(("summary count wrong", e, true));
    }
    {
        let mut e = String::new();
        let mut skipping = false;
        for line in t.stderr.lines() {
            if line.starts_with("error[") || line.starts_with("warning[") {
                skipping = !skipping;
                if skipping {
                    continue;
                }
            }
            if skipping {
                continue;
            }
            e.push_str(line);
            e.push('\n');
        }
        tampered.push(("a diagnostic dropped", e, true));
    }
    for (what, fake, is_stderr) in &tampered {
        let caught = if *is_stderr {
            fake != &t.stderr
        } else {
            fake != &o_res.stdout && fake != &o_typ.stdout
        };
        assert!(caught, "harness blind spot: {what} was NOT detected");
    }

    // end-to-end: change the input and the outputs must move with it
    let one_byte = src.replacen("scroe", "scrof", 1);
    dir.write("case.ir", &one_byte);
    let o2_res = oracle(&dir, "resolve-stable");
    let o2_typ = oracle(&dir, "types-stable");
    let t2 = driver_tree(&dir, "check-driver.ir");
    let split2 = t2.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    assert_eq!(&t2.stdout[..split2], o2_res.stdout, "the changed input must still pass");
    assert_eq!(&t2.stdout[split2..], o2_typ.stdout, "the changed input must still pass");
    assert_ne!(
        o2_res.stderr, o_res.stderr,
        "a one-byte input change produced identical diagnostics"
    );
    let longer = src.replacen("local score = 10", "local scored = 10", 1);
    dir.write("case.ir", &longer);
    let o3 = oracle(&dir, "resolve-stable");
    let t3 = driver_tree(&dir, "check-driver.ir");
    let split3 = t3.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    assert_eq!(&t3.stdout[..split3], o3.stdout, "the edited input must still pass");
    assert_ne!(
        o3.stdout, o_res.stdout,
        "a length-changing input edit produced an identical resolve dump"
    );

    // ---- the narrowing mutation check (4c): a NARROWING input, and
    // tampering with exactly the rows narrowing produces ----
    let nsrc = "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nprint(v + 1)\n";
    dir.write("case.ir", nsrc);
    let no_res = oracle(&dir, "resolve-stable");
    let no_typ = oracle(&dir, "types-stable");
    let nt = driver_tree(&dir, "check-driver.ir");
    let nsplit = nt.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    assert_eq!(&nt.stdout[..nsplit], no_res.stdout, "narrowing sanity: resolve");
    assert_eq!(&nt.stdout[nsplit..], no_typ.stdout, "narrowing sanity: types");
    assert_eq!(nt.stderr, no_res.stderr, "narrowing sanity: stderr");
    // the input must actually narrow: v's use after the guard is int,
    // while the slot stays int?
    assert!(
        no_typ.stdout.lines().any(|l| l.starts_with("TY ") && l.ends_with(" int")),
        "the narrowing case lost its narrowed rows:\n{}",
        no_typ.stdout
    );
    assert!(no_typ.stdout.contains("GLOBAL 1 26 27 v int?"), "{}", no_typ.stdout);
    let mut ntampered: Vec<(&str, String, bool)> = Vec::new();
    {
        // flip the NARROWED row (the int at the use) back to the
        // declared type — exactly the row a narrow-less port would emit
        let mut v: Vec<String> = no_typ.stdout.lines().map(|s| s.to_string()).collect();
        let idx = v
            .iter()
            .position(|l| l.starts_with("TY ") && l.ends_with(" int"))
            .expect("the narrowed row");
        v[idx] = v[idx].replace(" int", " int?");
        ntampered.push(("narrowed row un-narrowed", v.join("\n") + "\n", false));
    }
    {
        // flip the declared slot's type (the GLOBAL row keeps int?)
        let mut v: Vec<String> = no_typ.stdout.lines().map(|s| s.to_string()).collect();
        let idx = v
            .iter()
            .position(|l| l.starts_with("GLOBAL 1 26 27 v int?"))
            .expect("the slot row");
        v[idx] = v[idx].replace(" int?", " int");
        ntampered.push(("declared slot narrowed", v.join("\n") + "\n", false));
    }
    {
        // invent the IR0604 a narrow-less port would emit (v + 1 with
        // v still int?)
        let mut e = nt.stderr.clone();
        e.push_str("error[IR0604]: `+` cannot be applied to int? and int\n");
        e.push_str("  --> case.ir:6:7\n");
        ntampered.push(("a suppressed IR0604 invented", e, true));
    }
    for (what, fake, is_stderr) in &ntampered {
        let caught = if *is_stderr {
            fake != &nt.stderr
        } else {
            fake != &no_res.stdout && fake != &no_typ.stdout
        };
        assert!(caught, "harness blind spot (narrowing): {what} was NOT detected");
    }
    // end-to-end: flip the guard's sense (== to ~=) and the narrowing
    // must vanish — the types dump and the diagnostics both move
    let flipped = nsrc.replacen("if v == nil then", "if v ~= nil then", 1);
    dir.write("case.ir", &flipped);
    let f_res = oracle(&dir, "resolve-stable");
    let f_typ = oracle(&dir, "types-stable");
    let f_tree = driver_tree(&dir, "check-driver.ir");
    let fs = f_tree.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    assert_eq!(&f_tree.stdout[..fs], f_res.stdout, "the flipped guard must still pass");
    assert_eq!(&f_tree.stdout[fs..], f_typ.stdout, "the flipped guard must still pass");
    assert_ne!(
        f_typ.stdout, no_typ.stdout,
        "flipping the guard's sense produced an identical types dump"
    );
    assert!(
        f_res.stderr.contains("error["),
        "sanity: the flipped guard must error (v is the nil side now)"
    );
    assert_ne!(f_res.stderr, no_res.stderr, "the flipped guard's diagnostics moved");

    // ---- the 4d mutation check: a std-validation input, tampered in
    // exactly the rows std validation produces ----
    let dsrc = "local a = string.codepoints(42)\nlocal b = copy(1)\n";
    dir.write("case.ir", dsrc);
    let do_res = oracle(&dir, "resolve-stable");
    let do_typ = oracle(&dir, "types-stable");
    let dt = driver_tree(&dir, "check-driver.ir");
    let dsplit = dt.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    assert_eq!(&dt.stdout[..dsplit], do_res.stdout, "4d sanity: resolve");
    assert_eq!(&dt.stdout[dsplit..], do_typ.stdout, "4d sanity: types");
    assert_eq!(dt.stderr, do_res.stderr, "4d sanity: stderr");
    // the input must hit both new shapes: the std param check and the
    // IR0383 with its suggestion line
    assert!(
        dt.stderr.contains("expects string for argument 1, found int"),
        "the 4d case lost its param-shape error:\n{}",
        dt.stderr
    );
    assert!(
        dt.stderr.contains("= help: remove the `copy(...)`"),
        "the 4d case lost its IR0383 suggestion:\n{}",
        dt.stderr
    );
    let mut dtampered: Vec<(&str, String, bool)> = Vec::new();
    {
        // the param shape renamed (string -> int): a mis-tabled port
        // would emit exactly this
        let e = dt.stderr.replacen(
            "expects string for argument 1, found int",
            "expects int for argument 1, found int",
            1,
        );
        dtampered.push(("std param shape renamed", e, true));
    }
    {
        // the IR0383 suggestion line dropped (a port that skips
        // .suggest() renders exactly this)
        let mut e = String::new();
        for line in dt.stderr.lines() {
            if line != "   = help: remove the `copy(...)`" {
                e.push_str(line);
                e.push('\n');
            }
        }
        dtampered.push(("IR0383 suggestion dropped", e, true));
    }
    {
        // the copy-type plural wrong ("ints" -> "int"): the message
        // template without the plural
        let e = dt.stderr.replacen(
            "`copy` is not needed: ints are always copied",
            "`copy` is not needed: int are always copied",
            1,
        );
        dtampered.push(("copy plural dropped", e, true));
    }
    {
        // the whole IR0383 block dropped
        let mut e = String::new();
        let mut skipping = false;
        for line in dt.stderr.lines() {
            if line.starts_with("error[IR0383]") {
                skipping = true;
                continue;
            }
            if skipping && (line.starts_with("error[") || line.starts_with("warning[")) {
                skipping = false;
            }
            if !skipping {
                e.push_str(line);
                e.push('\n');
            }
        }
        dtampered.push(("IR0383 block dropped", e, true));
    }
    for (what, fake, is_stderr) in &dtampered {
        let caught = if *is_stderr {
            fake != &dt.stderr
        } else {
            fake != &do_res.stdout && fake != &do_typ.stdout
        };
        assert!(caught, "harness blind spot (4d): {what} was NOT detected");
    }
    // end-to-end: a one-byte input change must move the diagnostics
    let dflip = dsrc.replacen("codepoints(42)", "codepoints(\"x\")", 1);
    dir.write("case.ir", &dflip);
    let df_res = oracle(&dir, "resolve-stable");
    let df_tree = driver_tree(&dir, "check-driver.ir");
    let dfs = df_tree.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    assert_eq!(&df_tree.stdout[..dfs], df_res.stdout, "the fixed call must still pass");
    assert_ne!(
        df_res.stderr, do_res.stderr,
        "fixing the argument type produced identical diagnostics"
    );
}

// ---------------------------------------------------------------------------
// The big file: native only, with the explicit budgets
// ---------------------------------------------------------------------------

/// The repo's biggest source file (106 KB, 25,500 tokens, 2,904 AST
/// nodes, 1,711 diagnostics through `ir check` — 579 of them IR0101,
/// each with a closest() scan over the scope names; 1,014 type rows)
/// through the whole 4a+4b+4c differential on the NATIVE tier, both
/// dumps and the full rendered stderr byte-identical. The interpreters
/// skip it (the Stage 3 numbers: the parser alone needs ~8-10M steps
/// there; the analyzer adds its own passes) — native-only, exactly
/// like Stage 3, with an explicit depth budget via IRR_MAX_DEPTH.
#[test]
fn diff_biggest_source_file() {
    let dir = Dir::new("big");
    install_driver(&dir, "check-driver.ir");
    let src = std::fs::read_to_string(repo_root().join("crates/ir-hir/src/analyze.rs"))
        .expect("analyze.rs");
    dir.write("case.ir", &src);
    let o_res = oracle(&dir, "resolve-stable");
    let o_typ = oracle(&dir, "types-stable");
    let n_errs = o_res.stderr.matches("error[").count();
    assert!(n_errs > 1_000, "diagnostic count shrank: {n_errs}");
    assert!(
        o_res.stdout.lines().filter(|l| l.starts_with("RES ")).count() > 550,
        "resolution rows shrank"
    );
    assert!(
        o_typ.stdout.lines().filter(|l| l.starts_with("TY ")).count() > 900,
        "type rows shrank"
    );
    let n = {
        let mut c = Command::new(native_driver());
        c.arg("case.ir")
            .current_dir(dir.path())
            .env("IRR_MAX_DEPTH", "16384");
        run(&mut c)
    };
    let split = n.stdout.find("\ntypes ").map(|i| i + 1).expect("types header");
    assert_eq!(&n.stdout[..split], o_res.stdout, "big: resolve dump differs");
    assert_eq!(&n.stdout[split..], o_typ.stdout, "big: types dump differs");
    assert_eq!(n.stderr, o_res.stderr, "big: diagnostics differ");
    assert_eq!(n.code, 1, "big: exit code");
    eprintln!(
        "stage4/big: analyze.rs (106 KB, {n_errs} diags, {} res rows, {} ty rows) ok on native",
        o_res.stdout.lines().filter(|l| l.starts_with("RES ")).count(),
        o_typ.stdout.lines().filter(|l| l.starts_with("TY ")).count(),
    );
}

/// Grammar soup and byte mutations (the Stage 3 generators, Stage 4
/// seeds — the generators cannot produce `require`, so no module
/// loading happens here). Quick mode runs 12 cases; STAGE4_FULL=1
/// runs 60.
#[test]
fn diff_fuzz_grammar_soup() {
    let dir = Dir::new("soup");
    install_driver(&dir, "check-driver.ir");
    let n = fuzz_count();
    let mut rng = common::Rng::new(0x4952_3430); // "IR40"
    for i in 0..n {
        let src = common::random_program(&mut rng);
        diff_case(&dir, &format!("soup/{i}"), &src);
    }
    eprintln!("stage4/soup: {n} cases ok (3 tiers each)");
}

#[test]
fn diff_fuzz_mutations() {
    let dir = Dir::new("mut");
    install_driver(&dir, "check-driver.ir");
    let n = fuzz_count();
    let mut rng = common::Rng::new(0x4952_3431); // "IR41"
    for i in 0..n {
        let seed = common::SEED_CORPUS[i % common::SEED_CORPUS.len()];
        let src = common::mutate(seed, &mut rng);
        diff_case(&dir, &format!("mutation/{i}"), &src);
    }
    eprintln!("stage4/mutations: {n} cases ok (3 tiers each)");
}

/// The module battery: every slice-4a module behavior — expansion,
/// renaming, memoization, cycles, load failures, no-exports, nested
/// requires, the rename quirk, and error recovery.
#[test]
fn diff_4a_modules_battery() {
    let dir = Dir::new("modbat");
    install_driver(&dir, "check-driver.ir");
    // the shared fixtures
    dir.write(
        "util.ir",
        "-- module: exports are top-level non-local\nversion = \"1.0\"\nlocal secret = \"hidden\"\n\nfunction greet(name)\n    return \"hello, \" .. name .. \" (v\" .. version .. \")\"\nend\n\nfunction shout(name)\n    return string.upper(greet(name))\nend\n",
    );
    dir.write("onlylocal.ir", "local secret = 1\n");
    dir.write("withexp.ir", "x = 1\n");
    dir.write(
        "cyc-a.ir",
        "a = require(\"./cyc-b\")\n",
    );
    dir.write(
        "cyc-b.ir",
        "b = require(\"./cyc-a\")\n",
    );
    dir.write("sub/nest.ir", "y = require(\"../withexp\")\n");
    dir.write("broken.ir", "x = 1\nlocal bad = = 2\n");
    // a module local named like an export: the renamer's documented
    // simplification renames the local's REFERENCES too
    dir.write("shadowy.ir", "y = 5\nlocal y2 = 1\nprint(y2)\n");
    // F0-3 (module-local namespacing): these fixtures are RED
    // until the .ir merger is ported — the Rust merger renames
    // top-level locals mod<n>_L_<name>, the .ir merger does not yet.
    // The language's scoping shapes them: locals are observed via
    // top-level funnels into exports (function bodies see globals
    // only), and the shadows shadow an EXPORT.
    dir.write("ta-a.ir", "local T = { tag = \"tokA\" }\nlocal A = \"auxA\"\ntagged = T.tag\ncombined = T.tag .. \"/\" .. A\n");
    dir.write("ta-b.ir", "local T = { tag = \"tokB\" }\nlocal A = \"auxB\"\ntagged = T.tag\ncombined = T.tag .. \"/\" .. A\n");
    dir.write("samec-a.ir", "local c = 1\nc += 1\nbumped = c\n");
    dir.write("samec-b.ir", "local c = 1\ncounted = c\n");
    dir.write(
        "shadowy2.ir",
        "S = \"outer\"\nfunction shadow_param(S)\n    return S\nend\nfunction shadow_block(): string\n    local S = \"inner\"\n    local out = S\n    for k = 1, 2 do\n        out ..= tostring(k)\n    end\n    return out\nend\nfunction shadow_loop(): string\n    local out = \"\"\n    for S = 1, 2 do\n        out ..= tostring(S)\n    end\n    return out\nend\n",
    );
    dir.write("broken.ir", "x = 1\nlocal bad = = 2\n");
    // a module local named like an export: the renamer's documented
    // simplification renames the local's REFERENCES too
    dir.write("shadowy.ir", "y = 5\nlocal y2 = 1\nprint(y2)\n");
    // F0-3 (module-local namespacing): these fixtures are RED
    // until the .ir merger is ported — the Rust merger renames
    // top-level locals mod<n>_L_<name>, the .ir merger does not yet
    dir.write("ta-a.ir", "local T = \"tokA\"\nlocal A = \"auxA\"\nfunction taga()\n    return T .. \"/\" .. A\nend\n");
    dir.write("ta-b.ir", "local T = \"tokB\"\nlocal A = \"auxB\"\nfunction tagb()\n    return T .. \"/\" .. A\nend\n");
    dir.write("samec-a.ir", "local c = 1\nfunction ca_bump(): int\n    c += 1\n    return c\nend\n");
    dir.write("samec-b.ir", "local c = 1\nfunction cb_count(): int\n    return c\nend\n");
    dir.write(
        "shadowy2.ir",
        "local T = \"outer\"\nfunction sh_param(T)\n    return T\nend\nfunction sh_block()\n    local T = \"inner\"\n    local out = \"\"\n    for A = 1, 2 do\n        out ..= T .. tostring(A)\n    end\n    return out\nend\n",
    );

    let cases: Vec<(&str, String)> = vec![
        ("simple", "local util = require(\"./util\")\nprint(util.version)\nprint(util.greet(\"ada\"))\nprint(util.shout(\"ada\"))\n".into()),
        ("cycle", "a = require(\"./cyc-a\")\n".into()),
        ("load-fail", "local m = require(\"./nope\")\n".into()),
        ("no-exports", "local m = require(\"./onlylocal\")\n".into()),
        ("module-parse-error", "local m = require(\"./broken\")\n".into()),
        ("nested-require", "local n = require(\"./sub/nest\")\nprint(n.y)\n".into()),
        // the same module twice in one chunk: one inlined copy, one
        // module instance (the memoized table has the same spans)
        (
            "double-require",
            "local u1 = require(\"./util\")\nlocal u2 = require(\"./util\")\nprint(u1.version == u2.version)\n".into(),
        ),
        // F0-3: the T collision across two modules and the using
        // chunk (different record shapes — the pre-F0 one-binding
        // shape-collision class), same-value locals (independent
        // bindings), and scope-aware shadows (a parameter, a nested
        // local, a loop variable)
        (
            "ta-collision",
            "local T = { tag = \"main\" }\nlocal a = require(\"./ta-a\")\nlocal b = require(\"./ta-b\")\nprint(T.tag)\nprint(a.combined)\nprint(b.combined)\n".into(),
        ),
        (
            "same-value-locals",
            "local a = require(\"./samec-a\")\nlocal b = require(\"./samec-b\")\nprint(a.bumped)\nprint(b.counted)\n".into(),
        ),
        (
            "scope-aware-shadows",
            "local s = require(\"./shadowy2\")\nprint(s.shadow_param(\"param\"))\nprint(s.shadow_block())\nprint(s.shadow_loop())\n".into(),
        ),
        // require shapes that are NOT the literal form flow into the
        // analyzer as undefined names
        ("non-const-path", "local p = \"./util\"\nlocal u = require(p)\n".into()),
        ("require-no-args", "local u = require()\n".into()),
        // the require result used without locals: fields on the record
        (
            "bare-require",
            "print(require(\"./util\").version)\n".into(),
        ),
        // a module local whose name matches an export: references to
        // the LOCAL get renamed to the export's global (Rust's
        // documented renamer simplification)
        ("rename-quirk", "local s = require(\"./shadowy\")\nprint(s.y)\n".into()),
        // relative paths with dots and redundant separators
        (
            "dotty-path",
            "local u = require(\"./sub/../util\")\nprint(u.version)\n".into(),
        ),
        // requiring the MAIN file (self-require, not a cycle: the main
        // chunk is not on the stack)
        ("require-main", "local m = require(\"./case.ir\")\n".into()),
    ];
    for (name, body) in &cases {
        diff_case(&dir, &format!("modbat/{name}"), body);
    }
    eprintln!("stage4/modules-battery: {} cases ok (3 tiers each)", cases.len());
}

// ---------------------------------------------------------------------------
// Slice 4e-1: the MIR lowering + the --emit=mir printer (compiler/
// mir.ir + selfhost/mir-driver.ir against `ir check --emit=mir`)
// ---------------------------------------------------------------------------

/// The MIR oracle with a chosen input path inside the scratch dir.
fn mir_oracle_at(dir: &Dir, path: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["check", path, "--emit=mir"]).current_dir(dir.path());
    run(&mut c)
}

/// mir-driver on the tree interpreter, any input path.
fn mir_driver_tree(dir: &Dir, path: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["run", "mir-driver.ir", "--", path]).current_dir(dir.path());
    run(&mut c)
}

/// mir-driver on the MIR interpreter, any input path.
fn mir_driver_mir(dir: &Dir, path: &str) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["run", "mir-driver.ir", "--backend=mir", "--", path])
        .current_dir(dir.path());
    run(&mut c)
}

/// The native mir-driver, any input path (IRR_MAX_DEPTH for the deep
/// module graphs of the self-source cases).
fn mir_driver_native(exe: &Path, dir: &Dir, path: &str) -> RunOut {
    let mut c = Command::new(exe);
    c.arg(path).current_dir(dir.path()).env("IRR_MAX_DEPTH", "16384");
    run(&mut c)
}

/// Build the native mir-driver once per test-binary run.
fn native_mir_driver() -> PathBuf {
    use std::sync::OnceLock;
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let dir = Dir::new("native_mir");
        install_driver(&dir, "mir-driver.ir");
        let build = {
            let mut c = Command::new(ir_binary());
            c.args(["build", "mir-driver.ir", "--out=mir_native"])
                .current_dir(dir.path())
                .env("NO_COLOR", "1");
            run(&mut c)
        };
        assert_eq!(
            build.code, 0,
            "native mir-driver build failed:\n{}{}",
            build.stdout, build.stderr
        );
        let p = dir.path().join("mir_native");
        std::mem::forget(dir);
        p
    })
    .clone()
}

/// One MIR differential case on an input already written into the
/// scratch dir. Since 4f both sides agree on front-end cleanliness
/// (the moveck is ported), so the comparison is unconditional:
///   * MIR text — full byte equality (both sides lowered, or neither
///     did).
///   * diagnostics — the FULL rendered stderr (no filters, no
///     phantom rule).
///   * exit — each side self-consistent with its own diagnostics,
///     and equal to the oracle's.
fn diff_mir_case_at(dir: &Dir, tag: &str, path: &str) {
    let o = mir_oracle_at(dir, path);
    let oracle_should_fail = o.stderr.contains("error[");
    assert_eq!(
        o.code,
        if oracle_should_fail { 1 } else { 0 },
        "{tag}: oracle exit code disagrees with its own diagnostics:\n{}",
        o.stderr
    );
    let t = mir_driver_tree(dir, path);
    let m = mir_driver_mir(dir, path);
    let n = mir_driver_native(&native_mir_driver(), dir, path);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(
            o.stdout, out.stdout,
            "{tag}: MIR text differs oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stdout, out.stdout
        );
        assert_eq!(
            o.stderr, out.stderr,
            "{tag}: diagnostics differ oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stderr, out.stderr
        );
        let self_should_fail = out.stderr.contains("error[");
        assert_eq!(
            out.code,
            if self_should_fail { 1 } else { 0 },
            "{tag}: {tier} exit code disagrees with its own diagnostics:\n{}",
            out.stderr
        );
        assert_eq!(
            out.code, o.code,
            "{tag}: {tier} exit code differs from the oracle's ({} vs {})",
            out.code, o.code
        );
    }
}

/// One MIR differential case from source (written to case.ir).
fn diff_mir_case(dir: &Dir, tag: &str, src: &str) {
    dir.write("case.ir", src);
    diff_mir_case_at(dir, tag, "case.ir");
}

/// The whole UI tree through the MIR differential (the same corpus
/// as the check-driver's diff_ui_corpus: every case is just an input
/// to `ir check --emit=mir`; the modules mains need their data
/// trees).
#[test]
fn diff_mir_ui_corpus() {
    let dir = Dir::new("mir_ui");
    install_driver(&dir, "mir-driver.ir");
    let mut cases: Vec<(String, String)> = Vec::new();
    for sub in ["compile-fail", "run-pass", "memory", "panics"] {
        cases.extend(collect_ir(
            &repo_root().join("crates/ir-driver/tests/ui").join(sub),
        ));
    }
    assert!(cases.len() >= 40, "the UI corpus shrank: {}", cases.len());
    for (name, body) in &cases {
        diff_mir_case(&dir, name, body);
    }
    // the modules mains with their data trees
    let ui = repo_root().join("crates/ir-driver/tests/ui/modules");
    for main in ["modules.ir", "diamond.ir"] {
        let body = std::fs::read_to_string(ui.join(main)).unwrap();
        for entry in std::fs::read_dir(ui.join("data")).unwrap().flatten() {
            let p = entry.path();
            if p.extension().and_then(|x| x.to_str()) == Some("ir") {
                let rel = format!("data/{}", p.file_name().unwrap().to_string_lossy());
                dir.write(&rel, &std::fs::read_to_string(&p).unwrap());
            }
        }
        dir.write("case.ir", &body);
        diff_mir_case_at(&dir, &format!("modules/{main}"), "case.ir");
    }
    // non-triviality (the 4d lesson): the corpus itself must exercise
    // the IR0384 message split — the memory cases hold both halves —
    // both reachability codes (iterate-and-mutate is the corpus's
    // IR0502 shape, borrow-conflict-move its IR0503), and, since 4f,
    // the moveck's own IR0382 (move-into-call is the memory corpus's
    // shape)
    let mut mir_0384 = 0usize;
    let mut hir_0384 = 0usize;
    let mut n_0502 = 0usize;
    let mut n_0503 = 0usize;
    let mut n_0382 = 0usize;
    for (name, body) in &cases {
        dir.write("case.ir", body);
        let o = mir_oracle_at(&dir, "case.ir");
        mir_0384 += o
            .stderr
            .lines()
            .filter(|l| l.starts_with("error[IR0384]") && l.contains(" is missing "))
            .count();
        hir_0384 += o
            .stderr
            .lines()
            .filter(|l| l.starts_with("error[IR0384]") && l.contains(" was already moved"))
            .count();
        n_0502 += o
            .stderr
            .lines()
            .filter(|l| l.starts_with("error[IR0502]"))
            .count();
        n_0503 += o
            .stderr
            .lines()
            .filter(|l| l.starts_with("error[IR0503]"))
            .count();
        n_0382 += o
            .stderr
            .lines()
            .filter(|l| l.starts_with("error[IR0382]"))
            .count();
        let _ = name;
    }
    assert!(
        mir_0384 >= 2,
        "the corpus lost its MIR-half IR0384 cases ({mir_0384})"
    );
    assert!(
        hir_0384 >= 1,
        "the corpus lost its HIR-half IR0384 case ({hir_0384})"
    );
    assert!(
        n_0502 >= 1,
        "the corpus lost its IR0502 case ({n_0502})"
    );
    assert!(
        n_0503 >= 1,
        "the corpus lost its IR0503 case ({n_0503})"
    );
    assert!(
        n_0382 >= 1,
        "the corpus lost its IR0382 case ({n_0382})"
    );
    eprintln!(
        "stage4/mir-ui: {} single cases + modules ok (3 tiers each); IR0384 split: {mir_0384} MIR + {hir_0384} HIR blocks; IR0502: {n_0502}, IR0503: {n_0503}, IR0382: {n_0382}",
        cases.len()
    );
}

/// The examples through the MIR differential (modules example with
/// its util sibling).
#[test]
fn diff_mir_examples_corpus() {
    let dir = Dir::new("mir_examples");
    install_driver(&dir, "mir-driver.ir");
    let cases = collect_ir(&repo_root().join("examples"));
    let cases: Vec<(String, String)> = cases
        .into_iter()
        .filter(|(name, _)| !name.starts_with("examples/modules/"))
        .collect();
    assert!(cases.len() >= 9, "the examples corpus shrank: {}", cases.len());
    for (name, body) in &cases {
        diff_mir_case(&dir, name, body);
    }
    let memod = repo_root().join("examples/modules");
    let main = std::fs::read_to_string(memod.join("main.ir")).unwrap();
    let util = std::fs::read_to_string(memod.join("util.ir")).unwrap();
    dir.write("util.ir", &util);
    dir.write("case.ir", &main);
    diff_mir_case_at(&dir, "examples/modules/main.ir", "case.ir");
    eprintln!("stage4/mir-examples: {} cases ok (3 tiers each)", cases.len());
}

/// The 4e-1 battery: every MIR shape this slice owns. Each case runs
/// through diff_mir_case (the oracle vs all three tiers).
#[test]
fn diff_mir_battery() {
    let dir = Dir::new("mir_battery");
    install_driver(&dir, "mir-driver.ir");
    let cases: Vec<(&str, String)> = vec![
        // every statement kind in one program: assign, getfield,
        // setfield, getindex, setindex, bin, un (all three), concat,
        // cmp, deepcopy, array, record, len, drop, call, use
        (
            "stmt-kinds",
            "local r = { x = 1, y = { 2, 3 } }\nlocal a = r.x\nr.x = a + 2 * 3 - 1\nlocal i = r.y[1]\nr.y[2] = i // 2\nlocal b = not (a < 5)\nlocal u = -a\nlocal l = #r.y\nlocal s = \"ab\" .. \"cd\"\nlocal c = a >= 3\nlocal d = copy(r.y)\nlocal arr = { 9, 8 }\nlocal rec = { p = 1, q = \"s\" }\nprint(d, arr, rec, s, b, c, u, l)\ndrop r\n".into(),
        ),
        // unary ops as their own statements (each op text)
        (
            "unary-ops",
            "local n = 5\nlocal f = 2.5\nlocal s = \"hey\"\nprint(-n, -f, #s, not true, #s .. \"!\")\n".into(),
        ),
        // callee kinds: user fn, std fn, builtin, method sugar
        (
            "callee-kinds",
            "function twice(x: int): int\n    return x * 2\nend\nlocal s = \"hello\"\nprint(twice(21))\nprint(string.upper(s))\nprint(s:upper())\nprint(tostring(1.5))\nprint(type_of(s))\nlocal c = copy(s)\nprint(c)\n".into(),
        ),
        // the stdfn const path (math.pi / math.e as float consts)
        (
            "ns-consts",
            "local p = math.pi\nlocal e = math.e\nprint(p + e)\nprint(p * 2.0)\n".into(),
        ),
        // float Debug boundaries: the middle range (Display + .0),
        // 1e-4 inclusive, 1e-5 (exponential), 1e16 (exponential),
        // 1e15 (still decimal), negatives, and a two-digit mantissa
        (
            "float-boundaries",
            "local xs = { 0.0001, 0.00001, 1e15, 1e16, -1e16, 1.5e-7, -2.5e-7, 5.0, 0.1, 1e100, 1e-100 }\nlocal i = 1\nwhile i <= #xs do\n    print(xs[i])\n    i += 1\nend\n".into(),
        ),
        // string Debug escapes: \0, DEL, quote, backslash, tab, CR,
        // newline, a non-ASCII literal
        (
            "str-escapes",
            "local s = \"a\\0b\\u{7f}c\\td\\re\\nf\\\\g\\\"h\" .. \"it's\" .. \"é\"\nprint(s)\nprint(\"\\u{1}\")\n".into(),
        ),
        // temp numbering: several temps in one fn plus params
        (
            "temp-numbering",
            "function mix(a: int, b: int, c: int): int\n    local t = a * b\n    return t + c - (a - b)\nend\nprint(mix(1, 2, 3))\n".into(),
        ),
        // globals addressed as g{n} from function bodies
        (
            "globals",
            "g = 1\nh = \"two\"\nfunction bump()\n    g = g + 1\n    print(h, g)\nend\nbump()\nbump()\n".into(),
        ),
        // every loop form with break/continue, nested
        (
            "loops",
            "local i = 0\nwhile true do\n    i += 1\n    if i == 2 then\n        continue\n    end\n    if i > 4 then\n        break\n    end\n    print(\"w\", i)\nend\nfor j = 10, 1, -4 do\n    print(\"n\", j)\nend\nlocal t = { \"a\", \"b\" }\nfor k, v in ipairs(t) do\n    print(k, v)\nend\nlocal n = 0\nrepeat\n    n += 1\nuntil n >= 2\nprint(n)\n".into(),
        ),
        // move vs copy operands: an array into a consume-mode param
        // moves; a read-mode param copies
        (
            "move-vs-copy",
            "function eat(xs: int[])\n    print(#xs)\nend\nfunction peek(xs: int[])\n    print(xs[1])\nend\nlocal a = { 1, 2 }\npeek(a)\neat(a)\n".into(),
        ),
        // compound assigns (binop through ST_BIN, concat through
        // ST_CONCAT)
        (
            "compound",
            "local n = 1\nn += 2\nn *= 3\nn -= 1\nn //= 2\nn %= 3\nlocal s = \"a\"\ns ..= \"b\"\ns ..= \"c\"\nprint(n, s)\n".into(),
        ),
        // a function VALUE materialized as a const (module exports of
        // functions), and the fid sentinel through an unresolved
        // function-typed slot
        (
            "func-values",
            "function ping(): int\n    return 1\nend\nlocal f = ping\nprint(f())\nlocal t = { fn = ping }\nprint(t.fn())\n".into(),
        ),
        // early returns: a return that seals mid-block, the implicit
        // trailing return after it
        (
            "early-return",
            "function abs(x: int): int\n    if x < 0 then\n        return -x\n    end\n    return x\nend\nprint(abs(-3), abs(3))\n".into(),
        ),
        // drop elaboration at scope exit (owning locals in nested
        // blocks)
        (
            "drop-elaboration",
            "local outer = { 1 }\nif true then\n    local inner = { 2, 3 }\n    print(#inner)\nend\nprint(#outer)\n".into(),
        ),
        // the params line: none, one, several
        (
            "params-line",
            "function none()\n    return 7\nend\nfunction one(a: int): int\n    return a\nend\nfunction three(a: int, b: string, c: float): int\n    return a + #b\nend\nprint(none(), one(1), three(2, \"x\", 0.5))\n".into(),
        ),
    ];
    for (name, body) in &cases {
        diff_mir_case(&dir, &format!("mirbat/{name}"), body);
    }
    eprintln!("stage4/mir-battery: {} cases ok (3 tiers each)", cases.len());
}

/// The compiler's own sources through the MIR differential — the
/// MIR of the MIR lowerer included (mir.ir lowers itself through the
/// self-hosted front end). These are the biggest inputs (analyze.ir
/// alone is 30k MIR lines), so they run native-only: the
/// interpreters need step budgets past the 5M default. The slowest
/// test of the suite (each of the 12 inputs is a full native
/// mir-driver pipeline) — SKIPPED in quick mode; STAGE4_FULL=1 runs
/// it.
#[test]
fn diff_mir_self_source() {
    if !full_mode() {
        eprintln!("stage4/mir-self: SKIPPED (quick mode — set STAGE4_FULL=1)");
        return;
    }
    let dir = Dir::new("mir_self");
    install_driver(&dir, "mir-driver.ir");
    let comp = repo_root().join("compiler");
    let mut names: Vec<String> = std::fs::read_dir(&comp)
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
    assert!(names.len() >= 11, "the compiler shrank: {}", names.len());
    // sanity: mir.ir's own MIR is big (it lowers itself)
    {
        dir.write("probe.ir", "");
        let o = {
            let mut c = Command::new(ir_binary());
            c.args(["check", "compiler/mir.ir", "--emit=mir"])
                .current_dir(dir.path());
            run(&mut c)
        };
        assert_eq!(o.code, 0, "mir.ir must check clean:\n{}", o.stderr);
        assert!(
            o.stdout.lines().count() > 30_000,
            "mir.ir's own MIR shrank: {} lines",
            o.stdout.lines().count()
        );
    }
    for n in &names {
        let path = format!("compiler/{n}");
        let o = mir_oracle_at(&dir, &path);
        let out = mir_driver_native(&native_mir_driver(), &dir, &path);
        // full MIR-text equality (the front end of every compiler
        // module is clean; the oracle always produces reference text)
        assert_eq!(
            o.stdout, out.stdout,
            "mir-self/{n}: MIR text differs oracle/native"
        );
        assert_eq!(o.stderr, out.stderr, "mir-self/{n}: diagnostics differ");
        assert_eq!(o.code, out.code, "mir-self/{n}: exit code");
    }
    // the driver itself as an input (requires ./compiler/* — present)
    let o = mir_oracle_at(&dir, "mir-driver.ir");
    let out = mir_driver_native(&native_mir_driver(), &dir, "mir-driver.ir");
    assert_eq!(o.stdout, out.stdout, "mir-self/driver: MIR text differs");
    assert_eq!(o.stderr, out.stderr, "mir-self/driver: diagnostics differ");
    assert_eq!(o.code, out.code, "mir-self/driver: exit code");
    eprintln!(
        "stage4/mir-self: {} compiler sources + the driver ok (native)",
        names.len() + 1
    );
}

/// Grammar soup and byte mutations through the MIR differential (the
/// Stage 3 generators, 4e-1 seeds — no `require` can be generated,
/// so no module loading happens here). Quick mode runs 12 cases;
/// STAGE4_FULL=1 runs 60.
#[test]
fn diff_mir_fuzz_grammar_soup() {
    let dir = Dir::new("mir_soup");
    install_driver(&dir, "mir-driver.ir");
    let n = fuzz_count();
    let mut rng = common::Rng::new(0x4952_3445); // "IR4E"
    for i in 0..n {
        let src = common::random_program(&mut rng);
        diff_mir_case(&dir, &format!("mir-soup/{i}"), &src);
    }
    eprintln!("stage4/mir-soup: {n} cases ok (3 tiers each)");
}

#[test]
fn diff_mir_fuzz_mutations() {
    let dir = Dir::new("mir_mut");
    install_driver(&dir, "mir-driver.ir");
    let n = fuzz_count();
    let mut rng = common::Rng::new(0x4952_3446); // "IR4F"
    for i in 0..n {
        let seed = common::SEED_CORPUS[i % common::SEED_CORPUS.len()];
        let src = common::mutate(seed, &mut rng);
        diff_mir_case(&dir, &format!("mir-mutation/{i}"), &src);
    }
    eprintln!("stage4/mir-mutations: {n} cases ok (3 tiers each)");
}

/// Mutation check: the harness must catch a single diverging MIR
/// line. Every tampered variant of the oracle's text must UNEQUAL
/// the real mir-driver output — the comparison has no blind spot a
/// one-line divergence could slip through.
#[test]
fn harness_detects_mir_divergence() {
    let dir = Dir::new("mir_mutation_check");
    install_driver(&dir, "mir-driver.ir");
    let src = "local t = { x = 2, y = 1.5 }\nfunction f(a: int): int\n    if a > 1 then\n        return a + 2\n    end\n    return 1\nend\nif f(t.x) > 2 then\n    print(\"big\", t.y)\nend\n";
    dir.write("case.ir", src);
    let o = mir_oracle_at(&dir, "case.ir");
    let t = mir_driver_tree(&dir, "case.ir");
    assert_eq!(o.stdout, t.stdout, "sanity: the untampered case must pass");
    let lines: Vec<&str> = o.stdout.lines().collect();
    assert!(lines.len() >= 12, "unexpectedly small MIR dump");
    // one stmt payload changed
    let mut tampered: Vec<(&str, String)> = Vec::new();
    {
        let idx = lines.iter().position(|l| l.contains("a + 2")).expect("the Bin line");
        let v: Vec<String> = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .into_iter()
            .enumerate()
            .map(|(i, l)| if i == idx { l.replacen("a + 2", "a + 3", 1) } else { l })
            .collect();
        tampered.push(("stmt payload", v.join("\n") + "\n"));
    }
    // a block id in a branch target changed
    {
        let idx = lines.iter().position(|l| l.contains("branch")).expect("the branch line");
        let v: Vec<String> = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .into_iter()
            .enumerate()
            .map(|(i, l)| if i == idx { l.replacen("bb1", "bb2", 1) } else { l })
            .collect();
        tampered.push(("branch target", v.join("\n") + "\n"));
    }
    // a const payload changed (float)
    {
        let idx = lines.iter().position(|l| l.contains("1.5")).expect("the float line");
        let v: Vec<String> = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .into_iter()
            .enumerate()
            .map(|(i, l)| if i == idx { l.replacen("1.5", "1.6", 1) } else { l })
            .collect();
        tampered.push(("float const", v.join("\n") + "\n"));
    }
    // one line dropped
    {
        let idx = lines.iter().position(|l| l.contains("t.x")).expect("the field line");
        let mut v: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        v.remove(idx);
        tampered.push(("line dropped", v.join("\n") + "\n"));
    }
    for (what, text) in &tampered {
        assert_ne!(
            *text, t.stdout,
            "mir mutation check: a tampered dump ({what}) still matched"
        );
    }
}

// ---------------------------------------------------------------------------
// Slice 4e-2: the MIR ownership analyses (compiler/miran.ir against
// analysis.rs's definite-init + partial-moves)
// ---------------------------------------------------------------------------

/// One 4e-2/4e-3 battery case with its expected codes: the oracle's
/// stderr must contain every `must` code (non-triviality — the case
/// really exercises the surface; a code listed TWICE requires two
/// blocks, pinning the no-dedup double-report shapes) and must NOT
/// contain any `must_not` code, before the usual three-tier byte
/// comparison runs.
fn diff_miran_case(dir: &Dir, tag: &str, src: &str, must: &[&str], must_not: &[&str]) {
    dir.write("case.ir", src);
    let o = mir_oracle_at(dir, "case.ir");
    for code in must {
        let have = o.stderr.matches(&format!("error[{code}]")).count();
        let want = must.iter().filter(|c| *c == code).count();
        assert!(
            have >= want,
            "{tag}: the oracle reports {code} {have}x (the case wants {want}x — it is vacuous):\n{}",
            o.stderr
        );
    }
    for code in must_not {
        assert!(
            !o.stderr.contains(&format!("error[{code}]")),
            "{tag}: the oracle unexpectedly reports {code}:\n{}",
            o.stderr
        );
    }
    diff_mir_case_at(dir, tag, "case.ir");
}

/// The 4e-2 battery: every shape the two analyses own — the
/// must-report and the must-not-report side of each rule, on all
/// three tiers through the full mir-driver differential.
#[test]
fn diff_miran_battery() {
    let dir = Dir::new("miran_battery");
    install_driver(&dir, "mir-driver.ir");
    let cases: Vec<(&str, String, Vec<&str>, Vec<&str>)> = vec![
        // ---- IR0390: must report ----
        (
            "390-global-before-assign",
            "print(g)\ng = 1\n".into(),
            vec!["IR0390"],
            vec![],
        ),
        (
            "390-branch-read-before-assign",
            "local c = true\nif c then\n    print(g)\nend\ng = 1\n".into(),
            vec!["IR0390"],
            vec![],
        ),
        (
            "390-loop-header-and-body",
            "while g < 3 do\n    g = g + 1\nend\ng = 0\n".into(),
            vec!["IR0390"],
            vec![],
        ),
        (
            "390-iterfor-snapshot",
            "for k, v in ipairs(g) do\n    print(v)\nend\ng = { 1 }\n".into(),
            vec!["IR0390"],
            vec![],
        ),
        (
            "390-short-circuit-rhs",
            // g is a BOOL here: since the 5c global type-flow fix, an
            // int assignment would type g as int and `c and g` would
            // be a compile-time IR0604 (bool and int) before the
            // IR0390 analysis ever runs — the case went vacuous. The
            // bool assignment keeps the short-circuit-RHS shape
            // well-typed, so the definite-init read still reports.
            "local c = true\nif c and g then\n    print(1)\nend\ng = true\n".into(),
            vec!["IR0390"],
            vec![],
        ),
        (
            "390-first-read-per-stmt",
            // one statement reading g AND h reports only g (the first
            // offending read); h reports in its own later statement
            "print(g, h)\nprint(h)\ng = 1\nh = 2\n".into(),
            vec!["IR0390"],
            vec![],
        ),
        // ---- IR0390: must NOT report ----
        (
            "390-ok-nil-local",
            "local x\nprint(x)\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        (
            "390-ok-branch-local-used-inside",
            "local n = 1\nif n > 0 then\n    local msg = \"pos\"\n    print(msg)\nend\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        (
            "390-ok-global-init-before-branch",
            "g = 0\nlocal c = true\nif c then\n    g = 1\nend\nprint(g)\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        (
            "390-ok-unreachable-after-break",
            // the block after the mid-block break has no predecessors:
            // its read of the later-assigned global is skipped
            "while true do\n    break\n    print(g)\nend\ng = 1\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        (
            "390-ok-terminator-reads",
            // a bare truthiness test is a TERMINATOR operand, not a
            // statement read — never reported
            "if g then\n    print(1)\nend\nwhile g do\n    break\nend\nrepeat\n    print(1)\nuntil g\ng = 1\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        (
            "390-ok-global-read-in-function",
            // a bare Global read in a function body is skipped
            "function f(): int\n    return g\nend\ng = 1\nprint(f())\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        (
            "390-ok-params",
            // parameters are initialized at entry, never reported
            "function f(a: int, b: int[]): int\n    print(a, #b)\n    return a\nend\nprint(f(1, { 2 }))\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        (
            "390-ok-scope-drop-reads",
            // drop elaboration reads every owning local at scope exit
            // — all initialized before
            "local outer = { 1 }\nif true then\n    local inner = { 2, 3 }\n    print(#inner)\nend\nprint(#outer)\n".into(),
            vec![],
            vec!["IR0390"],
        ),
        // ---- IR0384-MIR: must report ----
        (
            "384-call-arg",
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-assign",
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\nlocal s = r\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-drop",
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\ndrop r\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-copy-builtin-arg",
            // copy(r) is a builtin CALL: its argument is a whole use
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\nlocal q = copy(r)\nprint(q.n)\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-two-fields-sorted",
            "local r = { owner = \"Ada\", tags = { \"a\" }, prof = { name = \"x\" } }\nlocal a = r.tags\nlocal b = r.prof\ntake(r)\nfunction take(x)\n    print(x.owner)\nend\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-double-whole-use",
            // the moved set survives an emission: two uses, two blocks
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\ntake(r)\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-param-record",
            "local c = true\nfunction f(x)\n    local t = x.tags\n    take(x)\nend\nfunction take(y)\n    print(y.n)\nend\nlocal r = { tags = { 1 }, n = 5 }\nf(r)\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-global-slot-aliasing",
            // the pinned aliasing artifact: a GetField on a bare
            // Global roots into the local slot space, so in a
            // function whose slot 0 is an owning param, reading
            // global #0's field records a move keyed on that param
            "g = { tags = { 1 }, own = \"o\" }\nfunction f(a: int[]): int\n    local t = g.tags\n    take(a)\n    return 1\nend\nfunction take(x)\n    print(#x)\nend\nf({ 2 })\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        (
            "384-move-again-after-reinit-latest-site",
            // SetField re-initializes; a second move re-records with
            // the LATEST site
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\nr.tags = { 2 }\nlocal u = r.tags\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n".into(),
            vec!["IR0384"],
            vec![],
        ),
        // ---- IR0384-MIR: must NOT report ----
        (
            "384-ok-value-field-copies",
            // SPEC 3.2: int/float/bool/str fields copy on read
            "local r = { owner = \"Ada\", balance = 0 }\nlocal o = r.owner\nlocal b = r.balance\ntake(r)\nfunction take(x)\n    print(x.owner)\nend\n".into(),
            vec![],
            vec!["IR0384"],
        ),
        (
            "384-ok-setfield-reinit",
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\nr.tags = { 2 }\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n".into(),
            vec![],
            vec!["IR0384"],
        ),
        (
            "384-ok-move-in-other-block",
            // the moved set resets at every block boundary
            "local c = true\nlocal r = { tags = { 1 }, n = 5 }\nif c then\n    local t = r.tags\nend\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n".into(),
            vec![],
            vec!["IR0384"],
        ),
        (
            "384-ok-projection-chain",
            // r.prof.name: the intermediate feeds the projection, the
            // leaf's base is a temp — nothing moves out of r
            "local r = { owner = \"Ada\", prof = { name = \"x\" } }\nprint(r.prof.name)\ntake(r)\nfunction take(x)\n    print(x.owner)\nend\n".into(),
            vec![],
            vec!["IR0384"],
        ),
        (
            "384-ok-deep-projection",
            "local r = { owner = \"Ada\", prof = { name = \"x\", deep = { 9 } } }\nlocal d = r.prof.deep\ntake(r)\nfunction take(x)\n    print(x.owner)\nend\n".into(),
            vec![],
            vec!["IR0384"],
        ),
        (
            "384-ok-non-whole-uses",
            // a remaining field read is not a whole use
            "local r = { tags = { 1 }, n = 5 }\nlocal t = r.tags\nprint(r.n)\nlocal u = r.n\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n".into(),
            vec!["IR0384" ],
            vec![],
        ),
        (
            "384-ok-shadowing",
            // the inner r is a different slot; its move dies with the
            // branch
            "local r = { tags = { 1 }, n = 5 }\nlocal c = true\nif c then\n    local r2 = r\nend\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n".into(),
            vec![],
            vec!["IR0384"],
        ),
        // ---- ordering across functions ----
        (
            "order-fn-before-main",
            // f's IR0384 (fid order) precedes main's IR0390
            "function f(x)\n    local t = x.tags\n    take(x)\nend\nfunction take(y)\n    print(y.n)\nend\nlocal r = { tags = { 1 }, n = 5 }\nprint(g)\ng = 1\nf(r)\n".into(),
            vec!["IR0384", "IR0390"],
            vec![],
        ),
    ];
    for (name, body, must, must_not) in &cases {
        diff_miran_case(&dir, &format!("miran/{name}"), body, must, must_not);
    }
    eprintln!(
        "stage4/miran-battery: {} cases ok (3 tiers each)",
        cases.len()
    );
}

/// The slice-4e-3 battery: every shape the two reachability analyses
/// own — the write family of IR0502 (SetField/SetIndex/Drop, nested
/// projections, the write-after-loop quirk, break/continue/return
/// guards, branches, unreachable code, loop forms that never track),
/// the loan family of IR0503 (moves in the live region, borrows
/// ending at the last use, the creation-block refinement, shadowing,
/// reassignment, consume-call args, function locals, globals and the
/// slot-aliasing quirk), overlapping and disjoint regions (the
/// nested/sequential no-dedup double reports), the emission order
/// (0390 < 0502 < 0503, functions before main) and, since 4f, the
/// moveck-gated shapes (an IR0382-dirty front end stops the pipeline
/// on BOTH sides — no lowering, no 0502/0503). A code listed twice
/// in `must` requires two oracle blocks.
#[test]
fn diff_4e3_battery() {
    let dir = Dir::new("battery4e3");
    install_driver(&dir, "mir-driver.ir");
    let cases: Vec<(&str, String, Vec<&str>, Vec<&str>)> = vec![
        // ---- IR0502: must report (the write family) ----
        (
            "0502-setindex-in-body",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    xs[1] = 99\nend\nprint(xs[1])\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            "0502-setfield-record",
            "local r = { a = 1, b = 2 }\nfor k, v in ipairs(r) do\n    r.a = 9\n    print(v)\nend\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            // a NESTED projection write lowers through a temp
            // (`t = r.prof; t.name = "y"`), so it roots at the temp —
            // the iterated record is shielded and nothing reports
            "0502-ok-nested-field-write",
            "local r = { prof = { name = \"x\" } }\nfor k, v in ipairs(r) do\n    r.prof.name = \"y\"\nend\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // Drop is "the whole", and IR0390 (the un-initialization
            // read) precedes IR0502 within the function
            "0502-drop-in-body",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    drop xs\n    print(v)\nend\n".into(),
            vec!["IR0390", "IR0502"],
            vec![],
        ),
        (
            // the pinned loop-membership quirk: the membership walk
            // keeps every block forward-reachable from the header, so
            // a write AFTER the loop still reports
            "0502-write-after-loop",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    print(v)\nend\nxs[0] = 5\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            "0502-write-after-continue",
            "local xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    if k == 1 then\n        continue\n    end\n    xs[0] = 5\nend\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            "0502-write-after-break-guard",
            "local xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    if k == 1 then\n        break\n    end\n    xs[0] = 5\nend\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            "0502-write-after-return-guard",
            "local xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    if k == 1 then\n        return\n    end\n    xs[0] = 5\nend\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            "0502-write-in-branch",
            "local xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    if k == 1 then\n        xs[0] = 5\n    end\n    print(v)\nend\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            // a chunk global in the main chunk is a Local slot there
            "0502-global-in-main",
            "g = { 1, 2 }\nfor k, v in ipairs(g) do\n    g[0] = 1\nend\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            // the slot-aliasing quirk: a Global-rooted source's slot
            // id names a local of the CURRENT function
            "0502-global-aliasing-in-fn",
            "g = { 1, 2 }\nfunction f(): int\n    for k, v in ipairs(g) do\n        g[0] = 9\n        print(v)\n    end\n    return 1\nend\nf()\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        (
            // two sequential loops: both snapshots' membership sets
            // cover the post-loop write — TWO blocks, no dedup
            "0502-two-loops-double",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    print(v)\nend\nfor k2, v2 in ipairs(xs) do\n    print(v2)\nend\nxs[0] = 9\n".into(),
            vec!["IR0502", "IR0502"],
            vec![],
        ),
        (
            // nested loops over one source: same double report
            "0502-nested-loops-double",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    for k2, v2 in ipairs(xs) do\n        print(v2)\n    end\nend\nxs[0] = 9\n".into(),
            vec!["IR0502", "IR0502"],
            vec![],
        ),
        (
            // the same quirk inside a function: the write after the
            // loop reports there too
            "0502-fn-write-after-loop",
            "function work(xs: int[])\n    for k, v in ipairs(xs) do\n        print(v)\n    end\n    xs[0] = 1\n    return xs\nend\nwork({ 1, 2 })\n".into(),
            vec!["IR0502"],
            vec![],
        ),
        // ---- IR0502: must NOT report ----
        (
            "0502-ok-write-before-loop",
            "xs = { 1, 2, 3 }\nxs[0] = 9\nfor k, v in ipairs(xs) do\n    print(k)\nend\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // a plain read after the loop is not a write
            "0502-ok-read-after-loop",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    print(v)\nend\nprint(xs)\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // unreachable code is never forward-reachable from the
            // header
            "0502-ok-unreachable-write",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    print(v)\nend\nreturn\nxs[0] = 9\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // Call-shaped mutations are not writes
            "0502-ok-call-mutation",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    table.insert(xs, 5)\nend\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // a write inside a CALLED function belongs to that
            // function's own analysis — no cross-function tracking
            "0502-ok-cross-fn-write",
            "function setat(a)\n    a[0] = 1\nend\nlocal xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    setat(xs)\nend\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // while/numeric loops create no snapshot at all
            "0502-ok-while-loop",
            "local xs = { 1, 2 }\nlocal i = 0\nwhile i < 3 do\n    xs[0] = i\n    i += 1\nend\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // a table literal source lowers through a temp, no
            // DeepCopy
            "0502-ok-expr-source",
            "local xs = { 1 }\nfor k, v in ipairs({ 1, 2 }) do\n    print(v)\nend\nxs[0] = 1\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // a field source (r.tags) lowers through GetField, no
            // DeepCopy
            "0502-ok-field-source",
            "local r = { tags = { 1 } }\nfor k, v in ipairs(r.tags) do\n    print(v)\nend\nr.tags[0] = 9\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // a generic iterator (no ipairs) creates no snapshot
            "0502-ok-generic-iterator",
            "local xs = { 1, 2 }\nfor k, v in xs do\n    print(v)\nend\nxs[0] = 1\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // one loop variable: the lowering skips the GetIndex, so
            // nobody uses the snapshot (the IR0390 on k is expected)
            "0502-ok-one-name",
            "local xs = { 1, 2, 3 }\nfor k in ipairs(xs) do\n    print(k)\nend\nxs[0] = 1\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // a write to a DIFFERENT source than the iterated one
            "0502-ok-other-source-write",
            "local ys = { 1, 2 }\nlocal xs = { 3 }\nfor k, v in ipairs(ys) do\n    xs[0] = 5\nend\n".into(),
            vec![],
            vec!["IR0502"],
        ),
        (
            // iterating a copy: the loan is on the copy, writes to
            // the original do not conflict
            "0502-ok-iterate-copy",
            "local xs = { 1, 2 }\nlocal c = copy(xs)\nfor k, v in ipairs(c) do\n    print(v)\nend\nxs[0] = 1\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // the builtin copy(x) is a Call, never a DeepCopy loan
            "0502-ok-plain-copy-call",
            "local xs = { 1, 2 }\nlocal c = copy(xs)\nlocal sink = xs\nprint(c[1])\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        // ---- IR0503: must report (the loan family) ----
        (
            "0503-move-in-body",
            "local xs = { 1, 2, 3 }\nlocal sink\nfor k, v in ipairs(xs) do\n    sink = xs\n    print(v)\nend\n".into(),
            vec!["IR0503"],
            vec![],
        ),
        (
            "0503-move-in-branch",
            "local xs = { 1, 2, 3 }\nlocal sink\nfor k, v in ipairs(xs) do\n    if k == 2 then\n        sink = xs\n    end\n    print(v)\nend\n".into(),
            vec!["IR0503"],
            vec![],
        ),
        (
            "0503-move-after-break-guard",
            "local xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    if k == 1 then\n        break\n    end\n    sink = xs\nend\n".into(),
            vec!["IR0503"],
            vec![],
        ),
        (
            "0503-move-after-return-guard",
            "local xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    if k == 1 then\n        return\n    end\n    sink = xs\nend\n".into(),
            vec!["IR0503"],
            vec![],
        ),
        (
            // main-chunk shadowing RE-BINDS the hoisted global slot:
            // moving the inner `xs` moves the loan's source
            "0503-move-shadowed-rebind",
            "local xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    local xs = { 3 }\n    sink = xs\nend\n".into(),
            vec!["IR0503"],
            vec![],
        ),
        (
            // nested loops over one source: the move between the
            // inner loop and the outer back edge is live for BOTH
            // loans — two blocks, outer loan first
            "0503-nested-loops-double",
            "local xs = { 1, 2, 3 }\nlocal sink\nfor k, v in ipairs(xs) do\n    for k2, v2 in ipairs(xs) do\n        print(v2)\n    end\n    sink = xs\nend\n".into(),
            vec!["IR0503", "IR0503"],
            vec![],
        ),
        (
            // a loan on a FUNCTION local (the param)
            "0503-fn-local-move",
            "function work(xs: int[])\n    local sink\n    for k, v in ipairs(xs) do\n        sink = xs\n    end\n    return sink\nend\nwork({ 1, 2 })\n".into(),
            vec!["IR0503"],
            vec![],
        ),
        (
            // the pairs alias lowers identically; both codes fire,
            // IR0502 before IR0503 within the function
            "0503-pairs-both-codes",
            "local xs = { 1, 2 }\nlocal sink\nfor k, v in pairs(xs) do\n    xs[0] = 5\n    sink = xs\nend\n".into(),
            vec!["IR0502", "IR0503"],
            vec![],
        ),
        (
            // functions before main in emission order
            "order-fn-before-main",
            "function work(ys: int[])\n    for k, v in ipairs(ys) do\n        ys[0] = 1\n    end\n    return ys\nend\nlocal xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    sink = xs\nend\nwork({ 3 })\n".into(),
            vec!["IR0502", "IR0503"],
            vec![],
        ),
        // ---- IR0503: must NOT report ----
        (
            // borrows end at the last use: a move AFTER the loop is
            // outside the live region (post-loop blocks cannot reach
            // a use block)
            "0503-ok-move-after-loop",
            "local xs = { 1, 2, 3 }\nlocal sink\nfor k, v in ipairs(xs) do\n    print(v)\nend\nsink = xs\nprint(#sink)\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // a whole-record read after the loop (Copy, not Move)
            "0503-ok-read-after-loop",
            "local xs = { 1, 2, 3 }\nfor k, v in ipairs(xs) do\n    print(v)\nend\nprint(xs)\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // a consume-mode CALL argument's Move lives in the Call's
            // arg list, not an Assign — the pinned non-arm
            "0503-ok-consume-call-arg",
            "function eat(xs: int[])\n    print(#xs)\nend\nlocal a = { 1, 2 }\nfor k, v in ipairs(a) do\n    eat(a)\nend\n".into(),
            vec![],
            vec!["IR0503"],
        ),
        (
            // a move of a different source inside the loop
            "0503-ok-move-other-source",
            "local ys = { 1, 2 }\nlocal xs = { 3 }\nlocal sink\nfor k, v in ipairs(ys) do\n    sink = xs\nend\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // reassignment is an Assign whose value is a temp, not a
            // Move of the source — and Assign is not a 0502 write
            "0503-ok-reassignment",
            "local xs = { 1, 2 }\nfor k, v in ipairs(xs) do\n    xs = { 4, 5 }\nend\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        (
            // a move inside a NESTED FUNCTION is a Global place move
            // there — no conflict with the main-chunk loan
            "0503-ok-move-in-nested-fn",
            "local xs = { 1, 2 }\nlocal sink\nfunction mv()\n    sink = xs\nend\nfor k, v in ipairs(xs) do\n    mv()\nend\n".into(),
            vec![],
            vec!["IR0502", "IR0503"],
        ),
        // ---- the moveck-gated shapes (the old phantom cases): the
        // oracle's IR0382 stops the pipeline before the MIR analyses,
        // and since 4f the .ir side reports the same IR0382 and also
        // refuses to lower — both sides agree, no phantoms anywhere
        (
            // the double move trips the moveck (use after move);
            // neither side lowers, so no IR0503 can appear
            "moveck-double-move",
            "local xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    sink = xs\n    sink = xs\nend\n".into(),
            vec!["IR0382"],
            vec!["IR0502", "IR0503"],
        ),
        (
            // the same shape for IR0502: the moveck's IR0382 gates the
            // write-check the loop would otherwise report
            "moveck-move-then-write",
            "local xs = { 1, 2 }\nlocal b = xs\nfor k, v in ipairs(xs) do\n    xs[0] = 5\nend\n".into(),
            vec!["IR0382"],
            vec!["IR0502", "IR0503"],
        ),
    ];
    for (name, body, must, must_not) in &cases {
        diff_miran_case(&dir, &format!("4e3/{name}"), body, must, must_not);
    }
    // the emission order the must/must_not lists cannot pin: within
    // one function IR0390 < IR0502 < IR0503
    {
        dir.write("case.ir", "print(g)\ng = 1\nlocal xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    xs[0] = 5\n    sink = xs\nend\n");
        let o = mir_oracle_at(&dir, "case.ir");
        let i390 = o.stderr.find("error[IR0390]").expect("IR0390");
        let i502 = o.stderr.find("error[IR0502]").expect("IR0502");
        let i503 = o.stderr.find("error[IR0503]").expect("IR0503");
        assert!(
            i390 < i502 && i502 < i503,
            "the per-function order 0390 < 0502 < 0503 broke:\n{}",
            o.stderr
        );
    }
    // and the old phantom shape must now be SYMMETRIC: the double
    // move reports IR0382 on both sides and neither side lowers (the
    // .ir driver emits no MIR text and no MIR-analysis diagnostics)
    {
        dir.write("case.ir", "local xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    sink = xs\n    sink = xs\nend\n");
        let o = mir_oracle_at(&dir, "case.ir");
        let t = mir_driver_tree(&dir, "case.ir");
        assert_eq!(
            o.stderr.matches("error[IR0382]").count(),
            1,
            "the moveck case's oracle must report the use-after-move:\n{}",
            o.stderr
        );
        assert_eq!(
            t.stderr.matches("error[IR0382]").count(),
            1,
            "the .ir side must report the same moveck block:\n{}",
            t.stderr
        );
        assert_eq!(
            t.stderr.matches("error[IR0503]").count(),
            0,
            "the .ir side must not lower over a moveck-dirty front end:\n{}",
            t.stderr
        );
        assert!(o.stdout.is_empty() && t.stdout.is_empty(), "neither side lowers");
    }
    eprintln!(
        "stage4/battery4e3: {} cases ok (3 tiers each)",
        cases.len()
    );
}

// ---------------------------------------------------------------------------
// Slice 4f: the moveck/mode battery (compiler/analyze.ir's 4f surface
// against analyze.rs's move checks + mode inference)
// ---------------------------------------------------------------------------

/// One 4f battery case with its expected shape: the oracle's stderr
/// must contain every `must` code (a code listed twice requires two
/// blocks) and no `must_not` code; the oracle's modes section (the
/// types-stable run carries --show-modes) must contain every
/// `modes_must` line ("  name: mode") and no `modes_must_not` line.
/// Then the usual three-tier byte comparison.
fn diff_4f_case(
    dir: &Dir,
    tag: &str,
    src: &str,
    must: &[&str],
    must_not: &[&str],
    modes_must: &[&str],
    modes_must_not: &[&str],
) {
    dir.write("case.ir", src);
    let o_res = oracle(dir, "resolve-stable");
    let o_typ = oracle(dir, "types-stable");
    for code in must {
        let have = o_res.stderr.matches(&format!("error[{code}]")).count();
        let want = must.iter().filter(|c| *c == code).count();
        assert!(
            have >= want,
            "{tag}: the oracle reports {code} {have}x (the case wants {want}x — it is vacuous):\n{}",
            o_res.stderr
        );
    }
    for code in must_not {
        assert!(
            !o_res.stderr.contains(&format!("error[{code}]")),
            "{tag}: the oracle unexpectedly reports {code}:\n{}",
            o_res.stderr
        );
    }
    for line in modes_must {
        assert!(
            o_typ.stdout.contains(&format!("{line}\n")),
            "{tag}: the modes section lost `{line}`:\n{}",
            o_typ.stdout
        );
    }
    for line in modes_must_not {
        assert!(
            !o_typ.stdout.contains(&format!("{line}\n")),
            "{tag}: the modes section unexpectedly holds `{line}`:\n{}",
            o_typ.stdout
        );
    }
    diff_case(dir, tag, src);
}

/// The 4f battery: every shape the moveck pass and the mode inference
/// own — the must-report and must-not-report side of each rule, on all
/// three tiers through the full check-driver differential. The quirks
/// are called out inline; they are all Rust's behavior, pinned.
#[test]
fn diff_4f_battery() {
    let dir = Dir::new("battery4f");
    install_driver(&dir, "check-driver.ir");
    let cases: Vec<(
        &str,
        String,
        Vec<&str>,
        Vec<&str>,
        Vec<&str>,
        Vec<&str>,
    )> = vec![
        // ---- IR0382: must report (the use-after-move family) ----
        (
            "0382-drop-then-use",
            "local t = { 1 }\ndrop(t)\nprint(t)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // drop of a COPY type still marks (no is_owning test on Drop)
            "0382-drop-int-then-use",
            "local x = 5\ndrop(x)\nprint(x)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // `local b = a` moves a (owning init), the use reports
            "0382-owning-init-move",
            "local a = { 1 }\nlocal b = a\nprint(a)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // the move is visible through a field read too
            "0382-field-after-move",
            "local a = { x = 1 }\nlocal b = a\nprint(a.x)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // a function PARAM dropped then used (params live in the
            // base frame, so moveck sees them; body locals do not —
            // see the must-not side)
            "0382-param-drop-then-use",
            "function f(t)\n    drop(t)\n    print(t)\nend\nf({ 1 })\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // a consume-mode CALL argument reports on ITSELF: moveck
            // marks the args before read-checking them
            "0382-consume-arg-self",
            "function eat(x)\n    drop(x)\nend\nlocal t = { 1 }\neat(t)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // f(x, x) with one consume param: BOTH uses report, both
            // "moved here" spans are the SECOND argument's (the
            // overwrite) — the no-dedup double report
            "0382-double-arg-quirk",
            "function f(a, b)\n    drop(a)\n    return b\nend\nlocal x = { 1 }\nf(x, x)\n".into(),
            vec!["IR0382", "IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // a branch's move persists into the sibling arm and after
            // the join (moveck pushes no frames: the no-merge Phase 1
            // approximation)
            "0382-branch-persist",
            "local t = { 1 }\nif true then\n    local u = t\n    print(u)\nelse\n    print(t)\nend\nprint(t)\n".into(),
            vec!["IR0382", "IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            "0382-while-move",
            "local t = { 1 }\nlocal i = 0\nwhile i < 1 do\n    local u = t\n    print(u)\n    i += 1\nend\nprint(t)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            "0382-numfor-move",
            "local t = { 1 }\nfor i = 1, 2 do\n    local u = t\n    print(u)\nend\nprint(t)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            "0382-repeat-move",
            "local t = { 1 }\nlocal i = 0\nrepeat\n    local u = t\n    print(u)\n    i += 1\nuntil i > 0\nprint(t)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // the iterfor move: the after-loop use reports (and the
            // IR0503 the loop borrow would flag is gated away — the
            // front end is dirty, so no MIR analyses run; its clean
            // counterpart is the 4e-3 battery's case)
            "0382-iterfor-move",
            "local t = { 1, 2 }\nfor k, v in ipairs(t) do\n    local u = t\n    print(u)\nend\nprint(t)\n".into(),
            vec!["IR0382"],
            vec!["IR0502", "IR0503"],
            vec![],
            vec![],
        ),
        (
            // globals move like locals (the main-chunk scope)
            "0382-global-drop-use",
            "g = { 1 }\ndrop(g)\nprint(g)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // a compound assign reads its target after the drop
            "0382-compound-after-drop",
            "local n = 1\ndrop(n)\nn += 1\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // the moved name flows into another call's argument
            "0382-typeof-after-move",
            "local t = { 1 }\ndrop(t)\nprint(type_of(t))\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // `return t` makes the param consume — and the call-site
            // argument reports on itself (escape through return)
            "0382-escape-return",
            "function esc(t)\n    return t\nend\nlocal xs = { 1 }\nesc(xs)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // escape through a table field (a named field's value)
            "0382-escape-table",
            "function esc(t)\n    local u = { v = t }\n    return u\nend\nlocal xs = { 1 }\nesc(xs)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // an indexed ASSIGNMENT is NOT an escape (only table
            // constructors and returns escape): `u[1] = t` keeps the
            // param read — no consume, no call-site self-report
            "0382-not-indexed-assign",
            "function esc(t)\n    local u = { }\n    u[1] = t\n    return u\nend\nlocal xs = { 1 }\nesc(xs)\nprint(xs)\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  t: read"],
            vec!["  t: consume"],
        ),
        (
            // an ASSIGN whose value is an owning Var moves the source
            // (the target's revive does not save the SOURCE — distinct
            // from the local-decl shape)
            "0382-assign-value-move",
            "local a = { 1 }\nlocal b = { 2 }\nb = a\nprint(a)\nprint(b)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // nested consume: outer passes its param to the inner
            // consumer — a READ for outer's own scan, so only the
            // outer call site's argument reports
            "0382-nested-consume",
            "function inner(c)\n    drop(c)\nend\nfunction outer(c)\n    inner(c)\n    return 1\nend\nlocal t = { 1 }\nouter(t)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // a mid-block Stmt::Return's value is read-checked (it
            // needs a dead statement after it to parse as a Return
            // stmt rather than the block's trailing return; the
            // trailing shape is the must-not case below)
            "0382-midblock-return",
            "function f(t)\n    drop(t)\n    return t\n    print(1)\nend\nf({ 1 })\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // a LOCAL function's moveck diagnostics are ALWAYS
            // discarded: analyze_local_fn_with_self (with its
            // moveck_fn) runs only on the first visit — inside C0 or
            // round 1, whose diagnostics the round structure throws
            // away — and the re-declare path re-checks the body
            // without moveck. Only the fn's MODES survive (they live
            // on the FnInfo, not in the diagnostic stream)
            "0382-not-local-fn-param",
            "local function f(t)\n    drop(t)\n    print(t)\nend\nf({ 1 })\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  t: consume"],
            vec![],
        ),
        // ---- IR0382: must NOT report ----
        (
            // mutate-mode callee: use after the call is fine
            "0382-not-mutate",
            "function mut(t)\n    t[1] = 9\nend\nlocal xs = { 1 }\nmut(xs)\nprint(xs[1])\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  t: mutate"],
            vec!["  t: consume"],
        ),
        (
            // read-mode callee: plain uses
            "0382-not-read",
            "function rd(t)\n    print(#t)\nend\nlocal xs = { 1 }\nrd(xs)\nprint(xs[1])\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  t: read"],
            vec![],
        ),
        (
            // recursion terminates and stays read (the scan never
            // recurses into callees)
            "0382-not-recursive",
            "function rec(n, t)\n    if n <= 0 then\n        return 0\n    end\n    return rec(n - 1, t)\nend\nlocal xs = { 1 }\nprint(rec(3, xs))\nprint(xs[1])\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  n: read", "  t: read"],
            vec![],
        ),
        (
            // an inner local shadows the moved name: is_moved stops
            // at the declaring scope
            "0382-not-shadow",
            "local t = { 1 }\ndrop(t)\nif true then\n    local t = { 2 }\n    print(t)\nend\n".into(),
            vec![],
            vec!["IR0382"],
            vec![],
            vec![],
        ),
        (
            // reassignment revives the binding
            "0382-not-reassign",
            "local t = { 1 }\ndrop(t)\nt = { 2 }\nprint(t)\n".into(),
            vec![],
            vec!["IR0382"],
            vec![],
            vec![],
        ),
        (
            // `local x = x`: reads the old x, marks it, then the
            // declaration unmarks it — revived
            "0382-not-local-x-eq-x",
            "local x = { 1 }\nlocal x = x\nprint(x)\n".into(),
            vec![],
            vec!["IR0382"],
            vec![],
            vec![],
        ),
        (
            // a name moved inside an inner block, used after it: the
            // binding left scope, so the IR0101 the checks emitted is
            // the ONLY report (the lookup guard suppresses the
            // IR0382 cascade)
            "0382-not-inner-block",
            "if true then\n    local t = { 1 }\n    drop(t)\nend\nprint(t)\n".into(),
            vec!["IR0101"],
            vec!["IR0382"],
            vec![],
            vec![],
        ),
        (
            // the method-sugar receiver NEVER reports in moveck
            // (Rust's MethodCall arm has the marking block commented
            // out — the dead `if let` stays dead)
            "0382-not-method-recv",
            "local Account = { }\nfunction Account.new(owner)\n    return { owner = owner }\nend\nfunction Account:take()\n    drop(self)\n    return 1\nend\nlocal a = Account.new(\"Ada\")\nprint(a:take())\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  self: consume"],
            vec![],
        ),
        (
            // copy() avoids the move (the memory corpus's fix)
            "0382-not-copy",
            "local a = { 1 }\nlocal b = copy(a)\nprint(a[1])\nprint(b[1])\n".into(),
            vec![],
            vec!["IR0382"],
            vec![],
            vec![],
        ),
        (
            // a consume-mode param of COPY type never moves its
            // argument (res_is_owning gates the marking)
            "0382-not-consume-copy-arg",
            "function eat(n)\n    drop(n)\n    return 1\nend\nlocal x = 5\nprint(eat(x))\nprint(x)\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  n: consume"],
            vec![],
        ),
        (
            // a FUNCTION BODY local's scope frame dies with
            // check_block, so moveck cannot see it: no move, no
            // report (the top-level `local u = t` counterpart above
            // reports)
            "0382-not-body-local",
            "function f()\n    local t = { 1 }\n    local u = t\n    print(t)\nend\nf()\n".into(),
            vec![],
            vec!["IR0382"],
            vec![],
            vec![],
        ),
        (
            // the block-TRAILING return is never moveck'd (only
            // Stmt::Return is — Rust's moveck_block walks stmts only)
            "0382-not-trailing-return",
            "local t = { 1 }\ndrop(t)\nreturn t\n".into(),
            vec![],
            vec!["IR0382"],
            vec![],
            vec![],
        ),
        (
            // a consume-mode call passing a NON-Var argument (a table
            // literal) moves nothing
            "0382-not-literal-arg",
            "function eat(x)\n    drop(x)\nend\neat({ 1 })\n".into(),
            vec![],
            vec!["IR0382"],
            vec!["  x: consume"],
            vec![],
        ),
        // ---- IR0384-HIR: must report (the double-drop family) ----
        (
            "0384h-double-drop",
            "local t = { 1 }\ndrop(t)\ndrop(t)\n".into(),
            vec!["IR0384"],
            vec![],
            vec![],
            vec![],
        ),
        (
            "0384h-param-double-drop",
            "function f(t)\n    drop(t)\n    drop(t)\nend\nf({ 1 })\n".into(),
            vec!["IR0384"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // drop after an owning-init move is the same error
            "0384h-drop-after-move",
            "local a = { 1 }\nlocal b = a\ndrop(a)\n".into(),
            vec!["IR0384"],
            vec![],
            vec![],
            vec![],
        ),
        // ---- IR0384-HIR: must NOT report ----
        (
            // drop, reassign, drop again: the reassignment revived it
            "0384h-not-reassign",
            "local t = { 1 }\ndrop(t)\nt = { 2 }\ndrop(t)\n".into(),
            vec![],
            vec!["IR0384"],
            vec![],
            vec![],
        ),
        (
            // a shadowing local is a fresh binding: its drop is fine
            "0384h-not-shadow",
            "local t = { 1 }\ndrop(t)\nif true then\n    local t = { 2 }\n    drop(t)\nend\n".into(),
            vec![],
            vec!["IR0384"],
            vec![],
            vec![],
        ),
        // ---- the mode inference (--show-modes) ----
        (
            // all three modes in one program; a plain rebind of the
            // param is NOT mutate (only field/index bases are)
            "modes-all-three",
            "function f(c, m, r)\n    drop(c)\n    m[1] = 2\n    print(r)\n    m = { 9 }\nend\nf({ 1 }, { 2 }, 3)\n".into(),
            vec![],
            vec![],
            vec!["  c: consume", "  m: mutate", "  r: read"],
            vec![],
        ),
        (
            // consume beats mutate regardless of statement order: the
            // mutate-then-drop function stays consume (and is clean —
            // nothing reads t after the drop)
            "modes-precedence",
            "function a(t)\n    t[1] = 1\n    drop(t)\nend\na({ 1 })\n".into(),
            vec![],
            vec![],
            vec!["  t: consume"],
            vec!["  t: mutate"],
        ),
        (
            // a consume stays consume under a LATER field assign (the
            // scan only upgrades Read -> Mutate): the error run
            // denies the modes print, but the call-site self-report
            // proves the param was consume — a mutate would not mark
            // the argument at all
            "0382-consume-stays-under-assign",
            "function b(t)\n    drop(t)\n    t[1] = 1\nend\nlocal xs = { 1 }\nb(xs)\n".into(),
            vec!["IR0382"],
            vec![],
            vec![],
            vec![],
        ),
        (
            // a field assign on a NESTED base is a plain read for the
            // param (scan_expr_assign sees `t.inner`, a Field — not
            // the Var — so only a DIRECT `t[...]`/`t.f` base mutates)
            "modes-nested-base",
            "function f(t)\n    t.inner[1] = 2\nend\nf({ inner = { 1 } })\n".into(),
            vec![],
            vec![],
            vec!["  t: read"],
            vec!["  t: mutate"],
        ),
        (
            // a COMPOUND assign's target is scanned as a plain READ
            // (Rust's scan_stmt Compound arm has no mutate rule) —
            // `t[1] += 1` never mutates
            "modes-compound-quirk",
            "function f(t)\n    t[1] += 1\nend\nf({ 1 })\n".into(),
            vec![],
            vec![],
            vec!["  t: read"],
            vec!["  t: mutate"],
        ),
        (
            // escapes: the block-TRAILING return and the mid-block
            // Stmt::Return both scan_escape; a table CONSTRUCTOR's
            // indexed KEY is a plain read (only its value escapes)
            "modes-escapes",
            "function a(t)\n    local u = { [t] = 1 }\n    return u\nend\nfunction b(t)\n    if t ~= nil then\n        return 1\n    end\n    return t\nend\na({ 1 })\nb({ 2 })\n".into(),
            vec![],
            vec![],
            vec!["  t: read", "  t: consume"],
            vec![],
        ),
        (
            // loops and branches are scanned; the loop VARIABLE of a
            // numfor/iterfor is not a param
            "modes-control-flow",
            "function f(t)\n    while t ~= nil do\n        t[1] = 1\n        break\n    end\n    for i = 1, 2 do\n        print(i, t)\n    end\n    repeat\n        t[1] = 2\n    until true\n    if t ~= nil then\n        print(t)\n    end\nend\nf({ 1 })\n".into(),
            vec![],
            vec![],
            vec!["  t: mutate"],
            vec!["  t: consume"],
        ),
        (
            // the method sugar's self is a param like any other (a
            // plain field assign mutates it; the compound form does
            // not — the quirk above)
            "modes-method-self",
            "local M = { }\nfunction M.new(v)\n    return { x = v }\nend\nfunction M:bump()\n    self.x = self.x + 1\n    return self.x\nend\nlocal m = M.new(1)\nprint(m:bump())\n".into(),
            vec![],
            vec![],
            vec!["  v: consume", "  self: mutate"],
            vec![],
        ),
        (
            // a ZERO-param function prints its header plus an EMPTY
            // line (println over the empty params join); a local
            // function's modes print like any other
            "modes-zero-and-local",
            "function zero()\n    return 1\nend\nlocal function helper(v)\n    return v * 2\nend\nprint(zero())\nprint(helper(21))\n".into(),
            vec![],
            vec![],
            vec!["  zero:", "  v: read"],
            vec![],
        ),
        (
            // calls pass params through as READS for the CALLER's own
            // scan (Phase 1 has no interprocedural summaries): outer
            // stays read even though it hands c to a mutate-mode
            // callee (a consume-mode callee would report on the arg
            // itself — the nested-consume case above)
            "modes-call-is-read",
            "function inner(c)\n    c[1] = 2\nend\nfunction outer(c)\n    inner(c)\n    return 1\nend\nouter({ 1 })\n".into(),
            vec![],
            vec![],
            vec!["  c: mutate", "  c: read"],
            vec!["  c: consume"],
        ),
    ];
    for (name, body, must, must_not, modes_must, modes_must_not) in &cases {
        diff_4f_case(
            &dir,
            &format!("4f/{name}"),
            body,
            must,
            must_not,
            modes_must,
            modes_must_not,
        );
    }
    // the emission order the lists cannot pin: a function's moveck
    // diagnostics come before main's (functions analyze first, in fid
    // order), and two functions report in fid order
    {
        dir.write(
            "case.ir",
            "print(zzz)\nfunction f(t)\n    drop(t)\n    print(t)\nend\nfunction g(u)\n    drop(u)\n    print(u)\nend\nf({ 1 })\ng({ 2 })\n",
        );
        let o = oracle(&dir, "resolve-stable");
        let if_ = o.stderr.find("error[IR0382]").expect("f's IR0382");
        let ig = o.stderr[if_ + 1..]
            .find("error[IR0382]")
            .map(|i| if_ + 1 + i)
            .expect("g's IR0382");
        let imain = o.stderr.find("error[IR0101]").expect("main's IR0101");
        assert!(
            if_ < ig && ig < imain,
            "the moveck order (functions in fid order, then main) broke:\n{}",
            o.stderr
        );
    }
    eprintln!(
        "stage4/battery4f: {} cases ok (3 tiers each)",
        cases.len()
    );
}

/// Mutation check (4f): the full comparison has no blind spot a
/// one-byte divergence in the moveck's or the modes' own output could
/// slip through. Every tampered variant of the oracle's stderr (the
/// IR0382 help, its secondary label, the IR0384 drop message, a
/// dropped block) and of its stdout (a flipped modes line, the modes
/// header dropped, the summary count) must UNEQUAL the real driver's
/// output.
#[test]
fn harness_detects_4f_divergence() {
    let dir = Dir::new("miran_4f_mutation_check");
    install_driver(&dir, "check-driver.ir");
    // one clean program with modes to compare and one error program
    // with both moveck codes
    let clean_src =
        "function f(c, m, r)\n    drop(c)\n    m[1] = 2\n    print(r)\nend\nf({ 1 }, { 2 }, 3)\n";
    let err_src = "local t = { 1 }\nlocal u = t\ndrop(t)\nprint(t)\n";
    dir.write("case.ir", err_src);
    let o_err = oracle(&dir, "resolve-stable");
    let t_err = driver_tree(&dir, "check-driver.ir");
    assert_eq!(o_err.stderr, t_err.stderr, "sanity: the error case must pass");
    assert!(o_err.stderr.contains("error[IR0382]") && o_err.stderr.contains("error[IR0384]"));

    dir.write("case.ir", clean_src);
    let o_clean = oracle(&dir, "types-stable"); // carries --show-modes
    let t_clean = driver_tree(&dir, "check-driver.ir");
    // sanity: the clean case's split halves both match (the oracle's
    // types run STARTS with the header — no leading newline)
    let split_o = if o_clean.stdout.starts_with("types ") {
        0
    } else {
        o_clean.stdout.find("\ntypes ").map(|i| i + 1).expect("types")
    };
    let split_t = t_clean.stdout.find("\ntypes ").map(|i| i + 1).expect("types");
    assert_eq!(&t_clean.stdout[..split_t], {
        let r = oracle(&dir, "resolve-stable");
        r.stdout
    });
    assert_eq!(&t_clean.stdout[split_t..], &o_clean.stdout[split_o..]);
    assert!(o_clean.stdout.contains("inferred parameter modes:"));
    assert!(o_clean.stdout.contains("  c: consume"));

    let mut tampered: Vec<(&str, String, bool)> = Vec::new(); // (what, fake, is_stderr)
    dir.write("case.ir", err_src);
    {
        // the IR0382 help's copy suggestion altered
        let e = o_err.stderr.replacen(
            "if you need both, copy it: `local b = copy(t)`",
            "if you need both, copy it: `local b = clone(t)`",
            1,
        );
        tampered.push(("IR0382 help copy", e, true));
    }
    {
        // the IR0382 secondary label altered
        let e = o_err.stderr.replacen(
            "moved here (tables are not copied automatically)",
            "moved here (tables are never copied automatically)",
            1,
        );
        tampered.push(("IR0382 secondary label", e, true));
    }
    {
        // the IR0384 drop message altered
        let e = o_err.stderr.replacen(
            "`t` was already moved, so it cannot be dropped here",
            "`t` was already moved, so it cannot be dropped",
            1,
        );
        tampered.push(("IR0384 drop message", e, true));
    }
    {
        // one whole IR0382 block dropped (the summary line rides along)
        let without = o_err
            .stderr
            .find("error[IR0382]")
            .map(|i| {
                let mut s = String::from(&o_err.stderr[..i]);
                if let Some(j) = o_err.stderr[i..].find("\nerror") {
                    s.push_str(&o_err.stderr[i + j + 1..]);
                } else if let Some(j) = o_err.stderr[i..].find("error: could not compile") {
                    s.push_str(&o_err.stderr[i + j..]);
                }
                s
            })
            .unwrap_or_default();
        tampered.push(("IR0382 block dropped", without, true));
    }
    {
        // the summary count
        let e = o_err
            .stderr
            .replacen("due to 2 previous errors", "due to 1 previous error", 1);
        tampered.push(("summary count", e, true));
    }
    {
        // a modes line flipped (stdout): consume -> read
        let s = o_clean.stdout.replacen("  c: consume", "  c: read", 1);
        tampered.push(("modes line flipped", s, false));
    }
    {
        // the modes header dropped (stdout): the section vanishes
        let s = o_clean
            .stdout
            .replacen("inferred parameter modes:\n", "", 1);
        tampered.push(("modes header dropped", s, false));
    }
    {
        // a param line dropped (stdout)
        let s = o_clean.stdout.replacen("  m: mutate\n", "", 1);
        tampered.push(("modes param dropped", s, false));
    }
    for (what, fake, is_stderr) in &tampered {
        if fake.is_empty() {
            panic!("4f mutation check: could not build the {what} variant");
        }
        let caught = if *is_stderr {
            fake != &t_err.stderr
        } else {
            fake != &t_clean.stdout[split_t..]
        };
        assert!(caught, "harness blind spot (4f): {what} was NOT detected");
    }
}

/// Mutation check: the 4e-2 comparison has no blind spot a one-byte
/// divergence in the analyses' own output could slip through. Every
/// tampered variant of the oracle's stderr must UNEQUAL the real
/// mir-driver's stderr — the comparison is the FULL unfiltered text
/// since 4f.
#[test]
fn harness_detects_miran_divergence() {
    let dir = Dir::new("miran_mutation_check");
    install_driver(&dir, "mir-driver.ir");
    // both codes at once, with a move site and a decl label
    let src = "local r = { tags = { 1 }, prof = { z = 2 }, n = 5 }\nlocal a = r.tags\nlocal b = r.prof\nprint(g)\ng = 1\ntake(r)\nfunction take(x)\n    print(x.n)\nend\n";
    dir.write("case.ir", src);
    let o = mir_oracle_at(&dir, "case.ir");
    let t = mir_driver_tree(&dir, "case.ir");
    // sanity: the untampered case passes the real comparison
    assert_eq!(o.stderr, t.stderr, "sanity: the untampered case must pass");
    assert!(o.stderr.contains("error[IR0390]") && o.stderr.contains(" is missing "));
    let mut tampered: Vec<(&str, String)> = Vec::new();
    // an IR0390 message word altered
    tampered.push((
        "0390 message",
        o.stderr.replacen("might not have a value", "may not have a value", 1),
    ));
    // the IR0384 field-list order swapped (sorted order matters)
    tampered.push((
        "0384 field order",
        o.stderr.replacen("`r.prof`, `r.tags`", "`r.tags`, `r.prof`", 1),
    ));
    // a move-site underline shifted (the span width)
    tampered.push((
        "move-site span",
        o.stderr.replacen("----- `r.prof` was moved here", "---- `r.prof` was moved here", 1),
    ));
    // a help text field name altered
    tampered.push((
        "help field",
        o.stderr.replacen("copy(r.prof)", "copy(r.tags)", 1),
    ));
    // one whole 4e-2 block dropped (the summary line rides along, so
    // the counts change too)
    {
        let without = o
            .stderr
            .find("error[IR0390]")
            .map(|i| {
                let mut s = String::from(&o.stderr[..i]);
                if let Some(j) = o.stderr[i..].find("\nerror") {
                    s.push_str(&o.stderr[i + j + 1..]);
                } else if let Some(j) = o.stderr[i..].find("error: could not compile") {
                    s.push_str(&o.stderr[i + j..]);
                }
                s
            })
            .unwrap_or_default();
        tampered.push(("0390 block dropped", without));
    }
    for (what, text) in &tampered {
        if text.is_empty() {
            panic!("miran mutation check: could not build the {what} variant");
        }
        assert_ne!(
            *text, t.stderr,
            "miran mutation check: a tampered stderr ({what}) still matched"
        );
    }
    // and a moveck-dirty input must stay symmetric: the old phantom
    // shape is gone, so the .ir side reports the same IR0382 and no
    // MIR-analysis block at all — an EXTRA block anywhere is caught
    // by the plain equality
    {
        let phantom_src = "local f = { 1 }\ndrop(f)\ndrop(f)\n";
        dir.write("case.ir", phantom_src);
        let po = mir_oracle_at(&dir, "case.ir");
        let pt = mir_driver_tree(&dir, "case.ir");
        assert_eq!(po.stderr, pt.stderr, "the moveck case must pass in full");
        assert!(po.stderr.contains("error[IR0384]"), "the moveck case's shape");
        let doctored = format!("{}{}", pt.stderr, "error[IR0101]: `zzz` is not defined\n  --> case.ir:9:9\n");
        assert_ne!(doctored, po.stderr, "an extra block slipped through");
    }
}

/// Mutation check (4e-3): the IR0502/IR0503 comparison has no blind
/// spot a one-byte divergence in the two analyses' own output could
/// slip through. Every tampered variant of the oracle's stderr must
/// UNEQUAL the real mir-driver's stderr — the write-kind text, the
/// loan message, the borrow-site secondary label, the help's copy
/// suggestion, a dropped block — plus the moveck symmetry over a
/// dirty front end (the .ir side must match the oracle's IR0382
/// exactly and not lower).
#[test]
fn harness_detects_4e3_divergence() {
    let dir = Dir::new("miran_4e3_mutation_check");
    install_driver(&dir, "mir-driver.ir");
    // both codes at once: a SetIndex write and a Move in one loop
    let src = "local xs = { 1, 2 }\nlocal sink\nfor k, v in pairs(xs) do\n    xs[0] = 5\n    sink = xs\nend\n";
    dir.write("case.ir", src);
    let o = mir_oracle_at(&dir, "case.ir");
    let t = mir_driver_tree(&dir, "case.ir");
    assert_eq!(o.stderr, t.stderr, "sanity: the untampered case must pass");
    assert!(o.stderr.contains("error[IR0502]") && o.stderr.contains("error[IR0503]"));
    let mut tampered: Vec<(&str, String)> = Vec::new();
    // the write-kind text swapped (a mis-bucketed write)
    tampered.push((
        "0502 write kind",
        o.stderr.replacen("an element of `xs`", "a field of `xs`", 1),
    ));
    // the IR0503 message verb altered
    tampered.push((
        "0503 message verb",
        o.stderr.replacen("is moved while the loop", "was moved while the loop", 1),
    ));
    // the borrow-site secondary label altered
    tampered.push((
        "0503 borrow label",
        o.stderr.replacen(
            "the iteration borrows `xs` from here",
            "the loan borrows `xs` from here",
            1,
        ),
    ));
    // the help's copy suggestion altered
    tampered.push((
        "0503 help copy",
        o.stderr.replacen("ipairs(copy(xs))", "ipairs(copy(x))", 1),
    ));
    // the 0502 label text altered
    tampered.push((
        "0502 label",
        o.stderr.replacen("changed here, inside the loop", "changed here, inside the iteration", 1),
    ));
    // one whole IR0503 block dropped (the summary line rides along)
    {
        let without = o
            .stderr
            .find("error[IR0503]")
            .map(|i| {
                let mut s = String::from(&o.stderr[..i]);
                if let Some(j) = o.stderr[i..].find("\nerror") {
                    s.push_str(&o.stderr[i + j + 1..]);
                } else if let Some(j) = o.stderr[i..].find("error: could not compile") {
                    s.push_str(&o.stderr[i + j..]);
                }
                s
            })
            .unwrap_or_default();
        tampered.push(("0503 block dropped", without));
    }
    for (what, text) in &tampered {
        if text.is_empty() {
            panic!("4e-3 mutation check: could not build the {what} variant");
        }
        assert_ne!(
            *text, t.stderr,
            "4e-3 mutation check: a tampered stderr ({what}) still matched"
        );
    }
    // the moveck symmetry: over a moveck-dirty front end both sides
    // report the same IR0382, neither lowers, and inventing the
    // MIR-analysis blocks the old phantom rule would have dropped is
    // now a plain divergence
    {
        let phantom_src = "local xs = { 1, 2 }\nlocal sink\nfor k, v in ipairs(xs) do\n    sink = xs\n    sink = xs\nend\n";
        dir.write("case.ir", phantom_src);
        let po = mir_oracle_at(&dir, "case.ir");
        let pt = mir_driver_tree(&dir, "case.ir");
        assert_eq!(po.stderr, pt.stderr, "the moveck case must pass in full");
        assert_eq!(
            po.stderr.matches("error[IR0382]").count(),
            1,
            "the oracle reports the use-after-move:\n{}",
            po.stderr
        );
        assert!(
            !pt.stderr.contains("error[IR0503]"),
            "the .ir side must not lower:\n{}",
            pt.stderr
        );
        let doctored = format!(
            "{}error[IR0503]: `xs` is moved while the loop borrows it\n  --> case.ir:5:5\n",
            pt.stderr
        );
        assert_ne!(doctored, po.stderr, "an invented 0503 slipped through");
    }
}
