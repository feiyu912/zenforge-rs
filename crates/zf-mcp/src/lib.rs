//! Minimal MCP (Model Context Protocol) stdio client.
//!
//! Scope for milestone M8, part one: JSON-RPC frames, a stdio transport that
//! is newline delimited, and just enough of the client lifecycle to
//! initialize, list tools, and call a tool. SSE/HTTP transports, resource and
//! prompt APIs, and the server side are intentionally out of scope.

pub mod bridge;
pub mod client;
pub mod jsonrpc;
pub mod transport;

/// Errors produced by the MCP client or its transports.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// Underlying I/O failure on a pipe or process.
    #[error("mcp transport io error: {0}")]
    Io(#[from] std::io::Error),
    /// A frame was not valid JSON, or a payload had the wrong shape.
    #[error("mcp json error: {0}")]
    Json(#[from] serde_json::Error),
    /// The peer violated the client's understanding of the protocol.
    #[error("mcp protocol error: {0}")]
    Protocol(String),
    /// The server answered with a JSON-RPC error object.
    #[error("mcp server error {code}: {message}")]
    Server {
        /// JSON-RPC error code.
        code: i64,
        /// JSON-RPC error message.
        message: String,
    },
    /// The initialize handshake did not finish in time.
    #[error("mcp initialize timed out after {0:?}")]
    Timeout(std::time::Duration),
    /// A tool reported `isError: true` in its result.
    #[error("mcp tool `{tool}` failed: {message}")]
    Tool {
        /// Tool name that failed.
        tool: String,
        /// Text content the tool returned with the error flag.
        message: String,
    },
}

/// Convenience alias for MCP client results.
pub type Result<T> = std::result::Result<T, McpError>;
