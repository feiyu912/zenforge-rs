/// Failure modes shared by layered configuration, requirements, instruction
/// discovery, prompt assembly and session titles.
///
/// Variants carry fully rendered messages because callers surface them
/// verbatim (and tests assert their wording).
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A document, policy or registration is invalid; the message is the
    /// operator-facing explanation.
    #[error("{0}")]
    Invalid(String),
    /// JSON serialization plumbing failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// Filesystem access failed outside a path the caller chose to ignore.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, ConfigError>;
