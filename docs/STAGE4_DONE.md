# STAGE4_DONE — Stage 4 acceptance report

Stage 4 is complete: **every diagnostic `ir check` can emit after
parsing is self-hosted** (lexer, parser, module expansion, the whole
HIR analysis including the move checks and parameter modes, the MIR
lowering and all four MIR ownership analyses), the differential
harness compares the **full stdout, stderr and exit code with no
code-based carve-outs and no phantom rule**, and `irc check` runs
the whole thing without touching the Rust compiler. This file is the
acceptance report: which harness covers which code, the exact
commands, and what is still Rust-only.

## The surface, code by code

The registry is `crates/ir-diag/src/lib.rs`. Every code below is
emitted by BOTH compilers on the same input with the same bytes —
that is what the harness asserts. "Coverage" names the test in
`crates/ir-driver/tests/stage4.rs` (or its suite) whose battery pins
the code with must/must-not assertions AND runs the full three-tier
byte comparison; the corpus tests re-compare every code on real
inputs on top.

### Lexical and parse codes (before parsing proper — Stages 2/3)

| code | emitted by | pinned by |
|---|---|---|
| IR0001 (unexpected token), IR0002–IR0007 | lexer | `tests/stage2.rs` (golden + differential); every stage4 corpus case re-compares them |
| IR0001 (parse shapes), IR0010 (duplicate param) | parser | `tests/stage3.rs` (golden + differential); re-compared by stage4 |
| (recovered-AST cascades: IR0101 after error recovery) | analyzer on recovered arenas | stage4 `diff_ui_corpus` (compile-fail corpus), `diff_fuzz_*` |

### Post-parse codes — the driver and the HIR analyzer

| code | shape | battery (must/must-not + 3 tiers) | corpus |
|---|---|---|---|
| IR0001 | closures not implemented (the analyzer's reuse of the parse code) | `diff_4b_battery` | ui/compile-fail |
| IR0008 / IR0009 | break/continue outside a loop | `diff_4a_battery` (+ `diff_smoke`) | ui/compile-fail |
| IR0101 | undefined name, with/without the edit-distance suggestion, the double-report `x.y()` quirk | `diff_4a_battery` | every corpus |
| IR0102 | module errors: circular require, cannot load, no exports (the code is ASSIGN_UNDECLARED's, reused by the loader) | `diff_4a_modules_battery` | ui/modules, examples/modules, `diff_examples_corpus` |
| IR0301 / IR0302 | int/float mix, comparison mismatch | `diff_4b_battery` | ui/compile-fail |
| IR0303 | user-call arity + arg type (with `find_param_use_span`), builtin arity, std arity/param/mutating-temporary shapes | `diff_4b_battery`, `diff_4d_battery` | ui/compile-fail, memory |
| IR0304 | callee not a function; the ipairs/pairs misuse | `diff_4b_battery`, `diff_4d_battery` | ui/compile-fail |
| IR0305 / IR0306 | annotation vs init; record-shape reassign | `diff_4b_battery` | ui/compile-fail |
| **IR0382** | use-after-move (drop, owning init, assign value, consume-mode call args — including the arg-reports-on-itself shape) | **`diff_4f_battery`** | ui/memory (the `IR0382` counter in `diff_mir_ui_corpus`), `diff_miran_battery`'s moveck-gated cases |
| IR0383 | copy of a copy type (the analyzer's only `.suggest()`) | `diff_4d_battery` | ui/compile-fail |
| **IR0384 (HIR half)** | "`x` was already moved, so it cannot be dropped here" | **`diff_4f_battery`** | ui/memory |
| IR0384 (MIR half) | "`x` is missing ... because a field was moved out of it" | `diff_miran_battery` (4e-2) | ui/memory |
| IR0390 | definite initialization | `diff_miran_battery` (4e-2) | ui/memory |
| IR0410 | unknown field / field on non-record / record indexed by position | `diff_4b_battery` | ui/compile-fail |
| IR0440 | unknown method (sorted deduped list + suggestion) | `diff_4b_battery` | ui/compile-fail |
| IR0502 | iterator invalidation | `diff_4e3_battery` | ui/memory |
| IR0503 | borrow conflicts | `diff_4e3_battery` | ui/memory |
| IR0604 (static) | bad operation: operators, indexing, heterogeneous arrays, concat | `diff_4b_battery`, `diff_4c_battery` | ui/compile-fail |

The split of IR0382/IR0384-HIR (moveck, 4f) and IR0390/IR0384-MIR/
IR0502/IR0503 (MIR analyses, 4e) is by pipeline stage, not by test
surface: all six codes are compared in full on every corpus case in
`diff_ui_corpus`, `diff_examples_corpus`, `diff_4a_modules_battery`,
`diff_fuzz_*`, `diff_mir_*`, and the self-checks.

### Registered but never emitted (both sides, pinned as absent)

IR0420 (might-be-nil — narrowing makes it unreachable), IR0421
(index const out of range), IR0510 (conflicting modes), IRW0103–105
(unused/shadowed/unreachable warnings), IR0900 (ICE — the lowering
must never panic; that is a port invariant, not a diagnostic). No
`ir check` input can produce them today; the batteries'
`must_not` lists pin several of these absences. IR0099 does not
exist in the registry.

## The oracles and the comparison (what "full" means)

For every case, on all three tiers (tree interpreter, MIR
interpreter, native build of the same driver):

- **stdout** — `ir check FILE --emit=resolve-stable` and
  `ir check FILE --emit=types-stable --show-modes`, concatenated,
  vs the check-driver's output (resolve dump, types dump, then the
  modes section on clean runs) — byte for byte.
- **stderr** — the rendered diagnostics, byte for byte, **no
  filters** (the last ones — IR0382, IR0384's HIR half, IR0510 —
  died with 4f).
- **exit code** — self-consistent on each side and equal across
  sides.
- The `--emit=mir` oracle (byte-identical MIR text) is separately
  enforced by the `diff_mir_*` tests through mir-driver.ir.
- **The phantom rule is gone.** It existed while the .ir front end
  lacked the moveck: an input whose only errors were moveck codes
  left the oracle refusing to lower while the .ir side lowered
  anyway. Since 4f the two front ends agree on cleanliness
  everywhere the corpus reaches — which is exactly what the
  unfiltered comparison pins — so there is nothing left to
  equalize. The one remaining text divergence is platform-deep: the
  module ENOENT message ("No such file or directory (os error 2)")
  is hardcoded to Linux's wording on the .ir side
  (compiler/modules.ir) and matches this platform's Rust io::Error;
  it would diverge only on a platform whose Rust prints different
  OS text.

## Exact commands

Quick mode (reduced fuzz counts, the two slowest self-source runs
skipped) — the inner loop:

```bash
cargo build --release
cargo test --release -p ir-driver --test stage4          # 30 tests
cargo test --release -p ir-driver --test stage4_milestone # 6 tests (irc)
```

Full mode (the gate that must pass before a slice's final commit):

```bash
STAGE4_FULL=1 cargo test --release -p ir-driver --test stage4
```

Everything else is already full-size in quick mode: the UI corpus
(45 cases + modules trees), the examples, every slice battery, the
fuzz corpora (12 cases per generator in quick mode, 60 in full),
the big file (analyze.rs, native only with IRR_MAX_DEPTH=16384) and
the stage-4 self-check (compiler/analyze.ir through its whole module
graph, native only, full mode).

The other stage suites (Stages 1–3, the milestone, the UI runner and
the crate unit tests) run with:

```bash
cargo test --workspace
```

The mutation checks (`harness_detects_*` in stage4.rs) run inside
both modes and prove the comparisons have no blind spot: a tampered
dump row, a flipped modes line, an altered message, a dropped block
or a wrong summary count always fails the diff.

## `irc check` — no handover

`irc check FILE [--emit=resolve-stable|types-stable] [--show-modes]`
runs the natively built check-driver (compiler/*.ir + tests/selfhost/
check-driver.ir) and passes its output through: stdout sliced per
the requested dump, stderr verbatim, exit code as-is. Nothing is
delegated to the Rust compiler — no merge, no second process. The
wrapper's own guards (front-end exit-code consistency, dump-shape
sanity, the modes header on clean --show-modes runs) exit 2 with an
internal error rather than guess. The tree/MIR tiers
(IRC_FRONTEND_TIER) still run the .ir front end through the Rust
`ir` binary's interpreters — an execution crutch for testing, not
part of check's semantics.

## What remains Rust-only (Stage 5/6 scope)

- **The runtime** (`ir run`, both interpreters): IR0601 overflow,
  IR0602 divide by zero, IR0603 index out of range, IR0605 recursion
  depth / step budget, IR0620 leak at exit, IR0604's runtime
  re-emissions, and the runtime re-emissions of IR0303/IR0304/
  IR0382/IR0410/IR0440. None of these run under `ir check`.
- **Codegen** (`ir build`): the Cranelift object pipeline, `cc`
  linking, the embedded `ir-rt` runtime, the site table.
- **The CLI surface around it**: `ir fmt`, `ir repl`, `--json`,
  `--time`, `--deny-warnings` (the renderer itself is already
  ported — compiler/diag.ir).
- **The tools**: benchmarks, packaging, editors/, the UI runner.
- Stage 5's interpreter port will reuse compiler/mir.ir (the MIR
  arena and printer are already self-hosted since 4e-1).

## Numbers (this container, 2 cores)

| measurement | value |
|---|---|
| compiler/*.ir total (Stage 0 through 4f) | 16,221 lines / 12 files |
| 4f's share | analyze.ir +831 net (plan ~600, +39%, inside the 50% rule), check-driver +24 |
| analyze.rs (106 KB) through the whole check, native | 1.68 s |
| analyze.rs lex+parse only (parse-driver), native | 0.92 s |
| compiler/analyze.ir self-check (module graph), native | 20.7 s (41.4 s before the param-row memo; 25.17 s at 4e-3) |
| interpreter steps (bisected), analyze.rs | ~30.6M tree / ~29.4M MIR |
| interpreter steps (bisected), self-check | ~270.7M tree / ~384.0M MIR |
