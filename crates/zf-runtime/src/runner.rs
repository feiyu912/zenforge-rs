use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zf_approval::{ApprovalKind, ApprovalRequest, Decision as ApprovalDecision, GrantPattern};
use zf_compaction::{
    AsyncProgressiveCompactor, AutoCompactionConfig, AutoCompactionController, CompactRequest,
    Compactor, HeuristicEstimator, ProgressiveConfig, Reason, Summarizer, is_overflow_error,
};
use zf_core::{
    Config, Event, EventRecord, ImageAttachment, Message, Result, Role, RunBudget, RunId,
    TokenUsage, ToolCall, ToolSpec, ZfError,
};
use zf_hooks::{Engine, HookDecision, ToolHook, run_tool_hook};
use zf_memory::SessionMemory;
use zf_model::{CompletionRequest, ModelClient, StreamDelta};
use zf_policy::Decision as PolicyDecision;
use zf_redact::{Redactor, redact_json};
use zf_store::{Checkpoint, CheckpointState, CheckpointStore, EventLog};
use zf_telemetry::TraceSink;
use zf_tools::{SharedToolCache, ToolRegistry};

use crate::gates::Gates;

/// How many emitted records an event subscriber may fall behind before the
/// oldest ones are dropped for it.
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Live cancellation tokens, keyed by run.
type CancelRegistry = Arc<Mutex<HashMap<RunId, CancellationToken>>>;

/// Pending mid-run human-in-the-loop steering messages, keyed by run.
type SteerRegistry = Arc<Mutex<HashMap<RunId, Vec<String>>>>;

/// How many consecutive read-only tool calls run at once by default.
const DEFAULT_MAX_TOOL_CONCURRENCY: usize = 8;

/// The system message every new run starts with.
const BASE_SYSTEM_PROMPT: &str = "You are a helpful agent. Use tools when needed.";

/// Longest goal, in characters, copied from the opening user prompt into the
/// session memory scratchpad.
const SESSION_GOAL_MAX_CHARS: usize = 240;

/// Character budget of the rendered session memory block inserted after
/// compaction.
const SESSION_MEMORY_RENDER_BUDGET: usize = 400;

/// File name of the per-run session memory scratchpad.
const SESSION_MEMORY_FILE: &str = "session-memory.json";

/// Computes the extra system-prompt text for a new run at the moment it
/// starts, so the prompt always reflects current memory, workspace
/// instructions and settings without restarting the runner.
pub type SystemPromptProvider = Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send>> + Send + Sync,
>;

/// A layered system prompt assembled for a new run: the full prompt text plus
/// the cache metadata derived from its byte-stable static prefix.
#[derive(Debug, Clone)]
pub struct PromptAssembly {
    pub prompt: String,
    pub static_prefix_bytes: usize,
    pub prefix_hash: String,
}

/// Computes a layered system prompt for a new run, carrying the static prefix
/// metadata needed to reuse the provider's prompt cache across turns.
pub type LayeredSystemPromptProvider = Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = PromptAssembly> + Send>>
        + Send
        + Sync,
>;

/// Supplies the live auto-compaction configuration and the model context
/// window at each step boundary, so threshold tweaks and strategy changes
/// take effect without restarting the runner.
pub type AutoCompactionProvider = Arc<dyn Fn() -> (AutoCompactionConfig, usize) + Send + Sync>;

/// Prompt-cache metadata carried from prompt assembly into every model call
/// of a drive, so providers can attach cache breakpoints / keys.
#[derive(Debug, Clone, Default)]
struct PromptCacheMetadata {
    prefix_bytes: Option<usize>,
    cache_key: Option<String>,
}

#[derive(Debug)]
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
    /// Queued mid-run steering messages injected into active runs at the next
    /// step boundary (and before completion).
    steers: SteerRegistry,
    /// Whether model calls stream their assistant text as `ModelDelta`
    /// events. Off by default so the recorded event sequence is unchanged
    /// unless a caller opts in.
    streaming: bool,
    /// Extra text appended to the base system prompt of new runs.
    system_prompt: Option<String>,
    /// Dynamic provider evaluated at the start of every new run. When set, it
    /// overrides `system_prompt` with fresh content (memory, workspace
    /// instructions, policy).
    system_prompt_provider: Option<SystemPromptProvider>,
    /// Layered provider evaluated at the start of every new run. When set, it
    /// wins over `system_prompt_provider` / `system_prompt` and additionally
    /// supplies the static prefix byte count and prefix hash used as prompt
    /// cache metadata on every model call.
    layered_prompt_provider: Option<LayeredSystemPromptProvider>,
    /// Automatic context compaction: pressure checks at each step boundary
    /// and recovery from provider context-overflow failures.
    compactor: Option<Arc<Compactor>>,
    /// Live source of the 3-strategy auto-compaction configuration and the
    /// model context window, consulted at every step boundary.
    auto_compaction_provider: Option<AutoCompactionProvider>,
    /// Optional APEC-inspired async progressive compaction configuration,
    /// summarizer, and context window.
    progressive_compaction: Option<(ProgressiveConfig, Arc<dyn Summarizer>, usize)>,
    /// Upper bound on how many consecutive read-only tool calls run
    /// concurrently within one model turn. Always at least one.
    max_tool_concurrency: usize,
    /// Pre/PostToolUse hooks a tool call must pass.
    hooks: Option<Arc<Engine>>,
    /// Redacts sensitive values before they are written to the event log.
    redactor: Option<Arc<Redactor>>,
    /// Destination for optional trace spans around each run and tool call.
    telemetry: Option<Arc<dyn TraceSink>>,
    /// Hard per-run limits (tokens, wall time, tool calls).
    budget: RunBudget,
    /// Shared tool-result cache with singleflight deduplication and
    /// write-invalidation. Every tool call is routed through this cache.
    shared_tool_cache: Arc<SharedToolCache>,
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
            steers: Arc::new(Mutex::new(HashMap::new())),
            streaming: false,
            system_prompt: None,
            system_prompt_provider: None,
            layered_prompt_provider: None,
            compactor: None,
            auto_compaction_provider: None,
            progressive_compaction: None,
            max_tool_concurrency: DEFAULT_MAX_TOOL_CONCURRENCY,
            hooks: None,
            redactor: None,
            telemetry: None,
            budget: RunBudget::default(),
            shared_tool_cache: Arc::new(SharedToolCache::new()),
        }
    }

    /// The workspace root this runner's tools and config were built for.
    pub fn workspace_root(&self) -> &std::path::Path {
        &self.config.workspace_root
    }

    /// The model client this runner drives.
    pub fn model(&self) -> Arc<dyn ModelClient> {
        Arc::clone(&self.model)
    }

    /// The registry's tools as protocol definitions for the model.
    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.tools.specs()
    }

    /// Returns a copy of this runner whose registry also carries `extras`,
    /// sharing every `Arc` handle (model, event log, checkpoints, gates and so
    /// on) with `self` so per-run tool overlays cost no duplicate state.
    pub fn with_extra_tools(&self, extras: Vec<Arc<dyn zf_tools::Tool>>) -> Self {
        let mut tools = self.tools.clone();
        for tool in extras {
            tools.register(tool);
        }
        Self {
            model: Arc::clone(&self.model),
            tools,
            event_log: Arc::clone(&self.event_log),
            checkpoints: Arc::clone(&self.checkpoints),
            config: self.config.clone(),
            gates: self.gates.clone(),
            events: self.events.clone(),
            cancels: Arc::clone(&self.cancels),
            steers: Arc::clone(&self.steers),
            streaming: self.streaming,
            system_prompt: self.system_prompt.clone(),
            system_prompt_provider: self.system_prompt_provider.clone(),
            layered_prompt_provider: self.layered_prompt_provider.clone(),
            compactor: self.compactor.clone(),
            auto_compaction_provider: self.auto_compaction_provider.clone(),
            progressive_compaction: self.progressive_compaction.clone(),
            max_tool_concurrency: self.max_tool_concurrency,
            hooks: self.hooks.clone(),
            redactor: self.redactor.clone(),
            telemetry: self.telemetry.clone(),
            budget: self.budget.clone(),
            shared_tool_cache: Arc::clone(&self.shared_tool_cache),
        }
    }

    /// Replaces the shared tool-result cache every tool call is routed
    /// through. Sharing one cache across runners (e.g. concurrent Swarm
    /// workers) lets identical read-only calls deduplicate across agents.
    pub fn with_shared_tool_cache(mut self, cache: Arc<SharedToolCache>) -> Self {
        self.shared_tool_cache = cache;
        self
    }

    /// The shared tool-result cache this runner routes tool calls through.
    pub fn shared_tool_cache(&self) -> Arc<SharedToolCache> {
        Arc::clone(&self.shared_tool_cache)
    }

    /// Installs hard per-run limits.
    ///
    /// A run that exceeds any configured limit in `budget` is aborted with
    /// [`ZfError::Runtime`] and records a `RunFailed` event. Without this the
    /// budget is unlimited.
    pub fn with_budget(mut self, budget: RunBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Installs Pre/PostToolUse lifecycle hooks.
    ///
    /// Every tool call is dispatched through the engine: a blocking
    /// `PreToolUse` outcome refuses the call before it runs, and a blocking
    /// `PostToolUse` outcome turns a successful call into a recorded error.
    /// Hooks run serially within the turn's authorization phase. Without this
    /// (or with `None`) tool calls are dispatched directly.
    pub fn with_hooks(mut self, engine: Arc<Engine>) -> Self {
        self.hooks = Some(engine);
        self
    }

    /// Redacts sensitive values in each event before it is written to the
    /// event log.
    ///
    /// Tool results and model requests are scrubbed string-wise and
    /// secret-named fields (API keys, tokens, passwords, ...) are replaced
    /// wholesale, so credentials a tool or the model surface never reach the
    /// durable log. The in-memory conversation the model sees is untouched.
    /// Without this (or with `None`) events are logged verbatim.
    pub fn with_redactor(mut self, redactor: Arc<Redactor>) -> Self {
        self.redactor = Some(redactor);
        self
    }

    /// Records a [`zf_telemetry::TraceEvent`] per run (`run.started`,
    /// `run.completed`, `run.failed`, `run.cancelled`) and per tool call
    /// (`tool.call` with its duration and error flag) to `sink`.
    ///
    /// Trace delivery is best-effort: a sink error is ignored so a failing
    /// collector can never fail a run. Without this (or with `None`) no spans
    /// are emitted.
    pub fn with_telemetry(mut self, sink: Arc<dyn TraceSink>) -> Self {
        self.telemetry = Some(sink);
        self
    }

    /// Sets how many consecutive read-only tool calls in one model turn run
    /// concurrently. Values below one are treated as one, which restores
    /// strictly sequential execution.
    pub fn with_max_tool_concurrency(mut self, max: usize) -> Self {
        self.max_tool_concurrency = max.max(1);
        self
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

    /// Registers a provider that computes a run's system-prompt extension at
    /// the start of every new run.
    ///
    /// The provider is awaited before the run's first model call, so the text
    /// it returns is always fresh: newly saved memories, edited workspace
    /// instruction files and updated policy settings take effect on the next
    /// run without restarting the runner. Resumed and forked conversations
    /// keep their checkpointed system message. When both are set the provider
    /// wins over [`Runner::with_system_prompt`].
    pub fn with_system_prompt_provider(mut self, provider: SystemPromptProvider) -> Self {
        self.system_prompt_provider = Some(provider);
        self
    }

    /// Registers a layered system-prompt provider evaluated at the start of
    /// every new run.
    ///
    /// Its assembled prompt becomes the run's system message, and the static
    /// prefix metadata it carries (`static_prefix_bytes`, `prefix_hash`) is
    /// attached to every [`CompletionRequest`] so providers can reuse the
    /// cached prefix across turns. When set, this wins over
    /// [`Runner::with_system_prompt_provider`] and
    /// [`Runner::with_system_prompt`].
    pub fn with_layered_system_prompt_provider(
        mut self,
        provider: LayeredSystemPromptProvider,
    ) -> Self {
        self.layered_prompt_provider = Some(provider);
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

    /// Installs the 3-strategy auto-compaction framework.
    ///
    /// At every step boundary the runner asks `provider` for the current
    /// [`AutoCompactionConfig`] and model context window. When estimated
    /// usage crosses the configured trigger ratio, the matching
    /// [`AutoCompactionController`] strategy compacts the conversation and
    /// the rewritten history is checkpointed before the next model call.
    pub fn with_auto_compaction_provider(mut self, provider: AutoCompactionProvider) -> Self {
        self.auto_compaction_provider = Some(provider);
        self
    }

    /// Enables APEC-inspired asynchronous progressive compaction on this runner.
    pub fn with_progressive_compaction(
        mut self,
        config: ProgressiveConfig,
        summarizer: Arc<dyn Summarizer>,
        context_window: usize,
    ) -> Self {
        self.progressive_compaction = Some((config, summarizer, context_window));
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

    /// Queues a mid-run human-in-the-loop steering message for an active run.
    ///
    /// Returns `true` if `run_id` is currently running and the message was
    /// accepted; returns `false` if the run is not active or `message` is
    /// empty.
    pub fn steer_run(&self, run_id: &RunId, message: impl Into<String>) -> bool {
        let text = message.into().trim().to_string();
        if text.is_empty() || !self.is_running(run_id) {
            return false;
        }
        self.lock_steers()
            .entry(run_id.clone())
            .or_default()
            .push(text);
        true
    }

    /// True while a cancellation token is registered for `run_id`.
    pub fn is_running(&self, run_id: &RunId) -> bool {
        self.lock_cancels().contains_key(run_id)
    }

    fn lock_cancels(&self) -> std::sync::MutexGuard<'_, HashMap<RunId, CancellationToken>> {
        self.cancels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_steers(&self) -> std::sync::MutexGuard<'_, HashMap<RunId, Vec<String>>> {
        self.steers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn apply_pending_steers(
        &self,
        run_id: &RunId,
        seq: &mut u64,
        messages: &mut Vec<Message>,
        memory: &mut SessionMemory,
    ) -> Result<bool> {
        let pending = {
            let mut map = self.lock_steers();
            map.remove(run_id).unwrap_or_default()
        };
        if pending.is_empty() {
            return Ok(false);
        }
        let mut recorded = false;
        for message in pending {
            messages.push(Message::user(format!("[User mid-run steering] {message}")));
            let fact = format!("User steering: {}", clip_single_line(&message, 160));
            if !fact_is_present(memory, &fact) {
                memory.add_fact(fact);
                recorded = true;
            }
            self.emit(
                seq,
                run_id,
                Event::UserSteered {
                    run_id: run_id.clone(),
                    message,
                },
            )
            .await?;
        }
        if recorded {
            self.save_session_memory(run_id, memory);
        }
        Ok(true)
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
            steers: Arc::clone(&self.steers),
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
        self.run_start(run_id, prompt, None, Vec::new()).await
    }

    /// Like [`Runner::run_with_id`] but attaches images to the opening user
    /// message, for multimodal prompts.
    pub async fn run_with_id_with_images(
        &self,
        run_id: RunId,
        prompt: &str,
        images: Vec<ImageAttachment>,
    ) -> Result<RunOutcome> {
        self.run_start(run_id, prompt, None, images).await
    }

    /// Starts a new run carrying `images` on its opening user turn, with a
    /// per-run [`RunBudget`] that overrides the runner-wide budget for this
    /// run only.
    pub async fn run_with_budget_and_images(
        &self,
        run_id: RunId,
        prompt: &str,
        budget: RunBudget,
        images: Vec<ImageAttachment>,
    ) -> Result<RunOutcome> {
        self.run_start(run_id, prompt, Some(budget), images).await
    }

    /// Like [`Runner::run_with_id`] but with a per-run [`RunBudget`] that
    /// overrides the runner-wide budget for this run only. Other runs on the
    /// same runner keep their configured budget.
    pub async fn run_with_budget(
        &self,
        run_id: RunId,
        prompt: &str,
        budget: RunBudget,
    ) -> Result<RunOutcome> {
        self.run_start(run_id, prompt, Some(budget), Vec::new())
            .await
    }

    async fn run_start(
        &self,
        run_id: RunId,
        prompt: &str,
        budget: Option<RunBudget>,
        images: Vec<ImageAttachment>,
    ) -> Result<RunOutcome> {
        let mut seq = 0u64;
        let (system, cache_meta) = if let Some(provider) = &self.layered_prompt_provider {
            let assembly = provider().await;
            let meta = PromptCacheMetadata {
                prefix_bytes: (assembly.static_prefix_bytes > 0)
                    .then_some(assembly.static_prefix_bytes),
                cache_key: (!assembly.prefix_hash.is_empty()).then_some(assembly.prefix_hash),
            };
            (assembly.prompt, meta)
        } else {
            let extra = match &self.system_prompt_provider {
                Some(provider) => Some(provider().await),
                None => self.system_prompt.clone(),
            }
            .map(|extra| extra.trim().to_string())
            .filter(|extra| !extra.is_empty());
            let system = match extra {
                Some(extra) => format!("{BASE_SYSTEM_PROMPT}\n\n{extra}"),
                None => BASE_SYSTEM_PROMPT.to_string(),
            };
            (system, PromptCacheMetadata::default())
        };
        let mut messages = vec![
            Message::system(system),
            Message::user_with_images(prompt, images),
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

        let cancel = self.pre_register(&run_id);
        let budget = budget.unwrap_or_else(|| self.budget.clone());
        let result = self
            .drive(
                &run_id,
                &mut seq,
                &mut messages,
                cancel.token(),
                &budget,
                &cache_meta,
            )
            .await;
        self.trace_run_end(&run_id, &result);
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
            .drive(
                run_id,
                &mut seq,
                &mut messages,
                cancel.token(),
                &self.budget,
                &PromptCacheMetadata::default(),
            )
            .await;
        self.trace_run_end(run_id, &result);
        let (content, usage) = result?;
        Ok(RunOutcome {
            run_id: run_id.clone(),
            content,
            usage,
        })
    }

    /// Appends a new user turn to an existing run and drives it from the
    /// checkpointed conversation history.
    ///
    /// Unlike [`Runner::resume`], this works on completed runs so a server or
    /// chat UI can hold multi-turn conversations under one stable [`RunId`].
    pub async fn continue_run(&self, run_id: &RunId, prompt: &str) -> Result<RunOutcome> {
        self.continue_run_with_budget_and_images(run_id, prompt, self.budget.clone(), Vec::new())
            .await
    }

    /// Like [`Runner::continue_run`] but attaches images to the new user
    /// turn, for multimodal follow-up prompts.
    pub async fn continue_run_with_images(
        &self,
        run_id: &RunId,
        prompt: &str,
        images: Vec<ImageAttachment>,
    ) -> Result<RunOutcome> {
        self.continue_run_with_budget_and_images(run_id, prompt, self.budget.clone(), images)
            .await
    }

    /// Like [`Runner::continue_run`] but with a per-turn [`RunBudget`] that
    /// overrides the runner-wide budget for this continuation only.
    pub async fn continue_run_with_budget(
        &self,
        run_id: &RunId,
        prompt: &str,
        budget: RunBudget,
    ) -> Result<RunOutcome> {
        self.continue_run_with_budget_and_images(run_id, prompt, budget, Vec::new())
            .await
    }

    /// Like [`Runner::continue_run_with_budget`] but attaches images to the
    /// new user turn, for multimodal follow-up prompts.
    pub async fn continue_run_with_budget_and_images(
        &self,
        run_id: &RunId,
        prompt: &str,
        budget: RunBudget,
        images: Vec<ImageAttachment>,
    ) -> Result<RunOutcome> {
        let checkpoint = self
            .checkpoints
            .load(run_id)
            .await?
            .ok_or_else(|| ZfError::Store(format!("no checkpoint for run {run_id}")))?;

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
        messages.push(Message::user_with_images(prompt, images));

        let cancel = self.pre_register(run_id);
        let result = self
            .drive(
                run_id,
                &mut seq,
                &mut messages,
                cancel.token(),
                &budget,
                &PromptCacheMetadata::default(),
            )
            .await;
        self.trace_run_end(run_id, &result);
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
            .drive(
                &run_id,
                &mut seq,
                &mut messages,
                cancel.token(),
                &self.budget,
                &PromptCacheMetadata::default(),
            )
            .await;
        self.trace_run_end(&run_id, &result);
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
        budget: &RunBudget,
        cache_meta: &PromptCacheMetadata,
    ) -> Result<(String, TokenUsage)> {
        let tool_specs = self.tool_specs();
        let run_input = messages
            .iter()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.clone())
            .unwrap_or_default();
        let mut total_usage = TokenUsage::default();
        let mut progress = RunProgress::new(budget.clone());
        let mut last_compaction_step: Option<usize> = None;
        let started_at = progress.started_at;
        let prompt = match &self.redactor {
            Some(redactor) => redactor.redact_str(&run_input),
            None => run_input.clone(),
        };
        let mut session_memory = self.load_session_memory(run_id);
        if session_memory.goal.trim().is_empty() && !run_input.trim().is_empty() {
            session_memory.goal = clip_single_line(&run_input, SESSION_GOAL_MAX_CHARS);
            self.save_session_memory(run_id, &session_memory);
        }
        self.trace(
            "run.started",
            run_id,
            serde_json::Map::from_iter([(
                "prompt".to_string(),
                serde_json::Value::from(prompt_excerpt(&prompt)),
            )]),
        );

        let progressive_driver: Option<(AsyncProgressiveCompactor, Arc<dyn Summarizer>, usize)> =
            self.progressive_compaction.as_ref().map(|(cfg, sum, win)| {
                (
                    AsyncProgressiveCompactor::new(cfg.clone()),
                    Arc::clone(sum),
                    *win,
                )
            });

        for step in 0..self.config.max_steps {
            if cancel.is_cancelled() {
                if let Some((apec, _, _)) = &progressive_driver {
                    apec.cancel_pending();
                }
                return self.finish_cancelled(run_id, seq, messages).await;
            }
            if let Some(error) = wall_time_exceeded(budget, started_at) {
                if let Some((apec, _, _)) = &progressive_driver {
                    apec.cancel_pending();
                }
                return self.fail(run_id, seq, messages, error).await;
            }
            self.apply_pending_steers(run_id, seq, messages, &mut session_memory)
                .await?;

            // Unified step-boundary compaction gate: at most one compaction
            // runs per step so APEC, `compactor`, and `auto_compaction_provider`
            // never double-compact the same turn.
            let mut compacted_this_step = false;
            if let Some((apec, summarizer, ctx_window)) = &progressive_driver {
                let estimator = HeuristicEstimator::default();
                let mut committed = apec
                    .try_commit_ready(messages, &run_input, summarizer.as_ref(), &estimator)
                    .await;
                if committed.is_none()
                    && let Ok(Some(hard_report)) = apec
                        .enforce_hard_ceiling(
                            messages,
                            *ctx_window,
                            run_id.0.as_str(),
                            &run_input,
                            summarizer.as_ref(),
                            &estimator,
                        )
                        .await
                {
                    committed = Some(hard_report);
                }
                if let Some(report) = committed {
                    inject_session_memory(messages, &session_memory);
                    let compacted_seq = self
                        .emit(
                            seq,
                            run_id,
                            Event::ContextCompacted {
                                id: format!("apec-{run_id}-{step}-s{}", report.segment_index),
                                reason: if report.was_async {
                                    "apec_async".to_string()
                                } else {
                                    "pec_sync".to_string()
                                },
                                step,
                                tokens_before: report.before_tokens as u64,
                                tokens_after: report.after_tokens as u64,
                                shadowed_messages: report.shadowed_messages,
                                pruned_results: 0,
                            },
                        )
                        .await?;
                    self.checkpoint(run_id, compacted_seq, CheckpointState::ModelTurn, messages)
                        .await?;
                    self.save_session_memory(run_id, &session_memory);
                    last_compaction_step = Some(step as usize);
                    compacted_this_step = true;
                } else {
                    apec.maybe_spawn_background(
                        messages,
                        *ctx_window,
                        run_id.0.as_str(),
                        &run_input,
                        Arc::clone(summarizer),
                        &estimator,
                    );
                }
            }

            if !compacted_this_step
                && let Some(compactor) = &self.compactor
            {
                let system_tokens = messages
                    .first()
                    .filter(|message| message.role == Role::System)
                    .map(|message| compactor.estimator().estimate_text(&message.content))
                    .unwrap_or(0);
                let pressure = compactor.evaluate(system_tokens, &tool_specs, messages);
                if pressure.should_compact {
                    match self
                        .compact(
                            run_id,
                            seq,
                            messages,
                            CompactArgs {
                                run_input: &run_input,
                                step,
                                reason: Reason::Pressure,
                            },
                            &mut session_memory,
                        )
                        .await
                    {
                        Ok(()) => {
                            compacted_this_step = true;
                            last_compaction_step = Some(step as usize);
                        }
                        Err(error) => {
                            return self.fail(run_id, seq, messages, error).await;
                        }
                    }
                }
            }

            // The 3-strategy auto-compaction framework runs at this step
            // boundary only if `compactor` did not already compact this step.
            if !compacted_this_step
                && let Some(provider) = &self.auto_compaction_provider
            {
                let (cfg, context_window) = provider();
                let estimator = HeuristicEstimator::default();
                let controller = AutoCompactionController::new(cfg);
                if let Some((compacted, report)) = controller.maybe_compact_with_epoch(
                    messages,
                    context_window,
                    &estimator,
                    step as usize,
                    last_compaction_step,
                ) {
                    if report.saved_tokens > 0 {
                        *messages = compacted;
                        inject_session_memory(messages, &session_memory);
                        let compacted_seq = self
                            .emit(
                                seq,
                                run_id,
                                Event::ContextCompacted {
                                    id: format!("auto-{run_id}-{step}"),
                                    reason: format!("{:?}", report.strategy_used),
                                    step,
                                    tokens_before: report.before_tokens as u64,
                                    tokens_after: report.after_tokens as u64,
                                    shadowed_messages: report.dropped_messages,
                                    pruned_results: report.pruned_tool_outputs,
                                },
                            )
                            .await?;
                        self.checkpoint(
                            run_id,
                            compacted_seq,
                            CheckpointState::ModelTurn,
                            messages,
                        )
                        .await?;
                        self.save_session_memory(run_id, &session_memory);
                        last_compaction_step = Some(step as usize);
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

                let mut request =
                    CompletionRequest::new(messages.clone()).with_tools(tool_specs.clone());
                if let Some(prefix_bytes) = cache_meta.prefix_bytes {
                    request = request.with_cache_prefix_bytes(prefix_bytes);
                }
                if let Some(cache_key) = &cache_meta.cache_key {
                    request = request.with_prompt_cache_key(cache_key.clone());
                }
                let completed = if self.streaming {
                    // Drive the streamed call and the delta forwarding together so
                    // cancellation still interrupts the model future, while each
                    // delta is recorded in arrival order before the response.
                    // Visible text becomes `ModelDelta`, hidden reasoning becomes
                    // `ReasoningDelta`, so live clients can render them apart.
                    let (tx, mut rx) = mpsc::unbounded_channel::<StreamDelta>();
                    let model_fut = self.model.complete_streamed(request, Some(tx));
                    tokio::pin!(model_fut);
                    let result = loop {
                        tokio::select! {
                            _ = cancel.cancelled() => {
                                return self.finish_cancelled(run_id, seq, messages).await;
                            }
                            _ = budget_sleep(budget, started_at) => {
                                if let Some(error) = wall_time_exceeded(budget, started_at) {
                                    return self.fail(run_id, seq, messages, error).await;
                                }
                            }
                            Some(delta) = rx.recv() => {
                                self.emit(seq, run_id, delta_event(delta)).await?;
                            }
                            result = &mut model_fut => break result,
                        }
                    };
                    // A delta can race the completion; forward what is still
                    // buffered so the deltas keep their order ahead of the
                    // response.
                    while let Ok(delta) = rx.try_recv() {
                        self.emit(seq, run_id, delta_event(delta)).await?;
                    }
                    result
                } else {
                    tokio::select! {
                        result = self.model.complete(request) => result,
                        _ = cancel.cancelled() => {
                            return self.finish_cancelled(run_id, seq, messages).await;
                        }
                        _ = budget_sleep(budget, started_at) => {
                            if let Some(error) = wall_time_exceeded(budget, started_at) {
                                return self.fail(run_id, seq, messages, error).await;
                            }
                            continue;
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
                            .compact(
                                run_id,
                                seq,
                                messages,
                                CompactArgs {
                                    run_input: &run_input,
                                    step,
                                    reason: Reason::Overflow,
                                },
                                &mut session_memory,
                            )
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

            if let Some(error) = token_budget_exceeded(budget, total_usage) {
                return self.fail(run_id, seq, messages, error).await;
            }

            if response.tool_calls.is_empty() {
                messages.push(Message::assistant(response.content.clone()));
                if self
                    .apply_pending_steers(run_id, seq, messages, &mut session_memory)
                    .await?
                {
                    continue;
                }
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
            if let Some(interrupted) = self
                .execute_turn(
                    run_id,
                    seq,
                    messages,
                    response.tool_calls,
                    &mut TurnContext {
                        cancel,
                        progress: &mut progress,
                        session_memory: &mut session_memory,
                    },
                )
                .await?
            {
                return Ok(interrupted);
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
        args: CompactArgs<'_>,
        session_memory: &mut SessionMemory,
    ) -> Result<()> {
        let Some(compactor) = self.compactor.as_ref() else {
            return Ok(());
        };
        let result = compactor
            .compact(CompactRequest {
                id: None,
                run_id: run_id.0.clone(),
                run_input: args.run_input.to_string(),
                step: args.step,
                reason: args.reason,
                messages: messages.clone(),
            })
            .await
            .map_err(|error| ZfError::Run(format!("compaction failed: {error}")))?;
        *messages = result.messages;
        inject_session_memory(messages, session_memory);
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
        self.save_session_memory(run_id, session_memory);
        self.checkpoint(run_id, compacted_seq, CheckpointState::ModelTurn, messages)
            .await
    }

    /// Path of the per-run session memory scratchpad alongside the run's
    /// event log.
    fn session_memory_path(&self, run_id: &RunId) -> Option<std::path::PathBuf> {
        self.event_log
            .sessions_root()
            .map(|root| root.join(&run_id.0).join(SESSION_MEMORY_FILE))
    }

    /// Loads the run's scratchpad from disk when it exists, falling back to an
    /// empty default so a missing, unreadable or corrupt file never fails a
    /// drive.
    fn load_session_memory(&self, run_id: &RunId) -> SessionMemory {
        self.session_memory_path(run_id)
            .and_then(|path| SessionMemory::load_from_file(&path).ok())
            .unwrap_or_default()
    }

    /// Persists the run's scratchpad; best-effort, since a failed write must
    /// never fail the run itself.
    fn save_session_memory(&self, run_id: &RunId, memory: &SessionMemory) {
        let Some(path) = self.session_memory_path(run_id) else {
            return;
        };
        let _ = memory.save_to_file(&path);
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

    /// Executes every call of one assistant turn, appending its results.
    ///
    /// Runs of consecutive read-only calls (per [`zf_tools::Tool::is_read_only`])
    /// are executed concurrently up to [`Runner::with_max_tool_concurrency`],
    /// while a mutating call is a barrier that runs alone. `ToolCall` and
    /// `ToolResult` events, and the tool messages, are always recorded in the
    /// original `tool_calls` order regardless of completion order. Returns
    /// `Ok(Some((content, usage)))` when the turn was cancelled mid-flight, so
    /// the caller can return the finished cancellation outcome, and `Ok(None)`
    /// on normal completion.
    async fn execute_turn(
        &self,
        run_id: &RunId,
        seq: &mut u64,
        messages: &mut Vec<Message>,
        calls: Vec<ToolCall>,
        turn: &mut TurnContext<'_>,
    ) -> Result<Option<(String, TokenUsage)>> {
        let cancel = turn.cancel;
        let progress = &mut *turn.progress;
        let session_memory = &mut *turn.session_memory;
        let started_at = progress.started_at;
        let budget = &progress.budget;
        if let Some(max) = budget.max_tool_calls {
            let attempted = progress.tool_calls_made + calls.len();
            if attempted > max {
                let error = ZfError::Runtime(format!(
                    "budget exceeded: tool calls {attempted} > limit {max}"
                ));
                self.fail(run_id, seq, messages, error).await?;
                return Ok(Some((String::new(), TokenUsage::default())));
            }
        }
        progress.tool_calls_made += calls.len();
        // Emit every call, then authorize them in order before anything runs.
        // Authorization is serial by design: it may prompt for approval and
        // record session grants, so a concurrently-run batch can never race
        // two prompts for one command. A call that fails authorization is
        // recorded as an error result and takes no further part.
        let mut call_flags: Vec<bool> = Vec::with_capacity(calls.len());
        let mut auth: Vec<Option<String>> = Vec::with_capacity(calls.len());
        let mut memory_dirty = false;
        for call in &calls {
            call_flags.push(self.is_read_only_call(call));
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
            auth.push(self.authorize_call(run_id, call).await.err());
        }

        // `call_flags` still marks pure read-only calls for batching. A call
        // whose authorization failed, or that a `PreToolUse` hook refused,
        // holds no tool work, so it is treated as a lone (already-resolved)
        // call in the per-call path below.
        let hooks = self.hooks.as_deref();
        let mut pre_blocks: Vec<Option<String>> = Vec::with_capacity(calls.len());
        for (call, denied) in calls.iter().zip(&auth) {
            let reason = match (denied, hooks) {
                (Some(_), _) => None,
                (None, Some(engine)) => self.pre_tool_block(run_id, engine, call).await,
                (None, None) => None,
            };
            pre_blocks.push(reason);
        }
        let executable: Vec<bool> = call_flags
            .iter()
            .zip(&auth)
            .zip(&pre_blocks)
            .map(|((read_only, denied), blocked)| {
                *read_only && denied.is_none() && blocked.is_none()
            })
            .collect();

        for range in execution_ranges(&executable) {
            if range.end - range.start > 1 {
                let max = self.max_tool_concurrency;
                let owned: Vec<ToolCall> = calls[range.clone()].to_vec();
                let mut outcomes = stream::iter(owned.clone())
                    .map(|call| async move { self.run_authorized(run_id, &call).await })
                    .buffered(max);
                for call in &owned {
                    let result = tokio::select! {
                        outcome = outcomes.next() => outcome.expect("buffered yields one per input"),
                        _ = cancel.cancelled() => {
                            return Ok(Some(self.finish_cancelled(run_id, seq, messages).await?));
                        }
                        _ = budget_sleep(budget, started_at) => {
                            if let Some(error) = wall_time_exceeded(budget, started_at) {
                                return self.fail(run_id, seq, messages, error).await.map(|_| Some((String::new(), TokenUsage::default())));
                            }
                            self.run_authorized(run_id, call).await
                        }
                    };
                    let ok = !result.is_error;
                    self.finish_call(seq, run_id, messages, call, result, hooks)
                        .await?;
                    record_tool_file(call, ok, session_memory, &mut memory_dirty);
                }
            } else {
                let index = range.start;
                let call = &calls[index];
                let result = match (&auth[index], &pre_blocks[index]) {
                    (Some(reason), _) | (_, Some(reason)) => ToolResult::failed(reason.clone()),
                    (None, None) => tokio::select! {
                        outcome = self.run_authorized(run_id, call) => outcome,
                        _ = cancel.cancelled() => {
                            return Ok(Some(self.finish_cancelled(run_id, seq, messages).await?));
                        }
                        _ = budget_sleep(budget, started_at) => {
                            if let Some(error) = wall_time_exceeded(budget, started_at) {
                                return self.fail(run_id, seq, messages, error).await.map(|_| Some((String::new(), TokenUsage::default())));
                            }
                            self.run_authorized(run_id, call).await
                        }
                    },
                };
                let ok = !result.is_error;
                self.finish_call(seq, run_id, messages, call, result, hooks)
                    .await?;
                record_tool_file(call, ok, session_memory, &mut memory_dirty);
            }
        }
        if memory_dirty {
            self.save_session_memory(run_id, session_memory);
        }
        Ok(None)
    }

    /// Dispatches `call`'s `PreToolUse` hooks, returning a refusal reason when
    /// a hook blocks the call. Hook failures never block (the engine reports
    /// them; fail-closed hooks become blocks on their own).
    async fn pre_tool_block(
        &self,
        run_id: &RunId,
        engine: &Engine,
        call: &ToolCall,
    ) -> Option<String> {
        let hook = ToolHook {
            session_id: run_id.0.clone(),
            run_id: run_id.0.clone(),
            tool_name: call.name.clone(),
            arguments: json_object(&call.args),
            ..ToolHook::default()
        };
        let (decision, _) = run_tool_hook(engine, hook, |_arguments| async {
            (String::new(), String::new())
        })
        .await
        .ok()?;
        hook_block_reason(&decision)
    }

    /// Applies `call`'s `PostToolUse` hooks to a completed result, then
    /// records it. A blocking post-hook turns a successful call into an error;
    /// hook feedback is surfaced as the trace note for the call.
    async fn finish_call(
        &self,
        seq: &mut u64,
        run_id: &RunId,
        messages: &mut Vec<Message>,
        call: &ToolCall,
        result: ToolResult,
        engine: Option<&Engine>,
    ) -> Result<()> {
        let mut output = result.output;
        let mut is_error = result.is_error;

        if let Some(engine) = engine {
            let hook = ToolHook {
                session_id: run_id.0.clone(),
                run_id: run_id.0.clone(),
                tool_name: call.name.clone(),
                arguments: json_object(&call.args),
                output: if is_error {
                    String::new()
                } else {
                    output.clone()
                },
                error: if is_error {
                    output.clone()
                } else {
                    String::new()
                },
            };
            let parked = output.clone();
            // The middleware dispatches PreToolUse again (identity here: this
            // call already ran), then PostToolUse around this already-computed
            // result. A hook dispatch error is non-fatal: the tool ran, so its
            // own result stands.
            if let Ok((decision, _)) = run_tool_hook(engine, hook, move |_arguments| async move {
                (parked, String::new())
            })
            .await
                && let Some(reason) = hook_block_reason(&decision)
            {
                output = reason;
                is_error = true;
            }
        }

        self.trace(
            "tool.call",
            run_id,
            serde_json::Map::from_iter([
                (
                    "tool".to_string(),
                    serde_json::Value::from(call.name.clone()),
                ),
                (
                    "call_id".to_string(),
                    serde_json::Value::from(call.call_id.clone()),
                ),
                ("is_error".to_string(), serde_json::Value::from(is_error)),
            ]),
        );
        self.record_result(seq, run_id, messages, call, output, is_error)
            .await
    }

    /// Emits one trace event to the configured sink, ignoring delivery
    /// errors so a failing collector never fails the run.
    fn trace(
        &self,
        event_type: &str,
        run_id: &RunId,
        data: serde_json::Map<String, serde_json::Value>,
    ) {
        let Some(sink) = &self.telemetry else {
            return;
        };
        let event = zf_telemetry::TraceEvent::new(event_type, run_id.0.clone())
            .with_timestamp(Utc::now().timestamp_millis())
            .with_fields(data);
        let _ = sink.emit(&event);
    }

    /// Emits the run's terminal trace based on its drive outcome.
    fn trace_run_end(&self, run_id: &RunId, result: &Result<(String, TokenUsage)>) {
        if self.telemetry.is_none() {
            return;
        }
        let mut data = serde_json::Map::new();
        match result {
            Ok((content, usage)) => {
                data.insert("phase".into(), "completed".into());
                data.insert("content_len".into(), content.len().into());
                data.insert("input_tokens".into(), usage.input_tokens.into());
                data.insert("output_tokens".into(), usage.output_tokens.into());
                self.trace("run.completed", run_id, data);
            }
            Err(error) if error.to_string().contains("cancelled") => {
                data.insert("phase".into(), "cancelled".into());
                self.trace("run.cancelled", run_id, data);
            }
            Err(error) => {
                data.insert("phase".into(), "failed".into());
                data.insert("error".into(), error.to_string().into());
                self.trace("run.failed", run_id, data);
            }
        }
    }

    /// Emits one call's `ToolResult` and appends its tool message.
    async fn record_result(
        &self,
        seq: &mut u64,
        run_id: &RunId,
        messages: &mut Vec<Message>,
        call: &ToolCall,
        output: String,
        is_error: bool,
    ) -> Result<()> {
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
        messages.push(Message::tool_result(call.call_id.clone(), output, is_error));
        Ok(())
    }

    /// Whether `call` is a registered tool that only reads state, so it is
    /// safe to run concurrently with its read-only neighbours. An unknown
    /// tool is never read-only.
    fn is_read_only_call(&self, call: &ToolCall) -> bool {
        self.tools
            .get(&call.name)
            .is_some_and(|tool| tool.is_read_only())
    }

    /// Checks that `call` names a known tool and passes [`Runner::authorize`],
    /// returning the refusal reason on failure. Runs serially before any tool
    /// of the turn executes.
    async fn authorize_call(
        &self,
        run_id: &RunId,
        call: &ToolCall,
    ) -> std::result::Result<(), String> {
        if self.tools.get(&call.name).is_none() {
            return Err(format!("unknown tool: {}", call.name));
        }
        self.authorize(run_id, &call.name, &call.args).await
    }

    /// Runs one already-authorized call. A sandboxed shell command the sandbox
    /// profile refused is escalated once per [`Runner::escalate_denial`] when
    /// policy permits.
    async fn run_authorized(&self, run_id: &RunId, call: &ToolCall) -> ToolResult {
        let Some(tool) = self.tools.get(&call.name) else {
            return ToolResult::failed(format!("unknown tool: {}", call.name));
        };
        let command = shell_command(&call.name, &call.args);
        match self
            .shared_tool_cache
            .execute(tool.as_ref(), call.args.clone())
            .await
        {
            Ok(output) => ToolResult::ok(output),
            Err(error) => {
                let message = error.to_string();
                if let Some(command) = command
                    && let Some((output, is_error)) = self
                        .escalate_denial(run_id, command, &call.args, &message)
                        .await
                {
                    return ToolResult { output, is_error };
                }
                ToolResult::failed(message)
            }
        }
    }

    /// Recognises a sandbox denial in a failed shell call and, when
    /// [`Gates::escalate_on_denial`] is on, asks for a one-off escalation
    /// approval and retries the command without the sandbox.
    ///
    /// Returns the retry outcome when an escalation applied, or `None` to let
    /// the original failure stand: no gates, escalation disabled, the error
    /// is not a sandbox denial, the denial was already approved this session,
    /// or the approval was denied/timed out (fail-closed).
    async fn escalate_denial(
        &self,
        run_id: &RunId,
        command: &str,
        args: &serde_json::Value,
        error: &str,
    ) -> Option<(String, bool)> {
        let gates = self.gates.as_ref()?;
        if !gates.escalate_on_denial {
            return None;
        }
        let unsandboxed = gates.escalation_tool.as_ref()?;
        let denial = zf_sandbox::classify_denial(failure_exit_code(error), error)?;
        let kind = ApprovalKind::SandboxEscalation {
            command: command.to_string(),
            backend: denial.as_str().to_string(),
            denial: error.to_string(),
        };
        let request = ApprovalRequest::new(run_id.clone(), kind, "sandbox denial escalation");
        if let Some(grants) = &gates.grants
            && grants.is_granted(&run_id.0, &request)
        {
            return Some(run_unsandboxed(unsandboxed.as_ref(), args).await);
        }
        let broker = gates.approval.as_ref()?;
        match broker
            .submit_with_timeout(request.clone(), gates.approval_timeout)
            .await
        {
            ApprovalDecision::Approved => Some(run_unsandboxed(unsandboxed.as_ref(), args).await),
            ApprovalDecision::ApprovedForSession => {
                if let Some(grants) = &gates.grants {
                    grants.grant(&run_id.0, grant_pattern(&request));
                }
                Some(run_unsandboxed(unsandboxed.as_ref(), args).await)
            }
            ApprovalDecision::Denied { .. } => None,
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
        let event = match &self.redactor {
            Some(redactor) => redact_event(&event, redactor),
            None => event,
        };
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
    steers: SteerRegistry,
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
        self.steers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.run_id);
    }
}

/// The outcome of one authorized tool call.
struct ToolResult {
    output: String,
    is_error: bool,
}

/// The inputs a legacy compaction pass needs beyond the conversation itself.
struct CompactArgs<'a> {
    run_input: &'a str,
    step: u32,
    reason: Reason,
}

/// Per-turn loop state threaded through [`Runner::execute_turn`].
struct TurnContext<'a> {
    cancel: &'a CancellationToken,
    progress: &'a mut RunProgress,
    session_memory: &'a mut SessionMemory,
}

/// Running counters of the budget dimensions tracked across one drive.
#[derive(Debug)]
struct RunProgress {
    /// When the current drive started, for wall-time budget checks.
    started_at: Instant,
    /// How many tool calls have been admitted across the run so far.
    tool_calls_made: usize,
    /// The effective budget for this drive.
    budget: RunBudget,
}

impl RunProgress {
    fn new(budget: RunBudget) -> Self {
        Self {
            started_at: Instant::now(),
            tool_calls_made: 0,
            budget,
        }
    }
}

impl ToolResult {
    fn ok(output: String) -> Self {
        Self {
            output,
            is_error: false,
        }
    }

    fn failed(output: String) -> Self {
        Self {
            output,
            is_error: true,
        }
    }
}

/// The refusal reason a hook decision carries, if the call is blocked.
/// The budget error once the run has been in flight longer than
/// [`RunBudget::max_wall_time`], else `None`.
fn wall_time_exceeded(budget: &RunBudget, started_at: Instant) -> Option<ZfError> {
    let limit = budget.max_wall_time?;
    let elapsed = started_at.elapsed();
    (elapsed > limit).then(|| {
        ZfError::Runtime(format!(
            "budget exceeded: wall time {:.0}ms > limit {:.0}ms",
            elapsed.as_millis(),
            limit.as_millis()
        ))
    })
}

/// Resolves when the wall-time deadline passes, or never when no wall
/// time limit is set. Lets the run loop abort a long model/tool await.
async fn budget_sleep(budget: &RunBudget, started_at: Instant) {
    match budget.max_wall_time {
        Some(limit) => {
            let remaining = limit.saturating_sub(started_at.elapsed());
            tokio::time::sleep(remaining).await;
        }
        None => std::future::pending().await,
    }
}

/// The budget error once cumulative usage exceeds [`RunBudget::max_tokens`].
fn token_budget_exceeded(budget: &RunBudget, total: TokenUsage) -> Option<ZfError> {
    let max_tokens = budget.max_tokens?;
    let used = total.total();
    (used > max_tokens).then(|| {
        ZfError::Runtime(format!(
            "budget exceeded: tokens {used} > limit {max_tokens}"
        ))
    })
}

fn hook_block_reason(decision: &HookDecision) -> Option<String> {
    decision
        .blocked
        .then(|| format!("blocked by hook: {}", decision.reason))
}

/// `value` as a JSON object, the shape [`ToolHook`] carries; non-object
/// arguments become empty.
fn json_object(value: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    value.as_object().cloned().unwrap_or_default()
}

/// Marker that makes a rendered session memory block recognisable.
#[cfg(test)]
const SESSION_MEMORY_HEADER: &str = "# Session memory";

/// Flattens `text` to one line and clips it to at most `max` characters,
/// marking a cut with an ellipsis. The output never exceeds `max` characters.
fn clip_single_line(text: &str, max: usize) -> String {
    let collapsed = zf_memory::single_line(text);
    let count = collapsed.chars().count();
    if count <= max {
        return collapsed;
    }
    if max == 0 {
        return String::new();
    }
    if max == 1 {
        return "…".to_string();
    }
    let mut out: String = collapsed.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Whether `fact` is already one of the memory's confirmed facts
/// (case-insensitive, like the memory's own deduplication).
fn fact_is_present(memory: &SessionMemory, fact: &str) -> bool {
    let needle = fact.to_lowercase();
    memory
        .confirmed_facts
        .iter()
        .any(|existing| existing.to_lowercase() == needle)
}

/// The file path a file-inspecting or file-editing tool call named, when its
/// arguments carry a non-empty `"path"` string.
fn file_tool_path(call: &ToolCall) -> Option<&str> {
    let reads_or_edits = matches!(
        call.name.as_str(),
        "read_file" | "write_file" | "apply_patch"
    );
    if !reads_or_edits {
        return None;
    }
    call.args
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
}

/// Folds a completed tool result into the session memory: a successful
/// file-tool call records its path as an active file. Sets the dirty flag
/// when the memory changed.
fn record_tool_file(
    call: &ToolCall,
    succeeded: bool,
    memory: &mut SessionMemory,
    dirty: &mut bool,
) {
    if !succeeded {
        return;
    }
    if let Some(path) = file_tool_path(call) {
        let before = memory.active_files.len();
        memory.add_file(path);
        if memory.active_files.len() != before {
            *dirty = true;
        }
    }
}

/// Inserts the rendered session memory block and skips the insert when there
/// is nothing to say or the same block is already present.
///
/// Places the mutable session-memory scratchpad right after any leading
/// `System` messages AND after any immutable progressive summary segments
/// (`[Compaction Summary #` / `SUMMARY_PREFIX`), replacing any previous
/// scratchpad in place so it never stacks or invalidates cached summary
/// prefixes.
fn inject_session_memory(messages: &mut Vec<Message>, memory: &SessionMemory) {
    let scratchpad = memory.render_compact(SESSION_MEMORY_RENDER_BUDGET);
    if scratchpad.is_empty() {
        return;
    }

    // Remove any older session-memory scratchpad so repeated compactions
    // never accumulate stale copies.
    messages.retain(|message| {
        !(message.role == Role::User
            && (message.content.starts_with("# Session memory")
                || message.content == scratchpad))
    });

    // Skip leading System messages and any immutable leading summary segments
    // so the byte-stable prefix `[System | S1 | S2 ...]` is never disturbed.
    let mut insert_at = messages
        .iter()
        .take_while(|message| message.role == Role::System)
        .count();
    while insert_at < messages.len() {
        let msg = &messages[insert_at];
        if msg.role == Role::User
            && (msg.content.starts_with(zf_compaction::PROGRESSIVE_SUMMARY_PREFIX)
                || msg.content.starts_with(zf_compaction::SUMMARY_PREFIX))
        {
            insert_at += 1;
        } else {
            break;
        }
    }
    messages.insert(insert_at, Message::user(scratchpad));
}

/// A short, single-line excerpt of a prompt for a trace event.
fn prompt_excerpt(prompt: &str) -> String {
    const LIMIT: usize = 120;
    let trimmed = prompt.trim();
    if trimmed.chars().count() <= LIMIT {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(LIMIT).collect();
        format!("{head}…")
    }
}

/// Maps one live stream slice onto the run event it is recorded as.
fn delta_event(delta: StreamDelta) -> Event {
    match delta {
        StreamDelta::Text(content) => Event::ModelDelta { content },
        StreamDelta::Reasoning(content) => Event::ReasoningDelta { content },
    }
}

/// Returns a copy of `event` with sensitive values removed, keeping the
/// redaction focused on the two fields that carry free-form text a tool or
/// model could leak a credential through.
fn redact_event(event: &Event, redactor: &Redactor) -> Event {
    match event {
        Event::ToolResult {
            call_id,
            output,
            is_error,
        } => Event::ToolResult {
            call_id: call_id.clone(),
            output: redactor.redact_str(output),
            is_error: *is_error,
        },
        Event::ModelRequest { messages } => Event::ModelRequest {
            messages: redact_messages(messages, redactor),
        },
        Event::ModelResponse {
            content,
            tool_calls,
            usage,
        } => Event::ModelResponse {
            content: redactor.redact_str(content),
            tool_calls: redact_tool_calls(tool_calls),
            usage: *usage,
        },
        Event::ToolCall {
            call_id,
            name,
            args,
        } => Event::ToolCall {
            call_id: call_id.clone(),
            name: name.clone(),
            args: redact_json(args),
        },
        Event::ModelDelta { content } => Event::ModelDelta {
            content: redactor.redact_str(content),
        },
        Event::ReasoningDelta { content } => Event::ReasoningDelta {
            content: redactor.redact_str(content),
        },
        Event::RunCompleted { content } => Event::RunCompleted {
            content: redactor.redact_str(content),
        },
        Event::RunStarted { run_id, prompt } => Event::RunStarted {
            run_id: run_id.clone(),
            prompt: redactor.redact_str(prompt),
        },
        other => other.clone(),
    }
}

fn redact_messages(messages: &[Message], redactor: &Redactor) -> Vec<Message> {
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        let mut redacted = message.clone();
        if !redacted.content.is_empty() {
            redacted.content = redactor.redact_str(&redacted.content);
        }
        redacted.tool_calls = redact_tool_calls(&redacted.tool_calls);
        out.push(redacted);
    }
    out
}

fn redact_tool_calls(calls: &[ToolCall]) -> Vec<ToolCall> {
    calls
        .iter()
        .map(|call| ToolCall {
            call_id: call.call_id.clone(),
            name: call.name.clone(),
            args: redact_json(&call.args),
        })
        .collect()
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
        // Approving an escalation once ("for session") covers further
        // escalations of the same command prefix.
        ApprovalKind::SandboxEscalation { command, .. } => {
            GrantPattern::CommandPrefix(command.split_whitespace().map(str::to_string).collect())
        }
    }
}

/// The command line a `shell` call would run, for escalation checks.
fn shell_command<'a>(name: &str, args: &'a serde_json::Value) -> Option<&'a str> {
    if name == "shell" {
        args.get("command").and_then(serde_json::Value::as_str)
    } else {
        None
    }
}

/// The process exit code encoded in a tool error's `exit <code>: ...` prefix
/// (see [`zf_tools::ShellTool`]); `1` when no code is present (a signal death
/// or a non-shell error), which is never a quick-reject code.
fn failure_exit_code(message: &str) -> i32 {
    message
        .strip_prefix("exit ")
        .and_then(|rest| rest.split(':').next())
        .and_then(|code| code.trim().parse().ok())
        .unwrap_or(1)
}

/// Runs `args` through the unsandboxed shell tool for an approved escalation.
/// This is the single place the sandbox is bypassed.
async fn run_unsandboxed(tool: &dyn zf_tools::Tool, args: &serde_json::Value) -> (String, bool) {
    match tool.call(args.clone()).await {
        Ok(output) => (output, false),
        Err(error) => (error.to_string(), true),
    }
}

/// Partition `flags` (per call, `true` = read-only) into `[start, end)` runs
/// that execute as one unit. Consecutive read-only calls form a single
/// concurrent run; every non-read-only call is its own single-call barrier
/// between those runs.
fn execution_ranges(flags: &[bool]) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < flags.len() {
        if flags[index] {
            let begin = index;
            while index < flags.len() && flags[index] {
                index += 1;
            }
            ranges.push(begin..index);
        } else {
            ranges.push(index..index + 1);
            index += 1;
        }
    }
    ranges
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
    async fn run_and_continue_with_images_keep_attachments_in_history() {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(FakeModel::new(vec![
            CompletionResponse::text("first answer"),
            CompletionResponse::text("second answer"),
        ]));
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let runner = Runner::new(
            model,
            ToolRegistry::new(),
            event_log,
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let image = ImageAttachment {
            media_type: "image/png".into(),
            data_base64: "aGVsbG8=".into(),
            artifact_id: Some("art_1".into()),
            filename: Some("shot.png".into()),
        };

        let run_id = RunId::new();
        let outcome = runner
            .run_with_id_with_images(run_id.clone(), "look at this", vec![image.clone()])
            .await
            .unwrap();
        assert_eq!(outcome.content, "first answer");
        let checkpoint = checkpoints.load(&run_id).await.unwrap().unwrap();
        let first_user = checkpoint
            .messages
            .iter()
            .find(|m| m.role == Role::User)
            .unwrap();
        assert_eq!(first_user.images, vec![image.clone()]);

        let follow_up = ImageAttachment {
            media_type: "image/jpeg".into(),
            data_base64: "AAAA".into(),
            artifact_id: None,
            filename: None,
        };
        let outcome = runner
            .continue_run_with_images(&run_id, "and this?", vec![follow_up.clone()])
            .await
            .unwrap();
        assert_eq!(outcome.content, "second answer");
        let checkpoint = checkpoints.load(&run_id).await.unwrap().unwrap();
        let user_images: Vec<&ImageAttachment> = checkpoint
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .flat_map(|m| m.images.iter())
            .collect();
        assert_eq!(user_images, vec![&image, &follow_up]);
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

    /// A model whose streamed call sends one reasoning slice then one text
    /// slice, so the runner's event mapping for both delta kinds is exercised.
    struct ReasoningThenTextModel;

    #[async_trait::async_trait]
    impl ModelClient for ReasoningThenTextModel {
        async fn complete(
            &self,
            _request: CompletionRequest,
        ) -> zf_core::Result<CompletionResponse> {
            Ok(CompletionResponse::text("answer"))
        }

        async fn complete_streamed(
            &self,
            _request: CompletionRequest,
            delta: Option<mpsc::UnboundedSender<StreamDelta>>,
        ) -> zf_core::Result<CompletionResponse> {
            if let Some(tx) = delta {
                let _ = tx.send(StreamDelta::Reasoning("hmm".into()));
                let _ = tx.send(StreamDelta::Text("answer".into()));
            }
            Ok(CompletionResponse::text("answer"))
        }
    }

    #[tokio::test]
    async fn streaming_records_reasoning_delta_separately_from_model_delta() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Arc::new(
            Runner::new(
                Arc::new(ReasoningThenTextModel),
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
        assert_eq!(outcome.content, "answer");

        let events = event_log.read_all(&outcome.run_id).await.unwrap();
        let types: Vec<&str> = events.iter().map(|e| e.event.type_name()).collect();
        assert_eq!(
            types,
            vec![
                "run_started",
                "model_request",
                "reasoning_delta",
                "model_delta",
                "model_response",
                "run_completed",
            ]
        );
        match &events[2].event {
            Event::ReasoningDelta { content } => assert_eq!(content, "hmm"),
            other => panic!("unexpected event: {other:?}"),
        }
        match &events[3].event {
            Event::ModelDelta { content } => assert_eq!(content, "answer"),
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
    async fn dynamic_system_prompt_provider_is_evaluated_per_run() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let calls = Arc::new(AtomicUsize::new(0));
        let provider_calls = Arc::clone(&calls);
        let runner = Arc::new(
            Runner::new(
                Arc::new(FakeModel::new(vec![
                    CompletionResponse::text("ok"),
                    CompletionResponse::text("ok"),
                ])),
                ToolRegistry::new(),
                event_log.clone(),
                Arc::new(MemoryCheckpointStore::default()),
                Config {
                    max_steps: 4,
                    workspace_root: dir.path().to_path_buf(),
                },
            )
            .with_system_prompt("stale static prompt".to_string())
            .with_system_prompt_provider(Arc::new(move || {
                let provider_calls = Arc::clone(&provider_calls);
                Box::pin(async move {
                    let nth = provider_calls.fetch_add(1, Ordering::SeqCst);
                    format!("dynamic prompt #{nth}")
                })
            })),
        );

        let first = runner.run("first").await.unwrap();
        let second = runner.run("second").await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let system_of = |run_id: &RunId| {
            let event_log = Arc::clone(&event_log);
            let run_id = run_id.clone();
            async move {
                event_log
                    .read_all(&run_id)
                    .await
                    .unwrap()
                    .into_iter()
                    .find_map(|record| match record.event {
                        Event::ModelRequest { messages } => {
                            messages.first().map(|message| message.content.clone())
                        }
                        _ => None,
                    })
                    .expect("a model request must be recorded")
            }
        };
        let first_system = system_of(&first.run_id).await;
        let second_system = system_of(&second.run_id).await;
        assert!(first_system.contains(BASE_SYSTEM_PROMPT), "{first_system}");
        assert!(first_system.contains("dynamic prompt #0"), "{first_system}");
        assert!(
            !first_system.contains("stale static prompt"),
            "{first_system}"
        );
        assert!(
            second_system.contains("dynamic prompt #1"),
            "{second_system}"
        );
        assert!(
            !second_system.contains("dynamic prompt #0"),
            "{second_system}"
        );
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

    // --- Concurrency & sandbox escalation --------------------------------

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use zf_approval::{ApprovalBroker, Approver, Decision, GrantStore};
    use zf_tools::Tool;

    /// A tool that sleeps for `delay`, records peak concurrency, and echoes a
    /// tag derived from its args so results can be matched to calls.
    struct SlowTool {
        name: &'static str,
        delay: Duration,
        read_only: bool,
        live: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Tool for SlowTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "slow test tool"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn is_read_only(&self) -> bool {
            self.read_only
        }
        async fn call(&self, args: serde_json::Value) -> Result<String> {
            let now = self.live.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            let _ = self.live.fetch_sub(1, Ordering::SeqCst);
            let tag = args.get("tag").and_then(|v| v.as_str()).unwrap_or("?");
            Ok(format!("{}-{tag}", self.name))
        }
    }

    fn read_call(id: &str, tool: &str, tag: &str) -> ToolCall {
        ToolCall {
            call_id: id.into(),
            name: tool.into(),
            args: serde_json::json!({ "tag": tag }),
        }
    }

    fn one_turn_model(calls: Vec<ToolCall>) -> FakeModel {
        FakeModel::new(vec![
            CompletionResponse::with_tool_calls("", calls),
            CompletionResponse::text("done"),
        ])
    }

    async fn tool_results(event_log: &JsonlEventLog, run: &RunId) -> Vec<(String, String)> {
        event_log
            .read_all(run)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|record| match record.event {
                Event::ToolResult {
                    call_id, output, ..
                } => Some((call_id, output)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn read_only_calls_run_concurrently_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(SlowTool {
            name: "peek",
            delay: Duration::from_millis(100),
            read_only: true,
            live: live.clone(),
            peak: peak.clone(),
        }));

        let calls = vec![
            read_call("c1", "peek", "a"),
            read_call("c2", "peek", "b"),
            read_call("c3", "peek", "c"),
            read_call("c4", "peek", "d"),
        ];
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(one_turn_model(calls)),
            tools,
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        )
        .with_max_tool_concurrency(4);

        let started = Instant::now();
        let outcome = runner.run("go").await.unwrap();
        let elapsed = started.elapsed();
        assert_eq!(outcome.content, "done");

        assert!(
            elapsed < Duration::from_millis(250),
            "4x100ms read-only calls should overlap, took {elapsed:?}"
        );
        assert_eq!(
            peak.load(Ordering::SeqCst),
            4,
            "all four read-only calls should be in flight at once"
        );

        let results = tool_results(&event_log, &outcome.run_id).await;
        let ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["c1", "c2", "c3", "c4"], "results keep call order");
        assert_eq!(results[0].1, "peek-a");
        assert_eq!(results[3].1, "peek-d");
    }

    #[tokio::test]
    async fn mutating_call_is_a_serial_barrier_between_batches() {
        let dir = tempfile::tempdir().unwrap();
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolRegistry::new();
        // Two read-only tools share a counter with the mutating one so we can
        // prove no read-only call overlaps the write.
        tools.register(Arc::new(SlowTool {
            name: "peek",
            delay: Duration::from_millis(50),
            read_only: true,
            live: live.clone(),
            peak: peak.clone(),
        }));
        tools.register(Arc::new(SlowTool {
            name: "poke",
            delay: Duration::from_millis(50),
            read_only: false,
            live: live.clone(),
            peak: peak.clone(),
        }));

        let calls = vec![
            read_call("c1", "peek", "a"),
            read_call("c2", "peek", "b"),
            read_call("c3", "poke", "w"),
            read_call("c4", "peek", "c"),
            read_call("c5", "peek", "d"),
        ];
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(one_turn_model(calls)),
            tools,
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        )
        .with_max_tool_concurrency(8);

        let outcome = runner.run("go").await.unwrap();
        assert_eq!(outcome.content, "done");
        // Only the two read-only neighbours of a batch ever peak at once; the
        // write never overlaps a read, so peak stays at 2.
        assert_eq!(
            peak.load(Ordering::SeqCst),
            2,
            "the mutating call must not overlap any read-only call"
        );

        let ids: Vec<String> = tool_results(&event_log, &outcome.run_id)
            .await
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec!["c1", "c2", "c3", "c4", "c5"]);
    }

    /// A `shell`-named tool whose first (sandboxed) call always fails with a
    /// sandbox denial, and an unsandboxed sibling that succeeds.
    struct DeniedShell;
    struct GoodShell;

    #[async_trait::async_trait]
    impl Tool for DeniedShell {
        fn name(&self) -> &str {
            "shell"
        }
        fn description(&self) -> &str {
            "denied shell"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        async fn call(&self, _args: serde_json::Value) -> Result<String> {
            Err(ZfError::Tool(
                "exit 1: sandbox-exec: Operation not permitted".into(),
            ))
        }
    }

    #[async_trait::async_trait]
    impl Tool for GoodShell {
        fn name(&self) -> &str {
            "shell"
        }
        fn description(&self) -> &str {
            "good shell"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        async fn call(&self, _args: serde_json::Value) -> Result<String> {
            Ok("escalated ok".into())
        }
    }

    fn escalation_gates(
        escalate: bool,
        broker: Arc<ApprovalBroker>,
        grants: Arc<GrantStore>,
        timeout: Duration,
    ) -> Gates {
        Gates {
            approval: Some(broker),
            grants: Some(grants),
            approval_timeout: timeout,
            escalate_on_denial: escalate,
            escalation_tool: Some(Arc::new(GoodShell)),
            ..Gates::default()
        }
    }

    fn shell_call() -> ToolCall {
        ToolCall {
            call_id: "call-1".into(),
            name: "shell".into(),
            args: serde_json::json!({ "command": "echo hi" }),
        }
    }

    async fn run_one_shell(
        gates: Gates,
        dir: &std::path::Path,
    ) -> (String, bool, RunId, Arc<JsonlEventLog>) {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(DeniedShell));
        let model = FakeModel::new(vec![
            CompletionResponse::with_tool_calls("", vec![shell_call()]),
            CompletionResponse::text("done"),
        ]);
        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let runner = Runner::new(
            Arc::new(model),
            tools,
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        )
        .with_gates(gates);
        let outcome = runner.run("go").await.unwrap();
        let events = event_log.read_all(&outcome.run_id).await.unwrap();
        let (output, is_error) = events
            .into_iter()
            .find_map(|record| match record.event {
                Event::ToolResult {
                    output, is_error, ..
                } => Some((output, is_error)),
                _ => None,
            })
            .expect("a tool result is recorded");
        (output, is_error, outcome.run_id, event_log)
    }

    #[tokio::test]
    async fn denial_without_escalation_is_a_plain_error() {
        let dir = tempfile::tempdir().unwrap();
        let (output, is_error, _, _) = run_one_shell(Gates::default(), dir.path()).await;
        assert!(is_error);
        assert!(output.contains("Operation not permitted"), "{output}");
    }

    #[tokio::test]
    async fn approval_lets_a_denied_command_retry_unsandboxed() {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(ApprovalBroker::new());
        let approver = {
            let broker = broker.clone();
            tokio::spawn(async move {
                // Resolve whatever is pending once the runner submits it.
                loop {
                    let pending = broker.pending();
                    if let Some(request) = pending.into_iter().next() {
                        broker
                            .resolve(&request.id, Decision::Approved, Approver::User)
                            .unwrap();
                        return request;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        };

        let gates = escalation_gates(
            true,
            broker,
            Arc::new(GrantStore::new()),
            Duration::from_secs(2),
        );
        let (output, is_error, _, _) = run_one_shell(gates, dir.path()).await;
        let request = approver.await.unwrap();

        assert!(!is_error, "approved escalation should succeed: {output}");
        assert_eq!(output, "escalated ok");
        assert!(matches!(
            request.kind,
            ApprovalKind::SandboxEscalation { ref backend, .. } if backend == "seatbelt"
        ));
    }

    #[tokio::test]
    async fn denied_escalation_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(ApprovalBroker::new());
        let approver = {
            let broker = broker.clone();
            tokio::spawn(async move {
                loop {
                    if let Some(request) = broker.pending().into_iter().next() {
                        broker
                            .resolve(
                                &request.id,
                                Decision::Denied {
                                    reason: "no".into(),
                                },
                                Approver::User,
                            )
                            .unwrap();
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        };

        let gates = escalation_gates(
            true,
            broker,
            Arc::new(GrantStore::new()),
            Duration::from_secs(2),
        );
        let (output, is_error, _, _) = run_one_shell(gates, dir.path()).await;
        approver.await.unwrap();
        assert!(is_error, "a denied escalation keeps the original error");
        assert!(output.contains("Operation not permitted"), "{output}");
    }

    #[tokio::test]
    async fn escalation_timeout_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(ApprovalBroker::new());
        let gates = escalation_gates(
            true,
            broker,
            Arc::new(GrantStore::new()),
            Duration::from_millis(50),
        );
        let (output, is_error, _, _) = run_one_shell(gates, dir.path()).await;
        assert!(is_error, "an unanswered escalation must fail closed");
        assert!(output.contains("Operation not permitted"), "{output}");
    }

    // --- RunBudget enforcement -------------------------------------------

    fn budgeted_runner(
        dir: &std::path::Path,
        model: FakeModel,
        tools: ToolRegistry,
        budget: RunBudget,
    ) -> Runner {
        Runner::new(
            Arc::new(model),
            tools,
            Arc::new(JsonlEventLog::new(dir.join("sessions"))),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 8,
                workspace_root: dir.to_path_buf(),
            },
        )
        .with_budget(budget)
    }

    fn echo_tool_registry() -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(EchoTool));
        tools
    }

    struct EchoTool;

    #[async_trait::async_trait]
    impl Tool for EchoTool {
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self) -> &str {
            "echo test tool"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        async fn call(&self, args: serde_json::Value) -> Result<String> {
            Ok(args.to_string())
        }
    }

    #[tokio::test]
    async fn budget_stops_a_run_that_exceeds_max_tool_calls() {
        let dir = tempfile::tempdir().unwrap();
        let calls = vec![
            ToolCall {
                call_id: "c1".into(),
                name: "echo".into(),
                args: serde_json::json!({ "n": 1 }),
            },
            ToolCall {
                call_id: "c2".into(),
                name: "echo".into(),
                args: serde_json::json!({ "n": 2 }),
            },
            ToolCall {
                call_id: "c3".into(),
                name: "echo".into(),
                args: serde_json::json!({ "n": 3 }),
            },
        ];
        let model = FakeModel::new(vec![
            CompletionResponse::with_tool_calls("", calls),
            CompletionResponse::text("must never be reached"),
        ]);
        let budget = RunBudget {
            max_tool_calls: Some(2),
            ..RunBudget::default()
        };
        let runner = budgeted_runner(dir.path(), model, echo_tool_registry(), budget);

        let error = runner
            .run("go")
            .await
            .expect_err("budget must abort the run");
        assert!(matches!(error, ZfError::Runtime(_)), "{error}");
        assert!(error.to_string().contains("budget exceeded"), "{error}");
    }

    #[tokio::test]
    async fn budget_stops_a_run_that_exceeds_max_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::new(vec![
            CompletionResponse::text("first step").with_usage(TokenUsage::new(60, 15, 0)),
            CompletionResponse::text("must never be reached"),
        ]);
        let budget = RunBudget {
            max_tokens: Some(50),
            ..RunBudget::default()
        };
        let runner = budgeted_runner(dir.path(), model, ToolRegistry::new(), budget);

        let error = runner
            .run("go")
            .await
            .expect_err("budget must abort the run");
        assert!(matches!(error, ZfError::Runtime(_)), "{error}");
        assert!(error.to_string().contains("budget exceeded"), "{error}");

        // The durable trace records the abort as a RunFailed event.
        let runs_dir = dir.path().join("sessions");
        let run_dir = std::fs::read_dir(&runs_dir)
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
                .contains("\"type\":\"run_failed\""),
            "{text}"
        );
    }

    #[tokio::test]
    async fn within_budget_runs_complete_normally() {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::new(vec![
            CompletionResponse::with_tool_calls(
                "",
                vec![ToolCall {
                    call_id: "c1".into(),
                    name: "echo".into(),
                    args: serde_json::json!({ "n": 1 }),
                }],
            )
            .with_usage(TokenUsage::new(20, 10, 0)),
            CompletionResponse::text("final"),
        ]);
        let budget = RunBudget {
            max_tokens: Some(100),
            max_tool_calls: Some(5),
            ..RunBudget::default()
        };
        let runner = budgeted_runner(dir.path(), model, echo_tool_registry(), budget);
        let outcome = runner.run("go").await.unwrap();
        assert_eq!(outcome.content, "final");
    }

    #[tokio::test]
    async fn run_with_budget_enforces_a_per_run_cap_without_touching_other_runs() {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::new(vec![
            CompletionResponse::text("capped").with_usage(TokenUsage::new(60, 15, 0)),
            CompletionResponse::text("uncapped").with_usage(TokenUsage::new(60, 15, 0)),
        ]);
        // Runner-wide budget is unlimited; only the per-run override caps it.
        let runner = budgeted_runner(dir.path(), model, ToolRegistry::new(), RunBudget::default());

        let capped = RunBudget {
            max_tokens: Some(50),
            ..RunBudget::default()
        };
        let error = runner
            .run_with_budget(RunId::new(), "go", capped)
            .await
            .expect_err("per-run budget must abort the run");
        assert!(matches!(error, ZfError::Runtime(_)), "{error}");
        assert!(error.to_string().contains("budget exceeded"), "{error}");

        let outcome = runner.run("go").await.unwrap();
        assert_eq!(outcome.content, "uncapped");
    }

    /// A model client that records every `CompletionRequest` it receives and
    /// replies from a scripted list, so tests can assert on request metadata
    /// and on the message payload across turns.
    struct RecordingModel {
        requests: Arc<Mutex<Vec<CompletionRequest>>>,
        scripted: Mutex<std::collections::VecDeque<CompletionResponse>>,
    }

    impl RecordingModel {
        fn new(
            requests: Arc<Mutex<Vec<CompletionRequest>>>,
            responses: Vec<CompletionResponse>,
        ) -> Self {
            Self {
                requests,
                scripted: Mutex::new(responses.into()),
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelClient for RecordingModel {
        async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
            self.requests.lock().unwrap().push(request);
            self.scripted
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| ZfError::Model("recording model script exhausted".into()))
        }
    }

    #[tokio::test]
    async fn runner_forwards_layered_prompt_cache_metadata_to_model() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let model = Arc::new(RecordingModel::new(
            Arc::clone(&requests),
            vec![CompletionResponse::text("ok")],
        ));
        let runner = Runner::new(
            model,
            ToolRegistry::new(),
            Arc::new(JsonlEventLog::new(dir.path().join("sessions"))),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        )
        .with_layered_system_prompt_provider(Arc::new(|| {
            Box::pin(async {
                PromptAssembly {
                    prompt: "You are a cached agent.".to_string(),
                    static_prefix_bytes: 23,
                    prefix_hash: "deadbeefcafef00d".to_string(),
                }
            })
        }));

        runner.run("hello").await.unwrap();

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 1, "one model call expected");
        assert_eq!(recorded[0].cache_prefix_bytes, Some(23));
        assert_eq!(
            recorded[0].prompt_cache_key.as_deref(),
            Some("deadbeefcafef00d")
        );
        // The layered prompt becomes the run's system message.
        assert_eq!(recorded[0].messages[0].role, Role::System);
        assert_eq!(recorded[0].messages[0].content, "You are a cached agent.");
    }

    /// A tool that returns a very large payload, so auto-compaction has
    /// something to prune once its output enters the conversation.
    struct BulkyTool;

    #[async_trait::async_trait]
    impl Tool for BulkyTool {
        fn name(&self) -> &str {
            "bulky"
        }
        fn description(&self) -> &str {
            "returns a large payload"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        async fn call(&self, _args: serde_json::Value) -> Result<String> {
            Ok("B".repeat(4000))
        }
    }

    #[tokio::test]
    async fn runner_auto_compacts_when_threshold_crossed() {
        use zf_compaction::CompactionStrategyKind;
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let model = Arc::new(RecordingModel::new(
            Arc::clone(&requests),
            vec![
                CompletionResponse::with_tool_calls(
                    "",
                    vec![ToolCall {
                        call_id: "c1".into(),
                        name: "bulky".into(),
                        args: serde_json::json!({}),
                    }],
                ),
                CompletionResponse::text("done"),
            ],
        ));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(BulkyTool));

        // A tiny window with a strict threshold ensures the ~1000-token bulky
        // tool output crosses the trigger and compaction fires before the next
        // model call. The full-overview strategy collapses the history to the
        // system message, a structured overview and the latest user turn, so
        // the bulky payload is guaranteed to shrink regardless of turn layout.
        let provider: AutoCompactionProvider = Arc::new(|| {
            (
                AutoCompactionConfig {
                    enabled: true,
                    trigger_ratio: 0.5,
                    target_ratio: 0.2,
                    strategy: CompactionStrategyKind::FullOverviewSummary,
                    keep_recent_turns: 1,
                    max_tool_output_chars: 100,
                    ..AutoCompactionConfig::default()
                },
                1000,
            )
        });
        let runner = Runner::new(
            model,
            tools,
            Arc::new(JsonlEventLog::new(dir.path().join("sessions"))),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        )
        .with_auto_compaction_provider(provider);

        let outcome = runner.run("run the bulky tool").await.unwrap();
        assert_eq!(outcome.content, "done");

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2, "tool turn + completion");

        // The bulky tool result (4000 chars) is present in the second request
        // only if compaction did not fire; after compaction the history is
        // collapsed and the full payload is gone.
        let has_full_bulky = |req: &CompletionRequest| {
            req.messages
                .iter()
                .any(|m| m.role == Role::Tool && m.content.len() >= 4000)
        };
        assert!(
            !has_full_bulky(&recorded[1]),
            "auto-compaction must shrink the bulky tool output before the next turn"
        );
        let second_payload: usize = recorded[1].messages.iter().map(|m| m.content.len()).sum();
        assert!(
            second_payload < 3000,
            "compacted payload should be far smaller than the 4000-char tool output ({second_payload})"
        );
    }

    #[tokio::test]
    async fn runner_preserves_session_memory_across_compaction() {
        use zf_compaction::CompactionStrategyKind;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/auth.rs"),
            "pub fn verify_token(token: &str) -> bool {\n    !token.is_empty()\n}\n".repeat(120),
        )
        .unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));

        // A static, multi-line system prompt so the test can prove the
        // byte-stable prefix (the whole leading system message) survives the
        // compaction boundary untouched.
        let static_system = "You are a careful coding agent. Keep the cached prefix byte-stable.";
        let model = Arc::new(RecordingModel::new(
            Arc::clone(&requests),
            vec![
                CompletionResponse::with_tool_calls(
                    "",
                    vec![ToolCall {
                        call_id: "read-1".into(),
                        name: "read_file".into(),
                        args: serde_json::json!({ "path": "src/auth.rs" }),
                    }],
                ),
                CompletionResponse::text("done"),
            ],
        ));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ReadFileTool::new(dir.path()).unwrap()));

        // Tiny window + strict threshold so the compaction fires right after
        // the tool turn, before the second model call.
        let provider: AutoCompactionProvider = Arc::new(|| {
            (
                AutoCompactionConfig {
                    enabled: true,
                    trigger_ratio: 0.3,
                    target_ratio: 0.2,
                    strategy: CompactionStrategyKind::FullOverviewSummary,
                    keep_recent_turns: 1,
                    max_tool_output_chars: 100,
                    ..AutoCompactionConfig::default()
                },
                1000,
            )
        });
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            model,
            tools,
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        )
        .with_system_prompt(static_system.to_string())
        .with_auto_compaction_provider(provider);

        let outcome = runner.run("Fix the auth bug in src/auth.rs").await.unwrap();
        assert_eq!(outcome.content, "done");

        // 1. session-memory.json was written under the run directory and
        //    carries both the goal and the inspected file path.
        let memory_path = event_log
            .sessions_root()
            .join(&outcome.run_id.0)
            .join("session-memory.json");
        let raw = std::fs::read_to_string(&memory_path).unwrap();
        assert!(raw.contains("src/auth.rs"), "{raw}");
        assert!(raw.contains("Fix the auth bug in src/auth.rs"), "{raw}");
        let persisted: zf_memory::SessionMemory =
            serde_json::from_str(&raw).expect("session-memory.json parses");
        assert_eq!(persisted.goal, "Fix the auth bug in src/auth.rs");
        assert!(persisted.active_files.contains(&"src/auth.rs".to_string()));

        // 2. The compacted message list sent to the model on the next turn
        //    carries the session memory block.
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2, "tool turn + completion");
        let second = &recorded[1];
        assert!(
            second
                .messages
                .iter()
                .any(|m| m.role == Role::User && m.content.contains(SESSION_MEMORY_HEADER)),
            "session memory block must be injected after compaction"
        );
        assert!(
            second
                .messages
                .iter()
                .any(|m| m.role == Role::User && m.content.contains("src/auth.rs")),
            "session memory block must retain the active file path"
        );

        // 3. The static system prompt prefix is unchanged: the leading system
        //    message is byte-identical to the run's original, and the session
        //    memory block sits after it rather than mutating it.
        assert_eq!(second.messages[0].role, Role::System);
        let expected_system = format!("{BASE_SYSTEM_PROMPT}\n\n{static_system}");
        assert_eq!(second.messages[0].content, expected_system);
        assert_eq!(recorded[0].messages[0].content, expected_system);
    }
}
