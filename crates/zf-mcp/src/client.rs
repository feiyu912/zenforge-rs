//! Minimal MCP client lifecycle: initialize, list tools, call a tool.
//!
//! The handshake follows the MCP specification (version `2024-11-05`): send
//! `initialize` with client capabilities and info, wait for the server's
//! result, then send the `notifications/initialized` notification. The same
//! sequence is what the reference client drives through `rmcp`
//! (`reference/codex/codex-rs/rmcp-client/src/streamable_http_retry_tests.rs:165-166`
//! lists `initialize` and `notifications/initialized` in order).
//!
//! Server-initiated requests and notifications are skipped while waiting for
//! a response: they are out of scope for this milestone, so a server that
//! relies on client responses (sampling, roots) will not get one.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::jsonrpc::{Notification, Request, RequestId, Response};
use crate::transport::Transport;
use crate::{McpError, Result};

/// Protocol version this client announces during `initialize`.
pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// How long `connect` waits for the server's initialize response.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A tool advertised by `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpTool {
    /// Programmatic tool name passed back to `tools/call`.
    pub name: String,
    /// Human-readable description; servers may omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema describing the tool's arguments.
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// The `serverInfo` object returned by `initialize`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Server implementation name.
    pub name: String,
    /// Server implementation version; tolerates servers that omit it.
    #[serde(default)]
    pub version: String,
}

/// The parts of the initialize result this client keeps.
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct InitializeResult {
    #[serde(rename = "protocolVersion")]
    protocol_version: String,
    #[serde(rename = "serverInfo")]
    server_info: ServerInfo,
}

#[derive(Debug, Deserialize)]
struct ListToolsResult {
    #[serde(default)]
    tools: Vec<McpTool>,
}

#[derive(Debug, Deserialize)]
struct CallToolResult {
    #[serde(default)]
    content: Vec<ContentItem>,
    #[serde(default, rename = "isError")]
    is_error: bool,
}

#[derive(Debug, Deserialize)]
struct ContentItem {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
}

/// A connected MCP client over a single transport.
///
/// Construct it with [`McpClient::connect`], which performs the MCP
/// initialization handshake. Request ids are allocated monotonically starting
/// at 1.
pub struct McpClient {
    transport: Arc<dyn Transport>,
    next_id: AtomicI64,
    handshake: InitializeResult,
}

impl McpClient {
    /// Performs the MCP handshake over `transport` and returns a ready client.
    ///
    /// The whole `initialize` exchange is bounded by [`CONNECT_TIMEOUT`].
    /// `notifications/initialized` is sent after a successful response. On
    /// timeout or failure the transport is dropped, so a late reply is never
    /// read and the caller should discard the transport as well.
    pub async fn connect<T>(transport: T) -> Result<Self>
    where
        T: Transport + 'static,
    {
        let transport: Arc<dyn Transport> = Arc::new(transport);
        let next_id = AtomicI64::new(1);

        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "zenforge-rs",
                "version": env!("CARGO_PKG_VERSION"),
            },
        });

        let initialize = Self::exchange(&transport, &next_id, "initialize", Some(params));
        let result = match timeout(CONNECT_TIMEOUT, initialize).await {
            Ok(result) => result?,
            Err(_) => return Err(McpError::Timeout(CONNECT_TIMEOUT)),
        };
        let handshake: InitializeResult = serde_json::from_value(result)?;

        let notification = Notification::new("notifications/initialized", None);
        transport
            .send(serde_json::to_string(&notification)?)
            .await?;

        Ok(Self {
            transport,
            next_id,
            handshake,
        })
    }

    /// The server identity it reported during `initialize`.
    pub fn server_info(&self) -> &ServerInfo {
        &self.handshake.server_info
    }

    /// The protocol version the server agreed to in `initialize`.
    pub fn protocol_version(&self) -> &str {
        &self.handshake.protocol_version
    }

    /// Lists the tools the server exposes (`tools/list`).
    pub async fn list_tools(&self) -> Result<Vec<McpTool>> {
        let result = Self::exchange(&self.transport, &self.next_id, "tools/list", None).await?;
        let parsed: ListToolsResult = serde_json::from_value(result)?;
        Ok(parsed.tools)
    }

    /// Calls `name` with `arguments` (`tools/call`) and returns its text.
    ///
    /// All `content` items of type `text` are concatenated in order. A result
    /// flagged `isError: true` becomes [`McpError::Tool`] carrying that same
    /// text, so the model can see the failure message.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<String> {
        let params = json!({ "name": name, "arguments": arguments });
        let result =
            Self::exchange(&self.transport, &self.next_id, "tools/call", Some(params)).await?;
        let parsed: CallToolResult = serde_json::from_value(result)?;

        let text = parsed
            .content
            .iter()
            .filter(|item| item.kind == "text")
            .filter_map(|item| item.text.as_deref())
            .collect::<String>();

        if parsed.is_error {
            return Err(McpError::Tool {
                tool: name.to_owned(),
                message: text,
            });
        }
        Ok(text)
    }

    /// Sends one request and reads frames until its response arrives.
    ///
    /// Ids are taken from `next_id`; a response whose id does not match the
    /// outstanding request is a protocol error. Server-initiated messages
    /// (anything carrying a `method`) are skipped.
    async fn exchange(
        transport: &Arc<dyn Transport>,
        next_id: &AtomicI64,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value> {
        let id = RequestId::Number(next_id.fetch_add(1, Ordering::SeqCst));
        let request = Request::new(id.clone(), method, params);
        transport.send(serde_json::to_string(&request)?).await?;

        loop {
            let frame = transport.recv().await?.ok_or_else(|| {
                McpError::Protocol(format!(
                    "transport closed while waiting for `{method}` response"
                ))
            })?;
            let value: Value = serde_json::from_str(&frame)?;
            if value.get("method").is_some() {
                continue;
            }

            let response: Response = serde_json::from_value(value)?;
            match &response.id {
                Some(response_id) if response_id.matches(&id) => {}
                other => {
                    return Err(McpError::Protocol(format!(
                        "response id {other:?} does not match `{method}` request id {id}"
                    )));
                }
            }

            if let Some(error) = response.error {
                return Err(McpError::Server {
                    code: error.code,
                    message: error.message,
                });
            }
            return response.result.ok_or_else(|| {
                McpError::Protocol(format!(
                    "server response for `{method}` has neither result nor error"
                ))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{ChannelServer, ChannelTransport};
    use tokio::task::JoinHandle;

    /// Standard successful `initialize` reply.
    fn initialize_reply(request: &Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "scripted-server", "version": "9.9.9"},
            },
        })
    }

    /// JSON-RPC error reply for a method the script does not know.
    fn method_not_found(request: &Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": {"code": -32601, "message": "method not found"},
        })
    }

    /// Runs a scripted server: records every client frame, answers requests
    /// (frames with an `id`) through `reply`, and ignores notifications.
    fn spawn_scripted_server<F>(mut server: ChannelServer, reply: F) -> JoinHandle<Vec<Value>>
    where
        F: Fn(&Value) -> Value + Send + 'static,
    {
        tokio::spawn(async move {
            let mut received = Vec::new();
            while let Some(frame) = server.requests.recv().await {
                let request: Value = serde_json::from_str(&frame).expect("client frame is json");
                if request.get("id").is_some() {
                    let response = reply(&request);
                    server
                        .replies
                        .send(response.to_string())
                        .expect("client still reading replies");
                }
                received.push(request);
            }
            received
        })
    }

    #[tokio::test]
    async fn connect_performs_initialize_handshake() {
        let (transport, server) = ChannelTransport::pair();
        let server = spawn_scripted_server(server, |request| match request["method"].as_str() {
            Some("initialize") => initialize_reply(request),
            Some(other) => panic!("unexpected method {other}"),
            None => method_not_found(request),
        });

        let client = McpClient::connect(transport).await.unwrap();
        assert_eq!(client.server_info().name, "scripted-server");
        assert_eq!(client.server_info().version, "9.9.9");
        assert_eq!(client.protocol_version(), PROTOCOL_VERSION);

        drop(client);
        let received = server.await.unwrap();
        assert_eq!(received.len(), 2, "frames: {received:?}");

        let initialize = &received[0];
        assert_eq!(initialize["jsonrpc"], "2.0");
        assert_eq!(initialize["method"], "initialize");
        assert_eq!(initialize["id"], 1);
        assert_eq!(initialize["params"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(initialize["params"]["capabilities"], json!({}));
        assert_eq!(initialize["params"]["clientInfo"]["name"], "zenforge-rs");
        assert_eq!(
            initialize["params"]["clientInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );

        let initialized = &received[1];
        assert_eq!(initialized["jsonrpc"], "2.0");
        assert_eq!(initialized["method"], "notifications/initialized");
        assert!(initialized.get("id").is_none());
    }

    #[tokio::test]
    async fn list_tools_returns_names_descriptions_and_schemas() {
        let (transport, server) = ChannelTransport::pair();
        let server = spawn_scripted_server(server, |request| match request["method"].as_str() {
            Some("initialize") => initialize_reply(request),
            Some("tools/list") => json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "tools": [
                        {
                            "name": "read_file",
                            "description": "Read a file",
                            "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}},
                        },
                        {
                            "name": "no_description",
                            "inputSchema": {"type": "object"},
                        },
                    ],
                },
            }),
            _ => method_not_found(request),
        });

        let client = McpClient::connect(transport).await.unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].name, "read_file");
        assert_eq!(tools[0].description.as_deref(), Some("Read a file"));
        assert_eq!(
            tools[0].input_schema["properties"]["path"]["type"],
            "string"
        );
        assert_eq!(tools[1].name, "no_description");
        assert_eq!(tools[1].description, None);

        drop(client);
        let received = server.await.unwrap();
        assert_eq!(received[2]["method"], "tools/list");
        assert_eq!(received[2]["id"], 2);
    }

    #[tokio::test]
    async fn call_tool_joins_text_content_items() {
        let (transport, server) = ChannelTransport::pair();
        let server = spawn_scripted_server(server, |request| match request["method"].as_str() {
            Some("initialize") => initialize_reply(request),
            Some("tools/call") => json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "content": [
                        {"type": "text", "text": "hello "},
                        {"type": "image", "data": "ignored"},
                        {"type": "text", "text": "world"},
                    ],
                },
            }),
            _ => method_not_found(request),
        });

        let client = McpClient::connect(transport).await.unwrap();
        let text = client
            .call_tool("echo", json!({"text": "hi"}))
            .await
            .unwrap();
        assert_eq!(text, "hello world");

        drop(client);
        let received = server.await.unwrap();
        assert_eq!(received[2]["method"], "tools/call");
        assert_eq!(received[2]["params"]["name"], "echo");
        assert_eq!(received[2]["params"]["arguments"], json!({"text": "hi"}));
    }

    #[tokio::test]
    async fn call_tool_maps_is_error_result_to_error() {
        let (transport, server) = ChannelTransport::pair();
        let _server = spawn_scripted_server(server, |request| match request["method"].as_str() {
            Some("initialize") => initialize_reply(request),
            Some("tools/call") => json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "content": [{"type": "text", "text": "disk full"}],
                    "isError": true,
                },
            }),
            _ => method_not_found(request),
        });

        let client = McpClient::connect(transport).await.unwrap();
        let error = client
            .call_tool("write_file", json!({"path": "/x"}))
            .await
            .unwrap_err();
        match error {
            McpError::Tool { tool, message } => {
                assert_eq!(tool, "write_file");
                assert_eq!(message, "disk full");
            }
            other => panic!("expected tool error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn connect_surfaces_jsonrpc_error_response() {
        let (transport, server) = ChannelTransport::pair();
        let _server = spawn_scripted_server(server, |request| {
            let _ = request;
            json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": {"code": -32602, "message": "unsupported protocol"},
            })
        });

        let error = McpClient::connect(transport)
            .await
            .err()
            .expect("initialize must fail");
        match error {
            McpError::Server { code, message } => {
                assert_eq!(code, -32602);
                assert_eq!(message, "unsupported protocol");
            }
            other => panic!("expected server error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn exchange_skips_server_notifications() {
        let (transport, server) = ChannelTransport::pair();
        let server = tokio::spawn(async move {
            let mut server = server;
            let initialize = server.requests.recv().await.unwrap();
            let request: Value = serde_json::from_str(&initialize).unwrap();
            // A server notification precedes the initialize answer and must be
            // skipped by the client instead of being treated as the response.
            server
                .replies
                .send(
                    json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
                        .to_string(),
                )
                .unwrap();
            server
                .replies
                .send(initialize_reply(&request).to_string())
                .unwrap();

            // The client's `notifications/initialized` carries no id; ignore it
            // and answer the following tools/list request.
            loop {
                let frame = server.requests.recv().await.unwrap();
                let request: Value = serde_json::from_str(&frame).unwrap();
                if request.get("id").is_none() {
                    continue;
                }
                server
                    .replies
                    .send(
                        json!({"jsonrpc": "2.0", "id": request["id"], "result": {"tools": []}})
                            .to_string(),
                    )
                    .unwrap();
                break;
            }
        });

        let client = McpClient::connect(transport).await.unwrap();
        assert_eq!(client.list_tools().await.unwrap(), Vec::new());
        server.await.unwrap();
    }
}
