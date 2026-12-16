# Iridium

## Quick start

```bash
cargo build --release -p ir-driver                    # builds the `ir` compiler
./target/release/ir run examples/stdlib.ir            # run in the checked interpreter
./target/release/ir build examples/hello.ir -o hello  # compile to a native executable
./hello
```

The language: Lua-flavored surface, statically checked, ownership and
parameter modes inferred. Standard library: `string`, `math`, `table`
namespaces — dotted (`string.upper(s)`) or method form (`s.upper()`).
Modules: `local M = require("./util")` — a file is a module, top-level
non-`local` is exported. See `docs/SPEC.md`, `docs/USAGE.md` and
`examples/`.

**Lua's syntax. Rust's guarantees.** A statically-typed, memory-safe
language a Lua programmer can read without learning new notation —
underneath, the compiler enforces ownership, moves, borrowing with
non-lexical lifetimes, deterministic drop, checked `nil`, errors as
values, and exhaustiveness. All of it **inferred**: no `&`, `&mut`,
`'a`, `Box`, `unwrap` or `impl` anywhere in the surface language.

```lua
-- No annotations needed. The compiler infers types, and infers that
-- `acct` is changed in place by `deposit` (exclusive borrow, not a move).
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

Status: **0.4.0** — design docs, front end (types, inferred parameter
modes, move checking), a checked-memory tree-walking interpreter, a MIR
tier with drop elaboration and static ownership analyses, a Cranelift
native compiler, modules and the standard library, and tooling (`fmt`,
`repl`). See `CHANGELOG.md` for the release history.

## Installing

Prebuilt `ir` archives and the Arch Linux package are published on the
[releases page](https://github.com/corecommit/iridium/releases). On
Arch Linux:

```bash
sudo pacman -U iridium-<version>-<pkgrel>-x86_64.pkg.tar.zst
```

The package installs `/usr/bin/ir`, the examples and the docs, and
points users at <https://iridium-lang.github.io> after installation. `gcc`
is optional — only `ir build` needs a C linker. See `docs/USAGE.md`
for all install options and the full command-line reference.

## Repository layout

```
crates/
  ir-span     source map, byte spans, line/col
  ir-diag     codes, labels, notes, suggestions,
              rustc-style terminal + JSON renderers,
              explain database
  ir-lexer    Lua tokens, long comments, recovery
  ir-parser   recursive descent + Pratt, recovery
  ir-hir      resolution, inference, parameter
              modes, use-after-move checking
  ir-mir      MIR lowering + analyses + interpreter
  ir-interp   checked-memory interpreter
  ir-rt       native runtime archive
  ir-codegen  Cranelift object emission + linking
  ir-driver   the `ir` CLI (run/check/build/fmt/repl/explain)
examples/     runnable programs
benchmarks/   benchmark programs
docs/         SPEC.md SYNTAX.md MEMORY_MODEL.md
              ARCHITECTURE.md ERRORS.md USAGE.md
packaging/    Arch Linux package
```

## Building

```
cargo build --workspace
cargo test --workspace
IRR_UI_BLESS=1 cargo test    # regenerate UI snapshots
```

## Trying it

```
cargo run -q -p ir-driver -- run examples/hello.ir     # 50
cargo run -q -p ir-driver -- check examples/class.ir --show-modes
cargo run -q -p ir-driver -- explain IR0382
cargo run -q -p ir-driver -- run examples/panics.ir    # rustc-style panic, exit 101
cargo run -q -p ir-driver -- run examples/hello.ir --emit=mir   # lowered MIR dump
cargo run -q -p ir-driver -- run examples/sieve.ir --backend=mir  # execute on the MIR tier
cargo run -q -p ir-driver -- build examples/sieve.ir -o sieve && ./sieve   # native code (Cranelift)
cargo run -q -p ir-driver -- fmt examples/ownership.ir     # format in place
cargo run -q -p ir-driver -- repl                          # interactive REPL
./scripts/bench.sh                               # 3-tier benchmarks + output check
```

## Design docs

- [TOUR.md](docs/TOUR.md) — the 15-minute language tour, every snippet runnable
- [CHEATSHEET.md](docs/CHEATSHEET.md) — the syntax on one page
- [SPEC.md](docs/SPEC.md) — grammar (EBNF), types, ownership, drop order, panics
- [SYNTAX.md](docs/SYNTAX.md) — the 10 open questions answered + 12 example programs
- [MEMORY_MODEL.md](docs/MEMORY_MODEL.md) — guarantees per mode, leak policy, honest limits
- [ARCHITECTURE.md](docs/ARCHITECTURE.md) — crate graph, MIR design, backend choice
- [ERRORS.md](docs/ERRORS.md) — every diagnostic code and its explanation
- [USAGE.md](docs/USAGE.md) — install, CLI reference, examples, REPL, formatting
- [examples/README.md](examples/README.md) — the runnable examples gallery
- [target-diagnostics/](docs/target-diagnostics/) — 40 exact intended outputs for common mistakes
