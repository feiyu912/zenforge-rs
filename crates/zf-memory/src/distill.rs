//! Memory identity and the model-backed distiller.

use std::sync::Arc;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use zf_core::Message;
use zf_model::{CompletionRequest, ModelClient};

use crate::digest::RunSummary;
use crate::entry::Entry;
use crate::error::{MemoryError, Result};
use crate::format::single_line;
use crate::prompt::{DISTILL_PROMPT, format_summary};
use crate::scope::Scope;
use crate::wire::{clean_list, parse_memories};

/// Bounds the distillation call.
pub const DEFAULT_DISTILL_MAX_TOKENS: u32 = 1200;
/// Caps how many memories one run may produce.
pub const DEFAULT_DISTILL_MAX_ENTRIES: usize = 5;

/// Derives a memory's identity from what it says, not from which run said it.
/// Scope and project are part of the identity because the same sentence can be
/// true for one project and false for another.
pub fn id(scope: Scope, project: &str, text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hasher = Sha256::new();
    hasher.update(scope.as_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(project.as_bytes());
    hasher.update([0u8]);
    hasher.update(single_line(text).to_lowercase().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    format!("mem_{}", &hex[..16])
}

/// Turns a finished run into memories.
#[async_trait]
pub trait Distiller: Send + Sync {
    /// Identifies the distiller in stored entries.
    fn name(&self) -> &str;
    /// Returns zero or more memories; no memories for a run is normal.
    async fn distill(&self, summary: &RunSummary) -> Result<Vec<Entry>>;
}

/// Distils a run with one model call.
pub struct ModelDistiller {
    model: Arc<dyn ModelClient>,
    prompt: Option<String>,
    max_entries: usize,
    max_tokens: u32,
    label: String,
}

impl ModelDistiller {
    /// Builds a distiller around a model client.
    pub fn new(model: Arc<dyn ModelClient>) -> Self {
        Self {
            model,
            prompt: None,
            max_entries: DEFAULT_DISTILL_MAX_ENTRIES,
            max_tokens: DEFAULT_DISTILL_MAX_TOKENS,
            label: String::new(),
        }
    }

    /// Overrides the extraction prompt.
    pub fn with_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }

    /// Caps the memories kept from one run.
    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Bounds the call.
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens;
        self
    }

    /// Names the distiller in stored entries; empty uses "model".
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    fn prompt_text(&self) -> &str {
        match &self.prompt {
            Some(prompt) if !prompt.trim().is_empty() => prompt,
            _ => DISTILL_PROMPT,
        }
    }
}

#[async_trait]
impl Distiller for ModelDistiller {
    fn name(&self) -> &str {
        if self.label.trim().is_empty() {
            "model"
        } else {
            self.label.as_str()
        }
    }

    async fn distill(&self, summary: &RunSummary) -> Result<Vec<Entry>> {
        let max_tokens = if self.max_tokens == 0 {
            DEFAULT_DISTILL_MAX_TOKENS
        } else {
            self.max_tokens
        };
        let max_entries = if self.max_entries == 0 {
            DEFAULT_DISTILL_MAX_ENTRIES
        } else {
            self.max_entries
        };
        let request = CompletionRequest::new(vec![
            Message::system(self.prompt_text()),
            Message::user(format_summary(summary)),
        ])
        .with_max_tokens(max_tokens);
        let response = self
            .model
            .complete(request)
            .await
            .map_err(|err| MemoryError::Model(err.to_string()))?;
        let mut entries = Vec::new();
        for item in parse_memories(&response.content)? {
            let text = single_line(&item.text);
            if text.is_empty() {
                continue;
            }
            entries.push(Entry {
                text,
                tags: clean_list(&item.tags),
                citations: clean_list(&item.citations),
                source: self.name().to_string(),
                ..Entry::new(Scope::User, "")
            });
            if entries.len() >= max_entries {
                break;
            }
        }
        Ok(entries)
    }
}

#[cfg(test)]
#[path = "distill_tests.rs"]
mod tests;
