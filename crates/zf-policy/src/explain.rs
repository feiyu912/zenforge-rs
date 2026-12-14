//! Structured attribution for a command-line decision.
//!
//! [`Policy::explain_command_str`](crate::Policy::explain_command_str) returns
//! an [`Explanation`] that names every sub-command the line runs, the rule
//! that judged it, and the construct that denied it, so a refusal can be
//! audited instead of taken on trust.

use serde::{Deserialize, Serialize};

use crate::{Decision, Evaluation};

/// Why the final decision was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplanationReason {
    /// The walk refused the line: a write redirect, substitution, wrapper
    /// target it could not prove, or an unrecognised node.
    Violation,
    /// No sub-command ran (an empty or comment-only line).
    Empty,
    /// The tree-sitter parser could not be started.
    ParserUnavailable,
    /// Every sub-command was judged and the strictest decision is reported.
    Evaluated,
}

/// How one sub-command or violation was judged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ExplanationEntry {
    /// A sub-command judged by [`Policy::evaluate_argv`](crate::Policy::evaluate_argv).
    Command {
        /// Logical spelling of the command, as the source wrote it.
        command: String,
        /// The argument vector the policy judged.
        argv: Vec<String>,
        /// The sub-command's own decision before aggregation.
        decision: Decision,
        /// The matching rule's index, if one matched.
        matched_rule_index: Option<usize>,
    },
    /// A construct the walk refused to prove; it denies the whole line.
    Violation {
        /// The operator or AST node that triggered the refusal.
        operator: String,
        /// Why that construct denies the line.
        reason: String,
    },
}

impl ExplanationEntry {
    /// The decision this entry alone contributes.
    pub fn decision(&self) -> Decision {
        match self {
            Self::Command { decision, .. } => *decision,
            Self::Violation { .. } => Decision::Deny,
        }
    }
}

/// The full attribution for one command line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explanation {
    /// The final `Deny > Prompt > Allow` decision for the line.
    pub decision: Decision,
    /// Why the final decision was reached.
    pub reason: ExplanationReason,
    /// Every sub-command and violation, in source order.
    pub entries: Vec<ExplanationEntry>,
    /// The strictest single entry that set `decision`, if any.
    pub decisive: Option<usize>,
}

impl Explanation {
    /// The bare decision and matched rule for callers that do not need the
    /// attribution. The returned rule index is the decisive entry's rule, or
    /// `None` when a violation (or no rule) decided the line.
    pub fn evaluation(&self) -> Evaluation {
        let matched_rule_index = match self.decisive.map(|index| &self.entries[index]) {
            Some(ExplanationEntry::Command {
                matched_rule_index, ..
            }) => *matched_rule_index,
            _ => None,
        };
        Evaluation {
            decision: self.decision,
            matched_rule_index,
        }
    }

    pub(crate) fn violation(reason: ExplanationReason) -> Self {
        Self {
            decision: Decision::Deny,
            reason,
            entries: Vec::new(),
            decisive: None,
        }
    }
}
