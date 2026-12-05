# Iridium Memory Model — what is guaranteed, how, and what is not

Version 0.1.0 — Phase 0 design document. The single most important
honesty document in the repo: it states exactly which guarantees hold in
which mode, what the checkers catch, and what they cannot. If a claim is
not in this file, the compiler must not make it.

The core idea: **the user writes plain Lua-looking code; the compiler
runs a Rust-grade ownership-and-borrow analysis on it and infers every
reference.** References (shared `read` and exclusive `mutate`) are
compiler-internal, second-class, and never appear in the surface
language.

---

## 1. The value model

Every value has exactly one owner at every point in time. Owners are:
locals, record fields, array elements, enum payloads, and temporaries
(one statement long). Values divide into two classes:

- **Copy types** — `int`, `float`, `bool`, `nil`, `string`. Assignment
  duplicates them; no aliasing is observable because none can be
  mutated in place (strings are immutable). String payloads may be
  shared between copies (invisible; cannot be mutated).
- **Owning types** — records, arrays, enums (when they own fields),
  buffers, `shared` handles. Assignment **moves** ownership. Use after
  move is a compile-time error (IR0382). A real copy is the explicit
  word `copy(x)` (deep copy; compile error IR0383 if the value is a
  copy type — copying is a no-op there and would be misleading).

There is no `free`, no `delete`, no manual memory management anywhere in
the surface language, and no garbage collector. Deallocation happens
when the owner goes out of scope (§4).

## 2. Inferred parameter modes

For every function parameter the compiler computes a mode from the
function body:

| Mode | Meaning | Caller-visible effect |
|---|---|---|
| `read` | body only reads the value (or doesn't use it) | argument is lent; still yours after the call |
| `mutate` | body writes through it; value never escapes | argument is lent exclusively; still yours after the call |
| `consume` | body stores it into another value, returns it, drops it, or captures it in a closure | argument is **moved** into the call; IR0382 at the call site if used after |

The mode is a property of the callee's body, computed bottom-up through
nested calls, and is part of a function's type shown by
`ir check --show-modes` and in hover (LSP). Examples:

```lua
function deposit(acct, amount)    -- acct: mutate, amount: read
    acct.balance = acct.balance + amount
end

function take_max(xs, ys)         -- xs: consume, ys: consume
    for _, v in ipairs(ys) do xs[#xs + 1] = v end
    return xs
end

function greet(name)              -- name: read
    return "hi " .. name
end
```

Rules the analysis uses (Phase 3's MIR borrow checker enforces them on
the lowered form; Phase 1 enforces the move half on the AST):
- Writing a field/element of a parameter, or passing it to a `mutate`
  parameter, makes the parameter `mutate`.
- Returning it, storing it into a table/record, capturing it in a
  closure, or passing it to a `consume` parameter makes it `consume`.
- Merely reading fields/elements, or passing to `read`, keeps `read`.
- Escaped-then-localized patterns (store it, then stop using it) count
  as consume at the first escape.

`self` in methods follows the same analysis.

## 3. Borrows: what the compiler checks, invisibly

Internally each expression use of an owning value creates a borrow:
- **shared borrow** (`read` use): many may coexist; no writes through
  any of them.
- **exclusive borrow** (`mutate` use): must be unique; no reads or
  writes by others while live.

Borrows are second-class: they exist only within the analysis of one
function body (plus its inlined callees' contracts, expressed as
modes). They cannot be stored, returned, captured, or named. That is
what removes lifetime syntax entirely: a borrow's lifetime is a
region of one function's control-flow graph, and region inference
(NLL-style, on MIR) computes it.

What this catches at compile time (all in both execution modes, since
both consume the same checked MIR):
- use after move (IR0382), use of partially-moved records (IR0384),
- use of uninitialized locals (IR0390),
- conflicting borrows: reading `a` while `deposit(a, 1)` mutates it
  (IR0510), including the loop case below,
- mutation while iterated: `ipairs(xs)` takes a shared borrow of `xs`
  for the whole loop; any `mutate`/`consume` use of `xs` inside is
  IR0502,
- returning a reference to a local — in Iridium this surfaces as the
  simpler rule **a function may not return a borrow of its
  parameters or locals**; if you want part of an argument you either
  return a copy, an index, or consume the whole value (IR0530 explains
  all three),
- double drop (drop flags + move analysis make it unrepresentable;
  IR0385 for explicit `drop(x)` twice).

What this design **cannot express** (honest list, per the brief):
- a function returning a borrow of its argument with the borrow tied to
  the caller's region — e.g. Rust's `fn first<'a>(v: &'a Vec<T>) ->
  &'a T`. Iridium's `first(xs)` returns `T?` by copy for small `T`, or
  requires consuming the collection, or returns an index. Cost: an
  extra copy in some patterns; the error (IR0530) suggests all three
  fixes. This is the main representational trade of "no lifetime
  syntax", inherited from the Hylo/mutable-value-semantics family.
- self-referential values (a record holding a borrow of its own field).
  Not planned; needs `shared`.
- graphs with ownership cycles — must use `shared` handles, which the
  leak checker watches (§6).

## 4. Drop and cleanup

Deterministic: at scope exit, locals drop in **reverse declaration
order**; a moved-out local drops nothing (drop flag false); partially
moved records drop only surviving fields. Function arguments drop
after the return value is materialized, in reverse order. Temporaries
drop at the end of their statement. If a scope ends while a `mutate`
borrow of an outer value is live (can happen only with explicit
closures capturing borrows — Phase 8 feature), that is IR0531.

User hooks: a record type may define `function T:drop() ... end` (or a
`drop(x)` built-in call runs it early). Files and sockets (Phase 6)
use hooks. Hook errors are reported, not swallowed.

Order with `break`/`continue`/`return`: locals of the exited iteration
drop before the jump. Panics in the interpreter run drops of live
frames while printing the backtrace; compiled mode aborts without
unwinding (documented divergence; both modes still report the panic
identically).

## 5. Runtime checking, mode by mode

### 5.1 Interpreter (`ir run`, checked-memory, default)

Every allocation carries shadow state: allocation site (span), liveness
(live/freed), initialization (per-field/per-element), borrow state, and
redzones/poison bytes around the payload. On every memory operation the
interpreter validates the shadow state first:
- out-of-bounds read/write → IR0603 with the attempted index, the valid
  range, and both the access site and the allocation site,
- use-after-free / double-drop (possible only via unsafe/FFI bugs or
  compiler bugs) → IR0610,
- read of an uninitialized element → IR0611,
- leak at exit → IR0620 report naming the allocation site and the
  ownership chain that should have dropped it (§6).

Overhead is fine: this mode is for development, REPL, tests.

### 5.2 Compiled debug (`ir build`)

Links a tracking allocator: every allocation site is recorded; leaks
and double frees are reported at exit; bounds and overflow checks stay
on. `--sanitize` adds redzones/poisoning. Fast to compile, slower to
run.

### 5.3 Compiled release (`ir build --release`)

Bounds checks on (configurable off via Iridium.toml
`[checks] bounds = "off"` with a documented risk note), overflow
checks on (SPEC §8.1), no tracking allocator, no leak report.

### 5.4 Differential testing

Every run-pass UI test runs in interpreter and compiled mode; outputs
(stdout, exit code) must match. Divergences are release-blockers.

## 6. Leak policy (the honest part)

With pure ownership, safe code cannot leak: every value has an owner,
owners drop, done. The exceptions, and the guarantees around each:

1. **`shared` cycles.** `shared(x)` is reference-counted. Two shared
   values referencing each other (through fields) keep each other
   alive forever. Checked modes (interpreter, compiled debug) walk the
   allocation graph at exit and report every unreachable-but-alive
   cycle, with allocation sites and the field path that closes the
   cycle, as IR0620 warnings. Release mode does NOT check (cost);
   cycles leak silently there. That is the documented deal.
2. **No `forget`/`leak` in safe code.** The standard library offers no
   way to leak deliberately. (Phase 8's `unsafe` can, and is excluded
   from every guarantee here.)
3. **Programs that run forever** obviously don't get exit-time leak
   reports. Checked modes additionally report when total live memory
   grows monotonically past a threshold with no drops in between
   (heuristic, IRW0621, advisory only).
4. **What is NOT guaranteed:** a bound on peak memory; reclamation
   timing inside a loop (an owner living to the end of a big loop
   iteration holds its memory — hoist drops with `drop(x)` if needed).

In no mode do we claim "no leaks" without the qualifiers above.

## 7. Data races (Phase 8 preview)

Threads see only `shared` handles of `Send`-marked types. Checked modes
serialize shared accesses with happens-before tracking and report
races (IR0630) with both access sites, like a tiny ThreadSanitizer.
Until threads exist, no data race is expressible: single-threaded
exclusive borrows cover everything.

## 8. Guarantee table (the one-screen truth)

| Guarantee | interp checked | compiled debug | compiled release |
|---|---|---|---|
| Use after move | compile time | compile time | compile time |
| Uninitialized read | compile time + runtime | compile time + runtime | compile time |
| Bounds | compile (provable) + runtime | compile + runtime | compile + runtime* |
| Overflow panic | yes | yes | yes |
| Dangling/double free | compile + runtime | compile + runtime | compile time |
| Iterator invalidation | compile time | compile time | compile time |
| Leak (pure ownership) | impossible | impossible | impossible |
| Leak (`shared` cycle) | **reported at exit** | **reported at exit** | not checked |
| Data race | n/a (no threads) | n/a | n/a until Phase 8 |

\* unless `[checks] bounds = "off"`.

## 9. Phase 1 scope statement (so expectations are exact)

Phase 1 shipped the front end (lexer, parser, name resolution, type
inference for the MVP subset, parameter-mode inference for direct
functions, use-after-move on locals/assignments, record field
checking) and Phase 2 shipped the checked-memory interpreter with
runtime panics for overflow/OOB rendered rustc-style.

Phase 3 (MIR) shipped: lowering to place-based MIR with drop
elaboration, definite-initialization analysis (IR0390), partial-move
analysis on records (IR0384), and iterator-invalidation analysis
(IR0502) — all three run in `ir check` / `ir run` before execution,
and `ir run file.ir --emit=mir` dumps the lowered form.

Phase 4 shipped the MIR interpreter (`ir run --backend=mir`):
the same checked-memory semantics as the tree-walker, pinned by a
differential suite (every corpus program must produce identical
stdout/stderr/exit codes on both tiers). Moves poison slots, drops
are executable statements, and parameter modes drive call-site
move-vs-borrow behavior.

Still later: NLL borrow regions (the MIR dataflow is the
foundation), tracking allocator + leak reports (Phase 6), compiled
mode (Cranelift, Phase 5+), enum execution. Everything listed as
target diagnostics in `docs/target-diagnostics/` that needs those
later phases is marked with the phase that delivers it.
