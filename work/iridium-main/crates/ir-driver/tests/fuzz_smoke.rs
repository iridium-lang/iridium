//! Fuzz smoke test: random inputs must never panic the compiler
//! (crash-only-ICE policy: any panic here is IR0900-class).
//!
//! This is the zero-dependency stand-in for `cargo fuzz` (which needs
//! nightly + libFuzzer). It runs a deterministic PRNG over a grammar
//! sampler + byte-mutation of a seed corpus and asserts the pipeline
//! (lex -> parse -> analyze -> interpret) always returns diagnostics
//! instead of panicking. A real libFuzzer setup lands in Phase 5 CI;
//! the corpus seeds here carry over.

use std::cell::Cell;

/// xorshift64* — small, deterministic, no dependencies.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Random token soup from the Iridium grammar (keywords, operators,
/// literals, names) — exercises the parser's recovery paths.
fn random_program(rng: &mut Rng) -> String {
    const PIECES: &[&str] = &[
        "local", "function", "end", "if", "then", "else", "elseif", "while",
        "do", "for", "in", "return", "break", "continue", "drop", "type",
        "x", "y", "xs", "self", "print", "ipairs", "copy", "tostring",
        "0", "1", "42", "3.14", "0x1F", "1_000", "12.", "\"str\"", "'a'",
        "[[long", "]]", "--", "--[[", "--==[", "+", "-", "*", "/", "//",
        "%", "^", "..", "..=", "==", "~=", "<", ">", "<=", ">=", "=", "+=",
        "(", ")", "{", "}", "[", "]", ",", ";", ":", ".", "|", "?", "#",
        "and", "or", "not", "nil", "true", "false", "\n", "\n", " ", "\t",
        "é", "\u{1F600}", "\\", "function f(x, x)", "a.b:c()", "xs[",
    ];
    let n = rng.below(200);
    let mut out = String::new();
    for _ in 0..n {
        out.push_str(PIECES[rng.below(PIECES.len())]);
        out.push(' ');
    }
    out
}

/// Mutate a seed program at the byte level — exercises the lexer.
fn mutate(seed: &str, rng: &mut Rng) -> String {
    let mut bytes: Vec<u8> = seed.as_bytes().to_vec();
    for _ in 0..rng.below(8) + 1 {
        if bytes.is_empty() {
            break;
        }
        match rng.below(4) {
            0 => {
                let i = rng.below(bytes.len());
                bytes[i] = rng.next() as u8;
            }
            1 => {
                let i = rng.below(bytes.len());
                bytes.remove(i);
            }
            2 => {
                let i = rng.below(bytes.len() + 1);
                bytes.insert(i.min(bytes.len()), rng.next() as u8);
            }
            _ => {
                bytes.reverse();
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Full pipeline: must produce diagnostics or run; must not panic.
/// `interpret` also runs the program under a tight budget (random
/// grammars produce legal infinite loops far too often to run each
/// one; the mutation corpus is where execution bugs show up).
fn pipeline(src: &str, interpret: bool) {
    let mut sm = ir_span::SourceMap::new();
    let file = sm.load("fuzz.ir", src);
    let (toks, _d1) = ir_lexer::tokenize(file, src);
    let (chunk, _d2) = ir_parser::parse(toks);
    let an = ir_hir::analyze(&chunk, file);
    // Only interpret when the front end found no errors (matching the
    // driver); the interpreter's own invariants get fuzzed this way.
    let has_errors = an.diags.iter().any(|d| d.level != ir_diag::Level::Warning);
    if !has_errors && !src.trim().is_empty() {
        // MIR lowering + ownership analyses must never panic either
        // (Phase 3: the driver runs them in check/run)
        let mir = ir_mir::lower::lower_program(&an);
        let _ = ir_mir::analysis::analyze(&mir);
        // Phase 4 differential: tree-walker vs MIR interpreter —
        // stdout and panic-code must agree on every clean program
        let mut t_lines: Vec<String> = Vec::new();
        let mut m_lines: Vec<String> = Vec::new();
        let t_out = ir_interp::run_with_budget(&an, file, 4_000, |l| t_lines.push(l.to_string()));
        let m_out =
            ir_mir::interp::run_with_budget(&mir, &an, 4_000, &mut |l: &str| m_lines.push(l.to_string()));
        let t_code = match &t_out {
            ir_interp::Outcome::Ok => None,
            // os.exit: neither a panic nor clean — keyed by exit code
            // so the tiers must agree on it too
            ir_interp::Outcome::Exit(c) => Some(format!("exit:{c}")),
            ir_interp::Outcome::Panic(d) => Some(d.code.to_string()),
        };
        let m_code = match &m_out {
            ir_mir::interp::Outcome::Ok => None,
            ir_mir::interp::Outcome::Exit(c) => Some(format!("exit:{c}")),
            ir_mir::interp::Outcome::Panic(d) => Some(d.code.to_string()),
        };
        // budget exhaustion is a legitimate divergence (statement
        // counting differs between tiers); only compare when at least
        // one tier finished or panicked with a real code
        let budget_hit = t_code.as_deref() == Some("IR0605") || m_code.as_deref() == Some("IR0605");
        if !budget_hit {
            assert_eq!(
                t_lines, m_lines,
                "backend stdout divergence on source:\n{src}\ntree={t_lines:?}\nmir={m_lines:?}"
            );
            assert_eq!(
                t_code, m_code,
                "backend outcome divergence on source:\n{src}\ntree={t_code:?}\nmir={m_code:?}"
            );
        }
        let _ = interpret;
    }
}

thread_local! {
    static SEEDS_RUN: Cell<usize> = const { Cell::new(0) };
}

const SEED_CORPUS: &[&str] = &[
    "local x = 1\n",
    "function f(a, b) return a + b end\nprint(f(1, 2))\n",
    "local xs = { 1, 2, 3 }\nfor i, v in ipairs(xs) do print(v) end\n",
    "if x then\n",
    "local s = \"unterminated\n",
    "--[[ unclosed comment\n",
    "type T = A(x: int) | B\n",
    "local a = { 1 }\nlocal b = a\n",
    "function A:m() self.x = 1 end\n",
    "local t = {}\nt[#t + 1] = 1\n",
];

#[test]
fn fuzz_smoke_grammar_soup() {
    let mut rng = Rng::new(0x49524944); // "IRID"
    // grammar soup
    for i in 0..100 {
        let src = random_program(&mut rng);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pipeline(&src, false)))
            .unwrap_or_else(|_| panic!("compiler panicked on random program #{i}:\n{src}"));
    }
}

#[test]
fn fuzz_smoke_mutations() {
    let mut rng = Rng::new(0x49524945); // "IRIE"
    for i in 0..100 {
        let seed = SEED_CORPUS[(i % SEED_CORPUS.len()) as usize];
        let src = mutate(seed, &mut rng);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pipeline(&src, true)))
            .unwrap_or_else(|_| panic!("compiler panicked on mutation #{i} of:\n{seed}\n->\n{src}"));
    }
}
