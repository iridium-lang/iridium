/* drv_b_leaks.c — the 5b risk-area (b) golden driver.
 *
 * Compiled TWICE by the harness: once against rt/runtime.c (the C
 * port) and once against the Rust runtime staticlib
 * (target/rt-build/release/libir_rt.a — the oracle). The SAME driver
 * bytes run the SAME allocation choreography on both runtimes; the
 * leak reports (stderr), stdout and exit code must agree byte for
 * byte. Never hand-written expectations: the Rust leg IS the
 * expectation.
 *
 * The choreography (case "order") tells the whole story the report
 * has to reproduce, in pointer order = fresh-allocation order (every
 * live allocation happens before any free, so no tcache reuse can
 * reorder the live set — the plan's risk note; recycling order is
 * deliberately NOT pinned here):
 *
 *   keep1 = {10, 20}          site 0  LEAK (report #1, with snippet)
 *   keep2 = {x = 1, y = 2}    site 1  LEAK (report #2, header-only)
 *   drop  = {7}               site 2  released before exit: SILENT
 *   keep3 = {"elem"}          site 3  LEAK (#3; the element string is
 *                                      leaked too but strings carry
 *                                      site u32::MAX: never reported)
 *   keep4 = {a="x",
 *            b="y"}           site 4  LEAK (#4) — span crosses a line
 *   g     = {99}              site 5  held by the global store: the
 *                                      store releases at boot's exit,
 *                                      NOT a leak
 *   keep5 = copy(keep1)       site 6  LEAK (#5)
 *   three plain strings       —       two leaked, one released:
 *                                      strings never report either way
 *
 * Case "multiline": a single leaked record whose span crosses a line
 * boundary — the one report renders a two-line snippet (caret rows on
 * both lines), pinning the multi-line renderer.
 *
 * Case "exit": live leaks + os.exit(3) — an explicit exit never
 * reports (exit code 3, stdout evidence only).
 *
 * IRR_SITES is filled at runtime (before irr_boot) from strstr
 * offsets over IRR_SRC: the site table is data, the spans provably
 * point at the expression texts the report echoes.
 */
#define _POSIX_C_SOURCE 200809L

#include "runtime.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* --- the synthetic main.ir (the lines the spans point into) --- */
const unsigned char IRR_SRC[] =
    "-- leak-order golden (drv_b_leaks.c)\n"
    "local keep1 = {10, 20}\n"                /* line 2 */
    "local keep2 = {x = 1, y = 2}\n"          /* line 3 */
    "local drop = {7}\n"                      /* line 4 */
    "local keep3 = {\"elem\"}\n"              /* line 5 */
    "local keep4 = {a = \"x\",\n"             /* line 6 (span crosses) */
    "    b = \"y\"}\n"                        /* line 7 */
    "local g = {99}\n"                        /* line 8 */
    "local keep5 = copy(keep1)\n"             /* line 9 */
    "local s = \"silent strings never report\"\n"
    "local t = \"one of these is released\"\n";

/* site ids (index into IRR_SITES) */
enum {
    S_KEEP1 = 0, /* {10, 20}        */
    S_KEEP2 = 1, /* {x = 1, y = 2}  */
    S_DROP = 2,  /* {7}             */
    S_KEEP3 = 3, /* {"elem"}        */
    S_KEEP4 = 4, /* {a = "x",\n ... b = "y"} (crosses the newline) */
    S_G = 5,     /* {99}            */
    S_KEEP5 = 6, /* copy(keep1)     */
    N_SITES = 7
};

static uint32_t g_sites[N_SITES * 3]; /* (file, lo, hi) u32 triples */
uint32_t IRR_SITES[N_SITES * 3];      /* runtime-filled before boot */
const uint64_t IRR_N_SITES = N_SITES;

const char IRR_KEYS[] = "";
static IrStr *g_keys_ptrs[1];
IrStr **IRR_KEYS_PTRS = g_keys_ptrs;
const uint64_t IRR_N_KEYS = 0;

/* the trampoline mirrors the generated default arm: unknown fid
 * returns without touching ret (irrt_not_a_function exists only on
 * the C side; the Rust runtime leaves it undefined) */
void irr_dispatch(int64_t fid, int32_t argc, const Val *argv, Val *ret) {
    (void)fid;
    (void)argc;
    (void)argv;
    (void)ret;
}

/* byte offset of `needle` inside IRR_SRC (must be unique) */
static size_t src_off(const char *needle) {
    const char *src = (const char *)IRR_SRC;
    const char *at = strstr(src, needle);
    if (!at) {
        /* a programming error in the driver: fail loudly */
        fprintf(stderr, "drv_b_leaks: needle not found: %s\n", needle);
        exit(70);
    }
    return (size_t)(at - src);
}

static void put_site(unsigned id, const char *needle) {
    size_t lo = src_off(needle);
    uint32_t hi = (uint32_t)(lo + strlen(needle));
    g_sites[id * 3 + 0] = 0; /* file 0 (main.ir) */
    g_sites[id * 3 + 1] = (uint32_t)lo;
    g_sites[id * 3 + 2] = hi;
}

/* the multi-line span: from "{a =" through "b = \"y\"}" */
static void put_site4(void) {
    size_t lo = src_off("local keep4 = {a = \"x\"");
    lo += strlen("local keep4 = ");
    size_t hi = src_off("b = \"y\"}") + strlen("b = \"y\"}");
    g_sites[S_KEEP4 * 3 + 0] = 0;
    g_sites[S_KEEP4 * 3 + 1] = (uint32_t)lo;
    g_sites[S_KEEP4 * 3 + 2] = (uint32_t)hi;
}

static void build_sites(void) {
    put_site(S_KEEP1, "{10, 20}");
    put_site(S_KEEP2, "{x = 1, y = 2}");
    put_site(S_DROP, "{7}");
    put_site(S_KEEP3, "{\"elem\"}");
    put_site4();
    put_site(S_G, "{99}");
    put_site(S_KEEP5, "copy(keep1)");
    memcpy(IRR_SITES, g_sites, sizeof g_sites);
}

/* print(x): one consumed argument, the emitted shape */
static void print_one(Val v) {
    Val argv[1];
    argv[0] = v;
    irrt_print(argv, 1);
}

static Val int_val(int64_t i) {
    Val v;
    irrt_val_from_int(i, &v);
    return v;
}

/* the "order" choreography (see the file comment) */
static void case_order(void) {
    IrStr *kx = irrt_intern_key("x", 1);
    IrStr *ky = irrt_intern_key("y", 1);
    IrStr *ka = irrt_intern_key("a", 1);
    IrStr *kb = irrt_intern_key("b", 1);

    /* keep1 = {10, 20} at site 0 — LEAK #1 */
    Val items1[2];
    items1[0] = int_val(10);
    items1[1] = int_val(20);
    Val keep1;
    irrt_array_new(items1, 2, &keep1, S_KEEP1);

    /* keep2 = {x = 1, y = 2} at site 1 — LEAK #2 */
    RecPair pairs2[2];
    pairs2[0].key = (uint64_t)(uintptr_t)kx;
    pairs2[0].val = int_val(1);
    pairs2[1].key = (uint64_t)(uintptr_t)ky;
    pairs2[1].val = int_val(2);
    Val keep2;
    irrt_record_new(pairs2, 2, &keep2, S_KEEP2);

    /* drop = {7} at site 2 — released below: must stay silent */
    Val items3[1];
    items3[0] = int_val(7);
    Val drop;
    irrt_array_new(items3, 1, &drop, S_DROP);

    /* keep3 = {"elem"} at site 3 — LEAK #3 (element string silent) */
    Val elem;
    irrt_str_const("elem", 4, &elem);
    Val items4[1];
    items4[0] = elem;
    Val keep3;
    irrt_array_new(items4, 1, &keep3, S_KEEP3);

    /* keep4 = {a = "x", b = "y"} at site 4 — LEAK #4 (cross-line) */
    Val sx, sy;
    irrt_str_const("x", 1, &sx);
    irrt_str_const("y", 1, &sy);
    RecPair pairs5[2];
    pairs5[0].key = (uint64_t)(uintptr_t)ka;
    pairs5[0].val = sx;
    pairs5[1].key = (uint64_t)(uintptr_t)kb;
    pairs5[1].val = sy;
    Val keep4;
    irrt_record_new(pairs5, 2, &keep4, S_KEEP4);

    /* g = {99} at site 5 — into the global store (released by boot) */
    Val items6[1];
    items6[0] = int_val(99);
    Val g;
    irrt_array_new(items6, 1, &g, S_G);
    irrt_galloc(1);
    irrt_gset(0, &g); /* the store takes the ref */

    /* keep5 = copy(keep1) at site 6 — LEAK #5 */
    Val keep5;
    irrt_deep_copy(&keep1, &keep5, S_KEEP5);

    /* strings: two leaked, one released — none ever report */
    Val s1, s2, s3;
    irrt_str_const("silent strings never report", 28, &s1);
    irrt_str_const("this one is released", 20, &s2);
    irrt_str_const("also silent", 12, &s3);

    /* the releases: AFTER every allocation (fresh-ascending order
     * for the live set; see the file comment) */
    irrt_release(&drop); /* site 2 disappears from the registry */
    irrt_release(&s2);

    /* stdout evidence: a clone of keep1 (print consumes its ref;
     * keep1's own ref stays alive -> still a leak) */
    Val shown;
    irrt_clone(&keep1, &shown);
    print_one(shown);
}

/* "multiline": exactly one leak, its span crossing a line break */
static void case_multiline(void) {
    IrStr *ka = irrt_intern_key("a", 1);
    IrStr *kb = irrt_intern_key("b", 1);
    Val sx, sy;
    irrt_str_const("x", 1, &sx);
    irrt_str_const("y", 1, &sy);
    RecPair pairs[2];
    pairs[0].key = (uint64_t)(uintptr_t)ka;
    pairs[0].val = sx;
    pairs[1].key = (uint64_t)(uintptr_t)kb;
    pairs[1].val = sy;
    Val keep;
    irrt_record_new(pairs, 2, &keep, S_KEEP4); /* the cross-line site */
    print_one(int_val(1));
}

/* "reverse": every allocation happens before any free (fresh,
 * ascending addresses, allocator-policy-independent), and the deep
 * copy is the FIRST live allocation — a temporary array below it is
 * released at the very end. The snippet must therefore name the
 * copy's line (9). A runtime reporting in site-id order would name
 * line 2; in reverse-allocation order, line 6. */
static void case_reverse(void) {
    IrStr *kx = irrt_intern_key("x", 1);
    IrStr *ky = irrt_intern_key("y", 1);

    /* tmp = {1, 2} at site 2: allocated first, released LAST */
    Val titems[2];
    titems[0] = int_val(1);
    titems[1] = int_val(2);
    Val tmp;
    irrt_array_new(titems, 2, &tmp, S_DROP);

    /* c = copy(tmp) at site 6: the FIRST LIVE allocation */
    Val c;
    irrt_deep_copy(&tmp, &c, S_KEEP5);

    /* keep1..keep3 after: all above c in address order */
    Val items1[2];
    items1[0] = int_val(10);
    items1[1] = int_val(20);
    Val keep1;
    irrt_array_new(items1, 2, &keep1, S_KEEP1);

    RecPair pairs2[2];
    pairs2[0].key = (uint64_t)(uintptr_t)kx;
    pairs2[0].val = int_val(1);
    pairs2[1].key = (uint64_t)(uintptr_t)ky;
    pairs2[1].val = int_val(2);
    Val keep2;
    irrt_record_new(pairs2, 2, &keep2, S_KEEP2);

    Val elem;
    irrt_str_const("elem", 4, &elem);
    Val items4[1];
    items4[0] = elem;
    Val keep3;
    irrt_array_new(items4, 1, &keep3, S_KEEP3);

    irrt_release(&tmp); /* the last free: every live block is fresh */
    print_one(int_val(3));
}

/* "reuse": a free happens BETWEEN live allocations — the next
 * same-size block reuses the freed chunk (glibc tcache LIFO), so
 * keep1 lands BELOW the copy in memory and reports first. Which
 * object wins is allocator-policy-dependent; the property under
 * test is that BOTH runtimes (same libc) produce the same bytes —
 * the harness pins no line number for this case. */
static void case_reuse(void) {
    Val titems[2];
    titems[0] = int_val(1);
    titems[1] = int_val(2);
    Val tmp;
    irrt_array_new(titems, 2, &tmp, S_DROP);

    Val c;
    irrt_deep_copy(&tmp, &c, S_KEEP5);
    irrt_release(&tmp); /* the chunk goes back to the allocator */

    /* keep1 reuses tmp's chunk (same size class): below c */
    Val items1[2];
    items1[0] = int_val(10);
    items1[1] = int_val(20);
    Val keep1;
    irrt_array_new(items1, 2, &keep1, S_KEEP1);

    print_one(int_val(4));
}

/* "exit": live leaks, then os.exit(3) — no report, exit code 3 */
static void case_exit(void) {
    Val items[1];
    items[0] = int_val(5);
    Val leaked;
    irrt_array_new(items, 1, &leaked, S_KEEP1);
    print_one(int_val(2));
    Val code = int_val(3);
    Val out;
    irrt_std(44 /* OsExit */, &code, 1, &out, S_KEEP1);
    /* unreachable: os.exit never returns */
    print_one(out);
}

void irr_main(int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    (void)argv;
    (void)ret;
    const char *which = (irr_argc >= 2) ? irr_argv[1] : "order";
    if (strcmp(which, "order") == 0) {
        case_order();
    } else if (strcmp(which, "reverse") == 0) {
        case_reverse();
    } else if (strcmp(which, "reuse") == 0) {
        case_reuse();
    } else if (strcmp(which, "multiline") == 0) {
        case_multiline();
    } else {
        case_exit();
    }
}

/* caller-owned process args (see runtime.h) */
int irr_argc = 0;
char **irr_argv = NULL;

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
