# SELFHOST_NOTES — the .ir self-hosting effort

Working notes for any session (human or AI) picking this up cold. Read
this first, then the stage test files. **Update this file at the end of
every commit unit.**

## What this is

The Iridium compiler (`crates/`) is being ported into Iridium itself
(`compiler/*.ir`), stage by stage, with differential testing as the
acceptance gate: for each ported phase, the Rust implementation and the
`.ir` implementation must produce **byte-identical output** (dump on
stdout, rendered diagnostics on stderr, exit code) on the whole corpus,
and the `.ir` side must run on **all three tiers**:

| tier | invocation | notes |
|---|---|---|
| tree | `ir run FILE.ir -- ARGS` | tree-walking interpreter (default) |
| MIR | `ir run FILE.ir --backend=mir -- ARGS` | Phase 4 MIR interpreter |
| native | `ir build FILE.ir --out=X && ./X ARGS` | Cranelift + cc, no step counter |

## Stage plan and status

| stage | scope | status |
|---|---|---|
| 0 | self-hosting enablement: `io.read_file`, `io.write_file`, `io.stderr`, `os.args`, `os.exit`, `string.codepoints`, `return` anywhere, `--max-steps`/`--max-depth` | done (10 commits) |
| 1 | leaf ports: `compiler/span.ir`, `compiler/diag.ir`, `compiler/token.ir` (+ 2 latent driver/analyzer bug fixes) | done |
| 1.5 | hardening: module memoization, value-field copies, nil-narrowing after early exit, record-shape reassign is an error | done |
| 2 | `compiler/lexer.ir` (port of crates/ir-lexer) + `ir lex` stable dump + three-tier differential (`tests/stage2.rs`) | done |
| 3 | `compiler/ast.ir` + `compiler/parser.ir` (port of crates/ir-parser lib.rs + ast.rs) + `ir parse` stable AST dump + differential (`tests/stage3.rs`) | done (6 commits + 2 prep) |
| 4 | HIR + semantic analysis (`compiler/ty.ir`, `compiler/analyze.ir`, `compiler/modules.ir`, `compiler/stdfn.ir`, `compiler/mir.ir`), `ir check --emit=resolve-stable/types-stable` dumps, differential (`tests/stage4.rs`) | plan approved with amendments (docs/STAGE4_PLAN.md). **4a done**: name resolution, scopes and module expansion. **4b done**: types and inference — `compiler/ty.ir` (the type arena) + the 4b analyzer surface + `ir check --emit=types-stable` + the 4b differential (both dumps, three tiers, 74-case battery, the self-check). Next stop: 4c narrowing, then 4d stdlib validation, then the decision gate on 4e/4f. The Rust analyzer stays the default everywhere; the .ir analysis runs only behind the harness and drivers |

Approvals so far: Stage 1.5 approved Stage 2; Stage 2 approved Stage 3;
Stage 3 approved Stage 4 scoping; the Stage 4 plan was approved with
amendments (slice-by-slice with stops, Rust analyzer stays default,
SELFHOST_NOTES updated per slice, decision gate after 4d).
**Rule carried between stages: no new language features without
approval; plain compiler bugs may be fixed directly with a regression
test.** One commit per logical unit, `cargo test --workspace` green
after each, check `git status` before committing.

## Harness commands

```bash
cargo build --release                 # builds target/release/ir
cargo test --workspace                # everything, including stage0-3
cargo test -p ir-driver --test stage3 # just the Stage 3 differential
cargo test -p ir-driver --test stage4 # just the Stage 4 differential
cargo test -p ir-driver --test stage3 diff_ui_corpus -- --nocapture
cargo test -p ir-driver --test stage4 diff_4a_battery -- --nocapture
cargo test -p ir-driver --test ui     # the UI snapshot suite
cargo test -p ir-driver --test fuzz_smoke
```

Stage tests live in `crates/ir-driver/tests/` (`stage0.rs` .. `stage3.rs`)
and find the binary via `CARGO_BIN_EXE_ir`. They copy **all of
`compiler/*.ir`** plus a driver from `tests/selfhost/` into a scratch
dir (so drivers can `require("./compiler/X")` with relative paths
exactly like a checkout), write `case.ir`, then run the oracle
(`ir lex` / `ir parse`) and the `.ir` driver on all three tiers and
compare stdout/stderr/exit code byte-for-byte (CRLF and `\` normalized,
`NO_COLOR=1`). The fuzz corpus reuses `tests/common/mod.rs`
(deterministic xorshift Rng, grammar-soup `random_program`, byte
`mutate`, `SEED_CORPUS`).

Oracles: `ir lex FILE` (token dump, Stage 2), `ir parse FILE`
(AST dump, Stage 3). Both are specified in `docs/USAGE.md`; token
format in `crates/ir-lexer/src/dump.rs`, AST format in
`crates/ir-parser/src/dump.rs`. Stage 4 adds `ir check
--emit=resolve-stable` / `--emit=types-stable` (see
STAGE4_PLAN.md slice 4a/4b — formats to be documented in USAGE.md
when implemented) and reuses `--emit=mir` and `--show-modes`.

## Working .ir patterns and language limitations (hard-won)

Everything below is enforced by passing tests on all three tiers.

**Records and moves.**
- Record literals are Lua-style `field = value`, built from
  **pre-typed locals**: `local ks: int[] = { }` ... `return { ks = ks }`.
  Field types infer from the assigned locals.
- **Mutating a field of a top-level local record MOVES the field**
  (`table.insert(a.x, v)` on a local `a` poisons `a`: IR0384 on the
  next whole-use). **Always pass the record to a function first** —
  through a parameter, field access is a borrow. This is why every
  lexer/parser function takes the state record as its first argument,
  and why drivers do almost nothing at top level.
- A record used *whole* after one of its fields was extracted is
  IR0384. Create helper records in one place and pass them whole, or
  pass only primitives.

**Arrays.**
- 1-based. Reads are **nilable** even on typed arrays; narrow
  (`if v ~= nil`) or funnel through a helper with a typed `id: int`
  parameter that narrows internally and returns a default. Chained
  `a ~= nil and b ~= nil` does **not** narrow in the body — use
  separate `if`s.
- Indexed writes work on locals and **through parameter record paths**
  (`p.arr[id] = v`, `id` a typed int param). Grow with
  `table.insert`; `table.remove(arr, i)` shifts.
- **Arrays of records do not propagate across record-field / inference
  boundaries.** Parallel primitive arrays (`int[]`, `float[]`,
  `string[]`) are the only thing that scales — span.ir's SourceMap and
  lexer.ir's 12 parallel stores are the templates.

**Strings and numbers.**
- `tonumber(s)` returns a **float** (Rust f64 FromStr); integer
  literals parse by hand (`v*base + d` with the from_str_radix overflow
  rule) — see `lex_number` in lexer.ir.
- One `string.codepoints(src)` per file, ever; index the `int[]`.
  Byte offsets come from a per-code-point UTF-8 length table
  (`span.cp_len`) so spans match the Rust byte-offset world exactly.
  Never `s[i]` on a string.
- `..=` builds strings; `..` requires both sides provably string
  (`tostring(x) .. ...` for ints/floats/bools). `and`/`or` are
  bool-only (no `cond and 1 or 0`).
- `tostring(float)` == Rust `stable_float` (integral keeps `.0`).

**Functions and modules.**
- No multiple returns, no closures, definition before use (except
  forward function references, which work inside a chunk — but keep
  definition-before-use anyway; the lexer/parser style is bottom-up).
- `require("./rel/path")` resolves against the requiring file's
  directory; modules are **memoized per canonical path** (Stage 1.5),
  so `compiler/parser.ir` and a driver can both `require("./lexer")`
  and share one copy. Drivers at the scratch root use
  `require("./compiler/X")`.
- Chunk globals live in one store on every tier (Stage 2 fix); a
  function's write is visible everywhere.
- `os.exit(code)` at the end of drivers — skips the exit-time leak
  report (IR0620) on the native tier. `os.args()` returns argv
  including the program name (1-based: `args[1]` is the first arg
  after the script on interpreters; native binaries get their own
  argv[1..]).

**Budgets.**
- Interpreters default to 5M steps / 512 depth; both are flags
  (`--max-steps=N`, `--max-depth=N`, depth cap 100000). The native
  tier has no step counter. Deep recursion in `.ir` code needs an
  explicit `--max-depth` in the harness (Stage 3's parser recursion is
  ~3 frames per nesting level).

## Stage 3 design decisions (the AST arena)

`compiler/ast.ir` numbers the AST node kinds 1..=47 and the operator
enums; `compiler/parser.ir` is the port. The node layout chosen after
probing (see below):

**One arena = 12 parallel primitive arrays inside a single parser
record** — `kinds`, `los`, `his`, `a`..`e` (up to five child slots,
`0` = absent), `next` (sibling link), `ival`, `fval`, `sval` —
mutated only through functions that take the record as their first
parameter. Lists are sibling chains: the parent's slot points at the
first element and elements chain through `next`. Node ids are 1-based;
`0` means "absent" (Rust's `Option`).

Why not a uniform `Node` record shape (`Node[]` arena): arrays of
records do not survive record-field/inference boundaries (the Stage 2
finding), and record fields cannot be indexed-written when the record
is a local. Parallel primitive arrays are proven at Stage 2 scale
(25,500 tokens on the biggest file, byte-identical on all tiers). The
five-child cap is set by `NumFor` (var, start, limit, step?, body).

Probes this session (all three tiers): indexed writes through
parameter record paths, `table.insert` through parameter paths,
funnel getters, `string[]` line buffers, sibling chains — all pass;
the same writes on a *local* record are moves (IR0384).

The kind numbering is pinned to the Rust AST by an exhaustive match in
`stage3.rs` (`ast_row`/`stmt_row`/`type_row`/`tfield_row`/`binop_row`/
`unop_row`); adding a variant fails the test compile until the pin and
`compiler/ast.ir` are updated.

## Stage 2 performance numbers (from CHANGELOG, this container)

On the repo's biggest source file (`crates/ir-hir/src/analyze.rs`,
106 KB / 2,620 lines → 25,500 tokens, 697 diagnostics), best of 5:

| tier | time | steps |
|---|---|---|
| `ir lex` (Rust oracle) | 0.03 s | — |
| .ir lexer, tree | 28.56 s | ~4.66M (93% of the 5M default) |
| .ir lexer, MIR | 28.53 s | ~4.98M (99.6% of the default) |
| .ir lexer, native | 1.35 s | — (build 3.36 s) |

The 5M default step budget is not safe headroom at this size — the
big-file tests pass `--max-steps` explicitly.

## Stage 3 performance numbers

Measured on this container, best of 5 (native) / single runs
(debug interpreters). `analyze.rs`: 106 KB, 2,620 lines, 25,500
tokens, 697 diagnostics, 2,904 AST nodes.

**Native tier (`--release`, parse-driver.ir built once in 877 ms):**

| run on analyze.rs | time |
|---|---|
| `ir parse` (Rust oracle) | 8.3 ms |
| .ir lexer alone (no dump) | 1,015 ms |
| .ir lexer + parser (no dump) | 1,421 ms |
| **.ir parser alone (the difference)** | **≈ 405 ms** |
| .ir lexer + parser + AST dump | 1,854 ms |
| (mid-sized file, lexer.ir itself: oracle 3.8 ms, full .ir pipeline 293 ms) | |

**Interpreters (debug binary; steps = the minimal successful
`--max-steps`, ±0.5%):**

| file | tree | MIR |
|---|---|---|
| analyze.rs | 35.1 s / ~8.2M steps | 21.4 s / ~10.2M steps |
| compiler/lexer.ir (1,276 lines, mid-sized) | 7.9 s / ~2.08M steps | 3.2 s / ~2.75M steps |

The parser recurses ~670 levels deep on analyze.rs (about three
frames per nesting level) — past the 512 default on every tier, which
is why the big-file and deep-nesting tests pass explicit depth
budgets. The 5M default step budget covers the mid-sized file but
NOT analyze.rs (8.2M tree / 10.2M MIR).

### Stage 3 harness budgets (measured, see stage3.rs doc comments)

On `analyze.rs` (106 KB, 25,500 tokens, 697 diags, 2,904 AST nodes):
the tree tier needs ~8.8M steps, the MIR tier ~10.7M — both past the
5M default, so the big-file test passes `--max-steps=100000000`
explicitly — and the parser recurses ~700 levels (past the 512
default depth), so every tier gets a depth budget: the interpreters
`--max-depth=16384`, the native binary `IRR_MAX_DEPTH=16384`. A
mid-sized file (`compiler/lexer.ir`, 1,276 lines) needs ~2.1M steps
(tree) / ~2.8M (MIR) — inside the 5M default, single-digit depth.

## Stage 3 bug fixes so far (prep commit)

- **Declared parameter annotations are real types.** Top-level
  `function` declarations registered every parameter as Unknown,
  ignoring `id: int` (local functions honored annotations). Parameter
  types depended entirely on call-site propagation, which runs before
  callee return types are known — passing a call result as an INDEX
  argument (`set_a(p, new_node(p), v)`) left the parameter Unknown and
  the indexed write failed with IR0303. Fixed in ir-hir's
  hoist_toplevel (three registration sites); regression test
  `annotated_params_are_real_types_on_every_tier`.
- **Labels on the same source line share it.** compiler/diag.ir
  printed the source line once PER LABEL; IR0010 (duplicate
  parameter, primary + secondary on one line) is the first producer
  and rendered the line twice. Fixed to group by line like Rust's
  renderer; regression test `secondary_labels_share_the_source_line`.
- **The native tier's call-depth budget is configurable.** Native
  binaries enforced the interpreters' 512 default as a compiled-in
  constant with no knob (ir-rt's MAX_CALL_DEPTH); the self-hosted
  parser needs ~700 levels on the repo's biggest source file. The
  runtime now reads `IRR_MAX_DEPTH` (default 512 — unchanged
  behavior); interpreters keep `--max-depth`. Regression test
  `native_depth_budget_reads_irr_max_depth`.

## Stage 4 slice 4a: what exists and how it fits together

Files (all under `compiler/`): `analyze.ir` (1,783 lines — the 4a
analyzer), `modules.ir` (1,001 — require expansion), `stdfn.ir` (94 —
the std NAME table; arities/params are 4d). Driver:
`tests/selfhost/check-driver.ir`. Oracle: `ir check FILE
--emit=resolve-stable` (format in docs/USAGE.md, implementation
`crates/ir-hir/src/dump.rs`). Harness: `crates/ir-driver/tests/stage4.rs`.

The 4a surface, precisely (what the differential compares):
- **stdout** — the resolve-stable dump, byte-identical, EXCEPT rows
  keyed by a METHOD_CALL node's own span with shape `std ...`
  (method-call sugar: the only resolution whose value depends on the
  receiver's inferred type — slice 4b; the harness drops those rows
  from BOTH sides and adjusts the `resolutions N` header; 4b removes
  the filter). `ns`-shaped method rows ARE 4a's (name-based).
- **stderr** — rendered diagnostics filtered to IR00xx (lex/parse) +
  IR01xx (IR0101/IR0102), with the trailing summary line recomputed
  from the surviving blocks. Non-4a codes are dropped from the oracle
  side; the .ir side never emits them.
- **exit code** — 1 exactly when the filtered blocks contain an error.

Corpus: the whole UI tree (compile-fail, run-pass, memory, panics,
modules with their data trees), the examples (incl. modules), a 36-case
4a battery, a 13-case modules battery, 120 fuzz cases, the big file
natively (`IRR_MAX_DEPTH=16384`), all on three tiers. Pins: Res kinds,
Builtin ids, StdFn::ALL names — exhaustive matches in stage4.rs. The
pin test caught a hand-count error in the stdfn table on its first
run. Mutation checks: one diverging row / suggestion / summary count /
dropped block must fail the diff.

Data layout inside the analyzer record (the plan's design, realized):
- **Resolution table**: flat rows keyed (file, lo, hi) + a bucket
  index by `lo` chaining same-offset rows across files (`rt_next`);
  set overwrites exact matches (BTreeMap insert). RES rows print
  sorted — bottom-up merge sort over the row ids.
- **Scopes**: name-SORTED rows + a frame-boundary stack `fr` where
  `fr[i]` is frame i's exclusive start; the innermost frame runs to
  `sc_nrows`. Push records the row count; pop truncates. Three reset
  shapes: `begin_main` (fr = {0}: the top scope frame is the base),
  `begin_function` (fr = {top_rows} then a COPY of rows 1..top_rows —
  Rust's `scopes[0].clone()`; params merge INTO the copy, sorted, so
  all_names order matches on IR0101 ties), `begin_local_fn` (fr =
  {entry}: an EMPTY base frame — local functions cannot see globals).
- **Functions/locals**: locals in ONE shared store; each row carries
  its OWNER fn and its Rust per-fn INDEX (`loc_owner`/`loc_idx`).
  Ranges do not work: nested `local function` params interleave with
  the enclosing function's locals by time (the battery caught the
  range version). `fn_params_of` scans the owner's flagged rows.
- **Namespaces/enums**: collect rows during hoisting, then one sort
  pass (BTreeMap iteration order = (ns, method) / name sorted; dedup
  keep-last for re-declarations).
- **Diags**: the parser's parallel-store shape, with a `dfile` column
  (module spans live in other files).

Round structure (4b): the multi-round structure is back, Rust's
exact shape — round 1 over the hoisted functions, propagate_arg_types,
pass C0 over the main chunk, propagate again, DISCARD all round-1/C0
diagnostics, truncate body locals to params and globals to the hoisted
set, then the final rounds (functions in id order, then main).
`local_fn_decls` is span-keyed: the first visit pushes the FnInfo and
collects the return type; later rounds re-check the body but never
re-collect (the Rust quirk). Body locals truncated between rounds are
flagged `loc_dead` (not removed), so per-fn indices stay stable — the
Rust Vec::truncate refill.

Module expansion (`compiler/modules.ir`): parse each module into its
own record, expand nested requires in it, collect+sort exports, rename
references under `mod<n>_`, GRAFT the whole arena into the root record
(child ids remapped by base offset, file ids carried in `nfiles`),
prepend the statement chains in dependency order (reverse of the
inlining list — Rust's reversed insert(0)), and rewrite the require
CALL node IN PLACE into the exports TABLE (same span, same sibling
link; `P.set_kind`). Synthesized export Variables get one-byte spans
past the module source's end, indexed per export. Memoized by
canonical path (flat arrays; arrays-of-arrays are not a thing).

Traps met this slice (all resolved, tests pin them):
- `local x = nil` then record assignments poisons x to nil — bind
  helpers that always return records (`bind_local_res` /
  `bind_global_res`).
- `if a ~= nil and a.k ...` does not narrow in the right operand —
  nested ifs.
- a function whose FIRST return is nil poisons its return type — the
  record return must come first (the smap_get rule; hit by
  `lookup_global`'s early guard).
- `#t.field` is a partial move of the field — count funnels
  (`rt_count`, `bt_rows`).
- FileId is a process-GLOBAL counter — fresh CLI processes start at 0
  (so the oracle dump is deterministic), in-process unit tests see
  arbitrary ids.
- Rust quirks ported: local fns see no globals; top-level locals
  hoist; `x.y()` with x undefined double-reports IR0101; math.pi
  short-circuits before the base check; the Is help text has a literal
  `{}`; method `self` params carry the BASE name's span.
- Documented divergence: a module that fails to LOAD hardcodes the
  ENOENT message ("No such file or directory (os error 2)") —
  io.read_file returns only nil, no errno. Non-ENOENT load failures
  would render the same text instead of the OS's message.

## Stage 4a performance numbers (this container)

`crates/ir-hir/src/analyze.rs` as input (106 KB, 2,620 lines, 25,500
tokens, 2,904 AST nodes, 1,711 diagnostics through `ir check` — 579
IR0101s, each with a closest() scan; 557 resolution rows, 66 globals):

| tier | time |
|---|---|
| `ir check --emit=resolve-stable` (Rust oracle) | 0.021 s |
| .ir lex+parse only (parse-driver), native | 1.14 s |
| .ir full pipeline (lex+parse+4a analysis+dump+render), native | 1.13 s |

The 4a analysis is not measurable on top of lex+parse at this size
(the two native numbers are within run-to-run noise of each other) —
the arena design holds it near-linear, as the plan predicted.

Mid-sized .ir sources through the whole check-driver (the interpreters
need explicit budgets — see below; native needs no flags):

| file | tree | MIR | native |
|---|---|---|---|
| compiler/lexer.ir (1,275 lines, 6-module graph) | 4.9 s / ~8M steps | 1.2 s / ~10M steps | fast |
| compiler/analyze.ir (1,783 lines, 8-module graph) | 23.4 s / ~40-60M steps | 6.1 s / ~40-60M steps | ~1 s |

The check-driver on `compiler/analyze.ir` (the .ir analyzer analyzing
its own source, module graph included) is byte-identical to the oracle
— the first self-referential check of Stage 4.

The 5M default step budget does NOT cover .ir-sized inputs through the
analyzer (~8M+ even for the mid-sized file): any harness case that
feeds compiler/*.ir to the check-driver must pass `--max-steps`
explicitly (the stage4 suite's corpus cases are all small; only the
big-file test and manual runs need the flags).

## Stage 4 slice 4b: what exists and how it fits together

Files: `compiler/ty.ir` (547 lines — the type arena: kinds 1-11
pinned to the Rust Ty enum, name-sorted record field chains,
ty_eq/ty_unify/ty_show/ty_is_copy, the binop/unop rules), analyze.ir
grown 1,783 -> 3,713 lines (the typing walk, the multi-round
fixpoint, all 4b diagnostics), `compiler/stdfn.ir` grown 94 -> 136
(the STD_RET return-type table, pinned row-for-row against
StdFn::ret_ty().show()). Driver: `tests/selfhost/check-driver.ir`
(prints BOTH dumps). New oracle: `ir check FILE --emit=types-stable`
(dump.rs; format in docs/USAGE.md). Harness: stage4.rs, 15 tests.

The 4a surface, precisely (what the differential compares):
- **resolve dump** — IN FULL now. The 4a-era method-sugar row filter
  is gone: the .ir analyzer infers receiver types and picks the std
  function itself (`s:upper()`, `xs:append(v)`, `(-2.5):abs()`; one
  Opt layer unwraps; `append` spells `insert` on arrays).
- **types dump** — in full on non-narrowing inputs; on inputs whose
  parse contains a NARROWING REGION (nil-compare `if` arms incl. the
  else arm, the rest of a block after an early-exit nil guard, ipairs
  bodies with a value variable — computed by the harness from the
  AST) only the resolutions section is compared: the 4c slice owns
  narrowing, and its contamination through the fixpoint (param types,
  return types, slot types) is transitive, so no type-dependent row
  is stable there until 4c. The filter drops rows from BOTH sides and
  is documented in stage4.rs's module doc; 4c removes it.
- **stderr** — IR00xx/IR01xx always; the 4b type codes (IR0001,
  IR0301, IR0302, IR0303, IR0304, IR0305, IR0306, IR0410, IR0440,
  IR0604) except (a) the slice-4d shapes — std parameter/arity
  IR0303s (dotted-name messages) and the IR0304 ipairs-misuse block —
  and (b) everything on narrowing inputs (same contamination rule);
  IR038x/IR05xx (4e/4f moves and MIR) stay dropped. Summary line
  recomputed from the surviving blocks; BOTH sides filtered
  identically. The 4b-owned builtin arity shapes (tostring/tonumber/
  copy) ARE compared byte-for-byte.
- **exit code** — each side must agree with ITS OWN unfiltered
  diagnostics (with narrowing unported, the .ir side can legitimately
  hold an error inside a filtered region where Rust narrows the type
  away; the corpus's nil-safety cases do exactly this).

Corpus additions: a 74-case 4b battery (every code and message shape,
opt/array/record mismatches, annotations, return unification incl.
the failed-unify-keeps-first quirk and the mid-block-return quirk,
the propagation chain, recursion + mutual recursion keeping Unknown,
shadowing, Unknown propagation, method sugar + the append alias, the
tonumber refinement, math.pi, the fixed param isolation, the local-fn
return quirk, iterfor typing) and the SELF-CHECK: the .ir analyzer on
its own source (3,713 lines, 7014 res rows, 11631 ty rows), native,
byte-identical. The big file natively: both dumps + the full rendered
stderr byte-identical (1,014 TY rows). Pins: Ty kinds (exhaustive
match), STD_RET vs StdFn::ret_ty().show() (the pin caught
string.split being wrong on its first run).

Rust-side fixes this slice (the standing rule, each with regression
tests): the cross-function parameter LEAK — analyze_fn_body cloned
the accumulating scopes[0] instead of the hoisted top-scope snapshot,
so every later function saw earlier functions' parameters, and with
module expansion a MODULE function's parameter names could capture
references to the requiring chunk's globals (found by the ty-driver
golden: `local xs` misresolved to a module fn's `xs` param slot).
Fixed by cloning Cx::top_scope, as the comment always intended.

Traps met this slice (all resolved, tests pin them):
- The .ir module-merge global namespace: `local T = require("./ty")`
  in analyze.ir collided with lexer.ir's token module `T` in the
  merged module chunk (both become globals) — the ty module is
  aliased `TY` in analyze.ir. Same rule as driver variable names.
- `and`/`or` are bool-only in .ir — no `cond and "" or "s"` ternary
  idiom; `plural_s`/`was_were` helpers (arity messages).
- An `if` condition must fit one source line (the grammar).
- Rust's find_param_use_span walk does NOT recurse into the trailing
  return and skips `is` — ported literally.
- The METHOD_CALL's own TY row is set by check_expr's final
  set_ty_node (the std-sugar path early-returns its own row first;
  the user-namespace path flows through — both end with the same row).
- The undefined-callee path re-enters check_expr on the Var (not
  check_var) so the callee's own TY row lands (the big file caught
  it: 84 missing `unknown` rows).
- Secondary labels carry their own FILE (module functions' spans live
  in other files) — the diag store grew dsecfile/dsec2file columns.

## Stage 4b performance numbers (this container)

`crates/ir-hir/src/analyze.rs` as input (106 KB, 25,500 tokens, 2,904
AST nodes, 1,711 diagnostics, 557 resolution rows, 1,014 type rows):

| tier | time | steps |
|---|---|---|
| `ir check --emit=types-stable` (Rust oracle) | 0.020 s | - |
| .ir full pipeline (lex+parse+4b analysis+both dumps+render), native | 2.98 s (best of 5) | - |
| same, tree interpreter | 12.7 s | ~28.2M |
| same, MIR interpreter | 3.8 s | ~27.2M |

(The 4a split: lex+parse alone was 1.14 s native — the 4b typing
passes add ~1.8 s, the five full-tree walks plus propagation. Depth
needed: ~730 call frames on the interpreters — past the 512 default,
so big-file runs pass `--max-depth`/`IRR_MAX_DEPTH` explicitly, as at
Stage 3. The interpreters CAN now run the big file byte-identically
with those budgets; the harness keeps them native-only for runtime.)

Mid-sized (compiler/lexer.ir, 1,275 lines) through the whole 4b
check-driver: tree 5.0 s / ~6.8M steps; MIR 1.2 s / ~8.1M steps;
native fast. The self-check input (compiler/analyze.ir, 3,713 lines,
8-module graph): 4.9 s native.

Line counts vs the plan's estimate: the plan said ~2,400 .ir lines
for 4b (ty.ir ~400 + analyze.ir growth); measured 2,519 new .ir lines
(ty.ir 547 + analyze.ir +1,930 + stdfn.ir +42) — 5% over, well
inside the 50% stop-and-report threshold.
