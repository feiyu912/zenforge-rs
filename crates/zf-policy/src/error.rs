//! Errors raised while loading or constructing a policy.

use std::path::PathBuf;

use thiserror::Error;

/// A failure to load, parse, or validate a policy.
#[derive(Debug, Error)]
pub enum PolicyError {
    /// The document is not valid policy JSON: malformed syntax, an unknown
    /// field, an unknown decision, or an unrecognised `match` shape.
    #[error("failed to parse policy JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// The policy file could not be read.
    #[error("failed to read policy file `{path}`: {source}", path = path.display())]
    Io {
        /// File that could not be read.
        path: PathBuf,
        /// Underlying filesystem error.
        #[source]
        source: std::io::Error,
    },

    /// A `command_prefix` rule has no arguments. An empty prefix would match
    /// every command, which is what deny-by-default exists to prevent.
    #[error("rule {index} has an empty command prefix")]
    EmptyCommandPrefix {
        /// Zero-based position of the offending rule in the file.
        index: usize,
    },

    /// A `tool_name` rule names no tool.
    #[error("rule {index} has an empty tool name")]
    EmptyToolName {
        /// Zero-based position of the offending rule in the file.
        index: usize,
    },

    /// A command line was not evaluated because its shell structure could
    /// not be proven: a write redirection, a command or process substitution,
    /// a variable expansion, a subshell or group, a shell keyword, or an
    /// unparseable line. The engine fails closed, so the evaluation is a
    /// denial; [`crate::Policy::explain_command_str`] names the exact
    /// construct and [`Explanation`](crate::Explanation) carries the reason.
    #[error("command line not provably safe: {reason}")]
    UnsafeCommand {
        /// A static description of why the line was refused.
        reason: &'static str,
    },
}
