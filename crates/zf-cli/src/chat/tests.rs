use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use zf_approval::{ApprovalBroker, ApprovalKind, ApprovalRequest, Decision};
use zf_core::{Config, Result, RunId, ToolCall};
use zf_model::{CompletionRequest, CompletionResponse, FakeModel, ModelClient};
use zf_runtime::{Gates, Runner};
use zf_store::{JsonlEventLog, MemoryCheckpointStore};
use zf_tools::{ReadFileTool, Tool, ToolRegistry};

use super::*;

/// Scripted stdin plus a captured stdout over a temp session root.
struct Harness {
    dir: tempfile::TempDir,
    script: &'static str,
}

impl Harness {
    fn new(script: &'static str) -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            script,
        }
    }

    fn workspace(&self) -> &Path {
        self.dir.path()
    }

    fn registry(&self) -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ReadFileTool::new(self.dir.path()).unwrap()));
        tools
    }

    fn runner(&self, model: Arc<dyn ModelClient>, gates: Option<Gates>) -> Arc<Runner> {
        self.runner_with(model, gates, false)
    }

    fn streaming_runner(&self, model: Arc<dyn ModelClient>) -> Arc<Runner> {
        self.runner_with(model, None, true)
    }

    fn runner_with(
        &self,
        model: Arc<dyn ModelClient>,
        gates: Option<Gates>,
        streaming: bool,
    ) -> Arc<Runner> {
        let mut runner = Runner::new(
            model,
            self.registry(),
            Arc::new(JsonlEventLog::new(self.dir.path().join("sessions"))),
            Arc::new(MemoryCheckpointStore::default()),
            Config::new(self.dir.path()),
        );
        if let Some(gates) = gates {
            runner = runner.with_gates(gates);
        }
        Arc::new(runner.with_streaming(streaming))
    }

    async fn run(
        &self,
        runner: Arc<Runner>,
        broker: Option<Arc<ApprovalBroker>>,
    ) -> (String, Option<RunId>) {
        self.run_with_tools(runner, broker, self.registry()).await
    }

    async fn run_with_tools(
        &self,
        runner: Arc<Runner>,
        broker: Option<Arc<ApprovalBroker>>,
        tools: ToolRegistry,
    ) -> (String, Option<RunId>) {
        let mut out = Vec::new();
        let last = run_session(
            runner,
            broker,
            tools,
            ChatOptions::new(self.dir.path()),
            self.dir.path(),
            None,
            self.script.as_bytes(),
            &mut out,
        )
        .await
        .unwrap();
        (String::from_utf8(out).unwrap(), last)
    }
}

fn text(content: &str) -> CompletionResponse {
    CompletionResponse::text(content)
}

/// Removes ANSI escape sequences so assertions can match plain text.
fn plain(out: &str) -> String {
    let mut result = String::with_capacity(out.len());
    let mut chars = out.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Skip CSI: ESC [ ... final-byte (0x40..=0x7e).
            if matches!(chars.next(), Some('[')) {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
        } else {
            result.push(c);
        }
    }
    result
}

#[tokio::test]
async fn multi_turn_conversation_answers_each_prompt_in_order() {
    let harness = Harness::new("first question\nsecond question\n/exit\n");
    let runner = harness.runner(
        Arc::new(FakeModel::new(vec![text("answer one"), text("answer two")])),
        None,
    );

    let (out, last) = harness.run(runner, None).await;
    let out = plain(&out);

    let one = out.find("assistant> answer one").expect("first answer");
    let two = out.find("assistant> answer two").expect("second answer");
    assert!(one < two, "turns render in prompt order:\n{out}");
    assert_eq!(
        out.matches("you>").count(),
        3,
        "a prompt per line, including /exit:\n{out}"
    );
    assert!(out.contains("bye"), "the session closes cleanly:\n{out}");
    assert!(last.is_some());
}

#[tokio::test]
async fn streamed_deltas_render_as_they_arrive() {
    let harness = Harness::new("stream please\n/exit\n");
    let runner =
        harness.streaming_runner(Arc::new(FakeModel::new(vec![text("hello streamed world")])));

    let (out, _) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(
        out.contains("assistant>"),
        "an assistant line opens:\n{out}"
    );
    assert!(
        out.contains("hello streamed world"),
        "the streamed content reaches the terminal:\n{out}"
    );
}

#[tokio::test]
async fn help_lists_every_builtin_command() {
    let harness = Harness::new("/help\n/exit\n");
    let runner = harness.runner(Arc::new(FakeModel::new(vec![])), None);

    let (out, last) = harness.run(runner, None).await;
    let out = plain(&out);

    for command in [
        "/help",
        "/tools",
        "/memory",
        "/checkpoints",
        "/clear",
        "/exit",
    ] {
        assert!(out.contains(command), "{command} missing from help:\n{out}");
    }
    assert_eq!(out.matches("you>").count(), 2, "help runs no turn:\n{out}");
    assert!(last.is_none());
}

#[tokio::test]
async fn tools_lists_the_registered_tools() {
    let harness = Harness::new("/tools\n/exit\n");
    let runner = harness.runner(Arc::new(FakeModel::new(vec![])), None);

    let (out, _) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(out.contains("read_file"), "read_file listed:\n{out}");
    assert!(
        out.contains("Read a UTF-8 text file"),
        "the tool description is shown:\n{out}"
    );
}

#[tokio::test]
async fn exit_stops_the_session_before_trailing_input() {
    let harness = Harness::new("/exit\nnever seen\n");
    let runner = harness.runner(Arc::new(FakeModel::new(vec![])), None);

    let (out, last) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(
        !out.contains("never seen"),
        "input after /exit is ignored:\n{out}"
    );
    assert_eq!(out.matches("you>").count(), 1, "/exit runs no turn:\n{out}");
    assert!(last.is_none());
}

#[tokio::test]
async fn eof_closes_the_session_cleanly() {
    let harness = Harness::new("only question\n");
    let runner = harness.runner(Arc::new(FakeModel::new(vec![text("only answer")])), None);

    let (out, last) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(out.contains("assistant> only answer"), "{out}");
    assert!(out.contains("bye"), "EOF closes the session:\n{out}");
    assert!(last.is_some());
}

#[tokio::test]
async fn custom_slash_command_expands_into_the_turn_prompt() {
    let harness = Harness::new("/review src/lib.rs\n/exit\n");
    std::fs::create_dir_all(harness.workspace().join(".zenforge/commands")).unwrap();
    std::fs::write(
        harness.workspace().join(".zenforge/commands/review.md"),
        "---\ndescription: Review changes\n---\nReview $ARGUMENTS carefully.",
    )
    .unwrap();
    let runner = harness.runner(Arc::new(FakeModel::new(vec![text("reviewed")])), None);

    let (out, last) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(
        out.contains("custom: review"),
        "the expansion is announced:\n{out}"
    );
    assert!(out.contains("assistant> reviewed"), "{out}");
    assert!(last.is_some());
}

#[tokio::test]
async fn unknown_slash_command_reports_an_error_and_continues() {
    let harness = Harness::new("/missing arg\nstill here\n/exit\n");
    let runner = harness.runner(Arc::new(FakeModel::new(vec![text("reached")])), None);

    let (out, _) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(out.contains("no custom command named `missing`"), "{out}");
    assert!(
        out.contains("assistant> reached"),
        "the session survives an unknown command:\n{out}"
    );
}

/// A `shell` stand-in that asks the broker before anything happens, so only
/// an inline approval lets the call return.
struct GatedShell {
    broker: Arc<ApprovalBroker>,
}

#[async_trait]
impl Tool for GatedShell {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        "Run a shell command"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({ "type": "object", "properties": { "command": { "type": "string" } } })
    }

    async fn call(&self, args: serde_json::Value) -> Result<String> {
        let command = args
            .get("command")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let request = ApprovalRequest::new(
            RunId::new(),
            ApprovalKind::ShellCommand {
                command: command.clone(),
            },
            format!("run `{command}`"),
        );
        match self.broker.submit(request).await {
            Ok(Decision::Approved) | Ok(Decision::ApprovedForSession) => Ok("ok\n".into()),
            _ => Err(zf_core::ZfError::Tool("denied".into())),
        }
    }
}

/// Pops one scripted response per call.
struct Scripted {
    responses: std::sync::Mutex<Vec<CompletionResponse>>,
}

#[async_trait]
impl ModelClient for Scripted {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
        self.responses
            .lock()
            .unwrap()
            .pop()
            .ok_or_else(|| zf_core::ZfError::Model("script exhausted".into()))
    }
}

#[tokio::test]
async fn pending_approval_is_answered_inline_then_the_run_continues() {
    let workspace = tempfile::tempdir().unwrap();
    let model: Arc<dyn ModelClient> = Arc::new(Scripted {
        responses: std::sync::Mutex::new(vec![
            text("approved and done"),
            CompletionResponse::with_tool_calls(
                "",
                vec![ToolCall {
                    call_id: "call-1".into(),
                    name: "shell".into(),
                    args: json!({ "command": "ls" }),
                }],
            ),
        ]),
    });

    let broker = Arc::new(ApprovalBroker::new());
    let tools = |broker: Arc<ApprovalBroker>| {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ReadFileTool::new(workspace.path()).unwrap()));
        tools.register(Arc::new(GatedShell { broker }));
        tools
    };
    let runner = Arc::new(
        Runner::new(
            model,
            tools(broker.clone()),
            Arc::new(JsonlEventLog::new(workspace.path().join("sessions"))),
            Arc::new(MemoryCheckpointStore::default()),
            Config::new(workspace.path()),
        )
        .with_gates(Gates {
            approval: Some(broker.clone()),
            approval_timeout: std::time::Duration::from_secs(10),
            ..Gates::default()
        }),
    );

    let mut out = Vec::new();
    let last = run_session(
        runner,
        Some(broker.clone()),
        tools(broker.clone()),
        ChatOptions::new(workspace.path()),
        workspace.path(),
        None,
        "use the tool\ny\n/exit\n".as_bytes(),
        &mut out,
    )
    .await
    .unwrap();
    let out = plain(&String::from_utf8(out).unwrap());

    assert!(
        out.contains("approval needed"),
        "the prompt appeared:\n{out}"
    );
    assert!(out.contains("run `ls`"), "the request is described:\n{out}");
    assert!(out.contains("[y/a/n]"), "the choices are offered:\n{out}");
    assert!(out.contains("assistant> approved and done"), "{out}");
    assert_eq!(broker.pending().len(), 0, "the request was resolved");
    assert!(last.is_some());
}

/// Never returns on its own; only cancellation can end the turn.
struct Hanging;

#[async_trait]
impl ModelClient for Hanging {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn cancel_marker_stops_the_in_flight_run() {
    let harness = Harness::new("go\n/cancel\n/exit\n");
    let runner = harness.runner(Arc::new(Hanging), None);

    let (out, _) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(
        out.contains("cancelled"),
        "the turn reports cancellation:\n{out}"
    );
    assert!(out.contains("bye"), "the session keeps going:\n{out}");
}

#[tokio::test]
async fn memory_and_checkpoints_commands_render_without_error() {
    let harness = Harness::new("/memory\n/checkpoints deadbeef\n/exit\n");
    let runner = harness.runner(Arc::new(FakeModel::new(vec![])), None);

    let (out, _) = harness.run(runner, None).await;
    let out = plain(&out);

    assert!(out.contains("no memories"), "{out}");
    assert!(out.contains("no checkpoints for run deadbeef"), "{out}");
}

#[tokio::test]
async fn oversized_tool_output_collapses_to_one_line() {
    let collapsed = one_line(&"x ".repeat(500), 16);
    assert!(
        collapsed.ends_with('\u{2026}'),
        "truncation marker: {collapsed}"
    );
    assert_eq!(collapsed.chars().count(), 17);
    assert!(!collapsed.contains('\n'));
}
