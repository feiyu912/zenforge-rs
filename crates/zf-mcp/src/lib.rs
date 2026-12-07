//! MCP (Model Context Protocol) client and server.
//!
//! * [`client`] drives the stdio client lifecycle: initialize, list tools,
//!   call a tool.
//! * [`bridge`] exposes a remote server's tools through a [`zf_tools::ToolRegistry`].
//! * [`server`] serves a [`zf_tools::ToolRegistry`] back to an MCP client
//!   (`tools/list` + `tools/call`) and drives server→client notifications,
//!   progress, sampling, and elicitation.
//! * [`jsonrpc`] and [`transport`] are the wire frame types and the stdio /
//!   in-memory channel transports shared by both halves.

pub mod artifacts;
pub mod bridge;
pub mod client;
pub mod elicit;
pub mod jsonrpc;
pub mod notifications;
pub mod protocol;
pub mod sampling;
pub mod server;
pub mod transport;

pub use artifacts::ArtifactSink;
pub use elicit::{ElicitRequest, ElicitationAction, ElicitationResult};
pub use notifications::{NotificationSink, ProgressReporter};
pub use protocol::{CallToolResult, Capabilities, ContentBlock};
pub use sampling::{SamplingMessage, SamplingRequest, SamplingResult, SamplingRole};
pub use server::{ClientHandler, McpServer, ServerConfig};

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
    /// An operation needed a capability the peer did not advertise.
    #[error("mcp peer did not advertise the `{0}` capability")]
    Unsupported(&'static str),
    /// A server-initiated request needs a stream that no one is serving.
    #[error("mcp server is not serving a stream")]
    NotServing,
    /// The stream ended before the client answered a server request.
    #[error("mcp stream closed before the client answered")]
    StreamClosed,
}

/// Convenience alias for MCP client results.
pub type Result<T> = std::result::Result<T, McpError>;
