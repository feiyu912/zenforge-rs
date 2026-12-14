use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::Utc;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use crate::error::{GoalError, Result};
use crate::store::{GoalStore, new_goal, sort_by_created};
use crate::types::{Goal, GoalEvent, GoalId, GoalStatus};

/// Goal store that appends every change as one JSON line and materializes
/// the latest state by folding the log in order.
pub struct JsonlGoalStore {
    path: PathBuf,
    goals: Mutex<HashMap<GoalId, Goal>>,
}

impl JsonlGoalStore {
    /// Opens the log at `path`, restoring the latest state of every goal.
    /// A missing file is treated as an empty log.
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let goals = match tokio::fs::read_to_string(&path).await {
            Ok(text) => fold_events(&text)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => return Err(GoalError::Io(error)),
        };
        Ok(Self {
            path,
            goals: Mutex::new(goals),
        })
    }

    /// Returns the path of the append-only log.
    pub fn path(&self) -> &Path {
        &self.path
    }

    async fn append_event(&self, event: &GoalEvent) -> Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut line = serde_json::to_string(event)?;
        line.push('\n');
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .await?;
        file.write_all(line.as_bytes()).await?;
        file.flush().await?;
        Ok(())
    }
}

/// Folds the JSONL text into the latest state of every goal.
fn fold_events(text: &str) -> Result<HashMap<GoalId, Goal>> {
    let mut goals = HashMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let event: GoalEvent = serde_json::from_str(line)
            .map_err(|error| GoalError::Corrupt(format!("line {}: {error}", index + 1)))?;
        apply_event(&mut goals, event)
            .map_err(|message| GoalError::Corrupt(format!("line {}: {message}", index + 1)))?;
    }
    Ok(goals)
}

fn apply_event(
    goals: &mut HashMap<GoalId, Goal>,
    event: GoalEvent,
) -> std::result::Result<(), String> {
    match event {
        GoalEvent::GoalCreated { goal } => {
            goals.insert(goal.id.clone(), goal);
        }
        GoalEvent::GoalStatusChanged {
            id,
            status,
            updated_at,
        } => {
            let goal = goals
                .get_mut(&id)
                .ok_or_else(|| format!("status change for unknown goal {id}"))?;
            goal.status = status;
            goal.updated_at = updated_at;
        }
    }
    Ok(())
}

#[async_trait]
impl GoalStore for JsonlGoalStore {
    async fn create(&self, objective: &str) -> Result<Goal> {
        let goal = new_goal(objective)?;
        let event = GoalEvent::GoalCreated { goal: goal.clone() };
        let mut goals = self.goals.lock().await;
        self.append_event(&event).await?;
        goals.insert(goal.id.clone(), goal.clone());
        Ok(goal)
    }

    async fn update_status(&self, id: &GoalId, status: GoalStatus) -> Result<Goal> {
        let mut goals = self.goals.lock().await;
        let goal = goals
            .get_mut(id)
            .ok_or_else(|| GoalError::NotFound(id.clone()))?;
        let updated_at = Utc::now().max(goal.created_at);
        let event = GoalEvent::GoalStatusChanged {
            id: id.clone(),
            status,
            updated_at,
        };
        self.append_event(&event).await?;
        goal.status = status;
        goal.updated_at = updated_at;
        Ok(goal.clone())
    }

    async fn get(&self, id: &GoalId) -> Result<Option<Goal>> {
        Ok(self.goals.lock().await.get(id).cloned())
    }

    async fn list(&self) -> Result<Vec<Goal>> {
        let goals = self.goals.lock().await;
        Ok(sort_by_created(goals.values().cloned().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryGoalStore;

    #[tokio::test]
    async fn jsonl_reopen_folds_memory_store_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.jsonl");

        // Build the data through the in-memory store, then write the
        // equivalent event log by hand.
        let memory = MemoryGoalStore::new();
        let first = memory.create("first objective").await.unwrap();
        let second = memory.create("second objective").await.unwrap();
        let blocked = memory
            .update_status(&first.id, GoalStatus::Blocked)
            .await
            .unwrap();

        let events = [
            GoalEvent::GoalCreated {
                goal: first.clone(),
            },
            GoalEvent::GoalCreated {
                goal: second.clone(),
            },
            GoalEvent::GoalStatusChanged {
                id: blocked.id.clone(),
                status: blocked.status,
                updated_at: blocked.updated_at,
            },
        ];
        let mut text = String::new();
        for event in &events {
            text.push_str(&serde_json::to_string(event).unwrap());
            text.push('\n');
        }
        tokio::fs::write(&path, text).await.unwrap();

        let reopened = JsonlGoalStore::open(&path).await.unwrap();
        assert_eq!(reopened.get(&first.id).await.unwrap(), Some(blocked));
        assert_eq!(reopened.get(&second.id).await.unwrap(), Some(second));
        assert_eq!(reopened.list().await.unwrap(), memory.list().await.unwrap());
    }

    #[tokio::test]
    async fn jsonl_event_lines_have_the_documented_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.jsonl");
        let store = JsonlGoalStore::open(&path).await.unwrap();

        let goal = store.create("keep the log append-only").await.unwrap();
        store
            .update_status(&goal.id, GoalStatus::Blocked)
            .await
            .unwrap();

        let text = tokio::fs::read_to_string(&path).await.unwrap();
        assert!(text.ends_with('\n'));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);

        let created: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(created["type"], "goal_created");
        assert_eq!(created["goal"]["id"], goal.id.0);
        assert_eq!(created["goal"]["objective"], "keep the log append-only");
        assert_eq!(created["goal"]["status"], "active");
        assert!(created["goal"]["created_at"].is_string());
        assert!(created["goal"]["updated_at"].is_string());

        let changed: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(changed["type"], "goal_status_changed");
        assert_eq!(changed["id"], goal.id.0);
        assert_eq!(changed["status"], "blocked");
        assert!(changed["updated_at"].is_string());

        // Reopening replays both lines into the same latest state.
        drop(store);
        let reopened = JsonlGoalStore::open(&path).await.unwrap();
        let restored = reopened.get(&goal.id).await.unwrap().unwrap();
        assert_eq!(restored.status, GoalStatus::Blocked);
        assert_eq!(reopened.list().await.unwrap(), vec![restored]);
    }

    #[tokio::test]
    async fn jsonl_update_missing_goal_returns_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlGoalStore::open(dir.path().join("goals.jsonl"))
            .await
            .unwrap();
        let missing = GoalId::new();
        let error = store
            .update_status(&missing, GoalStatus::Complete)
            .await
            .unwrap_err();
        assert!(matches!(&error, GoalError::NotFound(id) if id == &missing));
        assert!(!store.path().exists());
    }

    #[tokio::test]
    async fn jsonl_open_missing_file_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("goals.jsonl");
        let store = JsonlGoalStore::open(&path).await.unwrap();
        assert!(store.list().await.unwrap().is_empty());
        assert!(store.get(&GoalId::new()).await.unwrap().is_none());
    }
}
