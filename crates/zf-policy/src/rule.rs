//! Rule model: decisions, match shapes, and the JSON rule set.

use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

use crate::{PolicyError, Result};

/// What the policy says about a matched command or tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Run without asking.
    Allow,
    /// Ask the operator before running.
    Prompt,
    /// Never run.
    ///
    /// This is also the default, so an absent rule and an unset evaluation
    /// both deny.
    #[default]
    Deny,
}

impl Decision {
    /// Strictness rank for aggregation: `Deny > Prompt > Allow`. The max of
    /// several sub-command decisions is the decided outcome.
    pub(crate) fn strictness(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::Prompt => 1,
            Self::Deny => 2,
        }
    }
}

/// How a [`Rule`] selects commands or tools.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatch {
    /// Matches when the argument vector starts with these exact arguments,
    /// in order. The prefix must be non-empty.
    CommandPrefix(Vec<String>),
    /// Matches a tool by exact, case-sensitive name. The name must be
    /// non-empty.
    ToolName(String),
}

/// One policy rule: a decision and the match that triggers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// What to do when `match` selects the command or tool.
    pub decision: Decision,
    /// The selector for this rule.
    #[serde(rename = "match")]
    pub r#match: RuleMatch,
}

/// A validated, ordered collection of rules.
///
/// The order is significant: when two command prefixes of equal length match,
/// the earlier rule wins. A `RuleSet` can only be built through a validating
/// constructor ([`RuleSet::new`], [`RuleSet::from_json_str`],
/// [`RuleSet::from_file`], or its [`Deserialize`] implementation), so empty
/// prefixes and empty tool names never reach the engine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RuleSet {
    rules: Vec<Rule>,
}

impl RuleSet {
    /// Builds a rule set from already-parsed rules, validating each match.
    ///
    /// # Errors
    ///
    /// Returns [`PolicyError::EmptyCommandPrefix`] or
    /// [`PolicyError::EmptyToolName`] when a rule cannot select anything.
    pub fn new(rules: Vec<Rule>) -> Result<Self> {
        let set = Self { rules };
        set.validate()?;
        Ok(set)
    }

    /// A rule set with no rules, which denies every command and tool.
    pub fn empty() -> Self {
        Self { rules: Vec::new() }
    }

    /// Parses a rule set from a JSON document of the shape
    /// `{"rules": [{"decision": ..., "match": ...}]}`.
    ///
    /// # Errors
    ///
    /// Returns [`PolicyError::Json`] for malformed JSON or unknown fields, and
    /// the validation errors of [`RuleSet::new`] for rules that match nothing.
    pub fn from_json_str(json: &str) -> Result<Self> {
        let raw: RawRuleSet = serde_json::from_str(json)?;
        Self::new(raw.rules)
    }

    /// Reads and parses a rule set from a JSON file.
    ///
    /// # Errors
    ///
    /// Returns [`PolicyError::Io`] if the file cannot be read, plus the same
    /// errors as [`RuleSet::from_json_str`].
    pub async fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = tokio::fs::read_to_string(path)
            .await
            .map_err(|source| PolicyError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        Self::from_json_str(&text)
    }

    /// The rules in file order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The number of rules.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Reports whether the set contains no rules, i.e. denies everything.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Consumes the set and returns its rules in file order.
    pub fn into_rules(self) -> Vec<Rule> {
        self.rules
    }

    /// Re-checks every rule's match.
    ///
    /// # Errors
    ///
    /// Returns [`PolicyError::EmptyCommandPrefix`] or
    /// [`PolicyError::EmptyToolName`] identifying the offending rule index.
    pub fn validate(&self) -> Result<()> {
        for (index, rule) in self.rules.iter().enumerate() {
            match &rule.r#match {
                RuleMatch::CommandPrefix(prefix) if prefix.is_empty() => {
                    return Err(PolicyError::EmptyCommandPrefix { index });
                }
                RuleMatch::ToolName(name) if name.trim().is_empty() => {
                    return Err(PolicyError::EmptyToolName { index });
                }
                RuleMatch::CommandPrefix(_) | RuleMatch::ToolName(_) => {}
            }
        }
        Ok(())
    }
}

/// The wire shape of a rule file, before match validation. Keeping it as a
/// separate type lets [`RuleSet::from_json_str`] report validation failures
/// with their typed [`PolicyError`] rather than folding them into a serde
/// error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRuleSet {
    rules: Vec<Rule>,
}

impl<'de> Deserialize<'de> for RuleSet {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawRuleSet::deserialize(deserializer)?;
        Self::new(raw.rules).map_err(serde::de::Error::custom)
    }
}

impl TryFrom<Vec<Rule>> for RuleSet {
    type Error = PolicyError;

    fn try_from(rules: Vec<Rule>) -> Result<Self> {
        Self::new(rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_defaults_to_deny() {
        assert_eq!(Decision::default(), Decision::Deny);
    }

    #[test]
    fn rules_serialize_with_snake_case_wire_names() {
        let rule = Rule {
            decision: Decision::Prompt,
            r#match: RuleMatch::CommandPrefix(vec!["cargo".into(), "publish".into()]),
        };
        let value = serde_json::to_value(&rule).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "decision": "prompt",
                "match": {"command_prefix": ["cargo", "publish"]},
            })
        );

        let tool = Rule {
            decision: Decision::Allow,
            r#match: RuleMatch::ToolName("read_file".into()),
        };
        let value = serde_json::to_value(&tool).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "decision": "allow",
                "match": {"tool_name": "read_file"},
            })
        );
    }

    #[test]
    fn rule_set_round_trips_through_json() {
        let set = RuleSet::from_json_str(
            r#"{"rules": [{"decision": "allow", "match": {"command_prefix": ["git", "status"]}}]}"#,
        )
        .unwrap();
        let encoded = serde_json::to_string(&set).unwrap();
        assert_eq!(RuleSet::from_json_str(&encoded).unwrap(), set);
        assert_eq!(set.len(), 1);
        assert!(!set.is_empty());
    }

    #[test]
    fn empty_rule_set_is_default_and_valid_json() {
        let set = RuleSet::from_json_str(r#"{"rules": []}"#).unwrap();
        assert!(set.is_empty());
        assert_eq!(set, RuleSet::default());
        assert!(
            RuleSet::from_json_str(r#"{"rules": []}"#)
                .unwrap()
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn empty_command_prefix_is_rejected() {
        let err = RuleSet::from_json_str(
            r#"{"rules": [{"decision": "allow", "match": {"command_prefix": []}}]}"#,
        )
        .unwrap_err();
        assert!(matches!(err, PolicyError::EmptyCommandPrefix { index: 0 }));
    }

    #[test]
    fn empty_tool_name_is_rejected() {
        let err = RuleSet::from_json_str(
            r#"{"rules": [{"decision": "allow", "match": {"tool_name": "  "}}]}"#,
        )
        .unwrap_err();
        assert!(matches!(err, PolicyError::EmptyToolName { index: 0 }));
    }
}
