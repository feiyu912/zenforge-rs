//! Minimal JSON-RPC 2.0 wire types for the MCP stdio client.
//!
//! The MCP specification requires every message to carry `"jsonrpc": "2.0"`
//! on both sides of the wire. This differs from the Codex app-server
//! protocol, which deliberately neither sends nor expects that member
//! (`reference/codex/codex-rs/app-server-protocol/src/rpc.rs:1-2`). We
//! follow the MCP specification, matching the `rmcp` implementation that the
//! reference client uses, because the crate exists to talk to MCP servers.
//!
//! Requests and responses use [`RequestId`], which accepts both numeric and
//! string ids because servers are inconsistent about echoing the form back.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The only protocol version marker this client emits or accepts.
pub const JSONRPC_VERSION: &str = "2.0";

/// JSON-RPC message identifier.
///
/// MCP servers echo the id of the request they answer, but some gateways
/// stringify numeric ids. Keeping both shapes lets the client compare
/// leniently at the call site.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// Numeric id, which is what this client sends.
    Number(i64),
    /// String id, which some servers and gateways reply with.
    String(String),
}

impl RequestId {
    /// Returns `true` when both ids name the same request.
    ///
    /// Mirrors the tolerance in the reference client
    /// (`reference/codex/codex-rs/rmcp-client/src/protocol_mode.rs:8-14`):
    /// a stringified integer matches the numeric id it represents.
    pub fn matches(&self, other: &RequestId) -> bool {
        match (self, other) {
            (RequestId::Number(a), RequestId::Number(b)) => a == b,
            (RequestId::String(a), RequestId::String(b)) => a == b,
            (RequestId::Number(n), RequestId::String(s))
            | (RequestId::String(s), RequestId::Number(n)) => s.parse::<i64>().ok() == Some(*n),
        }
    }
}

impl From<i64> for RequestId {
    fn from(value: i64) -> Self {
        RequestId::Number(value)
    }
}

impl From<&str> for RequestId {
    fn from(value: &str) -> Self {
        RequestId::String(value.to_owned())
    }
}

impl From<String> for RequestId {
    fn from(value: String) -> Self {
        RequestId::String(value)
    }
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestId::Number(value) => f.write_str(&value.to_string()),
            RequestId::String(value) => f.write_str(value),
        }
    }
}

/// Rejects any `"jsonrpc"` value other than [`JSONRPC_VERSION`].
fn deserialize_version<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if value == JSONRPC_VERSION {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(format!(
            "unsupported jsonrpc version `{value}`, expected `{JSONRPC_VERSION}`"
        )))
    }
}

/// An MCP request frame; the server must answer with a [`Response`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Always [`JSONRPC_VERSION`]; enforced when decoding.
    #[serde(deserialize_with = "deserialize_version")]
    pub jsonrpc: String,
    /// Request id echoed by the matching response.
    pub id: RequestId,
    /// MCP method, for example `initialize` or `tools/list`.
    pub method: String,
    /// Method parameters; omitted from the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Request {
    /// Builds a request frame carrying `"jsonrpc": "2.0"`.
    pub fn new(id: impl Into<RequestId>, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            method: method.into(),
            params,
        }
    }
}

/// An MCP response frame; exactly one of `result` or `error` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Always [`JSONRPC_VERSION`]; enforced when decoding.
    #[serde(deserialize_with = "deserialize_version")]
    pub jsonrpc: String,
    /// Id of the request being answered.
    ///
    /// Optional because servers may answer an unparseable request with
    /// `"id": null` (the reference client tolerates this; see
    /// `reference/codex/codex-rs/rmcp-client/src/bin/test_mcp_2026_stdio_server.rs`
    /// where initialize errors use a null id).
    #[serde(default)]
    pub id: Option<RequestId>,
    /// Successful result payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error payload; mutually exclusive with `result`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorObject>,
}

impl Response {
    /// Builds a success response carrying `"jsonrpc": "2.0"`.
    pub fn result(id: impl Into<RequestId>, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id.into()),
            result: Some(result),
            error: None,
        }
    }

    /// Builds an error response carrying `"jsonrpc": "2.0"`.
    pub fn error(id: impl Into<RequestId>, error: ErrorObject) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id.into()),
            result: None,
            error: Some(error),
        }
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorObject {
    /// Numeric error code.
    pub code: i64,
    /// Human-readable error message.
    pub message: String,
    /// Optional structured error detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// A one-way MCP notification; the server must not answer it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    /// Always [`JSONRPC_VERSION`]; enforced when decoding.
    #[serde(deserialize_with = "deserialize_version")]
    pub jsonrpc: String,
    /// MCP method, for example `notifications/initialized`.
    pub method: String,
    /// Method parameters; omitted from the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    /// Builds a notification frame carrying `"jsonrpc": "2.0"`.
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_roundtrips_with_numeric_id() {
        let request = Request::new(7_i64, "tools/list", None);
        let encoded = serde_json::to_value(&request).unwrap();
        assert_eq!(
            encoded,
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"})
        );

        let decoded: Request = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, request);
        assert_eq!(decoded.jsonrpc, JSONRPC_VERSION);
    }

    #[test]
    fn request_roundtrips_with_string_id_and_params() {
        let request = Request::new(
            "call-1",
            "tools/call",
            Some(json!({"name": "echo", "arguments": {"text": "hi"}})),
        );
        let encoded = serde_json::to_string(&request).unwrap();
        assert!(encoded.contains(r#""jsonrpc":"2.0""#), "wire: {encoded}");

        let decoded: Request = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.id, RequestId::String("call-1".to_owned()));
        assert_eq!(decoded, request);
    }

    #[test]
    fn response_roundtrips_result_branch() {
        let response = Response::result("1", json!({"tools": []}));
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(
            encoded,
            json!({"jsonrpc": "2.0", "id": "1", "result": {"tools": []}})
        );

        let decoded: Response = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.result, Some(json!({"tools": []})));
        assert_eq!(decoded.error, None);
    }

    #[test]
    fn response_roundtrips_error_branch() {
        let response = Response::error(
            3_i64,
            ErrorObject {
                code: -32601,
                message: "method not found".to_owned(),
                data: Some(json!({"method": "nope"})),
            },
        );
        let encoded = serde_json::to_value(&response).unwrap();
        assert!(encoded.get("result").is_none());

        let decoded: Response = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.id, Some(RequestId::Number(3)));
        assert_eq!(decoded.result, None);
        let error = decoded.error.expect("error branch decoded");
        assert_eq!(error.code, -32601);
        assert_eq!(error.message, "method not found");
        assert_eq!(error.data, Some(json!({"method": "nope"})));
    }

    #[test]
    fn response_accepts_null_and_missing_ids() {
        let with_null: Response = serde_json::from_str(
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-1,"message":"x"}}"#,
        )
        .unwrap();
        assert_eq!(with_null.id, None);

        let without_id: Response =
            serde_json::from_str(r#"{"jsonrpc":"2.0","result":{}}"#).unwrap();
        assert_eq!(without_id.id, None);
        assert_eq!(without_id.result, Some(json!({})));
    }

    #[test]
    fn jsonrpc_version_is_enforced_on_decode() {
        let bad = r#"{"jsonrpc":"1.0","id":1,"method":"initialize"}"#;
        let error = serde_json::from_str::<Request>(bad).unwrap_err();
        assert!(error.to_string().contains("unsupported jsonrpc version"));

        let missing = r#"{"id":1,"method":"initialize"}"#;
        assert!(serde_json::from_str::<Request>(missing).is_err());
    }

    #[test]
    fn notification_roundtrips_without_id() {
        let notification = Notification::new("notifications/initialized", None);
        let encoded = serde_json::to_value(&notification).unwrap();
        assert_eq!(
            encoded,
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        );
        let decoded: Notification = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, notification);
    }

    #[test]
    fn request_id_matches_across_numeric_and_string_forms() {
        assert!(RequestId::Number(42).matches(&RequestId::String("42".to_owned())));
        assert!(RequestId::String("42".to_owned()).matches(&RequestId::Number(42)));
        assert!(RequestId::Number(42).matches(&RequestId::Number(42)));
        assert!(!RequestId::Number(42).matches(&RequestId::Number(43)));
        assert!(!RequestId::String("call-1".to_owned()).matches(&RequestId::Number(42)));
        assert_eq!(RequestId::Number(42).to_string(), "42");
    }
}
