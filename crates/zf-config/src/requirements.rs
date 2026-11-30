//! Managed, administrator-supplied constraints a session cannot escape.
//!
//! `allowed` rejects a candidate value outside a permitted set (a
//! validator), and `enforce` overwrites a value outright (a normalizer).
//! The document shape is:
//!
//! ```json
//! {
//!   "allowed": { "approval.policy": ["never", "on_request"] },
//!   "enforce": { "shell.enabled": false }
//! }
//! ```

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::error::{ConfigError, Result};
use crate::layer::{get, set};

/// The parsed requirements, validated against a candidate document with
/// [`Requirements::apply`].
#[derive(Debug, Clone, PartialEq)]
pub struct Requirements {
    source: String,
    allowed: BTreeMap<String, Vec<Value>>,
    enforced: Vec<(String, Value)>,
}

impl Requirements {
    /// Builds requirements from a parsed document. `source` labels every
    /// violation so an operator can find the file that imposed the
    /// constraint.
    pub fn parse(source: impl Into<String>, document: &Map<String, Value>) -> Result<Self> {
        let source = source.into();
        let mut allowed = BTreeMap::new();
        let mut enforced: Vec<(String, Value)> = Vec::new();

        for key in ["allowed", "enforce"] {
            let Some(raw) = document.get(key) else {
                continue;
            };
            let section = raw.as_object().ok_or_else(|| {
                ConfigError::Invalid(format!("requirements {source}: {key} must be an object"))
            })?;
            match key {
                "allowed" => {
                    for (path, value) in section {
                        let Some(list) = value.as_array().filter(|list| !list.is_empty()) else {
                            return Err(ConfigError::Invalid(format!(
                                "requirements {source}: allowed.{path} must be a non-empty list"
                            )));
                        };
                        allowed.insert(path.clone(), list.clone());
                    }
                }
                "enforce" => {
                    for (path, value) in section {
                        if value.is_null() {
                            return Err(ConfigError::Invalid(format!(
                                "requirements {source}: enforce.{path} must not be null"
                            )));
                        }
                        enforced.push((path.clone(), value.clone()));
                    }
                }
                _ => unreachable!("the loop iterates a fixed key list"),
            }
        }

        enforced.sort_by(|left, right| left.0.cmp(&right.0));
        if allowed.is_empty() && enforced.is_empty() {
            return Err(ConfigError::Invalid(format!(
                "requirements {source}: neither allowed nor enforce is present"
            )));
        }
        Ok(Self {
            source,
            allowed,
            enforced,
        })
    }

    /// Where the requirements came from.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The enforced key paths in sorted order.
    pub fn enforced(&self) -> Vec<&str> {
        self.enforced
            .iter()
            .map(|(path, _)| path.as_str())
            .collect()
    }

    /// Validates a candidate document against the allowed sets and then
    /// applies the enforced values, returning a new document. The input is
    /// never modified.
    pub fn apply(&self, candidate: &Map<String, Value>) -> Result<Map<String, Value>> {
        for (path, allowed) in &self.allowed {
            let Some(value) = get(candidate, path) else {
                continue;
            };
            if !allowed.contains(value) {
                return Err(ConfigError::Invalid(format!(
                    "invalid value for {path}: {} is not in the allowed set {} (set by {})",
                    render(value),
                    render_list(allowed),
                    self.source
                )));
            }
        }

        let mut merged = candidate.clone();
        for (path, value) in &self.enforced {
            set(&mut merged, path, value.clone()).map_err(|error| {
                ConfigError::Invalid(format!(
                    "requirements {}: enforce.{path}: {error}",
                    self.source
                ))
            })?;
        }
        Ok(merged)
    }
}

fn render(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}

fn render_list(values: &[Value]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| format!("{values:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn enforce_values_override_every_layer_without_mutating_the_input() {
        let requirements = Requirements::parse(
            "requirements (/etc/zenforge/requirements.json)",
            &object(json!({
                "enforce": {"shell.enabled": false, "agent.mode": "react"}
            })),
        )
        .unwrap();
        let candidate = object(json!({
            "shell": {"enabled": true},
            "agent": {"maxSteps": 5}
        }));
        let applied = requirements.apply(&candidate).unwrap();

        assert_eq!(applied["shell"]["enabled"], json!(false));
        assert_eq!(applied["agent"]["mode"], json!("react"));
        assert_eq!(applied["agent"]["maxSteps"], json!(5));
        assert_eq!(candidate["shell"]["enabled"], json!(true));
        assert_eq!(requirements.enforced(), vec!["agent.mode", "shell.enabled"]);
    }

    #[test]
    fn rejects_values_outside_the_allowed_set() {
        let requirements = Requirements::parse(
            "requirements (system)",
            &object(json!({
                "allowed": {
                    "agent.mode": ["react", "plan_execute"],
                    "model.provider": ["openai"]
                }
            })),
        )
        .unwrap();

        let ok = requirements
            .apply(&object(json!({
                "agent": {"mode": "plan_execute"},
                "model": {"provider": "openai"}
            })))
            .unwrap();
        assert_eq!(ok["agent"]["mode"], json!("plan_execute"));

        let error = requirements
            .apply(&object(json!({"agent": {"mode": "oneshot"}})))
            .unwrap_err()
            .to_string();
        for expected in [
            "invalid value for agent.mode",
            "\"oneshot\" is not in the allowed set [\"react\",\"plan_execute\"]",
            "set by requirements (system)",
        ] {
            assert!(error.contains(expected), "{error} misses {expected}");
        }

        // An absent key is not a violation.
        assert!(
            requirements
                .apply(&object(json!({"agent": {"maxSteps": 1}})))
                .is_ok()
        );
    }

    #[test]
    fn rejects_malformed_documents() {
        assert!(Requirements::parse("src", &Map::new()).is_err());
        assert!(Requirements::parse("src", &object(json!({"allowed": ["nope"]}))).is_err());
        assert!(
            Requirements::parse("src", &object(json!({"allowed": {"agent.mode": []}}))).is_err()
        );
        assert!(
            Requirements::parse("src", &object(json!({"enforce": {"agent.mode": null}}))).is_err()
        );
        assert!(
            Requirements::parse("src", &object(json!({"enforce": {"agent.mode": "react"}})))
                .is_ok()
        );
    }

    #[test]
    fn enforcing_a_scalar_over_an_object_fails() {
        let requirements = Requirements::parse(
            "src",
            &object(json!({"enforce": {"agent.mode.deep": "react"}})),
        )
        .unwrap();
        let error = requirements
            .apply(&object(json!({"agent": {"mode": "react"}})))
            .unwrap_err()
            .to_string();
        assert!(error.contains("enforce.agent.mode.deep"), "{error}");
    }
}
