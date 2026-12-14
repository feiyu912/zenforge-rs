//! Reading a reviewer's JSON answer.

use serde::Deserialize;

use crate::decision::{Decision, Severity};
use crate::error::{Result, ReviewError};
use crate::finding::{Finding, Verdict};
use crate::format::sort_findings;
use crate::text::{clip, single_line};

/// The reviewer's JSON answer, before names are validated.
#[derive(Debug, Deserialize)]
struct WireVerdict {
    #[serde(default)]
    decision: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    findings: Vec<WireFinding>,
}

#[derive(Debug, Deserialize)]
struct WireFinding {
    #[serde(default)]
    severity: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    line: i64,
    #[serde(default)]
    issue: String,
    #[serde(default)]
    suggestion: String,
}

/// Reads a reviewer's JSON.
///
/// A malformed verdict is an error, never an approval: a reviewer that failed
/// to answer must not be read as "looks good". A fenced code block and
/// surrounding prose are tolerated, because models add them.
pub fn parse_verdict(output: &str) -> Result<Verdict> {
    let mut text = output.trim();
    if let Some(rest) = text.strip_prefix("```") {
        if let Some(index) = rest.find('\n') {
            text = &rest[index + 1..];
        }
        let trimmed = text.trim();
        text = trimmed.strip_suffix("```").unwrap_or(trimmed);
    }

    let start = text.find('{');
    let end = text.rfind('}');
    let Some((start, end)) = start.zip(end).filter(|(start, end)| end >= start) else {
        return Err(ReviewError::NoJson(clip(text, 200)));
    };

    let wire: WireVerdict = serde_json::from_str(&text[start..=end])
        .map_err(|error| ReviewError::InvalidJson(error.to_string()))?;

    let decision = Decision::parse(&wire.decision)?;
    let mut verdict = Verdict {
        decision,
        summary: single_line(&wire.summary),
        ..Verdict::default()
    };

    for item in wire.findings {
        let issue = single_line(&item.issue);
        if issue.is_empty() {
            // A finding with no issue is not actionable, so it is dropped
            // rather than shown as an empty bullet.
            continue;
        }
        verdict.findings.push(Finding {
            severity: Severity::parse(&item.severity)?,
            path: single_line(&item.path),
            line: u32::try_from(item.line).unwrap_or(0),
            issue,
            suggestion: single_line(&item.suggestion),
        });
    }

    if verdict.decision == Decision::RequestChanges
        && verdict.findings.is_empty()
        && verdict.summary.is_empty()
    {
        return Err(ReviewError::ChangesWithoutReason);
    }

    sort_findings(&mut verdict.findings);
    Ok(verdict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reference_shape_parses() {
        let verdict = parse_verdict(
            r#"```json
            {"decision":"request_changes","summary":"missing validation","findings":[
              {"severity":"high","path":"internal/x.rs","line":42,"issue":"unchecked error\nfrom write","suggestion":"check and return it"},
              {"severity":"low","path":"README.md","issue":"docs not updated"},
              {"severity":"","issue":"medium default"}
            ]}
            ```"#,
        )
        .unwrap();

        assert_eq!(verdict.decision, Decision::RequestChanges);
        assert_eq!(verdict.summary, "missing validation");
        assert_eq!(verdict.findings.len(), 3);
        // Worst first, and multi-line issues are flattened.
        assert_eq!(verdict.findings[0].severity, Severity::High);
        assert!(!verdict.findings[0].issue.contains('\n'));
        assert_eq!(verdict.findings[1].severity, Severity::Medium);
        assert_eq!(verdict.findings[2].severity, Severity::Low);
        assert_eq!(verdict.blocking().len(), 1);
        assert!(verdict.requests_changes());
    }

    #[test]
    fn unusable_answers_are_errors() {
        for input in [
            "The code looks fine to me.",
            r#"{"decision":"approve""#,
            r#"{"decision":"maybe"}"#,
            r#"{"decision":"comment","findings":[{"severity":"cosmic","issue":"x"}]}"#,
            r#"{"decision":"request_changes"}"#,
        ] {
            assert!(parse_verdict(input).is_err(), "accepted {input:?}");
        }
    }

    #[test]
    fn an_empty_finding_is_dropped_not_fatal() {
        let verdict =
            parse_verdict(r#"{"decision":"approve","findings":[{"issue":"  "}]}"#).unwrap();
        assert!(verdict.findings.is_empty());
        assert_eq!(verdict.decision, Decision::Approve);
    }

    #[test]
    fn prose_around_the_object_is_tolerated() {
        let verdict = parse_verdict(
            "Here is my verdict:\n{\"decision\":\"LGTM\",\"summary\":\"ok\"}\nThanks!",
        )
        .unwrap();
        assert_eq!(verdict.decision, Decision::Approve);
        assert_eq!(verdict.summary, "ok");
    }
}
