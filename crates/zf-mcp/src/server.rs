//! A minimal MCP server that exposes a [`ToolRegistry`] to a client.
//!
//! The server is transport-agnostic. [`McpServer::serve`] drives it over any
//! pair of byte streams; [`McpServer::handle`] processes a single frame for a
//! caller that owns the transport (an in-process bridge, or a test).
//!
//! The design mirrors the Go reference (`adapters/mcp/server.go`): one reader
//! routes answers to server-initiated requests and hands real requests to the
//! caller, so a tool handler can issue a sampling or elicitation request and
//! block for its answer without stopping the read loop. Because the Rust core
//! here is request-in/response-out rather than a long-lived reader, the async
//! [`McpServer::serve`] loop is the place that keeps reading while a handler
//! runs; [`McpServer::call_tool`] is where the single-shot reasoning lives.
//!
//! Server-initiated requests (sampling, elicitation) are answered by a
//! [`ClientHandler`] the caller installs. That keeps the offline tests honest:
//! the handler is a plain async function, so a test can script the client's
//! answer without a socket or a second process.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::elicit::{ElicitRequest, ElicitationResult};
use crate::jsonrpc::{ErrorObject, Notification, Request, RequestId, Response};
use crate::notifications::{
    METHOD_PROMPTS_LIST_CHANGED, METHOD_RESOURCES_LIST_CHANGED, METHOD_TOOLS_LIST_CHANGED,
    NotificationSink, ProgressReporter, list_changed, resource_updated,
};
use crate::protocol::{CallToolResult, Capabilities};
use crate::sampling::{SamplingRequest, SamplingResult};
use crate::transport::Transport;
use crate::{McpError, Result};

/// The newest protocol revision this server speaks; offered as the default.
pub const SERVER_PROTOCOL_VERSION: &str = "2025-06-18";

/// Every revision this server implements, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC error code: the request was not valid JSON.
pub const CODE_PARSE_ERROR: i64 = -32700;
/// JSON-RPC error code: the JSON was not a valid request.
pub const CODE_INVALID_REQUEST: i64 = -32600;
/// JSON-RPC error code: the method is unknown.
pub const CODE_METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC error code: the parameters are invalid for the method.
pub const CODE_INVALID_PARAMS: i64 = -32602;
/// JSON-RPC error code: the handler failed unexpectedly.
pub const CODE_INTERNAL_ERROR: i64 = -32603;

/// Answers the client-directed requests and notifications a server emits.
///
/// Sampling and elicitation both travel server→client; the server calls the
/// matching method and waits for the answer. A test implements this to script
/// the client side; a real bridge forwards to the connected peer.
#[async_trait]
pub trait ClientHandler: Send + Sync {
    /// Answers `sampling/createMessage` with `params`.
    async fn sample(&self, params: Value) -> Result<SamplingResult>;

    /// Answers `elicitation/create` with `params`.
    async fn elicit(&self, params: Value) -> Result<ElicitationResult>;

    /// Receives one server→client notification frame (progress, list-changed,
    /// resource-updated).
    fn notify(&self, _frame: String) -> Result<()> {
        Ok(())
    }
}

/// Configuration for [`McpServer::new`].
pub struct ServerConfig {
    /// Server name reported in `initialize`.
    pub name: String,
    /// Server version reported in `initialize`.
    pub version: String,
    /// Optional instructions hint for the model.
    pub instructions: Option<String>,
    /// Whether the tool list may change, so `listChanged` is advertised.
    pub dynamic_tools: bool,
    /// Whether the client may subscribe to resource updates; gates
    /// `SendResourceUpdated`.
    pub resource_subscriptions: bool,
}

impl ServerConfig {
    /// Builds a config with a name and version and every optional flag off.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            instructions: None,
            dynamic_tools: false,
            resource_subscriptions: false,
        }
    }
}

/// In-flight server→client requests, keyed by the id this server minted.
///
/// [`McpServer::handle_frame`] routes a response frame arriving through a
/// transport here to resolve a request the transport path started, so a late
/// answer is delivered rather than confusingly matched against a later call.
type PendingMap = Mutex<std::collections::HashMap<String, oneshot::Sender<Response>>>;

/// A minimal MCP server serving one [`ToolRegistry`].
pub struct McpServer {
    config: ServerConfig,
    registry: zf_tools::ToolRegistry,
    handler: Option<Arc<dyn ClientHandler>>,
    pending: PendingMap,
    client_sampling: std::sync::atomic::AtomicBool,
    client_elicitation: std::sync::atomic::AtomicBool,
    sink: Mutex<Option<NotificationSink>>,
}

/// Error a server sends as a JSON-RPC error object.
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl McpServer {
    /// Builds a server over `registry` with `config`.
    pub fn new(registry: zf_tools::ToolRegistry, config: ServerConfig) -> Self {
        Self {
            config,
            registry,
            handler: None,
            pending: Mutex::new(std::collections::HashMap::new()),
            client_sampling: std::sync::atomic::AtomicBool::new(false),
            client_elicitation: std::sync::atomic::AtomicBool::new(false),
            sink: Mutex::new(None),
        }
    }

    /// Installs the handler that answers sampling and elicitation requests.
    pub fn with_client_handler(mut self, handler: Arc<dyn ClientHandler>) -> Self {
        self.handler = Some(handler);
        self
    }

    /// Installs the sink notifications are written to (progress, list-changed).
    pub fn set_notification_sink(&self, sink: NotificationSink) {
        *self.sink.lock().unwrap() = Some(sink);
    }

    /// Whether the client advertised the sampling capability.
    pub fn client_supports_sampling(&self) -> bool {
        self.client_sampling.load(Ordering::SeqCst)
    }

    /// Whether the client advertised the elicitation capability.
    pub fn client_supports_elicitation(&self) -> bool {
        self.client_elicitation.load(Ordering::SeqCst)
    }

    /// Returns the installed sink, if any.
    fn sink(&self) -> Option<NotificationSink> {
        self.sink.lock().unwrap().clone()
    }

    /// The names of every tool served, for tests and callers that want the
    /// list without the protocol.
    pub fn tool_names(&self) -> Vec<String> {
        self.registry
            .names()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    // --- notifications --------------------------------------------------

    /// Sends `notifications/tools/list_changed` when allowed.
    pub fn send_tools_changed(&self) -> Result<()> {
        self.send_list_changed(
            "tools",
            !self.tool_names().is_empty(),
            METHOD_TOOLS_LIST_CHANGED,
        )
    }

    /// Sends `notifications/prompts/list_changed`; this server serves no
    /// prompts, so it always refuses.
    pub fn send_prompts_changed(&self) -> Result<()> {
        self.send_list_changed("prompts", false, METHOD_PROMPTS_LIST_CHANGED)
    }

    /// Sends `notifications/resources/list_changed`; this server serves no
    /// resources, so it always refuses.
    pub fn send_resources_changed(&self) -> Result<()> {
        self.send_list_changed("resources", false, METHOD_RESOURCES_LIST_CHANGED)
    }

    fn send_list_changed(&self, surface: &str, served: bool, method: &str) -> Result<()> {
        if !self.config.dynamic_tools {
            return Err(McpError::Protocol(format!(
                "server `{}` advertises listChanged false for {surface}; enable dynamic_tools to send {method}",
                self.config.name
            )));
        }
        if !served {
            return Err(McpError::Protocol(format!(
                "server `{}` serves no {surface}, so {method} would announce a list the client was never told about",
                self.config.name
            )));
        }
        self.emit(&list_changed(method))
    }

    /// Sends `notifications/resources/updated` naming `uri`.
    ///
    /// Refused when the server never advertised subscriptions; an update with
    /// no subscribers is still a successful send when subscriptions were
    /// advertised.
    pub fn send_resource_updated(&self, uri: impl Into<String>) -> Result<()> {
        if !self.config.resource_subscriptions {
            return Err(McpError::Protocol(format!(
                "server `{}` advertises resources.subscribe false; enable resource_subscriptions to send notifications/resources/updated",
                self.config.name
            )));
        }
        let uri = uri.into();
        if uri.trim().is_empty() {
            return Err(McpError::Protocol(
                "notifications/resources/updated needs a uri".to_owned(),
            ));
        }
        self.emit(&resource_updated(uri))
    }

    /// Encodes `notification` and hands it to the installed sink or client
    /// handler.
    fn emit(&self, notification: &Notification) -> Result<()> {
        let frame = serde_json::to_string(notification)?;
        if let Some(sink) = self.sink() {
            return sink(frame);
        }
        if let Some(handler) = &self.handler {
            return handler.notify(frame);
        }
        Err(McpError::Protocol(
            "no notification sink or client handler is installed".to_owned(),
        ))
    }

    // --- server-initiated requests -------------------------------------

    /// Asks the client to run a model call (`sampling/createMessage`).
    ///
    /// Refused before anything is written when the client never advertised
    /// sampling, so a caller learns to fall back instead of waiting on an
    /// answer that cannot come.
    pub async fn sample(&self, request: SamplingRequest) -> Result<SamplingResult> {
        let handler = self.require_handler("sampling")?;
        if !self.client_supports_sampling() {
            return Err(McpError::Protocol(
                "client did not advertise the sampling capability".to_owned(),
            ));
        }
        let params = request.into_params()?;
        handler.sample(params).await
    }

    /// Asks the client's user for input (`elicitation/create`).
    pub async fn elicit(&self, request: ElicitRequest) -> Result<ElicitationResult> {
        let handler = self.require_handler("elicitation")?;
        if !self.client_supports_elicitation() {
            return Err(McpError::Protocol(
                "client did not advertise the elicitation capability".to_owned(),
            ));
        }
        let params = request.into_params()?;
        handler.elicit(params).await
    }

    fn require_handler(&self, what: &str) -> Result<Arc<dyn ClientHandler>> {
        self.handler.clone().ok_or_else(|| {
            McpError::Protocol(format!(
                "no client handler is installed, so {what} cannot be sent"
            ))
        })
    }

    /// Builds a progress reporter bound to this server's sink and `token`.
    ///
    /// A handler calls this with the request's `_meta.progressToken`; when the
    /// token is absent or no sink is installed the reporter is a no-op.
    pub fn progress_reporter(&self, token: Option<Value>) -> ProgressReporter {
        match (token, self.sink()) {
            (Some(token), Some(sink)) => ProgressReporter::new(token, sink),
            _ => ProgressReporter::disabled(),
        }
    }

    // --- inbound frames -------------------------------------------------

    /// Processes one decoded request and returns the response frame, if any.
    ///
    /// A notification (no id) produces no response. A response to a
    /// server-initiated request is routed to its waiter and produces none.
    pub async fn handle(&self, request: Request) -> Option<Response> {
        match request.method.as_str() {
            "initialize" => Some(self.respond(request.id, self.initialize(request.params))),
            "ping" => Some(Response::result(request.id, json!({}))),
            "tools/list" => Some(Response::result(request.id, self.list_tools())),
            "tools/call" => Some(self.dispatch_tool_call(request.id, request.params).await),
            other => Some(Response::error(
                request.id,
                error_object(RpcError::new(
                    CODE_METHOD_NOT_FOUND,
                    format!("unknown method `{other}`"),
                )),
            )),
        }
    }

    /// Routes a raw JSON frame from a transport.
    ///
    /// Distinguishes a request, a notification, and a response by shape (as
    /// the spec does): only a frame carrying a `method` is a request, so a
    /// late answer to a server request is delivered to its waiter rather than
    /// answered with a method-not-found error.
    pub async fn handle_frame(&self, frame: &str) -> Result<Option<Response>> {
        let value: Value = serde_json::from_str(frame)?;
        if value.get("method").is_some() {
            let request: Request = serde_json::from_value(value)?;
            return Ok(self.handle(request).await);
        }
        // No method: a response to a request this server sent.
        let response: Response = serde_json::from_value(value)?;
        self.route_response(response);
        Ok(None)
    }

    fn route_response(&self, response: Response) {
        let Some(id) = response.id.clone() else {
            return;
        };
        let key = id.to_string();
        let waiter = self.pending.lock().unwrap().remove(&key);
        if let Some(tx) = waiter {
            let _ = tx.send(response);
        }
    }

    /// Calls one tool by name with `arguments`, returning its result.
    ///
    /// This is [`Self::dispatch_tool_call`] without the JSON-RPC envelope, for
    /// an in-process caller or test.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<CallToolResult> {
        let tool = self
            .registry
            .get(name)
            .ok_or_else(|| McpError::Protocol(format!("unknown tool `{name}`")))?;
        match tool.call(arguments).await {
            Ok(text) => Ok(CallToolResult::text(text)),
            Err(error) => Ok(CallToolResult::error(error.to_string())),
        }
    }

    fn respond(&self, id: RequestId, result: std::result::Result<Value, RpcError>) -> Response {
        match result {
            Ok(value) => Response::result(id, value),
            Err(error) => Response::error(id, error_object(error)),
        }
    }

    fn initialize(&self, params: Option<Value>) -> std::result::Result<Value, RpcError> {
        let params = params.unwrap_or(Value::Null);
        let capability_block = params.get("capabilities").cloned().unwrap_or(Value::Null);
        let capabilities: Capabilities = if capability_block.is_null() {
            Capabilities::default()
        } else {
            serde_json::from_value(capability_block).map_err(|error| {
                RpcError::new(
                    CODE_INVALID_PARAMS,
                    format!("invalid initialize capabilities: {error}"),
                )
            })?
        };
        // The latest handshake is the client's word; a later one that drops a
        // capability must not leave the earlier claim behind.
        self.client_sampling
            .store(capabilities.advertises("sampling"), Ordering::SeqCst);
        self.client_elicitation
            .store(capabilities.advertises("elicitation"), Ordering::SeqCst);

        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let version = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .find(|&&supported| supported == requested)
            .copied()
            .unwrap_or(SERVER_PROTOCOL_VERSION);

        let mut server_capabilities = json!({
            "tools": { "listChanged": self.config.dynamic_tools },
        });
        if self.config.resource_subscriptions {
            server_capabilities["resources"] = json!({
                "subscribe": true,
                "listChanged": self.config.dynamic_tools,
            });
        }

        let mut result = json!({
            "protocolVersion": version,
            "capabilities": server_capabilities,
            "serverInfo": { "name": self.config.name, "version": self.config.version },
        });
        if let Some(instructions) = self.config.instructions.as_deref()
            && !instructions.trim().is_empty()
        {
            result["instructions"] = json!(instructions);
        }
        Ok(result)
    }

    fn list_tools(&self) -> Value {
        let tools: Vec<Value> = self
            .registry
            .names()
            .into_iter()
            .filter_map(|name| self.registry.get(name))
            .map(|tool| {
                let mut entry = json!({
                    "name": tool.name(),
                    "inputSchema": tool.parameters_schema(),
                });
                if !tool.description().is_empty() {
                    entry["description"] = json!(tool.description());
                }
                if tool.is_read_only() {
                    entry["annotations"] = json!({ "readOnlyHint": true });
                }
                entry
            })
            .collect();
        json!({ "tools": tools })
    }

    async fn dispatch_tool_call(&self, id: RequestId, params: Option<Value>) -> Response {
        let params = params.unwrap_or(Value::Null);
        let name = match params.get("name").and_then(Value::as_str) {
            Some(name) => name.trim().to_owned(),
            None => {
                return Response::error(
                    id,
                    error_object(RpcError::new(
                        CODE_INVALID_PARAMS,
                        "tools/call needs a tool name",
                    )),
                );
            }
        };
        if name.is_empty() {
            return Response::error(
                id,
                error_object(RpcError::new(
                    CODE_INVALID_PARAMS,
                    "tools/call needs a non-empty tool name",
                )),
            );
        }
        let Some(tool) = self.registry.get(&name) else {
            return Response::error(
                id,
                error_object(RpcError::new(
                    CODE_INVALID_PARAMS,
                    format!("unknown tool `{name}`"),
                )),
            );
        };
        let arguments = match params.get("arguments") {
            Some(value) if !value.is_null() => value.clone(),
            _ => Value::Object(serde_json::Map::new()),
        };
        // A tool failure is a *result* flagged `isError`, not a JSON-RPC error:
        // a client distinguishes "the tool failed" from "the request was
        // malformed" and acts differently on each.
        let result = match tool.call(arguments).await {
            Ok(text) => CallToolResult::text(text),
            Err(error) => CallToolResult::error(error.to_string()),
        };
        let value = serde_json::to_value(result)
            .unwrap_or_else(|_| json!({ "content": [], "isError": true }));
        Response::result(id, value)
    }

    // --- transport loop -------------------------------------------------

    /// Runs the server over `transport` until the peer closes its end.
    ///
    /// Reads one frame at a time and writes each response. A server-initiated
    /// request issued by a handler is answered by the installed
    /// [`ClientHandler`], so the loop never needs a second reader: the
    /// handler owns the answer.
    pub async fn serve(&self, transport: Arc<dyn Transport>) -> Result<()> {
        // Notifications are emitted from synchronous handler code; the sink
        // forwards them onto the same stream through a task rather than
        // blocking the caller, so a handler never deadlocks on its own write.
        let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let sink: NotificationSink = Arc::new(move |frame: String| {
            notify_tx
                .send(frame)
                .map_err(|_| McpError::Protocol("notification channel closed".to_owned()))
        });
        self.set_notification_sink(sink);

        let writer = Arc::clone(&transport);
        let pump = tokio::spawn(async move {
            while let Some(frame) = notify_rx.recv().await {
                if writer.send(frame).await.is_err() {
                    return;
                }
            }
        });

        let result = async {
            while let Some(frame) = transport.recv().await? {
                if frame.trim().is_empty() {
                    continue;
                }
                match self.handle_frame(&frame).await {
                    Ok(Some(response)) => {
                        transport.send(serde_json::to_string(&response)?).await?;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let response = Response::error(
                            RequestId::Number(0),
                            error_object(RpcError::new(CODE_PARSE_ERROR, error.to_string())),
                        );
                        transport.send(serde_json::to_string(&response)?).await?;
                    }
                }
            }
            Ok(())
        }
        .await;

        *self.sink.lock().unwrap() = None;
        pump.abort();
        result
    }
}

fn error_object(error: RpcError) -> ErrorObject {
    ErrorObject {
        code: error.code,
        message: error.message,
        data: None,
    }
}
