/* drv_ops.c — the checked-ops battery driver (5b, part 4).
 *
 * Case "ok" mirrors scripts/twin/ops_twin.ir print-for-print through
 * the ABI: irrt_add_i64..irrt_neg_i64, the boxed binops (incl. pow's
 * powi/powf split), concat, the comparisons, val_eq (arrays, records,
 * Opt-vs-nil), #/not/unary-minus. The harness compares this driver's
 * stdout byte-for-byte against the twin running on tree, MIR and
 * native (and against the same driver linked to the Rust runtime).
 *
 * The fail cases (argv[1] = "fail_<name>") drive every panic shape
 * the checked-op layer can produce — including the ABI-level ones the
 * type checker makes unreachable from .ir (mixed-type +, concat with
 * a non-string, # on an int/bool, unary minus on a string). Each is
 * one process: the panic renders and exits 101; the harness
 * byte-compares C-vs-Rust through the same site table.
 */
#define _POSIX_C_SOURCE 200809L

#include "runtime.h"

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* the synthetic main.ir the fail-case spans point into */
const unsigned char IRR_SRC[] =
    "-- checked-ops fail cases (drv_ops.c)\n"
    "local MAX = 9223372036854775807\n"
    "local MIN = math.checked_sub(0, MAX) - 1\n"
    "local a = MAX + 1\n"
    "local b = MIN - 1\n"
    "local c = MAX * 2\n"
    "local d = 1 / 0\n"
    "local e = MIN / -1\n"
    "local f = -MIN\n"
    "local g = 1 + 1.5\n"
    "local h = \"a\" .. 1\n"
    "local i = nan < 1.0\n"
    "local j = #5\n"
    "local k = -\"a\"\n";

/* site ids */
enum {
    S_ADD = 0, S_SUB, S_MUL, S_DIV, S_DIVMIN, S_NEG, S_MIX, S_CAT,
    S_CMP, S_LEN, S_NEGSTR, N_SITES
};

static uint32_t g_sites[N_SITES * 3];
uint32_t IRR_SITES[N_SITES * 3];
const uint64_t IRR_N_SITES = N_SITES;

const char IRR_KEYS[] = "x\0y\0";
static IrStr *g_keys_ptrs[2];
IrStr **IRR_KEYS_PTRS = g_keys_ptrs;
const uint64_t IRR_N_KEYS = 2;

/* caller-owned process args (see runtime.h) */
int irr_argc = 0;
char **irr_argv = NULL;

/* the trampoline mirrors the generated default arm */
void irr_dispatch(int64_t fid, int32_t argc, const Val *argv, Val *ret) {
    (void)fid;
    (void)argc;
    (void)argv;
    (void)ret;
}

static void put_site(unsigned id, const char *needle) {
    const char *src = (const char *)IRR_SRC;
    const char *at = strstr(src, needle);
    if (!at) {
        fprintf(stderr, "drv_ops: needle missing: %s\n", needle);
        exit(70);
    }
    size_t lo = (size_t)(at - src);
    g_sites[id * 3 + 0] = 0;
    g_sites[id * 3 + 1] = (uint32_t)lo;
    g_sites[id * 3 + 2] = (uint32_t)(lo + strlen(needle));
}

static void build_sites(void) {
    put_site(S_ADD, "MAX + 1");
    put_site(S_SUB, "MIN - 1");
    put_site(S_MUL, "MAX * 2");
    put_site(S_DIV, "1 / 0");
    put_site(S_DIVMIN, "MIN / -1");
    put_site(S_NEG, "-MIN");
    put_site(S_MIX, "1 + 1.5");
    put_site(S_CAT, "\"a\" .. 1");
    put_site(S_CMP, "nan < 1.0");
    put_site(S_LEN, "#5");
    put_site(S_NEGSTR, "-\"a\"");
    memcpy(IRR_SITES, g_sites, sizeof g_sites);
}

/* ---- small builders ---- */

static Val iv(int64_t x) {
    Val v;
    irrt_val_from_int(x, &v);
    return v;
}

static Val fv(double x) {
    Val v;
    irrt_val_from_float(x, &v);
    return v;
}

static Val sv(const char *s) {
    Val v;
    irrt_str_const(s, strlen(s), &v);
    return v;
}

static Val bv(bool b) {
    return irrt_val_from_bool(b);
}

static Val nilv(void) {
    Val v = iv(0);
    v.tag = IRR_TAG_NIL;
    v.payload = 0;
    return v;
}

/* the checked int ops (site 0: the ok battery never panics) */
static Val iadd(int64_t a, int64_t b) { return iv(irrt_add_i64(a, b, 0)); }
static Val isub(int64_t a, int64_t b) { return iv(irrt_sub_i64(a, b, 0)); }
static Val imul(int64_t a, int64_t b) { return iv(irrt_mul_i64(a, b, 0)); }
static Val idiv(int64_t a, int64_t b) { return iv(irrt_div_i64(a, b, 0)); }
static Val iintdiv(int64_t a, int64_t b) { return iv(irrt_intdiv_i64(a, b, 0)); }
static Val irem(int64_t a, int64_t b) { return iv(irrt_rem_i64(a, b, 0)); }

/* the boxed binops */
static Val badd(Val a, Val b) { Val o; irrt_bin_add(&a, &b, &o, 0); return o; }
static Val bsub(Val a, Val b) { Val o; irrt_bin_sub(&a, &b, &o, 0); return o; }
static Val bmul(Val a, Val b) { Val o; irrt_bin_mul(&a, &b, &o, 0); return o; }
static Val bdiv(Val a, Val b) { Val o; irrt_bin_div(&a, &b, &o, 0); return o; }
static Val bintdiv(Val a, Val b) { Val o; irrt_bin_intdiv(&a, &b, &o, 0); return o; }
static Val bmod(Val a, Val b) { Val o; irrt_bin_mod(&a, &b, &o, 0); return o; }
static Val bpow(Val a, Val b) { Val o; irrt_bin_pow(&a, &b, &o, 0); return o; }
static Val bcat(Val a, Val b) { Val o; irrt_concat(&a, &b, &o, 0); return o; }

/* comparisons (borrowed operands) */
static Val clt(Val a, Val b) { Val o; irrt_cmp_lt(&a, &b, &o, 0); return o; }
static Val cgt(Val a, Val b) { Val o; irrt_cmp_gt(&a, &b, &o, 0); return o; }
static Val cle(Val a, Val b) { Val o; irrt_cmp_le(&a, &b, &o, 0); return o; }
static Val cge(Val a, Val b) { Val o; irrt_cmp_ge(&a, &b, &o, 0); return o; }
static Val ceq(Val a, Val b) { Val o; irrt_cmp_eq(&a, &b, &o); return o; }
static Val cne(Val a, Val b) { Val o; irrt_cmp_ne(&a, &b, &o); return o; }

static Val unot(Val a) { Val o; irrt_not(&a, &o); return o; }
static Val uneg(Val a) { Val o; irrt_neg(&a, &o, 0); return o; }

/* one print(...) — consumes the argument refs */
static void line(Val *items, size_t n) {
    irrt_print(items, n);
}

/* ---- the ok battery: mirrors ops_twin.ir line for line ---- */

static void case_ok(void) {
    const int64_t MAX = 9223372036854775807LL;
    const int64_t MIN = -9223372036854775807LL - 1; /* INT64_MIN */

    { /* print(0, MAX, 0 + MAX, 0 - MAX, 0 * MAX, -0) */
        Val v[6] = { iv(0), iv(MAX), iadd(0, MAX), isub(0, MAX), imul(0, MAX), uneg(iv(0)) };
        line(v, 6);
    }
    { /* print(1, MAX - 1, ..., -1) */
        Val v[6] = { iv(1), iv(MAX - 1), iadd(1, MAX - 1), isub(1, MAX - 1), imul(1, MAX - 1),
                     uneg(iv(1)) };
        line(v, 6);
    }
    { /* print(-1, MIN + 1, ..., 1)  (-a where a = -1) */
        Val v[6] = { iv(-1), iv(MIN + 1), iadd(-1, MIN + 1), isub(-1, MIN + 1),
                     imul(-1, MIN + 1), uneg(iv(-1)) };
        line(v, 6);
    }
    {
        Val v[6] = { iv(2), iv(4294967296LL), iadd(2, 4294967296LL), isub(2, 4294967296LL),
                     imul(2, 4294967296LL), uneg(iv(2)) };
        line(v, 6);
    }
    {
        Val v[6] = { iv(7), iv(2147483647), iadd(7, 2147483647), isub(7, 2147483647),
                     imul(7, 2147483647), uneg(iv(7)) };
        line(v, 6);
    }
    {
        Val v[6] = { iv(46341), iv(46341), iadd(46341, 46341), isub(46341, 46341),
                     imul(46341, 46341), uneg(iv(46341)) };
        line(v, 6);
    }
    { /* print(3, -5, 3 + -5, 3 - -5, 3 * -5, -3) */
        Val v[6] = { iv(3), iv(-5), iadd(3, -5), isub(3, -5), imul(3, -5), uneg(iv(3)) };
        line(v, 6);
    }
    {
        Val v[6] = { iv(1000000007LL), iv(1000000009LL), iadd(1000000007LL, 1000000009LL),
                     isub(1000000007LL, 1000000009LL), imul(1000000007LL, 1000000009LL),
                     uneg(iv(1000000007LL)) };
        line(v, 6);
    }

    /* div / intdiv / rem */
    { Val v[5] = { iv(7), iv(2), idiv(7, 2), iintdiv(7, 2), irem(7, 2) }; line(v, 5); }
    { Val v[5] = { iv(-7), iv(2), idiv(-7, 2), iintdiv(-7, 2), irem(-7, 2) }; line(v, 5); }
    { Val v[5] = { iv(7), iv(-2), idiv(7, -2), iintdiv(7, -2), irem(7, -2) }; line(v, 5); }
    { Val v[5] = { iv(-7), iv(-2), idiv(-7, -2), iintdiv(-7, -2), irem(-7, -2) }; line(v, 5); }
    { Val v[5] = { iv(1), iv(3), idiv(1, 3), iintdiv(1, 3), irem(1, 3) }; line(v, 5); }
    { Val v[5] = { iv(-1), iv(3), idiv(-1, 3), iintdiv(-1, 3), irem(-1, 3) }; line(v, 5); }
    { Val v[5] = { iv(MAX), iv(MAX), idiv(MAX, MAX), iintdiv(MAX, MAX), irem(MAX, MAX) }; line(v, 5); }
    { Val v[5] = { iv(MIN + 1), iv(-1), idiv(MIN + 1, -1), iintdiv(MIN + 1, -1),
                   irem(MIN + 1, -1) }; line(v, 5); }
    { Val v[5] = { iv(0), iv(5), idiv(0, 5), iintdiv(0, 5), irem(0, 5) }; line(v, 5); }
    { Val v[5] = { iv(5), iv(7), idiv(5, 7), iintdiv(5, 7), irem(5, 7) }; line(v, 5); }

    /* float binary ops */
    {
        Val x = fv(0.1), y = fv(0.2);
        Val v[8] = { x, y, badd(x, y), bsub(x, y), bmul(x, y), bdiv(x, y), bintdiv(x, y),
                     bmod(x, y) };
        line(v, 8);
    }
    {
        Val x = fv(1.0), y = fv(3.0);
        Val v[8] = { x, y, badd(x, y), bsub(x, y), bmul(x, y), bdiv(x, y), bintdiv(x, y),
                     bmod(x, y) };
        line(v, 8);
    }
    {
        Val x = fv(-0.0), y = fv(0.0);
        Val v[8] = { x, y, badd(x, y), bsub(x, y), bmul(x, y), bdiv(x, y), bintdiv(x, y),
                     bmod(x, y) };
        line(v, 8);
    }
    {
        Val x = fv(1e308), y = fv(1e308);
        Val v[8] = { x, y, badd(x, y), bsub(x, y), bmul(x, y), bdiv(x, y), bintdiv(x, y),
                     bmod(x, y) };
        line(v, 8);
    }
    {
        Val x = fv(5e-324), y = fv(2.0);
        Val v[8] = { x, y, badd(x, y), bsub(x, y), bmul(x, y), bdiv(x, y), bintdiv(x, y),
                     bmod(x, y) };
        line(v, 8);
    }
    {
        Val x = fv(0.0), y = fv(0.0);
        Val v[8] = { x, y, badd(x, y), bsub(x, y), bmul(x, y), bdiv(x, y), bintdiv(x, y),
                     bmod(x, y) };
        line(v, 8);
    }
    { /* the nan line */
        Val n = fv((double)NAN);
        Val v[6] = { n, badd(n, fv(1.0)), bmul(n, fv(2.0)), bdiv(n, fv(2.0)), ceq(n, n),
                     cne(n, n) };
        line(v, 6);
    }

    /* pow */
    { Val v[1] = { bpow(iv(2), iv(10)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(3), iv(5)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(10), iv(20)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(2), iv(62)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(2), iv(63)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(2), iv(-3)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(10), iv(40)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(12345), iv(6)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(-3), iv(9)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(0), iv(0)) }; line(v, 1); }
    { Val v[1] = { bpow(iv(1), iv(1000000)) }; line(v, 1); }
    { Val v[1] = { bpow(fv(2.5), iv(7)) }; line(v, 1); }
    { Val v[1] = { bpow(fv(2.5), iv(-3)) }; line(v, 1); }
    { Val v[1] = { bpow(fv(2.0), fv(0.5)) }; line(v, 1); }
    { Val v[1] = { bpow(fv(9.0), fv(0.5)) }; line(v, 1); }
    { Val v[1] = { bpow(fv(1.5), fv(1.5)) }; line(v, 1); }

    /* concat: print("a" .. "b", "" .. "", "x" .. "y" .. "z") —
     * the operand temps are released after use, exactly like the
     * epilogue releases the emitted operand slots */
    {
        Val ta = sv("a"), tb = sv("b"), te = sv(""), tf = sv(""), tx = sv("x"),
             ty = sv("y"), tz = sv("z");
        Val ab = bcat(ta, tb);
        Val ee = bcat(te, tf);
        Val xy = bcat(tx, ty);
        Val xyz = bcat(xy, tz);
        Val v[3] = { ab, ee, xyz };
        line(v, 3);
        irrt_release(&xy);
        irrt_release(&ta);
        irrt_release(&tb);
        irrt_release(&te);
        irrt_release(&tf);
        irrt_release(&tx);
        irrt_release(&ty);
        irrt_release(&tz);
    }

    /* int comparisons */
    {
        Val a = iv(1), b = iv(2);
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
    }
    {
        Val a = iv(2), b = iv(1);
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
    }
    {
        Val a = iv(1), b = iv(1);
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
    }
    {
        Val a = iv(-1), b = iv(1);
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
    }
    {
        Val a = iv(MIN + 1), b = iv(MAX);
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
    }

    /* float comparisons (inf computed like the twin: 1e308 * 10.0) */
    {
        Val inf = bmul(fv(1e308), fv(10.0));
        Val a = fv(-0.0), b = fv(0.0);
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
        Val c = inf, d = fv(1e308);
        Val w[6] = { clt(c, d), cle(c, d), cgt(c, d), cge(c, d), ceq(c, d), cne(c, d) };
        line(w, 6);
    }
    {
        Val a = fv(0.1), b = badd(fv(0.1), fv(0.2));
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
    }
    {
        Val a = fv(5e-324), b = fv(1e-323);
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b), cne(a, b) };
        line(v, 6);
    }

    /* string comparisons (the operand temps release after the line) */
#define CSTR_LINE(sa, sb)                                                      \
    do {                                                                       \
        Val a = sv(sa), b = sv(sb);                                            \
        Val v[6] = { clt(a, b), cle(a, b), cgt(a, b), cge(a, b), ceq(a, b),    \
                     cne(a, b) };                                              \
        line(v, 6);                                                            \
        irrt_release(&a);                                                      \
        irrt_release(&b);                                                      \
    } while (0)
    CSTR_LINE("abc", "abd");
    CSTR_LINE("ab", "abc");
    CSTR_LINE("", "a");
    CSTR_LINE("a", "a");
    CSTR_LINE("z", "z");
#undef CSTR_LINE

    /* structural equality on CONTAINERS lives in the .ir twin as
     * well since the 5c operand-release fix (the native tier's `==`
     * used to leak both container operands — IR0620; found by this
     * battery's leak audit in 5b, fixed in compile.rs in 5c);
     * case_ok_eq still drives it driver-vs-driver. The block below
     * mirrors the twin's container lines exactly (item for item) so
     * the "ok" output stays line-for-line identical to the twin. */
    {
        IrStr *kx = irrt_intern_key("x", 1);
        IrStr *ky = irrt_intern_key("y", 1);
        Val e1[3] = { iv(1), iv(2), iv(3) };
        Val a1;
        irrt_array_new(e1, 3, &a1, 0);
        Val a2;
        irrt_deep_copy(&a1, &a2, 0);
        Val e3[3] = { iv(1), iv(2), iv(4) };
        Val a3;
        irrt_array_new(e3, 3, &a3, 0);
        Val v[5] = { ceq(a1, a2), ceq(a1, a3), ceq(a1, a1), cne(a1, a2), cne(a1, a3) };
        line(v, 5);
        irrt_release(&a1);
        irrt_release(&a2);
        irrt_release(&a3);
        RecPair p1[2];
        p1[0].key = (uint64_t)(uintptr_t)kx;
        p1[0].val = iv(1);
        p1[1].key = (uint64_t)(uintptr_t)ky;
        p1[1].val = sv("s");
        Val r1;
        irrt_record_new(p1, 2, &r1, 0);
        Val r2;
        irrt_deep_copy(&r1, &r2, 0);
        RecPair p3[2];
        p3[0].key = (uint64_t)(uintptr_t)kx;
        p3[0].val = iv(1);
        p3[1].key = (uint64_t)(uintptr_t)ky;
        p3[1].val = sv("s");
        Val r3;
        irrt_record_new(p3, 2, &r3, 0);
        Val w[4] = { ceq(r1, r2), ceq(r1, r3), cne(r1, r2), cne(r1, r3) };
        line(w, 4);
        irrt_release(&r1);
        irrt_release(&r2);
        irrt_release(&r3);
        Val xe1[2] = { sv("a"), sv("b") };
        Val x1;
        irrt_array_new(xe1, 2, &x1, 0);
        Val xe2[2] = { sv("a"), sv("b") };
        Val x2;
        irrt_array_new(xe2, 2, &x2, 0);
        Val u[2] = { ceq(x1, x2), cne(x1, x2) };
        line(u, 2);
        irrt_release(&x1);
        irrt_release(&x2);
        Val ni1[2];
        Val inner_a[2] = { iv(1), iv(2) };
        irrt_array_new(inner_a, 2, &ni1[0], 0);
        Val inner_b[1] = { iv(3) };
        irrt_array_new(inner_b, 1, &ni1[1], 0);
        Val n1;
        irrt_array_new(ni1, 2, &n1, 0);
        Val ni2[2];
        Val inner_c[2] = { iv(1), iv(2) };
        irrt_array_new(inner_c, 2, &ni2[0], 0);
        Val inner_d[1] = { iv(3) };
        irrt_array_new(inner_d, 1, &ni2[1], 0);
        Val n2;
        irrt_array_new(ni2, 2, &n2, 0);
        Val t[2] = { ceq(n1, n2), cne(n1, n2) };
        line(t, 2);
        irrt_release(&n1);
        irrt_release(&n2);
    }
    { /* strings, bools, floats (temps released) */
        Val t1 = sv("abc"), t2 = sv("abc"), t3 = sv("abc"), t4 = sv("abd"), t5 = sv(""),
             t6 = sv("");
        Val v[3] = { ceq(t1, t2), ceq(t3, t4), ceq(t5, t6) };
        line(v, 3);
        irrt_release(&t1);
        irrt_release(&t2);
        irrt_release(&t3);
        irrt_release(&t4);
        irrt_release(&t5);
        irrt_release(&t6);
        Val w[3] = { ceq(bv(true), bv(true)), ceq(bv(false), bv(false)), ceq(bv(true), bv(false)) };
        line(w, 3);
        Val u[2] = { ceq(fv(-0.0), fv(0.0)), ceq(fv(0.1), badd(fv(0.1), fv(0.2))) };
        line(u, 2);
    }
    { /* Opt-vs-nil: miss == nil, hit ~= nil */
        Val nv = nilv();
        Val v[2] = { ceq(nv, nv), cne(fv(5.0), nv) };
        line(v, 2);
    }

    /* length and unary */
    {
        Val inner1_items[1] = { iv(1) };
        Val inner1;
        irrt_array_new(inner1_items, 1, &inner1, 0);
        Val inner2_items[2] = { iv(2), iv(3) };
        Val inner2;
        irrt_array_new(inner2_items, 2, &inner2, 0);
        Val outer_items[2] = { inner1, inner2 }; /* refs transfer */
        Val outer;
        irrt_array_new(outer_items, 2, &outer, 0);
        Val arr_items[3] = { iv(1), iv(2), iv(3) };
        Val arr;
        irrt_array_new(arr_items, 3, &arr, 0);
        Val empty_dummy = iv(0);
        Val empty;
        irrt_array_new(&empty_dummy, 0, &empty, 0);
        Val s1 = sv("hello");
        Val s2 = sv("h\xc3\xa9llo");
        Val s3 = sv("");
        Val s4 = sv("\xf0\x90\x90\xa8x");
        Val l1, l2, l3, l4, l5, l6, l7;
        irrt_val_from_int(irrt_len(&s1, 0), &l1);
        irrt_val_from_int(irrt_len(&s2, 0), &l2);
        irrt_val_from_int(irrt_len(&s3, 0), &l3);
        irrt_val_from_int(irrt_len(&s4, 0), &l4);
        irrt_val_from_int(irrt_len(&arr, 0), &l5);
        irrt_val_from_int(irrt_len(&empty, 0), &l6);
        irrt_val_from_int(irrt_len(&outer, 0), &l7);
        Val out[7] = { l1, l2, l3, l4, l5, l6, l7 };
        line(out, 7);
        irrt_release(&s1);
        irrt_release(&s2);
        irrt_release(&s3);
        irrt_release(&s4);
        irrt_release(&arr);
        irrt_release(&empty);
        irrt_release(&outer);
    }
    { /* print(not true, not false) */
        Val v[2] = { unot(bv(true)), unot(bv(false)) };
        line(v, 2);
    }
    { /* print(-0, -1, -(MIN + 1), -0.0, -1.5) */
        Val minp1 = iadd(INT64_MIN, 1);
        Val v[5] = { uneg(iv(0)), uneg(iv(1)), uneg(minp1), uneg(fv(0.0)), uneg(fv(1.5)) };
        line(v, 5);
    }
}

/* case "ok_eq": container equality — structural ==/~= over arrays
 * (copy vs distinct) and records, plus function values (never
 * equal, even with the same fid). Since the 5c operand-release fix
 * the .ir twin carries the container battery on every tier too;
 * this driver-vs-driver leg stays: both runtimes, identical caller
 * bytes, pinning the runtime's val_eq independent of codegen. */
static void case_ok_eq(void) {
    IrStr *kx = irrt_intern_key("x", 1);
    IrStr *ky = irrt_intern_key("y", 1);
    {
        Val a1_items[3] = { iv(1), iv(2), iv(3) };
        Val a1;
        irrt_array_new(a1_items, 3, &a1, 0);
        Val a2;
        irrt_deep_copy(&a1, &a2, 0);
        Val a3_items[3] = { iv(1), iv(2), iv(4) };
        Val a3;
        irrt_array_new(a3_items, 3, &a3, 0);
        Val v[5] = { ceq(a1, a2), ceq(a1, a3), ceq(a1, a1), cne(a1, a2), cne(a1, a3) };
        line(v, 5);
        irrt_release(&a1);
        irrt_release(&a2);
        irrt_release(&a3);
    }
    {
        RecPair p1[2];
        p1[0].key = (uint64_t)(uintptr_t)kx;
        p1[0].val = iv(1);
        p1[1].key = (uint64_t)(uintptr_t)ky;
        p1[1].val = sv("s");
        Val r1;
        irrt_record_new(p1, 2, &r1, 0);
        Val r2;
        irrt_deep_copy(&r1, &r2, 0);
        RecPair p3[2];
        p3[0].key = (uint64_t)(uintptr_t)kx;
        p3[0].val = iv(1);
        p3[1].key = (uint64_t)(uintptr_t)ky;
        p3[1].val = sv("s");
        Val r3;
        irrt_record_new(p3, 2, &r3, 0);
        Val v[4] = { ceq(r1, r2), ceq(r1, r3), cne(r1, r2), cne(r1, r3) };
        line(v, 4);
        irrt_release(&r1);
        irrt_release(&r2);
        irrt_release(&r3);
    }
    { /* arrays holding strings: content equality through the nesting */
        Val e1[2];
        e1[0] = sv("a");
        e1[1] = sv("b");
        Val x1;
        irrt_array_new(e1, 2, &x1, 0);
        Val e2[2];
        e2[0] = sv("a");
        e2[1] = sv("b");
        Val x2;
        irrt_array_new(e2, 2, &x2, 0);
        Val v[2] = { ceq(x1, x2), cne(x1, x2) };
        line(v, 2);
        irrt_release(&x1);
        irrt_release(&x2);
    }
    { /* function values are never equal (ir-rt val_eq) */
        Val f1, f2, o1, o2;
        irrt_val_from_func(1, &f1);
        irrt_val_from_func(1, &f2);
        irrt_cmp_eq(&f1, &f2, &o1);
        irrt_cmp_ne(&f1, &f2, &o2);
        Val v[2] = { o1, o2 };
        line(v, 2);
    }
}

/* ---- the fail cases: one process each ---- */

static void case_fail(const char *which) {
    const int64_t MAX = 9223372036854775807LL;
    const int64_t MIN = INT64_MIN;
    if (strcmp(which, "fail_add") == 0) {
        (void)irrt_add_i64(MAX, 1, S_ADD);
    } else if (strcmp(which, "fail_sub") == 0) {
        (void)irrt_sub_i64(MIN, 1, S_SUB);
    } else if (strcmp(which, "fail_mul") == 0) {
        (void)irrt_mul_i64(MAX, 2, S_MUL);
    } else if (strcmp(which, "fail_div0") == 0) {
        (void)irrt_div_i64(1, 0, S_DIV);
    } else if (strcmp(which, "fail_intdiv0") == 0) {
        (void)irrt_intdiv_i64(1, 0, S_DIV);
    } else if (strcmp(which, "fail_rem0") == 0) {
        (void)irrt_rem_i64(1, 0, S_DIV);
    } else if (strcmp(which, "fail_div_min") == 0) {
        (void)irrt_div_i64(MIN, -1, S_DIVMIN);
    } else if (strcmp(which, "fail_intdiv_min") == 0) {
        (void)irrt_intdiv_i64(MIN, -1, S_DIVMIN);
    } else if (strcmp(which, "fail_rem_min") == 0) {
        (void)irrt_rem_i64(MIN, -1, S_DIVMIN);
    } else if (strcmp(which, "fail_neg_min") == 0) {
        (void)irrt_neg_i64(MIN, S_NEG);
    } else if (strcmp(which, "fail_bin_add_mix") == 0) {
        Val a = iv(1), b = fv(1.5), o;
        irrt_bin_add(&a, &b, &o, S_MIX);
    } else if (strcmp(which, "fail_concat_mix") == 0) {
        Val a = sv("a"), b = iv(1), o;
        irrt_concat(&a, &b, &o, S_CAT);
    } else if (strcmp(which, "fail_cmp_nan") == 0) {
        Val a = fv((double)NAN), b = fv(1.0), o;
        irrt_cmp_lt(&a, &b, &o, S_CMP);
    } else if (strcmp(which, "fail_cmp_mix") == 0) {
        Val a = iv(1), b = sv("a"), o;
        irrt_cmp_lt(&a, &b, &o, S_CMP);
    } else if (strcmp(which, "fail_len_int") == 0) {
        Val a = iv(5);
        (void)irrt_len(&a, S_LEN);
    } else if (strcmp(which, "fail_len_bool") == 0) {
        Val a = bv(true);
        (void)irrt_len(&a, S_LEN);
    } else if (strcmp(which, "fail_neg_str") == 0) {
        Val a = sv("a"), o;
        irrt_neg(&a, &o, S_NEGSTR);
    }
    /* unknown fail name: nothing (the harness only asks for knowns) */
}

void irr_main(int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    (void)argv;
    (void)ret;
    const char *which = (irr_argc >= 2) ? irr_argv[1] : "ok";
    if (strncmp(which, "fail_", 5) == 0) {
        case_fail(which);
    } else if (strcmp(which, "ok_eq") == 0) {
        case_ok_eq();
    } else {
        case_ok();
    }
}

int main(int argc, char **argv) {
    irr_argc = argc;
    irr_argv = argv;
    build_sites();
    bool track = true;
    const char *t = getenv("IRR_RT_TRACK");
    if (t && strcmp(t, "0") == 0) {
        track = false;
    }
    return irr_boot(track);
}
