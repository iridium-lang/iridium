//! HIR types: the resolved, typed program between the parser and the
//! interpreter/MIR. Phase 1 keeps HIR close to the AST (same shapes,
//! plus resolution and type tables) — Phase 3 lowers it to MIR.

pub mod analyze;
pub mod dump;
pub mod stdexec;
pub mod stdfn;

pub use stdfn::{Param, StdFn};

pub use analyze::{analyze, closest};

use ir_parser::{BinOp, UnOp};
use ir_span::Span;
use std::collections::BTreeMap;

/// A resolved local: index into the function's local table.
pub type LocalIdx = usize;

/// Function id in the program.
pub type FuncId = usize;

/// Builtin functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Print,
    ToString,
    ToNumber,
    Copy,
    TypeOf,
    /// `ipairs`/`pairs`: only valid in `for ... in` position.
    Iter,
    // `fail`/`try` arrive in Phase 2; parsed, rejected in Phase 1 HIR.
}

impl Builtin {
    pub fn from_name(n: &str) -> Option<Builtin> {
        Some(match n {
            "print" => Builtin::Print,
            "ipairs" | "pairs" => Builtin::Iter,
            "tostring" => Builtin::ToString,
            "tonumber" => Builtin::ToNumber,
            "copy" => Builtin::Copy,
            "type_of" => Builtin::TypeOf,
            _ => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Builtin::Print => "print",
            Builtin::ToString => "tostring",
            Builtin::ToNumber => "tonumber",
            Builtin::Copy => "copy",
            Builtin::TypeOf => "type_of",
            Builtin::Iter => "ipairs",
        }
    }
}

/// Value types after inference. MVP subset: no generics, no enums with
/// payloads executed (they parse; HIR flags them not-yet-implemented).
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Str,
    /// `T?`
    Opt(Box<Ty>),
    /// Record with named fields, in declaration order.
    Record(BTreeMap<String, Ty>),
    /// Homogeneous array.
    Array(Box<Ty>),
    /// Heterogeneous array: element type not yet unified (table
    /// constructor with differing positional types). Treated as an
    /// error unless the user annotates.
    Func(FuncId),
    /// Enum type name (Phase 2 execution).
    Enum(String),
    /// Unresolved inference variable (never in final output).
    Unknown,
    /// `nil` itself (type of `nil` literal).
    Nil,
}

impl Ty {
    pub fn is_copy(&self) -> bool {
        match self {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Nil | Ty::Unknown => true,
            Ty::Opt(t) => t.is_copy(),
            _ => false,
        }
    }

    pub fn is_owning(&self) -> bool {
        !self.is_copy()
    }

    /// Short human-readable name for diagnostics.
    pub fn show(&self) -> String {
        match self {
            Ty::Int => "int".into(),
            Ty::Float => "float".into(),
            Ty::Bool => "bool".into(),
            Ty::Str => "string".into(),
            Ty::Nil => "nil".into(),
            Ty::Opt(t) => format!("{}?", t.show()),
            Ty::Record(fields) => format!(
                "{{ {} }}",
                fields.iter().map(|(k, v)| format!("{k}: {}", v.show())).collect::<Vec<_>>().join(", ")
            ),
            Ty::Array(t) => format!("{}[]", t.show()),
            Ty::Func(_) => "function".into(),
            Ty::Enum(n) => n.clone(),
            Ty::Unknown => "unknown".into(),
        }
    }

    /// Unify two types: None = mismatch.
    pub fn unify(a: &Ty, b: &Ty) -> Option<Ty> {
        use Ty::*;
        match (a, b) {
            (Unknown, t) | (t, Unknown) => Some(t.clone()),
            (Nil, Opt(t)) | (Opt(t), Nil) => Some(Opt(t.clone())),
            (Opt(a), Opt(b)) => Some(Opt(Box::new(Ty::unify(a, b)?))),
            // T and T? unify to T? (a maybe-nil flows into a maybe-nil)
            (a, Opt(b)) | (Opt(b), a) if Ty::eq_kind(a, b) => Some(Opt(b.clone())),
            (Record(a), Record(b)) => {
                if a.len() != b.len() {
                    return None;
                }
                let mut out = BTreeMap::new();
                for (k, av) in a {
                    let bv = b.get(k)?;
                    out.insert(k.clone(), Ty::unify(av, bv)?);
                }
                Some(Record(out))
            }
            (Array(a), Array(b)) => Some(Array(Box::new(Ty::unify(a, b)?))),
            (a, b) if Ty::eq_kind(a, b) => Some(a.clone()),
            _ => None,
        }
    }

    fn eq_kind(a: &Ty, b: &Ty) -> bool {
        a == b || matches!((a, b), (Ty::Unknown, _) | (_, Ty::Unknown))
    }
}

/// Inferred parameter mode (docs/MEMORY_MODEL.md §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Read,
    Mutate,
    Consume,
}

impl Mode {
    pub fn name(&self) -> &'static str {
        match self {
            Mode::Read => "read",
            Mode::Mutate => "mutate",
            Mode::Consume => "consume",
        }
    }
}

/// One local slot in a function.
#[derive(Debug, Clone)]
pub struct LocalInfo {
    pub name: String,
    pub ty: Ty,
    pub span: Span,
    pub mode: Mode,
    /// Whether it is a parameter.
    pub is_param: bool,
}

/// A resolved function.
#[derive(Debug, Clone)]
pub struct FnInfo {
    pub name: String,
    pub params: Vec<LocalIdx>,
    pub ret: Ty,
    pub locals: Vec<LocalInfo>,
    pub param_modes: Vec<Mode>,
    pub span: Span,
    /// The body (still AST-shaped; interpreter walks it).
    pub body: ir_parser::Block,
}

/// A resolved, typed program.
#[derive(Debug, Clone)]
pub struct Program {
    pub funcs: Vec<FnInfo>,
    /// Top-level locals and their types.
    pub globals: Vec<LocalInfo>,
    /// The top-level chunk body.
    pub main: ir_parser::Block,
    /// namespace "classes": Account -> { new: FuncId, deposit: FuncId }
    pub namespaces: BTreeMap<String, BTreeMap<String, FuncId>>,
    /// `Account:deposit` methods registered by `function A:b()`
    pub enum_types: BTreeMap<String, Vec<String>>, // type name -> variant names (Phase 2)
    pub diags: Vec<ir_diag::Diagnostic>,
}

/// Operand for a resolved expression use — produced by the resolver so
/// the interpreter and move-checker agree on what each name means.
#[derive(Debug, Clone, PartialEq)]
pub enum Res {
    Global(LocalIdx),
    Local(FuncId, LocalIdx),
    Builtin(Builtin),
    /// `Account.new` style namespace function.
    NsFunc(String, String),
    /// Standard-library function (`string.upper`, `math.sqrt`, ...).
    Std(StdFn),
    /// Unresolved (error already reported).
    Error,
}

/// Resolution table: spans of Var expressions to their meaning.
/// Keyed by [`ir_span::SpanKey`] (file + byte lo/hi of the name span)
/// — cheap, stable, and unique across the files a modular chunk
/// merges (same-range spans in different files are different nodes).
pub type ResTable = BTreeMap<ir_span::SpanKey, Res>;

/// Type table: same keying, expression span -> inferred type.
pub type TypeTable = BTreeMap<ir_span::SpanKey, Ty>;

/// The full analysis output for one program.
#[derive(Debug, Clone)]
pub struct Analysis {
    pub program: Program,
    pub resolutions: ResTable,
    pub types: TypeTable,
    /// Move diagnostics and other errors.
    pub diags: Vec<ir_diag::Diagnostic>,
}

/// Bin op type rules used by inference; also by the interpreter.
pub fn binop_result_ty(op: BinOp, lhs: &Ty, rhs: &Ty) -> Option<Ty> {
    use BinOp::*;
    use Ty::*;
    match op {
        Add | Sub | Mul | Mod | IntDiv => match (lhs, rhs) {
            (Int, Int) => Some(Int),
            (Float, Float) => Some(Float),
            (Unknown, _) | (_, Unknown) => Some(Unknown),
            _ => None,
        },
        Div => match (lhs, rhs) {
            // SPEC §8.1: `/` on two ints is integer division (Int);
            // any float makes the result a float.
            (Int, Int) => Some(Int),
            (Float, Float) => Some(Float),
            (Float, Int) | (Int, Float) => Some(Float),
            (Unknown, _) | (_, Unknown) => Some(Unknown),
            _ => None,
        },
        Pow => match (lhs, rhs) {
            (Int, Int) | (Float, Float) | (Float, Int) | (Int, Float) => Some(Float),
            (Unknown, _) | (_, Unknown) => Some(Unknown),
            _ => None,
        },
        Concat => match (lhs, rhs) {
            (Str, Str) => Some(Str),
            (Unknown, _) | (_, Unknown) => Some(Unknown),
            _ => None, // int/bool concat handled with tostring suggestion at check site
        },
        Eq | Ne => Some(Bool),
        Lt | Gt | Le | Ge => match (lhs, rhs) {
            (Int, Int) | (Float, Float) | (Str, Str) => Some(Bool),
            (Unknown, _) | (_, Unknown) => Some(Bool),
            _ => None,
        },
        And => Ty::unify(lhs, rhs),
        Or => match (lhs, rhs) {
            // F1 or-fallback (SPEC §2.5): `x or default` types as T
            // when x is `T?` — the fallback §2.5's own IR0420 help
            // text names. The tiers already value-select (truthy lhs
            // wins, else rhs; uniform tagged reprs on every tier), so
            // only the typing lagged: plain unify answers `T?`, which
            // re-fed IR0420 at the very next use. (T?, T) -> T here;
            // (T?, T?) keeps T? through the unify arm so `x or y or 0`
            // composes to T. Unknowns route to unify (eq_kind is
            // Unknown-tolerant; an unknown-bearing fallback must not
            // lose its Opt); bool-only `or` never enters this arm.
            (Opt(a), b)
                if !matches!(&**a, Unknown)
                    && !matches!(b, Unknown)
                    && Ty::eq_kind(&**a, b) =>
            {
                Some((**a).clone())
            }
            _ => Ty::unify(lhs, rhs),
        },
    }
}

pub fn unop_result_ty(op: UnOp, operand: &Ty) -> Option<Ty> {
    use Ty::*;
    match op {
        UnOp::Neg => match operand {
            Int => Some(Int),
            Float => Some(Float),
            Unknown => Some(Unknown),
            _ => None,
        },
        UnOp::Not => Some(Bool),
        UnOp::Len => match operand {
            Str | Array(_) => Some(Int),
            Unknown => Some(Unknown),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use crate::analyze;
    use super::*;
    use ir_diag::code;
    use ir_lexer::tokenize;
    use ir_parser::parse;
    use ir_span::SourceMap;

    fn run(src: &str) -> (crate::Analysis, Vec<ir_diag::Diagnostic>) {
        let mut sm = SourceMap::new();
        let fid = sm.load("main.ir", src);
        let (toks, _) = tokenize(fid, src);
        let (chunk, _) = parse(toks);
        let a = analyze(&chunk, fid);
        let mut diags = a.diags.clone();
        diags.extend(a.program.diags.clone());
        (a, diags)
    }

    fn codes(d: &[ir_diag::Diagnostic]) -> Vec<&'static str> {
        d.iter().map(|x| x.code).collect()
    }

    #[test]
    fn golden_example_infers() {
        let src = "function make_account(owner)\n    return { owner = owner, balance = 0 }\nend\nfunction deposit(acct, amount)\n    acct.balance = acct.balance + amount\nend\nlocal a = make_account(\"Ada\")\ndeposit(a, 50)\nprint(a.balance)\n";
        let (a, d) = run(src);
        assert!(d.is_empty(), "unexpected: {d:#?}");
        // find `local a` global by name
        let la = a.program.globals.iter().find(|g| g.name == "a").expect("a");
        match &la.ty {
            Ty::Record(f) => {
                assert_eq!(f.get("owner"), Some(&Ty::Str));
                assert_eq!(f.get("balance"), Some(&Ty::Int));
            }
            t => panic!("a should be a record, got {}", t.show()),
        }
    }

    #[test]
    fn modes_inferred() {
        let src = "function deposit(acct, amount)\n    acct.balance = acct.balance + amount\nend\nfunction greet(name)\n    return \"hi \" .. name\nend";
        let (a, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
        let dep = a.program.funcs.iter().find(|f| f.name == "deposit").unwrap();
        assert_eq!(dep.param_modes, vec![Mode::Mutate, Mode::Read]);
        let gr = a.program.funcs.iter().find(|f| f.name == "greet").unwrap();
        assert_eq!(gr.param_modes, vec![Mode::Read]);
    }

    #[test]
    fn use_after_move() {
        let src = "local a = { 1, 2, 3 }\nlocal b = a\nprint(a[1])\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::USE_AFTER_MOVE), "{d:#?}");
    }

    #[test]
    fn or_fallback_typing() {
        // F1 (SPEC §2.5): the Or arm — `x or default` types as T.
        let o = |l: Ty, r: Ty| binop_result_ty(BinOp::Or, &l, &r);
        let iq = Ty::Opt(Box::new(Ty::Int));
        let sq = Ty::Opt(Box::new(Ty::Str));
        // T? or T -> T
        assert_eq!(o(iq.clone(), Ty::Int), Some(Ty::Int));
        assert_eq!(o(sq.clone(), Ty::Str), Some(Ty::Str));
        // chains compose: T? or T? -> T?, then or T -> T
        assert_eq!(o(iq.clone(), iq.clone()), Some(iq.clone()));
        let chained = o(o(iq.clone(), iq.clone()).unwrap(), Ty::Int);
        assert_eq!(chained, Some(Ty::Int));
        // pre-F1 shapes keep unify's answers (bool-or, same-kind or)
        assert_eq!(o(Ty::Bool, Ty::Bool), Some(Ty::Bool));
        assert_eq!(o(Ty::Int, Ty::Int), Some(Ty::Int));
        assert_eq!(o(Ty::Str, Ty::Str), Some(Ty::Str));
        // mismatched fallback and Unknown routing: unchanged by F1
        assert_eq!(o(iq.clone(), Ty::Float), None);
        assert_eq!(o(iq.clone(), Ty::Unknown), Some(iq.clone()));
        assert_eq!(
            o(Ty::Opt(Box::new(Ty::Unknown)), Ty::Int),
            Some(Ty::Opt(Box::new(Ty::Unknown)))
        );
    }

    #[test]
    fn copy_avoids_move() {
        let src = "local a = { 1, 2, 3 }\nlocal b = copy(a)\nprint(a[1])\n";
        let (_, d) = run(src);
        assert!(!codes(&d).contains(&code::USE_AFTER_MOVE), "{d:#?}");
    }

    #[test]
    fn move_via_call_arg() {
        // consume-mode param moves the argument
        let src = "local xs = { 1, 2 }\nfunction eat(v)\n    local storage = { inner = v }\n    return storage\nend\neat(xs)\nprint(xs[1])\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::USE_AFTER_MOVE), "{d:#?}");
    }

    #[test]
    fn unknown_field_suggests() {
        let src = "local a = { owner = \"Ada\", balance = 0 }\nprint(a.balnce)\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::UNKNOWN_FIELD), "{d:#?}");
        let d0 = d.iter().find(|x| x.code == code::UNKNOWN_FIELD).unwrap();
        assert!(d0.helps.iter().any(|h| h.contains("balance")), "{d0:#?}");
    }

    #[test]
    fn int_float_mix() {
        let (_, d) = run("local x = 1 + 1.5\n");
        assert!(codes(&d).contains(&code::INT_FLOAT_MIX), "{d:#?}");
    }

    #[test]
    fn undefined_variable_suggests() {
        let (_, d) = run("local score = 10\nprint(scroe)\n");
        assert!(codes(&d).contains(&code::UNDEFINED_VARIABLE), "{d:#?}");
        let d0 = d.iter().find(|x| x.code == code::UNDEFINED_VARIABLE).unwrap();
        assert!(d0.helps.iter().any(|h| h.contains("score")), "{d0:#?}");
    }

    #[test]
    fn wrong_arg_type() {
        let src = "function deposit(acct, amount)\n    acct.balance = acct.balance + amount\nend\nlocal a = { owner = \"x\", balance = 0 }\ndeposit(a, \"50\")\n";
        let (_, d) = run(src);
        // The mismatch surfaces either at the call site (WRONG_ARG_TYPE)
        // or at the parameter's use in the body (BAD_OPERATION), both
        // pointing at the string "50".
        assert!(
            codes(&d).contains(&code::WRONG_ARG_TYPE) || codes(&d).contains(&code::BAD_OPERATION),
            "{d:#?}"
        );
    }

    #[test]
    fn methods_resolve() {
        let src = "local Account = {}\nfunction Account.new(owner) return { owner = owner, balance = 0 } end\nfunction Account:deposit(amount) self.balance = self.balance + amount end\nlocal a = Account.new(\"Ada\")\na:deposit(50)\nprint(a:describe())\n";
        let (_, d) = run(src);
        // describe is not defined -> UNKNOWN_METHOD with suggestion `deposit`
        assert!(codes(&d).contains(&code::UNKNOWN_METHOD), "{d:#?}");
        let d0 = d.iter().find(|x| x.code == code::UNKNOWN_METHOD).unwrap();
        assert!(d0.helps.iter().any(|h| h.contains("deposit")), "{d0:#?}");
    }

    #[test]
    fn namespace_class_full() {
        let src = "local Account = {}\nfunction Account.new(owner) return { owner = owner, balance = 0 } end\nfunction Account:deposit(amount) self.balance = self.balance + amount end\nfunction Account:describe() return self.owner .. \" has \" .. tostring(self.balance) end\nlocal a = Account.new(\"Ada\")\na:deposit(50)\na:deposit(25)\nprint(a:describe())\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }

    #[test]
    fn index_ty() {
        let (a, _) = run("local xs = { 1, 2, 3 }\nlocal y = xs[1]\n");
        let y = a.program.globals.iter().find(|g| g.name == "y").unwrap();
        assert_eq!(y.ty, Ty::Opt(Box::new(Ty::Int)));
    }

    #[test]
    fn ipairs_infers_elem() {
        let (a, d) = run("local xs = { \"a\", \"b\" }\nfor i, v in ipairs(xs) do\n    print(v)\nend\n");
        assert!(d.is_empty(), "{d:#?}");
        // `v` is a function local of the chunk (cur_fn=None -> globals)
        let v = a.program.globals.iter().find(|g| g.name == "v");
        // (loop vars are in the chunk's global table for Phase 1; not asserted)
        let _ = v;
    }

    // ---- SPEC §2.5: nil-narrowing after an early-exit guard ----

    /// `if x == nil then return end` narrows x for the rest of the
    /// block: reaching past the guard means the condition was false.
    #[test]
    fn early_exit_return_narrows_nil() {
        let src = "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nprint(v + 1)\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }

    /// A trailing `return <value>` is a `Block::ret`, not a statement —
    /// it must narrow exactly like a bare `return`. (The call site is
    /// what pins the parameter to `int[]` in the final round.)
    #[test]
    fn early_exit_return_value_narrows_nil() {
        let src = "function first_or(xs: int[]): int\n    local v = xs[3]\n    if v == nil then\n        return -1\n    end\n    return v * 2\nend\nprint(first_or({ 1, 2 }))\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }

    /// `if x == nil then os.exit(n) end` narrows too: os.exit never
    /// returns (SPEC §13).
    #[test]
    fn early_exit_os_exit_narrows_nil() {
        let src = "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    os.exit(3)\nend\nprint(v + 1)\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }

    /// `break` and `continue` guards narrow the rest of the loop body.
    #[test]
    fn early_exit_break_continue_narrows_nil() {
        let src = "local xs = { 1, 2 }\nlocal i = 1\nwhile i <= 3 do\n    local v = xs[i]\n    if v == nil then\n        break\n    end\n    print(v + 1)\n    i += 1\nend\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
        let src = "local xs = { 1, 2 }\nlocal sum = 0\nfor j = 1, 4 do\n    local v = xs[j]\n    if v == nil then\n        continue\n    end\n    sum += v\nend\nprint(sum)\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }

    /// A guard that only *prints* (does not exit) narrows nothing:
    /// control falls through with x still nil-able.
    #[test]
    fn non_exiting_guard_does_not_narrow() {
        let src = "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    print(\"nil\")\nend\nprint(v + 1)\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::BAD_OPERATION), "{d:#?}");
    }

    /// Reassigning the narrowed variable invalidates the narrowing:
    /// the new value may be nil again.
    #[test]
    fn reassignment_invalidates_early_exit_narrowing() {
        let src = "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nv = xs[3]\nprint(v + 1)\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::BAD_OPERATION), "{d:#?}");
    }

    /// A second `local v` shadowing the narrowed global reuses the
    /// slot; its (possibly nil) value must not inherit the narrowing.
    #[test]
    fn shadowing_local_invalidates_early_exit_narrowing() {
        let src = "local xs = { 1, 2 }\nlocal v = xs[3]\nif v == nil then\n    return\nend\nlocal v = xs[2]\nprint(v + 1)\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::BAD_OPERATION), "{d:#?}");
    }

    /// A `local function` nested in a BLOCK (an if arm) is not hoisted,
    /// so the final analysis rounds' globals truncation drops its
    /// round-1 global row. The re-declare path used to fall back to
    /// `Global(globals.len())` — one past the end — and the call site's
    /// `globals[idx]` panicked (an ICE found by the slice-4c battery:
    /// `local-fn-in-arm-boundary`). It must re-declare a fresh global.
    #[test]
    fn arm_nested_local_function_redeclares_cleanly() {
        // clean: the call typechecks, no diagnostics, no panic
        let src = "local x: int? = nil\nif x ~= nil then\n    local function inner()\n        return 1\n    end\n    inner()\nend\n";
        let (a, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
        // the binding resolves to a valid global row (the fresh push)
        assert!(
            a.resolutions.values().all(|r| match r {
                Res::Global(i) => *i < a.program.globals.len(),
                _ => true,
            }),
            "a resolution points past the globals table: {:?}",
            a.resolutions
        );
        // the body sees an empty scope: the outer x is undefined there
        let src = "local x: int? = nil\nif x ~= nil then\n    local function inner()\n        return x + 1\n    end\n    inner()\nend\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::UNDEFINED_VARIABLE), "{d:#?}");
        // the same shape inside a FUNCTION body (the local path, which
        // always pushed a fresh row — must keep working)
        let src = "function f(x: int?)\n    if x ~= nil then\n        local function inner()\n            return 2\n        end\n        return inner()\n    end\n    return 0\nend\nprint(f(1))\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }

    // ---- SPEC §4: reassignment keeps the declared record shape ----

    /// Reassigning a record local to a record with different fields is
    /// a compile error (IR0306).
    #[test]
    fn record_shape_reassign_errors() {
        let src = "local p = { x = 1, y = 2 }\np = { a = 1, b = 2 }\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::WRONG_RECORD_SHAPE), "{d:#?}");
        // one field renamed
        let src = "local p = { x = 1, y = 2 }\np = { x = 1, z = 2 }\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::WRONG_RECORD_SHAPE), "{d:#?}");
        // a field's type changed
        let src = "local p = { x = 1, y = 2 }\np = { x = 1.5, y = 2 }\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::WRONG_RECORD_SHAPE), "{d:#?}");
        // an extra field
        let src = "local p = { x = 1, y = 2 }\np = { x = 1, y = 2, z = 3 }\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::WRONG_RECORD_SHAPE), "{d:#?}");
        // inside a function body too
        let src = "function f()\n    local p = { x = 1, y = 2 }\n    p = { a = 1, b = 2 }\nend\nf()\n";
        let (_, d) = run(src);
        assert!(codes(&d).contains(&code::WRONG_RECORD_SHAPE), "{d:#?}");
    }

    /// Same-shape reassignment stays legal (the common "update the
    /// record" pattern), including through function results.
    #[test]
    fn record_same_shape_reassign_is_fine() {
        let src = "local p = { x = 1, y = 2 }\np = { x = p.x + 1, y = p.y }\nprint(p.x)\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
        let src = "function mk(x: int)\n    return { x = x, y = 0 }\nend\nlocal p = mk(1)\np = mk(2)\nprint(p.x)\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }

    // ---- cross-function parameter isolation (the scopes[0] leak) ----

    /// A function's parameters are locals of THAT function: a later
    /// function must not see them (analyze_fn_body used to clone the
    /// accumulating `scopes[0]`, so each function saw every earlier
    /// function's parameters — shadowing same-named globals).
    #[test]
    fn later_function_does_not_see_earlier_params() {
        let src = "function f(a)\n    return 1\nend\nfunction g()\n    return a\nend\n";
        let (a, d) = run(src);
        assert!(
            codes(&d).contains(&code::UNDEFINED_VARIABLE),
            "g's `a` must be undefined: {d:#?}"
        );
        // and the resolution must not point into f
        assert!(
            a.resolutions.values().all(|r| !matches!(r, Res::Local(0, _))),
            "no row may resolve to f's local: {:?}",
            a.resolutions
        );
    }

    /// Same for the suggestion machinery: an undefined name in a later
    /// function must not suggest an earlier function's parameter.
    #[test]
    fn suggestions_ignore_earlier_function_params() {
        let src = "function f(a)\n    return 1\nend\nfunction g()\n    return zzy\nend\n";
        let (_, d) = run(src);
        let d0 = d.iter().find(|x| x.code == code::UNDEFINED_VARIABLE).unwrap();
        assert!(
            !d0.helps.iter().any(|h| h.contains("`a`")),
            "must not suggest f's parameter: {d0:#?}"
        );
    }

    /// Same-name parameters in different functions stay independent
    /// (the shadowing must not cross functions either way).
    #[test]
    fn same_name_params_in_different_functions_are_independent() {
        let src = "function f(x: int)\n    return x + 1\nend\nfunction g(x: string)\n    return x .. \"!\"\nend\nprint(f(1))\nprint(g(\"a\"))\n";
        let (a, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
        let g = a.program.funcs.iter().find(|f| f.name == "g").unwrap();
        assert_eq!(g.locals[0].ty, Ty::Str);
        let f = a.program.funcs.iter().find(|f| f.name == "f").unwrap();
        assert_eq!(f.locals[0].ty, Ty::Int);
    }

    /// Unknown-typed sides are skipped: recursion (Unknown return) and
    /// unannotated params must not false-positive.
    #[test]
    fn record_shape_check_skips_unknown() {
        let src = "function mk(x)\n    if x > 0 then\n        return { x = x, y = 0 }\n    end\n    return { x = 0, y = 0 }\nend\nlocal p = mk(1)\np = mk(2)\nprint(p.x)\n";
        let (_, d) = run(src);
        assert!(d.is_empty(), "{d:#?}");
    }
}
