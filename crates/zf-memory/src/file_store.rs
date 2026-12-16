//! A human-readable memory store: an append-only raw file plus a summary.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::Utc;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;

use crate::distill::id;
use crate::entry::Entry;
use crate::error::{MemoryError, Result};
use crate::format::{parse_raw, render_entry, render_summary_line};
use crate::scope::Scope;
use crate::store::{
    DEFAULT_MAX_ENTRIES, DEFAULT_SUMMARY_BYTES, RAW_FILE_NAME, SUMMARY_FILE_NAME, Store,
};

/// The normalized form used to spot a re-saved memory: one line, lowercase,
/// trimmed. Two entries with the same normalized text inside the same
/// `(scope, project)` describe the same learning.
fn normalized_text(text: &str) -> String {
    crate::format::single_line(text).trim().to_lowercase()
}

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

    /// Rewrites `raw_memories.md` from `entries` and refreshes the summary.
    async fn rewrite(&self, entries: &[Entry]) -> Result<()> {
        fs::create_dir_all(&self.root).await?;
        let mut out = String::new();
        for entry in entries {
            out.push_str(&render_entry(entry));
        }
        fs::write(self.root.join(RAW_FILE_NAME), out).await?;
        self.consolidate().await
    }

    /// Adds or refreshes one entry, deduplicating by normalized text inside
    /// the entry's `(scope, project)`.
    ///
    /// When an existing entry in the same scope and project has the same
    /// normalized text, its tags are merged with the new ones and its
    /// timestamp is refreshed in place; the existing id is returned and no
    /// duplicate block is appended. Otherwise the entry is appended (its id is
    /// derived from scope, project and text when empty) and returned. The
    /// `bool` reports whether a new entry was created (`false` = refreshed an
    /// existing one).
    pub async fn save_deduped(&self, mut entry: Entry) -> Result<(String, bool)> {
        self.ensure_root()?;
        let key = normalized_text(&entry.text);
        if key.is_empty() {
            return Err(MemoryError::Io(std::io::Error::new(
                ErrorKind::InvalidInput,
                "memory text is empty",
            )));
        }
        let now = Utc::now();
        let mut stored = self.read_raw().await?;
        let existing = stored.iter().position(|candidate| {
            candidate.scope == entry.scope
                && candidate.project == entry.project
                && normalized_text(&candidate.text) == key
        });
        if let Some(index) = existing {
            let target = &mut stored[index];
            for tag in entry.tags {
                let tag = tag.trim();
                if !tag.is_empty() && !target.tags.iter().any(|known| known == tag) {
                    target.tags.push(tag.to_string());
                }
            }
            target.created_at = now;
            if target.source.is_empty() && !entry.source.is_empty() {
                target.source = entry.source;
            }
            if target.run_id.is_empty() && !entry.run_id.is_empty() {
                target.run_id = entry.run_id;
            }
            let id = target.id.clone();
            self.rewrite(&stored).await?;
            return Ok((id, false));
        }

        if entry.id.is_empty() {
            entry.id = id(entry.scope, &entry.project, &entry.text);
        }
        if entry.needs_created_at() {
            entry.created_at = now;
        }
        let id = entry.id.clone();
        let rendered = render_entry(&entry);
        if stored.iter().any(|known| known.id == entry.id) {
            return Ok((id, false));
        }
        drop(stored);
        fs::create_dir_all(&self.root).await?;
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.root.join(RAW_FILE_NAME))
            .await?;
        file.write_all(rendered.as_bytes()).await?;
        file.flush().await?;
        drop(file);
        self.consolidate().await?;
        Ok((id, true))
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

    async fn delete(&self, id: &str) -> Result<bool> {
        if self.root.as_os_str().is_empty() || id.trim().is_empty() {
            return Ok(false);
        }
        let mut entries = self.read_raw().await?;
        let before = entries.len();
        entries.retain(|entry| entry.id != id);
        if entries.len() == before {
            return Ok(false);
        }
        self.rewrite(&entries).await?;
        Ok(true)
    }
}

#[cfg(test)]
#[path = "file_store_tests.rs"]
mod tests;
