# Iridium Architecture

Version 0.4.0 — architecture overview. Crate graph, MIR design,
backend comparison, and testing strategy.

---

## 1. Crate graph

```
ir-span ──► (leaf: files, spans, source map)
   │
ir-diag ──► ir-span   (diagnostics: codes, labels, renderers)
   │
ir-lexer ─► ir-span, ir-diag
   │
ir-parser ► ir-span, ir-diag, ir-lexer   (AST with spans, recovery)
   │
ir-hir ───► ir-span, ir-diag, ir-lexer, ir-parser
   │
   ├──► ir-interp ──► ir-hir   (checked-memory tree-walker)
   │
   ├──► ir-mir ─────► ir-hir   (MIR lowering + interpreter)
   │        │
   │   ir-codegen ──► ir-mir, ir-hir, ir-parser, ir-span, ir-diag
   │        │
   └──► ir-rt ──────► ir-hir, ir-span, ir-diag   (native runtime)
            │
       ir-driver ──► all of the above   (the `ir` CLI)
```

Rules:
- `ir-span` depends on nothing. `ir-diag` depends only on `ir-span`.
- Diagnostics are values (`Diagnostic` structs) produced by every
  stage; only `ir-driver` renders them. No stage prints.
- The AST lives in `ir-parser` (with spans); `ir-hir` consumes it and
  produces resolved HIR + type/mode tables. `ir-mir` lowers HIR.
- The tree-walking interpreter and the MIR interpreter execute the same
  checked program; `ir-codegen` lowers MIR to Cranelift objects and
  links them with the runtime archive from `ir-rt`.

## 2. MIR design (Phase 3, specified now)

Rust-mir-shaped, deliberately simpler:

- **Function = CFG** of extended basic blocks. Statements: `Assign(
  place, rval)`, `Drop(place)`, `Call`. Terminators: `Goto`,
  `If(cond, then, else)`, `Return`, `Panic(code, msg)`; Phase 6 adds
  `Call` as terminator for diverging calls.
- **Places**: `local`, `local.field(i)`, `local[idx]` — no derefs,
  no references in MIR: borrows exist only in borrowck's analysis of
  places, not as MIR types. This is the "second-class references"
  decision made concrete, and it is what makes lifetime syntax
  unnecessary.
- **Rvalues**: `Use`, `BinaryOp(op, a, b)`, `UnOp`, `Aggregate(
  record/array/enum)`, `Ref(kind, place)` (analysis-only, never
  materialized), `Cast`, `Len`.
- **Types in MIR**: monomorphic after Phase 2's monomorphization.
- **Drop elaboration**: a pass inserts `Drop` terminators per the
  SPEC §4 order and computes drop flags for conditionally moved
  locals.
- **Borrowck** runs on MIR: classic NLL region inference over the
  CFG, constraints generated from `Ref` rvalues and their use spans.
  Its errors map back to AST spans via the MIR→HIR→AST span chain.

## 3. Backend comparison (why Cranelift first)

| Criterion | Cranelift | LLVM (inkwell/llvm-sys) | C transpile (cc) |
|---|---|---|---|
| Build/dep weight | one Rust crate, no system LLVM | heavy; pinned LLVM version, build pain on Windows | needs a C compiler at build time |
| Compile latency | excellent (designed for JIT; was Firefox's Wasm tier) | poor (10-100x slower compiles) | medium |
| Codegen quality | good (~70-90% of LLVM -O2 typically on scalar/branchy code) | excellent | whatever cc -O2 gives |
| Windows story | pure Rust, MSVC-compatible object emission | llvm-prebuilt or choco, fragile | needs MSVC cl or mingw |
| Debuggability | simple, ours | C++ backend, huge | gdb on generated C, decent |
| Safety of integration | memory-safe FFI-free Rust API | unsafe C++ FFI everywhere | subprocess, safe but slow |
| License/maintenance | permissive, active (Bytecodealliance) | Apache-2.0, huge | n/a |

**Decision: Cranelift first** (matches the brief's FIRST_NATIVE_BACKEND
= Cranelift). Rationale: the project's promise is fast compiles +
very good (not peak) codegen, single-Rust toolchain on both Windows
and Linux, no unsafe FFI in the compiler. Where Cranelift's ceiling
shows (tight autovectorized loops), the benchmark suite will show the
gap honestly, and an optional LLVM backend (Phase 8 evaluation, behind
a feature flag, `ir build --backend=llvm`) can chase the last 10-20%
for compute-heavy code. C transpiling was rejected: no JIT/REPL story,
C toolchain dependency, worse diagnostics.

Interpreter performance strategy (Phase 4): direct MIR execution with
static unboxed layouts (i64/f64 in registers, tagged composites) —
target is CPython-class or better on the bench suite; numbers will be
published, wins or losses.

## 4. Diagnostics pipeline

`ir-diag` owns: code registry (`IRxxxx` / `IRWxxxx`), `Diagnostic`
(header, level, code, primary span+label, secondary spans+labels,
notes, helps, machine-applicable `Suggestion`s with applicability),
renderers (terminal with colors honoring `NO_COLOR`/tty; JSON for
LSP/`--error-format=json`), and the explain database (`ir explain
IR0502`, generated into `docs/ERRORS.md`). Every code registered has a
unit test (rendered output matches a snapshot) and an explanation
entry. The renderer supports multi-line spans, multiple labeled
snippets, notes, suggestions, and a JSON form for editors.

## 5. Testing strategy (as the brief mandates)

- `crates/ir-driver/tests/ui/**`: `.ir` files; compile-fail cases with
  `.stderr` snapshots; run-pass cases with `.out` (stdout) + exit code.
  The UI harness (a small Rust test-runner in `crates/ir-driver/tests/`)
  runs each case through `ir check` / `ir run` and diffs rendered output.
- Differential backend pass (Phase 4, delivered):
  `tests/diff_backends.rs` runs every run-pass/panics UI case and
  every example on BOTH execution tiers (tree-walker and MIR
  interpreter, `--backend=mir`) and requires byte-identical stdout,
  stderr and exit codes; the fuzz smoke diffs the tiers on every
  clean random program too. Compiled mode (Phase 5) joins the same
  contract.
- Memory-bug corpus: `crates/ir-driver/tests/ui/memory/` — one bug per
  file, each with the intended diagnostic code in its snapshot; the
  phase that makes each pass is recorded in the file's header comment.
- Snapshot update: `IRR_UI_BLESS=1 cargo test` regenerates `.stderr`.
- Fuzzing: `cargo fuzz` targets `fuzz_lex` and `fuzz_parse` (Phase 1
  adds the harness; CI runs a short fuzz job). ICEs print the
  "compiler bug" message with a repro hint (IR0900).
- Benchmarks: `benchmarks/` with Rust equivalents; `scripts/bench.sh`
  prints interpreter vs compiled vs Rust ratios.

## 6. CLI surface

`ir run f.ir` (checked-memory tree-walker) · `ir run f.ir --backend=mir`
(MIR interpreter) · `ir check f.ir` (+ `--show-modes`) · `ir build f.ir`
(`--release`, `-o NAME`) · `ir fmt f.ir` · `ir repl` · `ir explain CODE` ·
`--error-format=json` · `--emit=tokens|ast|mir` · `--time` ·
`--deny-warnings` · `--color=auto|always|never`.

## 7. Repository layout

```
crates/
  ir-span/      FileId, Span, SourceMap, line/col
  ir-diag/      codes, labels, notes, suggestions, terminal + JSON renderers
  ir-lexer/     Lua tokens, long comments, recovery
  ir-parser/    recursive descent + Pratt, AST with spans, recovery
  ir-hir/       resolution, inference, parameter modes, move checking
  ir-mir/       MIR lowering, analyses, MIR interpreter
  ir-interp/    checked-memory tree-walking interpreter
  ir-rt/        native runtime archive
  ir-codegen/   Cranelift object emission + linking
  ir-driver/    the `ir` CLI (run/check/build/fmt/repl/explain)
examples/       runnable `.ir` programs
benchmarks/     benchmark programs used by scripts/bench.sh
crates/ir-driver/tests/ui/   `.ir` cases + snapshots
docs/           SPEC.md SYNTAX.md MEMORY_MODEL.md ARCHITECTURE.md ERRORS.md USAGE.md
packaging/arch/ PKGBUILD and deterministic `.pkg.tar.zst` builder
```

## 8. Status notes

- The tree-walking interpreter remains the default execution tier; the
  MIR interpreter is selected with `--backend=mir` and is held to
  byte-identical behavior by differential tests.
- Native compilation (`ir build`) uses Cranelift plus the system C
  linker; the runtime archive is embedded in the compiler binary.
- Arch Linux packaging is implemented in `packaging/arch/` and
  published with the release archives. Editor extensions are not part
  of this repository yet.
