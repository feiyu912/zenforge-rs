//! `zf-server` binary: serves the HTTP/SSE API for the Zenforge runtime.
//!
//! Defaults are safe: the builtin shell tool runs through the platform
//! sandbox backend, approval requests go to a broker exposed at
//! `GET /approvals` (unless `--approve-auto` resolves them automatically),
//! and checkpoints persist in `<data-dir>/zenforge.db`.
//! `--provider openai|anthropic` swaps the scripted fake model for a real one
//! built from the environment.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use zf_approval::{ApprovalBroker, Approver, Decision as ApprovalDecision};
use zf_core::{Config, ToolCall};
use zf_model::{AnthropicClient, CompletionResponse, ModelClient, OpenAiClient};
use zf_policy::{Policy, RuleSet};
use zf_runtime::{Gates, Runner};
use zf_server::{AppState, CyclingFakeModel, serve};
use zf_store::{JsonlEventLog, SqliteStore};
use zf_tools::ToolRegistry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    Fake,
    Openai,
    Anthropic,
}

/// Command-line arguments for the server binary.
struct Args {
    addr: String,
    data_dir: PathBuf,
    provider: Provider,
    policy: Option<PathBuf>,
    approve_auto: bool,
    no_sandbox: bool,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut addr = String::from("127.0.0.1:8787");
        let mut data_dir = PathBuf::from(".zenforge-rs");
        let mut provider = Provider::Fake;
        let mut policy = None;
        let mut approve_auto = false;
        let mut no_sandbox = false;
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
                "--provider" => {
                    provider = match args
                        .next()
                        .ok_or_else(|| "--provider requires a value".to_string())?
                        .as_str()
                    {
                        "fake" => Provider::Fake,
                        "openai" => Provider::Openai,
                        "anthropic" => Provider::Anthropic,
                        other => return Err(format!("unknown provider `{other}`")),
                    };
                }
                "--policy" => {
                    policy = Some(PathBuf::from(
                        args.next()
                            .ok_or_else(|| "--policy requires a value".to_string())?,
                    ));
                }
                "--approve-auto" => approve_auto = true,
                "--no-sandbox" => no_sandbox = true,
                other => {
                    return Err(format!(
                        "unknown argument `{other}`\nusage: zf-server [--addr <host:port>] [--data-dir <path>] \
[--provider fake|openai|anthropic] [--policy <file>] [--approve-auto] [--no-sandbox]"
                    ));
                }
            }
        }
        Ok(Self {
            addr,
            data_dir,
            provider,
            policy,
            approve_auto,
            no_sandbox,
        })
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
    let state = build_state(&workspace, &args).await?;
    println!(
        "zf-server listening on http://{addr} (data dir: {}, approvals: {})",
        args.data_dir.display(),
        if args.approve_auto {
            "auto-approved"
        } else {
            "GET /approvals"
        }
    );
    serve(state, addr).await
}

/// Builds the model the provider selects.
///
/// The real providers read their credentials from the environment and report
/// a missing key as a clear startup error.
fn build_model(
    provider: Provider,
    script: Vec<CompletionResponse>,
) -> std::io::Result<Arc<dyn ModelClient>> {
    match provider {
        Provider::Fake => Ok(Arc::new(CyclingFakeModel::new(script))),
        Provider::Openai => OpenAiClient::from_env()
            .map(|client| Arc::new(client) as Arc<dyn ModelClient>)
            .map_err(std::io::Error::other),
        Provider::Anthropic => AnthropicClient::from_env()
            .map(|client| Arc::new(client) as Arc<dyn ModelClient>)
            .map_err(std::io::Error::other),
    }
}

/// Resolves every pending request as approved, on behalf of the operator.
fn spawn_auto_approver(broker: Arc<ApprovalBroker>) {
    tokio::spawn(async move {
        loop {
            for request in broker.pending() {
                let _ = broker.resolve(
                    &request.id,
                    ApprovalDecision::Approved,
                    Approver::AutoRule("server-auto".to_string()),
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
}

/// Builds the shared state: JSONL events under `<data-dir>/sessions`, SQLite
/// checkpoints in `<data-dir>/zenforge.db`, sandboxed builtin tools, and the
/// policy/approval gates the flags ask for.
async fn build_state(workspace: &Path, args: &Args) -> std::io::Result<AppState> {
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
    let model = build_model(args.provider, script)?;

    let event_log = Arc::new(JsonlEventLog::new(args.data_dir.join("sessions")));
    let checkpoints = Arc::new(
        SqliteStore::open(args.data_dir.join("zenforge.db"))
            .map_err(|error| std::io::Error::other(format!("open checkpoint db: {error}")))?,
    );
    let tools = if args.no_sandbox {
        ToolRegistry::with_builtins(workspace)
    } else {
        ToolRegistry::with_builtins_sandboxed(workspace, zf_sandbox::default_sandbox(workspace))
    }
    .map_err(|error| std::io::Error::other(format!("failed to build tools: {error}")))?;

    let broker = Arc::new(ApprovalBroker::new());
    if args.approve_auto {
        spawn_auto_approver(broker.clone());
    }
    let policy = match &args.policy {
        Some(path) => {
            let rules = RuleSet::from_file(path)
                .await
                .map_err(|error| std::io::Error::other(format!("load policy rules: {error}")))?;
            Some(Arc::new(Policy::new(rules)))
        }
        None => None,
    };
    let gates = Gates {
        policy,
        approval: Some(broker.clone()),
        grants: Some(Arc::new(zf_approval::GrantStore::new())),
        ..Gates::default()
    };

    let runner = Runner::new(
        model,
        tools,
        event_log.clone(),
        checkpoints,
        Config {
            max_steps: 16,
            workspace_root: workspace.to_path_buf(),
        },
    )
    .with_gates(gates);

    Ok(AppState::with_approvals(
        Arc::new(runner),
        event_log,
        Some(broker),
    ))
}
