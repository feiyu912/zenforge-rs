use std::sync::Arc;

use chrono::Utc;
use zf_core::{Config, Event, EventRecord, Message, Result, Role, RunId, ZfError};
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

        let content = self.drive(&run_id, &mut seq, &mut messages).await?;
        Ok(RunOutcome { run_id, content })
    }

    /// Continues `run_id` from its latest checkpoint.
    ///
    /// A completed run returns its last assistant message without emitting any
    /// new events. Any other state resumes the main loop from the checkpointed
    /// messages: a `RunResumed { from_seq }` event is emitted first and event
    /// sequence numbers continue from `checkpoint.seq + 1`.
    pub async fn resume(&self, run_id: &RunId) -> Result<RunOutcome> {
        let checkpoint = self
            .checkpoints
            .load(run_id)
            .await?
            .ok_or_else(|| ZfError::Store(format!("no checkpoint for run {run_id}")))?;

        if checkpoint.state == CheckpointState::Completed {
            let content = checkpoint
                .messages
                .iter()
                .rev()
                .find(|message| message.role == Role::Assistant)
                .map(|message| message.content.clone())
                .ok_or_else(|| {
                    ZfError::Run(format!(
                        "checkpoint for run {run_id} is completed but has no assistant message"
                    ))
                })?;
            return Ok(RunOutcome {
                run_id: run_id.clone(),
                content,
            });
        }

        let mut seq = checkpoint.seq + 1;
        self.emit(
            &mut seq,
            run_id,
            Event::RunResumed {
                run_id: run_id.clone(),
                from_seq: checkpoint.seq,
            },
        )
        .await?;

        let mut messages = checkpoint.messages;
        let content = self.drive(run_id, &mut seq, &mut messages).await?;
        Ok(RunOutcome {
            run_id: run_id.clone(),
            content,
        })
    }

    /// Starts a new run seeded with the parent's checkpointed messages.
    ///
    /// The new run gets a fresh [`RunId`], emits its own `RunStarted` (carrying
    /// the parent's first user prompt, when there is one) followed by
    /// `RunResumed { from_seq }`, and then drives the loop from the copied
    /// conversation.
    pub async fn fork(&self, parent: &RunId) -> Result<RunOutcome> {
        let parent_checkpoint = self
            .checkpoints
            .load(parent)
            .await?
            .ok_or_else(|| ZfError::Store(format!("no checkpoint for run {parent}")))?;

        let run_id = RunId::new();
        let prompt = parent_checkpoint
            .messages
            .iter()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.clone())
            .unwrap_or_default();

        let mut seq = 0u64;
        self.emit(
            &mut seq,
            &run_id,
            Event::RunStarted {
                run_id: run_id.clone(),
                prompt,
            },
        )
        .await?;
        self.emit(
            &mut seq,
            &run_id,
            Event::RunResumed {
                run_id: run_id.clone(),
                from_seq: parent_checkpoint.seq,
            },
        )
        .await?;

        let mut messages = parent_checkpoint.messages;
        let content = self.drive(&run_id, &mut seq, &mut messages).await?;
        Ok(RunOutcome { run_id, content })
    }

    /// Runs the model/tool loop until it completes or the step budget is spent.
    ///
    /// Emits `RunCompleted`/`RunFailed` and writes the matching checkpoint.
    async fn drive(
        &self,
        run_id: &RunId,
        seq: &mut u64,
        messages: &mut Vec<Message>,
    ) -> Result<String> {
        for _step in 0..self.config.max_steps {
            self.emit(
                seq,
                run_id,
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
                            seq,
                            run_id,
                            Event::RunFailed {
                                error: error.to_string(),
                            },
                        )
                        .await?;
                    self.checkpoint(run_id, failed_seq, CheckpointState::Failed, messages)
                        .await?;
                    return Err(error);
                }
            };

            self.emit(
                seq,
                run_id,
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
                        seq,
                        run_id,
                        Event::RunCompleted {
                            content: response.content.clone(),
                        },
                    )
                    .await?;
                self.checkpoint(run_id, completed_seq, CheckpointState::Completed, messages)
                    .await?;
                return Ok(response.content);
            }

            messages.push(Message::assistant(response.content.clone()));
            for call in response.tool_calls {
                self.emit(
                    seq,
                    run_id,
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
                    seq,
                    run_id,
                    Event::ToolResult {
                        call_id: call.call_id.clone(),
                        output: output.clone(),
                        is_error,
                    },
                )
                .await?;
                messages.push(Message::tool(output));
            }

            self.checkpoint(run_id, *seq - 1, CheckpointState::ToolTurn, messages)
                .await?;
        }

        let error = ZfError::Run(format!(
            "step budget exceeded (max_steps = {})",
            self.config.max_steps
        ));
        let failed_seq = self
            .emit(
                seq,
                run_id,
                Event::RunFailed {
                    error: error.to_string(),
                },
            )
            .await?;
        self.checkpoint(run_id, failed_seq, CheckpointState::Failed, messages)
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

    fn tool_turn_checkpoint(run_id: &RunId, seq: u64) -> Checkpoint {
        Checkpoint {
            run_id: run_id.clone(),
            seq,
            state: CheckpointState::ToolTurn,
            messages: vec![
                Message::system("You are a helpful agent. Use tools when needed."),
                Message::user("read hello.txt"),
                Message::assistant(""),
                Message::tool("hello from disk\n"),
            ],
        }
    }

    #[tokio::test]
    async fn resume_continues_from_tool_turn_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let run_id = RunId::new();
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let checkpoint = tool_turn_checkpoint(&run_id, 5);
        checkpoints.save(&checkpoint).await.unwrap();

        let model = Arc::new(FakeModel::new(vec![CompletionResponse::text(
            "resumed done",
        )]));
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            model,
            ToolRegistry::new(),
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );

        let outcome = runner.resume(&run_id).await.unwrap();
        assert_eq!(outcome.run_id, run_id);
        assert_eq!(outcome.content, "resumed done");

        let events = event_log.read_all(&run_id).await.unwrap();
        let types: Vec<&str> = events.iter().map(|e| e.event.type_name()).collect();
        assert_eq!(
            types,
            vec![
                "run_resumed",
                "model_request",
                "model_response",
                "run_completed"
            ]
        );
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![6, 7, 8, 9]
        );
        match &events[0].event {
            Event::RunResumed {
                run_id: event_run_id,
                from_seq,
            } => {
                assert_eq!(event_run_id, &run_id);
                assert_eq!(*from_seq, 5);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        match &events[2].event {
            Event::ModelResponse { .. } => {}
            other => panic!("unexpected event: {other:?}"),
        }

        let final_checkpoint = checkpoints.load(&run_id).await.unwrap().unwrap();
        assert_eq!(final_checkpoint.state, CheckpointState::Completed);
        assert_eq!(final_checkpoint.seq, 9);
        assert_eq!(
            final_checkpoint.messages.last().unwrap().content,
            "resumed done"
        );
    }

    #[tokio::test]
    async fn resume_completed_run_returns_last_assistant_text() {
        let dir = tempfile::tempdir().unwrap();
        let run_id = RunId::new();
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        checkpoints
            .save(&Checkpoint {
                run_id: run_id.clone(),
                seq: 3,
                state: CheckpointState::Completed,
                messages: vec![Message::user("hi"), Message::assistant("already finished")],
            })
            .await
            .unwrap();

        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(FakeModel::new(vec![])),
            ToolRegistry::new(),
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );

        let outcome = runner.resume(&run_id).await.unwrap();
        assert_eq!(outcome.content, "already finished");
        // No new events: the completed checkpoint short-circuits the loop.
        assert!(event_log.read_all(&run_id).await.is_err());
        assert!(
            runner.resume(&RunId::new()).await.is_err(),
            "resuming an unknown run must fail"
        );
    }

    #[tokio::test]
    async fn fork_starts_new_run_with_parent_messages() {
        let dir = tempfile::tempdir().unwrap();
        let parent = RunId::new();
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        checkpoints
            .save(&Checkpoint {
                run_id: parent.clone(),
                seq: 3,
                state: CheckpointState::Completed,
                messages: vec![
                    Message::system("You are a helpful agent. Use tools when needed."),
                    Message::user("original prompt"),
                    Message::assistant("parent done"),
                ],
            })
            .await
            .unwrap();

        let model = Arc::new(FakeModel::new(vec![CompletionResponse::text("fork done")]));
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            model,
            ToolRegistry::new(),
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );

        let outcome = runner.fork(&parent).await.unwrap();
        assert_ne!(outcome.run_id, parent);
        assert_eq!(outcome.content, "fork done");

        let events = event_log.read_all(&outcome.run_id).await.unwrap();
        let types: Vec<&str> = events.iter().map(|e| e.event.type_name()).collect();
        assert_eq!(
            types,
            vec![
                "run_started",
                "run_resumed",
                "model_request",
                "model_response",
                "run_completed"
            ]
        );
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            (0..5).collect::<Vec<_>>()
        );
        match &events[0].event {
            Event::RunStarted {
                run_id: started_id,
                prompt,
            } => {
                assert_eq!(started_id, &outcome.run_id);
                assert_eq!(prompt, "original prompt");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        match &events[1].event {
            Event::RunResumed {
                run_id: resumed_id,
                from_seq,
            } => {
                assert_eq!(resumed_id, &outcome.run_id);
                assert_eq!(*from_seq, 3);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // Events live under a fresh directory; the parent run keeps no log.
        let sessions = dir.path().join("sessions");
        assert!(
            sessions
                .join(&outcome.run_id.0)
                .join("events.jsonl")
                .exists()
        );
        assert!(!sessions.join(&parent.0).exists());

        let fork_checkpoint = checkpoints.load(&outcome.run_id).await.unwrap().unwrap();
        assert_eq!(fork_checkpoint.state, CheckpointState::Completed);
        assert_eq!(fork_checkpoint.seq, 4);
        assert_eq!(
            fork_checkpoint.messages.last().unwrap().content,
            "fork done"
        );
        // The parent checkpoint is untouched.
        assert_eq!(
            checkpoints.load(&parent).await.unwrap().unwrap().state,
            CheckpointState::Completed
        );
    }
}
