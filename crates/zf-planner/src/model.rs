//! Normalization and querying helpers over a todo list.

use chrono::{DateTime, Utc};

use crate::error::{PlanError, PlanResult};
use crate::todo::Todo;

/// Whether every todo is terminal; an empty list is *not* complete.
pub fn all_terminal(todos: &[Todo]) -> bool {
    !todos.is_empty() && todos.iter().all(Todo::is_terminal)
}

/// First todo that still needs work, in list order.
pub fn first_non_terminal(todos: &[Todo]) -> Option<&Todo> {
    todos.iter().find(|todo| !todo.is_terminal())
}

/// Next unused `todo_N` id starting at `start` (1-based).
fn next_free_id(start: usize, taken: &[String]) -> String {
    let mut candidate = start;
    loop {
        let id = format!("todo_{candidate}");
        if !taken.contains(&id) {
            return id;
        }
        candidate += 1;
    }
}

/// Trim fields, assign ids and timestamps, then validate the result.
///
/// Whitespace-only ids are replaced with the first free `todo_N` id, where
/// `N` starts at the todo's 1-based position. Every `updated_at` is set to
/// `now`; `created_at` is only filled when it is unset.
pub fn normalize(todos: Vec<Todo>, now: DateTime<Utc>) -> PlanResult<Vec<Todo>> {
    if todos.is_empty() {
        return Err(PlanError::EmptyList);
    }

    let mut taken: Vec<String> = Vec::with_capacity(todos.len());
    for todo in &todos {
        let id = todo.id.trim();
        if id.is_empty() {
            continue;
        }
        if taken.iter().any(|seen| seen == id) {
            return Err(PlanError::DuplicateId(id.to_string()));
        }
        taken.push(id.to_string());
    }

    let mut out = Vec::with_capacity(todos.len());
    for (index, mut todo) in todos.into_iter().enumerate() {
        todo.id = todo.id.trim().to_string();
        if todo.id.is_empty() {
            todo.id = next_free_id(index + 1, &taken);
            taken.push(todo.id.clone());
        }
        todo.content = todo.content.trim().to_string();
        if todo.content.is_empty() {
            return Err(PlanError::ContentRequired(todo.id));
        }
        if !todo.status.is_valid() {
            return Err(PlanError::InvalidStatus(todo.status.to_string()));
        }
        if todo.created_at.is_none() {
            todo.created_at = Some(now);
        }
        todo.updated_at = Some(now);
        out.push(todo);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::TodoStatus;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
    }

    #[test]
    fn terminal_queries_ignore_non_terminal_todos() {
        let mut done = Todo::new("done");
        done.status = TodoStatus::Done;
        let mut failed = Todo::new("failed");
        failed.status = TodoStatus::Failed;
        let mut open = Todo::new("open");
        open.status = TodoStatus::InProgress;

        assert!(!all_terminal(&[]), "empty lists are not complete");
        assert!(all_terminal(&[done.clone(), failed.clone()]));
        assert!(!all_terminal(&[done.clone(), open.clone()]));

        assert!(first_non_terminal(&[]).is_none());
        assert_eq!(
            first_non_terminal(&[done.clone(), open.clone()]).map(|t| t.content.as_str()),
            Some("open")
        );
        assert!(first_non_terminal(&[done, failed]).is_none());
    }

    #[test]
    fn normalize_fills_ids_status_and_timestamps() {
        let todos = vec![Todo::new(" first "), Todo::new("second")];
        let out = normalize(todos, now()).unwrap();
        assert_eq!(out[0].id, "todo_1");
        assert_eq!(out[0].content, "first");
        assert_eq!(out[1].id, "todo_2");
        assert_eq!(out[0].status, TodoStatus::Pending);
        assert_eq!(out[0].created_at, Some(now()));
        assert_eq!(out[1].updated_at, Some(now()));
    }

    #[test]
    fn normalize_keeps_known_ids_and_skips_collisions() {
        let mut explicit = Todo::new("kept");
        explicit.id = " todo_2 ".into();
        let out = normalize(vec![explicit, Todo::new("auto")], now()).unwrap();
        assert_eq!(out[0].id, "todo_2");
        // The second todo starts its search at `todo_2`, which is taken.
        assert_eq!(out[1].id, "todo_3");
    }

    #[test]
    fn normalize_preserves_created_at_on_update() {
        let earlier = Utc.with_ymd_and_hms(2020, 5, 6, 7, 8, 9).unwrap();
        let mut todo = Todo::new("age");
        todo.created_at = Some(earlier);
        let out = normalize(vec![todo], now()).unwrap();
        assert_eq!(out[0].created_at, Some(earlier));
        assert_eq!(out[0].updated_at, Some(now()));
    }

    #[test]
    fn normalize_rejects_empty_duplicate_and_blank_content() {
        assert_eq!(normalize(Vec::new(), now()), Err(PlanError::EmptyList));

        let mut dup_a = Todo::new("a");
        dup_a.id = "x".into();
        let mut dup_b = Todo::new("b");
        dup_b.id = "x".into();
        assert_eq!(
            normalize(vec![dup_a, dup_b], now()),
            Err(PlanError::DuplicateId("x".into()))
        );

        assert!(matches!(
            normalize(vec![Todo::new("   ")], now()),
            Err(PlanError::ContentRequired(_))
        ));
    }
}
