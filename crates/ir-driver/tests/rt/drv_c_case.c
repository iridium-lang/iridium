/* drv_c_case.c — the 5b risk-area (c) golden driver.
 *
 * Case mapping (string.upper / string.lower) through the ABI, the way
 * emitted code calls it: irrt_std(STRING_UPPER/LOWER, argv, 1, out,
 * site). Compiled against BOTH runtimes (rt/runtime.c and the Rust
 * libir_rt.a): on ASCII input the legs must agree byte for byte; on
 * non-ASCII input the C runtime is deliberately ASCII-only (the
 * corpus audit found no non-ASCII case mapping anywhere; see
 * runtime.c's header comment and STAGE5_PLAN risk 3) — the harness
 * pins that divergence with a must_not check instead of papering
 * over it.
 *
 * Cases (argv[1]):
 *   "ok"    — read input.txt (one string per line); per line print
 *             string.upper(line) then string.lower(line). The .ir
 *             twin does the same through the language surface.
 *   "fail"  — string.upper(42): the ABI-level argument-type panic
 *             (IR0604 "string.upper: argument 1 must be a string").
 *             Unreachable from .ir (the type checker rejects the
 *             call before the runtime exists) — driver-vs-driver
 *             only, the runtime contract under test.
 */
#define _POSIX_C_SOURCE 200809L

#include "runtime.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

const unsigned char IRR_SRC[] =
    "-- case-mapping battery twin (drv_c_case.c)\n"
    "local content = io.read_file(\"input.txt\")\n"
    "if content == nil then\n"
    "    io.stderr(\"cannot read input.txt\\n\")\n"
    "    os.exit(3)\n"
    "end\n"
    "local lines = string.split(content, \"\\n\")\n"
    "for i = 1, #lines do\n"
    "    local s = lines[i]\n"
    "    if s ~= nil then\n"
    "        print(string.upper(s))\n"
    "        print(string.lower(s))\n"
    "    end\n"
    "end\n";

/* site 0: the string.upper call (the fail case's span) */
static uint32_t g_sites[3];
uint32_t IRR_SITES[3];
const uint64_t IRR_N_SITES = 1;

const char IRR_KEYS[] = "";
static IrStr *g_keys_ptrs[1];
IrStr **IRR_KEYS_PTRS = g_keys_ptrs;
const uint64_t IRR_N_KEYS = 0;

/* caller-owned process args (see runtime.h) */
int irr_argc = 0;
char **irr_argv = NULL;

/* the trampoline mirrors the generated default arm (returns; the
 * Rust runtime exports no irrt_not_a_function) */
void irr_dispatch(int64_t fid, int32_t argc, const Val *argv, Val *ret) {
    (void)fid;
    (void)argc;
    (void)argv;
    (void)ret;
}

static void build_sites(void) {
    const char *src = (const char *)IRR_SRC;
    const char *at = strstr(src, "string.upper(s)");
    if (!at) {
        fprintf(stderr, "drv_c_case: site needle missing\n");
        exit(70);
    }
    size_t lo = (size_t)(at - src);
    g_sites[0] = 0; /* file 0 */
    g_sites[1] = (uint32_t)lo;
    g_sites[2] = (uint32_t)(lo + strlen("string.upper(s)"));
    memcpy(IRR_SITES, g_sites, sizeof g_sites);
}

static void print_one(Val v) {
    Val argv[1];
    argv[0] = v;
    irrt_print(argv, 1);
}

static void case_ok(void) {
    FILE *f = fopen("input.txt", "rb");
    if (!f) {
        /* the twin reports via io.stderr + os.exit(3); same bytes */
        fwrite("cannot read input.txt\n", 1, 23, stderr);
        fflush(stdout);
        exit(3);
    }
    char *line = NULL;
    size_t cap = 0;
    ssize_t n;
    while ((n = getline(&line, &cap, f)) >= 0) {
        size_t len = (size_t)n;
        while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r')) {
            len--;
        }
        Val what;
        irrt_str_const(line, len, &what);
        Val argv[1];
        argv[0] = what; /* borrowed by irrt_std */
        Val upper;
        irrt_std(2 /* StringUpper */, argv, 1, &upper, 0);
        print_one(upper); /* consumes the result's ref */
        Val lower;
        irrt_std(3 /* StringLower */, argv, 1, &lower, 0);
        print_one(lower);
        irrt_release(&what);
    }
    free(line);
    fclose(f);
}

static void case_fail(void) {
    Val forty_two;
    irrt_val_from_int(42, &forty_two);
    Val argv[1];
    argv[0] = forty_two;
    Val out;
    irrt_std(2 /* StringUpper */, argv, 1, &out, 0);
    /* unreachable: the call panics */
    print_one(out);
}

void irr_main(int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    (void)argv;
    (void)ret;
    const char *which = (irr_argc >= 2) ? irr_argv[1] : "ok";
    if (strcmp(which, "fail") == 0) {
        case_fail();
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
