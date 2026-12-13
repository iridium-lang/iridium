/* drv_std.c — the std-library battery driver (5b, part 5).
 *
 * Case "ok" mirrors scripts/twin/std_twin.ir print-for-print through
 * irrt_std (every discriminant except the pure-codegen surfaces), plus
 * the builtins copy/tostring/tonumber/type_of. The driver's
 * irr_dispatch implements the three callbacks the map/filter cases
 * need (fid 0: double, fid 1: positive, fid 2: sizer) exactly the way
 * emitted code would: prologue check, body, ret slot, depth exit.
 *
 * The "fail_<name>" cases drive every std failure path — argument
 * type/missing errors per function, domain errors, and the two
 * self-prefixed message quirks (string.char, math.random). Each is
 * one process; the harness byte-compares C-vs-Rust through the same
 * site table.
 *
 * Run with: IRR_STD_CASE=ok|fail_xxx drv_std [prog-args...] (the case
 * selector is an env var so os.args sees the real process arguments,
 * like the twin's `ir run f.ir -- alpha beta`).
 * Env: IRR_STD_BATTERY_ENV (the getenv case).
 */
#define _POSIX_C_SOURCE 200809L

#include "runtime.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

const unsigned char IRR_SRC[] =
    "-- std battery fail cases (drv_std.c)\n"
    "local s = string.len(42)\n"
    "local t = string.sub(s, 1, nil)\n"
    "local u = string.rep(s, -1)\n"
    "local v = string.rep(s, 1000001)\n"
    "local w = string.format(s, \"{}\")\n"
    "local x = string.format(\"{} {}\", 1)\n"
    "local y = string.byte(s, 99)\n"
    "local z = string.char(1114112)\n"
    "local a = table.insert(xs)\n"
    "local b = table.remove(xs, 99)\n"
    "local c = table.sort(xs)\n"
    "local d = table.contains(xs)\n"
    "local e = table.map(1, f)\n"
    "local g = table.map(xs, 1)\n"
    "local h = math.sqrt(-1.0)\n"
    "local i = math.random(5, 1)\n"
    "local j = io.read_file()\n"
    "local k = os.exit(\"x\")\n"
    "local m = os.run(\"x\", {1})\n"
    "local n = string.sub(s, 1, \"junk\")\n";

/* site ids */
enum {
    S_LEN_INT = 0, S_SUB_NIL, S_REP_NEG, S_REP_BIG, S_FMT_BRACE, S_FMT_ARGS,
    S_BYTE_OOB, S_CHAR_BAD, S_INS_MISS, S_REM_OOB, S_SORT_MIX, S_CONT_MISS,
    S_MAP_ARR, S_MAP_FN, S_SQRT_NEG, S_RAND_RANGE, S_READ_MISS, S_EXIT_STR,
    S_RUN_ELM, S_SUB_ARG3, N_SITES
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

/* the three compiled-callback stand-ins (fid 0/1/2), mirroring the
 * generated function shape: check depth, enter, body, write ret,
 * exit. */
static void cb_double(Val *ret, const Val *x) {
    irrt_check_depth("double", 6, 0);
    irrt_depth_enter();
    Val two;
    irrt_val_from_int(2, &two);
    irrt_bin_mul(x, &two, ret, 0);
    irrt_depth_exit();
}

static void cb_positive(Val *ret, const Val *x) {
    irrt_check_depth("positive", 8, 0);
    irrt_depth_enter();
    Val zero;
    irrt_val_from_int(0, &zero);
    irrt_cmp_gt(x, &zero, ret, 0);
    irrt_depth_exit();
}

static void cb_sizer(Val *ret, const Val *x) {
    irrt_check_depth("sizer", 5, 0);
    irrt_depth_enter();
    irrt_val_from_int(irrt_len(x, 0), ret);
    irrt_depth_exit();
}

static Val nilv(void) {
    Val v;
    irrt_val_from_int(0, &v);
    v.tag = IRR_TAG_NIL;
    v.payload = 0;
    return v;
}

void irr_dispatch(int64_t fid, int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    switch (fid) {
    case 0:
        cb_double(ret, &argv[0]);
        return;
    case 1:
        cb_positive(ret, &argv[0]);
        return;
    case 2:
        cb_sizer(ret, &argv[0]);
        return;
    default:
        *ret = nilv();
        return;
    }
}

static void put_site(unsigned id, const char *needle) {
    const char *src = (const char *)IRR_SRC;
    const char *at = strstr(src, needle);
    if (!at) {
        fprintf(stderr, "drv_std: needle missing: %s\n", needle);
        exit(70);
    }
    size_t lo = (size_t)(at - src);
    g_sites[id * 3 + 0] = 0;
    g_sites[id * 3 + 1] = (uint32_t)lo;
    g_sites[id * 3 + 2] = (uint32_t)(lo + strlen(needle));
}

static void build_sites(void) {
    put_site(S_LEN_INT, "string.len(42)");
    put_site(S_SUB_NIL, "string.sub(s, 1, nil)");
    put_site(S_REP_NEG, "string.rep(s, -1)");
    put_site(S_REP_BIG, "string.rep(s, 1000001)");
    put_site(S_FMT_BRACE, "string.format(s, \"{}\")");
    put_site(S_FMT_ARGS, "string.format(\"{} {}\", 1)");
    put_site(S_BYTE_OOB, "string.byte(s, 99)");
    put_site(S_CHAR_BAD, "string.char(1114112)");
    put_site(S_INS_MISS, "table.insert(xs)");
    put_site(S_REM_OOB, "table.remove(xs, 99)");
    put_site(S_SORT_MIX, "table.sort(xs)");
    put_site(S_CONT_MISS, "table.contains(xs)");
    put_site(S_MAP_ARR, "table.map(1, f)");
    put_site(S_MAP_FN, "table.map(xs, 1)");
    put_site(S_SQRT_NEG, "math.sqrt(-1.0)");
    put_site(S_RAND_RANGE, "math.random(5, 1)");
    put_site(S_READ_MISS, "io.read_file()");
    put_site(S_EXIT_STR, "os.exit(\"x\")");
    put_site(S_RUN_ELM, "os.run(\"x\", {1})");
    put_site(S_SUB_ARG3, "string.sub(s, 1, \"junk\")");
    memcpy(IRR_SITES, g_sites, sizeof g_sites);
}

/* ---- builders ---- */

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

static void line(Val *items, size_t n) {
    irrt_print(items, n);
}

/* one irrt_std call: fn, argv (borrowed), out is owned by the caller */
static Val std_call(int32_t f, const Val *argv, int64_t argc) {
    Val out;
    irrt_std(f, argv, argc, &out, 0);
    return out;
}

/* print one irrt_std result (consumes its ref) */
static void pstd(int32_t f, const Val *argv, int64_t argc) {
    Val out = std_call(f, argv, argc);
    line(&out, 1);
}

/* ---- the ok battery: mirrors std_twin.ir line for line ---- */

static void case_ok(void) {
    IrStr *kx = irrt_intern_key("x", 1);
    IrStr *ky = irrt_intern_key("y", 1);
    (void)ky;

    /* string.len */
    {
        Val v[4];
        const char *strs[] = {"hello", "h\xc3\xa9llo", "", "\xf0\x90\x90\xa8"};
        for (int i = 0; i < 4; i++) {
            Val a[1];
            a[0] = sv(strs[i]);
            v[i] = std_call(RT_STRING_LEN, a, 1);
            irrt_release(&a[0]);
        }
        line(v, 4);
    }
    /* string.sub battery */
    {
        struct {
            const char *s;
            int64_t from;
            bool have_to;
            int64_t to;
        } cases[] = {
            {"checksum", 1, true, 5}, {"hello", 2, false, 0}, {"hello", 2, true, 4},
            {"hello", 0, true, 3},    {"hello", 4, true, 2},   {"h\xc3\xa9llo", 2, true, 3},
            {"hello", 99, false, 0},  {"hello", -3, false, 0},
        };
        for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
            Val a[3];
            a[0] = sv(cases[i].s);
            a[1] = iv(cases[i].from);
            int64_t argc = 2;
            if (cases[i].have_to) {
                a[2] = iv(cases[i].to);
                argc = 3;
            }
            pstd(RT_STRING_SUB, a, argc);
            irrt_release(&a[0]);
        }
    }
    /* string.rep: print(rep("ab",3), rep("x",0), rep("",5), #rep("z",4)) */
    {
        Val a1[2];
        a1[0] = sv("ab");
        a1[1] = iv(3);
        Val r1 = std_call(RT_STRING_REP, a1, 2);
        Val a2[2];
        a2[0] = sv("x");
        a2[1] = iv(0);
        Val r2 = std_call(RT_STRING_REP, a2, 2);
        Val a3[2];
        a3[0] = sv("");
        a3[1] = iv(5);
        Val r3 = std_call(RT_STRING_REP, a3, 2);
        Val a4[2];
        a4[0] = sv("z");
        a4[1] = iv(4);
        Val r4 = std_call(RT_STRING_REP, a4, 2);
        Val l4 = iv(irrt_len(&r4, 0));
        Val v[4] = { r1, r2, r3, l4 };
        line(v, 4);
        irrt_release(&a1[0]);
        irrt_release(&a2[0]);
        irrt_release(&a3[0]);
        irrt_release(&a4[0]);
        irrt_release(&r4);
    }
    /* string.find */
    {
        struct {
            const char *h;
            const char *n;
        } cases[] = {
            {"checksum", "sum"}, {"checksum", "x"}, {"abc", ""},
            {"h\xc3\xa9llo", "llo"}, {"abc", "abcd"},
        };
        Val results[5];
        for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
            Val a[2];
            a[0] = sv(cases[i].h);
            a[1] = sv(cases[i].n);
            results[i] = std_call(RT_STRING_FIND, a, 2);
            irrt_release(&a[0]);
            irrt_release(&a[1]);
        }
        line(results, 5); /* one print, five finds */
    }
    /* string.format */
    {
        Val a[3];
        a[0] = sv("{} {}");
        a[1] = sv("a");
        a[2] = sv("b");
        pstd(RT_STRING_FORMAT, a, 3);
        irrt_release(&a[0]);
        irrt_release(&a[1]);
        irrt_release(&a[2]);

        Val b[1];
        b[0] = sv("{{}}");
        pstd(RT_STRING_FORMAT, b, 1);
        irrt_release(&b[0]);

        Val c[1];
        c[0] = sv("no slots");
        pstd(RT_STRING_FORMAT, c, 1);
        irrt_release(&c[0]);

        /* one-slot with int / float / bool / nil — ONE print */
        Val d[2];
        d[0] = sv("{}");
        Val dr[4];
        d[1] = iv(1);
        dr[0] = std_call(RT_STRING_FORMAT, d, 2);
        d[1] = fv(2.5);
        dr[1] = std_call(RT_STRING_FORMAT, d, 2);
        d[1] = irrt_val_from_bool(true);
        dr[2] = std_call(RT_STRING_FORMAT, d, 2);
        d[1] = nilv();
        dr[3] = std_call(RT_STRING_FORMAT, d, 2);
        line(dr, 4);
        irrt_release(&d[0]);

        Val e[4];
        e[0] = sv("{} and {} and {}");
        e[1] = sv("x");
        e[2] = iv(7);
        e[3] = irrt_val_from_bool(false);
        pstd(RT_STRING_FORMAT, e, 4);
        irrt_release(&e[0]);
        irrt_release(&e[1]);
    }
    /* string.byte */
    {
        Val a[2];
        a[0] = sv("A");
        a[1] = iv(1);
        Val r1 = std_call(RT_STRING_BYTE, a, 2);
        irrt_release(&a[0]);
        a[0] = sv("\xc3\xa9");
        Val r2 = std_call(RT_STRING_BYTE, a, 2);
        irrt_release(&a[0]);
        a[0] = sv("hello");
        a[1] = iv(5);
        Val r3 = std_call(RT_STRING_BYTE, a, 2);
        irrt_release(&a[0]);
        Val v[3] = { r1, r2, r3 };
        line(v, 3);
    }
    /* string.char */
    {
        Val a[5];
        a[0] = iv(72);
        a[1] = iv(101);
        a[2] = iv(108);
        a[3] = iv(108);
        a[4] = iv(111);
        pstd(RT_STRING_CHAR, a, 5);
        Val b[1];
        b[0] = iv(233);
        pstd(RT_STRING_CHAR, b, 1);
    }
    /* starts / ends */
    {
        Val a[2];
        const char *pairs[][2] = {
            {"hello", "he"}, {"hello", "lo"}, {"hello", ""},
        };
        Val st[3];
        Val en[3];
        for (int i = 0; i < 3; i++) {
            a[0] = sv(pairs[i][0]);
            a[1] = sv(pairs[i][1]);
            st[i] = std_call(RT_STRING_STARTS, a, 2);
            irrt_release(&a[0]);
            irrt_release(&a[1]);
        }
        /* the twin's ends pairs run in a different order */
        const char *epairs[][2] = { {"hello", "lo"}, {"hello", "he"}, {"hello", ""} };
        for (int i = 0; i < 3; i++) {
            a[0] = sv(epairs[i][0]);
            a[1] = sv(epairs[i][1]);
            en[i] = std_call(RT_STRING_ENDS, a, 2);
            irrt_release(&a[0]);
            irrt_release(&a[1]);
        }
        line(st, 3); /* print(starts...) */
        line(en, 3); /* print(ends...) */
    }
    /* trim (results wrapped in [..] by concat in the twin) */
    {
        const char *cases[] = {"  hi  ", "\t\n x \r\n", "", "a b"};
        for (int i = 0; i < 4; i++) {
            Val a[1];
            a[0] = sv(cases[i]);
            Val t = std_call(RT_STRING_TRIM, a, 1);
            Val lb = sv("[");
            Val c1;
            irrt_concat(&lb, &t, &c1, 0);
            Val rb = sv("]");
            Val c2;
            irrt_concat(&c1, &rb, &c2, 0);
            line(&c2, 1);
            irrt_release(&a[0]);
            irrt_release(&t);
            irrt_release(&lb);
            irrt_release(&c1);
            irrt_release(&rb);
        }
    }
    /* split: print(#split(...), first) or just # */
    {
        struct {
            const char *s;
            const char *sep;
        } cases[] = {
            {"a:b:c", ":"}, {"a::c", ":"}, {":a:", ":"}, {"", ":"},
            {"abc", ""}, {"no sep", "-"},
        };
        for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
            Val a[2];
            a[0] = sv(cases[i].s);
            a[1] = sv(cases[i].sep);
            Val parts = std_call(RT_STRING_SPLIT, a, 2);
            Val n = iv(irrt_len(&parts, 0));
            if (i == 0) {
                /* the twin also prints split(...)[1] */
                Val idx = iv(1);
                Val first;
                irrt_index(&parts, &idx, &first, 0);
                Val v[2] = { n, first };
                line(v, 2); /* consumes first's ref */
            } else {
                line(&n, 1);
            }
            irrt_release(&a[0]);
            irrt_release(&a[1]);
            irrt_release(&parts);
        }
    }
    /* codepoints */
    {
        Val a[1];
        a[0] = sv("AB\xc3\xa9");
        Val cps = std_call(RT_STRING_CODEPOINTS, a, 1);
        Val n = iv(irrt_len(&cps, 0));
        Val i1 = iv(1), i2 = iv(2), i3 = iv(3);
        Val c1, c2, c3;
        irrt_index(&cps, &i1, &c1, 0);
        irrt_index(&cps, &i2, &c2, 0);
        irrt_index(&cps, &i3, &c3, 0);
        Val v[4] = { n, c1, c2, c3 };
        line(v, 4);
        irrt_release(&c1);
        irrt_release(&c2);
        irrt_release(&c3);
        irrt_release(&a[0]);
        irrt_release(&cps);

        a[0] = sv("");
        Val empty = std_call(RT_STRING_CODEPOINTS, a, 1);
        Val n2 = iv(irrt_len(&empty, 0));
        line(&n2, 1);
        irrt_release(&a[0]);
        irrt_release(&empty);
    }

    /* math */
    {
        Val a[1];
        a[0] = iv(5);
        Val r1 = std_call(RT_MATH_ABS, a, 1);
        a[0] = fv(-2.5);
        Val r2 = std_call(RT_MATH_ABS, a, 1);
        a[0] = fv(0.0);
        Val r3 = std_call(RT_MATH_ABS, a, 1);
        Val v[3] = { r1, r2, r3 };
        line(v, 3);
    }
    {
        Val r[4];
        Val a[1];
        a[0] = fv(2.718);
        r[0] = std_call(RT_MATH_FLOOR, a, 1);
        a[0] = fv(-2.1);
        r[1] = std_call(RT_MATH_FLOOR, a, 1);
        a[0] = fv(2.1);
        r[2] = std_call(RT_MATH_CEIL, a, 1);
        a[0] = fv(-2.9);
        r[3] = std_call(RT_MATH_CEIL, a, 1);
        line(r, 4);
    }
    {
        Val r[3];
        Val a[1];
        a[0] = fv(144.0);
        r[0] = std_call(RT_MATH_SQRT, a, 1);
        a[0] = fv(2.0);
        r[1] = std_call(RT_MATH_SQRT, a, 1);
        a[0] = fv(0.0);
        r[2] = std_call(RT_MATH_SQRT, a, 1);
        line(r, 3);
    }
    {
        /* min(1,9,4) and max(1,9,4) */
        Val a[3];
        a[0] = iv(1);
        a[1] = iv(9);
        a[2] = iv(4);
        Val mn = std_call(RT_MATH_MIN, a, 3);
        Val mx = std_call(RT_MATH_MAX, a, 3);
        Val v[2] = { mn, mx };
        line(v, 2);
        Val b[2];
        b[0] = fv(-0.5);
        b[1] = iv(0);
        Val mn2 = std_call(RT_MATH_MIN, b, 2);
        line(&mn2, 1);
    }
    {
        Val a[2];
        a[0] = iv(2);
        a[1] = iv(10);
        Val r1 = std_call(RT_MATH_POW, a, 2);
        a[0] = fv(2.0);
        a[1] = fv(0.5);
        Val r2 = std_call(RT_MATH_POW, a, 2);
        a[0] = iv(9);
        a[1] = fv(0.5);
        Val r3 = std_call(RT_MATH_POW, a, 2);
        Val v[3] = { r1, r2, r3 };
        line(v, 3);
    }
    {
        Val a[2];
        a[0] = iv(9223372036854775807LL);
        a[1] = iv(1);
        pstd(RT_MATH_WRAPPING_ADD, a, 2);
        a[0] = iv(0);
        a[1] = iv(9223372036854775807LL);
        pstd(RT_MATH_WRAPPING_SUB, a, 2);
        a[0] = iv(9223372036854775807LL);
        a[1] = iv(2);
        pstd(RT_MATH_WRAPPING_MUL, a, 2);
    }
    {
        Val a[2];
        a[0] = iv(9223372036854775807LL);
        a[1] = iv(1);
        /* the twin prints "checked_add nil" when the Opt is nil */
        Val r = std_call(RT_MATH_CHECKED_ADD, a, 2);
        if (r.tag == IRR_TAG_NIL) {
            Val t = sv("checked_add nil");
            line(&t, 1);
        } else {
            irrt_release(&r);
        }
        a[0] = iv(2);
        a[1] = iv(3);
        Val r1 = std_call(RT_MATH_CHECKED_ADD, a, 2);
        a[0] = iv(0);
        a[1] = iv(9223372036854775807LL);
        Val r2 = std_call(RT_MATH_CHECKED_SUB, a, 2);
        a[0] = iv(3);
        a[1] = iv(4);
        Val r3 = std_call(RT_MATH_CHECKED_MUL, a, 2);
        Val v[3] = { r1, r2, r3 };
        line(v, 3);
        a[0] = iv(9223372036854775807LL);
        a[1] = iv(2);
        Val r4 = std_call(RT_MATH_CHECKED_MUL, a, 2);
        if (r4.tag == IRR_TAG_NIL) {
            Val t = sv("checked_mul nil");
            line(&t, 1);
        } else {
            irrt_release(&r4);
        }
    }
    {
        Val a[1];
        a[0] = fv(0.0);
        Val s1_ = std_call(RT_MATH_SIN, a, 1);
        Val c1 = std_call(RT_MATH_COS, a, 1);
        Val t1 = std_call(RT_MATH_TAN, a, 1);
        Val v[3] = { s1_, c1, t1 };
        line(v, 3);
        a[0] = fv(1.0);
        Val s2 = std_call(RT_MATH_SIN, a, 1);
        a[0] = fv(0.5);
        Val t2 = std_call(RT_MATH_TAN, a, 1);
        Val w[2] = { s2, t2 };
        line(w, 2);
    }
    {
        /* the PRNG battery: same seeds, same draws */
        Val a[3];
        a[0] = iv(42);
        std_call(RT_MATH_RANDOM_SEED, a, 1); /* nil result, dropped */
        a[0] = iv(1);
        a[1] = iv(6);
        Val d1 = std_call(RT_MATH_RANDOM, a, 2);
        Val d2 = std_call(RT_MATH_RANDOM, a, 2);
        Val d3 = std_call(RT_MATH_RANDOM, a, 2);
        Val v[3] = { d1, d2, d3 };
        line(v, 3);
        a[0] = iv(42);
        std_call(RT_MATH_RANDOM_SEED, a, 1);
        a[0] = iv(1);
        a[1] = iv(6);
        Val d4 = std_call(RT_MATH_RANDOM, a, 2);
        line(&d4, 1);
        Val b[1];
        b[0] = iv(5);
        Val d5 = std_call(RT_MATH_RANDOM, b, 1);
        line(&d5, 1);
        Val c[2];
        c[0] = iv(3);
        c[1] = iv(3);
        Val d6 = std_call(RT_MATH_RANDOM, c, 2);
        line(&d6, 1);
    }

    /* ---- table ---- */
    {
        Val xs_items[4] = { iv(5), iv(3), iv(9), iv(1) };
        Val xs;
        irrt_array_new(xs_items, 4, &xs, 0);
        Val a[2];
        a[0] = xs;
        a[1] = iv(7);
        std_call(RT_TABLE_INSERT, a, 2);
        Val n = iv(irrt_len(&xs, 0));
        line(&n, 1);
        /* sort then concat " < " */
        Val one = xs;
        Val sort_a[1];
        sort_a[0] = one;
        std_call(RT_TABLE_SORT, sort_a, 1);
        Val sep = sv(" < ");
        Val cc[2];
        cc[0] = xs;
        cc[1] = sep;
        Val j = std_call(RT_TABLE_CONCAT, cc, 2);
        line(&j, 1);
        irrt_release(&sep);
        /* remove last, print "removed " .. tostring(last) */
        Val rm[2];
        rm[0] = xs;
        rm[1] = iv(irrt_len(&xs, 0));
        Val last = std_call(RT_TABLE_REMOVE, rm, 2);
        Val ts;
        irrt_tostring(&last, &ts);
        Val pre = sv("removed ");
        Val cat1;
        irrt_concat(&pre, &ts, &cat1, 0);
        line(&cat1, 1);
        irrt_release(&last);
        irrt_release(&ts);
        irrt_release(&pre);
        /* concat "," ; reverse; concat again */
        Val sep2 = sv(",");
        Val cc2[2];
        cc2[0] = xs;
        cc2[1] = sep2;
        Val j2 = std_call(RT_TABLE_CONCAT, cc2, 2);
        line(&j2, 1);
        irrt_release(&sep2);
        Val rv[1];
        rv[0] = xs;
        std_call(RT_TABLE_REVERSE, rv, 1);
        Val sep3 = sv(",");
        Val cc3[2];
        cc3[0] = xs;
        cc3[1] = sep3;
        Val j3 = std_call(RT_TABLE_CONCAT, cc3, 2);
        line(&j3, 1);
        irrt_release(&sep3);
        /* contains 5 / 99 */
        Val c1a[2];
        c1a[0] = xs;
        c1a[1] = iv(5);
        Val has5 = std_call(RT_TABLE_CONTAINS, c1a, 2);
        c1a[1] = iv(99);
        Val has99 = std_call(RT_TABLE_CONTAINS, c1a, 2);
        Val hv[2] = { has5, has99 };
        line(hv, 2);
        irrt_release(&xs);
    }
    {
        /* words sort + concat */
        Val w[3];
        w[0] = sv("pear");
        w[1] = sv("fig");
        w[2] = sv("apple");
        Val words;
        irrt_array_new(w, 3, &words, 0);
        Val sa[1];
        sa[0] = words;
        std_call(RT_TABLE_SORT, sa, 1);
        Val sep = sv(",");
        Val cc[2];
        cc[0] = words;
        cc[1] = sep;
        Val j = std_call(RT_TABLE_CONCAT, cc, 2);
        line(&j, 1);
        irrt_release(&sep);
        irrt_release(&words);
    }
    {
        /* nested {1,2},{1,2} contains {1,2} */
        Val e1[2] = { iv(1), iv(2) };
        Val inner1;
        irrt_array_new(e1, 2, &inner1, 0);
        Val e2[2] = { iv(1), iv(2) };
        Val inner2;
        irrt_array_new(e2, 2, &inner2, 0);
        Val outer_items[2] = { inner1, inner2 };
        Val nested;
        irrt_array_new(outer_items, 2, &nested, 0);
        Val q1[2];
        q1[0] = nested;
        Val probe_items[2] = { iv(1), iv(2) };
        Val probe;
        irrt_array_new(probe_items, 2, &probe, 0);
        q1[1] = probe;
        Val has = std_call(RT_TABLE_CONTAINS, q1, 2);
        line(&has, 1);
        irrt_release(&nested);
        irrt_release(&probe);
    }
    {
        /* concat with no sep and with from */
        Val xs_items[4] = { iv(7), iv(5), iv(3), iv(1) };
        Val xs;
        irrt_array_new(xs_items, 4, &xs, 0);
        Val a1[1];
        a1[0] = xs;
        Val j1 = std_call(RT_TABLE_CONCAT, a1, 1);
        line(&j1, 1);
        Val sep = sv(",");
        Val a2[3];
        a2[0] = xs;
        a2[1] = sep;
        a2[2] = iv(2);
        Val j2 = std_call(RT_TABLE_CONCAT, a2, 3);
        line(&j2, 1);
        irrt_release(&sep);
        irrt_release(&xs);
    }
    {
        /* map/filter through the dispatch callbacks */
        Val src_items[3] = { iv(1), iv(2), iv(3) };
        Val src;
        irrt_array_new(src_items, 3, &src, 0);
        Val fn;
        irrt_val_from_func(0, &fn); /* double */
        Val a[2];
        a[0] = src;
        a[1] = fn;
        Val ys = std_call(RT_TABLE_MAP, a, 2);
        Val n = iv(irrt_len(&ys, 0));
        Val i1 = iv(1), i2 = iv(2), i3 = iv(3);
        Val y1, y2, y3;
        irrt_index(&ys, &i1, &y1, 0);
        irrt_index(&ys, &i2, &y2, 0);
        irrt_index(&ys, &i3, &y3, 0);
        Val v[4] = { n, y1, y2, y3 };
        line(v, 4); /* consumes the y refs */
        irrt_release(&src);
        irrt_release(&ys);

        Val f_items[4] = { iv(-1), iv(2), iv(-3), iv(4) };
        Val srcf;
        irrt_array_new(f_items, 4, &srcf, 0);
        Val fnp;
        irrt_val_from_func(1, &fnp); /* positive */
        Val b[2];
        b[0] = srcf;
        b[1] = fnp;
        Val zs = std_call(RT_TABLE_FILTER, b, 2);
        Val nz = iv(irrt_len(&zs, 0));
        Val z1, z2;
        irrt_index(&zs, &i1, &z1, 0);
        irrt_index(&zs, &i2, &z2, 0);
        Val w[3] = { nz, z1, z2 };
        line(w, 3); /* consumes the z refs */
        irrt_release(&srcf);
        irrt_release(&zs);

        Val s_items[3];
        s_items[0] = sv("a");
        s_items[1] = sv("bb");
        s_items[2] = sv("ccc");
        Val srcs;
        irrt_array_new(s_items, 3, &srcs, 0);
        Val fns;
        irrt_val_from_func(2, &fns); /* sizer */
        Val c[2];
        c[0] = srcs;
        c[1] = fns;
        Val ss = std_call(RT_TABLE_MAP, c, 2);
        Val ns = iv(irrt_len(&ss, 0));
        Val s1_, s2_, s3_;
        irrt_index(&ss, &i1, &s1_, 0);
        irrt_index(&ss, &i2, &s2_, 0);
        irrt_index(&ss, &i3, &s3_, 0);
        Val u[4] = { ns, s1_, s2_, s3_ };
        line(u, 4); /* consumes the s refs */
        irrt_release(&srcs); /* the s_items refs transferred to srcs */
        irrt_release(&ss);
    }

    /* ---- io ---- */
    {
        /* write t.txt, read it back, missing, bad target, stderr, dir */
        Val a[2];
        a[0] = sv("t.txt");
        a[1] = sv("h\xc3\xa9llo 42\n");
        Val w = std_call(RT_IO_WRITE_FILE, a, 2);
        line(&w, 1);
        irrt_release(&a[1]);
        irrt_release(&a[0]);

        Val b[1];
        b[0] = sv("t.txt");
        Val content = std_call(RT_IO_READ_FILE, b, 1);
        irrt_release(&b[0]);
        if (content.tag != IRR_TAG_NIL) {
            Val lb = sv("[");
            Val c1;
            irrt_concat(&lb, &content, &c1, 0);
            Val rb = sv("]");
            Val c2;
            irrt_concat(&c1, &rb, &c2, 0);
            line(&c2, 1);
            irrt_release(&lb);
            irrt_release(&c1);
            irrt_release(&rb);
            irrt_release(&content);
        }
        b[0] = sv("missing-xyz.txt");
        Val miss = std_call(RT_IO_READ_FILE, b, 1);
        irrt_release(&b[0]);
        Val miss_is_nil = irrt_val_from_bool(miss.tag == IRR_TAG_NIL);
        line(&miss_is_nil, 1);

        a[0] = sv("/nonexistent-dir-xyz/x");
        a[1] = sv("y");
        Val bad = std_call(RT_IO_WRITE_FILE, a, 2);
        line(&bad, 1);
        irrt_release(&a[1]);
        irrt_release(&a[0]);

        Val e[1];
        e[0] = sv("E: io.stderr has no newline");
        std_call(RT_IO_STDERR, e, 1);
        irrt_release(&e[0]);

        b[0] = sv(".");
        Val dir = std_call(RT_IO_READ_FILE, b, 1);
        irrt_release(&b[0]);
        line(&dir, 1); /* the twin prints the raw nil */
    }

    /* ---- os ---- */
    {
        /* os.args (from the process args) */
        Val a0[1];
        a0[0] = nilv();
        Val args = std_call(RT_OS_ARGS, a0, 0);
        Val n = iv(irrt_len(&args, 0));
        Val i1 = iv(1), i2 = iv(2);
        Val a1, a2;
        irrt_index(&args, &i1, &a1, 0);
        irrt_index(&args, &i2, &a2, 0);
        Val v[3] = { n, a1, a2 };
        line(v, 3); /* consumes the arg refs */
        irrt_release(&args);

        /* getenv set (harness env) and unset */
        Val g[1];
        g[0] = sv("IRR_STD_BATTERY_ENV");
        Val env = std_call(RT_OS_GETENV, g, 1);
        irrt_release(&g[0]);
        if (env.tag != IRR_TAG_NIL) {
            Val pre = sv("env=");
            Val cat;
            irrt_concat(&pre, &env, &cat, 0);
            line(&cat, 1);
            irrt_release(&pre);
            irrt_release(&env);
        }
        g[0] = sv("IRR_STD_BATTERY_UNSET");
        Val un = std_call(RT_OS_GETENV, g, 1);
        irrt_release(&g[0]);
        Val un_is_nil = irrt_val_from_bool(un.tag == IRR_TAG_NIL);
        line(&un_is_nil, 1);

        /* getpid > 0 */
        Val p[1];
        p[0] = nilv();
        Val pid = std_call(RT_OS_GETPID, p, 0);
        Val zero;
        irrt_val_from_int(0, &zero);
        Val gt;
        irrt_cmp_gt(&pid, &zero, &gt, 0);
        line(&gt, 1);

        /* remove: existing (t.txt from the io case), missing twice, dir */
        Val r[1];
        r[0] = sv("t.txt");
        Val r1 = std_call(RT_OS_REMOVE, r, 1);
        line(&r1, 1);
        Val r2 = std_call(RT_OS_REMOVE, r, 1);
        line(&r2, 1);
        irrt_release(&r[0]);
        r[0] = sv(".");
        Val r3 = std_call(RT_OS_REMOVE, r, 1);
        line(&r3, 1);
        irrt_release(&r[0]);

        /* os.run: echo (inherited stdio + code 0), false (1), missing
         * (nil), sh -c "exit 7" (7) */
        Val cmd = sv("/bin/echo");
        Val e1[1];
        e1[0] = sv("hello");
        Val e2[1];
        e2[0] = sv("world");
        Val earr_items[2] = { e1[0], e2[0] };
        Val earr;
        irrt_array_new(earr_items, 2, &earr, 0);
        Val ra[2];
        ra[0] = cmd;
        ra[1] = earr;
        Val rc1 = std_call(RT_OS_RUN, ra, 2);
        line(&rc1, 1);
        irrt_release(&earr); /* e1/e2's refs transferred to earr */
        irrt_release(&cmd);

        Val falsecmd = sv("/bin/false");
        Val empty_items[1] = { iv(0) };
        Val empty;
        irrt_array_new(empty_items, 0, &empty, 0);
        Val rb[2];
        rb[0] = falsecmd;
        rb[1] = empty;
        Val rc2 = std_call(RT_OS_RUN, rb, 2);
        line(&rc2, 1);
        irrt_release(&falsecmd);

        /* rb[1] still borrows `empty` — kept alive through this call */
        rb[0] = sv("definitely-not-a-real-cmd-xyz");
        Val rc3 = std_call(RT_OS_RUN, rb, 2);
        line(&rc3, 1); /* the twin prints the raw nil */
        irrt_release(&rb[0]);
        irrt_release(&empty);

        Val sh = sv("/bin/sh");
        Val dashc[1];
        dashc[0] = sv("-c");
        Val exit7[1];
        exit7[0] = sv("exit 7");
        Val sharr_items[2] = { dashc[0], exit7[0] };
        Val sharr;
        irrt_array_new(sharr_items, 2, &sharr, 0);
        Val rd[2];
        rd[0] = sh;
        rd[1] = sharr;
        Val rc4 = std_call(RT_OS_RUN, rd, 2);
        line(&rc4, 1);
        irrt_release(&sharr); /* dashc/exit7's refs transferred */
        irrt_release(&sh);
    }

    /* ---- builtins ---- */
    {
        Val deep_items[3] = { iv(1), iv(2), iv(3) };
        Val deep;
        irrt_array_new(deep_items, 3, &deep, 0);
        Val dc;
        irrt_deep_copy(&deep, &dc, 0);
        Val n = iv(irrt_len(&dc, 0));
        Val c1a[2];
        c1a[0] = dc;
        c1a[1] = iv(2);
        Val has2 = std_call(RT_TABLE_CONTAINS, c1a, 2);
        c1a[1] = iv(99);
        Val has99 = std_call(RT_TABLE_CONTAINS, c1a, 2);
        Val v[3] = { n, has2, has99 };
        line(v, 3);
        irrt_release(&deep);
        irrt_release(&dc);
    }
    {
        /* tostring over every shape */
        Val a[5];
        a[0] = iv(42);
        a[1] = fv(2.5);
        a[2] = irrt_val_from_bool(true);
        a[3] = nilv();
        a[4] = sv("s");
        Val t[5];
        for (int i = 0; i < 5; i++) {
            irrt_tostring(&a[i], &t[i]);
        }
        line(t, 5); /* consumes the t refs */
        irrt_release(&a[4]);

        Val arr_items[2] = { iv(1), iv(2) };
        Val arr;
        irrt_array_new(arr_items, 2, &arr, 0);
        Val ts;
        irrt_tostring(&arr, &ts);
        line(&ts, 1); /* consumes ts */
        irrt_release(&arr);

        RecPair p[2];
        p[0].key = (uint64_t)(uintptr_t)kx;
        p[0].val = iv(1);
        p[1].key = (uint64_t)(uintptr_t)irrt_intern_key("y", 1);
        p[1].val = sv("s");
        Val rec;
        irrt_record_new(p, 2, &rec, 0);
        irrt_tostring(&rec, &ts);
        line(&ts, 1); /* consumes ts */
        irrt_release(&rec);
    }
    {
        /* type_of over every shape */
        Val a[7];
        a[0] = iv(1);
        a[1] = fv(1.5);
        a[2] = irrt_val_from_bool(true);
        a[3] = nilv();
        a[4] = sv("s");
        Val arr_items[1] = { iv(0) };
        Val arr;
        irrt_array_new(arr_items, 0, &arr, 0);
        a[5] = arr;
        RecPair p[1];
        p[0].key = (uint64_t)(uintptr_t)irrt_intern_key("x", 1);
        p[0].val = iv(1);
        Val rec;
        irrt_record_new(p, 1, &rec, 0);
        a[6] = rec;
        Val t[7];
        for (int i = 0; i < 7; i++) {
            irrt_typeof(&a[i], &t[i]);
        }
        line(t, 7); /* consumes the t refs */
        irrt_release(&a[4]);
        irrt_release(&arr);
        irrt_release(&rec);
    }
    {
        /* tonumber: "3.5" -> 3.5, "nope" -> nil, 7 -> 7 */
        Val a[1];
        a[0] = sv("3.5");
        Val r;
        irrt_tonumber(&a[0], &r);
        line(&r, 1);
        irrt_release(&a[0]);
        irrt_release(&r);
        a[0] = sv("nope");
        Val r2;
        irrt_tonumber(&a[0], &r2);
        Val r2_is_nil = irrt_val_from_bool(r2.tag == IRR_TAG_NIL);
        irrt_release(&a[0]);
        a[0] = iv(7);
        Val r3;
        irrt_tonumber(&a[0], &r3);
        Val v[2] = { r2_is_nil, r3 };
        line(v, 2);
        irrt_release(&r3);
    }
}

/* ---- the fail cases ---- */

static void case_fail(const char *which) {
    if (strcmp(which, "fail_len_int") == 0) {
        Val a[1];
        a[0] = iv(42);
        Val o;
        irrt_std(RT_STRING_LEN, a, 1, &o, S_LEN_INT);
    } else if (strcmp(which, "fail_len_missing") == 0) {
        Val o;
        irrt_std(RT_STRING_LEN, NULL, 0, &o, S_LEN_INT);
    } else if (strcmp(which, "fail_sub_nil") == 0) {
        Val a[3];
        a[0] = sv("s");
        a[1] = iv(1);
        a[2] = nilv();
        Val o;
        irrt_std(RT_STRING_SUB, a, 3, &o, S_SUB_NIL);
    } else if (strcmp(which, "fail_sub_arg3") == 0) {
        Val a[3];
        a[0] = sv("s");
        a[1] = iv(1);
        a[2] = sv("junk");
        Val o;
        irrt_std(RT_STRING_SUB, a, 3, &o, S_SUB_ARG3);
    } else if (strcmp(which, "fail_rep_neg") == 0) {
        Val a[2];
        a[0] = sv("s");
        a[1] = iv(-1);
        Val o;
        irrt_std(RT_STRING_REP, a, 2, &o, S_REP_NEG);
    } else if (strcmp(which, "fail_rep_big") == 0) {
        Val a[2];
        a[0] = sv("s");
        a[1] = iv(1000001);
        Val o;
        irrt_std(RT_STRING_REP, a, 2, &o, S_REP_BIG);
    } else if (strcmp(which, "fail_fmt_brace") == 0) {
        Val a[2];
        a[0] = sv("{x}");
        a[1] = iv(1);
        Val o;
        irrt_std(RT_STRING_FORMAT, a, 2, &o, S_FMT_BRACE);
    } else if (strcmp(which, "fail_fmt_close") == 0) {
        Val a[1];
        a[0] = sv("a } b");
        Val o;
        irrt_std(RT_STRING_FORMAT, a, 1, &o, S_FMT_BRACE);
    } else if (strcmp(which, "fail_fmt_args") == 0) {
        Val a[2];
        a[0] = sv("{} {}");
        a[1] = iv(1);
        Val o;
        irrt_std(RT_STRING_FORMAT, a, 2, &o, S_FMT_ARGS);
    } else if (strcmp(which, "fail_byte_oob") == 0) {
        Val a[2];
        a[0] = sv("s");
        a[1] = iv(99);
        Val o;
        irrt_std(RT_STRING_BYTE, a, 2, &o, S_BYTE_OOB);
    } else if (strcmp(which, "fail_char_bad") == 0) {
        Val a[1];
        a[0] = iv(1114112);
        Val o;
        irrt_std(RT_STRING_CHAR, a, 1, &o, S_CHAR_BAD);
    } else if (strcmp(which, "fail_char_surrogate") == 0) {
        Val a[1];
        a[0] = iv(0xD800);
        Val o;
        irrt_std(RT_STRING_CHAR, a, 1, &o, S_CHAR_BAD);
    } else if (strcmp(which, "fail_insert_missing") == 0) {
        Val arr_items[1] = { iv(1) };
        Val arr;
        irrt_array_new(arr_items, 1, &arr, 0);
        Val a[1];
        a[0] = arr;
        Val o;
        irrt_std(RT_TABLE_INSERT, a, 1, &o, S_INS_MISS);
    } else if (strcmp(which, "fail_remove_oob") == 0) {
        Val arr_items[1] = { iv(1) };
        Val arr;
        irrt_array_new(arr_items, 1, &arr, 0);
        Val a[2];
        a[0] = arr;
        a[1] = iv(99);
        Val o;
        irrt_std(RT_TABLE_REMOVE, a, 2, &o, S_REM_OOB);
    } else if (strcmp(which, "fail_sort_mixed") == 0) {
        Val arr_items[2];
        arr_items[0] = iv(1);
        irrt_val_from_float(2.5, &arr_items[1]);
        Val arr;
        irrt_array_new(arr_items, 2, &arr, 0);
        Val a[1];
        a[0] = arr;
        Val o;
        irrt_std(RT_TABLE_SORT, a, 1, &o, S_SORT_MIX);
    } else if (strcmp(which, "fail_contains_missing") == 0) {
        Val arr_items[1] = { iv(1) };
        Val arr;
        irrt_array_new(arr_items, 1, &arr, 0);
        Val a[1];
        a[0] = arr;
        Val o;
        irrt_std(RT_TABLE_CONTAINS, a, 1, &o, S_CONT_MISS);
    } else if (strcmp(which, "fail_map_arr") == 0) {
        Val a[2];
        a[0] = iv(1);
        Val fn;
        irrt_val_from_func(0, &fn);
        a[1] = fn;
        Val o;
        irrt_std(RT_TABLE_MAP, a, 2, &o, S_MAP_ARR);
    } else if (strcmp(which, "fail_map_fn") == 0) {
        Val arr_items[1] = { iv(1) };
        Val arr;
        irrt_array_new(arr_items, 1, &arr, 0);
        Val a[2];
        a[0] = arr;
        a[1] = iv(1);
        Val o;
        irrt_std(RT_TABLE_MAP, a, 2, &o, S_MAP_FN);
    } else if (strcmp(which, "fail_sqrt_neg") == 0) {
        Val a[1];
        irrt_val_from_float(-1.0, &a[0]);
        Val o;
        irrt_std(RT_MATH_SQRT, a, 1, &o, S_SQRT_NEG);
    } else if (strcmp(which, "fail_random_range") == 0) {
        Val a[2];
        a[0] = iv(5);
        a[1] = iv(1);
        Val o;
        irrt_std(RT_MATH_RANDOM, a, 2, &o, S_RAND_RANGE);
    } else if (strcmp(which, "fail_read_missing") == 0) {
        Val o;
        irrt_std(RT_IO_READ_FILE, NULL, 0, &o, S_READ_MISS);
    } else if (strcmp(which, "fail_exit_str") == 0) {
        Val a[1];
        a[0] = sv("x");
        Val o;
        irrt_std(RT_OS_EXIT, a, 1, &o, S_EXIT_STR);
    } else if (strcmp(which, "fail_run_elem") == 0) {
        Val arr_items[1];
        irrt_val_from_int(1, &arr_items[0]);
        Val arr;
        irrt_array_new(arr_items, 1, &arr, 0);
        Val a[2];
        a[0] = sv("x");
        a[1] = arr;
        Val o;
        irrt_std(RT_OS_RUN, a, 2, &o, S_RUN_ELM);
    }
}

void irr_main(int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    (void)argv;
    (void)ret;
    /* the case selector comes from the environment (IRR_STD_CASE) so
     * os.args observes the process arguments the way the twin's do */
    const char *which = getenv("IRR_STD_CASE");
    if (!which) {
        which = "ok";
    }
    if (strncmp(which, "fail_", 5) == 0) {
        case_fail(which);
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
