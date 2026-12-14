//! Offline tests for the MCP server half: initialize, tools/list, tools/call,
//! notifications, progress, sampling, and elicitation. Everything runs over
//! in-memory channels or direct calls; no network or child process.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_mcp::protocol::ContentBlock;
use zf_mcp::sampling::{SamplingMessage, SamplingRequest, SamplingResult, SamplingRole};
use zf_mcp::server::{McpServer, ServerConfig};
use zf_mcp::{
    CallToolResult, ClientHandler, ElicitRequest, ElicitationAction, ElicitationResult, McpError,
    NotificationSink,
};
use zf_tools::ToolRegistry;

/// A client handler that records what the server asked and answers with
/// canned values. It stands in for the connected MCP client.
#[derive(Default)]
struct ScriptedClient {
    sampled: Mutex<Vec<Value>>,
    elicited: Mutex<Vec<Value>>,
    notified: Mutex<Vec<String>>,
}

#[async_trait]
impl ClientHandler for ScriptedClient {
    async fn sample(&self, params: Value) -> zf_mcp::Result<SamplingResult> {
        self.sampled.lock().unwrap().push(params);
        Ok(SamplingResult {
            role: SamplingRole::Assistant,
            content: ContentBlock::text("sampled answer"),
            model: "client-model".to_owned(),
            stop_reason: Some("endTurn".to_owned()),
        })
    }

    async fn elicit(&self, params: Value) -> zf_mcp::Result<ElicitationResult> {
        self.elicited.lock().unwrap().push(params);
        Ok(ElicitationResult {
            action: ElicitationAction::Accept,
            content: Some(
                [(String::from("repo"), json!("zenforge"))]
                    .into_iter()
                    .collect(),
            ),
        })
    }

    fn notify(&self, frame: String) -> zf_mcp::Result<()> {
        self.notified.lock().unwrap().push(frame);
        Ok(())
    }
}

fn registry() -> ToolRegistry {
    let dir = tempfile::tempdir().unwrap();
    ToolRegistry::with_builtins(dir.path()).unwrap()
}

fn server_with(handler: Option<Arc<ScriptedClient>>, dynamic: bool) -> McpServer {
    let mut config = ServerConfig::new("test-server", "1.2.3");
    config.dynamic_tools = dynamic;
    let server = McpServer::new(registry(), config);
    match handler {
        Some(handler) => server.with_client_handler(handler),
        None => server,
    }
}

fn initialize_request(capabilities: Value) -> zf_mcp::jsonrpc::Request {
    zf_mcp::jsonrpc::Request::new(
        1_i64,
        "initialize",
        Some(json!({
            "protocolVersion": "2025-06-18",
            "capabilities": capabilities,
            "clientInfo": {"name": "test", "version": "0"},
        })),
    )
}

use zf_mcp::jsonrpc::Request;

#[tokio::test]
async fn initialize_advertises_tools_and_negotiates_version() {
    let server = server_with(None, false);
    let response = server.handle(initialize_request(json!({}))).await.unwrap();
    let result = response.result.expect("initialize result");
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["serverInfo"]["name"], "test-server");
    assert_eq!(result["serverInfo"]["version"], "1.2.3");
    assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
    assert!(!server.client_supports_sampling());
    assert!(!server.client_supports_elicitation());
}

#[tokio::test]
async fn initialize_remembers_client_capabilities() {
    let server = server_with(None, false);
    server
        .handle(initialize_request(
            json!({"sampling": {}, "elicitation": {}}),
        ))
        .await
        .unwrap();
    assert!(server.client_supports_sampling());
    assert!(server.client_supports_elicitation());

    // A later initialize that drops them must clear the earlier claim.
    server.handle(initialize_request(json!({}))).await.unwrap();
    assert!(!server.client_supports_sampling());
    assert!(!server.client_supports_elicitation());
}

#[tokio::test]
async fn initialize_falls_back_to_a_supported_version_for_unknown() {
    let server = server_with(None, false);
    let request = Request::new(
        9_i64,
        "initialize",
        Some(json!({"protocolVersion": "1999-01-01", "capabilities": {}})),
    );
    let result = server.handle(request).await.unwrap().result.unwrap();
    assert_eq!(result["protocolVersion"], "2025-06-18");
}

#[tokio::test]
async fn tools_list_reports_every_registered_tool() {
    let server = server_with(None, false);
    let response = server
        .handle(Request::new(2_i64, "tools/list", None))
        .await
        .unwrap();
    let result = response.result.unwrap();
    let names: Vec<&str> = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"read_file"));
    assert!(names.contains(&"write_file"));
    // Read-only tools carry the annotation a client uses for approval.
    let read_file = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "read_file")
        .unwrap();
    assert_eq!(read_file["annotations"]["readOnlyHint"], true);
}

#[tokio::test]
async fn tools_call_runs_a_registered_tool() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hi there").unwrap();
    let server = McpServer::new(
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        ServerConfig::new("s", "0"),
    );

    let response = server
        .handle(Request::new(
            3_i64,
            "tools/call",
            Some(json!({"name": "read_file", "arguments": {"path": "hello.txt"}})),
        ))
        .await
        .unwrap();
    let result: CallToolResult = serde_json::from_value(response.result.unwrap()).unwrap();
    assert!(!result.is_error());
    assert!(result.join_text().contains("hi there"));
}

#[tokio::test]
async fn tools_call_unknown_tool_is_invalid_params() {
    let server = server_with(None, false);
    let response = server
        .handle(Request::new(
            4_i64,
            "tools/call",
            Some(json!({"name": "nope", "arguments": {}})),
        ))
        .await
        .unwrap();
    let error = response.error.expect("invalid params error");
    assert_eq!(error.code, -32602);
    assert!(error.message.contains("unknown tool"));
}

#[tokio::test]
async fn tools_call_tool_failure_is_a_result_not_a_protocol_error() {
    let server = server_with(None, false);
    // read_file on a path outside the root fails; the failure must surface as
    // an isError result, not a JSON-RPC error.
    let response = server
        .handle(Request::new(
            5_i64,
            "tools/call",
            Some(json!({"name": "read_file", "arguments": {"path": "../../etc/passwd"}})),
        ))
        .await
        .unwrap();
    assert!(response.error.is_none());
    let result: CallToolResult = serde_json::from_value(response.result.unwrap()).unwrap();
    assert!(result.is_error());
}

#[tokio::test]
async fn unknown_method_is_method_not_found() {
    let server = server_with(None, false);
    let response = server
        .handle(Request::new(6_i64, "resources/list", None))
        .await
        .unwrap();
    assert_eq!(response.error.unwrap().code, -32601);
}

#[tokio::test]
async fn sampling_is_refused_without_the_capability() {
    let handler = Arc::new(ScriptedClient::default());
    let server = server_with(Some(Arc::clone(&handler)), false);
    // No initialize: the client never claimed sampling.
    let error = server
        .sample(SamplingRequest {
            messages: vec![SamplingMessage::user_text("hi")],
            ..SamplingRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Protocol(m) if m.contains("sampling")));
    assert!(handler.sampled.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sampling_round_trips_through_the_client_handler() {
    let handler = Arc::new(ScriptedClient::default());
    let server = server_with(Some(Arc::clone(&handler)), false);
    server
        .handle(initialize_request(json!({"sampling": {}})))
        .await
        .unwrap();

    let result = server
        .sample(SamplingRequest {
            messages: vec![SamplingMessage::user_text("summarize")],
            system_prompt: Some("be terse".to_owned()),
            model_hint: Some("opus".to_owned()),
            max_tokens: 64,
        })
        .await
        .unwrap();
    assert_eq!(result.text(), "sampled answer");
    assert_eq!(result.model, "client-model");

    let recorded = handler.sampled.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["maxTokens"], 64);
    assert_eq!(recorded[0]["systemPrompt"], "be terse");
    assert_eq!(recorded[0]["modelPreferences"]["hints"][0]["name"], "opus");
}

#[tokio::test]
async fn elicitation_round_trips_through_the_client_handler() {
    let handler = Arc::new(ScriptedClient::default());
    let server = server_with(Some(Arc::clone(&handler)), false);
    server
        .handle(initialize_request(json!({"elicitation": {}})))
        .await
        .unwrap();

    let result = server
        .elicit(ElicitRequest::new("Pick a repo", None))
        .await
        .unwrap();
    assert_eq!(result.action, ElicitationAction::Accept);
    assert_eq!(result.accepted_content().unwrap()["repo"], "zenforge");
    assert_eq!(
        handler.elicited.lock().unwrap()[0]["message"],
        "Pick a repo"
    );
}

#[tokio::test]
async fn elicitation_is_refused_without_the_capability() {
    let handler = Arc::new(ScriptedClient::default());
    let server = server_with(Some(Arc::clone(&handler)), false);
    let error = server
        .elicit(ElicitRequest::new("Pick a repo", None))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Protocol(m) if m.contains("elicitation")));
}

#[tokio::test]
async fn sampling_without_a_handler_is_refused() {
    let server = server_with(None, false);
    server
        .handle(initialize_request(json!({"sampling": {}})))
        .await
        .unwrap();
    let error = server
        .sample(SamplingRequest {
            messages: vec![SamplingMessage::user_text("hi")],
            ..SamplingRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Protocol(m) if m.contains("client handler")));
}

#[tokio::test]
async fn progress_reports_flow_to_the_sink() {
    let handler = Arc::new(ScriptedClient::default());
    let server = server_with(Some(Arc::clone(&handler)), false);
    let frames = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    let sink: NotificationSink = Arc::new(move |frame| {
        captured.lock().unwrap().push(frame);
        Ok(())
    });
    server.set_notification_sink(sink);

    let reporter = server.progress_reporter(Some(json!("tok")));
    assert!(reporter.is_enabled());
    reporter.report(1.0, "phase one");
    reporter.report(2.0, "phase two");

    let captured = frames.lock().unwrap();
    assert_eq!(captured.len(), 2);
    let first: Value = serde_json::from_str(&captured[0]).unwrap();
    assert_eq!(first["method"], "notifications/progress");
    assert_eq!(first["params"]["progressToken"], "tok");
    assert_eq!(first["params"]["progress"], 1.0);

    // Without a token the reporter is a no-op.
    assert!(!server.progress_reporter(None).is_enabled());
}

#[tokio::test]
async fn list_changed_is_refused_when_not_dynamic() {
    let server = server_with(None, false);
    let error = server.send_tools_changed().unwrap_err();
    assert!(matches!(error, McpError::Protocol(m) if m.contains("listChanged false")));
}

#[tokio::test]
async fn list_changed_is_delivered_when_dynamic() {
    let handler = Arc::new(ScriptedClient::default());
    let server = server_with(Some(Arc::clone(&handler)), true);
    server.send_tools_changed().unwrap();

    let notified = handler.notified.lock().unwrap();
    let frame: Value = serde_json::from_str(&notified[0]).unwrap();
    assert_eq!(frame["method"], "notifications/tools/list_changed");
}

#[tokio::test]
async fn resource_updated_requires_subscriptions() {
    let server = server_with(None, false);
    assert!(server.send_resource_updated("x://a").is_err());

    let handler = Arc::new(ScriptedClient::default());
    let mut config = ServerConfig::new("s", "0");
    config.resource_subscriptions = true;
    let server = McpServer::new(registry(), config).with_client_handler(handler.clone());
    server.send_resource_updated("x://a").unwrap();
    let frame: Value = serde_json::from_str(&handler.notified.lock().unwrap()[0]).unwrap();
    assert_eq!(frame["params"]["uri"], "x://a");
}

#[tokio::test]
async fn serve_runs_a_session_over_a_pipe_pair() {
    // A `Body` transport writes what it is given into a queue and reads
    // scripted replies; the server and the "client" share it directly.
    let (server_tx, server_in) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (server_out_tx, mut server_out) = tokio::sync::mpsc::unbounded_channel::<String>();

    let transport: Arc<dyn zf_mcp::transport::Transport> =
        Arc::new(PipeTransport::new(server_in, server_out_tx));
    let server = Arc::new(server_with(None, false));
    let running = {
        let server = Arc::clone(&server);
        let transport = Arc::clone(&transport);
        tokio::spawn(async move { server.serve(transport).await })
    };

    // initialize
    server_tx
        .send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2025-06-18", "capabilities": {}}})
            .to_string(),
        )
        .unwrap();
    let reply: Value = serde_json::from_str(&server_out.recv().await.unwrap()).unwrap();
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["serverInfo"]["name"], "test-server");

    // tools/list
    server_tx
        .send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}).to_string())
        .unwrap();
    let reply: Value = serde_json::from_str(&server_out.recv().await.unwrap()).unwrap();
    assert!(!reply["result"]["tools"].as_array().unwrap().is_empty());

    drop(server_tx); // close the input: the server loop ends
    let _ = running.await;
}

/// A transport backed by two channels, used to drive `serve` from a test.
struct PipeTransport {
    input: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<String>>,
    output: tokio::sync::mpsc::UnboundedSender<String>,
}

impl PipeTransport {
    fn new(
        input: tokio::sync::mpsc::UnboundedReceiver<String>,
        output: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Self {
        Self {
            input: tokio::sync::Mutex::new(input),
            output,
        }
    }
}

#[async_trait]
impl zf_mcp::transport::Transport for PipeTransport {
    async fn send(&self, msg: String) -> zf_mcp::Result<()> {
        self.output.send(msg).map_err(|_| McpError::StreamClosed)
    }

    async fn recv(&self) -> zf_mcp::Result<Option<String>> {
        Ok(self.input.lock().await.recv().await)
    }
}
