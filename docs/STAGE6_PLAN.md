# STAGE6_PLAN — language growth through the bootstrap (Part A: the plan, no code)

> **STATUS: P0 + P0b EXECUTED; F0 EXECUTED AND ADOPTED (the Rust
> side in three commits, the port in the fourth, the adoption commits
> on f0-adopt — compiler/*.ir now USES all three features, the
> forbidden-syntax gate is deleted, and the fixpoint is re-verified
> on CI at the adoption head); F1 EXECUTED, PORTED AND ADOPTED (the
> or-fallback + and-chain narrowing — SPEC §2.5's own lift; the Rust
> commit, the port head green on CI, and the two adoption commits on
> f1-adopt — compiler/*.ir now USES both features, the gate is
> deleted, the fixpoint re-verified locally at the adoption head; the
> record is (m), CI's re-verification of the adoption heads follows
> the push); F2 and beyond still
> PROPOSALS.**
> Stage 5 is verified on
> CI (run 3 green end to end, tag `selfhost-stage5-done`): the fixpoint
> holds (stage2.c == stage3.c, 10,125,219 bytes / 359,577 lines), the
> compiler's own C is strict-clean, and the 33-case corpus agreement
> passed with real three-driver parity. Stage 6's subject is the
> language itself: grow it so the compiler's own source gets simpler
> and faster — through the bootstrap, without ever breaking the
> fixpoint or the four-way differential. The P0 outcome is recorded
> at the end of this document (the -O2 leg refuted by measurement,
> the release profile measured 4.4x, the harness-adoption question
> left for approval as P0b; P0b's outcome — the registry reworked,
> the default profile 4.37x, the question moot — follows it as (h));
> (a)-(f) below are the approved Part A
> plan as written. Everything here is a PROPOSAL with an
> estimate, not a decision; the rule carried since Stage 1.5 stands:
> **no new language features without approval.**

The invariant everything below protects: **`git clone && cargo build`
yields a Rust `ir` that can build the current `compiler/*.ir` from
source.** Stage 1 always works, the four-way differential (C vs tree
vs native vs the Rust oracles) always has all its legs, and the
fixpoint is re-verifiable on CI at every step. Every recommendation
in this plan is subordinate to that sentence.

## (a) The limitation inventory, ranked

Sources: the "Working .ir patterns and language limitations" section
and every per-slice trap list in SELFHOST_NOTES.md, plus
STAGE4_DONE.md and STAGE5_DONE.md. Baseline today: compiler/*.ir is
13 files, 18,638 lines (analyze 5,243 / mir 2,882 / parser 2,382 /
cgen 2,175 / miran 1,468 / lexer 1,275 / modules 1,001 / ty 558 /
diag 493 / stdfn 374 / span 339 / ast 286 / token 162); rt/runtime.c
4,185 lines + runtime.h 277. Rank criterion: lines removed or time
saved in compiler/*.ir per unit of implementation risk.

| # | limitation (as recorded) | the workaround today | payoff | cost class |
|---|---|---|---|---|
| 1 | **No multiple returns** (patterns §; SYNTAX.md Q3 rejected them only for the error channel) | multi-output helpers return records built from pre-typed locals (`bind_local_res`/`bind_global_res`), out-params through record fields, the "record return must come first" rule (a nil first return arm poisons the type — the smap_get trap) | deletes a whole class of helper records in every module; kills the nil-first trap; fewer allocations on the hottest shape (lookup + found) | medium — touches the call ABI on all tiers |
| 2 | **No keyed maps** (4b traps: ".ir tables are 1-based DENSE arrays: a keyed map (Rust's BTreeMap<(fn,idx),Ty>) would need pre-growth writes") | parallel primitive arrays (lexer.ir's 12 parallel stores, span.ir's SourceMap, narrow frames kd/row/ty), sorted int indexes (`sc_index`), pre-grown bucket tables; 831 lines call table.insert/table.remove today | the parallel-store plumbing collapses over time; future tables get one structure instead of N arrays; modest speed (most scans are over 1-2 rows — the win is lines, not cycles) | medium — a new composite type on all tiers |
| 3 | **`and`/`or` neither narrow nor fall back** (patterns §; 4a/4b traps; SPEC §2.5 already specifies `x or 0` and lists the no-`and`-combinations rule as a Phase 1 restriction) | nested `if`s for every guarded pair (17 `~= nil and` guard lines in compiler/*.ir today, plus the nested-`if` shapes they replace), helper functions (`plural_s`/`was_were`) for the missing ternary idiom | guard boilerplate shrinks everywhere; the cheapest feature on the list (the front end already narrows; this widens the existing rule) | small |
| 4 | **No named record types** (patterns §: record literals built from pre-typed locals; SPEC §2.2 says record_type "desugars to a name" — the name does not exist yet) | pre-typed local builders; return types inferred with the first-arm-kept rule (the rt_get_node ICE class); signatures cannot name a record shape | signatures declare intent; the first-arm trap dies (a declared return type becomes authoritative); ty.ir/analyze.ir ergonomics | small-medium — front end only, no ABI |
| 5 | **Array reads always `T?`; no provable-range indexing** (patterns §; SPEC §2.5/§8.4 specify exactly three proof rules: literal in range, `for i = 1, #xs`, guarded `i <= #xs`) | funnel helpers with a typed `id: int` parameter that narrow internally and return a default | kills the funnel helpers at every indexed access site | small-medium — front end typing only, no ABI |
| 6 | **Arrays of records do not propagate across record-field / inference boundaries** (patterns §; 4e-1: "flat arrays; arrays-of-arrays are not a thing" in the exports table) | the whole AST/MIR arena is flat parallel primitive arrays (the Stage 3 design decision); SourceMap and the lexer's parallel stores are "the templates" | future structures become arrays-of-records; NOT worth retrofitting the arenas (load-bearing, tested, fast) | medium-large — inference engine surgery |
| 7 | **Module-level locals share one namespace when inlined** (4b traps: analyze.ir's `local T` vs lexer's token `T`; 4e-1 lessons: mir.ir's `local A` collision, renamed `KA`) | the conventional same-value bindings (P/A/TY/SF/AN) + a manual rename audit for every new module | removes the per-module audit; front-end-only fix | small |
| 8 | **`tonumber(s)` returns float only** (patterns §) | integer literals parse by hand (`v*base + d` with the from_str_radix overflow rule — `lex_number`) | deletes the hand-rolled digit loops | small — std addition |
| 9 | **Field moves poison the record** (patterns §: "Always pass the record to a function first"; 4a traps: `#t.field` is a partial move — count funnels `rt_count`/`bt_rows`) | the state-record-as-first-parameter idiom in every lexer/parser function; projection ordering (`whole-c first, projections after`) | would remove the funnels and the ordering discipline — but this IS the ownership model (MEMORY_MODEL.md); relaxation is a semantics change, not a feature | large — deep semantics, high risk |
| 10 | **An `if` condition must fit one source line** (4b traps — a parser artifact, not a grammar rule) | none (source formatting) | cosmetic | tiny |
| 11 | **No closures** (SPEC §6 specifies them; the analyzer reuses IR0001 "closures not implemented"; patterns §: definition before use) | named functions + function VALUES (already first-class through `irr_dispatch` — `table.map/filter/sort` take them today) | low for compiler/*.ir — the compiler's style does not need captures; the cost is the whole capture-by-move semantics on four tiers | large |
| 12 | Fresh `{}` is a dense empty array; out-of-range writes panic IR0603 (4b traps) | pre-growth or append only | none — SPEC §8.4 behavior, by design | no change proposed |
| 13 | The module ENOENT message is hardcoded Linux wording (4a traps; io.read_file returns nil only, no errno) | documented divergence | none — platform-deep; documented in STAGE4_DONE | no change proposed |

Deliberately NOT on the list: one `string.codepoints` per file and
"never `s[i]` on a string" (the byte-parity discipline with Rust — a
pattern, not a limitation), and the Stage 5 Rust-only surfaces
(interpreter, `ir fmt`, `ir repl`, Cranelift `ir build`) which are
(d)'s subject, not a language gap.

## (b) The bootstrap protocol — adding a feature safely

The one-sentence version: **Rust never lags.** A feature reaches the
compiler's own source only after the Rust compiler, the .ir front
end, and the C backend all implement it — certified by a green CI
bootstrap run on a tree whose compiler source does not use it yet.

Three commits per feature, each one approval-gated, each verifiable
on CI on its own:

1. **The Rust commit** (SPEC + Rust). The spec change, the Rust front
   end (lexer/parser/analyze), all three Rust tiers (tree, MIR,
   Cranelift native), and — if the ABI moves — ir-rt. Rust unit tests
   plus the golden outputs. After this commit the Rust compiler
   compiles F-programs on every tier; nothing else changes.
2. **The port commit** (.ir + C + corpus). The same feature in
   `compiler/parser.ir`/`analyze.ir`/`ty.ir`/`mir.ir`, in
   `compiler/cgen.ir`, in `rt/runtime.c` if the ABI moved, and in
   `compiler/stdfn.ir` if std grew. The corpus gains F cases (new
   `l6-*` case files — the corpus-agreement leg and the 5c walk pick
   them up as data). **compiler/*.ir itself stays F-free.** The CI
   bootstrap job on this commit is the fixpoint re-verification (it
   must hold — the source did not change shape) AND the certificate
   that a compiler implementing F can be built from source.
3. **The adoption commit** (usage only). compiler/*.ir starts using
   F, one feature per commit, citing the port commit's green CI run
   in the message. The fixpoint is re-verified on the NEW source
   (stage2.c == stage3.c with different bytes than before — that is
   expected and fine), the strict gate must stay clean (the corpus's
   per-case strict pass already pins F's emitted C at -Werror), and
   the per-feature forbidden-syntax gate (below) is deleted in this
   commit, not before.

**Seed handling, concretely.** The seed for step 3 is simply the
port commit: Rust `ir build` (stage 1) can rebuild a D1 that
implements F from source at any time — that is what "Rust never
lags" buys, and it is why no committed binary is REQUIRED. As
Rust-free insurance on top, every green bootstrap run already
uploads `stage2-driver.c` / `stage3-driver.c` as artifacts (ci.yml,
success and failure alike), and tag releases attach the seed C. The
documented recovery, no Rust toolchain needed (the `-Irt` is
required — `#include "runtime.h"` resolves relative to the C file's
own directory first, and runtime.h lives in rt/; the pre-P0 wording
omitted it and the first actual run of these commands failed on
exactly that — caught by the P0 seed dry-run, now pinned by CI):

```bash
cc -std=c11 -O1 -Irt stage2-driver.c rt/runtime.c -lm -lpthread -o cgen-driver
./cgen-driver FILE.ir > FILE.c          # the documented direct interface
cc -std=c11 -O1 -Irt FILE.c rt/runtime.c -lm -lpthread -o prog
```

A new ~2-minute **seed self-sufficiency** step in the bootstrap job
compiles the just-uploaded stage2.c this way and runs one corpus case
through it, so the Rust-free path is CI-pinned, not aspirational.

**What CI enforces:**

| property | enforced by |
|---|---|
| Rust implements F before anything else uses it | the Rust commit's tests (quick-tests) + the protocol's PR order |
| the .ir front end matches Rust on F | the corpus agreement (D1/D2/D3 emission parity) + the four-way behavioral diff (bootstrap job) |
| F's emitted C is strict-clean | the per-case `-Wall -Wextra -Werror -pedantic` pass in the corpus leg |
| compiler/*.ir stays F-free until the port commit is green | a per-feature forbidden-syntax grep step in quick-tests (`! rg '<F syntax>' compiler/`), added in the port commit, deleted in the adoption commit |
| the seed exists and is green | the bootstrap job's green run on the port commit (its artifacts ARE the seed) |
| the fixpoint holds after adoption | the bootstrap job's stage2.c == stage3.c assert |
| the Rust-free recovery path works | the seed self-sufficiency step (new) |

Carried rules: one commit per logical unit; the 50% .ir estimate
rule; slices stop for approval after each; local runs are advisory,
CI verifies.

## (c) The feature order — cheapest high-value first

Summary, then per-feature detail. P0 is not a language feature and
can proceed on its own approval; F0/F1 are the first feature slice;
the rest follow only as each lands.

| slice | what | why here |
|---|---|---|
| P0 | performance: cc -O2 for D2/D3, the release profile, the seed step | no language change; attacks the 1-hour CI cost directly; de-risks everything after |
| F0 | hygiene: module-local namespacing, multi-line `if` conditions, `tonumber(s, base)` | no semantics change; cheap; clears the audit tax before growth starts |
| F1 | `or`-fallback + `and`-chain narrowing | SPEC §2.5 already specifies it; smallest front-end change; boilerplate cut everywhere |
| F2 | multiple returns | the #1 recorded pain; grammar already parses `return explist`; the ABI change is the plan's biggest single risk, so it lands when everything around it is quiet |
| F3 | named record types (structural aliases) | front-end only; kills the first-arm trap; composes with F2 (multi-returns of named shapes) |
| F4 | `map<K,V>` | the #2 recorded pain; new composite type; adoption in compiler/*.ir is gradual and per-module — the arenas are NOT rewritten |
| F5 | arrays of records across inference boundaries | inference surgery; future code only; the arenas stay flat regardless |
| F6 | closures | deferred indefinitely — see the recommendation below |

**P0 — performance (no language change).** Detail in (d). Estimate:
Rust ~150 lines (irc.rs profile flag + the boot argument plumbing +
the CI step), .ir ~0 (cgen emits a different `irr_boot` argument only
if the profile is requested — default emission unchanged), tests: the
existing corpus under both profiles + the A/B timing scripts.
Risk: low (the default profile and default emission are pinned by the
fixpoint; --release is opt-in).

**F0 — hygiene slice.** SPEC change: none (module-local namespacing
is an implementation detail of module merging; multi-line `if` is a
parser artifact the EBNF never had; `tonumber(s, base)` is a std
addition under §13's outline). Rust change: module merge namespaces
each module's top-level locals (the merged-chunk collision class
dies); the parser reads conditions across lines; stdexec gains the
base-10..36 integer parse with the from_str_radix overflow rule.
.ir front end: the same three, ported (modules.ir, parser.ir,
stdfn.ir). C backend: none (runtime.c gains the tonumber base arm —
one std entry). Tests: the module-collision battery (the `T`/`A`
cases as regressions), multi-line-if corpus cases, tonumber goldens.
Risk: low. Estimate: Rust ~250 lines, .ir ~300 (the 50% rule),
tests ~350.

**F1 — `or`-fallback and `and`-chain narrowing.** SPEC change: §2.5
lifts its own Phase-1 restriction — `x or default` types as T when x
is `T?` (the fallback is already named in §2.5); `a ~= nil and
b ~= nil` narrows both in the right operand and the guarded body;
`and`/`or` keep bool-only operands otherwise (no ternary idiom
beyond the fallback). Rust change: `or`-fallback typing + evaluation
(the nil check reads x; the selected value follows the normal move
rules — pinned explicitly), the and-chain in narrow_from_cond. The
MIR lowers `x or y` to a fresh temp + branch — existing ops, so the
tiers need little. .ir front end: the same two functions in
analyze.ir (narrow_from_cond grows the and-chain arm), mir.ir's
lowering. C backend: none beyond the lowering (the branch shape
already emits). Tests: the narrowing battery grows the fallback +
chain shapes, the ownership interaction (moved-from after the
fallback), corpus cases. Risk: the move-check interaction is the
sharp edge; the nil-check-reads-vs-moves question must be pinned in
the battery. Estimate: Rust ~300 lines, .ir ~350, tests ~400.

**F2 — multiple returns.** SPEC change: §5/§6 + §12 — `return
explist` (already grammatical) becomes semantic; `local a, b = f()`
destructures; SYNTAX.md Q3's decision is REAFFIRMED, not reopened:
fail/try stays the error story, F2 is for value tuples. Rust change:
the front end (typing + move checks per returned value), the
interpreters (natural — value lists), the native ABI (the irrt call
convention returns through one out-pointer today; it grows a small
fixed out-area), ir-rt. .ir front end: the same front-end changes
ported. C backend: cgen.ir's call/return emission + runtime.c's call
ABI (the widest touch in the plan). Scope guards: no tail
`return f()` passthrough (single-value semantics stay), arity
mismatch is IR0303's existing shape. Tests: the battery (arity,
ownership per value, drops in reverse order per §8.6), corpus cases,
the corpus agreement re-run (emission parity through the new ABI).
Risk: HIGH relative to the rest of the list — every tier's call path
moves at once; mitigated by landing it after F0/F1 with the corpus
green and nothing else in flight. Estimate: Rust ~600, .ir ~700,
runtime.c+cgen ~400, tests ~600.

**F3 — named record types.** SPEC change: §2.2's "record_type
sugar desugars to a name" becomes real: `type P = { x: int, y: int
}` declares a structural ALIAS (no nominal typing — record-shape
unification is unchanged; alias annotations make declared return
types authoritative over the first-arm rule). Rust change: the ty
arena + analyzer (alias rows, declared-return authority, dump/text
shape — types-stable prints the alias name when the type came from
an alias; both front ends must agree, pinned by the battery). .ir
front end: ty.ir/analyze.ir, the same changes. C backend: none
(same repr). Tests: the typing battery + dump parity + the
first-arm trap as a regression. Risk: low-medium (dump parity is the
fiddly part). Estimate: Rust ~350, .ir ~400, tests ~350.

**F4 — `map<K,V>`.** SPEC change: §2.2 gains the composite type
`map<K,V>` (K: int/string), §13 the std surface (`map.new/get/set/
has/remove/keys/count`); iteration is KEY-SORTED (deterministic, and
it mirrors the BTreeMap-port invariants the dumps already rely on);
no literal syntax in v1. Rust change: the type + the three tiers'
repr (sorted parallel arrays under one value header). .ir front end:
ty.ir/analyze.ir + stdfn.ir rows. C backend: runtime.c's container
ops (insert/remove with sorted-array shifts — the existing record
machinery), cgen.ir unchanged (maps are std calls, not ops). Tests:
the std battery + goldens + corpus cases. Risk: medium (a new
container on four tiers — but shaped exactly like 5b's std surface,
which landed cleanly). Estimate: Rust ~500, .ir ~550, runtime.c
~350, tests ~500. Adoption: gradual; the parallel stores collapse
module by module as touched; the arenas stay as they are.

**F5 — arrays of records across inference boundaries.** SPEC change:
none (§2.2/§2.3 already imply support; the inference engine is the
gap). Rust + .ir: inference surgery in analyze.ir/analyze.rs — the
record-shape propagation through fields, parameters, and returns.
C backend: none. Tests: the inference battery + corpus. Risk:
medium-high (inference regressions are subtle; the differential
catches them, which is the point of doing it inside the protocol).
Estimate: Rust ~300, .ir ~400, tests ~300. LATER — after F4, only if
new code actually wants it.

**F6 — closures.** Recommendation: **deferred indefinitely.** SPEC
§6 specifies them; the compiler's own style does not need captures
(function values already flow through `irr_dispatch` — table.sort/
map/filter take them); the cost is the plan's largest single item
(capture-by-move semantics, environment repr on four tiers, two
front ends, runtime.c). Revisit only when a concrete compiler need
appears; nothing in (a)'s ranking demands it.

## (d) Performance — where the time goes, and what to do about it

The measured picture (CI run 3, ubuntu-latest; SELFHOST_NOTES for
the older numbers): the bootstrap job runs ~1 h; the legs are stage1
28-54 s, stage2 56-91 s, stage3 622-1235 s (run 2's two jobs of the
same commit — a 2x runner spread; the 150-min timeout prices this
in), then the corpus agreement. Stage 3 dominates because it is the
self-hosted front end running on the self-hosted compiler: the
front-end factor is ~50x (measured: the Rust oracle checks the
106 KB probe in 0.021 s; the .ir front end, native, 1.13-1.67 s
across Stage 4's lifetime). The STEP 2 profiling unit already fixed
the four accidental quadratics (string re-decode, top-scope clone,
linear scope scans, hoisting scans; the self-check went 24.23 s ->
13.98 s); the documented residuals (declare's tail shift,
closest()/all_names on err-dense inputs) do not bite the compiler
graph (tens-to-hundreds of names per scope). What remains is the
constant factor — so the wins are:

1. **cc -O2 on the D2/D3 link lines** (P0). The bootstrap's stage-2/3
   binaries are built at -O1 today; the knob already exists
   (IRR_CFLAGS). Expected 1.3-2x on the stage-3 front-end leg for
   +1-3 min of cc per stage — MEASURED FIRST (the A/B: compile one
   stage2.c both ways, time both binaries on one corpus case), then
   adopted into the harness's build lines if it wins. The strict
   gate stays at -O1: gcc's warning set is optimization-dependent,
   and the gate's meaning must not move.
2. **The release profile** (P0). `irc build --release` — designed in
   STAGE5_PLAN (d), rejected in the 5c wiring only because runtime.c
   had no switch yet: leak tracking off (`irr_boot(!release)` — the
   emitted C changes ONLY when the flag is passed, so default
   emission and the fixpoint are untouched), checked arithmetic KEPT
   (SPEC §8.1: release keeps panic-on-overflow). The leak registry
   bookkeeps every allocation; the front end is allocation-heavy;
   the win is measured in the same A/B, expected single-digit to
   tens of percent.
3. **F1/F2 adoption** (indirect): the fallback removes nested-branch
   churn; multiple returns delete a record allocation per
   multi-value helper call on hot paths (lookup + found is the
   compiler's most common shape).
4. **NOT recommended: a cgen.ir optimization pass** (inlining, DCE).
   cc's job at link time is exactly this and does it better; a
   hand-rolled pass re-fixpoints the 10.1 MB artifact on every
   tweak and risks strict-gate warnings on shapes the corpus does
   not cover. Revisit only if -O2 + the release profile leave stage 3
   above ~15 min on typical runners.

stage2.c grows linearly with features (10.1 MB today; +5-10% per
feature at the observed source/byte ratio) — the 150-min budget
holds; the timing artifact re-measures it on every run.

## (e) The remaining irc gaps, each with a disposition

| gap | recommendation | reason |
|---|---|---|
| `ir fmt` (source formatter) | **later** (tooling slice, Stage 7+) | zero verification value for the bootstrap; the .ir sources' style is already machine-uniform; if done, port fmt.rs to .ir so `irc fmt` exists — a self-contained port with a golden corpus, like diag.ir was |
| `ir repl` | **never for irc** | a REPL needs the interpreter (not ported — replaced on the C path by runtime.c); per-line recompilation is the wrong tool; the Rust binary keeps `ir repl`, which is SPEC §11's designated replacement for `load()` |
| `--release` | **do now** (P0) | designed in STAGE5_PLAN (d), the runtime switch is the only missing piece; ties directly into (d)'s win #2; checked arithmetic stays per SPEC §8.1 |
| `--json`, `--time`, `--deny-warnings` | **later** (with fmt) | the renderer is ported (diag.ir); these are thin arms around it; no bootstrap value |
| error texts | **split three ways**: front-end diagnostics are DONE (byte-pinned, Stage 4); runtime panic texts are DONE (byte-pinned, 5b); the module ENOENT hardcode is **never** (platform-deep, documented in STAGE4_DONE — io.read_file returns nil only, no errno) | nothing actionable remains that is worth its risk |
| ASCII-only case mapping (string.upper/lower in runtime.c) | **never in Stage 6** | the deliberate 5b decision: the corpus audit found non-ASCII only in comments, the only call sites case-map ASCII names, the ~40 KB Unicode table was judged unwarranted; the divergence is golden-pinned both ways. Revisit trigger: real user programs case-mapping non-ASCII — then it is a data-only table addition, no semantics change |

## (f) The Rust implementation's role from here

**Decision: co-developed, Rust-first. Not a frozen seed.**

What that means:

- Rust is the **permanent stage 1**: it must always build the current
  compiler source, so it supports every feature the source uses, from
  the feature's first commit. Rust may lead the .ir front end by
  exactly one slice (the port commit closes the window); it may
  never lag it.
- Rust is the **reference oracle**: `ir check`/`ir run`/`ir build`
  stay the differential's other legs. Freezing Rust would blind the
  four-way diff for every new feature — the project's core
  verification asset — to save implementation effort that the
  protocol already prices in per feature.
- The standing rule is unchanged: the Rust `ir` binary remains the
  DEFAULT everywhere; `irc` is the opt-in self-hosted path.
- The frozen-seed alternative (stop Rust, commit a seed C snapshot
  as the only bootstrap root) is rejected on the record: it puts a
  10 MB binary into the trust chain to solve a problem that does not
  exist while Rust builds, and it forfeits the oracle. The seed
  artifacts remain INSURANCE (b), not the foundation.

**CI cost.** The job structure does not change: build / quick-tests
/ stage5-runtime / bootstrap / full(manual). Per feature the added
cost is Rust tests (minutes), corpus cases in the agreement leg
(minutes), and the seed self-sufficiency step (~2 min once) — linear
and small, and P0 is expected to CUT the bootstrap's wall time
(stage 3 at -O2 + release profile). The full job stays
workflow_dispatch-only; the plan does not require running it more
often than releases.

Per-feature cost multiplier, stated honestly: a language feature now
moves SIX surfaces — SPEC, the Rust front end, the three Rust tiers,
rt/runtime.c, the .ir front end, and cgen.ir. That is the price of
tier parity, it is what the differential buys, and it is why (c)
orders cheapest-first and keeps F6 deferred.

## Verification and process (unchanged from Stage 4/5)

- Slices stop for approval after each; this document is the Part A
  stop. F0/F1 (and P0) begin only on approval.
- One commit per logical unit; the 50% .ir estimate rule carries;
  `git status` checked before every commit; no stray files.
- Local runs are advisory; CI (the five ci.yml jobs) verifies. The
  fixpoint, the strict gate, and the corpus agreement are the
  acceptance bars for every commit this stage produces.
- Estimated total for P0+F0+F1: Rust ~700 lines, .ir ~650,
  runtime.c ~50, tests ~750 — one approval unit if the user prefers,
  or three commits, one per slice, as the protocol prescribes.

## (g) The P0 outcome — measured, adopted, and refuted (this section is the record)

P0 ran under the amended scope: measure first, adopt only what wins,
no language features, no full local suite, zip for push. Three
commits: the `--release` flag (driver + wrapper + the l6 pins), this
measurement record, and the seed self-sufficiency CI step.

**The A/B** (local, 2-core / 3 GB container, best of 3; the probe is
`crates/ir-hir/src/analyze.rs`, THE 112 KB front-end-heavy input,
697 diagnostics through the whole front end; the corpus case is
`l1-hello.ir`, sub-50 ms in every configuration — the time is all in
the front end on big inputs):

| driver | build | probe |
|---|---|---|
| D1 (Cranelift, debug) | `ir build` | 1.7 s |
| D1r (Cranelift, release) | `ir build --release` | 1.6 s |
| A = cc -O1, debug emission | today's D2/D3 | 6.1 s |
| B = cc -O2, debug emission | the -O2 axis | 6.0 s |
| C = cc -O1, release emission | the profile axis | 1.4 s |
| D = cc -O2, release emission | both | 1.3 s |

cc of the 10,133,250-byte stage2.c + runtime.c: **-O1 27-28 s, -O2
51-53 s (+25 s per link)**. Full-graph emission through D1: ~51 s in
every combination of D1's own profile and the emission profile
(tracking cost on the Cranelift tier is ~6%; emission is independent
of the driver's own build profile — the compiler-identity datum).

**Verdict 1 — cc -O2 for D2/D3: REFUTED, not adopted.** The plan's
1.3-2x expectation does not hold for this code shape: the emitted C
is straight-line generated code and -O1 already captures it (6.1 ->
6.0 s, noise); the driver's cost is runtime bookkeeping, not codegen
quality. At +25 s cc per stage and ~0 s saved, the harness build
lines stay `-O1`. `irc build --release` still links `-O2` (the
STAGE5_PLAN (d) design, user-facing: typical user programs are small
C, the cc delta is negligible there, and -O2 can genuinely help
compute-bound user code) — with the measured caveat recorded here
for driver-scale C.

**Verdict 2 — the release profile: 4.4x on the C-tier driver**
(6.1 -> 1.4 s), far above the plan's "single-digit to tens of
percent". The leak registry's per-allocation sorted-array memmove is
~77% of the C driver's runtime; the Rust tier's BTreeMap equivalent
costs ~6% — the gap is a runtime.c implementation property, not a
language one. The flag shipped (opt-in, default emission
byte-stable, pinned by the l6 test). **Harness adoption is NOT part
of P0** — the plan's own framing ("default emission and the fixpoint
are untouched") holds, and the tempting step (building stage2/3 with
`--release`) would move the fixpoint and the strict gate onto the
release emission, trading away the only full-scale DEFAULT-emission
pins (the corpus agreement keeps 33-case three-driver default
parity; the 10 MB fixpoint + strict pass would go release-only).
That trade is P0b's call, not P0's. The measured menu, for whoever
decides: (i) stage1 goes `ir build --release` — pure win, no
coverage impact, saves ~6% of the stage-2 emit leg; (ii) stage2/3 go
`--release` — stage 3's 622-1235 s CI leg drops ~4.4x to ~140-280 s,
at the coverage trade above; (iii) a runtime.c follow-up — replace
the sorted-array leak registry with a cheaper structure and keep
DEBUG parity cheap on the C tier (a 5b-shaped slice with the
leak-report goldens to re-pin). P0's recommendation: (iii) is the
principled fix (it speeds up the DEFAULT profile everywhere without
moving any gate), (i) is free, (ii) is the big but coverage-costly
win — decide before F0.

**Also caught by the dry-run:** the documented Rust-free recovery
command was broken as written (missing `-Irt`; the first real run
died on `runtime.h` not found). Fixed in (b) above; the CI seed step
now pins the corrected commands. The seed itself validated locally:
cc -O1 of stage2.c -> a driver whose l1-hello emission is
byte-identical to D1's, whose compiled program prints exactly
`hello, world` (od-verified), exit 0.

**Verified locally:** `cargo build --workspace`, `cargo test
--no-run`, the targeted `l6_irc_build_and_run_wiring` (its CgenHome
`ir build` validates the changed cgen.ir/cgen-driver.ir end to end),
and the A/B + seed dry-run above. **Awaits CI:** the whole ladder on
the changed compiler source — note the fixpoint BYTES MOVE with the
new `cgen_program` signature (stage2.c/stage3.c must stay equal to
each other; run 3's 10,125,219 bytes is superseded by the new
source's ~10,133,250), the corpus agreement (default emission,
byte-stable vs run 3), and the new seed step.

## (h) The P0b outcome — the leak registry reworked; the default profile got the 4.4x, every gate stayed put

The decision on (g)'s menu: option (iii), the principled fix.
Executed and measured (full record in SELFHOST_NOTES and the
CHANGELOG):

**Profile first** (instrumented registry, the 112 KB probe, 6.098 s
debug run): 798,274 inserts + 731,786 removes; 2.407 s insert +
2.283 s remove = 4.690 s, **76.9% of the run, split ~51/49** — the
cost is the memmove shifts on BOTH sides (~23 billion element
moves, avg live set ~40k, peak 68,300), not one hot path; the
binary searches and the 14 grows are noise.

**The rework**: an open-addressing hash map keyed by pointer
(linear probing, power-of-two capacity, fibonacci indexing,
tombstone deletes, >= 1/4 slots always empty) — O(1) amortized
insert and remove. BTreeMap's iteration order is reproduced where
it is the only observable: rt_report_leaks gathers the reportable
entries and qsorts once by pointer before the unchanged emission.
Chosen over the intrusive list because nothing outside the
registry block moves — no header/ABI surface, no call sites. Net
runtime.c +121/-47 non-comment lines, 48% over the ~50-line
runtime.c anchor for the whole stage (P0 used none of it) — inside
the 50% rule, recorded.

**Measured after** (same inputs, best of 3): the probe in the
DEFAULT profile 6,122 -> 1,400 ms (4.37x); --release unchanged
(1,278 -> 1,271 — release never touches the registry); l1-hello
3/3 ms and 2/2 ms. Tracking ON costs ~10% instead of ~79%. The
full-compiler emission (the CI stage-3 leg's core): 43 s new vs
>600 s old — the bootstrap leg should drop ~10x with every gate
still on the DEFAULT emission.

**Consequences for (g)'s menu**: (ii) — stage2/3 going --release
at the coverage cost — is MOOT; the speed is in the default
profile now, and the fixpoint + strict gate stay where the
coverage is. (i) — stage1 at --release, ~6% of the stage-2 emit
leg — remains technically free and is left unadopted (the ink
costs more than the seconds). The release FLAG keeps its
user-facing meaning (SPEC 8.1: tracking off for user programs).

**Nothing observable moved**: 33/33 corpus emissions byte-identical
old vs new; the probe's diagnostics byte-identical; the fixpoint
verified at full scale LOCALLY (D2-new emits stage3.c == stage2.c,
10,133,250 bytes — runtime.c is linked, never emitted); the
l5-cycle-leak report byte-identical (exit 101, 2x IR0620). The
5b goldens pass unchanged (C vs Rust leg, ASan/UBSan transparent);
rt_harness_has_teeth's order-reversal mutation was re-pointed at
the new emission loop — the goldens' teeth, not their text.

**Verified locally**: strict -Werror -pedantic -O1 compile of
runtime.c (plain + ASan/UBSan), cargo build --workspace, cargo
test --no-run, the seven stage5 runtime tests. **Awaits CI**: the
five jobs on the changed runtime — the full suite, the fixpoint +
strict gate + corpus agreement, the seed step (its cc line picks
up the new runtime.c), and the bootstrap timing report.

## (i) The F0 execution record (the Rust side; the port follows)

Three commits on `f0-work` (pushed to the WIP remote as the backup
the sandbox instability forced — see SELFHOST_NOTES), one per
feature, each green locally before pushing:

- **F0-1 multi-line if conditions** (`250a003`): condition mode in
  the Rust parser — operator-leading continuation lines (including
  `is`), `then` on its own line, the flag saved and restored across
  function bodies. if/elseif only; `while` stays single-line;
  one-statement-per-line untouched; the missing-`then` diagnostic
  text unchanged (the goldens do not move).
- **F0-2 tonumber(s, base)** (`b76bc0c`): the shared
  `parse_int_radix` in ir-hir's stdexec (from_str_radix parity, the
  i64::MIN edge, unit-tested against the real from_str_radix),
  analyzer typing `int?` with strings-only nil semantics, the tree
  and MIR interpreters, `irrt_tonumber2` in ir-rt, the 2-arg native
  entry in compile.rs (selected only when argc is 2), and
  rt/runtime.c's `irrt_tonumber2` + `rt_parse_i64_radix` (strict
  -Werror -pedantic clean). `tests/f0.rs` drives the battery through
  tree, MIR and native; the 1-arg form is untouched.
- **F0-3 module-local namespacing** (`c8b8d21`): the scope-aware
  rename pass in the Rust merger — `mod<n>_L_<name>` locals, the
  collision fallback, exports-first precedence (the pre-F0 quirk
  preserved), the shadow stack (nested locals, params, loop vars
  win), the `local function` sugar's self-recursion, drop of
  locals, one binding per name. Fixtures shaped to the language's
  real scoping (locals observed via top-level funnels; shadows
  shadow an export — function bodies see globals only).

**Estimate vs actual (the 50% rule, disclosed):** the plan priced
F0 at Rust ~250 / .ir ~300 / tests ~350. The Rust side alone
landed at ~480 non-test lines (F0-1 ~80, F0-2 ~170, F0-3 ~230),
+92% over — the eight-surface tonumber wiring and F0-3's
user-specified shadow-stack design are simply bigger than the plan
guessed. Tests landed at ~440 lines (in range). The .ir port
estimate (~300) should be re-anchored to ~450-500 by the same
ratio; it is the port commit's first job to confirm or refute
that.

**The expected-red window (by design, until the port commit):**
the Rust front end now implements F0; `compiler/*.ir` does not
yet. Comparisons between them are red on exactly: stage4's
`diff_4b_battery` (one case: `tonumber-arity-2`), stage4's
`diff_4a_modules_battery` (the module fixtures, including the
three new F0-3 ones), the modules legs of `diff_ui_corpus` and
`diff_examples_corpus`, `milestone_modules`, and — the widest —
the stage5f fixpoint itself: the Rust merger renames the
compiler's OWN module locals, so stage2.c and stage3.c diverge
until `compiler/modules.ir` is ported. Emission for programs that
use none of F0 is unchanged; the corpus (l1-l5) has no module
locals, so the corpus agreement stays green throughout.


## (j) The F0 adoption record (f0-adopt, 2026-12-13)

Three usage commits on `f0-adopt` (from `f0-work`), one per feature
per the (b) protocol, each citing the port commit's green CI run,
each locally verified (cargo build, --no-run, stage4_milestone on
every head; the stage5f fixpoint locally at the third — green) and
pushed:

- **F0-1 usage** (`a203d00`): 16 conditions that were crammed on one
  line or split through boolean temps re-formed as operator-leading
  continuation chains with `then` on its own line (parser.ir 3 + the
  `trailing` temp, analyze.ir 6 + the arith/int_float/float_int/cmp
  temps, ty.ir 2 + the POW both_* temps, mir.ir 5);
  scripts/f0-forbidden.sh deleted in this commit per the protocol —
  it was never wired into ci.yml, so no workflow line existed to
  remove.
- **F0-2 usage** (`4e816c7`): lexer.ir's hand-rolled parse_int and
  its I64_MAX guard deleted; the three integer-literal paths (hex
  `0x`, the `12.` malformed float, plain ints) parse through
  tonumber(text, base) with `~= nil` narrowing; the \u{...}
  accumulator keeps digit_value (saturating semantics — not
  from_str_radix parity).
- **F0-3 usage** (`25a99d7`): mir.ir's kind table drops the pre-F0
  collision dodge — local KA (109 references) becomes local A, the
  natural alias every consumer of ast.ir already binds; cgen.ir's
  one comment updated to match.

**Measurements** (git numstat d7ff041..25a99d7 / the emitted C):

| file | + | - |
|---|---|---|
| compiler/analyze.ir | 21 | 10 |
| compiler/cgen.ir | 1 | 1 |
| compiler/lexer.ir | 15 | 38 |
| compiler/mir.ir | 121 | 94 |
| compiler/parser.ir | 21 | 4 |
| compiler/ty.ir | 11 | 6 |
| scripts/f0-forbidden.sh | 0 | 36 |
| **total** | **170** | **189** |

The workaround machinery itself (parse_int + I64_MAX, the nine
boolean temps, the gate) is ~70 lines gone; the additions are mostly
the multi-line re-formatting of 14 sites plus mir.ir's explanatory
comment. stage2.c (the port CI run's artifact vs the adoption head's
CI artifact): **10,245,567 -> 10,236,629 bytes (-8,938, -0.087%),
363,775 -> 363,467 lines (-308)** — and the adoption head's
stage2-driver.c is byte-identical between the local stage5f run and
the CI artifact.

**Fixpoint re-verified**: locally (stage5f: stage2.c == stage3.c,
10,236,629 bytes, the strict cc clean) AND on CI — the 25a99d7 run's
bootstrap job completed green (fixpoint, strict gate, corpus
agreement in 320 s) before this record commit; build and
stage5-runtime also green; quick-tests was still running when this
was written. Estimate disclosure (the 50% rule): scope and time held
(~2.5 h vs ~3-4 estimated; 4 commits as planned); the line estimates
did not — numstat deletions 189 vs ~85 estimated, because every
re-formatted line counts as one deletion and that churn was not
priced in; the workaround-payload estimate (~70) held.

**Sandbox incidents this session**: the sandbox reverted the working
tree to `main` between tool batches, more than once (the same
recycling the F0 session recorded — now per-batch). The
countermeasure that worked: a local `main` alias (`git branch -f
main <f0-adopt head>`) so every re-materialization produces the
right tree; all edit+verify+commit+push work done inside single
bash invocations (nothing uncommitted survives a batch boundary);
helper scripts under an untracked .scratch/; the push token in an
untracked file outside the repo — pickaxe-verified it never entered
history.

## (k) The F1 execution record (the Rust side and the port; the adoption follows on f1-adopt)

**The estimate, disclosed before the first commit:** the plan priced
F1 at Rust ~300 / .ir ~350 / tests ~400. The scoped estimate given
before the Rust commit: Rust ~200 / port ~280 / tests ~500 — the F0
×1.9 re-anchor was examined and rejected as the guide (F0's overrun
came from tonumber's eight-surface wiring and F0-3's
user-specified shadow-stack design; F1 touches none of those
surfaces — no parser, no std, no runtime.c, no ir-rt). **Actuals
(the 50% rule, measured after each commit):** the Rust commit landed
at **132 non-test lines** (3 files: the Or typing arm, the
check_expr rhs-narrowing, mark_or_moves, the lower.rs boxed-temp
fix), tests **408**, docs 52 — all inside the plan+50% bands
(450/600). The port landed at **95 changed .ir lines across 3 files**
+ 55 corpus + 30 gate — inside the 525 band by a wide margin. No
stop was triggered.

- **The Rust commit** (`761cd23` on f1-work): binop_result_ty's Or
  arm — the (T?, T) -> T fallback, Unknowns routed to unify,
  (T?, T?) kept T? so `x or y or 0` composes; the and-chain's rhs
  narrowing (the guard frame pushed around the rhs in check_expr's
  Bin arm); mark_or_moves — every owning Var leaf of an or in a
  moving context (local init, assignment value, consume-mode call
  arg) marked, closing the pre-F1 `z = a or b` no-marking hole; and
  the native-tier repr fix the three-tier battery caught on its
  first run (tree/MIR agreed, native returned 0 for every nil-lhs
  fallback): the or-temp allocated as `T?` (boxed) exactly when the
  fallback shape is present — an unboxed scalar temp drops the nil
  tag, and int 0 is truthy, so the tag is the only falsy marker.
  tests/f1.rs: 8 tests (two three-tier batteries + six ir check
  pins — the mismatch rejection, use-after-move on
  lhs/rhs/array/call-arg, the already-moved-lhs read).
- **The port commit** (this head): ty.ir's binop_result_ty Or arm,
  analyze.ir's check_bin rhs-narrowing + mark_or_moves (the same
  three moving-context sites), mir.ir's b_short_circuit boxed-temp
  arm (lower.rs's twin — the C backend's scalar slots have the same
  repr gap the native tier had, caught by the l6 cgen pipeline
  smoke's first run), two l6 corpus cases (l6-or-fallback.ir,
  l6-and-chain.ir — the existing l6- filter arms pick them up as
  data; no stage5c/stage5f test-code change), and
  scripts/f1-forbidden.sh — the port-window gate with F1's honesty
  clause (F1 adds no syntax; the gate pins the canonical `] or `
  index-fallback idiom, zero hits on the sources, and documents what
  text cannot catch). Deleted at adoption, per the protocol.
- **The move-check interaction, pinned in SPEC §2.5 and both
  batteries:** the nil check READS x; the selected value follows the
  normal move rules; both owning operands are statically moved-from
  after a fallback (either may be the selected one); copy types keep
  the copy rule.

## (l) The port head's red CI run — the stack reservation, sized and retried

The port commit's CI run failed; the local reproduction of the whole
quick suite surfaced the same red once — `diff_4a_modules_battery`,
a tree-tier `ir run` child with an EMPTY stdout. Root cause: the
CLI's blanket 512 MiB interpreter-stack reservation, denied by the
kernel's heuristic overcommit while sibling drivers held theirs
(EAGAIN from pthread_create), aborted the child as a bare Rust panic
(exit 101, the message on stderr, nothing on stdout) — the harness
read the empty stdout as a battery failure. Two concurrent
reservations cross the 4 GiB sandbox's ~2 GiB commit limit; the 7 GiB
CI runner sits on the same cliff with the suite's children.

The fix (main.rs): the run thread's stack is sized to the call-depth
budget — 96 KiB per level + a 64 MiB floor, capped at the historical
512 MiB (~61 KiB per level is measured on a debug-build `count`
chain: 512 MiB held 8,000 levels, overflowed at 9,000); the default
budget reserves 112 MiB, the 16384-budget self-runs keep 512 MiB. The
spawn is scoped (`thread::scope` + `Builder::spawn_scoped`, ir-mir's
own pattern) so the analysis is borrowed and a denied reservation is
RETRIED (0/200/800/3000 ms; a moved closure cannot be retried — this
is the reason for the restructure); a final failure is a clean CLI
error, exit 1. The stage4 harness's empty-output panic now carries
the child's exit code and stderr. Pins: the bin unit test for the
formula, the tools.rs deep-recursion test (count(400) default,
count(3000) raised — the pin that caught the first sizing attempt
being 2x too small). Verified: the old-panic ulimit scenario runs
green on the fixed binary; a hard denial retries then errors
cleanly; f1/f0/stage5/tools/the bin tests and the full stage4 suite
(30/30) green. The adoption commits on f1-adopt still wait on the
re-pushed head going green on CI.

## (m) The F1 adoption record (f1-adopt, 2026-12-14)

Two usage commits on `f1-adopt` (created from the port head's green
CI head, `6ca5d6a` — the port plus the run-stack fix, verified green
by the user), one per feature per the (b) protocol, each citing that
green run in its message, each locally verified (the `ir check` fast
gate on every changed source before the commit, `cargo build`, and
`stage4_milestone` 6/6 after it — 371.6 s and 371.2 s; the stage5f
fixpoint locally at the second head — green):

- **or-fallback usage** (`a686107`): the ~54 get-or-default
  guard-helpers collapse to `return <expr> or <default>` — the small
  readers (id_at/sd_at/fd_at/bd_at/line_at in analyze, cgen, mir,
  miran, modules, parser, ty; lexer's byte_at), the name/shape
  tables (builtin_name, kind_name twice, binop_name, unop_name,
  text, std_ret/arity/min/max/params/mutates, hd's string index),
  smap_name/smap_nbytes (the bounds guards stay — the id+1 overflow
  edge — with the or inside), lexer's float-literal
  `v = tonumber(...) or 0`, and modules.ir's propagation ladders
  (expand_expr's INDEX/BIN and TABLE_INDEXED arms, expand_stmt's
  WHILE/REPEAT/ITER_FOR tails and the NUM_FOR/IF-arm pairs through
  `A or B` — short-circuit evaluation is the original's guard
  order). `place_for`'s None-guard stays ON PURPOSE:
  `res_of_node`'s inferred return is the non-opt record
  (record-then-nil unification keeps the record), so the `T?` lhs
  the fallback needs is not there — the one adoption-site the
  typing refused, and the typing was right to. The gate
  scripts/f1-forbidden.sh deleted in this commit per the protocol
  (never wired into ci.yml).
- **and-chain usage** (`b704bcd`): 13 nested-if sites flatten into
  nil-test chains — span.ir's six-deep smap_get tower (the six
  locals + one flat six-name chain), smap_load's name probe,
  diag.ir's sort_entries pair, lexer's three (the underscore skip,
  the newline collapse, the \u{...} cap), parser's stop-set probe
  and the chunk-dump guard, analyze.ir's five (the os-exit probe,
  the narrow_from_cond funnel, moveck_callee_of's dispatch, the VAR
  drop's owning check, and moveck_expr_reads' guard+guard-helper
  pair — the guard-helper is gone, the lookup inlined as the chain's
  rhs so it still runs only when the name was moved). Only
  else-armed inner ifs were left nested (lexer's Eof/newline drops):
  flattening those would fire their else on a nil the original
  never reaches.

**Measurements** (git numstat 6ca5d6a..b704bcd / the emitted C /
the stage5f timing report, both stage5f runs on this machine):

| file | + | - |
|---|---|---|
| compiler/analyze.ir | 21 | 52 |
| compiler/ast.ir | 3 | 15 |
| compiler/cgen.ir | 7 | 31 |
| compiler/diag.ir | 6 | 8 |
| compiler/lexer.ir | 8 | 22 |
| compiler/mir.ir | 3 | 15 |
| compiler/miran.ir | 2 | 10 |
| compiler/modules.ir | 9 | 53 |
| compiler/parser.ir | 14 | 58 |
| compiler/span.ir | 18 | 36 |
| compiler/stdfn.ir | 6 | 30 |
| compiler/token.ir | 2 | 10 |
| compiler/ty.ir | 2 | 10 |
| scripts/f1-forbidden.sh | 0 | 30 |
| **total** | **101** | **380** |

stage2.c: **10,247,912 -> 10,228,743 bytes (-19,169, -0.187%),
363,874 -> 363,208 lines (-666)**; the D2/D3 binaries
5,286,552 -> 5,274,232 bytes. The bootstrap legs (baseline head ->
adoption head, same machine, one run each): stage1 37.5 -> 37.4 s,
stage2 77.5 -> 75.6 s, stage3 70.8 -> 68.0 s — the front-end legs
run ~2-4% faster on the 279-line-smaller source, within run-to-run
noise but directionally consistent with (d)'s #3.

**Fixpoint re-verified**: locally — stage5f 2/2 at the adoption
head (stage2.c == stage3.c, 10,228,743 bytes; the strict
-Werror -pedantic pass clean; the corpus agreement and the seed
self-sufficiency step inside the same run), and stage4_milestone
6/6 on both usage heads. The CI re-verification (the push runs the
four jobs on each head) is STAGED, not run: the sandbox recycled
between sessions and the untracked push-token file outside the repo
did not survive it — the branch and zips are ready, the pushes wait
on the token being re-provided (SELFHOST_NOTES has the exact
commands). Watch `bootstrap` FIRST — stage2.c moves with the
source, so stage2.c == stage3.c must re-hold on the new bytes, then
the strict pass, the corpus agreement with the two l6 F1 cases, and
the seed step — then `quick-tests`; `build` and `stage5-runtime`
cover the untouched Rust side.

**Estimate disclosure (the 50% rule, stated before the first
commit)**: the site counts held (54 or-fallback sites vs ~50
estimated, 13 and-chain sites vs ~13); stage2.c held (-0.187%
inside the -0.1..-0.3% band); the leg times held (unchanged within
noise); the commit shape held (2 usage + 1 record). The numstat
line counts did not — commit 1's deletions 297 vs ~200 (+48.5%,
inside the band by a hair) and commit 2's 83 vs ~36 (+130%, OVER)
— F0's (j) lesson repeating on a smaller stage: every re-indented
line counts as one deletion and one insertion, and the flattened
tower's record literal, the else-armed bodies kept whole, and the
relocated comments are exactly that churn. The payload itself —
the guard lines and guard-helpers actually deleted — matches the
site counts. Disclosed at the record commit, after the fact,
because the pre-work estimate priced the sites, not their
re-indentation.
