//! In-memory background job manager.
//!
//! A job is a future submitted with [`JobManager::submit`]. The call
//! returns a [`JobId`] immediately while the future runs on the tokio
//! runtime; its [`JobStatus`] is observable through [`JobManager::status`],
//! [`JobManager::wait`], and [`JobManager::list`]. Nothing is persisted: a
//! job lives and dies with the manager that owns it (M9 scope).

mod job;
mod manager;

pub use job::{JobError, JobId, JobRecord, JobStatus};
pub use manager::JobManager;

/// Result type for job operations.
pub type Result<T> = std::result::Result<T, JobError>;
