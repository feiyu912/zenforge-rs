//! Error type shared by discovery and expansion.

use std::path::PathBuf;

/// Everything that can go wrong loading or expanding a command.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// Filesystem failure while reading a catalog or a definition.
    #[error("io error at {path}: {source}")]
    Io {
        /// The path the failure happened at.
        path: PathBuf,
        /// Underlying filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// A definition could not be understood.
    #[error("{path}: {msg}")]
    Parse {
        /// File the definition came from, when known.
        path: PathBuf,
        /// Human-readable reason.
        msg: String,
    },
    /// A referenced path vanished or was never there.
    #[error("command file {path} is missing")]
    MissingFile {
        /// The missing path.
        path: PathBuf,
    },
    /// An `@path` include exceeded the byte budget.
    #[error("cannot include {reference:?}: {size} bytes, over the {limit} byte limit")]
    IncludeTooLarge {
        /// The reference as written in the body.
        reference: String,
        /// Observed size in bytes.
        size: u64,
        /// Configured budget.
        limit: usize,
    },
    /// An `@path` include pointed outside the workspace.
    #[error("cannot include {reference:?}: it is outside the workspace")]
    IncludeOutsideWorkspace {
        /// The reference as written in the body.
        reference: String,
    },
    /// A name resolved to nothing in the catalog.
    #[error("unknown command {name:?}")]
    UnknownCommand {
        /// The name that was looked up.
        name: String,
    },
    /// Expansion produced no text.
    #[error("/{name} expanded to nothing")]
    EmptyExpansion {
        /// Name of the command.
        name: String,
    },
    /// An inline shell expression failed or was not permitted.
    #[error("inline shell {expression:?} failed: {msg}")]
    Bash {
        /// The expression that was attempted.
        expression: String,
        /// Why it failed.
        msg: String,
    },
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, CommandError>;

impl CommandError {
    /// Build an [`CommandError::Io`] with context.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// Build an [`CommandError::Parse`] with context.
    pub fn parse(path: impl Into<PathBuf>, msg: impl Into<String>) -> Self {
        Self::Parse {
            path: path.into(),
            msg: msg.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_error_displays_path_and_reason() {
        let err = CommandError::parse("a/b.md", "empty body");
        assert_eq!(err.to_string(), "a/b.md: empty body");
    }

    #[test]
    fn include_too_large_reports_size_and_limit() {
        let err = CommandError::IncludeTooLarge {
            reference: "big.txt".into(),
            size: 40,
            limit: 8,
        };
        let text = err.to_string();
        assert!(text.contains("big.txt"), "{text}");
        assert!(text.contains("8 byte limit"), "{text}");
    }
}
