//! Findings and the verdict that carries them.

use serde::{Deserialize, Serialize};

use crate::decision::{Decision, Severity};

/// One concrete problem a reviewer can point at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Finding {
    /// How much this matters.
    pub severity: Severity,
    /// The file the problem lives in, when the reviewer named one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// The line, when the reviewer named one. Zero means "not stated".
    #[serde(default, skip_serializing_if = "is_zero")]
    pub line: u32,
    /// What is wrong, on one line.
    pub issue: String,
    /// What to do instead; this is what makes a finding actionable rather
    /// than merely discouraging.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suggestion: String,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// A review's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    /// What the reviewer concluded.
    pub decision: Decision,
    /// One-paragraph context, flattened to one line by the parser.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// The problems found, worst first once parsed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    /// The reviewer that produced this verdict.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
}

impl Default for Verdict {
    fn default() -> Self {
        Self {
            decision: Decision::Comment,
            summary: String::new(),
            findings: Vec::new(),
            model: String::new(),
        }
    }
}

impl Verdict {
    /// A verdict with a decision and nothing else.
    pub fn new(decision: Decision) -> Self {
        Self {
            decision,
            ..Self::default()
        }
    }

    /// The findings that justify another turn on their own.
    pub fn blocking(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|finding| finding.severity.blocks())
            .collect()
    }

    /// Whether the run should keep working.
    ///
    /// A `request_changes` verdict always counts, even with no blocking
    /// finding, because the reviewer asked explicitly. An `approve` verdict
    /// never does: its findings are remarks.
    pub fn requests_changes(&self) -> bool {
        self.decision == Decision::RequestChanges
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(severity: Severity, issue: &str) -> Finding {
        Finding {
            severity,
            issue: issue.to_string(),
            ..Finding::default()
        }
    }

    #[test]
    fn blocking_keeps_only_high_and_critical() {
        let verdict = Verdict {
            decision: Decision::RequestChanges,
            summary: "two problems".into(),
            findings: vec![
                finding(Severity::Low, "naming"),
                finding(Severity::Critical, "deletes data"),
                finding(Severity::High, "unchecked error"),
                finding(Severity::Medium, "narrow"),
            ],
            model: "guardian".into(),
        };
        let blocking: Vec<_> = verdict
            .blocking()
            .iter()
            .map(|f| f.issue.as_str())
            .collect();
        assert_eq!(blocking, ["deletes data", "unchecked error"]);
    }

    #[test]
    fn requests_changes_follows_the_decision_only() {
        let mut verdict = Verdict::new(Decision::RequestChanges);
        assert!(verdict.requests_changes());
        verdict.findings.push(finding(Severity::Critical, "boom"));
        assert!(verdict.requests_changes());

        // An approve verdict with findings is remarks, not a request.
        let approving = Verdict {
            findings: vec![finding(Severity::Critical, "boom")],
            ..Verdict::new(Decision::Approve)
        };
        assert!(!approving.requests_changes());
        assert_eq!(approving.blocking().len(), 1);
    }

    #[test]
    fn findings_serialize_without_empty_optional_fields() {
        let parsed: Finding = serde_json::from_str(r#"{"severity":"low","issue":"docs"}"#).unwrap();
        assert_eq!(parsed.path, "");
        assert_eq!(parsed.line, 0);
        let json = serde_json::to_string(&parsed).unwrap();
        assert_eq!(json, r#"{"severity":"low","issue":"docs"}"#);
    }
}
