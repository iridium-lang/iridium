//! ir-rt: the Iridium native runtime (Phase 5).
//!
//! Compiled programs link this crate (`libir_rt.a`). It provides:
//!
//! - [`Val`] — the 16-byte tagged value model (MEMORY_MODEL §5.1).
//!   Arrays/records/strings are reference-counted; refcount == 0 →
//!   free. The interpreter's `Rc` semantics map 1:1 (clone = retain,
//!   drop = release).
//! - The **checked operation set**: every operator, index, field and
//!   call builtin with the exact semantics of `ir-mir`'s interpreter
//!   (same panics, same messages, same `show()` formatting). A
//!   differential test enforces byte-identical behavior.
//! - The **panic machinery**: a failing runtime check builds an
//!   `ir_diag::Diagnostic` from the embedded site table (see
//!   [`sites`]), renders it rustc-style to stderr, and exits 101.
//! - The **leak registry** (debug profile): every allocation records
//!   its site; at exit, live allocations are reported as IR0620
//!   (MEMORY_MODEL §6).
//!
//! Panics here never print bare text: the same renderer the compiler
//! uses renders the source line with labels, so a compiled binary
//! reports an out-of-range access exactly like `ir run` does.

use ir_diag::{code, ColorMode, Diagnostic};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::c_void;

pub mod sites;
pub mod rtstd;
pub use rtstd::irrt_std;

pub const EXIT_PANIC: i32 = 101;

/// A slot poisoned by a move: the value was moved out; any use is
/// IR0382. The payload is the site id of the move.
pub const TAG_MOVED: u8 = 7;

// ---------------------------------------------------------------------------
// Val
// ---------------------------------------------------------------------------

/// A runtime value: 8-byte tag + 8-byte payload. The payload is an
/// i64 (unboxed int), the bits of an f64, a bool byte, or a pointer
/// to a refcounted heap object (string/array/record).
///
/// The native backend keeps statically-typed int/float/bool locals in
/// raw registers and only materializes `Val`s at boundaries (boxed
/// slots, calls, containers); see `ir-codegen`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct Val {
    pub tag: u8,
    pub pad: [u8; 7],
    pub payload: u64,
}

pub const TAG_NIL: u8 = 0;
pub const TAG_BOOL: u8 = 1;
pub const TAG_INT: u8 = 2;
pub const TAG_FLOAT: u8 = 3;
pub const TAG_STR: u8 = 4;
pub const TAG_ARRAY: u8 = 5;
pub const TAG_RECORD: u8 = 6;
/// A function value (Phase 8): payload is the fid. Refcount-free,
/// printed as `function`, called by dispatching to `irrf_<fid>`.
pub const TAG_FUNC: u8 = 8;

#[repr(C)]
pub struct RcHeader {
    pub refs: usize,
    /// Leak-registry key (site id of the allocation), when tracking.
    pub site: u32,
    /// Array: element count at creation (for IR0603 notes). Record:
    /// field count.
    pub len0: u32,
}

#[repr(C)]
pub struct IrStr {
    pub hdr: RcHeader,
    pub len: usize,
    /// Lazily-built code-point index (null until the first indexed
    /// op). .ir programs are single-threaded, so the lazy build
    /// needs no synchronization. Shared refcounted strings share the
    /// index; it is freed with the string.
    pub cpidx: *mut IrCpIndex,
    pub bytes: [u8; 0],
}

/// The code-point index of one string: `n` code points and the byte
/// offset of each code-point start, `offs[0..=n]` (`offs[n] ==
/// len`). Built once per string on the first indexed operation —
/// `#s`, `s[i]`, `string.sub`, `string.byte`, `string.codepoints` —
/// which makes every one of them O(1) lookups instead of a full
/// UTF-8 re-decode (the old behavior re-collected the whole string
/// per call: quadratic on per-token slicing, e.g. the self-hosted
/// lexer on its own source).
pub struct IrCpIndex {
    pub n: u32,
    pub offs: Box<[u32]>,
}

/// Build `p`'s code-point index if it does not exist yet. Returns
/// the shared index.
pub fn ensure_cpidx(p: *mut IrStr) -> *const IrCpIndex {
    unsafe {
        if (*p).cpidx.is_null() {
            let text = str_ref(p);
            let mut offs = Vec::with_capacity(text.chars().count() + 1);
            for (i, _) in text.char_indices() {
                offs.push(i as u32);
            }
            offs.push(text.len() as u32);
            let n = (offs.len() - 1) as u32;
            (*p).cpidx = Box::into_raw(Box::new(IrCpIndex { n, offs: offs.into_boxed_slice() }));
        }
        (*p).cpidx
    }
}

/// Free a string's index (ref_dec, when the last ref drops).
fn cpidx_free(p: *mut IrStr) {
    unsafe {
        if !(*p).cpidx.is_null() {
            drop(Box::from_raw((*p).cpidx));
            (*p).cpidx = std::ptr::null_mut();
        }
    }
}

/// Arrays and records are Rust `Box`es with an RcHeader prefix; the
/// C-visible names keep the object-file ABI stable.
#[repr(C)]
pub struct IrArray {
    pub hdr: RcHeader,
    pub body: ArrayBody,
}

#[repr(C)]
pub struct ArrayBody {
    pub len: usize,
    pub cap: usize,
    pub vec: Vec<Val>,
}

#[repr(C)]
pub struct IrRecord {
    pub hdr: RcHeader,
    pub body: RecordBody,
}

#[repr(C)]
pub struct RecordBody {
    pub len: usize,
    pub cap: usize,
    /// key: interned *mut IrStr as usize — BTreeMap ordering matches
    /// the interpreter's BTreeMap<String, _> iteration order for show().
    pub map: BTreeMap<usize, Val>,
}

/// One `(key, value)` pair passed to `irrt_record_new` (24 bytes,
/// stable layout for the generated code).
#[repr(C)]
pub struct RecPair {
    /// interned key pointer (from `IRR_KEYS[i]`)
    pub key: u64,
    pub val: Val,
}

impl Val {
    pub fn nil() -> Val {
        Val { tag: TAG_NIL, pad: [0; 7], payload: 0 }
    }
    pub fn bool_(b: bool) -> Val {
        Val { tag: TAG_BOOL, pad: [0; 7], payload: b as u64 }
    }
    pub fn int(i: i64) -> Val {
        Val { tag: TAG_INT, pad: [0; 7], payload: i as u64 }
    }
    pub fn float(f: f64) -> Val {
        Val { tag: TAG_FLOAT, pad: [0; 7], payload: f.to_bits() }
    }
    pub fn from_str_ptr(p: *mut IrStr) -> Val {
        Val { tag: TAG_STR, pad: [0; 7], payload: p as u64 }
    }
    pub fn from_arr_ptr(p: *mut IrArray) -> Val {
        Val { tag: TAG_ARRAY, pad: [0; 7], payload: p as u64 }
    }
    pub fn from_rec_ptr(p: *mut IrRecord) -> Val {
        Val { tag: TAG_RECORD, pad: [0; 7], payload: p as u64 }
    }
    pub fn moved(site: u32) -> Val {
        Val { tag: TAG_MOVED, pad: [0; 7], payload: site as u64 }
    }
    pub fn func(fid: usize) -> Val {
        Val { tag: TAG_FUNC, pad: [0; 7], payload: fid as u64 }
    }
    pub fn as_func(&self) -> usize {
        self.payload as usize
    }

    pub fn as_int(&self) -> i64 {
        self.payload as i64
    }
    pub fn as_float(&self) -> f64 {
        f64::from_bits(self.payload)
    }
    pub fn as_bool(&self) -> bool {
        self.payload != 0
    }
    pub fn str_ptr(&self) -> *mut IrStr {
        self.payload as *mut IrStr
    }
    pub fn arr_ptr(&self) -> *mut IrArray {
        self.payload as *mut IrArray
    }
    pub fn rec_ptr(&self) -> *mut IrRecord {
        self.payload as *mut IrRecord
    }
    pub fn is_nil(&self) -> bool {
        self.tag == TAG_NIL
    }

    /// Truthiness: nil and false are falsy, everything else truthy
    /// (interpreter `truthy`).
    pub fn truthy(&self) -> bool {
        match self.tag {
            TAG_NIL => false,
            TAG_BOOL => self.as_bool(),
            _ => true,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self.tag {
            TAG_NIL => "nil",
            TAG_BOOL => "bool",
            TAG_INT => "int",
            TAG_FLOAT => "float",
            TAG_STR => "string",
            TAG_ARRAY => "array",
            TAG_RECORD => "record",
            TAG_FUNC => "function",
            TAG_MOVED => "moved value",
            _ => "value",
        }
    }
}

// ---------------------------------------------------------------------------
// String storage
// ---------------------------------------------------------------------------

thread_local! {
    /// Interned field-name strings (records are keyed by interned
    /// pointers; comparison is pointer equality, ordering is the
    /// BTreeMap<usize,_> of the pointer values, and show() sorts
    /// entries by the key STRING so output matches the interpreter).
    static INTERN: RefCell<BTreeMap<String, *mut IrStr>> = RefCell::new(BTreeMap::new());
}

/// Intern a field key; returns a refcount-borrowed (never freed) IrStr.
pub fn intern_key(key: &str) -> *mut IrStr {
    INTERN.with(|m| {
        if let Some(&p) = m.borrow().get(key) {
            return p;
        }
        let p = str_new(key);
        m.borrow_mut().insert(key.to_string(), p);
        p
    })
}

/// Allocate a refcounted string (refs = 1). Caller owns the ref.
pub fn str_new(bytes: &str) -> *mut IrStr {
    let size = std::mem::size_of::<IrStr>() + bytes.len();
    let block = irrt_malloc(size) as *mut u8;
    unsafe {
        std::ptr::write(
            block as *mut IrStr,
            IrStr {
                hdr: RcHeader { refs: 1, site: leak_note_site(), len0: bytes.len() as u32 },
                len: bytes.len(),
                cpidx: std::ptr::null_mut(),
                bytes: [],
            },
        );
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            block.add(std::mem::size_of::<IrStr>()),
            bytes.len(),
        );
        leak_on_alloc(block as *mut c_void);
        block as *mut IrStr
    }
}

pub fn str_ref(s: *mut IrStr) -> &'static str {
    unsafe {
        let h = &*s;
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(
            (s as *const u8).add(std::mem::size_of::<IrStr>()),
            h.len,
        ))
    }
}

pub fn str_len(s: *const IrStr) -> usize {
    unsafe { (*s).len }
}

// ---------------------------------------------------------------------------
// Refcounting
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn irrt_malloc(size: usize) -> *mut c_void {
    let p = unsafe { ir_sys_malloc(size) };
    if p.is_null() {
        eprintln!("error: out of memory ({size} bytes)");
        std::process::exit(EXIT_PANIC);
    }
    p
}

#[no_mangle]
pub extern "C" fn irrt_free(p: *mut c_void) {
    unsafe { ir_sys_free(p) }
}

extern "C" {
    #[link_name = "malloc"]
    fn ir_sys_malloc(size: usize) -> *mut c_void;
    #[link_name = "free"]
    fn ir_sys_free(p: *mut c_void);
}

/// Retain: interpreter `Rc::clone`.
pub fn ref_inc(p: *mut c_void) {
    unsafe {
        let h = p as *mut RcHeader;
        (*h).refs += 1;
    }
}

/// Release: interpreter `Rc::drop`. Frees at 0 (and reports the free
/// to the leak registry). Recursively releases children.
pub fn ref_dec(p: *mut c_void, kind: u8) {
    unsafe {
        let h = p as *mut RcHeader;
        (*h).refs -= 1;
        if (*h).refs == 0 {
            leak_on_free(p);
            match kind {
                TAG_STR => {
                    // free the code-point index with its string
                    cpidx_free(p as *mut IrStr);
                }
                TAG_ARRAY => {
                    let body = &mut (*(p as *mut IrArray)).body;
                    for v in body.vec.iter() {
                        val_drop(v);
                    }
                    let vec = std::mem::take(&mut body.vec);
                    let _ = vec;
                }
                TAG_RECORD => {
                    let body = &mut (*(p as *mut IrRecord)).body;
                    let map = std::mem::take(&mut body.map);
                    for (_k, v) in map {
                        val_drop(&v);
                    }
                }
                _ => {}
            }
            irrt_free(p);
        }
    }
}

/// Val-level retain/clone.
pub fn val_clone(v: &Val) -> Val {
    match v.tag {
        TAG_STR | TAG_ARRAY | TAG_RECORD => {
            ref_inc(v.payload as *mut c_void);
        }
        _ => {}
    }
    *v
}

/// Val-level release.
pub fn val_drop(v: &Val) {
    match v.tag {
        TAG_STR => ref_dec(v.payload as *mut c_void, TAG_STR),
        TAG_ARRAY => ref_dec(v.payload as *mut c_void, TAG_ARRAY),
        TAG_RECORD => ref_dec(v.payload as *mut c_void, TAG_RECORD),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Arrays and records
// ---------------------------------------------------------------------------

/// Create an array of `n` nils (refs = 1).
pub fn array_new(n: usize) -> *mut IrArray {
    let b = Box::new(IrArray {
        hdr: RcHeader { refs: 1, site: leak_note_site(), len0: n as u32 },
        body: ArrayBody { len: 0, cap: 0, vec: vec![Val::nil(); n] },
    });
    let p = Box::into_raw(b);
    leak_on_alloc(p as *mut c_void);
    p
}

pub fn array_len(a: *const IrArray) -> usize {
    unsafe { (*a).body.vec.len() }
}

pub fn array_get(a: *mut IrArray, i: usize) -> Val {
    let v: &Vec<Val> = unsafe { &(*a).body.vec };
    v[i]
}

pub fn array_set(a: *mut IrArray, i: usize, v: Val) {
    let vec: &mut Vec<Val> = unsafe { &mut (*a).body.vec };
    let old = std::mem::replace(&mut vec[i], v);
    val_drop(&old);
}

pub fn array_push(a: *mut IrArray, v: Val) {
    let vec: &mut Vec<Val> = unsafe { &mut (*a).body.vec };
    vec.push(v);
}

/// Create an empty record (refs = 1).
pub fn record_new() -> *mut IrRecord {
    let b = Box::new(IrRecord {
        hdr: RcHeader { refs: 1, site: leak_note_site(), len0: 0 },
        body: RecordBody { len: 0, cap: 0, map: BTreeMap::new() },
    });
    let p = Box::into_raw(b);
    leak_on_alloc(p as *mut c_void);
    p
}

/// Insert/overwrite `key <- v` (takes ownership of v's ref; releases
/// the old value if present).
pub fn record_set(r: *mut IrRecord, key: *mut IrStr, v: Val) {
    let m = unsafe { &mut (*r).body.map };
    let k = key as usize;
    if let Some(old) = m.insert(k, v) {
        val_drop(&old);
    }
}

/// Lookup by interned key pointer.
pub fn record_get(r: *mut IrRecord, key: *mut IrStr) -> Option<Val> {
    let m = unsafe { &(*r).body.map };
    m.get(&(key as usize)).copied()
}

pub fn record_len(r: *const IrRecord) -> usize {
    unsafe { (*r).body.map.len() }
}

// ---------------------------------------------------------------------------
// Leak registry + alloc-site tracking
// ---------------------------------------------------------------------------

thread_local! {
    static LEAK_CUR_SITE: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    static TRACKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LIVE: RefCell<BTreeMap<usize, u32>> = RefCell::new(BTreeMap::new());
}

/// Enable leak tracking (debug profile / checked modes).
pub fn set_tracking(on: bool) {
    TRACKING.with(|t| t.set(on));
}

pub fn tracking() -> bool {
    TRACKING.with(|t| t.get())
}

/// Set the current allocation site (a [`sites::SiteTable`] index).
pub fn set_alloc_site(site: u32) {
    LEAK_CUR_SITE.with(|c| c.set(site));
}

fn leak_note_site() -> u32 {
    LEAK_CUR_SITE.with(|c| c.get())
}

fn leak_on_alloc(p: *mut c_void) {
    if !tracking() {
        return;
    }
    let site = leak_note_site();
    LIVE.with(|l| {
        l.borrow_mut().insert(p as usize, site);
    });
}

fn leak_on_free(p: *mut c_void) {
    if !tracking() {
        return;
    }
    LIVE.with(|l| {
        l.borrow_mut().remove(&(p as usize));
    });
}

// ---------------------------------------------------------------------------
// Panic machinery
// ---------------------------------------------------------------------------

fn color_mode() -> ColorMode {
    // embedded binaries: plain output, pipe-friendly (matches `ir run`
    // under NO_COLOR, which the differential harness sets)
    ColorMode::Never
}

/// Build the one-file SourceMap from the embedded site table + source,
/// render the diagnostic, print to stderr, exit 101.
pub fn panic_diag(d: Diagnostic) -> ! {
    let sm = sites::source_map();
    eprint!("{}", ir_diag::render(&d, &sm, color_mode()));
    std::process::exit(EXIT_PANIC)
}

pub fn rt_moved_panic(moved_site: u32, use_site: u32) -> ! {
    let (m_span, u_span) = (sites::span_of(moved_site), sites::span_of(use_site));
    panic_diag(Diagnostic::error(
        code::USE_AFTER_MOVE,
        "this value was moved and can no longer be used".to_string(),
        u_span,
    )
    .label("used here after the move")
    .secondary(m_span, "moved here")
    .help("if you need both, use `copy(x)` before the move"))
}

pub fn rt_overflow_panic(what: &str, expr: String, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::OVERFLOW,
        format!("arithmetic overflow: {expr} does not fit in an int ({what})"),
        sites::span_of(site),
    )
    .help("use `math.wrapping_add(...)`-style functions if wrapping is intended (Phase 6)"))
}

pub fn rt_div_zero_panic(site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::DIVIDE_BY_ZERO,
        "attempt to divide by zero".to_string(),
        sites::span_of(site),
    )
    .help("check the divisor first: `if count ~= 0 then ... end`"))
}


/// Remove the element at 0-based `i` (caller checked the range) and
/// return it (ownership transfers to the caller).
pub fn array_remove(a: *mut IrArray, i: usize) -> Val {
    unsafe { (*a).body.vec.remove(i) }
}

/// Build an `IrArray` owning `items` (refs = 1; element refs already
/// retained by the caller).
pub fn array_from_vec(items: Vec<Val>) -> *mut IrArray {
    let b = Box::new(IrArray {
        hdr: RcHeader { refs: 1, site: leak_note_site(), len0: items.len() as u32 },
        body: ArrayBody { len: items.len(), cap: items.capacity(), vec: items },
    });
    let p = Box::into_raw(b);
    leak_on_alloc(p as *mut c_void);
    p
}

/// Deep structural equality (used by `table.contains`).
pub fn val_deep_eq(a: &Val, b: &Val) -> bool {
    if a.tag != b.tag {
        return false;
    }
    match a.tag {
        TAG_NIL => true,
        TAG_BOOL | TAG_INT => a.payload == b.payload,
        TAG_FLOAT => f64::from_bits(a.payload) == f64::from_bits(b.payload),
        TAG_STR => str_ref(a.str_ptr()) == str_ref(b.str_ptr()),
        TAG_ARRAY => {
            let (x, y) = (a.payload as *mut IrArray, b.payload as *mut IrArray);
            let (x, y) = unsafe { (&(*x).body.vec, &(*y).body.vec) };
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(x, y)| val_deep_eq(x, y))
        }
        TAG_RECORD => {
            let (x, y) = (a.payload as *mut IrRecord, b.payload as *mut IrRecord);
            let (x, y) = unsafe { (&(*x).body.map, &(*y).body.map) };
            x.len() == y.len()
                && x.iter().zip(y.iter()).all(|((ka, va), (kb, vb))| {
                    ka == kb && val_deep_eq(va, vb)
                })
        }
        _ => false,
    }
}

/// A stdlib runtime failure (mirrors the interpreters' IR0604 text:
/// `string.sub: <msg>`).
pub fn rt_std_panic(full_name: &str, msg: &str, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        format!("{full_name}: {msg}"),
        sites::span_of(site),
    ))
}

/// Unknown std discriminant — compiler/runtime table skew (ICE-class).
pub fn rt_bad_op_panic(what: &str, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        format!("{what} (this is a compiler bug)"),
        sites::span_of(site),
    ))
}

pub fn rt_bad_op(op: &str, l: &Val, r: &Val, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        format!("`{op}` cannot be applied to {} and {}", l.type_name(), r.type_name()),
        sites::span_of(site),
    ))
}

pub fn rt_oob_panic(
    index: usize,
    len: usize,
    at_site: u32,
    alloc_site: Option<u32>,
    alloc_len: Option<usize>,
) -> ! {
    let mut d = Diagnostic::error(
        code::INDEX_OUT_OF_RANGE,
        format!(
            "index {index} is out of range (the array has {len} element{}, valid 1..{len})",
            if len == 1 { "" } else { "s" }
        ),
        sites::span_of(at_site),
    )
    .label("accessed here")
    .help("check the range first: `if i >= 1 and i <= #xs then ... end`");
    if let Some(s) = alloc_site {
        d = d.child(sites::span_of(s), "the array was created here")
            .note(format!(
                "the array was created with {} elements",
                alloc_len.map(|n| n.to_string()).unwrap_or_default()
            ));
    }
    panic_diag(d)
}

pub fn rt_unknown_field_record(field: &str, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::UNKNOWN_FIELD,
        format!("this record has no field `{field}`"),
        sites::span_of(site),
    ))
}

pub fn rt_unknown_field_on(v: &Val, field: &str, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::UNKNOWN_FIELD,
        format!("a {} has no field `{field}`", v.type_name()),
        sites::span_of(site),
    ))
}

pub fn rt_bad_index(base: &Val, index: &Val, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        format!("cannot index a {} with a {}", base.type_name(), index.type_name()),
        sites::span_of(site),
    ))
}

pub fn rt_records_by_name(site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        "records are indexed by field name, not position".to_string(),
        sites::span_of(site),
    )
    .help("use `.field` for records; `[i]` is for arrays"))
}

pub fn rt_set_field_on(v: &Val, field: &str, site: u32) -> ! {
    let _ = v;
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        format!("cannot set field `{field}` on this value"),
        sites::span_of(site),
    ))
}

pub fn rt_not_a_function(site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::NOT_A_FUNCTION,
        "this function could not be resolved".to_string(),
        sites::span_of(site),
    ))
}

/// The abort trampoline (compile.rs's Rt::Abort / runtime.c's
/// irrt_abort). Stage 5c's step-0 num-for abort is Term::Abort's
/// first producer — before it, the symbol was C-runtime-only by
/// design (no produced code called it); now both runtimes define it,
/// same shape as the MIR interpreter's Term::Abort arm: IR0604, the
/// caller's message, the site's span, no label.
#[no_mangle]
pub extern "C" fn irrt_abort(msg: *const u8, len: usize, site: u32) -> ! {
    let msg = unsafe { std::slice::from_raw_parts(msg, len) };
    let msg = String::from_utf8_lossy(msg).into_owned();
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        msg,
        sites::span_of(site),
    ))
}

/// The unresolved-callee trampoline (compile.rs's
/// Rt::NotAFunctionStub / runtime.c's irrt_not_a_function) —
/// unreachable from a well-typed program (the front end never
/// lowers a call with the FID_MAX sentinel), defined so a Rust
/// native link never depends on the C runtime's copy.
#[no_mangle]
pub extern "C" fn irrt_not_a_function(site: u32) -> ! {
    rt_not_a_function(site)
}

pub fn rt_recursion_panic(name: &str, site: u32) -> ! {
    let depth = DEPTH.with(|c| c.get());
    panic_diag(Diagnostic::error(
        code::RECURSION_TOO_DEEP,
        format!("`{name}` called itself more than {} times without returning", max_call_depth()),
        sites::span_of(site),
    )
    .help("look for a missing base case in the recursion")
    .note(format!("nested call depth: {depth}")))
}

pub fn rt_wrong_argc(name: &str, want: usize, got: usize, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::WRONG_ARG_TYPE,
        format!(
            "`{name}` takes {want} argument{}, but {got} {} given",
            if want == 1 { "" } else { "s" },
            if got == 1 { "was" } else { "were" }
        ),
        sites::span_of(site),
    ))
}

pub fn rt_len_on(v: &Val, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        format!("`#` cannot be applied to a {}", v.type_name()),
        sites::span_of(site),
    ))
}

pub fn rt_un_on(op: &str, v: &Val, site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        format!("`{op}` cannot be applied to a {}", v.type_name()),
        sites::span_of(site),
    ))
}

pub fn rt_ipairs_call(site: u32) -> ! {
    panic_diag(Diagnostic::error(
        code::BAD_OPERATION,
        "ipairs is only valid in `for ... in`".to_string(),
        sites::span_of(site),
    ))
}

/// Call-depth budget default (same number as the interpreter:
/// differential parity for recursion-too-deep).
pub const MAX_CALL_DEPTH: usize = 512;

/// The native tier's effective call-depth budget: `MAX_CALL_DEPTH`,
/// or `IRR_MAX_DEPTH` when the environment carries a positive number
/// (read once per process). The interpreters take the same budget
/// from `--max-depth`; native binaries have no CLI, so the knob lives
/// in the environment — deep-recursion programs (the self-hosted
/// parser on nested input) need it. The value still trades against
/// the real thread stack: every level is a native frame.
pub fn max_call_depth() -> usize {
    use std::sync::OnceLock;
    static BUDGET: OnceLock<usize> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        std::env::var("IRR_MAX_DEPTH")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v >= 1)
            .unwrap_or(MAX_CALL_DEPTH)
    })
}

thread_local! {
    static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn depth_enter(name: &str, site: u32) {
    irrt_check_depth(name.as_ptr(), name.len(), sites_intern_site(site));
}

fn sites_intern_site(_s: u32) -> u32 {
    _s
}

pub fn depth_exit() {
    irrt_depth_exit();
}

// ---------------------------------------------------------------------------
// show() — byte-identical to the interpreter's
// ---------------------------------------------------------------------------

pub fn show(v: &Val) -> String {
    match v.tag {
        TAG_NIL => "nil".into(),
        TAG_BOOL => v.as_bool().to_string(),
        TAG_INT => v.as_int().to_string(),
        TAG_FLOAT => {
            let f = v.as_float();
            if f.fract() == 0.0 && f.is_finite() {
                format!("{f:.1}")
            } else {
                format!("{f}")
            }
        }
        TAG_STR => str_ref(v.str_ptr()).to_string(),
        TAG_ARRAY => {
            let a = v.arr_ptr();
            let items: Vec<String> = (0..array_len(a)).map(|i| show(&array_get(a, i))).collect();
            format!("table: [ {} ]", items.join(", "))
        }
        TAG_RECORD => {
            let r = v.rec_ptr();
            let mut items: Vec<(String, String)> = record_entries(r)
                .into_iter()
                .map(|(k, val)| (str_ref(k).to_string(), show(&val)))
                .collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            let parts: Vec<String> = items.into_iter().map(|(k, v)| format!("{k} = {v}")).collect();
            format!("table: {{ {} }}", parts.join(", "))
        }
        TAG_MOVED => "<moved>".into(),
        TAG_FUNC => "function".into(),
        _ => "<value>".into(),
    }
}

/// (key, val) view of a record (BTreeMap order).
pub fn record_entries(r: *mut IrRecord) -> Vec<(*mut IrStr, Val)> {
    let m = unsafe { &(*r).body.map };
    m.iter().map(|(k, v)| (*k as *mut IrStr, *v)).collect()
}

/// Structural equality — same as the interpreter's `eq`.
pub fn val_eq(l: &Val, r: &Val) -> bool {
    match (l.tag, r.tag) {
        (TAG_NIL, TAG_NIL) => true,
        (TAG_BOOL, TAG_BOOL) => l.as_bool() == r.as_bool(),
        (TAG_INT, TAG_INT) => l.as_int() == r.as_int(),
        (TAG_FLOAT, TAG_FLOAT) => l.as_float() == r.as_float(),
        (TAG_STR, TAG_STR) => str_ref(l.str_ptr()) == str_ref(r.str_ptr()),
        (TAG_ARRAY, TAG_ARRAY) => {
            let (a, b) = (l.arr_ptr(), r.arr_ptr());
            if array_len(a) != array_len(b) {
                return false;
            }
            (0..array_len(a)).all(|i| val_eq(&array_get(a, i), &array_get(b, i)))
        }
        (TAG_RECORD, TAG_RECORD) => {
            let (a, b) = (l.rec_ptr(), r.rec_ptr());
            let (ea, eb) = (record_entries(a), record_entries(b));
            ea.len() == eb.len()
                && ea.iter().all(|(k, v)| {
                    record_get(b, *k).map(|w| val_eq(v, &w)).unwrap_or(false)
                })
        }
        _ => false,
    }
}

/// Deep copy — same as the interpreter's `deep_copy`.
pub fn deep_copy(v: &Val) -> Val {
    match v.tag {
        TAG_ARRAY => {
            let src = v.arr_ptr();
            let out = array_new(array_len(src));
            for i in 0..array_len(src) {
                let c = deep_copy(&array_get(src, i));
                array_set(out, i, c);
            }
            Val::from_arr_ptr(out)
        }
        TAG_RECORD => {
            let src = v.rec_ptr();
            let out = record_new();
            for (k, val) in record_entries(src) {
                let c = deep_copy(&val);
                record_set(out, k, c);
            }
            Val::from_rec_ptr(out)
        }
        TAG_STR => {
            // strings are immutable: share (retain), like Rc::clone
            let p = v.str_ptr();
            ref_inc(p as *mut c_void);
            Val::from_str_ptr(p)
        }
        _ => *v,
    }
}

// ---------------------------------------------------------------------------
// The checked operation set (extern "C", called by codegen)
// ---------------------------------------------------------------------------

/// Checked int add. Overflow panics IR0601 with the interpreter's
/// exact message shape.
#[no_mangle]
pub extern "C" fn irrt_add_i64(a: i64, b: i64, site: u32) -> i64 {
    match a.checked_add(b) {
        Some(v) => v,
        None => rt_overflow_panic("checked arithmetic", format!("{a} + {b}"), site),
    }
}

#[no_mangle]
pub extern "C" fn irrt_sub_i64(a: i64, b: i64, site: u32) -> i64 {
    match a.checked_sub(b) {
        Some(v) => v,
        None => rt_overflow_panic("checked arithmetic", format!("{a} - {b}"), site),
    }
}

#[no_mangle]
pub extern "C" fn irrt_mul_i64(a: i64, b: i64, site: u32) -> i64 {
    match a.checked_mul(b) {
        Some(v) => v,
        None => rt_overflow_panic("checked arithmetic", format!("{a} * {b}"), site),
    }
}

#[no_mangle]
pub extern "C" fn irrt_div_i64(a: i64, b: i64, site: u32) -> i64 {
    if b == 0 {
        rt_div_zero_panic(site);
    }
    match a.checked_div(b) {
        Some(v) => v,
        None => rt_overflow_panic("division", format!("{a} / {b}"), site),
    }
}

#[no_mangle]
pub extern "C" fn irrt_intdiv_i64(a: i64, b: i64, site: u32) -> i64 {
    if b == 0 {
        rt_div_zero_panic(site);
    }
    match a.checked_div(b) {
        Some(v) => v,
        None => rt_overflow_panic("checked arithmetic", format!("{a} // {b}"), site),
    }
}

#[no_mangle]
pub extern "C" fn irrt_rem_i64(a: i64, b: i64, site: u32) -> i64 {
    if b == 0 {
        rt_div_zero_panic(site);
    }
    match a.checked_rem(b) {
        Some(v) => v,
        None => rt_overflow_panic("checked arithmetic", format!("{a} % {b}"), site),
    }
}

#[no_mangle]
pub extern "C" fn irrt_neg_i64(a: i64, site: u32) -> i64 {
    match a.checked_neg() {
        Some(v) => v,
        None => rt_overflow_panic("negation", a.to_string(), site),
    }
}

// ---- boxed binary ops (dynamic types: the interpreter's binop) ----

#[no_mangle]
pub extern "C" fn irrt_bin_add(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => Val::int(irrt_add_i64(l.as_int(), r.as_int(), site)),
        (TAG_FLOAT, TAG_FLOAT) => Val::float(l.as_float() + r.as_float()),
        _ => rt_bad_op("+", &l, &r, site),
    }
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_bin_sub(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => Val::int(irrt_sub_i64(l.as_int(), r.as_int(), site)),
        (TAG_FLOAT, TAG_FLOAT) => Val::float(l.as_float() - r.as_float()),
        _ => rt_bad_op("-", &l, &r, site),
    }
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_bin_mul(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => Val::int(irrt_mul_i64(l.as_int(), r.as_int(), site)),
        (TAG_FLOAT, TAG_FLOAT) => Val::float(l.as_float() * r.as_float()),
        _ => rt_bad_op("*", &l, &r, site),
    }
        };
    }
}

/// `/` — int/int is checked int division (SPEC §8.1); floats are IEEE.
#[no_mangle]
pub extern "C" fn irrt_bin_div(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => Val::int(irrt_div_i64(l.as_int(), r.as_int(), site)),
        (TAG_FLOAT, TAG_FLOAT) => Val::float(l.as_float() / r.as_float()),
        _ => rt_bad_op("/", &l, &r, site),
    }
        };
    }
}

/// `//` — floor division; on ints it is checked i64 division (same as
/// the interpreter), on floats `(a/b).floor()`.
#[no_mangle]
pub extern "C" fn irrt_bin_intdiv(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => Val::int(irrt_intdiv_i64(l.as_int(), r.as_int(), site)),
        (TAG_FLOAT, TAG_FLOAT) => Val::float((l.as_float() / r.as_float()).floor()),
        _ => rt_bad_op("//", &l, &r, site),
    }
        };
    }
}

/// `%` — on floats `a - b*(a/b).floor()` (the interpreter's formula).
#[no_mangle]
pub extern "C" fn irrt_bin_mod(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => Val::int(irrt_rem_i64(l.as_int(), r.as_int(), site)),
        (TAG_FLOAT, TAG_FLOAT) => {
            let (a, b) = (l.as_float(), r.as_float());
            Val::float(a - b * (a / b).floor())
        }
        _ => rt_bad_op("%", &l, &r, site),
    }
        };
    }
}

/// `^` — always float; int^small-int uses powi like the interpreter.
#[no_mangle]
pub extern "C" fn irrt_bin_pow(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => {
            let (a, b) = (l.as_int(), r.as_int());
            if b >= 0 && b < 32 {
                Val::float((a as f64).powi(b as i32))
            } else {
                Val::float((a as f64).powf(b as f64))
            }
        }
        (TAG_FLOAT, TAG_INT) => Val::float(l.as_float().powi(r.as_int() as i32)),
        (TAG_FLOAT, TAG_FLOAT) => Val::float(l.as_float().powf(r.as_float())),
        _ => rt_bad_op("^", &l, &r, site),
    }
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_concat(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    if l.tag == TAG_STR && r.tag == TAG_STR {
        let a = str_ref(l.str_ptr());
        let b = str_ref(r.str_ptr());
        let mut s = String::with_capacity(a.len() + b.len());
        s.push_str(a);
        s.push_str(b);
        Val::from_str_ptr(str_new(&s))
    } else {
        rt_bad_op("..", &l, &r, site)
    }
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_cmp_lt(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    cmp_op(&l, &r, site, |o| o == std::cmp::Ordering::Less, "<")
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_cmp_gt(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    cmp_op(&l, &r, site, |o| o == std::cmp::Ordering::Greater, ">")
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_cmp_le(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    cmp_op(&l, &r, site, |o| o != std::cmp::Ordering::Greater, "<=")
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_cmp_ge(l: *const Val, r: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    cmp_op(&l, &r, site, |o| o != std::cmp::Ordering::Less, ">=")
        };
    }
}

fn cmp_op(l: &Val, r: &Val, site: u32, f: impl Fn(std::cmp::Ordering) -> bool, op: &str) -> Val {
    let ord = match (l.tag, r.tag) {
        (TAG_INT, TAG_INT) => l.as_int().partial_cmp(&r.as_int()),
        (TAG_FLOAT, TAG_FLOAT) => l.as_float().partial_cmp(&r.as_float()),
        (TAG_STR, TAG_STR) => Some(str_ref(l.str_ptr()).cmp(str_ref(r.str_ptr()))),
        _ => None,
    };
    match ord {
        Some(o) => Val::bool_(f(o)),
        None => rt_bad_op(op, l, r, site),
    }
}

#[no_mangle]
pub extern "C" fn irrt_cmp_eq(l: *const Val, r: *const Val, out: *mut Val, _site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    Val::bool_(val_eq(&l, &r))
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_cmp_ne(l: *const Val, r: *const Val, out: *mut Val, _site: u32) {
    unsafe {
        let l = *l;
        let r = *r;
        *out = {
    Val::bool_(!val_eq(&l, &r))
        };
    }
}

/// `not x`.
#[no_mangle]
pub extern "C" fn irrt_not(v: *const Val, out: *mut Val) {
    unsafe {
        let v = *v;
        *out = {
    Val::bool_(!v.truthy())
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_truthy(v: *const Val) -> bool {
    unsafe { (*v).truthy() }
}

/// `#v` (string: code points; array: length).
#[no_mangle]
pub extern "C" fn irrt_len(v: *const Val, site: u32) -> i64 {
    unsafe {
        let v = *v;
        match v.tag {
            TAG_STR => {
                // O(1) through the code-point index (built once per
                // string) instead of a full UTF-8 walk per call
                (*ensure_cpidx(v.str_ptr())).n as i64
            }
            TAG_ARRAY => array_len(v.arr_ptr()) as i64,
            _ => rt_len_on(&v, site),
        }
    }
}

/// Unary minus on a boxed value.
#[no_mangle]
pub extern "C" fn irrt_neg(v: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let v = *v;
        *out = {
    match v.tag {
        TAG_INT => Val::int(irrt_neg_i64(v.as_int(), site)),
        TAG_FLOAT => Val::float(-v.as_float()),
        _ => rt_un_on("-", &v, site),
    }
        };
    }
}

// ---- indexing ----

/// `base[index]` read: arrays (1-based, OOB → nil, 0 → IR0603, moved
/// element → IR0382), strings (code points).
#[no_mangle]
pub extern "C" fn irrt_index(base: *const Val, index: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let base = *base;
        let index = *index;
        *out = match (base.tag, index.tag) {
            (TAG_ARRAY, TAG_INT) => {
                let a = base.arr_ptr();
                let i = index.as_int();
                let n = array_len(a) as i64;
                if i >= 1 && i <= n {
                    let v = array_get(a, (i - 1) as usize);
                    if v.tag == TAG_MOVED {
                        rt_moved_panic(v.payload as u32, site);
                    }
                    val_clone(&v)
                } else if i == 0 {
                    rt_oob_panic(0, n as usize, site, alloc_site_of(a), alloc_len0(a))
                } else {
                    Val::nil()
                }
            }
            (TAG_STR, TAG_INT) => {
                // O(1) through the code-point index: the old path
                // collected the whole string into a Vec<char> per
                // character read
                let p = base.str_ptr();
                let idx = &*ensure_cpidx(p);
                let i = index.as_int();
                if i >= 1 && (i as u32) <= idx.n {
                    let lo = idx.offs[(i - 1) as usize] as usize;
                    let hi = idx.offs[i as usize] as usize;
                    let s = str_ref(p);
                    Val::from_str_ptr(str_new(&s[lo..hi]))
                } else {
                    Val::nil()
                }
            }
            _ => rt_bad_index(&base, &index, site),
        };
    }
}

/// `base[index] = value`: append at len+1; OOB (0 or > len+1) panics
/// IR0603 with the creation-site note.
#[no_mangle]
pub extern "C" fn irrt_set_index(base: *const Val, index: *const Val, value: *const Val, site: u32) {
    unsafe {
        let base = *base;
        let index = *index;
        let value = *value;
        let _ = value;
        match (base.tag, index.tag) {
        (TAG_ARRAY, TAG_INT) => {
            let a = base.arr_ptr();
            let i = index.as_int();
            let n = array_len(a) as i64;
            if i == 0 || i > n + 1 {
                rt_oob_panic(i as usize, n as usize, site, alloc_site_of(a), alloc_len0(a));
            }
            if i == n + 1 {
                array_push(a, val_clone(&value));
            } else {
                array_set(a, (i - 1) as usize, val_clone(&value));
            }
        }
            (TAG_RECORD, _) => rt_records_by_name(site),
            _ => rt_bad_index(&base, &index, site),
        }
    }
}

/// Allocation site of an array (for IR0603 notes).
fn alloc_site_of(a: *mut IrArray) -> Option<u32> {
    unsafe {
        let s = (*a).hdr.site;
        (s != u32::MAX).then_some(s)
    }
}

/// Element count at creation (the IR0603 note: "the array was created
/// with N elements" — N is the constructor's item count, like the
/// interpreters' len_at_creation).
pub fn alloc_len0(a: *mut IrArray) -> Option<usize> {
    unsafe {
        let n = (*a).hdr.len0;
        (n != u32::MAX).then_some(n as usize)
    }
}

/// `base.field` read: missing field on a record → IR0410; moved field
/// → IR0382; non-record → IR0410 shape.
#[no_mangle]
pub extern "C" fn irrt_get_field(base: *const Val, key: *mut IrStr, out: *mut Val, site: u32) {
    unsafe {
        let base = *base;
        *out = match base.tag {
            TAG_RECORD => match record_get(base.rec_ptr(), key) {
                Some(v) => {
                    if v.tag == TAG_MOVED {
                        rt_moved_panic(v.payload as u32, site);
                    }
                    val_clone(&v)
                }
                None => rt_unknown_field_record(str_ref(key), site),
            },
            _ => rt_unknown_field_on(&base, str_ref(key), site),
        };
    }
}

/// `base.field = value`.
#[no_mangle]
pub extern "C" fn irrt_set_field(base: *const Val, key: *mut IrStr, value: *const Val, site: u32) {
    unsafe {
        let base = *base;
        let value = *value;
        match base.tag {
            TAG_RECORD => record_set(base.rec_ptr(), key, val_clone(&value)),
            _ => rt_set_field_on(&base, str_ref(key), site),
        }
    }
}

// ---- construction ----

/// `{ a, b, c }`: build an array from a C buffer of Vals. **Takes
/// ownership** of every element's refcount (the caller evaluated the
/// items into the buffer: Copy operands retained once, Move operands
/// transferred their only ref — exactly the interpreter's
/// `vals.push(eval_operand(o))`).
#[no_mangle]
pub extern "C" fn irrt_array_new(items: *const Val, n: usize, out: *mut Val, site: u32) {
    set_alloc_site(site);
    let slice = unsafe { std::slice::from_raw_parts(items, n).to_vec() };
    let a = Box::into_raw(Box::new(IrArray {
        hdr: RcHeader { refs: 1, site: leak_note_site(), len0: n as u32 },
        body: ArrayBody { len: 0, cap: 0, vec: slice },
    }));
    leak_on_alloc(a as *mut c_void);
    set_alloc_site(u32::MAX);
    unsafe { *out = Val::from_arr_ptr(a) }
}

/// `{ f = a, b }`: build a record from (key, Val) pairs. **Takes
/// ownership** of every value ref (see `irrt_array_new`).
#[no_mangle]
pub extern "C" fn irrt_record_new(pairs: *const RecPair, n: usize, out: *mut Val, site: u32) {
    set_alloc_site(site);
    let slice = unsafe { std::slice::from_raw_parts(pairs, n) };
    let mut map = BTreeMap::new();
    for p in slice {
        if let Some(old) = map.insert(p.key as usize, p.val) {
            val_drop(&old); // duplicate field name: last wins, like insert
        }
    }
    let r = Box::into_raw(Box::new(IrRecord {
        hdr: RcHeader { refs: 1, site: leak_note_site(), len0: n as u32 },
        body: RecordBody { len: 0, cap: 0, map },
    }));
    leak_on_alloc(r as *mut c_void);
    set_alloc_site(u32::MAX);
    unsafe { *out = Val::from_rec_ptr(r) }
}

/// copy(x) builtin (deep).
#[no_mangle]
pub extern "C" fn irrt_deep_copy(v: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let v = *v;
        *out = {
    set_alloc_site(site);
    let out = deep_copy(&v);
    set_alloc_site(u32::MAX);
    out
        };
    }
}

/// drop(x): release the ref the slot held and poison it with the site.
#[no_mangle]
pub extern "C" fn irrt_drop(v: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let v = *v;
        val_drop(&v);
        *out = Val::moved(site);
    }
}

/// print(a, b, c): tab-joined show() per line, like the interpreter.
/// The argument refs are released after printing (the interpreter's
/// argv Vec drops when the call returns).
#[no_mangle]
pub extern "C" fn irrt_print(items: *mut Val, n: usize) {
    let slice = unsafe { std::slice::from_raw_parts(items, n) };
    let line = slice.iter().map(show).collect::<Vec<_>>().join("\t");
    println!("{line}");
    for v in unsafe { std::slice::from_raw_parts(items, n) } {
        val_drop(v);
    }
}

/// tostring(x).
#[no_mangle]
pub extern "C" fn irrt_tostring(v: *const Val, out: *mut Val) {
    unsafe {
        let v = *v;
        *out = {
    Val::from_str_ptr(str_new(&show(&v)))
        };
    }
}

/// tonumber(x): int→int, float→float, string→parsed float (nil if it
/// is not a number), else nil — the declared type (int? / float? /
/// float?) is true on every path, on every tier.
#[no_mangle]
pub extern "C" fn irrt_tonumber(v: *const Val, out: *mut Val) {
    unsafe {
        let v = *v;
        *out = {
    match v.tag {
        TAG_INT | TAG_FLOAT => v,
        TAG_STR => {
            let t = str_ref(v.str_ptr()).trim();
            match t.parse::<f64>() {
                Ok(f) => Val::float(f),
                Err(_) => Val::nil(),
            }
        }
        _ => Val::nil(),
    }
        };
    }
}

/// tonumber(s, base) (F0, SPEC §2.4): the base form. Strings only —
/// a non-string first argument, a non-int base, a base outside
/// 2..=36, or a parse failure is nil. The parse itself is the shared
/// `ir_hir::stdexec::parse_int_radix` (from_str_radix parity,
/// i64::MIN edge included); the result is int?, true on every path.
#[no_mangle]
pub extern "C" fn irrt_tonumber2(v: *const Val, base: *const Val, out: *mut Val) {
    unsafe {
        let v = *v;
        let base = *base;
        *out = {
    if v.tag == TAG_STR && base.tag == TAG_INT {
        let s = str_ref(v.str_ptr());
        match ir_hir::stdexec::parse_int_radix(s, base.as_int()) {
            Some(i) => Val::int(i),
            None => Val::nil(),
        }
    } else {
        Val::nil()
    }
        };
    }
}

/// type_of(x) — "moved value"→"moved", matching the interpreter's
/// type_name table.
#[no_mangle]
pub extern "C" fn irrt_typeof(v: *const Val, out: *mut Val) {
    unsafe {
        let v = *v;
        *out = {
    let name = match v.tag {
        TAG_MOVED => "moved",
        _ => v.type_name(),
    };
    Val::from_str_ptr(str_new(name))
        };
    }
}

/// ipairs called as a function: the interpreter's fixed error.
#[no_mangle]
pub extern "C" fn irrt_ipairs(_v: *const Val, out: *mut Val, site: u32) {
    let _ = out;
    rt_ipairs_call(site)
}

/// Retain/release for the generated code.
#[no_mangle]
pub extern "C" fn irrt_clone(v: *const Val, out: *mut Val) {
    unsafe {
        let v = *v;
        *out = {
    val_clone(&v)
        };
    }
}

#[no_mangle]
pub extern "C" fn irrt_release(v: *const Val) {
    unsafe {
        val_drop(&*v)
    }
}

// ---------------------------------------------------------------------------
// Exit-time leak report (MEMORY_MODEL §6)
// ---------------------------------------------------------------------------

/// Report every live allocation as IR0620. Called by the main shim in
/// checked builds. Returns the number of leaks.
pub fn report_leaks() -> usize {
    let live: Vec<(usize, u32)> =
        LIVE.with(|l| l.borrow().iter().map(|(p, s)| (*p, *s)).collect());
    let n = live.iter().filter(|(_, s)| *s != u32::MAX).count();
    for (_ptr, site) in live {
        if site == u32::MAX {
            continue; // interned field names: not user data
        }
        let d = Diagnostic::error(
            code::LEAK_AT_EXIT,
            "an allocation was never released before the program exited".to_string(),
            sites::span_of(site),
        )
        .label("this allocation is still alive at exit");
        let sm = sites::source_map();
        eprint!("{}", ir_diag::render(&d, &sm, ColorMode::Never));
    }
    n
}



// ---------------------------------------------------------------------------
// Chunk-global store (Phase 8: modules / function-body global access)
// ---------------------------------------------------------------------------

thread_local! {
    /// The chunk's globals, indexed by HIR global id. The main chunk's
    /// MIR slots 0..N alias this storage: the main prologue publishes
    /// each slot (irrt_gset) and every main-chunk write mirrors here;
    /// function bodies read/write through irrt_gget/irrt_gset because
    /// their `Place::Global(i)` has no frame slot.
    static GLOBALS: RefCell<Vec<Val>> = RefCell::new(Vec::new());
}

/// Ensure the store has at least `n` slots (all nil). Called by the
/// generated main before the prologue publishes globals.
#[no_mangle]
pub extern "C" fn irrt_galloc(n: usize) {
    GLOBALS.with(|g| {
        let mut g = g.borrow_mut();
        if g.len() < n {
            g.resize(n, Val::nil());
        }
    });
}

/// `out = globals[i]` (borrowed copy: caller clones when keeping).
#[no_mangle]
pub extern "C" fn irrt_gget(i: usize, out: *mut Val, site: u32) {
    let v = GLOBALS.with(|g| g.borrow().get(i).copied().unwrap_or_else(Val::nil));
    if v.tag == TAG_MOVED {
        rt_moved_panic(v.payload as u32, site);
    }
    unsafe { *out = v };
}

/// `globals[i] = v` (transfers the ref, releasing the old value).
#[no_mangle]
pub extern "C" fn irrt_gset(i: usize, v: *const Val) {
    GLOBALS.with(|g| {
        let mut g = g.borrow_mut();
        if g.len() <= i {
            g.resize(i + 1, Val::nil());
        }
        let old = std::mem::replace(&mut g[i], unsafe { *v });
        val_drop(&old);
    });
}

// ---------------------------------------------------------------------------
// Prologue checks + slot ops for generated code
// ---------------------------------------------------------------------------

/// Call-depth check for function entry (interpreter: `depth >= 512`
/// → IR0605 with the callee's name and the CALL span).
#[no_mangle]
pub extern "C" fn irrt_check_depth(name: *const u8, name_len: usize, site: u32) {
    let d = DEPTH.with(|c| c.get());
    if d >= max_call_depth() {
        let slice = unsafe { std::slice::from_raw_parts(name, name_len) };
        let n = String::from_utf8_lossy(slice).into_owned();
        rt_recursion_panic(&n, site); // includes the depth note
    }
}

/// Arity check (interpreter: at the CALL site, IR0304 with the
/// callee's name; the same message from the callee side).
#[no_mangle]
pub extern "C" fn irrt_check_arity(name: *const u8, name_len: usize, want: usize, got: i32, site: u32) {
    if got as usize != want {
        let slice = unsafe { std::slice::from_raw_parts(name, name_len) };
        let n = String::from_utf8_lossy(slice).into_owned();
        rt_wrong_argc(&n, want, got as usize, site);
    }
}

/// Depth enter/exit bracket the callee body.
#[no_mangle]
pub extern "C" fn irrt_depth_enter() {
    DEPTH.with(|c| c.set(c.get() + 1));
}

#[no_mangle]
pub extern "C" fn irrt_depth_exit() {
    DEPTH.with(|c| c.set(c.get() - 1));
}

/// Pack a moved-marker Val with the move site.
#[no_mangle]
pub extern "C" fn irrt_val_moved(site: u32, out: *mut Val) {
    unsafe { *out = Val::moved(site) }
}

/// Read a slot that may hold a moved marker: panics IR0382 if moved,
/// else returns the value **without** retaining (the caller decides
/// Copy vs Move semantics separately).
#[no_mangle]
pub extern "C" fn irrt_read_slot(v: *const Val, out: *mut Val, site: u32) {
    unsafe {
        let v = *v;
        if v.tag == TAG_MOVED {
            rt_moved_panic(v.payload as u32, site);
        }
        *out = v;
    }
}

/// Release the old value when overwriting a slot (interpreter:
/// assignment drops the old Value).
#[no_mangle]
pub extern "C" fn irrt_release_old(v: Val) {
    val_drop(&v);
}

/// Materialize a string constant from static bytes.
#[no_mangle]
pub extern "C" fn irrt_str_const(bytes: *const u8, len: usize, out: *mut Val) {
    let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
    let s = std::str::from_utf8(slice).unwrap_or("");
    unsafe { *out = Val::from_str_ptr(str_new(s)) }
}

// ---------------------------------------------------------------------------
// Boot + Val packing helpers (called by the generated main shim)
// ---------------------------------------------------------------------------

extern "C" {
    /// Generated by codegen: the user's top-level chunk.
    fn irr_main(argc: i32, argv: *const Val, ret: *mut Val);
    /// Generated by codegen: field-name bytes, NUL-terminated each.
    static IRR_KEYS: u8;
    /// Generated by codegen: one pointer slot per key (written by
    /// [`irr_init_keys`] at boot, read by generated field access).
    static mut IRR_KEYS_PTRS: u8;
    /// Generated by codegen: number of keys.
    static IRR_N_KEYS: usize;
}

/// Intern one field name (from IRR_KEYS) — returns the key pointer.
#[no_mangle]
pub extern "C" fn irrt_intern_key(bytes: *const u8, len: usize) -> *mut IrStr {
    let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
    let name = std::str::from_utf8(slice).unwrap_or("");
    intern_key(name)
}

/// Boot step: walk IRR_KEYS, intern each name, store the pointers in
/// IRR_KEYS_PTRS. Idempotent.
fn irr_init_keys() {
    unsafe {
        let n = IRR_N_KEYS;
        let base = &IRR_KEYS as *const u8;
        let mut off = 0usize;
        let mut key_i = 0usize;
        while key_i < n {
            // measure the NUL-terminated name at `off`
            let mut len = 0usize;
            while *base.add(off + len) != 0 {
                len += 1;
            }
            let p = irrt_intern_key(base.add(off), len);
            let slot = std::ptr::addr_of_mut!(IRR_KEYS_PTRS) as *mut *mut IrStr;
            *slot.add(key_i) = p;
            off += len + 1;
            key_i += 1;
        }
    }
}

/// Release every value in the global store (without resizing it).
/// Called by `irr_boot` after `irr_main` returns, mirroring the
/// interpreters dropping their globals table at exit: what is still
/// reachable ONLY through globals is not a leak.
pub fn globals_release_all() {
    GLOBALS.with(|g| {
        let mut g = g.borrow_mut();
        for v in g.iter_mut() {
            let old = std::mem::replace(v, Val::nil());
            val_drop(&old);
        }
    });
}

/// Program entry used by the generated `main`: enable tracking in
/// checked builds, intern field keys, run the chunk, report leaks,
/// exit with the interpreter's exit code.
#[no_mangle]
pub extern "C" fn irr_boot(track: bool) -> i32 {
    if track {
        set_tracking(true);
    }
    irr_init_keys();
    // irr_main(argc, argv, ret): the main chunk takes no arguments and
    // its return value is nil — but the pointer ABI still needs a
    // writable ret slot.
    let mut ret: Val = Val::nil();
    unsafe { irr_main(0, std::ptr::null(), &mut ret) };
    // globals drop with the interpreter's Vm (parity: what they hold
    // is not a leak, the store's refs release here)
    globals_release_all();
    let leaks = if track { report_leaks() } else { 0 };
    if leaks > 0 {
        EXIT_PANIC
    } else {
        0
    }
}

/// Pack an i64 into a Val (codegen constant materialization).
#[no_mangle]
pub extern "C" fn irrt_val_from_int(i: i64, out: *mut Val) {
    unsafe { *out = Val::int(i) }
}

/// Pack an f64.
#[no_mangle]
pub extern "C" fn irrt_val_from_float(f: f64, out: *mut Val) {
    unsafe { *out = Val::float(f) }
}

/// Pack a function id (Phase 8: `Const::Func` materialization).
#[no_mangle]
pub extern "C" fn irrt_val_from_func(f: i64, out: *mut Val) {
    unsafe { *out = Val::func(f as usize) }
}

/// Pack a bool.
#[no_mangle]
pub extern "C" fn irrt_val_from_bool(b: bool) -> Val {
    Val::bool_(b)
}

/// Pack a heap pointer with a given tag (4=string, 5=array, 6=record).
#[no_mangle]
pub extern "C" fn irrt_val_from_ptr(p: *mut c_void, tag: u8) -> Val {
    Val { tag, pad: [0; 7], payload: p as u64 }
}

/// Unpack an int payload (must be TAG_INT).
#[no_mangle]
pub extern "C" fn irrt_val_int(v: *const Val) -> i64 {
    unsafe { (*v).as_int() }
}

/// Unpack a float payload.
#[no_mangle]
pub extern "C" fn irrt_val_float(v: *const Val) -> f64 {
    unsafe { (*v).as_float() }
}

/// Unpack a bool payload (nonzero = true).
#[no_mangle]
pub extern "C" fn irrt_val_bool(v: *const Val) -> bool {
    unsafe { (*v).as_bool() }
}

/// A no-op keep-alive so the staticlib always links malloc/free paths.
#[no_mangle]
pub extern "C" fn irr_rt_marker() -> u32 {
    0x4952_5254 // "IRRT"
}

// ---------------------------------------------------------------------------
// Rust-side helpers used by tests and the driver
// ---------------------------------------------------------------------------

/// A BTreeMap-shaped view for tests.
pub fn record_to_map(r: *mut IrRecord) -> BTreeMap<String, Val> {
    record_entries(r)
        .into_iter()
        .map(|(k, v)| (str_ref(k).to_string(), v))
        .collect()
}

impl std::fmt::Display for Val {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", show(self))
    }
}
