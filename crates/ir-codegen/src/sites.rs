//! The site table: span interning + emission into the object file.
//!
//! `ir build` interns every span a runtime diagnostic can mention,
//! then emits three symbols the runtime reads (see `ir-rt/src/sites.rs`):
//!
//! - `IRR_SRC`    — the source text, NUL-terminated
//! - `IRR_SITES`  — packed `(file:u32, lo:u32, hi:u32)` triples,
//!                  index == site id
//! - `IRR_N_SITES`— the number of triples
//! - `IRR_KEYS`   — interned field-name strings (NUL-terminated each),
//!                  plus `IRR_KEYS_PTRS` — a `*mut IrStr` per key built
//!                  at boot by `irr_init_keys` (runtime interning)

use cranelift_module::Module;
use ir_span::Span;
use std::collections::BTreeMap;

/// Collected during codegen; emitted at the end.
#[derive(Default)]
pub struct Sites {
    pub spans: Vec<Span>,
    index: BTreeMap<(u32, usize, usize), u32>,
    /// Field names needing interned keys (record field access), in
    /// first-use order.
    pub keys: Vec<String>,
    key_index: BTreeMap<String, u32>,
}

impl Sites {
    pub fn intern(&mut self, s: Span) -> u32 {
        let key = (s.file.0, s.lo, s.hi);
        if let Some(&id) = self.index.get(&key) {
            return id;
        }
        let id = self.spans.len() as u32;
        self.spans.push(s);
        self.index.insert(key, id);
        id
    }

    /// Intern a record field name into the key table.
    pub fn intern_key(&mut self, name: &str) -> u32 {
        if let Some(&i) = self.key_index.get(name) {
            return i;
        }
        let i = self.keys.len() as u32;
        self.keys.push(name.to_string());
        self.key_index.insert(name.to_string(), i);
        i
    }
}

/// Emit the data symbols into the module. The runtime links against
/// these by name.
pub fn emit<M: Module>(module: &mut M, sites: &Sites, source: &str) {
    use cranelift_module::DataDescription;

    // IRR_SRC: source + NUL
    let mut src = Vec::with_capacity(source.len() + 1);
    src.extend_from_slice(source.as_bytes());
    src.push(0);
    let mut dd = DataDescription::new();
    dd.define(src.into_boxed_slice());
    let id = module
        .declare_data("IRR_SRC", cranelift_module::Linkage::Export, false, false)
        .expect("declare IRR_SRC");
    module.define_data(id, &dd).expect("define IRR_SRC");

    // IRR_SITES: packed triples
    let mut data = Vec::with_capacity(sites.spans.len() * 12);
    for s in &sites.spans {
        data.extend_from_slice(&s.file.0.to_le_bytes());
        data.extend_from_slice(&(s.lo as u32).to_le_bytes());
        data.extend_from_slice(&(s.hi as u32).to_le_bytes());
    }
    let mut dd = DataDescription::new();
    dd.define(data.into_boxed_slice());
    let id = module
        .declare_data("IRR_SITES", cranelift_module::Linkage::Export, false, false)
        .expect("declare IRR_SITES");
    module.define_data(id, &dd).expect("define IRR_SITES");

    // IRR_N_SITES: one u64
    let mut dd = DataDescription::new();
    dd.define((sites.spans.len() as u64).to_le_bytes().to_vec().into_boxed_slice());
    let id = module
        .declare_data("IRR_N_SITES", cranelift_module::Linkage::Export, false, false)
        .expect("declare IRR_N_SITES");
    module.define_data(id, &dd).expect("define IRR_N_SITES");

    // IRR_KEYS: each field name, NUL-terminated, contiguous.
    let mut data = Vec::new();
    for k in &sites.keys {
        data.extend_from_slice(k.as_bytes());
        data.push(0);
    }
    let mut dd = DataDescription::new();
    dd.define(data.into_boxed_slice());
    let id = module
        .declare_data("IRR_KEYS", cranelift_module::Linkage::Export, false, false)
        .expect("declare IRR_KEYS");
    module.define_data(id, &dd).expect("define IRR_KEYS");

    // IRR_KEYS_PTRS: writable zero-initialized pointer slots (filled
    // by irr_init_keys at boot). Writable = true.
    let ptr_size = module.isa().pointer_bytes() as usize;
    let zeros = vec![0u8; sites.keys.len() * ptr_size];
    let mut dd = DataDescription::new();
    dd.define(zeros.into_boxed_slice());
    let id = module
        .declare_data("IRR_KEYS_PTRS", cranelift_module::Linkage::Export, true, false)
        .expect("declare IRR_KEYS_PTRS");
    module.define_data(id, &dd).expect("define IRR_KEYS_PTRS");

    // IRR_N_KEYS: one u64
    let mut dd = DataDescription::new();
    dd.define((sites.keys.len() as u64).to_le_bytes().to_vec().into_boxed_slice());
    let id = module
        .declare_data("IRR_N_KEYS", cranelift_module::Linkage::Export, false, false)
        .expect("declare IRR_N_KEYS");
    module.define_data(id, &dd).expect("define IRR_N_KEYS");
}
