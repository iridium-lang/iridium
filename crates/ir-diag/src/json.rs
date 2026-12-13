//! JSON renderer for editors and the LSP (Phase 7).
//!
//! One JSON object per diagnostic, newline-delimited, with stable
//! field names. Hand-rolled serializer (no serde in Phase 1; see
//! docs/ARCHITECTURE.md for the dependency policy) — the shape is
//! deliberately close to rustc's JSON format.

use crate::{Applicability, Diagnostic};
use ir_span::SourceMap;

/// Render one diagnostic as a single JSON object (one line).
pub fn render_json(d: &Diagnostic, sm: &SourceMap) -> String {
    let mut s = String::new();
    s.push('{');
    push_kv(&mut s, "code", d.code);
    s.push_str(",\"level\":");
    s.push_str(match d.level {
        crate::Level::Error | crate::Level::Ice => "\"error\"",
        crate::Level::Warning => "\"warning\"",
    });
    s.push(',');
    push_kv(&mut s, "message", &d.message);

    let sp = d.span();
    let (line, col) = sm
        .get(sp.file)
        .map(|f| f.line_col(sp.lo))
        .unwrap_or((0, 0));
    let (eline, ecol) = sm
        .get(sp.file)
        .map(|f| f.line_col(sp.hi))
        .unwrap_or((0, 0));
    s.push_str(",\"spans\":[{");
    push_kv(&mut s, "file_name", sm.name(sp.file));
    s.push_str(&format!(
        ",\"line_start\":{line},\"column_start\":{col},\"line_end\":{eline},\"column_end\":{ecol},\"is_primary\":true}}"
    ));

    if !d.children.is_empty() {
        s.push_str(",\"children\":[");
        for (i, c) in d.children.iter().enumerate() {
            if i > 0 { s.push(','); }
            let cs = c.labels[0].span;
            let (l1, c1) = sm.get(cs.file).map(|f| f.line_col(cs.lo)).unwrap_or((0, 0));
            let (l2, c2) = sm.get(cs.file).map(|f| f.line_col(cs.hi)).unwrap_or((0, 0));
            s.push('{');
            push_kv(&mut s, "file_name", sm.name(cs.file));
            s.push_str(&format!(
                ",\"line_start\":{l1},\"column_start\":{c1},\"line_end\":{l2},\"column_end\":{c2},\"label\":"
            ));
            push_kv(&mut s, "label", &c.labels[0].text);
            s.push('}');
        }
        s.push(']');
    }

    if !d.notes.is_empty() || !d.helps.is_empty() {
        s.push_str(",\"children_txt\":[");
        let mut first = true;
        for n in &d.notes {
            if !first { s.push(','); }
            first = false;
            s.push_str("{\"kind\":\"note\",\"text\":");
            push_str_json(&mut s, n);
            s.push('}');
        }
        for h in &d.helps {
            if !first { s.push(','); }
            first = false;
            s.push_str("{\"kind\":\"help\",\"text\":");
            push_str_json(&mut s, h);
            s.push('}');
        }
        s.push(']');
    }

    if !d.suggestions.is_empty() {
        s.push_str(",\"suggestions\":[");
        for (i, sug) in d.suggestions.iter().enumerate() {
            if i > 0 { s.push(','); }
            let ss = sug.span;
            let (l1, c1) = sm.get(ss.file).map(|f| f.line_col(ss.lo)).unwrap_or((0, 0));
            let (l2, c2) = sm.get(ss.file).map(|f| f.line_col(ss.hi)).unwrap_or((0, 0));
            s.push_str("{\"span\":{");
            push_kv(&mut s, "file_name", sm.name(ss.file));
            s.push_str(&format!(
                ",\"line_start\":{l1},\"column_start\":{c1},\"line_end\":{l2},\"column_end\":{c2}}}}},\"insertion\":"
            ));
            push_str_json(&mut s, &sug.insertion);
            s.push_str(",\"applicability\":");
            s.push_str(match sug.applicability {
                Applicability::MachineApplicable => "\"machine-applicable\"",
                Applicability::MaybeIncorrect => "\"maybe-incorrect\"",
            });
            s.push('}');
        }
        s.push(']');
    }

    s.push_str("}\n");
    s
}

fn push_kv(s: &mut String, key: &str, val: &str) {
    push_str_json(s, key);
    s.push(':');
    push_str_json(s, val);
}

fn push_str_json(s: &mut String, v: &str) {
    s.push('"');
    for c in v.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            '\t' => s.push_str("\\t"),
            c if (c as u32) < 0x20 => s.push_str(&format!("\\u{:04x}", c as u32)),
            c => s.push(c),
        }
    }
    s.push('"');
}
