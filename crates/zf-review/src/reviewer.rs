//! The reviewer abstraction and the model-backed reviewer's configuration.

use std::sync::Arc;

use async_trait::async_trait;
use zf_model::ModelClient;

use crate::error::Result;
use crate::finding::Verdict;
use crate::request::Request;

/// Token budget used when a reviewer does not set one.
pub const DEFAULT_MAX_TOKENS: u32 = 2_000;
/// Findings kept when a reviewer does not set a cap.
pub const DEFAULT_MAX_FINDINGS: usize = 20;

/// Produces a verdict for a finished run.
#[async_trait]
pub trait Reviewer: Send + Sync {
    /// Identifies the reviewer.
    fn name(&self) -> &str;

    /// Reviews the request.
    ///
    /// An error means the review did not happen, which the caller must treat
    /// as "no review" rather than "approved".
    async fn review(&self, request: &Request) -> Result<Verdict>;
}

/// Reviews with one model call; the call lives in [`crate::review_call`].
#[derive(Default)]
pub struct ModelReviewer {
    /// Performs the review. Required.
    pub model: Option<Arc<dyn ModelClient>>,
    /// Overrides [`crate::REVIEW_PROMPT`] when non-blank.
    pub prompt: Option<String>,
    /// Names the reviewer; blank uses `"model"`.
    pub label: Option<String>,
    /// Bounds the call; zero uses [`DEFAULT_MAX_TOKENS`].
    pub max_tokens: u32,
    /// Caps the findings kept; zero uses [`DEFAULT_MAX_FINDINGS`].
    pub max_findings: usize,
}

impl ModelReviewer {
    /// A reviewer backed by `model`.
    pub fn new(model: Arc<dyn ModelClient>) -> Self {
        Self {
            model: Some(model),
            ..Self::default()
        }
    }

    /// Sets the reviewer label.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The effective label: the trimmed one, or `"model"`.
    pub fn label(&self) -> &str {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or("model")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_defaults_to_model() {
        assert_eq!(ModelReviewer::default().label(), "model");
        assert_eq!(ModelReviewer::default().with_label("  ").label(), "model");
        assert_eq!(
            ModelReviewer::default().with_label(" judge ").label(),
            "judge"
        );
    }

    #[test]
    fn new_attaches_the_model_and_leaves_limits_to_defaults() {
        let reviewer = ModelReviewer::new(Arc::new(zf_model::FakeModel::new(vec![])));
        assert!(reviewer.model.is_some());
        assert_eq!(reviewer.max_tokens, 0);
        assert_eq!(reviewer.max_findings, 0);
        assert!(reviewer.prompt.is_none());
        assert_eq!(DEFAULT_MAX_TOKENS, 2_000);
        assert_eq!(DEFAULT_MAX_FINDINGS, 20);
    }
}
