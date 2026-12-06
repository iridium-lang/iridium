//! The stable resolution dump: `ir check FILE --emit=resolve-stable`.
//!
//! Like the Stage 2/3 dumps (ir-lexer's token dump, ir-parser's AST
//! dump), this format exists to be **identical across compiler
//! versions and implementations** — the self-hosted analyzer
//! (`compiler/analyze.ir`, Stage 4) must reproduce it byte for byte.
//! It is a debugging/differential oracle, not a user-facing format;
//! the format is specified in docs/USAGE.md and may only change with
//! a version bump and a note there.
//!
//! Sections, in order (one line per row, LF endings, single-space
//! fields, ids are the Rust-side 0-based ids):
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
