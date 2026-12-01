//! Adversarial review of finished work plus guardian enforcement.
//!
//! A reviewer model looks at what a run did and either approves it or asks for
//! changes. The review is one model call with a strict JSON verdict, and the
//! enforcement decision stays explicit: a reviewer that can silently block
//! every run is as dangerous as one that never speaks.

mod decision;
mod error;
mod finding;
mod format;
mod guardian;
mod mode;
mod parse;
mod prompt;
mod request;
mod review_call;
mod reviewer;
mod text;

pub use decision::{Decision, Severity};
pub use error::{Result, ReviewError};
pub use finding::{Finding, Verdict};
pub use format::{DEFAULT_FINDINGS_BUDGET, format_findings, severity_counts, sort_findings};
pub use guardian::{DEFAULT_TIMEOUT, Guardian, GuardianResult};
pub use mode::Mode;
pub use parse::parse_verdict;
pub use prompt::{REVIEW_PROMPT, format_request};
pub use request::Request;
pub use reviewer::{DEFAULT_MAX_FINDINGS, DEFAULT_MAX_TOKENS, ModelReviewer, Reviewer};

#[cfg(test)]
mod tests {
    use super::*;

    /// The public surface composes the way a caller uses it.
    #[tokio::test]
    async fn a_verdict_flows_from_parse_through_rendering() {
        let text = r#"{"decision":"request_changes","summary":"leak","findings":[
            {"severity":"critical","path":"src/a.rs","line":9,"issue":"file leak","suggestion":"defer"}]}"#;
        let mut verdict = parse_verdict(text).expect("valid verdict");
        sort_findings(&mut verdict.findings);
        assert_eq!(verdict.blocking().len(), 1);
        assert!(verdict.requests_changes());

        let instruction = format_findings(&verdict, 0);
        assert!(instruction.contains("src/a.rs:9"));
        assert_eq!(severity_counts(&verdict).get("critical"), Some(&1));

        let input = format_request(&Request::new("fix it"));
        assert!(input.contains("## Task"));

        let guardian = Guardian::new(std::sync::Arc::new(ModelReviewer::default()), Mode::Enforce);
        let (result, blocked) = guardian.review(&Request::new("fix it")).await;
        assert!(
            result.reviewed && !blocked,
            "a model-less reviewer cannot block"
        );
    }
}
