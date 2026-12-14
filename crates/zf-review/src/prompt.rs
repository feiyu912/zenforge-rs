//! Rendering the review input for a model.

use crate::request::Request;
use crate::text::{clip, dedupe, last_n, single_line};

/// Asks for an adversarial but concrete review.
///
/// The reviewer's job is to find what is wrong, not to praise, and every
/// finding must say what to do instead.
pub const REVIEW_PROMPT: &str = r#"You review another agent's finished work, adversarially.

Your job is to find what is wrong, not to praise. Read the task, the final
answer, and the diff of every file the run changed. Look for correctness
bugs, unhandled failure paths, security problems, tests that do not test
what they claim, and changes that do not do what the task asked.

Rules:
- Report only problems you can point at. No style opinions, no speculation
  about code you were not shown, and no restating the diff.
- Every finding must be actionable: say what to change.
- If the work is sound, say so and return no findings. Inventing a
  complaint to look useful is worse than approving.
- Severity is critical (data loss, security, broken build), high (wrong
  behaviour in a normal path), medium (a real but narrow problem), or low
  (worth mentioning, not worth another turn).

Return JSON only, shaped exactly like this:
{"decision":"approve|request_changes|comment","summary":"...","findings":[{"severity":"high","path":"src/x.rs","line":42,"issue":"...","suggestion":"..."}]}

Use decision "request_changes" only when the run must keep working."#;

/// Renders the review input with bounded sections, so a large diff cannot
/// silently crowd out the task.
pub fn format_request(request: &Request) -> String {
    let mut out = String::new();
    out.push_str("## Task\n");
    out.push_str(&clip(&request.task, 2_000));
    out.push('\n');

    out.push_str("\n## Final answer\n");
    out.push_str(&clip(&request.output, 3_000));
    out.push('\n');

    if !request.files.is_empty() {
        out.push_str("\n## Files changed\n");
        let files = dedupe(&request.files);
        let files = tail(&files, 60);
        for file in files {
            out.push_str("- ");
            out.push_str(&single_line(file));
            out.push('\n');
        }
    }

    if !request.commands.is_empty() {
        out.push_str("\n## Commands run\n");
        for command in last_n(&request.commands, 30) {
            out.push_str("- ");
            out.push_str(&clip(&single_line(command), 300));
            out.push('\n');
        }
    }

    if !request.failures.is_empty() {
        out.push_str("\n## Failures observed\n");
        for failure in last_n(&request.failures, 15) {
            out.push_str("- ");
            out.push_str(&clip(&single_line(failure), 300));
            out.push('\n');
        }
    }

    if !request.diff.trim().is_empty() {
        out.push_str("\n## Diff\n");
        out.push_str(&clip(&request.diff, 20_000));
        out.push('\n');
    }

    out
}

fn tail<'a>(values: &'a [&'a str], n: usize) -> &'a [&'a str] {
    if values.len() <= n {
        return values;
    }
    &values[values.len() - n..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_carries_every_section() {
        let request = Request {
            run_id: "run-1".into(),
            task: "fix the build".into(),
            output: "fixed".into(),
            files: vec!["src/main.rs".into()],
            diff: "--- a/src/main.rs\n+++ b/src/main.rs\n".into(),
            commands: vec!["cargo test".into()],
            failures: vec!["boom".into()],
        };
        let rendered = format_request(&request);
        for want in [
            "## Task",
            "fix the build",
            "## Final answer",
            "## Files changed",
            "- src/main.rs",
            "## Commands run",
            "## Failures observed",
            "## Diff",
            "+++ b/src/main.rs",
        ] {
            assert!(rendered.contains(want), "missing {want:?} in {rendered}");
        }
    }

    #[test]
    fn empty_sections_are_omitted() {
        let rendered = format_request(&Request::new("only a task"));
        assert!(rendered.contains("## Task"));
        assert!(!rendered.contains("## Files changed"));
        assert!(!rendered.contains("## Diff"));
    }

    #[test]
    fn a_huge_request_is_bounded_and_deduplicated() {
        let mut request = Request {
            task: "t".repeat(5_000),
            output: "o".repeat(5_000),
            diff: "d".repeat(30_000),
            ..Request::default()
        };
        for _ in 0..100 {
            request.files.push("/file".into());
            request.commands.push("cargo test".into());
            request.failures.push("boom".into());
        }
        let rendered = format_request(&request);
        assert!(rendered.len() < 40_000, "rendered {} bytes", rendered.len());
        assert!(rendered.contains("[truncated]"));
        assert_eq!(rendered.matches("- /file").count(), 1);
        // Commands are not deduplicated, only bounded to the last thirty.
        assert_eq!(rendered.matches("- cargo test").count(), 30);
    }
}
