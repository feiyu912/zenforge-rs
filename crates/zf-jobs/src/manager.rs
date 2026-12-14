//! The manager that submits, tracks, and awaits background jobs.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, RwLock};

use chrono::Utc;
use tokio::sync::watch;

use crate::{JobError, JobId, JobRecord, JobStatus, Result};

/// One job's record plus the channel that announces its status changes.
#[derive(Debug)]
struct Entry {
    record: JobRecord,
    status_tx: watch::Sender<JobStatus>,
}

impl Entry {
    /// Publishes a status transition to anyone waiting on the job. The
    /// stored value is replaced even when no receiver exists yet, so a
    /// late subscriber starts from the current state.
    fn announce(&self, status: JobStatus) {
        let _ = self.status_tx.send_replace(status);
    }
}

/// Submits and tracks background jobs.
///
/// The manager is cheap to clone; clones share one job table, so a clone
/// observes jobs submitted through any other clone. Jobs are in-memory
/// only: they live as long as the manager and are never persisted.
#[derive(Clone, Debug, Default)]
pub struct JobManager {
    jobs: Arc<RwLock<HashMap<JobId, Entry>>>,
}

impl JobManager {
    /// Creates a manager with no jobs.
    pub fn new() -> Self {
        Self::default()
    }

    /// Submits `future` under `name` and returns its id immediately.
    ///
    /// The future runs on the tokio runtime. Returning `Ok` stores the
    /// string as the job's output and moves it to [`JobStatus::Completed`];
    /// returning `Err` stores the string as its error and moves it to
    /// [`JobStatus::Failed`]. Between submission and completion the job is
    /// observable as [`JobStatus::Pending`] and then [`JobStatus::Running`].
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime, because the job is
    /// spawned there.
    pub fn submit<F>(&self, name: &str, future: F) -> JobId
    where
        F: Future<Output = std::result::Result<String, String>> + Send + 'static,
    {
        let id = JobId::new();
        let record = JobRecord {
            id: id.clone(),
            name: name.to_string(),
            status: JobStatus::Pending,
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            output: None,
            error: None,
        };
        let (status_tx, _) = watch::channel(JobStatus::Pending);
        // The job is registered before the task is spawned, so `status`
        // never misses a job whose id was already handed out.
        {
            let mut jobs = self.write_jobs();
            jobs.insert(id.clone(), Entry { record, status_tx });
        }
        let jobs = Arc::clone(&self.jobs);
        let job_id = id.clone();
        tokio::spawn(async move {
            mark_running(&jobs, &job_id);
            let outcome = future.await;
            finish(&jobs, &job_id, outcome);
        });
        id
    }

    /// Returns a snapshot of one job, or `None` for an unknown id.
    pub fn status(&self, id: &JobId) -> Option<JobRecord> {
        let jobs = self.read_jobs();
        jobs.get(id).map(|entry| entry.record.clone())
    }

    /// Returns snapshots of every known job, oldest first by `created_at`.
    pub fn list(&self) -> Vec<JobRecord> {
        let mut records = {
            let jobs = self.read_jobs();
            jobs.values()
                .map(|entry| entry.record.clone())
                .collect::<Vec<_>>()
        };
        // The id is a UUID v7, so it breaks `created_at` ties in submission
        // order and the sort stays deterministic.
        records.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        records
    }

    /// Waits for the job to reach a terminal state and returns its final
    /// record.
    ///
    /// # Errors
    ///
    /// Returns [`JobError::NotFound`] when no job was submitted under the
    /// id.
    pub async fn wait(&self, id: &JobId) -> Result<JobRecord> {
        // Subscribe before inspecting the table: a transition that happens
        // after this read wakes `changed()`, and one that happened before
        // it is already visible in the record.
        let mut status_rx = {
            let jobs = self.read_jobs();
            let Some(entry) = jobs.get(id) else {
                return Err(JobError::NotFound { id: id.to_string() });
            };
            if entry.record.status.is_terminal() {
                return Ok(entry.record.clone());
            }
            entry.status_tx.subscribe()
        };
        loop {
            if let Some(record) = self.terminal_record(id)? {
                return Ok(record);
            }
            if status_rx.changed().await.is_err() {
                // The sender lives inside the entry, so losing it means the
                // entry is gone; a final lookup decides the outcome.
                return match self.terminal_record(id)? {
                    Some(record) => Ok(record),
                    None => Err(JobError::NotFound { id: id.to_string() }),
                };
            }
        }
    }

    /// Returns the record when the job is terminal, `None` while it is
    /// still live, and an error when the id is unknown.
    fn terminal_record(&self, id: &JobId) -> Result<Option<JobRecord>> {
        let jobs = self.read_jobs();
        match jobs.get(id) {
            Some(entry) if entry.record.status.is_terminal() => Ok(Some(entry.record.clone())),
            Some(_) => Ok(None),
            None => Err(JobError::NotFound { id: id.to_string() }),
        }
    }

    fn read_jobs(&self) -> std::sync::RwLockReadGuard<'_, HashMap<JobId, Entry>> {
        self.jobs.read().expect("job table lock poisoned")
    }

    fn write_jobs(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<JobId, Entry>> {
        self.jobs.write().expect("job table lock poisoned")
    }
}

/// Records that the job's future has started being polled.
fn mark_running(jobs: &RwLock<HashMap<JobId, Entry>>, id: &JobId) {
    let mut jobs = jobs.write().expect("job table lock poisoned");
    let Some(entry) = jobs.get_mut(id) else {
        return;
    };
    entry.record.status = JobStatus::Running;
    entry.record.started_at = Some(Utc::now());
    entry.announce(JobStatus::Running);
}

/// Records the future's outcome and moves the job to a terminal state.
fn finish(
    jobs: &RwLock<HashMap<JobId, Entry>>,
    id: &JobId,
    outcome: std::result::Result<String, String>,
) {
    let mut jobs = jobs.write().expect("job table lock poisoned");
    let Some(entry) = jobs.get_mut(id) else {
        return;
    };
    entry.record.finished_at = Some(Utc::now());
    match outcome {
        Ok(output) => {
            entry.record.status = JobStatus::Completed;
            entry.record.output = Some(output);
        }
        Err(error) => {
            entry.record.status = JobStatus::Failed;
            entry.record.error = Some(error);
        }
    }
    entry.announce(entry.record.status);
}
