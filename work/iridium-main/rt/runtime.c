/* runtime.c — the Iridium C runtime (Stage 5, slice 5b).
 *
 * A single-translation-unit C11 port of the Rust runtime's observable
 * behavior (crates/ir-rt + the stdexec half of ir-hir), behind the ABI
 * rt/runtime.h documents — the same surface the Cranelift backend
 * imports, so slice 5c's C emitter can target it line for line and the
 * two runtimes stay interchangeable per link. See docs/STAGE5_PLAN.md
 * (c) for the mechanical-vs-rewrite split; every section below names
 * the Rust source it ports.
 *
 * Porting invariants (byte parity, pinned by tests/stage5.rs):
 *   - value model, refcounts, panics: identical message text, render,
 *     and exit codes (101) with ir-rt;
 *   - float→text: Rust's `{:.1}` for integral finite values (the exact
 *     expansion, one fractional digit) and shortest-round-trip Display
 *     in fixed notation otherwise — never exponent form;
 *   - tonumber: Rust f64::from_str grammar after a Unicode White_Space
 *     trim (never a superset like raw strtod);
 *   - leak reports: pointer order, IR0620 per live allocation, and the
 *     source_map-per-render file-id wart reproduced exactly (the first
 *     report in a process renders a snippet, later ones header-only —
 *     the same bytes ir-rt produces);
 *   - string.upper/lower: ASCII-only (the corpus audit found no
 *     non-ASCII case mapping anywhere; bytes >= 0x80 pass through
 *     unchanged — a documented divergence from the Rust tiers, pinned
 *     by a must_not test so it can only change deliberately);
 *   - stdout is switched to line-buffered at boot so print interleaves
 *     with io.stderr and child output exactly like Rust's LineWriter.
 *
 * C11, libc/libm only. POSIX symbols (waitpid, posix_spawn, ...) are
 * guarded; on a non-POSIX host the affected std calls return their
 * documented failure values instead of failing to compile.
 */

#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L /* waitpid, posix_spawn, unlink, ... */
#endif

#include "runtime.h"

#include <ctype.h>
#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void rt_oom(size_t size); /* irrt_malloc's failure path */
static IrStr *rt_str_new(const char *bytes, size_t len);
static const char *rt_str_bytes(const IrStr *p);
static uint64_t rt_max_call_depth(void);
static size_t g_depth; /* ir-rt DEPTH */
static bool rt_parse_f64(const char *s, size_t len, double *out);
/* container + value helpers, defined in their sections below */
static Val rt_val_nil(void);
static Val rt_arr_val(IrArray *a);
static Val rt_rec_val(IrRecord *r);
static Val rt_array_new_nils(size_t n);
static IrRecord *rt_record_new_empty(void);
static void rt_record_set(IrRecord *r, IrStr *key, Val v);
static bool rt_rec_lookup(IrRecord *r, IrStr *key, Val *out);
static void rt_array_push(IrArray *a, Val v);
static void rt_trim_digits(char *digits, size_t *nd);

/* ---- Sb (growable buffer) + the diagnostics types, needed early ---- */
typedef struct {
    char *buf;
    size_t len, cap;
} Sb;

typedef struct RtSpan {
    uint32_t file, lo, hi;
} RtSpan;

typedef struct RtDiag RtDiag;
static void rt_diag_note_str(RtDiag *d, Sb text);

/* ------------------------------------------------------------------ */
/* Sb: a growable byte buffer (Rust String's role in ir-rt)            */
/* (typedef above; operations here)                                   */
/* ------------------------------------------------------------------ */

static void sb_reserve(Sb *sb, size_t extra) {
    if (extra > (SIZE_MAX >> 2) || sb->len > (SIZE_MAX >> 2)) {
        rt_oom(extra); /* absurd ask: fail, never loop */
    }
    if (sb->len + extra + 1 <= sb->cap) {
        return;
    }
    size_t want = sb->cap ? sb->cap : 64;
    while (want < sb->len + extra + 1) {
        if (want > (SIZE_MAX >> 1)) {
            rt_oom(extra); /* growth would overflow */
        }
        want *= 2;
    }
    char *nb = (char *)realloc(sb->buf, want);
    if (!nb) {
        rt_oom(sb->len + extra + 1);
    }
    sb->buf = nb;
    sb->cap = want;
}

static void sb_init(Sb *sb) {
    sb->buf = NULL;
    sb->len = 0;
    sb->cap = 0;
}

static void sb_putc(Sb *sb, char c) {
    sb_reserve(sb, 1);
    sb->buf[sb->len++] = c;
    sb->buf[sb->len] = 0;
}

static void sb_puts(Sb *sb, const char *s) {
    size_t n = strlen(s);
    sb_reserve(sb, n);
    memcpy(sb->buf + sb->len, s, n);
    sb->len += n;
    sb->buf[sb->len] = 0;
}

static void sb_putn(Sb *sb, const char *s, size_t n) {
    sb_reserve(sb, n);
    memcpy(sb->buf + sb->len, s, n);
    sb->len += n;
    sb->buf[sb->len] = 0;
}

static void sb_repeat(Sb *sb, char c, size_t n) {
    sb_reserve(sb, n);
    memset(sb->buf + sb->len, c, n);
    sb->len += n;
    sb->buf[sb->len] = 0;
}

/* Decimal append (Rust's i64/u64 Display). */
static void sb_putu(Sb *sb, uint64_t v) {
    char tmp[32];
    int i = 0;
    if (v == 0) {
        sb_putc(sb, '0');
        return;
    }
    while (v > 0) {
        tmp[i++] = (char)('0' + (v % 10));
        v /= 10;
    }
    while (i > 0) {
        sb_putc(sb, tmp[--i]);
    }
}

static void sb_puti(Sb *sb, int64_t v) {
    if (v < 0) {
        sb_putc(sb, '-');
        /* avoid UB at INT64_MIN: negate as unsigned */
        sb_putu(sb, (uint64_t)(-(v + 1)) + 1);
    } else {
        sb_putu(sb, (uint64_t)v);
    }
}

static void sb_free(Sb *sb) {
    free(sb->buf);
    sb_init(sb);
}

/* ------------------------------------------------------------------ */
/* Unicode helpers (Rust str invariants: content is valid UTF-8)       */
/*                                                                     */
/* Lenient outside that contract: an invalid byte decodes as one       */
/* one-byte "code point" so walks never crash. Valid content never     */
/* hits the lenient paths (same guarantee &str gives ir-rt).           */
/* ------------------------------------------------------------------ */

/* Bytes of the code point starting at i (1..4). */
static size_t utf8_step(const char *s, size_t len, size_t i) {
    unsigned char b0 = (unsigned char)s[i];
    size_t rem = len - i;
    if (b0 < 0x80) {
        return 1;
    }
    if ((b0 & 0xE0) == 0xC0 && rem >= 2 && ((unsigned char)s[i + 1] & 0xC0) == 0x80) {
        return 2;
    }
    if ((b0 & 0xF0) == 0xE0 && rem >= 3 && ((unsigned char)s[i + 1] & 0xC0) == 0x80
        && ((unsigned char)s[i + 2] & 0xC0) == 0x80) {
        return 3;
    }
    if ((b0 & 0xF8) == 0xF0 && rem >= 4 && ((unsigned char)s[i + 1] & 0xC0) == 0x80
        && ((unsigned char)s[i + 2] & 0xC0) == 0x80 && ((unsigned char)s[i + 3] & 0xC0) == 0x80) {
        return 4;
    }
    return 1; /* invalid: treat as one byte */
}

/* Decode the code point at i; *step receives its length. */
static uint32_t utf8_decode(const char *s, size_t len, size_t i, size_t *step) {
    unsigned char b0 = (unsigned char)s[i];
    *step = utf8_step(s, len, i);
    switch (*step) {
    case 1:
        return b0;
    case 2:
        return ((uint32_t)(b0 & 0x1F) << 6) | (uint32_t)(s[i + 1] & 0x3F);
    case 3:
        return ((uint32_t)(b0 & 0x0F) << 12) | ((uint32_t)(s[i + 1] & 0x3F) << 6)
            | (uint32_t)(s[i + 2] & 0x3F);
    default:
        return ((uint32_t)(b0 & 0x07) << 18) | ((uint32_t)(s[i + 1] & 0x3F) << 12)
            | ((uint32_t)(s[i + 2] & 0x3F) << 6) | (uint32_t)(s[i + 3] & 0x3F);
    }
}


/* Code points in [begin, end) — Rust str::chars().count() over a
 * slice. */
static size_t utf8_count(const char *s, size_t begin, size_t end) {
    size_t n = 0, i = begin;
    while (i < end) {
        i += utf8_step(s, end, i);
        n++;
    }
    return n;
}


/* Rust char::is_whitespace — the Unicode White_Space property (the
 * complete 25-code-point list). Needed by str::trim (string.trim,
 * tonumber) so trimming matches Rust byte for byte. */
static bool is_unicode_ws(uint32_t cp) {
    switch (cp) {
    case 0x0009: case 0x000A: case 0x000B: case 0x000C: case 0x000D:
    case 0x0020: case 0x0085: case 0x00A0: case 0x1680:
    case 0x2000: case 0x2001: case 0x2002: case 0x2003: case 0x2004:
    case 0x2005: case 0x2006: case 0x2007: case 0x2008: case 0x2009:
    case 0x200A: case 0x2028: case 0x2029: case 0x202F: case 0x205F:
    case 0x3000:
        return true;
    default:
        return false;
    }
}

/* Rust str::trim in [begin,end): returns the trimmed range. */
static void ws_trim(const char *s, size_t *begin, size_t *end) {
    size_t b = *begin, e = *end;
    while (b < e) {
        size_t step;
        uint32_t cp = utf8_decode(s, e, b, &step);
        if (!is_unicode_ws(cp)) {
            break;
        }
        b += step;
    }
    while (e > b) {
        /* find the start of the last code point in [b, e) */
        size_t k = e - 1;
        while (k > b && ((unsigned char)s[k] & 0xC0) == 0x80) {
            k--;
        }
        size_t step;
        uint32_t cp = utf8_decode(s, e, k, &step);
        if (k + step != e) {
            step = e - k; /* lenient on invalid bytes */
        }
        if (!is_unicode_ws(cp)) {
            break;
        }
        e = k;
    }
    *begin = b;
    *end = e;
}

/* ------------------------------------------------------------------ */
/* The embedded data symbols (generated code / the test driver         */
/* provides them; layouts per ir-codegen/src/sites.rs)                 */
/* ------------------------------------------------------------------ */

extern const unsigned char IRR_SRC[];
extern const unsigned char IRR_SITES[];
extern const uint64_t IRR_N_SITES;

/* ir-rt/sites.rs: source(), n_sites(), span_of(). */
static const char *rt_source(void) {
    return (const char *)IRR_SRC;
}

static size_t rt_source_len(void) {
    return strlen((const char *)IRR_SRC); /* NUL-terminated */
}

static size_t rt_n_sites(void) {
    return (size_t)IRR_N_SITES;
}

static RtSpan rt_span_of(uint32_t site) {
    RtSpan s;
    s.file = 0xFFFFFFFFu; /* dummy (Span::dummy) */
    s.lo = 0;
    s.hi = 0;
    if ((size_t)site >= rt_n_sites()) {
        return s;
    }
    const unsigned char *base = IRR_SITES;
    s.file = (uint32_t)base[site * 12 + 0] | ((uint32_t)base[site * 12 + 1] << 8)
        | ((uint32_t)base[site * 12 + 2] << 16) | ((uint32_t)base[site * 12 + 3] << 24);
    s.lo = (uint32_t)base[site * 12 + 4] | ((uint32_t)base[site * 12 + 5] << 8)
        | ((uint32_t)base[site * 12 + 6] << 16) | ((uint32_t)base[site * 12 + 7] << 24);
    s.hi = (uint32_t)base[site * 12 + 8] | ((uint32_t)base[site * 12 + 9] << 8)
        | ((uint32_t)base[site * 12 + 10] << 16) | ((uint32_t)base[site * 12 + 11] << 24);
    return s;
}

/* ------------------------------------------------------------------ */
/* The one-file source map (ir-rt/sites.rs source_map + ir-span's      */
/* SourceFile), with the process-global file-id counter that source   */
/* map-per-render needs (the leak-report wart).                       */
/* ------------------------------------------------------------------ */

static uint32_t g_next_file_id = 0; /* ir-span FileId::next() */

typedef struct {
    uint32_t id; /* the id "main.ir" got in THIS map */
    const char *src;
    size_t src_len;
    size_t *line_starts; /* offset of each line start; [0] is always 0 */
    size_t n_lines;
} RtSrcMap;

static void rt_map_free(RtSrcMap *m) {
    free(m->line_starts);
    m->line_starts = NULL;
}

/* ir-span SourceFile::new + source_map(): a fresh map each call. */
static RtSrcMap rt_source_map(void) {
    RtSrcMap m;
    m.id = g_next_file_id++;
    m.src = rt_source();
    m.src_len = rt_source_len();
    /* count newlines, then build the starts array */
    size_t count = 1;
    for (size_t i = 0; i < m.src_len; i++) {
        if (m.src[i] == '\n') {
            count++;
        }
    }
    m.n_lines = count;
    m.line_starts = (size_t *)malloc(count * sizeof(size_t));
    if (!m.line_starts) {
        rt_oom(count * sizeof(size_t));
    }
    size_t k = 0;
    m.line_starts[k++] = 0;
    for (size_t i = 0; i < m.src_len; i++) {
        if (m.src[i] == '\n') {
            m.line_starts[k++] = i + 1;
        }
    }
    return m;
}

/* 1-based (line, column) for a byte offset; column counts code points;
 * an offset inside a multi-byte character counts the character
 * containing the byte (ir-span SourceFile::line_col's walk). Offsets
 * clamp to the last line. */
static void rt_line_col(const RtSrcMap *m, size_t offset, size_t *line, size_t *col) {
    if (offset > m->src_len) {
        offset = m->src_len;
    }
    /* binary search for the last line start <= offset */
    size_t lo = 0, hi = m->n_lines; /* line_starts indices */
    while (lo + 1 < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if (m->line_starts[mid] <= offset) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    size_t line_start = m->line_starts[lo];
    size_t c = 1, pos = line_start;
    while (pos < offset) {
        size_t step;
        utf8_decode(m->src, m->src_len, pos, &step);
        pos += step;
        c++;
    }
    *line = lo + 1;
    *col = c;
}

/* Line text without the trailing \r\n run (ir-span line_text). */
static size_t rt_line_range(const RtSrcMap *m, size_t line, size_t *begin, size_t *end) {
    if (line == 0 || line > m->n_lines) {
        *begin = 0;
        *end = 0;
        return 0;
    }
    size_t start = m->line_starts[line - 1];
    size_t e = (line < m->n_lines) ? m->line_starts[line] : m->src_len;
    while (e > start && (m->src[e - 1] == '\n' || m->src[e - 1] == '\r')) {
        e--;
    }
    *begin = start;
    *end = e;
    return e - start;
}

/* ------------------------------------------------------------------ */
/* Allocation + OOM (ir-rt irrt_malloc/irrt_free)                      */
/* ------------------------------------------------------------------ */

static void rt_oom(size_t size) {
    /* ir-rt: eprintln!("error: out of memory ({size} bytes)") + 101 */
    fprintf(stderr, "error: out of memory (%llu bytes)\n",
            (unsigned long long)size);
    exit(IRR_EXIT_PANIC);
}

void *irrt_malloc(size_t size) {
    void *p = malloc(size);
    if (!p) {
        rt_oom(size);
    }
    return p;
}

void irrt_free(void *p) {
    free(p);
}

/* ------------------------------------------------------------------ */
/* Leak registry (ir-rt's LIVE BTreeMap<ptr, site>)                    */
/*                                                                     */
/* A sorted array of (ptr, site) kept in ascending pointer order —     */
/* insertion and removal are binary search + memmove, which gives      */
/* BTreeMap's iteration order (pointer order) exactly. Report order    */
/* and membership are pinned by the 5b golden tests.                   */
/* ------------------------------------------------------------------ */

static bool rt_tracking = false;
static uint32_t rt_cur_site = 0xFFFFFFFFu; /* LEAK_CUR_SITE: u32::MAX */

static struct {
    void **ptrs;
    uint32_t *sites;
    size_t len, cap;
} rt_live;

static void rt_leak_insert_sorted(void *p, uint32_t site) {
    if (rt_live.len == rt_live.cap) {
        size_t want = rt_live.cap ? rt_live.cap * 2 : 16;
        void **np = (void **)realloc(rt_live.ptrs, want * sizeof(void *));
        uint32_t *ns = (uint32_t *)realloc(rt_live.sites, want * sizeof(uint32_t));
        if (!np || !ns) {
            rt_oom(want * sizeof(void *));
        }
        rt_live.ptrs = np;
        rt_live.sites = ns;
        rt_live.cap = want;
    }
    size_t lo = 0, hi = rt_live.len;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if (rt_live.ptrs[mid] < p) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    memmove(rt_live.ptrs + lo + 1, rt_live.ptrs + lo,
            (rt_live.len - lo) * sizeof(void *));
    memmove(rt_live.sites + lo + 1, rt_live.sites + lo,
            (rt_live.len - lo) * sizeof(uint32_t));
    rt_live.ptrs[lo] = p;
    rt_live.sites[lo] = site;
    rt_live.len++;
}

static void rt_leak_remove(void *p) {
    size_t lo = 0, hi = rt_live.len;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if (rt_live.ptrs[mid] < p) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if (lo < rt_live.len && rt_live.ptrs[lo] == p) {
        memmove(rt_live.ptrs + lo, rt_live.ptrs + lo + 1,
                (rt_live.len - lo - 1) * sizeof(void *));
        memmove(rt_live.sites + lo, rt_live.sites + lo + 1,
                (rt_live.len - lo - 1) * sizeof(uint32_t));
        rt_live.len--;
    }
}

/* leak_on_alloc / leak_on_free / leak_note_site / set_alloc_site */
static void rt_leak_on_alloc(void *p) {
    if (!rt_tracking) {
        return;
    }
    rt_leak_insert_sorted(p, rt_cur_site);
}

static void rt_leak_on_free(void *p) {
    if (!rt_tracking) {
        return;
    }
    rt_leak_remove(p);
}

static uint32_t rt_leak_note_site(void) {
    return rt_cur_site;
}

static void rt_set_alloc_site(uint32_t site) {
    rt_cur_site = site;
}

/* ------------------------------------------------------------------ */
/* Interned field keys (ir-rt intern_key / INTERN)                     */
/*                                                                     */
/* Linear table; never freed (excluded from leak reports via           */
/* site == u32::MAX, exactly like ir-rt).                              */
/* ------------------------------------------------------------------ */

static struct {
    IrStr **ptrs;
    size_t len, cap;
} rt_intern;

static IrStr *rt_intern_get(const char *name, size_t len) {
    for (size_t i = 0; i < rt_intern.len; i++) {
        IrStr *p = rt_intern.ptrs[i];
        if (p->len == len && memcmp(rt_str_bytes(p), name, len) == 0) {
            return p;
        }
    }
    return NULL;
}

static IrStr *rt_intern_key(const char *name, size_t len) {
    IrStr *p = rt_intern_get(name, len);
    if (p) {
        return p;
    }
    p = rt_str_new(name, len);
    if (rt_intern.len == rt_intern.cap) {
        size_t want = rt_intern.cap ? rt_intern.cap * 2 : 16;
        IrStr **np = (IrStr **)realloc(rt_intern.ptrs, want * sizeof(IrStr *));
        if (!np) {
            rt_oom(want * sizeof(IrStr *));
        }
        rt_intern.ptrs = np;
        rt_intern.cap = want;
    }
    rt_intern.ptrs[rt_intern.len++] = p;
    return p;
}

/* ------------------------------------------------------------------ */
/* Strings (ir-rt IrStr / str_new / ensure_cpidx / cpidx_free)         */

static const char *rt_str_bytes(const IrStr *p) {
    return p->bytes;
}

static size_t rt_str_size(size_t len) {
    return sizeof(IrStr) + len;
}

/* str_new: refs = 1, leak site = the CURRENT site (u32::MAX outside
 * constructors — interned keys never report), len0 = byte length. */
static IrStr *rt_str_new(const char *bytes, size_t len) {
    IrStr *p = (IrStr *)irrt_malloc(rt_str_size(len));
    p->hdr.refs = 1;
    p->hdr.site = rt_leak_note_site();
    p->hdr.len0 = (uint32_t)len;
    p->len = len;
    p->cpidx = NULL;
    if (len) {
        memcpy(p->bytes, bytes, len);
    }
    rt_leak_on_alloc(p);
    return p;
}

static void rt_cpidx_free(IrStr *p) {
    if (p->cpidx) {
        free(p->cpidx->offs);
        free(p->cpidx);
        p->cpidx = NULL;
    }
}

/* ensure_cpidx: n code points + offs[0..=n] byte offsets, offs[n]==len. */
static IrCpIndex *rt_ensure_cpidx(IrStr *p) {
    if (!p->cpidx) {
        size_t n = utf8_count(rt_str_bytes(p), 0, p->len);
        IrCpIndex *ix = (IrCpIndex *)malloc(sizeof(IrCpIndex));
        if (!ix) {
            rt_oom(sizeof(IrCpIndex));
        }
        ix->n = (uint32_t)n;
        ix->offs = (uint32_t *)malloc((n + 1) * sizeof(uint32_t));
        if (!ix->offs) {
            rt_oom((n + 1) * sizeof(uint32_t));
        }
        size_t i = 0, k = 0;
        ix->offs[k++] = 0;
        while (i < p->len) {
            i += utf8_step(rt_str_bytes(p), p->len, i);
            ix->offs[k++] = (uint32_t)i;
        }
        p->cpidx = ix;
    }
    return p->cpidx;
}

/* ------------------------------------------------------------------ */
/* Refcounting (ir-rt ref_inc / ref_dec / val_clone / val_drop)        */
/* ------------------------------------------------------------------ */

static void rt_ref_inc(void *p) {
    ((RcHeader *)p)->refs += 1;
}

static void rt_val_drop(Val v); /* forward: containers release children */

static void rt_ref_dec(void *p, uint8_t kind) {
    RcHeader *h = (RcHeader *)p;
    if (h->refs == 0) {
        return; /* defensive: never underflow */
    }
    h->refs -= 1;
    if (h->refs != 0) {
        return;
    }
    rt_leak_on_free(p);
    switch (kind) {
    case IRR_TAG_STR:
        rt_cpidx_free((IrStr *)p);
        break;
    case IRR_TAG_ARRAY: {
        IrArray *a = (IrArray *)p;
        for (size_t i = 0; i < a->len; i++) {
            rt_val_drop(a->vec[i]);
        }
        free(a->vec);
        break;
    }
    case IRR_TAG_RECORD: {
        IrRecord *r = (IrRecord *)p;
        for (size_t i = 0; i < r->len; i++) {
            rt_val_drop(r->map[i].val);
        }
        free(r->map);
        break;
    }
    default:
        break;
    }
    free(p);
}

static Val rt_val_clone(Val v) {
    if (v.tag == IRR_TAG_STR || v.tag == IRR_TAG_ARRAY || v.tag == IRR_TAG_RECORD) {
        rt_ref_inc((void *)(uintptr_t)v.payload);
    }
    return v;
}

static void rt_val_drop(Val v) {
    switch (v.tag) {
    case IRR_TAG_STR:
    case IRR_TAG_ARRAY:
    case IRR_TAG_RECORD:
        rt_ref_dec((void *)(uintptr_t)v.payload, v.tag);
        break;
    default:
        break;
    }
}

/* ------------------------------------------------------------------ */
/* Diagnostics (ir-diag lib.rs + render.rs) — the full rustc-shaped    */
/* renderer, ColorMode::Never, so panics render byte-identically to    */
/* `ir run` under NO_COLOR on every tier.                              */
/* ------------------------------------------------------------------ */

typedef struct {
    RtSpan span;
    const char *text; /* label text; "" renders carets only */
} RtLabel;

typedef struct {
    uint32_t file; /* snippet file id (primary label's) */
    RtLabel labels[8];
    int n_labels;
} RtSnippet;

typedef struct RtDiag {
    const char *code;    /* "IR0601" */
    /* message is built into an Sb the caller keeps alive */
    Sb message;
    RtSnippet primary;
    RtSnippet children[4];
    int n_children;
    const char *helps[4];
    int n_helps;
    const char *notes[4];
    int n_notes;
} RtDiag;

static void rt_diag_init(RtDiag *d, const char *code, RtSpan span) {
    memset(d, 0, sizeof *d);
    d->code = code;
    sb_init(&d->message);
    d->primary.file = span.file;
    d->primary.labels[0].span = span;
    d->primary.labels[0].text = "";
    d->primary.n_labels = 1;
}

static void rt_diag_label(RtDiag *d, const char *text) {
    d->primary.labels[0].text = text;
}

static void rt_diag_secondary(RtDiag *d, RtSpan span, const char *text) {
    if (d->primary.n_labels < 8) {
        d->primary.labels[d->primary.n_labels].span = span;
        d->primary.labels[d->primary.n_labels].text = text;
        d->primary.n_labels++;
    }
}

static void rt_diag_child(RtDiag *d, RtSpan span, const char *text) {
    if (d->n_children < 4) {
        RtSnippet *s = &d->children[d->n_children++];
        s->file = span.file;
        s->labels[0].span = span;
        s->labels[0].text = text;
        s->n_labels = 1;
    }
}

static void rt_diag_help(RtDiag *d, const char *text) {
    if (d->n_helps < 4) {
        d->helps[d->n_helps++] = text;
    }
}

static void rt_diag_note(RtDiag *d, const char *text) {
    if (d->n_notes < 4) {
        d->notes[d->n_notes++] = text;
    }
}

/* render_snippet: `--> file:line:col`, the source echo, the caret
 * lines. Unknown file ids (module sites / dummy spans) skip the whole
 * snippet — ir-rt's behavior (the module-source wart). */
static void rt_render_snippet(Sb *out, const RtSrcMap *m, const RtSnippet *snip) {
    if (snip->file != m->id) {
        return; /* sm.get(file) == None */
    }
    RtSpan primary = snip->labels[0].span;
    size_t line, col;
    rt_line_col(m, primary.lo, &line, &col);
    /* "  --> main.ir:L:C" (file name is always "main.ir") */
    sb_puts(out, "  --> main.ir:");
    sb_putu(out, (uint64_t)line);
    sb_putc(out, ':');
    sb_putu(out, (uint64_t)col);
    sb_putc(out, '\n');

    /* line -> labels map (ascending line order). Small: linear build. */
    struct LineLabs {
        size_t line;
        size_t lo, hi;
        int order;
        const char *text;
        bool primary;
    } labs[64];
    int n_labs = 0;
    for (int oi = 0; oi < snip->n_labels; oi++) {
        const RtLabel *lab = &snip->labels[oi];
        size_t l1, c1, l2, c2;
        rt_line_col(m, lab->span.lo, &l1, &c1);
        size_t hi_m1 = lab->span.hi > 0 ? lab->span.hi - 1 : lab->span.lo;
        rt_line_col(m, hi_m1, &l2, &c2);
        if (l2 < l1) {
            l2 = l1;
        }
        for (size_t l = l1; l <= l2; l++) {
            if (n_labs >= 64) {
                break;
            }
            size_t lo = (l == l1) ? c1 : 1;
            size_t hi;
            if (l == l2) {
                hi = c2;
            } else {
                size_t b, e;
                rt_line_range(m, l, &b, &e);
                hi = utf8_count(m->src, b, e) + 1;
            }
            labs[n_labs].line = l;
            labs[n_labs].lo = lo;
            labs[n_labs].hi = hi;
            labs[n_labs].order = oi;
            labs[n_labs].text = lab->text;
            labs[n_labs].primary = (oi == 0);
            n_labs++;
        }
    }
    if (n_labs == 0) {
        return;
    }
    /* last_line and width = max(len(line#), 2) */
    size_t last_line = 0;
    for (int i = 0; i < n_labs; i++) {
        if (labs[i].line > last_line) {
            last_line = labs[i].line;
        }
    }
    size_t width = 2;
    {
        size_t wl = 1;
        uint64_t v = last_line;
        while (v >= 10) {
            v /= 10;
            wl++;
        }
        if (last_line == 0) {
            wl = 1;
        }
        if (wl > width) {
            width = wl;
        }
    }

    /* leading blank gutter line: "%{width}s |" */
    sb_repeat(out, ' ', width);
    sb_puts(out, " |\n");

    /* lines in ascending order, with "..." for gaps */
    size_t prev_line = 0;
    bool have_prev = false;
    /* iterate lines ascending: labs were pushed per label (label order,
     * then line order within); sort by line with a stable pass */
    for (int i = 0; i < n_labs; i++) {
        for (int j = i + 1; j < n_labs; j++) {
            if (labs[j].line < labs[i].line) {
                struct LineLabs t = labs[i];
                labs[i] = labs[j];
                labs[j] = t;
            }
        }
    }
    for (int i = 0; i < n_labs; i++) {
        size_t l = labs[i].line;
        if (have_prev && l > prev_line + 1) {
            /* gap line: "%{width+1}s ..." */
            sb_repeat(out, ' ', width + 1);
            sb_puts(out, " ...\n");
        }
        /* within one line, sort by order */
        int j = i;
        while (j < n_labs && labs[j].line == l) {
            j++;
        }
        /* stable insertion sort by order */
        for (int a = i; a < j; a++) {
            for (int b = a + 1; b < j; b++) {
                if (labs[b].order < labs[a].order) {
                    struct LineLabs t = labs[a];
                    labs[a] = labs[b];
                    labs[b] = t;
                }
            }
        }
        /* the source line (print once for the group) */
        {
            size_t b, e;
            rt_line_range(m, l, &b, &e);
            char num[32];
            int nw = 0;
            {
                uint64_t v = l;
                char tmp[32];
                if (v == 0) {
                    tmp[nw++] = '0';
                }
                while (v > 0) {
                    tmp[nw++] = (char)('0' + (v % 10));
                    v /= 10;
                }
                for (int k = 0; k < nw; k++) {
                    num[k] = tmp[nw - 1 - k];
                }
                num[nw] = 0;
            }
            /* "%{width}d | text" */
            for (int k = 0; k < (int)width - nw; k++) {
                sb_putc(out, ' ');
            }
            sb_puts(out, num);
            sb_puts(out, " | ");
            sb_putn(out, m->src + b, e - b);
            sb_putc(out, '\n');
        }
        for (int a = i; a < j; a++) {
            char ch = labs[a].primary ? '^' : '-';
            size_t n = labs[a].hi > labs[a].lo ? labs[a].hi - labs[a].lo : 1;
            sb_repeat(out, ' ', width);
            sb_puts(out, " | ");
            sb_repeat(out, ' ', labs[a].lo > 0 ? labs[a].lo - 1 : 0);
            sb_repeat(out, ch, n);
            if (labs[a].text[0]) {
                sb_putc(out, ' ');
                sb_puts(out, labs[a].text);
            }
            sb_putc(out, '\n');
        }
        have_prev = true;
        prev_line = l;
        i = j - 1;
    }
}

/* render(): header, snippets, the "   |" block, helps then notes. */
static void rt_render(Sb *out, const RtDiag *d, const RtSrcMap *m) {
    /* error[CODE]: message */
    sb_puts(out, "error[");
    sb_puts(out, d->code);
    sb_puts(out, "]: ");
    sb_putn(out, d->message.buf, d->message.len);
    sb_putc(out, '\n');
    rt_render_snippet(out, m, &d->primary);
    for (int i = 0; i < d->n_children; i++) {
        rt_render_snippet(out, m, &d->children[i]);
    }
    if (d->n_helps > 0 || d->n_notes > 0) {
        sb_puts(out, "   |\n");
    }
    for (int i = 0; i < d->n_helps; i++) {
        sb_puts(out, "   = help: ");
        sb_puts(out, d->helps[i]);
        sb_putc(out, '\n');
    }
    for (int i = 0; i < d->n_notes; i++) {
        sb_puts(out, "   note: ");
        sb_puts(out, d->notes[i]);
        sb_putc(out, '\n');
    }
}

/* panic_diag: render to stderr, exit 101. Never returns. */
static void rt_panic_diag(RtDiag *d) {
    RtSrcMap m = rt_source_map();
    Sb out;
    sb_init(&out);
    rt_render(&out, d, &m);
    fwrite(out.buf, 1, out.len, stderr);
    sb_free(&out);
    rt_map_free(&m);
    sb_free(&d->message);
    exit(IRR_EXIT_PANIC);
}

/* ---- the panic shapes (ir-rt's rt_*_panic functions) ---- */

static const char *rt_type_name(const Val *v); /* forward (show section) */

static void rt_moved_panic(uint32_t moved_site, uint32_t use_site) {
    RtSpan m = rt_span_of(moved_site), u = rt_span_of(use_site);
    RtDiag d;
    rt_diag_init(&d, "IR0382", u);
    sb_puts(&d.message, "this value was moved and can no longer be used");
    rt_diag_label(&d, "used here after the move");
    rt_diag_secondary(&d, m, "moved here");
    rt_diag_help(&d, "if you need both, use `copy(x)` before the move");
    rt_panic_diag(&d);
}


static void rt_oob_panic(uint64_t index, uint64_t len, uint32_t at_site,
                         bool have_alloc, uint32_t alloc_site, uint64_t alloc_len) {
    RtDiag d;
    rt_diag_init(&d, "IR0603", rt_span_of(at_site));
    sb_puts(&d.message, "index ");
    sb_putu(&d.message, index);
    sb_puts(&d.message, " is out of range (the array has ");
    sb_putu(&d.message, len);
    sb_puts(&d.message, len == 1 ? " element, valid 1.." : " elements, valid 1..");
    sb_putu(&d.message, len);
    sb_puts(&d.message, ")");
    rt_diag_label(&d, "accessed here");
    rt_diag_help(&d, "check the range first: `if i >= 1 and i <= #xs then ... end`");
    if (have_alloc) {
        rt_diag_child(&d, rt_span_of(alloc_site), "the array was created here");
        Sb note;
        sb_init(&note);
        sb_puts(&note, "the array was created with ");
        sb_putu(&note, alloc_len);
        sb_puts(&note, " elements");
        rt_diag_note_str(&d, note);
        sb_free(&note);
    }
    rt_panic_diag(&d);
}

static void rt_unknown_field_record(const char *field, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0410", rt_span_of(site));
    sb_puts(&d.message, "this record has no field `");
    sb_puts(&d.message, field);
    sb_puts(&d.message, "`");
    rt_panic_diag(&d);
}

static void rt_unknown_field_on(Val v, const char *field, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0410", rt_span_of(site));
    sb_puts(&d.message, "a ");
    sb_puts(&d.message, rt_type_name(&v));
    sb_puts(&d.message, " has no field `");
    sb_puts(&d.message, field);
    sb_puts(&d.message, "`");
    rt_panic_diag(&d);
}

static void rt_bad_index(Val base, Val index, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "cannot index a ");
    sb_puts(&d.message, rt_type_name(&base));
    sb_puts(&d.message, " with a ");
    sb_puts(&d.message, rt_type_name(&index));
    rt_panic_diag(&d);
}

static void rt_records_by_name(uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "records are indexed by field name, not position");
    rt_diag_help(&d, "use `.field` for records; `[i]` is for arrays");
    rt_panic_diag(&d);
}

static void rt_set_field_on(const char *field, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "cannot set field `");
    sb_puts(&d.message, field);
    sb_puts(&d.message, "` on this value");
    rt_panic_diag(&d);
}

static void rt_not_a_function_panic(uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0304", rt_span_of(site));
    sb_puts(&d.message, "this function could not be resolved");
    rt_panic_diag(&d);
}

static void rt_recursion_panic(const char *name, size_t name_len, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0605", rt_span_of(site));
    sb_puts(&d.message, "`");
    sb_putn(&d.message, name, name_len);
    sb_puts(&d.message, "` called itself more than ");
    sb_putu(&d.message, rt_max_call_depth());
    sb_puts(&d.message, " times without returning");
    rt_diag_help(&d, "look for a missing base case in the recursion");
    Sb note;
    sb_init(&note);
    sb_puts(&note, "nested call depth: ");
    sb_putu(&note, g_depth);
    rt_diag_note_str(&d, note);
    sb_free(&note);
    rt_panic_diag(&d);
}

static void rt_wrong_argc(const char *name, size_t name_len, uint64_t want,
                          int64_t got, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0303", rt_span_of(site));
    sb_puts(&d.message, "`");
    sb_putn(&d.message, name, name_len);
    sb_puts(&d.message, "` takes ");
    sb_putu(&d.message, want);
    sb_puts(&d.message, want == 1 ? " argument, but " : " arguments, but ");
    sb_puti(&d.message, got);
    sb_puts(&d.message, got == 1 ? " was given" : " were given");
    rt_panic_diag(&d);
}



static void rt_ipairs_call(uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "ipairs is only valid in `for ... in`");
    rt_panic_diag(&d);
}

/* note whose text lives in an Sb (freed by the caller) */
static void rt_diag_note_str(RtDiag *d, Sb text) {
    /* ir-diag stores notes as Strings; here the caller's Sb must live
     * until render. Leak-report notes and the depth note are rendered
     * in the same call that builds them, so copy into static-lifetime
     * storage via a small arena that lives until exit (panics exit). */
    char *copy = (char *)irrt_malloc(text.len + 1);
    memcpy(copy, text.buf ? text.buf : "", text.len);
    copy[text.len] = 0;
    rt_diag_note(d, copy);
}

/* The leak report (ir-rt report_leaks): one IR0620 per live allocation
 * in pointer order; the source_map-per-render wart gives the first
 * report a snippet and the rest headers only. Returns the count of
 * reportable leaks (site != u32::MAX). */
static size_t rt_report_leaks(void) {
    size_t n = 0;
    for (size_t i = 0; i < rt_live.len; i++) {
        if (rt_live.sites[i] != 0xFFFFFFFFu) {
            n++;
        }
    }
    for (size_t i = 0; i < rt_live.len; i++) {
        if (rt_live.sites[i] == 0xFFFFFFFFu) {
            continue; /* interned field names: not user data */
        }
        RtDiag d;
        rt_diag_init(&d, "IR0620", rt_span_of(rt_live.sites[i]));
        sb_puts(&d.message, "an allocation was never released before the program exited");
        rt_diag_label(&d, "this allocation is still alive at exit");
        RtSrcMap m = rt_source_map();
        Sb out;
        sb_init(&out);
        rt_render(&out, &d, &m);
        fwrite(out.buf, 1, out.len, stderr);
        sb_free(&out);
        rt_map_free(&m);
        sb_free(&d.message);
    }
    return n;
}

/* ------------------------------------------------------------------ */
/* Call depth budget (ir-rt MAX_CALL_DEPTH / max_call_depth)           */
/* ------------------------------------------------------------------ */

static uint64_t rt_max_call_depth(void) {
    static int resolved = 0;
    static uint64_t budget = 0;
    if (!resolved) {
        budget = 512; /* MAX_CALL_DEPTH */
        const char *env = getenv("IRR_MAX_DEPTH");
        if (env) {
            /* parse::<usize>() then filter(>= 1): invalid or 0 keep 512 */
            bool ok = env[0] != 0;
            uint64_t v = 0;
            for (size_t i = 0; env[i]; i++) {
                if (env[i] < '0' || env[i] > '9') {
                    ok = false;
                    break;
                }
                if (v > (0xFFFFFFFFFFFFFFFFull - (uint64_t)(env[i] - '0')) / 10) {
                    ok = false; /* usize overflow -> parse error */
                    break;
                }
                v = v * 10 + (uint64_t)(env[i] - '0');
            }
            if (ok && v >= 1) {
                budget = v;
            }
        }
        resolved = 1;
    }
    return budget;
}

/* ------------------------------------------------------------------ */
/* Chunk-global store (ir-rt GLOBALS / galloc / gget / gset)           */
/* ------------------------------------------------------------------ */

static struct {
    Val *slots;
    size_t len, cap;
} rt_globals;

static void rt_globals_grow(size_t n) {
    if (rt_globals.len >= n) {
        return;
    }
    if (rt_globals.cap < n) {
        size_t want = rt_globals.cap ? rt_globals.cap : 16;
        while (want < n) {
            want *= 2;
        }
        Val *np = (Val *)realloc(rt_globals.slots, want * sizeof(Val));
        if (!np) {
            rt_oom(want * sizeof(Val));
        }
        rt_globals.slots = np;
        rt_globals.cap = want;
    }
    for (size_t i = rt_globals.len; i < n; i++) {
        rt_globals.slots[i] = rt_val_nil();
    }
    rt_globals.len = n;
}

static void rt_globals_release_all(void) {
    /* globals_release_all: drop every value, keep the store sized */
    for (size_t i = 0; i < rt_globals.len; i++) {
        Val old = rt_globals.slots[i];
        rt_globals.slots[i] = rt_val_nil();
        rt_val_drop(old);
    }
}

/* ------------------------------------------------------------------ */
/* show() + the float formatter (ir-rt show / stdexec fmt_float)       */
/* ------------------------------------------------------------------ */

static const char *rt_type_name(const Val *v) {
    switch (v->tag) {
    case IRR_TAG_NIL:
        return "nil";
    case IRR_TAG_BOOL:
        return "bool";
    case IRR_TAG_INT:
        return "int";
    case IRR_TAG_FLOAT:
        return "float";
    case IRR_TAG_STR:
        return "string";
    case IRR_TAG_ARRAY:
        return "array";
    case IRR_TAG_RECORD:
        return "record";
    case IRR_TAG_FUNC:
        return "function";
    case IRR_TAG_MOVED:
        return "moved value";
    default:
        return "value";
    }
}

static void rt_fmt_double(Sb *out, double f); /* forward */

/* --- shortest-round-trip machinery (Rust f64 Display's semantics) ---
 *
 * At each precision p the correctly-rounded p-digit form (glibc %.*e)
 * is tested for round-trip; when it maps to a neighboring double, the
 * adjacent p-digit decimals (last digit +-1, the interval endpoint —
 * d is the closest p-digit decimal to the exact value, so the endpoint
 * is exactly one step away) are tried. First p that has ANY
 * round-tripping form wins, exactly like Ryu/Grisu shortest output.
 */

/* The fixed render of (digits, exp10): value = digits * 10^(exp10-(nd-1)).
 * Trailing zero digits are trimmed first (value-preserving; the padding
 * below re-emits any column zeros, so "10"@E renders as the canonical
 * "1" at 10^E with no visual trailing zero). */
static void rt_render_fixed_digits(Sb *out, const char *digits, size_t nd,
                                   long exp10, bool neg) {
    char dd[80];
    if (nd + 1 > sizeof dd) {
        nd = sizeof dd - 1;
    }
    memcpy(dd, digits, nd);
    dd[nd] = 0;
    rt_trim_digits(dd, &nd);
    digits = dd;
    if (neg) {
        sb_putc(out, '-');
    }
    long k = exp10 + 1; /* digits before the decimal point (can be <= 0) */
    if (k <= 0) {
        sb_puts(out, "0.");
        sb_repeat(out, '0', (size_t)(-k));
        sb_putn(out, digits, nd);
    } else if ((size_t)k < nd) {
        sb_putn(out, digits, (size_t)k);
        sb_putc(out, '.');
        sb_putn(out, digits + k, nd - (size_t)k);
    } else {
        /* integral shape (defensive — branch B never sees integral
         * values; the golden test fires if that ever changes) */
        sb_putn(out, digits, nd);
        sb_repeat(out, '0', (size_t)k - nd);
        sb_puts(out, ".0");
    }
}

/* Rebuild a parseable "d[.ddd]e±XX" candidate string. */
static void rt_build_e(char *out, size_t cap, const char *digits, size_t nd,
                       long exp10, bool neg) {
    size_t w = 0;
    if (neg && w + 1 < cap) {
        out[w++] = '-';
    }
    if (nd == 0) {
        if (w + 1 < cap) {
            out[w++] = '0';
        }
    } else {
        out[w++] = digits[0];
        if (nd > 1 && w + 1 < cap) {
            out[w++] = '.';
            for (size_t i = 1; i < nd && w + 1 < cap; i++) {
                out[w++] = digits[i];
            }
        }
    }
    if (w + 24 < cap) {
        w += (size_t)snprintf(out + w, cap - w, "e%+ld", exp10);
    }
    out[w] = 0;
}

/* Bump the digit string by delta (-1/+1) as an integer, adjusting the
 * first-digit exponent on carry-in / borrow-out. Returns false when the
 * result would have no significant digits (1 - 1). */
static bool rt_bump_digits(char *digits, size_t *nd, long *exp10, int delta) {
    if (*nd == 0) {
        return false;
    }
    /* decimal add/sub with carry */
    int carry = delta;
    size_t i = *nd;
    bool nonzero_result = false;
    while (i > 0) {
        int d = (digits[i - 1] - '0') + carry;
        if (d < 0) {
            d += 10;
            carry = -1;
        } else if (d > 9) {
            d -= 10;
            carry = 1;
        } else {
            carry = 0;
        }
        digits[i - 1] = (char)('0' + d);
        if (digits[i - 1] != '0') {
            nonzero_result = true;
        }
        i--;
    }
    if (carry > 0) {
        /* 999..9 + 1 -> 1000..0: one more digit, exponent up */
        if (*nd + 2 > 61) {
            return false; /* digits buffer guard */
        }
        memmove(digits + 1, digits, *nd);
        digits[0] = '1';
        digits[*nd] = '0';
        digits[*nd + 1] = 0;
        *nd += 1;
        *exp10 += 1;
        return true;
    }
    if (carry < 0) {
        /* borrow past the first digit: the whole mantissa was 0..01 */
        *exp10 -= 1;
        size_t lead = 0;
        while (lead < *nd && digits[lead] == '0') {
            lead++;
        }
        if (lead == *nd) {
            return false; /* underflow to zero */
        }
        memmove(digits, digits + lead, *nd - lead);
        *nd -= lead;
        digits[*nd] = 0;
        return true;
    }
    if (digits[0] == '0') {
        /* "10..0" - 1 -> "09..9": normalize — the first digit column
         * moved right one place, so the exponent drops with it */
        *exp10 -= 1;
        memmove(digits, digits + 1, *nd - 1);
        *nd -= 1;
        digits[*nd] = 0;
    }
    return nonzero_result;
}

static bool rt_roundtrips(const char *s, double f) {
    double back = strtod(s, NULL);
    return memcmp(&back, &f, sizeof f) == 0;
}

/* ------------------------------------------------------------------ */
/* The exact decimal expansion of a double (branch B's backbone).      */
/*                                                                     */
/* Every double is dyadic: f = M * 2^e with 1 <= M < 2^53 (normals)    */
/* or M < 2^52 (subnormals), e in [-1074, 971]. As a decimal that is   */
/* M * 5^(-e) * 10^e for e < 0, M * 2^e for e >= 0 — a FINITE digit   */
/* string (<= 768 digits). The 5^k / 2^k products are cached (lazy,   */
/* ~1.7 MB of .bss, written only when a branch-B format runs).         */
/* ------------------------------------------------------------------ */

#define RT_MAXDIG 900

typedef struct {
    unsigned char d[RT_MAXDIG]; /* digits, most significant first */
    int n;                      /* digit count (0 == the value 0) */
} DecBig;

static DecBig rt_pow5[1075];
static DecBig rt_pow2[1024];
static bool rt_pow5_done = false;
static bool rt_pow2_done[1024];

/* big = big * small (small <= 1.8e19) */
static void rt_dec_mul_small(DecBig *big, uint64_t small) {
    uint64_t carry = 0;
    for (int i = big->n - 1; i >= 0; i--) {
        uint64_t prod = (uint64_t)big->d[i] * small + carry;
        big->d[i] = (unsigned char)(prod % 10);
        carry = prod / 10;
    }
    while (carry > 0 && big->n < RT_MAXDIG) {
        for (int i = big->n - 1; i >= 0; i--) {
            big->d[i + 1] = big->d[i];
        }
        big->d[0] = (unsigned char)(carry % 10);
        carry /= 10;
        big->n++;
    }
}

static void rt_dec_from_u64(DecBig *out, uint64_t v) {
    char tmp[24];
    int n = 0;
    if (v == 0) {
        tmp[n++] = '0';
    }
    while (v > 0) {
        tmp[n++] = (char)('0' + (v % 10));
        v /= 10;
    }
    out->n = n;
    for (int i = 0; i < n; i++) {
        out->d[i] = (unsigned char)(tmp[n - 1 - i] - '0');
    }
}

/* digits array (no leading/trailing zero trimming — callers own that) */
static void rt_dec_to_buf(const DecBig *b, char *out, size_t cap, size_t *nd) {
    size_t n = (size_t)(b->n < 0 ? 0 : (size_t)b->n);
    if (n + 1 > cap) {
        n = cap - 1;
    }
    for (size_t i = 0; i < n; i++) {
        out[i] = (char)('0' + b->d[i]);
    }
    out[n] = 0;
    *nd = n;
}

static void rt_ensure_pow5(void) {
    if (rt_pow5_done) {
        return;
    }
    rt_dec_from_u64(&rt_pow5[0], 1);
    for (int k = 1; k <= 1074; k++) {
        rt_pow5[k] = rt_pow5[k - 1];
        rt_dec_mul_small(&rt_pow5[k], 5);
    }
    rt_pow5_done = true;
}

static void rt_ensure_pow2(int upto) {
    if (upto < 0) {
        upto = 0;
    }
    if (upto > 1023) {
        upto = 1023;
    }
    if (!rt_pow2_done[0]) {
        rt_dec_from_u64(&rt_pow2[0], 1);
        rt_pow2_done[0] = true;
    }
    for (int k = 1; k <= upto; k++) {
        if (!rt_pow2_done[k]) {
            rt_pow2[k] = rt_pow2[k - 1];
            rt_dec_mul_small(&rt_pow2[k], 2);
            rt_pow2_done[k] = true;
        }
    }
}

/* The exact digits of |f| (f finite, nonzero): value = digits * 10^exp10
 * exactly; digits has no trailing zeros (the expansion terminates). */
static void rt_exact_digits(double f, char *out, size_t cap, size_t *nd,
                            long *exp10, bool *neg) {
    *neg = (signbit(f) != 0);
    uint64_t bits;
    memcpy(&bits, &f, 8);
    uint64_t mant = bits & 0xFFFFFFFFFFFFFull;
    int biased = (int)((bits >> 52) & 0x7FFu);
    int e;
    uint64_t M;
    if (biased == 0) {
        M = mant;
        e = -1074;
    } else {
        M = mant | (1ull << 52);
        e = biased - 1075;
    }
    /* trim trailing zero BITS?? no — M is the full mantissa; value = M*2^e */
    DecBig digits;
    if (M == 0) {
        rt_dec_from_u64(&digits, 0);
        *exp10 = 0;
    } else if (e < 0) {
        /* M * 5^(-e) * 10^e: value = digits * 10^exp10 with the FIRST
         * digit at 10^exp10, so exp10 = e + (digit count - 1) */
        rt_ensure_pow5();
        int k = -e;
        digits = rt_pow5[k];
        rt_dec_mul_small(&digits, M);
        *exp10 = e + (long)digits.n - 1;
    } else {
        /* M * 2^e (integer): value = digits * 10^exp10 */
        rt_ensure_pow2(e);
        digits = rt_pow2[e];
        rt_dec_mul_small(&digits, M);
        *exp10 = digits.n - 1;
    }
    /* strip trailing zeros of the digit string (the exact expansion's
     * last nonzero digit is its end; e.g. 2^-25 -> ...3125, no zeros) */
    while (digits.n > 1 && digits.d[digits.n - 1] == 0) {
        digits.n--;
    }
    rt_dec_to_buf(&digits, out, cap, nd);
}

/* Strip trailing '0' digits (value- and exp10-preserving under the
 * first-digit-at-10^exp10 convention — render-only: the candidate
 * search must keep the full p digits so the +-1 bumps stay on the
 * p-digit grid). */
static void rt_trim_digits(char *digits, size_t *nd) {
    while (*nd > 1 && digits[*nd - 1] == '0') {
        *nd -= 1;
    }
    digits[*nd] = 0;
}

/* The p-digit half-up form of the exact digits: keep digits[0..p)
 * (padding zeros when p > nd), round at digit p+1 with ties UP
 * (away from zero — Rust's flt2dec choice). Returns false only when
 * the result would be zero digits (impossible for p >= 1 here). */
static bool rt_round_half_up(const char *digits, size_t nd, long e10, size_t p,
                             char *out, size_t *ond, long *oe10) {
    /* digit i (0-based) of the expansion, padded with zeros */
    char buf[80];
    size_t bn = p;
    if (bn + 1 > sizeof buf) {
        return false;
    }
    for (size_t i = 0; i < p; i++) {
        buf[i] = (i < nd) ? digits[i] : '0';
    }
    buf[p] = 0;
    /* the rounding decision: the first dropped digit (>= '5' rounds
     * up — ties included, away from zero, like Rust's flt2dec; the
     * tail beyond it never changes a half-up decision) */
    char next = (p < nd) ? digits[p] : '0';
    bool round_up = (next >= '5');
    if (round_up) {
        /* +1 at the last kept place */
        char tmp[80];
        size_t tn = bn;
        memcpy(tmp, buf, sizeof tmp);
        long te = e10;
        if (!rt_bump_digits(tmp, &tn, &te, 1)) {
            return false;
        }
        memcpy(out, tmp, tn + 1);
        *ond = tn;
        *oe10 = te;
        return true;
    }
    memcpy(out, buf, bn + 1);
    *ond = bn;
    *oe10 = e10;
    return true;
}



/* Rust: integral finite -> {f:.1} (the exact expansion + ".0"); else
 * {f} = shortest round-trip in fixed notation, never exponent form.
 * NaN is "NaN" both signs; infinities "inf"/"-inf". */
static void rt_fmt_double(Sb *out, double f) {
    if (isnan(f)) {
        sb_puts(out, "NaN");
        return;
    }
    if (isinf(f)) {
        sb_puts(out, f < 0 ? "-inf" : "inf");
        return;
    }
    if (f - trunc(f) == 0.0) {
        /* {:.1} — glibc prints the exact value with one fractional
         * digit, never exponent form; identical to Rust here. */
        char buf[512];
        int n = snprintf(buf, sizeof buf, "%.1f", f);
        if (n > 0 && (size_t)n < sizeof buf) {
            sb_putn(out, buf, (size_t)n);
        } else {
            sb_puts(out, "0.0");
        }
        return;
    }
    /* branch B: the exact-expansion shortest search.
     *
     * Every double is dyadic, so its decimal expansion is finite
     * (<= 768 digits); computed exactly from cached 5^k / 2^k tables.
     * At each p the p-digit form is rounded HALF-UP (ties away from
     * zero — Rust's flt2dec choice; glibc's %.*e would round ties to
     * even and lose byte parity on values like 2^-25). If that form
     * round-trips it wins; otherwise the adjacent p-digit decimals
     * (the round-trip interval's endpoint) are tried. */
    char digits[80];
    char cand[80];
    char alt[96];
    size_t nd;
    long e10;
    bool neg;
    rt_exact_digits(f, digits, sizeof digits, &nd, &e10, &neg);
    for (int p = 1; p <= 17; p++) {
        size_t cn;
        long ce;
        if (rt_round_half_up(digits, nd, e10, (size_t)p, cand, &cn, &ce)) {
            rt_build_e(alt, sizeof alt, cand, cn, ce, neg);
            if (rt_roundtrips(alt, f)) {
                rt_render_fixed_digits(out, cand, cn, ce, neg);
                return;
            }
            for (int delta = -1; delta <= 1; delta += 2) {
                size_t bn = cn;
                long be = ce;
                char bd[80];
                memcpy(bd, cand, sizeof bd);
                if (!rt_bump_digits(bd, &bn, &be, delta)) {
                    continue;
                }
                rt_build_e(alt, sizeof alt, bd, bn, be, neg);
                if (rt_roundtrips(alt, f)) {
                    rt_render_fixed_digits(out, bd, bn, be, neg);
                    return;
                }
            }
        }
    }
    /* 17 digits always round-trip; unreachable in practice */
    {
        size_t cn;
        long ce;
        char cand17[80];
        if (rt_round_half_up(digits, nd, e10, 17, cand17, &cn, &ce)) {
            rt_render_fixed_digits(out, cand17, cn, ce, neg);
        } else {
            rt_render_fixed_digits(out, digits, nd, e10, neg);
        }
    }
    return;
}
/* show() — byte-identical to the interpreter's. */
static void rt_show(Sb *out, const Val *v) {
    switch (v->tag) {
    case IRR_TAG_NIL:
        sb_puts(out, "nil");
        break;
    case IRR_TAG_BOOL:
        sb_puts(out, v->payload ? "true" : "false");
        break;
    case IRR_TAG_INT:
        sb_puti(out, (int64_t)v->payload);
        break;
    case IRR_TAG_FLOAT:
        rt_fmt_double(out, irrt_val_float(v));
        break;
    case IRR_TAG_STR: {
        IrStr *p = (IrStr *)(uintptr_t)v->payload;
        sb_putn(out, rt_str_bytes(p), p->len);
        break;
    }
    case IRR_TAG_ARRAY: {
        IrArray *a = (IrArray *)(uintptr_t)v->payload;
        sb_puts(out, "table: [ ");
        for (size_t i = 0; i < a->len; i++) {
            if (i) {
                sb_puts(out, ", ");
            }
            rt_show(out, &a->vec[i]);
        }
        sb_puts(out, " ]");
        break;
    }
    case IRR_TAG_RECORD: {
        /* show() re-sorts entries by the key STRING */
        IrRecord *r = (IrRecord *)(uintptr_t)v->payload;
        size_t n = r->len;
        const IrStr **keys = (const IrStr **)irrt_malloc((n ? n : 1) * sizeof(IrStr *));
        Val *vals = (Val *)irrt_malloc((n ? n : 1) * sizeof(Val));
        for (size_t i = 0; i < n; i++) {
            keys[i] = r->map[i].key;
            vals[i] = r->map[i].val;
        }
        /* stable insertion sort by key bytes */
        for (size_t i = 1; i < n; i++) {
            size_t j = i;
            while (j > 0) {
                const IrStr *ka = keys[j - 1], *kb = keys[j];
                size_t la = ka->len, lb = kb->len;
                size_t m = la < lb ? la : lb;
                int cmp = memcmp(rt_str_bytes(ka), rt_str_bytes(kb), m);
                if (cmp > 0 || (cmp == 0 && la > lb)) {
                    const IrStr *tk = keys[j - 1];
                    keys[j - 1] = keys[j];
                    keys[j] = tk;
                    Val tv = vals[j - 1];
                    vals[j - 1] = vals[j];
                    vals[j] = tv;
                    j--;
                } else {
                    break;
                }
            }
        }
        sb_puts(out, "table: { ");
        for (size_t i = 0; i < n; i++) {
            if (i) {
                sb_puts(out, ", ");
            }
            sb_putn(out, rt_str_bytes(keys[i]), keys[i]->len);
            sb_puts(out, " = ");
            rt_show(out, &vals[i]);
        }
        sb_puts(out, " }");
        free((void *)keys);
        free((void *)vals);
        break;
    }
    case IRR_TAG_MOVED:
        sb_puts(out, "<moved>");
        break;
    case IRR_TAG_FUNC:
        sb_puts(out, "function");
        break;
    default:
        sb_puts(out, "<value>");
        break;
    }
}

/* A show() into a fresh NUL-terminated buffer (callers free). */
static char *rt_show_str(const Val *v, size_t *len) {
    Sb sb;
    sb_init(&sb);
    rt_show(&sb, v);
    *len = sb.len;
    return sb.buf;
}

/* ------------------------------------------------------------------ */
/* Equality (ir-rt val_eq / val_deep_eq) — lands with its callers:    */
/* val_deep_eq with table.contains (the std slice), val_eq with      */
/* irrt_cmp_eq/ne (the checked-ops slice). Kept out until then so no  */
/* commit ships dead code.                                            */
/* ------------------------------------------------------------------ */

/* ------------------------------------------------------------------ */
/* Deep copy (ir-rt deep_copy; irrt_deep_copy brackets with the site) */
/* ------------------------------------------------------------------ */

static Val rt_deep_copy(const Val *v) {
    switch (v->tag) {
    case IRR_TAG_ARRAY: {
        /* array_new(n) then per-element deep copies (ir-rt deep_copy) */
        IrArray *src = (IrArray *)(uintptr_t)v->payload;
        Val outv = rt_array_new_nils(src->len);
        IrArray *out = (IrArray *)(uintptr_t)outv.payload;
        for (size_t i = 0; i < src->len; i++) {
            out->vec[i] = rt_deep_copy(&src->vec[i]); /* overwrites nil */
        }
        return outv;
    }
    case IRR_TAG_RECORD: {
        IrRecord *src = (IrRecord *)(uintptr_t)v->payload;
        IrRecord *out = rt_record_new_empty();
        for (size_t i = 0; i < src->len; i++) {
            Val c = rt_deep_copy(&src->map[i].val);
            rt_record_set(out, src->map[i].key, c);
        }
        return rt_rec_val(out);
    }
    case IRR_TAG_STR: {
        /* strings are immutable: share (retain) */
        rt_ref_inc((void *)(uintptr_t)v->payload);
        return *v;
    }
    default:
        return *v;
    }
}

/* ------------------------------------------------------------------ */
/* Containers: internals + constructors                               */
/* ------------------------------------------------------------------ */

/* ir-rt array_new: refs = 1, n nils (deep_copy's building block). */
static Val rt_array_new_nils(size_t n) {
    IrArray *a = (IrArray *)irrt_malloc(sizeof(IrArray));
    a->hdr.refs = 1;
    a->hdr.site = rt_leak_note_site();
    a->hdr.len0 = (uint32_t)n;
    a->len = n;
    a->cap = n;
    a->vec = (Val *)irrt_malloc((n ? n : 1) * sizeof(Val));
    for (size_t i = 0; i < n; i++) {
        a->vec[i] = rt_val_nil();
    }
    rt_leak_on_alloc(a);
    return rt_arr_val(a);
}

static Val rt_arr_val(IrArray *a) {
    Val v;
    v.tag = IRR_TAG_ARRAY;
    v.pad[0] = v.pad[1] = v.pad[2] = v.pad[3] = v.pad[4] = v.pad[5] = v.pad[6] = 0;
    v.payload = (uint64_t)(uintptr_t)a;
    return v;
}

static IrRecord *rt_record_new_empty(void) {
    IrRecord *r = (IrRecord *)irrt_malloc(sizeof(IrRecord));
    r->hdr.refs = 1;
    r->hdr.site = rt_leak_note_site();
    r->hdr.len0 = 0;
    r->len = 0;
    r->cap = 0;
    r->map = NULL;
    rt_leak_on_alloc(r);
    return r;
}

static Val rt_rec_val(IrRecord *r) {
    Val v;
    v.tag = IRR_TAG_RECORD;
    memset(v.pad, 0, sizeof v.pad);
    v.payload = (uint64_t)(uintptr_t)r;
    return v;
}

static void rt_rec_map_reserve(IrRecord *r, size_t want) {
    if (r->cap >= want) {
        return;
    }
    size_t nw = r->cap ? r->cap : 4;
    while (nw < want) {
        nw *= 2;
    }
    RecEntry *nm = (RecEntry *)realloc(r->map, nw * sizeof(RecEntry));
    if (!nm) {
        rt_oom(nw * sizeof(RecEntry));
    }
    r->map = nm;
    r->cap = nw;
}

static size_t rt_rec_lower_bound(IrRecord *r, IrStr *key) {
    size_t lo = 0, hi = r->len;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if ((uintptr_t)r->map[mid].key < (uintptr_t)key) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    return lo;
}

/* Lookup by interned key pointer (ir-rt record_get). */
static bool rt_rec_lookup(IrRecord *r, IrStr *key, Val *out) {
    size_t at = rt_rec_lower_bound(r, key);
    if (at < r->len && r->map[at].key == key) {
        *out = r->map[at].val;
        return true;
    }
    return false;
}

/* record_set: insert/overwrite (takes v's ref; releases the old). */
static void rt_record_set(IrRecord *r, IrStr *key, Val v) {
    size_t at = rt_rec_lower_bound(r, key);
    if (at < r->len && r->map[at].key == key) {
        Val old = r->map[at].val;
        r->map[at].val = v;
        rt_val_drop(old);
        return;
    }
    rt_rec_map_reserve(r, r->len + 1);
    memmove(r->map + at + 1, r->map + at, (r->len - at) * sizeof(RecEntry));
    r->map[at].key = key;
    r->map[at].val = v;
    r->len++;
}

static void rt_array_push(IrArray *a, Val v) {
    if (a->len == a->cap) {
        size_t want = a->cap ? a->cap * 2 : 4;
        Val *nv = (Val *)realloc(a->vec, want * sizeof(Val));
        if (!nv) {
            rt_oom(want * sizeof(Val));
        }
        a->vec = nv;
        a->cap = want;
    }
    a->vec[a->len++] = v;
}

/* alloc-site data for IR0603's notes (ir-rt alloc_site_of/alloc_len0) */
static bool rt_arr_alloc_site(IrArray *a, uint32_t *site) {
    if (a->hdr.site == 0xFFFFFFFFu) {
        return false;
    }
    *site = a->hdr.site;
    return true;
}

static bool rt_arr_alloc_len0(IrArray *a, uint64_t *n) {
    if (a->hdr.len0 == 0xFFFFFFFFu) {
        return false;
    }
    *n = a->hdr.len0;
    return true;
}

/* ------------------------------------------------------------------ */
/* Public API: value packing, slot ops, indexing, constructors,        */
/* builtins, globals, prologue checks, boot                            */
/* ------------------------------------------------------------------ */

static Val rt_val_nil(void) {
    Val v;
    v.tag = IRR_TAG_NIL;
    memset(v.pad, 0, sizeof v.pad);
    v.payload = 0;
    return v;
}

static Val rt_val_bool_(bool b) {
    Val v;
    v.tag = IRR_TAG_BOOL;
    memset(v.pad, 0, sizeof v.pad);
    v.payload = b ? 1 : 0;
    return v;
}

void irrt_val_from_int(int64_t i, Val *out) {
    *out = rt_val_nil();
    out->tag = IRR_TAG_INT;
    out->payload = (uint64_t)i;
}

void irrt_val_from_float(double f, Val *out) {
    *out = rt_val_nil();
    out->tag = IRR_TAG_FLOAT;
    memcpy(&out->payload, &f, 8);
}

void irrt_val_from_func(int64_t f, Val *out) {
    *out = rt_val_nil();
    out->tag = IRR_TAG_FUNC;
    out->payload = (uint64_t)f;
}

Val irrt_val_from_bool(bool b) {
    return rt_val_bool_(b);
}

Val irrt_val_from_ptr(void *p, uint8_t tag) {
    Val v;
    v.tag = tag;
    memset(v.pad, 0, sizeof v.pad);
    v.payload = (uint64_t)(uintptr_t)p;
    return v;
}

int64_t irrt_val_int(const Val *v) {
    return (int64_t)v->payload;
}

double irrt_val_float(const Val *v) {
    double d;
    memcpy(&d, &v->payload, 8);
    return d;
}

bool irrt_val_bool(const Val *v) {
    return v->payload != 0;
}

void irrt_clone(const Val *v, Val *out) {
    *out = rt_val_clone(*v);
}

void irrt_release(const Val *v) {
    rt_val_drop(*v);
}

void irrt_release_old(Val v) {
    rt_val_drop(v);
}

void irrt_read_slot(const Val *v, Val *out, uint32_t site) {
    if (v->tag == IRR_TAG_MOVED) {
        rt_moved_panic((uint32_t)v->payload, site);
    }
    *out = *v;
}

void irrt_drop(const Val *v, Val *out, uint32_t site) {
    rt_val_drop(*v);
    *out = rt_val_nil();
    out->tag = IRR_TAG_MOVED;
    out->payload = site;
}

void irrt_val_moved(uint32_t site, Val *out) {
    *out = rt_val_nil();
    out->tag = IRR_TAG_MOVED;
    out->payload = site;
}

void irrt_str_const(const char *bytes, size_t len, Val *out) {
    IrStr *p = rt_str_new(bytes, len);
    *out = rt_val_nil();
    out->tag = IRR_TAG_STR;
    out->payload = (uint64_t)(uintptr_t)p;
}

/* ---- index / set_index / get_field / set_field ---- */

void irrt_index(const Val *base, const Val *index, Val *out, uint32_t site) {
    if (base->tag == IRR_TAG_ARRAY && index->tag == IRR_TAG_INT) {
        IrArray *a = (IrArray *)(uintptr_t)base->payload;
        int64_t i = (int64_t)index->payload;
        int64_t n = (int64_t)a->len;
        if (i >= 1 && i <= n) {
            Val v = a->vec[i - 1];
            if (v.tag == IRR_TAG_MOVED) {
                rt_moved_panic((uint32_t)v.payload, site);
            }
            *out = rt_val_clone(v);
            return;
        }
        if (i == 0) {
            uint32_t asite = 0;
            uint64_t alen = 0;
            bool has = rt_arr_alloc_site(a, &asite);
            bool hasn = rt_arr_alloc_len0(a, &alen);
            rt_oob_panic(0, a->len, site, has, asite, hasn ? alen : 0);
        }
        *out = rt_val_nil();
        return;
    }
    if (base->tag == IRR_TAG_STR && index->tag == IRR_TAG_INT) {
        IrStr *p = (IrStr *)(uintptr_t)base->payload;
        IrCpIndex *ix = rt_ensure_cpidx(p);
        int64_t i = (int64_t)index->payload;
        if (i >= 1 && (uint64_t)i <= ix->n) {
            uint32_t lo = ix->offs[i - 1];
            uint32_t hi = ix->offs[i];
            IrStr *sub = rt_str_new(rt_str_bytes(p) + lo, hi - lo);
            *out = rt_val_nil();
            out->tag = IRR_TAG_STR;
            out->payload = (uint64_t)(uintptr_t)sub;
            return;
        }
        *out = rt_val_nil();
        return;
    }
    rt_bad_index(*base, *index, site);
}

void irrt_set_index(const Val *base, const Val *index, const Val *value,
                    uint32_t site) {
    if (base->tag == IRR_TAG_ARRAY && index->tag == IRR_TAG_INT) {
        IrArray *a = (IrArray *)(uintptr_t)base->payload;
        int64_t i = (int64_t)index->payload;
        int64_t n = (int64_t)a->len;
        if (i == 0 || i > n + 1) {
            uint32_t asite = 0;
            uint64_t alen = 0;
            bool has = rt_arr_alloc_site(a, &asite);
            bool hasn = rt_arr_alloc_len0(a, &alen);
            rt_oob_panic((uint64_t)i, a->len, site, has, asite, hasn ? alen : 0);
        }
        if (i == n + 1) {
            rt_array_push(a, rt_val_clone(*value));
        } else {
            Val old = a->vec[i - 1];
            a->vec[i - 1] = rt_val_clone(*value);
            rt_val_drop(old);
        }
        return;
    }
    if (base->tag == IRR_TAG_RECORD) {
        rt_records_by_name(site);
    }
    rt_bad_index(*base, *index, site);
}

void irrt_get_field(const Val *base, IrStr *key, Val *out, uint32_t site) {
    if (base->tag == IRR_TAG_RECORD) {
        IrRecord *r = (IrRecord *)(uintptr_t)base->payload;
        Val v;
        if (rt_rec_lookup(r, key, &v)) {
            if (v.tag == IRR_TAG_MOVED) {
                rt_moved_panic((uint32_t)v.payload, site);
            }
            *out = rt_val_clone(v);
            return;
        }
        rt_unknown_field_record(rt_str_bytes(key), site);
    }
    rt_unknown_field_on(*base, rt_str_bytes(key), site);
}

void irrt_set_field(const Val *base, IrStr *key, const Val *value, uint32_t site) {
    if (base->tag == IRR_TAG_RECORD) {
        IrRecord *r = (IrRecord *)(uintptr_t)base->payload;
        rt_record_set(r, key, rt_val_clone(*value));
        return;
    }
    rt_set_field_on(rt_str_bytes(key), site);
}

/* ---- constructors ---- */

void irrt_array_new(const Val *items, size_t n, Val *out, uint32_t site) {
    rt_set_alloc_site(site);
    IrArray *a = (IrArray *)irrt_malloc(sizeof(IrArray));
    a->hdr.refs = 1;
    a->hdr.site = rt_leak_note_site();
    a->hdr.len0 = (uint32_t)n;
    a->len = n;
    a->cap = n;
    a->vec = (Val *)irrt_malloc((n ? n : 1) * sizeof(Val));
    for (size_t i = 0; i < n; i++) {
        a->vec[i] = items[i]; /* takes over the refs */
    }
    rt_leak_on_alloc(a);
    rt_set_alloc_site(0xFFFFFFFFu);
    *out = rt_arr_val(a);
}

void irrt_record_new(const RecPair *pairs, size_t n, Val *out, uint32_t site) {
    rt_set_alloc_site(site);
    /* rt_record_new_empty registers the allocation (hdr.site = the
     * constructor site, leak_on_alloc once); deep_copy shares it. */
    IrRecord *r = rt_record_new_empty();
    r->hdr.len0 = (uint32_t)n;
    for (size_t i = 0; i < n; i++) {
        /* insert in pair order; a duplicate name: last wins (Rust's
         * map.insert drops the earlier pair's value) */
        rt_record_set(r, (IrStr *)(uintptr_t)pairs[i].key, pairs[i].val);
    }
    rt_set_alloc_site(0xFFFFFFFFu);
    *out = rt_rec_val(r);
}

void irrt_deep_copy(const Val *v, Val *out, uint32_t site) {
    rt_set_alloc_site(site);
    *out = rt_deep_copy(v);
    rt_set_alloc_site(0xFFFFFFFFu);
}

/* ---- builtins ---- */

void irrt_print(Val *items, size_t n) {
    /* tab-joined show() per line; argument refs are consumed */
    Sb line;
    sb_init(&line);
    for (size_t i = 0; i < n; i++) {
        if (i) {
            sb_putc(&line, '\t');
        }
        rt_show(&line, &items[i]);
    }
    sb_putc(&line, '\n');
    fwrite(line.buf, 1, line.len, stdout);
    sb_free(&line);
    for (size_t i = 0; i < n; i++) {
        rt_val_drop(items[i]);
    }
}

void irrt_tostring(const Val *v, Val *out) {
    size_t len;
    char *s = rt_show_str(v, &len);
    IrStr *p = rt_str_new(s, len);
    free(s);
    *out = rt_val_nil();
    out->tag = IRR_TAG_STR;
    out->payload = (uint64_t)(uintptr_t)p;
}

void irrt_tonumber(const Val *v, Val *out) {
    if (v->tag == IRR_TAG_INT || v->tag == IRR_TAG_FLOAT) {
        *out = *v;
        return;
    }
    if (v->tag == IRR_TAG_STR) {
        IrStr *p = (IrStr *)(uintptr_t)v->payload;
        double d;
        if (rt_parse_f64(rt_str_bytes(p), p->len, &d)) {
            *out = rt_val_nil();
            out->tag = IRR_TAG_FLOAT;
            memcpy(&out->payload, &d, 8);
            return;
        }
    }
    *out = rt_val_nil();
}

void irrt_typeof(const Val *v, Val *out) {
    const char *name = (v->tag == IRR_TAG_MOVED) ? "moved" : rt_type_name(v);
    IrStr *p = rt_str_new(name, strlen(name));
    *out = rt_val_nil();
    out->tag = IRR_TAG_STR;
    out->payload = (uint64_t)(uintptr_t)p;
}

void irrt_ipairs(const Val *v, Val *out, uint32_t site) {
    (void)v;
    (void)out;
    rt_ipairs_call(site);
}

/* ---- globals store ---- */

void irrt_galloc(size_t n) {
    rt_globals_grow(n);
}

void irrt_gget(size_t i, Val *out, uint32_t site) {
    Val v = (i < rt_globals.len) ? rt_globals.slots[i] : rt_val_nil();
    if (v.tag == IRR_TAG_MOVED) {
        rt_moved_panic((uint32_t)v.payload, site);
    }
    *out = v;
}

void irrt_gset(size_t i, const Val *v) {
    if (rt_globals.len <= i) {
        rt_globals_grow(i + 1);
    }
    Val old = rt_globals.slots[i];
    rt_globals.slots[i] = *v;
    rt_val_drop(old);
}

/* ---- prologue checks ---- */

void irrt_check_depth(const char *name, size_t name_len, uint32_t site) {
    if (g_depth >= rt_max_call_depth()) {
        rt_recursion_panic(name, name_len, site);
    }
}

void irrt_check_arity(const char *name, size_t name_len, size_t want,
                      int32_t got, uint32_t site) {
    if ((size_t)got != want) {
        rt_wrong_argc(name, name_len, want, (int64_t)got, site);
    }
}

void irrt_depth_enter(void) {
    g_depth += 1;
}

void irrt_depth_exit(void) {
    if (g_depth > 0) {
        g_depth -= 1;
    }
}

/* ---- strictness symbols (the Rust side leaves these undefined) ---- */

void irrt_abort(const char *msg, size_t len, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_putn(&d.message, msg, len);
    rt_panic_diag(&d);
}

void irrt_not_a_function(uint32_t site) {
    rt_not_a_function_panic(site);
}

/* ------------------------------------------------------------------ */
/* The std library dispatch (ir-rt rtstd.rs / ir-hir stdexec.rs).       */
/*                                                                      */
/* One entry point, irrt_std(f, argv, argc, out, site): `f` is a StdFn  */
/* discriminant (ir-hir stdfn.rs ALL, 0..=48). argv values are          */
/* borrowed; out receives the result (the caller owns any refs). A      */
/* failing call is IR0604 "{ns}.{name}: {msg}" through rt_std_panic —   */
/* the exact stdexec error texts, never paraphrased. The arms arrive    */
/* with the slices that need them (risk-area (c) first: upper/lower;    */
/* the rest with the std battery); an unimplemented discriminant is an  */
/* ICE-class rt_bad_op_panic, so a half-built table can never pass      */
/* silently.                                                            */
/* ------------------------------------------------------------------ */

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

/* ir-rt rt_std_panic: IR0604 "{full_name}: {msg}". */
static void rt_std_panic(const char *full_name, const char *msg, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, full_name);
    sb_puts(&d.message, ": ");
    sb_puts(&d.message, msg);
    rt_panic_diag(&d);
}

/* ir-rt rt_bad_op_panic: unknown discriminant — ICE-class. */
static void rt_bad_op_panic(const char *what, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, what);
    sb_puts(&d.message, " (this is a compiler bug)");
    rt_panic_diag(&d);
}

/* The full dotted name of one discriminant (stdfn.rs full_name). */
static const char *rt_std_full_name(int32_t f) {
    switch (f) {
    case RT_STRING_LEN: return "string.len";
    case RT_STRING_SUB: return "string.sub";
    case RT_STRING_UPPER: return "string.upper";
    case RT_STRING_LOWER: return "string.lower";
    case RT_STRING_REP: return "string.rep";
    case RT_STRING_FIND: return "string.find";
    case RT_STRING_FORMAT: return "string.format";
    case RT_STRING_BYTE: return "string.byte";
    case RT_STRING_CHAR: return "string.char";
    case RT_STRING_STARTS: return "string.starts";
    case RT_STRING_ENDS: return "string.ends";
    case RT_STRING_TRIM: return "string.trim";
    case RT_STRING_SPLIT: return "string.split";
    case RT_STRING_CODEPOINTS: return "string.codepoints";
    case RT_MATH_ABS: return "math.abs";
    case RT_MATH_FLOOR: return "math.floor";
    case RT_MATH_CEIL: return "math.ceil";
    case RT_MATH_SQRT: return "math.sqrt";
    case RT_MATH_MIN: return "math.min";
    case RT_MATH_MAX: return "math.max";
    case RT_MATH_POW: return "math.pow";
    case RT_MATH_WRAPPING_ADD: return "math.wrapping_add";
    case RT_MATH_WRAPPING_SUB: return "math.wrapping_sub";
    case RT_MATH_WRAPPING_MUL: return "math.wrapping_mul";
    case RT_MATH_CHECKED_ADD: return "math.checked_add";
    case RT_MATH_CHECKED_SUB: return "math.checked_sub";
    case RT_MATH_CHECKED_MUL: return "math.checked_mul";
    case RT_MATH_SIN: return "math.sin";
    case RT_MATH_COS: return "math.cos";
    case RT_MATH_TAN: return "math.tan";
    case RT_MATH_RANDOM: return "math.random";
    case RT_MATH_RANDOM_SEED: return "math.random_seed";
    case RT_TABLE_INSERT: return "table.insert";
    case RT_TABLE_REMOVE: return "table.remove";
    case RT_TABLE_SORT: return "table.sort";
    case RT_TABLE_CONCAT: return "table.concat";
    case RT_TABLE_MAP: return "table.map";
    case RT_TABLE_FILTER: return "table.filter";
    case RT_TABLE_CONTAINS: return "table.contains";
    case RT_TABLE_REVERSE: return "table.reverse";
    case RT_IO_READ_FILE: return "io.read_file";
    case RT_IO_WRITE_FILE: return "io.write_file";
    case RT_IO_STDERR: return "io.stderr";
    case RT_OS_ARGS: return "os.args";
    case RT_OS_EXIT: return "os.exit";
    case RT_OS_RUN: return "os.run";
    case RT_OS_GETENV: return "os.getenv";
    case RT_OS_GETPID: return "os.getpid";
    case RT_OS_REMOVE: return "os.remove";
    default: return "std";
    }
}

void irrt_std(int32_t f, const Val *argv, int64_t argc, Val *out, uint32_t site) {
    (void)argv;
    (void)argc;
    (void)out;
    /* os.exit (Stage 0): flush stdout, terminate. Leak tracking does
     * NOT run — an explicit exit is not a leak (SPEC §13 os). The
     * exit code must be an int; anything else is IR0604. */
    if (f == RT_OS_EXIT) {
        int32_t code = 0;
        if (argc >= 1 && argv[0].tag == IRR_TAG_INT) {
            code = (int32_t)argv[0].payload;
        } else {
            rt_std_panic(rt_std_full_name(f), "the exit code must be an int", site);
        }
        fflush(stdout);
        exit(code);
    }
    /* string.upper / string.lower: ASCII-only. The corpus audit (the
     * compiler sources, the ui corpus, examples — non-ASCII appears
     * only in comments; the only call sites case-map ASCII names)
     * found no non-ASCII case mapping, so the plan's decision applies:
     * bytes >= 0x80 pass through unchanged, the divergence from the
     * Rust tiers' full Unicode mapping is documented and pinned by a
     * must_not test (rt_golden_c_case_mapping) so it can only change
     * deliberately. */
    if (f == RT_STRING_UPPER || f == RT_STRING_LOWER) {
        const char *name = rt_std_full_name(f);
        if (!(argc >= 1)) {
            rt_std_panic(name, "missing argument 1", site);
        }
        if (argv[0].tag != IRR_TAG_STR) {
            rt_std_panic(name, "argument 1 must be a string", site);
        }
        IrStr *p = (IrStr *)(uintptr_t)argv[0].payload;
        char *buf = (char *)irrt_malloc(p->len ? p->len : 1);
        for (size_t i = 0; i < p->len; i++) {
            char b = rt_str_bytes(p)[i];
            if (f == RT_STRING_UPPER) {
                buf[i] = (b >= 'a' && b <= 'z') ? (char)(b - 32) : b;
            } else {
                buf[i] = (b >= 'A' && b <= 'Z') ? (char)(b + 32) : b;
            }
        }
        IrStr *r = rt_str_new(buf, p->len);
        free(buf);
        *out = rt_val_nil();
        out->tag = IRR_TAG_STR;
        out->payload = (uint64_t)(uintptr_t)r;
        return;
    }
    rt_bad_op_panic("unknown std function", site);
}

/* ------------------------------------------------------------------ */
/* Boot (irr_init_keys / irr_boot)                                     */
/* ------------------------------------------------------------------ */

extern const char IRR_KEYS[];    /* NUL-terminated names, contiguous */
extern IrStr **IRR_KEYS_PTRS;    /* writable, one per key */
extern const uint64_t IRR_N_KEYS;

IrStr *irrt_intern_key(const char *bytes, size_t len) {
    return rt_intern_key(bytes, len);
}

/* irr_init_keys: walk IRR_KEYS, intern each name, fill IRR_KEYS_PTRS. */
static void rt_init_keys(void) {
    const char *base = IRR_KEYS;
    size_t off = 0;
    for (uint64_t k = 0; k < IRR_N_KEYS; k++) {
        size_t len = 0;
        while (base[off + len] != 0) {
            len++;
        }
        IRR_KEYS_PTRS[k] = rt_intern_key(base + off, len);
        off += len + 1;
    }
}

/* irr_argc / irr_argv are CALLER-owned globals (the generated main /
 * every test driver defines them before irr_boot; see runtime.h) —
 * the Rust runtime reads the process args through std::env instead,
 * so the symbols exist only on the C side's consumers. */

int32_t irr_boot(bool track) {
    /* Rust's stdout is a LineWriter (flushes per newline) even when
     * piped; C stdio defaults to block-buffered on pipes. Match the
     * interpreter's interleaving or print/child-output order breaks. */
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (track) {
        rt_tracking = true;
    }
    rt_init_keys();
    Val ret = rt_val_nil();
    irr_main(0, NULL, &ret);
    rt_globals_release_all();
    size_t leaks = track ? rt_report_leaks() : 0;
    return leaks > 0 ? IRR_EXIT_PANIC : 0;
}

uint32_t irr_rt_marker(void) {
    return 0x49525254u; /* "IRRT" */
}

/* ------------------------------------------------------------------ */
/* rt_parse_f64: Rust's f64::from_str grammar (irrt_tonumber's parse)  */
/*                                                                     */
/* str.trim() first (Unicode White_Space), then: optional sign;        */
/* "inf"/"infinity" or "nan" case-insensitive; or a significand        */
/* (digits ["." digits] | digits "." | "." digits) with an optional    */
/* exponent [eE][+-]?digits. Anything else — trailing junk, "5e",      */
/* "0x1p3", "nan(...)" — is a parse failure (nil). The accepted slice  */
/* is then converted by strtod (correctly rounded, like Rust).         */
/* ------------------------------------------------------------------ */

static bool ci_prefix(const char *s, size_t len, size_t at, const char *word) {
    size_t wl = strlen(word);
    if (at + wl > len) {
        return false;
    }
    for (size_t i = 0; i < wl; i++) {
        if (tolower((unsigned char)s[at + i]) != (unsigned char)word[i]) {
            return false;
        }
    }
    return true;
}

static bool rt_parse_f64(const char *s, size_t len, double *out) {
    size_t begin = 0, end = len;
    ws_trim(s, &begin, &end);
    const char *t = s + begin;
    size_t n = end - begin;
    size_t i = 0;
    /* optional sign */
    bool neg = false;
    if (i < n && (t[i] == '+' || t[i] == '-')) {
        neg = (t[i] == '-');
        i++;
    }
    /* inf / infinity / nan */
    if (ci_prefix(t, n, i, "infinity")) {
        i += 8;
        if (i == n) {
            *out = neg ? -HUGE_VAL : HUGE_VAL;
            return true;
        }
        return false;
    }
    if (ci_prefix(t, n, i, "inf")) {
        i += 3;
        if (i == n) {
            *out = neg ? -HUGE_VAL : HUGE_VAL;
            return true;
        }
        return false;
    }
    if (ci_prefix(t, n, i, "nan")) {
        i += 3;
        if (i == n) {
            *out = (double)NAN;
            return true;
        }
        return false;
    }
    /* significand: digits [ '.' digits ] | '.' digits — at least one
     * digit in total; "d." and ".d" and "d.d" all valid, "." alone not */
    size_t int_digits = 0, frac_digits = 0;
    size_t mant_begin = i;
    while (i < n && t[i] >= '0' && t[i] <= '9') {
        i++;
        int_digits++;
    }
    bool has_dot = false;
    if (i < n && t[i] == '.') {
        has_dot = true;
        i++;
        while (i < n && t[i] >= '0' && t[i] <= '9') {
            i++;
            frac_digits++;
        }
    }
    if (int_digits + frac_digits == 0) {
        return false; /* no digits at all (".", "+", "") */
    }
    /* exponent: present only when well-formed */
    if (i < n && (t[i] == 'e' || t[i] == 'E')) {
        size_t save = i;
        i++;
        if (i < n && (t[i] == '+' || t[i] == '-')) {
            i++;
        }
        size_t exp_digits = 0;
        while (i < n && t[i] >= '0' && t[i] <= '9') {
            i++;
            exp_digits++;
        }
        if (exp_digits == 0) {
            i = save; /* the 'e' is trailing junk -> whole parse fails */
            return false;
        }
        (void)has_dot;
        (void)mant_begin;
        if (i != n) {
            return false; /* junk after the number */
        }
    } else if (i != n) {
        return false; /* junk after the significand */
    }
    /* clean decimal text: strtod on the trimmed slice is correctly
     * rounded like Rust's parser (both give inf on overflow, 0.0 on
     * underflow); round-trip parity is pinned by the golden test. */
    char *slice = (char *)irrt_malloc(n + 1);
    memcpy(slice, t, n);
    slice[n] = 0;
    *out = strtod(slice, NULL);
    free(slice);
    return true;
}





