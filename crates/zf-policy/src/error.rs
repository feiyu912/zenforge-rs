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

    /// A command line could not be split into shell words (for example an
    /// unterminated quote). Exploring this error with
    /// [`crate::Policy::try_evaluate_command_str`] is optional; the
    /// infallible evaluator treats it as a denial.
    #[error("failed to parse shell command: {0}")]
    ShellParse(#[from] shell_words::ParseError),

    /// A command line contains unquoted shell metacharacters (`&&`, `||`,
    /// `;`, `|`, `` ` ``, `$(`, `)`, `<`, `>`, `>>`, `&`, or a newline).
    /// Compound shell commands are rejected pending AST support: an
    /// argv-prefix rule can only vouch for the leading command, never for
    /// what a compound line would actually run, so the engine fails closed.
    #[error("compound shell commands rejected pending AST support (found {operators:?})")]
    CompoundCommand {
        /// Operators found outside quotes, in first-seen order.
        operators: Vec<&'static str>,
    },
}
