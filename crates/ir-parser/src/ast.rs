//! Iridium AST: every node carries a [`Span`].
//!
//! The MVP subset (Phase 1): `local`, assignment (incl. compound),
//! functions (with optional `: type` annotations), `if`/`elseif`/`else`,
//! `while`, numeric `for`, iterator `for` (`ipairs`/`pairs` desugared in
//! HIR), `return`, `break`, `continue`, calls, field access, method
//! calls, indexing, table constructors, `copy(x)`, literals, all
//! Lua operators including `..`, `#`, `and`/`or`/`not`, `^`.
//!
//! Phase 2 constructs (`type` declarations, `is`, `match`, `try`/`fail`,
//! `shared`/`weak`, closures) are parsed where cheap and marked in
//! HIR as not-yet-implemented; anything else is a syntax error here.

use ir_span::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub name: String,
    pub span: Span,
}

// ---------- types (annotations) ----------

/// Type annotation syntax. Kept small; HIR validates.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeExpr {
    /// `number`, `string`, `bool`, `int`, `float`, or a record/enum name.
    Named { name: Name },
    /// `T?`
    Optional { inner: Box<TypeExpr> },
    /// `T[]`
    Array { inner: Box<TypeExpr> },
}

impl TypeExpr {
    pub fn span(&self) -> Span {
        match self {
            TypeExpr::Named { name } => name.span,
            TypeExpr::Optional { inner } | TypeExpr::Array { inner } => inner.span(),
        }
    }
}

// ---------- expressions ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Nil(Span),
    Bool(Span, bool),
    Int(Span, i64),
    Float(Span, f64),
    Str(Span, String),
    /// Variable reference.
    Var(Name),
    /// `a.b`
    Field { base: Box<Expr>, field: Name, span: Span },
    /// `a[i]`
    Index { base: Box<Expr>, index: Box<Expr>, span: Span },
    /// `f(args)`; `copy(x)` arrives here too and is validated in HIR.
    Call { func: Box<Expr>, args: Vec<Expr>, span: Span },
    /// `obj:method(args)` -> sugar for `Class.method(obj, args)` resolved in HIR.
    MethodCall { recv: Box<Expr>, method: Name, args: Vec<Expr>, span: Span },
    Bin { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr>, span: Span },
    Un { op: UnOp, operand: Box<Expr>, span: Span },
    /// `{ [k] = v, field = v, v }`
    Table { fields: Vec<TableField>, span: Span },
    /// `function(params) body end`
    Function { params: Vec<Param>, ret: Option<TypeExpr>, body: Block, span: Span },
    /// Phase 2 surface, parsed now: `fail(msg)`, `try f(x)`, `s is T`
    /// are represented via Call/Ident/Is until HIR handles them.
    Is { expr: Box<Expr>, ty: Name, span: Span },
}

impl Expr {
    pub fn span(&self) -> Span {
        match self {
            Expr::Nil(s) | Expr::Bool(s, _) | Expr::Int(s, _) | Expr::Float(s, _)
            | Expr::Str(s, _) => *s,
            Expr::Var(n) => n.span,
            Expr::Field { span, .. }
            | Expr::Index { span, .. }
            | Expr::Call { span, .. }
            | Expr::MethodCall { span, .. }
            | Expr::Bin { span, .. }
            | Expr::Un { span, .. }
            | Expr::Table { span, .. }
            | Expr::Function { span, .. }
            | Expr::Is { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: Name,
    pub ty: Option<TypeExpr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add, Sub, Mul, Div, IntDiv, Mod, Pow,
    Concat,
    Eq, Ne, Lt, Gt, Le, Ge,
    And, Or,
}

impl BinOp {
    pub fn text(&self) -> &'static str {
        match self {
            BinOp::Add => "+", BinOp::Sub => "-", BinOp::Mul => "*",
            BinOp::Div => "/", BinOp::IntDiv => "//", BinOp::Mod => "%",
            BinOp::Pow => "^", BinOp::Concat => "..",
            BinOp::Eq => "==", BinOp::Ne => "~=", BinOp::Lt => "<",
            BinOp::Gt => ">", BinOp::Le => "<=", BinOp::Ge => ">=",
            BinOp::And => "and", BinOp::Or => "or",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    Len,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TableField {
    /// `name = value`
    Named { name: Name, value: Expr },
    /// `[expr] = value`
    Indexed { key: Expr, value: Expr },
    /// positional
    Pos(Expr),
}

// ---------- statements ----------

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    /// trailing `return`
    pub ret: Option<RetStmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RetStmt {
    pub values: Vec<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `local x [: T] [= expr]` (possibly multiple names)
    Local { names: Vec<(Name, Option<TypeExpr>)>, init: Vec<Expr>, span: Span },
    /// `x = e`, `x.f = e`, `x[i] = e`, `a, b = e1, e2`
    Assign { targets: Vec<Expr>, values: Vec<Expr>, span: Span },
    /// `x += e` etc.
    Compound { target: Expr, op: BinOp, value: Expr, span: Span },
    /// expression statement (calls)
    Expr(Expr),
    If { arms: Vec<(Expr, Block)>, else_: Option<Block>, span: Span },
    While { cond: Expr, body: Block, span: Span },
    /// `repeat body until cond`
    Repeat { body: Block, cond: Expr, span: Span },
    /// numeric for
    NumFor { var: Name, start: Expr, limit: Expr, step: Option<Expr>, body: Block, span: Span },
    /// `for k, v in expr do` (expr is e.g. `ipairs(xs)`)
    IterFor { names: Vec<Name>, iter: Expr, body: Block, span: Span },
    /// `function Name(...)` / `function A.b(...)` / `function A:b(...)`
    FuncDecl { target: FuncName, body: FnBody, span: Span },
    Return(RetStmt),
    Break(Span),
    Continue(Span),
    /// Phase 2: `type X = A(..) | B(..)`
    TypeDecl { name: Name, def: EnumDef, span: Span },
    /// `drop(x)` — Phase 3 semantics, parsed now.
    Drop(Name, Span),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FuncName {
    /// `Account` and optional `.deposit` chain, plus method flag.
    pub base: Name,
    /// dotted path after base, e.g. `deposit` in `Account.deposit` —
    /// Phase 1 allows exactly 0 or 1 segments.
    pub path: Vec<Name>,
    /// `true` when declared as `function A:b()` (adds implicit `self`).
    pub method: Option<Name>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnBody {
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub block: Block,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDef {
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub name: Name,
    /// `Circle(radius: float)` payload
    pub fields: Vec<(Name, TypeExpr)>,
}

impl Stmt {
    pub fn span(&self) -> Span {
        match self {
            Stmt::Local { span, .. }
            | Stmt::Assign { span, .. }
            | Stmt::Compound { span, .. }
            | Stmt::If { span, .. }
            | Stmt::While { span, .. }
            | Stmt::Repeat { span, .. }
            | Stmt::NumFor { span, .. }
            | Stmt::IterFor { span, .. }
            | Stmt::FuncDecl { span, .. }
            | Stmt::TypeDecl { span, .. } => *span,
            Stmt::Expr(e) => e.span(),
            Stmt::Return(r) => r.span,
            Stmt::Break(s) | Stmt::Continue(s) => *s,
            Stmt::Drop(_, s) => *s,
        }
    }
}

/// A whole file.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub block: Block,
}
