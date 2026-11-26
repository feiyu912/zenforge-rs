//! Bridges MCP server tools into a [`zf_tools::ToolRegistry`].
//!
//! An MCP server advertises tools through `tools/list` with names that are
//! only unique per server, so every adapter registers under
//! `<server>.<tool>`. The underscore would be ambiguous with built-in tool
//! names; the dotted form keeps the server label and tool name visually
//! separable and is what the model sees.
//!
//! Errors from the MCP client are flattened into [`ZfError::Tool`] because the
//! registry only speaks the core error type; the MCP error text is preserved
//! verbatim so a server-side failure stays diagnosable.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use zf_core::{Result as ZfResult, ZfError};
use zf_tools::{Tool, ToolRegistry};

use crate::McpError;
use crate::client::{McpClient, McpTool};

/// One MCP tool exposed as a [`zf_tools::Tool`].
pub struct McpToolAdapter {
    /// Fully qualified name, `<server>.<tool>`.
    prefixed_name: String,
    /// The tool as the server advertised it.
    tool: McpTool,
    /// Client used to invoke it; shared so many adapters reuse one session.
    client: Arc<McpClient>,
}

impl McpToolAdapter {
    /// Wraps `tool` so calls go through `client` under `prefix`.
    fn new(prefix: &str, tool: McpTool, client: Arc<McpClient>) -> Self {
        let prefixed_name = format!("{prefix}.{}", tool.name);
        Self {
            prefixed_name,
            tool,
            client,
        }
    }

    /// The unprefixed tool name passed back to `tools/call`.
    pub fn tool_name(&self) -> &str {
        &self.tool.name
    }
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.prefixed_name
    }

    fn description(&self) -> &str {
        self.tool.description.as_deref().unwrap_or("")
    }

    fn parameters_schema(&self) -> Value {
        self.tool.input_schema.clone()
    }

    async fn call(&self, args: Value) -> ZfResult<String> {
        self.client
            .call_tool(&self.tool.name, args)
            .await
            .map_err(|error| map_mcp_error(&self.prefixed_name, &error))
    }
}

/// Turns one MCP failure into a tool error that names the exposed tool.
fn map_mcp_error(prefixed_name: &str, error: &McpError) -> ZfError {
    ZfError::Tool(format!("mcp tool `{prefixed_name}`: {error}"))
}

/// Registers every tool `client` advertises and returns the registered names.
///
/// Each tool is registered as `<server_label>.<tool>`; whitespace in
/// `server_label` becomes `-` so the dotted prefix stays one token for a
/// model. Names are returned in the server's advertisement order.
pub async fn register_mcp_tools(
    registry: &mut ToolRegistry,
    client: Arc<McpClient>,
    server_label: &str,
) -> Result<Vec<String>, McpError> {
    let prefix: String = server_label
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect();

    let tools = client.list_tools().await?;
    let mut registered = Vec::with_capacity(tools.len());
    for tool in tools {
        let adapter = McpToolAdapter::new(&prefix, tool, Arc::clone(&client));
        registered.push(adapter.prefixed_name.clone());
        registry.register(Arc::new(adapter));
    }
    Ok(registered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::PROTOCOL_VERSION;
    use crate::transport::{ChannelServer, ChannelTransport};
    use serde_json::json;
    use tokio::task::JoinHandle;

    /// The schema both scripted tools advertise.
    fn echo_schema() -> Value {
        json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"],
        })
    }

    /// Scripted server: initialize, `tools/list` with two tools, and
    /// `tools/call` echoing `arguments.text` twice; unknown tools fail.
    fn spawn_server(server: ChannelServer) -> JoinHandle<Vec<Value>> {
        tokio::spawn(async move {
            let mut server = server;
            let mut received = Vec::new();
            while let Some(frame) = server.requests.recv().await {
                let request: Value = serde_json::from_str(&frame).expect("client frame is json");
                if request.get("id").is_none() {
                    received.push(request);
                    continue;
                }
                let response = match request["method"].as_str() {
                    Some("initialize") => json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "result": {
                            "protocolVersion": PROTOCOL_VERSION,
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "fake", "version": "0.0.0"},
                        },
                    }),
                    Some("tools/list") => json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "result": {
                            "tools": [
                                {
                                    "name": "echo",
                                    "description": "Echo the text",
                                    "inputSchema": echo_schema(),
                                },
                                {
                                    "name": "echo2",
                                    "description": "Echo twice",
                                    "inputSchema": echo_schema(),
                                },
                            ],
                        },
                    }),
                    Some("tools/call") => {
                        let name = request["params"]["name"].as_str().unwrap_or_default();
                        let text = request["params"]["arguments"]["text"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        if name == "echo" || name == "echo2" {
                            json!({
                                "jsonrpc": "2.0",
                                "id": request["id"],
                                "result": {
                                    "content": [
                                        {"type": "text", "text": format!("{text}-{name}")},
                                    ],
                                },
                            })
                        } else {
                            json!({
                                "jsonrpc": "2.0",
                                "id": request["id"],
                                "result": {
                                    "content": [{"type": "text", "text": "no such tool"}],
                                    "isError": true,
                                },
                            })
                        }
                    }
                    other => json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "error": {
                            "code": -32601,
                            "message": format!("method not found: {other:?}"),
                        },
                    }),
                };
                server
                    .replies
                    .send(response.to_string())
                    .expect("client still reading replies");
                received.push(request);
            }
            received
        })
    }

    async fn registry_with_fake_server() -> (ToolRegistry, Vec<String>) {
        let (transport, server) = ChannelTransport::pair();
        let _server = spawn_server(server);
        let client = Arc::new(McpClient::connect(transport).await.unwrap());
        let mut registry = ToolRegistry::new();
        let names = register_mcp_tools(&mut registry, client, "srv")
            .await
            .unwrap();
        (registry, names)
    }

    #[tokio::test]
    async fn registers_every_tool_under_the_server_prefix() {
        let (registry, names) = registry_with_fake_server().await;
        assert_eq!(names, vec!["srv.echo", "srv.echo2"]);
        assert_eq!(registry.names(), vec!["srv.echo", "srv.echo2"]);
    }

    #[tokio::test]
    async fn registered_tools_keep_schema_and_description() {
        let (registry, _names) = registry_with_fake_server().await;
        let echo = registry.get("srv.echo").expect("srv.echo is registered");
        assert_eq!(echo.name(), "srv.echo");
        assert_eq!(echo.description(), "Echo the text");
        assert_eq!(echo.parameters_schema(), echo_schema());
        assert_eq!(
            echo.parameters_schema()["properties"]["text"]["type"],
            "string"
        );

        let echo2 = registry.get("srv.echo2").expect("srv.echo2 is registered");
        assert_eq!(echo2.description(), "Echo twice");
        assert_eq!(echo2.parameters_schema(), echo_schema());
    }

    #[tokio::test]
    async fn calling_a_registered_tool_returns_the_server_text() {
        let (registry, _names) = registry_with_fake_server().await;
        let text = registry
            .get("srv.echo")
            .unwrap()
            .call(json!({"text": "hi"}))
            .await
            .unwrap();
        assert_eq!(text, "hi-echo");
    }

    #[tokio::test]
    async fn calling_a_missing_tool_is_not_resolvable() {
        let (registry, _names) = registry_with_fake_server().await;
        assert!(registry.get("srv.missing").is_none());
    }

    #[tokio::test]
    async fn server_side_tool_failure_becomes_a_tool_error() {
        let (transport, server) = ChannelTransport::pair();
        let _server = spawn_server(server);
        let client = Arc::new(McpClient::connect(transport).await.unwrap());
        let mut registry = ToolRegistry::new();
        register_mcp_tools(&mut registry, client, "srv")
            .await
            .unwrap();

        let (probe_transport, probe_server) = ChannelTransport::pair();
        let _probe_server = spawn_server(probe_server);
        let probe_client = Arc::new(McpClient::connect(probe_transport).await.unwrap());

        // A name the scripted server rejects (not `echo`/`echo2`) exercises the
        // `isError: true` path through the adapter.
        let adapter = McpToolAdapter::new(
            "srv",
            McpTool {
                name: "explode".to_owned(),
                description: None,
                input_schema: json!({"type": "object"}),
            },
            probe_client,
        );
        let error = adapter.call(json!({})).await.unwrap_err();
        match error {
            ZfError::Tool(message) => {
                assert!(message.contains("srv.explode"), "message: {message}");
                assert!(message.contains("no such tool"), "message: {message}");
            }
            other => panic!("expected tool error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn server_label_whitespace_becomes_dashes() {
        let (transport, server) = ChannelTransport::pair();
        let _server = spawn_server(server);
        let client = Arc::new(McpClient::connect(transport).await.unwrap());
        let mut registry = ToolRegistry::new();
        let names = register_mcp_tools(&mut registry, client, "my server\tlabel")
            .await
            .unwrap();
        assert_eq!(names, vec!["my-server-label.echo", "my-server-label.echo2"]);
        assert!(registry.get("my-server-label.echo").is_some());
    }
}
