//! ir-codegen: the Iridium native backend (Phase 5).
//!
//! Lowers checked [`ir_mir::MirProgram`]s to native object files via
//! Cranelift. See `docs/ARCHITECTURE.md` §8 and `compile.rs` for the
//! verified design and current status.
pub mod compile;
pub mod link;
pub mod object;
pub mod sites;

pub use compile::{slot_kind, CodegenOptions, SlotKind};
