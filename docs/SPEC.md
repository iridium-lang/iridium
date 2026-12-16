# Iridium Language Specification

Version 0.1.0 — Phase 0 design document. Status: **proposed**.
This document is normative once Phase 1 lands: any divergence between this
spec and the implementation is a bug in one of them.

Iridium (`.ir`, command `ir`) is a statically-typed, memory-safe language
with Lua 5.4's surface syntax. A Lua programmer can read any Iridium
program without learning new notation. Underneath, the compiler enforces
Rust-grade safety: ownership, moves, borrowing with non-lexical
lifetimes, deterministic drop, checked `nil`, errors as values,
exhaustiveness. All of it is **inferred** — the user never writes `&`,
`&mut`, `'a`, `Box`, `unwrap` or `impl`.

---

## 1. Lexical structure

### 1.1 Source encoding

Source files are UTF-8. Line endings may be LF or CRLF; both normalize to
LF for span purposes. A file ends with an optional final newline. The
byte-order mark U+FEFF, if present at the very start, is skipped.

### 1.2 Names

```ebnf
name        = name_start { name_continue } ;
name_start  = latin_letter | "_" ;
name_continue = name_start | decimal_digit ;
```

`latin_letter` is ASCII `a`-`z` / `A`-`Z`. Non-ASCII identifiers are
deferred (see §13 Open questions). Keywords are reserved and cannot be
names:

```
and break do else elseif end false for function if in
local nil not or repeat return then true until while
as case copy is type try fail shared weak drop dynamic
```

`copy`, `shared`, `weak`, `drop`, `as`, `case`, `is`, `type`, `try`,
`fail`, `dynamic` are *soft keywords*: they remain valid names except
where they appear in their special position (e.g. after `local x =` the
word `copy` is the copy operator; `local copy = 1` is still legal).

### 1.3 Literals

```ebnf
int_lit     = [ "-" ] decimal_int | [ "-" ] hex_int ;
decimal_int = "0" | nonzero_digit { decimal_digit | "_" } ;
hex_int     = "0x" hex_digit { hex_digit | "_" } ;
float_lit   = [ "-" ] decimal_float ;
decimal_float
            = digits "." [ digits ] [ float_exp ]
            | "." digits [ float_exp ]
            | digits float_exp ;
float_exp   = ( "e" | "E" ) [ "+" | "-" ] digits ;
string_lit  = '"' { char } '"'  ;  -- escapes below
bool_lit    = "true" | "false" ;
nil_lit     = "nil" ;
```

`_` is a digit separator (`1_000_000`). `5` is an `int` (i64), `5.0` is a
`float` (f64). A number with a `.` or exponent but zero fractional digits
(`5.`) is a float. Hex integers are `int`.

String escapes: `\n \t \r \\ \" \' \0 \u{XXXXXX}` (1-6 hex digits, one
code point). Any other escape is IR0103. Strings are UTF-8; `\u{...}`
encodes the code point. Strings are immutable values with value
semantics; concatenation `..` produces a new string.

### 1.4 Comments

```ebnf
comment     = line_comment | block_comment ;
line_comment = "--" { any_char_except_newline } ;
block_comment = "--[" brackets "=" "]" ... "[" brackets "=" "]" ;
```

`--[[ ... ]]` (with any number of `=` in both delimiters, Lua-style
levelled long comments: `--[==[ ... ]==]`). Unclosed block comments
produce IR0003. Comments are not tokens; they are preserved in the
lossless token stream for `ir fmt`.

### 1.5 Operators and punctuation

```
+  -  *  /  %  ^        arithmetic
..                       string/list concat
==  ~=  <  >  <=  >=     comparison
and or not               logic
=                        assignment (also += -= *= /= ..= %=)
#                        length
.  :  [  ]  (  )  {  }  ,  ;  ?  |  @
```

`^` is right-associative (like Lua); everything else left-associative.
Statements are newline-terminated; a statement is complete when the
parser cannot continue an expression on the next line (no semicolons
required; a lone `;` is an empty statement, allowed and ignored).

---

## 2. Type system

### 2.1 Primitive types

| Type     | Values                                              |
|----------|-----------------------------------------------------|
| `int`    | 64-bit two's-complement signed integer, i64         |
| `float`  | 64-bit IEEE 754, f64                                |
| `bool`   | `true` / `false`                                    |
| `string` | UTF-8, immutable, value semantics                   |
| `nil`    | only the value `nil` (unit type of optional-ness)   |

Number literals are untyped until inference resolves them: `5` defaults
to `int`, `5.0` to `float`; integer literals used where `float` is
expected are converted (`2 * 3.5` is `7.0`, a float).

### 2.2 Composite types

```ebnf
type_expr   = name [ type_args ] [ "?" ] ;
type_args   = "<" type_expr { "," type_expr } ">" ;
record_type = "{" { field_decl } "}" ;  -- sugar, desugars to a name
```

- **Record** — a table with known fields, e.g. `{ name: string, age: int }`.
  Value type: assignment moves it; `copy(r)` duplicates it.
- **Array** — `T[]`, contiguous homogeneous list, 1-based. Value type.
- **Function** — `fun(A, B): C` in diagnostics text (never written by the
  user except in annotations: `(a: int, b: int): int`).
- **Enum** (tagged union) — `type Shape = Circle(radius: float) | Rect(w: float, h: float)`.
  Each variant carries named fields. Value type.
- **Optional** — `T?` means "T or nil". `nil` is the only inhabitant of
  the none-case; no sentinel values.
- **Dynamic** — the `dynamic` escape hatch (off by default, see §10).
- **Shared** — `shared(T)` reference-counted; see docs/MEMORY_MODEL.md.

Types are fully inferred: annotations are optional everywhere except
exported/library signatures, where `ir check` emits a warning (IRW0106)
if a public function's parameters/returns are not annotated.

### 2.3 Inference

Whole-function Hindley-Milner-style inference with:
- literal defaults (`5` → `int` unless a float is demanded),
- unification across branches (`if`/`else` arms unify the variable's
  type),
- record shape unification from constructors: `{ owner = "Ada", balance = 0 }`
  infers `{ owner: string, balance: int }`,
- field-name checking: `acct.balnce` is IR0410 with "did you mean
  `balance`?" via edit distance,
- generics: functions inferred polymorphic over parameter types they
  don't inspect; monomorphized at call sites (Phase 2+).

The first Phase 1 slice implements literal inference, records, arrays,
and functions; generics land in Phase 2.

### 2.4 Subtyping and conversion

There is no implicit numeric subtyping: `int` and `float` do not mix
(`1 + 1.5` is IR0402 with the fix `1.0 + 1.5`). Explicit conversions:
`tofloat(n)`, `toint(f)` (truncating; IRW0110 warns if the fractional
part is non-zero), `tostring(v)`, `tonumber(x)` — identity on numbers
(`int` stays `int`, `float` stays `float`; the result is `int?` /
`float?` accordingly), and on strings `tonumber(s) -> float?` parses
`s` as a **float** (nil if it is not a number). Integer strings parse
digit-by-digit (e.g. via `string.codepoints`); `tonumber("42")` is
`42.0`, so the declared type is true on every path.

The base form `tonumber(s, base)` (Stage 6, F0): `s` must be a
string and `base` an int in `2..=36`; the result is `int?`, parsed
with exactly Rust's `i64::from_str_radix` grammar — an optional
`+`/`-` sign, then one or more case-folded digits valid in the base,
and nothing else (no surrounding whitespace, no `0x` prefix). Any
other first argument, a non-int or out-of-range base, or a parse
failure (including the overflow edge: `-9223372036854775808` parses,
`+9223372036854775808` does not) evaluates to nil — errors are
values here, not checks. The one-argument form is unchanged.

### 2.5 Optional (`nil`) discipline

Indexing an array (`xs[i]`) yields `T?` only when the compiler cannot
prove `1 <= i <= #xs`. Where it can (literal index in range, `for i = 1, #xs`
loops, guarded `if i <= #xs` narrowing), the result is `T` and no check
is needed. A `T?` value flows into: comparisons against nil, `or`
fallback (`x or 0`), or must be narrowed first. Using `T?` where `T` is
needed is IR0420 with a suggested `if x ~= nil then` or `x or default`.

Narrowing is flow-sensitive. Two forms narrow a `T?` binding to `T`:

- **Guard arm**: inside `if x ~= nil then ... end` (and in the `else`
  arm of `if x == nil then ... end`), `x` is `T`.
- **Early-exit guard**: `if x == nil then return end` — the first arm
  cannot fall through, so reaching past the `end` means the condition
  was false and `x` is `T` for the rest of the enclosing block. The
  same holds when the arm ends in `break`, `continue` or `os.exit`:
  those statements never continue the block, so control below the
  guard implies `x ~= nil`.

Assigning to the binding (or re-declaring it) discards the narrowing:
the new value may be nil again, and the binding reverts to its
declared type until narrowed once more. (F1 lifted the Phase-1
restriction on `and`-combinations:) an `and`-chain narrows every
operand in two places — each operand's own nil-test narrows the RIGHT
operand's typing as the chain is walked (`x ~= nil and x.f` needs
`x` as `T` inside the rhs) and the whole chain narrows the guarded
body. `or` never narrows (its right operand runs only when the left
was falsy); field and index expressions are still not narrowed —
only simple names.

The **`or`-fallback** (F1): `x or default` types as `T` when `x` is
`T?` and the default is `T`. `T? or T?` stays `T?`, so
`x or y or 0` composes to `T`; bool operands keep `bool` — there is
no ternary idiom beyond the fallback. Evaluation is the value-select
the tiers already run: the truthy side's value is the result. The
move interaction, pinned: the nil check READS `x` (a tag read —
never a move); the selected value follows the normal move rules; and
because either operand may be the selected one and the checker cannot
prove which, an or consumed by a moving context (local init,
assignment value, consume-mode call argument) marks BOTH operands
moved-from when their type is owning (record/array/function, or `T?`
of those) — using either is use-after-move until the binding is
re-assigned. Copy-type operands (`int`/`float`/`bool`/`string`, or
`T?` of those) keep the copy rule: the binding stays usable.

### 2.6 Enums, `is`, exhaustiveness

```lua
type Shape = Circle(radius: float) | Rect(w: float, h: float)

function area_of(s)
    if s is Circle then return 3.14159 * s.radius ^ 2 end
    if s is Rect then return s.w * s.h end
end
```

`is` narrows within the guarded scope (flow typing). After an `if ... is`
chain covering all variants (either explicit `elseif`s or a final
`else`), the value is fully narrowed. Missing variants in a chain that
claims totality (ends with `else` where no variant was skipped) produce
IR0430 "missing case `Rect`". `match` is provided as cleaner sugar
(§SYNTAX.md Q2) with the same exhaustiveness rules.

### 2.7 Error values: `fail` and `try`

```lua
function parse_age(text)
    local n = tonumber(text)
    if n == nil then return fail("not a number: " .. text) end
    return n
end

local age = try parse_age(input)
```

`fail(msg)` creates a `fail T` value (a typed error). A function whose
    body can `return fail` has fallible return type `T | fail`. `try`
propagates the failure to the caller; an unhandled failure reaching
`main`'s end prints `error: <message>` and exits with code 1. Errors are
values, not exceptions: no `pcall`, no stack unwinding, all control flow
visible. Details in SYNTAX.md Q3.

---

## 3. Ownership, moves, borrows

Full rules in docs/MEMORY_MODEL.md; summary:

1. Every value has exactly one **owner**: a local, a field, an element,
   or a temporary.
2. **Value types** (int, float, bool, string payload references, and
   composites thereof) are **copied** on assignment — copy semantics like
   Lua numbers. Strings: immutable, cheap to copy (refcount-free,
   pointer + len; compiler may share buffers because they cannot be
   mutated).
3. **Owning types** (records, arrays, enums containing owning fields,
   buffers) are **moved** on assignment: `local b = a` moves `a`.
   Use after move is IR0382. Copy with the explicit word `copy(a)`.
4. **Borrows are inferred and second-class.** `deposit(a, 50)` reads
   `acct.balance = acct.balance + amount` in the body and does not
   escape `acct`, so the caller passes `a` by exclusive borrow; the
   user writes nothing. Borrows cannot be stored in tables, returned,
   or survive past the callee's return.
5. **No hidden aliasing.** Mutating a table while a loop iterates it, or
   while a borrow is live, is a compile error (IR0502). No
   `setmetatable` tricks, no `load`, no `_ENV` (§11).
6. **Drop is deterministic**: owners release memory in reverse
   declaration order at scope end; conditional moves use drop flags;
   `drop(x)` runs a user-defined `drop` hook early.

---

## 4. Statements and blocks

Full EBNF in §12; summary. Statements: `local` (with optional `: type`
annotation), assignment, compound assignment, function calls, `if`,
`while`, numeric `for`, iterator `for` (`for k, v in pairs(xs)`), `for v
in xs` (iterator objects, Phase 6), `return`, `break`, `continue` (yes,
Iridium adds `continue` — Lua lacks it; SYNTAX.md Q6), `type`
declarations, `drop(x)`.

`local x = e` evaluates `e`, infers `x`'s type. Reassigning a local with
`= ` keeps the declared type (no re-inference). `local` shadowing in
nested blocks is allowed (IRW0104 warns if the shadowed name is unused
after the shadow point... — actually: warns only when the outer variable
is then never read again, which is the "you meant one variable" case).

## 5. Expressions

Precedence, lowest to highest (Lua table, extended with `is`):

```
or
and
comparison  ( ==  ~=  <  >  <=  >=  is )
..          (right-assoc)
+  -
*  /  %
not  unary-
^           (right-assoc)
postfix:  . name   : name ( args )   [ expr ]   ( args )   ?:
primary:  literal, name, ( expr ), table constructor, function expr
```

`and`/`or` are short-circuit and **must** be type-uniform (both arms the
same type, modulo `T?`/`T` unification: `x or 0` where `x: int?` gives
`int`). `not` is total on bools. `==`/`~=` compare values structurally
(deep for records/arrays/enums/strings). `#xs` is length (arrays: number
of elements; strings: bytes — SYNTAX.md Q7 decides bytes vs code points:
**code points** for strings, with `#raw(s)` bytes, decided in SYNTAX).

## 6. Functions, closures, methods

```lua
function f(a, b) return a + b end      -- sugar for local f = fun... at
                                        -- chunk top level: global-ish
local g = function(a, b) return a + b end
function Account:deposit(amount) ... end  -- method on record/table namespace
local h = function(x) return x + captured end  -- closure capture
```

Functions are values. Closures capture by **move** by default (captured
owning value is moved into the closure; IR0520 if you use it after) or
by **copy** for value types; `shared` closures (SYNTAX.md Q5) can
capture by shared reference when threads/async exist (Phase 8). Methods
`obj:method(args)` desugar to `Account.method(obj, args)` with `self`
implicit. The receiver type checks statically; `Account:deposit(a, 50)`
where `Account` is a namespace is IR0440.

**Parameter modes are inferred** (core feature; MEMORY_MODEL.md):
- **read** (borrow, shared): body only reads the parameter,
- **mutate** (exclusive borrow): body writes through it, doesn't escape it,
- **consume** (move): body stores it, returns it, or drops it.

`ir check --show-modes` prints the inferred mode per parameter. Mode
conflicts at call sites are IR0510 ("`deposit` changes `acct` in place,
but `acct` is already being read by the loop" etc.).

## 7. Generics (Phase 2+)

Inferred; written only by library authors: `function first<T>(xs: T[]): T?`.
Monomorphized. Behavior sharing via statically-checked method tables
(dynamic dispatch is Phase 8). No trait syntax in the surface language
in Phase 1-7; "traits" exist in MIR as resolved method sets.

## 8. Runtime semantics

### 8.1 Integer arithmetic

`+ - *` on `int` **panic on overflow** in the interpreter and in
compiled debug builds (IR0601 at runtime). Release builds wrap? No —
**release keeps panic-on-overflow for `int` too** (checked by default,
`math.wrapping_add` etc. for opt-in). Division `/` on two ints is
integer division truncating toward zero; `x / 0` and `x % 0` panic
(IR0602). `^` promotes to float (like Lua: `2 ^ 3` is `8.0`).

### 8.2 Float semantics

f64, IEEE 754. Division by zero gives inf/nan (no panic). `==` on floats
follows IEEE (nan ~= nan). `math.isnan`, `math.isinf` provided.

### 8.3 Panics

A panic aborts with a rustc-style diagnostic pointing at the source
line, e.g. `attempt to add with overflow` with the span of the
expression, exit code 101. Interpreter prints a source-level backtrace
(call chain with spans). Compiled: abort (no unwind; documented). Panics
are not catchable in-language (use `fail`/`try` for recoverable errors).

### 8.4 Indexing

`xs[0]`, `xs[#xs + 1]` and any index provably out of range at compile
time is IR0421. At runtime, out-of-range read/write is a panic
(IR0603) — never silent nil. Narrowing: `if i >= 1 and i <= #xs then`
makes `xs[i]` a `T` inside.

### 8.5 Equality

Structural. `1 == 1.0` is type error (§2.4); compare `toint` or floats
explicitly. Records with same fields/structurally equal contents are
`==`. Functions compare by identity.

### 8.6 Drop order

Reverse declaration order within a scope. Function arguments drop in
reverse order at return (after the return value is computed). Temporaries
drop at end of the enclosing statement. `drop(x)` is a statement that
runs hooks + releases early; using `x` after is IR0382-style (moved).

## 9. Modules and visibility

Phase 7. A file is a module; `local M = require("math")` style with
statically-known paths only; no dynamic `require` (§11). Exported items
are those not declared `local`... — **decision**: exports must be
explicit: `export function ...` / `export local` is NOT Lua-like;
instead, everything at chunk top level is exported unless `local`
(decided in SYNTAX.md Q8, recommendation: top-level `local` = private,
non-`local` = exported, exactly Lua's global-assignment shape).

**Memoization**: modules are identified by canonical path. A module's
top level runs exactly once per program — at its first `require` site.
Every later `require` of the same file (from the same chunk or from a
different module, diamond dependencies included) yields the *same*
module instance: the same exported values, the same functions, the
same shared state. Mutating an exported array or record through one
require site is visible through every other. This is Lua's
`package.loaded` semantics, made static; a `require` cycle is a
compile error (IR0105-class) because the first copy never finishes.

**Module-local namespacing** (Stage 6, F0): when a module's top
level is inlined into the using chunk, every top-level `local` is
renamed `mod<n>_L_<name>` (a numeric suffix disambiguates
collisions), so modules no longer share one namespace for their
private bindings. Nested locals, parameters and loop variables
shadow the renaming; a module local that shares a name with one of
the module's own exports keeps the long-standing behavior (its
references resolve to the export). This is an implementation detail
of module merging — no observable semantics change for programs
that did not rely on the collision.

## 10. The `dynamic` escape hatch

Off by default (`dynamic = "off"` in Iridium.toml). With
`dynamic = "on"`, `local d: dynamic = xs[i]` opts a binding into
runtime-checked dynamic access (`d.anything` compiles, each access
runtime-checked, like Lua without the safety). Dynamic values never
flow into static code without an explicit `assert_type`/narrowing.
Phase 8. Until then, heterogeneous tables are typed as arrays of a
common supertype or enums.

## 11. Deliberately unsupported (replaced by)

| Removed | Because | Replacement |
|---|---|---|
| `setmetatable` / metamethods | defeats static field checking | methods on records; operator overloading via `type`-declared methods (Phase 8, still statically checked) |
| `load` / `loadstring` | code from strings at runtime defeats everything | ahead-of-time compilation; `ir repl` |
| `_ENV` / dynamic globals | invisible data flow | modules, explicit imports |
| dynamic `require` | unknown dependency graph | static module paths in Iridium.toml |
| `pcall` / `error()` | invisible control flow | `fail`/`try` typed errors; panics for bugs |
| coroutines | needs runtime support first | Phase 8, `seq`/`gen` iterators via `yield`-style functions |
| goto/labels | harms borrow analysis & readability | structured control flow + `break`/`continue` |

## 12. Grammar (EBNF, complete)

```ebnf
chunk        = { stat } [ laststat ] ;
stat         = ";" 
             | localstat
             | assignment
             | funcstat
             | funcname stat-sep
             | "if" exp "then" block { "elseif" exp "then" block } [ "else" block ] "end"
             | "while" exp "do" block "end"
             | "repeat" block "until" exp
             | "fornstat" | "foristat"
             | "return" [ explist ] 
             | "break"
             | "continue"
             | "drop" name
             | "type" name "=" enumdef
             | expstat ;
laststat     = "return" [ explist ] | "break" ;

localstat    = "local" namelist_att [ "=" explist ] ;
namelist_att = name [ ":" type_expr ] { "," name [ ":" type_expr ] } ;
assignment   = varlist "=" explist
             | varlist opassign explist ;
opassign     = "+=" | "-=" | "*=" | "/" | "%=" | "..=" ;
varlist      = prefixexp { "," prefixexp } ;

funcstat     = "function" funcname funcbody ;
funcname     = name { "." name } [ ":" name ] ;
funcbody     = "(" [ parlist ] ")" [ ":" type_expr ] block "end" ;
parlist      = name [ ":" type_expr ] { "," name [ ":" type_expr ] } [ "..." ] ;

fornstat     = "for" name [ ":" type_expr ] "=" exp "," exp [ "," exp ] "do" block "end" ;
foristat     = "for" namelist "in" explist "do" block "end" ;

enumdef      = variant { "|" variant } ;
variant      = name [ "(" fielddecls ")" ] ;
fielddecls   = name ":" type_expr { "," name ":" type_expr } ;

block        = { stat } [ laststat ] ;
(* `return` is both a stat and the laststat: a return that is not the
   block's final statement is an ordinary statement — code after it is
   dead but still type-checks (Stage 0; matches the EBNF, where return
   appears in stat). *)

explist      = exp { "," exp } ;
exp          = nil_lit | bool_lit | int_lit | float_lit | string_lit
             | "copy" "(" exp ")" 
             | "shared" "(" exp ")" | "weak" "(" exp ")"
             | "try" prefixexp
             | prefixexp
             | exp binop exp
             | unop exp
             | exp "?" ":" exp ":" exp        -- ternary sugar (deferred)
             | tablecons
             | functionexp ;

prefixexp    = var | functioncall | "(" exp ")" ;
var          = name | prefixexp "[" exp "]" | prefixexp "." name ;
functioncall = prefixexp args | prefixexp ":" name args ;
args         = "(" [ explist ] ")" | tablecons | string_lit ;

tablecons    = "{" [ fieldlist ] "}" ;
fieldlist    = field { [ "," | ";" ] field } [ "," | ";" ] ;
field        = "[" exp "]" "=" exp | name "=" exp | exp ;

binop        = "+" | "-" | "*" | "/" | "%" | "^" | ".." | "==" | "~=" 
             | "<" | ">" | "<=" | ">=" | "and" | "or" | "is" ;
unop         = "not" | "-" | "#" ;

functionexp  = "function" "(" [ parlist ] ")" [ ":" type_expr ] block "end" ;
```

(Pratt parsing implements `exp: binop` with the precedence table in §5;
the EBNF is the reference shape.)

## 13. Standard library outline (Phase 6+)

- `print`, `tostring`, `tonumber`, `copy`, `type_of` — core (Phase 1 has
  `print`, `tostring`, `tonumber`).
- `string`: `len sub upper lower rep find format` (checked slicing);
  `codepoints(s) -> int[]` (Stage 0) — the Unicode code points of `s`,
  one int each, computed once (the self-hosted lexer's input view).
- `table`/`array`: `insert remove sort concat map filter` (checked).
- `math`: `abs floor ceil sqrt min max pow wrapping_add checked_add sin
  cos tan` …
- `io` (Stage 0 bootstrap surface): `read_file(path) -> string?` —
  reads a whole UTF-8 file; nil on any error (missing file,
  permission, directory, not valid UTF-8). `write_file(path, text)
  -> bool` — creates or truncates, writes UTF-8; false on any error.
  `stderr(text) -> nil` — writes text to standard error **without**
  appending a newline (the caller owns line breaks). Errors are
  values, not panics: callers branch on nil/false. File handles
  (`open close lines`) are a later phase.
- `os` (Stage 0 bootstrap surface): `args() -> string[]` — the
  program's arguments. `ir run FILE.ir -- a b` passes `["a", "b"]`
  (no `--` means none); a natively built executable sees its own
  `argv[1..]` (the program name is excluded, matching the `ir run`
  convention). `exit(code: int)` — never returns; flushes output and
  terminates the process with `code` (the OS keeps the low 8 bits on
  Unix). An explicit exit does not run the exit-time leak report.
  Stage 5 adds four process services (identical on every tier — one
  shared implementation): `run(cmd: string, args: string[]) -> int?`
  — execute `cmd` with the **argv array** `args` (never a shell
  string; no injection surface by construction; PATH lookup like
  std::process), stdio inherited (the child writes to the parent's
  stdout/stderr in write order). Returns the exit code (`int`) on
  normal termination, `128 + signal` if the child died by signal N,
  and `nil` if the child could not be spawned at all (ENOENT, EACCES,
  ...) — errors are values, like io's. A non-string element in the
  argv array is a runtime IR0604 panic (the declared shape can only
  say "array"). `getenv(name: string) -> string?` — the environment
  variable, `nil` when unset (or not valid UTF-8).
  `getpid() -> int` — the process id. `remove(path: string) -> bool`
  — unlink the file, `false` on any failure (missing, permission, a
  directory — directories are not supported).
- `fs`, `env`, `time`, `process`, `random`.
- `test` (for `ir test`), `fmt` (formatting, `%`-free, `{}` slots).

## 14. Open questions (answered in SYNTAX.md)

All questions from the brief, with recommendations: classes/records
surface (Q1), `is`-chains vs `match` (Q2), `try`/`fail` vs `pcall`
(Q3), 1-based indexing and OOB behavior (Q4), shared state/closures
(Q5), `continue` (Q6), `#` on strings (Q7), module exports (Q8),
unsupported features table (§11 above, Q9), 0-based alternative
considered (Q10).

## 15. Changes from the master prompt, with reasons

- `continue` added (Lua lacks it); justified in SYNTAX.md Q6.
- `int` overflow panics in **release** too (prompt allows "bounds checks
  configurable" for release; overflow panic stays) — safer default;
  `math.wrapping_*` opt-out exists. Easy to flip via Iridium.toml.
- Compound assignment `+=` etc. added (Lua lacks it); SYNTAX.md Q11.
- Struct equality on records/arrays/enums (deep), not Lua's reference
  equality for tables — statically typed values merit structural
  equality; `raweq(a, b)` for identity.
- Soft keywords `copy`/`fail`/`try`/`is` instead of hard keywords, to
  keep maximum Lua compatibility for plain names.
- Export rule: top-level non-`local` = exported (Q8) rather than a new
  `export` keyword.
