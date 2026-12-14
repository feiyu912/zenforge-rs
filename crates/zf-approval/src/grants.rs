//! Standing grants that outlive a single approval request.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use serde::{Deserialize, Serialize};

use crate::request::{ApprovalKind, ApprovalRequest};

/// A reusable approval pattern.
///
/// A command prefix is matched against the request's command split on
/// whitespace, so `["git", "status"]` covers `git status --short` but not
/// `git statuses` or plain `git`. A tool-name grant covers every call of that
/// tool, whatever its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantPattern {
    /// Approves shell commands whose argv starts with exactly these words.
    CommandPrefix(Vec<String>),
    /// Approves tool calls whose tool name equals this name.
    ToolName(String),
}

impl GrantPattern {
    /// Reports whether `request` falls inside this pattern.
    fn matches(&self, request: &ApprovalRequest) -> bool {
        match (self, &request.kind) {
            (Self::CommandPrefix(prefix), ApprovalKind::ShellCommand { command }) => {
                // An empty prefix would silently approve every command; treat
                // it as matching nothing.
                !prefix.is_empty() && argv_starts_with(command, prefix)
            }
            (Self::ToolName(name), ApprovalKind::ToolCall { name: tool, .. }) => name == tool,
            // A session that already approved a command beyond the sandbox
            // also covers the same command's later escalations.
            (Self::CommandPrefix(prefix), ApprovalKind::SandboxEscalation { command, .. }) => {
                !prefix.is_empty() && argv_starts_with(command, prefix)
            }
            _ => false,
        }
    }
}

/// Reports whether `command`'s whitespace-split argv begins with `prefix`.
fn argv_starts_with(command: &str, prefix: &[String]) -> bool {
    let mut words = command.split_whitespace();
    prefix
        .iter()
        .all(|expected| words.next() == Some(expected.as_str()))
}

/// Standing grants, keyed by session.
///
/// Grants never leak across sessions: a pattern granted for one session is
/// invisible to every other. The store is in-memory only; grants live as long
/// as it does.
#[derive(Debug, Default)]
pub struct GrantStore {
    grants: RwLock<HashMap<String, Vec<GrantPattern>>>,
}

impl GrantStore {
    /// Creates a store with no grants.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `pattern` to `session`'s grants. Granting the same pattern twice
    /// keeps one copy.
    pub fn grant(&self, session: &str, pattern: GrantPattern) {
        let mut grants = self.grants.write().unwrap_or_else(PoisonError::into_inner);
        let patterns = grants.entry(session.to_owned()).or_default();
        if !patterns.contains(&pattern) {
            patterns.push(pattern);
        }
    }

    /// Reports whether any of `session`'s grants covers `request`.
    pub fn is_granted(&self, session: &str, request: &ApprovalRequest) -> bool {
        let grants = self.grants.read().unwrap_or_else(PoisonError::into_inner);
        grants
            .get(session)
            .is_some_and(|patterns| patterns.iter().any(|pattern| pattern.matches(request)))
    }
}
