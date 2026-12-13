/* drv_a_float.c — the 5b risk-area (a) golden driver.
 *
 * Reads input.txt (one candidate per line, the same file the .ir twin
 * reads with io.read_file + string.split) and, per line, calls the
 * runtime EXACTLY the way emitted code calls the builtins under test:
 *   irrt_str_const   — materialize the line (Const::Str lowering)
 *   irrt_tonumber    — the parse under test (borrowed arg, out slot)
 *   irrt_tostring    — the float formatter under test
 *   irrt_print       — tab-joined show, args consumed
 * The .ir twin (prog.ir, the same text embedded as IRR_SRC) does the
 * same through the .ir surface; the harness compares this driver's
 * stdout/stderr/exit code byte-for-byte against the Rust tiers.
 */
#define _POSIX_C_SOURCE 200809L /* getline */

#include "runtime.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* --- the IRR_* data symbols every generated program defines --- */
const unsigned char IRR_SRC[] =
    "-- tonumber/tostring parity over the generated float battery\n"
    "local content = io.read_file(\"input.txt\")\n"
    "if content == nil then\n"
    "    io.stderr(\"cannot read input.txt\\n\")\n"
    "    os.exit(3)\n"
    "end\n"
    "local lines = string.split(content, \"\\n\")\n"
    "for i = 1, #lines do\n"
    "    local v = tonumber(lines[i])\n"
    "    if v == nil then\n"
    "        print(\"nil\")\n"
    "    else\n"
    "        print(tostring(v))\n"
    "    end\n"
    "end\n";
const unsigned char IRR_SITES[] = "";
const uint64_t IRR_N_SITES = 0;
const char IRR_KEYS[] = "";
static IrStr *g_keys_ptrs[1];
IrStr **IRR_KEYS_PTRS = g_keys_ptrs;
const uint64_t IRR_N_KEYS = 0;

/* every generated program carries a dispatch trampoline; this driver
 * never calls a function value, so its trampoline mirrors the
 * generated default arm: unknown fid returns without touching ret
 * (the Rust runtime exports no irrt_not_a_function — strictness
 * symbols exist only on the C side) */
void irr_dispatch(int64_t fid, int32_t argc, const Val *argv, Val *ret) {
    (void)fid;
    (void)argc;
    (void)argv;
    (void)ret;
}

static void print_one(Val v) {
    /* print(x): one consumed argument, the emitted shape */
    Val argv[1];
    argv[0] = v;
    irrt_print(argv, 1);
}

void irr_main(int32_t argc, const Val *argv, Val *ret) {
    (void)argc;
    (void)argv;
    (void)ret;
    FILE *f = fopen("input.txt", "rb");
    if (!f) {
        /* the twin reports via io.stderr + os.exit(3); same bytes here */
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
        Val num;
        irrt_tonumber(&what, &num);
        if (num.tag == IRR_TAG_NIL) {
            Val lit;
            irrt_str_const("nil", 3, &lit);
            irrt_release(&what);
            print_one(lit);
        } else {
            Val text;
            irrt_tostring(&num, &text);
            irrt_release(&what);
            irrt_release(&num);
            print_one(text);
        }
    }
    free(line);
    fclose(f);
}

/* The generated main shape: publish argv for os.args (irr_argc /
 * irr_argv are caller-owned globals the C runtime reads; the Rust
 * runtime uses std::env — both see the same process args), then
 * irr_boot(track) with the debug-profile leak flag. IRR_RT_TRACK=0
 * emulates the release profile (the harness flips it per case). */
int irr_argc = 0;
char **irr_argv = NULL;

int main(int argc, char **argv) {
    irr_argc = argc;
    irr_argv = argv;
    bool track = true;
    const char *t = getenv("IRR_RT_TRACK");
    if (t && strcmp(t, "0") == 0) {
        track = false;
    }
    return irr_boot(track);
}
