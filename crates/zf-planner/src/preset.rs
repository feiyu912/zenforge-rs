//! Prompt presets for plan-then-execute runs.

/// Appended to the run input to ask for a plan only when one is needed.
pub const PLAN_PROMPT: &str = "Decide whether this request needs a plan. If it needs more than one step, call todo_write with a concise todo list now, before doing anything else, and do not give a final answer until that plan exists. If it is a question or a single-step request, answer it directly and do not create a plan.";

/// Per-task prompt template; placeholders are `{{todo_list}}`, `{{todo_id}}`
/// and `{{todo_content}}`.
pub const TASK_PROMPT_TEMPLATE: &str = "Task list:
{{todo_list}}

Current task ID: {{todo_id}}
Current task:
{{todo_content}}

Rules:
1. Work only on the current task.
2. Use tools as needed.
3. Before finishing this task, call todo_update with done, failed, or cancelled.";

/// Final-summary prompt template; placeholders are `{{input}}` and
/// `{{todo_list}}`.
pub const SUMMARY_PROMPT_TEMPLATE: &str = "Original request:
{{input}}

Final todo list:
{{todo_list}}

Provide the final user-facing summary.";

/// Fill `TASK_PROMPT_TEMPLATE` for one todo step.
pub fn task_prompt(todo_list: &str, todo_id: &str, todo_content: &str) -> String {
    TASK_PROMPT_TEMPLATE
        .replace("{{todo_list}}", todo_list)
        .replace("{{todo_id}}", todo_id)
        .replace("{{todo_content}}", todo_content)
}

/// Fill `SUMMARY_PROMPT_TEMPLATE` once every step has finished.
pub fn summary_prompt(input: &str, todo_list: &str) -> String {
    SUMMARY_PROMPT_TEMPLATE
        .replace("{{input}}", input)
        .replace("{{todo_list}}", todo_list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_prompt_mentions_the_tool_and_the_shortcut() {
        assert!(PLAN_PROMPT.contains("todo_write"));
        assert!(PLAN_PROMPT.contains("answer it directly"));
    }

    #[test]
    fn task_prompt_substitutes_all_placeholders() {
        let rendered = task_prompt("- [pending] todo_1: a", "todo_1", "a");
        assert!(rendered.contains("Current task ID: todo_1"));
        assert!(rendered.contains("Current task:\na"));
        assert!(!rendered.contains("{{"));
    }

    #[test]
    fn summary_prompt_substitutes_all_placeholders() {
        let rendered = summary_prompt("do it", "- [done] todo_1: it");
        assert!(rendered.starts_with("Original request:\ndo it"));
        assert!(rendered.contains("Final todo list:\n- [done] todo_1: it"));
        assert!(!rendered.contains("{{"));
    }
}
