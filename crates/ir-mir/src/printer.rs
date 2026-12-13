//! `--emit=mir` text printer: one function per section, blocks with
//! ids, statements one per line. Output is stable for tests.

use crate::{MirFn, MirProgram, Term};

pub fn print_program(p: &MirProgram) -> String {
    let mut out = String::new();
    for f in &p.funcs {
        out.push_str(&print_fn(f));
        out.push('\n');
    }
    out
}

pub fn print_fn(f: &MirFn) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "fn {} {{", f.name);
    let params: Vec<String> = f
        .params
        .iter()
        .map(|&p| f.local_names.get(p).cloned().unwrap_or_else(|| format!("_{p}")))
        .collect();
    if !params.is_empty() {
        let _ = writeln!(out, "  params: {}", params.join(", "));
    }
    let _ = params;
    for b in &f.blocks {
        let _ = writeln!(out, "  bb{} {{", b.id);
        for s in &b.stmts {
            let _ = writeln!(out, "    {};", s.show(&f.local_names));
        }
        let term = match &b.term {
            Term::Goto(t) => format!("goto bb{t}"),
            Term::Branch { cond, then_blk, else_blk, .. } => format!(
                "branch {} -> bb{} | bb{}",
                cond.show(&f.local_names),
                then_blk,
                else_blk
            ),
            Term::Return(v, _) => match v {
                Some(o) => format!("return {}", o.show(&f.local_names)),
                None => "return".to_string(),
            },
            Term::Abort(msg, _) => format!("abort(\"{msg}\")"),
        };
        let _ = writeln!(out, "    {term};");
        let _ = writeln!(out, "  }}");
    }
    out.push_str("}");
    out
}
