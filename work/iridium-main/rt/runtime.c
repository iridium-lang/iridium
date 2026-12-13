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
    size_t dummy;
    if (!step) {
        step = &dummy; /* callers that only want the code point */
    }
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
/* An open-addressing hash map keyed by pointer (linear probing,      */
/* power-of-two capacity, tombstone deletes) — insert and remove are  */
/* O(1) amortized. The 5b sorted array's binary search + memmove was  */
/* the C driver's dominant cost (the P0b profile: on the 112 KB       */
/* probe, 798k inserts + 732k frees moved ~23 billion array entries — */
/* ~77% of the whole run, split ~51/49 insert/remove). Leak tracking  */
/* stays ON in the default profile; only its price changed.          */
/*                                                                     */
/* BTreeMap's iteration order (ascending pointer) is reproduced       */
/* where it is the only observable: rt_report_leaks gathers the       */
/* reportable entries and sorts them ONCE by pointer before emitting. */
/* Report order, text and membership stay pinned by the 5b golden     */
/* tests, byte-identical.                                             */
/* ------------------------------------------------------------------ */

static bool rt_tracking = false;
static uint32_t rt_cur_site = 0xFFFFFFFFu; /* LEAK_CUR_SITE: u32::MAX */

/* Slot states: NULL = empty, RT_TOMB = deleted (probed through),     */
/* anything else = live key. No allocation ever returns those two     */
/* addresses, and they are never dereferenced — only compared.        */
#define RT_TOMB ((void *)(uintptr_t)1)

static struct {
    void **ptrs;
    uint32_t *sites;
    size_t len, cap; /* live entries; capacity (a power of two) */
    size_t tomb;     /* tombstones (reusable on insert) */
    unsigned shift; /* 64 - log2(cap): the fibonacci index bits */
} rt_live;

/* Fibonacci hashing: heap addresses are aligned (zero low bits), so
 * the key is multiplied into the high bits and the TOP log2(cap)
 * bits are taken as the home index. */
static size_t rt_leak_index(const void *p) {
    uint64_t h = (uint64_t)(uintptr_t)p * 0x9E3779B97F4A7C15ull;
    return (size_t)(h >> rt_live.shift);
}

/* Rebuild at the next power of two >= want (min 16), clearing the
 * tombstones. Called when len + tomb would pass 3/4 of capacity —
 * the table is always >= 1/4 empty, so probes terminate. */
static void rt_leak_rehash(size_t want) {
    void **op = rt_live.ptrs;
    uint32_t *os = rt_live.sites;
    size_t ocap = rt_live.cap;
    size_t cap = 16;
    while (cap < want) {
        cap <<= 1;
    }
    rt_live.ptrs = (void **)calloc(cap, sizeof(void *));
    rt_live.sites = (uint32_t *)malloc(cap * sizeof(uint32_t));
    if (!rt_live.ptrs || !rt_live.sites) {
        rt_oom(cap * sizeof(void *));
    }
    rt_live.cap = cap;
    rt_live.tomb = 0;
    unsigned bits = 0;
    while ((1ull << bits) < cap) {
        bits++;
    }
    rt_live.shift = 64 - bits;
    for (size_t i = 0; i < ocap; i++) {
        if (op[i] != NULL && op[i] != RT_TOMB) {
            size_t j = rt_leak_index(op[i]);
            while (rt_live.ptrs[j] != NULL) {
                j = (j + 1) & (cap - 1);
            }
            rt_live.ptrs[j] = op[i];
            rt_live.sites[j] = os[i];
        }
    }
    free(op);
    free(os);
}

static void rt_leak_insert(void *p, uint32_t site) {
    if ((rt_live.len + rt_live.tomb + 1) * 4 > rt_live.cap * 3) {
        rt_leak_rehash(4 * (rt_live.len + 1));
    }
    size_t i = rt_leak_index(p);
    size_t hole = rt_live.cap; /* the first tombstone seen, if any */
    for (;;) {
        void *k = rt_live.ptrs[i];
        if (k == NULL) {
            if (hole != rt_live.cap) {
                i = hole; /* prefer recycling a tombstone */
                rt_live.tomb--;
            }
            rt_live.ptrs[i] = p;
            rt_live.sites[i] = site;
            rt_live.len++;
            return;
        }
        if (k == RT_TOMB) {
            if (hole == rt_live.cap) {
                hole = i;
            }
        } else if (k == p) {
            /* unreachable in practice (a free always precedes address
             * reuse); BTreeMap's semantics is replace, so replace */
            rt_live.sites[i] = site;
            return;
        }
        i = (i + 1) & (rt_live.cap - 1);
    }
}

static void rt_leak_remove(void *p) {
    if (rt_live.cap == 0) {
        return;
    }
    size_t i = rt_leak_index(p);
    for (;;) {
        void *k = rt_live.ptrs[i];
        if (k == NULL) {
            return; /* not live: a no-op, like the old search miss */
        }
        if (k == p) {
            rt_live.ptrs[i] = RT_TOMB;
            rt_live.len--;
            rt_live.tomb++;
            return;
        }
        i = (i + 1) & (rt_live.cap - 1);
    }
}

/* leak_on_alloc / leak_on_free / leak_note_site / set_alloc_site */
static void rt_leak_on_alloc(void *p) {
    if (!rt_tracking) {
        return;
    }
    rt_leak_insert(p, rt_cur_site);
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

static void rt_unknown_field_record(const char *field, size_t field_len, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0410", rt_span_of(site));
    sb_puts(&d.message, "this record has no field `");
    sb_putn(&d.message, field, field_len);
    sb_puts(&d.message, "`");
    rt_panic_diag(&d);
}

static void rt_unknown_field_on(Val v, const char *field, size_t field_len, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0410", rt_span_of(site));
    sb_puts(&d.message, "a ");
    sb_puts(&d.message, rt_type_name(&v));
    sb_puts(&d.message, " has no field `");
    sb_putn(&d.message, field, field_len);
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

static void rt_set_field_on(const char *field, size_t field_len, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "cannot set field `");
    sb_putn(&d.message, field, field_len);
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
 * report a snippet and the rest headers only. The registry is a hash
 * map (unordered), so the reportable entries are gathered and sorted
 * ONCE by pointer here — BTreeMap's iteration order, the exact order
 * the 5b goldens pin. Returns the count of reportable leaks
 * (site != u32::MAX). */
typedef struct {
    void *p;
    uint32_t site;
} RtLeakEntry;

static int rt_leak_entry_cmp(const void *a, const void *b) {
    uintptr_t x = (uintptr_t)((const RtLeakEntry *)a)->p;
    uintptr_t y = (uintptr_t)((const RtLeakEntry *)b)->p;
    if (x < y) {
        return -1;
    }
    if (x > y) {
        return 1;
    }
    return 0;
}

static size_t rt_report_leaks(void) {
    size_t n = 0;
    RtLeakEntry *entries = NULL;
    if (rt_live.len > 0) {
        entries = (RtLeakEntry *)malloc(rt_live.len * sizeof(RtLeakEntry));
        if (!entries) {
            rt_oom(rt_live.len * sizeof(RtLeakEntry));
        }
        for (size_t i = 0; i < rt_live.cap; i++) {
            void *k = rt_live.ptrs[i];
            if (k == NULL || k == RT_TOMB) {
                continue;
            }
            if (rt_live.sites[i] == 0xFFFFFFFFu) {
                continue; /* interned field names: not user data */
            }
            entries[n].p = k;
            entries[n].site = rt_live.sites[i];
            n++;
        }
        qsort(entries, n, sizeof(RtLeakEntry), rt_leak_entry_cmp);
    }
    for (size_t i = 0; i < n; i++) {
        RtDiag d;
        rt_diag_init(&d, "IR0620", rt_span_of(entries[i].site));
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
    free(entries);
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
        rt_unknown_field_record(rt_str_bytes(key), key->len, site);
    }
    rt_unknown_field_on(*base, rt_str_bytes(key), key->len, site);
}

void irrt_set_field(const Val *base, IrStr *key, const Val *value, uint32_t site) {
    if (base->tag == IRR_TAG_RECORD) {
        IrRecord *r = (IrRecord *)(uintptr_t)base->payload;
        rt_record_set(r, key, rt_val_clone(*value));
        return;
    }
    rt_set_field_on(rt_str_bytes(key), key->len, site);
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

/* ------------------------------------------------------------------ */
/* Checked operations (ir-rt's irrt_*_i64 set, the boxed binops, the   */
/* comparisons and val_eq — exact message shapes)                      */
/* ------------------------------------------------------------------ */

/* ir-rt rt_overflow_panic: IR0601 + the Phase 6 help, verbatim. */
static void rt_overflow_panic(const char *what, const char *expr, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0601", rt_span_of(site));
    sb_puts(&d.message, "arithmetic overflow: ");
    sb_puts(&d.message, expr);
    sb_puts(&d.message, " does not fit in an int (");
    sb_puts(&d.message, what);
    sb_puts(&d.message, ")");
    rt_diag_help(&d, "use `math.wrapping_add(...)`-style functions if wrapping is intended (Phase 6)");
    rt_panic_diag(&d);
}

static void rt_div_zero_panic(uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0602", rt_span_of(site));
    sb_puts(&d.message, "attempt to divide by zero");
    rt_diag_help(&d, "check the divisor first: `if count ~= 0 then ... end`");
    rt_panic_diag(&d);
}

/* "{a} {op} {b}" into an Sb the caller owns. */
static void rt_expr_bin(Sb *e, int64_t a, const char *op, int64_t b) {
    sb_puti(e, a);
    sb_putc(e, ' ');
    sb_puts(e, op);
    sb_putc(e, ' ');
    sb_puti(e, b);
}

int64_t irrt_add_i64(int64_t a, int64_t b, uint32_t site) {
    if ((b > 0 && a > INT64_MAX - b) || (b < 0 && a < INT64_MIN - b)) {
        Sb e;
        sb_init(&e);
        rt_expr_bin(&e, a, "+", b);
        rt_overflow_panic("checked arithmetic", e.buf, site);
    }
    return a + b;
}

int64_t irrt_sub_i64(int64_t a, int64_t b, uint32_t site) {
    if ((b < 0 && a > INT64_MAX + b) || (b > 0 && a < INT64_MIN + b)) {
        Sb e;
        sb_init(&e);
        rt_expr_bin(&e, a, "-", b);
        rt_overflow_panic("checked arithmetic", e.buf, site);
    }
    return a - b;
}

/* a*b overflow without UB (division-based, sign-partitioned). */
static bool rt_mul_overflows(int64_t a, int64_t b) {
    if (a == 0 || b == 0) {
        return false;
    }
    if (a == -1) {
        return b == INT64_MIN;
    }
    if (b == -1) {
        return a == INT64_MIN;
    }
    if (a > 0) {
        if (b > 0) {
            return a > INT64_MAX / b;
        }
        return b < INT64_MIN / a;
    }
    if (b > 0) {
        return a < INT64_MIN / b;
    }
    return a < INT64_MAX / b; /* both negative: |a|*|b| vs INT64_MAX */
}

int64_t irrt_mul_i64(int64_t a, int64_t b, uint32_t site) {
    if (rt_mul_overflows(a, b)) {
        Sb e;
        sb_init(&e);
        rt_expr_bin(&e, a, "*", b);
        rt_overflow_panic("checked arithmetic", e.buf, site);
    }
    return a * b;
}

int64_t irrt_div_i64(int64_t a, int64_t b, uint32_t site) {
    if (b == 0) {
        rt_div_zero_panic(site);
    }
    if (a == INT64_MIN && b == -1) {
        Sb e;
        sb_init(&e);
        rt_expr_bin(&e, a, "/", b);
        rt_overflow_panic("division", e.buf, site);
    }
    return a / b;
}

int64_t irrt_intdiv_i64(int64_t a, int64_t b, uint32_t site) {
    if (b == 0) {
        rt_div_zero_panic(site);
    }
    if (a == INT64_MIN && b == -1) {
        Sb e;
        sb_init(&e);
        rt_expr_bin(&e, a, "//", b);
        rt_overflow_panic("checked arithmetic", e.buf, site);
    }
    return a / b;
}

int64_t irrt_rem_i64(int64_t a, int64_t b, uint32_t site) {
    if (b == 0) {
        rt_div_zero_panic(site);
    }
    if (a == INT64_MIN && b == -1) {
        Sb e;
        sb_init(&e);
        rt_expr_bin(&e, a, "%", b);
        rt_overflow_panic("checked arithmetic", e.buf, site);
    }
    return a % b;
}

int64_t irrt_neg_i64(int64_t a, uint32_t site) {
    if (a == INT64_MIN) {
        Sb e;
        sb_init(&e);
        sb_puti(&e, a);
        rt_overflow_panic("negation", e.buf, site);
    }
    return -a;
}

/* ir-rt rt_bad_op: IR0604 "`{op}` cannot be applied to {t} and {t}". */
static void rt_bad_op(const char *op, Val l, Val r, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "`");
    sb_puts(&d.message, op);
    sb_puts(&d.message, "` cannot be applied to ");
    sb_puts(&d.message, rt_type_name(&l));
    sb_puts(&d.message, " and ");
    sb_puts(&d.message, rt_type_name(&r));
    rt_panic_diag(&d);
}

/* f64::powi -> llvm.powi -> compiler-rt's __powidf2: exponentiation
 * by squaring with C's truncating b/2 — the exact multiplication
 * order the Rust tiers' bytes depend on. */
static double rt_powi(double a, int32_t b) {
    const int recip = b < 0;
    double r = 1.0;
    for (;;) {
        if (b & 1) {
            r *= a;
        }
        b /= 2;
        if (b == 0) {
            break;
        }
        a *= a;
    }
    return recip ? 1.0 / r : r;
}

/* ---- the boxed binary ops (the interpreter's binop, tag-exact) ---- */

void irrt_bin_add(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_INT && r->tag == IRR_TAG_INT) {
        irrt_val_from_int(irrt_add_i64(irrt_val_int(l), irrt_val_int(r), site), out);
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_FLOAT) {
        irrt_val_from_float(irrt_val_float(l) + irrt_val_float(r), out);
        return;
    }
    rt_bad_op("+", *l, *r, site);
}

void irrt_bin_sub(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_INT && r->tag == IRR_TAG_INT) {
        irrt_val_from_int(irrt_sub_i64(irrt_val_int(l), irrt_val_int(r), site), out);
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_FLOAT) {
        irrt_val_from_float(irrt_val_float(l) - irrt_val_float(r), out);
        return;
    }
    rt_bad_op("-", *l, *r, site);
}

void irrt_bin_mul(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_INT && r->tag == IRR_TAG_INT) {
        irrt_val_from_int(irrt_mul_i64(irrt_val_int(l), irrt_val_int(r), site), out);
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_FLOAT) {
        irrt_val_from_float(irrt_val_float(l) * irrt_val_float(r), out);
        return;
    }
    rt_bad_op("*", *l, *r, site);
}

void irrt_bin_div(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_INT && r->tag == IRR_TAG_INT) {
        irrt_val_from_int(irrt_div_i64(irrt_val_int(l), irrt_val_int(r), site), out);
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_FLOAT) {
        irrt_val_from_float(irrt_val_float(l) / irrt_val_float(r), out);
        return;
    }
    rt_bad_op("/", *l, *r, site);
}

void irrt_bin_intdiv(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_INT && r->tag == IRR_TAG_INT) {
        irrt_val_from_int(irrt_intdiv_i64(irrt_val_int(l), irrt_val_int(r), site), out);
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_FLOAT) {
        irrt_val_from_float(floor(irrt_val_float(l) / irrt_val_float(r)), out);
        return;
    }
    rt_bad_op("//", *l, *r, site);
}

void irrt_bin_mod(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_INT && r->tag == IRR_TAG_INT) {
        irrt_val_from_int(irrt_rem_i64(irrt_val_int(l), irrt_val_int(r), site), out);
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_FLOAT) {
        double a = irrt_val_float(l), b = irrt_val_float(r);
        irrt_val_from_float(a - b * floor(a / b), out);
        return;
    }
    rt_bad_op("%", *l, *r, site);
}

void irrt_bin_pow(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_INT && r->tag == IRR_TAG_INT) {
        int64_t a = irrt_val_int(l), b = irrt_val_int(r);
        if (b >= 0 && b < 32) {
            irrt_val_from_float(rt_powi((double)a, (int32_t)b), out);
        } else {
            irrt_val_from_float(pow((double)a, (double)b), out);
        }
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_INT) {
        irrt_val_from_float(rt_powi(irrt_val_float(l), (int32_t)irrt_val_int(r)), out);
        return;
    }
    if (l->tag == IRR_TAG_FLOAT && r->tag == IRR_TAG_FLOAT) {
        irrt_val_from_float(pow(irrt_val_float(l), irrt_val_float(r)), out);
        return;
    }
    rt_bad_op("^", *l, *r, site);
}

void irrt_concat(const Val *l, const Val *r, Val *out, uint32_t site) {
    if (l->tag == IRR_TAG_STR && r->tag == IRR_TAG_STR) {
        IrStr *a = (IrStr *)(uintptr_t)l->payload;
        IrStr *b = (IrStr *)(uintptr_t)r->payload;
        Sb s;
        sb_init(&s);
        sb_putn(&s, rt_str_bytes(a), a->len);
        sb_putn(&s, rt_str_bytes(b), b->len);
        IrStr *p = rt_str_new(s.buf, s.len);
        sb_free(&s);
        *out = rt_val_nil();
        out->tag = IRR_TAG_STR;
        out->payload = (uint64_t)(uintptr_t)p;
        return;
    }
    rt_bad_op("..", *l, *r, site);
}

/* ---- comparisons ---- */

/* -1 / 0 / 1 when comparable; 2 = incomparable (bad op). Floats: NaN
 * is incomparable with everything (partial_cmp None); -0.0 == 0.0. */
static int rt_try_cmp(Val l, Val r) {
    if (l.tag == IRR_TAG_INT && r.tag == IRR_TAG_INT) {
        int64_t a = (int64_t)l.payload, b = (int64_t)r.payload;
        return a < b ? -1 : a > b ? 1 : 0;
    }
    if (l.tag == IRR_TAG_FLOAT && r.tag == IRR_TAG_FLOAT) {
        double a, b;
        memcpy(&a, &l.payload, 8);
        memcpy(&b, &r.payload, 8);
        if (isnan(a) || isnan(b)) {
            return 2;
        }
        return a < b ? -1 : a > b ? 1 : 0;
    }
    if (l.tag == IRR_TAG_STR && r.tag == IRR_TAG_STR) {
        IrStr *a = (IrStr *)(uintptr_t)l.payload;
        IrStr *b = (IrStr *)(uintptr_t)r.payload;
        size_t m = a->len < b->len ? a->len : b->len;
        int c = memcmp(rt_str_bytes(a), rt_str_bytes(b), m);
        if (c != 0) {
            return c < 0 ? -1 : 1;
        }
        return a->len < b->len ? -1 : a->len > b->len ? 1 : 0;
    }
    return 2;
}

/* keep: -1 = "<", 1 = ">", 0 = "<=", 2 = ">=" */
static void rt_cmp_out(const Val *l, const Val *r, Val *out, uint32_t site,
                       const char *op, int keep) {
    int o = rt_try_cmp(*l, *r);
    if (o == 2) {
        rt_bad_op(op, *l, *r, site);
    }
    bool v;
    if (keep == -1) {
        v = (o == -1);
    } else if (keep == 1) {
        v = (o == 1);
    } else if (keep == 0) {
        v = (o != 1);
    } else {
        v = (o != -1);
    }
    *out = rt_val_bool_(v);
}

void irrt_cmp_lt(const Val *l, const Val *r, Val *out, uint32_t site) {
    rt_cmp_out(l, r, out, site, "<", -1);
}

void irrt_cmp_gt(const Val *l, const Val *r, Val *out, uint32_t site) {
    rt_cmp_out(l, r, out, site, ">", 1);
}

void irrt_cmp_le(const Val *l, const Val *r, Val *out, uint32_t site) {
    rt_cmp_out(l, r, out, site, "<=", 0);
}

void irrt_cmp_ge(const Val *l, const Val *r, Val *out, uint32_t site) {
    rt_cmp_out(l, r, out, site, ">=", 2);
}

/* Structural equality (ir-rt val_eq): tag-exact; strings by content;
 * arrays element-wise; records by key lookup; functions NEVER equal. */
static bool rt_val_eq(Val l, Val r) {
    if (l.tag != r.tag) {
        return false;
    }
    switch (l.tag) {
    case IRR_TAG_NIL:
        return true;
    case IRR_TAG_BOOL:
        return (l.payload != 0) == (r.payload != 0);
    case IRR_TAG_INT:
        return l.payload == r.payload;
    case IRR_TAG_FLOAT: {
        double a, b;
        memcpy(&a, &l.payload, 8);
        memcpy(&b, &r.payload, 8);
        return a == b; /* IEEE: -0.0 == 0.0, NaN != NaN */
    }
    case IRR_TAG_STR: {
        IrStr *a = (IrStr *)(uintptr_t)l.payload;
        IrStr *b = (IrStr *)(uintptr_t)r.payload;
        return a->len == b->len && memcmp(rt_str_bytes(a), rt_str_bytes(b), a->len) == 0;
    }
    case IRR_TAG_ARRAY: {
        IrArray *a = (IrArray *)(uintptr_t)l.payload;
        IrArray *b = (IrArray *)(uintptr_t)r.payload;
        if (a->len != b->len) {
            return false;
        }
        for (size_t i = 0; i < a->len; i++) {
            if (!rt_val_eq(a->vec[i], b->vec[i])) {
                return false;
            }
        }
        return true;
    }
    case IRR_TAG_RECORD: {
        IrRecord *a = (IrRecord *)(uintptr_t)l.payload;
        IrRecord *b = (IrRecord *)(uintptr_t)r.payload;
        if (a->len != b->len) {
            return false;
        }
        for (size_t i = 0; i < a->len; i++) {
            Val w;
            if (!rt_rec_lookup(b, a->map[i].key, &w) || !rt_val_eq(a->map[i].val, w)) {
                return false;
            }
        }
        return true;
    }
    default:
        return false; /* function values are never equal (ir-rt) */
    }
}

/* Deep equality (ir-rt val_deep_eq — table.contains): records compare
 * entry-wise in pointer order (the BTreeMap zip), not by lookup. */
static bool rt_val_deep_eq(Val l, Val r) {
    if (l.tag != r.tag) {
        return false;
    }
    switch (l.tag) {
    case IRR_TAG_NIL:
        return true;
    case IRR_TAG_BOOL:
    case IRR_TAG_INT:
        return l.payload == r.payload;
    case IRR_TAG_FLOAT: {
        double a, b;
        memcpy(&a, &l.payload, 8);
        memcpy(&b, &r.payload, 8);
        return a == b;
    }
    case IRR_TAG_STR: {
        IrStr *a = (IrStr *)(uintptr_t)l.payload;
        IrStr *b = (IrStr *)(uintptr_t)r.payload;
        return a->len == b->len && memcmp(rt_str_bytes(a), rt_str_bytes(b), a->len) == 0;
    }
    case IRR_TAG_ARRAY: {
        IrArray *a = (IrArray *)(uintptr_t)l.payload;
        IrArray *b = (IrArray *)(uintptr_t)r.payload;
        if (a->len != b->len) {
            return false;
        }
        for (size_t i = 0; i < a->len; i++) {
            if (!rt_val_deep_eq(a->vec[i], b->vec[i])) {
                return false;
            }
        }
        return true;
    }
    case IRR_TAG_RECORD: {
        IrRecord *a = (IrRecord *)(uintptr_t)l.payload;
        IrRecord *b = (IrRecord *)(uintptr_t)r.payload;
        if (a->len != b->len) {
            return false;
        }
        /* entries are sorted by key pointer == BTreeMap order */
        for (size_t i = 0; i < a->len; i++) {
            if (a->map[i].key != b->map[i].key
                || !rt_val_deep_eq(a->map[i].val, b->map[i].val)) {
                return false;
            }
        }
        return true;
    }
    default:
        return false;
    }
}

void irrt_cmp_eq(const Val *l, const Val *r, Val *out) {
    *out = rt_val_bool_(rt_val_eq(*l, *r));
}

void irrt_cmp_ne(const Val *l, const Val *r, Val *out) {
    *out = rt_val_bool_(!rt_val_eq(*l, *r));
}

void irrt_not(const Val *v, Val *out) {
    *out = rt_val_bool_(!irrt_truthy(v));
}

bool irrt_truthy(const Val *v) {
    if (v->tag == IRR_TAG_NIL) {
        return false;
    }
    if (v->tag == IRR_TAG_BOOL) {
        return v->payload != 0;
    }
    return true;
}

/* ir-rt rt_len_on / rt_un_on */
static void rt_len_on(const Val *v, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "`#` cannot be applied to a ");
    sb_puts(&d.message, rt_type_name(v));
    rt_panic_diag(&d);
}

static void rt_un_on(const char *op, const Val *v, uint32_t site) {
    RtDiag d;
    rt_diag_init(&d, "IR0604", rt_span_of(site));
    sb_puts(&d.message, "`");
    sb_puts(&d.message, op);
    sb_puts(&d.message, "` cannot be applied to a ");
    sb_puts(&d.message, rt_type_name(v));
    rt_panic_diag(&d);
}

int64_t irrt_len(const Val *v, uint32_t site) {
    if (v->tag == IRR_TAG_STR) {
        return (int64_t)rt_ensure_cpidx((IrStr *)(uintptr_t)v->payload)->n;
    }
    if (v->tag == IRR_TAG_ARRAY) {
        return (int64_t)((IrArray *)(uintptr_t)v->payload)->len;
    }
    rt_len_on(v, site);
    return 0; /* unreachable: rt_len_on panics */
}

void irrt_neg(const Val *v, Val *out, uint32_t site) {
    if (v->tag == IRR_TAG_INT) {
        irrt_val_from_int(irrt_neg_i64((int64_t)v->payload, site), out);
        return;
    }
    if (v->tag == IRR_TAG_FLOAT) {
        irrt_val_from_float(-irrt_val_float(v), out);
        return;
    }
    rt_un_on("-", v, site);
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

/* rt_parse_i64_radix: Rust's i64::from_str_radix grammar — the same
 * parse the shared parse_int_radix (ir-hir's stdexec) delegates to,
 * mirrored here byte for byte. NO trim, no "0x" prefix: an optional
 * '+'/'-' sign, then one or more case-folded alphanumeric digits
 * valid in base, and nothing else. Overflow is a parse failure,
 * including the i64::MIN edge: "-9223372036854775808" parses,
 * "+9223372036854775808" does not. The caller validates 2..=36. */
static bool rt_parse_i64_radix(const char *s, size_t len, int base, int64_t *out) {
    size_t i = 0;
    bool neg = false;
    if (i < len && (s[i] == '+' || s[i] == '-')) {
        neg = (s[i] == '-');
        i++;
    }
    if (i == len) {
        return false; /* empty or sign only */
    }
    uint64_t acc = 0;
    for (; i < len; i++) {
        unsigned char c = (unsigned char)s[i];
        int d;
        if (c >= '0' && c <= '9') {
            d = (int)(c - '0');
        } else if (c >= 'a' && c <= 'z') {
            d = (int)(c - 'a') + 10;
        } else if (c >= 'A' && c <= 'Z') {
            d = (int)(c - 'A') + 10;
        } else {
            return false;
        }
        if (d >= base) {
            return false;
        }
        if (acc > (UINT64_MAX - (uint64_t)d) / (uint64_t)base) {
            return false; /* acc * base + d would wrap u64 */
        }
        acc = acc * (uint64_t)base + (uint64_t)d;
    }
    if (!neg) {
        if (acc > (uint64_t)INT64_MAX) {
            return false;
        }
        *out = (int64_t)acc;
    } else {
        if (acc > (uint64_t)INT64_MAX + 1u) {
            return false;
        }
        /* two's-complement negation through unsigned arithmetic so
         * acc == 2^63 lands exactly on INT64_MIN (gcc's defined
         * uint64->int64 conversion), never as a signed overflow */
        *out = (int64_t)(0u - acc);
    }
    return true;
}

/* tonumber(s, base) (F0, SPEC 2.4): the base form. Strings only — a
 * non-string first argument, a non-int base, a base outside 2..=36,
 * or a parse failure is nil. The result is int?, true on every path,
 * on every tier (the Rust twin is ir-rt's irrt_tonumber2, which
 * calls the shared parse_int_radix). */
void irrt_tonumber2(const Val *v, const Val *base, Val *out) {
    if (v->tag == IRR_TAG_STR && base->tag == IRR_TAG_INT) {
        int64_t b = (int64_t)base->payload;
        if (b >= 2 && b <= 36) {
            IrStr *p = (IrStr *)(uintptr_t)v->payload;
            int64_t n;
            if (rt_parse_i64_radix(rt_str_bytes(p), p->len, (int)b, &n)) {
                *out = rt_val_nil();
                out->tag = IRR_TAG_INT;
                memcpy(&out->payload, &n, 8);
                return;
            }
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

/* the StdFn discriminant enum lives in runtime.h (the ABI) */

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

/* ---- the std call context + argument helpers (stdexec's want_*) ---- */

typedef struct {
    const Val *argv;
    int64_t argc;
    uint32_t site;
    int32_t f;
    const char *name; /* full dotted name */
} RtStdCtx;

/* IR0604 "{name}: missing argument {n}" */
static void rt_std_panic_missing(const RtStdCtx *c, int64_t n) {
    Sb m;
    sb_init(&m);
    sb_puts(&m, "missing argument ");
    sb_puti(&m, n);
    rt_std_panic(c->name, m.buf, c->site);
}

/* IR0604 "{name}: argument {n} must be {what}" */
static void rt_std_panic_arg(const RtStdCtx *c, int64_t n, const char *what) {
    Sb m;
    sb_init(&m);
    sb_puts(&m, "argument ");
    sb_puti(&m, n);
    sb_puts(&m, " must be ");
    sb_puts(&m, what);
    rt_std_panic(c->name, m.buf, c->site);
}

/* IR0604 "{name}: {msg}" (dynamic msg) */
static void rt_std_panic_str(const RtStdCtx *c, const char *msg) {
    rt_std_panic(c->name, msg, c->site);
}

static IrStr *rt_arg_str(const RtStdCtx *c, int64_t i) {
    if (i >= c->argc) {
        rt_std_panic_missing(c, i + 1);
    }
    const Val *v = &c->argv[i];
    if (v->tag != IRR_TAG_STR) {
        rt_std_panic_arg(c, i + 1, "a string");
    }
    return (IrStr *)(uintptr_t)v->payload;
}

static int64_t rt_arg_int(const RtStdCtx *c, int64_t i) {
    if (i >= c->argc) {
        rt_std_panic_missing(c, i + 1);
    }
    const Val *v = &c->argv[i];
    if (v->tag != IRR_TAG_INT) {
        rt_std_panic_arg(c, i + 1, "an int");
    }
    return (int64_t)v->payload;
}

/* want_num: float as-is, int widened, anything else an error. */
static double rt_arg_num(const RtStdCtx *c, int64_t i) {
    if (i >= c->argc) {
        rt_std_panic_missing(c, i + 1);
    }
    const Val *v = &c->argv[i];
    if (v->tag == IRR_TAG_FLOAT) {
        return irrt_val_float(v);
    }
    if (v->tag == IRR_TAG_INT) {
        return (double)(int64_t)v->payload;
    }
    rt_std_panic_arg(c, i + 1, "a number");
    return 0.0; /* unreachable: the panic exits */
}

static const Val *rt_arg_arr(const RtStdCtx *c, int64_t i) {
    if (i >= c->argc) {
        rt_std_panic_missing(c, i + 1);
    }
    const Val *v = &c->argv[i];
    if (v->tag != IRR_TAG_ARRAY) {
        rt_std_panic_arg(c, i + 1, "an array");
    }
    return v;
}

/* ---- value builders (RtHost's mk_*) ---- */

static Val rt_mk_str_owned(const char *bytes, size_t len) {
    IrStr *p = rt_str_new(bytes, len);
    Val v = rt_val_nil();
    v.tag = IRR_TAG_STR;
    v.payload = (uint64_t)(uintptr_t)p;
    return v;
}

static Val rt_mk_str_sb(Sb *sb) {
    Val v = rt_mk_str_owned(sb->buf ? sb->buf : "", sb->len);
    sb_free(sb);
    return v;
}

/* array_from_vec: TAKES the refs of items (ir-rt's raw constructor —
 * os.args and the HOF rebuild hand owned Vals in). */
static Val rt_array_from_owned(Val *items, size_t n) {
    IrArray *a = (IrArray *)irrt_malloc(sizeof(IrArray));
    a->hdr.refs = 1;
    a->hdr.site = rt_leak_note_site(); /* u32::MAX outside brackets */
    a->hdr.len0 = (uint32_t)n;
    a->len = n;
    a->cap = n;
    a->vec = (Val *)irrt_malloc((n ? n : 1) * sizeof(Val));
    for (size_t i = 0; i < n; i++) {
        a->vec[i] = items[i];
    }
    rt_leak_on_alloc(a);
    return rt_arr_val(a);
}

/* RtHost::mk_array: clones each item (+1), the caller keeps its refs. */
static Val rt_mk_array(const Val *items, size_t n) {
    Val *tmp = (Val *)irrt_malloc((n ? n : 1) * sizeof(Val));
    for (size_t i = 0; i < n; i++) {
        tmp[i] = rt_val_clone(items[i]);
    }
    Val v = rt_array_from_owned(tmp, n);
    free(tmp);
    return v;
}

/* ---- UTF-8 encode (string.char) + strict validation ---- */

static void utf8_encode(Sb *sb, uint32_t cp) {
    if (cp < 0x80) {
        sb_putc(sb, (char)cp);
    } else if (cp < 0x800) {
        sb_putc(sb, (char)(0xC0 | (cp >> 6)));
        sb_putc(sb, (char)(0x80 | (cp & 0x3F)));
    } else if (cp < 0x10000) {
        sb_putc(sb, (char)(0xE0 | (cp >> 12)));
        sb_putc(sb, (char)(0x80 | ((cp >> 6) & 0x3F)));
        sb_putc(sb, (char)(0x80 | (cp & 0x3F)));
    } else {
        sb_putc(sb, (char)(0xF0 | (cp >> 18)));
        sb_putc(sb, (char)(0x80 | ((cp >> 12) & 0x3F)));
        sb_putc(sb, (char)(0x80 | ((cp >> 6) & 0x3F)));
        sb_putc(sb, (char)(0x80 | (cp & 0x3F)));
    }
}

/* Strict UTF-8 validation (io.read_file / os.getenv parity with
 * Rust's from_utf8 / env::var NotUnicode). */
static bool rt_utf8_valid(const char *s, size_t len) {
    size_t i = 0;
    while (i < len) {
        unsigned char b0 = (unsigned char)s[i];
        if (b0 < 0x80) {
            i += 1;
            continue;
        }
        size_t step;
        uint32_t cp = utf8_decode(s, len, i, &step);
        if (step == 1) {
            return false; /* stray continuation / invalid lead */
        }
        if (b0 >= 0xC0 && b0 <= 0xDF) {
            if (cp < 0x80) {
                return false; /* overlong */
            }
        } else if (b0 >= 0xE0 && b0 <= 0xEF) {
            if (cp < 0x800) {
                return false; /* overlong */
            }
            if (cp >= 0xD800 && cp <= 0xDFFF) {
                return false; /* surrogate */
            }
        } else if (b0 >= 0xF0 && b0 <= 0xF7) {
            if (cp < 0x10000 || cp > 0x10FFFF) {
                return false;
            }
        } else {
            return false;
        }
        i += step;
    }
    return true;
}

/* ---- deterministic PRNG (stdexec's xorshift64*) ---- */

static uint64_t g_rng = 0x9E3779B97F4A7C15ull;

static void rt_seed_random(int64_t seed) {
    uint64_t s = (uint64_t)seed ^ 0x2545F4914F6CDD1Dull;
    g_rng = (s == 0) ? 0x9E3779B97F4A7C15ull : s;
}

static uint64_t rt_next_random(uint64_t span) {
    uint64_t x = g_rng;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    g_rng = x;
    uint64_t r = x * 0x2545F4914F6CDD1Dull;
    if (span <= 1) {
        return 0;
    }
    return (uint64_t)((double)(r >> 11) / 9007199254740992.0 * (double)span);
}

/* ---- small helpers ---- */

static int64_t rt_clamp_i64(int64_t v, int64_t lo, int64_t hi) {
    if (v < lo) {
        return lo;
    }
    if (v > hi) {
        return hi;
    }
    return v;
}

/* first occurrence of needle in s[at..len), or (size_t)-1 */
static size_t rt_find_bytes(const char *s, size_t len, size_t at,
                            const char *needle, size_t nlen) {
    if (nlen == 0) {
        return at;
    }
    if (len < nlen) {
        return (size_t)-1;
    }
    for (size_t i = at; i + nlen <= len; i++) {
        if (memcmp(s + i, needle, nlen) == 0) {
            return i;
        }
    }
    return (size_t)-1;
}

/* table.sort's comparator (stdexec sort_cmp): -1/0/1, 2 = error. */
static int rt_sort_cmp(Val a, Val b) {
    if (a.tag == IRR_TAG_FLOAT && b.tag == IRR_TAG_FLOAT) {
        double x = irrt_val_float(&a), y = irrt_val_float(&b);
        if (isnan(x) || isnan(y)) {
            return 0; /* partial_cmp().unwrap_or(Equal) */
        }
        return x < y ? -1 : x > y ? 1 : 0;
    }
    if (a.tag == IRR_TAG_STR && b.tag == IRR_TAG_STR) {
        IrStr *x = (IrStr *)(uintptr_t)a.payload;
        IrStr *y = (IrStr *)(uintptr_t)b.payload;
        size_t m = x->len < y->len ? x->len : y->len;
        int c = memcmp(rt_str_bytes(x), rt_str_bytes(y), m);
        if (c != 0) {
            return c < 0 ? -1 : 1;
        }
        return x->len < y->len ? -1 : x->len > y->len ? 1 : 0;
    }
    if (a.tag == IRR_TAG_INT && b.tag == IRR_TAG_INT) {
        int64_t x = (int64_t)a.payload, y = (int64_t)b.payload;
        return x < y ? -1 : x > y ? 1 : 0;
    }
    return 2;
}

/* ---- string.format's slot engine (stdexec format_slots) ---- */

static Val rt_format_slots(const RtStdCtx *c, IrStr *fmt) {
    const char *s = rt_str_bytes(fmt);
    size_t len = fmt->len;
    size_t nargs = (c->argc > 1) ? (size_t)(c->argc - 1) : 0;
    Sb out;
    sb_init(&out);
    size_t i = 0;
    size_t next = 0;
    while (i < len) {
        size_t step;
        uint32_t cp = utf8_decode(s, len, i, &step);
        if (cp == '{') {
            size_t j = i + step;
            uint32_t peek = 0;
            size_t pstep = 0;
            if (j < len) {
                peek = utf8_decode(s, len, j, &pstep);
            }
            if (peek == '{') {
                sb_putc(&out, '{');
                i = j + pstep;
            } else if (peek == '}') {
                if (next >= nargs) {
                    Sb m;
                    sb_init(&m);
                    sb_puts(&m, "not enough values for the format string: slot ");
                    sb_putu(&m, (uint64_t)(next + 1));
                    sb_puts(&m, " of ");
                    sb_putu(&m, (uint64_t)nargs);
                    rt_std_panic_str(c, m.buf);
                }
                rt_show(&out, &c->argv[1 + next]);
                next++;
                i = j + pstep;
            } else {
                rt_std_panic_str(c, "format string expects `{}` or `{{`");
            }
        } else if (cp == '}') {
            size_t j = i + step;
            uint32_t peek = 0;
            size_t pstep = 0;
            if (j < len) {
                peek = utf8_decode(s, len, j, &pstep);
            }
            if (peek == '}') {
                sb_putc(&out, '}');
                i = j + pstep;
            } else {
                rt_std_panic_str(c, "a single `}` in a format string must be written `}}`");
            }
        } else {
            sb_putn(&out, s + i, step);
            i += step;
        }
    }
    return rt_mk_str_sb(&out);
}

/* ---- table.map / table.filter (rtstd rt_hof): dispatch back into  */
/* compiled user functions through irr_dispatch, element-at-a-time   */

static Val rt_hof(const RtStdCtx *c) {
    if (!(c->argc >= 1) || c->argv[0].tag != IRR_TAG_ARRAY) {
        rt_std_panic_str(c, "the first argument must be an array");
    }
    if (!(c->argc >= 2) || c->argv[1].tag != IRR_TAG_FUNC) {
        rt_std_panic_str(c, "the second argument must be a function");
    }
    IrArray *arr = (IrArray *)(uintptr_t)c->argv[0].payload;
    int64_t fid = (int64_t)c->argv[1].payload;
    bool is_filter = (c->f == RT_TABLE_FILTER);
    size_t cap = 16, n_out = 0;
    Val *out = (Val *)irrt_malloc(cap * sizeof(Val));
    for (size_t i = 0; i < arr->len; i++) {
        Val elem = arr->vec[i];
        Val cargv[1];
        cargv[0] = rt_val_clone(elem); /* the call owns a ref */
        Val ret = rt_val_nil();
        irr_dispatch(fid, 1, cargv, &ret);
        if (is_filter) {
            Val keep = rt_val_clone(elem);
            bool truthy = !(ret.tag == IRR_TAG_NIL || (ret.tag == IRR_TAG_BOOL && ret.payload == 0));
            if (truthy) {
                if (n_out == cap) {
                    cap *= 2;
                    Val *no = (Val *)realloc(out, cap * sizeof(Val));
                    if (!no) {
                        rt_oom(cap * sizeof(Val));
                    }
                    out = no;
                }
                out[n_out++] = keep;
            } else {
                rt_val_drop(keep);
            }
        } else {
            if (n_out == cap) {
                cap *= 2;
                Val *no = (Val *)realloc(out, cap * sizeof(Val));
                if (!no) {
                    rt_oom(cap * sizeof(Val));
                }
                out = no;
            }
            out[n_out++] = ret; /* owns the returned ref */
        }
        rt_val_drop(cargv[0]);
    }
    /* rebuild through mk_array semantics (+1 each), then release the
     * working refs — net one ref per element, like rtstd */
    Val result = rt_mk_array(out, n_out);
    for (size_t i = 0; i < n_out; i++) {
        rt_val_drop(out[i]);
    }
    free(out);
    return result;
}

/* ---- io.read_file: whole file, nil on ANY failure incl. bad UTF-8 */

static Val rt_read_file(IrStr *path) {
    char *zp = (char *)irrt_malloc(path->len + 1);
    memcpy(zp, rt_str_bytes(path), path->len);
    zp[path->len] = 0;
    FILE *f = fopen(zp, "rb");
    free(zp);
    if (!f) {
        return rt_val_nil();
    }
    Sb sb;
    sb_init(&sb);
    char chunk[8192];
    size_t got;
    while ((got = fread(chunk, 1, sizeof chunk, f)) > 0) {
        sb_putn(&sb, chunk, got);
    }
    bool bad = ferror(f) != 0;
    fclose(f);
    if (bad || !rt_utf8_valid(sb.buf ? sb.buf : "", sb.len)) {
        sb_free(&sb);
        return rt_val_nil();
    }
    return rt_mk_str_sb(&sb);
}

/* ---- os.run: fork/execvp/waitpid with the exec-failure pipe.     */
/* nil on spawn failure, int code, 128+signal on signal death.       */

#if defined(__unix__) || defined(__APPLE__)
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#endif

static Val rt_int_val(int64_t i) {
    Val v = rt_val_nil();
    v.tag = IRR_TAG_INT;
    v.payload = (uint64_t)i;
    return v;
}

static Val rt_os_run(const RtStdCtx *c) {
    IrStr *cmd = rt_arg_str(c, 0);
    const Val *arrv = rt_arg_arr(c, 1);
    IrArray *arr = (IrArray *)(uintptr_t)arrv->payload;
    /* every element must be a string (element N is 1-based in the msg) */
    for (size_t i = 0; i < arr->len; i++) {
        if (arr->vec[i].tag != IRR_TAG_STR) {
            Sb m;
            sb_init(&m);
            sb_puts(&m, "argument 2 must be an array of strings (element ");
            sb_putu(&m, (uint64_t)(i + 1));
            sb_puts(&m, " is not a string)");
            rt_std_panic_str(c, m.buf);
        }
    }
#if defined(__unix__) || defined(__APPLE__)
    {
        /* C argv[0] = cmd, then the elements, then NULL (std::process) */
        size_t n = arr->len;
        char **cargv = (char **)irrt_malloc((n + 2) * sizeof(char *));
        cargv[0] = (char *)irrt_malloc(cmd->len + 1);
        memcpy(cargv[0], rt_str_bytes(cmd), cmd->len);
        cargv[0][cmd->len] = 0;
        for (size_t i = 0; i < n; i++) {
            IrStr *e = (IrStr *)(uintptr_t)arr->vec[i].payload;
            cargv[i + 1] = (char *)irrt_malloc(e->len + 1);
            memcpy(cargv[i + 1], rt_str_bytes(e), e->len);
            cargv[i + 1][e->len] = 0;
        }
        cargv[n + 1] = NULL;

        fflush(stdout); /* the child's inherited output lands after ours */
        int pfd[2];
        if (pipe(pfd) != 0) {
            for (size_t i = 0; i <= n; i++) free(cargv[i]);
            free(cargv);
            return rt_val_nil();
        }
        pid_t pid = fork();
        if (pid < 0) {
            close(pfd[0]);
            close(pfd[1]);
            for (size_t i = 0; i <= n; i++) free(cargv[i]);
            free(cargv);
            return rt_val_nil();
        }
        if (pid == 0) {
            /* child: exec; on failure tell the parent through the pipe
             * and _exit (never flush the parent's buffers twice) */
            close(pfd[0]);
            execvp(cargv[0], cargv);
            int e = errno;
            ssize_t w = write(pfd[1], &e, sizeof e);
            (void)w;
            _exit(127);
        }
        close(pfd[1]);
        int e = 0;
        ssize_t got = read(pfd[0], &e, sizeof e);
        close(pfd[0]);
        for (size_t i = 0; i <= n; i++) free(cargv[i]);
        free(cargv);
        if (got > 0) {
            /* the child could not exec: spawn failure (nil), NOT 127 */
            int st;
            waitpid(pid, &st, 0);
            return rt_val_nil();
        }
        int st;
        waitpid(pid, &st, 0);
        if (WIFEXITED(st)) {
            return rt_int_val((int64_t)WEXITSTATUS(st));
        }
        if (WIFSIGNALED(st)) {
            return rt_int_val((int64_t)(128 + WTERMSIG(st)));
        }
        return rt_int_val(0); /* stopped/other: code().unwrap_or(0) */
    }
#else
    /* non-POSIX host: the documented failure value */
    (void)cmd;
    return rt_val_nil();
#endif
}

void irrt_std(int32_t f, const Val *argv, int64_t argc, Val *out, uint32_t site) {
    RtStdCtx c;
    c.argv = (argv && argc > 0) ? argv : NULL;
    c.argc = (argv && argc > 0) ? argc : 0;
    c.site = site;
    c.f = f;
    c.name = rt_std_full_name(f);

    /* host-state cases first (rtstd's order): map/filter dispatch back
     * into compiled code; os.args reads the caller's globals */
    if (f == RT_TABLE_MAP || f == RT_TABLE_FILTER) {
        *out = rt_hof(&c);
        return;
    }
    if (f == RT_OS_ARGS) {
        size_t n = (irr_argc > 1) ? (size_t)(irr_argc - 1) : 0;
        Val *items = (Val *)irrt_malloc((n ? n : 1) * sizeof(Val));
        for (size_t i = 0; i < n; i++) {
            const char *a = irr_argv[1 + i];
            items[i] = rt_mk_str_owned(a, strlen(a));
        }
        *out = rt_array_from_owned(items, n); /* takes the fresh refs */
        free(items);
        return;
    }
    if (f == RT_OS_EXIT) {
        int32_t code = 0;
        if (c.argc >= 1 && c.argv[0].tag == IRR_TAG_INT) {
            code = (int32_t)c.argv[0].payload;
        } else {
            rt_std_panic_str(&c, "the exit code must be an int");
        }
        fflush(stdout);
        exit(code);
    }

    switch (f) {
    /* ---------- string ---------- */
    case RT_STRING_LEN: {
        IrStr *p = rt_arg_str(&c, 0);
        *out = rt_int_val((int64_t)rt_ensure_cpidx(p)->n);
        return;
    }
    case RT_STRING_CODEPOINTS: {
        IrStr *p = rt_arg_str(&c, 0);
        IrCpIndex *ix = rt_ensure_cpidx(p);
        Val *items = (Val *)irrt_malloc((ix->n ? ix->n : 1) * sizeof(Val));
        for (uint32_t i = 0; i < ix->n; i++) {
            items[i] = rt_int_val(
                (int64_t)utf8_decode(rt_str_bytes(p), p->len, ix->offs[i], NULL));
        }
        *out = rt_mk_array(items, ix->n);
        free(items);
        return;
    }
    case RT_STRING_SUB: {
        IrStr *p = rt_arg_str(&c, 0);
        int64_t from = rt_arg_int(&c, 1);
        bool have_to = false;
        int64_t to = 0;
        if (c.argc >= 3) {
            const Val *v = &c.argv[2];
            if (v->tag == IRR_TAG_INT) {
                have_to = true;
                to = (int64_t)v->payload;
            } else if (v->tag == IRR_TAG_STR
                       && ((IrStr *)(uintptr_t)v->payload)->len == 0) {
                have_to = false; /* the trailing-"" convention */
            } else {
                rt_std_panic_str(&c, "argument 3 must be an int or empty");
            }
        }
        IrCpIndex *ix = rt_ensure_cpidx(p);
        int64_t n = (int64_t)ix->n;
        from = rt_clamp_i64(from, 1, n + 1);
        if (!have_to) {
            to = n;
        }
        to = rt_clamp_i64(to, from - 1, n);
        if (from > to) {
            *out = rt_mk_str_owned("", 0);
            return;
        }
        uint32_t lo = ix->offs[from - 1];
        uint32_t hi = ix->offs[to];
        *out = rt_mk_str_owned(rt_str_bytes(p) + lo, hi - lo);
        return;
    }
    case RT_STRING_UPPER:
    case RT_STRING_LOWER: {
        /* ASCII-only (the corpus audit found no non-ASCII case mapping;
         * runtime.c's header documents the divergence, the (c) golden
         * pins it with a must_not) */
        IrStr *p = rt_arg_str(&c, 0);
        char *buf = (char *)irrt_malloc(p->len ? p->len : 1);
        for (size_t i = 0; i < p->len; i++) {
            char b = rt_str_bytes(p)[i];
            if (f == RT_STRING_UPPER) {
                buf[i] = (b >= 'a' && b <= 'z') ? (char)(b - 32) : b;
            } else {
                buf[i] = (b >= 'A' && b <= 'Z') ? (char)(b + 32) : b;
            }
        }
        *out = rt_mk_str_owned(buf, p->len);
        free(buf);
        return;
    }
    case RT_STRING_REP: {
        IrStr *p = rt_arg_str(&c, 0);
        int64_t n = rt_arg_int(&c, 1);
        if (n < 0) {
            rt_std_panic_str(&c, "string.rep count cannot be negative");
        }
        /* Rust: s.len() as i64 * n (release: wrapping) > 1_000_000 */
        int64_t bytes = (int64_t)((uint64_t)p->len * (uint64_t)n);
        if (bytes > 1000000) {
            rt_std_panic_str(&c, "string.rep result too large");
        }
        Sb sb;
        sb_init(&sb);
        for (int64_t i = 0; i < n; i++) {
            sb_putn(&sb, rt_str_bytes(p), p->len);
        }
        *out = rt_mk_str_sb(&sb);
        return;
    }
    case RT_STRING_FIND: {
        IrStr *hs = rt_arg_str(&c, 0);
        IrStr *nd = rt_arg_str(&c, 1);
        if (nd->len == 0) {
            *out = rt_int_val(1);
            return;
        }
        /* code-point-wise search (both sides collected, like the
         * interpreter) */
        IrCpIndex *hx = rt_ensure_cpidx(hs);
        IrCpIndex *nx = rt_ensure_cpidx(nd);
        int64_t h_n = (int64_t)hx->n, n_n = (int64_t)nx->n;
        if (n_n > h_n) {
            *out = rt_int_val(0);
            return;
        }
        for (int64_t i = 0; i + n_n <= h_n; i++) {
            bool eq = true;
            for (int64_t j = 0; j < n_n; j++) {
                uint32_t a = utf8_decode(rt_str_bytes(hs), hs->len, hx->offs[i + j], NULL);
                uint32_t b = utf8_decode(rt_str_bytes(nd), nd->len, nx->offs[j], NULL);
                if (a != b) {
                    eq = false;
                    break;
                }
            }
            if (eq) {
                *out = rt_int_val(i + 1);
                return;
            }
        }
        *out = rt_int_val(0);
        return;
    }
    case RT_STRING_FORMAT: {
        IrStr *fmt = rt_arg_str(&c, 0);
        *out = rt_format_slots(&c, fmt);
        return;
    }
    case RT_STRING_BYTE: {
        IrStr *p = rt_arg_str(&c, 0);
        int64_t i = rt_arg_int(&c, 1);
        IrCpIndex *ix = rt_ensure_cpidx(p);
        int64_t n = (int64_t)ix->n;
        if (i < 1 || i > n) {
            Sb m;
            sb_init(&m);
            sb_puts(&m, "index ");
            sb_puti(&m, i);
            sb_puts(&m, " is out of range (this string has ");
            sb_puti(&m, n);
            sb_puts(&m, " character(s))");
            rt_std_panic_str(&c, m.buf);
        }
        *out = rt_int_val((int64_t)utf8_decode(rt_str_bytes(p), p->len, ix->offs[i - 1], NULL));
        return;
    }
    case RT_STRING_CHAR: {
        Sb sb;
        sb_init(&sb);
        for (int64_t i = 0; i < c.argc; i++) {
            int64_t cp = rt_arg_int(&c, i);
            if (cp < 0 || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) {
                Sb m;
                sb_init(&m);
                /* the Err text embeds its own prefix; rt_std_panic adds
                 * the full name again — both runtimes double it */
                sb_puts(&m, "string.char: ");
                sb_puti(&m, cp);
                sb_puts(&m, " is not a valid code point");
                rt_std_panic_str(&c, m.buf);
            }
            utf8_encode(&sb, (uint32_t)cp);
        }
        *out = rt_mk_str_sb(&sb);
        return;
    }
    case RT_STRING_STARTS: {
        IrStr *s = rt_arg_str(&c, 0);
        IrStr *p = rt_arg_str(&c, 1);
        bool v = p->len <= s->len
            && memcmp(rt_str_bytes(s), rt_str_bytes(p), p->len) == 0;
        *out = rt_val_bool_(v);
        return;
    }
    case RT_STRING_ENDS: {
        IrStr *s = rt_arg_str(&c, 0);
        IrStr *p = rt_arg_str(&c, 1);
        bool v = p->len <= s->len
            && memcmp(rt_str_bytes(s) + (s->len - p->len), rt_str_bytes(p), p->len) == 0;
        *out = rt_val_bool_(v);
        return;
    }
    case RT_STRING_TRIM: {
        IrStr *p = rt_arg_str(&c, 0);
        size_t b = 0, e = p->len;
        ws_trim(rt_str_bytes(p), &b, &e);
        *out = rt_mk_str_owned(rt_str_bytes(p) + b, e - b);
        return;
    }
    case RT_STRING_SPLIT: {
        IrStr *s = rt_arg_str(&c, 0);
        IrStr *sep = rt_arg_str(&c, 1);
        if (sep->len == 0) {
            /* split into code points */
            IrCpIndex *ix = rt_ensure_cpidx(s);
            Val *items = (Val *)irrt_malloc((ix->n ? ix->n : 1) * sizeof(Val));
            for (uint32_t i = 0; i < ix->n; i++) {
                uint32_t lo = ix->offs[i], hi = ix->offs[i + 1];
                items[i] = rt_mk_str_owned(rt_str_bytes(s) + lo, hi - lo);
            }
            *out = rt_array_from_owned(items, ix->n);
            free(items);
            return;
        }
        /* str::split: non-overlapping, left to right, empty parts kept */
        Val *items = NULL;
        size_t n = 0, cap = 0;
        size_t at = 0;
        for (;;) {
            size_t m = rt_find_bytes(rt_str_bytes(s), s->len, at,
                                     rt_str_bytes(sep), sep->len);
            size_t end = (m == (size_t)-1) ? s->len : m;
            if (n == cap) {
                cap = cap ? cap * 2 : 8;
                Val *ni = (Val *)realloc(items, cap * sizeof(Val));
                if (!ni) {
                    rt_oom(cap * sizeof(Val));
                }
                items = ni;
            }
            items[n++] = rt_mk_str_owned(rt_str_bytes(s) + at, end - at);
            if (m == (size_t)-1) {
                break;
            }
            at = m + sep->len;
        }
        *out = rt_array_from_owned(items, n);
        free(items);
        return;
    }

    /* ---------- math ---------- */
    case RT_MATH_ABS: {
        double r = fabs(rt_arg_num(&c, 0));
        irrt_val_from_float(r, out);
        return;
    }
    case RT_MATH_FLOOR:
    case RT_MATH_CEIL: {
        double x = rt_arg_num(&c, 0);
        double r = (f == RT_MATH_FLOOR) ? floor(x) : ceil(x);
        irrt_val_from_float(r, out);
        return;
    }
    case RT_MATH_SQRT: {
        double x = rt_arg_num(&c, 0);
        if (x < 0.0) {
            rt_std_panic_str(&c, "math.sqrt of a negative number");
        }
        irrt_val_from_float(sqrt(x), out);
        return;
    }
    case RT_MATH_MIN:
    case RT_MATH_MAX: {
        double m = rt_arg_num(&c, 0);
        for (int64_t i = 1; i < c.argc; i++) {
            double x = rt_arg_num(&c, i);
            if (f == RT_MATH_MIN ? (x < m) : (x > m)) {
                m = x;
            }
        }
        irrt_val_from_float(m, out);
        return;
    }
    case RT_MATH_POW: {
        double b = rt_arg_num(&c, 0), e = rt_arg_num(&c, 1);
        irrt_val_from_float(pow(b, e), out);
        return;
    }
    case RT_MATH_WRAPPING_ADD:
    case RT_MATH_WRAPPING_SUB:
    case RT_MATH_WRAPPING_MUL: {
        int64_t a = rt_arg_int(&c, 0), b = rt_arg_int(&c, 1);
        uint64_t r;
        if (f == RT_MATH_WRAPPING_ADD) {
            r = (uint64_t)a + (uint64_t)b;
        } else if (f == RT_MATH_WRAPPING_SUB) {
            r = (uint64_t)a - (uint64_t)b;
        } else {
            r = (uint64_t)a * (uint64_t)b;
        }
        *out = rt_int_val((int64_t)r);
        return;
    }
    case RT_MATH_CHECKED_ADD:
    case RT_MATH_CHECKED_SUB:
    case RT_MATH_CHECKED_MUL: {
        int64_t a = rt_arg_int(&c, 0), b = rt_arg_int(&c, 1);
        bool ovf;
        if (f == RT_MATH_CHECKED_ADD) {
            ovf = (b > 0 && a > INT64_MAX - b) || (b < 0 && a < INT64_MIN - b);
        } else if (f == RT_MATH_CHECKED_SUB) {
            ovf = (b < 0 && a > INT64_MAX + b) || (b > 0 && a < INT64_MIN + b);
        } else {
            ovf = rt_mul_overflows(a, b);
        }
        if (ovf) {
            *out = rt_val_nil(); /* mk_opt_int(None) */
            return;
        }
        int64_t r = (f == RT_MATH_CHECKED_ADD) ? a + b
            : (f == RT_MATH_CHECKED_SUB) ? a - b : a * b;
        *out = rt_int_val(r);
        return;
    }
    case RT_MATH_SIN:
    case RT_MATH_COS:
    case RT_MATH_TAN: {
        double x = rt_arg_num(&c, 0);
        double r = (f == RT_MATH_SIN) ? sin(x) : (f == RT_MATH_COS) ? cos(x) : tan(x);
        irrt_val_from_float(r, out);
        return;
    }
    case RT_MATH_RANDOM: {
        int64_t lo, hi;
        if (c.argc >= 2) {
            lo = rt_arg_int(&c, 0);
            hi = rt_arg_int(&c, 1);
        } else {
            lo = 1;
            hi = rt_arg_int(&c, 0);
        }
        if (lo > hi) {
            Sb m;
            sb_init(&m);
            /* self-prefixed Err (doubled by rt_std_panic) — both tiers */
            sb_puts(&m, "math.random: empty range ");
            sb_puti(&m, lo);
            sb_puts(&m, "..");
            sb_puti(&m, hi);
            rt_std_panic_str(&c, m.buf);
        }
        uint64_t span = (uint64_t)hi - (uint64_t)lo + 1;
        uint64_t r = rt_next_random(span);
        *out = rt_int_val((int64_t)((uint64_t)lo + r));
        return;
    }
    case RT_MATH_RANDOM_SEED: {
        rt_seed_random(rt_arg_int(&c, 0));
        *out = rt_val_nil();
        return;
    }

    /* ---------- table ---------- */
    case RT_TABLE_INSERT: {
        const Val *xsv = rt_arg_arr(&c, 0);
        if (!(c.argc >= 2)) {
            rt_std_panic_str(&c, "missing value to insert");
        }
        IrArray *xs = (IrArray *)(uintptr_t)xsv->payload;
        rt_array_push(xs, rt_val_clone(c.argv[1])); /* the one +1 */
        *out = rt_val_nil();
        return;
    }
    case RT_TABLE_REMOVE: {
        const Val *xsv = rt_arg_arr(&c, 0);
        int64_t i = rt_arg_int(&c, 1);
        IrArray *xs = (IrArray *)(uintptr_t)xsv->payload;
        int64_t n = (int64_t)xs->len;
        if (i < 1 || i > n) {
            Sb m;
            sb_init(&m);
            sb_puts(&m, "index ");
            sb_puti(&m, i);
            sb_puts(&m, " is out of range (this array has ");
            sb_puti(&m, n);
            sb_puts(&m, " element(s))");
            rt_std_panic_str(&c, m.buf);
        }
        /* the removed element's ref transfers to the caller */
        Val removed = xs->vec[i - 1];
        memmove(xs->vec + (i - 1), xs->vec + i, (size_t)(n - i) * sizeof(Val));
        xs->len--;
        *out = removed;
        return;
    }
    case RT_TABLE_SORT: {
        const Val *xsv = rt_arg_arr(&c, 0);
        IrArray *xs = (IrArray *)(uintptr_t)xsv->payload;
        /* stable insertion sort through the shared order (Rust sorts a
         * clone then swaps it in — observationally identical) */
        for (size_t i = 1; i < xs->len; i++) {
            Val v = xs->vec[i];
            size_t j = i;
            while (j > 0) {
                int o = rt_sort_cmp(xs->vec[j - 1], v);
                if (o == 2) {
                    rt_std_panic_str(
                        &c, "table.sort can only order numbers or strings of one kind");
                }
                if (o != 1) { /* not greater: stable — stop */
                    break;
                }
                xs->vec[j] = xs->vec[j - 1];
                j--;
            }
            xs->vec[j] = v;
        }
        *out = rt_val_nil();
        return;
    }
    case RT_TABLE_CONCAT: {
        const Val *xsv = rt_arg_arr(&c, 0);
        IrStr *sep = NULL;
        if (c.argc >= 2 && c.argv[1].tag == IRR_TAG_STR) {
            sep = (IrStr *)(uintptr_t)c.argv[1].payload;
        }
        int64_t from = 1;
        if (c.argc >= 3 && c.argv[2].tag == IRR_TAG_INT) {
            from = (int64_t)c.argv[2].payload;
        }
        IrArray *xs = (IrArray *)(uintptr_t)xsv->payload;
        int64_t n = (int64_t)xs->len;
        from = rt_clamp_i64(from, 1, n + 1);
        Sb sb;
        sb_init(&sb);
        for (int64_t i = from - 1; i < n; i++) {
            if (i > from - 1 && sep) {
                sb_putn(&sb, rt_str_bytes(sep), sep->len);
            }
            rt_show(&sb, &xs->vec[i]);
        }
        *out = rt_mk_str_sb(&sb);
        return;
    }
    case RT_TABLE_CONTAINS: {
        const Val *xsv = rt_arg_arr(&c, 0);
        if (!(c.argc >= 2)) {
            rt_std_panic_str(&c, "missing value to look for");
        }
        IrArray *xs = (IrArray *)(uintptr_t)xsv->payload;
        bool found = false;
        for (size_t i = 0; i < xs->len && !found; i++) {
            found = rt_val_deep_eq(xs->vec[i], c.argv[1]);
        }
        *out = rt_val_bool_(found);
        return;
    }
    case RT_TABLE_REVERSE: {
        const Val *xsv = rt_arg_arr(&c, 0);
        IrArray *xs = (IrArray *)(uintptr_t)xsv->payload;
        for (size_t i = 0, j = xs->len; i + 1 < j; i++, j--) {
            Val t = xs->vec[i];
            xs->vec[i] = xs->vec[j - 1];
            xs->vec[j - 1] = t;
        }
        *out = rt_val_nil();
        return;
    }

    /* ---------- io ---------- */
    case RT_IO_READ_FILE: {
        IrStr *path = rt_arg_str(&c, 0);
        *out = rt_read_file(path);
        return;
    }
    case RT_IO_WRITE_FILE: {
        IrStr *path = rt_arg_str(&c, 0);
        IrStr *text = rt_arg_str(&c, 1);
        /* create-or-truncate; success is a bool (errors are values) */
        char *zp = (char *)irrt_malloc(path->len + 1);
        memcpy(zp, rt_str_bytes(path), path->len);
        zp[path->len] = 0;
        FILE *fh = fopen(zp, "wb");
        free(zp);
        bool ok = false;
        if (fh) {
            size_t w = text->len ? fwrite(rt_str_bytes(text), 1, text->len, fh) : 0;
            ok = (text->len == 0 || w == text->len) && fclose(fh) == 0;
        }
        *out = rt_val_bool_(ok);
        return;
    }
    case RT_IO_STDERR: {
        IrStr *text = rt_arg_str(&c, 0);
        /* raw write, NO newline (the caller formats) */
        if (text->len) {
            fwrite(rt_str_bytes(text), 1, text->len, stderr);
        }
        *out = rt_val_nil();
        return;
    }

    /* ---------- os ---------- */
    case RT_OS_RUN: {
        *out = rt_os_run(&c);
        return;
    }
    case RT_OS_GETENV: {
        IrStr *name = rt_arg_str(&c, 0);
        char *zn = (char *)irrt_malloc(name->len + 1);
        memcpy(zn, rt_str_bytes(name), name->len);
        zn[name->len] = 0;
        const char *v = getenv(zn);
        free(zn);
        if (!v || !rt_utf8_valid(v, strlen(v))) {
            *out = rt_val_nil(); /* unset or not valid UTF-8: nil */
            return;
        }
        *out = rt_mk_str_owned(v, strlen(v));
        return;
    }
    case RT_OS_GETPID: {
        *out = rt_int_val((int64_t)getpid());
        return;
    }
    case RT_OS_REMOVE: {
        IrStr *path = rt_arg_str(&c, 0);
        char *zp = (char *)irrt_malloc(path->len + 1);
        memcpy(zp, rt_str_bytes(path), path->len);
        zp[path->len] = 0;
        bool ok = unlink(zp) == 0;
        free(zp);
        *out = rt_val_bool_(ok);
        return;
    }

    default:
        break;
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





