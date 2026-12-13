//! Embedded diagnostics data for compiled binaries (Phase 5).
//!
//! `ir build` emits, alongside the object file, a **site table**:
//! every source span the runtime can mention in a diagnostic, mapped
//! to a small integer **site id**. The generated code passes site ids
//! to the runtime's checked operations (`irrt_add_i64(a, b, site)`),
//! and when a check fails the runtime maps the id back to a span,
//! builds an `ir_diag::Diagnostic`, and renders it with the embedded
//! source — the same renderer `ir run` uses. A compiled binary
//! therefore reports panics byte-identically to the interpreter
//! (enforced by the differential suite).
//!
//! Layout (static, in .rodata via the object file):
//!
//! - `IRR_SRC`: the whole program source, NUL-terminated
//! - `IRR_SITES`: packed (file:u32, lo:u32, hi:u32) triples; index ==
//!   site id
//!
//! The codegen crate generates these symbols; `sites::source_map()`
//! assembles a `SourceMap` from them at panic time (cheap: one file).

use ir_span::{FileId, SourceMap, Span};

extern "C" {
    pub static IRR_SRC: u8;
    pub static IRR_SITES: u8;
    /// Number of packed site triples (u32 each of file/lo/hi).
    pub static IRR_N_SITES: usize;
}

/// Read the embedded source text.
pub fn source() -> &'static str {
    unsafe {
        let mut len = 0usize;
        while *(&IRR_SRC as *const u8).add(len) != 0 {
            len += 1;
        }
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(&IRR_SRC as *const u8, len))
    }
}

/// Number of sites in the table.
pub fn n_sites() -> usize {
    unsafe { IRR_N_SITES }
}

/// The span for a site id.
pub fn span_of(site: u32) -> Span {
    let i = site as usize;
    if i >= n_sites() {
        return Span::dummy();
    }
    unsafe {
        let base = &IRR_SITES as *const u8 as *const u32;
        let file = *base.add(i * 3);
        let lo = *base.add(i * 3 + 1) as usize;
        let hi = *base.add(i * 3 + 2) as usize;
        Span::new(FileId(file), lo, hi)
    }
}

/// Assemble the one-file SourceMap (file name "main.ir" — the compiler
/// passes the real name via IRR_NAME when it differs).
pub fn source_map() -> SourceMap {
    let mut sm = SourceMap::new();
    sm.load("main.ir", source());
    sm
}
