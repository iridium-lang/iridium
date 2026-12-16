//! Long-form explanations for every diagnostic code, shown by
//! `ir explain CODE` and generated into `docs/ERRORS.md`.
//!
//! Every code in `code` must have an entry here; a unit test enforces
//! it. Format: what the error means, a bad example, a fixed example.

use crate::code;

pub fn explain(code_str: &str) -> Option<&'static str> {
    EXPLANATIONS.iter().find(|(c, _)| *c == code_str).map(|(_, t)| *t)
}

pub fn all_codes() -> Vec<&'static str> {
    EXPLANATIONS.iter().map(|(c, _)| *c).collect()
}

macro_rules! entry {
    ($code:expr, $text:expr) => {
        ($code, concat!($text))
    };
}

pub(crate) const EXPLANATIONS: &[(&str, &str)] = &[
    entry!(code::UNEXPECTED_TOKEN, "A token appeared where the grammar expected a different one.\n\n\
        Bad:\n    if x > 5 do print(x) end\n\n\
        Fixed:\n    if x > 5 then print(x) end\n\n\
        `then` opens an `if` body; `do` opens loop bodies."),
    entry!(code::MISSING_END, "A block was opened but never closed with `end`.\n\n\
        Bad:\n    if x > 5 then\n        print(x)\n\n\
        Fixed:\n    if x > 5 then\n        print(x)\n    end\n\n\
        Every `if`, `while`, `for` and `function` body ends with `end`."),
    entry!(code::UNTERMINATED_LONG_COMMENT, "A `--[[` comment was never closed.\n\n\
        Fixed:\n    --[[ note\n    still a comment\n    ]]\n\n\
        The closing brackets must have the same number of `=` as the opening ones."),
    entry!(code::UNTERMINATED_STRING, "A string literal was not closed on the same line.\n\n\
        Fixed:\n    print(\"hello\")\n\n\
        To include a quote inside, escape it: \\\" ."),
    entry!(code::INVALID_ESCAPE, "A `\\` sequence in a string is not one Iridium knows.\n\n\
        Valid escapes: \\n \\t \\r \\\\ \\\" \\' \\0 \\u{...}"),
    entry!(code::MALFORMED_NUMBER, "A number literal is not well-formed.\n\n\
        Bad:  12.   .5\n        Good: 12.0  0.5\n\n\
        A dot needs digits on both sides (trailing zero for floats)."),
    entry!(code::UNEXPECTED_CHARACTER, "The source contains a character Iridium does not use.\n\n\
        Statements are not separated by `;`. Semicolons exist only as a lone empty statement."),
    entry!(code::BREAK_OUTSIDE_LOOP, "`break` appeared outside a loop.\n\n\
        Move it into a `for`/`while` body, or use `return` to leave a function."),
    entry!(code::CONTINUE_OUTSIDE_LOOP, "`continue` appeared outside a loop.\n\n\
        Move it into a `for`/`while` body."),
    entry!(code::DUPLICATE_PARAMETER, "The same parameter name was used twice.\n\n\
        Bad:  function area(x, x)\n        Good: function area(w, h)"),
    entry!(code::UNDEFINED_VARIABLE, "A name was used before anything defined it.\n\n\
        Bad:\n    print(socre)\n    local socre = 10\n\n\
        Fixed:\n    local score = 10\n    print(score)\n\n\
        Check the spelling — the error suggests close matches."),
    entry!(code::ASSIGN_UNDECLARED, "Assignment to a name that does not exist yet.\n\n\
        Bad:\n    total = 0\n\n\
        Fixed:\n    local total = 0\n\n\
        Iridium has no globals; declare with `local` first."),
    entry!(code::INT_FLOAT_MIX, "`int` and `float` cannot be combined directly.\n\n\
        Bad:  1 + 1.5\n        Good: 1.0 + 1.5\n\n\
        `5` is an int, `5.0` is a float; make both the same kind."),
    entry!(code::BAD_COMPARISON, "Two values of different kinds were compared.\n\n\
        Compare like with like, or convert first with tonumber()/tostring()."),
    entry!(code::WRONG_ARG_TYPE, "An argument's type does not match what the function uses it as.\n\n\
        The error points at the parameter, its use, and the argument."),
    entry!(code::NOT_A_FUNCTION, "Something that is not a function was called.\n\n\
        Bad:\n    local total = 0\n    total(1)\n\n\
        Did you mean `total += 1`?"),
    entry!(code::WRONG_RETURN_TYPE, "A `return` value does not match the function's declared return type."),
    entry!(code::WRONG_RECORD_SHAPE, "A record-typed local was reassigned to a record of a different shape.\n\n\
        Bad:\n    local p = { x = 1, y = 2 }\n    p = { a = 1, b = 2 }\n\n\
        Fixed:\n    local p = { x = 1, y = 2 }\n    p = { x = 3, y = 4 }        -- same fields\n    -- or a fresh binding for the other shape:\n    local q = { a = 1, b = 2 }\n\n\
        Reassigning keeps the declared type (SPEC §4): a record's\n        fields are fixed at its first binding. Rename, typo, add or\n        drop a field and the shapes differ — the error shows both."),
    entry!(code::USE_AFTER_MOVE, "A value that owns memory was moved and then used again.\n\n\
        Bad:\n    local b = a      -- `a` (a table) moves into `b`\n    print(a[1])\n\n\
        Fixed:\n    local b = copy(a)\n    print(a[1])\n\n\
        Tables, records and arrays are moved, not copied. Numbers,\n        booleans and strings are always copied."),
    entry!(code::COPY_OF_COPY_TYPE, "`copy()` was applied to a value that is copied anyway.\n\n\
        Bad:  local m = copy(n)   -- n is an int\n        Good: local m = n"),
    entry!(code::PARTIALLY_MOVED, "A field was moved out of a record, and the record was then used as a whole.\n\n\
        Use the remaining fields by name, or copy the record first."),
    entry!(code::USE_UNINITIALIZED, "A local might not have a value on some path.\n\n\
        Bad:\n    local acc\n    if x > 0 then acc = 1 end\n    print(acc)\n\n\
        Fixed:\n    local acc = 0\n    if x > 0 then acc = 1 end\n    print(acc)"),
    entry!(code::UNKNOWN_FIELD, "A record does not have the named field.\n\n\
        The error suggests the closest field name. Records are tables\n        with known fields; typos are caught."),
    entry!(code::MIGHT_BE_NIL, "A value that might be `nil` was used where a real value is needed.\n\n\
        Bad:\n    local first = names[3]\n    print(first)\n\n\
        Fixed:\n    if first ~= nil then print(first) end\n    -- or\n    print(first or \"nobody\")\n\n\
        Indexing may produce `nil`; the compiler makes you check."),
    entry!(code::INDEX_CONST_OUT_OF_RANGE, "An index that is provably outside the array.\n\n\
        Arrays are 1-based. Append with `xs[#xs + 1] = v`."),
    entry!(code::UNKNOWN_METHOD, "A method call named a method the type does not have.\n\n\
        The error lists the methods that do exist."),
    entry!(code::MUTATE_DURING_ITERATION, "A table was changed while a loop was still reading it.\n\n\
        Bad:\n    for i, item in ipairs(list) do\n        if item == 0 then list:remove(i) end\n    end\n\n\
        Fixed:\n    local keep = {}\n    for _, item in ipairs(list) do\n        if item ~= 0 then keep[#keep + 1] = item end\n    end\n\n\
        Build a new list instead, or collect positions first and remove after."),
    entry!(code::CONFLICTING_MODES, "A function changes a value in place while something else is still reading it.\n\n\
        The error shows both uses. Reorder them or pass a copy."),
    entry!(code::OVERFLOW, "Integer arithmetic left the 64-bit range.\n\n\
    Use math.wrapping_add etc. if wrapping is intended, or float math."),
    entry!(code::DIVIDE_BY_ZERO, "Integer division or modulo by zero.\n\n\
        Check the divisor first: `if count ~= 0 then ... end`."),
    entry!(code::INDEX_OUT_OF_RANGE, "An array index was outside 1..#xs at run time.\n\n\
        Check the range first: `if i >= 1 and i <= #xs then ... end`."),
    entry!(code::BAD_OPERATION, "An operator was applied to a value of the wrong kind at run time."),
    entry!(code::RECURSION_TOO_DEEP, "A function called itself too many times without returning.\n\n\
        Iridium stops runaway recursion (the default limit is 512\n\
        nested calls) so a bug cannot hang or crash the machine.\n\n\
        Look for a missing base case, e.g.:\n\n\
        function count(n)\n            if n == 0 then return 0 end\n            return 1 + count(n - 1)\n        end"),
    entry!(code::LEAK_AT_EXIT, "An allocation was still alive when the program exited.\n\n\
        Iridium's checked-memory modes (`ir run`, and `ir build`\n\
        debug profile) track every array and record to the end; a\n\
        value nobody released is reported with the line that created\n\
        it.\n\n\
        In safe Iridium every value has an owner, so a leak usually\n\
        means a cycle of shared values (Phase 8) or a runtime bug —\n\
        please report true positives. `ir build --release` does not\n\
        check for leaks (MEMORY_MODEL §6)."),
    entry!(code::UNUSED_VARIABLE, "A local was declared but never used.\n\n\
        Remove it, or rename to start with `_` to keep it on purpose."),
    entry!(code::SHADOWED_VARIABLE, "An inner declaration hides an outer one with the same name.\n\n\
        Rename one of them if you need both."),
    entry!(code::UNREACHABLE_CODE, "Statements after a `return` (or after an always-taken branch) can never run."),
    entry!(code::ICE, "Internal compiler error — a bug in Iridium, not in your code.\n\n\
        Please report it with the source file and the note in the message."),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code;

    #[test]
    fn every_registered_code_has_an_explanation() {
        let registered = [
            code::UNEXPECTED_TOKEN, code::MISSING_END, code::UNTERMINATED_LONG_COMMENT,
            code::UNTERMINATED_STRING, code::INVALID_ESCAPE, code::MALFORMED_NUMBER,
            code::UNEXPECTED_CHARACTER, code::BREAK_OUTSIDE_LOOP, code::CONTINUE_OUTSIDE_LOOP,
            code::DUPLICATE_PARAMETER, code::UNDEFINED_VARIABLE, code::ASSIGN_UNDECLARED,
            code::INT_FLOAT_MIX, code::BAD_COMPARISON, code::WRONG_ARG_TYPE,
            code::NOT_A_FUNCTION, code::WRONG_RETURN_TYPE, code::WRONG_RECORD_SHAPE,
            code::USE_AFTER_MOVE,
            code::COPY_OF_COPY_TYPE, code::PARTIALLY_MOVED, code::USE_UNINITIALIZED,
            code::UNKNOWN_FIELD, code::MIGHT_BE_NIL, code::INDEX_CONST_OUT_OF_RANGE,
            code::UNKNOWN_METHOD, code::MUTATE_DURING_ITERATION, code::CONFLICTING_MODES,
            code::OVERFLOW, code::DIVIDE_BY_ZERO, code::INDEX_OUT_OF_RANGE,
            code::BAD_OPERATION, code::UNUSED_VARIABLE, code::SHADOWED_VARIABLE,
            code::UNREACHABLE_CODE, code::ICE,
        ];
        for c in registered {
            assert!(explain(c).is_some(), "no explanation for {c}");
        }
    }

    #[test]
    fn codes_have_right_shape() {
        for c in all_codes() {
            let ok = (c.starts_with("IR") || c.starts_with("IRW"))
                && c.len() == (if c.starts_with("IRW") { 7 } else { 6 })
                && c[if c.starts_with("IRW") { 3 } else { 2 }..]
                    .chars()
                    .all(|ch| ch.is_ascii_digit());
            assert!(ok, "bad code shape: {c}");
        }
    }
}
