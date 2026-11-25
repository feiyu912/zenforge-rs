//! `zf-server` binary: serves the HTTP/SSE API with a scripted fake model.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use zf_core::{Config, ToolCall};
use zf_model::CompletionResponse;
use zf_runtime::Runner;
use zf_server::{AppState, CyclingFakeModel, serve};
use zf_store::{JsonlEventLog, MemoryCheckpointStore};
use zf_tools::ToolRegistry;

/// Command-line arguments for the server binary.
struct Args {
    addr: String,
    data_dir: PathBuf,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut addr = String::from("127.0.0.1:8787");
        let mut data_dir = PathBuf::from(".zenforge-rs");
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--addr" => {
                    addr = args
                        .next()
                        .ok_or_else(|| "--addr requires a value".to_string())?;
                }
                "--data-dir" => {
                    data_dir = PathBuf::from(
                        args.next()
                            .ok_or_else(|| "--data-dir requires a value".to_string())?,
                    );
                }
                other => {
                    return Err(format!(
                        "unknown argument `{other}`\nusage: zf-server [--addr <host:port>] [--data-dir <path>]"
                    ));
                }
            }
        }
        Ok(Self { addr, data_dir })
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args = match Args::parse() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    let addr = args.addr.parse().map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid --addr `{}`: {error}", args.addr),
        )
    })?;

    let workspace = std::env::current_dir()?;
    let state = build_state(&workspace, &args.data_dir)?;
    println!(
        "zf-server listening on http://{addr} (data dir: {})",
        args.data_dir.display()
    );
    serve(state, addr).await
}

/// Builds the shared state: JSONL events under `<data-dir>/sessions`, in-memory
/// checkpoints, and a cycling two-step demo script (read `hello.txt`, then
/// finish with text) that restarts for every run instead of running dry.
fn build_state(workspace: &Path, data_dir: &Path) -> std::io::Result<AppState> {
    let event_log = Arc::new(JsonlEventLog::new(data_dir.join("sessions")));
    let tools = ToolRegistry::with_builtins(workspace)
        .map_err(|error| std::io::Error::other(format!("failed to build tools: {error}")))?;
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
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(script)),
        tools,
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 16,
            workspace_root: workspace.to_path_buf(),
        },
    );
    Ok(AppState::new(Arc::new(runner), event_log))
}
