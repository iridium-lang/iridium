//! Fuzz smoke test: random inputs must never panic the compiler
//! (crash-only-ICE policy: any panic here is IR0900-class).
//!
//! This is the zero-dependency stand-in for `cargo fuzz` (which needs
//! nightly + libFuzzer). It runs a deterministic PRNG over a grammar
//! sampler + byte-mutation of a seed corpus and asserts the pipeline
//! (lex -> parse -> analyze -> interpret) always returns diagnostics
//! instead of panicking. A real libFuzzer setup lands in Phase 5 CI;
//! the corpus seeds here carry over. The generators live in
//! `tests/common` so the Stage 2 lexer differential runs the same
//! shapes.

mod common;

use std::cell::Cell;

/// xorshift64*, grammar soup and byte mutation: `tests/common`
/// (shared with the Stage 2 lexer differential).
use common::{mutate, random_program, Rng, SEED_CORPUS};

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
