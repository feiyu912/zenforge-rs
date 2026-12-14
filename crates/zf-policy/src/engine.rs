//! The evaluator: longest-prefix matching, shell-word splitting, tool names.

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::analyze::{CommandShape, parse_shape};
use crate::error::PolicyError;
use crate::rule::{Decision, Rule, RuleMatch, RuleSet};

/// The outcome of evaluating a command or tool against a [`Policy`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation {
    /// What the winning rule says, or [`Decision::Deny`] when no rule
    /// matched.
    pub decision: Decision,
    /// Zero-based position of the winning rule in the rule file, or `None`
    /// when the default denial applied.
    pub matched_rule_index: Option<usize>,
}

/// A deny-by-default policy over command prefixes and tool names.
///
/// Build one from a validated [`RuleSet`] with [`Policy::new`]. A policy
/// without a matching rule denies; there is no separate "allow anything"
/// constructor.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    rules: Vec<Rule>,
}

impl Policy {
    /// Wraps a validated rule set.
    pub fn new(rules: RuleSet) -> Self {
        Self {
            rules: rules.into_rules(),
        }
    }

    /// Builds a policy from raw rules, validating each match.
    ///
    /// # Errors
    ///
    /// Returns [`PolicyError::EmptyCommandPrefix`] or
    /// [`PolicyError::EmptyToolName`] when a rule cannot select anything.
    pub fn from_rules(rules: Vec<Rule>) -> Result<Self> {
        Ok(Self::new(RuleSet::new(rules)?))
    }

    /// The rules in file order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Reports whether the policy has no rules, i.e. denies everything.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Evaluates an argument vector against the `command_prefix` rules.
    ///
    /// A rule matches when its prefix is a leading slice of `argv`; the
    /// longest matching prefix wins, and on equal length the earlier rule
    /// wins. When nothing matches (including an empty `argv`, which only an
    /// empty prefix could match, and empty prefixes are rejected), the
    /// result is [`Decision::Deny`] with no matched rule.
    ///
    /// Shell metacharacters in `argv` entries are ordinary arguments here:
    /// the vector is assumed to be already tokenised, so `["git", "status",
    /// "&&", "rm"]` is the simple command `git` run with extra arguments,
    /// not a compound line. Use [`Policy::evaluate_command_str`] for raw
    /// command lines.
    pub fn evaluate_argv(&self, argv: &[String]) -> Evaluation {
        let mut best: Option<(usize, usize)> = None;

        for (index, rule) in self.rules.iter().enumerate() {
            let RuleMatch::CommandPrefix(prefix) = &rule.r#match else {
                continue;
            };
            // Validation rejects empty prefixes; should one ever appear here,
            // let it match nothing rather than everything.
            if prefix.is_empty() || argv.len() < prefix.len() {
                continue;
            }
            if !argv.starts_with(prefix.as_slice()) {
                continue;
            }
            let wins = match best {
                Some((best_len, _)) => prefix.len() > best_len,
                None => true,
            };
            if wins {
                best = Some((prefix.len(), index));
            }
        }

        match best {
            Some((_, index)) => Evaluation {
                decision: self.rules[index].decision,
                matched_rule_index: Some(index),
            },
            None => Evaluation::default(),
        }
    }

    /// Splits a shell command line into words and evaluates its argument
    /// vector.
    ///
    /// The line is first classified by [`parse_shape`]. A compound line
    /// (unquoted `&&`, `||`, `;`, `|`, `` ` ``, `$(`, `)`, `<`, `>`, `>>`,
    /// `&`, or a newline) is denied with no matched rule: an argv-prefix
    /// rule can only vouch for the leading command, so the engine refuses
    /// to decide the rest — compound shell commands are rejected pending
    /// AST support. A simple line is split following POSIX shell quoting
    /// and escaping without any expansion, so `git commit -m "two words"`
    /// is the four arguments `git`, `commit`, `-m`, `two words`. A command
    /// line that cannot be split is denied; the engine fails closed.
    ///
    /// Use [`Policy::try_evaluate_command_str`] to surface the reason for a
    /// denial instead of receiving a bare [`Evaluation::default`].
    pub fn evaluate_command_str(&self, command: &str) -> Evaluation {
        self.try_evaluate_command_str(command).unwrap_or_default()
    }

    /// Like [`Policy::evaluate_command_str`], but reports why a command
    /// line was not evaluated instead of denying silently.
    ///
    /// # Errors
    ///
    /// - [`PolicyError::CompoundCommand`] when the line contains unquoted
    ///   shell metacharacters: "compound shell commands rejected pending
    ///   AST support".
    /// - [`PolicyError::ShellParse`] when `command` has, for example, an
    ///   unterminated quote.
    pub fn try_evaluate_command_str(&self, command: &str) -> Result<Evaluation> {
        match parse_shape(command) {
            CommandShape::Simple => {
                let argv = shell_words::split(command)?;
                Ok(self.evaluate_argv(&argv))
            }
            CommandShape::Compound { operators } => Err(PolicyError::CompoundCommand { operators }),
        }
    }

    /// Evaluates a tool name against the `tool_name` rules.
    ///
    /// Matching is exact and case-sensitive. Tool names are compared as a
    /// whole, not as a prefix, so at most one rule can match and the first
    /// rule naming the tool wins. No match means [`Decision::Deny`].
    pub fn evaluate_tool(&self, name: &str) -> Evaluation {
        for (index, rule) in self.rules.iter().enumerate() {
            if let RuleMatch::ToolName(tool) = &rule.r#match
                && tool == name
            {
                return Evaluation {
                    decision: rule.decision,
                    matched_rule_index: Some(index),
                };
            }
        }
        Evaluation::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PolicyError;

    fn prefix(decision: Decision, args: &[&str]) -> Rule {
        Rule {
            decision,
            r#match: RuleMatch::CommandPrefix(args.iter().map(|arg| (*arg).to_string()).collect()),
        }
    }

    fn tool(decision: Decision, name: &str) -> Rule {
        Rule {
            decision,
            r#match: RuleMatch::ToolName(name.to_string()),
        }
    }

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    fn policy(rules: Vec<Rule>) -> Policy {
        Policy::from_rules(rules).unwrap()
    }

    #[test]
    fn empty_policy_denies_argv_command_and_tool() {
        let policy = Policy::default();
        let denied = Evaluation::default();
        assert_eq!(denied.decision, Decision::Deny);
        assert_eq!(policy.evaluate_argv(&argv(&["git", "status"])), denied);
        assert_eq!(policy.evaluate_command_str("git status"), denied);
        assert_eq!(policy.evaluate_tool("shell"), denied);
    }

    #[test]
    fn allow_prefix_matches_only_its_argv_prefix() {
        let policy = policy(vec![prefix(Decision::Allow, &["git", "status"])]);

        assert_eq!(
            policy.evaluate_argv(&argv(&["git", "status", "--short"])),
            Evaluation {
                decision: Decision::Allow,
                matched_rule_index: Some(0),
            }
        );
        assert_eq!(
            policy.evaluate_argv(&argv(&["git", "log"])),
            Evaluation::default()
        );
        assert_eq!(policy.evaluate_argv(&argv(&["git"])), Evaluation::default());
    }

    #[test]
    fn longer_prefix_wins_even_when_it_denies() {
        let policy = policy(vec![
            prefix(Decision::Allow, &["git"]),
            prefix(Decision::Deny, &["git", "push"]),
        ]);

        assert_eq!(
            policy.evaluate_argv(&argv(&["git", "status"])),
            Evaluation {
                decision: Decision::Allow,
                matched_rule_index: Some(0),
            }
        );
        assert_eq!(
            policy.evaluate_argv(&argv(&["git", "push", "origin", "main"])),
            Evaluation {
                decision: Decision::Deny,
                matched_rule_index: Some(1),
            }
        );
    }

    #[test]
    fn equal_length_prefixes_break_ties_by_file_order() {
        let policy = policy(vec![
            prefix(Decision::Allow, &["rm"]),
            prefix(Decision::Deny, &["rm"]),
        ]);

        assert_eq!(
            policy.evaluate_argv(&argv(&["rm", "-rf", "build"])),
            Evaluation {
                decision: Decision::Allow,
                matched_rule_index: Some(0),
            }
        );
    }

    #[test]
    fn prompt_rule_is_reported_with_its_index() {
        let policy = policy(vec![prefix(Decision::Prompt, &["cargo", "publish"])]);

        assert_eq!(
            policy.evaluate_command_str("cargo publish --dry-run"),
            Evaluation {
                decision: Decision::Prompt,
                matched_rule_index: Some(0),
            }
        );
    }

    #[test]
    fn tool_rules_are_exact_and_ignore_command_rules() {
        let policy = policy(vec![
            tool(Decision::Allow, "read_file"),
            tool(Decision::Deny, "shell"),
            prefix(Decision::Allow, &["git"]),
        ]);

        assert_eq!(
            policy.evaluate_tool("read_file"),
            Evaluation {
                decision: Decision::Allow,
                matched_rule_index: Some(0),
            }
        );
        assert_eq!(
            policy.evaluate_tool("shell"),
            Evaluation {
                decision: Decision::Deny,
                matched_rule_index: Some(1),
            }
        );
        assert_eq!(policy.evaluate_tool("read"), Evaluation::default());
        assert_eq!(
            policy.evaluate_argv(&argv(&["read_file"])),
            Evaluation::default()
        );
    }

    #[test]
    fn quoted_words_reach_the_prefix_as_single_arguments() {
        let policy = policy(vec![prefix(
            Decision::Allow,
            &["git", "commit", "-m", "two words"],
        )]);

        assert_eq!(
            policy.evaluate_command_str(r#"git commit -m "two words""#),
            Evaluation {
                decision: Decision::Allow,
                matched_rule_index: Some(0),
            }
        );
        assert_eq!(
            policy.evaluate_command_str("git commit -m 'two words'"),
            Evaluation {
                decision: Decision::Allow,
                matched_rule_index: Some(0),
            }
        );
    }

    #[test]
    fn unterminated_quote_denies_infallibly_but_reports_error_on_try() {
        let policy = policy(vec![prefix(Decision::Allow, &["git"])]);

        assert_eq!(
            policy.evaluate_command_str(r#"git commit -m "unterminated"#),
            Evaluation::default()
        );
        assert!(matches!(
            policy.try_evaluate_command_str(r#"git commit -m "unterminated"#),
            Err(PolicyError::ShellParse(_))
        ));
    }

    #[test]
    fn empty_command_line_denies() {
        let policy = policy(vec![prefix(Decision::Allow, &["git"])]);
        assert_eq!(policy.evaluate_command_str("   "), Evaluation::default());
    }
}
