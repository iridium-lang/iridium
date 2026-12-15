# A tour of Iridium

A 15-minute walk through the language, every snippet runnable. The
compiler's promise up front: **Lua's syntax, Rust's guarantees** —
static types, ownership, moves and borrows, checked nil, deterministic
drop, checked arithmetic — all of it *inferred*, with no `&`, `&mut`,
`'a`, `Box` or annotations anywhere in the surface language.

Every program below is in `examples/` or verified by
`scripts/doc-verify.ir` (which prints, and is pinned by, everything
this tour claims):

```bash
ir run examples/hello.ir               # the checked interpreter
ir run examples/stdlib.ir --backend=mir  # the MIR tier
ir build examples/sieve.ir -o sieve     # a native executable
```

## 1. Hello, inference

```lua
-- examples/hello.ir — types and parameter modes are inferred
function make_account(owner)
    return { owner = owner, balance = 0 }
end

function deposit(acct, amount)
    acct.balance = acct.balance + amount
end

local a = make_account("Ada")
deposit(a, 50)
print(a.balance)                        -- 50
```

Two inferences are doing the work here. `make_account`'s return fixes
the record shape `{ owner: string, balance: int }` — so field typos at
every call site are compile errors (IR0410), not runtime surprises.
And `deposit(acct, amount)` *reads* `acct.balance` and then *writes*
it — the compiler infers an exclusive-borrow parameter mode and
applies it at the call site: `a` is changed in place, and `a` is still
usable afterwards. Move, borrow or copy is decided per parameter from
how the body actually uses it (see `ir check examples/hello.ir
--show-modes`).

## 2. Types

Four scalar types — `int`, `float`, `string`, `bool` — plus records,
arrays and `nil`. Nothing else is exposed, and nothing needs
declaring:

```lua
print(type_of(1), type_of(1.0), type_of("s"), type_of(true))
-- int    float   string   bool
print(type_of({ 1, 2 }), type_of({ owner = "Ada" }))
-- array  record
```

Ints and floats do not mix silently (`1 < 2` is fine; `1 + 2.0` is a
type error), and division keeps its operand's discipline:

```lua
print(5 / 2)      -- 2    (int division)
print(5 / 2.0)    -- 2.5  (float)
print(5.0 / 2)    -- 2.5
```

Arithmetic is *checked*: an overflow, a divide by zero or an
out-of-range index is a runtime panic with a rustc-style diagnostic
and exit code 101 — never a wrapped value, never a silent nil
(IR0601/IR0602/IR0603). The escape hatch is `math.checked_add` and
friends, which return `nil` on overflow for you to handle.

Arrays are 1-based, homogeneous and grow by assignment to the next
slot:

```lua
local xs = { 10, 20, 30 }
xs[#xs + 1] = 40                    -- append
print(#xs)                           -- 4
```

Strings are UTF-8, and their length and indexing count *code points*,
not bytes:

```lua
local s = "héllo"
print(#s)                            -- 5
print(s[1], s[2])                    -- h   é
print(string.sub(s, 1, 2))           -- hé
```

## 3. Optionality: `T?` and the two ergonomics

Indexing a table yields `T?` — the value might be missing. The
compiler then *forces* you to handle that, three ways:

```lua
-- examples/narrowing.ir
local names = { "Ada", "Alan" }

-- The or-fallback: lhs is T?, the result is plain T
print(names[3] or "nobody")          -- nobody

-- The and-chain: every operand's own `~= nil` narrows it
local a = names[1]
local b = names[2]
if a ~= nil and b ~= nil then
    print(a .. "|" .. b)            -- Ada|Alan
end

-- The rhs is typed under the lhs's nil-tests:
local rows = { 10, 20 }
local r = rows[2]
if r ~= nil and r > 15 then          -- r is int here, not int?
    print("big", r)                  -- big 20
end
```

The rule that keeps this honest: **`nil` is the only falsy marker**.
`0`, `""` and `false` are all truthy, so `x or default` selects the
default exactly when `x` is missing — the same branch the old
`if x ~= nil then ... else default` boilerplate took, in one line.

Using an unchecked `T?` is a compile error (IR0420 "might be nil"),
which is what makes the ergonomics safe rather than pretty. These two
forms are Stage 6's F1; they were designed, landed, and then adopted
into the compiler's own source — `compiler/span.ir`'s six-deep lookup
tower is one flat `and`-chain today.

## 4. Ownership in one screen

```lua
-- examples/ownership.ir
local a = { 1, 2, 3 }

local b = copy(a)        -- explicit deep copy — copying is a word
b[1] = 99
print(a[1], b[1])        -- 1  99

-- local c = a          -- would MOVE a: using a afterwards is
-- print(a[1])          -- IR0382 at compile time, with the move site
print("a is still usable:", #a)   -- 3
```

Assignment moves; records and arrays are owned values; the move is
tracked so use-after-move is a *compile* error that names both sites.
When you actually want a copy you say `copy(x)` — one word, never a
surprise. Borrows appear as inferred parameter modes (section 1) and
are checked with non-lexical lifetimes; mutation through them is
exclusive, and iteration borrows the array so you cannot mutate the
collection you are iterating (IR0502). Every value drops at a
deterministic point, reverse declaration order per scope (SPEC §8.6) —
the rules are in [MEMORY_MODEL.md](MEMORY_MODEL.md).

## 5. The class idiom

```lua
-- examples/class.ir
local Account = {}

function Account.new(owner)
    return { owner = owner, balance = 0 }
end

function Account:deposit(amount)
    self.balance = self.balance + amount
end

function Account:describe()
    return self.owner .. " has " .. tostring(self.balance)
end

local a = Account.new("Ada")
a:deposit(50)
a:deposit(25)
print(a:describe())                  -- Ada has 75
```

A plain table used as a namespace is the "class": `a:deposit(50)`
resolves statically through `Account`, the receiver is checked to have
the method (IR0440 otherwise), and `self`'s inferred mode (here:
mutate) applies to the receiver. No inheritance — composition by
embedding a record as a field; no dynamic dispatch anywhere. For the
design reasoning see [SYNTAX.md](SYNTAX.md) Q1.

## 6. Modules

A file is a module. Top-level `local` is private; a top-level
assignment *without* `local` is the module's export surface — exactly
the Lua shape, made static:

```lua
-- examples/modules/util.ir
version = "1.0"
local secret = "hidden"             -- private to the module

function greet(name)
    return "hello, " .. name .. " (v" .. version .. ")"
end
```

```lua
-- examples/modules/main.ir
local util = require("./util")
print(util.greet("ada"))
print(util.shout("ada"))
```

`require` takes a static path (SPEC §11); cycles are a compile error
that prints the cycle (IR0460). Each module's top-level locals live in
their own namespace — a local named `A` in one module cannot truncate
another module's table anymore (Stage 6's F0 made that collision class
impossible; the pre-fix dodge in the compiler's own sources is gone).

## 7. The standard library

Three namespaces — `string`, `math`, `table` — plus the builtins
`print`, `tostring`, `tonumber`, `copy`, `type_of`, `ipairs`, and the
`os` services. Every namespace function is callable dotted
(`string.upper(s)`) or as a method (`s.upper()`).

```lua
-- examples/stdlib.ir, excerpt
print(string.format("{} {} v{}", "iridium", "rocks", 1))
print(string.split("a:b:c", ":")[2])            -- b
print(math.sqrt(144.0), math.floor(2.718), math.pi)
local maybe = math.checked_add(9223372036854775807, 1)
if maybe == nil then print("overflow caught") end

local xs = { 5, 3, 9, 1 }
table.insert(xs, 7)
table.sort(xs)
print(table.concat(xs, " < "))                   -- 1 < 3 < 5 < 7 < 9
```

`tonumber` is the parse builtin: identity on numbers, `number?` from
strings (nil when unparseable), and Stage 6's base form parses radixes
2-36 with the same overflow-to-nil rule — the idiom it enables with F1:

```lua
local n = tonumber("x", 10) or -1     -- parse-with-default, one line
print(n)                              -- -1
```

The `os` services run subprocesses without a shell:
`os.run(cmd, args)` takes an **argv array**, never a string, so there
is no quoting or injection surface; it returns the exit code as
`int?` (nil when the spawn itself failed). `os.getenv`, `os.getpid`
and `os.remove` round it out; all behave identically on the tree, MIR
and native tiers.

## 8. Errors and panics — two mechanisms, two meanings

Panics are for bugs (overflow, out of bounds, divide by zero, index
errors): uncatchable, rustc-styled, exit 101. Expected failure has its
own lane being designed — `fail`/`try` values (SYNTAX.md Q3, SPEC §6)
— and deliberately nothing of it is in the language yet; see section
11. What exists today for recoverable cases is the `T?` discipline
plus `math.checked_*` returning nil.

## 9. The tool around the language

```bash
ir run file.ir                     # type-check, then run (tree tier)
ir run file.ir --backend=mir       # the MIR tier
ir build file.ir -o prog           # native executable (Cranelift)
ir check file.ir --show-modes      # types + inferred parameter modes
ir fmt file.ir                     # canonical formatter
ir repl                            # state-keeping interactive session
ir explain IR0382                  # long-form error explanation
ir lex file.ir / ir parse file.ir  # token / AST dumps
```

The three execution tiers agree by construction: the differential
suite runs the corpus through the tree interpreter, the MIR tier and
the native backend and fails on any disagreement.

## 10. The compiler compiles itself

The striking part: `compiler/*.ir` — 18,846 lines of lexer, parser,
analyzer, MIR, C code generator, the whole front end — is written in
Iridium. The bootstrap is `ir` (Rust) building stage1, stage1 building
stage2, stage2 building stage3, with a hard fixpoint check that
stage2.c and stage3.c are **byte-identical** (10,228,743 bytes today),
re-verified on CI at every push. There is even a Rust-free recovery:
with nothing but a C compiler, `cc stage2.c rt/runtime.c` rebuilds a
working compiler from the checked-in artifact (the "seed" — CI runs
this step on every bootstrap).

The language features you met in section 3 are in the compiler's own
source: F1's fallback and chains removed 380 lines of guard
boilerplate from it. The whole story — stages, fixpoints, the sandbox
incidents — is in [SELFHOST_NOTES.md](SELFHOST_NOTES.md) and
[STAGE6_PLAN.md](STAGE6_PLAN.md).

## 11. What is deliberately *not* in the language (yet)

Honesty section, because the design docs discuss more than the
compiler implements:

- **`fail`/`try` errors-as-values** — designed (SYNTAX.md Q3), not
  implemented; panics are the only failure mechanism today.
- **Enums / `match` / `is`-chains** — designed (SYNTAX.md Q2), not
  implemented.
- **Closures, `shared(x)`** — deferred (Stage 6 plan F6).
- **Named record types (`type P = ...`)** — planned as F3.
- **Multiple returns (`local a, b = f()`)** — planned as F2.
- **`map<K,V>`** — planned as F4.
- **`goto`, `pcall`, `setmetatable`, `_ENV`, coroutines, dynamic
  `require`** — removed on purpose, each with its replacement listed
  in SPEC §11.

The Stage 6 plan ([STAGE6_PLAN.md](STAGE6_PLAN.md)) orders these by
cost and value; nothing lands without approval, and nothing lands
until the fixpoint survives it.

## 12. Where to go next

- [CHEATSHEET.md](CHEATSHEET.md) — the syntax on one page
- [examples/README.md](../examples/README.md) — the runnable gallery
- [SPEC.md](SPEC.md) — grammar (EBNF), types, ownership, drop order
- [USAGE.md](USAGE.md) — install, the full CLI, REPL, formatting
- [ERRORS.md](ERRORS.md) — every diagnostic code explained
