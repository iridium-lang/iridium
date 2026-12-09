//! The standard library (SPEC §13): `string`, `math`, `table`
//! namespaces. One enum shared by the front end (resolution +
//! typing), both interpreters and the native code generator, so all
//! tiers agree on names, arities and semantics.
//!
//! Values are UTF-8 by code point (`#s` = code points; slicing is
//! checked and 1-based, like arrays).

use crate::Ty;

/// A standard-library function. Variant names read `Ns Name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdFn {
    // string
    StringLen,
    StringSub,
    StringUpper,
    StringLower,
    StringRep,
    StringFind,
    StringFormat,
    StringByte,
    StringChar,
    StringStarts,
    StringEnds,
    StringTrim,
    StringSplit,
    // Stage 0 bootstrap surface
    StringCodepoints,
    // math
    MathAbs,
    MathFloor,
    MathCeil,
    MathSqrt,
    MathMin,
    MathMax,
    MathPow,
    MathWrappingAdd,
    MathWrappingSub,
    MathWrappingMul,
    MathCheckedAdd,
    MathCheckedSub,
    MathCheckedMul,
    MathSin,
    MathCos,
    MathTan,
    MathRandom,
    MathRandomSeed,
    // table (arrays)
    TableInsert,
    TableRemove,
    TableSort,
    TableConcat,
    TableMap,
    TableFilter,
    TableContains,
    TableReverse,
    // io (Stage 0 bootstrap surface)
    IoReadFile,
    IoWriteFile,
    IoStderr,
    // os (Stage 0 bootstrap surface; host-provided — not in stdexec)
    OsArgs,
    OsExit,
    // os (Stage 5 bootstrap surface; process services, shared by
    // every host through stdexec — the driver pieces 5c/5e need)
    OsRun,
    OsGetenv,
    OsGetpid,
    OsRemove,
}

impl StdFn {
    /// Resolve `ns.name`. `ns` must be one of the std namespaces.
    pub fn from_parts(ns: &str, name: &str) -> Option<StdFn> {
        use StdFn::*;
        Some(match (ns, name) {
            ("string", "len") => StringLen,
            ("string", "sub") => StringSub,
            ("string", "upper") => StringUpper,
            ("string", "lower") => StringLower,
            ("string", "rep") => StringRep,
            ("string", "find") => StringFind,
            ("string", "format") => StringFormat,
            ("string", "byte") => StringByte,
            ("string", "char") => StringChar,
            ("string", "starts") => StringStarts,
            ("string", "ends") => StringEnds,
            ("string", "trim") => StringTrim,
            ("string", "split") => StringSplit,
            ("string", "codepoints") => StringCodepoints,
            ("math", "abs") => MathAbs,
            ("math", "floor") => MathFloor,
            ("math", "ceil") => MathCeil,
            ("math", "sqrt") => MathSqrt,
            ("math", "min") => MathMin,
            ("math", "max") => MathMax,
            ("math", "pow") => MathPow,
            ("math", "wrapping_add") => MathWrappingAdd,
            ("math", "wrapping_sub") => MathWrappingSub,
            ("math", "wrapping_mul") => MathWrappingMul,
            ("math", "checked_add") => MathCheckedAdd,
            ("math", "checked_sub") => MathCheckedSub,
            ("math", "checked_mul") => MathCheckedMul,
            ("math", "sin") => MathSin,
            ("math", "cos") => MathCos,
            ("math", "tan") => MathTan,
            ("math", "random") => MathRandom,
            ("math", "random_seed") => MathRandomSeed,
            ("table", "insert") => TableInsert,
            ("table", "remove") => TableRemove,
            ("table", "sort") => TableSort,
            ("table", "concat") => TableConcat,
            ("table", "map") => TableMap,
            ("table", "filter") => TableFilter,
            ("table", "contains") => TableContains,
            ("table", "reverse") => TableReverse,
            ("io", "read_file") => IoReadFile,
            ("io", "write_file") => IoWriteFile,
            ("io", "stderr") => IoStderr,
            ("os", "args") => OsArgs,
            ("os", "exit") => OsExit,
            ("os", "run") => OsRun,
            ("os", "getenv") => OsGetenv,
            ("os", "getpid") => OsGetpid,
            ("os", "remove") => OsRemove,
            _ => return None,
        })
    }

    /// The namespaces that carry std functions. A user local with
    /// one of these names shadows the namespace (locals win).
    pub const NAMESPACES: &'static [&'static str] = &["string", "math", "table", "io", "os"];

    /// Method-call sugar: `s.upper()` on a string receiver,
    /// `xs.insert(v)` on an array receiver.
    pub fn method_for(recv: &Ty, name: &str) -> Option<StdFn> {
        // unwrap one Opt layer: `s?.upper()` receivers keep the sugar
        let base = match recv {
            Ty::Opt(inner) => &**inner,
            t => t,
        };
        let ns = match base {
            Ty::Str => "string",
            Ty::Array(_) => "table",
            Ty::Int | Ty::Float => "math",
            _ => return None,
        };
        // on a receiver, `append` is the Lua-familiar spelling
        let name = match (ns, name) {
            ("table", "append") => "insert",
            _ => name,
        };
        StdFn::from_parts(ns, name)
    }

    pub fn ns(&self) -> &'static str {
        use StdFn::*;
        match self {
            StringLen | StringSub | StringUpper | StringLower | StringRep | StringFind
            | StringFormat | StringByte | StringChar | StringStarts | StringEnds | StringTrim
            | StringSplit | StringCodepoints => "string",
            MathAbs | MathFloor | MathCeil | MathSqrt | MathMin | MathMax | MathPow
            | MathWrappingAdd | MathWrappingSub | MathWrappingMul | MathCheckedAdd
            | MathCheckedSub | MathCheckedMul | MathSin | MathCos | MathTan | MathRandom
            | MathRandomSeed => "math",
            TableInsert | TableRemove | TableSort | TableConcat | TableMap | TableFilter
            | TableContains | TableReverse => "table",
            IoReadFile | IoWriteFile | IoStderr => "io",
            OsArgs | OsExit | OsRun | OsGetenv | OsGetpid | OsRemove => "os",
        }
    }

    pub fn name(&self) -> &'static str {
        use StdFn::*;
        match self {
            StringLen => "len",
            StringSub => "sub",
            StringUpper => "upper",
            StringLower => "lower",
            StringRep => "rep",
            StringFind => "find",
            StringFormat => "format",
            StringByte => "byte",
            StringChar => "char",
            StringStarts => "starts",
            StringEnds => "ends",
            StringTrim => "trim",
            StringSplit => "split",
            StringCodepoints => "codepoints",
            MathAbs => "abs",
            MathFloor => "floor",
            MathCeil => "ceil",
            MathSqrt => "sqrt",
            MathMin => "min",
            MathMax => "max",
            MathPow => "pow",
            MathWrappingAdd => "wrapping_add",
            MathWrappingSub => "wrapping_sub",
            MathWrappingMul => "wrapping_mul",
            MathCheckedAdd => "checked_add",
            MathCheckedSub => "checked_sub",
            MathCheckedMul => "checked_mul",
            MathSin => "sin",
            MathCos => "cos",
            MathTan => "tan",
            MathRandom => "random",
            MathRandomSeed => "random_seed",
            TableInsert => "insert",
            TableRemove => "remove",
            TableSort => "sort",
            TableConcat => "concat",
            TableMap => "map",
            TableFilter => "filter",
            TableContains => "contains",
            TableReverse => "reverse",
            IoReadFile => "read_file",
            IoWriteFile => "write_file",
            IoStderr => "stderr",
            OsArgs => "args",
            OsExit => "exit",
            OsRun => "run",
            OsGetenv => "getenv",
            OsGetpid => "getpid",
            OsRemove => "remove",
        }
    }

    /// Fully-qualified name (`string.upper`).
    pub fn full_name(&self) -> String {
        format!("{}.{}", self.ns(), self.name())
    }

    pub fn arity(&self) -> usize {
        use StdFn::*;
        match self {
            StringLen | StringUpper | StringLower | StringTrim | TableSort | TableReverse | StringCodepoints => 1,
            StringRep | StringFind | StringStarts | StringEnds | StringSplit | TableInsert
            | TableRemove | TableContains => 2,
            StringSub | StringByte | TableConcat => 3,
            TableMap | TableFilter => 2,
            IoReadFile => 1,
            IoWriteFile => 2,
            IoStderr => 1,
            OsArgs => 0,
            OsExit => 1,
            OsRun => 2,
            OsGetenv => 1,
            OsGetpid => 0,
            OsRemove => 1,
            StringFormat | StringChar => usize::MAX, // 1+ / 2+ variadic
            MathAbs | MathFloor | MathCeil | MathSqrt => 1,
            MathSin | MathCos | MathTan => 1,
            MathPow | MathWrappingAdd | MathWrappingSub | MathWrappingMul | MathCheckedAdd
            | MathCheckedSub | MathCheckedMul => 2,
            MathRandomSeed => 1,
            // variadic: min/max take 2+, random takes 1 or 2
            MathMin | MathMax | MathRandom => usize::MAX,
        }
    }

    /// Minimum number of arguments (variadic functions).
    pub fn min_arity(&self) -> usize {
        use StdFn::*;
        match self {
            StringFormat => 1,
            StringChar => 1,
            StringByte => 1,
            StringSub => 2,
            MathMin | MathMax => 2,
            MathRandom => 1,
            TableConcat => 1,
            _ => self.arity(),
        }
    }

    /// Maximum accepted arguments; `usize::MAX` = variadic.
    pub fn max_arity(&self) -> usize {
        match self {
            StdFn::MathMin | StdFn::MathMax | StdFn::StringFormat | StdFn::StringChar
            | StdFn::StringByte => usize::MAX,
            StdFn::MathRandom => 2,
            _ => self.arity(),
        }
    }

    /// Parameter kinds for type checking. `Any` accepts all types.
    pub fn params(&self) -> &'static [Param] {
        use Param::*;
        use StdFn::*;
        match self {
            StringLen => &[Str],
            StringSub => &[Str, Int, OptInt],
            StringUpper | StringLower | StringTrim => &[Str],
            StringRep => &[Str, Int],
            StringFind => &[Str, Str],
            StringFormat => &[Str],
            StringByte => &[Str, Int, OptInt],
            StringChar => &[Int],
            StringStarts | StringEnds => &[Str, Str],
            StringSplit => &[Str, Str],
            StringCodepoints => &[Str],
            MathAbs | MathFloor | MathCeil | MathSqrt => &[Num],
            MathPow | MathWrappingAdd | MathWrappingSub | MathWrappingMul | MathCheckedAdd
            | MathCheckedSub | MathCheckedMul | MathSin | MathCos | MathTan => &[Num, Num],
            MathMin | MathMax => &[Num, Num],
            MathRandom => &[Int, Int],
            MathRandomSeed => &[Int],
            TableInsert => &[Arr, Any],
            TableRemove => &[Arr, Int],
            TableSort | TableReverse => &[Arr],
            TableConcat => &[Arr, Any, Any],
            TableMap => &[Arr, Any],
            TableFilter => &[Arr, Any],
            TableContains => &[Arr, Any],
            IoReadFile => &[Str],
            IoWriteFile => &[Str, Str],
            IoStderr => &[Str],
            OsArgs => &[],
            OsExit => &[Int],
            // the argv array — never a shell string; elements are
            // runtime-checked to be strings (the declared shape can
            // only say "array")
            OsRun => &[Str, Arr],
            OsGetenv => &[Str],
            OsGetpid => &[],
            OsRemove => &[Str],
        }
    }

    /// Return type. Higher-order results (`map`, `split`, `filter`)
    /// depend on argument element types — callers refine them.
    pub fn ret_ty(&self) -> Ty {
        use StdFn::*;
        match self {
            StringLen | StringByte | StringFind => Ty::Int,
            StringSub | StringUpper | StringLower | StringRep | StringFormat | StringChar
            | StringTrim => Ty::Str,
            StringStarts | StringEnds => Ty::Bool,
            StringSplit => Ty::Array(Box::new(Ty::Str)),
            // Unicode code points (one int each), computed once
            StringCodepoints => Ty::Array(Box::new(Ty::Int)),
            MathAbs | MathFloor | MathCeil | MathSqrt | MathPow | MathMin | MathMax | MathSin
            | MathCos | MathTan => Ty::Float,
            MathWrappingAdd | MathWrappingSub | MathWrappingMul => Ty::Int,
            MathRandomSeed => Ty::Nil,
            MathCheckedAdd | MathCheckedSub | MathCheckedMul => {
                Ty::Opt(Box::new(Ty::Int))
            }
            MathRandom => Ty::Int,
            TableInsert | TableRemove | TableSort => Ty::Nil,
            TableConcat => Ty::Str,
            TableMap | TableFilter => Ty::Array(Box::new(Ty::Unknown)),
            TableContains => Ty::Bool,
            TableReverse => Ty::Nil,
            // nil on any error (missing, permission, not UTF-8, ...)
            IoReadFile => Ty::Opt(Box::new(Ty::Str)),
            // true on success; false on any error (values, not panics)
            IoWriteFile => Ty::Bool,
            IoStderr => Ty::Nil,
            // program arguments: `ir run f.ir -- a b` / native argv[1..]
            OsArgs => Ty::Array(Box::new(Ty::Str)),
            // never returns (typed nil so callers need no special case)
            OsExit => Ty::Nil,
            // the child's exit code (int) — 128+signal on signal
            // deaths, nil when the child could not be spawned
            OsRun => Ty::Opt(Box::new(Ty::Int)),
            // the variable's value, nil when unset (or not UTF-8)
            OsGetenv => Ty::Opt(Box::new(Ty::Str)),
            OsGetpid => Ty::Int,
            // unlink succeeded (io.write_file's errors-as-values style)
            OsRemove => Ty::Bool,
        }
    }

    /// `math.pi` / `math.e` — the only namespace constants.
    pub const VALUE: &'static [(&'static str, f64)] = &[("pi", std::f64::consts::PI), ("e", std::f64::consts::E)];
}

/// Parameter shape for stdlib signature checking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Param {
    Str,
    Int,
    /// int or nil (optional argument slot)
    OptInt,
    /// int or float
    Num,
    /// any array
    Arr,
    /// anything (function values for map/filter, elements, ...)
    Any,
}

impl Param {
    pub fn accepts(&self, t: &Ty) -> bool {
        match self {
            Param::Str => matches!(t, Ty::Str | Ty::Unknown),
            Param::Int => matches!(t, Ty::Int | Ty::Unknown),
            Param::OptInt => matches!(t, Ty::Int | Ty::Nil | Ty::Opt(_) | Ty::Unknown),
            Param::Num => matches!(
                t,
                Ty::Int | Ty::Float | Ty::Unknown
            ),
            Param::Arr => matches!(t, Ty::Array(_) | Ty::Unknown),
            Param::Any => true,
        }
    }

    pub fn show(&self) -> &'static str {
        match self {
            Param::Str => "string",
            Param::Int => "int",
            Param::OptInt => "int?",
            Param::Num => "number",
            Param::Arr => "array",
            Param::Any => "any",
        }
    }
}

impl StdFn {
    /// Stable discriminant shared with the native runtime
    /// (`irrt_std`). The order is fixed by this function; ir-rt must
    /// build the same table (a unit test in ir-rt pins it).
    pub fn discriminant(self) -> i32 {
        ALL.iter().position(|&f| f == self).map(|i| i as i32).unwrap_or(-1)
    }

    /// Reverse of [`StdFn::discriminant`].
    pub fn from_discriminant(d: i32) -> Option<StdFn> {
        ALL.get(d as usize).copied()
    }
}

/// Every std function, in a fixed order (the discriminant order).
pub const ALL: &[StdFn] = &[
    StdFn::StringLen, StdFn::StringSub, StdFn::StringUpper, StdFn::StringLower,
    StdFn::StringRep, StdFn::StringFind, StdFn::StringFormat, StdFn::StringByte,
    StdFn::StringChar, StdFn::StringStarts, StdFn::StringEnds, StdFn::StringTrim,
    StdFn::StringSplit,
    StdFn::StringCodepoints,
    StdFn::MathAbs, StdFn::MathFloor, StdFn::MathCeil, StdFn::MathSqrt,
    StdFn::MathMin, StdFn::MathMax, StdFn::MathPow,
    StdFn::MathWrappingAdd, StdFn::MathWrappingSub, StdFn::MathWrappingMul,
    StdFn::MathCheckedAdd, StdFn::MathCheckedSub, StdFn::MathCheckedMul,
    StdFn::MathSin, StdFn::MathCos, StdFn::MathTan,
    StdFn::MathRandom, StdFn::MathRandomSeed,
    StdFn::TableInsert, StdFn::TableRemove, StdFn::TableSort,
    StdFn::TableConcat, StdFn::TableMap, StdFn::TableFilter,
    StdFn::TableContains, StdFn::TableReverse,
    StdFn::IoReadFile,
    StdFn::IoWriteFile,
    StdFn::IoStderr,
    StdFn::OsArgs,
    StdFn::OsExit,
    StdFn::OsRun,
    StdFn::OsGetenv,
    StdFn::OsGetpid,
    StdFn::OsRemove,
];
