//! Minimal self-contained ELF64 x86-64 linker for `ir build`.
//!
//! The Cranelift backend emits a relocatable object (`prog.o`) and
//! the native runtime is embedded in the `ir` binary as a static
//! archive (`libir_rt.a`, materialized next to the output by
//! `link`). Historically the final link was delegated to the system
//! `cc` driver. This module performs that link itself: it pulls the
//! needed archive members, lays out the sections, resolves the
//! relocations, synthesizes the `_start` entry code together with
//! the dynamic-linking tables (`.dynsym`, hash, version needs,
//! PLT/GOT, dynamic relocations) for libc/libm/libgcc_s, and writes
//! a complete `ET_EXEC` executable. No external tool (`cc`, `ld`,
//! Python, ...) is invoked.
//!
//! Scope of v1, deliberately: ELF64 LSB x86-64 relocatable inputs
//! and GNU-style archives, dynamic (not static) linking against the
//! system C library, and the relocation set the Cranelift/Rust
//! objects actually contain. Anything outside that scope returns
//! `Err`, and the caller (`object::link`) falls back to the system
//! compiler driver, so unsupported inputs keep working exactly as
//! before.

use std::collections::HashMap;
use std::path::Path;

const SHT_PROGBITS: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_RELA: u32 = 4;
const SHT_NOBITS: u32 = 8;
const SHT_REL: u32 = 9;
const SHT_DYNSYM: u32 = 11;
const SHF_WRITE: u64 = 1;
const SHF_ALLOC: u64 = 2;
const SHF_EXECINSTR: u64 = 4;
const SHF_TLS: u64 = 0x400;
const SHF_EXCLUDE: u64 = 0x8000_0000;
const STB_LOCAL: u8 = 0;
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;
const STT_OBJECT: u8 = 1;
const STT_SECTION: u8 = 3;
const SHN_UNDEF: u16 = 0;
const SHN_ABS: u16 = 0xfff1;
const SHN_COMMON: u16 = 0xfff2;

const R_NONE: u32 = 0;
const R_64: u32 = 1;
const R_PC32: u32 = 2;
const R_GOT32: u32 = 3;
const R_PLT32: u32 = 4;
const R_GOTPCREL: u32 = 9;
const R_32: u32 = 10;
const R_32S: u32 = 11;
const R_TLSGD: u32 = 19;
const R_TLSLD: u32 = 20;
const R_DTPOFF32: u32 = 21;
const R_PC64: u32 = 24;
const R_SIZE32: u32 = 32;
const R_SIZE64: u32 = 33;
const R_GOTPCRELX: u32 = 41;
const R_REX_GOTPCRELX: u32 = 42;

const D_COPY: u32 = 5;
const D_GLOB_DAT: u32 = 6;
const D_JUMP_SLOT: u32 = 7;
const D_DTPMOD64: u32 = 16;
const D_DTPOFF64: u32 = 17;

const BASE: u64 = 0x40_0000;
const PAGE: u64 = 0x1000;

fn rd_u16(b: &[u8], o: usize) -> Result<u16, String> {
    let s = b.get(o..o + 2).ok_or_else(|| "truncated ELF".to_string())?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}
fn rd_u32(b: &[u8], o: usize) -> Result<u32, String> {
    let s = b.get(o..o + 4).ok_or_else(|| "truncated ELF".to_string())?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn rd_u64(b: &[u8], o: usize) -> Result<u64, String> {
    let s = b.get(o..o + 8).ok_or_else(|| "truncated ELF".to_string())?;
    Ok(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}
fn align_up(v: u64, a: u64) -> u64 {
    if a <= 1 {
        v
    } else {
        (v + a - 1) / a * a
    }
}
fn cstr(tab: &[u8], off: u32) -> String {
    let start = off as usize;
    if start >= tab.len() {
        return String::new();
    }
    let mut end = start;
    while end < tab.len() && tab[end] != 0 {
        end += 1;
    }
    String::from_utf8_lossy(&tab[start..end]).into_owned()
}
fn elf_hash(name: &str) -> u32 {
    let mut h: u32 = 0;
    for &c in name.as_bytes() {
        h = (h << 4).wrapping_add(c as u32);
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

#[derive(Clone, Default)]
struct Section {
    name: String,
    ty: u32,
    flags: u64,
    offset: u64,
    size: u64,
    link: u32,
    info: u32,
    align: u64,
    entsize: u64,
}
#[derive(Clone, Default)]
struct Symbol {
    name: String,
    info: u8,
    shndx: u16,
    value: u64,
    size: u64,
}
impl Symbol {
    fn bind(&self) -> u8 {
        self.info >> 4
    }
    fn ty(&self) -> u8 {
        self.info & 0xf
    }
}
#[derive(Clone)]
struct Reloc {
    sec: usize,
    offset: u64,
    ty: u32,
    sym: usize,
    addend: i64,
}
#[derive(Default)]
struct Obj {
    data: Vec<u8>,
    secs: Vec<Section>,
    syms: Vec<Symbol>,
    relocs: Vec<Reloc>,
}

fn parse_sections(data: &[u8]) -> Result<Vec<Section>, String> {
    if data.len() < 64 || &data[0..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
        return Err("not an ELF64 LSB object".to_string());
    }
    let shoff = rd_u64(data, 0x28)? as usize;
    let shentsize = rd_u16(data, 0x3a)? as usize;
    let mut shnum = rd_u16(data, 0x3c)? as usize;
    let mut shstrndx = rd_u16(data, 0x3e)? as usize;
    if shoff == 0 || shentsize == 0 {
        return Err("object has no section headers".to_string());
    }
    let raw = |i: usize, data: &[u8]| -> Result<Section, String> {
        let o = shoff + i * shentsize;
        Ok(Section {
            ty: rd_u32(data, o + 4)?,
            flags: rd_u64(data, o + 8)?,
            offset: rd_u64(data, o + 24)?,
            size: rd_u64(data, o + 32)?,
            link: rd_u32(data, o + 40)?,
            info: rd_u32(data, o + 44)?,
            align: rd_u64(data, o + 48)?,
            entsize: rd_u64(data, o + 56)?,
            ..Default::default()
        })
    };
    if shnum == 0 {
        shnum = raw(0, data)?.size as usize;
    }
    let mut secs = Vec::with_capacity(shnum);
    for i in 0..shnum {
        secs.push(raw(i, data)?);
    }
    if shstrndx == 0xffff && !secs.is_empty() {
        shstrndx = secs[0].link as usize;
    }
    let mut names = vec![String::new(); shnum];
    if shstrndx < shnum {
        let st = &secs[shstrndx];
        let tab = data
            .get(st.offset as usize..(st.offset + st.size) as usize)
            .ok_or("bad shstrtab")?;
        for i in 0..shnum {
            names[i] = cstr(tab, rd_u32(data, shoff + i * shentsize)?);
        }
    }
    for i in 0..shnum {
        secs[i].name = std::mem::take(&mut names[i]);
    }
    Ok(secs)
}

fn parse_symtab(data: &[u8], secs: &[Section], want_ty: u32) -> Result<Vec<Symbol>, String> {
    let mut syms = Vec::new();
    for sec in secs {
        if sec.ty != want_ty {
            continue;
        }
        let strsec = secs.get(sec.link as usize).ok_or("symtab strtab link out of range")?;
        let tab = data
            .get(strsec.offset as usize..(strsec.offset + strsec.size) as usize)
            .ok_or("bad strtab")?;
        let entsize = if sec.entsize == 0 { 24 } else { sec.entsize } as usize;
        let count = (sec.size as usize) / entsize;
        for i in 0..count {
            let o = sec.offset as usize + i * entsize;
            syms.push(Symbol {
                name: cstr(tab, rd_u32(data, o)?),
                info: *data.get(o + 4).ok_or("truncated symtab")?,
                shndx: rd_u16(data, o + 6)?,
                value: rd_u64(data, o + 8)?,
                size: rd_u64(data, o + 16)?,
            });
        }
        break;
    }
    Ok(syms)
}

fn parse_obj(data: Vec<u8>) -> Result<Obj, String> {
    let etype = rd_u16(&data, 16)?;
    if etype != 1 {
        return Err(format!("expected ET_REL object, got type {etype}"));
    }
    let machine = rd_u16(&data, 18)?;
    if machine != 62 {
        return Err(format!("expected x86-64 object, got machine {machine}"));
    }
    let secs = parse_sections(&data)?;
    let syms = parse_symtab(&data, &secs, SHT_SYMTAB)?;
    let mut relocs = Vec::new();
    for sec in &secs {
        if sec.ty == SHT_REL {
            return Err("SHT_REL relocations unsupported".to_string());
        }
        if sec.ty != SHT_RELA {
            continue;
        }
        let entsize = if sec.entsize == 0 { 24 } else { sec.entsize } as usize;
        let count = (sec.size as usize) / entsize;
        for i in 0..count {
            let o = sec.offset as usize + i * entsize;
            let info = rd_u64(&data, o + 8)?;
            relocs.push(Reloc {
                sec: sec.info as usize,
                offset: rd_u64(&data, o)?,
                ty: (info & 0xffff_ffff) as u32,
                sym: (info >> 32) as usize,
                addend: rd_u64(&data, o + 16)? as i64,
            });
        }
    }
    Ok(Obj { data, secs, syms, relocs })
}

fn parse_archive(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if data.len() < 8 || &data[0..8] != b"!<arch>\n" {
        return Err("not an ar archive".to_string());
    }
    let mut members = Vec::new();
    let mut longnames: Vec<u8> = Vec::new();
    let mut off = 8usize;
    while off + 60 <= data.len() {
        let hdr = &data[off..off + 60];
        if &hdr[58..60] != b"`\n" {
            return Err("bad archive member header".to_string());
        }
        let size_str = String::from_utf8_lossy(&hdr[48..58]);
        let size: usize = size_str.trim().parse().map_err(|_| "bad archive member size".to_string())?;
        let body_start = off + 60;
        let body_end = body_start + size;
        if body_end > data.len() {
            return Err("truncated archive member".to_string());
        }
        let raw_name = String::from_utf8_lossy(&hdr[0..16]).into_owned();
        let name_field = raw_name.trim_end().to_string();
        let (name, body): (String, &[u8]) = if name_field == "/" || name_field == "//" {
            if name_field == "//" {
                longnames = data[body_start..body_end].to_vec();
            }
            (String::new(), &data[body_start..body_end])
        } else if let Some(rest) = name_field.strip_prefix('/') {
            if let Ok(idx) = rest.parse::<usize>() {
                let start = idx;
                let mut end = start;
                while end < longnames.len() && longnames[end] != b'/' && longnames[end] != b'\n' {
                    end += 1;
                }
                (
                    String::from_utf8_lossy(&longnames[start..end]).into_owned(),
                    &data[body_start..body_end],
                )
            } else {
                (name_field.clone(), &data[body_start..body_end])
            }
        } else if let Some(rest) = name_field.strip_prefix("#1/") {
            let nlen: usize = rest.trim().parse().map_err(|_| "bad BSD long name".to_string())?;
            (
                String::from_utf8_lossy(&data[body_start..body_start + nlen]).into_owned(),
                &data[body_start + nlen..body_end],
            )
        } else {
            (
                name_field.trim_end_matches('/').to_string(),
                &data[body_start..body_end],
            )
        };
        if !name.is_empty() {
            members.push((name, body.to_vec()));
        }
        off = body_end + (size % 2);
    }
    Ok(members)
}

#[derive(Clone)]
struct ExtSym {
    ty: u8,
    size: u64,
    vername: Option<String>,
}
struct DynLib {
    soname: String,
    by_name: HashMap<String, ExtSym>,
}

fn parse_dynlib(path: &Path) -> Result<DynLib, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let secs = parse_sections(&data)?;
    let syms = parse_symtab(&data, &secs, SHT_DYNSYM)?;
    let mut verdef: HashMap<u16, String> = HashMap::new();
    for sec in &secs {
        if sec.ty != 0x6fff_fffd {
            continue;
        }
        let strsec = secs.get(sec.link as usize).ok_or("verdef strtab link out of range")?;
        let tab = data
            .get(strsec.offset as usize..(strsec.offset + strsec.size) as usize)
            .ok_or("bad verdef strtab")?;
        let mut o = sec.offset as usize;
        let end = o + sec.size as usize;
        while o + 20 <= end {
            let ndx = rd_u16(&data, o + 4)?;
            let aux = rd_u32(&data, o + 12)? as usize;
            let next = rd_u32(&data, o + 16)? as usize;
            if aux > 0 {
                let name_off = rd_u32(&data, o + aux)?;
                verdef.insert(ndx & 0x7fff, cstr(tab, name_off));
            }
            if next == 0 {
                break;
            }
            o += next;
        }
    }
    let dynsec_idx = secs.iter().position(|s| s.ty == SHT_DYNSYM).unwrap_or(0);
    let mut versym: Vec<u16> = Vec::new();
    for sec in &secs {
        // The versym section's sh_link (not sh_info) is the dynsym index.
        if sec.ty == 0x6fff_ffff && sec.link as usize == dynsec_idx {
            let count = (sec.size as usize) / 2;
            for i in 0..count {
                versym.push(rd_u16(&data, sec.offset as usize + i * 2)?);
            }
        }
    }
    let mut by_name: HashMap<String, ExtSym> = HashMap::new();
    for (i, s) in syms.iter().enumerate() {
        if s.name.is_empty() {
            continue;
        }
        let vs = versym.get(i).copied().unwrap_or(0);
        let vername = if vs >= 2 { verdef.get(&(vs & 0x7fff)).cloned() } else { None };
        let cand = ExtSym { ty: s.ty(), size: s.size, vername };
        match by_name.get(&s.name) {
            None => {
                by_name.insert(s.name.clone(), cand);
            }
            Some(old) => {
                if old.vername.is_none() && cand.vername.is_some() {
                    by_name.insert(s.name.clone(), cand);
                }
            }
        }
    }
    let soname = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(DynLib { soname, by_name })
}

fn find_file(dirs: &[&str], name: &str) -> Option<std::path::PathBuf> {
    for d in dirs {
        let p = Path::new(d).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[derive(Clone, Debug)]
enum DynSpec {
    Ext(String),
    TlsGlobal(String),
    TlsLocal(usize, usize),
}
#[derive(Clone, Debug)]
enum GotKind {
    Global(String),
    Local(usize, usize),
    Common(String),
    Synthetic(String),
    External(String),
    Copy(String),
    WeakZero,
    Abs(u64),
    TlsLd,
    TlsLdSecond,
    GdPair(u32),
    GdPairSecond,
}
#[derive(Clone, Debug)]
enum Class {
    Defined(usize, usize),
    LocalDef(usize, usize),
    Common(String),
    Synthetic(String),
    External(String),
    WeakZero,
    Abs(u64),
}

const SYNTHETICS: &[&str] = &[
    "__dso_handle",
    "_GLOBAL_OFFSET_TABLE_",
    "__data_start",
    "__bss_start",
    "_edata",
    "__data_end",
    "_end",
];

struct Linker {
    objs: Vec<Obj>,
    global_defs: HashMap<String, (usize, usize)>,
    commons: HashMap<String, (u64, u64)>,
    common_addr: HashMap<String, u64>,
    sec_addr: HashMap<(usize, usize), u64>,
    libs: Vec<DynLib>,
    dyn_specs: Vec<DynSpec>,
    ext_dyn: HashMap<String, u32>,
    ext_info: HashMap<String, (usize, ExtSym)>,
    tls_dyn: HashMap<String, u32>,
    got_map: HashMap<String, usize>,
    got_kinds: Vec<GotKind>,
    plt_map: HashMap<String, usize>,
    plt_names: Vec<String>,
    copy_map: HashMap<String, (u64, u64)>,
    copy_addr: HashMap<String, u64>,
    tlsld_slot: Option<usize>,
    tls_base: u64,
    gotplt_base: u64,
    got_base: u64,
    dynamic_addr: u64,
    plt_base: u64,
    start_addr: u64,
    dso_handle_addr: u64,
    data_start: u64,
    bss_start: u64,
    data_end: u64,
    end_addr: u64,
}

impl Linker {
    fn ext_lookup(&self, name: &str) -> Option<(usize, ExtSym)> {
        for (i, lib) in self.libs.iter().enumerate() {
            if let Some(s) = lib.by_name.get(name) {
                return Some((i, s.clone()));
            }
        }
        None
    }
    fn is_copy_candidate(&self, name: &str) -> bool {
        match self.ext_lookup(name) {
            Some((_, s)) => s.ty == STT_OBJECT && s.size > 0,
            None => false,
        }
    }
    fn get_or_create_ext(&mut self, name: &str) -> Result<u32, String> {
        if let Some(i) = self.ext_dyn.get(name) {
            return Ok(*i);
        }
        let info = self
            .ext_lookup(name)
            .ok_or_else(|| format!("undefined symbol `{name}` not found in libc/libm/libgcc_s"))?;
        let idx = (self.dyn_specs.len() + 1) as u32;
        self.ext_info.insert(name.to_string(), info);
        self.ext_dyn.insert(name.to_string(), idx);
        self.dyn_specs.push(DynSpec::Ext(name.to_string()));
        Ok(idx)
    }
    fn plt_alloc(&mut self, name: &str) -> usize {
        if let Some(i) = self.plt_map.get(name) {
            return *i;
        }
        let i = self.plt_names.len();
        self.plt_map.insert(name.to_string(), i);
        self.plt_names.push(name.to_string());
        i
    }
    fn register_copy(&mut self, name: &str) {
        if self.copy_map.contains_key(name) {
            return;
        }
        if let Some((_, s)) = self.ext_lookup(name) {
            let align = if s.size > 16 { 32 } else { 8 };
            self.copy_map.insert(name.to_string(), (s.size, align));
        }
    }
    fn resolve_class(&self, obj: usize, symidx: usize) -> Result<Class, String> {
        let sym = self
            .objs
            .get(obj)
            .and_then(|o| o.syms.get(symidx))
            .ok_or("symbol index out of range")?
            .clone();
        let name = sym.name.clone();
        if sym.bind() == STB_LOCAL {
            return Ok(Class::LocalDef(obj, symidx));
        }
        if !name.is_empty() {
            if let Some(def) = self.global_defs.get(&name) {
                return Ok(Class::Defined(def.0, def.1));
            }
            if self.commons.contains_key(&name) {
                return Ok(Class::Common(name));
            }
            if SYNTHETICS.contains(&name.as_str()) {
                return Ok(Class::Synthetic(name));
            }
        }
        if sym.shndx == SHN_UNDEF {
            if sym.bind() == STB_WEAK && self.ext_lookup(&name).is_none() {
                return Ok(Class::WeakZero);
            }
            return Ok(Class::External(name));
        }
        if sym.shndx == SHN_ABS {
            return Ok(Class::Abs(sym.value));
        }
        Ok(Class::Defined(obj, symidx))
    }
    fn synthetic_addr(&self, name: &str) -> u64 {
        match name {
            "__dso_handle" => self.dso_handle_addr,
            "_GLOBAL_OFFSET_TABLE_" => self.gotplt_base,
            "__data_start" => self.data_start,
            "__bss_start" => self.bss_start,
            "_edata" | "__data_end" => self.data_end,
            "_end" => self.end_addr,
            _ => 0,
        }
    }
    fn addr_of(&self, class: &Class) -> Result<u64, String> {
        match class {
            Class::Defined(o, s) | Class::LocalDef(o, s) => {
                let sym = &self.objs[*o].syms[*s];
                if sym.shndx == SHN_ABS {
                    Ok(sym.value)
                } else {
                    let base = self
                        .sec_addr
                        .get(&(*o, sym.shndx as usize))
                        .copied()
                        .ok_or("defined symbol in unplaced section")?;
                    Ok(base + sym.value)
                }
            }
            Class::Common(n) => self
                .common_addr
                .get(n)
                .copied()
                .ok_or_else(|| format!("common `{n}` has no address")),
            Class::Synthetic(n) => Ok(self.synthetic_addr(n)),
            Class::Abs(v) => Ok(*v),
            Class::WeakZero => Ok(0),
            Class::External(n) => {
                if let Some(a) = self.copy_addr.get(n) {
                    Ok(*a)
                } else {
                    Err(format!("external `{n}` has no static address"))
                }
            }
        }
    }
    fn got_key_kind(&self, obj: usize, symidx: usize, class: &Class) -> (String, GotKind) {
        match class {
            Class::LocalDef(o, s) => (format!("L:{o}:{s}"), GotKind::Local(*o, *s)),
            Class::Defined(o, s) => {
                let n = self.objs[*o].syms[*s].name.clone();
                (format!("G:{n}"), GotKind::Global(n))
            }
            Class::Common(n) => (format!("C:{n}"), GotKind::Common(n.clone())),
            Class::Synthetic(n) => (format!("S:{n}"), GotKind::Synthetic(n.clone())),
            Class::External(n) => {
                if self.copy_map.contains_key(n) {
                    (format!("X:{n}"), GotKind::Copy(n.clone()))
                } else {
                    (format!("E:{n}"), GotKind::External(n.clone()))
                }
            }
            Class::WeakZero => (
                format!("W:{}:{}", self.objs[obj].syms[symidx].name, obj),
                GotKind::WeakZero,
            ),
            Class::Abs(v) => (format!("A:{obj}:{symidx}"), GotKind::Abs(*v)),
        }
    }
    fn got_alloc(&mut self, obj: usize, symidx: usize, class: &Class) -> usize {
        let (key, kind) = self.got_key_kind(obj, symidx, class);
        if let Some(i) = self.got_map.get(&key) {
            return *i;
        }
        let i = self.got_kinds.len();
        self.got_map.insert(key, i);
        self.got_kinds.push(kind);
        i
    }
    fn tls_dyn_alloc(&mut self, class: &Class) -> Result<u32, String> {
        match class {
            Class::External(n) => self.get_or_create_ext(n),
            Class::Defined(o, s) => {
                let n = self.objs[*o].syms[*s].name.clone();
                let key = format!("G:{n}");
                if let Some(i) = self.tls_dyn.get(&key) {
                    return Ok(*i);
                }
                let idx = (self.dyn_specs.len() + 1) as u32;
                self.tls_dyn.insert(key, idx);
                self.dyn_specs.push(DynSpec::TlsGlobal(n));
                Ok(idx)
            }
            Class::LocalDef(o, s) => {
                let key = format!("L:{o}:{s}");
                if let Some(i) = self.tls_dyn.get(&key) {
                    return Ok(*i);
                }
                let idx = (self.dyn_specs.len() + 1) as u32;
                self.tls_dyn.insert(key, idx);
                self.dyn_specs.push(DynSpec::TlsLocal(*o, *s));
                Ok(idx)
            }
            Class::Common(n) => {
                let key = format!("C:{n}");
                if let Some(i) = self.tls_dyn.get(&key) {
                    return Ok(*i);
                }
                let idx = (self.dyn_specs.len() + 1) as u32;
                self.tls_dyn.insert(key, idx);
                self.dyn_specs.push(DynSpec::TlsGlobal(n.clone()));
                Ok(idx)
            }
            _ => Err("TLSGD against unsupported symbol class".to_string()),
        }
    }
    fn scan_relocs(&mut self, obj_idx: usize) -> Result<(), String> {
        let relocs = self.objs[obj_idx].relocs.clone();
        for r in &relocs {
            let class = self.resolve_class(obj_idx, r.sym)?;
            match r.ty {
                R_PLT32 | R_PC32 | R_PC64 => {
                    if let Class::External(n) = &class {
                        let n = n.clone();
                        if self.is_copy_candidate(&n) && r.ty != R_PLT32 {
                            self.register_copy(&n);
                            self.get_or_create_ext(&n)?;
                        } else {
                            self.plt_alloc(&n);
                            self.get_or_create_ext(&n)?;
                        }
                    }
                }
                R_64 | R_32 | R_32S => {
                    if let Class::External(n) = &class {
                        let n = n.clone();
                        if self.is_copy_candidate(&n) {
                            self.register_copy(&n);
                            self.get_or_create_ext(&n)?;
                        } else {
                            self.plt_alloc(&n);
                            self.get_or_create_ext(&n)?;
                        }
                    }
                }
                R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX | R_GOT32 => {
                    if let Class::External(n) = &class {
                        let n = n.clone();
                        // GOT references always go through a GLOB_DAT
                        // slot to the real symbol (e.g. __libc_argv,
                        // updated by __libc_start_main at runtime);
                        // a copy would snapshot the load-time value.
                        // Copy relocations are only for absolute
                        // relocations against external objects.
                        self.get_or_create_ext(&n)?;
                    }
                    self.got_alloc(obj_idx, r.sym, &class);
                }
                R_TLSGD => {
                    let dynidx = self.tls_dyn_alloc(&class)?;
                    let key = format!("GD:{dynidx}");
                    if !self.got_map.contains_key(&key) {
                        let i = self.got_kinds.len();
                        self.got_map.insert(key, i);
                        self.got_kinds.push(GotKind::GdPair(dynidx));
                        self.got_kinds.push(GotKind::GdPairSecond);
                    }
                }
                R_TLSLD => {
                    if self.tlsld_slot.is_none() {
                        let i = self.got_kinds.len();
                        self.got_kinds.push(GotKind::TlsLd);
                        // __tls_get_addr also reads ti_offset from the
                        // following word; reserve it (zero) so the
                        // returned pointer is the module base.
                        self.got_kinds.push(GotKind::TlsLdSecond);
                        self.tlsld_slot = Some(i);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn symbol_size(lk: &Linker, class: &Class) -> u64 {
    match class {
        Class::External(n) => lk.ext_info.get(n).map(|(_, s)| s.size).unwrap_or(0),
        Class::Common(n) => lk.commons.get(n).map(|(s, _)| *s).unwrap_or(0),
        Class::Defined(o, s) | Class::LocalDef(o, s) => {
            let sym = &lk.objs[*o].syms[*s];
            if sym.ty() == STT_SECTION {
                lk.objs[*o].secs[sym.shndx as usize].size
            } else {
                sym.size
            }
        }
        Class::WeakZero | Class::Abs(_) => 0,
        Class::Synthetic(_) => 8,
    }
}

pub fn link_elf(prog_o: &Path, rt_a: &Path, exe_path: &Path) -> Result<(), String> {
    let prog_data = std::fs::read(prog_o).map_err(|e| format!("cannot read {}: {e}", prog_o.display()))?;
    let prog = parse_obj(prog_data)?;
    let ar_data = std::fs::read(rt_a).map_err(|e| format!("cannot read {}: {e}", rt_a.display()))?;
    let members = parse_archive(&ar_data)?;
    let mut member_objs: Vec<Obj> = Vec::with_capacity(members.len());
    for (mname, bytes) in &members {
        match parse_obj(bytes.clone()) {
            Ok(o) => member_objs.push(o),
            Err(e) => return Err(format!("archive member {mname}: {e}")),
        }
    }
    let mut index: HashMap<String, usize> = HashMap::new();
    for (mi, o) in member_objs.iter().enumerate() {
        for s in &o.syms {
            if s.bind() != STB_LOCAL && s.shndx != SHN_UNDEF && !s.name.is_empty() {
                index.entry(s.name.clone()).or_insert(mi);
            }
        }
    }
    let mut defined_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in &prog.syms {
        if s.bind() != STB_LOCAL && s.shndx != SHN_UNDEF && !s.name.is_empty() {
            defined_names.insert(s.name.clone());
        }
    }
    let mut pulled: Vec<bool> = vec![false; member_objs.len()];
    let mut queue: Vec<String> = prog
        .syms
        .iter()
        .filter(|s| s.bind() == STB_GLOBAL && s.shndx == SHN_UNDEF && !s.name.is_empty())
        .map(|s| s.name.clone())
        .collect();
    while let Some(sym) = queue.pop() {
        if defined_names.contains(&sym) {
            continue;
        }
        let Some(&mi) = index.get(&sym) else {
            continue;
        };
        if pulled[mi] {
            continue;
        }
        pulled[mi] = true;
        for s in &member_objs[mi].syms {
            if s.bind() != STB_LOCAL && s.shndx != SHN_UNDEF && !s.name.is_empty() {
                defined_names.insert(s.name.clone());
            }
            if s.bind() == STB_GLOBAL && s.shndx == SHN_UNDEF && !s.name.is_empty() {
                queue.push(s.name.clone());
            }
        }
    }
    let mut objs: Vec<Obj> = Vec::new();
    objs.push(prog);
    let mut pulled_order: Vec<usize> = (0..member_objs.len()).filter(|&i| pulled[i]).collect();
    pulled_order.sort_unstable();
    for mi in pulled_order {
        objs.push(std::mem::take(&mut member_objs[mi]));
    }

    let search_dirs = [
        "/usr/lib",
        "/usr/lib64",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/lib",
        "/lib64",
    ];
    let mut libs = Vec::new();
    for soname in ["libc.so.6", "libm.so.6", "libgcc_s.so.1"] {
        let path = find_file(&search_dirs, soname)
            .ok_or_else(|| format!("system library {soname} not found"))?;
        libs.push(parse_dynlib(&path)?);
    }

    let mut lk = Linker {
        objs,
        global_defs: HashMap::new(),
        commons: HashMap::new(),
        common_addr: HashMap::new(),
        sec_addr: HashMap::new(),
        libs,
        dyn_specs: Vec::new(),
        ext_dyn: HashMap::new(),
        ext_info: HashMap::new(),
        tls_dyn: HashMap::new(),
        got_map: HashMap::new(),
        got_kinds: Vec::new(),
        plt_map: HashMap::new(),
        plt_names: Vec::new(),
        copy_map: HashMap::new(),
        copy_addr: HashMap::new(),
        tlsld_slot: None,
        tls_base: 0,
        gotplt_base: 0,
        got_base: 0,
        dynamic_addr: 0,
        plt_base: 0,
        start_addr: 0,
        dso_handle_addr: 0,
        data_start: 0,
        bss_start: 0,
        data_end: 0,
        end_addr: 0,
    };

    let mut weak_defs: HashMap<String, (usize, usize)> = HashMap::new();
    for (oi, o) in lk.objs.iter().enumerate() {
        for (si, s) in o.syms.iter().enumerate() {
            if s.bind() == STB_LOCAL || s.name.is_empty() {
                continue;
            }
            if s.shndx == SHN_COMMON {
                let align = if s.value == 0 { 8 } else { s.value };
                lk.commons.entry(s.name.clone()).or_insert((s.size, align));
            } else if s.shndx != SHN_UNDEF {
                if s.bind() == STB_WEAK {
                    weak_defs.entry(s.name.clone()).or_insert((oi, si));
                } else {
                    lk.global_defs.insert(s.name.clone(), (oi, si));
                }
            }
        }
    }
    for (n, d) in weak_defs {
        lk.global_defs.entry(n).or_insert(d);
    }
    lk.commons.retain(|n, _| !lk.global_defs.contains_key(n));

    for oi in 0..lk.objs.len() {
        lk.scan_relocs(oi)?;
    }
    lk.plt_alloc("__libc_start_main");
    lk.get_or_create_ext("__libc_start_main")?;

    // Version assignment for external symbols.
    let mut ver_assign: HashMap<String, u16> = HashMap::new();
    let mut next_ver: u16 = 2;
    let specs_snapshot = lk.dyn_specs.clone();
    for spec in &specs_snapshot {
        if let DynSpec::Ext(n) = spec {
            if let Some((li, es)) = lk.ext_info.get(n).cloned() {
                if let Some(vn) = &es.vername {
                    let key = format!("{}\0{}", lk.libs[li].soname, vn);
                    if !ver_assign.contains_key(&key) {
                        ver_assign.insert(key, next_ver);
                        next_ver += 1;
                    }
                }
            }
        }
    }
    let mut versym: Vec<u16> = vec![0; lk.dyn_specs.len() + 1];
    for (i, spec) in lk.dyn_specs.iter().enumerate() {
        if let DynSpec::Ext(n) = spec {
            if let Some((li, es)) = lk.ext_info.get(n) {
                if let Some(vn) = &es.vername {
                    let key = format!("{}\0{}", lk.libs[*li].soname, vn);
                    versym[i + 1] = ver_assign.get(&key).copied().unwrap_or(0);
                }
            }
        }
    }
    let mut dynstr: Vec<u8> = vec![0];
    let mut dynstr_off: HashMap<String, u32> = HashMap::new();
    fn add_str(dynstr: &mut Vec<u8>, map: &mut HashMap<String, u32>, s: &str) -> u32 {
        if s.is_empty() {
            return 0;
        }
        if let Some(o) = map.get(s) {
            return *o;
        }
        let o = dynstr.len() as u32;
        dynstr.extend_from_slice(s.as_bytes());
        dynstr.push(0);
        map.insert(s.to_string(), o);
        o
    }
    let mut dyn_names: Vec<String> = vec![String::new()];
    for spec in &lk.dyn_specs {
        let n = match spec {
            DynSpec::Ext(n) => n.clone(),
            DynSpec::TlsGlobal(n) => n.clone(),
            DynSpec::TlsLocal(o, s) => lk.objs[*o].syms[*s].name.clone(),
        };
        add_str(&mut dynstr, &mut dynstr_off, &n);
        dyn_names.push(n);
    }
    let mut needed_libs: Vec<usize> = Vec::new();
    for (li, lib) in lk.libs.iter().enumerate() {
        let used = lk.dyn_specs.iter().any(|s| {
            matches!(s, DynSpec::Ext(n) if lk.ext_info.get(n).map(|(l, _)| *l) == Some(li))
        });
        if used {
            add_str(&mut dynstr, &mut dynstr_off, &lib.soname);
            needed_libs.push(li);
        }
    }
    // verneed bytes (version names join dynstr here, before layout).
    let mut verneed: Vec<u8> = Vec::new();
    let mut verneed_libs = 0usize;
    for &li in &needed_libs {
        let soname = lk.libs[li].soname.clone();
        let mut vers: Vec<(String, u16)> = Vec::new();
        for spec in &lk.dyn_specs {
            if let DynSpec::Ext(n) = spec {
                if let Some((l2, es)) = lk.ext_info.get(n) {
                    if *l2 == li {
                        if let Some(vn) = &es.vername {
                            let key = format!("{soname}\0{vn}");
                            let idx = ver_assign.get(&key).copied().unwrap_or(0);
                            if idx != 0 && !vers.iter().any(|(v, _)| v == vn) {
                                vers.push((vn.clone(), idx));
                            }
                        }
                    }
                }
            }
        }
        if vers.is_empty() {
            continue;
        }
        verneed_libs += 1;
        verneed.extend_from_slice(&1u16.to_le_bytes());
        verneed.extend_from_slice(&(vers.len() as u16).to_le_bytes());
        let file_off = dynstr_off.get(&soname).copied().unwrap_or(0);
        verneed.extend_from_slice(&file_off.to_le_bytes());
        verneed.extend_from_slice(&16u32.to_le_bytes());
        verneed.extend_from_slice(&0u32.to_le_bytes());
        for (vi, (vn, idx)) in vers.iter().enumerate() {
            let name_off = add_str(&mut dynstr, &mut dynstr_off, vn);
            verneed.extend_from_slice(&elf_hash(vn).to_le_bytes());
            verneed.extend_from_slice(&0u16.to_le_bytes());
            verneed.extend_from_slice(&idx.to_le_bytes());
            verneed.extend_from_slice(&name_off.to_le_bytes());
            let nxt = if vi + 1 < vers.len() { 16u32 } else { 0 };
            verneed.extend_from_slice(&nxt.to_le_bytes());
        }
    }
    {
        let mut starts: Vec<usize> = Vec::new();
        let mut p = 0usize;
        while p + 16 <= verneed.len() {
            starts.push(p);
            let cnt = u16::from_le_bytes([verneed[p + 2], verneed[p + 3]]) as usize;
            p += 16 + 16 * cnt;
        }
        for w in 0..starts.len() {
            let s = starts[w];
            let nxt: u32 = if w + 1 < starts.len() { (starts[w + 1] - s) as u32 } else { 0 };
            verneed[s + 12..s + 16].copy_from_slice(&nxt.to_le_bytes());
        }
    }
    let dynstr_size = dynstr.len();
    let dyn_count = lk.dyn_specs.len() + 1;
    let hash_buckets = dyn_count.next_power_of_two().max(1);
    // GD pairs against locally-defined TLS symbols are filled with
    // static values (module 1 + static offset, see the GOT fill
    // below); only pairs against external TLS symbols need dynamic
    // DTPMOD/DTPOFF relocations.
    let rela_dyn_count = lk.got_kinds.iter().filter(|k| matches!(k, GotKind::External(_))).count()
        + lk.got_kinds
            .iter()
            .filter(|k| match k {
                GotKind::GdPair(di) => matches!(lk.dyn_specs.get((*di as usize) - 1), Some(DynSpec::Ext(_))),
                _ => false,
            })
            .count()
            * 2
        + lk.copy_map.len();
    let rela_plt_count = lk.plt_names.len();
    let mut needed_offsets: Vec<u32> = Vec::new();
    for &li in &needed_libs {
        needed_offsets.push(dynstr_off.get(&lk.libs[li].soname).copied().unwrap_or(0));
    }

    // ---- grouping ----
    let mut g_tls_data: Vec<(usize, usize)> = Vec::new();
    let mut g_tls_bss: Vec<(usize, usize)> = Vec::new();
    let mut g_text: Vec<(usize, usize)> = Vec::new();
    let mut g_rodata: Vec<(usize, usize)> = Vec::new();
    let mut g_data: Vec<(usize, usize)> = Vec::new();
    let mut g_bss: Vec<(usize, usize)> = Vec::new();
    let mut g_preinit: Vec<(usize, usize)> = Vec::new();
    let mut g_init: Vec<(usize, usize)> = Vec::new();
    let mut g_fini: Vec<(usize, usize)> = Vec::new();
    for (oi, o) in lk.objs.iter().enumerate() {
        for (si, sec) in o.secs.iter().enumerate() {
            if sec.flags & SHF_ALLOC == 0 || sec.flags & SHF_EXCLUDE != 0 {
                continue;
            }
            // Constructor/destructor arrays (also the `.init_array.NNN`
            // priority-suffixed spellings compilers emit) get their own
            // groups so each array is contiguous for DT_*_ARRAY.
            let init_kind = sec.name.strip_prefix(".preinit_array")
                .map(|_| 0)
                .or_else(|| sec.name.strip_prefix(".init_array").map(|_| 1))
                .or_else(|| sec.name.strip_prefix(".fini_array").map(|_| 2));
            if let Some(kind) = init_kind {
                match kind {
                    0 => g_preinit.push((oi, si)),
                    1 => g_init.push((oi, si)),
                    _ => g_fini.push((oi, si)),
                }
            } else if sec.flags & SHF_TLS != 0 {
                if sec.ty == SHT_NOBITS {
                    g_tls_bss.push((oi, si));
                } else {
                    g_tls_data.push((oi, si));
                }
            } else if sec.flags & SHF_EXECINSTR != 0 {
                g_text.push((oi, si));
            } else if sec.flags & SHF_WRITE != 0 {
                if sec.ty == SHT_NOBITS {
                    g_bss.push((oi, si));
                } else {
                    g_data.push((oi, si));
                }
            } else {
                g_rodata.push((oi, si));
            }
        }
    }
    let has_tls = !g_tls_data.is_empty() || !g_tls_bss.is_empty();
    let phnum: u64 = 7 + if has_tls { 1 } else { 0 };

    fn place(lk: &mut Linker, cur: &mut u64, oi: usize, si: usize) {
        let align = lk.objs[oi].secs[si].align.max(1);
        let size = lk.objs[oi].secs[si].size;
        *cur = align_up(*cur, align);
        lk.sec_addr.insert((oi, si), *cur);
        *cur += size;
    }

    // ---- segment 0 (R): headers, interp, dyn tables, rela tables, rodata ----
    let mut cur: u64 = BASE + 64 + phnum * 56;
    cur = align_up(cur, 8);
    let interp_str = "/lib64/ld-linux-x86-64.so.2\0";
    let interp_addr = cur;
    cur += interp_str.len() as u64;
    cur = align_up(cur, 8);
    let dynsym_addr = cur;
    cur += (dyn_count as u64) * 24;
    cur = align_up(cur, 4);
    let hash_addr = cur;
    cur += 8 + ((hash_buckets + dyn_count) as u64) * 4;
    let dynstr_addr = cur;
    cur += dynstr_size as u64;
    // DT_VERSYM without DT_VERNEED makes the loader dereference a
    // null version table during lazy binding; only emit versym when
    // we also emit verneed entries.
    let emit_versym = !verneed.is_empty();
    cur = align_up(cur, 2);
    let versym_addr = cur;
    if emit_versym {
        cur += (dyn_count as u64) * 2;
    }
    cur = align_up(cur, 8);
    let verneed_addr = cur;
    cur += verneed.len() as u64;
    cur = align_up(cur, 8);
    let rela_dyn_addr = cur;
    cur += (rela_dyn_count as u64) * 24;
    let rela_plt_addr = cur;
    cur += (rela_plt_count as u64) * 24;
    cur = align_up(cur, 8);
    for &(oi, si) in &g_rodata {
        place(&mut lk, &mut cur, oi, si);
    }
    let seg0_end = cur;
    // ---- segment 1 (RX): _start, text, PLT ----
    cur = align_up(seg0_end, PAGE);
    let seg1_start = cur;
    cur = align_up(cur, 16);
    lk.start_addr = cur;
    cur += 36;
    for &(oi, si) in &g_text {
        place(&mut lk, &mut cur, oi, si);
    }
    cur = align_up(cur, 16);
    lk.plt_base = cur;
    cur += 16 * (1 + lk.plt_names.len() as u64);
    let seg1_end = cur;
    // ---- segment 2 (RW): TLS, got.plt, got, dynamic, data, bss ----
    cur = align_up(seg1_end, PAGE);
    let seg2_start = cur;
    lk.data_start = seg2_start;
    let tls_start = cur;
    for &(oi, si) in &g_tls_data {
        place(&mut lk, &mut cur, oi, si);
    }
    let tls_data_end = cur;
    for &(oi, si) in &g_tls_bss {
        place(&mut lk, &mut cur, oi, si);
    }
    lk.tls_base = tls_start;
    let tls_filesz = if has_tls { tls_data_end - tls_start } else { 0 };
    let tls_memsz = if has_tls { cur - tls_start } else { 0 };
    let mut tls_maxalign = 1u64;
    for &(oi, si) in g_tls_data.iter().chain(g_tls_bss.iter()) {
        tls_maxalign = tls_maxalign.max(lk.objs[oi].secs[si].align.max(1));
    }
    cur = align_up(cur, 8);
    lk.gotplt_base = cur;
    // .got.plt: 3 reserved slots + one slot per PLT entry. The
    // internal GOT follows it; reserving only 24 bytes here would
    // make PLT slots overlap the first internal GOT slots.
    cur += 24 + (lk.plt_names.len() as u64) * 8;
    lk.got_base = cur;
    cur += (lk.got_kinds.len() as u64) * 8;
    cur = align_up(cur, 8);
    lk.dynamic_addr = cur;
    cur += 32 * 16; // generous reservation; loader stops at DT_NULL
    let (mut init_addr, mut init_size) = (0u64, 0u64);
    let (mut fini_addr, mut fini_size) = (0u64, 0u64);
    let (mut preinit_addr, mut preinit_size) = (0u64, 0u64);
    // Constructor arrays first, each group contiguous.
    for &(oi, si) in &g_preinit {
        place(&mut lk, &mut cur, oi, si);
        if preinit_size == 0 {
            preinit_addr = lk.sec_addr[&(oi, si)];
        }
        preinit_size += lk.objs[oi].secs[si].size;
    }
    for &(oi, si) in &g_init {
        place(&mut lk, &mut cur, oi, si);
        if init_size == 0 {
            init_addr = lk.sec_addr[&(oi, si)];
        }
        init_size += lk.objs[oi].secs[si].size;
    }
    for &(oi, si) in &g_fini {
        place(&mut lk, &mut cur, oi, si);
        if fini_size == 0 {
            fini_addr = lk.sec_addr[&(oi, si)];
        }
        fini_size += lk.objs[oi].secs[si].size;
    }
    for &(oi, si) in &g_data {
        place(&mut lk, &mut cur, oi, si);
    }
    cur = align_up(cur, 8);
    lk.dso_handle_addr = cur;
    cur += 8;
    lk.bss_start = cur;
    lk.data_end = cur;
    let seg2_filesz_end = cur;
    for &(oi, si) in &g_bss {
        place(&mut lk, &mut cur, oi, si);
    }
    let mut common_names: Vec<String> = lk.commons.keys().cloned().collect();
    common_names.sort();
    for n in &common_names {
        let (size, align) = lk.commons[n];
        cur = align_up(cur, align.max(1));
        lk.common_addr.insert(n.clone(), cur);
        cur += size;
    }
    let mut copy_names: Vec<String> = lk.copy_map.keys().cloned().collect();
    copy_names.sort();
    for n in &copy_names {
        let (size, align) = lk.copy_map[n];
        cur = align_up(cur, align.max(1));
        lk.copy_addr.insert(n.clone(), cur);
        cur += size;
    }
    lk.end_addr = cur;

    let file_size = (seg2_filesz_end - BASE) as usize;
    let mut img = vec![0u8; file_size];
    let off = |addr: u64| (addr - BASE) as usize;
    for (&(oi, si), &addr) in lk.sec_addr.clone().iter() {
        let sec = lk.objs[oi].secs[si].clone();
        if sec.ty == SHT_NOBITS {
            continue;
        }
        let dst = off(addr);
        let src = sec.offset as usize;
        let sz = sec.size as usize;
        if dst + sz <= img.len() && src + sz <= lk.objs[oi].data.len() {
            img[dst..dst + sz].copy_from_slice(&lk.objs[oi].data[src..src + sz]);
        }
    }

    fn put32(img: &mut [u8], addr: u64, v: u64) {
        let o = (addr - BASE) as usize;
        if o + 4 <= img.len() {
            img[o..o + 4].copy_from_slice(&(v as u32).to_le_bytes());
        }
    }
    fn put64(img: &mut [u8], addr: u64, v: u64) {
        let o = (addr - BASE) as usize;
        if o + 8 <= img.len() {
            img[o..o + 8].copy_from_slice(&v.to_le_bytes());
        }
    }

    let mut dyn_relas: Vec<(u64, u32, u32, i64)> = Vec::new();
    for (i, kind) in lk.got_kinds.iter().enumerate() {
        let slot_addr = lk.got_base + (i as u64) * 8;
        match kind {
            GotKind::External(n) => {
                let di = lk.ext_dyn[n];
                dyn_relas.push((slot_addr, di, D_GLOB_DAT, 0));
            }
            GotKind::Copy(n) => {
                let a = lk.copy_addr[n];
                put64(&mut img, slot_addr, a);
            }
            GotKind::Global(n) => {
                let (o, s) = lk.global_defs[n];
                let a = lk.addr_of(&Class::Defined(o, s))?;
                put64(&mut img, slot_addr, a);
            }
            GotKind::Local(o, s) => {
                let a = lk.addr_of(&Class::LocalDef(*o, *s))?;
                put64(&mut img, slot_addr, a);
            }
            GotKind::Common(n) => {
                let a = lk.common_addr[n];
                put64(&mut img, slot_addr, a);
            }
            GotKind::Synthetic(n) => {
                let a = lk.synthetic_addr(n);
                put64(&mut img, slot_addr, a);
            }
            GotKind::Abs(v) => put64(&mut img, slot_addr, *v),
            GotKind::TlsLd => {
                // Own-module LD: module 1 is the main executable's
                // static TLS module (assigned first by ld.so).
                put64(&mut img, slot_addr, 1);
            }
            GotKind::GdPair(di) => {
                match lk.dyn_specs.get((*di as usize) - 1) {
                    Some(DynSpec::Ext(_)) => {
                        dyn_relas.push((slot_addr, *di, D_DTPMOD64, 0));
                        dyn_relas.push((slot_addr + 8, *di, D_DTPOFF64, 0));
                    }
                    Some(DynSpec::TlsGlobal(n)) => {
                        let a = if let Some(&(o, s)) = lk.global_defs.get(n) {
                            lk.addr_of(&Class::Defined(o, s))?
                        } else {
                            lk.common_addr[n]
                        };
                        put64(&mut img, slot_addr, 1);
                        put64(&mut img, slot_addr + 8, a - lk.tls_base);
                    }
                    Some(DynSpec::TlsLocal(o, s)) => {
                        let a = lk.addr_of(&Class::LocalDef(*o, *s))?;
                        put64(&mut img, slot_addr, 1);
                        put64(&mut img, slot_addr + 8, a - lk.tls_base);
                    }
                    None => {}
                }
            }
            GotKind::GdPairSecond | GotKind::TlsLdSecond | GotKind::WeakZero => {}
        }
    }
    for n in &copy_names {
        let di = lk.ext_dyn[n];
        dyn_relas.push((lk.copy_addr[n], di, D_COPY, 0));
    }
    dyn_relas.sort_by_key(|r| r.0);

    // PLT0 + entries + got.plt.
    {
        let o = off(lk.plt_base);
        img[o..o + 16].copy_from_slice(&[
            0xff, 0x35, 0, 0, 0, 0, // push *GOT[1](%rip)
            0xff, 0x25, 0, 0, 0, 0, // jmp *GOT[2](%rip)
            0x0f, 0x1f, 0x40, 0x00, // nop padding
        ]);
        // push *GOT[1]: ld.so stores the link_map in GOT[1] at startup.
        let disp1 = ((lk.gotplt_base + 8) as i64 - (lk.plt_base as i64 + 6)) as i32;
        img[o + 2..o + 6].copy_from_slice(&disp1.to_le_bytes());
        // jmp *GOT[2]: ld.so stores the runtime resolver in GOT[2].
        let disp2 = ((lk.gotplt_base + 16) as i64 - (lk.plt_base as i64 + 12)) as i32;
        img[o + 8..o + 12].copy_from_slice(&disp2.to_le_bytes());
        put64(&mut img, lk.gotplt_base, lk.dynamic_addr);
        // GOT[1] must start zeroed (as in ld output): a nonzero value
        // makes ld.so treat the object as prelinked and rewrite the
        // PLT GOT slots with its prelink-undo formula, shifting them
        // by one entry. ld.so fills GOT[1]/GOT[2] at startup.
        put64(&mut img, lk.gotplt_base + 8, 0);
        put64(&mut img, lk.gotplt_base + 16, 0);
    }
    let mut plt_relas: Vec<(u64, u32, u32, i64)> = Vec::new();
    for (i, n) in lk.plt_names.iter().enumerate() {
        let entry = lk.plt_base + 16 * (i as u64 + 1);
        let got_slot = lk.gotplt_base + 24 + (i as u64) * 8;
        let o = off(entry);
        img[o] = 0xff;
        img[o + 1] = 0x25;
        let disp = (got_slot as i64 - (entry as i64 + 6)) as i32;
        img[o + 2..o + 6].copy_from_slice(&disp.to_le_bytes());
        img[o + 6] = 0x68;
        img[o + 7..o + 11].copy_from_slice(&(i as u32).to_le_bytes());
        img[o + 11] = 0xe9;
        let back = (lk.plt_base as i64 - (entry as i64 + 16)) as i32;
        img[o + 12..o + 16].copy_from_slice(&back.to_le_bytes());
        plt_relas.push((got_slot, lk.ext_dyn[n], D_JUMP_SLOT, 0));
        // Unresolved PLT slots point back at this entry's push, so
        // the first call reaches PLT0 with the index on the stack.
        put64(&mut img, got_slot, entry + 6);
    }

    // Object relocations.
    for oi in 0..lk.objs.len() {
        let relocs = lk.objs[oi].relocs.clone();
        for r in &relocs {
            let Some(&sec_addr) = lk.sec_addr.get(&(oi, r.sec)) else {
                continue;
            };
            let p = sec_addr + r.offset;
            let class = lk.resolve_class(oi, r.sym)?;
            let base_addr = |lk: &Linker, class: &Class| -> Result<u64, String> {
                match class {
                    Class::External(n) => {
                        if let Some(a) = lk.copy_addr.get(n) {
                            Ok(*a)
                        } else if let Some(&pi) = lk.plt_map.get(n) {
                            Ok(lk.plt_base + 16 * (pi as u64 + 1))
                        } else {
                            Err(format!("no PLT/copy for external `{n}`"))
                        }
                    }
                    _ => lk.addr_of(class),
                }
            };
            match r.ty {
                R_NONE => {}
                R_64 => {
                    let v = base_addr(&lk, &class)?.wrapping_add(r.addend as u64);
                    put64(&mut img, p, v);
                }
                R_PC64 => {
                    let v = base_addr(&lk, &class)?
                        .wrapping_add(r.addend as u64)
                        .wrapping_sub(p);
                    put64(&mut img, p, v);
                }
                R_32 => {
                    let v = base_addr(&lk, &class)?.wrapping_add(r.addend as u64);
                    if v > 0xffff_ffff {
                        return Err("R_X86_64_32 overflow".to_string());
                    }
                    put32(&mut img, p, v);
                }
                R_32S => {
                    let v = base_addr(&lk, &class)?.wrapping_add(r.addend as u64);
                    if v > 0x7fff_ffff && v < 0xffff_ffff_8000_0000 {
                        return Err("R_X86_64_32S overflow".to_string());
                    }
                    put32(&mut img, p, v);
                }
                R_PC32 => {
                    let v = base_addr(&lk, &class)?
                        .wrapping_add(r.addend as u64)
                        .wrapping_sub(p);
                    put32(&mut img, p, v);
                }
                R_PLT32 => {
                    let target = match &class {
                        Class::External(n) => {
                            if let Some(&pi) = lk.plt_map.get(n) {
                                lk.plt_base + 16 * (pi as u64 + 1)
                            } else if let Some(a) = lk.copy_addr.get(n) {
                                *a
                            } else {
                                return Err(format!("no PLT for `{n}`"));
                            }
                        }
                        _ => lk.addr_of(&class)?,
                    };
                    let v = target.wrapping_add(r.addend as u64).wrapping_sub(p);
                    put32(&mut img, p, v);
                }
                R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX => {
                    let (key, _kind) = lk.got_key_kind(oi, r.sym, &class);
                    let gi = lk
                        .got_map
                        .get(&key)
                        .copied()
                        .ok_or("GOT slot not allocated")?;
                    let slot = lk.got_base + (gi as u64) * 8;
                    let v = slot.wrapping_add(r.addend as u64).wrapping_sub(p);
                    put32(&mut img, p, v);
                }
                R_GOT32 => {
                    let (key, _kind) = lk.got_key_kind(oi, r.sym, &class);
                    let gi = lk
                        .got_map
                        .get(&key)
                        .copied()
                        .ok_or("GOT slot not allocated")?;
                    let slot = lk.got_base + (gi as u64) * 8;
                    let v = slot.wrapping_add(r.addend as u64);
                    put32(&mut img, p, v);
                }
                R_TLSGD => {
                    let di = match &class {
                        Class::External(n) => lk.ext_dyn[n],
                        Class::Defined(o, s) => {
                            let n = lk.objs[*o].syms[*s].name.clone();
                            lk.tls_dyn[&format!("G:{n}")]
                        }
                        Class::LocalDef(o, s) => lk.tls_dyn[&format!("L:{o}:{s}")],
                        Class::Common(n) => lk.tls_dyn[&format!("C:{n}")],
                        _ => return Err("TLSGD against unsupported class".to_string()),
                    };
                    let gi = lk
                        .got_map
                        .get(&format!("GD:{di}"))
                        .copied()
                        .ok_or("TLSGD slot not allocated")?;
                    let slot = lk.got_base + (gi as u64) * 8;
                    let v = slot.wrapping_add(r.addend as u64).wrapping_sub(p);
                    put32(&mut img, p, v);
                }
                R_TLSLD => {
                    let gi = lk.tlsld_slot.ok_or("TLSLD slot missing")?;
                    let slot = lk.got_base + (gi as u64) * 8;
                    let v = slot.wrapping_add(r.addend as u64).wrapping_sub(p);
                    put32(&mut img, p, v);
                }
                R_DTPOFF32 => {
                    let a = lk.addr_of(&class)?;
                    let v = (a - lk.tls_base).wrapping_add(r.addend as u64);
                    put32(&mut img, p, v);
                }
                R_SIZE32 => {
                    let sz = symbol_size(&lk, &class);
                    put32(&mut img, p, sz.wrapping_add(r.addend as u64));
                }
                R_SIZE64 => {
                    let sz = symbol_size(&lk, &class);
                    put64(&mut img, p, sz.wrapping_add(r.addend as u64));
                }
                other => {
                    return Err(format!("unsupported relocation type {other} in object {oi}"));
                }
            }
        }
    }

    // _start (mirrors crt1.o: preserve rtld_fini in r9, align the
    // stack to 16, then padding push + stack_end so the call enters
    // __libc_start_main with rsp % 16 == 8 as the ABI requires).
    let start_bytes: [u8; 36] = [
        0x31, 0xc9, // xor %ecx, %ecx            (init = NULL)
        0x45, 0x31, 0xc0, // xor %r8d, %r8d      (fini = NULL)
        0x49, 0x89, 0xd1, // mov %rdx, %r9       (rtld_fini from ld.so)
        0x48, 0x8b, 0x34, 0x24, // mov (%rsp), %rsi   (argc)
        0x48, 0x8d, 0x54, 0x24, 0x08, // lea 8(%rsp), %rdx (argv)
        0x48, 0x83, 0xe4, 0xf0, // and $-16, %rsp
        0x50, // push %rax                      (padding)
        0x54, // push %rsp                      (stack_end)
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea main(%rip), %rdi
        0xe8, 0, 0, 0, 0, // call __libc_start_main@PLT
        0xf4, // hlt
    ];
    {
        let o = off(lk.start_addr);
        img[o..o + 36].copy_from_slice(&start_bytes);
        let main_def = lk
            .global_defs
            .get("main")
            .copied()
            .ok_or("no `main` symbol defined by the program object")?;
        let main_addr = lk.addr_of(&Class::Defined(main_def.0, main_def.1))?;
        // lea disp32 at start+26, instruction ends at start+30.
        let v = (main_addr as i64 - (lk.start_addr as i64 + 30)) as i32;
        img[o + 26..o + 30].copy_from_slice(&v.to_le_bytes());
        let pi = lk.plt_map["__libc_start_main"];
        let plt_addr = lk.plt_base + 16 * (pi as u64 + 1);
        // call disp32 at start+31, instruction ends at start+35.
        let v = (plt_addr as i64 - (lk.start_addr as i64 + 35)) as i32;
        img[o + 31..o + 35].copy_from_slice(&v.to_le_bytes());
    }
    put64(&mut img, lk.dso_handle_addr, lk.dso_handle_addr);

    // dynsym.
    {
        let o0 = off(dynsym_addr);
        for (i, spec) in lk.dyn_specs.iter().enumerate() {
            let o = o0 + (i + 1) * 24;
            let (info, shndx, value, size) = match spec {
                DynSpec::Ext(n) => {
                    let (_li, es) = &lk.ext_info[n];
                    (((1u8) << 4) | es.ty, 0u16, 0u64, es.size)
                }
                DynSpec::TlsGlobal(n) => {
                    if let Some(&(o2, s2)) = lk.global_defs.get(n) {
                        let sym = &lk.objs[o2].syms[s2];
                        let a = lk.addr_of(&Class::Defined(o2, s2))?;
                        (sym.info, 1u16, a, sym.size)
                    } else if let Some(&a) = lk.common_addr.get(n) {
                        (0x16u8, 1u16, a, lk.commons[n].0)
                    } else {
                        (0x16u8, 1u16, 0, 0)
                    }
                }
                DynSpec::TlsLocal(o2, s2) => {
                    let sym = &lk.objs[*o2].syms[*s2];
                    let a = lk.addr_of(&Class::LocalDef(*o2, *s2))?;
                    (sym.info, 1u16, a, sym.size)
                }
            };
            let name_off = dynstr_off.get(&dyn_names[i + 1]).copied().unwrap_or(0);
            img[o..o + 4].copy_from_slice(&name_off.to_le_bytes());
            img[o + 4] = info;
            img[o + 5] = 0;
            img[o + 6..o + 8].copy_from_slice(&shndx.to_le_bytes());
            img[o + 8..o + 16].copy_from_slice(&value.to_le_bytes());
            img[o + 16..o + 24].copy_from_slice(&size.to_le_bytes());
        }
    }
    // SysV hash.
    {
        let ho = off(hash_addr);
        let nbuckets = hash_buckets;
        let mut buckets = vec![0u32; nbuckets];
        let mut chains = vec![0u32; dyn_count];
        for i in 1..dyn_count {
            let b = (elf_hash(&dyn_names[i]) as usize) % nbuckets;
            chains[i] = buckets[b];
            buckets[b] = i as u32;
        }
        img[ho..ho + 4].copy_from_slice(&(nbuckets as u32).to_le_bytes());
        img[ho + 4..ho + 8].copy_from_slice(&(dyn_count as u32).to_le_bytes());
        for (i, b) in buckets.iter().enumerate() {
            img[ho + 8 + i * 4..ho + 12 + i * 4].copy_from_slice(&b.to_le_bytes());
        }
        let chain_base = ho + 8 + nbuckets * 4;
        for (i, c) in chains.iter().enumerate() {
            img[chain_base + i * 4..chain_base + i * 4 + 4].copy_from_slice(&c.to_le_bytes());
        }
    }
    // dynstr / versym / verneed.
    {
        let o = off(dynstr_addr);
        img[o..o + dynstr.len()].copy_from_slice(&dynstr);
    }
    if emit_versym {
        let o = off(versym_addr);
        for (i, v) in versym.iter().enumerate() {
            img[o + i * 2..o + i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
    if !verneed.is_empty() {
        let o = off(verneed_addr);
        img[o..o + verneed.len()].copy_from_slice(&verneed);
    }
    // rela tables.
    for (i, r) in dyn_relas.iter().enumerate() {
        let o = off(rela_dyn_addr) + i * 24;
        img[o..o + 8].copy_from_slice(&r.0.to_le_bytes());
        img[o + 8..o + 16].copy_from_slice(&(((r.1 as u64) << 32) | (r.2 as u64)).to_le_bytes());
        img[o + 16..o + 24].copy_from_slice(&r.3.to_le_bytes());
    }
    for (i, r) in plt_relas.iter().enumerate() {
        let o = off(rela_plt_addr) + i * 24;
        img[o..o + 8].copy_from_slice(&r.0.to_le_bytes());
        img[o + 8..o + 16].copy_from_slice(&(((r.1 as u64) << 32) | (r.2 as u64)).to_le_bytes());
        img[o + 16..o + 24].copy_from_slice(&r.3.to_le_bytes());
    }
    // .dynamic.
    {
        let mut entries: Vec<(i64, u64)> = Vec::new();
        for &noff in &needed_offsets {
            entries.push((1, noff as u64)); // DT_NEEDED
        }
        entries.push((4, hash_addr)); // DT_HASH
        entries.push((5, dynstr_addr)); // DT_STRTAB
        entries.push((6, dynsym_addr)); // DT_SYMTAB
        entries.push((10, dynstr_size as u64)); // DT_STRSZ
        entries.push((11, 24)); // DT_SYMENT
        entries.push((7, rela_dyn_addr)); // DT_RELA
        entries.push((8, (dyn_relas.len() as u64) * 24)); // DT_RELASZ
        entries.push((9, 24)); // DT_RELAENT
        entries.push((23, rela_plt_addr)); // DT_JMPREL
        entries.push((2, (plt_relas.len() as u64) * 24)); // DT_PLTRELSZ
        entries.push((20, 7)); // DT_PLTREL = DT_RELA
        entries.push((3, lk.gotplt_base)); // DT_PLTGOT
        if emit_versym {
            entries.push((0x6fff_fff0u32 as i64, versym_addr)); // DT_VERSYM
        }
        if !verneed.is_empty() {
            entries.push((0x6fff_fffeu32 as i64, verneed_addr)); // DT_VERNEED
            entries.push((0x6fff_ffffu32 as i64, verneed_libs as u64)); // DT_VERNEEDNUM
        }
        if init_size > 0 {
            entries.push((25, init_addr));
            entries.push((27, init_size));
        }
        if fini_size > 0 {
            entries.push((26, fini_addr));
            entries.push((28, fini_size));
        }
        if preinit_size > 0 {
            entries.push((32, preinit_addr));
            entries.push((33, preinit_size));
        }
        entries.push((0, 0));
        let o = off(lk.dynamic_addr);
        for (i, (tag, val)) in entries.iter().enumerate() {
            img[o + i * 16..o + i * 16 + 8].copy_from_slice(&tag.to_le_bytes());
            img[o + i * 16 + 8..o + i * 16 + 16].copy_from_slice(&val.to_le_bytes());
        }
    }
    // interpreter string (reserved in layout; must be copied in)
    {
        let o = off(interp_addr);
        img[o..o + interp_str.len()].copy_from_slice(interp_str.as_bytes());
    }
    // ELF header.
    {
        img[0..4].copy_from_slice(b"\x7fELF");
        img[4] = 2;
        img[5] = 1;
        img[6] = 1;
        img[7] = 0;
        img[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        img[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        img[20..24].copy_from_slice(&1u32.to_le_bytes());
        img[24..32].copy_from_slice(&lk.start_addr.to_le_bytes());
        img[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        img[40..48].copy_from_slice(&0u64.to_le_bytes()); // e_shoff
        img[48..52].copy_from_slice(&0u32.to_le_bytes());
        img[52..54].copy_from_slice(&64u16.to_le_bytes());
        img[54..56].copy_from_slice(&56u16.to_le_bytes());
        img[56..58].copy_from_slice(&(phnum as u16).to_le_bytes());
    }
    // Program headers.
    {
        let mut ph: Vec<(u32, u32, u64, u64, u64, u64, u64, u64)> = Vec::new();
        // (type, flags, offset, vaddr, paddr, filesz, memsz, align)
        ph.push((6, 4, 64, BASE + 64, BASE + 64, phnum * 56, phnum * 56, 8)); // PHDR
        ph.push((3, 4, off(interp_addr) as u64, interp_addr, interp_addr, interp_str.len() as u64, interp_str.len() as u64, 1)); // INTERP
        ph.push((1, 4, 0, BASE, BASE, seg0_end - BASE, seg0_end - BASE, PAGE)); // LOAD R
        ph.push((1, 5, off(seg1_start) as u64, seg1_start, seg1_start, seg1_end - seg1_start, seg1_end - seg1_start, PAGE)); // LOAD RX
        ph.push((1, 6, off(seg2_start) as u64, seg2_start, seg2_start, seg2_filesz_end - seg2_start, lk.end_addr - seg2_start, PAGE)); // LOAD RW
        ph.push((2, 6, off(lk.dynamic_addr) as u64, lk.dynamic_addr, lk.dynamic_addr, 32 * 16, 32 * 16, 8)); // DYNAMIC
        if has_tls {
            ph.push((7, 4, off(lk.tls_base) as u64, lk.tls_base, lk.tls_base, tls_filesz, tls_memsz, tls_maxalign)); // TLS
        }
        ph.push((0x6474_e551, 6, 0, 0, 0, 0, 0, 16)); // GNU_STACK RW
        assert_eq!(ph.len() as u64, phnum);
        for (i, r) in ph.iter().enumerate() {
            let o = 64 + i * 56;
            img[o..o + 4].copy_from_slice(&r.0.to_le_bytes());
            img[o + 4..o + 8].copy_from_slice(&r.1.to_le_bytes());
            img[o + 8..o + 16].copy_from_slice(&r.2.to_le_bytes());
            img[o + 16..o + 24].copy_from_slice(&r.3.to_le_bytes());
            img[o + 24..o + 32].copy_from_slice(&r.4.to_le_bytes());
            img[o + 32..o + 40].copy_from_slice(&r.5.to_le_bytes());
            img[o + 40..o + 48].copy_from_slice(&r.6.to_le_bytes());
            img[o + 48..o + 56].copy_from_slice(&r.7.to_le_bytes());
        }
    }

    std::fs::write(exe_path, &img)
        .map_err(|e| format!("cannot write {}: {e}", exe_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(exe_path).map_err(|e| e.to_string())?.permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(exe_path, perm).map_err(|e| e.to_string())?;
    }
    Ok(())
}
