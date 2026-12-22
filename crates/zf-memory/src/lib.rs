//! Durable cross-run memory: what an agent found out in one run that should
//! shape the next one.
//!
//! The pipeline keeps the reference's contract (distil, store, consolidate,
//! inject) and drops the machinery: the store is a pair of markdown files, the
//! consolidation is deterministic, and distillation is one optional model
//! call. That keeps memory reviewable by a human, which matters because the
//! injected text shapes every later run.

mod digest;
mod distill;
mod dream;
mod entry;
mod error;
mod file_store;
mod format;
mod manager;
mod prompt;
mod scope;
mod session_memory;
mod store;
mod wire;

pub use digest::{MAX_DIGEST_EVENTS, RunDigest, RunSummary};
pub use distill::{
    DEFAULT_DISTILL_MAX_ENTRIES, DEFAULT_DISTILL_MAX_TOKENS, Distiller, ModelDistiller, id,
};
pub use dream::{
    DEFAULT_DREAM_MAX_ENTRIES, DEFAULT_DREAM_MAX_TOTAL_CHARS, DEFAULT_DREAM_SIMILARITY_THRESHOLD,
    DreamConfig, DreamReport, consolidate_cross_session, dream_consolidate_store,
};
pub use entry::Entry;
pub use error::{MemoryError, Result};
pub use file_store::FileStore;
pub use format::{parse_raw, render_entry, render_summary_line, single_line, sort_entries};
pub use manager::{DEFAULT_RECORD_TIMEOUT, Manager};
pub use prompt::{DISTILL_PROMPT, clip, format_summary, last_n};
pub use scope::{Scope, parse_scope};
pub use session_memory::SessionMemory;
pub use store::{
    DEFAULT_MAX_ENTRIES, DEFAULT_SUMMARY_BYTES, HEADER_LINE, RAW_FILE_NAME, SUMMARY_FILE_NAME,
    Store,
};
pub use wire::{WireMemory, parse_memories};
