//! Write path of [`MemoryManager`]: patch one todo inside a run.

use crate::apply::apply_patch;
use crate::error::{PlanError, PlanResult};
use crate::memory::MemoryManager;
use crate::todo::{Patch, Todo, clone_todos};

impl MemoryManager {
    /// Apply `patch` to todo `id` in `run_id` and return the whole list.
    ///
    /// The store lock is held for the read-modify-write so concurrent updates
    /// cannot interleave; the event is emitted only after the write commits.
    pub(crate) fn apply_update(
        &self,
        run_id: &str,
        id: &str,
        patch: Patch,
    ) -> PlanResult<Vec<Todo>> {
        let run_id = Self::require_run_id(run_id)?;
        let id = id.trim();
        if id.is_empty() {
            return Err(PlanError::TodoIdRequired);
        }

        let now = (self.now)();
        let updated;
        {
            let mut store = self.store()?;
            let mut todos = clone_todos(store.get(&run_id).map(Vec::as_slice).unwrap_or(&[]));
            let target = todos
                .iter_mut()
                .find(|todo| todo.id == id)
                .ok_or_else(|| PlanError::NotFound(id.to_string()))?;
            apply_patch(target, patch, now)?;
            updated = todos;
            store.insert(run_id.clone(), clone_todos(&updated));
        }
        self.emit(&run_id, &updated);
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::Manager;
    use crate::status::TodoStatus;

    #[tokio::test]
    async fn update_patches_fields_and_bumps_updated_at() {
        let manager = MemoryManager::default();
        manager.replace("run", vec![Todo::new("a")]).await.unwrap();
        let before = manager.list("run").await.unwrap()[0].updated_at;

        let patch = Patch {
            status: Some(TodoStatus::Done),
            notes: Some("ok".into()),
            ..Patch::default()
        };
        let updated = manager.update("run", " todo_1 ", patch).await.unwrap();
        assert_eq!(updated[0].status, TodoStatus::Done);
        assert_eq!(updated[0].notes, "ok");
        assert!(updated[0].updated_at >= before);
        assert_eq!(manager.list("run").await.unwrap(), updated);
    }

    #[tokio::test]
    async fn update_rejects_unknown_ids_and_invalid_patches() {
        let manager = MemoryManager::default();
        manager.replace("run", vec![Todo::new("a")]).await.unwrap();

        assert_eq!(
            manager.update("run", "", Patch::default()).await,
            Err(PlanError::TodoIdRequired)
        );
        assert_eq!(
            manager.update("run", "todo_1", Patch::default()).await,
            Err(PlanError::EmptyPatch)
        );
        let notes_only = Patch {
            notes: Some("x".into()),
            ..Patch::default()
        };
        assert_eq!(
            manager.update("run", "nope", notes_only.clone()).await,
            Err(PlanError::NotFound("nope".into()))
        );
        // A rejected patch leaves the stored list untouched.
        assert_eq!(manager.list("run").await.unwrap()[0].notes, "");
        let blank = Patch {
            content: Some("   ".into()),
            ..Patch::default()
        };
        assert_eq!(
            manager.update("run", "todo_1", blank).await,
            Err(PlanError::ContentRequired("todo_1".into()))
        );
    }
}
