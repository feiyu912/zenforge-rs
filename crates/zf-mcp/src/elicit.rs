//! `elicitation/create`: the server asking the client's user for input.
//!
//! Elicitation is a **client** capability, not a server one: the server sends
//! the request and the client answers after a person fills a form. This crate
//! therefore never advertises it in its own initialize block; it only checks
//! whether the client declared it before writing a request that would
//! otherwise hang or draw a method-not-found error.
//!
//! The types here are strict: [`ElicitationAction`] is a closed enum, so a
//! caller switching on an action cannot silently fall through on a client bug
//! the way a bare string would allow.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{McpError, Result};

/// The method a server sends to elicit input.
pub const METHOD_ELICITATION_CREATE: &str = "elicitation/create";

/// A bound applied when the caller supplied no deadline. Elicitation waits on
/// a person, so the default is generous, but a client that never answers must
/// not hold a handler forever.
pub const DEFAULT_ELICITATION_TIMEOUT: Duration = Duration::from_secs(300);

/// The three actions a client may answer an elicitation with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ElicitationAction {
    /// The user filled the form; [`ElicitationResult::content`] holds values.
    Accept,
    /// The user said no; a decision, not a failure, and carries no content.
    Decline,
    /// The prompt was dismissed without a decision.
    Cancel,
}

/// The client's answer to an elicitation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElicitationResult {
    /// What the user chose.
    pub action: ElicitationAction,
    /// Form values; present when `action` is [`ElicitationAction::Accept`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Map<String, Value>>,
}

impl ElicitationResult {
    /// The accepted content, or `None` when the user declined or cancelled.
    pub fn accepted_content(&self) -> Option<&Map<String, Value>> {
        match self.action {
            ElicitationAction::Accept => self.content.as_ref(),
            _ => None,
        }
    }
}

/// A request to elicit input, built by [`ElicitRequest::new`].
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitRequest {
    message: String,
    requested_schema: Option<Value>,
}

impl ElicitRequest {
    /// Builds an elicitation asking the user via `message`, optionally given a
    /// JSON schema the form should follow.
    pub fn new(message: impl Into<String>, requested_schema: Option<Value>) -> Self {
        Self {
            message: message.into(),
            requested_schema,
        }
    }

    /// Rejects an empty message and renders the request's `params`.
    pub fn into_params(self) -> Result<Value> {
        let message = self.message.trim().to_owned();
        if message.is_empty() {
            return Err(McpError::Protocol(
                "elicitation needs a non-empty message".to_owned(),
            ));
        }
        let mut params = Map::new();
        params.insert("message".to_owned(), json!(message));
        if let Some(schema) = self.requested_schema {
            params.insert("requestedSchema".to_owned(), schema);
        }
        Ok(Value::Object(params))
    }
}

/// Parses a client's raw answer into the strict result.
///
/// This validates the action string against the closed enum and rejects an
/// unknown one, because a client that answered with something else is a bug
/// and silently treating it as neither accept nor decline would mislead the
/// caller.
pub fn parse_elicitation_result(result: Value) -> Result<ElicitationResult> {
    serde_json::from_value(result)
        .map_err(|error| McpError::Protocol(format!("invalid elicitation result: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_carry_message_and_optional_schema() {
        let params = ElicitRequest::new("  Pick a repo  ", None)
            .into_params()
            .unwrap();
        assert_eq!(params["message"], "Pick a repo");
        assert!(params.get("requestedSchema").is_none());

        let schema = json!({"type": "object", "properties": {"repo": {"type": "string"}}});
        let params = ElicitRequest::new("Pick a repo", Some(schema.clone()))
            .into_params()
            .unwrap();
        assert_eq!(params["requestedSchema"], schema);
    }

    #[test]
    fn empty_message_is_rejected() {
        let error = ElicitRequest::new("   ", None).into_params().unwrap_err();
        assert!(matches!(error, McpError::Protocol(m) if m.contains("message")));
    }

    #[test]
    fn result_decodes_each_action() {
        let accept =
            parse_elicitation_result(json!({"action": "accept", "content": {"repo": "zf"}}))
                .unwrap();
        assert_eq!(accept.action, ElicitationAction::Accept);
        assert_eq!(accept.accepted_content().unwrap()["repo"], "zf");

        let decline = parse_elicitation_result(json!({"action": "decline"})).unwrap();
        assert_eq!(decline.action, ElicitationAction::Decline);
        assert!(decline.accepted_content().is_none());

        let cancel = parse_elicitation_result(json!({"action": "cancel"})).unwrap();
        assert_eq!(cancel.action, ElicitationAction::Cancel);
    }

    #[test]
    fn unknown_action_is_rejected() {
        let error = parse_elicitation_result(json!({"action": "maybe"})).unwrap_err();
        assert!(matches!(error, McpError::Protocol(m) if m.contains("invalid elicitation result")));
    }
}
