use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::Utc;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zf_approval::{ApprovalKind, ApprovalRequest, Decision as ApprovalDecision, GrantPattern};
use zf_compaction::{CompactRequest, Compactor, Reason, is_overflow_error};
use zf_core::{
    Config, Event, EventRecord, Message, Result, Role, RunId, TokenUsage, ToolCall, ToolSpec,
    ZfError,
};
use zf_model::{CompletionRequest, ModelClient};
use zf_policy::Decision as PolicyDecision;
use zf_store::{Checkpoint, CheckpointState, CheckpointStore, EventLog};
use zf_tools::ToolRegistry;

use crate::gates::Gates;

/// How many emitted records an event subscriber may fall behind before the
/// oldest ones are dropped for it.
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Live cancellation tokens, keyed by run.
type CancelRegistry = Arc<Mutex<HashMap<RunId, CancellationToken>>>;

/// The system message every new run starts with.
const BASE_SYSTEM_PROMPT: &str = "You are a helpful agent. Use tools when needed.";

pub struct RunOutcome {
    pub run_id: RunId,
    pub content: String,
    /// Provider-reported usage summed across every model call in the run.
    pub usage: TokenUsage,
}

pub struct Runner {
    model: Arc<dyn ModelClient>,
    tools: ToolRegistry,
    event_log: Arc<dyn EventLog>,
    checkpoints: Arc<dyn CheckpointStore>,
    config: Config,
    gates: Option<Gates>,
    events: broadcast::Sender<EventRecord>,
    /// One cancellation token per in-flight run. A run registers its token
    /// when it starts and removes it when it finishes, so cancelling one run
    /// can never touch another and a finished run's token cannot poison
    /// later runs on the same runner. The registry is shared with each run's
    /// [`RunRegistration`], whose `Drop` performs the removal even when the
    /// drive unwinds.
    cancels: CancelRegistry,
    /// Whether model calls stream their assistant text as `ModelDelta`
    /// events. Off by default so the recorded event sequence is unchanged
    /// unless a caller opts in.
    streaming: bool,
    /// Extra text appended to the base system prompt of new runs.
    system_prompt: Option<String>,
    /// Automatic context compaction: pressure checks at each step boundary
    /// and recovery from provider context-overflow failures.
    compactor: Option<Arc<Compactor>>,
}

impl Runner {
    pub fn new(
        model: Arc<dyn ModelClient>,
        tools: ToolRegistry,
        event_log: Arc<dyn EventLog>,
        checkpoints: Arc<dyn CheckpointStore>,
        config: Config,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            model,
            tools,
            event_log,
            checkpoints,
            config,
            gates: None,
            events,
            cancels: Arc::new(Mutex::new(HashMap::new())),
            streaming: false,
            system_prompt: None,
            compactor: None,
        }
    }

    /// Enables or disables streamed model calls for this runner.
    ///
    /// With streaming on, each model call is driven through
    /// [`ModelClient::complete_streamed`] and every delta is recorded as an
    /// [`Event::ModelDelta`] between the request and the final response. Off
    /// (the default), calls go through [`ModelClient::complete`] and the
    /// event sequence is unchanged.
    pub fn with_streaming(mut self, enabled: bool) -> Self {
        self.streaming = enabled;
        self
    }

    /// Appends `extra` to the base system prompt of every new run.
    ///
    /// The injected text is separated by a blank line and only applies to
    /// runs that start after it is set; resumed and forked conversations keep
    /// their checkpointed system message.
    pub fn with_system_prompt(mut self, extra: String) -> Self {
        self.system_prompt = Some(extra);
        self
    }

    /// Installs automatic context compaction.
    ///
    /// At every step boundary the runner measures the prospective request
    /// against the compactor's policy and shadows the oldest messages when
    /// pressure reaches the threshold. A provider context-overflow failure
    /// is recovered by compacting and retrying the same step, up to
    /// [`zf_compaction::Policy::max_overflow_retries`].
    pub fn with_compaction(mut self, compactor: Arc<Compactor>) -> Self {
        self.compactor = Some(compactor);
        self
    }

    /// Installs the policy/approval gates a tool call must pass.
    ///
    /// Without this (or with `None`) tools run ungated, apart from the
    /// sandbox prechecks the pipeline always applies to shell commands.
    pub fn with_gates(mut self, gates: Gates) -> Self {
        self.gates = Some(gates);
        self
    }

    /// Subscribes to the live event stream.
    ///
    /// Every record the runner emits is fanned out to current subscribers and
    /// appended to the event log; the log, not the channel, is the durable
    /// source of truth. A subscriber that falls more than 256 records behind
    /// starts missing the oldest of them.
    pub fn subscribe(&self) -> broadcast::Receiver<EventRecord> {
        self.events.subscribe()
    }

    /// Cancels the run with `run_id` if it is in flight.
    ///
    /// The driver observes the cancellation at the next await point (model
    /// call, tool execution, approval wait, or step boundary): it emits
    /// [`Event::RunCancelled`], checkpoints the run as failed and returns
    /// `ZfError::Run("cancelled")`. Unknown or already-finished runs are a
    /// no-op, and other in-flight runs are never affected.
    pub fn cancel_run(&self, run_id: &RunId) {
        if let Some(token) = self.lock_cancels().get(run_id) {
            token.cancel();
        }
    }

    /// True while a cancellation token is registered for `run_id`.
    pub fn is_running(&self, run_id: &RunId) -> bool {
        self.lock_cancels().contains_key(run_id)
    }

    fn lock_cancels(&self) -> std::sync::MutexGuard<'_, HashMap<RunId, CancellationToken>> {
        self.cancels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a cancellation token for the run, reusing an existing one.
    ///
    /// A host that must hand out the run id before driving starts (a server
    /// answering `202 Accepted`) calls this first and moves the guard into
    /// the driving task; a cancel arriving in between reaches the token the
    /// driver later observes. The returned guard removes the entry when it is
    /// dropped, so a run's registration disappears on completion, failure,
    /// cancellation, or even a panic that unwinds the drive.
    pub fn pre_register(&self, run_id: &RunId) -> RunRegistration {
        let token = {
            let mut cancels = self.lock_cancels();
            cancels.entry(run_id.clone()).or_default().clone()
        };
        RunRegistration {
            cancels: Arc::clone(&self.cancels),
            run_id: run_id.clone(),
            token,
        }
    }

    pub async fn run(&self, prompt: &str) -> Result<RunOutcome> {
        self.run_with_id(RunId::new(), prompt).await
    }

    /// Like [`Runner::run`] but with a caller-chosen run id, so a server can
    /// return the id before driving starts.
    pub async fn run_with_id(&self, run_id: RunId, prompt: &str) -> Result<RunOutcome> {
        let mut seq = 0u64;
        let system = match &self.system_prompt {
            Some(extra) => format!("{BASE_SYSTEM_PROMPT}\n\n{extra}"),
            None => BASE_SYSTEM_PROMPT.to_string(),
        };
        let mut messages = vec![Message::system(system), Message::user(prompt)];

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

        let cancel = self.pre_register(&run_id);
        let result = self
            .drive(&run_id, &mut seq, &mut messages, cancel.token())
            .await;
        let (content, usage) = result?;
        Ok(RunOutcome {
            run_id,
            content,
            usage,
        })
    }

    /// Continues `run_id` from its latest checkpoint.
    ///
    /// A completed run returns its last assistant message without emitting any
    /// new events. Any other state resumes the main loop from the checkpointed
    /// messages: a `RunResumed { from_seq }` event is emitted first and event
    /// sequence numbers continue from `checkpoint.seq + 1`. The continuation
    /// gets a fresh cancellation token, so cancelling the earlier drive does
    /// not cancel the resumed one.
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
                usage: TokenUsage::default(),
            });
        }

        // A crash between `event_log.append` and `checkpoints.save` can leave
        // the log ahead of the checkpoint. Resume from the highest seq found in
        // either source so replayed writes never collide or go backwards.
        let log_max_seq = match self.event_log.read_all(run_id).await {
            Ok(records) => records.iter().map(|record| record.seq).max(),
            Err(_) => None,
        };
        let base_seq = log_max_seq.map_or(checkpoint.seq, |seq| seq.max(checkpoint.seq));
        let mut seq = base_seq + 1;
        self.emit(
            &mut seq,
            run_id,
            Event::RunResumed {
                run_id: run_id.clone(),
                from_seq: base_seq,
            },
        )
        .await?;

        let mut messages = checkpoint.messages;
        let cancel = self.pre_register(run_id);
        let result = self
            .drive(run_id, &mut seq, &mut messages, cancel.token())
            .await;
        let (content, usage) = result?;
        Ok(RunOutcome {
            run_id: run_id.clone(),
            content,
            usage,
        })
    }

    /// Starts a new run seeded with the parent's checkpointed messages.
    ///
    /// The new run gets a fresh [`RunId`], emits its own `RunStarted` (carrying
    /// the parent's first user prompt, when there is one) followed by a
    /// `RunForked` carrying the lineage (`parent_run_id`, `parent_seq`), and
    /// then drives the loop from the copied conversation.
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
            Event::RunForked {
                run_id: run_id.clone(),
                parent_run_id: parent.clone(),
                parent_seq: parent_checkpoint.seq,
            },
        )
        .await?;

        let mut messages = parent_checkpoint.messages;
        let cancel = self.pre_register(&run_id);
        let result = self
            .drive(&run_id, &mut seq, &mut messages, cancel.token())
            .await;
        let (content, usage) = result?;
        Ok(RunOutcome {
            run_id,
            content,
            usage,
        })
    }

    /// Runs the model/tool loop until it completes, is cancelled at a step
    /// boundary, or the step budget is spent.
    ///
    /// Each step sends the whole conversation plus the registry's tool
    /// definitions, then executes the requested calls through the gated
    /// pipeline ([`Runner::authorize`]). The conversation keeps the wire
    /// protocol intact: an assistant turn that requested calls carries them,
    /// and each tool turn answers one call by id, so a real provider can
    /// continue the thread.
    ///
    /// Emits `RunCompleted`/`RunFailed`/`RunCancelled` and writes the matching
    /// checkpoint.
    async fn drive(
        &self,
        run_id: &RunId,
        seq: &mut u64,
        messages: &mut Vec<Message>,
        cancel: &CancellationToken,
    ) -> Result<(String, TokenUsage)> {
        let tool_specs = self.tool_specs();
        let run_input = messages
            .iter()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.clone())
            .unwrap_or_default();
        let mut total_usage = TokenUsage::default();

        for step in 0..self.config.max_steps {
            if cancel.is_cancelled() {
                return self.finish_cancelled(run_id, seq, messages).await;
            }

            // Automatic pressure compaction runs at this step boundary.
            if let Some(compactor) = &self.compactor {
                let system_tokens = messages
                    .first()
                    .filter(|message| message.role == Role::System)
                    .map(|message| compactor.estimator().estimate_text(&message.content))
                    .unwrap_or(0);
                let pressure = compactor.evaluate(system_tokens, &tool_specs, messages);
                if pressure.should_compact {
                    match self
                        .compact(run_id, seq, messages, &run_input, step, Reason::Pressure)
                        .await
                    {
                        Ok(()) => {}
                        Err(error) => {
                            return self.fail(run_id, seq, messages, error).await;
                        }
                    }
                }
            }

            let mut overflow_retries = 0u32;
            let response = loop {
                self.emit(
                    seq,
                    run_id,
                    Event::ModelRequest {
                        messages: messages.clone(),
                    },
                )
                .await?;

                let request =
                    CompletionRequest::new(messages.clone()).with_tools(tool_specs.clone());
                let completed = if self.streaming {
                    // Drive the streamed call and the delta forwarding together so
                    // cancellation still interrupts the model future, while each
                    // delta is recorded in arrival order before the response.
                    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                    let model_fut = self.model.complete_streamed(request, Some(tx));
                    tokio::pin!(model_fut);
                    let result = loop {
                        tokio::select! {
                            _ = cancel.cancelled() => {
                                return self.finish_cancelled(run_id, seq, messages).await;
                            }
                            Some(delta) = rx.recv() => {
                                self.emit(seq, run_id, Event::ModelDelta { content: delta })
                                    .await?;
                            }
                            result = &mut model_fut => break result,
                        }
                    };
                    // A delta can race the completion; forward what is still
                    // buffered so the deltas keep their order ahead of the
                    // response.
                    while let Ok(delta) = rx.try_recv() {
                        self.emit(seq, run_id, Event::ModelDelta { content: delta })
                            .await?;
                    }
                    result
                } else {
                    tokio::select! {
                        result = self.model.complete(request) => result,
                        _ = cancel.cancelled() => {
                            return self.finish_cancelled(run_id, seq, messages).await;
                        }
                    }
                };
                match completed {
                    Ok(response) => break response,
                    Err(error) => {
                        let recoverable = self
                            .compactor
                            .as_ref()
                            .filter(|_| is_overflow_error(&error))
                            .is_some_and(|compactor| {
                                overflow_retries < compactor.policy().max_overflow_retries
                            });
                        if !recoverable {
                            return self.fail(run_id, seq, messages, error).await;
                        }
                        overflow_retries += 1;
                        if let Err(error) = self
                            .compact(run_id, seq, messages, &run_input, step, Reason::Overflow)
                            .await
                        {
                            return self.fail(run_id, seq, messages, error).await;
                        }
                    }
                }
            };

            if let Some(usage) = response.usage {
                total_usage.merge(usage);
            }

            self.emit(
                seq,
                run_id,
                Event::ModelResponse {
                    content: response.content.clone(),
                    tool_calls: response.tool_calls.clone(),
                    usage: response.usage,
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
                return Ok((response.content, total_usage));
            }

            messages.push(Message::assistant_with_tool_calls(
                response.content.clone(),
                response.tool_calls.clone(),
            ));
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

                let (output, is_error) = tokio::select! {
                    outcome = self.execute_call(run_id, &call) => outcome,
                    _ = cancel.cancelled() => {
                        return self.finish_cancelled(run_id, seq, messages).await;
                    }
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
                messages.push(Message::tool_result(call.call_id, output, is_error));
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

    /// Compacts the conversation, records the provenance event and
    /// checkpoints the rewritten history.
    async fn compact(
        &self,
        run_id: &RunId,
        seq: &mut u64,
        messages: &mut Vec<Message>,
        run_input: &str,
        step: u32,
        reason: Reason,
    ) -> Result<()> {
        let Some(compactor) = self.compactor.as_ref() else {
            return Ok(());
        };
        let result = compactor
            .compact(CompactRequest {
                id: None,
                run_id: run_id.0.clone(),
                run_input: run_input.to_string(),
                step,
                reason,
                messages: messages.clone(),
            })
            .await
            .map_err(|error| ZfError::Run(format!("compaction failed: {error}")))?;
        *messages = result.messages;
        let compacted_seq = self
            .emit(
                seq,
                run_id,
                Event::ContextCompacted {
                    id: result.record.id,
                    reason: result.record.reason,
                    step: result.record.step,
                    tokens_before: result.record.tokens_before,
                    tokens_after: result.record.tokens_after,
                    shadowed_messages: result.record.shadowed_count,
                    pruned_results: result.record.pruned_results,
                },
            )
            .await?;
        self.checkpoint(run_id, compacted_seq, CheckpointState::ModelTurn, messages)
            .await
    }

    /// Emits the failure terminal event, checkpoints the run as failed and
    /// returns the error.
    async fn fail(
        &self,
        run_id: &RunId,
        seq: &mut u64,
        messages: &[Message],
        error: ZfError,
    ) -> Result<(String, TokenUsage)> {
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

    /// Emits the cancellation terminal event, checkpoints the run as failed
    /// and returns the cancellation error. Used by every await point that
    /// observes cancellation so the recorded trace is identical regardless of
    /// where it happened.
    async fn finish_cancelled(
        &self,
        run_id: &RunId,
        seq: &mut u64,
        messages: &[Message],
    ) -> Result<(String, TokenUsage)> {
        let cancelled_seq = self
            .emit(
                seq,
                run_id,
                Event::RunCancelled {
                    run_id: run_id.clone(),
                },
            )
            .await?;
        self.checkpoint(run_id, cancelled_seq, CheckpointState::Failed, messages)
            .await?;
        Err(ZfError::Run("cancelled".to_string()))
    }

    /// The registry's tools as protocol definitions for the model.
    fn tool_specs(&self) -> Vec<ToolSpec> {
        self.tools
            .names()
            .into_iter()
            .filter_map(|name| self.tools.get(name))
            .map(|tool| ToolSpec {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                parameters: tool.parameters_schema(),
            })
            .collect()
    }

    /// Executes one requested call: an unknown tool fails, otherwise the call
    /// must pass [`Runner::authorize`] before the tool itself runs.
    async fn execute_call(&self, run_id: &RunId, call: &ToolCall) -> (String, bool) {
        let Some(tool) = self.tools.get(&call.name) else {
            return (format!("unknown tool: {}", call.name), true);
        };
        if let Err(reason) = self.authorize(run_id, &call.name, &call.args).await {
            return (reason, true);
        }
        match tool.call(call.args.clone()).await {
            Ok(output) => (output, false),
            Err(error) => (error.to_string(), true),
        }
    }

    /// Applies the gates to one call, in order: standing grants, tool policy,
    /// shell prechecks and command policy, then approval.
    ///
    /// Each layer can only tighten the outcome: a `deny` anywhere refuses the
    /// call, a `prompt` anywhere requires approval even when another layer
    /// allows it. With no gates installed, the call is allowed. With gates
    /// but no broker, an approval requirement fails closed.
    async fn authorize(
        &self,
        run_id: &RunId,
        name: &str,
        args: &serde_json::Value,
    ) -> std::result::Result<(), String> {
        let Some(gates) = &self.gates else {
            return Ok(());
        };

        // Only the shell tool carries a command line; it is judged both as a
        // tool and as a command. Rewriting the argv for execution is the
        // shell tool's job (M6b); this pipeline judges and never spawns.
        let command = if name == "shell" {
            args.get("command").and_then(serde_json::Value::as_str)
        } else {
            None
        };
        let kind = match command {
            Some(command) => ApprovalKind::ShellCommand {
                command: command.to_string(),
            },
            None => ApprovalKind::ToolCall {
                name: name.to_string(),
                args: args.clone(),
            },
        };

        // A standing grant from an approved request short-circuits the rest.
        if let Some(grants) = &gates.grants {
            let probe = ApprovalRequest::new(run_id.clone(), kind.clone(), "");
            if grants.is_granted(&run_id.0, &probe) {
                return Ok(());
            }
        }

        let mut needs_approval: Option<String> = None;

        if let Some(policy) = &gates.policy {
            match policy.evaluate_tool(name).decision {
                PolicyDecision::Allow => {}
                PolicyDecision::Prompt => {
                    needs_approval = Some(format!("tool `{name}` requires approval"));
                }
                PolicyDecision::Deny => return Err("denied by policy".to_string()),
            }
        }

        if let Some(command) = command {
            let findings = zf_sandbox::precheck(command);
            if zf_sandbox::blocks(&findings) {
                let reasons: Vec<&str> = findings
                    .iter()
                    .filter(|finding| finding.level == zf_sandbox::Level::Block)
                    .map(|finding| finding.reason.as_str())
                    .collect();
                return Err(format!(
                    "denied by sandbox precheck: {}",
                    reasons.join("; ")
                ));
            }

            if let Some(policy) = &gates.policy {
                match policy.evaluate_command_str(command).decision {
                    PolicyDecision::Allow => {}
                    PolicyDecision::Prompt => {
                        needs_approval.get_or_insert_with(|| {
                            format!("shell command `{command}` requires approval")
                        });
                    }
                    PolicyDecision::Deny => return Err("denied by policy".to_string()),
                }
            }
        }

        let Some(reason) = needs_approval else {
            return Ok(());
        };

        let Some(broker) = &gates.approval else {
            return Err("approval required but no broker".to_string());
        };
        let request = ApprovalRequest::new(run_id.clone(), kind, reason);
        match broker
            .submit_with_timeout(request.clone(), gates.approval_timeout)
            .await
        {
            ApprovalDecision::Approved => Ok(()),
            ApprovalDecision::ApprovedForSession => {
                if let Some(grants) = &gates.grants {
                    grants.grant(&run_id.0, grant_pattern(&request));
                }
                Ok(())
            }
            ApprovalDecision::Denied { reason } => Err(reason),
        }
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
        // A subscriber that fell behind is not a run failure: the durable log
        // already holds the record.
        let _ = self.events.send(record.clone());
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

/// A run's live registration in the cancellation registry.
///
/// Holding it keeps `is_running` true and `cancel_run` effective; dropping it
/// removes the entry, including when the drive unwinds through a panic.
pub struct RunRegistration {
    cancels: CancelRegistry,
    run_id: RunId,
    token: CancellationToken,
}

impl RunRegistration {
    /// The token the driver observes for cancellation.
    pub fn token(&self) -> &CancellationToken {
        &self.token
    }
}

impl Drop for RunRegistration {
    fn drop(&mut self) {
        self.cancels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.run_id);
    }
}

/// The standing grant an `ApprovedForSession` decision records.
///
/// A shell approval covers the command's whole whitespace-split argv, so the
/// same command is not asked twice while a different one still is; a tool
/// approval covers every call of that tool.
fn grant_pattern(request: &ApprovalRequest) -> GrantPattern {
    match &request.kind {
        ApprovalKind::ShellCommand { command } => {
            GrantPattern::CommandPrefix(command.split_whitespace().map(str::to_string).collect())
        }
        ApprovalKind::ToolCall { name, .. } => GrantPattern::ToolName(name.clone()),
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
                "run_forked",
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
            Event::RunForked {
                run_id: forked_id,
                parent_run_id,
                parent_seq,
            } => {
                assert_eq!(forked_id, &outcome.run_id);
                assert_eq!(parent_run_id, &parent);
                assert_eq!(*parent_seq, 3);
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

    #[tokio::test]
    async fn resume_skips_past_a_log_that_is_ahead_of_the_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let run_id = RunId::new();

        // Simulate a crash between event_log.append and checkpoints.save:
        // the log is at seq 4 while the checkpoint only remembers seq 1.
        for seq in 0..5u64 {
            event_log
                .append(
                    &run_id,
                    &EventRecord::new(
                        seq,
                        Event::ToolResult {
                            call_id: "call-x".into(),
                            output: "partial".into(),
                            is_error: false,
                        },
                    ),
                )
                .await
                .unwrap();
        }
        checkpoints
            .save(&Checkpoint {
                run_id: run_id.clone(),
                seq: 1,
                state: CheckpointState::ToolTurn,
                messages: vec![Message::user("go")],
            })
            .await
            .unwrap();

        let model = Arc::new(FakeModel::new(vec![CompletionResponse::text("recovered")]));
        let runner = Runner::new(
            model,
            ToolRegistry::new(),
            event_log.clone(),
            checkpoints,
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );

        let outcome = runner.resume(&run_id).await.unwrap();
        assert_eq!(outcome.content, "recovered");

        let events = event_log.read_all(&run_id).await.unwrap();
        let resumed = events
            .iter()
            .find(|record| matches!(record.event, Event::RunResumed { .. }))
            .expect("resume must emit RunResumed");
        assert_eq!(resumed.seq, 5);
        match &resumed.event {
            Event::RunResumed { from_seq, .. } => assert_eq!(*from_seq, 4),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    struct SlowEchoModel {
        delay: std::time::Duration,
    }

    #[async_trait::async_trait]
    impl ModelClient for SlowEchoModel {
        async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
            tokio::time::sleep(self.delay).await;
            Ok(CompletionResponse::text("slow ok"))
        }
    }

    fn slow_runner(dir: &std::path::Path, delay: std::time::Duration) -> Arc<Runner> {
        Arc::new(Runner::new(
            Arc::new(SlowEchoModel { delay }),
            ToolRegistry::new(),
            Arc::new(JsonlEventLog::new(dir.join("sessions"))),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        ))
    }

    #[tokio::test]
    async fn cancelling_one_run_leaves_others_and_later_runs_healthy() {
        let dir = tempfile::tempdir().unwrap();
        let runner = slow_runner(dir.path(), std::time::Duration::from_millis(150));

        let run_a = RunId::new();
        let run_b = RunId::new();
        let a = {
            let runner = runner.clone();
            let id = run_a.clone();
            tokio::spawn(async move { runner.run_with_id(id, "a").await })
        };
        let b = {
            let runner = runner.clone();
            let id = run_b.clone();
            tokio::spawn(async move { runner.run_with_id(id, "b").await })
        };

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        runner.cancel_run(&run_a);

        let a_result = a.await.unwrap();
        let b_result = b.await.unwrap();
        assert!(a_result.is_err(), "run A must be cancelled");
        assert_eq!(b_result.unwrap().content, "slow ok", "run B must finish");
        assert!(!runner.is_running(&run_a), "finished runs unregister");

        // Cancelling A must not poison later runs on the same runner.
        let c = runner.run("c").await.unwrap();
        assert_eq!(c.content, "slow ok");
    }

    #[tokio::test]
    async fn cancel_interrupts_an_inflight_model_call() {
        let dir = tempfile::tempdir().unwrap();
        let runner = slow_runner(dir.path(), std::time::Duration::from_secs(5));
        let run_id = RunId::new();

        let handle = {
            let runner = runner.clone();
            let id = run_id.clone();
            tokio::spawn(async move { runner.run_with_id(id, "slow").await })
        };

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        runner.cancel_run(&run_id);

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("cancellation must interrupt the in-flight model call")
            .unwrap();
        let error = match outcome {
            Ok(_) => panic!("a cancelled run must return an error"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("cancelled"), "{error}");
    }

    fn quiet_runner(dir: &std::path::Path, model: Arc<dyn ModelClient>) -> Arc<Runner> {
        Arc::new(Runner::new(
            model,
            ToolRegistry::new(),
            Arc::new(JsonlEventLog::new(dir.join("sessions"))),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        ))
    }

    #[tokio::test]
    async fn registration_is_released_after_completion_and_failure() {
        let dir = tempfile::tempdir().unwrap();

        let runner = quiet_runner(
            dir.path(),
            Arc::new(FakeModel::new(vec![CompletionResponse::text("ok")])),
        );
        let completed = runner.run("go").await.unwrap();
        assert!(
            !runner.is_running(&completed.run_id),
            "a completed run must unregister"
        );

        let failing = quiet_runner(dir.path(), Arc::new(FakeModel::new(vec![])));
        let run_id = RunId::new();
        assert!(failing.run_with_id(run_id.clone(), "boom").await.is_err());
        assert!(!failing.is_running(&run_id), "a failed run must unregister");
    }

    struct PanicModel;

    #[async_trait::async_trait]
    impl ModelClient for PanicModel {
        async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
            panic!("model exploded");
        }
    }

    #[tokio::test]
    async fn registration_is_released_when_the_model_panics() {
        let dir = tempfile::tempdir().unwrap();
        let runner = quiet_runner(dir.path(), Arc::new(PanicModel));
        let run_id = RunId::new();

        let handle = {
            let runner = runner.clone();
            let id = run_id.clone();
            tokio::spawn(async move { runner.run_with_id(id, "panic").await })
        };
        // A panic in the model unwinds the spawned drive; the registration
        // guard's Drop still clears the entry while unwinding.
        assert!(handle.await.is_err(), "the spawned drive must panic");
        assert!(
            !runner.is_running(&run_id),
            "the Drop guard must unregister an unwound run"
        );
    }

    #[tokio::test]
    async fn streaming_emits_one_delta_between_request_and_response() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Arc::new(
            Runner::new(
                Arc::new(FakeModel::new(vec![CompletionResponse::text(
                    "streamed ok",
                )])),
                ToolRegistry::new(),
                event_log.clone(),
                Arc::new(MemoryCheckpointStore::default()),
                Config {
                    max_steps: 4,
                    workspace_root: dir.path().to_path_buf(),
                },
            )
            .with_streaming(true),
        );

        let outcome = runner.run("go").await.unwrap();
        assert_eq!(outcome.content, "streamed ok");

        let events = event_log.read_all(&outcome.run_id).await.unwrap();
        let types: Vec<&str> = events.iter().map(|e| e.event.type_name()).collect();
        assert_eq!(
            types,
            vec![
                "run_started",
                "model_request",
                "model_delta",
                "model_response",
                "run_completed",
            ]
        );
        match &events[2].event {
            Event::ModelDelta { content } => assert_eq!(content, "streamed ok"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn system_prompt_hook_is_injected_into_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Arc::new(
            Runner::new(
                Arc::new(FakeModel::new(vec![CompletionResponse::text("ok")])),
                ToolRegistry::new(),
                event_log.clone(),
                Arc::new(MemoryCheckpointStore::default()),
                Config {
                    max_steps: 4,
                    workspace_root: dir.path().to_path_buf(),
                },
            )
            .with_system_prompt("Extra guidance: be terse.".to_string()),
        );

        let outcome = runner.run("go").await.unwrap();
        let events = event_log.read_all(&outcome.run_id).await.unwrap();
        let request = events
            .iter()
            .find_map(|record| match &record.event {
                Event::ModelRequest { messages } => Some(messages),
                _ => None,
            })
            .expect("a model request must be recorded");

        assert_eq!(request.first().unwrap().role, Role::System);
        let system = &request.first().unwrap().content;
        assert!(system.contains(BASE_SYSTEM_PROMPT), "{system}");
        assert!(system.contains("Extra guidance: be terse."), "{system}");
    }

    #[tokio::test]
    async fn pre_register_receives_a_cancel_arriving_before_driving() {
        let dir = tempfile::tempdir().unwrap();
        let runner = slow_runner(dir.path(), std::time::Duration::from_millis(10));
        let run_id = RunId::new();

        // A server pre-registers before answering 202, then a cancel lands
        // before the spawned task starts driving.
        let registration = runner.pre_register(&run_id);
        runner.cancel_run(&run_id);

        let error = match runner.run_with_id(run_id.clone(), "never starts").await {
            Ok(_) => panic!("a pre-cancelled run must not complete"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("cancelled"), "{error}");

        drop(registration);
        assert!(!runner.is_running(&run_id));
    }
}
