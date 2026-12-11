# STAGE5_DONE — Stage 5 acceptance report

> **STATUS: NOT YET VERIFIED — AWAITING CI.** The Stage 5 code is
> complete and compiles (`cargo test --workspace --no-run` green,
> stage5f included), but the acceptance pinned below has not been
> demonstrated end to end: **the stage5f bootstrap test has never
> been executed anywhere** — its first run is the CI `bootstrap`
> job — and the full suite (`STAGE4_FULL=1 STAGE5_FULL=1`) has not
> run either. What has run locally: the quick workspace suite
> (green, on the pre-stage5f tree) and the stage5c full corpus
> walk (`STAGE5_FULL=1`, green, 216 s). The harnesses are wired up
> in `.github/workflows/ci.yml` (jobs `quick-tests`,
> `stage5-runtime`, `bootstrap`, `full`); this report's acceptance
> claims hold only once those jobs are green. Until then the tag is
> `selfhost-stage5-unverified` — `selfhost-stage5-done` will be
> created only after CI is green.

Stage 5's code is complete: **`irc` is a real compiler**. It translates
`.ir` programs — including the compiler's own ~18,600-line source —
into native executables through a C backend, with **no Rust in the
loop after one Cranelift-built stage**, and the bootstrap is a
**fixpoint**: after stage 2, the compiler compiled by the compiler
emits byte-identical C to the compiler Rust built. This file is the
acceptance report: what each slice delivered, how the bootstrap is
verified, the exact commands, and what is still Rust-only.

## What Stage 5 delivered, slice by slice

- **5a** — the four `os.*` process builtins (`os.run`/`os.getenv`/
  `os.getpid`/`os.remove`) on every tier, and the MIR interpreter
  streaming `print` per line (tree/native parity for interleaved
  output).
- **5b** — `rt/runtime.c` + `rt/runtime.h`: the single-file C runtime
  (~4,200 lines) replicating ir-rt + stdexec semantics behind the
  same `irrt_*` C-ABI, with the rustc-shaped diagnostic renderer, the
  leak registry, checked ops, the full std surface, and the
  driver-vs-driver protocol battery — live Rust oracles, never
  checked-in bytes, plus six runtime.c mutations none of which
  survive.
- **5c** — `compiler/cgen.ir` (the C emitter, a consumer of the
  self-hosted MIR arena) + `tests/selfhost/cgen-driver.ir` +
  `irc build` / `irc run`: six layers (values → arithmetic →
  functions → containers + std → control-flow edges + the corpus
  walk + fuzz leg → the wiring), the tier-D differential on the
  whole corpus, and four front-end bugs the differential flushed out,
  each fixed with regressions.
- **5f** — the bootstrap itself (this report's subject), plus the
  closing docs: this file, the `irc` section in USAGE.md, the 5f
  slice log in SELFHOST_NOTES.md. The harness is in; the bootstrap
  test and the full suite await CI (the status block above).

The plan's 5d (runtime-behavior corpus) and 5e (driver surface) were
absorbed as 5c grew: the corpus walk already runs the whole UI corpus
+ examples through the C tier with the four-way differential
(leak-order, panic, os.exit, io.*, every std entry, map/filter,
UTF-8, deep recursion all included), and `irc build`/`irc run` with
their env-var surface landed in 5c layer 6. No silent scope change:
every 5d/5e acceptance item is pinned by a 5c test named in
SELFHOST_NOTES.md.

## The bootstrap (stage 5f)

Three stages, one home (the documented milestone layout: `irc`,
`cgen-driver` and `rt/` side by side; every env override unset so the
exe-dir lookups are what runs):

1. **stage1** — `ir build cgen-driver.ir`: the one Rust binary in the
   loop (Cranelift). This is exactly the driver the 5c gauntlet
   validated against all four tiers on the whole corpus.
2. **stage2** — stage1's `irc build cgen-driver.ir`: D1 runs the whole
   self-hosted front end on the compiler's own source, `cgen.ir`
   emits `stage2-driver.c`, and `cc` links it into D2. From here on
   there is no Cranelift and no Rust code in any compiler that runs:
   D2 is the compiler compiled by the compiler, executing on
   rt/runtime.c alone.
3. **stage3** — stage2's `irc build cgen-driver.ir` again: D2 emits
   `stage3-driver.c`, `cc` links D3.

### Acceptance, as harness pins (tests/stage5f.rs)

| the plan's criterion | the pin |
|---|---|
| stage2's and stage3's emitted C are byte-identical | `assert_eq!` on the two `.c` files; the failure message reports the first diverging line |
| the emission is a pure function of the source (no tier dependence at full scale) | the two stages ran the SAME argument from the SAME home — the only variable is which binary compiled the emitter (Cranelift vs cc) |
| the compiler's own C is real, not a stub | shape sanity: `irr_main`, `IRR_SRC`, >100 KB, >1,000 lines |
| the full-size emission is warning-clean | one `cc -std=c11 -Wall -Wextra -Werror -pedantic -O1 -c` pass over stage2.c (the layer corpus pins strict flags only on small programs) |
| stage3's binary re-checks the compiler source clean | D3 invoked directly on `cgen-driver.ir` (the documented `cgen-driver FILE` interface, the same argument `irc` passed) exits 0 and reproduces stage3.c byte for byte — the driver only emits after a fully clean front end, so exit 0 IS the clean check of the whole 16k-line module graph; the byte equality is also the wrapper-fidelity pin (the `.c` irc wrote is the driver's own stdout) |
| stage2 and stage3 binaries agree on the corpus differential | every l1-l5 case emitted by D1, D2 and D3 directly — three byte-identical texts — then D3's text compiled, run, and diffed against the tree and native oracles (the 5c walk rule: native strict, the interpreter joins when it already agrees with native) |
| the whole corpus differential | STAGE5_FULL=1: run-pass, panics, memory, both module trees and the examples through the stage3 driver; check-fail cases compare the front end's diagnostics against `ir run`'s |
| timing per stage | the harness prints the per-stage table (wall seconds, C bytes/lines, binary sizes) to the test's stderr on every run — visible with `-- --nocapture` and in the CI log |

## Exact commands

Quick mode (what CI runs on every push):

```bash
cargo test --workspace --locked          # everything, including:
cargo test -p ir-driver --test stage5f   # the bootstrap + the 33-case agreement
```

Full mode (the remaining gate — not yet run in CI; the manual
`full` job):

```bash
STAGE5_FULL=1 cargo test -p ir-driver --test stage5f   # + the whole UI walk
STAGE5_FULL=1 cargo test -p ir-driver --test stage5c   # the 5c corpus walk + fuzz leg
```

The bootstrap test costs minutes, not hours (the plan's estimate:
stage2 ≈ 40–90 s, stage3 ≈ 30–90 s, dominated by the 50x front-end
ratio; the harness prints the measured table so drift is visible).

## The standing rules (unchanged)

- The Rust binary remains the DEFAULT `ir` everywhere; `irc` is the
  opt-in self-hosted path (USAGE.md, "The self-hosted path").
- The interpreter is NOT ported and the Rust runtime is NOT ported to
  .ir; both are *replaced* on the bootstrap path by cgen.ir +
  runtime.c. `ir fmt`, `ir repl`, `--json`, the Cranelift `ir build`
  and the benchmarks/packaging/editors tooling remain Rust-only —
  listed as optional later work, never silent behavior changes.
- Bootstrap honesty, both directions: no Rust in the loop after
  stage 1 (D2/D3 execute only .ir-compiled code over rt/runtime.c),
  and no theater in the other direction either — the wrapper `irc`
  stays a thin, auditable, std-only glue layer.

## Numbers

compiler/*.ir at the end of Stage 5: 13 files, 18,556 lines (16,243
at Stage 4 COMPLETE + 5c's front-end fixes in mir.ir/analyze.ir/
stdfn.ir + cgen.ir's 2,093). rt/runtime.c: 4,185 lines +
runtime.h (277). The stage5f harness prints the per-machine measured
table (stage timings, C bytes/lines, binary sizes) on every run; the
plan's estimates it validates against: stage2 ≈ 40–90 s, stage3 ≈
30–90 s, both dominated by the self-hosted front end (~50x the Rust
oracle), with emission and cc linear and bounded.
