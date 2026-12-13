//! Iridium diagnostics: codes, spans, labels, notes, helps,
//! suggestions, and renderers (terminal + JSON).

pub mod explain;
pub mod json;
pub mod render;

pub use render::{render, render_all, ColorMode};

// Stable diagnostic codes, grouped by area:
//   IR0001-IR0099  syntax (lexer + parser)
//   IR01xx         names and resolution (warnings IRW01xx)
//   IR03xx         types (warnings IRW03xx)
//   IR038x         moves and initialization (Rust's 0382 homage)
//   IR04xx         fields, indexing, enums, methods
//   IR05xx         borrows and modes (Phase 3 checks)
//   IR06xx         runtime panics (interpreter + compiled)
//   IR09xx         internal compiler errors
/// Every code the Phase 1 front end can emit. Registered codes are
/// unit-tested for shape (four digits, or IRW + four digits) and every
/// one has an `explain()` entry.
pub mod code {
    // syntax
    pub const UNEXPECTED_TOKEN: &str = "IR0001";
    pub const MISSING_END: &str = "IR0002";
    pub const UNTERMINATED_LONG_COMMENT: &str = "IR0003";
    pub const UNTERMINATED_STRING: &str = "IR0004";
    pub const INVALID_ESCAPE: &str = "IR0005";
    pub const MALFORMED_NUMBER: &str = "IR0006";
    pub const UNEXPECTED_CHARACTER: &str = "IR0007";
    pub const BREAK_OUTSIDE_LOOP: &str = "IR0008";
    pub const CONTINUE_OUTSIDE_LOOP: &str = "IR0009";
    pub const DUPLICATE_PARAMETER: &str = "IR0010";
    // names
    pub const UNDEFINED_VARIABLE: &str = "IR0101";
    pub const ASSIGN_UNDECLARED: &str = "IR0102";
    // types
    pub const INT_FLOAT_MIX: &str = "IR0301";
    pub const BAD_COMPARISON: &str = "IR0302";
    pub const WRONG_ARG_TYPE: &str = "IR0303";
    pub const NOT_A_FUNCTION: &str = "IR0304";
    pub const WRONG_RETURN_TYPE: &str = "IR0305";
    /// Reassigning a record-typed local to a record of a different
    /// shape (SPEC §4: reassignment keeps the declared type).
    pub const WRONG_RECORD_SHAPE: &str = "IR0306";
    // moves and initialization
    pub const USE_AFTER_MOVE: &str = "IR0382";
    pub const COPY_OF_COPY_TYPE: &str = "IR0383";
    pub const PARTIALLY_MOVED: &str = "IR0384";
    pub const USE_UNINITIALIZED: &str = "IR0390";
    // fields, indexing, methods
    pub const UNKNOWN_FIELD: &str = "IR0410";
    pub const MIGHT_BE_NIL: &str = "IR0420";
    pub const INDEX_CONST_OUT_OF_RANGE: &str = "IR0421";
    pub const UNKNOWN_METHOD: &str = "IR0440";
    // borrow/mode conflicts (full analysis in Phase 3; the driver
    // emits these only for the cases Phase 1 can prove)
    pub const MUTATE_DURING_ITERATION: &str = "IR0502";
    pub const CONFLICTING_MODES: &str = "IR0510";
    /// Phase 8 NLL: a value is moved or consumed while a loan on it
    /// (an iteration snapshot) is still live.
    pub const BORROW_CONFLICT: &str = "IR0503";
    // runtime
    pub const OVERFLOW: &str = "IR0601";
    pub const DIVIDE_BY_ZERO: &str = "IR0602";
    pub const INDEX_OUT_OF_RANGE: &str = "IR0603";
    pub const BAD_OPERATION: &str = "IR0604";
    pub const RECURSION_TOO_DEEP: &str = "IR0605";
    /// An allocation was still live when the program exited
    /// (checked-memory modes only). Reported by the leak registry
    /// (MEMORY_MODEL §6). Phase 5.
    pub const LEAK_AT_EXIT: &str = "IR0620";
    // warnings
    pub const UNUSED_VARIABLE: &str = "IRW0103";
    pub const SHADOWED_VARIABLE: &str = "IRW0104";
    pub const UNREACHABLE_CODE: &str = "IRW0105";
    // internal
    pub const ICE: &str = "IR0900";
}

/// Severity of a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warning,
    /// Internal compiler error: rendered like an error plus a
    /// "this is a bug in Iridium" banner.
    Ice,
}

impl Level {
    pub fn as_str(&self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warning => "warning",
            Level::Ice => "error: internal compiler error",
        }
    }
}

/// How confidently a machine-applicable suggestion can be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applicability {
    /// Always correct.
    MachineApplicable,
    /// Probably correct, but a human should glance at it.
    MaybeIncorrect,
}

/// A label on a span: the underlined text plus its message.
#[derive(Debug, Clone)]
pub struct Label {
    pub span: ir_span::Span,
    pub text: String,
}

/// A machine-applicable fix: replace `span` with `insertion`.
#[derive(Debug, Clone)]
pub struct Suggestion {
    pub span: ir_span::Span,
    pub insertion: String,
    pub applicability: Applicability,
    /// Short description shown as the `= help:` line.
    pub msg: String,
}

/// One rendered snippet: a primary span with labels, from one file.
#[derive(Debug, Clone)]
pub struct Snippet {
    pub file: ir_span::FileId,
    /// (span, label); the first is the primary label.
    pub labels: Vec<Label>,
}

/// A full diagnostic: everything the renderer needs.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub level: Level,
    pub code: &'static str,
    pub message: String,
    /// Primary snippet (usually the error site); labels in order,
    /// first is primary.
    pub primary: Snippet,
    /// Additional snippets (declaration sites, backtrace frames...).
    pub children: Vec<Snippet>,
    pub notes: Vec<String>,
    pub helps: Vec<String>,
    pub suggestions: Vec<Suggestion>,
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>, primary_span: ir_span::Span) -> Diagnostic {
        Diagnostic {
            level: Level::Error,
            code,
            message: message.into(),
            primary: Snippet {
                file: primary_span.file,
                labels: vec![Label {
                    span: primary_span,
                    text: String::new(),
                }],
            },
            children: Vec::new(),
            notes: Vec::new(),
            helps: Vec::new(),
            suggestions: Vec::new(),
        }
    }

    pub fn warning(code: &'static str, message: impl Into<String>, primary_span: ir_span::Span) -> Diagnostic {
        let mut d = Diagnostic::error(code, message, primary_span);
        d.level = Level::Warning;
        d
    }

    /// Set the primary label's text (the message next to the carets).
    pub fn label(mut self, text: impl Into<String>) -> Diagnostic {
        self.primary.labels[0].text = text.into();
        self
    }

    /// Add a secondary label to the primary snippet.
    pub fn secondary(mut self, span: ir_span::Span, text: impl Into<String>) -> Diagnostic {
        self.primary.labels.push(Label {
            span,
            text: text.into(),
        });
        self
    }

    /// Add an extra snippet with one label (e.g. a declaration site).
    pub fn child(mut self, span: ir_span::Span, text: impl Into<String>) -> Diagnostic {
        self.children.push(Snippet {
            file: span.file,
            labels: vec![Label {
                span,
                text: text.into(),
            }],
        });
        self
    }

    pub fn note(mut self, text: impl Into<String>) -> Diagnostic {
        self.notes.push(text.into());
        self
    }

    pub fn help(mut self, text: impl Into<String>) -> Diagnostic {
        self.helps.push(text.into());
        self
    }

    /// Attach a machine-applicable fix.
    pub fn suggest(
        mut self,
        span: ir_span::Span,
        insertion: impl Into<String>,
        applicability: Applicability,
        msg: impl Into<String>,
    ) -> Diagnostic {
        self.suggestions.push(Suggestion {
            span,
            insertion: insertion.into(),
            applicability,
            msg: msg.into(),
        });
        self
    }

    /// The byte span to sort/point CLI editors at (primary label).
    pub fn span(&self) -> ir_span::Span {
        self.primary.labels[0].span
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ir_span::{SourceMap, Span};

    fn setup() -> (SourceMap, ir_span::FileId) {
        let mut sm = SourceMap::new();
        let id = sm.load("main.ir", "local a = { 1, 2, 3 }\nlocal b = a\nprint(a[1])\n");
        let line2 = "local b = a".find(" a").unwrap() + 17; // byte of `a` on line 2
        let _ = line2;
        (sm, id)
    }

    /// Byte offsets in `setup`'s source:
    /// line 2 `local b = a` starts at 22; `a` is at 22+10 = 32.
    /// line 3 `print(a[1])` starts at 33; `a` is at 33+6 = 39.
    #[test]
    fn renders_rustc_shape() {
        let (sm, id) = setup();
        let move_span = Span::new(id, 40, 41); // the `a` on line 3
        let d = Diagnostic::error(code::USE_AFTER_MOVE, "`a` was moved to `b` and can no longer be used", move_span)
            .label("`a` is used here after the move")
            .secondary(Span::new(id, 32, 33), "`a` is moved here (tables are not copied automatically)")
            .help("if you need both, copy it: `local b = copy(a)`");
        let out = render(&d, &sm, ColorMode::Never);
        let expected = "\
error[IR0382]: `a` was moved to `b` and can no longer be used
  --> main.ir:3:7
   |
 2 | local b = a
   |           - `a` is moved here (tables are not copied automatically)
 3 | print(a[1])
   |       ^ `a` is used here after the move
   |
   = help: if you need both, copy it: `local b = copy(a)`
";
        assert_eq!(out, expected);
    }

    #[test]
    fn renders_summary_line() {
        let (sm, id) = setup();
        let d = Diagnostic::error(code::UNDEFINED_VARIABLE, "`x` is not defined", Span::new(id, 0, 1));
        let out = render_all(&[d], &sm, ColorMode::Never);
        assert!(out.ends_with("error: could not compile due to 1 previous error\n"), "{out}");
    }

    #[test]
    fn multi_line_span_uses_bars() {
        let mut sm = SourceMap::new();
        let id = sm.load("m.ir", "if x then\n  y()\nend\n");
        let d = Diagnostic::error(code::MISSING_END, "test", Span::new(id, 0, 20));
        let out = render(&d, &sm, ColorMode::Never);
        assert!(out.contains(" 1 | if x then"), "{out}");
        assert!(out.contains("| ^^^^"), "{out}");
        assert!(out.contains(" 2 |   y()"), "{out}");
    }

    #[test]
    fn json_shape() {
        let (sm, id) = setup();
        let d = Diagnostic::error(code::USE_AFTER_MOVE, "moved", Span::new(id, 40, 41))
            .help("copy it")
            .suggest(Span::new(id, 32, 33), "copy(a)", Applicability::MachineApplicable, "use `copy(a)`");
        let out = json::render_json(&d, &sm);
        assert!(out.starts_with("{\"code\":\"IR0382\",\"level\":\"error\","), "{out}");
        assert!(out.contains("\"line_start\":3,\"column_start\":7"), "{out}");
        assert!(out.contains("\"suggestions\":["), "{out}");
        assert!(out.contains("\"machine-applicable\""), "{out}");
        assert!(out.trim_end().ends_with('}'), "{out}");
    }
}
