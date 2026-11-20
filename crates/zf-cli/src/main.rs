use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use zf_core::{Config, RunId, ToolCall};
use zf_model::{CompletionResponse, FakeModel};
use zf_runtime::Runner;
use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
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
            let event_log = Arc::new(JsonlEventLog::new(data_dir.join("sessions")));
            let checkpoints = Arc::new(MemoryCheckpointStore::default());

            let mut tools = ToolRegistry::new();
            tools.register(Arc::new(ReadFileTool::new(&workspace)?));

            let model = Arc::new(FakeModel::new(vec![
                CompletionResponse::with_tool_calls(
                    "",
                    vec![ToolCall {
                        call_id: "call-1".into(),
                        name: "read_file".into(),
                        args: serde_json::json!({ "path": "hello.txt" }),
                    }],
                ),
                CompletionResponse::text("task complete"),
            ]));

            let runner = Runner::new(
                model,
                tools,
                event_log.clone(),
                checkpoints,
                Config {
                    max_steps,
                    workspace_root: workspace,
                },
            );

            let outcome = runner.run(&prompt).await?;
            let events = event_log.read_all(&outcome.run_id).await?;
            println!("run_id: {}", outcome.run_id);
            println!("content: {}", outcome.content);
            println!("events: {}", events.len());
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
