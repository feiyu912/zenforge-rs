use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use zf_core::{Message, Result, RunId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointState {
    Created,
    ModelTurn,
    ToolTurn,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub run_id: RunId,
    pub seq: u64,
    pub state: CheckpointState,
    pub messages: Vec<Message>,
}

#[async_trait]
pub trait CheckpointStore: Send + Sync {
    async fn save(&self, checkpoint: &Checkpoint) -> Result<()>;
    async fn load(&self, run_id: &RunId) -> Result<Option<Checkpoint>>;

    /// Returns the latest checkpoint of every known run, most recent first.
    ///
    /// Backends that cannot list (for example an append-only custom store)
    /// keep the default of an empty list.
    async fn list(&self) -> Result<Vec<Checkpoint>> {
        Ok(Vec::new())
    }

    /// Removes every checkpoint stored for `run_id`, returning `true` when a
    /// checkpoint existed. Stores that cannot delete keep the default of
    /// `false`.
    async fn delete_run(&self, _run_id: &RunId) -> Result<bool> {
        Ok(false)
    }
}

#[derive(Default)]
pub struct MemoryCheckpointStore {
    inner: Mutex<HashMap<RunId, Checkpoint>>,
}

#[async_trait]
impl CheckpointStore for MemoryCheckpointStore {
    async fn save(&self, checkpoint: &Checkpoint) -> Result<()> {
        self.inner
            .lock()
            .await
            .insert(checkpoint.run_id.clone(), checkpoint.clone());
        Ok(())
    }

    async fn load(&self, run_id: &RunId) -> Result<Option<Checkpoint>> {
        Ok(self.inner.lock().await.get(run_id).cloned())
    }

    /// Memory checkpoints have no insertion clock, so the order is arbitrary
    /// but deterministic (by run id).
    async fn list(&self) -> Result<Vec<Checkpoint>> {
        let mut checkpoints: Vec<Checkpoint> = self.inner.lock().await.values().cloned().collect();
        checkpoints.sort_by(|a, b| b.run_id.0.cmp(&a.run_id.0));
        Ok(checkpoints)
    }

    async fn delete_run(&self, run_id: &RunId) -> Result<bool> {
        Ok(self.inner.lock().await.remove(run_id).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zf_core::Message;

    #[tokio::test]
    async fn save_then_load_roundtrips_and_overwrites() {
        let store = MemoryCheckpointStore::default();
        let run_id = RunId::new();
        let first = Checkpoint {
            run_id: run_id.clone(),
            seq: 1,
            state: CheckpointState::Created,
            messages: vec![Message::user("hi")],
        };
        store.save(&first).await.unwrap();
        assert_eq!(store.load(&run_id).await.unwrap(), Some(first));

        let second = Checkpoint {
            run_id: run_id.clone(),
            seq: 5,
            state: CheckpointState::Completed,
            messages: vec![Message::user("hi"), Message::assistant("done")],
        };
        store.save(&second).await.unwrap();
        assert_eq!(store.load(&run_id).await.unwrap(), Some(second));
        assert_eq!(store.load(&RunId::new()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn delete_run_removes_only_that_run() {
        let store = MemoryCheckpointStore::default();
        let kept = RunId::new();
        let removed = RunId::new();
        for run_id in [&kept, &removed] {
            store
                .save(&Checkpoint {
                    run_id: run_id.clone(),
                    seq: 1,
                    state: CheckpointState::Completed,
                    messages: vec![Message::user("hi")],
                })
                .await
                .unwrap();
        }

        assert!(store.delete_run(&removed).await.unwrap());
        assert_eq!(store.load(&removed).await.unwrap(), None);
        assert!(store.load(&kept).await.unwrap().is_some());
        assert!(!store.delete_run(&removed).await.unwrap());
    }
}
