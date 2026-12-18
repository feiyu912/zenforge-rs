use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use zf_approval::{ApprovalBroker, Approver, Decision as ApprovalDecision};
use zf_core::{Config, Event, RunId, ToolCall};
use zf_mcp::bridge::register_mcp_tools;
use zf_mcp::client::McpClient;
use zf_mcp::transport::StdioTransport;
use zf_model::{AnthropicClient, CompletionResponse, FakeModel, ModelClient, OpenAiClient};
use zf_policy::{Policy, RuleSet};
use zf_runtime::{Gates, RunOutcome, Runner};
use zf_store::{EventLog, JsonlEventLog, SqliteStore};
use zf_subagent::{SubagentOrchestrator, SubagentSpec, TaskTool};
use zf_tools::ToolRegistry;
use zf_workflow::{StepStatus, WorkflowDef, WorkflowEngine, WorkflowOutcome, WorkflowStatus};

#[derive(Parser)]
#[command(
    name = "zenforge-rs",
    version,
    about = "Rust agent runtime (learning port)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

/// Model backend a `run` selects. `fake` replays a fixed two-turn script and
/// needs no network; the real providers build themselves from their
/// environment variables.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ProviderName {
    Fake,
    Openai,
    Anthropic,
}

#[derive(Subcommand)]
enum Commands {
    /// Run one prompt against a model provider
    Run {
        /// Prompt text
        prompt: String,
        /// Data directory (sessions live under <data-dir>/sessions)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps
        #[arg(long, default_value_t = zf_core::config::DEFAULT_MAX_STEPS)]
        max_steps: u32,
        /// Model provider to call (real providers read their *_API_KEY and
        /// *_MODEL environment variables)
        #[arg(long, value_enum, default_value_t = ProviderName::Fake)]
        provider: ProviderName,
        /// Policy rule file consulted before every tool call
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Approve every approval request automatically
        #[arg(long)]
        approve_auto: bool,
        /// Run shell commands without a sandbox backend (debugging only)
        #[arg(long)]
        no_sandbox: bool,
        /// Skills directory; the rendered SKILL.md block joins the system
        /// message of this run
        #[arg(long)]
        skills: Option<PathBuf>,
        /// Drive every model call through the streamed path, recording one
        /// `model_delta` event per chunk
        #[arg(long)]
        streaming: bool,
        /// Register the `task` tool so the model can delegate to a helper
        /// subagent that sees the builtin tools
        #[arg(long)]
        subagents: bool,
        /// MCP stdio server to bridge, given as the server's command after
        /// `--mcp`; repeat the flag to bridge several servers
        #[arg(long, action = clap::ArgAction::Append, num_args = 1..)]
        mcp: Vec<String>,
    },
    /// Resume a run from its persisted SQLite checkpoint
    Resume {
        /// Run id to continue
        run_id: String,
        /// Data directory (events under <data-dir>/sessions, checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps
        #[arg(long, default_value_t = zf_core::config::DEFAULT_MAX_STEPS)]
        max_steps: u32,
        /// Model provider to call (fake replays a scripted continuation)
        #[arg(long, value_enum, default_value_t = ProviderName::Fake)]
        provider: ProviderName,
        /// Policy rule file consulted before every tool call
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Approve every approval request automatically
        #[arg(long)]
        approve_auto: bool,
        /// Run shell commands without a sandbox backend (debugging only)
        #[arg(long)]
        no_sandbox: bool,
        // `resume` and `fork` accept `--skills`/`--streaming` only. Subagent
        // and MCP wiring belongs to runs the CLI starts, and a continued
        // conversation keeps its checkpointed system message anyway, so the
        // skills block only reaches runs that resume or fork still has to drive.
        /// Skills directory; the rendered SKILL.md block joins the system
        /// message of any step this command still drives
        #[arg(long)]
        skills: Option<PathBuf>,
        /// Drive every model call through the streamed path, recording one
        /// `model_delta` event per chunk
        #[arg(long)]
        streaming: bool,
    },
    /// Fork a new run from another run's checkpointed messages
    Fork {
        /// Parent run id to fork from
        parent_run_id: String,
        /// Data directory (events under <data-dir>/sessions, checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps
        #[arg(long, default_value_t = zf_core::config::DEFAULT_MAX_STEPS)]
        max_steps: u32,
        /// Model provider to call (fake replays a scripted continuation)
        #[arg(long, value_enum, default_value_t = ProviderName::Fake)]
        provider: ProviderName,
        /// Policy rule file consulted before every tool call
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Approve every approval request automatically
        #[arg(long)]
        approve_auto: bool,
        /// Run shell commands without a sandbox backend (debugging only)
        #[arg(long)]
        no_sandbox: bool,
        // `fork` takes `--skills`/`--streaming` only; see the note on `resume`.
        /// Skills directory; the rendered SKILL.md block joins the system
        /// message of any step this command still drives
        #[arg(long)]
        skills: Option<PathBuf>,
        /// Drive every model call through the streamed path, recording one
        /// `model_delta` event per chunk
        #[arg(long)]
        streaming: bool,
    },
    /// Print a run's event log
    Replay {
        /// Run id (directory name under sessions/)
        run_id: String,
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
    },
    /// List the builtin tools a run registers
    Tools,
    /// Evaluate a shell command line against a policy rule file
    PolicyCheck {
        /// Policy rule file (JSON)
        #[arg(long)]
        policy: PathBuf,
        /// Command line to evaluate; the words are joined with spaces
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// Run a workflow definition on the builtin tools
    Workflow {
        /// Path to the workflow definition (JSON)
        definition: PathBuf,
    },
    /// List the tools an MCP stdio server exposes
    McpTools {
        /// Command that starts the MCP server, after `--`
        #[arg(last = true, required = true, num_args = 1..)]
        server: Vec<String>,
    },
    /// List or expand the custom slash commands a workspace and user define
    #[command(name = "commands")]
    Cmd {
        /// Command name to expand, e.g. `review` or `git:commit`; omitting it
        /// lists every discovered command
        name: Option<String>,
        /// Arguments substituted for `$ARGUMENTS` when expanding
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
        /// Workspace whose `.zenforge/commands` catalog is loaded
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
    },
    /// Start an interactive streaming session (TUI/REPL)
    Chat {
        /// Data directory (sessions under <data-dir>/sessions, checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps per turn
        #[arg(long, default_value_t = zf_core::config::DEFAULT_MAX_STEPS)]
        max_steps: u32,
        /// Model provider to call (fake replays a scripted conversation)
        #[arg(long, value_enum, default_value_t = ProviderName::Fake)]
        provider: ProviderName,
        /// Policy rule file consulted before every tool call
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Ask the session to approve every request inline (off = fail closed)
        #[arg(long, default_value_t = true)]
        approve_inline: bool,
        /// Run shell commands without a sandbox backend (debugging only)
        #[arg(long)]
        no_sandbox: bool,
        /// Skills directory joined into each turn's system message
        #[arg(long)]
        skills: Option<PathBuf>,
    },
    /// Run a structured zf-review over the workspace's uncommitted changes
    Review {
        /// Task the review judges the changes against
        #[arg(default_value = "Review the uncommitted workspace changes.")]
        task: String,
        /// Workspace to diff and review
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        /// Model provider that produces the verdict (fake replays a scripted
        /// review)
        #[arg(long, value_enum, default_value_t = ProviderName::Fake)]
        provider: ProviderName,
    },
    /// Read and search durable memories
    Memory {
        /// Scope to read from (`user` or `project`)
        #[arg(long, default_value = "user")]
        scope: String,
        /// Project name for project-scoped memories
        #[arg(long, default_value = "")]
        project: String,
        /// Case-insensitive substring to search for; omitting it lists all
        #[arg(long)]
        query: Option<String>,
        /// Memory directory (holds raw_memories.md)
        #[arg(long, default_value = ".zenforge-memory")]
        dir: PathBuf,
    },
    /// List a run's SQLite checkpoint history
    Checkpoints {
        /// Run id whose checkpoint_history is listed
        run_id: String,
        /// Data directory (checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
    },
    /// Rewind a run to a historical checkpoint and continue it as a new run
    Rewind {
        /// Source run id whose history holds the target state
        run_id: String,
        /// Checkpoint sequence to restore
        #[arg(long)]
        seq: u64,
        /// Data directory (checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps for the continuation
        #[arg(long, default_value_t = zf_core::config::DEFAULT_MAX_STEPS)]
        max_steps: u32,
        /// Model provider for the continuation (fake replays a scripted close)
        #[arg(long, value_enum, default_value_t = ProviderName::Fake)]
        provider: ProviderName,
        /// Policy rule file consulted before every tool call
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Approve every approval request automatically
        #[arg(long)]
        approve_auto: bool,
        /// Run shell commands without a sandbox backend (debugging only)
        #[arg(long)]
        no_sandbox: bool,
    },
    /// Serve the Agent Client Protocol (newline-delimited JSON-RPC 2.0) on
    /// stdio so an editor client can drive zenforge-rs as an ACP agent
    Acp {
        /// Data directory (sessions under <data-dir>/sessions, checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps per prompt
        #[arg(long, default_value_t = zf_core::config::DEFAULT_MAX_STEPS)]
        max_steps: u32,
        /// Model provider to call (real providers read their *_API_KEY and
        /// *_MODEL environment variables)
        #[arg(long, value_enum, default_value_t = ProviderName::Fake)]
        provider: ProviderName,
        /// Policy rule file consulted before every tool call
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Approve every approval request automatically
        #[arg(long)]
        approve_auto: bool,
        /// Run shell commands without a sandbox backend (debugging only)
        #[arg(long)]
        no_sandbox: bool,
        /// Skills directory; the rendered SKILL.md block joins the system
        /// message of each prompt this server drives
        #[arg(long)]
        skills: Option<PathBuf>,
        /// Drive every model call through the streamed path, recording one
        /// `model_delta` event per chunk
        #[arg(long)]
        streaming: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let matches = Cli::command().get_matches();
    let mcp_servers = mcp_occurrences(&matches);
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());

    match cli.command {
        Commands::Run {
            prompt,
            data_dir,
            max_steps,
            provider,
            policy,
            approve_auto,
            no_sandbox,
            skills,
            streaming,
            subagents,
            // The flattened values are meaningless on their own; the command
            // groups come from `mcp_occurrences` above.
            mcp: _,
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_model(provider)?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let context = build_context(&data_dir, &workspace, max_steps)?;
            let tools = build_run_registry(
                &workspace,
                !no_sandbox,
                subagents,
                &context,
                model.clone(),
                &mcp_servers,
            )
            .await?;
            let (runner, event_log) =
                assemble_runner(model, tools, context, gates, skills.as_deref(), streaming)?;

            let outcome = runner.run(&prompt).await?;
            print_outcome(&outcome, &event_log).await?;
        }
        Commands::Resume {
            run_id,
            data_dir,
            max_steps,
            provider,
            policy,
            approve_auto,
            no_sandbox,
            skills,
            streaming,
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_continuation_model(provider, "resumed done")?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let context = build_context(&data_dir, &workspace, max_steps)?;
            let tools = builtin_registry_at(&workspace, !no_sandbox)?;
            let (runner, event_log) =
                assemble_runner(model, tools, context, gates, skills.as_deref(), streaming)?;

            let outcome = runner.resume(&RunId(run_id)).await?;
            print_outcome(&outcome, &event_log).await?;
        }
        Commands::Fork {
            parent_run_id,
            data_dir,
            max_steps,
            provider,
            policy,
            approve_auto,
            no_sandbox,
            skills,
            streaming,
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_continuation_model(provider, "fork done")?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let context = build_context(&data_dir, &workspace, max_steps)?;
            let tools = builtin_registry_at(&workspace, !no_sandbox)?;
            let (runner, event_log) =
                assemble_runner(model, tools, context, gates, skills.as_deref(), streaming)?;

            let outcome = runner.fork(&RunId(parent_run_id)).await?;
            print_outcome(&outcome, &event_log).await?;
        }
        Commands::Replay { run_id, data_dir } => {
            let event_log = JsonlEventLog::new(data_dir.join("sessions"));
            let events = event_log.read_all(&RunId(run_id)).await?;
            for record in events {
                println!("{:>3} {}", record.seq, record.event.type_name());
            }
        }
        Commands::Chat {
            data_dir,
            max_steps,
            provider,
            policy,
            approve_inline,
            no_sandbox,
            skills,
        } => {
            let workspace = std::env::current_dir()?;
            let home = zf_cli::user_home();
            // An interactive fake session answers each prompt with a canned
            // reply so `chat` works offline; real providers build from env.
            let model = match provider {
                ProviderName::Fake => fake_model(vec![CompletionResponse::text(
                    "(fake) echo: chat is wired; set a provider for real answers",
                )]),
                real => build_model(real)?,
            };
            // The session's approval broker is the one the gates consult, so a
            // pending request surfaces inline and is answered there.
            let broker = approve_inline.then(|| Arc::new(ApprovalBroker::new()));
            let mut gates = Gates::default();
            if let Some(path) = policy.as_deref() {
                let rules = RuleSet::from_file(path)
                    .await
                    .with_context(|| format!("load policy rules from {}", path.display()))?;
                gates.policy = Some(Arc::new(Policy::new(rules)));
            }
            gates.approval = broker.clone();
            let gates = Some(gates);
            let context = build_context(&data_dir, &workspace, max_steps)?;
            // Built twice: the runner owns one registry and the session keeps
            // its own for `/tools`, so no shared mutable registry is needed.
            let runner_tools =
                build_run_registry(&workspace, !no_sandbox, false, &context, model.clone(), &[])
                    .await?;
            let session_tools = build_run_registry(
                &workspace,
                !no_sandbox,
                false,
                &build_context(&data_dir, &workspace, max_steps)?,
                model.clone(),
                &[],
            )
            .await?;
            let (runner, _event_log) =
                assemble_runner(model, runner_tools, context, gates, skills.as_deref(), true)?;
            let stdout = tokio::io::stdout();
            zf_cli::chat::run_stdio(
                Arc::new(runner),
                broker,
                session_tools,
                zf_cli::chat::ChatOptions::new(&data_dir),
                &workspace,
                home.as_deref(),
                stdout,
            )
            .await?;
        }
        Commands::Tools => {
            let registry = builtin_registry(true)?;
            for name in registry.names() {
                let tool = registry.get(name).expect("names come from the registry");
                println!("{name}: {}", tool.description());
            }
        }
        Commands::PolicyCheck { policy, command } => {
            let rules = RuleSet::from_file(&policy)
                .await
                .with_context(|| format!("load policy rules from {}", policy.display()))?;
            let policy = Policy::new(rules);
            let evaluation = policy.evaluate_command_str(&command.join(" "));
            println!("{}", serde_json::to_string_pretty(&evaluation)?);
        }
        Commands::Workflow { definition } => {
            let text = tokio::fs::read_to_string(&definition)
                .await
                .with_context(|| format!("read workflow definition {}", definition.display()))?;
            let definition = WorkflowDef::from_json_str(&text)?;
            let engine = WorkflowEngine::new(Arc::new(builtin_registry(true)?));
            let outcome = engine.run(&definition).await?;
            print_workflow(&outcome);
        }
        Commands::McpTools { server } => {
            let (program, rest) = server
                .split_first()
                .expect("clap requires at least one word after `--`");
            let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
            let transport = StdioTransport::spawn(program, &rest)?;
            let client = McpClient::connect(transport).await?;
            for tool in client.list_tools().await? {
                println!("{}: {}", tool.name, tool.description.unwrap_or_default());
            }
        }
        Commands::Cmd {
            name,
            args,
            workspace,
        } => {
            let workspace = workspace.canonicalize()?;
            let home = zf_cli::user_home();
            match name {
                None => {
                    let listing = zf_cli::list_commands(&workspace, home.as_deref())?;
                    if listing.is_empty() {
                        println!("no custom commands under {}", workspace.display());
                    } else {
                        println!("{listing}");
                    }
                }
                Some(name) => {
                    let expanded = zf_cli::expand_command(
                        &workspace,
                        home.as_deref(),
                        &name,
                        &zf_cli::join_args(&args),
                    )?;
                    println!("{expanded}");
                }
            }
        }
        Commands::Review {
            task,
            workspace,
            provider,
        } => {
            let workspace = workspace.canonicalize()?;
            let model = build_model(provider)?;
            let review = zf_cli::review_workspace(&workspace, model, &task).await?;
            if review.report.is_empty() {
                println!("decision: {}", review.decision.as_str());
            } else {
                println!("{}", review.report);
                println!("decision: {}", review.decision.as_str());
            }
        }
        Commands::Memory {
            scope,
            project,
            query,
            dir,
        } => {
            let scope = zf_memory::parse_scope(&scope)?;
            let store = zf_cli::memory_store(&dir);
            let entries = match &query {
                Some(query) => zf_cli::search_memories(&store, scope, &project, query).await?,
                None => zf_cli::list_memories(&store, scope, &project).await?,
            };
            if entries.is_empty() {
                println!("no memories");
            }
            for entry in entries {
                println!("[{}] {}", entry.scope, entry.text);
            }
        }
        Commands::Checkpoints { run_id, data_dir } => {
            let store = SqliteStore::open(data_dir.join("zenforge.db"))?;
            let rows = zf_cli::list_checkpoints(&store, &run_id).await?;
            if rows.is_empty() {
                println!("no checkpoints for run {run_id}");
            }
            for row in rows {
                println!("seq {} {} messages={}", row.seq, row.state, row.messages);
            }
        }
        Commands::Rewind {
            run_id,
            seq,
            data_dir,
            max_steps,
            provider,
            policy,
            approve_auto,
            no_sandbox,
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_continuation_model(provider, "rewind done")?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let context = build_context(&data_dir, &workspace, max_steps)?;
            let tools = builtin_registry_at(&workspace, !no_sandbox)?;
            // Rewind reads and writes the very store the runner resumes from,
            // so the seeded checkpoint is the one the continuation extends.
            let store = context.checkpoints.clone();
            let (runner, event_log) = assemble_runner(model, tools, context, gates, None, false)?;

            let outcome = zf_cli::rewind_run(&runner, &store, &run_id, seq).await?;
            println!("source: {run_id}@{seq}");
            print_outcome(&outcome, &event_log).await?;
        }
        Commands::Acp {
            data_dir,
            max_steps,
            provider,
            policy,
            approve_auto,
            no_sandbox,
            skills,
            streaming,
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_model(provider)?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let context = build_context(&data_dir, &workspace, max_steps)?;
            let tools = builtin_registry_at(&workspace, !no_sandbox)?;
            let (runner, _event_log) =
                assemble_runner(model, tools, context, gates, skills.as_deref(), streaming)?;
            let stdin = tokio::io::BufReader::new(tokio::io::stdin());
            let stdout = tokio::io::stdout();
            zf_cli::acp::serve(Arc::new(runner), stdin, stdout).await?;
        }
    }
    Ok(())
}

/// The builtin registry bound to the current directory.
///
/// Sandboxed by default: shell commands go through the platform backend's
/// `prepare()` (prechecks plus argv rewriting where one exists).
fn builtin_registry(sandboxed: bool) -> anyhow::Result<ToolRegistry> {
    builtin_registry_at(&std::env::current_dir()?, sandboxed)
}

/// The builtin registry bound to `workspace`.
fn builtin_registry_at(workspace: &Path, sandboxed: bool) -> anyhow::Result<ToolRegistry> {
    if sandboxed {
        ToolRegistry::with_builtins_sandboxed(workspace, zf_sandbox::default_sandbox(workspace))
            .context("register the builtin tools")
    } else {
        ToolRegistry::with_builtins(workspace).context("register the builtin tools")
    }
}

fn print_workflow(outcome: &WorkflowOutcome) {
    for step in &outcome.steps {
        match &step.status {
            StepStatus::Completed => println!("{}: completed", step.id),
            StepStatus::Failed { error } => println!("{}: failed ({error})", step.id),
            StepStatus::Skipped => println!("{}: skipped", step.id),
        }
    }
    let status = match outcome.status {
        WorkflowStatus::Completed => "completed",
        WorkflowStatus::Failed => "failed",
    };
    println!("workflow: {status}");
}

/// The scripted two-turn fake conversation: read `hello.txt`, then report.
fn fake_script() -> Vec<CompletionResponse> {
    vec![
        CompletionResponse::with_tool_calls(
            "",
            vec![ToolCall {
                call_id: "call-1".into(),
                name: "read_file".into(),
                args: serde_json::json!({ "path": "hello.txt" }),
            }],
        ),
        CompletionResponse::text("task complete"),
    ]
}

fn fake_model(script: Vec<CompletionResponse>) -> Arc<dyn ModelClient> {
    Arc::new(FakeModel::new(script))
}

/// Builds the model the provider name selects.
///
/// The real providers read their credentials from the environment and report
/// a missing key as a clear error instead of a confusing HTTP failure later.
fn build_model(provider: ProviderName) -> anyhow::Result<Arc<dyn ModelClient>> {
    match provider {
        ProviderName::Fake => Ok(fake_model(fake_script())),
        ProviderName::Openai => Ok(Arc::new(OpenAiClient::from_env().context(
            "build the openai client (set OPENAI_API_KEY, optionally OPENAI_BASE_URL/OPENAI_MODEL)",
        )?)),
        ProviderName::Anthropic => Ok(Arc::new(AnthropicClient::from_env().context(
            "build the anthropic client (set ANTHROPIC_API_KEY, optionally ANTHROPIC_BASE_URL/ANTHROPIC_MODEL)",
        )?)),
    }
}

/// Builds the model for `resume`/`fork`: `fake` replays a scripted closing
/// message for offline demos, real providers build from their environment.
fn build_continuation_model(
    provider: ProviderName,
    fake_text: &str,
) -> anyhow::Result<Arc<dyn ModelClient>> {
    match provider {
        ProviderName::Fake => Ok(fake_model(vec![CompletionResponse::text(fake_text)])),
        real => build_model(real),
    }
}

/// Builds the policy/approval gates the flags ask for.
///
/// `None` when neither flag is given, which leaves the runtime ungated apart
/// from the shell prechecks it always applies.
async fn build_gates(policy: Option<&Path>, approve_auto: bool) -> anyhow::Result<Option<Gates>> {
    if policy.is_none() && !approve_auto {
        return Ok(None);
    }

    let mut gates = Gates::default();
    if let Some(path) = policy {
        let rules = RuleSet::from_file(path)
            .await
            .with_context(|| format!("load policy rules from {}", path.display()))?;
        gates.policy = Some(Arc::new(Policy::new(rules)));
    }
    if approve_auto {
        let broker = Arc::new(ApprovalBroker::new());
        spawn_auto_approver(broker.clone());
        gates.approval = Some(broker);
    }
    Ok(Some(gates))
}

/// Resolves every pending request as approved, on behalf of the operator.
///
/// The broker has no notification hook, so the task polls; ten milliseconds
/// is invisible next to a tool call.
fn spawn_auto_approver(broker: Arc<ApprovalBroker>) {
    tokio::spawn(async move {
        loop {
            for request in broker.pending() {
                let _ = broker.resolve(
                    &request.id,
                    ApprovalDecision::Approved,
                    Approver::AutoRule("cli-auto".to_string()),
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
}

/// The stores and config one run writes to.
///
/// Built once so the parent [`Runner`] and every subagent orchestrator share
/// the same event log, checkpoints, and workspace root.
struct RunContext {
    event_log: Arc<JsonlEventLog>,
    checkpoints: Arc<SqliteStore>,
    config: Config,
}

/// Opens the JSONL event log (`<data-dir>/sessions`) and SQLite checkpoints
/// (`<data-dir>/zenforge.db`) for one run.
fn build_context(data_dir: &Path, workspace: &Path, max_steps: u32) -> anyhow::Result<RunContext> {
    Ok(RunContext {
        event_log: Arc::new(JsonlEventLog::new(data_dir.join("sessions"))),
        checkpoints: Arc::new(SqliteStore::open(data_dir.join("zenforge.db"))?),
        config: Config {
            max_steps,
            workspace_root: workspace.to_path_buf(),
        },
    })
}

/// Builds the tool registry one `run` uses: the builtins, the `todo` planner
/// tool, then the optional `task` subagent tool, then one bridge per `--mcp`
/// server.
///
/// `sandboxed` routes shell commands through the platform sandbox backend;
/// it is the default and `--no-sandbox` is the explicit escape hatch.
async fn build_run_registry(
    workspace: &Path,
    sandboxed: bool,
    subagents: bool,
    context: &RunContext,
    model: Arc<dyn ModelClient>,
    mcp_servers: &[Vec<String>],
) -> anyhow::Result<ToolRegistry> {
    let mut base = builtin_registry_at(workspace, sandboxed)?;
    // Every run gets the planner's `todo` tool bound to a fresh plan store, so
    // the model can lay out and track a structured plan through tool calls.
    base.register(Arc::new(zf_planner::TodoTool::new(
        RunId::new().0,
        Arc::new(zf_planner::MemoryManager::default()),
    )));
    let mut registry = if subagents {
        with_task_tool(base, model, context)?
    } else {
        base
    };
    register_mcp_servers(&mut registry, mcp_servers).await?;
    Ok(registry)
}

/// Rebuilds the registry with the builtin tools plus the `task` tool.
///
/// The subagents see the builtins only, and the parent keeps using the same
/// tool handles; `task` itself is registered on the parent's copy alone so a
/// subagent cannot dispatch further subagents.
///
/// The single helper spec allows every builtin, so the child run sees exactly
/// what the parent saw before `task` was added.
fn with_task_tool(
    base: ToolRegistry,
    model: Arc<dyn ModelClient>,
    context: &RunContext,
) -> anyhow::Result<ToolRegistry> {
    let allowed_tools: Vec<String> = base.names().into_iter().map(ToString::to_string).collect();

    let mut registry = ToolRegistry::new();
    for name in &allowed_tools {
        let tool = base.get(name).expect("names come from the registry");
        registry.register(tool);
    }

    let spec = SubagentSpec {
        name: "helper".to_string(),
        system_prompt: "You are a helper subagent. Finish the task with the tools you are \
                        given and answer with a short result."
            .to_string(),
        allowed_tools,
    };
    let orchestrator = Arc::new(SubagentOrchestrator::new(
        model,
        context.event_log.clone(),
        context.checkpoints.clone(),
        Arc::new(base),
        context.config.clone(),
    ));
    let task = TaskTool::new(orchestrator, vec![spec]).context("register the task tool")?;
    registry.register(task);
    Ok(registry)
}

/// The `--mcp` command groups, one per flag occurrence.
///
/// clap's derive flattens a multi-value argument into one `Vec<String>`, which
/// loses where one `--mcp` ends and the next begins. Read the occurrence
/// groups from the raw matches instead so `--mcp node a.js --mcp node b.js`
/// spawns two servers rather than one six-word command.
fn mcp_occurrences(matches: &clap::ArgMatches) -> Vec<Vec<String>> {
    matches
        .subcommand_matches("run")
        .and_then(|run| run.get_occurrences::<String>("mcp"))
        .map(|groups| groups.map(|values| values.cloned().collect()).collect())
        .unwrap_or_default()
}

/// Spawns each `--mcp` server, connects, and bridges its tools into
/// `registry` under `<label>.<tool>`.
async fn register_mcp_servers(
    registry: &mut ToolRegistry,
    servers: &[Vec<String>],
) -> anyhow::Result<()> {
    let mut used_labels = HashSet::new();
    for command in servers {
        let (program, rest) = command
            .split_first()
            .context("--mcp needs the server command after the flag")?;
        let label = server_label(program, &mut used_labels);
        let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
        let transport = StdioTransport::spawn(program, &rest)
            .with_context(|| format!("spawn mcp server `{program}`"))?;
        let client = Arc::new(
            McpClient::connect(transport)
                .await
                .with_context(|| format!("connect to mcp server `{program}`"))?,
        );
        register_mcp_tools(registry, client, &label)
            .await
            .with_context(|| format!("register the tools of mcp server `{label}`"))?;
    }
    Ok(())
}

/// A unique `<server>.<tool>` prefix for one `--mcp` command.
///
/// The program's file stem names the server; a repeated stem gains a numeric
/// suffix so two servers never overwrite each other's tools.
fn server_label(program: &str, used: &mut HashSet<String>) -> String {
    let stem = Path::new(program)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("mcp")
        .to_string();
    let mut label = stem.clone();
    let mut suffix = 2;
    while !used.insert(label.clone()) {
        label = format!("{stem}-{suffix}");
        suffix += 1;
    }
    label
}

/// Assembles the runner over an already-built registry.
///
/// Adds the gates the flags asked for, folds the discovered project
/// instructions and the `--skills` block into an ordered system-prompt
/// extension, and switches the model calls to the streamed path when
/// `--streaming` is set.
fn assemble_runner(
    model: Arc<dyn ModelClient>,
    tools: ToolRegistry,
    context: RunContext,
    gates: Option<Gates>,
    skills: Option<&Path>,
    streaming: bool,
) -> anyhow::Result<(Runner, Arc<JsonlEventLog>)> {
    let workspace = context.config.workspace_root.clone();
    let mut runner = Runner::new(
        model,
        tools,
        context.event_log.clone(),
        context.checkpoints,
        context.config,
    );
    if let Some(gates) = gates {
        runner = runner.with_gates(gates);
    }

    let mut prompt = zf_prompt::Registry::new();
    let instructions = zf_config::discover(
        &workspace,
        &zf_config::InstructionsConfig {
            global_path: zf_config::user_config_dir().map(|dir| dir.join("AGENTS.md")),
            ..zf_config::InstructionsConfig::default()
        },
    )
    .with_context(|| format!("discover instructions under {}", workspace.display()))?;
    let rendered = instructions.render();
    if !rendered.is_empty() {
        prompt
            .add_section(zf_prompt::Section::new(
                "project:instructions",
                zf_prompt::OrderProjectRules,
                rendered,
            ))
            .map_err(anyhow::Error::from)?;
    }

    if let Some(dir) = skills {
        // An empty skills directory renders no block, leaving the base prompt
        // untouched instead of appending a blank section.
        let block = zf_skills::load_system_prompt(dir)
            .with_context(|| format!("load skills from {}", dir.display()))?;
        if let Some(block) = block {
            prompt
                .add_section(zf_prompt::Section::new(
                    "skills:catalog",
                    zf_prompt::OrderSkillCatalog,
                    block,
                ))
                .map_err(anyhow::Error::from)?;
        }
    }

    let extra = prompt.render().map_err(anyhow::Error::from)?;
    if !extra.is_empty() {
        runner = runner.with_system_prompt(extra);
    }
    if streaming {
        runner = runner.with_streaming(true);
    }
    Ok((runner, context.event_log))
}

async fn print_outcome(outcome: &RunOutcome, event_log: &JsonlEventLog) -> anyhow::Result<()> {
    let events = event_log.read_all(&outcome.run_id).await?;
    let prompt = events
        .iter()
        .find_map(|record| match &record.event {
            Event::RunStarted { prompt, .. } => Some(prompt.as_str()),
            _ => None,
        })
        .unwrap_or(&outcome.content);
    println!("run_id: {}", outcome.run_id);
    println!(
        "title: {}",
        zf_prompt::fallback(
            prompt,
            zf_prompt::DEFAULT_FALLBACK_MAX_WORDS,
            zf_prompt::DEFAULT_FALLBACK_MAX_BYTES,
        )
    );
    println!("content: {}", outcome.content);
    println!("events: {}", events.len());
    Ok(())
}
