# STAGE4_PLAN — HIR and semantic analysis: scoping report

Stage 4 ports everything between parsing and execution that produces
user-facing **compile-time** diagnostics: `crates/ir-hir` (name
resolution, type inference, narrowing, modes, move checks), the
driver's module expansion (`crates/ir-driver/src/modules.rs`), and
`crates/ir-mir`'s lowering + ownership analyses (definite-init,
partial moves, iterator invalidation, borrow conflicts). **No .ir code
in Part A** — this document is the whole deliverable, per the Stage 4
brief. Implementation waits for approval.

What was read for this report: `crates/ir-hir/src/{lib,analyze,stdfn}.
rs` (stdexec.rs is runtime-only, Stage 5), `crates/ir-mir/src/
{lib,lower,analysis,printer}.rs`, `crates/ir-driver/src/{main,modules}.
rs`, `crates/ir-diag/src/lib.rs`, the UI corpus, `tests/stage3.rs`,
`docs/{USAGE,SELFHOST_NOTES}.md`. Git status: clean at repo root and
in iridium-main; one stray tracked file found and removed (see the
prep commit) — `smoke-tmp.txt`, a `bootstrap-smoke.ir` scratch output
accidentally committed in `dd1c076`.

## The pipeline being ported

`ir check FILE` today (main.rs:331–403):

```
read → lex → parse → [expand_requires] → hir::analyze →
  (if no errors) mir::lower_program → mir::analysis::analyze →
  render diagnostics (order = emission order) → --show-modes
```

Fidelity constraints the .ir port must reproduce exactly:

- **hir::analyze runs even on parse-error inputs** (only the MIR half
  is gated on a clean front end), so error-recovered ASTs flow through
  name resolution and produce IR0101 cascades (see
  `ui/compile-fail/missing-end.stderr`). The .ir analyzer must consume
  the same recovered arena AST, never panic.
- **Diagnostic order is emission order** — no sorting anywhere. The
  rounds structure of `analyze()` (intermediate-round diagnostics are
  *discarded*; final rounds run functions in fid order — each
  `check_block` then `moveck_fn` — then the main chunk's
  `check_block` then `moveck_block`) defines the byte order of stderr.
  The port must replicate the round structure and per-function call
  order exactly.
- **MIR diagnostics come per function in `definite_init →
  partial_moves → iterator_invalidation → borrow_conflicts` order**
  (analysis.rs:33–42), after all HIR diagnostics, and only when the
  HIR produced no errors.

## (a) Inventory of every diagnostic emitted after parsing

Codes registered but **never emitted anywhere** (out of scope —
implementing them would be a new feature): IR0420, IR0421, IR0510,
IRW0103, IRW0104, IRW0105, IR0099. Runtime codes (IR0601, IR0602,
IR0603, IR0605, IR0620 and the interpreters' runtime re-emissions of
IR0303/0304/0382/0410/0440/0604) are Stage 5, not Stage 4.

### HIR — crates/ir-hir/src/analyze.rs (runs on every parse)

| code | emitter (function / arm) | notes | difficulty |
|---|---|---|---|
| IR0008 | `check_stmt` `S::Break` | loop_depth == 0 | easy |
| IR0009 | `check_stmt` `S::Continue` | same | easy |
| IR0001 | `check_expr` `Expr::Function` | "closures not implemented" reuse of the syntax code | trivial |
| IR0101 | `check_stmt` `S::Drop`; `check_expr` `Expr::Var`; `check_expr` `Expr::Is` (unknown type name) | needs `closest()` (edit distance ≤ 3, first-best-wins) over `all_names()` — **candidate order = scopes outermost→innerest, names sorted within each scope, then globals in table order** | medium |
| IR0301 | `check_expr` `Expr::Bin` Add/Sub/Mul | int/float mix | easy |
| IR0302 | `check_expr` `Expr::Bin` Lt/Gt/Le/Ge | comparison mismatch | easy |
| IR0303 | `check_expr` Index (non-int index); `check_expr` MethodCall (receiver shape); `check_std_args` (param type, mutating-fn-on-temporary); `arity_err` (tostring/tonumber/copy, std min/max); `check_user_call` (arity, arg type) | 6 shapes, the busiest code in the analyzer | hard |
| IR0304 | `check_call` (Local/Global/Field/other callee not a function); `check_builtin_call` (ipairs outside `for..in`) | | medium |
| IR0305 | `check_stmt` `S::Local` | annotation vs init mismatch | easy |
| IR0306 | `check_stmt` `S::Assign` | record shape reassign (SPEC §4) | medium |
| IR0382 | `moveck_expr_reads` `Expr::Var` | use-after-move; whole moveck pass runs in the final round only | medium |
| IR0383 | `check_builtin_call` `Builtin::Copy` | copy of copy type; carries the only `.suggest()` in the analyzer | easy |
| IR0384 | `moveck_stmt` `S::Drop` | drop of an already-moved name (the *HIR* half of 0384; the MIR half is below) | medium |
| IR0410 | `check_expr` Field (missing field, non-record base); `check_expr` Index (record indexed by position) | missing-field variant needs sorted field list in the note + suggestion | medium |
| IR0440 | `check_expr` MethodCall (no such method) | suggestions + "defined methods" note; method list is **sorted, deduped** across all namespaces | medium |
| IR0604 (static) | `check_expr` Bin (generic + concat), Un, Index (non-indexable), Table (heterogeneous elements) | the *type-checking* BAD_OPERATIONs; the same code also exists at runtime (Stage 5) | medium |

### Driver — crates/ir-driver/src/modules.rs (before analysis)

| code | emitter | notes | difficulty |
|---|---|---|---|
| IR0102 | `Loader::require_expr` ×3 | circular require / cannot load / module has no exports. Also propagates the *module's own* parse diagnostics. Requires file IO, path normalization, re-parsing module files into the same arena, and a rename pass (incl. the synthesized past-end spans for export vars — modules.rs:403–425) | hard (fidelity, not algorithm) |

### MIR — crates/ir-mir/src/analysis.rs (only when HIR is clean)

| code | emitter | algorithm | difficulty |
|---|---|---|---|
| IR0390 | `check_definite_init` | forward dataflow, **intersection** meet, per-block transfer, unreachable blocks skipped, one-error-per-local break, guard 1000 | hard |
| IR0384 | `check_partial_moves` (+`emit_partial`) | per-basic-block straight-line moved-field sets; value-typed leaves copy (SPEC §3.2); `feeds_projection` chain rule; SetField re-initializes | hard |
| IR0502 | `check_iterator_invalidation` | DeepCopy snapshot → GetIndex use blocks → loop membership by forward+backward reachability → writes to the source root | hard |
| IR0503 | `check_borrow_conflicts` | NLL-style live region (fwd ∩ bwd reachability from creation to last use), Move-family conflicts only | hard |

`lower.rs` itself emits nothing (a lowering panic would be an IR0900
ICE — in practice the driver does not catch it, so **lowering must
never panic**; that is a port invariant, not a diagnostic to port).

## (b) Data structures in .ir

Everything is the Stage 2/3 pattern: one module-level state record per
compiler phase, parallel primitive arrays inside it, mutated only
through functions that take the record as first parameter. No maps, no
closures, no records-of-records across boundaries. Specific designs:

**Ty (`compiler/ty.ir`, new).** A type arena mirroring the AST arena:

- `tk: int[]` — kind id, pinned table: 1 Int, 2 Float, 3 Bool, 4 Str,
  5 Nil, 6 Unknown, 7 Opt, 8 Array, 9 Record, 10 Func, 11 Enum.
- `ta: int[]` — payload: element type id (Opt/Array) or FuncId (Func).
- `ts: string[]` — Enum type name.
- Record fields as chained rows in a global field table
  (`rf_name: string[]`, `rf_ty: int[]`, `rf_next: int[]`), head in
  `trf: int[]`, **inserted name-sorted** because Rust's
  `Ty::Record(BTreeMap)` iterates alphabetically and `Ty::show` prints
  that order (diagnostics text depends on it). Kinds 1–6 are
  pre-allocated ids 1–6 (int/float/bool/str/nil/unknown singletons,
  like `T.Int` in ast.ir).
- `ty_eq`, `ty_unify`, `ty_show`, `ty_is_copy` ported literally from
  lib.rs (note `eq_kind`'s Unknown-ness rule and `unify`'s `T and T?
  → T?` arm).

**Res (4 payload arrays).** `r_kind` (1 Global, 2 Local, 3 Builtin, 4
NsFunc, 5 Std, 6 Error), `r_a`, `r_b`, `r_s` (NsFunc's `ns.name`
string; Builtin/Std ids are pinned integer tables — StdFn's
discriminant order already exists in `stdfn.rs::ALL` and is shared
with the native runtime, so compiler/stdfn.ir reuses the same numbers,
pinned by a Rust test like the token-kind tables).

**ResTable / TypeTable (span-keyed).** `SpanKey = (file, lo, hi)`.
Rows live in flat parallel arrays (`k_file/k_lo/k_hi` + payload) and
are found through a **per-file bucket index**: `file_base: int[]`
(prefix sum of file_len+1 per file id) + `bucket_head: int[]` indexed
by `file_base[fid] + lo`, chains through `k_next_lo` for rows sharing
the same (file, lo) — chains are tiny (≤ nesting depth at one byte
offset). `set` overwrites an exact (file,lo,hi) match else appends;
`get` walks the chain. O(1)-ish per op, no maps needed. The stable
dump sorts rows once at dump time (merge sort over row ids, n ≈ node
count). The same bucket design backs `local_fn_decls` (SpanKey →
FuncId).

**Scopes + moved sets.** Flat rows `sc_name/sc_res_*` kept **sorted by
name within a frame** (Rust's `BTreeMap` iteration order feeds
`all_names()` and ties in `closest()`), frames = `fr_start: int[]`
row-count stack: push = record row count, pop = truncate. The `moved`
maps live in the same Rust `Scope`, so a second row set `mv_name/
mv_lo/mv_hi` shares the same frame stack. `is_moved`'s
shadow-aware-scan (stop at a scope that declares the name) ports
directly over the frame ranges.

**Narrowing frames.** Rows `n_fn` (−1 = main chunk), `n_idx`, `n_ty`,
`tombstone` flag per row (clear_narrow kills rows in *all* frames);
frames = row-count stack, exactly mirroring the Rust
`Vec<BTreeMap<(Option<FuncId>, LocalIdx), Ty>>`.

**Funcs / globals / locals.** `fn_name/fn_span_lo/hi/fn_ret/fn_body`
(body = arena BLOCK node id — no cloning, unlike Rust), locals in flat
`loc_*` arrays addressed by `fn_loc_start/fn_loc_end` ranges (the
rounds' "truncate to params" = resetting the end index), params flat
`fnparam_local` ranges, modes `fnmode_mode` ranges (1 Read / 2 Mutate
/ 3 Consume). Globals `glob_*` with truncate-to-hoisted. Namespaces:
`ns_name` sorted + per-ns method rows sorted (BTreeMap² iteration
order decides which namespace wins a method-name scan).

**MIR (`compiler/mir.ir`, slice 4e).** Three more arenas over the
same pattern: places (`pl_kind` Local/Global/Field/Index, `pl_base`,
`pl_field`, `pl_index`, `pl_lo/hi`), operands (`op_kind` Copy/Move/
Const + const payload), statements (`st_kind` 1..16 matching Rust's
`Stmt` variants, fixed slot semantics, arg/item lists as sibling
chains or start/len ranges), plus per-function arrays
(`local_names/spans/owning/tys/params`, blocks as stmt ranges +
terminator arrays). The four analyses are then plain array algorithms:
bool work arrays for init sets and reachability, int stacks for
worklists, small per-root field-name lists for partial moves.

**Module expansion (`compiler/modules.ir`, slice 4a).** Requires the
Stage 2/3 lexer+parser modules (memoized require, one arena: module
files are parsed into the *same* parser record, appending node rows).
The rename pass rewrites NAME rows' `sval` in place; export records
synthesize one-past-end spans exactly as modules.rs:403–425 does
(collision-free by construction). Path `normalize` is a split-on-"/"
stack walk. Cycle stack + memo are small parallel arrays.

**Probes before 4a code.** A one-commit probe (like Stage 3's) on all
three tiers: bucket-table set/get/overwrite; sorted-insert rows with
truncate-restore frame stacks; Ty arena with record unify/show across
function boundaries. Cheap insurance against a new boundary surprise.

## (c) MIR analyses as written, or an AST equivalent?

**Verdict: port the MIR lowering and the four analyses as written. Do
not substitute an AST-level reimplementation.** Reasons:

1. **IR0384's semantics ARE the basic-block partition.** The moved-set
   resets at every basic block boundary: `local t = r.tags` then
   `take(r)` in one straight line errors; the same two statements
   split across a branch does not (the use sits in another block). An
   AST walk would have to re-derive the same partition — i.e.
   re-implement lowering's control-flow decisions (if-diamonds, loop
   headers, `and`/`or` short-circuit splits — Stage 2 showed these
   create extra blocks, repeat-until, break/continue mid-block) just
   to know where to reset. Porting lowering once is cheaper and exact.
2. **IR0390 depends on CFG details with no syntactic counterpart**:
   unreachable blocks stay None and must not poison joins (code after
   a mid-block `return`), the entry block re-intersects with params,
   and the per-statement replay order defines which use reports first
   (one-error-per-local break). A structured AST walk agrees on simple
   cases and diverges in exactly the corners the corpus and fuzz
   inputs reach.
3. **IR0502/IR0503 are genuinely reachability-based.** Loop membership
   via fwd∩bwd reachability places statements *after a `break`*
   outside the loop although they are syntactically inside the body;
   NLL live regions are defined on the CFG. Any AST equivalent
   approximating these is a behavior change, which Stage 4 forbids.
4. **The lowering is not throwaway.** Stage 5 (MIR interpreter port)
   needs `compiler/mir.ir` anyway; the `--emit=mir` text printer gives
   4e a byte-exact oracle that is much stronger than comparing only
   the four diagnostics.

No diagnostic behavior changes anywhere in Stage 4.

## (d) Slice plan

Oracle additions (Rust side, each documented in docs/USAGE.md like the
Stage 2/3 dumps; the .ir side must reproduce them byte-for-byte):

- `ir check FILE --emit=resolve-stable` — resolutions section: one
  row per ResTable entry, sorted by (file, lo, hi):
  `RES file lo hi <shape>` where shape is `global N` / `local F N` /
  `builtin NAME` / `ns NS.METHOD` / `std FULLNAME` / `error`; then
  `funcs` (id, name, span, params: local idx + name + span), `globals`,
  `namespaces`, `enum_types` sections. Dumped even when analysis
  errors (mirrors `ir parse` dumping recovered ASTs).
- `ir check FILE --emit=types-stable` — type-table rows sorted by
  span key (`TY file lo hi <ty>` with `ty_show` text), plus per-func
  ret and local types, and global types.
- 4e reuses the existing `--emit=mir` printer output as its oracle.
- 4f reuses `ir check --show-modes` text as its oracle.

Slices (each: commit-per-logical-unit, `cargo test --workspace` green,
harness in `crates/ir-driver/tests/stage4.rs` growing per slice,
mutation-checked):

**4a — name resolution, scopes, module expansion** (~2,600 .ir lines:
analyze.ir skeleton + hoisting + scopes + Var/Drop/Break/Continue +
closest/edit_distance; modules.ir ~900 of those). Diags: IR0101,
IR0102, IR0008, IR0009. Acceptance: differential over the full corpus
(all UI compile-fail/run-pass/memory/modules cases, all examples, the
fuzz corpus) comparing `ir check --emit=resolve-stable` stdout +
rendered stderr + exit code, small inputs on three tiers, plus a
dedicated battery (undefined with/without suggestions, shadowing,
drop-undefined, module cycle/load-fail/no-exports, memoized diamond
requires). Mutation check: flip one resolution row / one suggestion →
diff must fire.

**4b — types and inference** (~2,400 .ir: ty.ir ~400, analyze.ir
check_expr/check_stmt typing + the multi-round fixpoint + arg-type
propagation + return-type collection + record shapes). Diags: IR0301,
IR0302, IR0303 (user-call shapes), IR0304, IR0305, IR0306, IR0410,
IR0440, IR0604-static, IR0001-closure. Oracle: `--emit=types-stable`.
Acceptance: same corpus + battery (every code above, the lib.rs test
suite's shapes as .ir sources: golden account example, index typing
`int?`, tostring-arg mismatch, namespace classes, unknown-typed
recursion). Round-structure fidelity is the acceptance core: error
inputs must produce byte-identical stderr (round discarding).

**4c — narrowing** (~500 .ir). The SPEC §2.5 machinery: cond-derived
frames (if/else arms), early-exit rest-of-block frames (return/break/
continue/os.exit guards), iterfor body narrowing, clear-on-assign and
clear-on-redeclare, shadowing locals. No new codes — acceptance is the
lib.rs narrowing battery ported to .ir cases (each of the 9 tests
there) plus corpus diff. This slice is small but subtle; it is where
IR0604 emissions appear/disappear, so types-stable diff stays the
gate.

**4d — stdlib validation** (~700 .ir: stdfn.ir tables ~380 + call
paths). Diags: IR0303 std shapes (param type, arity min/max,
mutating-fn-on-temp), IR0304 ipairs-misuse, IR0383. Includes method
sugar (`s.upper()`, `xs.insert(v)`, append→insert), `math.pi/e`
constants, tostring/tonumber/copy/type_of builtins. Acceptance: battery
covering all 45 StdFn entries' arity/param edges (at least one right
and one wrong call each), corpus diff.

**4e — MIR lowering + the four analyses** (~4,400 .ir: mir.ir
lowering ~3,000, analyses ~1,400). Diags: IR0390, IR0384-MIR, IR0502,
IR0503. [STATUS: 4e-1 BANKED — mir.ir (2,738 lines) + mir-driver.ir
+ the six-test differential harness in stage4.rs; the whole corpus,
examples, battery, fuzz and the compiler's own sources byte-identical
to `ir check --emit=mir` on every tier that applies. 4e-2 BANKED —
compiler/miran.ir (993 lines): definite-init (IR0390) + partial
moves (IR0384-MIR) over the mir.ir arena, run by both drivers behind
the CLI's clean-front-end gate; the harness filter keeps both codes
in full (IR0384 split by message) with the phantom rule, a 31-case
battery with must/must-not assertions, a corpus split-counter and
mutation checks; irc's handover shrinks to 4f/4e-3. 4e-3 BANKED —
miran.ir grows to 1,468 lines (+497): iterator invalidation (IR0502)
+ borrow conflicts (IR0503) over the same arena, all four analyses
of analysis.rs now self-hosted in emission order; the harness keeps
both codes in full (the phantom rule now covers all four MIR codes;
what remains filtered is IR0382 + IR0384's HIR half + the
never-emitted IR0510), a 44-case battery, corpus counters for both
codes and mutation checks; irc's handover shrinks to IR0382 + IR0510;
stage4.rs gains a quick mode (STAGE4_FULL=1 for the full run). All
of 4e: 4,206 .ir lines against the plan's ~4,400. 4e is COMPLETE.] Oracle: `--emit=mir` byte-diff (catches divergence before
diagnostics do) + rendered stderr + the memory/ UI battery + new cases
(uninitialized-in-branch, partial move + reinit, projection chains,
mutate-during-iteration variants, move-while-borrowed, post-break
writes). Runs only on clean front ends — the harness must verify the
gating (a file with HIR errors produces *no* MIR output on both
sides).

**4f — modes, move checks, --show-modes** (~600 .ir). Mode inference
(read/mutate/consume scan), moveck pass (IR0382, IR0384-drop), consume
-mode call-site moves, find_param_use_span. Oracle: `--show-modes`
text + stderr diff. Acceptance: the memory/ UI battery + move-via-
call-arg, copy-avoids-move, double-drop cases.
[STATUS: 4f BANKED — analyze.ir 4,354 → 5,185 lines (+831 net vs the
plan's ~600, +39%, inside the 50% rule; the driver +24). The moved
sets, the mode scans, the moveck walk and the --show-modes dump are
ported arm for arm; the harness's LAST carve-outs (IR0382, IR0384's
HIR half, the never-emitted IR0510) and the phantom rule are deleted
— the full stdout (resolve + types + modes), stderr and exit codes
compare byte for byte on all three tiers; a 43-case battery with
must/must-not on codes AND modes lines plus the mutation checks; irc
check runs the whole of ir check with NO handover. One port-side
perf unit: the per-fn param-row memo (the self-check 41.4 s → 20.7 s
native). Stage 4 COMPLETE — docs/STAGE4_DONE.md, tag
selfhost-stage4-done.]

Totals: ~11,200 lines of .ir (vs Stage 3's 2,631 — a 4.3× stage), plus
~1,200 lines of Rust harness/dumps/batteries, an estimated 18–24
commits. Order is dependency-driven; each slice ends with a summary and
a stop for approval.

## (e) Performance risk

Base rates measured at Stage 3 on `analyze.rs` as input (106 KB,
25,500 tokens, 2,904 AST nodes, 697 parse diagnostics): native
lexer+parser 1.42 s; tree interpreter 35 s / 8.2 M steps; MIR
interpreter 21 s / 10.2 M steps; recursion ~670 levels.

The analyzer does ~6–10 equivalent full-tree walks (two function
rounds + propagation + C0 + final rounds, each with check + moveck +
modes + ret-collection sub-walks), so the honest expectation for the
full `check` pipeline on `analyze.rs`:

- **native: ~3–6 s** (lexer 1.0 s + parser 0.4 s + analyzer ~1.5–3 s
  + modules/MIR ~0.5–1 s). Fine.
- **interpreters: ~25–40 M steps, 2–5 minutes** per tier. Per the
  Stage 4 brief, big files run **native-only**; interpreters cover the
  UI corpus and mid-sized files (inside the 5 M default, as at Stage
  3).
- Depth: expression checking recurses with the AST (~1–2 frames per
  nesting level on top of the parser's 3) — keep the Stage 3 budgets
  (`--max-depth` 16384 / `IRR_MAX_DEPTH`), and 4a will measure the
  real number.

Near-linearity holds with the proposed arenas: bucket-table lookups
are O(chain)≈O(1); scopes and narrowing are row ranges; the MIR
analyses are linear in MIR size except the definite-init fixpoint
(O(rounds × blocks × locals) — blocks are dozens, locals hundreds at
most) and the reachability walks (O(blocks²) worst case, tiny in
practice). Two non-linear spots to watch, both error-driven only:
`closest()` costs O(names × len²) per IR0101 (697 diagnostics on the
big file ≈ a few million char ops — acceptable), and
`find_param_use_span` rescans a body per wrong-arg diagnostic. If the
native full-pipeline number lands above ~10 s on `analyze.rs`, the
fallback is targeted profiling inside 4a/4b before any redesign.

## (f) If the full port is too large

Recommended fallback order (stop at the first approved boundary):

1. **Preferred: stop after 4f minus 4e** — i.e. complete 4a–4d + 4f,
   leaving only the four MIR analyses (IR0390, IR0384-MIR, IR0502,
   IR0503) in Rust. Every *front-end* diagnostic is then
   self-hosted; the MIR family stays on the Rust side. This is
   coherent because 4e is also the only slice whose output Stage 5
   depends on, so deferring it defers that decision too.
2. **Minimum credible: stop after 4d** (front-end self-hosting through
   stdlib validation). Move/init/borrow checks remain Rust-only.

Handover mechanics in either case: the self-hosted `check` driver
emits its diagnostics and, when clean, reports success only for the
checks it implements; the differential harness keeps using Rust `ir
check` as the ownership oracle and compares the .ir side only on the
ported surface (resolve/types dumps + the ported codes). Bootstrap
honesty: a compiler stopped at 4d/4f-minus-4e cannot fully check
itself — `ir check` on `.ir` sources that rely on move/borrow checks
passing would need the Rust checker as an oracle, so true
self-hosting of `check` waits for 4e. The plan therefore keeps 4e
last-but-recommended, and 4a–4d are structured so nothing in them is
throwaway if 4e is deferred.

## Verification strategy (all slices, same shape as Stage 2/3)

- Corpus: 45 UI cases (20 compile-fail, run-pass, memory, modules,
  panics-excluded-from-check), 11 examples, boundary battery, fuzz
  corpus (grammar-soup + mutation), big file native-only.
- Byte-identical stdout (stable dump) + rendered stderr (NO_COLOR,
  CRLF/path normalization as in ui_runner) + exit code, on three tiers
  for small inputs.
- Mutation check per slice: one deliberately wrong row/flag in the .ir
  output must fail the diff.
- Kind/pin tests: Ty kinds, Res kinds, Builtin ids, StdFn discriminant
  order pinned to the Rust enums by exhaustive matches (the Stage 1/3
  technique).
- `cargo test --workspace` green after every commit; `git status`
  checked before every commit; SELFHOST_NOTES.md updated at the end of
  every commit unit.
