//! Iridium parser: hand-written recursive descent for statements,
//! Pratt (precedence climbing) for expressions, with error recovery.
//!
//! Recovery model: statements are the sync points. On a syntax error
//! the parser reports IR0001/IR0002, skips to the next statement start
//! (a token that begins a statement at a line start), and continues,
//! with an error budget (32) and a summary line from the renderer.
//!
//! Never panics on any token stream; the fuzz target relies on it.

pub mod ast;
pub mod dump;

pub use ast::*;

use ir_diag::{code, Diagnostic};
use ir_lexer::{Tok, Token};
use ir_span::Span;

/// Parse a token stream. Returns the chunk plus diagnostics.
pub fn parse(tokens: Vec<Token>) -> (Chunk, Vec<Diagnostic>) {
    let mut p = Parser::new(tokens);
    let block = p.parse_block(&[]);
    (Chunk { block }, p.diags)
}

// precedence: higher binds tighter
fn infix_prec(op: &Tok) -> Option<u8> {
    use Tok::*;
    Some(match op {
        Or => 1,
        And => 2,
        EqEq | NotEq | Lt | Gt | Le | Ge => 3,
        DotDot => 4, // right-assoc handled below
        Plus | Minus => 5,
        Star | Slash | DoubleSlash | Percent => 6,
        Caret => 8, // right-assoc
        _ => return None,
    })
}

fn tok_to_binop(op: &Tok) -> Option<BinOp> {
    use Tok::*;
    Some(match op {
        Plus => BinOp::Add,
        Minus => BinOp::Sub,
        Star => BinOp::Mul,
        Slash => BinOp::Div,
        DoubleSlash => BinOp::IntDiv,
        Percent => BinOp::Mod,
        Caret => BinOp::Pow,
        DotDot => BinOp::Concat,
        EqEq => BinOp::Eq,
        NotEq => BinOp::Ne,
        Lt => BinOp::Lt,
        Gt => BinOp::Gt,
        Le => BinOp::Le,
        Ge => BinOp::Ge,
        And => BinOp::And,
        Or => BinOp::Or,
        _ => return None,
    })
}

const ERROR_BUDGET: usize = 32;

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    diags: Vec<Diagnostic>,
    /// Condition mode (F0): inside an `if`/`elseif` condition, a
    /// newline followed by a binary operator (or `is`) continues the
    /// condition onto the next line. Cleared inside function bodies
    /// (their statements own their line ends) and never set anywhere
    /// else, so the one-statement-per-line rule is untouched.
    in_cond: bool,
}

impl Parser {
    fn new(toks: Vec<Token>) -> Parser {
        Parser { toks, pos: 0, diags: Vec::new(), in_cond: false }
    }

    // ---- cursor helpers ----

    fn peek(&self) -> &Token {
        self.toks.get(self.pos).unwrap_or_else(|| self.toks.last().expect("lexer always ends with Eof"))
    }

    fn peek_at(&self, n: usize) -> &Token {
        self.toks
            .get(self.pos + n)
            .unwrap_or_else(|| self.toks.last().expect("lexer always ends with Eof"))
    }

    fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn at(&self, tok: &Tok) -> bool {
        &self.peek().tok == tok
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().tok, Tok::Eof)
    }

    fn eat(&mut self, tok: Tok) -> bool {
        if self.at(&tok) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Skip newline tokens (used inside expressions/lists).
    fn skip_newlines(&mut self) {
        while matches!(self.peek().tok, Tok::Newline) {
            self.bump();
        }
    }

    /// Is the first non-newline token at least `k` ahead an infix
    /// continuation point (a binary operator, or `is` before a type
    /// name)? Used by condition mode to decide whether a newline
    /// continues the condition (F0).
    fn newline_continues_cond(&self) -> bool {
        let mut k = 1;
        while matches!(self.peek_at(k).tok, Tok::Newline) {
            k += 1;
        }
        let next = &self.peek_at(k).tok;
        if infix_prec(next).is_some() {
            return true;
        }
        matches!(next, Tok::Ident(n) if n == "is")
            && matches!(self.peek_at(k + 1).tok, Tok::Ident(_))
    }

    /// In condition mode, is the first non-newline token `then`?
    /// (F0: `then` may sit on its own line after the condition.)
    fn newline_then_then(&self) -> bool {
        let mut k = 1;
        while matches!(self.peek_at(k).tok, Tok::Newline) {
            k += 1;
        }
        matches!(self.peek_at(k).tok, Tok::Then)
    }

    /// Parse an `if`/`elseif` condition (F0): condition mode on for
    /// the duration, restored after — a function literal inside the
    /// condition saves and restores its own state (see parse_fnbody).
    fn parse_cond(&mut self) -> Option<Expr> {
        let saved = self.in_cond;
        self.in_cond = true;
        let e = self.parse_expr();
        self.in_cond = saved;
        e
    }

    /// After an `if`/`elseif` condition: allow `then` on its own line
    /// (F0). Only consumes the newlines when `then` really follows —
    /// a genuinely missing `then` still reports `found end of line`
    /// exactly as before, so the pinned diagnostics do not move.
    /// (No `in_cond` check: only the if/elseif arms call this, which
    /// are condition contexts by construction.)
    fn skip_newlines_before_then(&mut self) {
        if self.newline_then_then() {
            self.skip_newlines();
        }
    }

    fn err_expected(&mut self, what: &str, got: &Tok, span: Span, help: Option<String>) {
        if self.diags.len() >= ERROR_BUDGET {
            return;
        }
        let msg = format!("expected {what}, found {}", got.describe());
        let mut d = Diagnostic::error(code::UNEXPECTED_TOKEN, msg, span)
            .label(format!("`{}` does not belong here", got.describe().trim_matches('`')));
        if let Some(h) = help {
            d = d.help(h);
        }
        self.diags.push(d);
    }

    /// Expect a token or error (without consuming on failure).
    fn expect(&mut self, tok: Tok, what: &str) -> Option<Token> {
        if self.at(&tok) {
            Some(self.bump())
        } else {
            let t = self.peek().clone();
            self.err_expected(what, &t.tok, t.span, None);
            None
        }
    }

    /// Expect an identifier.
    fn expect_name(&mut self, what: &str) -> Option<Name> {
        if let Tok::Ident(n) = &self.peek().tok {
            let n = n.clone();
            let sp = self.bump().span;
            Some(Name { name: n, span: sp })
        } else {
            let t = self.peek().clone();
            self.err_expected(what, &t.tok, t.span, None);
            None
        }
    }

    /// Skip tokens until a plausible statement start at a line start,
    /// or one of `stops`. Consumes the newline separator.
    fn resync(&mut self, stops: &[Tok]) {
        loop {
            if self.at_eof() {
                return;
            }
            if stops.contains(&self.peek().tok) {
                return;
            }
            // A token that starts a statement right after a newline is
            // a sync point. Block TERMINATORS (`end`/`else`/`elseif`/
            // `until`) are not: at nesting level 0 nobody consumes
            // them, so returning on them would loop forever (fuzz
            // minimal case: `end \n else`). Only `stops` may stop on
            // terminators; otherwise consume and move on.
            let starts_stmt = matches!(
                self.peek().tok,
                Tok::Local | Tok::If | Tok::While | Tok::For | Tok::Function
                | Tok::Return | Tok::Break | Tok::Repeat
            );
            let prev_is_newline = self
                .pos
                .checked_sub(1)
                .map(|i| matches!(self.toks[i].tok, Tok::Newline))
                .unwrap_or(true);
            if starts_stmt && prev_is_newline {
                return;
            }
            self.bump();
        }
    }

    // ---- blocks & statements ----

    /// Parse statements until one of `stops` (not consumed) or EOF.
    fn parse_block(&mut self, stops: &[Tok]) -> Block {
        let start = self.peek().span;
        let mut stmts = Vec::new();
        let mut ret = None;
        loop {
            self.skip_newlines();
            if self.at_eof() {
                break;
            }
            if stops.contains(&self.peek().tok) {
                break;
            }
            // `return`: trailing position (before end/else/elseif/
            // until/EOF, the block's stop tokens) fills Block::ret —
            // the shape every existing consumer expects. Any other
            // position is a plain Stmt::Return (SPEC §12 EBNF lists
            // `return` among stat); statements after it are dead code
            // that still type-checks, like Rust.
            if self.at(&Tok::Return) {
                let sp = self.bump().span;
                let values = if self.at(&Tok::Newline) || self.at(&Tok::Eof)
                    || self.at(&Tok::End) || self.at(&Tok::Else) || self.at(&Tok::Elseif)
                    || self.at(&Tok::Until)
                {
                    Vec::new()
                } else {
                    self.parse_exprlist()
                };
                let stmt = RetStmt { values, span: sp };
                self.skip_newlines();
                let trailing = self.at_eof()
                    || self.at(&Tok::End) || self.at(&Tok::Else) || self.at(&Tok::Elseif)
                    || self.at(&Tok::Until)
                    || stops.contains(&self.peek().tok);
                if trailing {
                    ret = Some(stmt);
                    break;
                }
                stmts.push(Stmt::Return(stmt));
                continue;
            }
            match self.parse_stmt() {
                Some(s) => stmts.push(s),
                None => {
                    // error already reported; resync
                    self.resync(stops);
                    if self.at_eof() {
                        break;
                    }
                    if stops.contains(&self.peek().tok) {
                        break;
                    }
                }
            }
        }
        let end = self.toks[self.pos.saturating_sub(1)].span;
        Block { stmts, ret, span: start.to(end) }
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        use Tok::*;
        let start = self.peek().span;
        match self.peek().tok.clone() {
            Semicolon => {
                self.bump();
                // empty statement: recurse to the real one
                self.parse_stmt()
            }
            Local => {
                self.bump();
                // `local function name(...)` sugar (Lua): local binding
                if self.at(&Function) {
                    self.bump(); // function
                    let name = self.expect_name("a name after `function`")?;
                    let body = self.parse_fnbody(false)?;
                    let span = start.to(self.prev_span());
                    return Some(Stmt::Local {
                        names: vec![(name, None)],
                        init: vec![Expr::Function {
                            params: body.params,
                            ret: body.ret,
                            body: body.block,
                            span,
                        }],
                        span,
                    });
                }
                let mut names = Vec::new();
                loop {
                    let name = self.expect_name("a name after `local`")?;
                    let ty = self.parse_opt_type()?;
                    names.push((name, ty));
                    if !self.eat(Comma) {
                        break;
                    }
                }
                let init = if self.eat(Assign) {
                    self.parse_exprlist()
                } else {
                    Vec::new()
                };
                Some(Stmt::Local { names, init, span: start.to(self.prev_span()) })
            }
            If => self.parse_if(),
            While => {
                self.bump();
                let cond = self.parse_expr()?;
                if self.expect(Do, "`do` after the while condition").is_none() {
                    self.resync(&[End]);
                }
                let body = self.parse_block(&[End]);
                let end_sp = self.expect_end("`while`");
                Some(Stmt::While { cond, body, span: start.to(end_sp) })
            }
            Repeat => {
                self.bump();
                let body = self.parse_block(&[Until]);
                let until_sp = self.bump().span; // `until` (parse_block stops before it)
                let cond = self.parse_expr()?;
                Some(Stmt::Repeat { body, cond, span: start.to(until_sp) })
            }
            For => self.parse_for(),
            Function => self.parse_funcdecl(),
            Break => {
                let sp = self.bump().span;
                Some(Stmt::Break(sp))
            }
            Ident(n) if n == "continue" && self.next_is_stmt_end() => {
                let sp = self.bump().span;
                Some(Stmt::Continue(sp))
            }
            Ident(n) if n == "drop" && matches!(self.peek_at(1).tok, Tok::Ident(_) | Tok::LParen) => {
                self.bump(); // drop
                let paren = self.eat(LParen);
                let name = self.expect_name("a name after `drop`")?;
                if paren {
                    self.expect(RParen, "`)` to close `drop(...)`");
                }
                Some(Stmt::Drop(name, start.to(self.prev_span())))
            }
            Ident(n) if n == "type" && matches!(self.peek_at(1).tok, Tok::Ident(_)) => {
                self.parse_typedecl()
            }
            _ => {
                // assignment or expression statement
                let first = self.parse_expr()?;
                match &self.peek().tok {
                    Tok::Assign => {
                        self.bump();
                        let mut targets = vec![first];
                        while self.eat(Tok::Comma) {
                            self.skip_newlines();
                            targets.push(self.parse_expr()?);
                        }
                        let values = self.parse_exprlist();
                        Some(Stmt::Assign { targets, values, span: start.to(self.prev_span()) })
                    }
                    t if matches!(
                        t,
                        Tok::PlusEq | Tok::MinusEq | Tok::StarEq | Tok::SlashEq
                        | Tok::PercentEq | Tok::ConcatEq
                    ) =>
                    {
                        let op = match self.bump().tok {
                            Tok::PlusEq => BinOp::Add,
                            Tok::MinusEq => BinOp::Sub,
                            Tok::StarEq => BinOp::Mul,
                            Tok::SlashEq => BinOp::Div,
                            Tok::PercentEq => BinOp::Mod,
                            Tok::ConcatEq => BinOp::Concat,
                            _ => unreachable!(),
                        };
                        let value = self.parse_expr()?;
                        Some(Stmt::Compound { target: first, op, value, span: start.to(self.prev_span()) })
                    }
                    Newline | Eof => Some(Stmt::Expr(first)),
                    t if matches!(t, Tok::End | Tok::Else | Tok::Elseif | Tok::Until) => {
                        // block terminator on the same line: fine
                        Some(Stmt::Expr(first))
                    }
                    t => {
                        // expression continues onto this line: e.g. call
                        if matches!(first, Expr::Call { .. } | Expr::MethodCall { .. })
                            && matches!(
                                t,
                                Tok::LParen | Tok::Dot | Tok::Colon | Tok::LBracket | Tok::LBrace
                            )
                        {
                            // treat as chained expression statement (parse postfix more)
                            let e = self.parse_postfix_chain(first);
                            Some(Stmt::Expr(e))
                        } else {
                            let tok = self.peek().clone();
                            self.err_expected(
                                "end of statement",
                                &tok.tok,
                                tok.span,
                                Some("one statement per line".into()),
                            );
                            None
                        }
                    }
                }
            }
        }
    }

    /// Is the token after the current one a statement/block end (i.e.
    /// the current soft keyword stands alone as a statement)?
    fn next_is_stmt_end(&self) -> bool {
        matches!(
            self.peek_at(1).tok,
            Tok::Newline | Tok::Eof | Tok::End | Tok::Else | Tok::Elseif | Tok::Until
        )
    }

    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }

    fn expect_end(&mut self, what: &str) -> Span {
        if self.at(&Tok::End) {
            self.bump().span
        } else {
            let t = self.peek().clone();
            let msg = format!("this `{}` block is never closed", what.trim_matches('`'));
            let d = Diagnostic::error(code::MISSING_END, msg, t.span)
                .label(format!("block body ends here, but `{}` is missing", what.trim_matches('`')))
                .help(format!("add `end` on its own line after the last statement"));
            self.diags.push(d);
            t.span
        }
    }

    fn parse_if(&mut self) -> Option<Stmt> {
        let start = self.peek().span;
        self.bump(); // if
        let mut arms = Vec::new();
        let cond = self.parse_cond()?;
        self.skip_newlines_before_then();
        if self.expect(Tok::Then, "`then` after the if condition").is_none() {
            self.resync(&[Tok::End, Tok::Else, Tok::Elseif]);
        }
        let body = self.parse_block(&[Tok::End, Tok::Else, Tok::Elseif]);
        arms.push((cond, body));
        let mut else_ = None;
        loop {
            match self.peek().tok {
                Tok::Elseif => {
                    self.bump();
                    let c = self.parse_cond()?;
                    self.skip_newlines_before_then();
                    if self.expect(Tok::Then, "`then` after the elseif condition").is_none() {
                        self.resync(&[Tok::End, Tok::Else, Tok::Elseif]);
                    }
                    let b = self.parse_block(&[Tok::End, Tok::Else, Tok::Elseif]);
                    arms.push((c, b));
                }
                Tok::Else => {
                    self.bump();
                    else_ = Some(self.parse_block(&[Tok::End]));
                    let end_sp = self.expect_end("`if`");
                    return Some(Stmt::If { arms, else_, span: start.to(end_sp) });
                }
                Tok::End => {
                    let end_sp = self.bump().span;
                    return Some(Stmt::If { arms, else_, span: start.to(end_sp) });
                }
                _ => {
                    let end_sp = self.expect_end("`if`");
                    return Some(Stmt::If { arms, else_, span: start.to(end_sp) });
                }
            }
        }
    }

    fn parse_for(&mut self) -> Option<Stmt> {
        let start = self.peek().span;
        self.bump(); // for
        let first = self.expect_name("a loop variable after `for`")?;
        match &self.peek().tok {
            Tok::Assign => {
                self.bump();
                let start_e = self.parse_expr()?;
                self.expect(Tok::Comma, "`,` between the for-loop bounds")?;
                self.skip_newlines();
                let limit = self.parse_expr()?;
                let step = if self.eat(Tok::Comma) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                if self.expect(Tok::Do, "`do` after the for-loop bounds").is_none() {
                    self.resync(&[Tok::End]);
                }
                let body = self.parse_block(&[Tok::End]);
                let end_sp = self.expect_end("`for`");
                Some(Stmt::NumFor {
                    var: first,
                    start: start_e,
                    limit,
                    step,
                    body,
                    span: start.to(end_sp),
                })
            }
            Tok::Comma | Tok::In => {
                let mut names = vec![first];
                while self.eat(Tok::Comma) {
                    names.push(self.expect_name("a loop variable")?);
                }
                self.expect(Tok::In, "`in` after the loop variables")?;
                let iter = self.parse_expr()?;
                if self.expect(Tok::Do, "`do` after the iterator expression").is_none() {
                    self.resync(&[Tok::End]);
                }
                let body = self.parse_block(&[Tok::End]);
                let end_sp = self.expect_end("`for`");
                Some(Stmt::IterFor { names, iter, body, span: start.to(end_sp) })
            }
            t => {
                let t = t.clone();
                let sp = self.peek().span;
                self.err_expected(
                    "`=` (numeric for) or `in` (iterator for)",
                    &t,
                    sp,
                    None,
                );
                None
            }
        }
    }

    fn parse_funcdecl(&mut self) -> Option<Stmt> {
        let start = self.peek().span;
        self.bump(); // function
        let base = self.expect_name("a name after `function`")?;
        let mut path = Vec::new();
        let mut method = None;
        loop {
            if self.eat(Tok::Dot) {
                path.push(self.expect_name("a name after `.`")?);
            } else if self.eat(Tok::Colon) {
                method = Some(self.expect_name("a method name after `:`")?);
                break;
            } else {
                break;
            }
        }
        let body = self.parse_fnbody(true)?;
        Some(Stmt::FuncDecl {
            target: FuncName { base, path, method },
            body,
            span: start.to(self.prev_span()),
        })
    }

    /// `( params ) [: type] block end`. `allow_self` inserts the
    /// implicit self parameter for `function A:b()`.
    ///
    /// A function body inside a condition (F0) owns its line ends:
    /// condition mode is cleared for the body and restored after, so
    /// the body's statements keep the one-statement-per-line rule and
    /// the surrounding condition continues across lines once the
    /// literal closes.
    fn parse_fnbody(&mut self, allow_self: bool) -> Option<FnBody> {
        let saved_cond = self.in_cond;
        self.in_cond = false;
        let body = self.parse_fnbody_inner(allow_self);
        self.in_cond = saved_cond;
        body
    }

    fn parse_fnbody_inner(&mut self, allow_self: bool) -> Option<FnBody> {
        let mut params = Vec::new();
        if self.expect(Tok::LParen, "`(` to start the parameter list").is_none() {
            // recovery: skip to `)`
        }
        loop {
            if self.at(&Tok::RParen) || self.at(&Tok::Eof) {
                break;
            }
            let name = self.expect_name("a parameter name")?;
            let ty = self.parse_opt_type()?;
            if params.iter().any(|p: &Param| p.name.name == name.name) {
                let d = Diagnostic::error(
                    code::DUPLICATE_PARAMETER,
                    format!("the parameter name `{}` is used twice in this function", name.name),
                    name.span,
                )
                .label("second use");
                let first = params
                    .iter()
                    .find(|p| p.name.name == name.name)
                    .map(|p| p.name.span)
                    .unwrap_or(name.span);
                let d = d.secondary(first, "first use").help("give each parameter its own name");
                self.diags.push(d);
            }
            params.push(Param { name, ty });
            if !self.eat(Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen, "`)` to end the parameter list");
        let ret = self.parse_opt_type()?;
        let block = self.parse_block(&[Tok::End]);
        self.expect_end("`function`");
        let _ = allow_self; // self insertion happens in HIR (needs the FuncName)
        Some(FnBody { params, ret, block })
    }

    fn parse_typedecl(&mut self) -> Option<Stmt> {
        let start = self.peek().span;
        self.bump(); // `type`
        let name = self.expect_name("a name after `type`")?;
        self.expect(Tok::Assign, "`=` after the type name")?;
        let mut variants = Vec::new();
        loop {
            let vname = self.expect_name("a variant name")?;
            let mut fields = Vec::new();
            if self.eat(Tok::LParen) {
                loop {
                    if self.at(&Tok::RParen) || self.at(&Tok::Eof) {
                        break;
                    }
                    let fname = self.expect_name("a field name")?;
                    self.expect(Tok::Colon, "`:` between a field name and its type")?;
                    let fty = match self.parse_type() {
                        Ok(t) => t,
                        Err(()) => return None,
                    };
                    fields.push((fname, fty));
                    if !self.eat(Tok::Comma) {
                        break;
                    }
                }
                self.expect(Tok::RParen, "`)` to end the variant fields");
            }
            variants.push(Variant { name: vname, fields });
            if !self.eat(Tok::Pipe) {
                break;
            }
        }
        Some(Stmt::TypeDecl { name, def: EnumDef { variants }, span: start.to(self.prev_span()) })
    }

    // ---- types ----

    fn parse_opt_type(&mut self) -> Option<Option<TypeExpr>> {
        if self.at(&Tok::Colon) {
            self.bump();
            Some(self.parse_type().ok())
        } else {
            Some(None)
        }
    }

    fn parse_type(&mut self) -> Result<TypeExpr, ()> {
        let base = match self.peek().tok.clone() {
            Tok::Ident(n) => {
                let sp = self.bump().span;
                TypeExpr::Named { name: Name { name: n, span: sp } }
            }
            t => {
                let sp = self.peek().span;
                self.err_expected("a type name", &t, sp, None);
                return Err(());
            }
        };
        let mut ty = base;
        loop {
            match self.peek().tok {
                Tok::Question => {
                    let sp = self.bump().span;
                    ty = TypeExpr::Optional { inner: Box::new(ty) };
                    ty = replace_span(ty, sp);
                }
                Tok::LBracket if matches!(self.peek_at(1).tok, Tok::RBracket) => {
                    self.bump();
                    let sp = self.bump().span;
                    ty = TypeExpr::Array { inner: Box::new(ty) };
                    ty = replace_span(ty, sp);
                }
                _ => break,
            }
        }
        Ok(ty)
    }

    // ---- expressions ----

    fn parse_exprlist(&mut self) -> Vec<Expr> {
        let mut out = Vec::new();
        loop {
            self.skip_newlines();
            match self.parse_expr() {
                Some(e) => out.push(e),
                None => break,
            }
            if self.at(&Tok::Comma) {
                self.bump();
            } else {
                break;
            }
        }
        out
    }

    fn parse_expr(&mut self) -> Option<Expr> {
        self.parse_prec(0)
    }

    fn parse_prec(&mut self, min_prec: u8) -> Option<Expr> {
        self.skip_newlines();
        let mut lhs = self.parse_prefix()?;
        loop {
            // Condition mode (F0): a newline whose next non-newline
            // token is a binary operator (or `is`) continues the
            // condition — operator-leading continuation lines. Any
            // other newline ends the expression exactly as before.
            if self.in_cond && matches!(self.peek().tok, Tok::Newline) {
                if self.newline_continues_cond() {
                    self.skip_newlines();
                }
            }
            let op = self.peek().tok.clone();
            // `is` operator: TypeExpr on the right
            if op == Tok::Ident("is".into())
                && matches!(self.peek_at(1).tok, Tok::Ident(_))
            {
                let sp = self.peek().span;
                self.bump();
                let ty = self.expect_name("a type name after `is`")?;
                let span = lhs.span().to(ty.span);
                lhs = Expr::Is { expr: Box::new(lhs), ty, span };
                let _ = sp;
                continue;
            }
            let Some(prec) = infix_prec(&op) else { break };
            if prec <= min_prec {
                break;
            }
            let right_assoc = matches!(op, Tok::Caret | Tok::DotDot);
            let op_span = self.peek().span;
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_prec(if right_assoc { prec - 1 } else { prec })?;
            let span = lhs.span().to(rhs.span());
            let binop = tok_to_binop(&op).unwrap_or(BinOp::Add);
            let _ = op_span;
            lhs = Expr::Bin { op: binop, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Some(lhs)
    }

    fn parse_prefix(&mut self) -> Option<Expr> {
        self.skip_newlines();
        let start = self.peek().span;
        match self.peek().tok.clone() {
            Tok::Nil => {
                self.bump();
                Some(Expr::Nil(start))
            }
            Tok::True => {
                self.bump();
                Some(Expr::Bool(start, true))
            }
            Tok::False => {
                self.bump();
                Some(Expr::Bool(start, false))
            }
            Tok::Int(v) => {
                self.bump();
                Some(Expr::Int(start, v))
            }
            Tok::Float(v) => {
                self.bump();
                Some(Expr::Float(start, v))
            }
            Tok::Str(s) => {
                self.bump();
                Some(Expr::Str(start, s))
            }
            Tok::Not => {
                self.bump();
                let e = self.parse_prec(7)?;
                let span = start.to(e.span());
                Some(Expr::Un { op: UnOp::Not, operand: Box::new(e), span })
            }
            Tok::Minus => {
                self.bump();
                let e = self.parse_prec(7)?;
                let span = start.to(e.span());
                Some(Expr::Un { op: UnOp::Neg, operand: Box::new(e), span })
            }
            Tok::Hash => {
                self.bump();
                let e = self.parse_prec(7)?;
                let span = start.to(e.span());
                Some(Expr::Un { op: UnOp::Len, operand: Box::new(e), span })
            }
            Tok::Ident(_) => {
                let name = self.expect_name("an expression")?;
                let e = Expr::Var(name);
                Some(self.parse_postfix_chain(e))
            }
            Tok::LParen => {
                self.bump();
                let e = self.parse_expr()?;
                self.expect(Tok::RParen, "`)` to close the expression")?;
                Some(self.parse_postfix_chain(e))
            }
            Tok::Function => {
                self.bump();
                let body = self.parse_fnbody(false)?;
                Some(Expr::Function {
                    params: body.params,
                    ret: body.ret,
                    body: body.block,
                    span: start.to(self.prev_span()),
                })
            }
            Tok::LBrace => self.parse_table(),
            t => {
                let sp = self.peek().span;
                self.err_expected("an expression", &t, sp, None);
                None
            }
        }
    }

    fn parse_postfix_chain(&mut self, mut e: Expr) -> Expr {
        loop {
            match self.peek().tok.clone() {
                Tok::Dot => {
                    self.bump();
                    if let Some(field) = self.expect_name("a field name after `.`") {
                        let span = e.span().to(field.span);
                        e = Expr::Field { base: Box::new(e), field, span };
                    } else {
                        break;
                    }
                }
                Tok::Colon => {
                    self.bump();
                    let Some(method) = self.expect_name("a method name after `:`") else { break };
                    let args = self.parse_args();
                    let span = e.span().to(self.prev_span());
                    e = Expr::MethodCall { recv: Box::new(e), method, args, span };
                }
                Tok::LBracket => {
                    self.bump();
                    self.skip_newlines();
                    let idx = self.parse_expr();
                    self.skip_newlines();
                    self.expect(Tok::RBracket, "`]` to close the index");
                    if let Some(idx) = idx {
                        let span = e.span().to(self.prev_span());
                        e = Expr::Index { base: Box::new(e), index: Box::new(idx), span };
                    } else {
                        break;
                    }
                }
                Tok::LParen => {
                    let args = self.parse_args();
                    let span = e.span().to(self.prev_span());
                    e = Expr::Call { func: Box::new(e), args, span };
                }
                Tok::LBrace => {
                    // `f { ... }` call-with-table sugar (Lua)
                    let args = match self.parse_table() {
                        Some(t) => vec![t],
                        None => break,
                    };
                    let span = e.span().to(self.prev_span());
                    e = Expr::Call { func: Box::new(e), args, span };
                }
                Tok::Str(_) => {
                    // `f "str"` call sugar (Lua); only when e is callable-ish
                    if let Tok::Str(s) = self.bump().tok {
                        let span = e.span().to(self.prev_span());
                        let arg = Expr::Str(self.prev_span(), s);
                        e = Expr::Call { func: Box::new(e), args: vec![arg], span };
                    }
                }
                _ => break,
            }
        }
        e
    }

    fn parse_args(&mut self) -> Vec<Expr> {
        if self.expect(Tok::LParen, "`(` to start the argument list").is_none() {
            return Vec::new();
        }
        let mut args = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(&Tok::RParen) || self.at(&Tok::Eof) {
                break;
            }
            match self.parse_expr() {
                Some(e) => args.push(e),
                None => break,
            }
            if self.at(&Tok::Comma) {
                self.bump();
            } else {
                break;
            }
        }
        self.skip_newlines();
        self.expect(Tok::RParen, "`)` to end the argument list");
        args
    }

    fn parse_table(&mut self) -> Option<Expr> {
        let start = self.peek().span;
        self.expect(Tok::LBrace, "`{` to start the table")?;
        let mut fields = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            match self.peek().tok.clone() {
                Tok::Ident(_) if matches!(self.peek_at(1).tok, Tok::Assign) => {
                    let name = self.expect_name("a field name").unwrap();
                    self.bump(); // =
                    let value = self.parse_expr()?;
                    fields.push(TableField::Named { name, value });
                }
                Tok::LBracket => {
                    self.bump();
                    let key = self.parse_expr()?;
                    self.expect(Tok::RBracket, "`]` to close the field key")?;
                    self.expect(Tok::Assign, "`=` between a field key and its value")?;
                    let value = self.parse_expr()?;
                    fields.push(TableField::Indexed { key, value });
                }
                _ => {
                    let e = self.parse_expr()?;
                    fields.push(TableField::Pos(e));
                }
            }
            if !self.eat(Tok::Comma) && !self.eat(Tok::Semicolon) {
                self.skip_newlines();
                break;
            }
        }
        self.skip_newlines();
        let end_span = self.expect(Tok::RBrace, "`}` to end the table")
            .map(|t| t.span)
            .unwrap_or_else(|| self.prev_span());
        Some(Expr::Table { fields, span: start.to(end_span) })
    }
}

fn replace_span(ty: TypeExpr, _sp: Span) -> TypeExpr {
    // The outermost wrapper's span is derivable from inner.span() plus
    // the marker token; kept as a hook for when HIR needs it.
    ty
}


#[cfg(test)]
mod tests {
    use super::*;
    use ir_lexer::tokenize;
    use ir_span::FileId;

    fn parse_src(src: &str) -> (Chunk, Vec<Diagnostic>) {
        let (toks, _ldiags) = tokenize(FileId(0), src);
        parse(toks)
    }

    fn ok(src: &str) -> Chunk {
        let (c, d) = parse_src(src);
        assert!(d.is_empty(), "unexpected diagnostics: {d:#?}");
        c
    }

    #[test]
    fn golden_example() {
        let c = ok("function make_account(owner)\n    return { owner = owner, balance = 0 }\nend\n\nfunction deposit(acct, amount)\n    acct.balance = acct.balance + amount\nend\n\nlocal a = make_account(\"Ada\")\ndeposit(a, 50)\nprint(a.balance)\n");
        assert_eq!(c.block.stmts.len(), 5);
    }

    #[test]
    fn typed_function() {
        let c = ok("function area(w: number, h: number): number\n    return w * h\nend");
        match &c.block.stmts[0] {
            Stmt::FuncDecl { body, .. } => {
                assert_eq!(body.params.len(), 2);
                assert!(body.params[0].ty.is_some());
                assert!(body.ret.is_some());
            }
            other => panic!("wrong stmt {other:?}"),
        }
    }

    #[test]
    fn methods_and_namespaces() {
        let c = ok("local Account = {}\nfunction Account.new(owner) return { owner = owner, balance = 0 } end\nfunction Account:deposit(amount) self.balance = self.balance + amount end\nfunction Account:describe() return self.owner .. \" has \" .. tostring(self.balance) end\nlocal a = Account.new(\"Ada\")\na:deposit(50)\nprint(a:describe())");
        assert_eq!(c.block.stmts.len(), 7);
        match &c.block.stmts[1] {
            Stmt::FuncDecl { target, .. } => {
                assert_eq!(target.base.name, "Account");
                assert_eq!(target.path.len(), 1);
                assert!(target.method.is_none());
            }
            _ => panic!(),
        }
        match &c.block.stmts[2] {
            Stmt::FuncDecl { target, .. } => assert_eq!(target.method.as_ref().unwrap().name, "deposit"),
            _ => panic!(),
        }
    }

    #[test]
    fn control_flow() {
        let c = ok("if a then x() elseif b then y() else z() end\nwhile i <= 5 do i += 1 end\nfor i = 1, 10, 2 do print(i) end\nfor k, v in ipairs(t) do print(k, v) end\nrepeat j += 1 until j > 3");
        assert_eq!(c.block.stmts.len(), 5);
    }

    #[test]
    fn precedence() {
        // `..` binds tighter than comparison, looser than +; ^ right-assoc
        let c = ok("local s = \"a\" .. 1 + 2 * 3 ^ 2 == x");
        match &c.block.stmts[0] {
            Stmt::Local { init, .. } => match &init[0] {
                Expr::Bin { op: BinOp::Eq, .. } => {}
                e => panic!("top should be ==, got {e:?}"),
            },
            _ => panic!(),
        }
    }

    #[test]
    fn compound_and_append() {
        ok("total += v\nxs[#xs + 1] = v\nname ..= \"!\"");
    }

    #[test]
    fn missing_then_is_error_with_recovery() {
        let (c, d) = parse_src("if x > 5 do\n    print(x)\nend\nlocal y = 1\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "IR0001");
        // recovery: `local y = 1` still parsed
        assert!(matches!(c.block.stmts.last(), Some(Stmt::Local { .. })));
    }

    #[test]
    fn missing_end_reports_and_continues() {
        // Like Lua, a missing `end` swallows the following statements into
        // the unterminated block; the error is reported and the tree is
        // still complete enough for later phases to run.
        let (c, d) = parse_src("if x then\n    print(x)\nlocal y = 2\nlocal z = 3\n");
        assert!(d.iter().any(|x| x.code == "IR0002"), "missing end reported: {d:#?}");
        assert_eq!(c.block.stmts.len(), 1);
        match &c.block.stmts[0] {
            Stmt::If { arms, .. } => {
                assert_eq!(arms[0].1.stmts.len(), 3, "swallowed statements are in the block");
            }
            _ => panic!("expected an if statement"),
        }
        // A well-formed later construct at top level still parses:
        let (c2, d2) = parse_src("if x then\n    print(x)\nend\nlocal z = 3\n");
        assert!(d2.is_empty());
        assert_eq!(c2.block.stmts.len(), 2);
    }

    #[test]
    fn duplicate_parameter() {
        let (_, d) = parse_src("function f(x, x) return x end");
        assert!(d.iter().any(|x| x.code == "IR0010"));
    }

    #[test]
    fn two_errors_one_run() {
        let (_, d) = parse_src("if a do end\nif b do end\n");
        assert_eq!(d.len(), 2, "both errors reported: {d:#?}");
    }

    #[test]
    fn type_decls_parse() {
        let c = ok("type Shape = Circle(radius: number) | Rect(w: number, h: number)");
        match &c.block.stmts[0] {
            Stmt::TypeDecl { def, .. } => assert_eq!(def.variants.len(), 2),
            _ => panic!(),
        }
    }

    #[test]
    fn is_expr_parses() {
        ok("if s is Circle then print(s.radius) end");
    }

    // ---- F0-1: multi-line if conditions ----

    /// Operator-leading continuation lines inside an if condition.
    #[test]
    fn multiline_if_operator_leading() {
        let c = ok("if a > 0\n    and b > 0\n    or c == 5\nthen\n    print(1)\nend\n");
        match &c.block.stmts[0] {
            Stmt::If { arms, .. } => {
                // the whole chain is ONE condition: or(and(cmp, cmp), cmp)
                match &arms[0].0 {
                    Expr::Bin { op: BinOp::Or, .. } => {}
                    e => panic!("top should be or, got {e:?}"),
                }
            }
            _ => panic!("expected an if"),
        }
        // .. and unary comparisons continue too
        ok("if s ~= nil\n    and #s > 1\nthen\n    print(2)\nend\n");
        ok("if a\n    .. \"x\"\n    == \"ax\"\nthen\n    print(3)\nend\n");
    }

    /// `then` on its own line, with and without continuation lines.
    #[test]
    fn multiline_if_then_own_line() {
        ok("if x\nthen\n    print(1)\nend\n");
        ok("if x > 0\n    and y > 0\nthen\n    print(2)\nend\n");
        ok("if a then print(1)\nelseif b\n    and c\nthen\n    print(2)\nend\n");
    }

    /// `is` may lead a continuation line.
    #[test]
    fn multiline_if_is_continuation() {
        ok("if s\n    is Circle\nthen\n    print(s.radius)\nend\n");
    }

    /// A function literal inside a multi-line condition: the body's
    /// statements keep the one-statement-per-line rule (condition mode
    /// off inside), and the condition resumes across lines after the
    /// literal closes (mode restored).
    #[test]
    fn multiline_if_function_body_resets_and_restores() {
        let src = "local g = 1\nif g(function()\n    local a = 1\n    return a\nend)\n    and g > 0\nthen\n    print(1)\nend\n";
        let c = ok(src);
        assert_eq!(c.block.stmts.len(), 2);
        // the if condition is g(fn) and g > 0; the literal's body has
        // its two statements intact (not merged with the continuation)
        match &c.block.stmts[1] {
            Stmt::If { arms, .. } => match &arms[0].0 {
                Expr::Bin { op: BinOp::And, lhs, .. } => match &**lhs {
                    Expr::Call { args, .. } => match &args[0] {
                        Expr::Function { body, .. } => {
                            assert_eq!(body.stmts.len(), 1, "body has the local stmt");
                            assert!(body.ret.is_some(), "trailing return kept separate");
                        }
                        e => panic!("expected function literal arg, got {e:?}"),
                    },
                    e => panic!("expected call on the left of and, got {e:?}"),
                },
                e => panic!("expected and-chain, got {e:?}"),
            },
            _ => panic!("expected the if as the second statement"),
        }
    }

    /// The feature is scoped to if/elseif conditions: statements keep
    /// the one-statement-per-line rule, and `while` conditions still
    /// must fit one line.
    #[test]
    fn multiline_if_stays_scoped_to_if() {
        // statement level: a newline before `and` is still an error
        let (_, d) = parse_src("local x = 1\nand y\n");
        assert!(!d.is_empty(), "statement continuation must not parse");
        // while conditions are unchanged (single line)
        let (_, d) = parse_src("while x > 0\nand y do\n    print(1)\nend\n");
        assert!(
            d.iter().any(|x| x.code == "IR0001"),
            "while condition must not continue across lines: {d:#?}"
        );
    }

    /// A genuinely missing `then` reports the same diagnostic as
    /// before (found end of line, not the next statement's token).
    #[test]
    fn multiline_if_missing_then_text_unchanged() {
        let (_, d) = parse_src("if x > 5\nprint(x)\nend\n");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(d[0].message.contains("found end of line"), "{}", d[0].message);
    }

    #[test]
    fn continue_and_drop() {
        ok("for i = 1, 10 do\n    if i == 5 then continue end\n    drop(x)\nend");
    }

    #[test]
    fn calls_and_indexes() {
        ok("local x = Account.new(\"a\"):describe() .. tostring(f(1, 2)[3])");
    }

    #[test]
    fn terminators_alone_terminate() {
        // regression (fuzz): stray block terminators at top level must
        // not hang the parser's recovery loop
        let (c, _) = parse_src("end \n else");
        assert!(c.block.stmts.is_empty());
        let (c2, _) = parse_src("until elseif end \n end else");
        assert!(c2.block.stmts.is_empty());
    }

    #[test]
    fn fuzz_smoke_never_panics() {
        let cases = [
            "", "if", "end", "function", "local =", "a[b", "f(", "{", "}",
            "x .. ", "for = do end", "type X =", "a ? b", "x | y",
            "]]", "[[", "::::", "a.b.c.d()", "((((1))))", "- - - 1",
            "local a, b, c = 1", "f{1,2}", "f\"s\"", "return",
        ];
        for src in cases {
            let _ = parse_src(src);
        }
    }
}
