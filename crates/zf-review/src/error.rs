//! The single error type this crate returns.

use thiserror::Error;

/// Errors raised while reviewing work.
///
/// A failed review is never an approval, so every failure is an error the
/// caller must handle rather than a default verdict.
#[derive(Debug, Error)]
pub enum ReviewError {
    /// No model was attached to [`crate::ModelReviewer`].
    #[error("review model is required")]
    MissingModel,
    /// The model call itself failed.
    #[error("review: {0}")]
    Model(#[from] zf_core::ZfError),
    /// The answer contained no JSON object at all.
    #[error("review returned no JSON object: {0}")]
    NoJson(String),
    /// The answer contained a JSON object that was not a verdict.
    #[error("review returned invalid JSON: {0}")]
    InvalidJson(String),
    /// The verdict named a decision this crate does not know.
    #[error("unknown review decision {0:?} (want approve, request_changes, or comment)")]
    UnknownDecision(String),
    /// A finding named a severity this crate does not know.
    #[error("unknown finding severity {0:?}")]
    UnknownSeverity(String),
    /// `request_changes` arrived without a summary or any finding.
    #[error("review requested changes without saying what to change")]
    ChangesWithoutReason,
    /// A guardian mode name could not be resolved.
    #[error("unknown review mode {0:?} (want off, report, or enforce)")]
    UnknownMode(String),
}

/// Convenience alias for results carrying a [`ReviewError`].
pub type Result<T> = std::result::Result<T, ReviewError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_offending_value() {
        let error = ReviewError::UnknownDecision("maybe".into());
        assert!(error.to_string().contains("maybe"));
        assert!(error.to_string().contains("request_changes"));

        let error = ReviewError::UnknownMode("sometimes".into());
        assert!(error.to_string().contains("sometimes"));

        assert_eq!(
            ReviewError::ChangesWithoutReason.to_string(),
            "review requested changes without saying what to change"
        );
    }

    #[test]
    fn model_errors_convert_and_keep_their_cause() {
        let error: ReviewError = zf_core::ZfError::Model("down".into()).into();
        assert!(error.to_string().contains("down"));
    }
}
