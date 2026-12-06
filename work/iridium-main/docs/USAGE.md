# Using Iridium — the `ir` compiler

Iridium is a statically checked, memory-safe language with Lua-flavored
syntax. The `ir` driver runs programs in a checked tree-walking
interpreter, executes them on the MIR tier, or compiles them to native
executables with Cranelift.

Project home and documentation: <https://iridium-lang.github.io>

## Installing

### Prebuilt binaries

Every `v*` release ships:

- `iridium-linux-x86_64.zip` — `ir` for x86_64 Linux
- `iridium-windows-x86_64.zip` — `ir.exe` for x86_64 Windows (MinGW build)
- `iridium-<version>-<pkgrel>-x86_64.pkg.tar.zst` — Arch Linux package

Unzip the archive and put `ir` (`ir.exe` on Windows) on your `PATH`.

### Arch Linux

```bash
sudo pacman -U iridium-<version>-<pkgrel>-x86_64.pkg.tar.zst
```

The package installs `/usr/bin/ir`, the examples, the docs and the
license. `gcc` is an **optional** dependency: `ir run`/`check`/`fmt`/`repl`
work without it, and only `ir build` needs a system C linker. After
installation the hook prints the documentation URL:
<https://iridium-lang.github.io>.

### From source

```bash
cargo build --release -p ir-driver
./target/release/ir --version
```

Copy `target/release/ir` (or `ir.exe`) anywhere on your `PATH`.

## Quick start

```bash
ir run examples/hello.ir                     # checked interpreter
ir run examples/stdlib.ir --backend=mir      # MIR interpreter
ir build examples/sieve.ir -o sieve          # native executable
./sieve
```

`ir run` type-checks first and reports diagnostics rustc-style. Program
output goes to stdout; diagnostics go to stderr.

## Command line

```
ir run FILE.ir [OPTIONS]       type-check, then run in the checked interpreter
ir build FILE.ir [OPTIONS]     compile to a native executable
ir check FILE.ir [OPTIONS]     type-check only
ir lex FILE.ir                 print the token stream (stable dump format)
ir fmt FILE.ir                 format in place (IRR_FMT_CHECK=1 = check only)
ir repl                        interactive REPL
ir explain CODE                long-form explanation of a diagnostic code
ir version | --version | -V    print the version
ir --help | -h                 print this summary
```

### Options

| Option | Applies to | Meaning |
|---|---|---|
| `--backend=tree\|mir` | `run` | execution tier (default `tree`) |
| `--emit=tokens\|ast\|mir` | `run` | dump the requested representation instead of running |
| `-- ARGS` | `run`, `repl` | program arguments, returned by `os.args()` (native binaries read their own `argv[1..]`) |
| `--max-steps N` | `run` | interpreter statement budget (default 5000000; interpreters only) |
| `--max-depth N` | `run` | interpreter call-depth budget (default 512, at most 100000; native binaries read the same budget from `IRR_MAX_DEPTH`, default 512) |
| `--show-modes` | `check` | print inferred parameter modes |
| `--time` | `run`, `build` | print per-stage timings to stderr |
| `--error-format=json` | all | one JSON diagnostic per line |
| `--color=auto\|always\|never` | all | terminal colors (also honors `NO_COLOR`) |
| `--deny-warnings` | all | treat warnings as errors |
| `--release` | `build` | optimize; leak tracking off |
| `-o NAME` / `--out=NAME` | `build` | output executable name |

`ir build` writes the executable into the current directory, defaulting
to the source file stem (`.exe` is added on Windows). The `.o` file is
written next to it. Native builds need a C linker: `cc`/`gcc` on Unix,
MinGW-w64 on Windows. The compiler embeds a matching runtime archive, so
no extra Iridium libraries are needed at link time.

### Exit codes

| Code | Meaning |
|---|---|
| `0` | success |
| `1` | compile errors, denied warnings, or `IRR_FMT_CHECK=1 ir fmt` finding changes |
| `2` | command-line misuse (bad command or option) |
| `101` | runtime panic (overflow, out-of-bounds, divide by zero, …) |

## Token dump (`ir lex`)

`ir lex FILE` tokenizes one file and prints the stream in the **stable
dump format** — a format whose only purpose is to be identical across
compiler versions and across implementations (the self-hosted lexer,
`compiler/lexer.ir`, must reproduce it byte for byte). It is not the
`--emit=tokens` listing: that one prints Rust `Debug` values with
line:column prefixes and is only a debugging aid.

One line per token, LF endings, single-space fields:

```
KIND LO HI [VALUE]
```

* `KIND` — the token kind name, exactly the `Tok` variant name
  (`Int`, `Float`, `Str`, `Ident`, keyword names like `Local`, operator
  names like `DoubleSlash`, `Newline`, `Eof`).
* `LO`, `HI` — decimal byte offsets of the half-open span `[LO, HI)`
  in the file's UTF-8 bytes; the same offsets the diagnostics renderer
  uses in `-->` lines.
* `VALUE` — present only on the payload-bearing kinds:
  * `Int` — the value in decimal (recovered malformed numbers dump as `0`);
  * `Float` — the value in `tostring` form (integral finite floats keep
    `.0`, everything else is the shortest round-trip decimal);
  * `Str` — the decoded value, double-quoted, escaped with `\\`, `\"`,
    `\'`, `\n`, `\t`, `\r`, `\0`, `\u{h…}` for other code points below
    0x20 and for 0x7f (lowercase hex, no padding); every other code
    point (including all non-ASCII) appears literally;
  * `Ident` — the name, raw.

Runs of `Newline` collapse to one line, and leading/trailing `Newline`
lines are dropped — the same shape the parser consumes. The stream
always ends with the `Eof` line (in an empty file: `Eof 0 0`).

Lexical diagnostics are not part of the dump: they go to stderr
through the standard renderer, exactly like `ir check`, and the exit
code is 1 when any of them is an error. Example:

```
$ printf 'local x = 1.5\n' > demo.ir
$ ir lex demo.ir
Local 0 5
Ident 6 7 x
Assign 8 9
Float 10 13 1.5
Eof 14 14
```

## AST dump (`ir parse`)

`ir parse FILE` lexes and parses one file and prints the AST in the
**stable dump format** — like `ir lex`, a format whose only purpose is
to be identical across compiler versions and implementations (the
self-hosted parser, `compiler/parser.ir`, must reproduce it byte for
byte). It is not the `--emit=ast` listing: that one prints Rust
`Debug` and is only a debugging aid. No module expansion and no
analysis run.

One line per node, LF endings, pre-order (parent first), indented two
spaces per depth level:

```
KIND LO HI [FIELDS...]
```

* `KIND` — the node kind name (46 kinds): the Rust AST variant/struct
  name, with the two collisions disambiguated (`Stmt::Expr` prints
  `ExprStmt`; the trailing `RetStmt` struct is distinct from
  `Stmt::Return`, which wraps one).
* `LO`, `HI` — decimal byte offsets of the node's half-open span in
  the file's UTF-8 bytes. Nodes with no span of their own (the tuple
  and struct helpers) print a documented derivation: `NameTy` the
  name's span, `IfArm` `cond.lo .. block.hi`, `FuncName`
  `base.lo .. (method | last path | base).hi`, `FnBody`
  `(first param name | ret | block).lo .. block.hi`, `Param`
  `name.lo .. (type | name).hi`, `Variant`
  `name.lo .. (last field type | name).hi`, `Chunk` the block's span.
* `FIELDS` — payloads and list counts, space-separated:
  * `Bool` — `true` / `false`; `Int` — decimal; `Float` — the
    `tostring` form; `Str` — double-quoted, escaped like the token
    dump; `Name` — the text, raw;
  * `Bin` / `Un` / `Compound` — the operator's variant name (`Add`,
    `Concat`, `And`, `Neg`, ...);
  * one count per list, in child order: `Block N` (statements),
    `Local N M` (names, init), `Assign N M` (targets, values), `If N`
    (arms), `IterFor N` (names), `FuncName N` (path segments),
    `FnBody N` / `Function N` (parameters), `RetStmt N` (values),
    `Call N` / `MethodCall N` (arguments), `Table N` (fields),
    `TypeDecl N` (variants), `Variant N` (fields).
* Children follow on the next lines, one level deeper, in a fixed
  order per kind. An absent OPTIONAL child prints a single `-`
  placeholder line at the child's depth (a block's trailing `return`,
  an `if`'s `else`, a numeric `for`'s step, a `function`'s return
  type, a `FuncName`'s method, a `Param`/`NameTy`'s type). Empty
  LISTS print nothing (their count is 0).

Lexical and parse diagnostics go to stderr through the standard
renderer, exactly like `ir check`, and the exit code is 1 when any of
them is an error. Example:

```
$ printf 'local x = 1.5\n' > demo.ir
$ ir parse demo.ir
Chunk 0 13
  Block 0 13 1
    Local 0 13 1 1
      NameTy 6 7
        Name 6 7 x
        -
      Float 10 13 1.5
    -
```

The `-` under `Name 6 7 x` is `NameTy`'s absent optional type; a typed
local (`local x: int = 1`) prints a `TypeNamed` line there instead.

## Examples

The `examples/` directory is the quickest tour:

```bash
ir run examples/hello.ir          # inferred types and parameter modes
ir run examples/ownership.ir      # moves, borrows and drop
ir run examples/nil-safety.ir     # checked nil
ir run examples/errors.ir         # errors as values
ir run examples/panics.ir         # runtime panic, exit 101
ir run examples/modules/main.ir   # require("./util")
ir check examples/class.ir --show-modes
```

## REPL

`ir repl` starts a line-oriented session. State persists across lines;
bare expressions echo their value; `exit`, `quit` or Ctrl-D leave.
Runtime panics print their diagnostic without killing the session, and
compile errors leave the previous state untouched.

```
$ ir repl
Iridium REPL (v0.4) — Ctrl-D to exit
ir> local x = 21
ir> x * 2
42
ir> string.upper("hi")
HI
ir> exit
```

## Formatting

`ir fmt FILE.ir` rewrites the file with canonical spacing and four-space
indentation. It is idempotent. To check formatting without writing:

```bash
IRR_FMT_CHECK=1 ir fmt FILE.ir   # exit 1 if it would change
```

Comments and blank lines are not preserved; the formatter works on the
AST.

## Diagnostics

Errors and warnings have stable codes (`IRxxxx` / `IRWxxxx`), a source
span with labels, and a help line. The full catalog lives in
[docs/ERRORS.md](ERRORS.md). Use:

```bash
ir explain IR0382
```

to print the long-form explanation of a code. `--error-format=json`
produces one JSON object per diagnostic for editor/LSP integration.

## Language reference

- [SPEC.md](SPEC.md) — grammar, types, ownership, drop order, panics
- [SYNTAX.md](SYNTAX.md) — syntax decisions with full example programs
- [MEMORY_MODEL.md](MEMORY_MODEL.md) — guarantees per parameter mode
- [ARCHITECTURE.md](ARCHITECTURE.md) — crate graph, MIR, backend design
- [ERRORS.md](ERRORS.md) — every diagnostic code and its explanation
- [CHANGELOG.md](../CHANGELOG.md) — release history

## Benchmarks

`benchmarks/` holds small programs sized to the interpreter budget.
`scripts/bench.sh` runs each on all three tiers (tree, MIR, native via
`ir build`), reports median wall time, and fails if the tiers disagree
on output:

```bash
cargo build --release -p ir-driver
./scripts/bench.sh            # add --quick for a single pass
```

## Building and testing Iridium

```bash
cargo build --workspace
cargo test --workspace
IRR_UI_BLESS=1 cargo test     # regenerate UI snapshots
```

CI runs the workspace tests on Linux and Windows, and publishes the
release archives and the Arch package on every `v*` tag.
