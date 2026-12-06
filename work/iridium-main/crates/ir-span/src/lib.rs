//! Iridium source map: file ids, byte spans, and line/column mapping.
//!
//! Every stage of the compiler names a location as a [`Span`] (a byte
//! range in a [`FileId`]); rendering to line:column happens only in
//! the diagnostics renderer, never before. This is the leaf crate: it
//! depends on nothing.
//!
//! Byte offsets are `usize` into the file's UTF-8 source. Spans are
//! half-open `[lo, hi)`. `Span::DUMMY` is used for spans that have no
//! source (e.g. synthetic nodes from desugaring).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

/// Index of a source file in the [`SourceMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub u32);

/// Identity of a syntax node: `(file, lo, hi)`. The analyzer and the
/// tiers key per-node tables (resolutions, inferred types, call
/// sites) by this. The file id is part of the key: two nodes in
/// different files can share `(lo, hi)` — before modules this could
/// not happen within one compilation unit, but a chunk with inlined
/// modules merges nodes from many files, and same-range spans from
/// different files cross-wired those tables.
pub type SpanKey = (u32, usize, usize);

static NEXT_FILE: AtomicU32 = AtomicU32::new(0);

impl FileId {
    /// Allocate a fresh file id (monotonic across the process).
    pub fn next() -> FileId {
        FileId(NEXT_FILE.fetch_add(1, Ordering::Relaxed))
    }
}

/// A half-open byte range `[lo, hi)` in some file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub file: FileId,
    pub lo: usize,
    pub hi: usize,
}

impl Span {
    pub fn new(file: FileId, lo: usize, hi: usize) -> Span {
        Span { file, lo, hi }
    }

    /// A span for synthetic nodes (desugaring output, builtins).
    pub fn dummy() -> Span {
        Span {
            file: FileId(u32::MAX),
            lo: 0,
            hi: 0,
        }
    }

    pub fn is_dummy(&self) -> bool {
        self.file.0 == u32::MAX
    }

    /// This node's [`SpanKey`] — its identity in the analyzer's and
    /// the tiers' per-node tables.
    pub fn key(&self) -> SpanKey {
        (self.file.0, self.lo, self.hi)
    }

    /// Smallest span covering both `self` and `other`.
    pub fn to(&self, other: Span) -> Span {
        debug_assert_eq!(self.file, other.file, "span join across files");
        Span {
            file: self.file,
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
        }
    }
}

/// One loaded source file: name, bytes, and a line-start index built
/// at load time so line/col lookups are a binary search.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub name: String,
    pub src: String,
    /// Byte offset of the start of each line (line 1 is offset 0).
    line_starts: Vec<usize>,
}

impl SourceFile {
    pub fn new(name: impl Into<String>, src: impl Into<String>) -> SourceFile {
        let src = src.into();
        let mut line_starts = vec![0usize];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        SourceFile {
            name: name.into(),
            src,
            line_starts,
        }
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// 1-based line and column for a byte offset. Column counts
    /// Unicode scalar values, not bytes (matches what editors show
    /// for UTF-8 text). Offsets past the end clamp to the last line.
    /// Offsets that fall INSIDE a multi-byte character count the
    /// character containing the byte — the lexer's recovery spans for
    /// a non-ASCII character in an unexpected position are one byte
    /// wide and can point mid-character, and slicing at such an
    /// offset would panic (found by the Stage 2 differential: `ir
    /// check` ICEd rendering `local café = 1`). compiler/span.ir's
    /// line_col has always walked code points for exactly this
    /// reason; this is the same walk.
    pub fn line_col(&self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.src.len());
        let line_idx = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let line_start = self.line_starts[line_idx];
        let mut col = 1;
        let mut pos = line_start;
        for c in self.src[line_start..].chars() {
            if pos >= offset {
                break;
            }
            pos += c.len_utf8();
            col += 1;
        }
        (line_idx + 1, col)
    }

    /// The full text of a 1-based line, without the trailing newline.
    pub fn line_text(&self, line: usize) -> &str {
        if line == 0 || line > self.line_starts.len() {
            return "";
        }
        let start = self.line_starts[line - 1];
        let end = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.src.len());
        self.src[start..end].trim_end_matches(['\n', '\r'])
    }
}

/// The set of files in one compilation.
#[derive(Debug, Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
    ids: HashMap<String, FileId>,
    by_id: HashMap<FileId, usize>,
}

impl SourceMap {
    pub fn new() -> SourceMap {
        SourceMap::default()
    }

    /// Load a file (deduplicating by name).
    pub fn load(&mut self, name: impl Into<String>, src: impl Into<String>) -> FileId {
        let name = name.into();
        if let Some(id) = self.ids.get(&name) {
            return *id;
        }
        let id = FileId::next();
        let index = self.files.len();
        self.files.push(SourceFile::new(name.clone(), src));
        self.ids.insert(name, id);
        self.by_id.insert(id, index);
        id
    }

    pub fn get(&self, id: FileId) -> Option<&SourceFile> {
        self.by_id.get(&id).map(|&i| &self.files[i])
    }

    pub fn name(&self, id: FileId) -> &str {
        self.get(id).map(|f| f.name.as_str()).unwrap_or("<unknown>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> (SourceMap, FileId) {
        let mut sm = SourceMap::new();
        let id = sm.load(
            "main.ir",
            "local x = 1\nlocal y = 2\nprint(x + y)\n",
        );
        (sm, id)
    }

    #[test]
    fn line_col_basics() {
        let (sm, id) = file();
        let f = sm.get(id).unwrap();
        assert_eq!(f.line_col(0), (1, 1)); // 'l' of local
        assert_eq!(f.line_col(1), (1, 2));
        assert_eq!(f.line_col(12), (2, 1)); // start of line 2
        assert_eq!(f.line_col(24), (3, 1)); // start of line 3
        assert_eq!(f.line_count(), 4); // trailing newline => 4 line starts
    }

    #[test]
    fn line_col_multibyte() {
        let mut sm = SourceMap::new();
        let id = sm.load("u.ir", "local s = \"héllo\"\n");
        let f = sm.get(id).unwrap();
        let line = f.line_text(1);
        assert_eq!(line, "local s = \"héllo\"");
        // first `l` of `local` (byte 0 => col 1)
        let idx = line.find('l').unwrap();
        assert_eq!(f.line_col(idx), (1, 1));
        // `l` of `llo` inside the string: byte 14 (é is two bytes),
        // and the 14th character => column 14
        let idx2 = line.find("llo").unwrap();
        assert_eq!(idx2, 14);
        assert_eq!(f.line_col(idx2), (1, 14));
    }

    #[test]
    fn span_join() {
        let (_, id) = file();
        let a = Span::new(id, 2, 5);
        let b = Span::new(id, 10, 20);
        assert_eq!(a.to(b), Span::new(id, 2, 20));
        assert_eq!(b.to(a), Span::new(id, 2, 20));
    }

    #[test]
    fn line_text_bounds() {
        let (sm, id) = file();
        let f = sm.get(id).unwrap();
        assert_eq!(f.line_text(1), "local x = 1");
        assert_eq!(f.line_text(3), "print(x + y)");
        assert_eq!(f.line_text(0), "");
        assert_eq!(f.line_text(99), "");
    }

    #[test]
    fn reload_same_name_dedups() {
        let mut sm = SourceMap::new();
        let a = sm.load("a.ir", "x");
        let b = sm.load("a.ir", "x");
        assert_eq!(a, b);
    }
}
