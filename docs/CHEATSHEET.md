# Iridium cheatsheet — the syntax on one page

Everything listed here is implemented and exercised by the tests; the
claims with outputs are pinned by `scripts/doc-verify*.ir` (each prints
what it checks, through the self-hosted compiler). Full rules:
[SPEC.md](SPEC.md). The prose tour: [TOUR.md](TOUR.md).

## Lexical

```lua
-- a comment to end of line
--[[ a long comment spanning lines ]]
local x = 1          -- declare before use (mandatory)
x = 2                -- reassign
```

## Types and literals

| form | type | example |
|---|---|---|
| integer | `int` | `42`, `0x2A` |
| float | `float` | `3.14`, `2.0` |
| string | `string` | `"hi"`, escapes `\n \t \" \\` |
| boolean | `bool` | `true` / `false` |
| nil | `nil` | `nil` |
| array | homogeneous | `{ 10, 20, 30 }` |
| record | by field set | `{ owner = "Ada", balance = 0 }` |
| optional | `T?` | any indexing result |

`type_of(v)` gives the type's name: `int float string bool array
record function nil`.

## Operators

| class | operators | notes |
|---|---|---|
| arithmetic | `+ - * / %` | int/float never mix silently; checked — overflow panics (IR0601) |
| concat | `..` | strings; numbers stringify via `tostring` |
| length | `#x` | arrays: element count; strings: **code points** |
| comparison | `< <= > >= == ~=` | `~=` is not-equal; `==` compares structurally, deep |
| and / or | `a and b`, `a or b` | short-circuit, bool operands |
| or-fallback | `x or default` | lhs `T?` → result `T`; **only nil is falsy** — `0`, `""`, `false` are truthy |
| compound | `+= -= *= /= %= ..=` | target must already exist |
| precedence | `or` < `and` < comparisons < `..` < `+ -` < `* / %` < unary | per SPEC §5; parenthesize when in doubt |

## Statements

```lua
if cond then ... elseif c2 then ... else ... end
while cond do ... end
repeat ... until cond
for i = 1, 10, 2 do ... end        -- numeric; step optional
for i, v in ipairs(xs) do ... end  -- arrays, 1-based
break
continue                            -- loops only
return expr                        -- from any nesting depth
```

Conditions may span lines: operator-leading continuation, with
`then`/`do`/`end` on their own lines.

## Functions and the class idiom

```lua
function f(a, b) return a + b end      -- global (a module export)
local function h(x) return x end       -- local; self-recursion works
function Tbl.new(o) return { o = o } end  -- namespace function
function Tbl:m(a) self.a = a end       -- method: self is parameter 1
obj:m(1)                               -- resolves to Tbl.m(obj, 1), statically
local g = f                            -- function VALUE into a binding
print(g(41))                           -- callable (monomorphic)
```

No overloads. Arity mismatch: IR0303. Types inferred from body and
call sites; explicit annotations available (`function f(x: int): int`).
Anonymous function expressions and closures capturing locals are
deliberately deferred (Stage 6 plan, F6) — `fail`/`try`, `match` and
`type` aliases likewise are not in the language yet (see TOUR §11).

## The nil discipline

```lua
local v = xs[3]              -- T?  (might be missing)
-- print(v)                  -- IR0420: might be nil — refused
print(v or "default")        -- T   (the or-fallback)
if v ~= nil then ... end     -- narrowed inside the body
if a ~= nil and b ~= nil then print(a .. b) end   -- every operand
-- narrowed in the body AND in the chain's rhs:
local r = rows[2]
if r ~= nil and r > 15 then print(r) end         -- r is int, not int?
```

## Ownership idioms

```lua
local b = a                  -- MOVES a; use-after is IR0382 at compile time
local c = copy(a)            -- explicit deep copy — copying is a word
function f(t) t.x = 1 end    -- inferred mode: exclusive borrow (mutate)
function g(t) return t.x end -- inferred mode: read borrow
```

Parameter modes are inferred, never written. `ir check f.ir
--show-modes` prints them. Iterating borrows the collection: mutating
it inside the loop is IR0502.

## Standard library

Dotted (`string.upper(s)`) or method form (`s:upper()`, `xs:concat(",")`):

| namespace | functions |
|---|---|
| `string` | len, sub, upper, lower, rep, find, format, byte, char, starts, ends, trim, split, codepoints |
| `math` | abs, floor, ceil, sqrt, min, max, pow, sin, cos, tan, random, random_seed, wrapping_add/sub/mul, checked_add/sub/mul; the value `math.pi` |
| `table` | insert, remove, sort, concat, map, filter, contains — mutating in place; map/filter take the array plus a named function |
| `os` | run, getenv, getpid, remove, read_file, write_file, stderr, args, exit |
| builtins | print, tostring, tonumber, tonumber(s, base), copy, type_of, ipairs |

Shape notes: `math.checked_*` and `tonumber` return `nil` on failure
(compose with `or`); `math.random` is deterministic under
`math.random_seed`; `os.run(cmd, argv_array)` never touches a shell.

## The checked runtime

Overflow, divide-by-zero, out-of-bounds index (read or write), indexing
a record with a non-field — compile errors when provable, else
rustc-style runtime panics with spans, exit code 101. Never a wrapped
int, never a silent nil.

## Diagnostics

`error[IRxxxx]` / `warning[IRWxxxx]`, source spans, labels, help
lines. `ir explain CODE` prints the long form; `--error-format=json`
for tooling. Catalog: [ERRORS.md](ERRORS.md).

## One-liners

```bash
ir run f.ir                        # checked interpreter
ir run f.ir --backend=mir          # MIR tier
ir build f.ir -o prog               # native executable
ir check f.ir --show-modes          # types + inferred modes
ir fmt f.ir                         # IRR_FMT_CHECK=1 = check only
ir repl
ir lex f.ir | ir parse f.ir         # token / AST dumps
```
