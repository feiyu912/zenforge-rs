//! The gated tool pipeline, live event stream and cancellation, exercised
//! through the public `zf_runtime` API.
//!
//! Each test builds a runner over a temporary workspace, drives one scripted
//! model turn, and inspects either the event log or the checkpointed
//! conversation. The gates themselves come from `zf_policy` and
//! `zf_approval`; nothing here reaches the network.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{Notify, mpsc, oneshot};
use zf_approval::{
    ApprovalBroker, Approver, Decision as ApprovalDecision, GrantPattern, GrantStore,
};
use zf_core::{Config, Event, Message, RunId, ToolCall};
use zf_model::{CompletionRequest, CompletionResponse, FakeModel, ModelClient};
use zf_policy::{Decision as PolicyDecision, Policy, Rule, RuleMatch};
use zf_runtime::{Gates, Runner};
use zf_store::{
    Checkpoint, CheckpointState, CheckpointStore, EventLog, JsonlEventLog, MemoryCheckpointStore,
};
use zf_tools::{ReadFileTool, ToolRegistry};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

struct Harness {
    runner: Runner,
    event_log: Arc<JsonlEventLog>,
    _checkpoints: Arc<MemoryCheckpointStore>,
    _dir: tempfile::TempDir,
}

fn registry(dir: &tempfile::TempDir) -> ToolRegistry {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(ReadFileTool::new(dir.path()).unwrap()));
    tools
}

fn config(dir: &tempfile::TempDir) -> Config {
    Config {
        max_steps: 8,
        workspace_root: dir.path().to_path_buf(),
    }
}

fn read_call(call_id: &str) -> ToolCall {
    ToolCall {
        call_id: call_id.into(),
        name: "read_file".into(),
        args: serde_json::json!({ "path": "hello.txt" }),
    }
}

fn harness(script: Vec<CompletionResponse>, gates: Option<Gates>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let checkpoints = Arc::new(MemoryCheckpointStore::default());
    let mut runner = Runner::new(
        Arc::new(FakeModel::new(script)),
        registry(&dir),
        event_log.clone(),
        checkpoints.clone(),
        config(&dir),
    );
    if let Some(gates) = gates {
        runner = runner.with_gates(gates);
    }
    Harness {
        runner,
        event_log,
        _checkpoints: checkpoints,
        _dir: dir,
    }
}

fn prompt_tool_policy(name: &str) -> Arc<Policy> {
    Arc::new(
        Policy::from_rules(vec![Rule {
            decision: PolicyDecision::Prompt,
            r#match: RuleMatch::ToolName(name.to_string()),
        }])
        .unwrap(),
    )
}

fn tool_results(events: &[zf_core::EventRecord]) -> Vec<(String, bool)> {
    events
        .iter()
        .filter_map(|record| match &record.event {
            Event::ToolResult {
                output, is_error, ..
            } => Some((output.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

async fn read_events(event_log: &JsonlEventLog, run_id: &RunId) -> Vec<zf_core::EventRecord> {
    event_log.read_all(run_id).await.unwrap()
}

/// Resolves every request the broker sees with `decision`, then returns.
fn auto_resolve(broker: Arc<ApprovalBroker>, decision: ApprovalDecision) -> oneshot::Receiver<()> {
    let (done_tx, done_rx) = oneshot::channel();
    tokio::spawn(async move {
        loop {
            if let Some(request) = broker.pending().into_iter().next()
                && broker
                    .resolve(&request.id, decision.clone(), Approver::User)
                    .is_ok()
            {
                let _ = done_tx.send(());
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    done_rx
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn policy_denial_becomes_an_error_tool_result() {
    let gates = Gates {
        policy: Some(Arc::new(Policy::default())), // denies everything
        ..Gates::default()
    };
    let harness = harness(
        vec![
            CompletionResponse::with_tool_calls("", vec![read_call("call-1")]),
            CompletionResponse::text("done"),
        ],
        Some(gates),
    );

    let outcome = harness.runner.run("read hello.txt").await.unwrap();
    assert_eq!(outcome.content, "done");

    let events = read_events(&harness.event_log, &outcome.run_id).await;
    assert_eq!(
        tool_results(&events),
        vec![("denied by policy".to_string(), true)]
    );
}

#[tokio::test]
async fn prompt_without_a_broker_fails_closed() {
    let gates = Gates {
        policy: Some(prompt_tool_policy("read_file")),
        approval: None,
        ..Gates::default()
    };
    let harness = harness(
        vec![
            CompletionResponse::with_tool_calls("", vec![read_call("call-1")]),
            CompletionResponse::text("done"),
        ],
        Some(gates),
    );

    let outcome = harness.runner.run("read hello.txt").await.unwrap();
    let events = read_events(&harness.event_log, &outcome.run_id).await;
    assert_eq!(
        tool_results(&events),
        vec![("approval required but no broker".to_string(), true)]
    );
}

#[tokio::test]
async fn an_approved_request_lets_the_tool_run() {
    let broker = Arc::new(ApprovalBroker::new());
    let gates = Gates {
        policy: Some(prompt_tool_policy("read_file")),
        approval: Some(broker.clone()),
        ..Gates::default()
    };
    let harness = harness(
        vec![
            CompletionResponse::with_tool_calls("", vec![read_call("call-1")]),
            CompletionResponse::text("done"),
        ],
        Some(gates),
    );
    let resolved = auto_resolve(broker.clone(), ApprovalDecision::Approved);

    let outcome = harness.runner.run("read hello.txt").await.unwrap();
    resolved.await.unwrap();

    let events = read_events(&harness.event_log, &outcome.run_id).await;
    assert_eq!(
        tool_results(&events),
        vec![("hello from disk\n".to_string(), false)]
    );

    let resolutions = broker.resolutions();
    assert_eq!(resolutions.len(), 1);
    assert_eq!(resolutions[0].approver, Approver::User);
}

#[tokio::test]
async fn a_session_approval_is_reused_for_the_next_call() {
    let broker = Arc::new(ApprovalBroker::new());
    let grants = Arc::new(GrantStore::new());
    let gates = Gates {
        policy: Some(prompt_tool_policy("read_file")),
        approval: Some(broker.clone()),
        grants: Some(grants),
        ..Gates::default()
    };
    let harness = harness(
        vec![
            CompletionResponse::with_tool_calls("", vec![read_call("call-1"), read_call("call-2")]),
            CompletionResponse::text("done"),
        ],
        Some(gates),
    );
    let resolved = auto_resolve(broker.clone(), ApprovalDecision::ApprovedForSession);

    let outcome = harness.runner.run("read twice").await.unwrap();
    resolved.await.unwrap();

    let events = read_events(&harness.event_log, &outcome.run_id).await;
    assert_eq!(
        tool_results(&events),
        vec![
            ("hello from disk\n".to_string(), false),
            ("hello from disk\n".to_string(), false),
        ]
    );
    // The session grant covered the second call: one request, one resolution.
    assert_eq!(broker.resolutions().len(), 1);
}

#[tokio::test]
async fn a_standing_grant_skips_the_approval_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();

    let run_id = RunId::new();
    let checkpoints = Arc::new(MemoryCheckpointStore::default());
    checkpoints
        .save(&Checkpoint {
            run_id: run_id.clone(),
            seq: 5,
            state: CheckpointState::ToolTurn,
            messages: vec![
                Message::system("You are a helpful agent. Use tools when needed."),
                Message::user("read hello.txt"),
            ],
        })
        .await
        .unwrap();

    let grants = Arc::new(GrantStore::new());
    grants.grant(&run_id.0, GrantPattern::ToolName("read_file".into()));
    let gates = Gates {
        policy: Some(prompt_tool_policy("read_file")),
        approval: None, // the grant must be what allows the call
        grants: Some(grants),
        ..Gates::default()
    };

    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = Runner::new(
        Arc::new(FakeModel::new(vec![
            CompletionResponse::with_tool_calls("", vec![read_call("call-1")]),
            CompletionResponse::text("done"),
        ])),
        registry(&dir),
        event_log.clone(),
        checkpoints,
        config(&dir),
    )
    .with_gates(gates);

    let outcome = runner.resume(&run_id).await.unwrap();
    let events = read_events(&event_log, &outcome.run_id).await;
    assert_eq!(
        tool_results(&events),
        vec![("hello from disk\n".to_string(), false)]
    );
}

#[tokio::test]
async fn subscribers_receive_the_emitted_records() {
    let harness = harness(
        vec![
            CompletionResponse::with_tool_calls("", vec![read_call("call-1")]),
            CompletionResponse::text("done"),
        ],
        None,
    );
    let mut receiver = harness.runner.subscribe();

    let outcome = harness.runner.run("read hello.txt").await.unwrap();

    let mut streamed = Vec::new();
    while let Ok(record) = receiver.try_recv() {
        streamed.push(record);
    }
    let logged = read_events(&harness.event_log, &outcome.run_id).await;

    assert_eq!(
        streamed
            .iter()
            .map(|r| r.event.type_name())
            .collect::<Vec<_>>(),
        logged
            .iter()
            .map(|r| r.event.type_name())
            .collect::<Vec<_>>()
    );
    assert!(!streamed.is_empty(), "the stream must carry the run");
    assert_eq!(streamed.last().unwrap().event.type_name(), "run_completed");
}

/// Returns a tool call on the first request, after waiting to be released.
struct PausingModel {
    calls: AtomicUsize,
    started: mpsc::UnboundedSender<()>,
    release: Notify,
}

#[async_trait]
impl ModelClient for PausingModel {
    async fn complete(&self, _request: CompletionRequest) -> zf_core::Result<CompletionResponse> {
        let call_index = self.calls.fetch_add(1, Ordering::SeqCst);
        if call_index == 0 {
            self.started.send(()).unwrap();
            self.release.notified().await;
            Ok(CompletionResponse::with_tool_calls(
                "",
                vec![read_call("call-1")],
            ))
        } else {
            Ok(CompletionResponse::text("done"))
        }
    }
}

#[tokio::test]
async fn cancelling_stops_the_run_at_the_next_step_boundary() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();

    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let model = Arc::new(PausingModel {
        calls: AtomicUsize::new(0),
        started: started_tx,
        release: Notify::new(),
    });
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let checkpoints = Arc::new(MemoryCheckpointStore::default());
    let runner = Arc::new(Runner::new(
        model.clone(),
        registry(&dir),
        event_log.clone(),
        checkpoints.clone(),
        config(&dir),
    ));

    let run_id = RunId::new();
    let handle = tokio::spawn({
        let runner = runner.clone();
        let run_id = run_id.clone();
        async move { runner.run_with_id(run_id, "read hello.txt").await }
    });

    started_rx.recv().await.unwrap();
    // Cancelling while the model call is still in flight must interrupt it
    // immediately (select! at the call site), not at the next step boundary.
    // The model is deliberately never released: the cancel branch must win.
    runner.cancel_run(&run_id);

    let outcome = handle.await.unwrap();
    assert!(outcome.is_err(), "a cancelled run must not complete");
    assert_eq!(model.calls.load(Ordering::SeqCst), 1, "no further step");

    let run_id = std::fs::read_dir(dir.path().join("sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name()
        .to_str()
        .unwrap()
        .to_string();
    let events = read_events(&event_log, &RunId(run_id.clone())).await;
    let types: Vec<&str> = events.iter().map(|e| e.event.type_name()).collect();
    assert_eq!(
        types,
        vec!["run_started", "model_request", "run_cancelled"],
        "cancellation during the model call must not emit a model response or tool events"
    );
    assert!(
        tool_results(&events).is_empty(),
        "nothing runs after the model call was interrupted"
    );

    let checkpoint = checkpoints.load(&RunId(run_id)).await.unwrap().unwrap();
    assert_eq!(checkpoint.state, CheckpointState::Failed);
}

#[tokio::test]
async fn the_second_model_request_carries_the_tool_protocol() {
    let harness = harness(
        vec![
            CompletionResponse::with_tool_calls("working", vec![read_call("call-1")]),
            CompletionResponse::text("done"),
        ],
        None,
    );

    let outcome = harness.runner.run("read hello.txt").await.unwrap();
    let events = read_events(&harness.event_log, &outcome.run_id).await;

    let requests: Vec<&Vec<Message>> = events
        .iter()
        .filter_map(|record| match &record.event {
            Event::ModelRequest { messages } => Some(messages),
            _ => None,
        })
        .collect();
    assert_eq!(requests.len(), 2);

    let second = requests[1];
    let assistant = second
        .iter()
        .rev()
        .find(|message| message.role == zf_core::Role::Assistant)
        .expect("assistant turn");
    assert_eq!(assistant.content, "working");
    assert_eq!(assistant.tool_calls, vec![read_call("call-1")]);

    let tool = second.last().expect("tool result turn");
    assert_eq!(tool.role, zf_core::Role::Tool);
    assert_eq!(tool.tool_call_id.as_deref(), Some("call-1"));
    assert!(!tool.is_error);
    assert_eq!(tool.content, "hello from disk\n");
}
