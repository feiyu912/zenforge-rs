//! In-memory [`Manager`] keyed by run id.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::error::{PlanError, PlanResult};
use crate::manager::{Event, EventSink, EventType, Manager};
use crate::model::normalize;
use crate::todo::{Patch, Todo, clone_todos};

/// Injectable clock, so tests can pin timestamps.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Construction options for [`MemoryManager`].
#[derive(Default)]
pub struct MemoryConfig {
    /// Called after every successful write.
    pub sink: Option<EventSink>,
    /// Timestamp source; defaults to [`Utc::now`].
    pub now: Option<Clock>,
}

/// Process-local todo storage with no durability.
pub struct MemoryManager {
    pub(crate) todos: Mutex<HashMap<String, Vec<Todo>>>,
    pub(crate) sink: Option<EventSink>,
    pub(crate) now: Clock,
}

impl Default for MemoryManager {
    fn default() -> Self {
        Self::new(MemoryConfig::default())
    }
}

impl MemoryManager {
    /// Build a manager from `config`.
    pub fn new(config: MemoryConfig) -> Self {
        Self {
            todos: Mutex::new(HashMap::new()),
            sink: config.sink,
            now: config.now.unwrap_or_else(|| Arc::new(Utc::now)),
        }
    }

    pub(crate) fn store(&self) -> PlanResult<MutexGuard<'_, HashMap<String, Vec<Todo>>>> {
        self.todos
            .lock()
            .map_err(|_| PlanError::State("todo store lock poisoned".into()))
    }

    pub(crate) fn emit(&self, run_id: &str, todos: &[Todo]) {
        if let Some(sink) = &self.sink {
            sink(Event {
                event_type: EventType::TodoUpdated,
                run_id: run_id.to_string(),
                todos: clone_todos(todos),
            });
        }
    }

    pub(crate) fn require_run_id(run_id: &str) -> PlanResult<String> {
        let trimmed = run_id.trim();
        if trimmed.is_empty() {
            return Err(PlanError::RunIdRequired);
        }
        Ok(trimmed.to_string())
    }
}

#[async_trait]
impl Manager for MemoryManager {
    async fn list(&self, run_id: &str) -> PlanResult<Vec<Todo>> {
        let run_id = Self::require_run_id(run_id)?;
        let store = self.store()?;
        let todos = store.get(&run_id).map(Vec::as_slice).unwrap_or(&[]);
        Ok(clone_todos(todos))
    }

    async fn replace(&self, run_id: &str, todos: Vec<Todo>) -> PlanResult<Vec<Todo>> {
        let run_id = Self::require_run_id(run_id)?;
        let normalized = normalize(todos, (self.now)())?;
        {
            let mut store = self.store()?;
            store.insert(run_id.clone(), clone_todos(&normalized));
        }
        self.emit(&run_id, &normalized);
        Ok(normalized)
    }

    async fn update(&self, run_id: &str, id: &str, patch: Patch) -> PlanResult<Vec<Todo>> {
        self.apply_update(run_id, id, patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::TodoStatus;

    #[tokio::test]
    async fn replace_then_list_round_trips_normalized_todos() {
        let manager = MemoryManager::default();
        let stored = manager
            .replace("run", vec![Todo::new(" a ")])
            .await
            .unwrap();
        assert_eq!(stored[0].id, "todo_1");
        assert_eq!(stored[0].content, "a");
        assert_eq!(manager.list(" run ").await.unwrap(), stored);
        assert!(manager.list("other").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn sink_observes_every_write() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let manager = MemoryManager::new(MemoryConfig {
            sink: Some(Arc::new(move |event: Event| {
                recorder.lock().unwrap().push(event);
            })),
            now: None,
        });
        manager.replace("run", vec![Todo::new("a")]).await.unwrap();
        manager
            .update(
                "run",
                "todo_1",
                Patch {
                    status: Some(TodoStatus::Cancelled),
                    ..Patch::default()
                },
            )
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].event_type, EventType::TodoUpdated);
        assert_eq!(seen[1].todos[0].status, TodoStatus::Cancelled);
    }

    #[tokio::test]
    async fn rejects_blank_run_ids_and_empty_lists() {
        let manager = MemoryManager::default();
        assert_eq!(manager.list("  ").await, Err(PlanError::RunIdRequired));
        assert_eq!(
            manager.replace("run", Vec::new()).await,
            Err(PlanError::EmptyList)
        );
        assert_eq!(
            manager.update(" ", "todo_1", Patch::default()).await,
            Err(PlanError::RunIdRequired)
        );
    }
}
