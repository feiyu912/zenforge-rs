use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use zf_approval::{ApprovalBroker, Approver, Decision as ApprovalDecision};
use zf_core::{Config, RunId, ToolCall};
use zf_mcp::client::McpClient;
use zf_mcp::transport::StdioTransport;
use zf_model::{AnthropicClient, CompletionResponse, FakeModel, ModelClient, OpenAiClient};
use zf_policy::{Policy, RuleSet};
use zf_runtime::{Gates, RunOutcome, Runner};
use zf_store::{EventLog, JsonlEventLog, SqliteStore};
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
        #[arg(long, default_value_t = 16)]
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
    },
    /// Resume a run from its persisted SQLite checkpoint
    Resume {
        /// Run id to continue
        run_id: String,
        /// Data directory (events under <data-dir>/sessions, checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps
        #[arg(long, default_value_t = 16)]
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
    },
    /// Fork a new run from another run's checkpointed messages
    Fork {
        /// Parent run id to fork from
        parent_run_id: String,
        /// Data directory (events under <data-dir>/sessions, checkpoints in <data-dir>/zenforge.db)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps
        #[arg(long, default_value_t = 16)]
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
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Commands::Run {
            prompt,
            data_dir,
            max_steps,
            provider,
            policy,
            approve_auto,
            no_sandbox,
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_model(provider)?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let (runner, event_log) =
                build_runner(&data_dir, &workspace, model, max_steps, gates, !no_sandbox)?;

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
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_continuation_model(provider, "resumed done")?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let (runner, event_log) =
                build_runner(&data_dir, &workspace, model, max_steps, gates, !no_sandbox)?;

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
        } => {
            let workspace = std::env::current_dir()?;
            let model = build_continuation_model(provider, "fork done")?;
            let gates = build_gates(policy.as_deref(), approve_auto).await?;
            let (runner, event_log) =
                build_runner(&data_dir, &workspace, model, max_steps, gates, !no_sandbox)?;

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
    }
    Ok(())
}

/// The builtin registry bound to the current directory.
///
/// Sandboxed by default: shell commands go through the platform backend's
/// `prepare()` (prechecks plus argv rewriting where one exists).
fn builtin_registry(sandboxed: bool) -> anyhow::Result<ToolRegistry> {
    let workspace = std::env::current_dir()?;
    if sandboxed {
        ToolRegistry::with_builtins_sandboxed(&workspace, zf_sandbox::default_sandbox(&workspace))
            .context("register the builtin tools")
    } else {
        ToolRegistry::with_builtins(&workspace).context("register the builtin tools")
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

/// Builds a runner wired to JSONL events (`<data-dir>/sessions`) plus SQLite
/// checkpoints (`<data-dir>/zenforge.db`) and every builtin tool.
///
/// `sandboxed` routes shell commands through the platform sandbox backend;
/// it is the default and `--no-sandbox` is the explicit escape hatch.
fn build_runner(
    data_dir: &Path,
    workspace: &Path,
    model: Arc<dyn ModelClient>,
    max_steps: u32,
    gates: Option<Gates>,
    sandboxed: bool,
) -> anyhow::Result<(Runner, Arc<JsonlEventLog>)> {
    let event_log = Arc::new(JsonlEventLog::new(data_dir.join("sessions")));
    let checkpoints = Arc::new(SqliteStore::open(data_dir.join("zenforge.db"))?);
    let tools = if sandboxed {
        ToolRegistry::with_builtins_sandboxed(workspace, zf_sandbox::default_sandbox(workspace))
    } else {
        ToolRegistry::with_builtins(workspace)
    }
    .context("register the builtin tools")?;

    let mut runner = Runner::new(
        model,
        tools,
        event_log.clone(),
        checkpoints,
        Config {
            max_steps,
            workspace_root: workspace.to_path_buf(),
        },
    );
    if let Some(gates) = gates {
        runner = runner.with_gates(gates);
    }
    Ok((runner, event_log))
}

async fn print_outcome(outcome: &RunOutcome, event_log: &JsonlEventLog) -> anyhow::Result<()> {
    let events = event_log.read_all(&outcome.run_id).await?;
    println!("run_id: {}", outcome.run_id);
    println!("content: {}", outcome.content);
    println!("events: {}", events.len());
    Ok(())
}
