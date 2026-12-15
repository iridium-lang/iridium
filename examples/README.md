# The examples — a runnable gallery

Every file here runs on all three tiers (checked interpreter, MIR,
native) — the CI differential suite runs this whole directory through
them on every push, so the examples are never allowed to rot.

```bash
ir run examples/<name>.ir          # any of them
ir run examples/modules/main.ir   # the one multi-file example
```

| example | shows | first output |
|---|---|---|
| `hello.ir` | inferred types, inferred parameter modes (the borrow that mutates `acct` in place) | `50` |
| `ownership.ir` | move by default, `copy` as the word, use-after-move as a compile error | `1  99` |
| `nil-safety.ir` | `T?` from indexing, the checked-nil error, `x or default` | `nobody` |
| `narrowing.ir` | the or-fallback and the and-chain narrowing (SPEC §2.5) | `nobody` |
| `class.ir` | the Lua class idiom made static (namespace + methods) | `Ada has 75` |
| `sieve.ir` | arrays, stepped numeric `for`, `ipairs`, append | `2 3 5 7 ...` |
| `loops.ir` | `while` / numeric `for` / iterator `for`, `break`/`continue` | `1 negative` |
| `stdlib.ir` | the whole standard library tour | `IRIDIUM` |
| `errors.ir` | the panic codes with exit 101 (commented — uncomment to see) | a pointer line |
| `panics.ir` | live runtime panics, rustc-style diagnostics | the first panic |
| `modules/` | `require`, exports (top-level non-`local`), private locals | `hello, ada (v1.0)` |

The `benchmarks/` directory holds the performance set
(`sieve`, `loops-fib`, `strings`, `mapfilter` — the higher-order std
calls); `scripts/bench.sh` runs each on all three tiers and fails if
the tiers disagree on output.

A bigger, prose-led walk through all of this is
[docs/TOUR.md](../docs/TOUR.md); the one-page syntax reference is
[docs/CHEATSHEET.md](../docs/CHEATSHEET.md).
