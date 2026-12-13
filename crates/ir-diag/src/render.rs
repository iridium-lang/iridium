//! Terminal renderer: rustc-shaped output.
//!
//! ```text
//! error[IR0382]: `a` was moved to `b` and can no longer be used
//!   --> main.ir:3:7
//!    |
//!  2 | local b = a
//!    |           - `a` is moved here (tables are not copied automatically)
//!  3 | print(a[1])
//!    |       ^ `a` is used here after the move
//!    |
//!    = help: if you need both, copy it: `local b = copy(a)`
//! ```
//!
//! Supports: multi-line spans (vertical bars `|` on the in-between
//! lines), multiple labels per snippet with primary (`^`) vs secondary
//! (`-`) markers, notes, helps, and a summary line. Colors are
//! auto-detected (tty + no NO_COLOR) or forced on/off.

use crate::{Diagnostic, Level};
use ir_span::SourceMap;
use std::fmt::Write as _;
use std::io::IsTerminal;

/// Whether to emit ANSI colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

impl ColorMode {
    /// Resolve `Auto` against stdout and the environment.
    pub fn resolve(self) -> bool {
        match self {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => {
                if std::env::var_os("NO_COLOR").is_some() {
                    false
                } else {
                    std::io::stdout().is_terminal()
                }
            }
        }
    }
}

struct Palette {
    on: bool,
}

impl Palette {
    fn red(&self, s: &str) -> String {
        if self.on { format!("\x1b[1;31m{s}\x1b[0m") } else { s.to_string() }
    }
    fn yellow(&self, s: &str) -> String {
        if self.on { format!("\x1b[1;33m{s}\x1b[0m") } else { s.to_string() }
    }
    fn blue(&self, s: &str) -> String {
        if self.on { format!("\x1b[1;34m{s}\x1b[0m") } else { s.to_string() }
    }
    fn green(&self, s: &str) -> String {
        if self.on { format!("\x1b[1;32m{s}\x1b[0m") } else { s.to_string() }
    }
    fn cyan(&self, s: &str) -> String {
        if self.on { format!("\x1b[36m{s}\x1b[0m") } else { s.to_string() }
    }
}

/// Render one diagnostic, rustc-style.
pub fn render(d: &Diagnostic, sm: &SourceMap, colors: ColorMode) -> String {
    let p = Palette { on: colors.resolve() };
    let mut out = String::new();

    // Header: error[CODE]: message
    let head = match d.level {
        Level::Error | Level::Ice => p.red(d.level.as_str()),
        Level::Warning => p.yellow("warning"),
    };
    let _ = writeln!(out, "{}[{}]: {}", head, d.code, d.message);

    render_snippet(&mut out, &p, sm, &d.primary, true);
    for child in &d.children {
        render_snippet(&mut out, &p, sm, child, false);
    }
    if !d.notes.is_empty() || !d.helps.is_empty() || !d.suggestions.is_empty() {
        let _ = writeln!(out, "   {}", p.blue("|"));
    }
    for help in &d.helps {
        let _ = writeln!(out, "   {} {}", p.cyan("= help:"), help);
    }
    for s in &d.suggestions {
        let _ = writeln!(out, "   {} {}", p.cyan("= help:"), s.msg);
    }
    for note in &d.notes {
        let _ = writeln!(out, "   {} {}", p.cyan("note:"), note);
    }
    out
}

fn render_snippet(
    out: &mut String,
    p: &Palette,
    sm: &SourceMap,
    snippet: &crate::Snippet,
    primary_snippet: bool,
) {
    let Some(file) = sm.get(snippet.file) else { return };
    let primary_span = snippet.labels[0].span;

    // `--> file:line:col` under the header; children get `-->` too.
    let (line, col) = file.line_col(primary_span.lo);
    let marker = if primary_snippet { "-->" } else { "-->" };
    let _ = writeln!(out, "  {} {}:{}:{}", p.blue(marker), file.name, line, col);

    // Collect the (line -> labels) map; clamp label spans to file.
    let mut line_labels: std::collections::BTreeMap<usize, Vec<(usize, usize, usize, String, bool)>> =
        std::collections::BTreeMap::new(); // line -> (col_lo, col_hi, order, text, is_primary)
    for (order, lab) in snippet.labels.iter().enumerate() {
        let (l1, c1) = file.line_col(lab.span.lo);
        let (l2, c2) = file.line_col(lab.span.hi.saturating_sub(1).max(lab.span.lo));
        for l in l1..=l2.max(l1) {
            let lo = if l == l1 { c1 } else { 1 };
            let hi = if l == l2 { c2 } else { file.line_text(l).chars().count() + 1 };
            line_labels.entry(l).or_default().push((lo, hi, order, lab.text.clone(), order == 0));
        }
    }
    if line_labels.is_empty() {
        return;
    }

    let last_line = *line_labels.keys().next_back().unwrap();
    let width = last_line.to_string().len().max(2);

    // Leading blank gutter line.
    let _ = writeln!(out, "{:>w$} {}", "", p.blue("|"), w = width);

    let mut prev_line: Option<usize> = None;
    for (&l, labs) in line_labels.iter() {
        // If we skipped lines inside a multi-line span, print `...`.
        if let Some(prev) = prev_line {
            if l > prev + 1 {
                let _ = writeln!(out, "{:>w$} {}", "", p.blue("..."), w = width + 1);
            }
        }
        prev_line = Some(l);

        let text = file.line_text(l);
        let _ = writeln!(
            out,
            "{} {} {}",
            p.green(&format!("{:>w$}", l.to_string(), w = width)),
            p.blue("|"),
            text
        );

        // One annotation line per label on this line, in order.
        let mut labs: Vec<_> = labs.iter().cloned().collect();
        labs.sort_by_key(|(_, _, order, _, _)| *order);
        for (lo, hi, _, text, is_primary) in labs {
            let ch = if is_primary { '^' } else { '-' };
            let n = hi.saturating_sub(lo).max(1);
            let caret = format!("{}{}", " ".repeat(lo.saturating_sub(1)), ch.to_string().repeat(n));
            let shown = if text.is_empty() {
                caret
            } else {
                format!("{} {}", caret, text)
            };
            let colored = if is_primary { p.red(&shown) } else { p.blue(&shown) };
            let _ = writeln!(out, "{:>w$} {} {}", "", p.blue("|"), colored, w = width);
        }
    }
}

/// Render a whole list plus the rustc-style summary line.
pub fn render_all(diags: &[Diagnostic], sm: &SourceMap, colors: ColorMode) -> String {
    let mut out = String::new();
    for d in diags {
        out.push_str(&render(d, sm, colors));
    }
    let errors = diags.iter().filter(|d| d.level != Level::Warning).count();
    let warnings = diags.iter().filter(|d| d.level == Level::Warning).count();
    if errors > 0 {
        let plural = if errors == 1 { "" } else { "s" };
        out.push_str(&format!(
            "error: could not compile due to {errors} previous error{plural}\n"
        ));
    } else if warnings > 0 {
        let plural = if warnings == 1 { "" } else { "s" };
        out.push_str(&format!("warning: `{warnings}` warning{plural} emitted\n"));
    }
    out
}
