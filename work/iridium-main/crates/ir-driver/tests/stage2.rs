//! Stage 2 (self-hosted lexer) differential tests.
//!
//! `compiler/lexer.ir` is a port of `crates/ir-lexer`; the oracle is
//! `ir lex FILE` (the stable token dump, ir-lexer's `dump` module).
//! Every corpus below runs on the Rust lexer AND on the .ir lexer on
//! ALL THREE TIERS — tree interpreter, MIR interpreter, native build
//! — and the three outputs (token dump on stdout, rendered lexical
//! diagnostics on stderr, exit code) must be byte-identical.
//!
//! Corpus:
//! - the whole UI tree (`tests/ui/**.ir`, all five directories,
//!   including module dependency files two levels deep),
//! - the whole `examples/` tree,
//! - a boundary battery (unterminated strings/comments/long brackets,
//!   every escape form, 2/3/4-byte characters, CRLF, tabs, illegal
//!   characters, number-literal edges, empty files, files without a
//!   trailing newline),
//! - the fuzz corpus: the SAME grammar-soup and byte-mutation
//!   generators fuzz_smoke uses (`tests/common`), with Stage 2's own
//!   seeds, lossy-decoded to valid UTF-8 so every tier can read the
//!   file.
//!
//! `harness_detects_*` is the mutation check: deliberately corrupted
//! dumps — a kind renamed, a span off by one, a payload changed, a
//! line added or dropped, one byte of input changed — must FAIL the
//! comparison, so the harness cannot pass vacuously.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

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

// ---------------------------------------------------------------------------
// scratch directory
// ---------------------------------------------------------------------------

/// Unique scratch dir per test, removed on success.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!(
            "irr_stage2_{tag}_{}_{}",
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

/// Copy `compiler/*.ir` from the repo and the lex driver into the
/// scratch dir (the driver requires `./compiler/lexer` relative to
/// itself, like every selfhost driver).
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
        .join("tests/selfhost/lex-driver.ir");
    dir.write(
        "lex-driver.ir",
        &std::fs::read_to_string(&driver).unwrap(),
    );
}

// ---------------------------------------------------------------------------
// the three tiers + the oracle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct RunOut {
    stdout: String,
    stderr: String,
    code: i32,
}

/// ui_runner's normalization: CRLF and path separators in, so a
/// Windows checkout compares against the LF snapshots.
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

/// The oracle: `ir lex case.ir`, cwd pinned to the scratch dir (both
/// sides see the same relative path, so `-->` lines match).
fn oracle(dir: &Dir) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["lex", "case.ir"]).current_dir(dir.path());
    run(&mut c)
}

fn driver_tree(dir: &Dir) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["run", "lex-driver.ir", "--", "case.ir"])
        .current_dir(dir.path());
    run(&mut c)
}

fn driver_mir(dir: &Dir) -> RunOut {
    let mut c = Command::new(ir_binary());
    c.args(["run", "lex-driver.ir", "--", "case.ir", "--backend=mir"])
        .current_dir(dir.path());
    run(&mut c)
}

/// The native driver, built ONCE per test-binary run into a shared
/// scratch dir (every test spawns the same exe; it only reads the
/// input path from argv, so concurrent use is fine).
fn native_driver() -> PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let dir = Dir::new("native");
        install_driver(&dir);
        let build = Command::new(ir_binary())
            .args(["build", "lex-driver.ir", "--out=lex_native"])
            .current_dir(dir.path())
            .env("NO_COLOR", "1")
            .output()
            .expect("ir build");
        assert!(
            build.status.success(),
            "native driver build failed:\n{}{}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        // leak the dir: the exe must outlive this call (removed by the
        // OS temp cleaner; ~100 KB)
        let p = dir.0.join("lex_native");
        std::mem::forget(dir);
        p
    })
    .clone()
}

fn driver_native(dir: &Dir) -> RunOut {
    let mut c = Command::new(native_driver());
    c.arg("case.ir").current_dir(dir.path());
    run(&mut c)
}

// ---------------------------------------------------------------------------
// the comparison
// ---------------------------------------------------------------------------

/// One case: the input is written to `case.ir`, the oracle and the
/// three .ir-lexer tiers run, and all four must agree on stdout,
/// stderr and exit code.
fn diff_case(dir: &Dir, tag: &str, src: &str) {
    dir.write("case.ir", src);
    let o = oracle(dir);
    let t = driver_tree(dir);
    let m = driver_mir(dir);
    let n = driver_native(dir);
    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(
            o.code, out.code,
            "{tag}: exit code differs oracle/{tier} ({} vs {})\n--oracle stderr--\n{}\n--{tier} stderr--\n{}",
            o.code, out.code, o.stderr, out.stderr
        );
        assert_eq!(
            o.stdout, out.stdout,
            "{tag}: token dump differs oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stdout, out.stdout
        );
        assert_eq!(
            o.stderr, out.stderr,
            "{tag}: lexical diagnostics differ oracle/{tier}:\n--oracle--\n{}\n--{tier}--\n{}",
            o.stderr, out.stderr
        );
    }
}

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

// ---------------------------------------------------------------------------
// the corpus
// ---------------------------------------------------------------------------

#[test]
fn diff_ui_corpus() {
    let dir = Dir::new("ui");
    install_driver(&dir);
    let cases = collect_ir(&repo_root().join("crates/ir-driver/tests/ui"));
    assert!(
        cases.len() >= 60,
        "the UI corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    eprintln!("stage2/ui: {} cases ok (3 tiers each)", cases.len());
}

#[test]
fn diff_examples_corpus() {
    let dir = Dir::new("examples");
    install_driver(&dir);
    let cases = collect_ir(&repo_root().join("examples"));
    assert!(
        cases.len() >= 10,
        "the examples corpus shrank: {} files",
        cases.len()
    );
    for (name, body) in &cases {
        diff_case(&dir, name, body);
    }
    eprintln!("stage2/examples: {} cases ok (3 tiers each)", cases.len());
}

/// The boundary battery: every recovery path and payload shape the
/// dump must reproduce exactly.
#[test]
fn diff_boundary_cases() {
    let dir = Dir::new("boundary");
    install_driver(&dir);
    let cases: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("only-newlines", "\n\n\n".into()),
        ("no-trailing-newline", "no trailing newline".into()),
        ("crlf", "local a\r\nlocal b\r\nprint(a)\r\n".into()),
        ("tabs-and-spaces", "\t\t  \n\n\n   x  =\t1\n\n\n".into()),
        ("non-ascii-ident-attempt", "local café = 1\nlocal 中文 = 2\n".into()),
        (
            "non-ascii-everywhere",
            "caf\u{e9} \u{4e2d}\u{6587} \u{1F600} $ @ ` \u{1}\u{7f}\n".into(),
        ),
        ("non-ascii-strings", "a = \"h\u{e9}llo \u{4e2d} \u{1F600}\"\nb = '\u{e9}'\n".into()),
        (
            "escapes-all",
            "\"\\n\\t\\r\\\\\\\"\\'\\0 \\u{41} \\u{e9} \\u{20013} \\u{1F600}\"\n".into(),
        ),
        ("escape-bad", "'\\q \\u \\u{} \\u{110000} \\u{D800} \\u{FFFFFFFFFFFF} \\u{0}'\n".into()),
        ("escape-nonascii", "a = \"x\\\u{e9}y\"\nb = \"\\\u{4e2d}\"\n".into()),
        ("lone-tilde", "x ~ 1\na ~= 2\n".into()),
        ("unterminated-string-eof", "\"never closed at eof".into()),
        ("unterminated-string-eol", "\"unterminated\ny = 1\n".into()),
        ("unterminated-long-string", "[[ never closed\nmore\n".into()),
        ("unterminated-long-comment", "--[[ never closed\nmore\n".into()),
        ("long-brackets", "[[ long ]] x [=[ deep ]=] [===[ deeper ]===] --[==[ c ]==]\n".into()),
        ("long-bracket-level-mismatch", "a = [=[ level 1 ]==] b = ]=]\n".into()),
        (
            "numbers",
            "0x 0x1F 0XAB 0x1_000 99999999999999999999 12. 1..2 1.5e3 1e+2 1e-2 1e 1eX 1_000 1_000.5_0 0x_ 9223372036854775807 9223372036854775808 0x7FFFFFFFFFFFFFFF 0x8000000000000000 1. 2.e5 1e999 1e-999\n".into(),
        ),
        ("operators-all", ".. ..= ~= == <= >= // # += -= *= /= %= ^ | ? : ; . , ( ) { } [ ] < > = + - * / %\n".into()),
        ("keywords-all", "and break do else elseif end for function if in local not or repeat return then until while true false nil\n".into()),
        ("comment-forms", "-- line\nx --[[ block ]] = 1 --[==[ level ]==] --[not long\n--[[ first ]] --[[ second ]]\n".into()),
        ("newline-collapse", "a\n\n\n\nb\n\n\n\n".into()),
        ("ident-then-number", "x1 x_ _ __ 1x a1b2\n".into()),
        ("dot-forms", "a.b a .. b a..b a ... b 1..2 3 .. 4\n".into()),
        ("string-quotes", "\"double 'single' inside\" 'double \"single\" inside'\n".into()),
    ];
    for (name, body) in &cases {
        diff_case(&dir, &format!("boundary/{name}"), body);
    }
    eprintln!("stage2/boundary: {} cases ok (3 tiers each)", cases.len());
}

/// Grammar soup: the fuzz_smoke generator, Stage 2 seeds. Soup is
/// valid UTF-8 by construction.
#[test]
fn diff_fuzz_grammar_soup() {
    let dir = Dir::new("soup");
    install_driver(&dir);
    let mut rng = common::Rng::new(0x4952_3230); // "IR20"
    for i in 0..60 {
        let src = common::random_program(&mut rng);
        diff_case(&dir, &format!("soup/{i}"), &src);
    }
    eprintln!("stage2/soup: 60 cases ok (3 tiers each)");
}

/// Byte mutations of the seed corpus, lossy-decoded to valid UTF-8 so
/// every tier reads the same file (io.read_file is UTF-8; the Rust
/// oracle reads the same bytes and re-decodes lossily per token, which
/// on valid UTF-8 input is the identity).
#[test]
fn diff_fuzz_mutations() {
    let dir = Dir::new("mut");
    install_driver(&dir);
    let mut rng = common::Rng::new(0x4952_3231); // "IR21"
    for i in 0..60 {
        let seed = common::SEED_CORPUS[i % common::SEED_CORPUS.len()];
        let src = common::mutate(seed, &mut rng);
        diff_case(&dir, &format!("mutation/{i}"), &src);
    }
    eprintln!("stage2/mutations: 60 cases ok (3 tiers each)");
}

// ---------------------------------------------------------------------------
// the biggest source file: scale + budget pinning
// ---------------------------------------------------------------------------

/// The repo's biggest source file (crates/ir-hir/src/analyze.rs, ~106
/// KB / 2,620 lines) through the whole differential: 25,500 tokens,
/// 697 lexical diagnostics (it is Rust source, so `!`, lifetimes and
/// friends all hit the recovery paths), byte-identical on all three
/// tiers.
///
/// Budgets: the interpreters need an EXPLICIT step budget here — the
/// tree tier uses ~4.66M steps (93% of the 5M default) and the MIR
/// tier ~4.98M (99.6%): the default leaves no headroom for the file
/// to grow, so this test passes --max-steps explicitly instead of
/// relying on the default. Depth is nowhere near the 512 default (the
/// lexer's deepest recursion is next_token -> lex_string ->
/// lex_escape -> lex_unicode_escape).
#[test]
fn diff_biggest_source_file() {
    let dir = Dir::new("big");
    install_driver(&dir);
    let src = std::fs::read_to_string(repo_root().join("crates/ir-hir/src/analyze.rs"))
        .expect("analyze.rs");
    dir.write("case.ir", &src);

    let o = oracle(&dir);
    assert!(o.stdout.lines().count() > 20_000, "token dump shrank");
    assert!(
        o.stderr.matches("error[").count() > 500,
        "diagnostic count shrank"
    );

    // tree + MIR with an explicit, future-proof budget
    let mut c = Command::new(ir_binary());
    c.args([
        "run",
        "lex-driver.ir",
        "--max-steps=20000000",
        "--",
        "case.ir",
    ])
    .current_dir(dir.path());
    let t = run(&mut c);
    let mut c = Command::new(ir_binary());
    c.args([
        "run",
        "lex-driver.ir",
        "--backend=mir",
        "--max-steps=20000000",
        "--",
        "case.ir",
    ])
    .current_dir(dir.path());
    let m = run(&mut c);
    // native has no step counter
    let n = driver_native(&dir);

    for (tier, out) in [("tree", &t), ("mir", &m), ("native", &n)] {
        assert_eq!(o.code, out.code, "big: exit code differs oracle/{tier}");
        assert_eq!(
            o.stdout, out.stdout,
            "big: token dump differs oracle/{tier}"
        );
        assert_eq!(
            o.stderr, out.stderr,
            "big: diagnostics differ oracle/{tier}"
        );
    }
    eprintln!("stage2/big: analyze.rs (106 KB, 25,500 tokens, 697 diags) ok on 3 tiers");
}

// ---------------------------------------------------------------------------
// mutation check: the harness must catch a one-token divergence
// ---------------------------------------------------------------------------

/// One input, oracle dump in hand: every tampered variant of the dump
/// must UNEQUAL the real .ir-lexer output — proving the comparison
/// has no blind spot a single diverging token could slip through.
#[test]
fn harness_detects_single_token_divergence() {
    let dir = Dir::new("mutation_check");
    install_driver(&dir);
    let src = "local x = 1.5\nlocal s = \"a\\nb\"\nif x then print(s, 42) end\n";
    dir.write("case.ir", src);
    let o = oracle(&dir);
    let t = driver_tree(&dir);
    assert_eq!(o.stdout, t.stdout, "sanity: the untampered case must pass");

    let mut tampered: Vec<(&str, String)> = Vec::new();
    let mut lines: Vec<&str> = o.stdout.lines().collect();
    assert!(lines.len() >= 10, "unexpectedly small dump");
    // rename one kind
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        v[0] = v[0].replacen("Local", "Int", 1);
        tampered.push(("kind renamed", v.join("\n") + "\n"));
    }
    // one span off by one byte
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        v[3] = v[3].replacen("10 13", "10 12", 1);
        tampered.push(("span off by one", v.join("\n") + "\n"));
    }
    // one payload changed
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        v[3] = v[3].replacen("1.5", "1.6", 1);
        tampered.push(("payload changed", v.join("\n") + "\n"));
    }
    // one line dropped
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        v.remove(4);
        tampered.push(("line dropped", v.join("\n") + "\n"));
    }
    // one line duplicated
    {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let dup = v[2].clone();
        v.insert(2, dup);
        tampered.push(("line duplicated", v.join("\n") + "\n"));
    }
    for (what, fake) in &tampered {
        assert_ne!(
            fake.as_str(),
            t.stdout.as_str(),
            "harness blind spot: {what} was NOT detected"
        );
    }

    // end-to-end: change ONE byte of the input and the dumps must
    // disagree (a lexer that diverges on one token cannot pass)
    let one_byte = src.replacen("1.5", "1.6", 1);
    dir.write("case.ir", &one_byte);
    let o2 = oracle(&dir);
    dir.write("case.ir", src);
    let t2 = driver_tree(&dir);
    assert_ne!(
        o2.stdout, t2.stdout,
        "a one-byte input change produced identical dumps"
    );
}
