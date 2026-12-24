//! `zf-server` binary: serves the HTTP/SSE API for the Zenforge runtime.
//!
//! Defaults are safe: the builtin shell tool runs through the platform
//! sandbox backend, approval requests go to a broker exposed at
//! `GET /approvals` (unless `--approve-auto` resolves them automatically),
//! and checkpoints persist in `<data-dir>/zenforge.db`.
//! `--provider openai|anthropic` swaps the scripted fake model for a real one
//! built from the environment.
//!
//! Four opt-in flags widen what one server instance can do: `--skills <dir>`
//! appends a rendered skill catalog to every run's system prompt,
//! `--streaming` records `ModelDelta` events, `--mcp <cmd...>` bridges
//! subprocess MCP servers into the tool registry, and `--subagents` installs
//! the `task` tool backed by the default `helper` roster.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use zf_approval::{ApprovalBroker, Approver, Decision as ApprovalDecision};
use zf_core::{Config, ToolCall};
use zf_mcp::{bridge::register_mcp_tools, client::McpClient, transport::StdioTransport};
use zf_model::{
    AnthropicClient, CompletionResponse, ModelClient, OpenAiClient, SwappableModelClient,
};
use zf_policy::{Policy, RuleSet};
use zf_runtime::{Gates, Runner};
use zf_server::{
    AppState, CyclingFakeModel, ModelConfig, ModelConfigManager, ProviderKind, RuntimeConfig,
    RuntimeConfigManager, StoredConfig, serve,
};
use zf_store::{CheckpointStore, EventLog, JsonlEventLog, SqliteStore};
use zf_subagent::{SubagentOrchestrator, TaskTool, TeamRunTool, builtin_specs};
use zf_tools::ToolRegistry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    Fake,
    Openai,
    Anthropic,
    Opencode,
}

impl Provider {
    fn label(self) -> &'static str {
        match self {
            Provider::Fake => "fake",
            Provider::Openai => "openai",
            Provider::Anthropic => "anthropic",
            Provider::Opencode => "opencode",
        }
    }

    fn kind(self) -> ProviderKind {
        match self {
            Provider::Fake => ProviderKind::Fake,
            Provider::Openai => ProviderKind::Openai,
            Provider::Anthropic => ProviderKind::Anthropic,
            Provider::Opencode => ProviderKind::Opencode,
        }
    }
}

/// Default data directory: `<home>/.zenforge-rs` when a home directory resolves
/// (macOS/Linux via `HOME`, Windows via `USERPROFILE` / `HOMEDRIVE`+`HOMEPATH`),
/// else the relative `.zenforge-rs` (the previous behaviour).
fn default_data_dir() -> PathBuf {
    match zf_core::user_home_dir() {
        Some(home) => home.join(".zenforge-rs"),
        None => PathBuf::from(".zenforge-rs"),
    }
}

/// Auto-detects a built desktop UI: `apps/desktop/dist` relative to the
/// current directory, or relative to the executable's ancestors so a binary
/// run from `target/debug` still finds the repo checkout.
fn detect_default_ui_dir() -> Option<PathBuf> {
    let relative = Path::new("apps").join("desktop").join("dist");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(&relative));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1) {
            candidates.push(ancestor.join(&relative));
        }
    }
    candidates
        .into_iter()
        .find(|candidate| candidate.join("index.html").is_file())
}

/// Command-line arguments for the server binary.
struct Args {
    addr: String,
    data_dir: PathBuf,
    provider: Provider,
    /// Whether `--provider` was given, so an explicit flag wins over any
    /// persisted `/config/model` selection.
    provider_explicit: bool,
    policy: Option<PathBuf>,
    approve_auto: bool,
    no_sandbox: bool,
    /// Directory rendered into every run's system prompt.
    skills: Option<PathBuf>,
    /// Whether model calls stream their deltas.
    streaming: bool,
    /// One subprocess MCP server per entry: program followed by its arguments.
    mcp: Vec<Vec<String>>,
    /// Whether the standard headless Playwright MCP server is appended to `mcp`.
    browser: bool,
    /// Whether the `task` tool with the default `helper` roster is installed.
    subagents: bool,
    /// Whether every non-exempt request needs a paired device token, even
    /// from loopback.
    require_auth: bool,
    /// Whether the desktop computer-use tools (`desktop_screenshot` /
    /// `desktop_action` / `desktop_ax_tree` / `desktop_background_action` /
    /// `desktop_vla_task`) are registered and the kill switch is armed.
    computer_use: bool,
    /// Built UI directory served from `GET /` and `GET /assets/{*path}`;
    /// `None` keeps the embedded console.
    ui_dir: Option<PathBuf>,
}

impl Args {
    fn parse() -> Result<Self, String> {
        Self::parse_from(std::env::args().skip(1))
    }

    /// Parses one argument stream, without the program name.
    fn parse_from<I>(mut args: I) -> Result<Self, String>
    where
        I: Iterator<Item = String>,
    {
        let mut addr = String::from("127.0.0.1:8787");
        let mut data_dir = default_data_dir();
        let mut provider = Provider::Fake;
        let mut provider_explicit = false;
        let mut policy = None;
        let mut approve_auto = false;
        let mut no_sandbox = false;
        let mut skills = None;
        let mut streaming = true;
        let mut mcp: Vec<Vec<String>> = Vec::new();
        let mut browser = false;
        let mut subagents = false;
        let mut require_auth = false;
        let mut computer_use = false;
        let mut ui_dir: Option<PathBuf> = None;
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
                        "opencode" => Provider::Opencode,
                        other => return Err(format!("unknown provider `{other}`")),
                    };
                    provider_explicit = true;
                }
                "--policy" => {
                    policy = Some(PathBuf::from(
                        args.next()
                            .ok_or_else(|| "--policy requires a value".to_string())?,
                    ));
                }
                "--approve-auto" => approve_auto = true,
                "--no-sandbox" => no_sandbox = true,
                "--skills" => {
                    skills = Some(PathBuf::from(
                        args.next()
                            .ok_or_else(|| "--skills requires a value".to_string())?,
                    ));
                }
                "--streaming" => streaming = true,
                "--no-streaming" => streaming = false,
                "--subagents" => subagents = true,
                "--browser" => browser = true,
                "--require-auth" => require_auth = true,
                "--computer-use" => computer_use = true,
                "--ui-dir" => {
                    ui_dir = Some(PathBuf::from(
                        args.next()
                            .ok_or_else(|| "--ui-dir requires a value".to_string())?,
                    ));
                }
                "--mcp" => {
                    // The command runs to the next `--` separator (swallowed)
                    // or the end of the arguments; a leading `--` after
                    // `--mcp` is accepted too, so flags cannot be mistaken for
                    // a program name. Repeat the flag for more servers.
                    let mut command: Vec<String> = Vec::new();
                    let mut leading_separator = true;
                    for token in args.by_ref() {
                        if token == "--" {
                            if leading_separator && command.is_empty() {
                                leading_separator = false;
                                continue;
                            }
                            break;
                        }
                        leading_separator = false;
                        command.push(token);
                    }
                    if command.is_empty() {
                        return Err("--mcp requires a command".to_string());
                    }
                    mcp.push(command);
                }
                other => {
                    return Err(format!(
                        "unknown argument `{other}`\nusage: zf-server [--addr <host:port>] [--data-dir <path>] \
[--provider fake|openai|anthropic|opencode] [--policy <file>] [--approve-auto] [--no-sandbox] \
[--skills <dir>] [--streaming] [--subagents] [--require-auth] [--browser] [--computer-use] \
[--ui-dir <path>] [--mcp [--] <cmd> [args...] [-- ...]]"
                    ));
                }
            }
        }
        if browser {
            mcp.push(playwright_mcp_command());
        }
        if ui_dir.is_none() {
            ui_dir = detect_default_ui_dir();
        }
        Ok(Self {
            addr,
            data_dir,
            provider,
            provider_explicit,
            policy,
            approve_auto,
            no_sandbox,
            skills,
            streaming,
            mcp,
            browser,
            subagents,
            require_auth,
            computer_use,
            ui_dir,
        })
    }
}

/// Cached `workspace` discovery is unnecessary: `CARGO_MANIFEST_DIR` is a
/// compile-time constant naming the repo checkout this binary was built from.
const REPO_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Overall worker root (`<root>/workers/vla-worker/server.py`).
///
/// The candidate order matches the way `zf-server` is deployed:
///
/// 1. `<exe_dir>/../Resources` — inside `ZenForge.app/Contents/MacOS/exe`,
///    where `package-macos-app.sh` places `Resources/workers/`.
/// 2. `<exe_dir>/../..` — a bare `target/release/zf-server` build tree.
/// 3. `./workers` — legacy: run from the repository root.
/// 4. `CARGO_MANIFEST_DIR/../..` — a `cargo run` from anywhere.
///
/// The first root whose `workers/vla-worker/server.py` exists wins; when
/// none does, `InfraManager::open` fails explaining which path was missing.
fn locate_vla_worker_root() -> PathBuf {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        // `ZenForge.app/Contents/MacOS/ZenForge` → `Contents/Resources` is
        // the first ancestor's `Resources`, so it wins over a sibling checkout.
        for ancestor in exe.ancestors().skip(1).take(3) {
            roots.push(ancestor.join("Resources"));
            roots.push(ancestor.to_path_buf());
        }
    }
    // `./workers` — run from the repository root.
    roots.push(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    // `CARGO_MANIFEST_DIR/../..` — a `cargo run` from anywhere.
    roots.push(PathBuf::from(REPO_ROOT));
    roots
        .into_iter()
        .find(|root| root.join("workers/vla-worker/server.py").is_file())
        .unwrap_or_else(|| PathBuf::from(REPO_ROOT))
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
    let addr: std::net::SocketAddr = args.addr.parse().map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid --addr `{}`: {error}", args.addr),
        )
    })?;

    let workspace = std::env::current_dir()?;
    let worker_root = locate_vla_worker_root();
    let state = build_state(&workspace, &args, Some(worker_root)).await?;
    let infra = state.infra.clone();
    println!(
        "zf-server listening on http://{addr} (data dir: {}, provider: {}, sandbox: {}, \
approvals: {}, streaming: {}, skills: {}, mcp servers: {}, browser: {}, subagents: {}, auth: {})",
        args.data_dir.display(),
        args.provider.label(),
        if args.no_sandbox { "off" } else { "default" },
        if args.approve_auto {
            "auto-approved"
        } else {
            "GET /approvals"
        },
        if args.streaming { "on" } else { "off" },
        args.skills
            .as_ref()
            .map_or_else(|| "off".to_string(), |dir| dir.display().to_string()),
        args.mcp.len(),
        if args.browser { "playwright" } else { "off" },
        if args.subagents {
            "helper, researcher, coder, reviewer"
        } else {
            "off"
        },
        if args.require_auth {
            "required"
        } else {
            "loopback-open"
        },
    );
    if let Some(bots) = state.bots.clone() {
        let _scheduler = Arc::clone(&bots).spawn_scheduler(state.clone());
        if let Some(watchers) = state.watchers.clone() {
            let _watcher_loop =
                zf_server::bots_watch::spawn_watcher_loop(bots, watchers, state.clone());
        }
    }
    if let Some(mp) = state.memory_profile().cloned() {
        mp.spawn_background_loop();
    }
    if let Some(relay) = state.relay().cloned() {
        relay.spawn_loop(addr.port());
    }
    let outcome = serve(state, addr).await;
    // No managed Python worker may outlive the server that spawned it.
    if let Some(infra) = infra.as_ref() {
        infra.stop_all_workers().await;
    }
    outcome
}

/// Builds the starting model for `provider`.
///
/// `openai`/`anthropic` read their credentials from the environment and
/// report a missing key as a clear startup error. `opencode` needs no key:
/// it falls back to the public anonymous credential.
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
        Provider::Opencode => Ok(Arc::new(zf_model::OpenAiClient::new(
            std::env::var("OPENCODE_API_KEY").unwrap_or_else(|_| "public".to_string()),
            std::env::var("OPENCODE_BASE_URL")
                .unwrap_or_else(|_| zf_server::OPENCODE_BASE_URL.to_string()),
            std::env::var("OPENCODE_MODEL")
                .unwrap_or_else(|_| zf_server::OPENCODE_MODEL.to_string()),
        ))),
    }
}

/// Builds the effective startup model configuration and its client.
///
/// An explicit `--provider` wins over any persisted `/config/model`
/// selection; otherwise `model-config.json` is loaded from the data dir; and
/// with neither present the fake provider is used. `--provider fake` yields
/// no client here because the caller supplies the demo script.
fn startup_model(
    args: &Args,
    script: Vec<CompletionResponse>,
) -> std::io::Result<(StoredConfig, Arc<dyn ModelClient>)> {
    if !args.provider_explicit
        && let Some(mut saved) = ModelConfigManager::load(&args.data_dir)?
    {
        if saved.profiles.is_empty() {
            saved.profiles.push(zf_server::ModelProfile {
                id: zf_server::model_config::DEFAULT_PROFILE_ID.to_string(),
                name: String::new(),
                config: ModelConfig::fake(),
            });
        }
        let active = saved
            .profiles
            .iter()
            .find(|profile| profile.id == saved.active_profile)
            .or_else(|| saved.profiles.first())
            .expect("saved config has at least one profile");
        if saved.active_profile.is_empty() {
            saved.active_profile = active.id.clone();
        }
        let client = active
            .config
            .build_client()
            .map_err(std::io::Error::other)? as Arc<dyn ModelClient>;
        return Ok((saved, client));
    }

    let mut config = ModelConfig::fake();
    config.provider = args.provider.kind();
    config.base_url = args.provider.kind().default_base_url().to_string();
    config.model = args.provider.kind().default_model().to_string();
    let client = build_model(args.provider, script)?;
    if args.provider == Provider::Openai {
        config.api_key = std::env::var("OPENAI_API_KEY").unwrap_or_default();
    } else if args.provider == Provider::Anthropic {
        config.api_key = std::env::var("ANTHROPIC_API_KEY").unwrap_or_default();
    }
    let stored = StoredConfig::from_legacy(config);
    Ok((stored, client))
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

/// Locates an already-cached `playwright-mcp` binary under `<home>/.npm/_npx` so
/// `--browser` starts in <1s without stalling on an npm registry round-trip.
fn find_cached_playwright_mcp() -> Option<String> {
    let home = zf_core::user_home_dir()?;
    let npx_root = home.join(".npm").join("_npx");
    let entries = std::fs::read_dir(npx_root).ok()?;
    for entry in entries.flatten() {
        let candidate = entry
            .path()
            .join("node_modules")
            .join(".bin")
            .join("playwright-mcp");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// Command for the standard headless Playwright MCP server, enabled by
/// `--browser`. Prefers an already-cached `playwright-mcp` binary to avoid
/// `npx @latest` registry stalls; falls back to `npx -y @playwright/mcp`.
fn playwright_mcp_command() -> Vec<String> {
    if let Some(cached) = find_cached_playwright_mcp() {
        return vec![cached, "--headless".to_string()];
    }
    ["npx", "-y", "@playwright/mcp", "--headless"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Names the registry prefix for one MCP command: the program's file name.
fn server_label(program: &str) -> String {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .to_string()
}

/// Spawns each configured MCP server and bridges its tools into `registry`.
///
/// Every advertised tool lands under `<program>.<tool>`, so two servers
/// exposing the same tool name stay distinguishable. Returns the number of
/// tools registered.
async fn register_mcp_servers(
    registry: &mut ToolRegistry,
    commands: &[Vec<String>],
    artifacts: Option<Arc<zf_store::LocalArtifactStore>>,
) -> std::io::Result<usize> {
    let mut registered = 0;
    for command in commands {
        let program = &command[0];
        let argv: Vec<&str> = command[1..].iter().map(String::as_str).collect();
        let transport = StdioTransport::spawn(program, &argv).map_err(|error| {
            std::io::Error::other(format!("spawn mcp server {program}: {error}"))
        })?;
        let mut client = McpClient::connect(transport).await.map_err(|error| {
            std::io::Error::other(format!("connect mcp server {program}: {error}"))
        })?;
        if let Some(sink) = &artifacts {
            client = client.with_artifact_sink(Arc::clone(sink) as Arc<dyn zf_mcp::ArtifactSink>);
        }
        let count = register_mcp_tools(registry, Arc::new(client), &server_label(program))
            .await
            .map_err(|error| {
                std::io::Error::other(format!("register mcp tools from {program}: {error}"))
            })?
            .len();
        registered += count;
    }
    Ok(registered)
}

/// Adds the `task` tool to `tools`, backed by a subagent orchestrator over the
/// same model, event log, checkpoints and config.
///
/// The returned registry holds a copy of every tool already in `tools` plus
/// `task`, so the parent run can still reach the originals. Subagent runs get
/// the pre-`task` registry plus a nested `task` tool while they still have
/// recursion budget: delegation recurses up to two levels deep. The
/// orchestrator's child-spawned hook links every child run to the active
/// parent conversation when `state` carries a session-meta store.
fn install_task_tool(
    tools: ToolRegistry,
    model: Arc<dyn ModelClient>,
    event_log: Arc<dyn EventLog>,
    checkpoints: Arc<dyn CheckpointStore>,
    config: Config,
    child_hook: Option<zf_subagent::ChildSpawnedHook>,
    child_finished_hook: Option<zf_subagent::ChildFinishedHook>,
) -> std::io::Result<ToolRegistry> {
    let base = Arc::new(tools);
    let mut orchestrator =
        SubagentOrchestrator::new(model, event_log, checkpoints, Arc::clone(&base), config)
            .with_max_depth(2);
    if let Some(hook) = child_hook {
        orchestrator = orchestrator.with_child_spawned_hook(hook);
    }
    if let Some(hook) = child_finished_hook {
        orchestrator = orchestrator.with_child_finished_hook(hook);
    }
    let orchestrator = Arc::new(orchestrator);
    let team_tool = TeamRunTool::new(Arc::clone(&orchestrator));
    let task_tool = TaskTool::new(orchestrator, builtin_specs()).map_err(std::io::Error::other)?;

    let mut outer = ToolRegistry::new();
    for name in base.names() {
        if let Some(tool) = base.get(name) {
            outer.register(tool);
        }
    }
    outer.register(task_tool);
    outer.register(team_tool);
    Ok(outer)
}

/// Builds the shared state: JSONL events under `<data-dir>/sessions`, SQLite
/// checkpoints in `<data-dir>/zenforge.db`, sandboxed builtin tools, and the
/// policy/approval gates the flags ask for.
///
/// `worker_root` locates the directory containing `workers/vla-worker/` (see
/// [`locate_vla_worker_root`]); `None` falls back to the current directory.
async fn build_state(
    workspace: &Path,
    args: &Args,
    worker_root: Option<PathBuf>,
) -> std::io::Result<AppState> {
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
    let (startup_config, startup_client) = startup_model(args, script)?;
    let swappable = Arc::new(SwappableModelClient::new(startup_client));
    let model: Arc<dyn ModelClient> = swappable.clone();
    let model_config =
        ModelConfigManager::from_stored(Arc::clone(&swappable), startup_config, &args.data_dir);

    // Seed the 10 everyday/Office/visualization/writing/research/engineering
    // starter skills on first boot so new and existing users have them ready.
    zf_server::skills_api::seed_default_skills(&args.data_dir);

    let event_log = Arc::new(JsonlEventLog::new(args.data_dir.join("sessions")));
    let checkpoints: Arc<SqliteStore> = Arc::new(
        SqliteStore::open(args.data_dir.join("zenforge.db"))
            .map_err(|error| std::io::Error::other(format!("open checkpoint db: {error}")))?,
    );

    // Runtime workspace/sandbox/approval config: a persisted file wins over the
    // defaults derived from the launch directory and flags.
    let runtime_config = match RuntimeConfigManager::load(&args.data_dir)
        .map_err(|error| std::io::Error::other(format!("load runtime config: {error}")))?
    {
        Some(saved) if Path::new(&saved.workspace_root).is_dir() => saved,
        _ => RuntimeConfig {
            workspace_root: workspace.to_string_lossy().into_owned(),
            sandbox_mode: if args.no_sandbox {
                zf_server::SandboxMode::DangerFullAccess
            } else {
                zf_server::SandboxMode::WorkspaceWrite
            },
            approval_mode: if args.approve_auto {
                zf_server::ApprovalMode::Auto
            } else {
                zf_server::ApprovalMode::Ask
            },
            memory_policy: zf_server::MemoryPolicy::default(),
            compaction_strategy: zf_compaction::CompactionStrategyKind::default(),
            auto_compaction_threshold: zf_server::DEFAULT_AUTO_COMPACTION_THRESHOLD,
        },
    };
    let runtime_config_manager = RuntimeConfigManager::new(runtime_config, &args.data_dir);
    let session_meta = zf_server::sessions::SessionMetaStore::open(&args.data_dir)
        .map_err(|error| std::io::Error::other(format!("open session meta: {error}")))?;
    let devices = zf_server::DeviceStore::open(&args.data_dir)
        .map_err(|error| std::io::Error::other(format!("open device store: {error}")))?;
    let mut tools = if args.no_sandbox {
        ToolRegistry::with_builtins(workspace)
    } else {
        ToolRegistry::with_builtins_sandboxed(workspace, zf_sandbox::default_sandbox(workspace))
    }
    .map_err(|error| std::io::Error::other(format!("failed to build tools: {error}")))?;

    // Web retrieval: `zf-web` tools (cache + multi-provider fallback +
    // concurrent fetch + BM25 page search) replace the base web tools. The
    // persisted config merges with env keys and reuses a DeepSeek model key;
    // `POST /config/web` hot-swaps the live router without a restart.
    let web_config =
        zf_server::WebConfigManager::load_effective(&args.data_dir, Some(&model_config.snapshot()))
            .map_err(|error| std::io::Error::other(format!("load web config: {error}")))?;
    let web_tool_ctx = web_config.tool_context();
    for tool in zf_web::build_tools(Arc::clone(&web_tool_ctx)) {
        tools.register(tool);
    }

    // Every server-driven run gets the planner's `todo` tool and durable
    // cross-conversation memory tools (`save_memory` / `search_memory` /
    // `forget_memory`), all sharing the live policy and workspace defaults.
    let memories = Arc::new(zf_memory::FileStore::new(args.data_dir.join("memories")));
    let memory_ctx = zf_server::memory_tools::MemoryToolContext::new(Arc::clone(&memories))
        .with_runtime_config(runtime_config_manager.clone())
        .with_default_project(workspace.to_string_lossy().into_owned());
    tools.register(Arc::new(zf_planner::TodoTool::new(
        zf_core::RunId::new().0,
        Arc::new(zf_planner::MemoryManager::default()),
    )));
    tools.register(Arc::new(
        zf_server::memory_tools::SaveMemoryTool::with_context(memory_ctx.clone()),
    ));
    tools.register(Arc::new(
        zf_server::memory_tools::SearchMemoryTool::with_context(memory_ctx.clone()),
    ));
    tools.register(Arc::new(
        zf_server::memory_tools::ForgetMemoryTool::with_context(memory_ctx),
    ));

    // Every MCP server's binary tool output (browser screenshots included)
    // persists here instead of flooding the model context with base64.
    let artifacts = Arc::new(
        zf_store::LocalArtifactStore::open(args.data_dir.join("artifacts"))
            .map_err(|error| std::io::Error::other(format!("open artifact store: {error}")))?,
    );
    register_mcp_servers(&mut tools, &args.mcp, Some(Arc::clone(&artifacts))).await?;

    // Desktop computer-use tools are strictly opt-in: only `--computer-use`
    // registers them, and the shared controller backs the `/computer/*` kill
    // switch so the operator can stop them mid-run.
    let computer_use = Arc::new(
        zf_server::computer_use::ComputerUseController::new(args.computer_use)
            .with_browser(args.browser),
    );
    // The Computer Use 2.0 kernel loads `<data_dir>/computer-config.json` and
    // shares the kill switch with the legacy controller. It is always wired so
    // `GET /computer/capabilities` and `/computer/config` answer, but the
    // `desktop_vla_task` tool is only registered under `--computer-use`.
    let computer_vla = Arc::new(zf_server::computer_use::VlaRuntime::load(
        &args.data_dir,
        Arc::clone(&computer_use),
    ));
    // The AI infrastructure facade: probes local hardware, opens the
    // persistent model registry at `<data_dir>/infra-registry.json` and
    // registers the managed `local-vla` + `local-vlm` workers from
    // `<worker_root>/workers/`.
    let infra = Arc::new(
        zf_infra::InfraManager::open(&args.data_dir, worker_root)
            .map_err(|error| std::io::Error::other(format!("open ai infrastructure: {error}")))?,
    );
    computer_vla.attach_infra(Arc::clone(&infra));
    if args.computer_use {
        tools.register(Arc::new(
            zf_server::computer_use::DesktopScreenshotTool::new(
                Arc::clone(&computer_use),
                Arc::clone(&artifacts),
            ),
        ));
        tools.register(Arc::new(
            zf_server::computer_use::DesktopActionTool::new(Arc::clone(&computer_use))
                .with_vla(Arc::clone(&computer_vla)),
        ));
        tools.register(Arc::new(zf_server::computer_use::DesktopAxTreeTool::new(
            Arc::clone(&computer_vla),
        )));
        tools.register(Arc::new(
            zf_server::computer_use::DesktopBackgroundActionTool::new(Arc::clone(&computer_vla)),
        ));
        tools.register(Arc::new(zf_server::computer_use::DesktopVlaTaskTool::new(
            Arc::clone(&computer_vla),
        )));
        tools.register(Arc::new(
            zf_server::computer_use::DesktopSessionTaskTool::new(Arc::clone(&computer_vla))
                .with_infra(Arc::clone(&infra))
                .with_model_config(model_config.clone()),
        ));
    }

    // Every tool call re-reads the live runtime config: deny_all/read_only
    // modes refuse restricted tools and shell runs under the current sandbox.
    tools = zf_server::runtime_config::wrap_registry(tools, runtime_config_manager.clone());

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
        None => runtime_config_manager.policy(),
    };
    let gates = Gates {
        policy,
        approval: Some(broker.clone()),
        grants: Some(Arc::new(zf_approval::GrantStore::new())),
        ..Gates::default()
    };

    let config = Config {
        max_steps: zf_core::config::DEFAULT_MAX_STEPS,
        workspace_root: workspace.to_path_buf(),
    };

    // Bots are opened before the runner so `call_bot` can be registered on the
    // shared tool registry; the tool's state slot is bound right after the
    // AppState exists (state owns the runner that owns the registry).
    let bots = Arc::new(
        zf_server::bots::BotSupervisor::open(&args.data_dir)
            .map_err(|error| std::io::Error::other(format!("open bot supervisor: {error}")))?,
    );
    let call_bot_tool = zf_server::bots_tool::CallBotTool::new(Arc::clone(&bots));
    tools.register(call_bot_tool.clone());

    // Subagents get the registry without `task`, so delegation cannot recurse.
    let runs = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    if args.subagents {
        let (spawned, finished) =
            zf_server::child_status_hooks(&session_meta, Some(&workspace.to_string_lossy()), &runs);
        tools = install_task_tool(
            tools,
            Arc::clone(&model),
            event_log.clone(),
            checkpoints.clone(),
            config.clone(),
            Some(spawned),
            Some(finished),
        )?;
    }

    let mut runner = Runner::new(
        model,
        tools,
        event_log.clone(),
        Arc::clone(&checkpoints) as Arc<dyn CheckpointStore>,
        config,
    )
    .with_gates(gates);
    if args.streaming {
        runner = runner.with_streaming(true);
    }
    let skills_prompt = match &args.skills {
        Some(dir) => match zf_skills::load_system_prompt(dir)
            .map_err(|error| std::io::Error::other(format!("load skills: {error}")))?
        {
            Some(prompt) => Some(prompt),
            None => {
                eprintln!("--skills {}: no skills found", dir.display());
                None
            }
        },
        None => None,
    };
    // Autonomous owner-profile memory: a bounded summary rebuilt from completed
    // runs and explicit memories, injected ahead of the memory digest.
    let memory_profile = Arc::new(zf_server::memory_profile::MemoryProfileManager::open(
        &args.data_dir,
        Arc::clone(&event_log),
        Arc::clone(&memories),
        Some(model_config.clone()),
        Some(runtime_config_manager.clone()),
    ));
    // The system prompt is rebuilt at the start of every new run so newly
    // saved memories, edited AGENTS.md / CLAUDE.md files and policy changes
    // take effect without restarting the server. The layered provider also
    // carries the static prefix metadata used for prompt caching.
    let prompt_sources = zf_server::prompt_builder::PromptSources::new(
        &args.data_dir,
        workspace,
        Arc::clone(&memories),
    )
    .with_runtime_config(runtime_config_manager.clone())
    .with_memory_profile(Arc::clone(&memory_profile));
    let layered = zf_server::prompt_builder::layered_provider(prompt_sources);
    let layered: zf_runtime::LayeredSystemPromptProvider = match skills_prompt {
        Some(skills) => {
            let dynamic = Arc::clone(&layered);
            Arc::new(move || {
                let dynamic = Arc::clone(&dynamic);
                let skills = skills.clone();
                Box::pin(async move {
                    let mut assembly = dynamic().await;
                    if !assembly.prompt.is_empty() {
                        assembly.prompt.push_str("\n\n");
                    }
                    assembly.prompt.push_str(&skills);
                    assembly
                })
            })
        }
        None => layered,
    };
    runner = runner.with_layered_system_prompt_provider(layered);

    // Live auto-compaction: read the 3-strategy config and current model
    // context window on every step boundary so settings changes apply
    // immediately. The context window falls back to 128k when unset.
    let compaction_runtime = runtime_config_manager.clone();
    let compaction_model = model_config.clone();
    let auto_compaction: zf_runtime::AutoCompactionProvider = Arc::new(move || {
        let snapshot = compaction_runtime.snapshot();
        let context_window = {
            let window = compaction_model.snapshot().context_window;
            if window > 0 { window as usize } else { 128_000 }
        };
        let cfg = zf_compaction::AutoCompactionConfig {
            trigger_ratio: snapshot.auto_compaction_threshold,
            strategy: snapshot.compaction_strategy,
            ..zf_compaction::AutoCompactionConfig::default()
        };
        (cfg, context_window)
    });
    runner = runner.with_auto_compaction_provider(auto_compaction);

    let goals: Arc<dyn zf_goals::GoalStore> = Arc::new(
        zf_goals::JsonlGoalStore::open(args.data_dir.join("goals.jsonl"))
            .await
            .map_err(|error| std::io::Error::other(format!("open goal store: {error}")))?,
    );
    let schedules = Arc::new(std::sync::Mutex::new(
        zf_schedule::File::open(args.data_dir.join("schedules.jsonl"))
            .map_err(|error| std::io::Error::other(format!("open schedule store: {error}")))?,
    ));
    let watchers = zf_server::bots_watch::WatcherStateStore::open(&args.data_dir)
        .map_err(|error| std::io::Error::other(format!("open watcher state: {error}")))?;
    let teams = Arc::new(
        zf_server::teams::TeamStore::open(&args.data_dir)
            .map_err(|error| std::io::Error::other(format!("open team store: {error}")))?,
    );
    let mcp_servers = zf_server::mcp_api::McpServerStore::open(&args.data_dir)
        .map_err(|error| std::io::Error::other(format!("open mcp server store: {error}")))?;
    let relay = zf_server::relay::RelayManager::open(&args.data_dir)
        .map_err(|error| std::io::Error::other(format!("open relay config: {error}")))?;
    let state = AppState::with_services(
        Arc::new(runner),
        event_log,
        Some(broker),
        Some(Arc::new(zf_jobs::JobManager::new())),
        Some(goals),
    )
    .with_schedules(schedules)
    .with_memories(memories)
    .with_memory_profile(memory_profile)
    .with_model_config(model_config)
    .with_runtime_config(runtime_config_manager)
    .with_web_config(web_config)
    .with_relay(relay)
    .with_artifacts(artifacts)
    .with_bots(bots)
    .with_watchers(watchers)
    .with_computer_use(computer_use)
    .with_computer_vla(computer_vla)
    .with_infra(infra)
    .with_teams(teams)
    .with_mcp_servers(mcp_servers)
    .with_data_dir(&args.data_dir)
    .with_session_meta(session_meta)
    .with_devices(devices)
    .with_auth(args.require_auth)
    .with_checkpoints(checkpoints)
    .with_optional_ui_dir(args.ui_dir.clone())
    .with_runs(runs);
    call_bot_tool.bind_state(state.clone());
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(tokens: &[&str]) -> Result<Args, String> {
        Args::parse_from(tokens.iter().map(|token| token.to_string()))
    }

    #[test]
    fn defaults_keep_the_previous_behaviour() {
        let args = parse(&[]).unwrap();
        assert_eq!(args.provider, Provider::Fake);
        assert!(!args.no_sandbox);
        assert!(!args.approve_auto);
        assert!(args.skills.is_none());
        assert!(args.streaming);
        assert!(args.mcp.is_empty());
        assert!(!args.browser);
        assert!(!args.subagents);
        assert!(!args.computer_use);
        assert_eq!(args.data_dir, default_data_dir());
        if let Some(home) = zf_core::user_home_dir() {
            assert_eq!(args.data_dir, home.join(".zenforge-rs"));
        } else {
            assert_eq!(args.data_dir, PathBuf::from(".zenforge-rs"));
        }
        assert!(!parse(&["--no-streaming"]).unwrap().streaming);
        assert_eq!(
            parse(&["--data-dir", "/tmp/zf-data"]).unwrap().data_dir,
            PathBuf::from("/tmp/zf-data")
        );
    }

    #[test]
    fn computer_use_flag_parses() {
        assert!(!parse(&[]).unwrap().computer_use);
        assert!(parse(&["--computer-use"]).unwrap().computer_use);
        // Stays alongside the other opt-in flags.
        let args = parse(&["--computer-use", "--subagents"]).unwrap();
        assert!(args.computer_use);
        assert!(args.subagents);
    }

    #[test]
    fn ui_dir_flag_parses_and_is_optional() {
        let args = parse(&["--ui-dir", "/tmp/built-ui"]).unwrap();
        assert_eq!(args.ui_dir, Some(PathBuf::from("/tmp/built-ui")));
        // Without the flag the auto-detected default is used: `None` when no
        // `apps/desktop/dist` exists near the cwd or executable.
        assert_eq!(parse(&[]).unwrap().ui_dir, detect_default_ui_dir());
        assert!(parse(&["--ui-dir"]).is_err());
    }

    #[test]
    fn browser_flag_appends_the_playwright_mcp_server() {
        let args = parse(&["--browser"]).unwrap();
        assert!(args.browser);
        assert_eq!(args.mcp, vec![playwright_mcp_command()]);
        assert_eq!(args.mcp[0].last().map(String::as_str), Some("--headless"));

        // An explicit --mcp server stays alongside the browser server.
        let both = parse(&["--mcp", "bun", "server-b", "--", "--browser"]).unwrap();
        assert_eq!(both.mcp.len(), 2);
        assert_eq!(both.mcp[0], vec!["bun".to_string(), "server-b".to_string()]);
        assert_eq!(both.mcp[1], playwright_mcp_command());
    }

    #[tokio::test]
    async fn register_mcp_servers_persists_image_content_into_the_artifact_store() {
        // The fake server answers one tools/call with a base64 image block.
        const IMAGE_TOOL_SERVER: &str = r#"while IFS= read -r line; do
  case "$line" in
    *'"id":1'*)
      printf '%s
' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"0.0.0"}}}'
      ;;
    *'"id":2'*)
      printf '%s
' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"screenshot","description":"Shoot","inputSchema":{"type":"object"}}]}}'
      ;;
    *'"id":3'*)
      printf '%s
' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"shot: "},{"type":"image","data":"aGVsbG8=","mimeType":"image/png"}]}}'
      ;;
  esac
done
"#;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("image-mcp.sh");
        std::fs::write(&script, IMAGE_TOOL_SERVER).unwrap();
        let artifacts =
            Arc::new(zf_store::LocalArtifactStore::open(dir.path().join("artifacts")).unwrap());

        let mut registry = ToolRegistry::new();
        let count = register_mcp_servers(
            &mut registry,
            &[vec!["/bin/sh".to_string(), script.display().to_string()]],
            Some(Arc::clone(&artifacts)),
        )
        .await
        .unwrap();
        assert_eq!(count, 1);

        let text = registry
            .get("sh.screenshot")
            .unwrap()
            .call(serde_json::json!({}))
            .await
            .unwrap();
        assert!(text.contains("shot: "), "{text}");
        assert!(text.contains("[artifact:image id=art_"), "{text}");
        assert!(text.contains("mime=image/png bytes=5]"), "{text}");
        assert!(!text.contains("aGVsbG8="), "{text}");

        let stored = artifacts.list(None).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].mime_type, "image/png");
        let (_, bytes) = artifacts.read_bytes(&stored[0].id).unwrap().unwrap();
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn new_flags_parse() {
        let args = parse(&[
            "--skills",
            "/tmp/skills",
            "--streaming",
            "--subagents",
            "--no-sandbox",
        ])
        .unwrap();
        assert_eq!(args.skills.as_deref(), Some(Path::new("/tmp/skills")));
        assert!(args.streaming);
        assert!(args.subagents);
        assert!(args.no_sandbox);
    }

    #[test]
    fn mcp_groups_split_on_double_dash() {
        let args = parse(&[
            "--mcp",
            "npx",
            "-y",
            "server-a",
            "--",
            "--mcp",
            "--",
            "bun",
            "server-b",
            "--",
            "--streaming",
        ])
        .unwrap();
        assert_eq!(
            args.mcp,
            vec![
                vec!["npx".to_string(), "-y".to_string(), "server-a".to_string()],
                vec!["bun".to_string(), "server-b".to_string()],
            ]
        );
        assert!(args.streaming);
    }

    #[test]
    fn mcp_without_a_command_is_rejected() {
        assert!(parse(&["--mcp"]).is_err());
        assert!(parse(&["--mcp", "--"]).is_err());
    }

    #[test]
    fn server_label_is_the_program_file_name() {
        assert_eq!(server_label("npx"), "npx");
        assert_eq!(server_label("/usr/local/bin/my-server"), "my-server");
    }

    /// A minimal newline-delimited MCP server: it answers the initialize
    /// exchange (id 1) and `tools/list` (id 2) with one scripted tool.
    const FAKE_MCP_SERVER: &str = r#"while IFS= read -r line; do
  case "$line" in
    *'"id":1'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"0.0.0"}}}'
      ;;
    *'"id":2'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"Echo","inputSchema":{"type":"object"}}]}}'
      ;;
  esac
done
"#;

    #[tokio::test]
    async fn mcp_servers_are_spawned_and_their_tools_registered() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-mcp.sh");
        std::fs::write(&script, FAKE_MCP_SERVER).unwrap();

        let mut registry = ToolRegistry::new();
        let count = register_mcp_servers(
            &mut registry,
            &[vec!["/bin/sh".to_string(), script.display().to_string()]],
            None,
        )
        .await
        .unwrap();

        assert_eq!(count, 1);
        assert_eq!(registry.names(), vec!["sh.echo"]);
        let echo = registry.get("sh.echo").expect("sh.echo is registered");
        assert_eq!(echo.description(), "Echo");
    }

    #[tokio::test]
    async fn task_tool_is_added_on_top_of_every_base_tool() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), "hi\n").unwrap();
        let base = ToolRegistry::with_builtins(dir.path()).unwrap();
        let base_names: Vec<String> = base.names().into_iter().map(str::to_string).collect();
        assert!(!base_names.is_empty());

        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let outer = install_task_tool(
            base,
            Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text("ok")])),
            event_log,
            Arc::new(zf_store::MemoryCheckpointStore::default()),
            Config {
                max_steps: 2,
                workspace_root: dir.path().to_path_buf(),
            },
            None,
            None,
        )
        .unwrap();

        let names: Vec<String> = outer.names().into_iter().map(str::to_string).collect();
        for name in &base_names {
            assert!(names.contains(name), "missing base tool {name}");
        }
        assert!(names.contains(&"task".to_string()));
        assert!(names.contains(&"team_run".to_string()));
        assert_eq!(names.len(), base_names.len() + 2);

        let task = outer.get("task").expect("task tool is registered");
        let schema = task.parameters_schema();
        let enum_specs: Vec<&str> = schema["properties"]["spec"]["enum"]
            .as_array()
            .expect("spec enum must be an array")
            .iter()
            .map(|value| value.as_str().expect("spec names are strings"))
            .collect();
        assert_eq!(
            enum_specs,
            vec!["coder", "helper", "researcher", "reviewer"]
        );
    }
}
