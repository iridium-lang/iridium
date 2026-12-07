//! The front-end-milestone differential (docs/SELFHOST_NOTES.md,
//! "The front-end milestone"): `irc check FILE` — the wrapper that
//! runs the self-hosted front end (lexer, parser, modules, the 4a–4d
//! analysis, natively built from tests/selfhost/check-driver.ir) and
//! hands the MIR-level analyses (IR0382/IR0384/IR0390/IR0502/IR0503/
//! IR0510 — exactly the set tests/stage4.rs filters) over to the
//! Rust `ir` binary — must equal `ir check FILE` byte for byte:
//!
//! * **stdout** — empty by default, or the `--emit=resolve-stable` /
//!   `--emit=types-stable` dump (passed through from the .ir front
//!   end, byte-identical by construction).
//! * **stderr** — the merged diagnostics: front-end blocks from the
//!   .ir side (the 4a–4d guarantee), 4e/4f blocks from the Rust
//!   side, in the Rust side's emission order, with the summary line
//!   recomputed by the wrapper.
//! * **exit code** — 1 iff the merged stderr holds an error.
//!
//! Tiers: the wrapper's native tier (the natively built front end)
//! covers everything; the tree and MIR interpreter tiers run the
//! SAME wrapper with IRC_FRONTEND_TIER (the wrapper invokes
//! `ir run check-driver.ir [--backend=mir] -- FILE` itself), on the
//! small-input policy of every stage suite. The analyzer's own source
//! (full module graph, ~24 s native) runs native-only with an
//! explicit budget, like stage4's self-check.
//!
//! Non-vacuity: the corpus comparison asserts the merged stderr
//! really exercises every delegated code the current compiler can
//! emit — IR0382/IR0384 (both halves), IR0502, IR0503 — on at least
//! the memory/ corpus cases each. IR0390 and IR0510 are delegated
//! but not currently reachable through `ir check` (IR0510 is
//! registered and never emitted; every IR0390 shape the MIR pass
//! could flag is blocked earlier by a front-end error — a use of a
//! branch-scoped local after the join is IR0101, which gates the MIR
//! pass; a top-level `local x` always nil-initializes — verified
//! empirically against the oracle when this test was written). Both
//! sides therefore agree on them vacuously today; the delegation
//! keeps them correct when 4e changes that.
//!
//! Mutation checks: the merge itself is unit-tested in irc.rs (every
//! divergence shape: an altered front-end block, a dropped one, an
//! extra one, wrong summary counts, stray lines). End to end, stub
//! front ends (Unix) tamper the front end's real output and the
//! wrapper must exit 2 with an internal error instead of guessing.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

fn ir_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ir"))
}

fn irc_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_irc"))
}

fn repo_root() -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for _ in 0..2 {
        p.pop();
    }
    p
}

// ---------------------------------------------------------------------------
// scratch dir + install (the stage-suite shape)
// ---------------------------------------------------------------------------

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!(
            "irr_milestone_{tag}_{}_{}",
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

/// Copy `compiler/*.ir` + `tests/selfhost/check-driver.ir` into the
/// scratch dir (programs require `./compiler/X` relative to
/// themselves), so the tree/MIR tiers can run the driver and the
/// native front end can be built from the same tree.
fn install_driver(dir: &Dir) {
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
    let driver = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/selfhost/check-driver.ir");
    dir.write(
        "check-driver.ir",
        &std::fs::read_to_string(&driver).unwrap(),
    );
}

#[derive(Debug, Clone)]
struct RunOut {
    stdout: String,
    stderr: String,
    code: i32,
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\\', "/")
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

// ---------------------------------------------------------------------------
// the milestone binaries
// ---------------------------------------------------------------------------

/// Build the native front end once per test-binary run (the stage4
/// native_driver shape), from a persistent scratch tree so the
/// milestone's default layout (`irc-frontend` next to `irc`) can be
/// exercised exactly as documented.
struct Milestone {
    /// dir holding: ir, irc, irc-frontend, compiler/, check-driver.ir
    home: PathBuf,
}

impl Milestone {
    fn get() -> &'static Milestone {
        use std::sync::OnceLock;
        static M: OnceLock<Milestone> = OnceLock::new();
        M.get_or_init(|| {
            let dir = Dir::new("home");
            install_driver(&dir);
            // the documented layout: ir + irc + irc-frontend side by
            // side, compiler/ + check-driver.ir next to them
            let home = dir.path().to_path_buf();
            std::fs::copy(ir_binary(), home.join("ir")).unwrap();
            std::fs::copy(irc_binary(), home.join("irc")).unwrap();
            let build = {
                let mut c = Command::new(home.join("ir"));
                c.args(["build", "check-driver.ir", "--out=irc-frontend"])
                    .current_dir(&home)
                    .env("NO_COLOR", "1");
                run(&mut c)
            };
            assert_eq!(
                build.code, 0,
                "native front-end build failed:\n{}{}",
                build.stdout, build.stderr
            );
            assert!(home.join("irc-frontend").is_file());
            std::mem::forget(dir); // keep the tree for the whole run
            Milestone { home }
        })
    }

    /// `irc check` on the native tier with NO environment overrides —
    /// the documented default (exe-dir lookup).
    fn irc_default(&self, dir: &Dir, file: &str) -> RunOut {
        let mut c = Command::new(self.home.join("irc"));
        c.env_remove("IRC_FRONTEND")
            .env_remove("IRC_FRONTEND_TIER")
            .env_remove("IRC_IR")
            .env_remove("IRR_MAX_DEPTH")
            .arg("check")
            .arg(file)
            .current_dir(dir.path());
        run(&mut c)
    }

    /// `irc check` with an explicit front end/tier — the three-tier
    /// policy. `frontend` is the check-driver.ir path inside `dir`
    /// for the interpreter tiers.
    fn irc_tier(&self, dir: &Dir, tier: &str, frontend: &str, file: &str) -> RunOut {
        let mut c = Command::new(self.home.join("irc"));
        c.env("IRC_FRONTEND", frontend)
            .env("IRC_FRONTEND_TIER", tier)
            .env("IRC_IR", self.home.join("ir"))
            .env_remove("IRR_MAX_DEPTH")
            .arg("check")
            .arg(file)
            .current_dir(dir.path());
        run(&mut c)
    }

    /// The Rust oracle: `ir check` (same binary the wrapper would
    /// find, run directly).
    fn oracle(&self, dir: &Dir, file: &str, emit: Option<&str>) -> RunOut {
        let mut c = Command::new(self.home.join("ir"));
        c.arg("check").arg(file);
        if let Some(e) = emit {
            c.arg(&format!("--emit={e}"));
        }
        c.current_dir(dir.path());
        run(&mut c)
    }
}

// ---------------------------------------------------------------------------
// the comparison core
// ---------------------------------------------------------------------------

/// One case on one tier: `irc check` must equal `ir check` on all
/// three streams. Returns the oracle for the caller's assertions.
fn compare(m: &Milestone, dir: &Dir, tag: &str, tier: &str, out: RunOut, oracle: &RunOut) {
    assert_eq!(
        oracle.stdout, out.stdout,
        "{tag}/{tier}: stdout differs oracle/irc:\n--oracle--\n{}\n--irc--\n{}",
        oracle.stdout, out.stdout
    );
    assert_eq!(
        oracle.stderr, out.stderr,
        "{tag}/{tier}: stderr differs oracle/irc:\n--oracle--\n{}\n--irc--\n{}",
        oracle.stderr, out.stderr
    );
    assert_eq!(
        oracle.code, out.code,
        "{tag}/{tier}: exit code differs oracle/irc ({} vs {})",
        oracle.code, out.code
    );
}

/// A small case on ALL THREE tiers (the stage-suite small-input
/// policy), plus both emit variants on the native tier.
fn diff_small_case(dir: &Dir, tag: &str, src: &str) {
    let m = Milestone::get();
    dir.write("case.ir", src);
    let oracle = m.oracle(dir, "case.ir", None);
    compare(m, dir, tag, "native", m.irc_default(dir, "case.ir"), &oracle);
    compare(
        m,
        dir,
        tag,
        "tree",
        m.irc_tier(dir, "tree", "check-driver.ir", "case.ir"),
        &oracle,
    );
    compare(
        m,
        dir,
        tag,
        "mir",
        m.irc_tier(dir, "mir", "check-driver.ir", "case.ir"),
        &oracle,
    );
    for emit in ["resolve-stable", "types-stable"] {
        let o = m.oracle(dir, "case.ir", Some(emit));
        let out = {
            let mut c = Command::new(m.home.join("irc"));
            c.env_remove("IRC_FRONTEND")
                .env_remove("IRC_FRONTEND_TIER")
                .env_remove("IRC_IR")
                .env_remove("IRR_MAX_DEPTH")
                .args(["check", "case.ir", &format!("--emit={emit}")])
                .current_dir(dir.path());
            run(&mut c)
        };
        compare(m, dir, tag, &format!("native/{emit}"), out, &o);
    }
}

/// A case of any size on the native tier only.
fn diff_native_case(dir: &Dir, tag: &str, file: &str) -> RunOut {
    let m = Milestone::get();
    let oracle = m.oracle(dir, file, None);
    let out = m.irc_default(dir, file);
    compare(m, dir, tag, "native", out, &oracle);
    oracle
}

// ---------------------------------------------------------------------------
// the milestone battery
// ---------------------------------------------------------------------------

/// The milestone's own battery: every merge shape on all three tiers.
#[test]
fn milestone_battery() {
    let dir = Dir::new("battery");
    install_driver(&dir);
    let cases: Vec<(&str, &str)> = vec![
        // clean program: no diagnostics, exit 0
        ("clean", "local x = 1\nprint(x)\n"),
        // front-end-only error (IR0101 with a suggestion)
        ("front-end-error", "local score = 10\nprint(scroe)\n"),
        // delegated-only error (IR0382): the front end alone exits 0 —
        // the handover turns it into a failure, exactly like ir check
        ("delegated-only", "local a = { x = 1 }\nlocal b = a\nprint(a.x)\n"),
        // interleaved: an IR0382 inside a function body (moveck runs
        // per function, before main's front-end errors)
        (
            "interleaved",
            "local a = { x = 1 }\nfunction f()\n    local b = a\n    return a.x\nend\nprint(zzz)\n",
        ),
        // IR0502 iterator invalidation (the front end is clean, the
        // MIR half is delegated)
        (
            "iterator-invalidation",
            "local xs = { 1, 2, 3 }\nfor i, v in ipairs(xs) do\n    xs.insert(9)\n    print(v)\nend\n",
        ),
        // IR0384 partial move: a field moves, the whole record is
        // used after (the MIR half; the drop half is HIR-side)
        (
            "partial-move",
            "local r = { tags = { 1 }, name = \"a\" }\nlocal t = r.tags\nprint(#r)\n",
        ),
        // branch scoping: a use after the join is a front-end error
        // (the delegated IR0390 pass never runs on unclean input)
        (
            "branch-scope",
            "if true then\n    local y = 1\n    print(y)\nelse\n    local z = 2\nend\nprint(y + z)\n",
        ),
        // modules: a require that resolves (front-end path, both
        // sides expand) with a clean program
        (
            "module-clean",
            "local M = require(\"./dep\")\nprint(M.hi())\n",
        ),
        // module load failure: IR0102 + the IR0101 cascade
        (
            "module-missing",
            "local M = require(\"./nope\")\nprint(M)\n",
        ),
        // stdlib validation (4d surface) + a delegated move in one
        // program: order must come out exactly as ir check's
        (
            "std-and-move",
            "local s = string.upper(42)\nlocal a = { x = 1 }\nlocal b = a\nprint(a.x)\n",
        ),
    ];
    // the module cases need their sibling
    dir.write("dep.ir", "function hi()\n    return \"hello\"\nend\nreturn { hi = hi }\n");
    for (tag, src) in &cases {
        diff_small_case(&dir, &format!("battery/{tag}"), src);
    }
    // the handover really handed over: the delegated-only case's
    // FRONT END exits 0 while the merged result fails
    let m = Milestone::get();
    dir.write("case.ir", "local a = { x = 1 }\nlocal b = a\nprint(a.x)\n");
    let fe = {
        let mut c = Command::new(m.home.join("irc-frontend"));
        c.arg("case.ir").current_dir(dir.path());
        run(&mut c)
    };
    assert_eq!(fe.code, 0, "the front end must be clean here");
    assert!(!fe.stderr.contains("error["), "the front end must not emit IR0382");
    let merged = m.irc_default(&dir, "case.ir");
    assert_eq!(merged.code, 1);
    assert!(merged.stderr.contains("error[IR0382]"), "{}", merged.stderr);
    eprintln!("milestone/battery: {} cases x 3 tiers + emits ok", cases.len());
}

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
                out.push((p.file_name().unwrap().to_string_lossy().into_owned(), body));
            }
        }
    }
    out.sort();
    out
}

/// The whole UI tree + examples through the wrapper: native for
/// everything, the interpreter tiers for small inputs (the stage-suite
/// policy). Non-vacuity: the merged stderr must contain every
/// delegated code the compiler can emit today.
#[test]
fn milestone_corpus() {
    let dir = Dir::new("corpus");
    install_driver(&dir);
    let m = Milestone::get();
    let mut cases: Vec<(String, String)> = Vec::new();
    for sub in ["compile-fail", "run-pass", "memory", "panics"] {
        cases.extend(collect_ir(&repo_root().join("crates/ir-driver/tests/ui").join(sub)));
    }
    cases.extend(collect_ir(&repo_root().join("examples")));
    assert!(cases.len() >= 50, "the corpus shrank: {} files", cases.len());

    let mut seen_codes: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (name, body) in &cases {
        dir.write("case.ir", body);
        let oracle = m.oracle(&dir, "case.ir", None);
        compare(m, &dir, name, "native", m.irc_default(&dir, "case.ir"), &oracle);
        for line in oracle.stderr.lines() {
            if line.starts_with("error[") {
                if let Some(code) = line.strip_prefix("error[").and_then(|r| r.split(']').next()) {
                    seen_codes.insert(code.to_string());
                }
            }
        }
        // small inputs: the interpreter tiers through the same wrapper
        if body.len() <= 6_144 {
            compare(
                m,
                &dir,
                name,
                "tree",
                m.irc_tier(&dir, "tree", "check-driver.ir", "case.ir"),
                &oracle,
            );
            compare(
                m,
                &dir,
                name,
                "mir",
                m.irc_tier(&dir, "mir", "check-driver.ir", "case.ir"),
                &oracle,
            );
        }
    }
    // non-vacuity: the merge really carried the delegated codes
    for expected in ["IR0382", "IR0384", "IR0502", "IR0503"] {
        assert!(
            seen_codes.contains(expected),
            "the corpus no longer exercises {expected} (delegated codes must be non-vacuous); saw {seen_codes:?}"
        );
    }
    eprintln!(
        "milestone/corpus: {} cases ok (native + small-input interpreter tiers); codes seen: {seen_codes:?}",
        cases.len()
    );
}

/// The module cases with their data trees (ui/modules and
/// examples/modules) — requires resolve to walk sibling files.
#[test]
fn milestone_modules() {
    let dir = Dir::new("modules");
    install_driver(&dir);
    let ui = repo_root().join("crates/ir-driver/tests/ui/modules");
    let mut mains: Vec<(String, Vec<(String, String)>, String)> = Vec::new();
    for main in ["modules.ir", "diamond.ir"] {
        let body = std::fs::read_to_string(ui.join(main)).unwrap();
        let mut files = Vec::new();
        for entry in std::fs::read_dir(ui.join("data")).unwrap().flatten() {
            let p = entry.path();
            if p.extension().and_then(|x| x.to_str()) == Some("ir") {
                let name = format!("data/{}", p.file_name().unwrap().to_string_lossy());
                files.push((name, std::fs::read_to_string(&p).unwrap()));
            }
        }
        mains.push((main.to_string(), files, body));
    }
    let memod = repo_root().join("examples/modules");
    mains.push((
        "examples/modules/main.ir".to_string(),
        vec![(
            "util.ir".to_string(),
            std::fs::read_to_string(memod.join("util.ir")).unwrap(),
        )],
        std::fs::read_to_string(memod.join("main.ir")).unwrap(),
    ));
    for (name, files, body) in &mains {
        for (rel, content) in files {
            dir.write(rel, content);
        }
        dir.write("case.ir", body);
        let m = Milestone::get();
        let oracle = m.oracle(&dir, "case.ir", None);
        compare(m, &dir, name, "native", m.irc_default(&dir, "case.ir"), &oracle);
        compare(
            m,
            &dir,
            name,
            "tree",
            m.irc_tier(&dir, "tree", "check-driver.ir", "case.ir"),
            &oracle,
        );
        compare(
            m,
            &dir,
            name,
            "mir",
            m.irc_tier(&dir, "mir", "check-driver.ir", "case.ir"),
            &oracle,
        );
    }
    eprintln!("milestone/modules: {} module trees ok (3 tiers each)", mains.len());
}

/// The wrapper checks the analyzer's own source (its full module
/// graph) — the stage4 self-check through the milestone CLI, native
/// only with an explicit budget (the graph-expanded run is ~24 s
/// native, far outside the interpreter budgets).
#[test]
fn milestone_analyzer_on_itself() {
    let dir = Dir::new("selfcheck");
    install_driver(&dir);
    let src = std::fs::read_to_string(repo_root().join("compiler/analyze.ir")).unwrap();
    dir.write("compiler/selfcheck-case.ir", &src);
    let t0 = std::time::Instant::now();
    let oracle = diff_native_case(&dir, "selfcheck", "compiler/selfcheck-case.ir");
    let elapsed = t0.elapsed();
    // non-vacuity, same as stage4: the graph must have expanded (the
    // harness bug this guards against is a vacuous single-file arena)
    let dump = {
        let m = Milestone::get();
        m.oracle(&dir, "compiler/selfcheck-case.ir", Some("resolve-stable"))
    };
    let rows = dump.stdout.lines().filter(|l| l.starts_with("RES ")).count();
    assert!(
        rows > 14_000,
        "the self-check lost its module graph ({rows} res rows)"
    );
    // the analyzer's own source is clean through the wrapper too
    assert!(!oracle.stderr.contains("error["), "{}", oracle.stderr);
    assert_eq!(oracle.code, 0);
    assert!(
        elapsed.as_secs() < 120,
        "the self-check blew its budget: {elapsed:?}"
    );
    eprintln!(
        "milestone/self-check: compiler/analyze.ir ({} lines + module graph, {rows} res rows) identical through irc, {elapsed:.1?} native",
        src.lines().count()
    );
}

/// CLI behavior beyond the merge: usage exits, unreadable files,
/// unsupported options — every exit path must match `ir check`'s or
/// fail loudly (never silently succeed).
#[test]
fn milestone_cli_edges() {
    let dir = Dir::new("edges");
    install_driver(&dir);
    let m = Milestone::get();

    // unreadable file: byte-identical message + exit 2
    dir.write("case.ir", "local x = 1\n");
    let oracle = {
        let mut c = Command::new(m.home.join("ir"));
        c.args(["check", "nosuch.ir"]).current_dir(dir.path());
        run(&mut c)
    };
    let out = {
        let mut c = Command::new(m.home.join("irc"));
        c.env_remove("IRC_FRONTEND")
            .env_remove("IRC_FRONTEND_TIER")
            .env_remove("IRC_IR")
            .arg("check")
            .arg("nosuch.ir")
            .current_dir(dir.path());
        run(&mut c)
    };
    compare(m, &dir, "unreadable", "native", out, &oracle);
    assert_eq!(oracle.code, 2);

    // unsupported options exit 2 with a message (ir check would
    // accept them; irc must never pretend)
    for bad in ["--emit=mir", "--json", "--show-modes", "--color", "--deny-warnings"] {
        let out = {
            let mut c = Command::new(m.home.join("irc"));
            c.env_remove("IRC_FRONTEND")
                .env_remove("IRC_FRONTEND_TIER")
                .env_remove("IRC_IR")
                .args(["check", "case.ir", bad])
                .current_dir(dir.path());
            run(&mut c)
        };
        assert_eq!(out.code, 2, "{bad} must be rejected, got:\n{}", out.stderr);
        assert!(!out.stderr.is_empty(), "{bad} rejection must explain itself");
    }

    // no file / no subcommand / unknown subcommand: usage, exit 2
    for args in [&[][..], &["check"][..], &["run", "case.ir"][..]] {
        let out = {
            let mut c = Command::new(m.home.join("irc"));
            c.env_remove("IRC_FRONTEND")
                .env_remove("IRC_FRONTEND_TIER")
                .env_remove("IRC_IR")
                .args(args)
                .current_dir(dir.path());
            run(&mut c)
        };
        assert_eq!(out.code, 2, "{args:?}");
    }

    // the interpreter tiers with a bogus tier name: a loud internal
    // error, not a silent fallthrough
    let out = m.irc_tier(&dir, "quantum", "check-driver.ir", "case.ir");
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("IRC_FRONTEND_TIER"), "{}", out.stderr);
}

/// End-to-end mutation checks (Unix: the stubs are sh scripts): a
/// tampered front end must make the wrapper exit 2 with an internal
/// error — never a wrong-but-convincing merged output.
#[test]
#[cfg(unix)]
fn milestone_detects_frontend_divergence() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("mutation");
    install_driver(&dir);
    let m = Milestone::get();
    // a case with one front-end error (IR0101) so the stubs have a
    // block to tamper with
    dir.write("case.ir", "local score = 10\nprint(scroe)\n");
    let oracle = m.oracle(&dir, "case.ir", None);

    // sanity: untampered, the wrapper agrees
    compare(m, &dir, "mutation", "native", m.irc_default(&dir, "case.ir"), &oracle);

    // stub sh scripts next to the real front end; each runs the real
    // front end and tampers one thing
    let real = m.home.join("irc-frontend");
    let stubs: Vec<(&str, String)> = vec![
        (
            "drop-a-block",
            format!(
                "#!/bin/sh\n{} \"$1\" 2>&1 >/dev/null | sed '/^error\\[IR0101\\]/,+6d' 1>&2\nexit 1\n",
                real.display()
            ),
        ),
        (
            "alter-a-byte",
            format!(
                "#!/bin/sh\n{} \"$1\" 2>&1 >/dev/null | sed 's/did you mean/did you means/' 1>&2\nexit 1\n",
                real.display()
            ),
        ),
        (
            "extra-block",
            format!(
                "#!/bin/sh\n{} \"$1\" 2>&1 >/dev/null | cat - <(printf 'error[IR0303]: fake\\n  --> case.ir:1:1\\n') 1>&2\nexit 1\n",
                real.display()
            ),
        ),
        (
            "exit-inconsistent",
            format!("#!/bin/sh\n{} \"$1\" >/dev/null 2>/dev/null\nexit 1\n", real.display()),
        ),
    ];
    for (name, body) in &stubs {
        let p = dir.path().join(format!("stub-{name}.sh"));
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = {
            let mut c = Command::new(m.home.join("irc"));
            c.env("IRC_FRONTEND", &p)
                .env_remove("IRC_FRONTEND_TIER")
                .env("IRC_IR", m.home.join("ir"))
                .args(["check", "case.ir"])
                .current_dir(dir.path());
            run(&mut c)
        };
        assert_eq!(
            out.code, 2,
            "stub {name}: the wrapper must fail loudly, got exit {} with:\n{}",
            out.code, out.stderr
        );
        assert!(
            out.stderr.contains("irc: internal error"),
            "stub {name}: the failure must be an internal error:\n{}",
            out.stderr
        );
        // and it must NOT look like a successful check
        assert_ne!(out.stderr, oracle.stderr);
    }
}
