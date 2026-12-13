//! MIR → Cranelift → native object file (Phase 5).
//!
//! ## Design
//!
//! - **Slot kinds** from `MirFn::local_tys`: `Int` → i64, `Float` →
//!   f64, `Bool` → i8, everything else → `Val`. Unboxed locals hold
//!   scalar values; owning / nil-able locals hold `Val`.
//! - **Val ABI**: ir-rt functions take/return the 16-byte `Val` as
//!   `I64X2` (lane 0 = tag, lane 1 = payload); `Val` is `#[repr(C)]`
//!   so a spilled `I64X2` has exactly its memory layout. Pinned
//!   byte-for-byte by the differential suite.
//! - **Function ABI**: uniform `fn(argc: i32, argv: *const Val) ->
//!   Val`. The prologue checks arity (IR0304) then the 512-frame depth
//!   budget (IR0605) with the callee's name — the same messages the
//!   interpreter emits at the same points. Direct calls pass a const
//!   argc so Cranelift folds the arity check away under `--release`.
//! - **Moves**: `Operand::Move` of a boxed local reads it and writes a
//!   `moved(site)` marker back (the interpreter's poisoning). Copy of
//!   a heap value retains via `irrt_clone` (a no-op for scalars, so
//!   the codegen clones unconditionally — simpler and correct).
//! - **Refcount ownership** mirrors the interpreter's `Rc` semantics
//!   exactly: slot overwrite releases the old value; array/record
//!   constructors take over the evaluated item buffer's refs; returns
//!   transfer the ref to the caller; the epilogue releases every
//!   still-live boxed slot (interpreter: dropping the `Frame`).
//! - **Sites**: spans that diagnostics may mention are interned into
//!   [`Sites`]; checked ops take the site id as an i32 immediate. The
//!   table is emitted as `IRR_SRC`/`IRR_SITES`/`IRR_N_SITES` and
//!   ir-rt renders from it at panic time — the same renderer as
//!   `ir run`, source lines and labels included.

use cranelift::codegen::ir::condcodes::IntCC;
use cranelift::prelude::*;
use cranelift::codegen::ir::entities::GlobalValue;
use cranelift::codegen::ir::{FuncRef, Function, StackSlot, UserFuncName};
use cranelift_module::{DataId, FuncId, Linkage, Module};
use ir_hir::{Builtin, Ty};
use ir_mir::{Callee, Const, MirFn, MirProgram, Operand, Place, Stmt, Term};
use ir_parser::{BinOp, UnOp};
use ir_span::Span;

use crate::sites::Sites;

/// The 16-byte Val, passed as a 2×i64 vector.
const VAL: Type = types::I64X2;

/// What one local slot is compiled as.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotKind {
    Int,
    Float,
    Bool,
    /// 16-byte tagged value.
    Boxed,
}

pub fn slot_kind(ty: &Ty) -> SlotKind {
    match ty {
        Ty::Int => SlotKind::Int,
        Ty::Float => SlotKind::Float,
        Ty::Bool => SlotKind::Bool,
        // Str, Array, Record, Opt(_), Func, Enum, Unknown, Nil:
        // nil-able or heap-backed → boxed
        _ => SlotKind::Boxed,
    }
}

/// Options for one compilation.
pub struct CodegenOptions {
    pub release: bool,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        CodegenOptions { release: false }
    }
}

// ---------------------------------------------------------------------------
// lane helpers
// ---------------------------------------------------------------------------

/// Build a Val (I64X2) from a tag byte and a payload i64. Vector
/// `iconst` is not legal for I64X2, so lanes are inserted into a
/// `vconst`-built zero vector.
// ---------------------------------------------------------------------------
// Val helpers — memory-based (pointer ABI)
// ---------------------------------------------------------------------------
// A Val lives in a 16-byte stack slot; SSA values carrying Vals are
// POINTERS to those slots. All ir-rt functions take/return pointers:
// no struct-by-value calling-convention questions at all.

fn i32imm(b: &mut FunctionBuilder, v: u32) -> Value {
    b.ins().iconst(types::I32, v as i64)
}

/// Store a (tag, payload) qword pair as a Val at `addr` — the same
/// memory layout as ir-rt's repr(C) Val.
fn store_val_parts(b: &mut FunctionBuilder, addr: Value, tag: Value, payload: Value) {
    b.ins().store(MemFlags::new(), tag, addr, 0);
    b.ins().store(MemFlags::new(), payload, addr, 8);
}

// Value tags; must match `TAG_*` in ir-rt. (ir-codegen intentionally does not
// depend on ir-rt as a crate: linking it into the compiler binary leaves the
// runtime's externs - irr_main, IRR_KEYS, ... - unresolved on MSVC.)
const TAG_BOOL: i64 = 1;
const TAG_INT: i64 = 2;

fn store_val_nil(b: &mut FunctionBuilder, addr: Value) {
    let z = b.ins().iconst(types::I64, 0);
    store_val_parts(b, addr, z, z);
}

fn store_val_int(b: &mut FunctionBuilder, addr: Value, i: Value) {
    let tag = b.ins().iconst(types::I64, TAG_INT);
    store_val_parts(b, addr, tag, i);
}

fn store_val_bool(b: &mut FunctionBuilder, addr: Value, v: Value) {
    let tag = b.ins().iconst(types::I64, TAG_BOOL);
    let w = b.ins().uextend(types::I64, v);
    store_val_parts(b, addr, tag, w);
}

const SCRATCH_BASE: usize = 1 << 30;

/// A fresh/cached 16-byte scratch slot.
fn scratch_slot<M: Module>(ctx: &mut FnCtx<'_, M>, b: &mut FunctionBuilder, key: usize) -> StackSlot {
    if let Some(&s) = ctx.buf_slots.get(&(SCRATCH_BASE + key)) {
        return s;
    }
    let ss = StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 4);
    let id = b.create_sized_stack_slot(ss);
    ctx.buf_slots.insert(SCRATCH_BASE + key, id);
    id
}

fn scratch_addr<M: Module>(ctx: &mut FnCtx<'_, M>, b: &mut FunctionBuilder, key: usize) -> Value {
    let s = scratch_slot(ctx, b, key);
    b.ins().stack_addr(ctx.ptr(), s, 0)
}

/// Copy 16 bytes from `src` to `dst` (Val move).
fn copy_val(b: &mut FunctionBuilder, dst: Value, src: Value) {
    let lo = b.ins().load(types::I64, MemFlags::new(), src, 0);
    let hi = b.ins().load(types::I64, MemFlags::new(), src, 8);
    b.ins().store(MemFlags::new(), lo, dst, 0);
    b.ins().store(MemFlags::new(), hi, dst, 8);
}

// ---------------------------------------------------------------------------
// ir-rt imports (pointer ABI: every Val is *const Val / *mut Val)
// ---------------------------------------------------------------------------

/// External runtime function kinds: name + signature in one place.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[allow(dead_code)]
enum Rt {
    // prologue
    CheckDepth,
    CheckArity,
    Abort,
    NotAFunctionStub,
    DepthEnter,
    DepthExit,
    // slots
    Clone,
    Release,
    ReadSlot,
    DropSlot,
    // packing
    ValFromInt,
    ValFromFloat,
    ValFromFunc,
    ValInt,
    ValFloat,
    ValBool,
    ValMoved,
    StrConst,
    // checked int ops
    AddI, SubI, MulI, DivI, IntDivI, RemI, NegI,
    // boxed binops
    BinAdd, BinSub, BinMul, BinDiv, BinIntDiv, BinMod, BinPow,
    Concat,
    CmpLt, CmpGt, CmpLe, CmpGe, CmpEq, CmpNe,
    Not, Truthy, Len, Neg,
    Index, SetIndex, GetField, SetField,
    ArrayNew, RecordNew, DeepCopy,
    Print, ToString, ToNumber, ToNumber2, TypeOf, Ipairs,
    StdCall,
    // chunk-global store (Phase 8)
    GAlloc, GGet, GSet,
}

impl Rt {
    fn name(self) -> &'static str {
        match self {
            Rt::CheckDepth => "irrt_check_depth",
            Rt::CheckArity => "irrt_check_arity",
            Rt::Abort => "irrt_abort",
            Rt::NotAFunctionStub => "irrt_not_a_function",
            Rt::DepthEnter => "irrt_depth_enter",
            Rt::DepthExit => "irrt_depth_exit",
            Rt::Clone => "irrt_clone",
            Rt::Release => "irrt_release",
            Rt::ReadSlot => "irrt_read_slot",
            Rt::DropSlot => "irrt_drop",
            Rt::ValFromInt => "irrt_val_from_int",
            Rt::ValFromFloat => "irrt_val_from_float",
            Rt::ValFromFunc => "irrt_val_from_func",
            Rt::ValInt => "irrt_val_int",
            Rt::ValFloat => "irrt_val_float",
            Rt::ValBool => "irrt_val_bool",
            Rt::ValMoved => "irrt_val_moved",
            Rt::StrConst => "irrt_str_const",
            Rt::AddI => "irrt_add_i64",
            Rt::SubI => "irrt_sub_i64",
            Rt::MulI => "irrt_mul_i64",
            Rt::DivI => "irrt_div_i64",
            Rt::IntDivI => "irrt_intdiv_i64",
            Rt::RemI => "irrt_rem_i64",
            Rt::NegI => "irrt_neg_i64",
            Rt::BinAdd => "irrt_bin_add",
            Rt::BinSub => "irrt_bin_sub",
            Rt::BinMul => "irrt_bin_mul",
            Rt::BinDiv => "irrt_bin_div",
            Rt::BinIntDiv => "irrt_bin_intdiv",
            Rt::BinMod => "irrt_bin_mod",
            Rt::BinPow => "irrt_bin_pow",
            Rt::Concat => "irrt_concat",
            Rt::CmpLt => "irrt_cmp_lt",
            Rt::CmpGt => "irrt_cmp_gt",
            Rt::CmpLe => "irrt_cmp_le",
            Rt::CmpGe => "irrt_cmp_ge",
            Rt::CmpEq => "irrt_cmp_eq",
            Rt::CmpNe => "irrt_cmp_ne",
            Rt::Not => "irrt_not",
            Rt::Truthy => "irrt_truthy",
            Rt::Len => "irrt_len",
            Rt::Neg => "irrt_neg",
            Rt::Index => "irrt_index",
            Rt::SetIndex => "irrt_set_index",
            Rt::GetField => "irrt_get_field",
            Rt::SetField => "irrt_set_field",
            Rt::ArrayNew => "irrt_array_new",
            Rt::RecordNew => "irrt_record_new",
            Rt::DeepCopy => "irrt_deep_copy",
            Rt::Print => "irrt_print",
            Rt::ToString => "irrt_tostring",
            Rt::ToNumber => "irrt_tonumber",
            Rt::ToNumber2 => "irrt_tonumber2",
            Rt::TypeOf => "irrt_typeof",
            Rt::Ipairs => "irrt_ipairs",
            Rt::StdCall => "irrt_std",
            Rt::GAlloc => "irrt_galloc",
            Rt::GGet => "irrt_gget",
            Rt::GSet => "irrt_gset",
        }
    }

    fn sig(self, ptr: Type, conv: cranelift::codegen::isa::CallConv) -> Signature {
        use types::*;
        let v = |args: Vec<Type>, ret: Vec<Type>| Signature {
            params: args.iter().map(|t| AbiParam::new(*t)).collect(),
            returns: ret.iter().map(|t| AbiParam::new(*t)).collect(),
            call_conv: conv,
        };
        match self {
            Rt::CheckDepth => v(vec![ptr, I64, I32], vec![]),
            Rt::CheckArity => v(vec![ptr, I64, I64, I32, I32], vec![]),
            Rt::Abort => v(vec![ptr, I64, I32], vec![]),
            Rt::NotAFunctionStub => v(vec![I32], vec![]),
            Rt::DepthEnter | Rt::DepthExit => v(vec![], vec![]),
            // slots / values: pointer ABI (Val passed as *const/*mut)
            Rt::Clone => v(vec![ptr, ptr], vec![]),
            Rt::Release => v(vec![ptr], vec![]),
            Rt::ReadSlot => v(vec![ptr, ptr, I32], vec![]),
            Rt::DropSlot => v(vec![ptr, ptr, I32], vec![]),
            Rt::ValFromInt => v(vec![I64, ptr], vec![]),
            Rt::ValFromFloat => v(vec![F64, ptr], vec![]),
            Rt::ValFromFunc => v(vec![I64, ptr], vec![]),
            Rt::ValInt => v(vec![ptr], vec![I64]),
            Rt::ValFloat => v(vec![ptr], vec![F64]),
            Rt::ValBool => v(vec![ptr], vec![I8]),
            Rt::ValMoved => v(vec![I32, ptr], vec![]),
            Rt::StrConst => v(vec![ptr, I64, ptr], vec![]),
            Rt::AddI | Rt::SubI | Rt::MulI | Rt::DivI | Rt::IntDivI | Rt::RemI => {
                v(vec![I64, I64, I32], vec![I64])
            }
            Rt::NegI => v(vec![I64, I32], vec![I64]),
            Rt::BinAdd
            | Rt::BinSub
            | Rt::BinMul
            | Rt::BinDiv
            | Rt::BinIntDiv
            | Rt::BinMod
            | Rt::BinPow
            | Rt::Concat
            | Rt::CmpLt
            | Rt::CmpGt
            | Rt::CmpLe
            | Rt::CmpGe => v(vec![ptr, ptr, ptr, I32], vec![]),
            Rt::CmpEq | Rt::CmpNe => v(vec![ptr, ptr, ptr], vec![]),
            Rt::Not => v(vec![ptr, ptr], vec![]),
            Rt::Truthy => v(vec![ptr], vec![I8]),
            Rt::Len => v(vec![ptr, I32], vec![I64]),
            Rt::Neg => v(vec![ptr, ptr, I32], vec![]),
            Rt::Index => v(vec![ptr, ptr, ptr, I32], vec![]),
            Rt::SetIndex => v(vec![ptr, ptr, ptr, I32], vec![]),
            Rt::GetField => v(vec![ptr, ptr, ptr, I32], vec![]),
            Rt::SetField => v(vec![ptr, ptr, ptr, I32], vec![]),
            Rt::ArrayNew => v(vec![ptr, I64, ptr, I32], vec![]),
            Rt::RecordNew => v(vec![ptr, I64, ptr, I32], vec![]),
            Rt::DeepCopy => v(vec![ptr, ptr, I32], vec![]),
            Rt::Print => v(vec![ptr, I64], vec![]),
            Rt::ToString | Rt::ToNumber | Rt::TypeOf => v(vec![ptr, ptr], vec![]),
            // tonumber(s, base): (v, base, out) — all pointer ABI
            Rt::ToNumber2 => v(vec![ptr, ptr, ptr], vec![]),
            Rt::Ipairs => v(vec![ptr, ptr, I32], vec![]),
            Rt::StdCall => v(vec![I32, ptr, I64, ptr, I32], vec![]),
            // globals store: galloc(n); gget(i, out, site); gset(i, v)
            Rt::GAlloc => v(vec![I64], vec![]),
            Rt::GGet => v(vec![I64, ptr, I32], vec![]),
            Rt::GSet => v(vec![I64, ptr], vec![]),
        }
    }
}

struct FnCtx<'a, M: Module> {
    mir: &'a MirFn,
    module: &'a mut M,
    _m: std::marker::PhantomData<M>,
    /// Stack slot per MIR local.
    slots: Vec<StackSlot>,
    kinds: Vec<SlotKind>,
    /// Block per MIR block id.
    blocks: Vec<Block>,
    rt_ids: std::collections::HashMap<Rt, FuncId>,
    rt_refs: std::collections::HashMap<Rt, FuncRef>,
    /// User fn id by FuncId; index `funcs.len()` = main.
    user_fns: &'a [FuncId],
    /// This function's name (static data symbol) for panics.
    #[allow(dead_code)]
    name_gv: Option<GlobalValue>,
    name_len: usize,
    sites: &'a mut Sites,
    /// Sized-stack-slot cache for arg/item buffers, by capacity key.
    buf_slots: std::collections::HashMap<usize, StackSlot>,
    /// String-constant symbol ids by name.
    str_ids: std::collections::HashMap<String, DataId>,
    /// (data id, bytes) to define after the function is compiled.
    str_defs: Vec<(DataId, Vec<u8>)>,
    /// Return-value slot for the exit block.
    ret_slot: Option<StackSlot>,
}

/// A local slot's Val address (Boxed kind only).
#[allow(dead_code)]
fn val_slot_addr<M: Module>(ctx: &mut FnCtx<'_, M>, b: &mut FunctionBuilder, l: usize) -> Value {
    ctx.slot_addr(b, l)
}

impl<'a, M: Module> FnCtx<'a, M> {
    fn ptr(&self) -> Type {
        self.module.isa().pointer_type()
    }

    fn rt(&mut self, which: Rt) -> FuncId {
        if let Some(&id) = self.rt_ids.get(&which) {
            return id;
        }
        let sig = which.sig(self.ptr(), self.module.isa().default_call_conv());
        let id = self
            .module
            .declare_function(which.name(), Linkage::Import, &sig)
            .expect("declare rt fn");
        self.rt_ids.insert(which, id);
        id
    }

    /// FuncRef for calling `which` inside the function being built.
    fn rt_ref(&mut self, b: &mut FunctionBuilder, which: Rt) -> FuncRef {
        if let Some(&r) = self.rt_refs.get(&which) {
            return r;
        }
        let id = self.rt(which);
        let r = self.module.declare_func_in_func(id, b.func);
        self.rt_refs.insert(which, r);
        r
    }

    fn kind(&self, l: usize) -> SlotKind {
        self.kinds.get(l).copied().unwrap_or(SlotKind::Boxed)
    }

    fn slot_ty(&self, l: usize) -> Type {
        match self.kind(l) {
            SlotKind::Int => types::I64,
            SlotKind::Float => types::F64,
            SlotKind::Bool => types::I8,
            SlotKind::Boxed => VAL,
        }
    }

    fn slot_addr(&mut self, b: &mut FunctionBuilder, l: usize) -> Value {
        b.ins().stack_addr(self.ptr(), self.slots[l], 0)
    }

    fn load_raw(&mut self, b: &mut FunctionBuilder, l: usize) -> Value {
        let t = self.slot_ty(l);
        let addr = self.slot_addr(b, l);
        b.ins().load(t, MemFlags::new(), addr, 0)
    }

    fn store_raw(&mut self, b: &mut FunctionBuilder, l: usize, v: Value) {
        let addr = self.slot_addr(b, l);
        b.ins().store(MemFlags::new(), v, addr, 0);
    }

    /// Site id for a local's decl span (moved/drop diagnostics).
    fn slot_site(&mut self, l: usize) -> u32 {
        let sp = self
            .mir
            .local_spans
            .get(l)
            .copied()
            .unwrap_or_else(Span::dummy);
        self.sites.intern(sp)
    }

    fn declare_str_const(&mut self, s: &str) -> DataId {
        let name = format!("IRR_S{}", hash_str(s));
        if let Some(&id) = self.str_ids.get(&name) {
            return id;
        }
        let id = self
            .module
            .declare_data(&name, Linkage::Export, false, false)
            .expect("declare str const");
        self.str_defs.push((id, s.as_bytes().to_vec()));
        self.str_ids.insert(name, id);
        id
    }

    /// Read a place into scratch slot `key`, returning its address.
    /// Semantics: locals give a BORROWED value (no refcount change —
    /// callers clone when keeping); field/index reads produce a +1 ref
    /// (the runtime retains, like the interpreter's Rc clone).
    fn place_ptr(&mut self, b: &mut FunctionBuilder, p: &Place, key: usize) -> Value {
        match p {
            Place::Local(l) => match self.kind(*l) {
                SlotKind::Boxed => {
                    // moved-check + borrow: copy slot into scratch, then
                    // read_slot validates (moved -> IR0382)
                    let src = self.slot_addr(b, *l);
                    let dst = scratch_addr(self, b, key);
                    copy_val(b, dst, src);
                    let site = self.slot_site(*l);
                    let site_v = i32imm(b, site);
                    let f = self.rt_ref(b, Rt::ReadSlot);
                    b.ins().call(f, &[dst, dst, site_v]);
                    dst
                }
                SlotKind::Int => {
                    let i = self.load_raw(b, *l);
                    let dst = scratch_addr(self, b, key);
                    store_val_int(b, dst, i);
                    dst
                }
                SlotKind::Float => {
                    let x = self.load_raw(b, *l);
                    let dst = scratch_addr(self, b, key);
                    let f = self.rt_ref(b, Rt::ValFromFloat);
                    b.ins().call(f, &[x, dst]);
                    dst
                }
                SlotKind::Bool => {
                    let v = self.load_raw(b, *l);
                    let dst = scratch_addr(self, b, key);
                    store_val_bool(b, dst, v);
                    dst
                }
            },
            Place::Global(i) => {
                // function-body access to a chunk global: the value
                // lives in the runtime store (main's slots alias it;
                // function bodies have no slot for it)
                let dst = scratch_addr(self, b, key);
                let iv = b.ins().iconst(types::I64, *i as i64);
                let site = self
                    .mir
                    .local_spans
                    .get(*i)
                    .copied()
                    .unwrap_or_else(Span::dummy);
                let site = self.sites.intern(site);
                let site_v = i32imm(b, site);
                let f = self.rt_ref(b, Rt::GGet);
                b.ins().call(f, &[iv, dst, site_v]);
                dst
            }
            Place::Field { base, field, span } => {
                let baddr = self.place_ptr(b, base, key);
                let out = scratch_addr(self, b, key + 1);
                let kaddr = self.key_ptr(b, field);
                let site = self.sites.intern(*span);
                let site_v = i32imm(b, site);
                let f = self.rt_ref(b, Rt::GetField);
                b.ins().call(f, &[baddr, kaddr, out, site_v]);
                out
            }
            Place::Index { base, index, span } => {
                let baddr = self.place_ptr(b, base, key);
                let iaddr = self.place_ptr(b, index, key + 1);
                let out = scratch_addr(self, b, key + 2);
                let site = self.sites.intern(*span);
                let site_v = i32imm(b, site);
                let f = self.rt_ref(b, Rt::Index);
                b.ins().call(f, &[baddr, iaddr, out, site_v]);
                out
            }
        }
    }

    /// Evaluate an operand into scratch `key`, returning the address.
    /// Owned (+1) semantics for heap values: consts allocate fresh;
    /// Copy retains; Move transfers + poisons a boxed local source.
    fn operand_ptr(&mut self, b: &mut FunctionBuilder, o: &Operand, key: usize) -> Value {
        match o {
            Operand::Const(c) => {
                let dst = scratch_addr(self, b, key);
                match c {
                    Const::Nil => store_val_nil(b, dst),
                    Const::Bool(v) => {
                        let w = b.ins().iconst(types::I8, *v as i64);
                        store_val_bool(b, dst, w)
                    }
                    Const::Int(i) => {
                        let n = b.ins().iconst(types::I64, *i);
                        store_val_int(b, dst, n)
                    }
                    Const::Float(x) => {
                        let n = b.ins().f64const(*x);
                        let f = self.rt_ref(b, Rt::ValFromFloat);
                        b.ins().call(f, &[n, dst]);
                    }
                    Const::Str(sd) => {
                        let sid = self.declare_str_const(sd);
                        let gv = self.module.declare_data_in_func(sid, b.func);
                        let base = b.ins().symbol_value(self.ptr(), gv);
                        let len = b.ins().iconst(types::I64, sd.len() as i64);
                        let f = self.rt_ref(b, Rt::StrConst);
                        b.ins().call(f, &[base, len, dst]);
                    }
                    Const::Func(fid) => {
                        let w = b.ins().iconst(types::I64, *fid as i64);
                        let f = self.rt_ref(b, Rt::ValFromFunc);
                        b.ins().call(f, &[w, dst]);
                    }
                }
                dst
            }
            Operand::Copy(p) => {
                // Copy semantics (interpreter Rc): scalars bitwise, heap
                // values +1 ref. The receiver owns the ref.
                let borrowed = self.place_ptr(b, p, key);
                let out = scratch_addr(self, b, key + 8);
                let f = self.rt_ref(b, Rt::Clone);
                b.ins().call(f, &[borrowed, out]);
                out
            }
            Operand::Move(p) => {
                match p {
                    Place::Global(i) => {
                        // moving out of a chunk global (function bodies
                        // always did this; the main chunk's execution
                        // view does too): gget yields a BORROWED value,
                        // so the destination takes its own ref (clone),
                        // and the store gets the moved marker — the old
                        // ref releases inside gset. This is the MIR
                        // interpreter's Move(Global) semantics exactly
                        // (read + poison), which the tree tier has
                        // always had through Res::Global.
                        let borrowed = self.place_ptr(b, p, key);
                        let owned = scratch_addr(self, b, key + 8);
                        let f = self.rt_ref(b, Rt::Clone);
                        b.ins().call(f, &[borrowed, owned]);
                        let sp = self
                            .mir
                            .local_spans
                            .get(*i)
                            .copied()
                            .unwrap_or_else(Span::dummy);
                        let site = self.sites.intern(sp);
                        let site_v = i32imm(b, site);
                        let moved = scratch_addr(self, b, key + 9);
                        let fm = self.rt_ref(b, Rt::ValMoved);
                        b.ins().call(fm, &[site_v, moved]);
                        let iv = b.ins().iconst(types::I64, *i as i64);
                        let fs = self.rt_ref(b, Rt::GSet);
                        b.ins().call(fs, &[iv, moved]);
                        owned
                    }
                    Place::Local(l) => {
                        let v = self.place_ptr(b, p, key);
                        if self.kind(*l) == SlotKind::Boxed {
                            // poison the source slot: moved(site)
                            let sp = p
                                .span()
                                .or_else(|| self.mir.local_spans.get(*l).copied())
                                .unwrap_or_else(Span::dummy);
                            let site = self.sites.intern(sp);
                            let site_v = i32imm(b, site);
                            let dst = self.slot_addr(b, *l);
                            let f = self.rt_ref(b, Rt::ValMoved);
                            b.ins().call(f, &[site_v, dst]);
                        }
                        v
                    }
                    // field/index moves poison through SetField/SetIndex
                    // on the base place, not here
                    Place::Field { .. } | Place::Index { .. } => self.place_ptr(b, p, key),
                }
            }
        }
    }

    /// Release the value in a boxed local (before overwrite / at exit).
    fn release_slot(&mut self, b: &mut FunctionBuilder, l: usize) {
        if self.kind(l) == SlotKind::Boxed {
            let addr = self.slot_addr(b, l);
            let f = self.rt_ref(b, Rt::Release);
            b.ins().call(f, &[addr]);
        }
    }

    /// Write the Val at `src` into the destination place of a
    /// statement. The ref (if any) transfers to the destination.
    fn write_place(&mut self, b: &mut FunctionBuilder, p: &Place, src: Value) {
        match p {
            Place::Global(i) => {
                // release the old store value and store the new one
                // (irrt_gset takes ownership of src's ref)
                let iv = b.ins().iconst(types::I64, *i as i64);
                let f = self.rt_ref(b, Rt::GSet);
                b.ins().call(f, &[iv, src]);
            }
            Place::Local(l) => match self.kind(*l) {
                SlotKind::Int => {
                    let f = self.rt_ref(b, Rt::ValInt);
                    let c = b.ins().call(f, &[src]);
                    let n = b.inst_results(c)[0];
                    self.store_raw(b, *l, n);
                }
                SlotKind::Float => {
                    let f = self.rt_ref(b, Rt::ValFloat);
                    let c = b.ins().call(f, &[src]);
                    let x = b.inst_results(c)[0];
                    self.store_raw(b, *l, x);
                }
                SlotKind::Bool => {
                    let f = self.rt_ref(b, Rt::ValBool);
                    let c = b.ins().call(f, &[src]);
                    let w = b.inst_results(c)[0];
                    self.store_raw(b, *l, w);
                }
                SlotKind::Boxed => {
                    self.release_slot(b, *l);
                    let dst = self.slot_addr(b, *l);
                    copy_val(b, dst, src);
                }
            },
            Place::Field { .. } | Place::Index { .. } => {
                debug_assert!(false, "write_place on projection (unreachable in MIR)");
            }
        }
    }

    /// The interned key pointer for a field name.
    fn key_ptr(&mut self, b: &mut FunctionBuilder, field: &str) -> Value {
        let ki = self.sites.intern_key(field);
        let sym = self
            .module
            .declare_data("IRR_KEYS_PTRS", Linkage::Import, true, false)
            .expect("declare IRR_KEYS_PTRS");
        let gv = self.module.declare_data_in_func(sym, b.func);
        let base = b.ins().symbol_value(self.ptr(), gv);
        let off = b.ins().iconst(
            types::I64,
            (ki as usize * self.ptr().bytes() as usize) as i64,
        );
        let addr = b.ins().iadd(base, off);
        b.ins().load(self.ptr(), MemFlags::new(), addr, 0)
    }

    /// If `place` is an unboxed local, its kind.
    fn place_unboxed_kind(&self, p: &Place) -> Option<SlotKind> {
        match p {
            Place::Local(l) => match self.kind(*l) {
                SlotKind::Boxed => None,
                k => Some(k),
            },
            _ => None,
        }
    }

    /// Stack slot for a Val item buffer of n items (16 bytes each).
    fn item_buf(&mut self, b: &mut FunctionBuilder, n: usize) -> StackSlot {
        let key = n.max(1);
        if let Some(&s) = self.buf_slots.get(&key) {
            return s;
        }
        let ss = StackSlotData::new(StackSlotKind::ExplicitSlot, (key * 16) as u32, 4);
        let id = b.create_sized_stack_slot(ss);
        self.buf_slots.insert(key, id);
        id
    }

    /// Stack slot for a RecPair buffer of n pairs (packed 24-byte
    /// entries, matching ir-rt's RecPair).
    fn pair_buf(&mut self, b: &mut FunctionBuilder, n: usize) -> StackSlot {
        let key = 1024 + n.max(1); // distinct namespace from item bufs
        if let Some(&s) = self.buf_slots.get(&key) {
            return s;
        }
        let size = (n.max(1) * 24) as u32;
        let ss = StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3);
        let id = b.create_sized_stack_slot(ss);
        self.buf_slots.insert(key, id);
        id
    }
}

fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 1469598103934665603;
    for byte in s.bytes() {
        h ^= byte as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

// ---------------------------------------------------------------------------
// statement emission
// ---------------------------------------------------------------------------

fn emit_stmt<M: Module>(ctx: &mut FnCtx<'_, M>, b: &mut FunctionBuilder, s: &Stmt) {
    match s {
        Stmt::Assign { place, value, .. } => {
            // the main chunk compiles from its execution view (global
            // slots as Place::Global — see lower::main_for_execution),
            // so globals live ONLY in the runtime store here; there is
            // no slot mirroring to keep in sync
            let v = ctx.operand_ptr(b, value, 100);
            ctx.write_place(b, place, v);
        }
        Stmt::GetField { place, base, field, span } => {
            let baddr = ctx.place_ptr(b, base, 100);
            let out = scratch_addr(ctx, b, 101);
            let kaddr = ctx.key_ptr(b, field);
            let site = ctx.sites.intern(*span);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::GetField);
            b.ins().call(f, &[baddr, kaddr, out, site_v]);
            ctx.write_place(b, place, out);
        }
        Stmt::GetIndex { place, base, index, span } => {
            let baddr = ctx.place_ptr(b, base, 100);
            let iaddr = ctx.operand_ptr(b, index, 101);
            let out = scratch_addr(ctx, b, 102);
            let site = ctx.sites.intern(*span);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::Index);
            b.ins().call(f, &[baddr, iaddr, out, site_v]);
            ctx.write_place(b, place, out);
        }
        Stmt::SetField { base, field, value, span } => {
            let baddr = ctx.place_ptr(b, base, 100);
            let kaddr = ctx.key_ptr(b, field);
            let v = ctx.operand_ptr(b, value, 101);
            let site = ctx.sites.intern(*span);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::SetField);
            b.ins().call(f, &[baddr, kaddr, v, site_v]);
        }
        Stmt::SetIndex { base, index, value, span } => {
            let baddr = ctx.place_ptr(b, base, 100);
            let iaddr = ctx.operand_ptr(b, index, 101);
            let v = ctx.operand_ptr(b, value, 102);
            let site = ctx.sites.intern(*span);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::SetIndex);
            b.ins().call(f, &[baddr, iaddr, v, site_v]);
        }
        Stmt::Bin { place, op, lhs, rhs, span } => {
            let site = ctx.sites.intern(*span);
            match ctx.place_unboxed_kind(place) {
                Some(SlotKind::Int) if !matches!(op, BinOp::Pow) => {
                    let l = operand_i64(ctx, b, lhs);
                    let r = operand_i64(ctx, b, rhs);
                    let which = match op {
                        BinOp::Add => Rt::AddI,
                        BinOp::Sub => Rt::SubI,
                        BinOp::Mul => Rt::MulI,
                        BinOp::Div => Rt::DivI,
                        BinOp::IntDiv => Rt::IntDivI,
                        BinOp::Mod => Rt::RemI,
                        _ => unreachable!("filtered above"),
                    };
                    let site_v = i32imm(b, site);
                    let f = ctx.rt_ref(b, which);
                    let call = b.ins().call(f, &[l, r, site_v]);
                    let out = b.inst_results(call)[0];
                    if let Place::Local(l) = place {
                        ctx.store_raw(b, *l, out);
                    }
                }
                Some(SlotKind::Float) if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) => {
                    let l = operand_f64(ctx, b, lhs);
                    let r = operand_f64(ctx, b, rhs);
                    let out = match op {
                        BinOp::Add => b.ins().fadd(l, r),
                        BinOp::Sub => b.ins().fsub(l, r),
                        BinOp::Mul => b.ins().fmul(l, r),
                        _ => b.ins().fdiv(l, r),
                    };
                    if let Place::Local(l) = place {
                        ctx.store_raw(b, *l, out);
                    }
                }
                _ => emit_bin_boxed(ctx, b, place, op, lhs, rhs, site),
            }
        }
        Stmt::Un { place, op, operand, span } => {
            let site = ctx.sites.intern(*span);
            match (op, ctx.place_unboxed_kind(place)) {
                (UnOp::Neg, Some(SlotKind::Int)) => {
                    let v = operand_i64(ctx, b, operand);
                    let site_v = i32imm(b, site);
                    let f = ctx.rt_ref(b, Rt::NegI);
                    let c = b.ins().call(f, &[v, site_v]);
                    let out = b.inst_results(c)[0];
                    if let Place::Local(l) = place {
                        ctx.store_raw(b, *l, out);
                    }
                }
                (UnOp::Neg, Some(SlotKind::Float)) => {
                    let v = operand_f64(ctx, b, operand);
                    let out = b.ins().fneg(v);
                    if let Place::Local(l) = place {
                        ctx.store_raw(b, *l, out);
                    }
                }
                (UnOp::Not, Some(SlotKind::Bool)) => {
                    let v = operand_bool(ctx, b, operand);
                    // logical not: `v == 0`. (A bitwise bnot of i8 1
                    // leaves 0b11111110, which reads back as true —
                    // `not x` printed `true` for every x.)
                    let inv = b.ins().icmp_imm(IntCC::Equal, v, 0);
                    if let Place::Local(l) = place {
                        ctx.store_raw(b, *l, inv);
                    }
                }
                (UnOp::Len, _) => {
                    // #v -> i64 (or boxed int). `#` borrows its operand
                    // (interpreter read), so no Clone here: place_ptr.
                    // A CONST operand is allocated fresh by operand_ptr
                    // and released after the read-only call.
                    let owned = operand.place().is_none();
                    let v = match operand.place() {
                        Some(p) => ctx.place_ptr(b, p, 100),
                        None => ctx.operand_ptr(b, operand, 100),
                    };
                    let site_v = i32imm(b, site);
                    let f = ctx.rt_ref(b, Rt::Len);
                    let c = b.ins().call(f, &[v, site_v]);
                    let n = b.inst_results(c)[0];
                    if owned {
                        let rf = ctx.rt_ref(b, Rt::Release);
                        b.ins().call(rf, &[v]);
                    }
                    match ctx.place_unboxed_kind(place) {
                        Some(SlotKind::Int) => {
                            if let Place::Local(l) = place {
                                ctx.store_raw(b, *l, n);
                            }
                        }
                        _ => {
                            let out = scratch_addr(ctx, b, 101);
                            store_val_int(b, out, n);
                            ctx.write_place(b, place, out);
                        }
                    }
                }
                _ => {
                    match op {
                        // boxed `not`: irrt_not(v, out) — Lua truthiness
                        // (nil/false falsy, everything else truthy)
                        UnOp::Not => {
                            let v = ctx.operand_ptr(b, operand, 100);
                            let out = scratch_addr(ctx, b, 101);
                            let f = ctx.rt_ref(b, Rt::Not);
                            b.ins().call(f, &[v, out]);
                            // not only READS its operand: release the
                            // owned operand_ptr value after the call
                            let rf = ctx.rt_ref(b, Rt::Release);
                            b.ins().call(rf, &[v]);
                            ctx.write_place(b, place, out);
                        }
                        _ => {
                            let v = ctx.operand_ptr(b, operand, 100);
                            let out = scratch_addr(ctx, b, 101);
                            let site_v = i32imm(b, site);
                            let f = ctx.rt_ref(b, Rt::Neg);
                            b.ins().call(f, &[v, out, site_v]);
                            // same read-only-callee release as `not`
                            let rf = ctx.rt_ref(b, Rt::Release);
                            b.ins().call(rf, &[v]);
                            ctx.write_place(b, place, out);
                        }
                    }
                }
            }
        }
        Stmt::Concat { place, lhs, rhs, span } => {
            let site = ctx.sites.intern(*span);
            let l = ctx.operand_ptr(b, lhs, 100);
            let r = ctx.operand_ptr(b, rhs, 101);
            let out = scratch_addr(ctx, b, 102);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::Concat);
            b.ins().call(f, &[l, r, out, site_v]);
            // concat only READS its operands (it allocates the joined
            // string fresh): release the owned operand_ptr values after
            // the call (string clones' leaks were invisible — str_const
            // and concat allocate under the MAX alloc-site the leak
            // report exempts — but the refs lived to exit all the same)
            {
                let rf = ctx.rt_ref(b, Rt::Release);
                b.ins().call(rf, &[l]);
                b.ins().call(rf, &[r]);
            }
            ctx.write_place(b, place, out);
        }
        Stmt::Cmp { place, op, lhs, rhs, span } => {
            let site = ctx.sites.intern(*span);
            let l = ctx.operand_ptr(b, lhs, 100);
            let r = ctx.operand_ptr(b, rhs, 101);
            let out = scratch_addr(ctx, b, 102);
            let which = match op {
                BinOp::Eq => Rt::CmpEq,
                BinOp::Ne => Rt::CmpNe,
                BinOp::Lt => Rt::CmpLt,
                BinOp::Gt => Rt::CmpGt,
                BinOp::Le => Rt::CmpLe,
                BinOp::Ge => Rt::CmpGe,
                _ => unreachable!("Cmp only carries comparison ops"),
            };
            let f = ctx.rt_ref(b, which);
            if matches!(op, BinOp::Eq | BinOp::Ne) {
                b.ins().call(f, &[l, r, out]);
            } else {
                let site_v = i32imm(b, site);
                b.ins().call(f, &[l, r, out, site_v]);
            }
            // the comparison only READS its operands, but operand_ptr
            // produced OWNED values (Copy = +1 clone, Const = fresh
            // allocation): release them after the call or their refs
            // live to exit — observable as IR0620 for arrays/records
            // (the 5b leak audit found it; tree/MIR borrow instead and
            // exit 0). Fixed in 5c: the native tier now matches.
            {
                let rf = ctx.rt_ref(b, Rt::Release);
                b.ins().call(rf, &[l]);
                b.ins().call(rf, &[r]);
            }
            // comparison result is a bool Val; if the destination is a
            // Bool slot, unbox it
            if let Some(SlotKind::Bool) = ctx.place_unboxed_kind(place) {
                let f = ctx.rt_ref(b, Rt::ValBool);
                let c = b.ins().call(f, &[out]);
                let w = b.inst_results(c)[0];
                if let Place::Local(l) = place {
                    ctx.store_raw(b, *l, w);
                }
            } else {
                ctx.write_place(b, place, out);
            }
        }
        Stmt::DeepCopy { place, base, span } => {
            let site = ctx.sites.intern(*span);
            // deep copy READS the base (the interpreter borrows it);
            // borrowing avoids an unbalanced clone when the base is a
            // Copy operand (ipairs snapshots: `items = copy(xs)`).
            // A CONST base is allocated fresh by operand_ptr and
            // released after the read-only call.
            let owned = base.place().is_none();
            let v = match base.place() {
                Some(p) => ctx.place_ptr(b, p, 100),
                None => ctx.operand_ptr(b, base, 100),
            };
            let out = scratch_addr(ctx, b, 101);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::DeepCopy);
            b.ins().call(f, &[v, out, site_v]);
            if owned {
                let rf = ctx.rt_ref(b, Rt::Release);
                b.ins().call(rf, &[v]);
            }
            ctx.write_place(b, place, out);
        }
        Stmt::Array { place, items, span } => {
            let site = ctx.sites.intern(*span);
            let buf_slot = ctx.item_buf(b, items.len());
            let ptr_ty = ctx.ptr();
            let buf = b.ins().stack_addr(ptr_ty, buf_slot, 0);
            for (i, o) in items.iter().enumerate() {
                let off = b.ins().iconst(types::I64, (i * 16) as i64);
                let addr = b.ins().iadd(buf, off);
                let v = ctx.operand_ptr(b, o, 100);
                copy_val(b, addr, v);
            }
            let n = b.ins().iconst(types::I64, items.len() as i64);
            let out = scratch_addr(ctx, b, 101);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::ArrayNew);
            b.ins().call(f, &[buf, n, out, site_v]);
            ctx.write_place(b, place, out);
        }
        Stmt::Record { place, fields, span } => {
            let site = ctx.sites.intern(*span);
            let buf_slot = ctx.pair_buf(b, fields.len());
            let ptr_ty = ctx.ptr();
            let buf = b.ins().stack_addr(ptr_ty, buf_slot, 0);
            for (i, (name, o)) in fields.iter().enumerate() {
                let kaddr = ctx.key_ptr(b, name);
                // RecPair { key: u64, val: Val } — packed 24-byte
                // entries: key at +0, val at +8
                let off = b.ins().iconst(types::I64, (i * 24) as i64);
                let base = b.ins().iadd(buf, off);
                b.ins().store(MemFlags::new(), kaddr, base, 0);
                let off8 = b.ins().iconst(types::I64, 8);
                let vaddr = b.ins().iadd(base, off8);
                let v = ctx.operand_ptr(b, o, 100);
                copy_val(b, vaddr, v);
            }
            let n = b.ins().iconst(types::I64, fields.len() as i64);
            let out = scratch_addr(ctx, b, 101);
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::RecordNew);
            b.ins().call(f, &[buf, n, out, site_v]);
            ctx.write_place(b, place, out);
        }
        Stmt::Len { place, operand, span } => {
            let site = ctx.sites.intern(*span);
            // `#xs` borrows the operand (interpreter read): no Clone.
            // A CONST operand has no place to borrow — operand_ptr
            // allocates it fresh, and len only READS it, so the
            // statement releases it after the call.
            let owned = operand.place().is_none();
            let v = match operand.place() {
                Some(p) => ctx.place_ptr(b, p, 100),
                None => ctx.operand_ptr(b, operand, 100),
            };
            let site_v = i32imm(b, site);
            let f = ctx.rt_ref(b, Rt::Len);
            let c = b.ins().call(f, &[v, site_v]);
            let n = b.inst_results(c)[0];
            if owned {
                let rf = ctx.rt_ref(b, Rt::Release);
                b.ins().call(rf, &[v]);
            }
            if let Some(SlotKind::Int) = ctx.place_unboxed_kind(place) {
                if let Place::Local(l) = place {
                    ctx.store_raw(b, *l, n);
                }
            } else {
                let out = scratch_addr(ctx, b, 101);
                store_val_int(b, out, n);
                ctx.write_place(b, place, out);
            }
        }
        Stmt::Drop(p, span) => {
            let site = ctx.sites.intern(*span);
            match p {
                Place::Local(l) => {
                    if ctx.kind(*l) == SlotKind::Boxed {
                        let addr = ctx.slot_addr(b, *l);
                        let out = scratch_addr(ctx, b, 100);
                        let site_v = i32imm(b, site);
                        let f = ctx.rt_ref(b, Rt::DropSlot);
                        b.ins().call(f, &[addr, out, site_v]);
                        let dst = ctx.slot_addr(b, *l);
                        let v = scratch_addr(ctx, b, 100);
                        let _ = dst;
                        let _ = v;
                        // write moved marker back into the slot
                        let moved = scratch_addr(ctx, b, 100);
                        copy_val(b, addr, moved);
                    }
                }
                Place::Field { base, field, .. } => {
                    let baddr = ctx.place_ptr(b, base, 100);
                    let kaddr = ctx.key_ptr(b, field);
                    let moved = scratch_addr(ctx, b, 101);
                    let site_v = i32imm(b, site);
                    let f = ctx.rt_ref(b, Rt::ValMoved);
                    b.ins().call(f, &[site_v, moved]);
                    let sf = ctx.rt_ref(b, Rt::SetField);
                    b.ins().call(sf, &[baddr, kaddr, moved, site_v]);
                }
                Place::Index { base, index, .. } => {
                    let baddr = ctx.place_ptr(b, base, 100);
                    let iaddr = ctx.place_ptr(b, index, 101);
                    let moved = scratch_addr(ctx, b, 102);
                    let site_v = i32imm(b, site);
                    let f = ctx.rt_ref(b, Rt::ValMoved);
                    b.ins().call(f, &[site_v, moved]);
                    let sf = ctx.rt_ref(b, Rt::SetIndex);
                    b.ins().call(sf, &[baddr, iaddr, moved, site_v]);
                }
                Place::Global(i) => {
                    // drop a global: write the moved marker into the
                    // store (the old value's ref releases inside gset)
                    let moved = scratch_addr(ctx, b, 100);
                    let site_v = i32imm(b, site);
                    let f = ctx.rt_ref(b, Rt::ValMoved);
                    b.ins().call(f, &[site_v, moved]);
                    let iv = b.ins().iconst(types::I64, *i as i64);
                    let gs = ctx.rt_ref(b, Rt::GSet);
                    b.ins().call(gs, &[iv, moved]);
                }
            }
        }
        Stmt::Call { place, callee, args, span } => {
            emit_call(ctx, b, place, callee, args, *span);
        }
        Stmt::Use(o, _) => {
            let v = ctx.operand_ptr(b, o, 100);
            let f = ctx.rt_ref(b, Rt::Release);
            b.ins().call(f, &[v]);
        }
    }
}

fn emit_bin_boxed<M: Module>(
    ctx: &mut FnCtx<'_, M>,
    b: &mut FunctionBuilder,
    place: &Place,
    op: &BinOp,
    lhs: &Operand,
    rhs: &Operand,
    site: u32,
) {
    // No post-call release of l/r here (unlike Cmp/Concat/Un/Len):
    // the type checker only lets NUMBERS reach Bin, and scalar Vals
    // carry no refs — operand_ptr's clone is a bitwise copy. If a
    // future typing change ever admits refcounted operands, this arm
    // needs the same read-only-callee release.
    let l = ctx.operand_ptr(b, lhs, 100);
    let r = ctx.operand_ptr(b, rhs, 101);
    let out = scratch_addr(ctx, b, 102);
    let which = match op {
        BinOp::Add => Rt::BinAdd,
        BinOp::Sub => Rt::BinSub,
        BinOp::Mul => Rt::BinMul,
        BinOp::Div => Rt::BinDiv,
        BinOp::IntDiv => Rt::BinIntDiv,
        BinOp::Mod => Rt::BinMod,
        BinOp::Pow => Rt::BinPow,
        _ => unreachable!("non-arith in Bin"),
    };
    let site_v = i32imm(b, site);
    let f = ctx.rt_ref(b, which);
    b.ins().call(f, &[l, r, out, site_v]);
    ctx.write_place(b, place, out);
}

/// Operand as a raw i64 (unboxed Int fast path).
fn operand_i64<M: Module>(ctx: &mut FnCtx<'_, M>, b: &mut FunctionBuilder, o: &Operand) -> Value {
    match o {
        Operand::Const(Const::Int(i)) => b.ins().iconst(types::I64, *i),
        Operand::Const(Const::Bool(v)) => b.ins().iconst(types::I64, *v as i64),
        Operand::Const(Const::Nil) => b.ins().iconst(types::I64, 0),
        Operand::Const(Const::Float(f)) => b.ins().iconst(types::I64, *f as i64),
        Operand::Copy(p) | Operand::Move(p) => match p {
            Place::Local(l) if ctx.kind(*l) == SlotKind::Int => ctx.load_raw(b, *l),
            other => {
                let v = ctx.place_ptr(b, other, 100);
                let f = ctx.rt_ref(b, Rt::ValInt);
                let c = b.ins().call(f, &[v]);
                b.inst_results(c)[0]
            }
        },
        _ => unreachable!("string in int path"),
    }
}

fn operand_f64<M: Module>(ctx: &mut FnCtx<'_, M>, b: &mut FunctionBuilder, o: &Operand) -> Value {
    match o {
        Operand::Const(Const::Float(f)) => b.ins().f64const(*f),
        Operand::Const(Const::Int(i)) => b.ins().f64const(*i as f64),
        Operand::Copy(p) | Operand::Move(p) => match p {
            Place::Local(l) if ctx.kind(*l) == SlotKind::Float => ctx.load_raw(b, *l),
            other => {
                let v = ctx.place_ptr(b, other, 100);
                let f = ctx.rt_ref(b, Rt::ValFloat);
                let c = b.ins().call(f, &[v]);
                b.inst_results(c)[0]
            }
        },
        _ => unreachable!("non-number in float path"),
    }
}

fn operand_bool<M: Module>(ctx: &mut FnCtx<'_, M>, b: &mut FunctionBuilder, o: &Operand) -> Value {
    match o {
        Operand::Const(Const::Bool(v)) => b.ins().iconst(types::I8, *v as i64),
        // Lua truthiness: nil and false are falsy, everything else
        // (including int 0) is truthy — non-bool constants have a
        // compile-time truthiness. `not 1` used to hit the fallback
        // below and panic the compiler.
        Operand::Const(Const::Nil) => b.ins().iconst(types::I8, 0),
        Operand::Const(_) => b.ins().iconst(types::I8, 1),
        Operand::Copy(p) | Operand::Move(p) => match p {
            Place::Local(l) if ctx.kind(*l) == SlotKind::Bool => ctx.load_raw(b, *l),
            other => {
                let v = ctx.place_ptr(b, other, 100);
                let f = ctx.rt_ref(b, Rt::ValBool);
                let c = b.ins().call(f, &[v]);
                b.inst_results(c)[0]
            }
        },
    }
}

// ---------------------------------------------------------------------------
// calls
// ---------------------------------------------------------------------------

/// The user-function signature: (argc: i32, argv: *const Val) -> nil.
/// The return value is written through a third parameter `ret:
/// *mut Val` (pointer ABI; see Rt notes).
fn emit_call<M: Module>(
    ctx: &mut FnCtx<'_, M>,
    b: &mut FunctionBuilder,
    place: &Place,
    callee: &Callee,
    args: &[Operand],
    span: Span,
) {
    let site = ctx.sites.intern(span);
    // build the argv buffer. Ownership by callee kind:
    // - user functions and `print` CONSUME args (Copy operands are
    //   cloned +1 and the callee releases them; Move transfers);
    // - `copy`/`tostring`/`tonumber`/`type_of`/`ipairs` READ their
    //   argument (the interpreter borrows) — place reads, no clone.
    let borrows = matches!(
        callee,
        Callee::Builtin(
            Builtin::Copy
                | Builtin::Iter
                | Builtin::ToString
                | Builtin::ToNumber
                | Builtin::TypeOf
        ) | Callee::Std(_)
    );
    let n = args.len();
    let buf_slot = ctx.item_buf(b, n);
    let ptr_ty = ctx.ptr();
    let buf = b.ins().stack_addr(ptr_ty, buf_slot, 0);
    for (i, o) in args.iter().enumerate() {
        let off = b.ins().iconst(types::I64, (i * 16) as i64);
        let addr = b.ins().iadd(buf, off);
        let v = if borrows {
            match o.place() {
                Some(p) => ctx.place_ptr(b, p, 100),
                None => ctx.operand_ptr(b, o, 100),
            }
        } else {
            ctx.operand_ptr(b, o, 100)
        };
        copy_val(b, addr, v);
    }
    let argc = b.ins().iconst(types::I32, n as i64);

    match callee {
        Callee::Std(f) => {
            // irrt_std(fn_id, argv, argc, out, site). Args are
            // borrowed (the std host clones what it keeps); the out
            // Val's refs transfer to the destination place.
            let fid_v = i32imm(b, f.discriminant() as u32);
            let argc_v = b.ins().iconst(types::I64, n as i64);
            let out = scratch_addr(ctx, b, 104);
            let site_v = i32imm(b, site);
            let fref = ctx.rt_ref(b, Rt::StdCall);
            b.ins().call(fref, &[fid_v, buf, argc_v, out, site_v]);
            ctx.write_place(b, place, out);
        }
        Callee::Func(fid) => {
            if *fid == usize::MAX {
                let site_v = i32imm(b, site);
                let f = ctx.rt_ref(b, Rt::NotAFunctionStub);
                b.ins().call(f, &[site_v]);
                let out = scratch_addr(ctx, b, 100);
                store_val_nil(b, out);
                ctx.write_place(b, place, out);
                return;
            }
            let target = ctx.user_fns[*fid];
            let fref = ctx.module.declare_func_in_func(target, b.func);
            // ret goes through a scratch slot (pointer ABI)
            let ret = scratch_addr(ctx, b, 104);
            b.ins().call(fref, &[argc, buf, ret]);
            ctx.write_place(b, place, ret);
        }
        Callee::Builtin(bi) => match bi {
            Builtin::Print => {
                let count = b.ins().iconst(types::I64, n as i64);
                let f = ctx.rt_ref(b, Rt::Print);
                b.ins().call(f, &[buf, count]);
                let out = scratch_addr(ctx, b, 100);
                store_val_nil(b, out);
                ctx.write_place(b, place, out);
            }
            Builtin::ToString => {
                let out = scratch_addr(ctx, b, 101);
                let f = ctx.rt_ref(b, Rt::ToString);
                b.ins().call(f, &[buf, out]);
                ctx.write_place(b, place, out);
            }
            Builtin::ToNumber => {
                let out = scratch_addr(ctx, b, 101);
                if n == 2 {
                    // F0: the 2-arg entry is selected ONLY when argc
                    // is 2 — argv[1] (the base Val, 16-byte stride)
                    // rides along as the second pointer. 1-arg calls
                    // keep emitting the unchanged irrt_tonumber.
                    let off = b.ins().iconst(types::I64, 16);
                    let base = b.ins().iadd(buf, off);
                    let f = ctx.rt_ref(b, Rt::ToNumber2);
                    b.ins().call(f, &[buf, base, out]);
                } else {
                    let f = ctx.rt_ref(b, Rt::ToNumber);
                    b.ins().call(f, &[buf, out]);
                }
                ctx.write_place(b, place, out);
            }
            Builtin::TypeOf => {
                let out = scratch_addr(ctx, b, 101);
                let f = ctx.rt_ref(b, Rt::TypeOf);
                b.ins().call(f, &[buf, out]);
                ctx.write_place(b, place, out);
            }
            Builtin::Iter => {
                let out = scratch_addr(ctx, b, 101);
                let site_v = i32imm(b, site);
                let f = ctx.rt_ref(b, Rt::Ipairs);
                b.ins().call(f, &[buf, out, site_v]);
                ctx.write_place(b, place, out);
            }
            Builtin::Copy => {
                // copy(x): pure borrow of the single argument — no argv
                // buffer, no clone (the interpreter reads x and
                // allocates fresh). This is the exact semantic and
                // sidesteps any buffer-lifetime refs.
                let arg = args
                    .first()
                    .and_then(|o| o.place())
                    .map(|p| ctx.place_ptr(b, p, 101))
                    .unwrap_or_else(|| {
                        let z = scratch_addr(ctx, b, 101);
                        store_val_nil(b, z);
                        z
                    });
                let out = scratch_addr(ctx, b, 102);
                let site_v = i32imm(b, site);
                let f = ctx.rt_ref(b, Rt::DeepCopy);
                b.ins().call(f, &[arg, out, site_v]);
                ctx.write_place(b, place, out);
            }
        },
    }
}


// function bodies
// ---------------------------------------------------------------------------

/// Compile one MIR function into `module`.
///
/// The emitted shape:
/// ```text
/// fn irrN(argc: i32, argv: *const Val) -> Val {
///     if argc != NPARAMS { irrt_check_arity(name, NPARAMS, argc, decl_site) }
///     irrt_check_depth(name_ptr, name_len, decl_site)
///     irrt_depth_enter()
///     slots = zeroed locals
///     slots[params[i]] = argv[i]        // refs transfer to the frame
///     <body blocks>
/// exit:
///     release every boxed slot          // frame drop, reverse order
///     irrt_depth_exit()
///     return ret
/// }
/// ```
///
/// Panics inside the body call `ir-rt` helpers that print and
/// `exit(101)`, so "unwind" paths never return to this function.
fn compile_fn<M: Module>(
    module: &mut M,
    mir: &MirFn,
    user_fns: &[FuncId],
    sites: &mut Sites,
    idx: usize,
    is_main: bool,
    n_globals: usize,
    defined_data: &mut std::collections::HashSet<cranelift_module::DataId>,
) {
    let ptr = module.isa().pointer_type();
    let conv = module.isa().default_call_conv();

    // --- declare: (argc: i32, argv: *const Val, ret: *mut Val) ---
    let sig = Signature {
        params: vec![AbiParam::new(types::I32), AbiParam::new(ptr), AbiParam::new(ptr)],
        returns: vec![],
        call_conv: conv,
    };
    let name = if is_main { "irr_main".to_string() } else { format!("irrf_{idx}") };
    let fid = module
        .declare_function(&name, Linkage::Export, &sig)
        .expect("declare user fn");

    // --- context ---
    let kinds: Vec<SlotKind> = (0..mir.local_names.len())
        .map(|i| {
            mir.local_tys
                .get(i)
                .map(slot_kind)
                .unwrap_or(SlotKind::Boxed)
        })
        .collect();

    // The ISA (shared, cloned handle) so compile_and_emit can run while
    // ctx still borrows module mutably.
    let mut ctx = FnCtx {
        mir,
        module,
        _m: std::marker::PhantomData,
        slots: Vec::new(),
        kinds,
        blocks: Vec::new(),
        rt_ids: std::collections::HashMap::new(),
        rt_refs: std::collections::HashMap::new(),
        user_fns,
        name_gv: None,
        name_len: mir.name.len(),
        sites,
        buf_slots: std::collections::HashMap::new(),
        str_ids: std::collections::HashMap::new(),
        str_defs: Vec::new(),
        ret_slot: None,
    };

    let mut fbc = FunctionBuilderContext::new();
    let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig.clone());
    {
        let mut b = FunctionBuilder::new(&mut func, &mut fbc);

        // local slots
        for k in ctx.kinds.iter() {
            let size: u32 = match k {
                SlotKind::Int => 8,
                SlotKind::Float => 8,
                SlotKind::Bool => 1,
                SlotKind::Boxed => 16,
            };
            let ss = StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3);
            let id = b.create_sized_stack_slot(ss);
            ctx.slots.push(id);
        }

        // prologue block (entry): function params live here
        let prologue_blk = b.create_block();
        // body blocks
        for _ in 0..mir.blocks.len() {
            ctx.blocks.push(b.create_block());
        }
        // exit block for normal returns (release + depth exit)
        let exit_blk = b.create_block();
        // a block for the returned value: pass via stack slot (simplest)
        let ret_ss =
            b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 3));
        ctx.ret_slot = Some(ret_ss);

        // --- entry (prologue) block: arity + depth + param unpack ---
        // The entry block's params ARE the function arguments.
        b.switch_to_block(prologue_blk);
        b.append_block_params_for_function_params(prologue_blk);
        let args = b.block_params(prologue_blk).to_vec();
        let argc = args[0];
        let argv = args[1];
        let retv = args[2];

        // arity check (skipped when 0 params AND argc is always 0:
        // still emitted for directness; const argc folds it away)
        let nparams = mir.params.len();
        {
            // name bytes as static data
            let data_name = format!("IRR_FNNAME_{idx}");
            let sid = ctx
                .module
                .declare_data(&data_name, Linkage::Export, false, false)
                .expect("declare fn name");
            ctx.str_defs.push((sid, mir.name.as_bytes().to_vec()));
            let gv = ctx.module.declare_data_in_func(sid, b.func);
            let base = b.ins().symbol_value(ptr, gv);
            let len = b.ins().iconst(types::I64, ctx.name_len as i64);
            let decl_site = ctx.sites.intern(mir_span_of(mir));
            let f = ctx.rt_ref(&mut b, Rt::CheckDepth);
            // depth first (matches interpreter order: depth check
            // happens before the frame exists; arity at the CALL —
            // but both report the same shape; check depth with the
            // decl site, then arity)
            let dsite = i32imm(&mut b, decl_site);
            b.ins().call(f, &[base, len, dsite]);
            if nparams > 0 {
                let want32 = b.ins().iconst(types::I32, nparams as i64);
                let bad = b.ins().icmp(IntCC::NotEqual, argc, want32);
                let ok_blk = b.create_block();
                let arity_blk = b.create_block();
                b.ins().brif(bad, arity_blk, &[], ok_blk, &[]);
                // arity_blk: call irrt_check_arity (exits on mismatch).
                // sig: (name_ptr, name_len: i64, want: i64, argc: i32, site: i32)
                b.switch_to_block(arity_blk);
                {
                    let f_arity = ctx.rt_ref(&mut b, Rt::CheckArity);
                    let dsite = i32imm(&mut b, decl_site);
                    let want64 = b.ins().uextend(types::I64, want32);
                    b.ins().call(f_arity, &[base, len, want64, argc, dsite]);
                    b.ins().jump(ok_blk, &[]);
                }
                b.switch_to_block(ok_blk);
            }
        }
        // If nparams == 0 the prologue never branched: the current open
        // block is still blocks[0] and the body continues in it. If it
        // DID branch (ok_blk open), seal it with a jump into the entry
        // body block so the body loop can switch into blocks[0].

        // depth enter AFTER the checks (the callee increments)
        {
            let f = ctx.rt_ref(&mut b, Rt::DepthEnter);
            b.ins().call(f, &[]);
        }

        // zero all slots first (interpreter frames start as Nil);
        // boxed slots hold a nil Val, scalars hold 0
        for l in 0..ctx.slots.len() {
            match ctx.kind(l) {
                SlotKind::Int => {
                    let z = b.ins().iconst(types::I64, 0);
                    ctx.store_raw(&mut b, l, z);
                }
                SlotKind::Float => {
                    let z = b.ins().f64const(0.0);
                    ctx.store_raw(&mut b, l, z);
                }
                SlotKind::Bool => {
                    let z = b.ins().iconst(types::I8, 0);
                    ctx.store_raw(&mut b, l, z);
                }
                SlotKind::Boxed => {
                    let addr = ctx.slot_addr(&mut b, l);
                    store_val_nil(&mut b, addr);
                }
            }
        }

        // unpack params: argv[i] -> slots[params[i]] (refs transfer)
        for (i, &pl) in mir.params.iter().enumerate() {
            let off = b.ins().iconst(types::I64, (i * 16) as i64);
            let src = b.ins().iadd(argv, off);
            match ctx.kind(pl) {
                SlotKind::Boxed => {
                    let dst = ctx.slot_addr(&mut b, pl);
                    copy_val(&mut b, dst, src);
                }
                SlotKind::Int => {
                    let f = ctx.rt_ref(&mut b, Rt::ValInt);
                    let c = b.ins().call(f, &[src]);
                    let n = b.inst_results(c)[0];
                    ctx.store_raw(&mut b, pl, n);
                }
                SlotKind::Float => {
                    let f = ctx.rt_ref(&mut b, Rt::ValFloat);
                    let c = b.ins().call(f, &[src]);
                    let x = b.inst_results(c)[0];
                    ctx.store_raw(&mut b, pl, x);
                }
                SlotKind::Bool => {
                    let f = ctx.rt_ref(&mut b, Rt::ValBool);
                    let c = b.ins().call(f, &[src]);
                    let w = b.inst_results(c)[0];
                    ctx.store_raw(&mut b, pl, w);
                }
            }
        }

        // main chunk: size the runtime global store up front (the
        // chunk's execution view and every function body address it
        // through Place::Global; irrt_gset also grows on demand)
        if is_main && n_globals > 0 {
            let f = ctx.rt_ref(&mut b, Rt::GAlloc);
            let n = b.ins().iconst(types::I64, n_globals as i64);
            b.ins().call(f, &[n]);
        }

        // seal the prologue: jump into the first body block
        b.ins().jump(ctx.blocks[0], &[]);

        // --- body blocks ---
        for (bi, blk) in mir.blocks.iter().enumerate() {
            b.switch_to_block(ctx.blocks[bi]);
            for s in &blk.stmts {
                emit_stmt(&mut ctx, &mut b, s);
            }
            match &blk.term {
                Term::Goto(t) => {
                    b.ins().jump(ctx.blocks[*t], &[]);
                }
                Term::Branch { cond, then_blk, else_blk, .. } => {
                    // truthiness of the boxed condition value; the
                    // operand's ref (Copy of an owning value) is
                    // released after the test — the interpreter's temp
                    // Value drops when the branch finishes.
                    let c = ctx.operand_ptr(&mut b, cond, 100);
                    let f = ctx.rt_ref(&mut b, Rt::Truthy);
                    let call = b.ins().call(f, &[c]);
                    let t = b.inst_results(call)[0];
                    let rf = ctx.rt_ref(&mut b, Rt::Release);
                    b.ins().call(rf, &[c]);
                    let then_b = ctx.blocks[*then_blk];
                    let else_b = ctx.blocks[*else_blk];
                    b.ins().brif(t, then_b, &[], else_b, &[]);
                }
                Term::Return(v, _) => {
                    // write the return value through the ret pointer,
                    // then jump to the exit block
                    match v {
                        Some(op) => {
                            let rv = ctx.operand_ptr(&mut b, op, 100);
                            copy_val(&mut b, retv, rv);
                        }
                        None => store_val_nil(&mut b, retv),
                    }
                    b.ins().jump(exit_blk, &[]);
                }
                Term::Abort(msg, span) => {
                    // static message + site -> irrt_abort(msg_ptr, len, site)
                    let data_name = format!("IRR_ABORT_{}", hash_str(msg));
                    let sid = ctx
                        .module
                        .declare_data(&data_name, Linkage::Export, false, false)
                        .expect("declare abort msg");
                    ctx.str_defs.push((sid, msg.as_bytes().to_vec()));
                    let gv = ctx.module.declare_data_in_func(sid, b.func);
                    let base = b.ins().symbol_value(ptr, gv);
                    let len = b.ins().iconst(types::I64, msg.len() as i64);
                    let site = ctx.sites.intern(*span);
                    let f = ctx.rt_ref(&mut b, Rt::Abort);
                    let site_v = i32imm(&mut b, site);
                    b.ins().call(f, &[base, len, site_v]);
                    // abort never returns; keep the verifier happy
                    b.ins().jump(exit_blk, &[]);
                }
            }
        }

        // --- exit block: release slots (reverse), depth exit, write ret ---
        b.switch_to_block(exit_blk);
        let rs = ctx.ret_slot.unwrap();
        let _ = rs;
        for l in (0..ctx.slots.len()).rev() {
            if ctx.kind(l) == SlotKind::Boxed {
                let addr = ctx.slot_addr(&mut b, l);
                let f = ctx.rt_ref(&mut b, Rt::Release);
                b.ins().call(f, &[addr]);
            }
        }
        {
            let f = ctx.rt_ref(&mut b, Rt::DepthExit);
            b.ins().call(f, &[]);
        }
        b.ins().return_(&[]);
        b.seal_all_blocks();
        b.finalize();
    }

    // --- define: extract everything ctx holds, then release it ---
    let str_defs = std::mem::take(&mut ctx.str_defs);
    drop(ctx); // release the &mut module borrow

    let mut cctx = codegen::Context::for_function(func);
    let mut cp = <cranelift::codegen::control::ControlPlane as Default>::default();
    cctx.compile(module.isa(), &mut cp).expect("compile fn");
    module.define_function(fid, &mut cctx).expect("define fn");

    // emit string/data definitions collected along the way. The same
    // literal can appear in several functions (per-function contexts
    // each collect it); declare_data is idempotent and hands out the
    // same DataId, so defining it once is enough — a second define
    // would panic with DuplicateDefinition.
    for (id, bytes) in str_defs {
        if !defined_data.insert(id) {
            continue; // already defined by an earlier function
        }
        use cranelift_module::DataDescription;
        let mut dd = DataDescription::new();
        dd.define(bytes.into_boxed_slice());
        module.define_data(id, &dd).expect("define data");
    }
}

fn mir_span_of(mir: &MirFn) -> Span {
    mir.local_spans.first().copied().unwrap_or_else(Span::dummy)
}

thread_local! {
    static OPT_RELEASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// ---------------------------------------------------------------------------
// program-level entry
// ---------------------------------------------------------------------------

/// Compile a whole program: every function + the main chunk + the
/// generated `main` shim, into `module`. Data symbols (source, sites,
/// keys) are emitted via [`crate::sites::emit`].
pub fn compile_program<M: Module>(
    module: &mut M,
    mir: &MirProgram,
    source: &str,
    opts: &CodegenOptions,
) -> Sites {
    OPT_RELEASE.with(|c| c.set(opts.release));
    let mut sites = Sites::default();

    // 1. declare all user functions first (cross calls + recursion)
    let ptr = module.isa().pointer_type();
    let conv = module.isa().default_call_conv();
    let sig = Signature {
        params: vec![AbiParam::new(types::I32), AbiParam::new(ptr), AbiParam::new(ptr)],
        returns: vec![],
        call_conv: conv,
    };
    let mut user_fns: Vec<FuncId> = Vec::new();
    for (i, _) in mir.funcs.iter().enumerate() {
        let name = format!("irrf_{i}");
        user_fns.push(
            module
                .declare_function(&name, Linkage::Export, &sig)
                .expect("declare user fn"),
        );
    }
    user_fns.push(
        module
            .declare_function("irr_main", Linkage::Export, &sig)
            .expect("declare irr_main"),
    );

    // 2. compile each function (main chunk last, index = funcs.len()-1
    //    is the chunk since lower_program appends it)
    let main_idx = mir.main;
    let n_globals = mir.n_globals;
    // The main chunk compiles from its EXECUTION view: its global
    // slots are rewritten to Place::Global, so the chunk and every
    // function body address the one runtime global store (mirroring
    // the MIR interpreter and the tree interpreter's globals table).
    let main_exec = ir_mir::lower::main_for_execution(mir);
    let mut defined_data: std::collections::HashSet<cranelift_module::DataId> =
        std::collections::HashSet::new();
    for (i, f) in mir.funcs.iter().enumerate() {
        let is_main = i == main_idx;
        let f: &MirFn = if is_main { &main_exec } else { f };
        compile_fn(module, f, &user_fns, &mut sites, i, is_main, n_globals, &mut defined_data);
    }

    // 2b. the dispatch trampoline for runtime higher-order calls
    // (table.map/filter call user functions by fid; Phase 8). An
    // if-chain over the user fns — main is not callable as a value.
    {
        let d_sig = Signature {
            params: vec![
                AbiParam::new(types::I64),
                AbiParam::new(types::I32),
                AbiParam::new(ptr),
                AbiParam::new(ptr),
            ],
            returns: vec![],
            call_conv: conv,
        };
        let disp_id = module
            .declare_function("irr_dispatch", Linkage::Export, &d_sig)
            .expect("declare irr_dispatch");
        let n_user = mir.funcs.len().saturating_sub(1);
        let mut fbc = FunctionBuilderContext::new();
        let mut func = Function::with_name_signature(UserFuncName::user(2, 0), d_sig);
        {
            let mut b = FunctionBuilder::new(&mut func, &mut fbc);
            let entry = b.create_block();
            b.switch_to_block(entry);
            b.append_block_params_for_function_params(entry);
            let args = b.block_params(entry).to_vec();
            let (fid, argc, argv, ret) = (args[0], args[1], args[2], args[3]);
            for i in 0..n_user {
                let this = b.create_block();
                let next = b.create_block();
                let imm = b.ins().iconst(types::I64, i as i64);
                let eq = b.ins().icmp(IntCC::Equal, fid, imm);
                b.ins().brif(eq, this, &[], next, &[]);
                b.switch_to_block(this);
                let fref = module.declare_func_in_func(user_fns[i], b.func);
                b.ins().call(fref, &[argc, argv, ret]);
                b.ins().return_(&[]);
                b.switch_to_block(next);
            }
            // unknown fid: return without touching ret
            b.ins().return_(&[]);
            b.seal_all_blocks();
            b.finalize();
        }
        let mut cctx = codegen::Context::for_function(func);
        let mut cp = <cranelift::codegen::control::ControlPlane as Default>::default();
        cctx.compile(&*module.isa(), &mut cp).expect("compile dispatch");
        module.define_function(disp_id, &mut cctx).expect("define dispatch");
    }

    // 3. generated main(): exit code = irr_boot(track)
    {
        let boot_sig = Signature {
            params: vec![AbiParam::new(types::I8)],
            returns: vec![AbiParam::new(types::I32)],
            call_conv: conv,
        };
        let boot_id = module
            .declare_function("irr_boot", Linkage::Import, &boot_sig)
            .expect("declare irr_boot");
        let c_main = Signature {
            params: vec![AbiParam::new(types::I32), AbiParam::new(ptr)],
            returns: vec![AbiParam::new(types::I32)],
            call_conv: conv,
        };
        let main_id = module
            .declare_function("main", Linkage::Export, &c_main)
            .expect("declare main");

        let mut fbc = FunctionBuilderContext::new();
        let mut func = Function::with_name_signature(UserFuncName::user(1, 0), c_main.clone());
        {
            let mut b = FunctionBuilder::new(&mut func, &mut fbc);
            let entry = b.create_block();
            b.switch_to_block(entry);
            // C main(argc, argv): entry-block params must mirror the
            // signature (verifier), values unused.
            b.append_block_params_for_function_params(entry);
            // debug: leak tracking on; release: off (MEMORY_MODEL §6)
            let track = b.ins().iconst(types::I8, if opts.release { 0 } else { 1 });
            let boot_ref = module.declare_func_in_func(boot_id, b.func);
            let call = b.ins().call(boot_ref, &[track]);
            let code = b.inst_results(call)[0];
            b.ins().return_(&[code]);
            b.seal_all_blocks();
            b.finalize();
        }
        let mut cctx = codegen::Context::for_function(func);
        let mut cp = <cranelift::codegen::control::ControlPlane as Default>::default();
        cctx.compile(&*module.isa(), &mut cp).expect("compile main");
        module.define_function(main_id, &mut cctx).expect("define main");
    }

    // 4. data symbols
    crate::sites::emit(module, &sites, source);

    sites
}
