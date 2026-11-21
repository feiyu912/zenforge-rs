//! Job identity, lifecycle state, and the record a caller observes.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Identifier of one background job: the hyphenated string form of a UUID
/// v7. Version 7 UUIDs embed their creation time, so sorting ids
/// lexicographically follows the order the ids were minted in.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(String);

impl JobId {
    /// Mints a fresh identifier.
    pub fn new() -> Self {
        Self(Uuid::now_v7().to_string())
    }

    /// Borrows the identifier as its hyphenated string form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A job's lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// The job is registered but its future has not started.
    Pending,
    /// The future is being polled.
    Running,
    /// The future returned `Ok(output)`.
    Completed,
    /// The future returned `Err(error)`.
    Failed,
}

impl JobStatus {
    /// Reports whether the status will not change again.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// A snapshot of one job. Every read through the manager yields a fresh
/// copy; mutating it does not affect the job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    /// The job's identifier, matching the [`JobId`] returned by submit.
    pub id: JobId,
    /// The caller-supplied name, for display and debugging.
    pub name: String,
    /// The lifecycle state at the time the snapshot was taken.
    pub status: JobStatus,
    /// When the job was submitted.
    pub created_at: DateTime<Utc>,
    /// When the job's future started, once it did.
    pub started_at: Option<DateTime<Utc>>,
    /// When the job reached a terminal state, once it did.
    pub finished_at: Option<DateTime<Utc>>,
    /// The value the future returned on success.
    pub output: Option<String>,
    /// The error the future returned on failure.
    pub error: Option<String>,
}

/// Errors reported by job operations.
#[derive(Debug, Error)]
pub enum JobError {
    /// No job was ever submitted under the id.
    #[error("job {id} not found")]
    NotFound {
        /// The id that was looked up.
        id: String,
    },
}
