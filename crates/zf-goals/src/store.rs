use std::collections::HashMap;

use async_trait::async_trait;
use chrono::Utc;
use tokio::sync::Mutex;

use crate::error::{GoalError, Result};
use crate::types::{Goal, GoalId, GoalStatus};

/// Append-only goal storage materialized to the latest state of each goal.
#[async_trait]
pub trait GoalStore: Send + Sync {
    /// Creates a fresh active goal with the given objective.
    async fn create(&self, objective: &str) -> Result<Goal>;
    /// Moves an existing goal to `status`, returning its updated snapshot.
    async fn update_status(&self, id: &GoalId, status: GoalStatus) -> Result<Goal>;
    /// Returns the latest snapshot of one goal, if any.
    async fn get(&self, id: &GoalId) -> Result<Option<Goal>>;
    /// Returns every known goal ordered by creation time, oldest first.
    async fn list(&self) -> Result<Vec<Goal>>;
}

/// Builds a fresh active goal from a caller-supplied objective.
pub(crate) fn new_goal(objective: &str) -> Result<Goal> {
    let objective = objective.trim();
    if objective.is_empty() {
        return Err(GoalError::EmptyObjective);
    }
    let now = Utc::now();
    Ok(Goal {
        id: GoalId::new(),
        objective: objective.to_string(),
        status: GoalStatus::Active,
        created_at: now,
        updated_at: now,
    })
}

/// Orders goals by creation time, with the id as a deterministic tie-breaker.
pub(crate) fn sort_by_created(mut goals: Vec<Goal>) -> Vec<Goal> {
    goals.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.0.cmp(&right.id.0))
    });
    goals
}

/// In-memory goal store.
#[derive(Debug, Default)]
pub struct MemoryGoalStore {
    goals: Mutex<HashMap<GoalId, Goal>>,
}

impl MemoryGoalStore {
    /// Returns an empty in-memory store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl GoalStore for MemoryGoalStore {
    async fn create(&self, objective: &str) -> Result<Goal> {
        let goal = new_goal(objective)?;
        self.goals
            .lock()
            .await
            .insert(goal.id.clone(), goal.clone());
        Ok(goal)
    }

    async fn update_status(&self, id: &GoalId, status: GoalStatus) -> Result<Goal> {
        let mut goals = self.goals.lock().await;
        let goal = goals
            .get_mut(id)
            .ok_or_else(|| GoalError::NotFound(id.clone()))?;
        goal.status = status;
        goal.updated_at = Utc::now().max(goal.created_at);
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

    #[tokio::test]
    async fn memory_create_update_get_and_list() {
        let store = MemoryGoalStore::new();
        let first = store.create("  ship the goals store  ").await.unwrap();
        assert_eq!(first.objective, "ship the goals store");
        assert_eq!(first.status, GoalStatus::Active);
        assert_eq!(first.created_at, first.updated_at);
        assert_eq!(
            uuid::Uuid::parse_str(&first.id.0)
                .unwrap()
                .get_version_num(),
            7
        );
        assert_eq!(store.get(&first.id).await.unwrap(), Some(first.clone()));

        let second = store.create("write the docs").await.unwrap();
        let blocked = store
            .update_status(&first.id, GoalStatus::Blocked)
            .await
            .unwrap();
        assert_eq!(blocked.status, GoalStatus::Blocked);
        assert!(blocked.updated_at >= blocked.created_at);
        assert_eq!(store.get(&first.id).await.unwrap(), Some(blocked.clone()));
        assert_eq!(store.get(&second.id).await.unwrap(), Some(second.clone()));

        let listed = store.list().await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0], blocked);
        assert_eq!(listed[1], second);
        for pair in listed.windows(2) {
            assert!(pair[0].created_at <= pair[1].created_at);
        }
    }

    #[tokio::test]
    async fn memory_update_missing_goal_returns_not_found() {
        let store = MemoryGoalStore::new();
        let missing = GoalId::new();
        let error = store
            .update_status(&missing, GoalStatus::Complete)
            .await
            .unwrap_err();
        assert!(matches!(&error, GoalError::NotFound(id) if id == &missing));
        assert_eq!(error.to_string(), format!("goal {missing} not found"));
        assert!(store.get(&missing).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn memory_create_rejects_empty_objective() {
        let store = MemoryGoalStore::new();
        assert!(matches!(
            store.create("   ").await.unwrap_err(),
            GoalError::EmptyObjective
        ));
        assert!(store.list().await.unwrap().is_empty());
    }
}
