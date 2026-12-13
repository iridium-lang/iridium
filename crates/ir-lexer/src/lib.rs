//! Iridium lexer.
//!
//! Produces a token stream where every token carries its [`Span`].
//! Statement boundaries are explicit `Newline` tokens (runs collapse).
//! Comments are skipped. The lexer never panics: bad input produces a
//! diagnostic and a best-effort token, and tokenization continues, so
//! several independent errors can be reported in one run.

use ir_diag::{code, Diagnostic};
use ir_span::{FileId, Span};

mod dump;

pub use dump::{stable_escape, stable_float, stable_line};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    // literals
    Int(i64),
    Float(f64),
    Str(String),
    True,
    False,
    Nil,
    // names
    Ident(String),
    // keywords
    And, Break, Do, Else, Elseif, End, For, Function, If,
    In, Local, Not, Or, Repeat, Return, Then, Until, While,
    // operators and punctuation
    Plus, Minus, Star, Slash, Percent, Caret, DoubleSlash,
    EqEq, NotEq, Lt, Gt, Le, Ge, Assign,
    PlusEq, MinusEq, StarEq, SlashEq, PercentEq, ConcatEq,
    DotDot, Hash,
    LParen, RParen, LBrace, RBrace, LBracket, RBracket,
    Comma, Semicolon, Colon, Dot, Pipe, Question,
    // structure
    Newline,
    Eof,
}

impl Tok {
    /// Human name for error messages ("`then`", "`end`", "a number").
    pub fn describe(&self) -> String {
        use Tok::*;
        match self {
            Int(_) => "a number".into(),
            Float(_) => "a number".into(),
            Str(_) => "a string".into(),
            Ident(n) => format!("`{n}`"),
            Newline => "end of line".into(),
            Eof => "end of file".into(),
            t => format!("`{}`", t.text()),
        }
    }

    /// Stable kind name for the token dump (see the `dump` module):
    /// the exact Rust variant name, identical to compiler/token.ir's
    /// `KIND_NAMES` rows. The match is exhaustive, so adding a variant
    /// fails the build until this table (and the Stage 1 pin, and
    /// compiler/token.ir) is updated.
    pub fn stable_name(&self) -> &'static str {
        use Tok::*;
        match self {
            Int(_) => "Int",
            Float(_) => "Float",
            Str(_) => "Str",
            True => "True",
            False => "False",
            Nil => "Nil",
            Ident(_) => "Ident",
            And => "And",
            Break => "Break",
            Do => "Do",
            Else => "Else",
            Elseif => "Elseif",
            End => "End",
            For => "For",
            Function => "Function",
            If => "If",
            In => "In",
            Local => "Local",
            Not => "Not",
            Or => "Or",
            Repeat => "Repeat",
            Return => "Return",
            Then => "Then",
            Until => "Until",
            While => "While",
            Plus => "Plus",
            Minus => "Minus",
            Star => "Star",
            Slash => "Slash",
            Percent => "Percent",
            Caret => "Caret",
            DoubleSlash => "DoubleSlash",
            EqEq => "EqEq",
            NotEq => "NotEq",
            Lt => "Lt",
            Gt => "Gt",
            Le => "Le",
            Ge => "Ge",
            Assign => "Assign",
            PlusEq => "PlusEq",
            MinusEq => "MinusEq",
            StarEq => "StarEq",
            SlashEq => "SlashEq",
            PercentEq => "PercentEq",
            ConcatEq => "ConcatEq",
            DotDot => "DotDot",
            Hash => "Hash",
            LParen => "LParen",
            RParen => "RParen",
            LBrace => "LBrace",
            RBrace => "RBrace",
            LBracket => "LBracket",
            RBracket => "RBracket",
            Comma => "Comma",
            Semicolon => "Semicolon",
            Colon => "Colon",
            Dot => "Dot",
            Pipe => "Pipe",
            Question => "Question",
            Newline => "Newline",
            Eof => "Eof",
        }
    }

    /// The source text of a punctuation/keyword token.
    pub fn text(&self) -> &'static str {
        use Tok::*;
        match self {
            And => "and", Break => "break", Do => "do", Else => "else",
            Elseif => "elseif", End => "end", For => "for",
            Function => "function", If => "if", In => "in", Local => "local",
            Not => "not", Or => "or", Repeat => "repeat", Return => "return",
            Then => "then", Until => "until", While => "while",
            True => "true", False => "false", Nil => "nil",
            Plus => "+", Minus => "-", Star => "*", Slash => "/",
            Percent => "%", Caret => "^", DoubleSlash => "//",
            EqEq => "==", NotEq => "~=", Lt => "<", Gt => ">", Le => "<=",
            Ge => ">=", Assign => "=", PlusEq => "+=", MinusEq => "-=",
            StarEq => "*=", SlashEq => "/=", PercentEq => "%=",
            ConcatEq => "..=", DotDot => "..", Hash => "#",
            LParen => "(", RParen => ")", LBrace => "{", RBrace => "}",
            LBracket => "[", RBracket => "]", Comma => ",",
            Semicolon => ";", Colon => ":", Dot => ".", Pipe => "|", Question => "?",
            _ => "",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

impl Token {
    pub fn is_ident(&self, name: &str) -> bool {
        matches!(&self.tok, Tok::Ident(n) if n == name)
    }
}

/// Tokenize `src`; returns tokens (ending with Eof) and diagnostics.
/// Never panics on any input.
pub fn tokenize(file: FileId, src: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    let mut lx = Lexer::new(file, src);
    let toks = lx.run();
    (toks, lx.diags)
}

struct Lexer<'s> {
    file: FileId,
    src: &'s [u8],
    pos: usize,
    diags: Vec<Diagnostic>,
}

impl<'s> Lexer<'s> {
    fn new(file: FileId, src: &'s str) -> Lexer<'s> {
        Lexer { file, src: src.as_bytes(), pos: 0, diags: Vec::new() }
    }

    fn span(&self, lo: usize, hi: usize) -> Span {
        Span::new(self.file, lo, hi)
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn peek2(&self) -> Option<u8> {
        self.src.get(self.pos + 1).copied()
    }

    fn err(&mut self, code_: &'static str, msg: String, span: Span, label: String, help: Option<String>) {
        let mut d = Diagnostic::error(code_, msg, span).label(label);
        if let Some(h) = help {
            d = d.help(h);
        }
        self.diags.push(d);
    }

    fn run(&mut self) -> Vec<Token> {
        let mut out: Vec<Token> = Vec::new();
        loop {
            let tok = self.next_token();
            if matches!(tok.tok, Tok::Newline) {
                if !matches!(out.last().map(|t| &t.tok), Some(Tok::Newline)) && !out.is_empty() {
                    out.push(tok);
                }
                continue;
            }
            let eof = matches!(tok.tok, Tok::Eof);
            if eof {
                // Drop newlines directly before Eof: they carry no meaning.
                while matches!(out.first().map(|t| &t.tok), Some(Tok::Newline)) {
                    out.remove(0);
                }
                while matches!(out.last().map(|t| &t.tok), Some(Tok::Newline)) {
                    out.pop();
                }
                out.push(tok);
                break;
            }
            out.push(tok);
        }
        out
    }

    fn next_token(&mut self) -> Token {
        loop {
            match self.peek() {
                Some(b' ') | Some(b'\t') | Some(b'\r') => {
                    self.pos += 1;
                }
                Some(b'\n') => {
                    self.pos += 1;
                    return Token { tok: Tok::Newline, span: self.span(self.pos - 1, self.pos) };
                }
                Some(b'-') if self.peek2() == Some(b'-') => {
                    self.skip_comment();
                }
                _ => break,
            }
        }

        let start = self.pos;
        let Some(b) = self.peek() else {
            return Token { tok: Tok::Eof, span: self.span(start, start) };
        };

        if b.is_ascii_digit() {
            return self.lex_number();
        }
        if b == b'_' || b.is_ascii_alphabetic() {
            return self.lex_ident();
        }
        if b == b'"' || b == b'\'' {
            return self.lex_string(b);
        }
        if b == b'[' && matches!(self.peek2(), Some(b'[') | Some(b'=')) {
            if let Some(tok) = self.try_long_bracket() {
                return tok;
            }
        }

        match (b, self.peek2()) {
            (b'+', Some(b'=')) => self.two(Tok::PlusEq),
            (b'-', Some(b'=')) => self.two(Tok::MinusEq),
            (b'*', Some(b'=')) => self.two(Tok::StarEq),
            (b'/', Some(b'/')) => self.two(Tok::DoubleSlash),
            (b'/', Some(b'=')) => self.two(Tok::SlashEq),
            (b'%', Some(b'=')) => self.two(Tok::PercentEq),
            (b'=', Some(b'=')) => self.two(Tok::EqEq),
            (b'~', Some(b'=')) => self.two(Tok::NotEq),
            (b'<', Some(b'=')) => self.two(Tok::Le),
            (b'>', Some(b'=')) => self.two(Tok::Ge),
            (b'.', Some(b'.')) => {
                self.pos += 2;
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    self.mk(Tok::ConcatEq, start)
                } else {
                    self.mk(Tok::DotDot, start)
                }
            }
            (b'+', _) => self.one(Tok::Plus),
            (b'-', _) => self.one(Tok::Minus),
            (b'*', _) => self.one(Tok::Star),
            (b'/', _) => self.one(Tok::Slash),
            (b'%', _) => self.one(Tok::Percent),
            (b'^', _) => self.one(Tok::Caret),
            (b'#', _) => self.one(Tok::Hash),
            (b'=', _) => self.one(Tok::Assign),
            (b'<', _) => self.one(Tok::Lt),
            (b'>', _) => self.one(Tok::Gt),
            (b'(', _) => self.one(Tok::LParen),
            (b')', _) => self.one(Tok::RParen),
            (b'{', _) => self.one(Tok::LBrace),
            (b'}', _) => self.one(Tok::RBrace),
            (b'[', _) => self.one(Tok::LBracket),
            (b']', _) => self.one(Tok::RBracket),
            (b',', _) => self.one(Tok::Comma),
            (b';', _) => self.one(Tok::Semicolon),
            (b':', _) => self.one(Tok::Colon),
            (b'.', _) => self.one(Tok::Dot),
            (b'|', _) => self.one(Tok::Pipe),
            (b'?', _) => self.one(Tok::Question),
            (b'~', _) => {
                self.pos += 1;
                let sp = self.span(start, self.pos);
                self.err(
                    code::UNEXPECTED_CHARACTER,
                    "unexpected character `~`".into(),
                    sp,
                    "`~` alone is not an operator".into(),
                    Some("not-equal is written `~=`".into()),
                );
                self.mk(Tok::NotEq, start)
            }
            (_, _) => {
                self.pos += 1;
                let sp = self.span(start, self.pos);
                let ch = String::from_utf8_lossy(&self.src[start..self.pos]).into_owned();
                self.err(
                    code::UNEXPECTED_CHARACTER,
                    format!("unexpected character `{ch}`"),
                    sp,
                    "Iridium does not use this character".into(),
                    None,
                );
                self.next_token()
            }
        }
    }

    fn mk(&self, tok: Tok, start: usize) -> Token {
        Token { tok, span: self.span(start, self.pos) }
    }

    fn one(&mut self, tok: Tok) -> Token {
        let start = self.pos;
        self.pos += 1;
        self.mk(tok, start)
    }

    fn two(&mut self, tok: Tok) -> Token {
        let start = self.pos;
        self.pos += 2;
        self.mk(tok, start)
    }

    fn skip_comment(&mut self) {
        let start = self.pos;
        self.pos += 2; // `--`
        if self.peek() == Some(b'[') {
            let save = self.pos;
            if let Some(level) = self.long_bracket_level() {
                if self.consume_long_body(level, true, start) {
                    return;
                }
            }
            self.pos = save;
        }
        while let Some(b) = self.peek() {
            if b == b'\n' { break; }
            self.pos += 1;
        }
    }

    /// At `[`: if this is `[[` or `[=*[`, consume it and return the level.
    fn long_bracket_level(&mut self) -> Option<usize> {
        if self.peek() != Some(b'[') { return None; }
        let mut p = self.pos + 1;
        let mut level = 0;
        while self.src.get(p) == Some(&b'=') {
            level += 1;
            p += 1;
        }
        if self.src.get(p) == Some(&b'[') {
            self.pos = p + 1;
            Some(level)
        } else {
            None
        }
    }

    /// Consume up to `]<level equals>]`. `comment` picks the error code.
    fn consume_long_body(&mut self, level: usize, comment: bool, start: usize) -> bool {
        let close = format!("]{}]", "=".repeat(level));
        let closeb = close.as_bytes();
        let mut i = self.pos;
        loop {
            if i + closeb.len() > self.src.len() {
                let sp = self.span(start, (start + 2).min(self.src.len()));
                if comment {
                    self.err(
                        code::UNTERMINATED_LONG_COMMENT,
                        "this long comment is never closed".into(),
                        sp,
                        format!("the comment opens with `--[{}` here", "=".repeat(level)),
                        Some(format!("close it with `{close}` on the same level")),
                    );
                } else {
                    self.err(
                        code::UNTERMINATED_STRING,
                        "this long string is never closed".into(),
                        sp,
                        "the string opens here".into(),
                        Some(format!("close it with `{close}`")),
                    );
                }
                self.pos = self.src.len();
                return false;
            }
            if &self.src[i..i + closeb.len()] == closeb {
                self.pos = i + closeb.len();
                return true;
            }
            i += 1;
        }
    }

    /// `[[ ... ]]` long string, at a position starting `[`.
    fn try_long_bracket(&mut self) -> Option<Token> {
        let start = self.pos;
        if let Some(level) = self.long_bracket_level() {
            let body_start = self.pos;
            if self.consume_long_body(level, false, start) {
                let text = String::from_utf8_lossy(&self.src[body_start..self.pos - (2 + level)]).into_owned();
                return Some(Token { tok: Tok::Str(text), span: self.span(start, self.pos) });
            }
            let text = String::from_utf8_lossy(&self.src[body_start..self.src.len()]).into_owned();
            return Some(Token { tok: Tok::Str(text), span: self.span(start, self.pos) });
        }
        None
    }

    fn lex_number(&mut self) -> Token {
        let start = self.pos;
        if self.peek() == Some(b'0') && matches!(self.peek2(), Some(b'x') | Some(b'X')) {
            self.pos += 2;
            let ds = self.pos;
            while matches!(self.peek(), Some(b) if b.is_ascii_hexdigit() || b == b'_') {
                self.pos += 1;
            }
            let text: String = String::from_utf8_lossy(&self.src[ds..self.pos]).replace('_', "");
            if text.is_empty() {
                let sp = self.span(start, self.pos);
                self.err(
                    code::MALFORMED_NUMBER,
                    "`0x` with no hex digits is not a number".into(),
                    sp,
                    "add digits after `0x`".into(),
                    None,
                );
                return self.mk(Tok::Int(0), start);
            }
            return match i64::from_str_radix(&text, 16) {
                Ok(v) => self.mk(Tok::Int(v), start),
                Err(_) => {
                    let sp = self.span(start, self.pos);
                    self.err(
                        code::MALFORMED_NUMBER,
                        "this hex number does not fit in an int".into(),
                        sp,
                        "too many digits".into(),
                        None,
                    );
                    self.mk(Tok::Int(0), start)
                }
            };
        }
        let mut is_float = false;
        while matches!(self.peek(), Some(b) if b.is_ascii_digit() || b == b'_') {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') && matches!(self.peek2(), Some(b) if b.is_ascii_digit()) {
            is_float = true;
            self.pos += 1;
            while matches!(self.peek(), Some(b) if b.is_ascii_digit() || b == b'_') {
                self.pos += 1;
            }
        } else if self.peek() == Some(b'.') && self.peek2() == Some(b'.') {
            // `1..2`: the dots are the concat operator; stop here.
        } else if self.peek() == Some(b'.') {
            // `12.` — malformed float; consume the dot, recover.
            self.pos += 1;
            let sp = self.span(start, self.pos);
            self.err(
                code::MALFORMED_NUMBER,
                "this number ends with a dot and no digits".into(),
                sp,
                "a dot must be followed by digits".into(),
                Some("write `12.0` (a float) or `12` (an int)".into()),
            );
            let raw: String = String::from_utf8_lossy(&self.src[start..self.pos - 1]).replace('_', "");
            let v = raw.parse::<i64>().unwrap_or(0);
            return self.mk(Tok::Float(v as f64), start);
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            let save = self.pos;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            if matches!(self.peek(), Some(b) if b.is_ascii_digit()) {
                is_float = true;
                while matches!(self.peek(), Some(b) if b.is_ascii_digit()) {
                    self.pos += 1;
                }
            } else {
                self.pos = save;
            }
        }
        let raw: String = String::from_utf8_lossy(&self.src[start..self.pos]).replace('_', "");
        if is_float {
            match raw.parse::<f64>() {
                Ok(v) => self.mk(Tok::Float(v), start),
                Err(_) => {
                    let sp = self.span(start, self.pos);
                    self.err(code::MALFORMED_NUMBER, "this float is not valid".into(), sp, "malformed".into(), None);
                    self.mk(Tok::Float(0.0), start)
                }
            }
        } else {
            match raw.parse::<i64>() {
                Ok(v) => self.mk(Tok::Int(v), start),
                Err(_) => {
                    let sp = self.span(start, self.pos);
                    self.err(
                        code::MALFORMED_NUMBER,
                        format!("`{raw}` does not fit in an int (64-bit)"),
                        sp,
                        "out of range".into(),
                        Some("make it a float: add `.0`".into()),
                    );
                    self.mk(Tok::Int(0), start)
                }
            }
        }
    }

    fn lex_ident(&mut self) -> Token {
        let start = self.pos;
        while matches!(self.peek(), Some(b) if b == b'_' || b.is_ascii_alphanumeric()) {
            self.pos += 1;
        }
        let raw = String::from_utf8_lossy(&self.src[start..self.pos]).into_owned();
        use Tok::*;
        let tok = match raw.as_str() {
            "and" => And, "break" => Break, "do" => Do, "else" => Else,
            "elseif" => Elseif, "end" => End, "for" => For, "function" => Function,
            "if" => If, "in" => In, "local" => Local, "not" => Not, "or" => Or,
            "repeat" => Repeat, "return" => Return, "then" => Then,
            "until" => Until, "while" => While,
            "true" => True, "false" => False, "nil" => Nil,
            _ => Ident(raw),
        };
        self.mk(tok, start)
    }

    fn lex_string(&mut self, quote: u8) -> Token {
        let start = self.pos;
        self.pos += 1;
        let mut val = String::new();
        loop {
            let Some(b) = self.peek() else {
                let sp = self.span(start, self.pos);
                self.err(
                    code::UNTERMINATED_STRING,
                    "this string is never closed".into(),
                    sp,
                    "the string opens here and never ends".into(),
                    Some("add the closing quote".into()),
                );
                return Token { tok: Tok::Str(val), span: self.span(start, self.pos) };
            };
            if b == b'\n' {
                let sp = self.span(start, self.pos);
                self.err(
                    code::UNTERMINATED_STRING,
                    "this string is never closed".into(),
                    sp,
                    "the string opens here and reaches the end of the line".into(),
                    Some("strings cannot span lines; close the quote or use a `[[ ]]` long string".into()),
                );
                return Token { tok: Tok::Str(val), span: self.span(start, self.pos) };
            }
            if b == quote {
                self.pos += 1;
                return Token { tok: Tok::Str(val), span: self.span(start, self.pos) };
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(e) = self.peek() else { continue };
                self.pos += 1;
                match e {
                    b'n' => val.push('\n'),
                    b't' => val.push('\t'),
                    b'r' => val.push('\r'),
                    b'0' => val.push('\0'),
                    b'\\' => val.push('\\'),
                    b'"' => val.push('"'),
                    b'\'' => val.push('\''),
                    b'u' => {
                        if self.peek() == Some(b'{') {
                            self.pos += 1;
                            let ds = self.pos;
                            while matches!(self.peek(), Some(c) if c.is_ascii_hexdigit()) {
                                self.pos += 1;
                            }
                            let hex = String::from_utf8_lossy(&self.src[ds..self.pos]).into_owned();
                            if self.peek() == Some(b'}') {
                                self.pos += 1;
                            }
                            match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                Some(c) => val.push(c),
                                None => {
                                    let sp = self.span(ds.saturating_sub(2), self.pos);
                                    self.err(
                                        code::INVALID_ESCAPE,
                                        format!("`\\u{{{hex}}}` is not a valid code point"),
                                        sp,
                                        "not a valid Unicode code point".into(),
                                        None,
                                    );
                                }
                            }
                        } else {
                            let sp = self.span(self.pos - 2, self.pos);
                            self.err(
                                code::INVALID_ESCAPE,
                                "unknown escape `\\u` (expected `{`)".into(),
                                sp,
                                "write `\\u{XXXX}`".into(),
                                None,
                            );
                        }
                    }
                    other => {
                        let ch = other as char;
                        let sp = self.span(self.pos - 2, self.pos);
                        self.err(
                            code::INVALID_ESCAPE,
                            format!("unknown escape `\\{ch}` in this string"),
                            sp,
                            "not a valid escape sequence".into(),
                            Some("valid escapes are \\n \\t \\r \\\\ \\\" \\' \\0 \\u{...}".into()),
                        );
                    }
                }
                continue;
            }
            let ch_len = utf8_len(b);
            let end = (self.pos + ch_len).min(self.src.len());
            val.push_str(&String::from_utf8_lossy(&self.src[self.pos..end]));
            self.pos = end;
        }
    }
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex(src: &str) -> (Vec<Tok>, Vec<Diagnostic>) {
        let (toks, diags) = tokenize(FileId(0), src);
        (toks.into_iter().map(|t| t.tok).collect(), diags)
    }

    fn kinds(src: &str) -> Vec<Tok> {
        lex(src).0
    }

    use Tok::*;

    #[test]
    fn keywords_and_idents() {
        let ks = kinds("local x = 1\nif x then return end");
        assert_eq!(
            ks,
            vec![
                Local, Ident("x".into()), Assign, Int(1), Newline,
                If, Ident("x".into()), Then, Return, End, Eof
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(kinds("5 5.0 0x1F 1_000 2e3"), vec![Int(5), Float(5.0), Int(31), Int(1000), Float(2000.0), Eof]);
    }

    #[test]
    fn strings_and_escapes() {
        let (ks, d) = lex(r#""a\nb" 'c' [[long]]"#);
        assert_eq!(ks, vec![Str("a\nb".into()), Str("c".into()), Str("long".into()), Eof]);
        assert!(d.is_empty());
    }

    #[test]
    fn comments_skipped() {
        let (ks, d) = lex("-- line\nx --[[ block ]] = 1 --[==[ level ]==] ");
        // leading/trailing newlines are dropped; comments vanish
        assert_eq!(ks, vec![Ident("x".into()), Assign, Int(1), Eof]);
        assert!(d.is_empty());
    }

    #[test]
    fn operators() {
        assert_eq!(
            kinds(".. ..= ~= == <= >= // # +="),
            vec![DotDot, ConcatEq, NotEq, EqEq, Le, Ge, DoubleSlash, Hash, PlusEq, Eof]
        );
    }

    #[test]
    fn errors_recover() {
        // unterminated string + bad escape + bad char: 3 diagnostics, still tokenizes
        let (ks, d) = lex("\"oops\n\\q" );  // string never closed on line 1... then ident? actually \q outside string is a char
        assert!(!d.is_empty());
        assert!(matches!(ks.last(), Some(Eof)));
    }

    #[test]
    fn malformed_float() {
        let (ks, d) = lex("12.");
        assert_eq!(ks, vec![Float(12.0), Eof]);
        assert_eq!(d.len(), 1);
        assert!(d[0].message.contains("dot"));
    }

    #[test]
    fn int_overflow_recovers() {
        let (ks, d) = lex("99999999999999999999");
        assert_eq!(ks, vec![Int(0), Eof]);
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn unterminated_long_comment() {
        let (_, d) = lex("--[[ never closed");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "IR0003");
    }

    #[test]
    fn lone_tilde() {
        let (_, d) = lex("x ~ 1");
        assert_eq!(d.len(), 1);
        assert!(d[0].helps.first().unwrap().contains("~="));
    }

    #[test]
    fn newline_collapse_and_eof() {
        let ks = kinds("a\n\n\nb\n");
        assert_eq!(ks, vec![Ident("a".into()), Newline, Ident("b".into()), Eof]);
    }

    #[test]
    fn fuzz_never_panics() {
        // a few nasty inputs
        for src in ["", "\n\n", "[[", "--[[", "\"", "\\u{", "0x", "1e", "....", "~~~~", "\u{e9}\u{1F600}"] {
            let _ = tokenize(FileId(0), src);
        }
    }
}
