use ir_lexer::tokenize;
use ir_parser::{ast as a, parse};
use ir_span::SourceMap;

fn main() {
    let src = std::fs::read_to_string("examples/stdlib.ir").unwrap();
    let mut sm = SourceMap::new();
    let file = sm.load("case.ir", &src);
    let (toks, _) = tokenize(file, &src);
    let (chunk, _) = parse(toks);
    let mut out = Vec::new();
    fn walk_expr(e: &a::Expr, out: &mut Vec<(usize, usize)>) {
        if let a::Expr::MethodCall { recv, args, .. } = e {
            let sp = e.span();
            out.push((sp.lo, sp.hi));
            walk_expr(recv, out);
            for a_ in args { walk_expr(a_, out); }
        }
        match e {
            a::Expr::Field { base, .. } => walk_expr(base, out),
            a::Expr::Index { base, index, .. } => { walk_expr(base, out); walk_expr(index, out); }
            a::Expr::Call { func, args, .. } => { walk_expr(func, out); for a_ in args { walk_expr(a_, out); } }
            a::Expr::Bin { lhs, rhs, .. } => { walk_expr(lhs, out); walk_expr(rhs, out); }
            a::Expr::Un { operand, .. } => walk_expr(operand, out),
            _ => {}
        }
    }
    fn walk_block(b: &a::Block, out: &mut Vec<(usize, usize)>) {
        for s in &b.stmts { walk_stmt(s, out); }
        if let Some(r) = &b.ret { for v in &r.values { walk_expr(v, out); } }
    }
    fn walk_stmt(s: &a::Stmt, out: &mut Vec<(usize, usize)>) {
        match s {
            a::Stmt::Expr(e) => walk_expr(e, out),
            a::Stmt::Local { init, .. } => for e in init { walk_expr(e, out) },
            a::Stmt::Assign { targets, values, .. } => { for e in targets { walk_expr(e, out) } for e in values { walk_expr(e, out) } }
            a::Stmt::If { arms, else_, .. } => { for (c, b) in arms { walk_expr(c, out); walk_block(b, out); } if let Some(b) = else_ { walk_block(b, out); } }
            a::Stmt::While { cond, body, .. } => { walk_expr(cond, out); walk_block(body, out); }
            a::Stmt::NumFor { start, limit, step, body, .. } => { walk_expr(start, out); walk_expr(limit, out); if let Some(s) = step { walk_expr(s, out); } walk_block(body, out); }
            a::Stmt::IterFor { iter, body, .. } => { walk_expr(iter, out); walk_block(body, out); }
            _ => {}
        }
    }
    walk_block(&chunk.block, &mut out);
    out.sort();
    for s in &out { println!("{:?}", s); }
}
