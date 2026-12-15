## [Unreleased] — Stage 6 (the release pipeline's first run): the Windows leg made advisory, the windows-gnu PE stack sized

build.yml's first run in this repo (the f1-adopt fast-forward merge to
main) exposed what never ran on Windows before: the Stage 3-6 test
suite. Two failure classes, both pre-existing, neither caused by the
docs head. First, the ORACLE's own stack: `ir parse` (the AST dump)
on the windows-gnu main thread overflows MinGW's default PE reserve on
deep sources — deep/parens-300 and the biggest-source-file case (the
~700-level parser recursion) both die as 0xC00000FD while the tree
tier survives on its sized runner thread; Linux's 8 MiB main-thread
stack is the proven headroom, so every windows-gnu build in the
workflow now links with `-Wl,--stack,67108864` (64 MiB, 8x the proof
point) — including the SHIPPED ir.exe, which gets the same fix in the
release job. Second, the suite itself is POSIX-entrenched: stage5's os
battery spawns /bin/sh kill -9 (SIGKILL exit codes), the sanitizer
legs need ASan runtimes windows-gnu does not carry, and the ui
snapshot case pins /bin/true outputs. Those are a port project, not a
release blocker — so the windows test leg is now `continue-on-error`
(advisory: it still runs and reports, ubuntu stays the release gate),
with the follow-up written down. The windows release cache key bumps
with the flag. The release this unblocks: v1.0.0 (no tags exist), the
Linux and Windows zips and the Windows setup .exe; the Arch job's
website-upload step still has no PAGES_DEPLOY_TOKEN in this repo and
will fail there while the other release jobs publish.

## [Unreleased] — Stage 6 (the user-facing docs): the language tour, the syntax cheatsheet, the examples gallery, narrowing.ir

The repo's design docs (SPEC/SYNTAX/USAGE) predate the working
compiler; this adds the docs a *user* reads first. docs/TOUR.md — the
15-minute walk (inference, types, the T? discipline with the F1
fallback and chains, ownership, the class idiom, modules, the std,
the tool, the self-host) with an honesty section listing what is
deliberately NOT in the language yet (fail/try, match, closures,
aliases — each with its Stage 6 plan slot). docs/CHEATSHEET.md — the
one-page syntax reference, its std table lifted verbatim from
compiler/stdfn.ir's name lists. examples/README.md — the gallery table
(first output per example). examples/narrowing.ir — the F1 feature as
a user sees it (the CI differential runs the whole examples directory
through three tiers, so the new example is gated like the rest).
README.md links the three.

The verification story is the point: every claim the docs make that
can print is pinned by a runnable probe — scripts/doc-verify.ir (15
claim groups: int/float division, code-point length and indexing, the
fallback's truthy table, chain narrowing in body and rhs, inferred
modes, move/copy, tonumber forms, type_of, the table std, checked and
wrapping math, repeat/continue/break, the class idiom), plus
doc-verify2.ir (type_of on records/functions) and doc-verify3.ir (the
method form, math/table surface as the benchmarks use it) — and the
probes were run through the SEED: the CI bootstrap artifact compiled
with cc alone, the documented Rust-free path used as the docs' own
oracle. Two claims died in probing and were corrected before landing:
`nil or x` is refused (the fallback needs a T? lhs — the typing is the
doc), and ipairs over record fields is a runtime IR0604 (record
iteration is NOT supported; the docs no longer imply it).

The next event after this commit: f1-adopt merges to main (the
fast-forward, all heads CI-green) — build.yml's first run in this
repo: the ubuntu/windows test matrix, the v1.0.0 tag, and the release
jobs that publish the prebuilt compilers (iridium-linux-x86_64.zip,
iridium-windows-x86_64.zip and the Windows setup .exe). One known gap
for that run: this repo has no PAGES_DEPLOY_TOKEN secret, so the Arch
package's website-upload step will fail while the Linux/Windows
release jobs publish.

## [Unreleased] — Stage 6, F1 (the adoption): compiler/*.ir starts using the fallback and the chain; the forbidden-syntax gate is deleted

Two usage commits on `f1-adopt` (one per feature, each citing the
port head's green CI run): ~54 get-or-default guard-helpers collapse
to `return <expr> or <default>` — the small readers
(id_at/sd_at/fd_at/bd_at/line_at), the name/shape tables, hd's
string index, smap_name/smap_nbytes, lexer's float literal, and
modules.ir's expand propagation ladders (`A or B`; short-circuit is
the original's guard order). place_for keeps its None-guard:
res_of_node's static return is the non-opt record, not the T? the
fallback needs. 13 nested-if sites flatten into and-chain
narrowings — span.ir's six-deep smap_get tower, diag's
sort_entries, lexer's three, parser's two, analyze's five (the
else-armed inner ifs stay nested; moveck's guard-helper is gone,
the lookup inlined as the chain's rhs). scripts/f1-forbidden.sh
deleted. numstat +101/-380; stage2.c: 10,247,912 -> 10,228,743
bytes (-0.187%), 363,874 -> 363,208 lines. The fixpoint re-verified
locally (stage5f 2/2: stage2.c == stage3.c, the strict pass, the
corpus agreement with the two l6 F1 cases, the seed step;
stage4_milestone 6/6 on both heads). CI's re-verification of the
adoption heads follows the push — the token was lost to the
sandbox recycle; watch bootstrap first, then quick-tests.

## [Unreleased] — Stage 6, F1 (the port's CI follow-up): the run thread's stack is sized to the budget, and a denied reservation is retried instead of panicking

The port head's CI run went red; the local reproduction of the whole
quick suite surfaced exactly one red of its own — the classes of
failure the batteries never show: a tree-tier `ir run` child of
`diff_4a_modules_battery` dying with an EMPTY stdout ("modbat/simple:
tree driver output has no types header") — only under the two-thread
suite load, never in isolation, never in 25 direct hand-runs of the
same invocation. Root cause, confirmed by forced reproduction
(`ulimit -v` under the reservation): the CLI's run path reserved a
blanket 512 MiB pthread stack per child, and the kernel's heuristic
overcommit can DENY that reservation while sibling drivers hold
theirs (EAGAIN from pthread_create) — the CLI then aborted as a bare
Rust panic (exit 101, "spawn runner thread: Os { code: 11 }" on
stderr where nobody looked, nothing on stdout). The harness read the
empty stdout as a battery failure. Two of those reservations cross
the ~2 GiB commit limit of the 4 GiB sandbox — and the 7 GiB CI
runner sits on the same cliff edge with the suite's children.

The fix, three layers: (1) the run thread's stack is now SIZED to
the call-depth budget — 96 KiB per level (a 1.56x margin over the
~61 KiB a call level actually costs in a debug build, measured: the
old 512 MiB held 8,000 `count` levels and overflowed at 9,000) plus
a 64 MiB floor, capped at the historical 512 MiB — so the default
budget (512) reserves 112 MiB instead of 512 MiB, while the front
end's own `--max-depth 16384` runs keep the full headroom. (2) The
spawn moved to `thread::scope` + `Builder::spawn_scoped` (ir-mir's
own pattern), so the analysis is BORROWED, not moved — a denied
reservation is retried with a fresh closure (0/200/800/3000 ms; the
pressure is transient, the sibling drivers release within seconds),
and a final failure is a clean CLI error — "error: cannot reserve the
N MiB interpreter stack ... retry when it is less loaded", exit 1 —
never a bare panic with an empty stdout. (3) The stage4 harness's
empty-output panic now prints the child's exit code and stderr too,
so this failure class is diagnosable at first sight.

Verified: the old-panic scenario (640 MiB of address space) now runs
GREEN — the 112 MiB reservation fits where the 512 MiB one was
denied; a hard denial retries then exits 1 with the clean error; the
deep headroom still holds (count(3000) on a raised budget — the
tools.rs pin); the formula pinned in the bin's unit test (512 →
112 MiB, 16384 → 512 MiB, 0 → 64 MiB); f1 8/8, f0, stage5, tools
5/5 and the full stage4 suite green on the fixed binary — the flake
window (two default-budget children = 224 MiB of reservations vs
~1 GiB before) sits ~3x below the sandbox's commit limit.

## [Unreleased] — Stage 6, F1 (the port): the .ir front end implements the fallback and the chain; the expected-red window never opened

compiler/*.ir now implements what the Rust commit landed — and still
does not USE any of it (scripts/f1-forbidden.sh is the port-window
gate; F1's honesty clause: the fallback is typing-only, so the gate
pins the canonical `] or ` index-fallback idiom and documents what
text cannot catch — deleted at adoption, never wired into ci.yml by
us). ty.ir's binop_result_ty Or arm (the (T?, T) -> T fallback,
Unknowns through ty_unify, chains compose); analyze.ir's check_bin
(the lhs's nil-test frame pushed around the rhs's own typing — the
and-chain narrowing) + mark_or_moves (every owning Var leaf of an or
in a moving context marked — the same three sites the Rust commit
changed); mir.ir's b_short_circuit allocates the or-temp as `T?`
exactly when the fallback shape is present — the C backend's scalar
slots drop the nil tag exactly like the native tier's did (int 0 is
truthy; the tag is the only falsy marker), lower.rs's twin. Two l6
corpus cases register the features; the existing l6- filter arms
pick them up as data.

**Verified locally**: the check-driver smokes (the fallback and the
chain clean through the .ir front end; the move pin fires IR0382
with the Rust's text), the two l6 cases through the .ir cgen
pipeline under strict cc with the compiled C matching the Rust tree
tier byte for byte, stage4_milestone 6/6 (374 s), f1 8/8, ir check
clean on the changed sources, the gate clean. **Awaits CI**: the
fixpoint on the new bytes (bootstrap first), quick-tests,
stage5-runtime, build. The adoption commits follow on f1-adopt only
after this head is green.

## [Unreleased] — Stage 6, F1 (Rust side): or-fallback + and-chain narrowing (SPEC §2.5)

`x or default` types as `T` when `x` is `T?` (binop_result_ty's Or
arm — the fallback §2.5's own IR0420 help text names; `T? or T?`
keeps `T?` so `x or y or 0` composes to `T`; bool-`or` untouched —
the tiers already value-select, only the typing lagged). The
and-chain's nil-tests now narrow the RIGHT operand's own typing
(`x ~= nil and x.f` — the guard-arm frame pushed around the rhs; the
guarded body was already 5c's chain arm). The move interaction
pinned in SPEC §2.5 and the battery: the nil check reads x; the
selected value follows the normal move rules; an or in a moving
context (local init, assignment value, consume-mode call arg) marks
every owning Var leaf moved-from — either operand may be the selected
one, using either is use-after-move until re-assignment; copy types
keep the copy rule. Pre-F1 `z = a or b` marked nothing even for
owning operands (an unsound hole — closed). Emission unchanged
wherever the feature is not used: the one lowering touch (ir-mir's
short_circuit) allocates the or-temp as `T?` (a boxed slot) exactly
when the fallback shape is present — bool and same-ty ors keep the
pre-F1 unboxed temp slots bit-for-bit; no parser, no native-compile
and no runtime.c surface (the uniform tagged Val ABI on every tier
already value-selects — the native tier's unboxed scalar slots were
the one repr gap, closed by the boxed temp). tests/f1.rs: the
three-tier battery + the `ir check` pins. Awaits the port commit:
the .ir front end still types the fallback as `T?` until then.

## [Unreleased] — Stage 6, F0 (the adoption): compiler/*.ir starts using the hygiene slice; the forbidden-syntax gate is deleted

Three usage commits on `f0-adopt` (one per feature per the bootstrap
protocol, each citing the port commit's green CI run): the 16
crammed/split conditions re-formed as multi-line conditions with the
boolean temps inlined (parser/analyze/ty/mir); lexer.ir's hand-rolled
parse_int replaced by tonumber(s, base) at its three call sites (the
\u{...} accumulator keeps digit_value — saturating, not
from_str_radix parity); mir.ir's KA kind table renamed to A, the
natural alias the pre-F0 truncation forced away. scripts/f0-forbidden.sh
deleted (never wired into ci.yml). stage2.c: 10,245,567 ->
10,236,629 bytes (-0.087%). The fixpoint re-verified locally AND on
CI (the 25a99d7 run's bootstrap job: fixpoint, strict gate, corpus
agreement green).

## [Unreleased] — Stage 6, F0 (the port): the .ir front end implements the hygiene slice; the expected-red window closes

compiler/*.ir now implements what the Rust commits landed — and
still does not USE any of it (the adoption commit comes later, after
CI certifies this head): parser.ir's condition mode (multi-line if
conditions, `then` on its own line, the flag saved across function
bodies), analyze.ir's tonumber base-form typing + cgen.ir's 2-arg
irrt_tonumber2(buf, buf + 1, &t) emission, and modules.ir's scoped
rename pass (mod<n>_L_<name> locals, exports-first, the shadow
stack, the sugar, drop, the collision fallback). Three l6 corpus
cases (+ modf0.ir) register the features in the corpus legs; the
l6- filter arms land in stage5c/stage5f. scripts/f0-forbidden.sh is
the forbidden-syntax gate for the port window (deleted at adoption);
its first catch was the port's own first draft (an `and`
continuation in a `local` initializer — legal nowhere). Namespacing
has no syntax to forbid; adoption re-audits module locals.

**Verified locally**: the tree-tier smokes through the ported
check-driver (all three features), the gate, cargo build, the f0
Rust tests. **The module batteries run against this head; the
fixpoint, the strict gate and the corpus agreement are CI's.**

## [Unreleased] — Stage 6, F0 (Rust side): the hygiene slice — multi-line if conditions, tonumber(s, base), module-local namespacing

Three features, three commits on `f0-work` (the plan's (c) F0
slice, Rust side only — the .ir port is the next commit and closes
the expected-red window):

- **Multi-line if conditions** (F0-1): a condition-mode flag in
  the parser — operator-leading continuation lines (including
  `is`), `then` on its own line, the state saved and restored
  across function bodies. if/elseif only; the statement-per-line
  rule and every pinned diagnostic are untouched. 7 parser unit
  tests.
- **tonumber(s, base)** (F0-2, SPEC 2.4): the base form is `int?`,
  parsed with exact `i64::from_str_radix` parity (sign, case-folded
  digits, no trim, no `0x`; the i64::MIN edge included); non-string
  first args, non-int or out-of-range bases, and parse failures are
  nil. One shared `parse_int_radix` (ir-hir stdexec) feeds the tree
  and MIR interpreters and ir-rt's `irrt_tonumber2`; the native
  compiler selects the 2-arg entry only when argc is 2; runtime.c
  mirrors the parse in C (strict -Werror -pedantic clean). The
  1-arg form is byte-identical in behavior. `tests/f0.rs` runs the
  battery through tree, MIR and native.
- **Module-local namespacing** (F0-3, SPEC 9): the Rust merger's
  rename pass is now scope-aware — each module's top-level locals
  become `mod<n>_L_<name>` (numeric fallback on collision), nested
  locals/params/loop variables shadow, exports keep pre-F0
  precedence, the `local function` sugar recurses correctly, and
  `drop` of a module local targets the renamed binding. The
  merged-chunk collision class (the mir.ir `local A` story) dies.

**Verified locally:** cargo build, cargo test --no-run, and the
targeted suites only (ir-parser 31, ir-hir 43, tests/f0.rs 2, the
ui_runner and ir-mir units) — per the protocol, no full suite, no
bootstrap, no corpus gauntlet. **Expected RED until the port
commit:** diff_4b_battery's `tonumber-arity-2` case, the module
batteries (modbat, the ui/examples modules legs, milestone_modules),
and the stage5f fixpoint — the Rust front end implements F0,
compiler/*.ir does not yet. **Estimate disclosure (the 50% rule):**
the Rust side is ~480 lines against the plan's ~250 (+92%);
tests ~440 (~350 estimated). See STAGE6_PLAN (i).

## [Unreleased] — Stage 6, P0b: the leak registry reworked — tracking stays ON in the default profile at ~1/4 the price

The P0 recommendation (iii), executed and measured. The 5b leak
registry was a sorted array of (ptr, site) in pointer order — binary
search + memmove per insert AND per remove, bought to reproduce
BTreeMap's iteration order. P0 measured its cost at ~77% of the
C-tier driver; P0b profiled WHERE it goes, then replaced the
structure without moving a single observable byte:

- **The profile first** (the instrumented registry, 112 KB probe):
  798,274 inserts + 731,786 removes, ~23 BILLION array-element
  moves (avg live set ~40k, peak 68,300; ~14,700 elements moved per
  op) — 2.407 s insert + 2.283 s remove = 4.690 s of the 6.098 s
  debug run (76.9%, split ~51/49; the binary searches, the 14
  grows, everything else: noise). The cost is the memmove shifts on
  BOTH sides, not one hot path.
- **The rework**: an open-addressing hash map keyed by pointer
  (linear probing, power-of-two capacity, fibonacci indexing,
  tombstone deletes, >= 1/4 slots always empty) — insert and remove
  O(1) amortized. BTreeMap's iteration order is reproduced where it
  is the only observable: `rt_report_leaks` gathers the reportable
  entries and sorts ONCE by pointer (qsort, unique keys) before the
  unchanged emission. A hash set over an intrusive list: no header
  or ABI surface moves, no call site changes — the smallest diff
  that keeps the ordering contract.
- **The A/B re-run** (same inputs, best of 3, same container): the
  112 KB probe in the DEFAULT profile drops 6,122 ms -> 1,400 ms
  (4.37x); the --release probe is unchanged (1,278 -> 1,271 ms —
  release never touches the registry); l1-hello stays 3 ms / 2 ms.
  The debug/release gap collapses from 4.85x to 1.10x: tracking ON
  now costs ~10%, not ~79%. Full-compiler emission (the CI stage-3
  leg's core): 43 s new vs >600 s old (killed at 600 s; CI's own
  stage-3 record is 622-1235 s) — the bootstrap leg should drop
  ~10x with every gate still on the DEFAULT emission. P0's
  harness-adoption question (ii) is thereby MOOT: the speed is
  there without trading any coverage.
- **Nothing observable moved**: all 33 corpus cases emit
  byte-identically old vs new; the probe's 1,775 diagnostics are
  byte-identical; the full-scale fixpoint holds LOCALLY (D2-new
  emits stage3.c == stage2.c, 10,133,250 bytes — the bytes did not
  move, as predicted: runtime.c is linked into the driver, never
  emitted); the l5-cycle-leak program's leak report is
  byte-identical (exit 101, 2x IR0620). Peak RSS +1.8 MB (the
  table's slots at 68k live).
- **The teeth followed the code**: rt_harness_has_teeth's
  "leak report reversed" mutation probed the old report loop's
  text; re-pointed at the new emission loop (same intent — a
  reversed report must fail the order golden). The goldens
  themselves are UNCHANGED and pass: rt_golden_b_leak_order (C vs
  Rust leg byte-for-byte, ASan/UBSan transparent), the ops/std/
  protocol batteries, the case golden — 7/7.

Verified locally: the strict -Wall -Wextra -Werror -pedantic -O1
compile of rt/runtime.c (plain AND ASan/UBSan modes), `cargo build
--workspace`, `cargo test --no-run`, the seven stage5 runtime tests,
and the measurements above. Awaits CI: the five jobs on the changed
runtime — the full suite, the fixpoint + strict gate + corpus
agreement legs, the seed self-sufficiency step (its cc line picks up
the new runtime.c), and the bootstrap timing report where the
stage-3 speedup lands.

## [Unreleased] — Stage 6, P0 part 3: the seed self-sufficiency CI step — the Rust-free recovery is pinned, not aspirational

A new step in the `bootstrap` job, between the stage5f test and the
artifact collection (success-only: a broken recovery fails the job;
the artifact steps still run on any outcome):

1. locate the stage5f milestone home (the artifact step's own
   discovery loop — proven by CI run 3);
2. `cc -std=c11 -O1 -Irt stage2-driver.c rt/runtime.c -lm -lpthread
   -o seed-cgen-driver` — the documented recovery VERBATIM (no
   cargo, no `ir`, no rustc — cc alone rebuilds a compiler from the
   uploaded C);
3. the seed driver compiles one corpus case (`l1-hello.ir`) through
   the documented direct interface, and its emission must be
   byte-identical to the stage3 driver's on the same case — the
   uploaded C IS the compiler, and the recovery reproduces it;
4. the emitted program builds and runs with the documented second
   command and prints exactly `hello, world`.

The step body was dry-run locally end to end against a simulated
home (D1 standing in for stage3-driver — the real D3 comparison
runs on CI). Expected cost: ~1 minute of cc — the plan's ~2-minute
estimate holds. Awaits CI: the step's first real run.

## [Unreleased] — Stage 6, P0 part 2: the A/B verdict — cc -O2 refuted for the driver, the release profile measured 4.4x; the Rust-free recovery command fixed

Measured before adopted, exactly as amended. One stage2.c (10,133,250
bytes on the new source), four cc configurations, one corpus case +
the 112 KB front-end probe, best of 3 (numbers and method in
STAGE6_PLAN (g) and SELFHOST_NOTES):

- **cc -O2 for D2/D3: REFUTED, not adopted.** The -O2 driver is
  within noise of -O1 on the probe (6.0 s vs 6.1 s) while each -O2
  link costs +25 s (51-53 s vs 27-28 s on the 10.1 MB C). The plan's
  1.3-2x estimate assumed codegen-bound time; the emitted C is
  straight-line and -O1 already captures it. The harness build lines
  stay -O1; `irc build --release` keeps its -O2 link (the designed
  user-facing semantics; typical user programs are small C).
- **The release profile: 4.4x on the C-tier driver** (6.1 s -> 1.4
  s) — the leak registry's per-allocation memmove is ~77% of the
  driver's runtime, where the Rust tier's equivalent costs ~6%.
  Opt-in and pinned (part 1); adopting it in the bootstrap legs
  moves the fixpoint and the strict gate onto the release emission —
  a coverage trade recorded as P0b's decision, with the measured
  menu (stage1 `ir build --release` is free; stage2/3 `--release` is
  the big win at that cost; a runtime.c registry rework is the
  principled fix that keeps every gate where it is).
- **The documented Rust-free recovery command was broken** (missing
  `-Irt`; the first real run died on `runtime.h` not found) — caught
  by the seed dry-run, fixed in STAGE6_PLAN (b), to be pinned by the
  CI seed step. The seed itself validated locally: the cc -O1 driver
  emits byte-identically to D1 on l1-hello and its compiled program
  prints exactly `hello, world`, exit 0.

No code in this commit — the measurement record and the plan-status
flip (P0 EXECUTED; F0+ still awaiting approval).

## [Unreleased] — Stage 6, P0 part 1: `irc build --release` — the profile flag (the A/B and the CI step follow)

P0's first commit: the release profile exists end to end, opt-in,
with the default emission pinned byte-stable. No language change,
no runtime.c change (`irr_boot(bool track)` already had the switch —
5b built it; P0 just threads a flag to it).

- `cgen-driver FILE [--release]` (the documented direct interface):
  the flag is parsed after FILE, exactly check-driver's
  `--show-modes` pattern, and forwarded as `cgen_program`'s new
  third parameter.
- `compiler/cgen.ir`: `cgen_program(lc, src, rel: bool)` →
  `emit_main_shim(g, rel)`; the main shim's `pthread_create` boot
  argument emits `1` (debug, the default) or `0` (release). The
  DEFAULT emission is byte-identical to the pre-P0 output — the
  flag changes exactly one emitted line, the boot argument.
- `irc build FILE [--release]`: the wrapper forwards the flag to
  the driver and links at `-O2` when it is given (`-O1` default —
  the STAGE5_PLAN (d) design; the P0 A/B measurement decides
  whether the default itself flips, in the next commit). `irc run`
  stays profile-less (build-only, like the plan's usage line).
- The profile's semantics, pinned by the extended l6 wiring test:
  the two builds' C differs in exactly the boot line (content
  asserted: `(void *)(intptr_t)1` vs `0`), the release binary runs
  with the oracle's output, and a leaking program
  (l5-cycle-leak.ir) reports IR0620 and exits 101 in a debug build
  but exits 0 with no report under `--release` — SPEC 8.1's
  checked arithmetic is unconditional in the C runtime, so release
  keeps every panic.
- What this does NOT touch: the bootstrap harness (stage5f.rs) and
  every strict `-Wall -Wextra -Werror -pedantic` gate in the test
  harnesses — separate cc lines, all still `-O1` (gcc's warning set
  is optimization-dependent; the gate's meaning must not move). The
  fixpoint and the corpus agreement keep verifying the DEFAULT
  emission; the compiler's own C changes shape (the new
  `cgen_program` signature is in the source), so stage2.c/stage3.c
  bytes move — they must stay equal to EACH OTHER, not to run 3's
  10,125,219 bytes.

Verified locally: `cargo build --workspace`, `cargo test --no-run`,
and the targeted `l6_irc_build_and_run_wiring` (which builds the
driver from the changed sources through `ir build` — the .ir change
validated end to end). Awaits CI: the whole ladder on the changed
compiler source.

## [Unreleased] — CI run 3: GREEN end to end — the fixpoint, the strict gate, and the 33-case corpus agreement all verified ON CI; the tag flips to selfhost-stage5-done

Run 3 of the `bootstrap` job — the first on the run-2-fixed tree —
executed the ENTIRE stage5f test green on GitHub Actions, ~1 h
wall clock on ubuntu-latest. In the test's own order:

- The bootstrap itself: green — the strict pass over the
  compiler's own C clean, and **the fixpoint held** (stage2.c ==
  stage3.c, 359,577 lines / 10,125,219 bytes).
- The corpus-agreement leg — the one that killed run 2 on its
  first case — green over all 33 l-cases: **real three-driver
  parity** (D1/D2/D3 emissions byte-identical per case, through
  the fixed `install_driver`), every case's C strict-clean under
  the fixed `-x c` cc line, and the four-way behavioral diff
  green, l3-depth and l5-cycle-leak included under the corrected
  per-stream join rule.

No compiler, runtime, harness, or CI changes in this commit —
this is the verification record: STAGE5_DONE.md's status block
flips to VERIFIED ON CI, and SELFHOST_NOTES.md gets the run-3
entry. The tag flips: `selfhost-stage5-done` on the verified
commit; `selfhost-stage5-unverified` is superseded, kept for the
record. The green run's per-stage timing table is in its
`stage5f-timing.txt` artifact. The one gate that has never run
anywhere: the full suite (`STAGE4_FULL=1 STAGE5_FULL=1`) — the
manual `full` job, on demand.

## [Unreleased] — CI run 2: the fixpoint and the strict gate green ON CI; three harness bugs in the never-run corpus leg, fixed

CI run 2 took the bootstrap past both of run 1's failures — the
strict pass over the compiler's own C is **clean** and the
**fixpoint held**, both now demonstrated by CI itself, not just
locally. What fell over this time is the corpus-agreement leg,
test-harness code that had never executed anywhere (run 1 died at
the strict gate, upstream of it). Three bugs, all in
`tests/stage5f.rs` — no compiler, no runtime changes:

- **cc of the corpus C failed on the very first case**:
  `compile_c` writes the emitted text to `<case>.c.gen` and hands
  THAT path to cc — and cc picks a file's language from its
  extension, so an unrecognized one is passed through to the
  LINKER as an object; ld then dies parsing C text as a linker
  script ("file format not recognized; treating as linker
  script … syntax error"). The cc line now spells the language
  out — `-x c` before the file, `-x none` after (restoring
  extension detection for `rt/runtime.c`). The `.gen` name stays:
  the CI artifact glob (`*.c.gen`) collects these files on
  failure.
- **the "three-driver emission parity" compared the final binary
  with itself**: `install_driver` returned the SLOT path
  (`cgen-driver`), which every stage overwrites — so the Fix
  struct's d1/d2/d3 were all the same PathBuf and the parity
  asserts were vacuous (D3 vs D3 vs D3). It now returns each
  build's own stable path (the `stageN-driver` stems — what the
  run_bootstrap comments said the design keeps "so each driver
  [has] a path of its own"), making the parity real: D1
  (Cranelift), D2 and D3 (cc) must agree on every corpus
  emission.
- **the interpreter join condition contradicted stage5c's**:
  `corpus_agreement`/`walk_case_5f` compared C-vs-tree stderr
  under exit-code agreement, but stage5c's rule (and stage5f's
  own comment) is per-stream: the interpreter's stderr joins
  only when it already agrees with native's — the depth panic's
  span is the fn DECL site on native/C while the interpreter
  reports the CALL site (l3-depth), and a cycle alive at exit
  reports IR0620/exits 101 while the interpreter exits 0
  (l5-cycle-leak). Both sites now mirror `stage5c.rs
  check_case` exactly.
- **ci.yml**: the bootstrap job's two runs of the same commit
  measured 1288 s and 2618 s of test time (the stage legs alone
  ranged 621-1235 s — a 2x runner spread), and `quick-tests`
  runs the same ungated stage5f test on top of the ~42-min quick
  suite; both jobs' timeouts go 90 → 150 minutes so a slow
  runner finishing the (now longer, corpus leg included) test
  cannot time out red.

Re-verified locally, the exact stage5f steps run directly (no
harness): stage1 3.7 s, stage2 78 s, the strict pass clean
(28 s), and the corpus agreement over all 33 l-cases — D1/D2/D3
emissions byte-identical per case, every case strict-clean under
`-Wall -Wextra -Werror -pedantic` through the fixed cc line, and
the four-way diff (C vs tree vs native) green.

## [Unreleased] — CI run 1: the fixpoint HELD; two C-codegen bugs at the warning gate, fixed

The first execution of the stage5f bootstrap anywhere — the CI
`bootstrap` job — delivered the headline result: **the fixpoint
held on the first try** (stage2.c == stage3.c, byte-identical; the
corpus-walk leg green too). What failed was the strict pass over
the compiler's own C that follows the fixpoint check — two emitter
bugs, both output-quality issues, both now fixed in
`compiler/cgen.ir` (no Rust changes, no runtime changes):

- **IRR_KEYS as a string literal tripped
  `-Werror=overlength-strings`**: the interned record-field-name
  blob is ~11.6 KB for the compiler's own source, ISO C99 only
  requires string literals of 4095 characters, and gcc counts the
  length after concatenation (so chunked adjacent literals are no
  fix — verified empirically). The blob is now a
  `const char IRR_KEYS[] = {…}` byte-array initializer
  (IRR_SITES/IRR_SRC style): byte-identical content, no length
  limit, `rt_init_keys`'s walk untouched. Bytes ≥ 0x80 are emitted
  with an explicit `(char)` cast (a bare hex constant above
  CHAR_MAX is `-Werror=overflow`).
- **11 write-only MIR slots tripped
  `-Werror=unused-but-set-variable`** (an ignored parameter, a
  discarded expression result: declared and stored to, never
  value-read). The emitter now tracks slot value reads per
  function (`place_val` + the `op_i64`/`op_f64`/`op_bool` local
  fast paths mark; address-taken uses — drops/releases — never
  warn) and emits one `(void)vN;` per write-only slot at function
  exit, `irr_dispatch`'s existing idiom. The tracker is
  conservative by design — the fixed compiler C carries 30 `(void)`
  uses where gcc demanded 11, the extras harmless no-ops.

Because all three execution tiers run the same emitter source,
tier parity and the fixpoint hold by construction on the fixed
tree — and they were re-verified directly (the stage5f steps run
manually): stage1 3 s, stage2 80 s (stage2.c 10.1 MB / 360 k
lines), the strict pass CLEAN in 27 s, stage3.c == stage2.c (stage3:
2328 s on a slow container core), and
the stage5c discipline green on a 6-case corpus smoke
(tree/mir/native byte-identical, strict compile clean, behavior
matching the `ir run` oracle). CI has not run on the fixed tree
yet; the tag stays `selfhost-stage5-unverified` until the
`bootstrap` job is green on it.

## [Unreleased] — CI wiring + status: Stage 5 NOT yet verified

Stage 5's code is complete and compiles (`cargo test --workspace
--no-run` green, stage5f included), but it is NOT yet verified: the
stage5f bootstrap test has never been executed anywhere — its
first run is the CI `bootstrap` job — and the full suite
(STAGE4_FULL=1/STAGE5_FULL=1) has not run. Locally green so far:
the quick workspace suite (on the pre-stage5f tree) and the stage5c
full corpus walk (STAGE5_FULL=1, 216 s). This entry wires up
GitHub Actions so they can: `.github/workflows/ci.yml` with five
independent jobs (fail-fast: false, per-job timeouts) — `build`
(cargo build --release --workspace), `quick-tests`
(cargo test --workspace in the default quick modes, a guard step
asserting STAGE4_FULL/STAGE5_FULL are NOT set there),
`stage5-runtime` (cargo test -p ir-driver --test stage5: the
rt/runtime.c harness incl. the ASan/UBSan legs), `bootstrap`
(cargo test -p ir-driver --test stage5f -- --nocapture, uploading
stage2.c / stage3.c / build logs / the timing report as artifacts
on success AND failure), and `full` (workflow_dispatch only,
STAGE4_FULL=1 STAGE5_FULL=1, the long timeout). ubuntu-latest,
rust-toolchain@stable, cc present-checked, Swatinem/rust-cache.

Also in this entry: Cargo.lock is committed now (it was
.gitignore'd) so the CI can run --locked; docs/STAGE5_DONE.md and
SELFHOST_NOTES.md open with a NOT-YET-VERIFIED status correction;
the tag `selfhost-stage5-done` is renamed
`selfhost-stage5-unverified` — it no longer claims verification,
and `selfhost-stage5-done` will be created only once CI is green.

## [Unreleased] — Stage 5, slice 5f: the bootstrap — Stage 5 COMPLETE

The slice the whole stage existed for: after one `ir build`
(Cranelift), the compiler compiles ITSELF through its own C
pipeline, and the result is a fixpoint. stage1 = ir build of
cgen-driver.ir (the one Rust binary in the loop — the exact driver
the 5c gauntlet validated against all four tiers); stage2 = stage1's
`irc build cgen-driver.ir` (D1 emits stage2.c, cc links D2 — the
compiler compiled by the compiler, no Cranelift anywhere, executing
on rt/runtime.c alone); stage3 = stage2's `irc build` again. The
pin: stage2.c == stage3.c byte-identical (first diverging line in
the failure message) — an emitter compiled by Cranelift and the same
emitter compiled by cc must agree, because the emission is a pure
function of the source. Plus: the first -Werror -pedantic compile of
the full-size emission (warning-clean); D3 invoked directly on the
compiler's own source reproduces stage3.c byte for byte (wrapper
fidelity, and exit 0 is only reachable through a fully clean front
end — that IS the 18,556-line module graph re-checked clean);
per-stage timing report on every run; and the corpus legs — the 33
l1-l5 cases emitted by D1, D2 and D3 (three byte-identical texts,
the fixpoint generalized), compiled and diffed against the tree and
native oracles, with the whole UI walk behind STAGE5_FULL=1. The
compile_c scratch names are per-exe now, so parallel legs never
share one gen.c. No .ir, no C, no wrapper changed — the bootstrap is
a pure consumer of everything 5b/5c built, which is the point.

Docs: docs/STAGE5_DONE.md (the stage acceptance report), the irc
section in USAGE.md (the 5e remainder), the 5f log in
SELFHOST_NOTES.md. The plan's 5d/5e were absorbed by 5c as it grew
(the corpus walk already covers the whole UI corpus + examples
through the C tier; irc build/run landed in layer 6) — noted in
SELFHOST_NOTES, nothing silently dropped. Stage 5 COMPLETE: irc is
a real compiler, and after one Cranelift-built stage it rebuilds
itself, byte-identically, forever.

## [Unreleased] — Stage 5, slice 5c (layer 6): irc build / irc run — 5c COMPLETE

irc grows the two commands that close slice 5c's loop (std-only as
ever): irc build FILE -o OUT runs the natively built cgen-driver
(the self-hosted front end + the C emitter), keeps the emitted C
next to the output, and links it with cc (IRR_CC/IRR_CFLAGS)
against rt/runtime.c (IRC_RT) into a standalone executable — no
Rust compiler, no Cranelift in the produced binary. irc run FILE
[-- ARGS] builds to a temp executable, forwards the program
arguments, passes the exit code through (128+signal on a signal
death), and cleans up its temp artifacts. A rejected program's
diagnostics pass through verbatim (exit 1); cc failures surface the
compiler's stderr; --release is rejected (the C backend emits the
debug profile). The l6 harness drives the documented milestone
layout (irc, cgen-driver, rt/ side by side, no env overrides):
build+run vs the interpreter oracle, the check-fail and runtime-
panic paths, os.args forwarding, the broken-cc error shape, and a
container case proving the binary is the C runtime's. stage5c 6/6.

Slice 5c complete: six layers, the container-== compile.rs fix
(requirement 3), and four front-end bugs the differential flushed
out (repeat-until's swapped branch arms, temp slots' dummy-span
shape, global type-flow + and-chain narrowing + global-value-read
borrows, the num-for direction bug) — each with regressions.

## [Unreleased] — Stage 5, slice 5c (layer 5): control-flow edges, the corpus walk, the num-for fix

The L5 corpus: numeric-for edges (incl. negative and runtime steps),
iter-for pairs, nested break/continue, the reference-cycle leak
(the C tier reports IR0620/exit 101 exactly like native; the
interpreters exit 0 — the harness's native-strict exit policy),
os.run/getenv/getpid/args through the C runtime, and require/module
exports (module-file spans render snippet-free on C and native
alike). A third front-end bug found by the differential, fixed in
BOTH lowerings with regressions: the numeric-for always tested
i <= limit, so a negative step never iterated on MIR/native (the
tree tier was the only correct one). Literal steps now pick the
direction statically, runtime steps get a sign-branch CFG, and an
int step of 0 is the IR0604 step-0 panic — Term::Abort's first
producer, which also forced irrt_abort (and irrt_not_a_function)
into ir-rt: the strictness symbols were C-runtime-only by design
precisely because nothing produced a call; the protocol battery's
strictness cases upgraded to full driver-vs-driver parity. The
abort term's span rides in new bk_a* arena columns (both printers
drop it; only cgen reads it). New: the STAGE5_FULL corpus walk —
the whole UI corpus, both module trees, the examples, and a
150-program seeded fuzz leg through the C tier vs the tree and
native oracles.

## [Unreleased] — Stage 5, slice 5c (layer 4): containers and the std surface

The L4 emitter arms in cgen.ir: ST_ARRAY, ST_RECORD (the packed
RecPair buffer with interned key pointers), ST_GETFIELD/
ST_GETINDEX, ST_SETFIELD/ST_SETINDEX, ST_DEEPCOPY, and CL_STD
(irrt_std with a borrowed argv; the discriminant is the RK_STD row
minus one). One ABI finding caught by ASan: IRR_KEYS_PTRS is a
pointer variable (runtime.c loads the symbol and indexes through
it), so the emitter publishes `IrStr **IRR_KEYS_PTRS = irr_key_slots`
over static storage — an array definition segfaulted boot's key
interning. Corpus: tests/cgen/l4-*.ir (7 cases — literals, copies,
equality, nested containers through nil-narrowing guards, the
out-of-range panic, and the string/math/table/io std battery incl.
the higher-order map/filter calls). 28 corpus cases through the
full gauntlet; stage5c 4/4.

## [Unreleased] — Stage 5, slice 5c (layer 3): functions — calls, recursion, drops

The L3 emitter arms in cgen.ir: CL_FUNC (the consuming call — the
argv buffer holds owned values: Copy = +1 clones, Move = transfers,
the callee's param unpack takes the refs and its epilogue releases
them), the FID_MAX sentinel (irrt_not_a_function — unreachable from
a well-typed program, kept for ABI completeness), and ST_DROP (the
5b protocol table: slot drop = irrt_drop + the moved-marker
copy-back; global drop = irrt_val_moved into the store through
gset). Two C-shape findings from the -Werror gauntlet: direct
self-calls need a provably-dead `if (argc != -1)` guard (GCC 12+'s
-Winfinite-recursion cannot see that the runtime depth check is the
specified base case — Cranelift has no such lint), and user fns
need forward declarations (compile.rs declares every function
before compiling any body; a static C definition is invisible
before its site). The harness's four-way diff gained its oracle
policy: the C tier's contract is the Rust native tier, strict on
all three streams; the interpreters join the stderr comparison only
when they already agree with native's (the documented depth-panic
span divergence: decl site on native/C, call site on the
interpreters). Corpus: tests/cgen/l3-*.ir (5 cases — calls/modes,
mutual recursion, the IR0605 depth panic through the C renderer,
explicit local/global/scope drops, monomorphic function values).

## [Unreleased] — Stage 5 (5c, layer-3 prelude): three front-end bugs fixed, regressions pinned

Writing the L3 corpus flushed three real compiler bugs out of the
shared front end, fixed on both sides (Rust + .ir port) per the 5c
mandate: (1) global type-flow was missing — `G = inc` left G
Unknown, so calling a function-valued global lowered to the
unresolved-callee sentinel (tree worked, MIR panicked IR0304,
native failed to LINK); (2) and-chain nil-tests did not narrow —
`if a ~= nil and b ~= nil` left both optional (invisible for twelve
lices because the compiler's own and-chain locals were
Unknown-wildcarded; fix (1) typing STD_NS/STD_NAME exposed stdfn.ir
on both compilers at once); (3) table-constructor values
were MOVING reads on MIR/native — the tree tier's constructor
borrows (eval → clone), so `local t = {a = x}` poisoned x on
MIR/native while tree printed #x fine; with globals newly typed, the
module-export tables' `move` poisoned every multi-required module's
globals (a span-less IR0382 inside the compiler's own front end).
Fixed: the Table arm lowers Pos/Named/Indexed values as borrowed
reads on both sides; moving assignment reads still poison (the
pinned Stage-1 rule). Regressions: ui/run-pass/global-fn-var.ir
(monomorphic), ui/run-pass/narrow-and-chain.ir, and
ui/run-pass/table-values-borrow.ir; stdfn.ir's std_param rewritten
to the supported sole-guard narrowing subset; the polymorphic
fn-dispatch tree-vs-MIR/native divergence is documented, not fixed
(feature-shaped).

## [Unreleased] — Stage 5, slice 5c (layer 2): expressions

The L2 emitter arms in cgen.ir: ST_BIN (checked int fast path, raw
float fast path, boxed irrt_bin_* otherwise — pow always boxed, ^
yields float), ST_UN (checked int neg, raw float neg, the v == 0
logical not, boxed not/neg), ST_CONCAT, ST_CMP (eq/ne without a
site, Bool-destination unboxing), ST_LEN — plus the typed operand
readers (op_i64/op_f64/op_bool, constants coercing like compile.rs).
The read-only-callee releases from the compile.rs fix land arm for
arm (Cmp releases both operands — container == cannot leak through
the C tier). Corpus: tests/cgen/l2-*.ir (8 cases: arithmetic incl.
i64::MIN edges and floor-div sign tables, the IR0601/IR0602 panic
paths through the C renderer, all six comparisons, concat chains,
code-point lengths, typed not/neg, bool and/or short-circuiting)
through the three-tier text parity + -Werror compile + four-way
differential + ASan gauntlet, with the sanitizer leg extended to a
panic case.

## [Unreleased] — Stage 5 (5c, requirement 3): container == operand leak fixed in compile.rs

The native-tier divergence 5b documented — container == / ~= exited
101 with an IR0620 leak report while tree/MIR exited 0 — is fixed.
emit_stmt evaluated both comparison operands with operand_ptr
(owned: +1 clones / fresh consts) but the irrt_cmp_* family only
reads its arguments, so the refs lived to exit; array/record
allocations carry real leak-report sites (strings were silently
exempt — str_const/concat allocate under the u32::MAX site the
report skips — but leaked all the same). Caller-side releases now
follow every read-only runtime call: Cmp (all six ops), Concat, the
boxed Not/Neg fallback, and Len/DeepCopy exactly when the operand
was a const (the place path is a borrow). The runtime ABI and both
runtime implementations are unchanged — every 5b pin holds.
Regression: ui/run-pass/eq-container.ir through diff_native; the
checked-ops twin now carries the container battery on all three
tiers (the 5b exclusion removed), with the mirror block added to
drv_ops.c's ok case.

## [Unreleased] — Stage 5, slice 5c (layer 1): the C emitter end to end

compiler/cgen.ir — the C backend as a consumer of the self-hosted
MIR arena, translating compile.rs's lowering decisions arm for arm
into C against rt/runtime.c's irrt_* ABI (prologue/epilogue, the
emission-time main_for_execution view, site/key/str interning, the
sites.rs data symbols, dispatch, and a big-stack-pthread main shim
running irr_boot(1)). Plus cgen-driver.ir (the compile half of the
future irc build: whole front end, then emission to stdout) and
tests/stage5c.rs — three-tier emitter text parity, the
-Werror -pedantic compile, the four-way behavioral differential
(C vs tree/MIR/native), an ASan/UBSan leg, and both mutation
directions. Two front-end bugs found by the differential and fixed
with regressions: repeat-until's branch arms were swapped in BOTH
lowerings (Rust + .ir; only the tree tier was right — the corpus
had no repeat loop), and mir.ir's temp slots carried file 0 instead
of Rust's Span::dummy() (u32::MAX), which the site table exposed
through a temp-only function's depth-check site.

## [Unreleased] — Stage 5, slice 5b (verification pass): the fail_moved_element driver fix

The session-continuation verification run (fresh toolchain, sandbox
recycled) caught rt_protocol_battery_matches_rust failing ~1.3% of
runs on case fail_moved_element: C leg dead by signal with zero
output, Rust leg correct. Stress + ASan reproduction:
heap-use-after-free (READ of size 8) in irrt_set_index — the driver
case built its marker through the slot-drop protocol (irrt_drop
frees the container, source slot left dangling) instead of the
element-move protocol compile.rs emits (irrt_val_moved + set_index;
the container stays live, set_index releases the old element). Both
runtimes walked freed memory; the Rust leg survived by allocator
luck, the C leg crashed when the freed bytes read differently.
Fixed in drv_protocol.c: the case now follows the element-move
protocol, byte-identical expected output (IR0382, move site
main.ir:3, use site main.ir:9), deterministic — 500 plain + 300
ASan stress runs clean. Regression guard: fail_moved_element and
fail_moved_global added to the protocol battery's ASan transparency
subset, so out-of-contract driver sequences that only look right
through freed memory now fail deterministically. runtime.c
unchanged — the ABI matches ir-rt arm-for-arm; the defect was the
driver's protocol usage. Also this pass: the previous session's
context exhaustion had bundled parts 5+6 into the part-4 commit
with a part-4-only message — HEAD's message now describes all
three parts and the docs' commit counts are corrected (4 commits,
6 logical parts).

## [Unreleased] — Stage 5, slice 5b (parts 5+6): the std library, the protocol battery, mutation checks — 5b COMPLETE

irrt_std completes: all 49 StdFn discriminants (the enum moved into
runtime.h — it is the ABI and 5c's emitter needs the numbers),
ported arm-for-arm from stdexec + rtstd's special cases — the string
battery (code-point sub/find/byte/codepoints, clamping, the
trailing-"" convention, split semantics, format's slot engine, rep's
byte limit), math (wrapping/checked pairs, libm floats, the
deterministic xorshift64* PRNG), table (sort_cmp's tag-partitioned
order, the BTreeMap-zip deep equality), io (read_file validates
UTF-8, any failure nil; write_file bool; stderr raw), os (getenv
UTF-8-validated, getpid, remove, os.run as fork/execvp/waitpid with
the exec-failure pipe so a failed exec is a spawn failure (nil),
never a phantom 127; 128+signal on deaths), and the host-state cases
(os.args from the caller-owned globals, os.exit, map/filter back
through irr_dispatch). The two self-prefixed message quirks
(string.char, math.random) reproduce byte-for-byte. The std battery
(drv_std.c): the ok case mirrors an 89-line .ir twin print-for-print
— three Rust tiers agree, both drivers match the native twin
byte-for-byte, ASan transparent, exit 0 under leak tracking (the
battery doubles as a refcount audit of every arm); 23 fail cases,
each byte-compared C-vs-Rust: every std failure path incl. the
doubled prefixes. Two language facts mirrored: indexing yields T?,
and string.sub's arg-3 is typed int? so the trailing-"" convention
is ABI-only (nil arg 3 is a runtime error, pinned on all tiers).
The protocol battery (drv_protocol.c): every remaining panic kind —
IR0603 with the creation-site child note, the IR0382 family (slot,
element, global), IR0410 both shapes, IR0604 records-by-name /
set-field-on / ipairs, IR0303 arity, IR0605 recursion with
IRR_MAX_DEPTH=8/100 — driver-vs-driver byte-for-byte; the strictness
symbols are weakly referenced (C-side-only by design: the C leg
panics, the Rust leg reports the absence, both pinned). ASan found a
real runtime.c bug — the unknown-field panics strlen()d the
length-carried key bytes (heap overread masked by plain glibc);
fixed by carrying the length. The mutation check: six targeted
runtime.c mutations (overflow check removed, NaN respelled, upper
no-op, leak order reversed, PRNG shifted, sub clamp off-by-one) —
none survive the batteries. Estimate actuals: ~4,460 C + ~900 test
lines vs the plan's ~3,600 + ~450 (the overage: the diagnostic
renderer, the exact-decimal float machinery, the driver-vs-driver
legs and fail batteries the conditions required; +18% on the
runtime, inside the 50% rule). Also documented in part 4: the
native-tier container-== operand leak (pre-existing codegen bug,
5c's operand-release question). 5b COMPLETE.

## [Unreleased] — Stage 5, slice 5b (part 4): the checked-ops layer + its battery

The full checked-operation set in runtime.c (~470 lines): the
irrt_*_i64 ops with exact IR0601/IR0602 message shapes (per-call
"{a} + {b}" exprs, "(division)" for MIN/-1, the bare operand for
negation), the boxed binops (tag-exact; int/int checked, float/float
IEEE, else rt_bad_op), the comparisons (partial_cmp: NaN
incomparable, -0.0 == 0.0, strings byte-lexicographic), val_eq
(structural, content-compared strings, key-lookup records, functions
never equal), not/truthy/len/neg, and rt_powi — the __powidf2
exponentiation-by-squaring loop f64::powi lowers to, because
inexact int^small-int powers depend on the multiplication ORDER.
Overflow checks are division-based and sign-partitioned: no UB, no
builtins. The battery (drv_ops.c): "ok" mirrors a 63-line
straight-line .ir twin print-for-print (edge-pair ints, div/rem
signs, inf/subnormal/NaN floats, sixteen pow rows, concat, 19
comparison rows, scalar equality, #/not/minus) — three Rust tiers
agree, both drivers match the native twin byte-for-byte, ASan
byte-transparent; "fail" drives all seventeen panic shapes (ten
arithmetic incl. every MIN/-1 variant, plus the ABI-level ones the
type checker makes unreachable from .ir: mixed-type +, concat with
a non-string, < on NaN or mixed, # on int/bool, - on a string),
each byte-compared C-vs-Rust through the same site table; "ok_eq"
pins container equality (arrays, records, nested strings, function
values) driver-vs-driver. FINDING (documented, not fixed): the
battery's leak audit exposed a pre-existing native-tier codegen bug
— ==/~= on arrays or records leaks both operands (IR0620, exit 101;
tree/MIR exit 0; the comparison's operand buffer refs are never
released). Repro: local a = {1,2,3}; local b = {4,5,6}; print(a ==
b). Strings/scalars/</../indexing unaffected. The fix is a
cross-tier codegen change outside 5b (5c's emitter faces the same
operand-release question); the twin excludes container == with a
comment and ok_eq keeps the semantics pinned. runtime.c ~3,120
lines vs the plan's ~3,600 with the std library still to come.

## [Unreleased] — Stage 5, slice 5b (part 3): risk area (c), the case-mapping golden

string.upper/lower (irrt_std's second live arm) are ASCII-only per
the plan's decision tree — the re-run corpus audit finds non-ASCII
only in comments (compiler sources, ui corpus, examples) and every
call site case-maps ASCII names, so the ~40 KB Unicode simple-case
table is not warranted. Bytes >= 0x80 pass through: a documented
divergence, pinned so it can only change deliberately. The golden
runs three oracles: on the ASCII battery the three Rust tiers agree
on an equivalent .ir twin and both drivers (C runtime, Rust runtime
— identical caller bytes) match them byte-for-byte, ASan
byte-transparent; on the full battery (ASCII + 23 Unicode lines
incl. sharp s, long s, dotted I, Kelvin/Ohm signs, Greek, Cyrillic,
fullwidth, astral-plane Deseret, mixed lines, and no-mapping control
lines) the C output must equal an independent ASCII-only transform
computed in the test, while must_not pins hold — C and Rust differ
on >= 20 lines (the divergence is real, from both legs' actual
bytes) and agree on >= 20 no-mapping lines. string.upper(42) — the
ABI-level argument-type panic, unreachable from .ir (the type
checker rejects the call first) — renders byte-identically between
the runtimes through a runtime-filled site table over the twin's
real call expression. The twin's `if s ~= nil then` unwrap (array
indexing yields T?) is mirrored in the driver's embedded source.

## [Unreleased] — Stage 5, slice 5b (part 2): risk area (b), the leak-report golden

The leak report's behavior and order, pinned driver-vs-driver: the
same hand-written C driver (drv_b_leaks.c) links against rt/runtime.c
and against the Rust runtime staticlib itself
(target/rt-build/release/libir_rt.a, what `ir build` embeds) — the
caller bytes fixed, only the runtime varies, stdout/stderr/exit code
byte-identical. Five cases: "order" (the five kept arrays/records
report at their constructor sites; the released array, the global-
store array and all strings — allocation site u32::MAX by
construction — stay silent; exactly one snippet renders: the
source-map-per-render file-id wart); "reverse" (first LIVE allocation
is a deep copy; the snippet names its line — site-order or
reverse-allocation reporting fails; fresh ascending addresses make
the pin allocator-policy-independent); "reuse" (a free between live
allocations: the pinned property is C/Rust byte-agreement under the
same libc, not which object the allocator favors); "multiline" (a
span crossing a line break renders both source lines with caret
rows); "exit" (os.exit(3) with live leaks: no reports — an explicit
exit is not a leak). ASan/UBSan byte-transparent everywhere except
"reuse" (ASan swaps the allocator; structural checks there). The
driver surfaced two ABI facts, now in runtime.h: irr_argc/irr_argv
are caller-owned globals (the Rust runtime uses std::env), and
irrt_not_a_function is a C-side-only strictness symbol (the Rust
runtime leaves it undefined; the generated dispatch default arm just
returns). irrt_std lands as scaffolding with one live arm (os.exit,
which the exit case needs): the StdFn discriminant table, full
names, the "{ns}.{name}: {msg}" IR0604 panic shape, and an ICE-class
panic for unimplemented discriminants so a half-built table can
never pass silently. Known limit (the plan's risk note): header-only
renders are byte-identical, so leaks 2..N are order-unobservable in
this format; the pin is the first live allocation across cases.

## [Unreleased] — Stage 5, slice 5b (part 1): rt/runtime.c core + the float golden

The C runtime's foundation: rt/runtime.h (the irrt_* ABI contract,
all 60 Rt entries compile.rs imports + irr_boot, byte-identical
layout to ir-rt's #[repr(C)] types) and rt/runtime.c (~2,500 lines,
portable C11, libc/libm/libpthread only, warning-free under -Wall
-Wextra -Werror -pedantic) carrying the value core: values,
refcounts, strings with lazily-built code-point indexes, arrays,
interned-key records, checked panics through a full port of the
rustc-shaped diagnostic renderer (ColorMode::Never bytes, the
source-map-per-render file-id wart included), the leak registry in
pointer order, the chunk-global store, the IRR_MAX_DEPTH depth
budget, and boot with line-buffered stdout (Rust LineWriter
parity). The float formatter ports Rust's Display: {f:.1} exact
expansion for integral finite values, shortest-round-trip in fixed
notation otherwise (exact dyadic digits from 5^k/2^k tables,
half-up rounding, strtod round-trip checks); tonumber ports
f64::from_str's grammar (Unicode-trimmed; inf/infinity/nan;
"d." / ".d"; no strtod superset). The user's risk-area (a) golden
lands standalone before the rest: a >= 3,000-candidate generated
battery (negative zero, inf, NaN, subnormals, exponent extremes,
integers-as-floats, random bit patterns) through a hand-written C
driver (drv_a_float.c, calling the ABI the way emitted code will)
vs the same battery through an equivalent .ir program on tree, MIR
and native — four legs, byte-identical stdout/stderr/exit code,
never hand-written expectations. The harness cc-compiles the
runtime with -Werror (clean warnings are a test invariant) and
under ASan+UBSan (must be byte-transparent). Non-triviality pins:
the 1e300 exact expansion, 5e-324, NaN spelling, shortest
round-trip (not %.17g), parse-grammar adjacency rows, the exact
invalid-candidate count. work/cargo + work/rustup (sandbox toolchain
homes) gitignored.

## [Unreleased] — Stage 5, slice 5a (part 2): os.run/os.getenv/os.getpid/os.remove on every tier

The four process builtins the self-hosted driver needs — the one
language addition of Stage 5, approved with the plan under the
conditions applied: os.run(cmd, args) takes an ARGV ARRAY (never a
shell string; PATH lookup; stdio inherited; the parent's stdout is
flushed before the spawn so the child's output interleaves in write
order) and returns the exit code as an int? — the code on normal
termination, 128+signal on signal deaths, nil when the child could
not be spawned at all; a non-string element in the argv array is a
runtime IR0604 panic ("argument 2 must be an array of strings
(element N is not a string)"). os.getenv(name) -> string? (nil when
unset or not valid UTF-8), os.getpid() -> int, os.remove(path) ->
bool (unlink; directories are not supported). The semantics live
ONCE in ir-hir/stdexec.rs — none of the four needs host state, so
the tree interpreter, the MIR interpreter and the native runtime
execute the same code through their StdHost adapters: identical by
construction, not merely by testing. StdFn variants 46-49 with the
pinned compiler/stdfn.ir rows (the stage4 pin test extends to 49
functions automatically); SPEC §13 and USAGE.md document the
surface. tests/stage5.rs grows the 5a battery: exit codes incl. an
`ir run` child that os.exit(101)s and a SIGKILL death (137), argv
literalism, child stdio interleaving, the runtime arg panic
rendered identically on all tiers, getenv set/unset, getpid
type/sign, remove success/missing/dir, and the 9-error compile
battery (IR0303) — every behavioral test runs tree+MIR+native in
one scratch dir with exact-string assertions and non-triviality
pins (stub/off-by-one implementations fail). The standing corpus
adds ui/run-pass/os-process-builtins.ir (read-only subset; needs
/bin/true, /bin/false, /bin/echo — machine-local like the native
tier), ui/panics/os-run-args.ir and
ui/compile-fail/os-builtin-signatures.ir, picked up automatically
by diff_backends and diff_native. The natively built self-hosted
front end resolves and checks the new calls identically with no
new .ir code beyond the table rows. Estimate actuals: .ir +14
added, +12 net (plan ~60, under); Rust impl+docs ~245 (plan ~250,
on the nose); the battery (~520 test lines) and the streaming fix
(~60) sit outside the estimate — total slice ~830 lines, flagged
per the 50% rule.

## [Unreleased] — Stage 5, slice 5a (part 1): the MIR interpreter streams print per line

A plumbing fix the os.* approval forces into the open: the MIR
interpreter buffered every print line and forwarded them after the
run (a Send workaround for its interpreter thread), which reorders
them against io.stderr writes (immediate on every tier) and — once
os.run lands — against child processes writing to the inherited
stdio mid-run. ir_mir::interp's run/run_with_args/run_with_budget/
run_full now take `&mut (dyn FnMut(&str) + Send)` and invoke the
callback per line from the interpreter thread, so the merged
stdout+stderr WRITE ORDER is identical on tree, MIR and native.
The new tests/stage5.rs (slice 5a's home; quick mode by default,
STAGE5_FULL=1 reserved for later slices) pins that order on all
three tiers through a shared-file redirect and records the pre-fix
MIR stream as the non-triviality check. No language change in this
commit; behavior is identical for programs that print and do
nothing else concurrent (all existing goldens unchanged).

## [Unreleased] — Stage 5, Part A: the self-compilation scoping report (no code)

docs/STAGE5_PLAN.md: the plan for `irc` compiling .ir — including
the compiler's own ~16,200-line source — to native executables with
no Rust in the loop after stage 1. The interpreter and ir-rt are
not ported to .ir; they are replaced on the bootstrap path by a
C-emitting backend written in .ir (compiler/cgen.ir over the mir.ir
arena, emitting C against the same irrt_* ABI the Cranelift backend
calls) and a single-file C runtime (rt/runtime.c replicating ir-rt +
stdexec, ~3,600 lines, embedded like libir_rt.a today). The report
covers: the Rust native pipeline and the full runtime-service
inventory (values, refcounts, strings/cpidx, arrays, records,
checked ops, panics with spans, std, io/os, leaks, exit codes,
step/depth budgets); the MIR-to-C mapping per statement/terminator
with the move/drop and borrow-vs-consume rules; runtime.c's
mechanical-vs-rewrite split; the irc build/run driver design; the
ONE proposed language addition — os.run/os.getenv/os.getpid/
os.remove on all tiers, exact semantics given, awaiting approval;
the tier-D differential (stdout/stderr/exit vs all three existing
tiers, emitter text parity on three tiers, mutation checks) and the
stage1/2/3 bootstrap fixpoint (byte-identical emitted C); slices
5a–5f with acceptance tests, line estimates (~2,500 .ir, ~3,600 C,
~1,800 Rust), stage2/stage3 build-time estimates (40–90 s each on
this container) and ranked risks (float text parity, leak-report
order, Unicode case mapping, cc variance); and the fallbacks (fat
runtime/thin emitter, coverage staging, check+build only). No
backend code exists yet; every slice stops for approval.

House-keeping: the 4e-3+4f working tree (complete but uncommitted
when the previous session ran out of context) landed in the
preceding commit 098d2ff with tag selfhost-stage4-done — see that
commit's message for why the two slices share it. This commit is
docs only (the plan, the SELFHOST_NOTES Stage 5 row and Part A
section, this entry).

## [Unreleased] — Stage 4, slice 4f: move checks and parameter modes, self-hosted — Stage 4 complete

compiler/analyze.ir ports the last HIR surface of crates/ir-hir's
analyze.rs: the moved-out row sets (Scope.moved's BTreeMap per scope,
framed exactly like the scope rows through a parallel mv_fr boundary
stack), the parameter-mode scans (scan_block/stmt/expr/escape/
expr_assign with the Mode slot on the analyzer record, compute_modes
recomputed on demand at every consume-relevant call site, infer_
fn_modes storing Vec<Mode>-shaped rows), check_arg_modes at both
Rust sites (user calls; method receivers as argument 0),
moveck_fn/block/stmt/expr_reads with the resolution-table callee_of,
IR0382 and the drop half of IR0384 in emission order, the wiring
into every round (functions: check, moveck, modes, ret-collect;
main: check then moveck_block; the local-fn re-declare path
re-checks only), and modes_lines — the --show-modes dump. The port
preserves the corners the battery now pins: consume-mode call
arguments report on themselves (the marks land before the args are
read-checked; f(x, x) reports twice, both "moved here" spans on the
second argument); drop marks copy types too; a branch's move
persists into the sibling arm (no merge); the method-sugar receiver
never reports; function BODY locals are invisible to moveck (their
scope frames die with check_block) while params and main-chunk
globals are not; the block-trailing return is never moveck'd but a
mid-block Stmt::Return is; a local function's moveck only ever runs
in the discarded C0 round; `local x = x` revives; indexed
assignments and compound targets are not escapes/mutations; a
zero-param function prints an empty modes line.

check-driver.ir gains --show-modes, with the modes derived (and
copied out — strings are copies) BEFORE the MIR block because
MIR.lower_program consumes the analysis record — the first time the
driver's own .ir hit the language's move semantics at runtime (the
MIR interpreter and the native tier enforce it; found by the hand
differential, fixed by the snapshot).

The harness's LAST carve-outs die: IR0382, IR0384's HIR half and
the never-emitted IR0510 stay filtered no more, and the phantom rule
is deleted — both front ends agree on cleanliness everywhere the
corpus reaches, which is exactly what the full comparison now pins.
stage4.rs compares the FULL stdout (resolve + types + modes via the
two oracle runs), the FULL stderr and the exit codes; the MIR
differential compares unconditionally; a 43-case battery with
must/must-not assertions on the codes AND the modes lines plus the
fid-order check and the 4f mutation checks (stderr: the IR0382
help/label, the IR0384 message, a dropped block, the summary;
stdout: a flipped modes line, the dropped header, a dropped param).
The only documented text divergence left is platform-deep: the
module ENOENT message, hardcoded to Linux's wording on the .ir side
(both sides match on this container).

irc check no longer hands anything over: the .ir front end IS the
whole of ir check, the merge and the Rust invocation are gone, and
the wrapper guards the front end's exit-code consistency and dump
shapes (stdout sliced per --emit/--show-modes, stderr verbatim). The
milestone suite reworks with it (--show-modes end to end, the
moveck-only case failing on the front end itself, stub checks for
the wrapper's own guards).

Numbers (this container): analyze.ir 5,185 lines (+831 net for 4f
vs the plan's ~600 — 39% over, inside the 50% rule; the driver +24
net);
with the per-fn param-row memo (fn_params_of walked all locals per
call site — O(calls x locals) once 4f asks per call node; params
are immutable after fn_push, so the walk is cached per fn) the
self-check is 20.7 s native (41.4 s without it, 25.17 s at 4e-3),
analyze.rs through the whole check 1.68 s, parser-only 0.92 s.
Cumulative compiler/*.ir: 16,221 lines (Stage 0 through 4f).

## [Unreleased] — Stage 4, slice 4e-3: the reachability analyses, self-hosted — 4e complete

compiler/miran.ir ports the remaining two analyses of crates/ir-mir's
analysis.rs and with them the whole MIR half of `ir check`:
iterator invalidation (check_iterator_invalidation +
loop_member_blocks, IR0502) and borrow conflicts
(check_borrow_conflicts + collect_reads_of + live_region + the
creation-point helpers, IR0503), in analyze()'s per-function
emission order (0390 < 0384-MIR < 0502 < 0503, functions before
main). The reachability walks are fresh bool[] sets (Rust's fresh
BTreeSets) over the per-block chains miran.ir already builds; the
loans are parallel row arrays with the use-block sets as rows of a
flat loans x blocks bool matrix. The port replicates analysis.rs
statement by statement, including the corners that read like bugs
and were pinned against the oracle first: the loop-membership walk
keeps every block forward-reachable from a header (a write AFTER
the loop still reports); only SetField/SetIndex/Drop count as
writes (Call mutations and plain Assign do not; a nested projection
write lowers through a temp and is shielded); per block only the
first fully-qualifying snapshot scans (the plain copy() builtin is
a Call, never a snapshot); two loops over one source double-report
the same write/move; the NLL live region is block-granular
(everything inside the loop, nothing after it) with the
per-statement refinement only in the creation block; conflicts are
Assign-of-Move of the exact source local only (consume-mode call
arguments do not conflict); the global slot-aliasing quirk and
main-chunk shadow re-binding both carry over. The harness
(stage4.rs) keeps IR0502/IR0503 in full (subject to the phantom
rule — now covering all four MIR codes; what remains filtered is
IR0382 + IR0384's HIR half + the never-emitted IR0510), gains the
44-case 4e-3 battery with must/must-not assertions (a code listed
twice requires two blocks), corpus counters pinning IR0502/IR0503
on the memory/ UI files, and a six-shape mutation check plus the
phantom blind spot. irc's handover set shrinks to IR0382 + IR0510:
the four MIR-analysis codes are matched against the front end
(unit-tested both as matches and as phantoms), and the milestone
suite follows. stage4.rs also gains a QUICK MODE: 12 fuzz cases per
generator and the two slowest self-source runs skipped by default,
STAGE4_FULL=1 for the full run (the commit gate). Verified: the
whole corpus, examples, modules, the batteries, fuzz and the
compiler's own sources byte-identical on stdout, stderr and exit
code — small inputs on all three tiers, big ones native-only.
Measured: miran.ir is 1,468 lines (+497 for the pair — 38% under
the pro-rata ~800, inside the 50% rule; all of 4e is 4,206 lines
against the plan's ~4,400); the self-hosting source through
mir-driver 25.17 s native (25.1 s at 4e-2 — the pair is ~free),
parser.ir 7.30 s, analyze.rs 1.68 s (front-end only; the CLI's
gate keeps its MIR half closed); interpreter steps bisected with
--max-steps: the self-hosting source ~528.5M (MIR interp, under
2% over 4e-2) / ~385.9M (tree), analyze.rs ~29.9M / ~30.9M
(unchanged — the analyses never run on it). The stage4 suite is
green in both modes (28 tests; quick default, STAGE4_FULL=1 for
the 3,003 s full run on this 2-core container); the milestone
suite 6 tests, 307 s.

## [Unreleased] — Stage 4, slice 4e-2 (part 1): the MIR ownership analyses, self-hosted

compiler/miran.ir (the first two analyses of crates/ir-mir's
analysis.rs) runs definite initialization (IR0390) and partial moves
(the MIR half of IR0384) over mir.ir's arena: the intersection-meet
dataflow with unreachable-block skips, entry re-intersection, params
exemption and the per-statement first-read break; the per-block
straight-line moved-field sets with SPEC 3.2's copy-typed leaves,
the feeds_projection chain rule, SetField re-initialization and
emit_partial's sorted field list, per-field move-site labels and
help. Both differential drivers (check-driver, mir-driver) run the
analyses behind the CLI's clean-front-end gate and append their
diagnostics in emission order; the MIR text still prints before the
error gate. mir.ir's lower_program now returns the whole lowering
context (it consumes an/p — the analyses and Stage 5 read lc.m and
lc.an.t back off it; passing the raw analyzer record afterwards is a
use-after-move only the NATIVE RUNTIME's move check catches, exit
101). irc's handover set shrinks to IR0382 + IR0384's HIR half
(split by message: "was already moved" is 4f, "is missing" is
4e-2's and now matched against the front end) + IR0502/IR0503
(4e-3) + the never-emitted IR0510, with a phantom rule: front-end
IR0390/IR0384-MIR blocks trailing an UNCLEAN Rust front end are
dropped (Rust never lowered, so nothing observable contradicts them
— e.g. a double drop(f): Rust stops at the 4f moveck, the front end
lowers and flags the second drop as uninitialized). The harness filter keeps
IR0390 + MIR-IR0384 in full (IR0384 split by message; what remains
filtered: IR0382 + IR0384-HIR — 4f's moveck — IR0502/IR0503 — 4e-3 —
and never-emitted IR0510), with the phantom rule: when the oracle's
front end was unclean it never lowered, so both sides drop the two
codes (the .ir side, lacking the moveck, may lower anyway and emit
diagnostics the real pipeline never reaches). stage4.rs gains the
31-case 4e-2 battery (per-case must/must-not assertions — a vacuous
case fails before the comparison), a corpus counter pinning the
IR0384 split on the real UI files (2 MIR + 1 HIR blocks) plus the
phantom-case count, and a mutation check over five tampered-stderr
shapes plus the phantom rule's blind spot. Verified: the whole probe
corpus, the UI corpus, examples, modules, fuzz and the compiler's
own sources byte-identical on stdout, stderr and exit code — small
inputs on all three tiers, big ones native-only. Measured: miran.ir
is 993 lines (+44% over the plan's pro-rata 690 for two of the four
analyses — inside the 50% rule); the self-check grows 24.32 s →
25.9 s native (+6.5%, the graph now includes miran.ir checking
itself); mir-driver on the self-source 25.1 s native, ~528M
MIR-interpreter steps; parser.ir (clean mid-size) 7.34 s native,
~40M/~80M steps (MIR/tree interpreters); the stage4 suite 26 tests
in 666 s, the milestone suite 97 s.

## [Unreleased] — Stage 4, slice 4e-1: the MIR lowering + --emit=mir printer, self-hosted

compiler/mir.ir (2,727 lines) is complete for this slice: the HIR→MIR
CFG builder with drop elaboration and the param-mode scan, the MIR
arena, and printer.rs's print_program ported byte-exactly — mir.ir
now lowers itself (38.9k MIR lines through the self-hosted front
end). mir-driver.ir (tests/selfhost) is the differential driver, and
stage4.rs gains six tests: the UI corpus + examples on all three
tiers, a 15-case battery (every statement/callee kind, Rust Debug's
float and str boundary shapes, temp numbering, globals, loops,
move-vs-copy, function values), the 11 compiler sources + the driver
native-only, grammar-soup and byte-mutation fuzz (120 cases), and a
mutation check on the harness itself. The comparison skips the MIR
text only when the oracle's sole errors are the handed-over 4e/4f
codes (it refuses to lower; the .ir front end cannot see them and
must). First-run testing fixed the dead-session draft: duplicate
params, builder/context field confusion, a shadowed context in the
loop lowerers, the missing printer, cur_start/fn_body/fid row
conventions, per-function slot ids, the TABLE_POS mode-scan crash,
string-array reads through the int helper (native-boxed strings),
the usize::MAX callee sentinel, NUL escaping, and a rebuilt
exponential branch for Rust Debug's shortest-round-trip scientific
floats (|x| >= 1e16 searches k=1..17 rounded digits over tostring's
exact expansion; 0 < |x| < 1e-4 normalizes Display's shortest digits
directly). Two structural lessons pinned in SELFHOST_NOTES: module-
level locals share one namespace when inlined (mir.ir's `local A`
collided with the ast alias — renamed KA), and the MIR partial-move
check is straight-line per block (bare field reads move, projections
never, marks stop at block boundaries). ty.ir's readers are 0-safe
(id 0 = Ty::Unknown); stdfn.ir gains const_value/full_name for the
math.pi and Callee::Std paths. Slice 4e-2 (the four MIR analyses)
stays Rust-side per the milestone handover.

## [Unreleased] — Stage 4, STEP 2: profiling and cleanup (1.73x self-check)

Four accidental quadratics found by profiling the self-hosted
analyzer on its own source (24.23 s native) and fixed with
byte-identical output everywhere (all harnesses green on all three
tiers; 231 tests): (1) the runtime string ops re-decoded the WHOLE
string per call — string.sub/byte, #s and s[i] collected a fresh
Vec<char> (and the native path cloned the string first), making the
lexer's per-token slice O(file); strings now carry a lazily-built
code-point index (native IrStr) with O(1) #s/s[i] and O(len) sub,
stdexec walks iterators instead of collecting, and irrt_std
pre-dispatches the four indexed ops through the index (falling back
to the generic path for any unrecognized argument shape, so error
messages cannot diverge between tiers) — the lexer is now linear
(~390-470 KB/s flat, was degrading to 30 KB/s). (2) begin_function
copied the entire top scope per function per round (the literal
top_scope.clone() port, x4 passes — 600 empty functions cost 7.1 s);
the clone is now virtual: frame 1 is the tail region and
lookup/all_names merge the sorted top run in on read, tail-first
(the tail row is exactly the clone's overwrite row). (3) declare's
position scan, lookup and lookup_global scanned the sorted scope
rows linearly — now binary search (sc_find/sc_lower_bound; bare
`local` chains scaled x4.3 per doubling, now ~x2.2). (4) hoisting
scanned the unsorted collected rows per name and insertion-sorted
them at finalize — now a sorted int index during collection and an
O(k) permutation at finalize. Also diag.ir's render_all
accumulates parts + table.concat instead of whole-output string
concat per diagnostic. Self-check: 24.23 -> 13.98 s native (1.73x);
analyze.rs probe input 3.03 -> 1.67 s; interpreter steps on the
probe shapes drop 17-65% (clean-dense-100 tree 11.84M -> 8.89M;
mainA-500 tree 8.22M -> 3.21M). Residual, documented not fixed:
declare's tail shift (flat-array insert; bites only
thousands-strong single scopes), closest()/all_names per IR0101
(Rust-parity shape), and --release Cranelift builds being slower
than debug on this workload.

## [Unreleased] — Stage 4, the front-end milestone: `irc check`

The decision gate (docs/STAGE4_GATE.md) resolved: the front-end
milestone is banked first. New `irc` binary (crates/ir-driver/src/
irc.rs, std-only, opt-in — the Rust `ir` stays the default
everywhere): `irc check FILE` runs the self-hosted front end (lexer,
parser, module expansion, the 4a–4d analysis — the natively built
tests/selfhost/check-driver.ir) and merges in the MIR-level analyses
(IR0382/IR0384/IR0390/IR0502/IR0503/IR0510 — exactly the stage4
harness's filter set) from the Rust `ir` binary, producing output
byte-identical to `ir check`: the wrapper takes 4e/4f blocks from
Rust and requires every other block to match the .ir front end's
next block byte-for-byte, recomputing the summary line; any
mismatch (altered/dropped/extra/self-inconsistent) is a loud
`irc: internal error` + exit 2, never a silently-wrong merge.
`--emit=resolve-stable|types-stable` pass through from the .ir side.
IRC_FRONTEND_TIER=tree|mir runs the front end through the
interpreters inside the same wrapper (no shell-script glue), so the
milestone differential drives all three tiers through one CLI.
tests/stage4_milestone.rs: a 10-case battery × 3 tiers × both emits
(every merge shape, including a delegated-only case that asserts the
handover itself: front end exits 0, irc exits 1 with the IR0382),
the whole UI corpus + examples (native always, interpreter tiers for
small inputs), the module trees on all three tiers, the analyzer's
own source through the wrapper (native-only, ~24 s, the same
>14k-RES-rows non-vacuity assertion), CLI edges (unreadable file
byte-identical, unsupported options exit 2), and mutation checks
(merge-level unit tests in irc.rs + end-to-end stub front ends).
Corpus non-vacuity: IR0382/IR0384/IR0502/IR0503 each asserted
present in the merged stderr. IR0390 and IR0510 are delegated but
not currently reachable through `ir check` (verified: every IR0390
shape is blocked by an earlier front-end error that gates the MIR
pass; IR0510 is registered, never emitted) — both sides agree on
them vacuously today, and the delegation keeps them correct when 4e
changes that. Tag: `selfhost-frontend-milestone`. Docs: build/run
recipe + the merge's correctness argument in SELFHOST_NOTES.md.

## [Unreleased] — Stage 4, slice 4d: the self-hosted stdlib call validation

Slice 4d ports stdlib call validation (the plan's docs/
STAGE4_PLAN.md): every dotted (`string.upper(s)`) and method-sugar
(`s:upper()`, `xs:append(v)`) std call is now arity- and
parameter-checked exactly like the Rust analyzer's check_std_args —
min/max arity (want is min when too few, max when too many, no
ceiling for the variadic format/char/byte/min/max), per-argument
parameter shapes (Unknown passes everything; only the optional-int
slot admits Opt/nil; parameters past the declared shapes are never
checked), and the mutating-table temporary check
("`table.sort` needs a variable to modify"). The two builtin misuse
shapes land too: IR0383 copy-of-copy (with the analyzer's only
`.suggest()`, "remove the `copy(...)`", carried by a new per-diag
suggestion slot and rendered after the helps) and the IR0304
ipairs/pairs misuse. The 4d std-shape carve-out is DELETED from the
harness: after this slice the differential compares both dumps in
full plus the full rendered stderr and exit code for everything
except the documented 4e/4f codes (IR0382/IR0384 the moveck pass,
IR0390/IR0502/IR0503 the MIR analyses). The stdfn tables — arity
triple, parameter shapes, Param::show, the mutating set — are pinned
against Rust's StdFn with exhaustive matches, and carry Rust's quirks
verbatim (sin/cos/tan declare two Num shapes at arity 1; math.random
takes 1 or 2; string.byte's min is 1 with no ceiling). The Rust
analyzer remains the default everywhere.

### Fixed (harness)
- **The self-check never expanded the analyzer's module graph.**
  diff_analyzer_on_itself wrote its input to the scratch root, where
  the analyzer source's `require("./parser")` & co. could not
  resolve: both sides failed the same IR0102 and stayed
  byte-identical, so the test passed while comparing only the single
  file (~7.8k res rows) instead of the whole graph the doc comment
  claimed. The input now lives at `compiler/selfcheck-case.ir` so the
  requires expand (~16k res rows, ~25k ty rows), with a row-count
  assertion pinning the graph's presence. This also corrects the
  record: the 4b/4c notes' "4.9 s"/"5.6 s" self-check times were
  single-file measurements; the full-graph run was already ~23 s at
  4c and is ~24.4 s now.

### Added (4d)
- **compiler/stdfn.ir** grows the call-validation tables — STD_ARITY/
  STD_MIN/STD_MAX (-1 for Rust's usize::MAX), the parameter-shape
  strings (s/i/o/n/a/y per declared parameter), Param::show, and the
  mutating set — with accessors, all pinned by the extended
  stage4-tables driver against `StdFn::arity/min_arity/max_arity/
  params/Param::show` and the mutating `matches!`.
- **compiler/analyze.ir** grows std_check_args (the shared arity +
  parameter-shape + temporary check; a method-sugar receiver is
  argument 1 of the same total shape), std_param_accepts
  (Param::accepts over the type arena), the per-diag suggestion slot
  (attach_suggest + diag.suggest, IR0383's "remove the `copy(...)`"
  rendered after the helps like Rust), and the IR0304 ipairs misuse
  diagnostic.
- **A 77-case 4d battery** (three tiers each): a generated half
  walking StdFn::ALL — per function, the min-arity call, the
  full-shape call, one-past-the-shapes extras, min-1/max+1 arity
  errors, and a wrong-typed argument in every non-Any slot — plus a
  hand-written half for sugar receivers as argument 1, the append
  alias, temporary receivers, Opt/nil against non-optional slots,
  narrowed optional receivers, io/os end to end, results fed into
  further expressions, the IR0383 family (Unknown and Opt included),
  ipairs misuse, and namespace misuse. The mutation check grows a 4d
  section (param shape renamed, suggestion line dropped, copy plural
  dropped, IR0383 block dropped, one-byte input flip).

## Stage 4, slice 4c: the self-hosted flow narrowing

Slice 4c ports flow narrowing (SPEC §2.5, the plan's docs/
STAGE4_PLAN.md): the narrow-frame machinery in compiler/analyze.ir —
cond-derived if-arm-0 and else-arm frames, rest-of-block frames after
early-exit guards (return, break, continue, a trailing return value,
or a call resolving to Std os.exit), ipairs value-variable frames, and
the clear-on-assign / clear-on-redeclare invalidation. The 4a/4b
differential harness's narrowing-region filter is DELETED: both dumps
and the filtered stderr are now compared in full for everything
implemented (4a, 4b, 4c), narrowing inputs included — the self-check
(the .ir analyzer on its own 4,060-line source, which narrows) and the
106 KB big file both byte-identical. No dump extension was needed:
narrowing is visible through the existing TY rows of narrowed uses
(pinned by four new dump.rs goldens). The one remaining carve-out is
the slice-4d std shapes (std parameter/arity IR0303s, the IR0304
ipairs misuse), documented in the harness. The Rust analyzer remains
the default everywhere.

### Fixed (Rust side)
- **Arm-nested `local function` ICE.** A `local function` declared
  inside a block (an if arm) is not hoisted, so the final analysis
  rounds' globals truncation dropped its round-1 global row; the
  re-declare path's fallback then produced `Global(globals.len())` —
  one past the end — and the call site's `globals[idx]` panicked
  (exit 101, no diagnostic; four-line repro). Found by the slice-4c
  battery (`local-fn-in-arm-boundary`). The fix re-declares the
  binding as a fresh global row carrying the function type, the same
  fresh-row push the local path already did; the .ir port mirrors the
  fixed path. Regression tests cover the clean shape (every Global
  resolution in range), the empty-scope shape (the body's outer names
  are undefined — IR0101), and the function-nested shape.

### Added (4c)
- **The narrow-frame machinery in compiler/analyze.ir** — one frame
  stack, two frame kinds, Rust's exact push/pop points: scope frames
  (arm 0's direct `x ~= nil` condition — either operand side, one
  `not` unwrap; the else arm on the INVERSE of the FIRST condition;
  ipairs value variables narrowing to the element type when concrete)
  and rest-of-block frames (check_block pushes after an early-exit
  guard whose arm 0 cannot fall through; the frame covers the block's
  trailing return values and pops at block end). narrow_from_cond
  takes only plain-VAR-vs-nil-literal conditions on Opt-declared
  slots, one variable each; `x == nil` narrows the else arm and the
  guard's rest-of-block. Invalidation clears every frame on
  assignment and on top-level `local` re-binding a used global slot
  (the local-function binding never clears). The early-exit test
  reads the callee's resolution row — only Std os.exit counts, so a
  user record field named `exit` (IR0304) and a local function named
  `exit` are ordinary calls. Frames are parallel-array records
  (kd/row/ty): .ir tables are dense 1-based arrays, so a keyed map
  would need pre-growth writes.
- **Narrowing visibility pinned in the oracle** — four dump.rs goldens
  documenting that the existing types-stable dump needs no extension:
  a narrowed use's TY row shows the inner type while the slot's
  GLOBAL/LOC row keeps the declared optional type (arms, else arms,
  the condition's own use left un-narrowed, the rest-of-block frame
  covering the trailing return value, the user-`exit` non-exit, the
  ipairs `int??` slot).
- **The 4c battery and the narrowing mutation check** — 48 cases:
  every narrowing shape that works (arms, else arms, every early-exit
  kind, nested frames, guards inside arms, chained guards, ipairs
  with int/int?/unknown elements, narrowing inside module-level and
  local functions, narrowed args propagating into Unknown params, a
  narrowed string? receiver taking method sugar, an Opt record from
  indexing) and every shape that must not narrow (or/and chains,
  elseif arms, while/repeat bodies, fields and index expressions,
  non-Opt slots, calls between guard and use, function boundaries,
  user `exit` fields, the inverse guard) — the suppressed IR0604s
  pinned as tightly as the kept ones. The mutation check tampers with
  exactly the rows narrowing produces (un-narrowing the narrowed TY
  row, narrowing the declared slot row, inventing the suppressed
  IR0604) and flips a guard's sense end-to-end.

### Performance (this container, 106 KB analyze.rs through the whole
.ir check pipeline)
- native 3.00 s (best of 5; 4b was 2.98 s); tree 12.8 s / ~29.7M
  steps (+5% over 4b); MIR 3.9 s / ~28.0M steps; ~661 call frames.
- Measured ~380 new .ir lines vs the plan's ~500 estimate (-24%,
  inside the 50% threshold): the slice reused the scope machinery,
  the res table, and the dump paths.

## [Unreleased] — Stage 4, slice 4b: the self-hosted type inference

Slice 4b ports the type system and inference (the plan's docs/
STAGE4_PLAN.md): the Ty algebra as compiler/ty.ir, the typing walk and
the multi-round fixpoint in compiler/analyze.ir, every 4b diagnostic
byte-identical, and `ir check --emit=types-stable` — the stable
type-tables dump — as the second oracle. The differential now compares
BOTH dumps in full (the 4a-era method-sugar row filter is gone: the
.ir analyzer infers receiver types itself) on all three tiers, with
two documented carve-outs for later slices: slice-4d std validation
shapes (std parameter/arity IR0303s, the IR0304 ipairs misuse) and
slice-4c narrowing regions (nil-compare if arms, early-exit guards,
ipairs bodies), where type-dependent rows and blocks are dropped from
BOTH sides until those slices land. The Rust analyzer remains the
default everywhere.

### Fixed (Rust side)
- **Cross-function parameter leak.** `analyze_fn_body` cloned the
  current `scopes[0]` instead of the hoisted top-scope snapshot, so
  each function's analysis left its parameters in `scopes[0]` and
  every later function saw them — shadowing same-named globals. With
  module expansion the blast radius was the whole requiring chunk: a
  module function's parameter names could capture references to the
  chunk's own globals inside function bodies, silently misresolving
  them (surfaced by the ty.ir golden driver: `local xs` resolved to a
  module function's `xs` parameter slot). Fixed by cloning
  `Cx::top_scope`, as the code's own comment always intended;
  parameters are locals of their own function (SPEC §2). Three
  regression tests; the whole UI corpus and the differential
  snapshots are unchanged (the corpus never hits the shape).

### Added (4b)
- **`ir check FILE --emit=types-stable`** — the stable type-tables
  dump (dump.rs, docs/USAGE.md): `TY FILE LO HI T` rows (the type
  table, Ty::show text, records name-sorted, `T?`/`T[]` wrapping)
  sorted by span key; the resolutions section verbatim; `FUNC` rows
  with the inferred return type; `LOC`/`GLOBAL` rows with slot types.
  Six unit goldens, including call-site param propagation, colon
  method sugar's std row, and the IR0305 slot-keeps-the-annotation
  behavior.
- **`compiler/ty.ir`** — the type arena: kinds 1-11 pinned to the
  Rust `Ty` enum by an exhaustive match (singletons as rows 1-6,
  Opt/Array/Func payloads, Enum names, records as NAME-SORTED field
  chains — Rust's BTreeMap iteration order, which Ty::show and the
  diagnostics text depend on — with BTreeMap-overwrite duplicate
  inserts); ty_eq (derived PartialEq, no Unknown wildcard), ty_unify
  arm-for-arm (eq_kind's Unknown rule, the T-and-T? arm), ty_show,
  ty_is_copy, and the binop/unop result rules. A 25-type golden
  battery (ty-driver.ir) runs on all three tiers against lines
  COMPUTED from ir_hir::Ty.
- **The 4b analyzer surface in compiler/analyze.ir** — the type table
  (span-keyed, bucket-indexed); expression and statement typing;
  call typing (user calls with per-argument unification and the
  first-use secondary, builtins incl. the tonumber int?/float?
  refinement, dotted std calls, colon method sugar with the append->
  insert alias and one Opt unwrap, user-namespace methods with the
  receiver-shape check, math.pi/e); the multi-round fixpoint with
  Rust's exact structure (round 1, propagate, C0, propagate, discard,
  truncate, final rounds); local_fn_decls span-keyed; collect_ret_ty
  (block-trailing rets and if/loop arms only — the mid-block return
  quirk); assignment type-flow and IR0306 record-shape reassigns;
  IR0001/IR0301/IR0302/IR0303/IR0304/IR0305/IR0306/IR0410/IR0440/
  IR0604-static, byte-identical (codes, messages, spans, labels,
  helps, notes, ordering).
- **`compiler/stdfn.ir` grows the STD_RET return-type table** — one
  row per StdFn discriminant in Ty::show vocabulary, pinned against
  `StdFn::ret_ty().show()` (the pin caught `string.split` on its
  first run).
- **The 4b differential** (stage4.rs, 15 tests) — both dumps on all
  three tiers over the whole corpus (UI tree, examples, modules, 120
  fuzz cases, 36+74-case batteries, mutation checks over both dumps);
  the big file natively (both dumps + full stderr byte-identical,
  1,014 TY rows); and the SELF-CHECK: the .ir analyzer on its own
  3,713-line source (7014 res rows, 11631 ty rows) byte-identical on
  the native tier.

### Performance (this container)
- The 106 KB analyze.rs through the whole .ir check pipeline:
  **native 2.98 s** (lex+parse was 1.14 s — the typing passes add
  ~1.8 s); tree interpreter 12.7 s / ~28.2M steps; MIR 3.8 s /
  ~27.2M steps; ~730 call frames deep (explicit budgets, as at
  Stage 3). The interpreters now run the big file byte-identically
  with those budgets; the harness keeps it native-only for runtime.
- 2,519 new .ir lines vs the plan's ~2,400 estimate (ty.ir 547,
  analyze.ir +1,930, stdfn.ir +42) — 5% over, inside the 50%
  report threshold.

## [Unreleased] — Stage 4, slice 4a: the self-hosted name resolution

Stage 4 ports the HIR analysis to Iridium itself, slice by slice (the
plan and its risk notes are docs/STAGE4_PLAN.md; each slice stops for
approval). Slice 4a is the name resolution: compiler/analyze.ir (the
analyzer's data layer and the checking walk that produces IR0101,
IR0008, IR0009 and the resolution table), compiler/modules.ir (require
expansion: IR0102, renaming, memoization, cycles, grafting), and
compiler/stdfn.ir (the std name table), with `ir check
--emit=resolve-stable` — the stable resolution dump — as the oracle
and a three-tier differential harness holding the port byte-for-byte
against it. The Rust analyzer remains the default everywhere; the .ir
analysis runs only behind the harness and the self-host drivers.

### Added (Stage 4a)
- **`ir check FILE --emit=resolve-stable`** — the stable resolution
  dump (crates/ir-hir/src/dump.rs, specified in docs/USAGE.md): one
  `RES FILE LO HI SHAPE` row per resolution, sorted by span key, with
  shapes `global N` / `local F N` / `builtin NAME` / `fn F` /
  `ns NS.METHOD` / `std FULL` / `error`; then the function table with
  whole local tables (index, span, param flag, name), globals,
  namespaces (sorted), and enums. Printed even when the analysis
  found errors. Five unit goldens pin the format, including the
  top-level-function `fn F` encoding and the method `self` parameter's
  BASE-name span.
- **`compiler/analyze.ir`** — the 4a analyzer: hoisting (top-level
  functions as encoded fn references, type declarations, top-level
  local and assignment-target globals — Lua-shape), scope frames, the
  span-keyed bucket resolution table, the checking walk, and
  closest()/edit-distance suggestions. ONE analysis round — Rust's
  propagation rounds only matter for types, and every resolution row
  and local index is identical to a single final-round walk.
- **`compiler/modules.ir`** — the require-expansion port: per-module
  parse records, nested expansion, export collection and sorting, the
  `mod<n>_` rename pass, arena grafting into the root record (file
  ids carried in the parser arena's new nfiles array), in-place
  require-call-to-table rewriting with synthesized past-end spans,
  memoization by canonical path, cycle detection, and Rust's
  partial-expansion-on-error behavior.
- **`compiler/stdfn.ir`** — the 45-row std function name table
  (StdFn::ALL discriminant order), pinned by an exhaustive match.
- **Parser arena extension** — `nfiles` (node id -> file id), set by
  new_node, so one arena can hold spans from several files once
  modules graft; plus `set_kind`/`set_file` accessors and
  span.smap_nbytes. No dump changes; the Stage 3 differential still
  passes byte-identical.
- **`tests/selfhost/check-driver.ir`** — the .ir check driver:
  lex, parse, module expansion (clean front ends only), 4a analysis,
  the resolve dump on stdout, diagnostics (lex, parse, module,
  analysis — the CLI's order) on stderr, exit codes like `ir check`.
- **`crates/ir-driver/tests/stage4.rs`** — the differential: pattern
  probes (bucket table, sorted frames) on three tiers; the Res/
  Builtin/StdFn table pins; the whole UI corpus (modules included,
  with their data trees), the examples (modules included), a 36-case
  4a battery, a 13-case modules battery, 120 fuzz cases, the repo's
  biggest source file natively with explicit budgets, and mutation
  checks proving a single diverging row, suggestion, summary count or
  dropped diagnostic fails the diff. The 4a comparison surface is
  precise: the dump modulo method-sugar `std` rows (the only
  type-dependent resolution — slice 4b's), stderr modulo non-4a codes
  with a recomputed summary line, exit code modulo non-4a errors.

### Fixed (Stage 4a)
- None in the Rust compiler this slice — the differential and the
  batteries found only .ir-side issues (a hand-count error in the
  stdfn table, the local-index interleaving, the params-into-top-scope
  order, the cycle propagation), each caught before commit.

### Notable
- The check-driver on `compiler/analyze.ir` — the .ir analyzer
  analyzing its own source, module graph included — is byte-identical
  to the Rust oracle.
- Native full pipeline on the repo's biggest source file: 1.13 s
  (Rust oracle 0.021 s). .ir-sized inputs on the interpreters need
  explicit step budgets (~8M+ steps even mid-sized; ~40-60M for the
  analyzer's own source).
- Documented divergence: a module that fails to LOAD hardcodes the
  ENOENT message (io.read_file returns only nil, no errno); other
  load failures would render the same string.

## [Unreleased] — Stage 3: the self-hosted parser

Stage 3 ports crates/ir-parser to Iridium itself: `compiler/ast.ir`
(the arena vocabulary) and `compiler/parser.ir` (recursive descent +
Pratt expressions, statement-level error recovery, the same
diagnostics with the same codes/messages/spans, never panics),
with `ir parse` — the stable AST dump — as the oracle, and a
three-tier differential harness holding the port byte-for-byte
against it.

### Added (Stage 3)
- **`ir parse FILE`** — the stable AST dump: one line per node,
  pre-order, two-space indentation, kind names (46 kinds: every Rust
  AST enum variant plus the structs and tuple helpers, with
  `Stmt::Expr` -> `ExprStmt` and the trailing `RetStmt` struct
  disambiguated from `Stmt::Return`), byte-offset spans, payloads
  (Bool/Int/Float/Str/Name/operator variant names), one count per
  list on the parent line, and a `-` placeholder line for every
  absent optional child. Spanless Rust helpers print documented
  derivations. Lexical and parse diagnostics render to stderr
  through the standard renderer; exit 1 on errors. Specified in
  ir-parser's `dump` module and docs/USAGE.md.
- **`compiler/ast.ir`** — 46 node kinds + the BinOp/UnOp tables with
  dump names, pinned to the Rust AST by an exhaustive match in
  stage3.rs (a new variant fails the test compile); the slot layout
  each kind uses in the arena is documented in the module header.
- **`compiler/parser.ir`** — the self-hosted port. The AST is an
  arena of 12 parallel primitive arrays inside one parser record
  (the span.ir/lexer.ir pattern; lists are sibling chains); the
  token stream comes from compiler/lexer.ir through a memoized
  require; every Rust Option is a 0-or-id and every `?` an explicit
  check; span joins are span.span_to's min/max; 1-based indices,
  bump clamped at Eof. stable_lines walks the arena into the `ir
  parse` dump; make_diags materializes lexical-then-parse
  diagnostics for compiler/diag.ir.
- **`tests/selfhost/parse-driver.ir`** — the .ir dump driver
  (`parse-driver FILE [quiet]`), mirroring `ir parse` byte for byte.
- **`crates/ir-driver/tests/stage3.rs`** — the differential: the
  46-kind pin + golden table run, two compiler-bug regressions (see
  Fixed), the whole UI tree (63 files), the examples, a 36-case
  parse-error battery (every IR0xxx the parser emits, recovery, the
  32-error budget, soft keywords), a 14-case deep-nesting battery
  (300 parens, 400 unary ops, right-assoc chains, nested
  blocks/functions/tables, 500-element lists), the fuzz corpus (60
  grammar-soup + 60 byte-mutations, Stage 3 seeds), the repo's
  biggest source file (25,500 tokens, 697 diags, 2,904 AST nodes)
  with explicit step/depth budgets, and a mutation check proving the
  comparison has no single-node blind spot.
- **`docs/SELFHOST_NOTES.md`** — the fresh-session briefing: stage
  plan and status, harness commands, the working .ir patterns and
  language limitations, and the performance tables (kept updated at
  every commit unit).

### Fixed (Stage 3 prerequisites, found by the port)
- **Declared parameter annotations are real types.** Top-level
  `function` declarations (and namespace methods) registered every
  parameter as Unknown, ignoring `id: int` — while local functions
  already resolved annotations. Parameter types depended entirely on
  call-site propagation, which runs before callee return types are
  known; passing a call result as an index argument
  (`set_a(p, new_node(p), v)` — the arena pattern) left the
  parameter Unknown and the indexed write failed with IR0303.
  Annotations are now resolved at hoisting for every function shape.
- **Labels on the same source line share it.** compiler/diag.ir
  printed the source line once per label; IR0010 (duplicate
  parameter, primary + secondary on one line — the first real
  producer) rendered the line twice. Now grouped by line like the
  Rust renderer, markers in declaration order.
- **The native tier's call-depth budget is configurable.** Native
  binaries enforced the interpreters' default 512 call depth as a
  compiled-in constant with no knob; the self-hosted parser needs
  ~670 levels on the repo's biggest source file. ir-rt now reads
  `IRR_MAX_DEPTH` (default 512, unchanged); interpreters keep
  `--max-depth`.

### Performance (Stage 3, measured on this container)
`analyze.rs` (106 KB, 25,500 tokens, 697 diags, 2,904 AST nodes),
native tier best of 5: `ir parse` 8.3 ms; .ir lexer alone 1,015 ms;
lexer+parser 1,421 ms (**parser alone ≈ 405 ms**); with the AST dump
1,854 ms; driver build 877 ms. Interpreters (debug): tree 35.1 s /
~8.2M steps, MIR 21.4 s / ~10.2M steps — past the 5M default step
budget, hence the explicit budgets in the harness. Mid-sized file
(compiler/lexer.ir, 1,276 lines): tree 7.9 s / ~2.08M steps, MIR
3.2 s / ~2.75M steps, native full pipeline 293 ms. Parse depth on
the big file is ~670 levels (three tiers need a depth budget past
the 512 default).

## [Unreleased] — Stage 2: the self-hosted lexer (+ Stage 1 / 1.5 below)

Stage 2 ports crates/ir-lexer to Iridium itself: `compiler/lexer.ir`
produces the same token stream, the same byte-offset spans, the same
Newline collapsing and the same never-panic recovery as the Rust
lexer, and a three-tier differential harness holds it byte-for-byte
against `ir lex` — the new stable token dump — over the whole UI
corpus, the examples, a boundary battery and the fuzz corpus.

### Added (Stage 2)
- **`ir lex FILE`** — the stable token dump: one line per token,
  `KIND LO HI [VALUE]`, kinds as Rust `Tok` variant names, byte
  offsets, payloads only on Int/Float/Str/Ident; lexical diagnostics
  render to stderr through the standard renderer, exit 1 on errors.
  The format is specified in ir-lexer's `dump` module and
  docs/USAGE.md (`--emit=tokens` keeps printing Rust `Debug` for
  interactive use).
- **`compiler/lexer.ir`** — the self-hosted port. One
  `string.codepoints` per file; byte offsets through a per-code-point
  UTF-8 length table (span.cp_len), so every span matches the Rust
  lexer and the renderer. Rust's byte-view recovery quirks are
  reproduced exactly: a non-ASCII character in an unexpected position
  is one diagnostic per UTF-8 byte; a non-ASCII escape character
  reports its first UTF-8 byte as a Latin-1 code point with the
  remaining bytes becoming U+FFFD in the value. Numbers parse with
  from_str_radix's overflow rule (hand-rolled) and Rust's f64
  FromStr (tonumber); the `0x` / `12.` / `1..2` / `1e` recovery paths
  quirk for quirk.
- **`tests/selfhost/lex-driver.ir`** — the .ir dump driver: reads the
  path from `os.args`, prints the same dump, renders diagnostics
  through `compiler/diag.ir`, `os.exit`s past the exit-time leak
  report.
- **`crates/ir-driver/tests/stage2.rs`** — the differential harness:
  221 corpus cases (63 UI files, 11 examples, 26 boundary cases, 60
  grammar-soup programs, 60 byte-mutations — the same generators
  fuzz_smoke uses, moved to `tests/common`) plus the repo's biggest
  source file, each run through `ir lex` and the .ir lexer on the
  tree, MIR and native tiers; stdout, stderr and exit code
  byte-identical. A mutation check proves the harness catches a
  renamed kind, an off-by-one span, a changed payload, a dropped or
  duplicated line, and a one-byte input change.

### Fixed (Stage 2 prerequisites, found by the differential)
- **The chunk-global store is one storage on every tier.** A function
  writing a chunk global was invisible to the main chunk and to every
  other function on the MIR and native tiers (they printed 0 where
  the tree printed 3); moving a global inside a function poisoned
  main's frame slot but not the store (MIR/native kept running where
  the tree panicked IR0382), and the native `Move(Global)` path took
  a borrowed ref without cloning, unbalancing refcounts. The main
  chunk now executes (and the native backend compiles) from an
  execution view whose global slots are rewritten to `Place::Global`
  — the analyses keep the un-rewritten lowering, so no diagnostic
  changes. `Place::Global` renders as `g0, g1, ...` in MIR dumps
  (it used to borrow the current function's slot names, which was
  actively misleading).
- **Nested `and`/`or` chains miscompiled on MIR/native.** The Bin
  lowering eagerly lowered both operands before dispatching to the
  short-circuit lowering (which lowered them again), and
  short_circuit re-sealed a stale block afterwards — nested chains
  scrambled the CFG (statements lost, joins keeping self-loop
  placeholder terminators). Every and/or in the corpus was flat,
  which is why nothing caught it before.
- **Rendering diagnostics for spans inside multi-byte characters
  panicked.** `local café = 1` ICE'd `ir check`/`ir run`/`ir lex`
  (exit 101): the lexer's per-byte recovery spans can point
  mid-character, and ir-span's `line_col` sliced at the offset.
  It now walks code points, counting the character containing the
  byte — the behavior its own doc claimed, and the walk
  `compiler/span.ir` always had.

### Performance (Stage 2, measured on this container)
On the repo's biggest source file (`crates/ir-hir/src/analyze.rs`,
106 KB / 2,620 lines → 25,500 tokens, 697 diagnostics), best of 5:

| tier | time | steps |
|---|---|---|
| `ir lex` (Rust oracle) | 0.03 s | — |
| .ir lexer, tree interpreter | 28.56 s | ~4.66M (93% of the 5M default) |
| .ir lexer, MIR interpreter | 28.53 s | ~4.98M (99.6% of the default) |
| .ir lexer, native build | 1.35 s | — (no counter; build 3.36 s) |

The 5M default step budget is NOT safe headroom at this file size —
the MIR tier sits at 99.6% of it — so the big-file differential test
passes `--max-steps` explicitly. Call depth is single-digit (the
lexer's deepest recursion is four frames), far inside the 512
default.

## [Stage 1] — self-hosted foundation + Stage 1.5 hardening

Stage 1 ports the compiler's leaf crates to Iridium itself, one
commit per file: the language can now express its own source maps,
diagnostics and token tables, and golden tests hold the ports
byte-for-byte against the Rust implementation on all three tiers.
It builds on the Stage 0 entry below (the bootstrap stdlib surface).

### Added (Stage 1)
- **`compiler/span.ir`** — self-hosted port of crates/ir-span: source
  map, line/column computation over UTF-8 (CRLF, tabs, 1-4 byte
  characters, no trailing newline), line text, span algebra.
- **`compiler/diag.ir`** — self-hosted port of crates/ir-diag:
  the full diagnostic code table, builders (labels, secondaries,
  children, notes, helps, suggestions) and the rustc-shaped terminal
  renderer (colors off), including the summary lines.
- **`compiler/token.ir`** — self-hosted token kind table: kinds as
  integer constants 1..=61 in ir-lexer's `Tok` declaration order,
  with `text()`/`describe()` phrases. A Rust test pins the numbering
  exhaustively against the enum, so adding a variant fails the build
  until both tables are updated.
- **Golden tests** (`crates/ir-driver/tests/stage1.rs`): the
  self-hosted span module must produce the same line/column facts as
  crates/ir-span and the self-hosted renderer the same bytes as
  crates/ir-diag (`ColorMode::Never`), computed live in the test
  process — on the tree, MIR and native tiers.
- `tests/selfhost/` drivers: `stage1-span.ir`, `stage1-diag.ir`
  (requires `compiler/diag` and `compiler/span` directly),
  `stage1-token.ir`.

### Fixed (Stage 1 prerequisites, found by the ports)
- A module's own `require("./sibling")` resolved against the module's
  *file path* instead of its directory (`cannot load module`).
- Analyzer tables keyed spans by `(lo, hi)` without the file id, so
  same-range spans in different files cross-wired resolution and
  types (phantom IR0304/IR0390 in modular programs).
- Reading a chunk global inside a function could false-positive
  IR0390: `Place::Global` roots share the local-slot id space in the
  MIR, and an unwritten global looked like an uninitialized local.
- The module expander's synthesized per-export spans could collide
  with the module's own declarations, writing values into the wrong
  global slots (observed with a 60-global module).

### Language hardening (Stage 1.5)
- **Nil-narrowing after an early-exit guard** (SPEC §2.5): `if x ==
  nil then return end` — also `break`, `continue`, `os.exit` —
  narrows `x` to its inner type for the rest of the block.
  Assigning to or re-declaring the binding drops the narrowing (the
  new value may be nil again); this also closes a latent unsoundness
  in the arm form (`if x ~= nil then x = tonumber(s) ... end`).
- **Value-typed field reads copy** (SPEC §3.2): reading an
  int/float/bool/string field no longer counts as a partial move —
  the record stays usable as a whole (IR0384 now fires only for
  owning fields: records, arrays). Projection chains
  (`r.profile.name`) extract only the leaf. All three tiers already
  cloned on getfield; the static check was the outlier.
- **Modules are memoized per canonical path** (SPEC §9): a module's
  top level runs exactly once per program, at its first require
  site; every later require — same file or diamond dependency —
  observes the same instance (same values, functions, shared
  state). The Stage 1 per-site inlining cross-wired the span-keyed
  tables (its documented limitation); `compiler/diag.ir`'s span
  re-export wrappers are gone, and the modules UI corpus now checks
  `.out` expectations (`ui_runner::ui_modules`).
- **IR0306 `WRONG_RECORD_SHAPE`**: reassigning a record-typed local
  to a record of a different shape (renamed/missing/extra field, or
  a field of a different kind) is a compile error showing both
  shapes; same-shape updates are unaffected.
- Native backend fixes found by the new tests: `not` used a bitwise
  bnot on the unboxed i8 (printing `true` for every operand), `not
  <non-bool const>` crashed the compiler, and boxed `not` called the
  neg runtime.

## [Unreleased] — Stage 0: self-hosting enablement

The Rust runtime and front end gain everything the .ir compiler needs
to bootstrap (Iridium self-hosting, Stage 0). Every new builtin works
identically on all three tiers (tree interpreter, MIR interpreter,
native builds); the differential harnesses pin them together.

### Added
- **`io.read_file(path) -> string?`** — whole-file UTF-8 read; nil on
  any error (missing, permission, directory, not UTF-8). Errors are
  values, not panics.
- **`io.write_file(path, text) -> bool`** — create-or-truncate, UTF-8;
  false on any error.
- **`io.stderr(text) -> nil`** — raw write to standard error, no
  newline appended (the caller owns line breaks).
- **`os.args() -> string[]`** — program arguments: `ir run FILE.ir --
  a b` (native executables read their own `argv[1..]`; the program
  name is excluded).
- **`os.exit(code: int)`** — never returns; flushes output and
  terminates with `code` (no exit-time leak report). Interpreters
  unwind through a new `Outcome::Exit`, so buffered prints survive.
- **`string.codepoints(s) -> int[]`** — Unicode code points, computed
  once (the Stage 2 self-hosted lexer's input view).
- **`return` anywhere in a block** — a non-trailing return is an
  ordinary statement; code after it is dead but still type-checks
  (the SPEC §12 EBNF already allowed it).
- **`ir run --max-steps N --max-depth N`** — configurable interpreter
  budgets (defaults unchanged: 5,000,000 steps / 512 frames; depth
  capped at 100,000). Native code has no step counter.
- Stage 0 acceptance: `tests/selfhost/bootstrap-smoke.ir` exercises
  every capability above on all three tiers
  (`crates/ir-driver/tests/stage0.rs`).

### Changed
- **`tonumber` declared types are now true on every path**: identity
  on numbers (`int -> int?`, `float -> float?`), and strings parse to
  a **float** — `tonumber("42")` is `42.0`, not `42` (was: typed
  `float?` but returned an int at runtime). Integer strings parse
  digit-by-digit (e.g. via `string.codepoints`). This also strengthens
  checking: `local a: int = tonumber("42")` is now a type error.
- `ir fmt` note (pre-existing, unchanged): the Phase 8 formatter is
  lossy (drops annotations/comments, rewrites `+=`); Stage 5 must
  decide whether to upgrade it before porting to .ir.

### Fixed
- **Native runtime could go stale**: `ir build` embeds a prebuilt
  `libir_rt.a` that only rebuilt when `ir-rt`'s own sources changed —
  a stdlib change in `ir-hir` shipped a stale runtime ("unknown std
  function" at runtime). The embedded runtime now rebuilds whenever
  any workspace crate changes.
- **Uncatchable empty loops**: the tree interpreter counted steps per
  statement, so `while true do end` never ticked the budget and hung
  forever. Loops now tick per iteration.
- **IR0390 false positive after early returns** (latent): unreachable
  CFG blocks (code after a mid-block return) poisoned the
  definite-init dataflow's intersection meet; unreachable blocks no
  longer contribute.

## [Unreleased] — editor extension + packaging fixes

### Fixed
- **VS Code extension did nothing after `pacman -S iridium`** (listed, but no
  highlighting/autocomplete). The hook copied a bare folder into
  `~/.vscode/extensions`, which current VS Code does not load. The package now
  ships `/usr/share/iridium/editors/iridium.vsix` and the hook installs it with
  the editor's own CLI (`code`, `code-oss`, `codium`, `vscodium`, `cursor`),
  falling back to a folder copy that is registered in `extensions.json`.
- Completion provider no longer restricted to `file:` documents; added
  `configurationDefaults` so the suggest dropdown opens while typing.
- **Zed showed the extension but never highlighted**: Zed only loads a prebuilt
  `grammars/<name>.wasm` for installed extensions. CI now builds `lua.wasm`
  (`scripts/build-zed-grammar.sh`) into the package, and the hook installs the
  Zed extension (native + Flatpak) only when it is present.
- Extension bumped to 0.5.0.

### Changed
- Website is now <https://iridium-lang.github.io> (package URL, install note,
  extension homepage, docs).
- CI publishes the pacman repo + Arch packages to the
  `iridium-lang/iridium-lang.github.io` repo under `/arch`
  (`Server = https://iridium-lang.github.io/arch/x86_64`). Requires the
  `PAGES_DEPLOY_TOKEN` repository secret.

## [0.4.0] — Phase 8: tooling, NLL borrows, HOF execution

### Added
- **`table.map` / `table.filter` execute on all three tiers** (were
  type-checked only): interpreters call back element-at-a-time; the
  native tier dispatches through a generated `irr_dispatch` trampoline.
  Functions as values (`print(f)`, `local g = f`, map/filter
  callbacks) print `function` and lower to `Const::Func` on MIR.
- **NLL-style borrow checking (IR0503)**: `ipairs`/`pairs` snapshots
  create loans whose region runs from creation to the snapshot's last
  use through the CFG (loops keep the loan live across the body).
  Moving the borrowed value inside the region is a compile error with
  the borrow point and the move site labelled.
- **`ir fmt`**: AST-level formatter (4-space indent, canonical
  spacing, idempotent). `IRR_FMT_CHECK=1` for check-only mode.
  `local function f()` declarations are preserved (not rewritten to
  `local f = function`, which would break name hoisting/recursion).
- **`ir repl`**: line-oriented REPL; state persists across lines
  (whole-program re-check on a growing prelude), bare expressions
  echo their value, errors do not kill the session.
- **Benchmarks**: `benchmarks/` (fib, sieve, strings, map/filter) +
  `scripts/bench.sh` — times all three tiers and cross-checks their
  outputs (mismatch = failure).
- **`ir --help`**: prints the command and option summary.
- **Arch Linux packaging**: `packaging/arch/` builds a deterministic
  `iridium-<version>-<pkgrel>-x86_64.pkg.tar.zst` (PKGBUILD and a
  makepkg-free builder). Release CI publishes it with the Linux and
  Windows archives; the install hook points users at
  <https://iridium-lang.github.io>. `gcc` is only an **optional** dependency
  (needed solely by `ir build` for linking).

### Fixed
- **MIR/native read the wrong slot for chunk globals inside function
  bodies** (Phase 7 limitation #2): `place_for` mapped `Res::Global`
  to `Place::Local`, but slot ids inside a function are its own
  locals — module exports read a neighbouring slot (e.g. `version`
  showing a parameter's value). Globals in function bodies now lower
  to `Place::Global` backed by a runtime global store (MIR: mirrored
  `globals` vec; native: `irrt_galloc/gget/gset` + main-chunk
  publish/mirror). The native tier releases the store before the
  leak report (globals held values are not IR0620 leaks, matching
  the interpreters' drop-at-exit).
- Function values materialized as `nil` on MIR/native (module export
  records showed `greet = nil`).
- `table.map`/`table.filter` arity was 3, should be 2.

### Tests
- 115 total (from 107): modules now in BOTH differential suites
  (tree↔mir, interp↔native) — the missing net that let the globals
  bug through; NLL unit + UI snapshot; fmt/repl integration (4);
  map/filter UI snapshot.

## [0.3.0] — Phase 6+7: standard library and modules

### Added
- **Standard library** (SPEC §13): `string` (len sub upper lower rep
  find format byte char starts ends trim split), `math` (abs floor
  ceil sqrt min max pow sin cos tan, wrapping_/checked_ int ops,
  deterministic seedable random, pi/e constants), `table` (insert
  remove sort concat contains reverse). Dotted form (`string.upper(s)`)
  and method sugar (`s.upper()`, `xs.insert(v)`, `x.abs()`), with
  typed arity/param diagnostics. Identical semantics on the
  tree-walker, MIR interpreter and native backend (shared
  `ir-hir::stdexec`; native dispatch via one `irrt_std` C-ABI entry).
- **Modules** (SPEC §9): `local M = require("./util")`. A file is a
  module; top-level non-`local` assignments and `function name()`
  declarations are exported. Static paths only; cycles are rejected
  with the require span; module sources render in diagnostics.
- `examples/stdlib.ir`, `examples/modules/`, UI tests for every
  stdlib namespace and module loading.
- GitHub Actions workflow: test matrix (ubuntu/windows), release
  packaging on `v*` tags.

### Fixed
- Native tier: comparisons always `true` and loops hanging
  (`irrt_val_bool`/`val_float` by-value leftovers) — Phase 5 debts.
- ipairs value variables typed `Opt(elem)` with in-body narrowing
  (exit-iteration nil no longer becomes `0`).
- The last native leak-report cases: `copy()`/ipairs snapshots now
  borrow their base; `sieve.ir` and `iterate-copy.ir` pass the native
  differential suite unmarked.
- Calling a function-valued record field (`u.greet(...)`) works on
  all tiers; `local function` inside a function no longer panics the
  analyzer in re-analysis rounds.

### Known limitations
- `table.map`/`table.filter` are type-checked but not executed
  (higher-order calls across tiers are the next step).
- MIR/native reading a module-level exported variable from inside an
  exported function can resolve to the wrong slot in some shapes
  (tree-walker is correct); see the report for the repro.

## [0.2.1] — Phase 6 (slice 1): native-tier hardening

### Fixed (all found by the native differential suite)
- `irrt_val_bool` / `irrt_val_float` still had by-value signatures
  from before the pointer-ABI rework: every comparison read the
  pointer bits as the payload, so `4 > 5` was `true` and every
  `while i <= n` loop hung forever (native tier).
- ipairs loop value variables were typed as the element type, but
  the iterator protocol assigns nil on the exiting iteration; the
  unboxed int slot turned that nil into `0` and `p ~= nil` never
  terminated. Value variables are now `Opt(elem)` with flow
  narrowing to `elem` inside the body (front end, all tiers).
- `copy(x)` leaked/double-cloned through the argv buffer; it is now
  a pure borrow + fresh deep copy (interpreter semantics).
- Read-only builtins (`copy`/`ipairs`/`tostring`/`tonumber`/
  `type_of`) borrow their arguments; `print` and user functions
  consume + release them (parameter-mode table in MEMORY_MODEL §2).
- `ir build` raced on a fixed `libir_rt.a` path when builds ran
  concurrently; the runtime archive now gets a unique name per link.
- The native differential harness itself: absolute per-process
  output paths, and build diagnostics concatenated with the
  program's runtime output (compile-time vs run-time detection
  sites now compare correctly).

### Known issues (marked `-- skip-native`)
- `iterate-copy.ir` and `examples/sieve.ir` exit with a correct
  output but report a leaked array at exit (IR0620) on the native
  tier; root cause narrowed to the `Stmt::Assign` Copy-clone
  lifetime, minimal repro preserved in the report.

### Tests
- 107/107 green, including the now-green 3-way native differential
  suite (run-pass + panics + examples) and the 2-way interpreter
  differential suite.

## [0.2.0] — Phase 5: native compiler (Cranelift)

### Added
- `ir build FILE.ir [--release] [-o NAME]`: compile to a standalone
  native executable. Cranelift (0.122) lowers the checked MIR to an
  object file; the system `cc` links it with the embedded
  `libir_rt.a` runtime. Debug profile (default) enables the leak
  registry (IR0620 at exit); `--release` optimizes (`opt_level=speed`)
  and disables tracking.
- `ir-rt` crate: native runtime — 16-byte tagged `Val`, refcounted
  arrays/records/strings mirroring the interpreter's `Rc` semantics,
  the full checked operation set (overflow IR0601, div-by-zero
  IR0602, OOB IR0603 with creation-site notes, moved-value IR0382,
  unknown-field IR0410) with byte-identical diagnostic rendering
  from the embedded `IRR_SRC`/`IRR_SITES` source+span table, leak
  registry, 512-frame depth budget (IR0605), and the `irr_boot`
  entry shim.
- `ir-codegen` crate: MIR→Cranelift lowering. Pointer ABI (all Vals
  through `*const/*mut` stack slots — no struct-by-value ABI
  hazards), unboxed int/float/bool locals (inline checked int
  arithmetic, IEEE float ops), per-function arity+depth prologue,
  move poisoning, epilogue slot release, uniform
  `fn(argc, argv, ret)` user-function ABI.
- Flow-sensitive nil-narrowing in the analyzer (SPEC §2.5):
  `if x ~= nil then` now types `x` as `T` inside the arm (and the
  else-arm of `x == nil`). Previously only documented, not enforced.
- `IR0620` leak-at-exit diagnostic (code, explain entry, renderer).
- `tests/diff_native.rs`: native-vs-interpreter differential harness
  (run-pass + panics + examples; byte-identical stdout/exit code,
  stderr modulo the file path).

### Fixed
- MIR lowering: branch conditions (`if t then`, `while r do`,
  `repeat ... until`) borrowed owning values instead of moving them
  (they poisoned the value and diverged from the tree-walker).
- Native tier bugs found while bringing up codegen: I64X2 vector
  `iconst` (verifier), prologue/entry-block collision (dedicated
  prologue block), `irrt_check_arity` argument types, missing `ret`
  buffer in `irr_boot`→`irr_main` (garbage pointer crash), RecPair
  24-byte stride, leaked clones for branch conditions and `#xs`.

### Known gaps (honest)
- The native differential suite currently FAILS on several cases
  while the underlying programs run correctly when built manually:
  the harness invokes `ir build` in a way that still needs debugging
  (environment/path), and two real divergences are being fixed
  (`copy-is-a-word.ir` exits 101 natively; `class.ir` method idiom).
- `--emit=asm`, `--sanitize`, release-profile benchmarks vs Rust
  (bench/ suite), Windows linking story: NOT implemented in this
  phase slice; documented in the release notes.

# Changelog

## 0.1.0 — Phase 4: MIR interpreter + differential testing

### Added
- ir-mir/src/interp.rs: executes the lowered MIR with the exact
  checked-memory semantics of the tree-walker (same values, same
  panic texts, same OOB/append rules, same budgets)
- `ir run --backend=tree|mir` (default tree; UI snapshots pinned to
  the tree-walker)
- differential test suite (tests/diff_backends.rs): every UI
  run-pass/panics case and every example must produce byte-identical
  stdout/stderr/exit codes on both backends
- fuzz smoke now diffs both backends on every clean program

### Fixed
- MIR: finish() overwrote function bodies sealed by explicit returns
  (bodies lowered to nothing); loop-exit placeholder self-loops hung
  programs (sieve); borrowing uses (#xs, copy, comparisons, reads,
  read-mode args) wrongly moved; plain function calls failed to
  resolve (IR0304)
- HIR: `local function f` could not recurse (body saw a blank scope);
  local-function FnInfos were re-pushed per analysis round desyncing
  function ids; recursion.ir had silently failed since Phase 2 (its
  snapshot recorded the compile error as expected output) — now runs
- IR0384: whole-record reads count as uses of a partially-moved record


## 0.1.0 — Phase 3: MIR (lowering, drop elaboration, ownership analyses)

### Added
- ir-mir crate: place-based MIR (CFG basic blocks, single-def temps,
  Copy/Move operands), HIR→MIR lowering for all structured control
  flow, drop elaboration (scope exits, loop bodies, break/continue/
  return), `--emit=mir` dump
- IR0390 definite initialization: forward dataflow to fixpoint,
  intersection meet (static rejection in check/run)
- IR0384 partial moves: field move-out + whole-record use, with
  move-site and use-site labels; field write re-initializes
- IR0502 iterator invalidation: mutation of the iterated root inside
  the loop cycle, with loop-read-site and mutation-site labels
- fuzz smoke now lowers + analyzes MIR for every clean program
- 5 UI cases (37 total); 14 ir-mir unit tests; 89 workspace tests

### Fixed
- HIR globals table accumulated duplicate entries across analysis
  rounds (loop vars hoisted once per round) — truncated to the
  hoisted set before the final rounds
- MIR block ids and slot binding discipline rewritten (entry block
  pre-allocated, ids == indices, slots mirror HIR tables)


## 0.1.0 — Phase 2: checked-memory interpreter + `ir` CLI

### Added
- ir-interp: tree-walking checked-memory interpreter — move poisoning
  (IR0382 at run time), overflow (IR0601), divide-by-zero (IR0602),
  out-of-range write with creation-site note (IR0603), recursion
  budget (IR0605, 512), global step budget (5M), class idiom,
  ipairs snapshots, `local function`, structural equality
- ir-driver: `ir run|check|explain`, `--show-modes`, `--emit=tokens|ast`,
  `--time`, `--error-format=json`, `--color`, `--deny-warnings`;
  exit codes 0/1/101; diagnostics on stderr; SIGPIPE-safe
- tests/ui: rustc-style snapshot harness (IRR_UI_BLESS=1), 32 cases
  across compile-fail / run-pass / panics / memory
- fuzz smoke: 200 randomized cases; found + fixed a parser resync
  hang on stray block terminators (`end`/`else` at top level)
- examples/: 8 verified programs; CI runs them per push
- CI: test → win/linux release matrix → packaging placeholder
- 36 documented error codes (docs/ERRORS.md)

### Fixed
- parser: recovery no longer treats `end`/`else`/`elseif`/`until` as
  sync points (hang on `end \n else`)
- hir: locals truncated between analysis rounds (index drift); loop
  vars / `drop` / `local` declarations now recorded in resolutions;
  break/continue outside a loop is IR0008/IR0009; int `/` int is
  integer division; `{}` and positional tables are arrays; string
  indexing yields `string?`

## 0.1.0 — Phase 0 + Phase 1 (partial)

### Phase 0 (design, complete)
- docs/SPEC.md: full EBNF grammar, type system, ownership/move rules,
  drop order, integer semantics, panics, modules outline, stdlib outline
- docs/SYNTAX.md: answers to all 10 open syntax questions with
  alternatives + 12 full example programs
- docs/MEMORY_MODEL.md: per-mode guarantees, leak policy (`shared`
  cycles reported in checked modes), the cannot-express list
- docs/ARCHITECTURE.md: crate graph, MIR design, Cranelift decision
  with comparison table
- docs/target-diagnostics/: 40 target diagnostic files

### Phase 1 (front end MVP)
- ir-span: FileId/Span/SourceMap, char-count columns, UTF-8 safe
- ir-diag: stable IRxxxx codes, Diagnostic values with primary +
  secondary labels, multi-line spans, notes/helps, machine-applicable
  suggestions, rustc-style terminal renderer (NO_COLOR aware), JSON
  renderer, explain DB (exhaustiveness unit-tested)
- ir-lexer: Lua 5.4 tokens + compound assignment, levelled long
  comments/strings, full error recovery, never panics
- ir-parser: recursive descent + Pratt, Lua precedence, statement
  recovery with error budget, methods (`A:b`), enum `type` decls,
  `is` expressions, `continue`, `drop`
- ir-hir: block-scope resolution with hoisting, record/array/optional
  inference, return-type inference, call-site→parameter propagation,
  inferred parameter modes (read/mutate/consume), use-after-move
  checking incl. consume-mode call arguments, `copy()` validation,
  did-you-mean suggestions (variables, fields, methods)

### Known limitations
- IR0502 iterator invalidation: target only, check lands with MIR (P3)
- Closures parsed, rejected until Phase 2
- Recursive functions keep Unknown types (no fixpoint through cycles)
- Definite-initialization check lands with MIR (P3)
- ir-interp / ir-driver / UI harness / CI port: next session
