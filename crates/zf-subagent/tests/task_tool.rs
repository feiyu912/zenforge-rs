//! End-to-end coverage for the built-in `task` tool.
//!
//! Everything is offline: one scripted [`FakeModel`] is shared by the parent
//! run and every child run, so the script order pins down exactly which
//! `model_request` consumed which response.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use zf_approval::{ApprovalBroker, Approver, Decision as ApprovalDecision};
use zf_core::{Config, Event, RunId, ToolCall};
use zf_model::{CompletionResponse, FakeModel, ModelClient};
use zf_policy::{Decision as PolicyDecision, Policy, Rule, RuleMatch};
use zf_runtime::{Gates, Runner};
use zf_store::{CheckpointStore, EventLog, JsonlEventLog, MemoryCheckpointStore};
use zf_subagent::{SubagentOrchestrator, SubagentSpec, TASK_TOOL_NAME, TaskTool, builtin_specs};
use zf_tools::{Tool, ToolRegistry};

struct Harness {
    dir: tempfile::TempDir,
    event_log: Arc<dyn EventLog>,
    checkpoints: Arc<dyn CheckpointStore>,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let event_log: Arc<dyn EventLog> =
            Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let checkpoints: Arc<dyn CheckpointStore> = Arc::new(MemoryCheckpointStore::default());
        Self {
            dir,
            event_log,
            checkpoints,
        }
    }

    fn config(&self) -> Config {
        Config::new(self.dir.path())
    }

    /// An orchestrator over an empty base registry: the child runs in these
    /// tests need no tools of their own.
    fn orchestrator(&self, model: Arc<dyn ModelClient>) -> Arc<SubagentOrchestrator> {
        Arc::new(SubagentOrchestrator::new(
            model,
            Arc::clone(&self.event_log),
            Arc::clone(&self.checkpoints),
            Arc::new(ToolRegistry::new()),
            self.config(),
        ))
    }

    fn run_dir(&self, run_id: &RunId) -> std::path::PathBuf {
        self.dir.path().join("sessions").join(&run_id.0)
    }
}

fn helper_spec() -> SubagentSpec {
    SubagentSpec {
        name: "helper".into(),
        system_prompt: "You help with small jobs.".into(),
        allowed_tools: vec![],
    }
}

fn task_call(call_id: &str) -> ToolCall {
    ToolCall {
        call_id: call_id.into(),
        name: TASK_TOOL_NAME.into(),
        args: json!({ "spec": "helper", "task": "do it" }),
    }
}

/// Splits `[<spec>] subagent_run_id=<run_id> run <run_id>: <output>` back into
/// its parts.
fn split_task_output(output: &str, spec: &str) -> (RunId, String) {
    let rest = output
        .strip_prefix(&format!("[{spec}] subagent_run_id="))
        .unwrap_or_else(|| panic!("unexpected task output: {output}"));
    let (run_id, child_output) = rest
        .split_once(": ")
        .unwrap_or_else(|| panic!("unexpected task output: {output}"));
    // `rest` starts with `<run_id> run <run_id>`; the id is the first token.
    let run_id = run_id.split_whitespace().next().unwrap_or(run_id);
    (RunId(run_id.to_string()), child_output.to_string())
}

async fn tool_results(event_log: &Arc<dyn EventLog>, run_id: &RunId) -> Vec<(String, bool)> {
    event_log
        .read_all(run_id)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.event {
            Event::ToolResult {
                output, is_error, ..
            } => Some((output, is_error)),
            _ => None,
        })
        .collect()
}

/// Answers every pending approval with `decision`, then returns.
fn auto_approve(broker: Arc<ApprovalBroker>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if let Some(request) = broker.pending().into_iter().next() {
                broker
                    .resolve(
                        &request.id,
                        ApprovalDecision::Approved,
                        Approver::AutoRule("test-auto".into()),
                    )
                    .unwrap();
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
}

#[tokio::test]
async fn task_tool_runs_the_named_spec_and_reports_the_child_run() {
    let harness = Harness::new();
    let model: Arc<dyn ModelClient> =
        Arc::new(FakeModel::new(vec![CompletionResponse::text("child done")]));
    let tool = TaskTool::new(harness.orchestrator(model), vec![helper_spec()]).unwrap();

    let output = tool
        .call(json!({ "spec": "helper", "task": "do it" }))
        .await
        .unwrap();

    let (child_run_id, child_output) = split_task_output(&output, "helper");
    assert_eq!(child_output, "child done");
    assert!(
        harness.run_dir(&child_run_id).join("events.jsonl").exists(),
        "the child run must log its own events: {output}"
    );
    assert_eq!(tool.name(), TASK_TOOL_NAME);
    assert_eq!(tool.names(), vec!["helper"]);
}

#[test]
fn schema_enumerates_every_registered_spec() {
    let harness = Harness::new();
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![]));
    let specs = builtin_specs();
    let names: Vec<String> = {
        let mut names: Vec<String> = specs.iter().map(|spec| spec.name.clone()).collect();
        names.sort();
        names
    };
    assert_eq!(
        names,
        vec!["coder", "helper", "researcher", "reviewer"],
        "built-in roster must expose the four specialist roles"
    );
    let tool = TaskTool::new(harness.orchestrator(model), specs).unwrap();
    assert_eq!(
        tool.names(),
        vec!["coder", "helper", "researcher", "reviewer"]
    );

    let schema = tool.parameters_schema();
    let spec = &schema["properties"]["spec"];
    assert_eq!(
        spec["enum"],
        json!(["coder", "helper", "researcher", "reviewer"])
    );
    let description = spec["description"].as_str().unwrap();
    for name in &names {
        assert!(
            description.contains(name.as_str()),
            "spec description must mention `{name}`: {description}"
        );
    }
}

#[test]
fn builtin_specs_keep_research_and_review_read_only() {
    let specs = builtin_specs();
    let tools_for = |name: &str| -> Vec<String> {
        specs
            .iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("missing builtin spec `{name}`"))
            .allowed_tools
            .clone()
    };
    for role in ["researcher", "reviewer"] {
        let tools = tools_for(role);
        assert!(
            tools.contains(&"read_file".to_string()),
            "{role}: {tools:?}"
        );
        assert!(
            tools.contains(&"grep_files".to_string()),
            "{role}: {tools:?}"
        );
        for forbidden in ["write_file", "apply_patch", "shell"] {
            assert!(
                !tools.iter().any(|tool| tool == forbidden),
                "read-only `{role}` must not reach `{forbidden}`"
            );
        }
    }
    let coder = tools_for("coder");
    assert!(coder.contains(&"write_file".to_string()));
    assert!(coder.contains(&"shell".to_string()));
}

#[tokio::test]
async fn unknown_spec_is_a_tool_error() {
    let harness = Harness::new();
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![]));
    let tool = TaskTool::new(harness.orchestrator(model), vec![helper_spec()]).unwrap();

    let error = tool
        .call(json!({ "spec": "missing", "task": "do it" }))
        .await
        .unwrap_err();
    assert!(
        matches!(error, zf_core::ZfError::Tool(_)),
        "unknown specs must be tool errors, got {error:?}"
    );
    assert!(error.to_string().contains("unknown subagent spec: missing"));
}

#[tokio::test]
async fn missing_arguments_are_tool_errors() {
    let harness = Harness::new();
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![]));
    let tool = TaskTool::new(harness.orchestrator(model), vec![helper_spec()]).unwrap();

    for args in [json!({ "task": "do it" }), json!({ "spec": "helper" })] {
        let error = tool.call(args.clone()).await.unwrap_err();
        assert!(
            matches!(error, zf_core::ZfError::Tool(_)),
            "malformed args {args} must be a tool error, got {error:?}"
        );
    }
}

#[tokio::test]
async fn duplicate_specs_are_rejected_at_construction() {
    let harness = Harness::new();
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![]));

    let error = TaskTool::new(
        harness.orchestrator(model),
        vec![helper_spec(), helper_spec()],
    )
    .err()
    .expect("duplicate specs must be rejected");
    assert!(
        error
            .to_string()
            .contains("duplicate subagent spec: helper")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parent_run_delegates_to_a_child_run() {
    let harness = Harness::new();
    // Parent model_request #1 takes the tool call, the child run takes
    // `child done`, and the parent's second model_request takes `parent done`.
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![
        CompletionResponse::with_tool_calls("", vec![task_call("call-1")]),
        CompletionResponse::text("child done"),
        CompletionResponse::text("parent done"),
    ]));

    let tool = TaskTool::new(
        Arc::clone(&harness.orchestrator(Arc::clone(&model))),
        vec![helper_spec()],
    )
    .unwrap();
    let mut tools = ToolRegistry::new();
    tools.register(tool);

    let runner = Runner::new(
        model,
        tools,
        Arc::clone(&harness.event_log),
        Arc::clone(&harness.checkpoints),
        harness.config(),
    );

    let outcome = runner.run("delegate it").await.unwrap();
    assert_eq!(outcome.content, "parent done");

    let results = tool_results(&harness.event_log, &outcome.run_id).await;
    assert_eq!(results.len(), 1);
    assert!(!results[0].1, "the task call must succeed");
    assert!(
        results[0].0.contains("child done"),
        "the parent's tool result must carry the child output: {}",
        results[0].0
    );

    let (child_run_id, _) = split_task_output(&results[0].0, "helper");
    assert_ne!(child_run_id, outcome.run_id);
    assert!(
        harness.run_dir(&child_run_id).join("events.jsonl").exists(),
        "the child run directory must exist"
    );
    assert!(
        harness
            .run_dir(&outcome.run_id)
            .join("events.jsonl")
            .exists()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_call_passes_through_the_prompt_gate() {
    let harness = Harness::new();
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![
        CompletionResponse::with_tool_calls("", vec![task_call("call-1")]),
        CompletionResponse::text("child done"),
        CompletionResponse::text("parent done"),
    ]));

    let tool = TaskTool::new(
        Arc::clone(&harness.orchestrator(Arc::clone(&model))),
        vec![helper_spec()],
    )
    .unwrap();
    let mut tools = ToolRegistry::new();
    tools.register(tool);

    let broker = Arc::new(ApprovalBroker::new());
    let gates = Gates {
        policy: Some(Arc::new(
            Policy::from_rules(vec![Rule {
                decision: PolicyDecision::Prompt,
                r#match: RuleMatch::ToolName(TASK_TOOL_NAME.to_string()),
            }])
            .unwrap(),
        )),
        approval: Some(Arc::clone(&broker)),
        ..Gates::default()
    };
    let runner = Runner::new(
        model,
        tools,
        Arc::clone(&harness.event_log),
        Arc::clone(&harness.checkpoints),
        harness.config(),
    )
    .with_gates(gates);

    let approved = auto_approve(Arc::clone(&broker));
    let outcome = runner.run("delegate it").await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), approved)
        .await
        .expect("the task call must raise exactly one approval request")
        .unwrap();

    assert_eq!(outcome.content, "parent done");
    assert_eq!(broker.resolutions().len(), 1, "one approval, one task call");
    let results = tool_results(&harness.event_log, &outcome.run_id).await;
    assert_eq!(results.len(), 1);
    assert!(results[0].0.contains("child done"), "{}", results[0].0);
}
