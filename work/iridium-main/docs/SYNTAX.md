# Iridium Syntax — answers to the open questions, with programs

Companion to SPEC.md. Each question gets a recommendation, the
reasoning, and 2-3 alternatives considered. Then 12 full example
programs showing the language as it should read. Programs here are the
acceptance targets for Phase 1's front end: every construct in them is
in the MVP grammar or explicitly marked (Phase 2+).

---

## Q1. Records, methods and "classes", staying pure Lua

**Recommendation: Lua's existing idiom, made static.**

A "class" is a plain table used as a namespace; the compiler gives it a
record type from the constructor:

```lua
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
print(a:describe())            -- Ada has 50
```

How the compiler sees it:
- `local Account = {}` at file scope declares a **namespace** (empty
  table with only function fields assigned later). The compiler records
  each `function Account.name(...)` / `function Account:name(...)`.
- `Account.new`'s return `{ owner = owner, balance = 0 }` fixes the
  record shape `{ owner: string, balance: int }`. Call sites of
  `Account.new` get that type; field typos are caught (IR0410).
- `function Account:deposit(amount)` desugars to
  `Account.deposit(self, amount)`. `self` has the record type; method
  resolution = namespace lookup, fully static.
- `a:deposit(50)` rewrites to `Account.deposit(a, 50)`; the receiver
  must have that method (IR0440 otherwise), and the inferred parameter
  mode of `self` (here: mutate) is applied to the receiver `a`.

Alternatives considered:
1. *A `class` keyword* — rejected: new notation for Lua users, and the
   table-namespace idiom is already universal in Lua.
2. *Structural typing without namespaces* (any table with the right
   fields) — rejected: typos in method names would find "some" method
   or none; the namespace anchor gives crisp errors.
3. *ML-style records with row polymorphism* — rejected for the surface
   language (invisible complexity in inference error messages).

Limitations (honest): no inheritance in Phase 1-7 (composition:
embed a record as a field). Single-dispatch only. Method calls on
`nil` are impossible by construction (the receiver type is known).

## Q2. `type X = A(...) | B(...)` and `is`, vs `match`

**Recommendation: both, sharing one exhaustiveness rule. `is`-chains
for one or two cases, `match` when it reads better.**

```lua
type Shape = Circle(radius: float) | Rect(w: float, h: float)

-- is-chain (each arm narrows the variable inside)
function area_of(s)
    if s is Circle then
        return 3.14159 * s.radius ^ 2
    elseif s is Rect then
        return s.w * s.h
    else
        return 0.0        -- only if you want a total function without
    end                   -- listing every variant
end

-- match (same exhaustiveness checking, less repetition)
function name_of(s)
    match s with
    case Circle then return "circle"
    case Rect   then return "rect"
    end
end
```

Exhaustiveness rule (one rule for both forms): a chain/match is
**total** if it covers every variant, or ends with a catch-all `else`
(arms may also bind: `case Circle(r) then return 3.14159 * r ^ 2`). If
a function returns a value and the chain is not total, IR0430 lists
the missing variants. If it is total and a listed variant cannot occur
(unreachable), IRW0130 warns.

Alternatives: `match` only (rejected: more ceremony for the 2-case
case), `is` only (rejected: nested pattern binding gets noisy),
C-style `switch` (rejected: new keyword, fallthrough hazard).

## Q3. `try` / `fail` vs `error` / `pcall`

**Recommendation: `fail`/`try`, no `pcall`, no `error()`.**

Rationale: `pcall` hides control flow (the function call site looks
infallible), which is exactly what Iridium removes. Typed failure as a
value keeps the Lua feel — `return fail(msg)` reads like `return nil,
msg` — while the compiler tracks it:

```lua
function parse_age(text)
    local n = tonumber(text)
    if n == nil then
        return fail("not a number: " .. text)
    end
    return n
end

local age = try parse_age("x")   -- failure propagates to caller
local age2 = parse_age("x")      -- IR0441: result might be a failure;
                                 -- handle it or add `try`
```

- `fail(msg)` has type `fail` (a failure value carrying a string
  message; Phase 2 adds typed payloads).
- A function's return type is `T | fail` if any path returns `fail`.
- `try f(x)` (a) re-raises upward if `f` failed — the enclosing
  function must itself be fallible, checked; or (b) at top level,
  ends the program with `error: msg`, exit 1.
- Handling locally: `local r = parse_age(s); if r is fail then ... end`
  — `is fail` narrows, mirroring `is Variant`.
- Panics stay for bugs (overflow, OOB); they are NOT catchable. Two
  mechanisms, two meanings: `fail` = expected failure, panic = bug.

Alternatives: multiple returns `nil, msg` (rejected: stringly typed,
easy to ignore); exceptions (rejected: invisible control flow); Result
type with `?` (rejected: sigil-soup, not Lua).

## Q4. 1-based vs 0-based indexing

**Recommendation: 1-based (Lua), with panics — never silent nil.**

`INDEX_BASE = 1`. `xs[1]` is the first element. Out of range at compile
time (provable, e.g. literal index): IR0421 error. At runtime: panic
IR0603 with the index, the valid range, and the source span — never
returns nil silently. `#xs` is the count.

Why not 0-based: the brief's SYNTAX_BASE is Lua 5.4 and INDEX_BASE = 1
is the stated default; every Lua idiom (`for i = 1, #xs`, `xs[#xs+1] =
v`) survives unchanged, which is the whole point of the language.
0-based would break the "any Lua programmer can read it" promise. The
cost (off-by-one habits from C/Rust) is mitigated by the compile-time
range check on literal indexes and the runtime panic.

Alternatives: 0-based (rejected above); 0-based with `xs[0]` =
out-of-bounds error (same, with extra confusion); half-open slices with
0-based `xs[1..n]` (Phase 8, undecided).

## Q5. Shared mutable state, closures, threads

**Recommendation: closures capture by move/copy; `shared(x)` for
explicit sharing; threads only with `shared` + checked `Send`/`Sync`
(Phase 8).**

```lua
local base = 10
local add_base = function(x) return x + base end   -- copies base (int)

local items = { 1, 2, 3 }
local total = 0
for _, v in ipairs(items) do
    total += v
end
```

- Value types (int/float/bool/string) capture by copy — cheap, no
  aliasing possible.
- Owning types capture by **move**: the closure owns them; using the
  original after is IR0382 (the error names the closure).
- To share deliberately: `shared(x)` makes a reference-counted handle;
  two closures capturing the same `shared` handle see one object.
  Interior mutability of a `shared` value is NOT allowed in Phase 1-6
  (no mutation through shared handles); it arrives with threads
  (Phase 8) behind `shared` + `atomic`/locked sections, race-detected
  in checked modes. This keeps `shared` cheap and honest now.
- Cycles: `shared` values forming a cycle at program end are reported
  by checked modes as leaks with the allocation sites (leak policy in
  MEMORY_MODEL.md).

Alternatives: capture-by-reference-always (rejected: dangling closures,
the Lua upvalue trap where a loop's closures all see the last value);
capture-by-move-only (rejected: makes the common "copy a few ints"
case painful); `var` capture lists (rejected: new syntax).

## Q6. `continue`

**Recommendation: add `continue`.** Lua lacks it only because `goto`
was its replacement; we removed `goto` (SPEC §11), so `continue`
restores the missing expressiveness with zero new notation cost (it
exists in every Lua dialect's wish list). Inside `for`/`while`/
`repeat` bodies only; IR0009 outside a loop. Drop of locals declared
in the current loop-body iteration runs before the jump (deterministic,
documented).

## Q7. `#` on strings

**Recommendation: `#s` = number of Unicode code points; `#raw(s)` =
bytes.** Rationale: strings are UTF-8 and user-facing; "length" should
match what iteration and slicing count. `s[1]` is the first code point
(as a 1-char string); `string.sub` slices by code points, checked.
Programmers needing byte layout use `#raw` and `string.rawsub`
(Phase 6).

## Q8. Module exports

**Recommendation: top-level `local` = private; top-level assignment
without `local` = export.** Exactly Lua's shape: what would be a
global in Lua is the module's public surface here. No `export`
keyword. `require("./util")` binds the other module's exports into a
namespace: `local Util = require("./util")` then `Util.sort(xs)`.
Static paths only (SPEC §11). Cyclic requires are a compile error
(IR0460) with the cycle path printed.

## Q9. Unsupported Lua features — the table

See SPEC.md §11 (setmetatable/load/_ENV/dynamic require/pcall/goto/
coroutines, each with its replacement). `pairs`/`ipairs` ARE supported
(records: iteration over fields in declaration order; arrays: element
order). Metamethod-based operator overloading arrives Phase 8 as
statically-checked `type` methods (`function Vec.__add(a, b)` inside a
type declaration — checked, no dynamism).

## Q10. Why not 0-based (the requested second opinion)

Given INDEX_BASE = 1 in Decisions, I keep it; the argument for 0 would
be pointer-arithmetic parity with Rust/C interop and slice math —
both are compiler-internal concerns invisible to the user. Verdict:
1-based is right for this language's audience. Flagged in Phase 0
report as requested.

## Q11. Compound assignment

**Recommendation: add `+= -= *= /= %= ..=`** (Lua 5.4 has none; Luau
has them). They read exactly like Lua's arithmetic and remove the
`x = x + 1` noise. `x += 1` requires `x` already declared (IR0401 if
not: "declare it with `local x = ...` first").

---

# Example programs (12)

These are the Phase 1 parser's acceptance corpus (constructs marked
"Phase 2+" are parsed but rejected by `ir check` with a clear
"not yet implemented in this phase" diagnostic until they land).

## P1 — hello, records, methods (MVP)

```lua
-- accounts.ir -- the golden example from the brief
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

## P2 — typed function, int/float discipline (MVP)

```lua
function area(w: number, h: number): number
    return w * h
end

print(area(3, 4))                       -- 12
print(area(3.0, 4.0))                   -- 12.0

local n = 5
print(n / 2)                            -- 2   (int division)
print(n / 2.0)                          -- 2.5 (float)
```

## P3 — namespace "class" (MVP)

```lua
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
print(a:describe())                     -- Ada has 75
```

## P4 — control flow (MVP)

```lua
local function classify(n)
    if n < 0 then
        return "negative"
    elseif n == 0 then
        return "zero"
    elseif n < 10 then
        return "small"
    else
        return "large"
    end
end

local i = 1
while i <= 5 do
    print(i, classify(i))
    i += 1
end

for j = 1, 10, 2 do
    if j == 5 then continue end
    print(j)                            -- 1 3 7 9
end
```

## P5 — arrays, ipairs, no iterator invalidation (MVP)

```lua
local xs = { 10, 20, 30 }
xs[#xs + 1] = 40                        -- append
local total = 0
for _, v in ipairs(xs) do
    total += v
end
print(total, #xs)                       -- 100 4
```

## P6 — use after move is an error (MVP, compile-fail)

```lua
local a = { 1, 2, 3 }
local b = a                             -- moves a
print(a[1])                             -- IR0382: `a` was moved to `b`
```

## P7 — copying is a word (MVP)

```lua
local a = { 1, 2, 3 }
local b = copy(a)
b[1] = 99
print(a[1], b[1])                       -- 1 99
```

## P8 — nil discipline (MVP for the check, full flow-typing Phase 2)

```lua
local names = { "Ada", "Alan" }
local first = names[3]                  -- string? (might be missing)
if first ~= nil then
    print(first)                        -- ok: checked
end
-- print(first) would be IR0420 here: `first` might be nil
local shown = first or "nobody"         -- narrowing by `or`
print(shown)                            -- nobody
```

## P9 — enums and is (Phase 2; grammar lands Phase 1)

```lua
type Shape = Circle(radius: float) | Rect(w: float, h: float)

function area_of(s)
    if s is Circle then
        return 3.14159 * s.radius ^ 2
    elseif s is Rect then
        return s.w * s.h
    end
end

local shapes = { Circle(1.0), Rect(2.0, 3.0) }
for _, s in ipairs(shapes) do
    print(area_of(s))
end
```

## P10 — fail/try (Phase 2; grammar lands Phase 1)

```lua
function parse_age(text)
    local n = tonumber(text)
    if n == nil then
        return fail("not a number: " .. text)
    end
    return n
end

local age = try parse_age("42")
print(age)                              -- 42
```

## P11 — deterministic drop, hooks (drop hooks Phase 3+)

```lua
local function make_counter()
    local n = 0
    return function()
        n += 1
        return n
    end
end

local next_id = make_counter()
print(next_id(), next_id(), next_id())  -- 1 2 3
```

## P12 — a slightly bigger program: sieve (MVP)

```lua
local function sieve(limit)
    local flags = {}
    for i = 1, limit do flags[i] = true end
    local primes = {}
    for i = 2, limit do
        if flags[i] then
            primes[#primes + 1] = i
            for j = i * i, limit, i do
                flags[j] = false
            end
        end
    end
    return primes
end

local ps = sieve(30)
for _, p in ipairs(ps) do
    print(p)                            -- 2 3 5 7 11 13 17 19 23 29
end
```
