//! Markdown rendering of a todo list.

use std::fmt::Write as _;

use crate::todo::Todo;

/// Render todos as one Markdown bullet per line.
///
/// Format: `- [status] id: content (notes)`, where the notes suffix is only
/// emitted when a todo carries notes. An empty list renders as an empty string.
pub fn format_todos(todos: &[Todo]) -> String {
    let mut out = String::new();
    for (index, todo) in todos.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        // Writing into a `String` is infallible.
        let _ = write!(out, "- [{}] {}: {}", todo.status, todo.id, todo.content);
        if todo.has_notes() {
            let _ = write!(out, " ({})", todo.notes);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::TodoStatus;

    #[test]
    fn renders_status_id_content_and_notes() {
        let mut first = Todo::new("draft the plan");
        first.id = "todo_1".into();
        first.status = TodoStatus::InProgress;
        first.notes = "halfway".into();
        let mut second = Todo::new("ship it");
        second.id = "todo_2".into();
        second.status = TodoStatus::Done;

        assert_eq!(
            format_todos(&[first, second]),
            "- [in_progress] todo_1: draft the plan (halfway)\n- [done] todo_2: ship it"
        );
    }

    #[test]
    fn empty_list_renders_empty_string() {
        assert_eq!(format_todos(&[]), "");
    }

    #[test]
    fn cancelled_and_failed_statuses_render_verbatim() {
        let mut cancelled = Todo::new("drop");
        cancelled.id = "todo_1".into();
        cancelled.status = TodoStatus::Cancelled;
        let mut failed = Todo::new("break");
        failed.id = "todo_2".into();
        failed.status = TodoStatus::Failed;
        assert_eq!(
            format_todos(&[cancelled, failed]),
            "- [cancelled] todo_1: drop\n- [failed] todo_2: break"
        );
    }
}
