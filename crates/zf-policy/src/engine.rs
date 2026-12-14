//! The evaluator: longest-prefix matching, bash AST splitting, tool names.

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::bash_ast::analyze;
use crate::explain::{Explanation, ExplanationEntry, ExplanationReason};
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

    /// Evaluates a raw command line by parsing it into a bash AST, judging
    /// every sub-command, and keeping the strictest decision.
    ///
    /// The line is split into sub-commands on `|`, `|&`, `&&`, `||`, `;`,
    /// newlines and `&`, including inside subshells, command substitutions and
    /// wrapper arguments (`env`, `sudo`, `sh -c`, `bash -c`, `xargs`,
    /// `timeout`, `eval`, …). Each sub-command is evaluated with
    /// [`Policy::evaluate_argv`] and the results aggregate as
    /// `Deny > Prompt > Allow`.
    ///
    /// The walk fails closed: a write redirection (`>`, `>>`, `>|`, `&>`,
    /// `&>>`, `<>`, any `<<`/`<<<`), a command substitution (`$(…)`, `` `…` ``,
    /// including inside double quotes) or a process substitution, a variable
    /// expansion, a subshell or group, a shell keyword such as `if`, an
    /// unparseable line, or an `eval`/nested script that cannot be proven
    /// denies the whole line.
    ///
    /// Because a denial stays a denial, the strictest rule always wins: a
    /// policy that allows `git status` and `head` returns [`Decision::Allow`]
    /// for `git status | head -n 5` but [`Decision::Deny`] for
    /// `git status && rm -rf /`. Use [`Policy::explain_command_str`] for the
    /// per-sub-command attribution.
    pub fn evaluate_command_str(&self, command: &str) -> Evaluation {
        self.explain_command_str(command).evaluation()
    }

    /// Like [`Policy::evaluate_command_str`], but returns the full
    /// attribution: every sub-command with its own decision and matched rule,
    /// every refusal, and the aggregated final decision.
    pub fn explain_command_str(&self, command: &str) -> Explanation {
        let Some(analysis) = analyze(command) else {
            return Explanation::violation(ExplanationReason::ParserUnavailable);
        };
        if analysis.subcommands.is_empty() && analysis.violations.is_empty() {
            return Explanation::violation(ExplanationReason::Empty);
        }

        let mut entries: Vec<ExplanationEntry> = analysis
            .subcommands
            .into_iter()
            .map(|command| {
                let evaluation = self.evaluate_argv(&command.argv);
                ExplanationEntry::Command {
                    command: command.display,
                    argv: command.argv,
                    decision: evaluation.decision,
                    matched_rule_index: evaluation.matched_rule_index,
                }
            })
            .collect();
        entries.extend(analysis.violations.into_iter().map(|violation| {
            ExplanationEntry::Violation {
                operator: violation.operator,
                reason: violation.reason,
            }
        }));

        // Strictest entry wins; on a tie a non-`Allow` entry is preferred, and
        // otherwise the first entry decides (so a fully allowed line still
        // names the rule that allowed it).
        let mut decisive = None;
        let mut decision = Decision::Allow;
        for (index, entry) in entries.iter().enumerate() {
            let next = entry.decision();
            let strictest = decisive.is_none() || next.strictness() > decision.strictness();
            // While every entry so far is `Allow`, keep the first one as the
            // named decider so a fully allowed line still reports a rule.
            let first_allow = next.strictness() == decision.strictness()
                && decision == Decision::Allow
                && index == 0;
            if strictest || first_allow {
                decision = next;
                decisive = Some(index);
            }
        }
        Explanation {
            decision,
            reason: ExplanationReason::Evaluated,
            entries,
            decisive,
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
