//! `ir fmt` (Phase 8): pretty-print Iridium source from the AST.
//!
//! Canonical formatting: 4-space indent, one statement per line,
//! standard spacing. Idempotent (fmt of fmt == fmt).

use ir_parser::ast::{self as a, BinOp, UnOp};
use std::fmt::Write;

pub fn fmt_source(chunk: &a::Block) -> String {
    let mut out = String::new();
    fmt_block_into(&mut out, chunk, 0);
    out
}

fn fmt_block_into(out: &mut String, block: &a::Block, indent: usize) {
    let pad = "    ".repeat(indent);
    for s in &block.stmts {
        fmt_stmt_into(out, s, &pad);
    }
    if let Some(ret) = &block.ret {
        if ret.values.is_empty() {
            let _ = writeln!(out, "{pad}return");
        } else {
            let vs: Vec<String> = ret.values.iter().map(fmt_expr).collect();
            let _ = writeln!(out, "{pad}return {}", vs.join(", "));
        }
    }
}

fn fmt_stmt_into(out: &mut String, s: &a::Stmt, pad: &str) {
    use a::Stmt as S;
    match s {
        S::Local { names, init, .. } => {
            // `local function f(...) ... end` keeps its declaration form:
            // it is NOT the same as `local f = function() ...` (the
            // decl hoists the name for recursion; SPEC §4).
            if names.len() == 1
                && init.len() == 1
                && matches!(init[0], a::Expr::Function { .. })
                && names[0].1.is_none()
            {
                if let a::Expr::Function { params, body, .. } = &init[0] {
                    let ps: Vec<String> =
                        params.iter().map(|p| p.name.name.clone()).collect();
                    let _ = writeln!(out, "{pad}local function {}({})", names[0].0.name, ps.join(", "));
                    fmt_block_into(out, body, pad.len() / 4 + 1);
                    let _ = writeln!(out, "{pad}end");
                    return;
                }
            }
            let ns: Vec<String> = names
                .iter()
                .map(|(n, t)| match t {
                    Some(ty) => format!("{}: {}", n.name, fmt_type(ty)),
                    None => n.name.clone(),
                })
                .collect();
            if init.is_empty() {
                let _ = writeln!(out, "{pad}local {}", ns.join(", "));
            } else {
                let vs: Vec<String> = init.iter().map(fmt_expr).collect();
                let _ = writeln!(out, "{pad}local {} = {}", ns.join(", "), vs.join(", "));
            }
        }
        S::Assign { targets, values, .. } => {
            let ts: Vec<String> = targets.iter().map(fmt_expr).collect();
            let vs: Vec<String> = values.iter().map(fmt_expr).collect();
            let _ = writeln!(out, "{pad}{} = {}", ts.join(", "), vs.join(", "));
        }
        S::Compound { target, op, value, .. } => {
            let _ = writeln!(out, "{pad}{} {} {}", fmt_expr(target), op.text(), fmt_expr(value));
        }
        S::Expr(e) => {
            let _ = writeln!(out, "{pad}{}", fmt_expr(e));
        }
        S::If { arms, else_, .. } => {
            for (i, (c, b)) in arms.iter().enumerate() {
                let kw = if i == 0 { "if" } else { "elseif" };
                let _ = writeln!(out, "{pad}{kw} {} then", fmt_expr(c));
                fmt_block_into(out, b, pad.len() / 4 + 1);
            }
            if let Some(b) = else_ {
                let _ = writeln!(out, "{pad}else");
                fmt_block_into(out, b, pad.len() / 4 + 1);
            }
            let _ = writeln!(out, "{pad}end");
        }
        S::While { cond, body, .. } => {
            let _ = writeln!(out, "{pad}while {} do", fmt_expr(cond));
            fmt_block_into(out, body, pad.len() / 4 + 1);
            let _ = writeln!(out, "{pad}end");
        }
        S::Repeat { body, cond, .. } => {
            let _ = writeln!(out, "{pad}repeat");
            fmt_block_into(out, body, pad.len() / 4 + 1);
            let _ = writeln!(out, "{pad}until {}", fmt_expr(cond));
        }
        S::NumFor { var, start, limit, step, body, .. } => {
            match step {
                Some(st) => {
                    let _ = writeln!(
                        out,
                        "{pad}for {} = {}, {}, {} do",
                        var.name,
                        fmt_expr(start),
                        fmt_expr(limit),
                        fmt_expr(st)
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "{pad}for {} = {}, {} do",
                        var.name,
                        fmt_expr(start),
                        fmt_expr(limit)
                    );
                }
            }
            fmt_block_into(out, body, pad.len() / 4 + 1);
            let _ = writeln!(out, "{pad}end");
        }
        S::IterFor { names, iter, body, .. } => {
            let ns: Vec<&str> = names.iter().map(|n| n.name.as_str()).collect();
            let _ = writeln!(out, "{pad}for {} in {} do", ns.join(", "), fmt_expr(iter));
            fmt_block_into(out, body, pad.len() / 4 + 1);
            let _ = writeln!(out, "{pad}end");
        }
        S::FuncDecl { target, body, .. } => {
            let name = if target.path.is_empty() && target.method.is_none() {
                target.base.name.clone()
            } else if let Some(m) = &target.method {
                format!("{}:{}", target.base.name, m.name)
            } else if let Some(p) = target.path.first() {
                format!("{}.{}", target.base.name, p.name)
            } else {
                target.base.name.clone()
            };
            let ps: Vec<String> = body.params.iter().map(|p| p.name.name.clone()).collect();
            let _ = writeln!(out, "{pad}function {}({})", name, ps.join(", "));
            fmt_block_into(out, &body.block, pad.len() / 4 + 1);
            let _ = writeln!(out, "{pad}end");
        }
        S::Return(r) => {
            if r.values.is_empty() {
                let _ = writeln!(out, "{pad}return");
            } else {
                let vs: Vec<String> = r.values.iter().map(fmt_expr).collect();
                let _ = writeln!(out, "{pad}return {}", vs.join(", "));
            }
        }
        S::Break(_) => {
            let _ = writeln!(out, "{pad}break");
        }
        S::Continue(_) => {
            let _ = writeln!(out, "{pad}continue");
        }
        S::TypeDecl { name, def, .. } => {
            let vs: Vec<String> = def
                .variants
                .iter()
                .map(|v| {
                    if v.fields.is_empty() {
                        v.name.name.clone()
                    } else {
                        let fs: Vec<String> =
                            v.fields.iter().map(|(n, t)| format!("{}: {}", n.name, fmt_type(t))).collect();
                        format!("{}({})", v.name.name, fs.join(", "))
                    }
                })
                .collect();
            let _ = writeln!(out, "{pad}type {} = {}", name.name, vs.join(" | "));
        }
        S::Drop(n, _) => {
            let _ = writeln!(out, "{pad}drop({})", n.name);
        }
    }
}

fn fmt_type(t: &ir_parser::ast::TypeExpr) -> String {
    // minimal: name + array suffixes via Display-ish walk
    use ir_parser::ast::TypeExpr as T;
    match t {
        T::Named { name } => name.name.clone(),
        T::Array { inner } => format!("{}[]", fmt_type(inner)),
        T::Optional { inner } => format!("{}?", fmt_type(inner)),
    }
}

fn fmt_expr(e: &a::Expr) -> String {
    match e {
        a::Expr::Nil(_) => "nil".into(),
        a::Expr::Bool(_, b) => b.to_string(),
        a::Expr::Int(_, i) => i.to_string(),
        a::Expr::Float(_, f) => {
            if f.fract() == 0.0 {
                format!("{f:.1}")
            } else {
                format!("{f}")
            }
        }
        a::Expr::Str(_, s) => format!("{s:?}"),
        a::Expr::Var(n) => n.name.clone(),
        a::Expr::Field { base, field, .. } => format!("{}.{}", fmt_expr(base), field.name),
        a::Expr::Index { base, index, .. } => format!("{}[{}]", fmt_expr(base), fmt_expr(index)),
        a::Expr::Call { func, args, .. } => {
            let as_: Vec<String> = args.iter().map(fmt_expr).collect();
            format!("{}({})", fmt_expr(func), as_.join(", "))
        }
        a::Expr::MethodCall { recv, method, args, .. } => {
            let as_: Vec<String> = args.iter().map(fmt_expr).collect();
            format!("{}:{}({})", fmt_expr(recv), method.name, as_.join(", "))
        }
        a::Expr::Bin { op, lhs, rhs, .. } => {
            format!("{} {} {}", fmt_expr(lhs), op.text(), fmt_expr(rhs))
        }
        a::Expr::Un { op, operand, .. } => match op {
            UnOp::Neg => format!("-{}", fmt_expr(operand)),
            UnOp::Not => format!("not {}", fmt_expr(operand)),
            UnOp::Len => format!("#{}", fmt_expr(operand)),
        },
        a::Expr::Table { fields, .. } => {
            if fields.is_empty() {
                return "{}".into();
            }
            let fs: Vec<String> = fields
                .iter()
                .map(|f| match f {
                    a::TableField::Pos(v) => fmt_expr(v),
                    a::TableField::Named { name, value } => {
                        format!("{} = {}", name.name, fmt_expr(value))
                    }
                    a::TableField::Indexed { key, value } => {
                        format!("[{}] = {}", fmt_expr(key), fmt_expr(value))
                    }
                })
                .collect();
            format!("{{ {} }}", fs.join(", "))
        }
        a::Expr::Function { params, body, .. } => {
            let ps: Vec<String> = params.iter().map(|p| p.name.name.clone()).collect();
            let mut inner = String::new();
            fmt_block_into(&mut inner, body, 1);
            format!("function({}) {}end", ps.join(", "), inner)
        }
        a::Expr::Is { expr, ty, .. } => format!("{} is {}", fmt_expr(expr), ty.name),
    }
}

#[allow(dead_code)]
fn unused_binop_marker(_: BinOp) {}
