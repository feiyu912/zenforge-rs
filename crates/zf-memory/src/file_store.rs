//! A human-readable memory store: an append-only raw file plus a summary.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::Utc;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;

use crate::entry::Entry;
use crate::error::{MemoryError, Result};
use crate::format::{parse_raw, render_entry, render_summary_line};
use crate::scope::Scope;
use crate::store::{
    DEFAULT_MAX_ENTRIES, DEFAULT_SUMMARY_BYTES, RAW_FILE_NAME, SUMMARY_FILE_NAME, Store,
};

/// Both files are plain markdown on purpose, because a user must be able to
/// read and delete what the agent has learned about them.
#[derive(Debug, Clone)]
pub struct FileStore {
    root: PathBuf,
    summary_bytes: usize,
    max_entries: usize,
}

impl FileStore {
    /// Returns a store rooted at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            root: dir.into(),
            summary_bytes: DEFAULT_SUMMARY_BYTES,
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }

    /// Caps the injected summary.
    pub fn with_summary_bytes(mut self, bytes: usize) -> Self {
        self.summary_bytes = bytes;
        self
    }

    /// Caps how many entries the summary renders, newest last.
    pub fn with_max_entries(mut self, entries: usize) -> Self {
        self.max_entries = entries;
        self
    }

    /// The directory holding the memory files.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure_root(&self) -> Result<()> {
        if self.root.as_os_str().is_empty() {
            return Err(MemoryError::MissingRoot);
        }
        Ok(())
    }

    async fn read_raw(&self) -> Result<Vec<Entry>> {
        if self.root.as_os_str().is_empty() {
            return Ok(Vec::new());
        }
        match fs::read_to_string(self.root.join(RAW_FILE_NAME)).await {
            Ok(data) => Ok(parse_raw(&data)),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    async fn consolidate(&self) -> Result<()> {
        let mut entries = self.read_raw().await?;
        let limit = if self.max_entries == 0 {
            DEFAULT_MAX_ENTRIES
        } else {
            self.max_entries
        };
        if entries.len() > limit {
            entries = entries.split_off(entries.len() - limit);
        }
        let budget = if self.summary_bytes == 0 {
            DEFAULT_SUMMARY_BYTES
        } else {
            self.summary_bytes
        };
        let mut out = String::from(crate::store::HEADER_LINE);
        for entry in &entries {
            let rendered = render_summary_line(entry);
            // The budget is a hard cap: growth without bound would silently
            // consume the model's context.
            if out.len() + rendered.len() > budget {
                break;
            }
            out.push_str(&rendered);
        }
        fs::create_dir_all(&self.root).await?;
        fs::write(self.root.join(SUMMARY_FILE_NAME), out).await?;
        Ok(())
    }
}

#[async_trait]
impl Store for FileStore {
    async fn append(&self, entries: Vec<Entry>) -> Result<usize> {
        self.ensure_root()?;
        if entries.is_empty() {
            return Ok(0);
        }
        let existing = self.read_raw().await?;
        let mut known: HashSet<String> = existing.into_iter().map(|entry| entry.id).collect();
        let mut added = Vec::new();
        for mut entry in entries {
            if entry.text.trim().is_empty()
                || entry.id.is_empty()
                || !known.insert(entry.id.clone())
            {
                continue;
            }
            if entry.needs_created_at() {
                entry.created_at = Utc::now();
            }
            added.push(entry);
        }
        if added.is_empty() {
            return Ok(0);
        }
        fs::create_dir_all(&self.root).await?;
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.root.join(RAW_FILE_NAME))
            .await?;
        for entry in &added {
            file.write_all(render_entry(entry).as_bytes()).await?;
        }
        file.flush().await?;
        drop(file);
        self.consolidate().await?;
        Ok(added.len())
    }

    async fn list(&self, scope: Scope, project: &str) -> Result<Vec<Entry>> {
        let entries = self.read_raw().await?;
        Ok(entries
            .into_iter()
            .filter(|entry| entry.visible(scope, project))
            .collect())
    }

    async fn summary(&self, _project: &str) -> Result<String> {
        if self.root.as_os_str().is_empty() {
            return Ok(String::new());
        }
        let data = match fs::read_to_string(self.root.join(SUMMARY_FILE_NAME)).await {
            Ok(data) => data,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(String::new()),
            Err(err) => return Err(err.into()),
        };
        let text = data.trim();
        if text == crate::store::HEADER_LINE {
            return Ok(String::new());
        }
        Ok(text.to_string())
    }
}

#[cfg(test)]
#[path = "file_store_tests.rs"]
mod tests;
