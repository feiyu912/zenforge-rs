//! Validation and application of a [`Patch`] to one todo.

use chrono::{DateTime, Utc};

use crate::error::{PlanError, PlanResult};
use crate::todo::{Patch, Todo};

/// Validate `patch`, apply it to `todo`, and stamp `updated_at`.
///
/// Content is trimmed and must stay non-empty; status and emptiness are
/// rejected before any field is written, so a failed patch never half-applies.
pub fn apply_patch(todo: &mut Todo, patch: Patch, now: DateTime<Utc>) -> PlanResult<()> {
    if patch.is_empty() {
        return Err(PlanError::EmptyPatch);
    }
    if let Some(status) = patch.status
        && !status.is_valid()
    {
        return Err(PlanError::InvalidStatus(status.to_string()));
    }
    let content = match &patch.content {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(PlanError::ContentRequired(todo.id.clone()));
            }
            Some(trimmed.to_string())
        }
        None => None,
    };
    if let Some(content) = content {
        todo.content = content;
    }
    if let Some(status) = patch.status {
        todo.status = status;
    }
    if let Some(notes) = patch.notes {
        todo.notes = notes;
    }
    if let Some(meta) = patch.meta {
        todo.meta = Some(meta);
    }
    todo.updated_at = Some(now);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::TodoStatus;
    use chrono::TimeZone;
    use serde_json::{Map, Value};

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
    }

    #[test]
    fn applies_every_field() {
        let mut todo = Todo::new("old");
        todo.id = "todo_1".into();
        let patch = Patch {
            content: Some("  new  ".into()),
            status: Some(TodoStatus::Done),
            notes: Some("ok".into()),
            meta: Some(Map::from_iter([("k".to_string(), Value::from(1))])),
        };
        apply_patch(&mut todo, patch, now()).unwrap();
        assert_eq!(todo.content, "new");
        assert_eq!(todo.status, TodoStatus::Done);
        assert_eq!(todo.notes, "ok");
        assert_eq!(
            todo.meta.as_ref().and_then(|m| m.get("k")),
            Some(&Value::from(1))
        );
        assert_eq!(todo.updated_at, Some(now()));
    }

    #[test]
    fn rejects_empty_and_blank_patches_without_mutating() {
        let mut todo = Todo::new("keep");
        assert_eq!(
            apply_patch(&mut todo, Patch::default(), now()),
            Err(PlanError::EmptyPatch)
        );
        let blank = Patch {
            content: Some("   ".into()),
            ..Patch::default()
        };
        assert_eq!(
            apply_patch(&mut todo, blank, now()),
            Err(PlanError::ContentRequired(String::new()))
        );
        assert_eq!(todo.content, "keep");
        assert!(todo.updated_at.is_none());
    }
}
