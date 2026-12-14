//! Error type shared by storage, distillation and the manager.

use thiserror::Error;

/// Everything that can go wrong while keeping durable memories.
#[derive(Debug, Error)]
pub enum MemoryError {
    /// A store operation ran without a root directory.
    #[error("memory store root is required")]
    MissingRoot,
    /// A scope name did not name a known scope.
    #[error("unknown memory scope {0:?} (want \"project\" or \"user\")")]
    UnknownScope(String),
    /// Distillation was requested without a model.
    #[error("memory distiller model is required")]
    MissingModel,
    /// The model answered without a JSON object.
    #[error("memory distill returned no JSON object")]
    NoJson,
    /// The model's JSON answer was malformed.
    #[error("memory distill returned invalid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    /// The model call itself failed.
    #[error("memory distill failed: {0}")]
    Model(String),
    /// Run-end memory work exceeded its budget.
    #[error("memory operation timed out")]
    Timeout,
    /// Reading or writing the memory files failed.
    #[error("memory io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, MemoryError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_scope_error_names_the_offending_value() {
        let err = MemoryError::UnknownScope("workspace".into());
        assert!(err.to_string().contains("workspace"));
        assert!(err.to_string().contains("project"));
    }
}
