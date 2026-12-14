//! Guardian enforcement: what an adverse verdict does to a run.

use std::sync::Arc;
use std::time::Duration;

use crate::finding::Verdict;
use crate::format::format_findings;
use crate::mode::Mode;
use crate::request::Request;
use crate::reviewer::Reviewer;

/// Default bound on one review.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// One review outcome, with the rendering the caller needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardianResult {
    /// What the reviewer concluded; a failed review is reported here, never
    /// as an approval.
    pub verdict: Verdict,
    /// The text to hand the agent when the verdict is enforced; empty when
    /// the run may finish.
    pub instruction: String,
    /// Whether the verdict is being acted on.
    pub enforced: bool,
    /// Whether a review was attempted at all. Distinguishes "not configured"
    /// from "reviewed and approved".
    pub reviewed: bool,
}

/// Runs a reviewer over a finished run.
#[derive(Default)]
pub struct Guardian {
    /// Produces the verdict. Required for a configured guardian.
    pub reviewer: Option<Arc<dyn Reviewer>>,
    /// Decides whether an adverse verdict blocks the stop.
    pub mode: Mode,
    /// Bounds one review; `None` uses [`DEFAULT_TIMEOUT`].
    pub timeout: Option<Duration>,
    /// Caps the findings kept from a verdict; zero keeps them all.
    pub max_findings: usize,
    /// Bounds the instruction rendered for the agent; zero uses the format
    /// module's default.
    pub findings_budget: usize,
}

impl Guardian {
    /// A guardian for `reviewer` in `mode`.
    pub fn new(reviewer: Arc<dyn Reviewer>, mode: Mode) -> Self {
        Self {
            reviewer: Some(reviewer),
            mode,
            ..Self::default()
        }
    }

    /// Whether the guardian will review anything.
    pub fn configured(&self) -> bool {
        self.reviewer.is_some() && self.mode != Mode::Off
    }

    /// Reviews, then decides what the run must do.
    ///
    /// The returned flag is whether the run is blocked: only an enforcing
    /// guardian acting on a `request_changes` verdict sets it. A guardian
    /// that is not configured, approves, or fails to get an answer never
    /// blocks, and [`GuardianResult::reviewed`] separates those cases.
    pub async fn review(&self, request: &Request) -> (GuardianResult, bool) {
        let Some(reviewer) = self.reviewer.as_ref().filter(|_| self.configured()) else {
            return (GuardianResult::default(), false);
        };

        let timeout = self.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let verdict = match tokio::time::timeout(timeout, reviewer.review(request)).await {
            Ok(Ok(verdict)) => verdict,
            // A failed review is neither an approval nor a block: report it
            // and let the run finish, because a broken reviewer must not hold
            // the agent hostage.
            Ok(Err(error)) => {
                return (failed(format!("review failed: {error}")), false);
            }
            Err(_) => {
                let summary = format!("review failed: timed out after {}s", timeout.as_secs());
                return (failed(summary), false);
            }
        };

        let mut verdict = verdict;
        if self.max_findings > 0 {
            verdict.findings.truncate(self.max_findings);
        }
        let mut result = GuardianResult {
            reviewed: true,
            ..GuardianResult::default()
        };
        if self.mode == Mode::Enforce && verdict.requests_changes() {
            result.instruction = format_findings(&verdict, self.findings_budget);
            result.enforced = true;
        }
        result.verdict = verdict;
        let blocked = result.enforced;
        (result, blocked)
    }
}

fn failed(summary: String) -> GuardianResult {
    GuardianResult {
        verdict: Verdict {
            summary,
            ..Verdict::default()
        },
        reviewed: true,
        ..GuardianResult::default()
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::decision::Decision;
    use crate::error::{Result, ReviewError};
    use crate::finding::Finding;
    use crate::reviewer::ModelReviewer;
    use zf_model::{CompletionResponse, FakeModel};

    fn model_reviewer(json: &str) -> Arc<dyn Reviewer> {
        Arc::new(ModelReviewer::new(Arc::new(FakeModel::new(vec![
            CompletionResponse::text(json),
        ]))))
    }

    #[tokio::test]
    async fn enforce_blocks_and_report_does_not() {
        let json = r#"{"decision":"request_changes","summary":"nope","findings":[{"severity":"critical","issue":"deletes user data"}]}"#;
        let enforcing = Guardian::new(model_reviewer(json), Mode::Enforce);
        let (result, blocked) = enforcing.review(&Request::new("t")).await;
        assert!(result.reviewed && result.enforced && blocked);
        assert!(result.instruction.contains("deletes user data"));
        assert_eq!(result.verdict.decision, Decision::RequestChanges);

        let reporting = Guardian::new(model_reviewer(json), Mode::Report);
        let (result, blocked) = reporting.review(&Request::new("t")).await;
        assert!(result.reviewed && !result.enforced && !blocked);
        assert!(result.instruction.is_empty());
    }

    #[tokio::test]
    async fn an_approval_or_an_unconfigured_guardian_never_blocks() {
        let approving = Guardian::new(model_reviewer(r#"{"decision":"approve"}"#), Mode::Enforce);
        let (result, blocked) = approving.review(&Request::default()).await;
        assert!(result.reviewed && !blocked);

        let (result, blocked) = Guardian::default().review(&Request::default()).await;
        assert!(!result.reviewed && !blocked);
        assert!(!Guardian::default().configured());
        assert!(!Guardian::new(model_reviewer("{}"), Mode::Off).configured());
    }

    #[tokio::test]
    async fn a_failed_review_is_reported_not_enforced() {
        struct Broken;

        #[async_trait]
        impl Reviewer for Broken {
            fn name(&self) -> &str {
                "broken"
            }

            async fn review(&self, _request: &Request) -> Result<Verdict> {
                Err(ReviewError::ChangesWithoutReason)
            }
        }

        let guardian = Guardian::new(Arc::new(Broken), Mode::Enforce);
        let (result, blocked) = guardian.review(&Request::default()).await;
        assert!(result.reviewed && !result.enforced && !blocked);
        assert!(result.verdict.summary.contains("review failed"));
    }

    #[tokio::test]
    async fn max_findings_caps_the_verdict() {
        let json = r#"{"decision":"comment","findings":[
            {"severity":"low","issue":"one"},{"severity":"low","issue":"two"}]}"#;
        let guardian = Guardian {
            max_findings: 1,
            ..Guardian::new(model_reviewer(json), Mode::Report)
        };
        let (result, _) = guardian.review(&Request::default()).await;
        assert_eq!(result.verdict.findings.len(), 1);
        assert_eq!(result.verdict.findings[0].issue, "one");
        assert_eq!(result.verdict.blocking(), Vec::<&Finding>::new());
    }
}
