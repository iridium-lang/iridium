# Iridium error codes

Every code the Phase 1 compiler can emit, with its long-form
explanation (`ir explain CODE` prints the same text).

## `IR0001` — unexpected token

```text

```

## `IR0002` — missing end

```text

```

## `IR0003` — unterminated long comment

```text

```

## `IR0004` — unterminated string

```text
 .
```

## `IR0005` — invalid escape

```text
 \' \0 \u{...}
```

## `IR0006` — malformed number

```text

```

## `IR0007` — unexpected character

```text

```

## `IR0008` — break outside loop

```text

```

## `IR0009` — continue outside loop

```text

```

## `IR0010` — duplicate parameter

```text

```

## `IR0101` — undefined variable

```text

```

## `IR0102` — assign undeclared

```text

```

## `IR0301` — int float mix

```text

```

## `IR0302` — bad comparison

```text

```

## `IR0303` — wrong arg type

```text

```

## `IR0304` — not a function

```text

```

## `IR0305` — wrong return type

```text
A `return` value does not match the function's declared return type.
```

## `IR0306` — wrong record shape

```text
A record-typed local was reassigned to a record of a different shape.

Bad:
    local p = { x = 1, y = 2 }
    p = { a = 1, b = 2 }

Fixed:
    local p = { x = 1, y = 2 }
    p = { x = 3, y = 4 }        -- same fields
    -- or a fresh binding for the other shape:
    local q = { a = 1, b = 2 }

Reassigning keeps the declared type (SPEC §4): a record's
fields are fixed at its first binding. Rename, typo, add or
drop a field and the shapes differ — the error shows both.
```

## `IR0382` — use after move

```text

```

## `IR0383` — copy of copy type

```text

```

## `IR0384` — partially moved

```text

```

## `IR0390` — use uninitialized

```text

```

## `IR0410` — unknown field

```text

```

## `IR0420` — might be nil

```text

```

## `IR0421` — index const out of range

```text

```

## `IR0440` — unknown method

```text

```

## `IR0502` — mutate during iteration

```text

```

## `IR0510` — conflicting modes

```text

```

## `IR0601` — overflow

```text

```

## `IR0602` — divide by zero

```text

```

## `IR0603` — index out of range

```text

```

## `IR0604` — bad operation

```text
An operator was applied to a value of the wrong kind at run time.
```

## `IR0605` — recursion too deep

```text

```

## `IR0900` — ice

```text

```

## `IRW0103` — unused variable

```text

```

## `IRW0104` — shadowed variable

```text

```

## `IRW0105` — unreachable code

```text
Statements after a `return` (or after an always-taken branch) can never run.
```
