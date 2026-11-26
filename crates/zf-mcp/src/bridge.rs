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
use zf_tools::Tool;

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
