//! End-to-end wiring of `zf-hooks`, `zf-redact` and `zf-telemetry` into the
//! runtime, exercised through the public `zf_runtime` builder surface.
//!
//! Three properties are proven together:
//!
//! 1. a `PreToolUse` hook that blocks a tool call refuses it (the tool never
//!    runs and the refusal is recorded);
//! 2. a credential a tool or the model surfaces is redacted before it reaches
//!    the durable event log, while the in-memory conversation the model sees
//!    keeps the original value;
//! 3. the telemetry sink receives the run and tool spans.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use zf_core::{Config, Event, Result, ToolCall};
use zf_hooks::{Config as HookConfig, Engine, EngineOptions, Event as HookEvent, HookCommand};
use zf_model::{CompletionRequest, CompletionResponse, ModelClient};
use zf_redact::Redactor;
use zf_runtime::Runner;
use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
use zf_telemetry::MemorySink;
use zf_tools::{Tool, ToolRegistry};

/// The credential the tool leaks and the model echoes; it must never appear in
/// the event log but must be visible to the model in-memory.
const API_KEY: &str = "sk-proj-SECRET_test_key_value_0123456789";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// A read-only tool that returns `API_KEY`, so a `ToolResult` event would leak
/// it verbatim without a redactor.
struct LeakyTool;

#[async_trait]
impl Tool for LeakyTool {
    fn name(&self) -> &str {
        "leak"
    }
    fn description(&self) -> &str {
        "returns a credential"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object" })
    }
    fn is_read_only(&self) -> bool {
        true
    }
    async fn call(&self, _args: serde_json::Value) -> Result<String> {
        Ok(format!("config loaded; api_key={API_KEY}"))
    }
}

/// A model that records every request it sees and replays a fixed script, so
/// the test can assert what the model observed in-memory.
struct RecordingModel {
    script: Mutex<Vec<CompletionResponse>>,
    seen: Mutex<Vec<CompletionRequest>>,
}

impl RecordingModel {
    fn new(script: Vec<CompletionResponse>) -> Self {
        Self {
            script: Mutex::new(script),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen_requests(&self) -> Vec<CompletionRequest> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl ModelClient for RecordingModel {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.seen.lock().unwrap().push(request);
        let mut script = self.script.lock().unwrap();
        if script.is_empty() {
            return Err(zf_core::ZfError::Model("script exhausted".into()));
        }
        Ok(script.remove(0))
    }
}

fn leak_call() -> ToolCall {
    ToolCall {
        call_id: "call-1".into(),
        name: "leak".into(),
        args: serde_json::json!({}),
    }
}

fn config(dir: &tempfile::TempDir) -> Config {
    Config {
        max_steps: 8,
        workspace_root: dir.path().to_path_buf(),
    }
}

// ---------------------------------------------------------------------------
// 1. A PreToolUse hook that blocks refuses the call
// ---------------------------------------------------------------------------

/// A hook runner that blocks every PreToolUse dispatch by exiting 2.
struct BlockingHook;

#[async_trait]
impl zf_hooks::HookRunner for BlockingHook {
    async fn run(
        &self,
        _command: &str,
        _payload: &[u8],
        _cwd: &str,
        _env: &[String],
        _timeout: Duration,
    ) -> std::io::Result<zf_hooks::ProcessOutput> {
        Ok(zf_hooks::ProcessOutput {
            stderr: "blocked: leak is forbidden".into(),
            exit_code: Some(2),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn pre_tool_use_hook_refuses_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut hooks = HookConfig::new();
    hooks.insert(HookEvent::PreToolUse, HookCommand::new("deny-leak"));
    let engine = Arc::new(
        Engine::new(EngineOptions {
            hooks,
            runner: Some(Box::new(BlockingHook)),
            ..Default::default()
        })
        .unwrap(),
    );

    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(LeakyTool));

    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = Runner::new(
        Arc::new(RecordingModel::new(vec![
            CompletionResponse::with_tool_calls("", vec![leak_call()]),
            CompletionResponse::text("done"),
        ])),
        tools,
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        config(&dir),
    )
    .with_hooks(engine);

    let outcome = runner.run("read the config").await.unwrap();
    assert_eq!(outcome.content, "done");

    let events = event_log.read_all(&outcome.run_id).await.unwrap();
    let result = events
        .iter()
        .find_map(|record| match &record.event {
            Event::ToolResult {
                output, is_error, ..
            } => Some((output.clone(), is_error)),
            _ => None,
        })
        .expect("a tool result is recorded");

    // The hook blocked the call, so the tool's own output never appears and
    // the recorded result is the hook's refusal.
    assert!(result.1, "a hook-blocked call is recorded as an error");
    assert!(result.0.contains("blocked"), "got: {}", result.0);
    assert!(
        !result.0.contains(API_KEY),
        "the tool must not have run: {}",
        result.0
    );
}

// ---------------------------------------------------------------------------
// 2. + 3. Redaction before the log, telemetry spans, in-memory intact
// ---------------------------------------------------------------------------

#[tokio::test]
async fn secret_is_redacted_from_the_log_but_not_from_the_model() {
    let dir = tempfile::tempdir().unwrap();

    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(LeakyTool));

    let model = Arc::new(RecordingModel::new(vec![
        // Turn 1: call the leaky tool.
        CompletionResponse::with_tool_calls("", vec![leak_call()]),
        // Turn 2: echo the key back, exercising ModelResponse redaction.
        CompletionResponse::text(format!("I saw api_key={API_KEY} in the output")),
    ]));

    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let telemetry = Arc::new(MemorySink::new());

    let runner = Runner::new(
        model.clone(),
        tools,
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        config(&dir),
    )
    .with_redactor(Arc::new(Redactor::new()))
    .with_telemetry(telemetry.clone());

    let outcome = runner.run("read the config").await.unwrap();

    // The model saw the second turn's request, which carried the unredacted
    // tool output in-memory.
    let requests = model.seen_requests();
    assert!(
        requests.iter().any(|request| request
            .messages
            .iter()
            .any(|m| { m.role == zf_core::Role::Tool && m.content.contains(API_KEY) })),
        "the model must see the unredacted tool output in-memory"
    );

    // The durable log never holds the credential.
    let events = event_log.read_all(&outcome.run_id).await.unwrap();
    let logged = serde_json::to_string(&events).unwrap();
    assert!(
        !logged.contains(API_KEY),
        "the API key leaked into the event log"
    );
    assert!(
        logged.contains(zf_redact::PLACEHOLDER),
        "the log must carry the redaction placeholder"
    );

    let tool_result = events
        .iter()
        .find_map(|record| match &record.event {
            Event::ToolResult { output, .. } => Some(output.clone()),
            _ => None,
        })
        .unwrap();
    assert!(tool_result.contains("config loaded"), "{tool_result}");
    assert!(!tool_result.contains(API_KEY), "{tool_result}");
}

#[tokio::test]
async fn telemetry_receives_run_and_tool_spans() {
    let dir = tempfile::tempdir().unwrap();

    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(LeakyTool));

    let telemetry = Arc::new(MemorySink::new());
    let runner = Runner::new(
        Arc::new(zf_model::FakeModel::new(vec![
            CompletionResponse::with_tool_calls("", vec![leak_call()]),
            CompletionResponse::text("done"),
        ])),
        tools,
        Arc::new(JsonlEventLog::new(dir.path().join("sessions"))),
        Arc::new(MemoryCheckpointStore::default()),
        config(&dir),
    )
    .with_telemetry(telemetry.clone())
    // Redaction must not drop the tool span; prove they compose.
    .with_redactor(Arc::new(Redactor::new()));

    let outcome = runner.run("go").await.unwrap();
    assert_eq!(outcome.content, "done");

    let spans = telemetry.events();
    let types: Vec<&str> = spans
        .iter()
        .map(|event| event.event_type.as_str())
        .collect();
    assert!(types.contains(&"run.started"), "spans: {types:?}");
    assert!(types.contains(&"run.completed"), "spans: {types:?}");
    assert!(types.contains(&"tool.call"), "spans: {types:?}");

    let tool_span = spans
        .iter()
        .find(|event| event.event_type == "tool.call")
        .unwrap();
    assert_eq!(tool_span.run_id, outcome.run_id.0);
    assert_eq!(tool_span.data.get("tool").unwrap(), "leak");

    // Telemetry respects the redactor: no credential in any span payload.
    let serialized = serde_json::to_string(&spans).unwrap();
    assert!(!serialized.contains(API_KEY), "telemetry leaked the key");
}
