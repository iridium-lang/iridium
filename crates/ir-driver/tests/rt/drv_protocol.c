/* drv_protocol.c — the emitted-code protocol battery (5b, part 6).
 *
 * Every panic kind the checked-op and slot protocols can produce that
 * the earlier batteries do not already drive: index OOB (read and
 * append, with the creation-site note), the moved family (slot read,
 * array element, global store read), unknown field (record and
 * non-record), records-indexed-by-name, set-field on a non-record,
 * ipairs called as a function, the not-a-function strictness symbol,
 * irrt_abort, wrong arity, and the recursion depth budget (default
 * and IRR_MAX_DEPTH). One case per process; the harness byte-compares
 * C-vs-Rust through the same site table.
 *
 * The ok half ("ok_*") pins the non-panicking sides of the same
 * protocol: OOB reads yield nil, append at len+1 works, the moved
 * marker poisons exactly the dropped slot, globals round-trip.
 */
#define _POSIX_C_SOURCE 200809L

#include "runtime.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* the strictness symbols (irrt_not_a_function, irrt_abort): since
 * the step-0 num-for abort gave Term::Abort its first producer
 * (Stage 5c), BOTH runtimes define them (ir-rt's copies landed with
 * it); they used to be C-side-only because no produced code called
 * them. The weak references stay (the address test keeps the
 * fallback arm compilable), but both legs now take the panic path —
 * the harness pins them driver-vs-driver. */
__attribute__((weak)) void irrt_not_a_function(uint32_t site);
__attribute__((weak)) void irrt_abort(const char *msg, size_t len, uint32_t site);

const unsigned char IRR_SRC[] =
    "-- protocol battery (drv_protocol.c)\n"
    "local xs = {1, 2}\n"
    "local gone = xs\n"
    "local r = {x = 1}\n"
    "print(xs[0])\n"
    "print(xs[9])\n"
    "xs[5] = 3\n"
    "local a = gone\n"
    "local b = gone\n"
    "local c = r.missing\n"
    "local d = (5).missing\n"
    "r[1] = 2\n"
    "local e = 5.x = 1\n"
    "local f = ipairs(xs)\n"
    "local g = unknown_thing(1)\n"
    "local h = unreachable_branch()\n"
    "local i = takes_two(1)\n"
    "local function loop(n)\n"
    "    return loop(n)\n"
    "end\n"
    "loop(0)\n";

enum {
    S_ARR = 0,  /* {1, 2}     — the array creation site */
    S_MOVE,     /* local gone = xs */
    S_REC,      /* {x = 1}    — the record creation site */
    S_OOB,      /* xs[0]      */
    S_OOB_W,    /* xs[5] = 3  */
    S_USE_A,    /* local a = gone */
    S_USE_B,    /* local b = gone */
    S_FIELD,    /* r.missing  */
    S_FIELD_ON, /* (5).missing */
    S_BYNAME,   /* r[1] = 2   */
    S_SET_ON,   /* 5.x = 1    */
    S_IPAIRS,   /* ipairs(xs) */
    S_NAFUNC,   /* unknown_thing(1) */
    S_ABORT,    /* unreachable_branch() */
    S_ARITY,    /* takes_two(1) */
    S_LOOP,     /* the recursive call */
    N_SITES
};

static uint32_t g_sites[N_SITES * 3];
uint32_t IRR_SITES[N_SITES * 3];
const uint64_t IRR_N_SITES = N_SITES;

const char IRR_KEYS[] = "x\0y\0";
static IrStr *g_keys_ptrs[2];
IrStr **IRR_KEYS_PTRS = g_keys_ptrs;
const uint64_t IRR_N_KEYS = 2;

int irr_argc = 0;
char **irr_argv = NULL;

void irr_dispatch(int64_t fid, int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    (void)argv;
    if (fid == 7) {
        /* the recursion callback: check depth, enter, recurse, exit */
        irrt_check_depth("loop", 4, S_LOOP);
        irrt_depth_enter();
        irr_dispatch(7, 1, argv, ret);
        irrt_depth_exit();
        return;
    }
    Val nil_ret;
    irrt_val_from_int(0, &nil_ret);
    nil_ret.tag = IRR_TAG_NIL;
    nil_ret.payload = 0;
    *ret = nil_ret;
}

static void put_site(unsigned id, const char *needle) {
    const char *src = (const char *)IRR_SRC;
    const char *at = strstr(src, needle);
    if (!at) {
        fprintf(stderr, "drv_protocol: needle missing: %s\n", needle);
        exit(70);
    }
    size_t lo = (size_t)(at - src);
    g_sites[id * 3 + 0] = 0;
    g_sites[id * 3 + 1] = (uint32_t)lo;
    g_sites[id * 3 + 2] = (uint32_t)(lo + strlen(needle));
}

static void build_sites(void) {
    put_site(S_ARR, "{1, 2}");
    put_site(S_MOVE, "local gone = xs");
    put_site(S_REC, "{x = 1}");
    put_site(S_OOB, "xs[0]");
    put_site(S_OOB_W, "xs[5] = 3");
    put_site(S_USE_A, "local a = gone");
    put_site(S_USE_B, "local b = gone");
    put_site(S_FIELD, "r.missing");
    put_site(S_FIELD_ON, "(5).missing");
    put_site(S_BYNAME, "r[1] = 2");
    put_site(S_SET_ON, "5.x = 1");
    put_site(S_IPAIRS, "ipairs(xs)");
    put_site(S_NAFUNC, "unknown_thing(1)");
    put_site(S_ABORT, "unreachable_branch()");
    put_site(S_ARITY, "takes_two(1)");
    put_site(S_LOOP, "loop(n)");
    memcpy(IRR_SITES, g_sites, sizeof g_sites);
}

static Val iv(int64_t x) {
    Val v;
    irrt_val_from_int(x, &v);
    return v;
}

static void print_one(Val v) {
    Val argv[1];
    argv[0] = v;
    irrt_print(argv, 1);
}

static void print_one_str(const char *s) {
    Val v;
    irrt_str_const(s, strlen(s), &v);
    print_one(v);
}

static Val mk_arr_12(void) {
    Val items[2] = { iv(1), iv(2) };
    Val a;
    irrt_array_new(items, 2, &a, S_ARR);
    return a;
}

static void case_ok_oob_reads(void) {
    /* (index 0 is the FAIL case: it panics IR0603) */
    Val a = mk_arr_12();
    Val nine = iv(9);
    Val r;
    irrt_index(&a, &nine, &r, S_OOB); /* beyond the end: nil, no panic */
    print_one(r);                     /* nil */
    Val neg = iv(-1);
    irrt_index(&a, &neg, &r, S_OOB); /* negative: nil too */
    print_one(r);
    irrt_release(&a);
}

static void case_ok_append(void) {
    Val a = mk_arr_12();
    Val three = iv(3);
    Val i3 = iv(3); /* len+1: the append position */
    irrt_set_index(&a, &i3, &three, S_OOB_W);
    print_one(iv(irrt_len(&a, 0))); /* 3 */
    Val r;
    irrt_index(&a, &i3, &r, S_OOB);
    print_one(r); /* 3 */
    irrt_release(&a);
}

static void case_ok_moved_poison(void) {
    /* drop a slot: the poison marker is readable back via typeof, and
     * exactly the dropped slot panics on use */
    Val a = mk_arr_12();
    Val moved;
    irrt_drop(&a, &moved, S_MOVE);
    Val t;
    irrt_typeof(&moved, &t);
    print_one(t); /* "moved" — print consumes the ref */
    Val b = mk_arr_12();
    print_one(iv(irrt_len(&b, 0))); /* the other value is untouched */
    irrt_release(&b);
}

static void case_ok_globals(void) {
    irrt_galloc(2);
    Val a = mk_arr_12();
    irrt_gset(0, &a); /* the store takes the ref */
    Val out;
    irrt_gget(0, &out, 0); /* out is a BORROWED copy: the store keeps the ref */
    print_one(iv(irrt_len(&out, 0))); /* 2 */
}

static void case_fail(const char *which) {
    if (strcmp(which, "fail_oob_read_zero") == 0) {
        Val a = mk_arr_12();
        Val zero = iv(0);
        Val r;
        irrt_index(&a, &zero, &r, S_OOB); /* index 0: IR0603 + note */
    } else if (strcmp(which, "fail_oob_write") == 0) {
        Val a = mk_arr_12();
        Val five = iv(5);
        Val three = iv(3);
        irrt_set_index(&a, &five, &three, S_OOB_W);
    } else if (strcmp(which, "fail_moved_slot") == 0) {
        Val a = mk_arr_12();
        Val moved;
        irrt_drop(&a, &moved, S_MOVE);
        Val r;
        irrt_read_slot(&moved, &r, S_USE_A);
    } else if (strcmp(which, "fail_moved_element") == 0) {
        /* the element-move protocol exactly as compile.rs lowers a
         * Place::Index drop: irrt_val_moved builds the marker (the
         * element's ref stays owned by the container — set_index
         * releases the old element itself), then the read-back sees
         * the marker and panics IR0382. An earlier shape built the
         * marker with the Place::Local slot-drop protocol instead
         * (irrt_drop(&a, ...)), which frees the array and leaves the
         * container dangling — every later access walked freed memory
         * and only looked right by allocator luck (ASan: deterministic
         * heap-use-after-free in irrt_set_index). */
        Val a = mk_arr_12();
        Val moved;
        irrt_val_moved(S_MOVE, &moved);
        Val one = iv(1);
        irrt_set_index(&a, &one, &moved, S_USE_A);
        Val r;
        irrt_index(&a, &one, &r, S_USE_B);
    } else if (strcmp(which, "fail_moved_global") == 0) {
        irrt_galloc(1);
        Val a = mk_arr_12();
        Val moved;
        irrt_drop(&a, &moved, S_MOVE);
        irrt_gset(0, &moved);
        Val out;
        irrt_gget(0, &out, S_USE_A);
    } else if (strcmp(which, "fail_unknown_field") == 0) {
        IrStr *kx = irrt_intern_key("x", 1);
        RecPair p[1];
        p[0].key = (uint64_t)(uintptr_t)kx;
        p[0].val = iv(1);
        Val r;
        irrt_record_new(p, 1, &r, S_REC);
        IrStr *missing = irrt_intern_key("missing", 7);
        Val out;
        irrt_get_field(&r, missing, &out, S_FIELD);
    } else if (strcmp(which, "fail_unknown_field_on") == 0) {
        IrStr *missing = irrt_intern_key("missing", 7);
        Val five = iv(5);
        Val out;
        irrt_get_field(&five, missing, &out, S_FIELD_ON);
    } else if (strcmp(which, "fail_records_by_name") == 0) {
        IrStr *kx = irrt_intern_key("x", 1);
        RecPair p[1];
        p[0].key = (uint64_t)(uintptr_t)kx;
        p[0].val = iv(1);
        Val r;
        irrt_record_new(p, 1, &r, S_REC);
        Val one = iv(1);
        Val two = iv(2);
        irrt_set_index(&r, &one, &two, S_BYNAME);
    } else if (strcmp(which, "fail_set_field_on") == 0) {
        IrStr *kx = irrt_intern_key("x", 1);
        Val five = iv(5);
        Val one = iv(1);
        irrt_set_field(&five, kx, &one, S_SET_ON);
    } else if (strcmp(which, "fail_ipairs") == 0) {
        Val a = mk_arr_12();
        Val out;
        irrt_ipairs(&a, &out, S_IPAIRS);
    } else if (strcmp(which, "fail_not_a_function") == 0) {
        if (irrt_not_a_function) {
            irrt_not_a_function(S_NAFUNC);
        }
        print_one_str("strictness symbol undefined on this runtime");
    } else if (strcmp(which, "fail_abort") == 0) {
        if (irrt_abort) {
            irrt_abort("this branch should be unreachable", 33, S_ABORT);
        }
        print_one_str("strictness symbol undefined on this runtime");
    } else if (strcmp(which, "fail_wrong_argc") == 0) {
        irrt_check_arity("takes_two", 10, 2, 1, S_ARITY);
    } else if (strcmp(which, "fail_depth") == 0) {
        /* recurse through the dispatch until the budget trips; the
         * effective budget comes from IRR_MAX_DEPTH (the harness sets
         * it small) or the 512 default */
        Val ret = iv(0);
        Val arg = iv(0);
        irr_dispatch(7, 1, &arg, &ret);
    }
}

void irr_main(int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    (void)argv;
    (void)ret;
    const char *which = (irr_argc >= 2) ? irr_argv[1] : "ok_oob_reads";
    if (strncmp(which, "fail_", 5) == 0) {
        case_fail(which);
    } else if (strcmp(which, "ok_append") == 0) {
        case_ok_append();
    } else if (strcmp(which, "ok_moved_poison") == 0) {
        case_ok_moved_poison();
    } else if (strcmp(which, "ok_globals") == 0) {
        case_ok_globals();
    } else {
        case_ok_oob_reads();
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
