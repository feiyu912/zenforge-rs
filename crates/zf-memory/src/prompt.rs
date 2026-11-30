//! The extraction prompt and the bounded rendering of a run for it.

use crate::digest::RunSummary;
use crate::format::single_line;

/// Asks a model for durable, reusable learnings from one run.
pub const DISTILL_PROMPT: &str = r#"You extract durable memories from one finished coding session.

Write down only what will still be true and useful in a later session:
project conventions you had to discover, commands that work or do not work
here, pitfalls and their symptoms, user preferences, and facts about the
environment. Do not record what the user asked for, what you did step by
step, or anything that only mattered during the session. Do not guess: if
something was not clearly established, leave it out. One or two sentences
per memory, self-contained, no pronouns pointing at the session.

Return JSON only, shaped exactly like this:
{"memories":[{"text":"...","tags":["..."],"citations":["..."]}]}

Citations are file paths, command lines, or event names that support the
memory. Return {"memories":[]} when the session established nothing durable."#;

/// Renders a run for the distiller with bounded sections, so a huge run cannot
/// blow the call's context.
pub fn format_summary(summary: &RunSummary) -> String {
    let mut out = String::new();
    out.push_str(&format!("## Task\n{}\n", clip(&summary.task, 2000)));
    out.push_str(&format!("\n## Result\n{}\n", clip(&summary.output, 4000)));
    if !summary.commands.is_empty() {
        out.push_str("\n## Commands run\n");
        for command in last_n(&summary.commands, 40) {
            out.push_str(&format!("- {}\n", clip(&single_line(command), 300)));
        }
    }
    if !summary.failures.is_empty() {
        out.push_str("\n## Failures observed\n");
        for failure in last_n(&summary.failures, 20) {
            out.push_str(&format!("- {}\n", clip(&single_line(failure), 300)));
        }
    }
    if !summary.files.is_empty() {
        out.push_str("\n## Files touched\n");
        for file in last_n(&summary.files, 40) {
            out.push_str(&format!("- {}\n", clip(&single_line(file), 300)));
        }
    }
    if !summary.events.trim().is_empty() {
        out.push_str(&format!(
            "\n## Event trail\n{}\n",
            clip(&summary.events, 4000)
        ));
    }
    out
}

/// Truncates text at a character boundary, marking the cut.
pub fn clip(text: &str, limit: usize) -> String {
    if limit == 0 || text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated]", &text[..end])
}

/// Returns the last `n` values, or all of them when they fit.
pub fn last_n(values: &[String], n: usize) -> &[String] {
    if n == 0 || values.len() <= n {
        return values;
    }
    &values[values.len() - n..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_is_bounded_and_labelled() {
        let summary = RunSummary {
            task: "t".repeat(10),
            output: "done".into(),
            commands: (0..50).map(|index| format!("cmd {index}")).collect(),
            events: "run.done".into(),
            ..RunSummary::default()
        };
        let rendered = format_summary(&summary);
        assert!(rendered.starts_with("## Task\n"));
        assert!(rendered.contains("## Commands run"));
        assert!(rendered.contains("cmd 49"));
        assert!(!rendered.contains("cmd 8\n"), "old commands are dropped");
        assert!(rendered.contains("## Event trail"));
        assert_eq!(last_n(&summary.commands, 2).len(), 2);
        assert!(clip("abcdef", 3).ends_with("[truncated]"));
        assert_eq!(clip("abc", 10), "abc");
    }
}
