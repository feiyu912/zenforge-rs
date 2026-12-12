//! The store contract and the defaults every file store shares.

use async_trait::async_trait;

use crate::entry::Entry;
use crate::error::Result;
use crate::scope::Scope;

/// Default cap for the injected summary.
pub const DEFAULT_SUMMARY_BYTES: usize = 8 * 1024;
/// Default cap for how many entries the summary renders.
pub const DEFAULT_MAX_ENTRIES: usize = 200;
/// The append-only raw file name.
pub const RAW_FILE_NAME: &str = "raw_memories.md";
/// The consolidated summary file name.
pub const SUMMARY_FILE_NAME: &str = "memory_summary.md";
/// The summary's leading line.
pub const HEADER_LINE: &str = "# Agent memories";

/// Persists memories.
#[async_trait]
pub trait Store: Send + Sync {
    /// Adds entries, skipping ones whose ID is already stored or whose text is
    /// empty, and returns how many were added.
    async fn append(&self, entries: Vec<Entry>) -> Result<usize>;
    /// Returns the entries visible to a project, in append order.
    async fn list(&self, scope: Scope, project: &str) -> Result<Vec<Entry>>;
    /// Returns the text injected into a run's instructions.
    async fn summary(&self, project: &str) -> Result<String>;
    /// Removes the entry with `id`, returning whether one existed.
    async fn delete(&self, id: &str) -> Result<bool>;
}
