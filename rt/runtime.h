/* runtime.h — the Iridium C runtime's public ABI.
 *
 * One half of Stage 5's replacement for `crates/ir-rt` on the bootstrap
 * path: `rt/runtime.c` + this header replicate the Rust runtime's
 * observable behavior (values, refcounts, checked operations, panics
 * with identical message text and exit codes, the whole std library)
 * behind the SAME `irrt_*` C-ABI surface the Cranelift backend already
 * calls (crates/ir-codegen/src/compile.rs's `Rt` table) — so the C
 * emitter of slice 5c targets it line for line, and the Rust and C
 * runtimes stay interchangeable per link.
 *
 * Layouts mirror ir-rt's `#[repr(C)]` structs byte for byte (see
 * docs/STAGE5_PLAN.md (b)): Val is 16 bytes, RcHeader 16, IrStr's
 * fixed part 32, RecPair 24. The struct definitions below are the
 * contract; runtime.c may not deviate from them.
 *
 * Data symbols the caller (generated code / a test driver) provides:
 *   IRR_SRC        — the program source, NUL-terminated (panic rendering)
 *   IRR_SITES      — packed (file:u32, lo:u32, hi:u32) triples; id == index
 *   IRR_N_SITES    — u64 count of triples
 *   IRR_KEYS       — record field names, NUL-terminated each, contiguous
 *   IRR_KEYS_PTRS  — writable: one IrStr* per key, filled by irr_boot
 *   IRR_N_KEYS     — u64 count of keys
 * plus `irr_main` (the program's top-level chunk) and `irr_dispatch`
 * (the trampoline for function values / table.map callbacks).
 * irr_argc/irr_argv are published by the caller's main so `os.args`
 * can see the process arguments (ir-rt reads std::env::args there;
 * a C runtime cannot, so the generated main — slice 5c — and every
 * test driver store them before calling irr_boot).
 *
 * C11, no dependencies beyond libc/libm/libpthread. Every function
 * compiles warning-free under -Wall -Wextra -Werror (enforced by the
 * test harness, which also builds the same file under ASan/UBSan).
 */
#ifndef IRR_RUNTIME_H
#define IRR_RUNTIME_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ------------------------------------------------------------------ */
/* Values                                                              */
/* ------------------------------------------------------------------ */

/* Tag bytes — ir-rt's TAG_* constants. */
#define IRR_TAG_NIL    0u
#define IRR_TAG_BOOL   1u
#define IRR_TAG_INT    2u
#define IRR_TAG_FLOAT  3u
#define IRR_TAG_STR    4u
#define IRR_TAG_ARRAY  5u
#define IRR_TAG_RECORD 6u
#define IRR_TAG_MOVED  7u
#define IRR_TAG_FUNC   8u

/* 16-byte tagged value: tag + 7 pad + payload (i64 / f64 bits / bool
 * byte / heap pointer / move-site id / function id). */
typedef struct Val {
    uint8_t tag;
    uint8_t pad[7];
    uint64_t payload;
} Val;

/* Every refcounted heap object starts with this 16-byte header. */
typedef struct RcHeader {
    size_t refs;
    uint32_t site;  /* leak-registry key: allocation site id */
    uint32_t len0;  /* element/field count at creation (IR0603 notes) */
} RcHeader;

/* A refcounted string. `bytes` is a flexible array member of `len`
 * UTF-8 bytes; cpidx is built lazily by the first indexed operation
 * and freed with the string. */
typedef struct IrStr {
    RcHeader hdr;
    size_t len;
    struct IrCpIndex *cpidx;
    char bytes[];
} IrStr;

/* The code-point index: `n` code points, offs[0..=n] byte offsets
 * (offs[n] == len). Opaque here; runtime.c builds it. */
typedef struct IrCpIndex {
    uint32_t n;
    uint32_t *offs;
} IrCpIndex;

/* A refcounted array. `vec` is a separate buffer of `len` (capacity
 * `cap`) Vals; like Rust's Vec buffer it is not itself registered with
 * the leak registry (only the IrArray block is). */
typedef struct IrArray {
    RcHeader hdr;
    size_t len, cap;
    Val *vec;
} IrArray;

/* One entry of a record's map, sorted by key pointer (Rust: a
 * BTreeMap keyed by the interned pointer — the same total order). */
typedef struct RecEntry {
    IrStr *key;
    Val val;
} RecEntry;

/* A refcounted record. `map` is a separate sorted entry buffer. */
typedef struct IrRecord {
    RcHeader hdr;
    size_t len, cap;
    RecEntry *map;
} IrRecord;

/* One (key, value) pair passed to irrt_record_new — 24 bytes, the
 * layout compile.rs's pair buffers use. */
typedef struct RecPair {
    uint64_t key; /* interned key pointer (from IRR_KEYS_PTRS) */
    Val val;
} RecPair;

/* Exit code for panics and leaks (ir-rt's EXIT_PANIC). */
#define IRR_EXIT_PANIC 101

/* ------------------------------------------------------------------ */
/* Allocation                                                          */
/* ------------------------------------------------------------------ */

void *irrt_malloc(size_t size); /* OOM: "error: out of memory (N bytes)" + exit 101 */
void irrt_free(void *p);

/* ------------------------------------------------------------------ */
/* Prologue checks (call protocol)                                     */
/* ------------------------------------------------------------------ */

void irrt_check_depth(const char *name, size_t name_len, uint32_t site);
void irrt_check_arity(const char *name, size_t name_len, size_t want,
                      int32_t got, uint32_t site);
void irrt_depth_enter(void);
void irrt_depth_exit(void);

/* ------------------------------------------------------------------ */
/* Slot and value plumbing                                             */
/* ------------------------------------------------------------------ */

void irrt_clone(const Val *v, Val *out);       /* retain: interpreter Rc::clone */
void irrt_release(const Val *v);               /* release: interpreter Rc::drop  */
void irrt_release_old(Val v);                  /* assignment overwrite drop      */
void irrt_read_slot(const Val *v, Val *out, uint32_t site); /* moved -> IR0382  */
void irrt_drop(const Val *v, Val *out, uint32_t site);      /* drop + poison   */
void irrt_val_moved(uint32_t site, Val *out);
void irrt_str_const(const char *bytes, size_t len, Val *out);

void irrt_val_from_int(int64_t i, Val *out);
void irrt_val_from_float(double f, Val *out);
void irrt_val_from_func(int64_t f, Val *out);
Val irrt_val_from_bool(bool b);   /* by value, like ir-rt */
Val irrt_val_from_ptr(void *p, uint8_t tag);
int64_t irrt_val_int(const Val *v);
double irrt_val_float(const Val *v);
bool irrt_val_bool(const Val *v);

/* ------------------------------------------------------------------ */
/* Checked operations (the `Rt` import set of compile.rs)               */
/* ------------------------------------------------------------------ */

int64_t irrt_add_i64(int64_t a, int64_t b, uint32_t site);
int64_t irrt_sub_i64(int64_t a, int64_t b, uint32_t site);
int64_t irrt_mul_i64(int64_t a, int64_t b, uint32_t site);
int64_t irrt_div_i64(int64_t a, int64_t b, uint32_t site);
int64_t irrt_intdiv_i64(int64_t a, int64_t b, uint32_t site);
int64_t irrt_rem_i64(int64_t a, int64_t b, uint32_t site);
int64_t irrt_neg_i64(int64_t a, uint32_t site);

void irrt_bin_add(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_bin_sub(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_bin_mul(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_bin_div(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_bin_intdiv(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_bin_mod(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_bin_pow(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_concat(const Val *l, const Val *r, Val *out, uint32_t site);

void irrt_cmp_lt(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_cmp_gt(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_cmp_le(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_cmp_ge(const Val *l, const Val *r, Val *out, uint32_t site);
void irrt_cmp_eq(const Val *l, const Val *r, Val *out);
void irrt_cmp_ne(const Val *l, const Val *r, Val *out);

void irrt_not(const Val *v, Val *out);
bool irrt_truthy(const Val *v);
int64_t irrt_len(const Val *v, uint32_t site);
void irrt_neg(const Val *v, Val *out, uint32_t site);

void irrt_index(const Val *base, const Val *index, Val *out, uint32_t site);
void irrt_set_index(const Val *base, const Val *index, const Val *value,
                    uint32_t site);
void irrt_get_field(const Val *base, IrStr *key, Val *out, uint32_t site);
void irrt_set_field(const Val *base, IrStr *key, const Val *value,
                    uint32_t site);

void irrt_array_new(const Val *items, size_t n, Val *out, uint32_t site);
void irrt_record_new(const RecPair *pairs, size_t n, Val *out, uint32_t site);
void irrt_deep_copy(const Val *v, Val *out, uint32_t site);

/* ------------------------------------------------------------------ */
/* Builtins                                                            */
/* ------------------------------------------------------------------ */

void irrt_print(Val *items, size_t n); /* consumes the argument refs */
void irrt_tostring(const Val *v, Val *out);
void irrt_tonumber(const Val *v, Val *out);
void irrt_tonumber2(const Val *v, const Val *base, Val *out);
void irrt_typeof(const Val *v, Val *out);
void irrt_ipairs(const Val *v, Val *out, uint32_t site);

/* StdFn discriminants (stdfn.rs ALL — the order the enum declares). */
enum {
    RT_STRING_LEN = 0,  RT_STRING_SUB,      RT_STRING_UPPER,    RT_STRING_LOWER,
    RT_STRING_REP,      RT_STRING_FIND,     RT_STRING_FORMAT,   RT_STRING_BYTE,
    RT_STRING_CHAR,     RT_STRING_STARTS,   RT_STRING_ENDS,     RT_STRING_TRIM,
    RT_STRING_SPLIT,    RT_STRING_CODEPOINTS,
    RT_MATH_ABS,        RT_MATH_FLOOR,      RT_MATH_CEIL,       RT_MATH_SQRT,
    RT_MATH_MIN,        RT_MATH_MAX,        RT_MATH_POW,        RT_MATH_WRAPPING_ADD,
    RT_MATH_WRAPPING_SUB, RT_MATH_WRAPPING_MUL, RT_MATH_CHECKED_ADD,
    RT_MATH_CHECKED_SUB, RT_MATH_CHECKED_MUL, RT_MATH_SIN,      RT_MATH_COS,
    RT_MATH_TAN,        RT_MATH_RANDOM,     RT_MATH_RANDOM_SEED,
    RT_TABLE_INSERT,    RT_TABLE_REMOVE,    RT_TABLE_SORT,      RT_TABLE_CONCAT,
    RT_TABLE_MAP,       RT_TABLE_FILTER,    RT_TABLE_CONTAINS,  RT_TABLE_REVERSE,
    RT_IO_READ_FILE,    RT_IO_WRITE_FILE,   RT_IO_STDERR,
    RT_OS_ARGS,         RT_OS_EXIT,         RT_OS_RUN,          RT_OS_GETENV,
    RT_OS_GETPID,       RT_OS_REMOVE
};

/* The std library: `f` is a StdFn discriminant (ir-hir stdfn.rs ALL,
 * 0..=48). argv is borrowed; out is owned by the caller. */
void irrt_std(int32_t f, const Val *argv, int64_t argc, Val *out,
              uint32_t site);

/* ------------------------------------------------------------------ */
/* Chunk-global store                                                  */
/* ------------------------------------------------------------------ */

void irrt_galloc(size_t n);
void irrt_gget(size_t i, Val *out, uint32_t site);
void irrt_gset(size_t i, const Val *v);

/* ------------------------------------------------------------------ */
/* Strictness symbols (historically C-runtime-only: no produced code   */
/* called them until Stage 5c's step-0 num-for abort — Term::Abort's   */
/* first producer — made irrt_abort reachable; ir-rt defines both too, */
/* same shapes, so a native link never depends on this file's copies)  */
/* ------------------------------------------------------------------ */

void irrt_abort(const char *msg, size_t len, uint32_t site); /* IR0604 */
void irrt_not_a_function(uint32_t site);                     /* IR0304 */

/* ------------------------------------------------------------------ */
/* Interning / boot                                                    */
/* ------------------------------------------------------------------ */

IrStr *irrt_intern_key(const char *bytes, size_t len);
int32_t irr_boot(bool track);
uint32_t irr_rt_marker(void); /* 0x49525254 "IRRT" */

/* Provided by the caller (generated code or a test driver). */
void irr_main(int32_t argc, const Val *argv, Val *ret);
void irr_dispatch(int64_t fid, int32_t argc, const Val *argv, Val *ret);
extern int irr_argc;      /* set by the caller's main before irr_boot */
extern char **irr_argv;   /* (os.args reads argv[1..]) */

#ifdef __cplusplus
}
#endif

#endif /* IRR_RUNTIME_H */
