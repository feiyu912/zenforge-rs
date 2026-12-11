use std::sync::Arc;

use chrono::Utc;
use zf_core::{Config, Event, EventRecord, Message, Result, RunId, ZfError};
use zf_model::{CompletionRequest, ModelClient};
use zf_store::{Checkpoint, CheckpointState, CheckpointStore, EventLog};
use zf_tools::ToolRegistry;

pub struct RunOutcome {
    pub run_id: RunId,
    pub content: String,
}

pub struct Runner {
    model: Arc<dyn ModelClient>,
    tools: ToolRegistry,
    event_log: Arc<dyn EventLog>,
    checkpoints: Arc<dyn CheckpointStore>,
    config: Config,
}

impl Runner {
    pub fn new(
        model: Arc<dyn ModelClient>,
        tools: ToolRegistry,
        event_log: Arc<dyn EventLog>,
        checkpoints: Arc<dyn CheckpointStore>,
        config: Config,
    ) -> Self {
        Self {
            model,
            tools,
            event_log,
            checkpoints,
            config,
        }
    }

    pub async fn run(&self, prompt: &str) -> Result<RunOutcome> {
        let run_id = RunId::new();
        let mut seq = 0u64;
        let mut messages = vec![
            Message::system("You are a helpful agent. Use tools when needed."),
            Message::user(prompt),
        ];

        let started_seq = self
            .emit(
                &mut seq,
                &run_id,
                Event::RunStarted {
                    run_id: run_id.clone(),
                    prompt: prompt.to_string(),
                },
            )
            .await?;
        self.checkpoint(&run_id, started_seq, CheckpointState::Created, &messages)
            .await?;

        for _step in 0..self.config.max_steps {
            self.emit(
                &mut seq,
                &run_id,
                Event::ModelRequest {
                    messages: messages.clone(),
                },
            )
            .await?;

            let response = match self
                .model
                .complete(CompletionRequest {
                    messages: messages.clone(),
                })
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    let failed_seq = self
                        .emit(
                            &mut seq,
                            &run_id,
                            Event::RunFailed {
                                error: error.to_string(),
                            },
                        )
                        .await?;
                    self.checkpoint(&run_id, failed_seq, CheckpointState::Failed, &messages)
                        .await?;
                    return Err(error);
                }
            };

            self.emit(
                &mut seq,
                &run_id,
                Event::ModelResponse {
                    content: response.content.clone(),
                    tool_calls: response.tool_calls.clone(),
                },
            )
            .await?;

            if response.tool_calls.is_empty() {
                messages.push(Message::assistant(response.content.clone()));
                let completed_seq = self
                    .emit(
                        &mut seq,
                        &run_id,
                        Event::RunCompleted {
                            content: response.content.clone(),
                        },
                    )
                    .await?;
                self.checkpoint(
                    &run_id,
                    completed_seq,
                    CheckpointState::Completed,
                    &messages,
                )
                .await?;
                return Ok(RunOutcome {
                    run_id,
                    content: response.content,
                });
            }

            messages.push(Message::assistant(response.content.clone()));
            for call in response.tool_calls {
                self.emit(
                    &mut seq,
                    &run_id,
                    Event::ToolCall {
                        call_id: call.call_id.clone(),
                        name: call.name.clone(),
                        args: call.args.clone(),
                    },
                )
                .await?;

                let (output, is_error) = match self.tools.get(&call.name) {
                    Some(tool) => match tool.call(call.args.clone()).await {
                        Ok(output) => (output, false),
                        Err(error) => (error.to_string(), true),
                    },
                    None => (format!("unknown tool: {}", call.name), true),
                };

                self.emit(
                    &mut seq,
                    &run_id,
                    Event::ToolResult {
                        call_id: call.call_id.clone(),
                        output: output.clone(),
                        is_error,
                    },
                )
                .await?;
                messages.push(Message::tool(output));
            }

            self.checkpoint(&run_id, seq - 1, CheckpointState::ToolTurn, &messages)
                .await?;
        }

        let error = ZfError::Run(format!(
            "step budget exceeded (max_steps = {})",
            self.config.max_steps
        ));
        let failed_seq = self
            .emit(
                &mut seq,
                &run_id,
                Event::RunFailed {
                    error: error.to_string(),
                },
            )
            .await?;
        self.checkpoint(&run_id, failed_seq, CheckpointState::Failed, &messages)
            .await?;
        Err(error)
    }

    async fn emit(&self, seq: &mut u64, run_id: &RunId, event: Event) -> Result<u64> {
        let record_seq = *seq;
        let record = EventRecord {
            seq: record_seq,
            ts: Utc::now(),
            event,
        };
        *seq += 1;
        self.event_log.append(run_id, &record).await?;
        Ok(record_seq)
    }

    async fn checkpoint(
        &self,
        run_id: &RunId,
        seq: u64,
        state: CheckpointState,
        messages: &[Message],
    ) -> Result<()> {
        self.checkpoints
            .save(&Checkpoint {
                run_id: run_id.clone(),
                seq,
                state,
                messages: messages.to_vec(),
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use zf_core::{Event, Role, ToolCall};
    use zf_model::{CompletionResponse, FakeModel};
    use zf_store::{CheckpointState, JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::{ReadFileTool, ToolRegistry};

    #[tokio::test]
    async fn runs_tool_then_completes_with_ordered_events() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();

        let model = Arc::new(FakeModel::new(vec![
            CompletionResponse::with_tool_calls(
                "",
                vec![ToolCall {
                    call_id: "call-1".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({ "path": "hello.txt" }),
                }],
            ),
            CompletionResponse::text("all done"),
        ]));

        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ReadFileTool::new(dir.path()).unwrap()));

        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let runner = Runner::new(
            model,
            tools,
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 8,
                workspace_root: dir.path().to_path_buf(),
            },
        );

        let outcome = runner.run("read hello.txt").await.unwrap();
        assert_eq!(outcome.content, "all done");

        let events = event_log.read_all(&outcome.run_id).await.unwrap();
        let types: Vec<&str> = events.iter().map(|e| e.event.type_name()).collect();
        assert_eq!(
            types,
            vec![
                "run_started",
                "model_request",
                "model_response",
                "tool_call",
                "tool_result",
                "model_request",
                "model_response",
                "run_completed",
            ]
        );
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            (0..8).collect::<Vec<_>>()
        );

        match &events[4].event {
            Event::ToolResult {
                output, is_error, ..
            } => {
                assert_eq!(output, "hello from disk\n");
                assert!(!is_error);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let checkpoint = checkpoints.load(&outcome.run_id).await.unwrap().unwrap();
        assert_eq!(checkpoint.state, CheckpointState::Completed);
        assert_eq!(checkpoint.seq, 7);
        assert!(checkpoint.messages.iter().any(|m| m.role == Role::Tool));
    }

    #[tokio::test]
    async fn emits_run_failed_when_model_errors() {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(FakeModel::new(vec![]));
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let runner = Runner::new(
            model,
            ToolRegistry::new(),
            event_log,
            checkpoints,
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );

        assert!(runner.run("boom").await.is_err());

        let sessions = dir.path().join("sessions");
        let run_dir = std::fs::read_dir(&sessions)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = std::fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
        assert!(
            text.lines()
                .last()
                .unwrap()
                .contains("\"type\":\"run_failed\"")
        );
    }
}
