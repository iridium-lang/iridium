# STAGE5_PLAN — self-compilation: a C backend, a C runtime, the bootstrap

Stage 5 makes `irc` a real compiler: it must translate `.ir` programs
— including the compiler's own ~16,200-line source — into native
executables **with no Rust in the loop after stage 1**. Per the
Stage 5 brief, the interpreter is NOT ported and the Rust runtime
(ir-rt) is NOT ported to .ir; both are *replaced* on the bootstrap
path by two new artifacts:

- **compiler/cgen.ir** — a C-emitting backend written in .ir, a
  consumer of the self-hosted MIR arena (compiler/mir.ir, byte-exact
  against `ir check --emit=mir` since 4e-1), plus a new
  `tests/selfhost/cgen-driver.ir`;
- **rt/runtime.c** — a single-file C runtime library that replicates
  ir-rt + ir-hir/stdexec semantics and exposes the SAME `irrt_*`
  C-ABI the Cranelift backend already calls.

**No .ir or C code in Part A** — this document is the whole
deliverable. Implementation waits for approval.

What was read for this report: `crates/ir-codegen/src/{compile,
object,sites}.rs`, `crates/ir-rt/src/{lib,rtstd,sites}.rs`,
`crates/ir-hir/src/{stdexec,stdfn}.rs` (+ lib.rs's Builtin/StdFn
tables), `crates/ir-driver/src/{main,irc}.rs`, `crates/ir-mir/src/
lib.rs` and `lower.rs::main_for_execution`, `crates/ir-diag/src/
render.rs`, `compiler/mir.ir` (the arena the backend consumes),
`docs/{USAGE,SELFHOST_NOTES,STAGE4_PLAN,STAGE4_DONE}.md`, and the
harness build paths in `tests/stage4.rs`. Baseline: the 4e-3 + 4f
working tree (the previous session completed both slices; they land
as the commit before this plan), `cargo test --workspace` green,
`compiler/*.ir` = 16,243 lines / 12 files.

## (a) How the Rust pipeline builds a native binary today

`ir build FILE` (main.rs:331–475, purpose Build): read → lex →
parse → expand_requires → `hir::analyze` → if clean, lower the MIR
**again** (`lower::lower_program`) → `ir_codegen::object::build`:

1. `compile.rs::compile_program` — per MIR function, Cranelift:
   - slot kinds from `MirFn::local_tys` (`Int`→i64, `Float`→f64,
     `Bool`→i8, everything else → 16-byte `Val`);
   - uniform ABI `irrN(argc: i32, argv: *const Val, ret: *mut Val)`;
     prologue = `irrt_check_depth(name, decl_site)` then (if
     params) the arity check `irrt_check_arity(name, want, argc,
     decl_site)`, then `irrt_depth_enter()`; params unpack into
     slots (refs transfer); epilogue label releases every boxed
     slot in reverse order then `irrt_depth_exit()`;
   - every checked operation is an `irrt_*` call with a **site id**
     (an interned span) as i32 immediate — the complete import set
     is compile.rs's `Rt` table (~50 functions);
   - `irr_dispatch(fid, argc, argv, ret)` — a generated switch
     trampoline for function values (table.map/filter callbacks);
   - generated `main(argc, argv)` = `return irr_boot(track)` with
     `track = !release` (leak tracking on in checked builds);
   - data symbols (sites.rs): `IRR_SRC` (the main file's source,
     NUL-terminated), `IRR_SITES` (packed `file:u32, lo:u32,
     hi:u32` triples, index = site id), `IRR_N_SITES`,
     `IRR_KEYS`/`IRR_KEYS_PTRS`/`IRR_N_KEYS` (interned record field
     names), `IRR_FNNAME_<i>` per function.
2. `object.rs::link` — materialize the embedded `libir_rt.a`
   (include_bytes! of the staticlib build.rs produced) next to the
   output, then `cc obj libir_rt.a -lm -lpthread -o exe` (IRR_CC
   overrides; Windows has the MinGW/import-lib dance — see (c)).

The runtime services compiled programs need — every one must exist
in the C runtime with identical observable behavior:

| service | Rust source | notes |
|---|---|---|
| value model | ir-rt lib.rs `Val` | 16-byte tagged: tag u8 + pad + payload u64; tags 0 nil, 1 bool, 2 int, 3 float, 4 str, 5 array, 6 record, 7 moved (payload = move site id), 8 func (payload = fid) |
| strings | `IrStr`, `ensure_cpidx` | refcounted bytes + lazily-built code-point index (O(1) `#s`, `s[i]`, sub/byte); `intern_key` for record field names (never freed, excluded from leaks) |
| arrays | `IrArray` | Vec-of-Val body; 1-based reads (OOB high → nil), index 0 → IR0603; writes append at len+1, else in range |
| records | `IrRecord` | BTreeMap keyed by interned pointer; `show()` re-sorts by key string |
| refcounts | `ref_inc/ref_dec/val_clone/val_drop/deep_copy/val_eq/val_deep_eq` | Rc parity: clone = retain, overwrite = release old, containers own their elements |
| checked arith | `irrt_{add,sub,mul,div,intdiv,rem,neg}_i64` + `irrt_bin_*` | IR0601 (message includes the expression `a + b` and "checked arithmetic"/"division"/"negation"), IR0602; `^` int^small uses powi; `//` floors; `%` float is `a - b*floor(a/b)` |
| comparisons/concat | `irrt_cmp_*`, `irrt_concat` | mixed types → IR0604 "`op` cannot be applied to X and Y" |
| indexing/fields | `irrt_index/set_index/get_field/set_field` | IR0603 (+ "the array was created here" child + element-count note from RcHeader.len0), IR0410 (two shapes), records-by-name IR0604, moved element/field/global → IR0382 runtime |
| moves | `irrt_read_slot/irrt_drop/irrt_val_moved` | slot poisoning with the move site; the runtime half of move semantics (the interpreters enforce it too — the .ir drivers already run under it) |
| calls | check_depth/check_arity/depth_enter/exit, `irr_dispatch` | IR0605 (`max_call_depth` = 512, `IRR_MAX_DEPTH` env override; note "nested call depth: N"), IR0303 (callee-side arity, same text as the front end) |
| builtins | `irrt_print/tostring/tonumber/typeof/ipairs/deep_copy` | print = tab-joined `show()` per line, arg refs released; tonumber parses like Rust `str::parse::<f64>` after trim; type_of "moved value"→"moved" |
| std library | `irrt_std` → stdexec::call_std (45 StdFn entries) | dispatch on the StdFn discriminant; native fast paths for string.len/codepoints/sub/byte via cpidx; table.map/filter via the dispatch trampoline; errors → IR0604 "`full.name`: msg" |
| io / os | IoReadFile (nil on ANY failure), IoWriteFile (bool), IoStderr (raw, no newline), OsArgs (argv[1..]), OsExit (flush stdout, `exit(code)`, NO leak report) | Stage 0 surface; SPEC §13 |
| panics | `panic_diag` + sites.rs | build `ir_diag::Diagnostic` from the site table, render rustc-style with `ColorMode::Never`, `exit(101)` — byte-identical to `ir run` under NO_COLOR (enforced by diff_native) |
| leak report | `report_leaks`, LIVE BTreeMap ptr→site | IR0620 per live allocation at exit (after `globals_release_all`), exit 101 if any; interned keys (site u32::MAX) skipped; **report order = BTreeMap pointer order** |
| globals store | `irrt_galloc/gget/gset` | main chunk's global slots alias the store (`main_for_execution` rewrites main's `Place::Local(i<n_globals)` to `Global`) |
| exit codes | irr_boot / main | 0 ok; 101 panic or leaks; `os.exit` passthrough (low 8 bits); OOM → stderr text + 101 |
| step/depth budgets | — | **no step counter on native** (interpreter-only; the C tier inherits this), depth 512 default / IRR_MAX_DEPTH, real C stack frames |
| floats → text | `show`/`fmt_float` | integral finite → `{:.1}` ("50.0"); else Rust `Display` = shortest round-trip, full decimal expansion, never exponent form |

## (b) The C-emitting backend (compiler/cgen.ir)

A new module over the mir.ir arena, exactly the way miran.ir is: no
new MIR passes, no AST walks. Inputs: the mir.ir program record
(mf/slot/stmt/block/place/operand rows + `sl_ty` for slot kinds),
the analyzer record (n_globals, function names already in mf_name),
ty.ir kind ids for `slot_kind` (Int→`int64_t`, Float→`double`,
Bool→`uint8_t`, else `Val`). `--emit=c` becomes a stable dump for
the harness (the emitter tiers diff its text; see (e)).

**Value representation.** runtime.h mirrors ir-rt's layout
byte-for-byte (the structs are already `#[repr(C)]`):

```c
typedef struct { uint8_t tag; uint8_t pad[7]; uint64_t payload; } Val;
typedef struct { size_t refs; uint32_t site; uint32_t len0; }     RcHeader;
typedef struct { RcHeader hdr; size_t len; uint32_t *cpidx_n; uint32_t *cpidx_offs; char bytes[]; } IrStr;
typedef struct { RcHeader hdr; size_t len, cap; Val *vec; }       IrArray;
typedef struct { RcHeader hdr; size_t len, cap; RecEntry *map; }  IrRecord; /* sorted by key ptr */
```

and it exports **the same `irrt_*` functions with the same
signatures** as compile.rs's `Rt` table — so the emitter is a
line-per-arm translation of compile.rs's lowering decisions, with C
text instead of Cranelift instructions.

**Function shape.** One C function per MIR fn:

```c
static void irrf_3(const int32_t argc, const Val *argv, Val *ret) {
    Val v4; int64_t v5; uint8_t v6; Val rv = VAL_NIL;  /* slot kinds */
    irrt_check_depth(IRR_FNNAME_3, 7, /*site*/ 12);
    if (argc != 2) irrt_check_arity(IRR_FNNAME_3, 7, 2, argc, 12);
    irrt_depth_enter();
    v4 = argv[0]; v5 = irrt_val_int(&argv[1]); /* params, refs transfer */
    /* block 0 */ L0: ...; goto L2;
    L2: if (irrt_truthy(&v6)) goto L3; else goto L4;
    L5: rv = v4; goto exit;
    exit: irrt_release(&v4); /* boxed slots, reverse order */
    irrt_depth_exit(); *ret = rv;
}
```

- prologue/epilogue exactly as compile.rs documents them (depth
  check BEFORE arity, both with the decl site; reverse-order
  releases; `ret` through the pointer ABI);
- blocks = labels + `goto`; `Term::Branch` on a bool slot directly,
  a boxed cond via `irrt_truthy`; `Term::Return` stores rv and
  jumps to `exit`; `Term::Abort` emits an `irrt_abort` call (never
  produced by today's front end; runtime.c defines it as a plain
  IR0604 panic so the link can never dangle — a strictness win
  over the Rust side, which leaves the symbol undefined);
- the **main fn is the execution view**: when emitting mf rows with
  fid 0, `Place::Local(i)` with `i < n_globals` emits
  `irrt_gget/gset(i, ...)` — the `main_for_execution` rewrite done
  at emission time (lower.rs:70 is a pure place rewrite; mir.ir's
  arena is not mutated);
- `irr_dispatch` = a generated `switch (fid)` over the irrf_N set,
  and `main(argc, argv)` stores argv[1..] for `os.args`, spawns a
  **512 MB-stack pthread** (parity with `ir run`'s big-stack
  thread — deep-but-legal recursion must not hit the 8 MB default),
  runs `irr_boot(!release)` on it, joins, returns its code.

**Statements.** Each of the 16 `st_kind` rows emits what compile.rs
emits (the table below is the port checklist; "op" = the irrt
function from the Rt table):

| MIR | C |
|---|---|
| Assign | operand eval → place write; Move of a boxed local = read + `irrt_val_moved(site)` back into the slot; Move of a global = `irrt_gget` then gset a moved marker; Move of a field/index = read through the place, mark via `irrt_drop` semantics on the container slot |
| GetField / GetIndex | `irrt_get_field(key_ptr, site)` / `irrt_index(site)` into the place |
| SetField / SetIndex | `irrt_set_field` / `irrt_set_index` |
| Bin / Un | typed fast paths when the place slot is Int/Float/Bool (op_i64 etc.), else the boxed `irrt_bin_*`/`irrt_neg` — same decision as compile.rs's `if let Place::Local(l)` arms |
| Concat / Cmp / Len | `irrt_concat` / `irrt_cmp_*` / `irrt_len` |
| DeepCopy | `irrt_deep_copy(site)` |
| Array / Record | evaluate items into a scratch `Val buf[n]` / `RecPair buf[n]` (Copy operands cloned, Move transferred — **the constructors take over the refs**), then `irrt_array_new/irrt_record_new(site)` |
| Drop | `irrt_drop` (release + poison with the drop site) |
| Call | argv buffer with compile.rs's **borrow-vs-consume rule** verbatim: user fns and `print` consume (Copy cloned +1, Move transferred); `copy`/`tostring`/`tonumber`/`type_of`/`ipairs` and all Std calls borrow (place reads, no clone); `Callee::Func(usize::MAX)` → `irrt_not_a_function(site)` |
| Use | operand eval for its move/read effect, result discarded |

**Constants.** Nil/Bool/Int direct; **Float as a C99 hex float
literal** (`0x1.5p+3`) — exact bits, no decimal rounding; Str as an
escaped static byte array + `irrt_str_const`; Func via
`irrt_val_from_func`.

**Sites and keys.** The emitter interns spans in first-use order
(the same `Sites::intern` dedup by (file, lo, hi)) and field names
in first-use order (`intern_key`), then emits `IRR_SRC` (the main
file's bytes, hex-escaped), `IRR_SITES`/`IRR_N_SITES`,
`IRR_KEYS`/`IRR_KEYS_PTRS`/`IRR_N_KEYS`, `IRR_FNNAME_<i>` — the
same symbols, same layout, as sites.rs.

**Panic parity.** runtime.c ports `ir-diag/src/render.rs` (195
lines: source-line echo, span carets, primary/secondary labels,
notes, help; `ColorMode::Never`) and each `rt_*_panic` builds the
same Diagnostic with the same code/message/labels/notes/help. The
one known wart is replicated, not fixed: the site table carries
module file ids but the embedded source is the main file only —
module panics render against "main.ir" on every existing tier, and
the C tier must do the same (byte parity beats tidiness; the
standing rule allows fixing it only later, as a separate
bug-fix-with-regression-test on all tiers at once).

**show()/float text.** The C formatter: integral-and-finite → one
fractional digit; else shortest-round-trip via the classic
precision loop (`%.17g`-style digits at increasing precision until
`strtod` round-trips) rendered in **fixed notation** (Rust's f64
`Display` never uses exponent form, so neither do we — 1e300
prints 301 characters). Worst cases pinned by unit tests: 0.1,
1.0/3.0, -0.0, 1e300, 5e-324, 50.0.

## (c) The C runtime library (rt/runtime.c + rt/runtime.h)

One translation unit, no dependencies beyond libc/libm/libpthread,
~3,300–3,800 lines. Shipped **embedded**: build.rs `include_str!`s
it into the `ir`/`irc` binaries and materializes it next to the
built frontend (exactly how libir_rt.a is embedded and materialized
today); the driver finds it via `--rt PATH` / `$IRC_RT_C`, default
`runtime.c` in the cwd. The bootstrap script and the Rust wrapper
always pass an explicit path; the default exists for hand use. The
link line is just `cc [-O1|-O2] prog.c $RT -lm -lpthread -o out` —
object-file ABIs, staticlib guards and the whole Windows MinGW
import-lib dance (object.rs:160–244) disappear on this path; the
same runtime.c compiles anywhere a C compiler exists.

Mechanical port versus rewrite, file by file:

| ir-rt / stdexec piece | mode | est. C lines |
|---|---|---|
| Val/tags/packing (`irrt_val_*`), ref_inc/dec, val_clone/drop, malloc/free | mechanical (already repr(C)) | ~350 |
| IrStr + cpidx + intern_key + str_new/str_ref | mechanical | ~250 |
| arrays, records (BTreeMap → sorted-by-key-ptr array + binary search; unobservable: show re-sorts by string, eq looks up by key) | mostly mechanical | ~300 |
| checked ops, binops, cmp, index/field, constructors, drop, print/tostring/tonumber/typeof/ipairs, globals store, depth/arity, read_slot/release_old | mechanical — same signatures as the Rt table | ~800 |
| panic machinery + renderer + Diagnostic builders + code table | rewrite of render.rs + the ~20 rt_*_panic shapes | ~600 |
| show/val_eq/val_deep_eq/deep_copy + float formatting (precision loop) | rewrite (small) | ~180 |
| leak registry (see risk 2) + boot + pthread main + os.args | rewrite | ~200 |
| sites/IRR_* readers, irr_init_keys, irr_dispatch | mechanical | ~80 |
| stdexec::call_std — all 45 StdFn entries + the 4 native fast paths + xorshift64* PRNG (same constants) + format_slots + cps_sub + sort_cmp (stable insertion sort) | rewrite; UTF-8 decode/encode/count helpers; **Unicode case mapping is the one open item — see risk 3** | ~1,000 |
| os.run/getenv/getpid/remove (the proposal in (d)) | new, all tiers | ~60 (here) + Rust side |

Not ported at all: the tree/MIR interpreters, `ir fmt`, `ir repl`,
`--json` (the renderer's JSON mode), benchmarks tooling. `ir build`
(Cranelift) and `ir run` stay exactly as they are — the Rust binary
remains the default everywhere (the standing rule); the C path is
the `irc` opt-in and the bootstrap.

## (d) The compiler driver: `irc build` / `irc run`

The wrapper pattern stays: `irc` (Rust, std-only) locates and
spawns the natively built cgen-driver (built like check-driver:
`ir build tests/selfhost/cgen-driver.ir --out=cgen_native`, with
`compiler/*.ir` copied next to it), passes args through, guards
exit-code consistency, and adds nothing else.

```
irc build FILE [-o OUT] [--release] [--rt PATH]     # OUT defaults to the source stem
irc run   FILE [-- ARGS]                            # build to a temp, exec, clean up
```

cgen-driver's build pipeline: front end (byte-identical to
`ir check`; errors → render diagnostics, exit 1, nothing emitted)
→ mir.ir lowering → cgen.ir emission to `OUT.c` → locate runtime.c
(`--rt`, `$IRC_RT_C`, else `runtime.c`; missing →
`error: cannot find the C runtime (pass --rt or set IRC_RT_C)`,
exit 1) → `os.run` the compiler driver:

- `IRR_CC` (default `cc`) with args `[-O1 default | -O2 with
  --release] OUT.c <runtime.c> -lm -lpthread -o OUT`;
- cc's stdio is inherited (its errors surface verbatim); a nonzero
  exit → `error: build failed (<cc> exited N)` and exit 1; spawn
  failure (nil) → `error: cannot run <cc>: ...` and exit 1 — the
  same shapes object.rs::check_link produces;
- success prints `built OUT` (like `ir build`), exit 0.

`irc run FILE -- args...`: build into `.irc-tmp-<pid>/` (name from
`os.getpid`), run the child with the program args (stdio inherited,
exit code passthrough — panics surface as 101 naturally), then
`os.remove` the artifacts and the directory, exit with the child's
code. `--keep` is deliberately absent (add later if the harness
wants it).

**Temp files.** `irc build` writes `OUT.c` deterministically next
to `OUT` (no pid needed — one output per input, matching object.rs
keeping `OUT.o`). `irc run` uses the pid-named directory above.
Nothing is left behind on success; on failure the `.c` stays for
inspection (one file, in cwd, documented — no stray-file rule
violation since the user asked for the output).

**Exit codes.** 0 built; 1 compile errors / cc failure; 2 wrapper
misuse (unknown flags, unreadable file — same as `irc check`);
101 never (the driver itself doesn't panic; a PANICKING driver is
an `irc: internal error` + 2, same guard as check).

**fmt and repl are NOT needed for bootstrapping** — the bootstrap
needs only check + emit + cc. Both stay Rust-only and are listed as
optional later work (fmt is self-hostable later via the existing
front end; repl needs a line-wise driver, a separate design).

### The language addition: four `os.*` builtins (needs approval)

This is the one place Stage 5 needs a new language surface — the
self-hosted driver must run `cc` and manage temp files, and after
stage 1 there is no Rust wrapper around the *self-hosted* `irc` to
do it for it. Proposal, SPEC §13-style:

| function | semantics |
|---|---|
| `os.run(cmd: string, args: array of string) -> int?` | execute `cmd` with `args` (argv array — **never a shell string**, so no injection surface by construction; PATH lookup like std::process), stdio inherited. Returns the exit code (int) on normal termination; `128 + signal` if the child died by signal N (deterministic, disjoint from real exit codes which are 0–255 by convention here); `nil` if the child could not be spawned at all (ENOENT, EACCES). |
| `os.getenv(name: string) -> string?` | the environment variable, `nil` when unset. |
| `os.getpid() -> int` | the process id (unique temp names). |
| `os.remove(path: string) -> bool` | unlink the file; `false` on any failure (io.write_file's errors-as-values style; directories are not supported). |

Implementation: four new `StdFn` variants appended to
`stdfn.rs::ALL` (discriminants 45–48; `compiler/stdfn.ir`'s pinned
table grows with them — a pinned-table test fails until updated,
the Stage 1/3 technique), each special-cased in all four hosts
(ir-interp, ir-mir interp, ir-rt's irrt_std, and the C runtime once
it exists). Not proposed: output capture, pipes, cwd/env mutation,
timeouts, paths-with-spaces quoting games (args arrays make quoting
moot). `os.run` executing untrusted input is a program-author
decision, same as every other language's `os.execute`.

## (e) Test strategy

**The new tier D differential.** For every corpus case that runs
(run-pass UI, memory, panics, modules, examples, benchmarks, fuzz
corpus): compile with the cgen-driver (native), cc-compile, run
with the case's args, and compare **stdout, stderr, exit code**
against all three existing tiers (tree, MIR, Rust-native) — the
diff_backends/diff_native pattern extended to four. Runtime-panic
cases are the core: every code in (a)'s table must render
byte-identically (source line, carets, labels, notes, help, exit
101). Leak cases: single-leak, multi-leak (**report order pinned**),
interned-key exclusion, release-mode suppression. os.exit exit-code
passthrough. io.* and the 45+4 std functions on the compiled tier.

**Emitter-tier parity.** The cgen-driver itself runs on tree and
MIR interpreters for small inputs; its `--emit=c` output is diffed
byte-for-byte against the native driver's emission (three-tier
emitter parity, the Stage 4 method — catches tier-dependent
nondeterminism in the emitter before behavior even runs).

**Batteries and mutations.** Per-code must/must-not batteries
(IR0601/02/03/05/20, runtime 0382/0303/0304/0410/0604 shapes); the
float-format worst cases; UTF-8 string ops vs the generic paths;
map/filter through compiled callbacks; deep recursion near
IRR_MAX_DEPTH on the big-stack thread; globals; moved-slot reads at
runtime. Mutation checks both directions: tamper the emitted C
(flip a site id, drop an `irrt_release`, change a message byte) →
the behavioral diff must fire; tamper the emitter's text output →
the tier diff must fire. Non-triviality assertions on `--emit=c`
(a program and its mutation must emit different C).

**The bootstrap (stage 5f).**

1. **stage1** = `ir build` (Rust, Cranelift) of cgen-driver +
   compiler/*.ir + runtime.c materialized → the stage1 `irc`;
2. **stage2** = stage1's `irc build` on the compiler's own source
   (the driver entry file) → the stage2 `irc`;
3. **stage3** = stage2 builds the same source again.

Fixpoint acceptance: **stage2's and stage3's emitted C are
byte-identical** (diff the `.c` files); the stage2 and stage3
binaries agree on the whole corpus differential; and stage3's
binary re-checks the compiler source clean (`stage3/irc check
compiler/*.ir graph` exits 0 byte-identical to `ir check`). Plus
timing per stage and the interpreter-step counts for the cgen
driver on analyze.rs-scale input (the Stage 4 reporting habit).

`cargo test --workspace` green after every commit; the new
tests/stage5.rs grows per slice with the quick/full modes exactly
like stage4.rs (STAGE5_FULL=1).

## (f) Slice plan, estimates, performance, risks

Slices (each ends with a summary and a stop for approval; the 50%
.ir-estimate rule carries — if a slice's .ir line count lands >50%
over its estimate, stop and report):

- **5a — the os.* builtins** (~250 lines Rust + docs, ~60 .ir for
  the pinned table rows). All four hosts + SPEC/USAGE text + the
  4d-style battery (right/wrong call per function, os.run exit
  codes incl. a child exiting 101 and a signal death, spawn-failure
  nil, getenv unset, remove-missing false) + corpus re-green.
  *Approvable independently of everything else.*
  [STATUS: 5a BANKED — two commits. Part 1: the MIR interpreter
  streams print per line (its old end-of-run buffering reordered
  prints against io.stderr and os.run child output; run_* now take
  a Send callback invoked per line, pinned by the merged-stream
  test in the new tests/stage5.rs). Part 2: the four builtins as
  StdFn 46-49 + the pinned stdfn.ir rows, semantics implemented
  ONCE in stdexec (no host state needed) so tree/MIR/native execute
  the same code — identical by construction; SPEC §13 + USAGE
  updated; the 9-test battery (exit codes incl. an os.exit(101)
  child and SIGKILL=137, argv literalism, interleaving, the
  IR0604 argv panic, getenv, getpid, remove, the 9-error compile
  battery) + 3 ui corpus cases. Actuals: .ir +14 added, +12 net (est
  ~60, under); Rust impl+docs ~245 (est ~250, on the nose); the
  battery (~520 test lines) and the streaming fix (~60) sit outside
  the plan's 250 — total slice ~830 lines; flagged to the user per
  the 50% rule. The self-hosted front end handles the new calls with
  no .ir changes beyond the rows (verified with the STAGE4_DONE
  irc-frontend recipe).]
- **5b — rt/runtime.c + runtime.h** (~3,600 C lines, no .ir).
  Tested standalone: a Rust test cc-compiles a golden harness main
  that exercises every irrt_* surface and byte-compares
  stdout/stderr/exit against checked-in goldens; float-format unit
  tests vs Rust formatting for the curated set. *Also independent.*
  [STATUS: 5b BANKED — four commits carrying six logical parts
  (parts 5+6 landed bundled inside the part-4 commit when the
  session ran out of context after the tree was green; every
  part's content is in), stronger than the plan's shape:
  the goldens are LIVE Rust oracles (the three tiers on equivalent
  .ir twins, and driver-vs-driver — the same hand-written C driver
  linked against rt/runtime.c and against libir_rt.a itself), never
  checked-in bytes. Part 1: the core (~2,650 lines: values,
  refcounts, cpidx strings, records, the full rustc-shaped
  diagnostic renderer with the source-map-per-render wart, the leak
  registry, globals, depth, boot) + risk-area (a), the float
  golden (3,000+ candidates, four legs). Part 2: risk-area (b), the
  leak-order golden (five cases; strings never report — site u32::MAX
  by construction; header-only renders are byte-identical so leaks
  2..N are order-unobservable in this format — the pin is the first
  live allocation across cases). Part 3: risk-area (c) — ASCII-only
  upper/lower per the audit (no non-ASCII case mapping anywhere),
  pinned as a documented divergence (must_not: C != Rust on >= 20
  Unicode lines, agrees on >= 20 no-mapping lines). Part 4: the
  checked-op layer incl. rt_powi (__powidf2's multiplication order)
  + the 17-shape fail battery; found the native-tier container-==
  operand leak (pre-existing codegen bug, documented not fixed —
  5c's emitter faces the same operand-release question). Parts 5+6:
  the complete irrt_std (all 49, the two self-prefixed quirks
  byte-identical; os.run = fork/execvp/waitpid + the exec-failure
  pipe) + the 23-case std fail battery, the protocol battery (every
  remaining panic kind incl. IRR_MAX_DEPTH recursion; the strictness
  symbols weakly referenced, C-side-only by design), and the
  mutation check (six runtime.c mutations, none survive). ASan
  caught one real runtime.c bug (field-name panics strlen'd the
  length-carried key bytes — fixed). Actuals: ~4,460 C + 275 header
  vs ~3,600 (+18%, inside the 50% rule; the overage is the renderer
  and the exact-decimal float machinery) and ~2,834 C drivers +
  ~1,000 test lines vs ~450 (the overage is the driver-vs-driver
  legs and fail batteries the slice's conditions required).]
- **5c — compiler/cgen.ir + cgen-driver.ir + `irc build`** (~2,200
  .ir, ~450 Rust harness). Emitter over the mir.ir arena (the (b)
  table), `--emit=c`, the wrapper path, build.rs materializing
  runtime.c. Acceptance: hello → the run-pass UI corpus + examples
  green on the tier-D behavioral diff; emitter three-tier text
  parity on small inputs; mutation checks both directions.
- **5d — the runtime-behavior corpus** (~300 .ir expected fixes +
  ~400 Rust). Panics, leaks (order pinned), os.exit, io.*, all std
  entries, map/filter, UTF-8, deep recursion. Acceptance: every
  runtime code byte-identical on tier D across the corpus.
- **5e — `irc run` + the driver surface** (~200). Temp handling,
  --release, IRR_CC/--rt/IRC_RT_C, error paths with exact texts,
  USAGE.md, SPEC §13 os additions.
- **5f — the bootstrap + acceptance** (~300 Rust for the
  stage1/2/3 script and fixpoint tests, docs). stage1 → stage2 →
  stage3, byte-identical C, corpus agreement, timing report,
  docs/STAGE5_DONE.md, tag `selfhost-stage5-done`.

Estimated totals: ~2,500 .ir (cgen.ir + driver + stdfn rows) on top
of Stage 4's 16,243; ~3,600 C; ~1,800 Rust (hosts, harness,
batteries, bootstrap); 6 slices, 12–18 commits.

**Performance.** Measured base rates (this container, Stage 4): the
Rust oracle checks the compiler's own source in 0.39 s; the
self-hosted front end does it in 20.7 s native (~53x); analyze.rs
through the whole check 1.68 s. Estimates:

| stage | work | estimate |
|---|---|---|
| Rust `ir build` (today) | check 0.4 s + lower + Cranelift + cc link | ~4–8 s |
| stage1 (= that, unchanged) | same | ~4–8 s |
| stage2 | check ~21 s + C emission ~5–15 s (string-building heavy, native .ir) + cc -O1 on ~80–120K lines ~10–30 s | **~40–90 s** |
| stage3 | same work; stage2 was built by cc -O1 vs stage1's Cranelift opt_level=none, so stage2 runs the front end at the same order of speed | **~30–90 s** |

Both bootstrap stages are minutes, not hours — no harness budget is
at risk. The 50x front-end ratio is the dominant term; emission and
cc are linear and bounded. If stage2 lands >2x over the top
estimate, the response is profiling inside the emitter (the Stage 4
STEP 2 pattern: find the accidental quadratic, fix, re-measure),
not a redesign.

**Risks, ranked:**

1. **Float→text parity** (shortest round-trip vs C printf). The
   precision loop with strtod round-trip gives Rust's digits; the
   never-exponent rule makes it fixed notation. Pinned by the
   curated worst-case tests before any corpus run.
2. **Leak-report ORDER**: Rust reports in BTreeMap pointer order,
   which equals malloc-address order given identical allocation
   sequences. runtime.c mirrors the allocation sequence, and the
   differential pins it on this machine; across allocators/ libc
   versions the order could in principle differ. Decision: keep
   pointer order (zero Rust change). If the differential ever
   proves flaky, the fallback is a jointly-approved change to
   allocation-sequence order on ALL tiers at once (a small,
   test-backed behavior change — needs your sign-off, flagged here
   so it is no surprise).
3. **Unicode case mapping** (string.upper/lower): Rust is full
   Unicode; C has nothing portable. Slice 5b opens with a corpus
   audit: if no corpus/compiler source maps non-ASCII case, ship
   ASCII-only with the divergence documented and a
   `must_not` pin; if the corpus needs it, embed the generated
   simple-case table (~1,400 entries, mechanical, ~40 KB C).
4. **cc variance** (versions, -O levels, warnings). Same-machine
   differential only; IRR_CC pins the driver; document that
   tier-D goldens are machine-local like the existing native tier.
5. **Stack depth**: deep recursion on the 512 MB pthread — sized
   generously, verified in 5d by the near-IRR_MAX_DEPTH case.
6. **cgen.ir estimate overrun** — the emitter is the largest single
   .ir unit since the lowering; the 50% stop rule applies.
7. **Module-source panics** render against the embedded main-file
   source on every existing tier; replicated, not fixed (fixing is
   a separate cross-tier bug fix with regression tests).
8. **os.run approval** blocks only 5a and (e)'s `irc run`; 5b/5c
   can proceed and be tested with the Rust harness invoking cc
   directly until approval — the slice order above already
   separates them.

## (g) Fallback if the full C backend is too big

1. **Fat runtime, thin emitter**: move place-chain walking and
   operand evaluation into runtime.c helpers (places encoded as
   static descriptor tables the runtime interprets). The emitter
   shrinks ~40%, program speed drops (every statement goes through
   a helper call), the bootstrap still completes; the fast emitter
   lands later behind the same differential.
2. **Coverage staging**: the backend ships covering the corpus +
   the compiler's own source first; exotic corners (math.* beyond
   corpus use, full Unicode case) are explicit red-list items with
   failing tests, completed in follow-ups — deferred scope, never
   silent behavior changes.
3. **Minimum credible**: runtime.c + emitter for check+build only
   (no `irc run`; the harness/scripts exec the built binary),
   proving self-compilation with the least new surface.

## Verification and process (unchanged from Stage 4)

Corpus (45 UI cases, modules trees, examples, fuzz corpora,
analyze.rs-scale big files native-only), byte-identical stdout +
stderr + exit codes per tier, mutation checks per slice,
pinned-table tests for every new id, `cargo test --workspace` green
after every commit, `git status` checked before every commit,
SELFHOST_NOTES.md updated at the end of every commit unit, one
commit per logical unit, stop after each slice for approval. No new
language features beyond §d's four os.* builtins — and those only
after your sign-off on this document.
