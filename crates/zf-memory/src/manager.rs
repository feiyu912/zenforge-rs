//! Ties a store and a distiller into the two operations an agent needs.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;

use crate::digest::RunSummary;
use crate::distill::{Distiller, id};
use crate::error::{MemoryError, Result};
use crate::scope::Scope;
use crate::store::Store;

/// Bounds run-end memory work.
pub const DEFAULT_RECORD_TIMEOUT: Duration = Duration::from_secs(30);

/// The memory surface: a summary to inject at run start and a place to record
/// a finished run.
pub struct Manager {
    store: Option<Arc<dyn Store>>,
    distiller: Option<Arc<dyn Distiller>>,
    scope: Scope,
    project: String,
    timeout: Duration,
}

impl Manager {
    /// Builds a manager over a store; without a distiller it only injects what
    /// is already stored.
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            store: Some(store),
            distiller: None,
            scope: Scope::User,
            project: String::new(),
            timeout: DEFAULT_RECORD_TIMEOUT,
        }
    }

    /// Attaches the distiller used to record runs.
    pub fn with_distiller(mut self, distiller: Arc<dyn Distiller>) -> Self {
        self.distiller = Some(distiller);
        self
    }

    /// Sets the scope new entries get.
    pub fn with_scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// Sets the project new entries and summary reads use.
    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = project.into();
        self
    }

    /// Sets the record budget; zero uses [`DEFAULT_RECORD_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A manager with no store or distiller answers nothing and records
    /// nothing.
    pub fn empty() -> Self {
        Self {
            store: None,
            distiller: None,
            scope: Scope::User,
            project: String::new(),
            timeout: DEFAULT_RECORD_TIMEOUT,
        }
    }

    /// Returns the summary to inject into a run's instructions.
    pub async fn summary(&self) -> Result<String> {
        match &self.store {
            Some(store) => store.summary(&self.project).await,
            None => Ok(String::new()),
        }
    }

    /// Distils a finished run and appends the result, returning how many
    /// entries were added; zero is a normal outcome.
    pub async fn record(&self, summary: &RunSummary) -> Result<usize> {
        let (Some(store), Some(distiller)) = (&self.store, &self.distiller) else {
            return Ok(0);
        };
        let timeout = if self.timeout.is_zero() {
            DEFAULT_RECORD_TIMEOUT
        } else {
            self.timeout
        };
        let work = async {
            let mut entries = distiller.distill(summary).await?;
            for entry in &mut entries {
                entry.scope = self.scope;
                if self.scope == Scope::Project {
                    entry.project = self.project.clone();
                }
                entry.run_id = summary.run_id.clone();
                if entry.source.is_empty() {
                    entry.source = distiller.name().to_string();
                }
                if entry.needs_created_at() {
                    entry.created_at = Utc::now();
                }
                entry.id = id(entry.scope, &entry.project, &entry.text);
            }
            store.append(entries).await
        };
        match tokio::time::timeout(timeout, work).await {
            Ok(result) => result,
            Err(_) => Err(MemoryError::Timeout),
        }
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
