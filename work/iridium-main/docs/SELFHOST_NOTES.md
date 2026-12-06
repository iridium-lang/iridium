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
| 4 | HIR + semantic analysis (`compiler/ty.ir`, `compiler/analyze.ir`, `compiler/modules.ir`, `compiler/stdfn.ir`, `compiler/mir.ir`), `ir check --emit=resolve-stable/types-stable` dumps, differential (`tests/stage4.rs`) | scoping report written (docs/STAGE4_PLAN.md); **no .ir code yet — implementation starts only after plan approval**. Slices 4a names+modules, 4b types, 4c narrowing, 4d stdlib, 4e MIR lowering+analyses, 4f modes+moveck; one stop per slice |

Approvals so far: Stage 1.5 approved Stage 2; Stage 2 approved Stage 3;
Stage 3 approved Stage 4 scoping (Part A). Part B (implementation)
starts only when the plan in docs/STAGE4_PLAN.md is approved.
**Rule carried between stages: no new language features without
approval; plain compiler bugs may be fixed directly with a regression
test.** One commit per logical unit, `cargo test --workspace` green
after each, check `git status` before committing.

## Harness commands

```bash
cargo build --release                 # builds target/release/ir
cargo test --workspace                # everything, including stage0-3
cargo test -p ir-driver --test stage3 # just the Stage 3 differential
cargo test -p ir-driver --test stage3 diff_ui_corpus -- --nocapture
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
