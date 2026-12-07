//! The native side of the standard library: `irrt_std` is a single
//! C-ABI entry point that dispatches on the `StdFn` discriminant
//! (the fixed table in `ir_hir::stdfn::ALL`). Semantics are shared
//! with the interpreters through `ir_hir::stdexec` — this module is
//! only the `Val`/refcount adapter.


use ir_hir::stdexec::{self, StdHost};
use ir_hir::StdFn;

use crate::{
    array_len, array_push, show, str_new, str_ref, val_clone, Val, TAG_ARRAY, TAG_FLOAT,
    TAG_INT, TAG_STR,
};



/// Adapt `Val` (tagged, refcounted heap objects) to `StdHost`.
pub struct RtHost;

impl StdHost for RtHost {
    type Val = Val;

    fn as_int(&self, v: &Val) -> Option<i64> {
        if v.tag == TAG_INT {
            Some(v.payload as i64)
        } else {
            None
        }
    }

    fn as_float(&self, v: &Val) -> Option<f64> {
        if v.tag == TAG_FLOAT {
            Some(f64::from_bits(v.payload))
        } else {
            None
        }
    }

    fn as_str(&self, v: &Val) -> Option<String> {
        if v.tag == TAG_STR {
            Some(str_ref(v.str_ptr()).to_string())
        } else {
            None
        }
    }

    fn as_array(&self, v: &Val) -> Option<Vec<Val>> {
        if v.tag == TAG_ARRAY {
            let a = v.payload as *mut crate::IrArray;
            let items = unsafe { (*a).body.vec.clone() };
            Some(items)
        } else {
            None
        }
    }

    fn array_len(&self, v: &Val) -> Option<i64> {
        if v.tag == TAG_ARRAY {
            let a = v.payload as *mut crate::IrArray;
            Some(array_len(a) as i64)
        } else {
            None
        }
    }

    fn array_push(&self, v: &Val, elem: Val) -> Result<(), String> {
        if v.tag == TAG_ARRAY {
            let a = v.payload as *mut crate::IrArray;
            array_push(a, val_clone(&elem));
            Ok(())
        } else {
            Err("not an array".to_string())
        }
    }

    fn array_remove(&self, v: &Val, i: i64) -> Result<Val, String> {
        if v.tag != TAG_ARRAY {
            return Err("not an array".to_string());
        }
        let a = v.payload as *mut crate::IrArray;
        let n = array_len(a) as i64;
        if !(1..=n).contains(&i) {
            return Err(format!(
                "index {i} is out of range (this array has {n} element(s))"
            ));
        }
        let old = crate::array_remove(a, (i - 1) as usize);
        Ok(old)
    }

    fn array_sort(&self, v: &Val) -> Result<(), String> {
        if v.tag != TAG_ARRAY {
            return Err("not an array".to_string());
        }
        let a = v.payload as *mut crate::IrArray;
        let mut xs = unsafe { (*a).body.vec.clone() };
        // stable insertion sort through the shared order
        for i in 1..xs.len() {
            let mut j = i;
            while j > 0
                && stdexec::std_cmp_vals(&RtHost, &xs[j - 1], &xs[j])?
                    == std::cmp::Ordering::Greater
            {
                xs.swap(j - 1, j);
                j -= 1;
            }
        }
        unsafe {
            (*a).body.vec = xs;
        }
        Ok(())
    }

    fn array_reverse(&self, v: &Val) -> Result<(), String> {
        if v.tag != TAG_ARRAY {
            return Err("not an array".to_string());
        }
        let a = v.payload as *mut crate::IrArray;
        unsafe {
            (*a).body.vec.reverse();
        }
        Ok(())
    }

    fn mk_int(&self, i: i64) -> Val {
        Val::int(i)
    }

    fn mk_float(&self, f: f64) -> Val {
        Val::float(f)
    }

    fn mk_str(&self, s: String) -> Val {
        let p = str_new(&s);
        Val {
            tag: TAG_STR,
            pad: [0; 7],
            payload: p as u64,
        }
    }

    fn mk_bool(&self, b: bool) -> Val {
        Val::bool_(b)
    }

    fn mk_nil(&self) -> Val {
        Val::nil()
    }

    fn mk_opt_int(&self, o: Option<i64>) -> Val {
        match o {
            Some(i) => Val::int(i),
            None => Val::nil(),
        }
    }

    fn mk_array(&self, items: Vec<Val>) -> Val {
        // build an IrArray holding clones (each +1 ref)
        let cloned: Vec<Val> = items.iter().map(val_clone).collect();
        let a = crate::array_from_vec(cloned);
        Val {
            tag: TAG_ARRAY,
            pad: [0; 7],
            payload: a as u64,
        }
    }

    fn show(&self, v: &Val) -> String {
        show(v)
    }

    fn val_eq(&self, a: &Val, b: &Val) -> bool {
        crate::val_deep_eq(a, b)
    }
}

/// One std call: `irrt_std(fn_discriminant, argv, argc, out, site)`.
/// argv values are borrowed; `out` receives the result (caller owns
/// any refs it carries). A failing call reports the runtime error and
/// exits, exactly like the interpreted tiers' panic path.
#[no_mangle]
pub extern "C" fn irrt_std(
    f: i32,
    argv: *const Val,
    argc: i64,
    out: *mut Val,
    site: u32,
) {
    let Some(f) = StdFn::from_discriminant(f) else {
        crate::rt_bad_op_panic("unknown std function", site);
    };
    let args: Vec<Val> = if argv.is_null() || argc <= 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc as usize).to_vec() }
    };
    // table.map/filter (Phase 8): call back into compiled user
    // functions through the codegen-generated `irr_dispatch`
    // trampoline — element-at-a-time, same as the interpreters.
    if matches!(f, StdFn::TableMap | StdFn::TableFilter) {
        let v = rt_hof(f, &args, site);
        unsafe { *out = v };
        return;
    }
    // os.args (Stage 0): the program arguments of the running
    // executable — argv[1..]; argv[0] (the program name) is excluded,
    // matching `ir run f.ir -- a b` on the interpreter tiers.
    if matches!(f, StdFn::OsArgs) {
        let items: Vec<Val> = std::env::args()
            .skip(1)
            .map(|a| RtHost.mk_str(a))
            .collect();
        // array_from_vec takes ownership of the fresh (refs=1) string
        // Vals — no extra clones, so nothing leaks
        let arr = crate::array_from_vec(items);
        unsafe {
            *out = Val {
                tag: crate::TAG_ARRAY,
                pad: [0; 7],
                payload: arr as u64,
            };
        }
        return;
    }
    // os.exit (Stage 0): never returns. Flush stdout (print output),
    // then terminate immediately. Leak tracking does NOT run — an
    // explicit exit is not a leak (documented SPEC §13 os).
    if matches!(f, StdFn::OsExit) {
        let code = match args.first() {
            Some(v) if v.tag == crate::TAG_INT => v.as_int() as i32,
            _ => {
                crate::rt_std_panic(
                    &f.full_name(),
                    "the exit code must be an int",
                    site,
                );
            }
        };
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::process::exit(code);
    }
    // The indexed string ops take a native fast path through the
    // string's code-point index (ir-rt's IrCpIndex): the generic
    // path goes through StdHost::as_str, which CLONES the whole
    // string, and stdexec's slice/byte re-decode it on top — a
    // per-call cost proportional to the WHOLE string. The
    // self-hosted lexer slices every token out of its source, so
    // that was quadratic. Semantics below mirror stdexec exactly
    // (the three-tier differential pins them byte for byte):
    // clamping, the arg-3 empty-string convention, and the error
    // text all match call_std's arms.
    if let Some(v) = string_fast_path(f, &args) {
        match v {
            Ok(v) => unsafe {
                *out = v;
            },
            Err(msg) => {
                crate::rt_std_panic(&f.full_name(), &msg, site);
            }
        }
        return;
    }
    match stdexec::call_std(&RtHost, f, &args) {
        Ok(v) => unsafe {
            *out = v;
        },
        Err(msg) => {
            crate::rt_std_panic(&f.full_name(), &msg, site);
        }
    }
}

/// Native fast paths for the indexed string ops (see irrt_std).
/// `None` = not one of the four, or an argument shape the fast
/// path does not recognize — the caller falls through to the
/// generic path, which owns every error message, so the two paths
/// can never disagree on diagnostics.
fn string_fast_path(f: StdFn, args: &[Val]) -> Option<Result<Val, String>> {
    use crate::{array_from_vec, ensure_cpidx, str_new, Val, TAG_INT, TAG_STR};
    use ir_hir::stdfn::StdFn::*;
    let str_arg = |i: usize| -> Option<*mut crate::IrStr> {
        let v = args.get(i)?;
        if v.tag == TAG_STR {
            Some(v.str_ptr())
        } else {
            None
        }
    };
    let int_arg = |i: usize| -> Option<i64> {
        let v = args.get(i)?;
        if v.tag == TAG_INT {
            Some(v.as_int())
        } else {
            None
        }
    };
    match f {
        StringLen => {
            let p = str_arg(0)?;
            let idx = unsafe { &*ensure_cpidx(p) };
            Some(Ok(Val::int(idx.n as i64)))
        }
        StringCodepoints => {
            let p = str_arg(0)?;
            let text = crate::str_ref(p);
            let items: Vec<Val> =
                text.chars().map(|c| Val::int(c as u32 as i64)).collect();
            let arr = array_from_vec(items);
            Some(Ok(Val {
                tag: crate::TAG_ARRAY,
                pad: [0; 7],
                payload: arr as u64,
            }))
        }
        StringSub => {
            let p = str_arg(0)?;
            let from = int_arg(1)?;
            // arg 3: absent or the empty string means "to the end";
            // any other non-int shape falls back to the generic path
            // (its error)
            let to: Option<i64> = match args.get(2) {
                None => None,
                Some(v) if v.tag == TAG_INT => Some(v.as_int()),
                Some(v) => {
                    if v.tag == TAG_STR && crate::str_ref(v.str_ptr()).is_empty() {
                        None
                    } else {
                        return None;
                    }
                }
            };
            let idx = unsafe { &*ensure_cpidx(p) };
            let n = idx.n as i64;
            let from = from.clamp(1, n + 1);
            let to = to.unwrap_or(n).clamp(from - 1, n);
            if from > to {
                return Some(Ok(Val::from_str_ptr(str_new(""))));
            }
            let lo = idx.offs[(from - 1) as usize] as usize;
            let hi = idx.offs[to as usize] as usize;
            let text = crate::str_ref(p);
            Some(Ok(Val::from_str_ptr(str_new(&text[lo..hi]))))
        }
        StringByte => {
            let p = str_arg(0)?;
            let i = int_arg(1)?;
            let idx = unsafe { &*ensure_cpidx(p) };
            let n = idx.n as i64;
            if i < 1 || i > n {
                return Some(Err(format!(
                    "index {i} is out of range (this string has {n} character(s))"
                )));
            }
            let lo = idx.offs[(i - 1) as usize] as usize;
            let hi = idx.offs[i as usize] as usize;
            let text = crate::str_ref(p);
            let cp = text[lo..hi].chars().next().unwrap_or('\0') as u32;
            Some(Ok(Val::int(cp as i64)))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// table.map/filter (Phase 8): call back into compiled user functions
// ---------------------------------------------------------------------------

extern "C" {
    /// Codegen-generated trampoline: call user fn `fid` with the
    /// (argc, argv, ret) pointer ABI.
    fn irr_dispatch(fid: i64, argc: i32, argv: *const Val, ret: *mut Val);
}

fn rt_hof(f: StdFn, args: &[Val], site: u32) -> Val {
    use crate::{val_clone, val_drop};
    let name = f.full_name();
    let bad = |msg: String| -> ! {
        crate::rt_std_panic(&name, &msg, site);
    };
    let arr = match args.first() {
        Some(v) if v.tag == crate::TAG_ARRAY => v.payload as *mut crate::IrArray,
        _ => bad("the first argument must be an array".into()),
    };
    let fid = match args.get(1) {
        Some(v) if v.tag == crate::TAG_FUNC => v.payload as i64,
        _ => bad("the second argument must be a function".into()),
    };
    let n = crate::array_len(arr);
    let mut out: Vec<Val> = Vec::new();
    for i in 0..n {
        let elem = crate::array_get(arr, i);
        // argv owns a ref (call semantics); elem is borrowed from arr
        let mut argv = [val_clone(&elem)];
        let mut ret = crate::Val::nil();
        unsafe { irr_dispatch(fid, 1, argv.as_ptr(), &mut ret) };
        if matches!(f, StdFn::TableFilter) {
            let keep = val_clone(&elem);
            if ret.truthy() {
                out.push(keep);
            } else {
                val_drop(&keep);
            }
        } else {
            out.push(ret); // ret owns the returned ref
        }
        val_drop(&mut argv[0]);
    }
    // hand the result to the caller through irrt_std's out slot: the
    // trampoline has already returned; rebuild via the host's mk_array
    // semantics (each out element +1)
    let cloned: Vec<Val> = out.iter().map(val_clone).collect();
    let a = crate::array_from_vec(cloned);
    for v in out {
        val_drop(&v);
    }
    Val {
        tag: crate::TAG_ARRAY,
        pad: [0; 7],
        payload: a as u64,
    }
}
