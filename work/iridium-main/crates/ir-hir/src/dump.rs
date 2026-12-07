//! The stable dumps: `ir check FILE --emit=resolve-stable` (name
//! resolution) and `ir check FILE --emit=types-stable` (the type
//! tables, slice 4b).
//!
//! Like the Stage 2/3 dumps (ir-lexer's token dump, ir-parser's AST
//! dump), these formats exist to be **identical across compiler
//! versions and implementations** — the self-hosted analyzer
//! (`compiler/analyze.ir`, Stage 4) must reproduce them byte for byte.
//! They are debugging/differential oracles, not user-facing formats;
//! the formats are specified in docs/USAGE.md and may only change with
//! a version bump and a note there.
//!
//! resolve-stable sections, in order (one line per row, LF endings,
//! single-space fields, ids are the Rust-side 0-based ids):
//!
//! ```text
//! resolutions N
//! RES FILE LO HI SHAPE
//! funcs N
//! FUNC FID LO HI NAME NPARAMS
//!   LOC IDX LO HI PARAM NAME
//! globals N
//! GLOBAL IDX LO HI NAME
//! namespaces N
//! NS NAME COUNT
//!   NSM METHOD FID
//! enums N
//! ENUM NAME COUNT
//!   VAR VARIANT
//! ```
//!
//! `RES` rows are sorted by their table key (file id, byte lo, byte
//! hi). `SHAPE` is one of:
//!
//! * `global IDX` — a main-chunk slot
//! * `local F IDX` — function F's local slot
//! * `builtin NAME` — a builtin function value
//! * `fn F` — a top-level function reference (encoded by the
//!   analyzer as an empty-namespace `NsFunc` whose name string holds
//!   the decimal function id)
//! * `ns NS.METHOD` — a namespace method (`Account.deposit`)
//! * `std FULL` — a standard-library function (`string.upper`)
//! * `error` — unresolved (a diagnostic was reported)
//!
//! The dump prints even when the analysis found errors (mirroring
//! `ir parse` dumping recovered ASTs).
//!
//! types-stable sections, in order (same conventions; every type
//! prints as `Ty::show` — exactly the text diagnostics use):
//!
//! ```text
//! types N
//! TY FILE LO HI TY
//! resolutions N
//! RES FILE LO HI SHAPE
//! funcs N
//! FUNC FID LO HI NAME NPARAMS RET
//!   LOC IDX LO HI PARAM NAME TY
//! globals N
//! GLOBAL IDX LO HI NAME TY
//! ```
//!
//! * `TY` rows are the **type table** (the inferred type of every
//!   expression the final analysis rounds visited), sorted by table
//!   key. Record types print their fields **name-sorted** (Rust's
//!   `BTreeMap` iteration order, which diagnostics depend on);
//!   optional and array types print as `T?` / `T[]`.
//! * The `resolutions` section is repeated verbatim so one dump
//!   carries the whole 4b surface — including the method-call-sugar
//!   `std` rows, whose value depends on the receiver's inferred type
//!   (the section resolve-stable and types-stable share byte for
//!   byte). The namespace/enum sections are resolve-stable's alone
//!   (no types attach to them) and are not repeated here.
//! * `FUNC` rows gain the function's inferred return type (`RET`),
//!   `LOC` and `GLOBAL` rows the slot's type. The tables are the
//!   FINAL ones: intermediate analysis rounds truncate body locals
//!   back to the params and globals back to the hoisted set before
//!   the final rounds re-declare them.

use crate::{Analysis, Res};

fn res_shape(r: &Res) -> String {
    match r {
        Res::Global(i) => format!("global {i}"),
        Res::Local(f, i) => format!("local {f} {i}"),
        Res::Builtin(b) => format!("builtin {}", b.name()),
        Res::NsFunc(ns, name) if ns.is_empty() => format!("fn {name}"),
        Res::NsFunc(ns, name) => format!("ns {ns}.{name}"),
        Res::Std(f) => format!("std {}", f.full_name()),
        Res::Error => "error".to_string(),
    }
}

/// Render the whole analysis state in the stable dump format.
pub fn resolve_stable(a: &Analysis) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();

    writeln!(out, "resolutions {}", a.resolutions.len()).unwrap();
    for ((file, lo, hi), r) in &a.resolutions {
        writeln!(out, "RES {file} {lo} {hi} {}", res_shape(r)).unwrap();
    }

    writeln!(out, "funcs {}", a.program.funcs.len()).unwrap();
    for (fid, f) in a.program.funcs.iter().enumerate() {
        writeln!(
            out,
            "FUNC {fid} {} {} {} {}",
            f.span.lo, f.span.hi, f.name, f.params.len()
        )
        .unwrap();
        for (idx, l) in f.locals.iter().enumerate() {
            writeln!(
                out,
                "  LOC {idx} {} {} {} {}",
                l.span.lo, l.span.hi, if l.is_param { 1 } else { 0 }, l.name
            )
            .unwrap();
        }
    }

    writeln!(out, "globals {}", a.program.globals.len()).unwrap();
    for (idx, g) in a.program.globals.iter().enumerate() {
        writeln!(out, "GLOBAL {idx} {} {} {}", g.span.lo, g.span.hi, g.name).unwrap();
    }

    writeln!(out, "namespaces {}", a.program.namespaces.len()).unwrap();
    for (ns, methods) in &a.program.namespaces {
        writeln!(out, "NS {ns} {}", methods.len()).unwrap();
        for (m, fid) in methods {
            writeln!(out, "  NSM {m} {fid}").unwrap();
        }
    }

    writeln!(out, "enums {}", a.program.enum_types.len()).unwrap();
    for (name, variants) in &a.program.enum_types {
        writeln!(out, "ENUM {name} {}", variants.len()).unwrap();
        for v in variants {
            writeln!(out, "  VAR {v}").unwrap();
        }
    }

    out
}

/// Render the final **type tables** in the stable dump format (the
/// 4b oracle): expression types, the resolution rows (shared with
/// resolve-stable), per-function return and local types, and global
/// types. See the module doc for the format.
pub fn types_stable(a: &Analysis) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();

    writeln!(out, "types {}", a.types.len()).unwrap();
    for ((file, lo, hi), t) in &a.types {
        writeln!(out, "TY {file} {lo} {hi} {}", t.show()).unwrap();
    }

    writeln!(out, "resolutions {}", a.resolutions.len()).unwrap();
    for ((file, lo, hi), r) in &a.resolutions {
        writeln!(out, "RES {file} {lo} {hi} {}", res_shape(r)).unwrap();
    }

    writeln!(out, "funcs {}", a.program.funcs.len()).unwrap();
    for (fid, f) in a.program.funcs.iter().enumerate() {
        writeln!(
            out,
            "FUNC {fid} {} {} {} {} {}",
            f.span.lo,
            f.span.hi,
            f.name,
            f.params.len(),
            f.ret.show()
        )
        .unwrap();
        for (idx, l) in f.locals.iter().enumerate() {
            writeln!(
                out,
                "  LOC {idx} {} {} {} {} {}",
                l.span.lo,
                l.span.hi,
                if l.is_param { 1 } else { 0 },
                l.name,
                l.ty.show()
            )
            .unwrap();
        }
    }

    writeln!(out, "globals {}", a.program.globals.len()).unwrap();
    for (idx, g) in a.program.globals.iter().enumerate() {
        writeln!(out, "GLOBAL {idx} {} {} {} {}", g.span.lo, g.span.hi, g.name, g.ty.show())
            .unwrap();
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze;
    use ir_lexer::tokenize;
    use ir_parser::parse;
    use ir_span::SourceMap;

    /// FileId is a process-global counter (fresh CLI processes start
    /// at 0, so the CLI's dumps are deterministic), so the unit goldens
    /// build their expectations from the id the load actually returned.
    fn dump(src: &str) -> (String, String) {
        let mut sm = SourceMap::new();
        let file = sm.load("case.ir", src);
        let (toks, _) = tokenize(file, src);
        let (chunk, _) = parse(toks);
        let a = analyze(&chunk, file);
        (resolve_stable(&a), format!("{}", file.0))
    }

    /// types_stable over the same analysis (the 4b oracle's golden).
    fn tdump(src: &str) -> (String, String) {
        let mut sm = SourceMap::new();
        let file = sm.load("case.ir", src);
        let (toks, _) = tokenize(file, src);
        let (chunk, _) = parse(toks);
        let a = analyze(&chunk, file);
        (types_stable(&a), format!("{}", file.0))
    }

    #[test]
    fn golden_types_simple() {
        // the init literal, the call (nil), and the argument use get
        // TY rows; declaration NAMES only get RES rows (their type
        // lives in the globals/locals tables)
        let (out, f) = tdump("local x = 1\nprint(x)\n");
        let expected = format!(
            "types 3\n\
             TY {f} 10 11 int\n\
             TY {f} 12 20 nil\n\
             TY {f} 18 19 int\n\
             resolutions 3\n\
             RES {f} 6 7 global 0\n\
             RES {f} 12 17 builtin print\n\
             RES {f} 18 19 global 0\n\
             funcs 0\n\
             globals 1\n\
             GLOBAL 0 6 7 x int\n"
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn golden_types_record_opt_array() {
        // record fields print name-sorted; index reads are T?;
        // positional constructors are arrays
        let (out, f) = tdump(
            "local p = { y = 1, x = \"s\" }\nlocal v = p.y\nlocal xs = { 1, 2 }\nlocal e = xs[1]\n",
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "types 11");
        assert!(
            lines.contains(&format!("TY {f} 10 28 {{ x: string, y: int }}").as_str()),
            "{out}"
        );
        assert!(lines.contains(&format!("TY {f} 39 42 int").as_str()), "{out}");
        assert!(lines.contains(&format!("TY {f} 54 62 int[]").as_str()), "{out}");
        assert!(lines.contains(&format!("TY {f} 73 78 int?").as_str()), "{out}");
        assert!(
            out.contains(&format!("GLOBAL 0 6 7 p {{ x: string, y: int }}")),
            "{out}"
        );
        assert!(out.contains("GLOBAL 1 35 36 v int"), "{out}");
        assert!(out.contains("GLOBAL 2 49 51 xs int[]"), "{out}");
        assert!(out.contains("GLOBAL 3 69 70 e int?"), "{out}");
    }

    #[test]
    fn golden_types_function_ret_and_propagation() {
        // call-site arg types propagate into params across the
        // analysis rounds; the function's return type is collected
        // from its return expressions
        let (out, f) = tdump(
            "function add(a, b)\n    return a + b\nend\nlocal s = add(1, 2)\nprint(s)\n",
        );
        assert!(out.contains("FUNC 0 0 39 add 2 int"), "{out}");
        assert!(out.contains(&format!("  LOC 0 13 14 1 a int")), "{out}");
        assert!(out.contains(&format!("  LOC 1 16 17 1 b int")), "{out}");
        // the body's `a + b` and the call's result, both int
        assert!(lines_has(&out, format!("TY {f} 30 35 int")), "{out}");
        assert!(lines_has(&out, format!("TY {f} 50 59 int")), "{out}");
        assert!(out.contains("GLOBAL 0 46 47 s int"), "{out}");
    }

    #[test]
    fn golden_types_method_sugar_std_row() {
        // s:upper() — colon sugar: the METHOD_CALL's own span carries
        // a `std` res row picked by the receiver's inferred type (the
        // one row the 4a comparison had to filter), and the call is
        // typed by the std function's return type
        let (out, f) = tdump("local s = \"hi\"\nlocal u = s:upper()\nprint(u)\n");
        assert!(
            out.contains(&format!("RES {f} 25 34 std string.upper")),
            "{out}"
        );
        assert!(lines_has(&out, format!("TY {f} 25 34 string")), "{out}");
        assert!(out.contains("GLOBAL 1 21 22 u string"), "{out}");
    }

    #[test]
    fn golden_types_math_pi_and_ipairs() {
        // math.pi is a float with NO res row (namespace constants
        // short-circuit before the base is checked); the ipairs call
        // node itself is typed unknown; loop vars are int / T?
        let (out, f) = tdump(
            "local x = math.pi\nlocal xs = { 1, 2 }\nfor i, v in ipairs(xs) do\n    print(v)\nend\n",
        );
        assert!(lines_has(&out, format!("TY {f} 10 17 float")), "{out}");
        assert!(!out.contains(&format!("RES {f} 10 17")), "{out}");
        assert!(!out.contains("math"), "{out}");
        // the iter call node itself is typed unknown
        assert!(lines_has(&out, format!("TY {f} 50 60 unknown")), "{out}");
        assert!(out.contains(&format!("RES {f} 50 56 builtin ipairs")), "{out}");
        // loop vars: i int, v int? (globals of the main chunk)
        assert!(out.contains("GLOBAL 2 42 43 i int"), "{out}");
        assert!(out.contains("GLOBAL 3 45 46 v int?"), "{out}");
    }

    #[test]
    fn golden_types_annotation_mismatch() {
        // `local x: int = 1.5` — IR0305 fires, the slot KEEPS the
        // annotation, the literal is still typed float
        let (out, f) = tdump("local x: int = 1.5\n");
        assert!(lines_has(&out, format!("TY {f} 15 18 float")), "{out}");
        assert!(out.contains("GLOBAL 0 6 7 x int"), "{out}");
    }

    // SPEC §2.5 flow narrowing is fully visible through the EXISTING
    // rows — no dump extension was needed for the 4c differential:
    // a narrowed use's TY row shows the inner type while the slot's
    // GLOBAL/LOC row keeps the declared optional type, and the
    // suppressed/kept diagnostics follow. These goldens pin that
    // visibility so the oracle's narrowing cannot drift silently.
    #[test]
    fn golden_types_narrowing_arms() {
        // then-arm of `x ~= nil` narrows x to int; the condition's own
        // x does not (it is checked before the frame is pushed); the
        // else arm of `x == nil` narrows too; the declared slot stays
        // int? in every case
        let (out, f) = tdump(
            "local x: int? = nil\nif x ~= nil then\n    local a = x + 1\nend\nif x == nil then\n    print(\"nil\")\nelse\n    local b = x + 1\nend\n",
        );
        assert!(lines_has(&out, format!("TY {f} 23 24 int?")), "{out}"); // cond's x: not narrowed
        assert!(lines_has(&out, format!("TY {f} 51 52 int")), "{out}"); // arm's x: narrowed
        assert!(lines_has(&out, format!("TY {f} 114 115 int")), "{out}"); // else arm's x
        assert!(out.contains("GLOBAL 0 6 7 x int?"), "{out}"); // declared: unchanged
        assert!(out.contains("GLOBAL 1 47 48 a int"), "{out}");
        assert!(out.contains("GLOBAL 2 110 111 b int"), "{out}");
    }

    #[test]
    fn golden_types_narrowing_early_exit() {
        // `if v == nil then return end` narrows v for the REST of the
        // block (the trailing return value included — the held frame
        // outlives the statements), while the slot stays int?
        let (out, f) = tdump(
            "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nprint(v + 1)\n",
        );
        assert!(lines_has(&out, format!("TY {f} 74 75 int")), "{out}");
        assert!(out.contains("GLOBAL 1 26 27 v int?"), "{out}");

        // a trailing `return <value>` guard: same rest-of-block frame,
        // and the function's trailing `return v * 2` is checked while
        // the frame is still held
        let (out, f) = tdump(
            "function first_or(xs: int[]): int\n    local v = xs[3]\n    if v == nil then\n        return -1\n    end\n    return v * 2\nend\nprint(first_or({ 1, 2 }))\n",
        );
        assert!(lines_has(&out, format!("TY {f} 112 113 int")), "{out}");
        assert!(out.contains("FUNC 0 0 121 first_or 1 int"), "{out}");

        // a user record field named `exit` is NOT os.exit: no
        // rest-of-block narrowing (x stays int?, the call is IR0304)
        let (out, f) = tdump(
            "local os = { exit = 1 }\nlocal x: int? = nil\nif x == nil then\n    os.exit(3)\nend\nprint(x + 1)\n",
        );
        assert!(lines_has(&out, format!("TY {f} 86 87 int?")), "{out}");
        assert!(out.contains("GLOBAL 1 30 31 x int?"), "{out}");
    }

    #[test]
    fn golden_types_narrowing_ipairs() {
        // `for i, w in ipairs(ws)` with ws: int?[] — the value slot is
        // Opt(Opt(int)) (the loop protocol can assign nil), and the
        // body narrows it to the element type int?; the arithmetic
        // still fails (int? is not int) exactly like the Rust body's
        // nil-safety tests
        let (out, f) =
            tdump("local ws: int?[] = { nil }\nfor i, w in ipairs(ws) do\n    print(w + 1)\nend\n");
        assert!(out.contains("GLOBAL 2 34 35 w int??"), "{out}");
        assert!(lines_has(&out, format!("TY {f} 63 64 int?")), "{out}");
    }

    fn lines_has(out: &str, needle: String) -> bool {
        out.lines().any(|l| l == needle)
    }

    #[test]
    fn golden_simple() {
        let (out, f) = dump("local x = 1\nprint(x)\n");
        let expected = format!(
            "resolutions 3\n\
             RES {f} 6 7 global 0\n\
             RES {f} 12 17 builtin print\n\
             RES {f} 18 19 global 0\n\
             funcs 0\n\
             globals 1\n\
             GLOBAL 0 6 7 x\n\
             namespaces 0\n\
             enums 0\n"
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn golden_undefined_suggests_and_error_row() {
        let (out, f) = dump("local score = 10\nprint(scroe)\n");
        let expected = format!(
            "resolutions 3\n\
             RES {f} 6 11 global 0\n\
             RES {f} 17 22 builtin print\n\
             RES {f} 23 28 error\n\
             funcs 0\n\
             globals 1\n\
             GLOBAL 0 6 11 score\n\
             namespaces 0\n\
             enums 0\n"
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn golden_function_and_call() {
        let (out, f) = dump("function f(a)\n    return a\nend\nprint(f(1))\n");
        let expected = format!(
            "resolutions 3\nRES {f} 25 26 local 0 0\nRES {f} 31 36 builtin print\nRES {f} 37 38 fn 0\nfuncs 1\nFUNC 0 0 30 f 1\n  LOC 0 11 12 1 a\nglobals 0\nnamespaces 0\nenums 0\n"
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn golden_namespace_and_method() {
        let (out, f) = dump(
            "local Account = {}\nfunction Account:hi()\n    return self\nend\nlocal a = {}\nprint(a:hi())\n",
        );
        let expected = format!(
            "resolutions 6\nRES {f} 6 13 global 0\nRES {f} 52 56 local 0 0\nRES {f} 67 68 global 1\nRES {f} 74 79 builtin print\nRES {f} 80 81 global 1\nRES {f} 80 86 ns Account.hi\nfuncs 1\nFUNC 0 19 60 Account.hi 1\n  LOC 0 28 35 1 self\nglobals 2\nGLOBAL 0 6 13 Account\nGLOBAL 1 67 68 a\nnamespaces 1\nNS Account 1\n  NSM hi 0\nenums 0\n"
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn golden_std_and_enums() {
        let (out, f) = dump("type Color = Red | Green\nlocal s = string.upper(\"a\")\nprint(s)\n");
        let expected = format!(
            "resolutions 4\nRES {f} 31 32 global 0\nRES {f} 35 47 std string.upper\nRES {f} 53 58 builtin print\nRES {f} 59 60 global 0\nfuncs 0\nglobals 1\nGLOBAL 0 31 32 s\nnamespaces 0\nenums 1\nENUM Color 2\n  VAR Red\n  VAR Green\n"
        );
        assert_eq!(out, expected);
    }
}
