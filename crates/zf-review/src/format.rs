//! Sorting, counting and rendering a verdict.

use std::collections::BTreeMap;

use crate::finding::{Finding, Verdict};

/// Budget used when a caller does not set one for [`format_findings`].
pub const DEFAULT_FINDINGS_BUDGET: usize = 4000;

/// Orders findings worst first, then by path and line, so a rendered review
/// leads with what matters and is stable for a given verdict.
pub fn sort_findings(findings: &mut [Finding]) {
    findings.sort_by(|left, right| {
        left.severity
            .rank()
            .cmp(&right.severity.rank())
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.line.cmp(&right.line))
    });
}

/// Counts findings by severity name, for logs and events.
pub fn severity_counts(verdict: &Verdict) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for finding in &verdict.findings {
        *counts.entry(finding.severity.as_str()).or_insert(0) += 1;
    }
    counts
}

/// Renders a verdict as an instruction for the agent: the next thing to fix.
///
/// The output is a bounded injection, not a dump, so a verbose reviewer
/// cannot flood the next turn.
pub fn format_findings(verdict: &Verdict, budget: usize) -> String {
    let budget = if budget == 0 {
        DEFAULT_FINDINGS_BUDGET
    } else {
        budget
    };
    let mut out = String::from(
        "An independent review of your work found problems that must be fixed before you finish:\n",
    );
    if !verdict.summary.is_empty() {
        out.push('\n');
        out.push_str(&verdict.summary);
        out.push('\n');
    }
    for finding in &verdict.findings {
        let line = render_finding(finding);
        if out.len() + line.len() > budget {
            out.push_str("\n- [more findings omitted: the review exceeded its size budget]");
            break;
        }
        out.push_str(&line);
    }
    out
}

fn render_finding(finding: &Finding) -> String {
    let mut line = String::from("\n- ");
    if !finding.path.is_empty() {
        line.push_str(&finding.path);
        if finding.line > 0 {
            line.push(':');
            line.push_str(&finding.line.to_string());
        }
        line.push_str(": ");
    }
    line.push('[');
    line.push_str(finding.severity.as_str());
    line.push_str("] ");
    line.push_str(&finding.issue);
    if !finding.suggestion.is_empty() {
        line.push_str(" -> ");
        line.push_str(&finding.suggestion);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::{Decision, Severity};
    use crate::finding::Finding;

    fn finding(severity: Severity, path: &str, line: u32, issue: &str) -> Finding {
        Finding {
            severity,
            path: path.into(),
            line,
            issue: issue.into(),
            suggestion: String::new(),
        }
    }

    #[test]
    fn sorting_is_worst_first_then_path_then_line() {
        let mut findings = vec![
            finding(Severity::Low, "b.rs", 1, "low-b"),
            finding(Severity::High, "z.rs", 4, "high-z"),
            finding(Severity::Critical, "m.rs", 9, "crit-m"),
            finding(Severity::High, "a.rs", 7, "high-a7"),
            finding(Severity::High, "a.rs", 3, "high-a3"),
            finding(Severity::Info, "a.rs", 1, "info-a"),
        ];
        sort_findings(&mut findings);
        let order: Vec<_> = findings.iter().map(|f| f.issue.as_str()).collect();
        assert_eq!(
            order,
            ["crit-m", "high-a3", "high-a7", "high-z", "low-b", "info-a"]
        );
    }

    #[test]
    fn findings_render_as_actions_and_stay_bounded() {
        let verdict = Verdict {
            decision: Decision::RequestChanges,
            summary: "two problems".into(),
            findings: vec![
                Finding {
                    suggestion: "defer close".into(),
                    ..finding(Severity::High, "a.rs", 12, "leaks the file")
                },
                finding(Severity::Medium, "", 0, &"x".repeat(500)),
            ],
            model: String::new(),
        };
        let rendered = format_findings(&verdict, 0);
        assert!(rendered.contains("must be fixed before you finish"));
        assert!(rendered.contains("a.rs:12"));
        assert!(rendered.contains("-> defer close"));
        assert!(rendered.contains("[medium] xxx"));

        let tight = format_findings(&verdict, 200);
        assert!(tight.contains("omitted"), "tight = {tight}");
        assert!(tight.len() < 400);
    }

    #[test]
    fn counts_are_stable_per_severity() {
        let verdict = Verdict {
            findings: vec![
                finding(Severity::High, "a", 1, "one"),
                finding(Severity::High, "b", 1, "two"),
                finding(Severity::Low, "c", 1, "three"),
            ],
            ..Verdict::new(Decision::Comment)
        };
        let counts = severity_counts(&verdict);
        assert_eq!(counts.get("high"), Some(&2));
        assert_eq!(counts.get("low"), Some(&1));
        assert_eq!(counts.get("critical"), None);
    }
}
