//! The stable token dump format (`ir lex`).
//!
//! `--emit=tokens` prints Rust `Debug` — handy interactively, but not a
//! stable format: any payload or enum reshuffle reorders it, and the
//! Stage 2 self-hosted lexer (`compiler/lexer.ir`) could never match
//! it. The dump is therefore specified once, here, and the .ir driver
//! (`crates/ir-driver/tests/selfhost/lex-driver.ir`) implements the
//! same spec; a differential test holds them byte-for-byte equal on
//! every tier.
//!
//! Format — one line per token, LF endings, single-space fields, no
//! trailing whitespace:
//!
//! ```text
//! KIND LO HI [VALUE]
//! ```
//!
//! * `KIND` — the token kind name: the exact Rust `Tok` variant name,
//!   identical to `compiler/token.ir`'s `KIND_NAMES` rows (`Int`,
//!   `Float`, `Str`, `Ident`, `And`..`While`, `Plus`..`Question`,
//!   `Newline`, `Eof`).
//! * `LO`, `HI` — decimal byte offsets of the half-open span
//!   `[LO, HI)` in the file's UTF-8 bytes — the same offsets the
//!   diagnostics renderer uses.
//! * `VALUE` — only the payload-bearing kinds carry a fourth field:
//!   - `Int`   the i64 value in decimal;
//!   - `Float` the f64 in `tostring` form (integral finite floats keep
//!     `.0`; everything else uses the shortest round-trip decimal) —
//!     see [`stable_float`];
//!   - `Str`   the decoded value, double-quoted and escaped — see
//!     [`stable_escape`];
//!   - `Ident` the name, raw.
//! * The stream always ends with the `Eof` line. Newline runs collapse
//!   to a single line, and leading/trailing `Newline` lines are
//!   dropped — the same shape the parser consumes.
//!
//! Lexical diagnostics are not part of the dump: the driver prints
//! them to stderr through the standard renderer, exactly like
//! `ir check`, and exits 1 when any of them is an error.

/// Float rendering for the dump: identical to every tier's `tostring`
/// (ir-hir's `stdexec::fmt_float` — integral finite floats keep the
/// `.0`, everything else uses the shortest round-trip decimal).
/// ir-lexer cannot depend on ir-hir (dependency direction), so the
/// five lines live here too; the Stage 2 differential test pins this
/// copy to the interpreters' output byte for byte.
pub fn stable_float(f: f64) -> String {
    if f.fract() == 0.0 && f.is_finite() {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

/// Escape a string payload for the dump: `\\` `\"` `\'` `\n` `\t`
/// `\r` `\0` for those seven code points, any other code point below
/// 0x20 or equal to 0x7f as `\u{h…}` (lowercase hex, no padding), and
/// every other code point (including all non-ASCII) literally.
pub fn stable_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c => {
                let cp = c as u32;
                if cp < 0x20 || cp == 0x7f {
                    out.push_str(&format!("\\u{{{cp:x}}}"));
                } else {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// One dump line for a token (no trailing newline), per the module
/// documentation.
pub fn stable_line(t: &crate::Token) -> String {
    use crate::Tok;
    let head = format!("{} {} {}", t.tok.stable_name(), t.span.lo, t.span.hi);
    match &t.tok {
        Tok::Int(v) => format!("{head} {v}"),
        Tok::Float(v) => format!("{head} {}", stable_float(*v)),
        Tok::Str(s) => format!("{head} \"{}\"", stable_escape(s)),
        Tok::Ident(n) => format!("{head} {n}"),
        _ => head,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tokenize, Tok};
    use ir_span::FileId;

    fn dump(src: &str) -> String {
        let (toks, _) = tokenize(FileId(0), src);
        let mut out = String::new();
        for t in &toks {
            out.push_str(&stable_line(t));
            out.push('\n');
        }
        out
    }

    #[test]
    fn stable_dump_shape() {
        assert_eq!(dump(""), "Eof 0 0\n");
        assert_eq!(dump("x"), "Ident 0 1 x\nEof 1 1\n");
        // the trailing Newline is dropped before Eof (run()'s trim),
        // so the dump is exactly five lines
        assert_eq!(
            dump("local x = 1.5\n"),
            "Local 0 5\nIdent 6 7 x\nAssign 8 9\nFloat 10 13 1.5\nEof 14 14\n"
        );
        // interior newlines survive (one per run)
        assert_eq!(
            dump("a\n\nb"),
            "Ident 0 1 a\nNewline 1 2\nIdent 3 4 b\nEof 4 4\n"
        );
    }

    #[test]
    fn stable_dump_escapes_payloads() {
        // every escape form plus a non-ASCII literal and a control char
        assert_eq!(
            dump("\"a\\nb\\t\\\"\\\\é\""),
            "Str 0 14 \"a\\nb\\t\\\"\\\\é\"\nEof 14 14\n"
        );
        // an invalid escape pushes nothing to the value (it only
        // produces a diagnostic, which the dump does not carry)
        assert_eq!(
            dump("'\\1'"),
            "Str 0 4 \"\"\nEof 4 4\n"
        );
        // \\u{h} escapes cover the control-code points
        assert_eq!(
            dump("'\\u{1}'"),
            "Str 0 7 \"\\u{1}\"\nEof 7 7\n"
        );
        assert_eq!(
            dump("'\\u{7f}'"),
            "Str 0 8 \"\\u{7f}\"\nEof 8 8\n"
        );
    }

    #[test]
    fn stable_float_matches_tostring_shape() {
        assert_eq!(stable_float(5.0), "5.0");
        assert_eq!(stable_float(2000.0), "2000.0");
        assert_eq!(stable_float(3.14), "3.14");
        assert_eq!(stable_float(0.5), "0.5");
    }

    #[test]
    fn stable_name_covers_every_kind() {
        // one sample per kind, mirroring the Stage 1 pin order; the
        // point is the exhaustive match, not the values
        for t in [
            Tok::Int(0),
            Tok::Float(0.0),
            Tok::Str(String::new()),
            Tok::True,
            Tok::False,
            Tok::Nil,
            Tok::Ident(String::new()),
            Tok::And,
            Tok::Break,
            Tok::Do,
            Tok::Else,
            Tok::Elseif,
            Tok::End,
            Tok::For,
            Tok::Function,
            Tok::If,
            Tok::In,
            Tok::Local,
            Tok::Not,
            Tok::Or,
            Tok::Repeat,
            Tok::Return,
            Tok::Then,
            Tok::Until,
            Tok::While,
            Tok::Plus,
            Tok::Minus,
            Tok::Star,
            Tok::Slash,
            Tok::Percent,
            Tok::Caret,
            Tok::DoubleSlash,
            Tok::EqEq,
            Tok::NotEq,
            Tok::Lt,
            Tok::Gt,
            Tok::Le,
            Tok::Ge,
            Tok::Assign,
            Tok::PlusEq,
            Tok::MinusEq,
            Tok::StarEq,
            Tok::SlashEq,
            Tok::PercentEq,
            Tok::ConcatEq,
            Tok::DotDot,
            Tok::Hash,
            Tok::LParen,
            Tok::RParen,
            Tok::LBrace,
            Tok::RBrace,
            Tok::LBracket,
            Tok::RBracket,
            Tok::Comma,
            Tok::Semicolon,
            Tok::Colon,
            Tok::Dot,
            Tok::Pipe,
            Tok::Question,
            Tok::Newline,
            Tok::Eof,
        ] {
            assert!(!t.stable_name().is_empty());
        }
    }
}
