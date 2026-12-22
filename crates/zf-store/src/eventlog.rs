use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;
use zf_core::{EventRecord, Result, RunId, ZfError};

#[async_trait]
pub trait EventLog: Send + Sync {
    async fn append(&self, run_id: &RunId, record: &EventRecord) -> Result<()>;
    async fn read_all(&self, run_id: &RunId) -> Result<Vec<EventRecord>>;

    /// Directory holding one subdirectory per run, when this log is backed by
    /// a filesystem root. Logs without one return `None`.
    fn sessions_root(&self) -> Option<&std::path::Path> {
        None
    }
}

pub struct JsonlEventLog {
    root: PathBuf,
    /// Run directories already created on this instance. `create_dir_all` is a
    /// synchronous syscall per append otherwise; the set lets the hot append
    /// path skip it after the first event of a run.
    created: Mutex<HashSet<String>>,
}

impl JsonlEventLog {
    pub fn new(sessions_root: impl Into<PathBuf>) -> Self {
        Self {
            root: sessions_root.into(),
            created: Mutex::new(HashSet::new()),
        }
    }

    fn run_dir(&self, run_id: &RunId) -> PathBuf {
        self.root.join(&run_id.0)
    }

    /// Ensures `run_id`'s directory exists, skipping the syscall once this
    /// instance has already created it.
    async fn ensure_dir(&self, run_id: &RunId) -> Result<()> {
        {
            let created = self
                .created
                .lock()
                .map_err(|_| ZfError::Store("jsonl directory cache lock poisoned".into()))?;
            if created.contains(&run_id.0) {
                return Ok(());
            }
        }
        tokio::fs::create_dir_all(self.run_dir(run_id)).await?;
        if let Ok(mut created) = self.created.lock() {
            created.insert(run_id.0.clone());
        }
        Ok(())
    }

    pub fn events_path(&self, run_id: &RunId) -> PathBuf {
        self.run_dir(run_id).join("events.jsonl")
    }

    /// The directory holding one subdirectory per run.
    pub fn sessions_root(&self) -> &std::path::Path {
        &self.root
    }
}

#[async_trait]
impl EventLog for JsonlEventLog {
    async fn append(&self, run_id: &RunId, record: &EventRecord) -> Result<()> {
        self.ensure_dir(run_id).await?;
        let mut line = serde_json::to_string(record)?;
        line.push('\n');
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.events_path(run_id))
            .await?;
        file.write_all(line.as_bytes()).await?;
        file.flush().await?;
        Ok(())
    }

    async fn read_all(&self, run_id: &RunId) -> Result<Vec<EventRecord>> {
        let text = tokio::fs::read_to_string(self.events_path(run_id)).await?;
        let mut records = Vec::new();
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let record = serde_json::from_str(line).map_err(|error| {
                ZfError::Store(format!("events.jsonl line {}: {error}", index + 1))
            })?;
            records.push(record);
        }
        Ok(records)
    }

    fn sessions_root(&self) -> Option<&std::path::Path> {
        Some(&self.root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zf_core::{Event, RunId};

    #[tokio::test]
    async fn append_and_read_all_preserves_order() {
        let dir = tempfile::tempdir().unwrap();
        let log = JsonlEventLog::new(dir.path());
        let run_id = RunId::new();

        for seq in 0..3u64 {
            log.append(
                &run_id,
                &EventRecord::new(
                    seq,
                    Event::RunCompleted {
                        content: format!("done-{seq}"),
                    },
                ),
            )
            .await
            .unwrap();
        }

        let events = log.read_all(&run_id).await.unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );

        let text = std::fs::read_to_string(log.events_path(&run_id)).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert!(
            text.lines()
                .next()
                .unwrap()
                .contains("\"type\":\"run_completed\"")
        );
    }

    #[tokio::test]
    async fn read_all_on_missing_run_returns_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let log = JsonlEventLog::new(dir.path());
        assert!(log.read_all(&RunId::new()).await.is_err());
    }
}
