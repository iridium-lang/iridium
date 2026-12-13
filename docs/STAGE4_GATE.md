# STAGE4_GATE — the Stage 4 decision gate (after slice 4d)

Where we stand: 4a (name resolution, scopes, module expansion), 4b
(types and inference), 4c (flow narrowing) and 4d (stdlib call
validation) are ported, differential-tested byte-identically on all
three tiers (tree interpreter, MIR interpreter, native build) against
the Rust oracle, and committed (24 Stage-4 commits so far). Every
diagnostic the plan assigns to 4a–4d is compared in full; the only
filtered codes are 4e/4f's (IR0382/IR0384 moveck, IR0390, IR0502,
IR0503). This document is the decision gate the plan called for:
the measured facts, the 4e design, the front-end-milestone option,
and a recommendation. No 4e work has started.

## (a) .ir line counts, Stage 0 → 4d, vs the plan's estimates

Per file, today:

| file | lines | ported in |
|---|---|---|
| compiler/token.ir | 162 | Stage 1 |
| compiler/ast.ir | 286 | Stage 3 |
| compiler/span.ir | 339 | Stage 1 |
| compiler/diag.ir | 490 | Stage 1 |
| compiler/stdfn.ir | 330 | 4a (94) + 4b (136) + 4d (330) |
| compiler/ty.ir | 547 | 4b |
| compiler/lexer.ir | 1,275 | Stage 2 |
| compiler/modules.ir | 1,001 | 4a |
| compiler/parser.ir | 2,382 | Stage 3 |
| compiler/analyze.ir | 4,244 | 4a (1,783) + 4b + 4c + 4d |
| **total** | **11,056** | |

Slice-by-slice against the plan (net new .ir lines; the plan's
estimates are STAGE4_PLAN.md's):

| slice | plan | actual | delta |
|---|---|---|---|
| 4a | ~2,600 | 2,927 | +12% |
| 4b | ~2,400 | 2,519 | +5% |
| 4c | ~500 | 352 | −30% |
| 4d | ~700 | 373 | **−47%** |
| 4e | ~4,400 | — | (the decision below) |
| 4f | ~600 | — | — |
| Stage 4 total | ~11,200 | 6,171 (through 4d) | on track: plan 4a–4d ≈ 6,200 |

4d came in 47% under its estimate — inside the 50% stop-and-report
threshold, but close to it, so: the reason is that 4b had already
paid the shared plumbing (arity_err, expr_ty, the RES `std` rows, the
sugar resolution, the dumps) and 4d's table rows are dense (several
values per line). Nothing was deferred: every std function's arity,
parameters and mutating-ness is ported and pinned.

The Rust-side estimate was less accurate: the plan said ~1,200 lines
of harness/dumps/batteries for Stage 4; measured so far ~3,600
(stage4.rs 2,5xx, the selfhost drivers, dump.rs) — 3× over, because
the batteries and mutation checks grew far beyond the plan's sketch.
That cost is real (suite runtime, see (b)) but it bought the
mutation-checked, three-tier, byte-identical guarantee.

## (b) Performance (this container; steps = bisected --max-steps minima)

**Input A: `crates/ir-hir/src/analyze.rs`** (106 KB, 2,620 lines,
557 res rows, 1,014 ty rows, 1,732 diagnostics — the repo's biggest
source file):

| tier | lex | parse | full check (lex+parse+expand+analyze+dumps+render) |
|---|---|---|---|
| Rust oracle `ir check` | — | — | 0.019 s |
| .ir, native (best of 5) | 1.41 s | 1.91 s | 3.03 s |
| .ir, tree interpreter | ~4.8M steps | ~8.3M | ~29.7M steps (12.8 s) |
| .ir, MIR interpreter | ~7.0M steps | ~10.3M | ~28.0M steps (4.0 s) |

Depth need: ~660 nested frames (both interpreter tiers; native runs
use IRR_MAX_DEPTH=16384; `ir run` must be given --max-depth
explicitly — its 512 default is too small).

**Input B: the self-hosting source itself** (compiler/analyze.ir,
4,244 lines, whose requires expand the whole module graph into the
analysis arena — ~10k lines of AST, 16,067 res rows, 25,535 ty rows,
clean):

| tier | lex (one file) | parse (one file) | full check (graph expanded) |
|---|---|---|---|
| Rust oracle `ir check` | — | — | 0.285 s |
| .ir, native (best of 5) | 2.04 s | 2.46 s | 24.32 s |
| .ir, tree interpreter | ~5.3M steps | ~9.2M | ~280M steps (117 s at a 300M budget) |
| .ir, MIR interpreter | ~8.0M steps | ~12.0M | ~305M steps (30 s) |

Two corrections and one consequence, recorded in SELFHOST_NOTES:
- The 4b/4c notes' "4.9 s"/"5.6 s" self-check times were
  single-file numbers — the harness self-check never actually
  expanded the module graph until the 4d bug fix (the input sat where
  `require("./parser")` could not resolve; both sides failed the
  same IR0102 and compared byte-identically on ~40% of the intended
  arena). The full-graph run was already ~23.4 s at 4c; it is 24.32 s
  now — 4d's own cost is +4% on a +3% bigger input, i.e. linear.
- The ~300M-step interpreters-on-self-source number puts the
  self-check permanently outside the 5M default budget: it stays
  native-only in the harness (as it always was), and every 4e/4f
  increment grows it roughly proportionally (see (d) risks).
- The stage4 suite now runs ~253 s (17 tests, three tiers per case,
  77-case 4d battery included); the biggest single contributors are
  the corpus differentials and the (now full-graph) self-check.

## (c) What cost real time so far, and what would hurt in 4e

Language limitations (chronic, all worked around, all now load-bearing
conventions — SELFHOST_NOTES has the full list):

1. **No maps/dictionaries.** Every keyed structure is a hand-rolled
   bucket table or name-sorted row set (res table, type table,
   local_fn_decls, scopes, narrowing frames, namespaces). This was
   the single biggest 4a design cost (probes + two redesigns) and a
   constant tax since. **4e impact: LOW–MEDIUM** — MIR ids are dense
   ints (places/operands/blocks/stmts are plain arenas); the analyses
   need per-block bookkeeping that parallel int/bool arrays cover.
   The one map-shaped corner (borrow regions keyed by creation stmt)
   fits the proven keyed-rows pattern.
2. **Arrays are nilable, 1-based, and there are no 2D arrays.**
   Every read goes through a typed funnel (`P.id_at`); the price is
   ~15% of all .ir lines. **4e impact: MEDIUM–HIGH** — the
   definite-init in/out sets are exactly a blocks×locals bool matrix:
   a flat pre-grown bool[] with `b * nlocals + l` index math, every
   access through a funnel. An index bug is a silently-wrong row (the
   --emit=mir byte-diff and the mutation checks are the safety net).
3. **Records move on field extraction; no closures.** The
   state-record-as-first-parameter discipline; drivers do nothing at
   top level. **4e impact: LOW** — the pattern is entrenched and the
   analyses are naturally state-machine-shaped (one MIR record, all
   phases as functions over it).
4. **`local t = { }` writes out of range panic (IR0603).** Only
   pre-grown or append writes are safe. **4e impact: MEDIUM** — the
   work arrays (in/out sets, reachability bitsets, worklists) must be
   pre-grown at function entry; append-only will not do.
5. **`and`/`or` are bool-only (no ternary), `..` needs provable
   strings, ints stringify via tostring().** Constant friction,
   ~10–15% verbosity in diagnostic-heavy code. **4e impact: LOW**
   (the MIR printer is fixed strings + int ids).
6. **Definition before use; no forward references.** **4e impact:
   LOW–MEDIUM** — the four analyses are independent of each other;
   lowering is one recursion.
7. **Interpreter budgets.** --max-depth defaults to 512 (the analyzer
   needs ~660+); the step budget needs explicit flags for anything
   .ir-sized; native reads IRR_MAX_DEPTH. **4e impact: MEDIUM** —
   lowering recurses over the AST on top of analysis frames; a 4e-1
   probe must measure the new depth (expect ~1,000–1,400 on the
   self-source; fine natively, native-only anyway for big inputs).

Compiler/tooling bugs that cost real time (all fixed with regression
tests; the standing rule — plain bugs fixed directly, no behavior
changes — held every time):

- Stage 1: two latent driver/analyzer bugs flushed out by the leaf
  ports. Stage 3 prep: annotated top-level params ignored (IR0303
  cascades), the renderer double-printing shared source lines, the
  native depth budget not configurable.
- 4b (Rust): `Cx::top_scope` parameter leak — one function's params
  leaked into later functions' scopes.
- 4c (Rust): the arm-nested `local function` ICE — `Global(
  globals.len())` one-past-the-end panic, exit 101 with no
  diagnostic.
- 4d (harness): **the self-check never expanded the module graph**
  — the test passed vacuously at ~40% coverage for three slices, and
  it corrupted the recorded perf numbers. Found only because the 4d
  perf numbers disagreed with the notes. This is the bug class that
  should worry 4e most: a differential that passes because BOTH
  sides fail identically. The 4e harness must assert the MIR dump is
  non-trivial (block count, stmt count) for every corpus case, the
  way the self-check now asserts its res-row count.
- 4d (my tooling): measurement scripts reading stale stderr after a
  failed `/usr/bin/time` invocation, and an `ir run` argument-order
  mistake (`run FILE --opts -- ARGS`, not options-first) — ~30 min
  combined, both lessons now in the notes.

## (d) A concrete 4e design, estimate, and risks

**Scope** (crates/ir-mir): lib.rs 811 (the MIR data structures),
lower.rs 1,670 (AST → MIR, the CFG construction), analysis.rs 823
(the four dataflow analyses). printer.rs 52 already exists as the
oracle (`ir check --emit=mir` — byte-diff it BEFORE comparing any
diagnostics; a full-output oracle catches divergence earlier than
diagnostics ever can). interp.rs 1,533 is Stage 5, not 4e.

**Design (the established arena pattern, no new mechanisms):**

- `compiler/mir.ir`: places (pl_kind 1–4 Local/Global/Field/Index,
  pl_base, pl_field via a name-interning row set, pl_index, pl_lo/hi),
  operands (op_kind Copy/Move/Const + const payload rows),
  statements (st_kind 1..N pinned to Rust's Stmt variants by an
  exhaustive match, args/items as sibling chains), terminators,
  blocks as stmt ranges, per-function arrays (local names/spans/
  owning/tys/params). Kind tables pinned like token/ast/ty.
- Lowering: one recursive descent over the parser arena producing
  MIR rows, porting lower.rs's CFG decisions statement by statement
  (if-diamonds, loop headers, `and`/`or` short-circuit splits,
  repeat-until, break/continue mid-block, synthesized exit blocks).
  Port invariant: lowering never panics — a surprise degrades to a
  benign node exactly like Rust; any divergence is investigated, not
  papered over (a Rust lowering panic would be a bug + regression
  test under the standing rule).
- The four analyses as plain array algorithms: definite-init = forward
  dataflow, intersection meet, in/out as pre-grown flat bool[]
  (blocks×locals), int-stack worklist, tri-state for unreachable
  blocks (init[] + reachable[]), guard 1000; partial-moves = per-block
  moved-path row sets (root local + field chain), value leaves copy,
  `feeds_projection` chain rule, SetField re-initializes;
  iterator-invalidation = snapshot tracking → GetIndex use blocks →
  loop membership by fwd+bwd reachability (bool[] per block) → writes
  to the source root; borrow-conflicts = NLL live regions (fwd ∩ bwd
  reachability from creation to last use), Move-family conflicts only.
- Harness: --emit=mir byte-diff + the four codes' stderr + the
  memory/ UI battery + new cases (uninitialized-in-branch, partial
  move + reinit, projection chains, mutate-during-iteration variants,
  move-while-borrowed, post-break writes) + the gating check (HIR
  errors ⇒ NO MIR output on either side) + non-triviality assertions
  on every case + the usual mutation checks.

**Slicing (each ends with a stop):**
- **4e-1**: mir.ir data structures + lowering + the --emit=mir
  byte-diff over the whole corpus. The big one.
- **4e-2**: definite-init (IR0390) + partial moves (IR0384-MIR).
- **4e-3**: iterator invalidation (IR0502) + borrow conflicts
  (IR0503); docs + gate.

**Estimate:** measured .ir:Rust ratios are 1.59× (analyze.rs),
1.76× (modules.rs), 0.8–1.1× (table-heavy files). lower.rs +
analysis.rs + lib.rs's data half ≈ 3,000 Rust lines → **~4,400–5,500
.ir lines** (the plan's ~4,400 sits at the optimistic end because
lib.rs compresses into kind tables well), **12–18 commits**, i.e. 4e
is comparable to 4a+4b combined and 4e-1 alone is a 4a-sized slice.

**Main risks:**
1. Size/duration — the honest risk. Mitigation: the 4e-1/2/3 split
   with stops; nothing in 4a–4d is throwaway if halted mid-way.
2. The --emit=mir oracle is strict: every lowering decision
   (synthesized block ids, span orderings, operand placement) is
   load-bearing; expect a long tail of small diffs in 4e-1. This is
   also the strength — it is the project's strongest differential.
3. 2D index-math bugs (silent wrong rows) — funnels + mutation checks
   + the byte-diff; and the vacuous-test bug class — non-triviality
   assertions everywhere.
4. Self-check growth: the input grows ~45% → ~35–40 s native per
   full-graph run, ~450M interpreter steps (native-only, unchanged
   policy); the stage4 suite grows to roughly 5–6 minutes.
5. Depth: measure in a 4e-1 probe before committing to the recursion
   shape; the interpreter tiers' budgets may need one more bump.

## (e) The minimal "front-end self-hosted" milestone, today

What exists: `check-driver.ir` already implements `ir check`'s front
end byte-identically — read → lex → parse → expand requires → analyze
→ resolve-stable + types-stable dumps → rendered diagnostics → exit
code — on all three tiers, for every 4a–4d code, proven over the
whole corpus (that is precisely what the 4a–4d differential has been
doing for four slices).

What is still missing for a full `irc check`: the ownership half
(moveck IR0382/IR0384-HIR = 4f; the four MIR analyses = 4e),
--show-modes (4f), --emit=mir, and the CLI conveniences (--json,
--color, --deny-warnings, `ir explain`).

**Handover mechanics that work today, with small glue and no new
language features:** a thin wrapper (a shell script, or ~100–150
lines of Rust) implements `irc check FILE` as:
1. Run the native-built check-driver.ir on FILE → keep its stderr
   (all front-end codes) and exit status.
2. If the front end is clean, run Rust `ir check FILE` and keep ONLY
   the 4e/4f blocks from its stderr (IR0382/IR0384/IR0390/IR0502/
   IR0503 — literally the filter the harness uses today), appended
   in emission order; exit 1 if anything errored.
3. --emit=resolve-stable / types-stable pass through from the .ir
   side directly (byte-identical by construction).

The correctness argument is exactly the harness's: the .ir front end
and Rust's front end are byte-identical on the whole corpus, so the
merged output equals what Rust `ir check` prints. **So yes — the
front-end milestone is already possible with a small amount of
glue.** What it is not: honest bootstrap. The .ir compiler cannot
check its own sources' move/init/borrow discipline (its own code
relies on those diagnostics passing — records-through-parameters is
exactly what IR0384/IR0503 police), the Rust binary remains a
load-bearing oracle, and a PURE-.ir CLI additionally needs either
os.exec (does not exist; a new feature, needing approval) or 4e+4f
ported.

## (f) Recommendation

**Continue with 4e — but as the three-stop split (4e-1/2/3), and
with the front-end milestone banked as the fallback at every stop.**

Reasons to continue:
1. Stage 5 needs `compiler/mir.ir` regardless (the MIR interpreter
   port executes the same arena). Deferring 4e defers the decision,
   not the cost.
2. True self-checking — the point of the whole effort — requires
   4e+4f. Stopping at the front-end milestone leaves the Rust binary
   load-bearing forever.
3. The measured ratios keep 4e bounded (~4,400–5,500 lines), and the
   --emit=mir byte-diff is the strongest oracle in the project.

Reasons the front-end milestone is a legitimate stopping point (and
why the stops matter): 4e is ~40% of Stage 4's entire estimate in one
slice, the suite is already ~4 minutes, and the wrapper above ships a
usable, honest-enough `irc check` now. The one real tax of stopping:
the wrapper's merged output must be re-verified whenever either side
changes, and every future language feature keeps being written twice
(Rust + .ir) — which is already the working mode, so it is
continuity, not change.

**Stage 5 (driver) in each case:**
- If 4e+4f complete: Stage 5 ports ir-mir's interpreter (interp.rs
  1,533 → ~2,400 .ir) + stdexec (503 → ~700) + the driver CLI in .ir
  (arg parsing over os.args; run/build/check). Native codegen STAYS
  Rust/Cranelift — `ir build` compiles .ir through the Rust backend —
  so the bootstrap endgame is: the .ir compiler, natively built by
  the Rust backend, checking its own sources end to end, with the
  Rust binary remaining only as the codegen backend and differential
  oracle.
- If we stop at the front-end milestone: Stage 5 is the wrapper
  `irc` (front end from the .ir side, ownership half delegated to
  Rust) plus driver conveniences; the MIR analyses and interpreter
  stay Rust indefinitely, and the self-hosting claim stays partial
  (front end only).

Decision requested: proceed with 4e-1 (mir.ir + lowering + the
--emit=mir byte-diff), or bank the front-end milestone and stop.
