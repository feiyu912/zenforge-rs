//! Deny-by-default command and tool policy engine.
//!
//! A [`RuleSet`] is a JSON document of the form
//!
//! ```json
//! {"rules": [
//!   {"decision": "allow", "match": {"command_prefix": ["git", "status"]}},
//!   {"decision": "deny",  "match": {"command_prefix": ["git", "push"]}},
//!   {"decision": "prompt", "match": {"tool_name": "shell"}}
//! ]}
//! ```
//!
//! Rules are evaluated by [`Policy`]:
//!
//! - [`Policy::evaluate_argv`] matches `command_prefix` rules against the
//!   argument vector. The rule with the **longest** matching prefix wins; on
//!   equal length the rule that appears earlier in the file wins.
//!   Metacharacters in argv entries are ordinary arguments: `evaluate_argv`
//!   judges an already-tokenised vector and never re-interprets it as shell
//!   syntax.
//! - [`Policy::evaluate_command_str`] first scans the line for unquoted shell
//!   metacharacters with [`parse_shape`]. A compound line (`&&`, `||`, `;`,
//!   `|`, `` ` ``, `$(`, `)`, `<`, `>`, `>>`, `&`, or a newline) is denied
//!   pending AST support, because a prefix rule can only vouch for the
//!   leading command. A simple line is split with shell word rules (quotes
//!   and escapes are honoured, nothing is expanded) and then evaluated by
//!   [`Policy::evaluate_argv`]. A command that cannot be split is denied:
//!   the engine fails closed.
//! - [`Policy::evaluate_tool`] matches `tool_name` rules by exact name. Tool
//!   names are not prefix-matched, so the first rule naming the tool wins.
//!
//! Anything a rule does not match is [`Decision::Deny`]. An empty rule set is
//! valid and denies every command and tool; [`Decision`] itself defaults to
//! `Deny`, so `Evaluation::default()` is also a denial with no matched rule.
//!
//! Like Codex's execpolicy, the file is a static allow/prompt/deny rule list
//! consulted before execution (see `zenforge-learn` comparison
//! `00-codex-protocol-security.md` §3), but the rules are plain JSON with
//! argv-prefix matching instead of Starlark. The Go zenforge policy
//! (`policy/file.go`) established the deny-by-default allowlist and the
//! approval-as-a-third-outcome shape this crate mirrors.

pub mod analyze;
mod engine;
mod error;
mod rule;

pub use analyze::{CommandShape, parse_shape};
pub use engine::{Evaluation, Policy};
pub use error::PolicyError;
pub use rule::{Decision, Rule, RuleMatch, RuleSet};

/// Result type for policy parsing and configuration.
pub type Result<T> = std::result::Result<T, PolicyError>;
