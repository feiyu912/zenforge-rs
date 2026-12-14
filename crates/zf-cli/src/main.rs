use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use zf_core::{Config, RunId, ToolCall};
use zf_model::{CompletionResponse, FakeModel};
use zf_runtime::{RunOutcome, Runner};
use zf_store::{EventLog, JsonlEventLog, SqliteStore};
use zf_tools::{ReadFileTool, ToolRegistry};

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

#[derive(Subcommand)]
enum Commands {
    /// Run one prompt with the scripted fake model
    Run {
        /// Prompt text
        prompt: String,
        /// Data directory (sessions live under <data-dir>/sessions)
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
        /// Maximum loop steps
        #[arg(long, default_value_t = 16)]
        max_steps: u32,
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
    },
    /// Print a run's event log
    Replay {
        /// Run id (directory name under sessions/)
        run_id: String,
        #[arg(long, default_value = ".zenforge-rs")]
        data_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Commands::Run {
            prompt,
            data_dir,
            max_steps,
        } => {
            let workspace = std::env::current_dir()?;
            let script = vec![
                CompletionResponse::with_tool_calls(
                    "",
                    vec![ToolCall {
                        call_id: "call-1".into(),
                        name: "read_file".into(),
                        args: serde_json::json!({ "path": "hello.txt" }),
                    }],
                ),
                CompletionResponse::text("task complete"),
            ];
            let (runner, event_log) = build_runner(&data_dir, &workspace, script, max_steps)?;

            let outcome = runner.run(&prompt).await?;
            print_outcome(&outcome, &event_log).await?;
        }
        Commands::Resume {
            run_id,
            data_dir,
            max_steps,
        } => {
            let workspace = std::env::current_dir()?;
            let script = vec![CompletionResponse::text("resumed done")];
            let (runner, event_log) = build_runner(&data_dir, &workspace, script, max_steps)?;

            let outcome = runner.resume(&RunId(run_id)).await?;
            print_outcome(&outcome, &event_log).await?;
        }
        Commands::Fork {
            parent_run_id,
            data_dir,
            max_steps,
        } => {
            let workspace = std::env::current_dir()?;
            let script = vec![CompletionResponse::text("fork done")];
            let (runner, event_log) = build_runner(&data_dir, &workspace, script, max_steps)?;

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
    }
    Ok(())
}

/// Builds a runner wired to JSONL events (`<data-dir>/sessions`) plus SQLite
/// checkpoints (`<data-dir>/zenforge.db`).
fn build_runner(
    data_dir: &Path,
    workspace: &Path,
    script: Vec<CompletionResponse>,
    max_steps: u32,
) -> anyhow::Result<(Runner, Arc<JsonlEventLog>)> {
    let event_log = Arc::new(JsonlEventLog::new(data_dir.join("sessions")));
    let checkpoints = Arc::new(SqliteStore::open(data_dir.join("zenforge.db"))?);

    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(ReadFileTool::new(workspace)?));

    let runner = Runner::new(
        Arc::new(FakeModel::new(script)),
        tools,
        event_log.clone(),
        checkpoints,
        Config {
            max_steps,
            workspace_root: workspace.to_path_buf(),
        },
    );
    Ok((runner, event_log))
}

async fn print_outcome(outcome: &RunOutcome, event_log: &JsonlEventLog) -> anyhow::Result<()> {
    let events = event_log.read_all(&outcome.run_id).await?;
    println!("run_id: {}", outcome.run_id);
    println!("content: {}", outcome.content);
    println!("events: {}", events.len());
    Ok(())
}
