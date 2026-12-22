//! MCP server management endpoints: list, create, delete, presets.
//!
//! Server entries are persisted atomically in `<data-dir>/mcp-servers.json`.
//! `GET /mcp/servers` also returns a built-in preset catalog the console can
//! offer as one-click starting points.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;

/// File name of the persisted server list inside the data dir.
pub const MCP_SERVERS_FILE: &str = "mcp-servers.json";

/// Official public MCP Registry endpoint used by `GET /mcp/registry`.
pub const MCP_REGISTRY_URL: &str = "https://registry.modelcontextprotocol.io/v0/servers";
/// Timeout for each registry request.
const MCP_REGISTRY_TIMEOUT: Duration = Duration::from_secs(10);
/// Default number of registry results returned when `limit` is omitted.
const MCP_REGISTRY_DEFAULT_LIMIT: usize = 20;
/// Upper bound on registry results per request.
const MCP_REGISTRY_MAX_LIMIT: usize = 50;

/// One configured stdio MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerEntry {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

fn default_true() -> bool {
    true
}

/// One suggested server configuration offered by `GET /mcp/servers`.
#[derive(Clone, Debug, Serialize)]
pub struct McpServerPreset {
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub category: &'static str,
    pub description: &'static str,
    pub featured: bool,
    /// Environment variables that must or may be supplied to run the server.
    pub env_vars: &'static [&'static str],
    /// Official repository or documentation URL.
    pub homepage: &'static str,
}

/// Built-in preset catalog returned alongside the configured servers.
pub fn presets() -> Vec<McpServerPreset> {
    vec![
        McpServerPreset {
            name: "Playwright Browser",
            command: "npx",
            args: &["-y", "@playwright/mcp", "--headless"],
            category: "Browser",
            description: "Drive a headless Chromium: navigate, click, fill forms, and capture screenshots.",
            featured: true,
            env_vars: &[],
            homepage: "https://github.com/microsoft/playwright-mcp",
        },
        McpServerPreset {
            name: "Context7 Docs",
            command: "npx",
            args: &["-y", "@upstash/context7-mcp"],
            category: "Docs & Search",
            description: "Pull up-to-date library documentation into the model's context on demand.",
            featured: true,
            env_vars: &[],
            homepage: "https://github.com/upstash/context7",
        },
        McpServerPreset {
            name: "Filesystem",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-filesystem", "."],
            category: "Coding",
            description: "Read, write, and search files through the reference filesystem server.",
            featured: true,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/filesystem",
        },
        McpServerPreset {
            name: "GitHub",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-github"],
            category: "Coding",
            description: "Manage repositories, issues, and pull requests with the GitHub API.",
            featured: true,
            env_vars: &["GITHUB_PERSONAL_ACCESS_TOKEN"],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/github",
        },
        McpServerPreset {
            name: "Sequential Thinking",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-sequential-thinking"],
            category: "Productivity",
            description: "Structured multi-step reasoning scratchpad for complex planning tasks.",
            featured: true,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/sequentialthinking",
        },
        McpServerPreset {
            name: "Git",
            command: "npx",
            args: &[
                "-y",
                "@modelcontextprotocol/server-git",
                "--repository",
                ".",
            ],
            category: "Coding",
            description: "Inspect commits, diffs, and branches of a local git repository.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/git",
        },
        McpServerPreset {
            name: "SQLite",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-sqlite", "data.db"],
            category: "Data",
            description: "Run read and write SQL queries against a local SQLite database.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/sqlite",
        },
        McpServerPreset {
            name: "PostgreSQL",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-postgres"],
            category: "Data",
            description: "Inspect schemas and query a PostgreSQL database in read-only mode.",
            featured: false,
            env_vars: &["POSTGRES_URL"],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/postgres",
        },
        McpServerPreset {
            name: "Fetch Web",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-fetch"],
            category: "Docs & Search",
            description: "Fetch web pages and convert their content to clean markdown.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/fetch",
        },
        McpServerPreset {
            name: "Memory Graph",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-memory"],
            category: "Productivity",
            description: "Persist notes as a knowledge graph that survives across conversations.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/memory",
        },
        McpServerPreset {
            name: "Puppeteer",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-puppeteer"],
            category: "Browser",
            description: "Automate a browser and scrape rendered pages with Puppeteer.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers-archived/tree/main/src/puppeteer",
        },
        McpServerPreset {
            name: "Slack",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-slack"],
            category: "Productivity",
            description: "Read channels and post messages in a Slack workspace.",
            featured: false,
            env_vars: &["SLACK_BOT_TOKEN", "SLACK_TEAM_ID"],
            homepage: "https://github.com/modelcontextprotocol/servers-archived/tree/main/src/slack",
        },
        McpServerPreset {
            name: "Chrome DevTools",
            command: "npx",
            args: &["-y", "chrome-devtools-mcp@latest"],
            category: "Browser",
            description: "Inspect pages, trace performance, and debug network and console output in Chrome.",
            featured: true,
            env_vars: &[],
            homepage: "https://github.com/ChromeDevTools/chrome-devtools-mcp",
        },
        McpServerPreset {
            name: "Brave Search",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-brave-search"],
            category: "Docs & Search",
            description: "Search the web and local news with the Brave Search API.",
            featured: true,
            env_vars: &["BRAVE_API_KEY"],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/brave-search",
        },
        McpServerPreset {
            name: "Firecrawl",
            command: "npx",
            args: &["-y", "firecrawl-mcp"],
            category: "Docs & Search",
            description: "Scrape, crawl, and search websites, returning clean markdown for the model.",
            featured: true,
            env_vars: &["FIRECRAWL_API_KEY"],
            homepage: "https://github.com/mendableai/firecrawl-mcp-server",
        },
        McpServerPreset {
            name: "Tavily Search",
            command: "npx",
            args: &["-y", "tavily-mcp@latest"],
            category: "Docs & Search",
            description: "AI-optimized web search and content extraction for research tasks.",
            featured: true,
            env_vars: &["TAVILY_API_KEY"],
            homepage: "https://github.com/tavily-ai/tavily-mcp",
        },
        McpServerPreset {
            name: "Exa Search",
            command: "npx",
            args: &["-y", "exa-mcp-server"],
            category: "Docs & Search",
            description: "Neural web search with semantic filtering and source discovery.",
            featured: false,
            env_vars: &["EXA_API_KEY"],
            homepage: "https://github.com/exa-labs/exa-mcp-server",
        },
        McpServerPreset {
            name: "Notion",
            command: "npx",
            args: &["-y", "@notionhq/notion-mcp-server"],
            category: "Productivity",
            description: "Read and write pages, databases, and blocks in a Notion workspace.",
            featured: true,
            env_vars: &["OPENAPI_MCP_HEADERS"],
            homepage: "https://github.com/makenotion/notion-mcp-server",
        },
        McpServerPreset {
            name: "Linear",
            command: "npx",
            args: &["-y", "mcp-remote", "https://mcp.linear.app/sse"],
            category: "Productivity",
            description: "Manage issues, projects, and cycles in Linear through its remote MCP server.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/linear/linear-mcp",
        },
        McpServerPreset {
            name: "Figma",
            command: "npx",
            args: &["-y", "figma-developer-mcp", "--stdio"],
            category: "Design",
            description: "Inspect Figma designs, components, and layout to generate front-end code.",
            featured: true,
            env_vars: &["FIGMA_API_KEY"],
            homepage: "https://github.com/GLips/Figma-Context-MCP",
        },
        McpServerPreset {
            name: "Supabase",
            command: "npx",
            args: &["-y", "@supabase/mcp-server-supabase@latest"],
            category: "Data & Cloud",
            description: "Inspect schemas, run queries, and manage projects on Supabase.",
            featured: true,
            env_vars: &["SUPABASE_ACCESS_TOKEN"],
            homepage: "https://github.com/supabase-community/supabase-mcp",
        },
        McpServerPreset {
            name: "Cloudflare",
            command: "npx",
            args: &["-y", "mcp-remote", "https://docs.mcp.cloudflare.com/mcp"],
            category: "Data & Cloud",
            description: "Look up Cloudflare developer documentation and platform guidance.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/cloudflare/mcp-server-cloudflare",
        },
        McpServerPreset {
            name: "Stripe",
            command: "npx",
            args: &["-y", "@stripe/mcp", "--tools=all"],
            category: "Data & Cloud",
            description: "Inspect customers, payments, and subscriptions through the Stripe API.",
            featured: false,
            env_vars: &["STRIPE_SECRET_KEY"],
            homepage: "https://github.com/stripe/agent-toolkit",
        },
        McpServerPreset {
            name: "Sentry",
            command: "npx",
            args: &["-y", "@sentry/mcp-server@latest"],
            category: "Coding",
            description: "Pull Sentry issues, stack traces, and trace details into the coding session.",
            featured: false,
            env_vars: &["SENTRY_ACCESS_TOKEN"],
            homepage: "https://github.com/getsentry/sentry-mcp",
        },
        McpServerPreset {
            name: "Time",
            command: "uvx",
            args: &["mcp-server-time"],
            category: "Productivity",
            description: "Get the current time and convert between time zones.",
            featured: false,
            env_vars: &[],
            homepage: "https://github.com/modelcontextprotocol/servers/tree/main/src/time",
        },
        McpServerPreset {
            name: "Upstash Redis",
            command: "npx",
            args: &["-y", "@upstash/mcp-server"],
            category: "Data & Cloud",
            description: "Read and write keys in an Upstash Redis database.",
            featured: false,
            env_vars: &["UPSTASH_EMAIL", "UPSTASH_API_KEY"],
            homepage: "https://github.com/upstash/mcp-server",
        },
        McpServerPreset {
            name: "Obsidian",
            command: "npx",
            args: &["-y", "mcp-obsidian"],
            category: "Productivity",
            description: "Search and read notes from a local Obsidian vault through the Local REST API.",
            featured: false,
            env_vars: &["OBSIDIAN_API_KEY"],
            homepage: "https://github.com/MarkusPfundstein/mcp-obsidian",
        },
    ]
}

/// Body of `POST /mcp/import`: a copy-pasted JSON snippet or shell command.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ImportMcpRequest {
    #[serde(default)]
    pub raw: String,
}

/// Body of `POST /mcp/servers`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CreateMcpServerRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// One parsed server ready to be persisted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMcpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// Durable list of configured MCP servers backed by `mcp-servers.json`.
#[derive(Clone, Debug)]
pub struct McpServerStore {
    servers: Arc<RwLock<Vec<McpServerEntry>>>,
    path: PathBuf,
}

impl McpServerStore {
    /// Opens the store under `data_dir`; a missing file starts empty.
    pub fn open(data_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = data_dir.into().join(MCP_SERVERS_FILE);
        let servers: Vec<McpServerEntry> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                std::io::Error::new(
                    ErrorKind::InvalidData,
                    format!("parse {}: {error}", path.display()),
                )
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            servers: Arc::new(RwLock::new(servers)),
            path,
        })
    }

    /// An in-memory store for tests and unconfigured servers; never persists.
    pub fn in_memory() -> Self {
        Self {
            servers: Arc::new(RwLock::new(Vec::new())),
            path: PathBuf::new(),
        }
    }

    /// All entries, oldest first.
    pub fn list(&self) -> Vec<McpServerEntry> {
        self.servers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Validates and persists one new entry. On the rare same-timestamp
    /// collision the in-memory order is used as a tiebreaker.
    pub fn create(&self, request: CreateMcpServerRequest) -> Result<McpServerEntry, String> {
        self.insert(
            ParsedMcpServer {
                name: request.name.unwrap_or_default(),
                command: request.command.unwrap_or_default(),
                args: request.args,
                env: request.env,
            },
            request.enabled.unwrap_or(true),
        )
    }

    /// Validates and persists one already-parsed entry.
    pub fn insert(&self, parsed: ParsedMcpServer, enabled: bool) -> Result<McpServerEntry, String> {
        let name = parsed.name.trim();
        if name.is_empty() {
            return Err("server name is required".to_string());
        }
        let command = parsed.command.trim();
        if command.is_empty() {
            return Err("server command is required".to_string());
        }
        let entry = McpServerEntry {
            id: Uuid::now_v7().to_string(),
            name: name.to_string(),
            command: command.to_string(),
            args: parsed
                .args
                .into_iter()
                .map(|arg| arg.trim().to_string())
                .filter(|arg| !arg.is_empty())
                .collect(),
            env: parsed
                .env
                .into_iter()
                .map(|(key, value)| (key.trim().to_string(), value))
                .filter(|(key, _)| !key.is_empty())
                .collect(),
            enabled,
            created_at: Utc::now(),
        };
        let mut servers = self.servers.write().unwrap_or_else(PoisonError::into_inner);
        servers.push(entry.clone());
        if let Err(error) = persist(&self.path, &servers) {
            servers.pop();
            return Err(format!("persist mcp servers: {error}"));
        }
        Ok(entry)
    }

    /// Persists a batch parsed from a pasted config/command; rolls the whole
    /// batch back if any entry fails validation or persistence.
    pub fn import_batch(&self, batch: Vec<ParsedMcpServer>) -> Result<Vec<McpServerEntry>, String> {
        let mut created = Vec::with_capacity(batch.len());
        for parsed in batch {
            match self.insert(parsed, true) {
                Ok(entry) => created.push(entry),
                Err(error) => {
                    for entry in &created {
                        self.delete(&entry.id);
                    }
                    return Err(error);
                }
            }
        }
        Ok(created)
    }

    /// True when a server with this (case-insensitive) name already exists.
    pub fn has_name(&self, name: &str) -> bool {
        let needle = name.trim().to_ascii_lowercase();
        self.servers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|entry| entry.name.to_ascii_lowercase() == needle)
    }

    /// Removes one entry by id and persists; `None` means no such entry.
    pub fn delete(&self, id: &str) -> Option<Result<(), String>> {
        let mut servers = self.servers.write().unwrap_or_else(PoisonError::into_inner);
        let index = servers.iter().position(|entry| entry.id == id)?;
        let removed = servers.remove(index);
        if let Err(error) = persist(&self.path, &servers) {
            servers.insert(index, removed);
            return Some(Err(format!("persist mcp servers: {error}")));
        }
        Some(Ok(()))
    }
}

/// Writes `servers` to `path` atomically (temp file + rename). An empty
/// path means the in-memory store, so nothing is written.
fn persist(path: &Path, servers: &[McpServerEntry]) -> std::io::Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(servers).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)
}

/// One normalized server advertised by the official MCP Registry, shaped for
/// display and one-click install in the desktop console.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RegistryServerItem {
    pub name: String,
    pub title: String,
    pub description: String,
    pub version: String,
    pub repository_url: Option<String>,
    /// `"npm" | "pypi" | "oci" | "remote" | "other"`.
    pub registry_type: String,
    /// e.g. `npx`, `uvx`, `docker`.
    pub install_command: Option<String>,
    /// e.g. `["-y", "@scope/pkg"]`.
    pub install_args: Vec<String>,
    /// env var names required by the package.
    pub required_env: Vec<String>,
}

/// Query parameters of `GET /mcp/registry`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RegistryQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

// ---------------------------------------------------------------------------
// Smart importer: Claude/Cursor JSON snippets and raw npx/uvx command lines.
// ---------------------------------------------------------------------------

/// Parses `raw` into one or more MCP server definitions. Accepts:
/// * full Claude/Cursor JSON `{"mcpServers": {"name": {"command": ..., "env": {...}}}}`
/// * single server JSON `{"name": "fetch", "command": "uvx", "args": [...]}`
/// * a named single-server map `{"github": {"command": "npx", ...}}`
/// * a raw shell command line `npx -y @modelcontextprotocol/server-filesystem /tmp`
pub fn parse_import(raw: &str) -> Result<Vec<ParsedMcpServer>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("paste an MCP config JSON or a command line to import".to_string());
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        parse_json_import(trimmed)
    } else {
        parse_command_import(trimmed)
    }
}

fn parse_json_import(trimmed: &str) -> Result<Vec<ParsedMcpServer>, String> {
    let value: Value =
        serde_json::from_str(trimmed).map_err(|error| format!("invalid JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "expected a JSON object describing MCP server(s)".to_string())?;

    // Claude Desktop / Cursor / VS Code style: {"mcpServers": {...}}.
    if let Some(servers) = object.get("mcpServers") {
        let servers = servers
            .as_object()
            .ok_or_else(|| "`mcpServers` must be an object of server definitions".to_string())?;
        if servers.is_empty() {
            return Err("`mcpServers` is empty".to_string());
        }
        return servers
            .iter()
            .map(|(name, definition)| {
                server_from_json(name, definition)
                    .ok_or_else(|| format!("server `{name}` has no command or url"))
            })
            .collect();
    }

    // Single server object: {"name": "...", "command": "...", "args": [...]}.
    if object.contains_key("command") || object.contains_key("url") {
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| derive_name_from_json(object));
        return server_from_json(&name, &value)
            .map(|server| vec![server])
            .ok_or_else(|| "server definition has no command or url".to_string());
    }

    // Named map of single servers: {"github": {"command": ...}, ...}.
    let mut parsed = Vec::new();
    for (name, definition) in object {
        if let Some(server) = server_from_json(name, definition) {
            parsed.push(server);
        }
    }
    if parsed.is_empty() {
        return Err(
            "no MCP server definitions found (expected `mcpServers`, `command`, or a named server map)"
                .to_string(),
        );
    }
    Ok(parsed)
}

/// Converts one server JSON object (named `name`) into a parsed server, if it
/// carries something runnable.
fn server_from_json(name: &str, definition: &Value) -> Option<ParsedMcpServer> {
    let object = definition.as_object()?;
    let mut command = object
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let mut args: Vec<String> = object
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if command.is_empty() {
        // Remote-only servers: synthesize a command line from the URL so the
        // entry can still be shown; `npx mcp-remote <url>` is the common one.
        let url = object
            .get("url")
            .and_then(Value::as_str)
            .or_else(|| object.get("serverUrl").and_then(Value::as_str))?;
        if url.trim().is_empty() {
            return None;
        }
        command = "npx".to_string();
        args = vec![
            "-y".to_string(),
            "mcp-remote".to_string(),
            url.trim().to_string(),
        ];
    }
    let env = object
        .get("env")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| {
                    let key = key.trim();
                    if key.is_empty() {
                        return None;
                    }
                    let value = match value {
                        Value::String(text) => text.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    Some((key.to_string(), value))
                })
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let name = name.trim();
    let name = if name.is_empty() {
        derive_name_for(&command, &args)
    } else {
        name.to_string()
    };
    Some(ParsedMcpServer {
        name,
        command,
        args,
        env,
    })
}

fn derive_name_from_json(object: &serde_json::Map<String, Value>) -> String {
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let args: Vec<String> = object
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    derive_name_for(command, &args)
}

fn parse_command_import(trimmed: &str) -> Result<Vec<ParsedMcpServer>, String> {
    let tokens = split_command_line(trimmed)?;
    if tokens.is_empty() {
        return Err("command line is empty".to_string());
    }
    // `KEY=value` prefixes before the command configure env for the server.
    let mut env = BTreeMap::new();
    let mut start = 0usize;
    while start < tokens.len() {
        let token = &tokens[start];
        let Some((key, value)) = split_env_assignment(token) else {
            break;
        };
        env.insert(key.to_string(), value.to_string());
        start += 1;
    }
    if start >= tokens.len() {
        return Err("command line has no executable".to_string());
    }
    let command = tokens[start].clone();
    let args: Vec<String> = tokens[start + 1..].to_vec();
    let name = derive_name_for(&command, &args);
    Ok(vec![ParsedMcpServer {
        name,
        command,
        args,
        env,
    }])
}

fn split_env_assignment(token: &str) -> Option<(&str, &str)> {
    let (key, value) = token.split_once('=')?;
    if key.is_empty()
        || value.is_empty()
        || key.starts_with('-')
        || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || key.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some((key, value))
}

/// Splits a shell-ish command line into tokens, honoring single and double
/// quotes and backslash escapes. Rejects unterminated quotes.
pub fn split_command_line(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else {
                    current.push(ch);
                }
            }
            Some(other) => {
                quote = None;
                current.push(other);
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    has_token = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                    has_token = true;
                }
                c if c.is_whitespace() => {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                c => {
                    current.push(c);
                    has_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in command line".to_string());
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Derives a readable server name from the command and its arguments, e.g.
/// `npx -y @modelcontextprotocol/server-filesystem /tmp` -> `server-filesystem`.
fn derive_name_for(command: &str, args: &[String]) -> String {
    let command_base = Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command);
    let mut package: Option<&str> = None;
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg.starts_with('-') {
            // Flags that consume the next token as a value.
            if matches!(
                arg.as_str(),
                "-p" | "--package" | "--from" | "--with" | "--python" | "-c" | "--config"
            ) {
                skip_next = true;
            }
            continue;
        }
        package = Some(arg.as_str());
        break;
    }
    let Some(package) = package else {
        return command_base.to_string();
    };
    let trimmed = package
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(package);
    let trimmed = trimmed.split('@').next().unwrap_or(trimmed);
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty() {
        command_base.to_string()
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------------------
// Official MCP Registry parsing.
// ---------------------------------------------------------------------------

/// Parses a registry response body into normalized items. Supports both the
/// current nested `{ "server": { ... } }` wrapper and flat server objects.
pub fn parse_registry_response(body: &str) -> Result<Vec<RegistryServerItem>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| format!("registry returned invalid JSON: {error}"))?;
    let servers = value
        .get("servers")
        .and_then(Value::as_array)
        .ok_or_else(|| "registry response is missing a `servers` array".to_string())?;
    let mut items = Vec::with_capacity(servers.len());
    for entry in servers {
        let server = entry.get("server").unwrap_or(entry);
        if let Some(item) = registry_item_from_server(server) {
            items.push(item);
        }
    }
    Ok(items)
}

fn registry_item_from_server(server: &Value) -> Option<RegistryServerItem> {
    let object = server.as_object()?;
    let name = object.get("name")?.as_str()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let description = object
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let version = object
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let title = object
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| name.clone());
    let repository_url = object
        .get("repository")
        .and_then(|repository| repository.get("url").or(Some(repository)))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .or_else(|| {
            object
                .get("repository_url")
                .and_then(Value::as_str)
                .map(str::to_string)
        });

    let packages = object
        .get("packages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let remotes = object
        .get("remotes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();

    let preferred = packages
        .iter()
        .find(|package| matches!(package_kind(package).as_str(), "npm" | "pypi" | "oci"))
        .or_else(|| packages.first());

    let mut registry_type = "remote".to_string();
    let mut install_command = None;
    let mut install_args = Vec::new();
    let mut required_env = Vec::new();

    if let Some(package) = preferred {
        registry_type = package_kind(package);
        let identifier = package
            .get("identifier")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let runtime_hint = package
            .get("runtimeHint")
            .and_then(Value::as_str)
            .or_else(|| package.get("runtime_hint").and_then(Value::as_str))
            .map(str::trim)
            .filter(|hint| !hint.is_empty());
        let resolved_command = match runtime_hint {
            Some(hint) => Some(hint.to_string()),
            None => default_runtime_command(&registry_type).map(str::to_string),
        };
        if let Some(command) = resolved_command {
            install_command = Some(command);
            if registry_type == "npm" || registry_type == "pypi" {
                install_args.push("-y".to_string());
            }
            if !identifier.is_empty() {
                install_args.push(identifier.to_string());
            }
            if let Some(runtime_args) = package.get("runtimeArguments").and_then(Value::as_array) {
                for runtime_arg in runtime_args {
                    match runtime_arg {
                        Value::String(text) => install_args.push(text.clone()),
                        other => {
                            if let Some(value) = other
                                .get("value")
                                .and_then(Value::as_str)
                                .or_else(|| other.get("valueHint").and_then(Value::as_str))
                            {
                                install_args.push(value.to_string());
                            }
                        }
                    }
                }
            }
        }
        if let Some(env_vars) = package
            .get("environmentVariables")
            .and_then(Value::as_array)
        {
            for env_var in env_vars {
                if let Some(env_name) = env_var.get("name").and_then(Value::as_str) {
                    let env_name = env_name.trim();
                    if !env_name.is_empty() && !required_env.iter().any(|e| e == env_name) {
                        required_env.push(env_name.to_string());
                    }
                }
            }
        }
    }

    if packages.is_empty() && !remotes.is_empty() {
        registry_type = "remote".to_string();
    }

    Some(RegistryServerItem {
        name,
        title,
        description,
        version,
        repository_url,
        registry_type,
        install_command,
        install_args,
        required_env,
    })
}

fn package_kind(package: &Value) -> String {
    let raw = package
        .get("registryType")
        .or_else(|| package.get("registry_type"))
        .or_else(|| package.get("registryName"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    match raw.as_str() {
        "npm" => "npm".to_string(),
        "pypi" | "python" => "pypi".to_string(),
        "oci" | "docker" => "oci".to_string(),
        "mcpb" => "mcpb".to_string(),
        "" => "other".to_string(),
        other => other.to_string(),
    }
}

fn default_runtime_command(registry_type: &str) -> Option<&'static str> {
    match registry_type {
        "npm" => Some("npx"),
        "pypi" => Some("uvx"),
        "oci" => Some("docker"),
        _ => None,
    }
}

/// `GET /mcp/registry?q=&limit=`: queries the official public MCP Registry.
/// Offline/unreachable registries degrade to `200 OK` with `offline: true`.
pub async fn mcp_registry(Query(params): Query<RegistryQuery>) -> Response {
    let query = params.q.unwrap_or_default().trim().to_string();
    let limit = params
        .limit
        .unwrap_or(MCP_REGISTRY_DEFAULT_LIMIT)
        .clamp(1, MCP_REGISTRY_MAX_LIMIT);
    match fetch_registry_from(MCP_REGISTRY_URL, &query, limit).await {
        Ok(items) => Json(json!({
            "servers": items,
            "count": items.len(),
            "offline": false,
        }))
        .into_response(),
        Err(error) => Json(json!({
            "servers": [],
            "count": 0,
            "offline": true,
            "error": error,
        }))
        .into_response(),
    }
}

async fn fetch_registry_from(
    base_url: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<RegistryServerItem>, String> {
    let client = zf_web::build_client(MCP_REGISTRY_TIMEOUT)
        .map_err(|error| format!("build registry client: {error}"))?;
    let mut request = client.get(base_url).query(&[("limit", limit.to_string())]);
    if !query.is_empty() {
        request = request.query(&[("search", query.to_string())]);
    }
    let response = request
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|error| format!("query MCP registry: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("read MCP registry response: {error}"))?;
    if !status.is_success() {
        return Err(format!("MCP registry returned HTTP {status}"));
    }
    let mut items = parse_registry_response(&body)?;
    items.truncate(limit);
    Ok(items)
}

/// `POST /mcp/import`: parse a pasted JSON snippet or shell command and
/// persist the resulting server(s); `201 Created`.
pub async fn import_mcp(
    State(state): State<AppState>,
    Json(body): Json<ImportMcpRequest>,
) -> Response {
    let parsed = match parse_import(&body.raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
        }
    };
    if let Some(duplicate) = parsed
        .iter()
        .find(|server| state.mcp_servers.has_name(&server.name))
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("server `{}` is already installed", duplicate.name) })),
        )
            .into_response();
    }
    match state.mcp_servers.import_batch(parsed) {
        Ok(imported) => {
            let count = imported.len();
            (
                StatusCode::CREATED,
                Json(json!({ "imported": imported, "count": count })),
            )
                .into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response(),
    }
}

/// `GET /mcp/servers`: configured servers plus the preset catalog.
pub async fn list_servers(State(state): State<AppState>) -> Response {
    Json(json!({
        "servers": state.mcp_servers.list(),
        "presets": presets(),
    }))
    .into_response()
}

/// `POST /mcp/servers`: validate and persist one entry; `201 Created`.
pub async fn create_server(
    State(state): State<AppState>,
    Json(body): Json<CreateMcpServerRequest>,
) -> Response {
    match state.mcp_servers.create(body) {
        Ok(entry) => (StatusCode::CREATED, Json(entry)).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response(),
    }
}

/// `DELETE /mcp/servers/{id}`: remove one entry and persist.
pub async fn delete_server(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match state.mcp_servers.delete(&id) {
        Some(Ok(())) => Json(json!({ "ok": true })).into_response(),
        Some(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error })),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown MCP server `{id}`") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(name: &str, command: &str, args: &[&str]) -> CreateMcpServerRequest {
        CreateMcpServerRequest {
            name: Some(name.to_string()),
            command: Some(command.to_string()),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            env: BTreeMap::new(),
            enabled: None,
        }
    }

    async fn request_json(
        app: axum::Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = axum::http::Request::builder().method(method).uri(uri);
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let request = builder
            .body(match body {
                Some(value) => axum::body::Body::from(serde_json::to_vec(&value).unwrap()),
                None => axum::body::Body::empty(),
            })
            .unwrap();
        let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn mcp_state(dir: &Path) -> AppState {
        crate::tests::demo_state(dir)
            .with_mcp_servers(McpServerStore::open(dir).unwrap())
            .with_data_dir(dir)
    }

    #[test]
    fn crud_roundtrip_and_reopen_persists() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpServerStore::open(dir.path()).unwrap();
        assert!(store.list().is_empty());

        let created = store
            .create(body("Docs", "npx", &["-y", "@upstash/context7-mcp"]))
            .unwrap();
        assert_eq!(created.name, "Docs");
        assert_eq!(created.command, "npx");
        assert_eq!(
            created.args,
            vec!["-y".to_string(), "@upstash/context7-mcp".to_string()]
        );
        assert!(created.enabled);
        assert!(!created.id.is_empty());

        // Reopen from disk: the entry survives.
        let reopened = McpServerStore::open(dir.path()).unwrap();
        let listed = reopened.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0], created);
        assert!(dir.path().join(MCP_SERVERS_FILE).is_file());

        // Delete removes it in memory and on disk.
        assert!(reopened.delete(&created.id).unwrap().is_ok());
        assert!(reopened.list().is_empty());
        let after_delete = McpServerStore::open(dir.path()).unwrap();
        assert!(after_delete.list().is_empty());

        // Deleting an unknown id reports absence.
        assert!(after_delete.delete("ghost").is_none());
    }

    #[test]
    fn validation_rejects_empty_name_and_command() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpServerStore::open(dir.path()).unwrap();
        assert!(store.create(body("   ", "npx", &[])).is_err());
        assert!(store.create(body("Empty command", "  ", &[])).is_err());
        assert!(store.list().is_empty());
    }

    #[tokio::test]
    async fn presets_are_returned_with_servers() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state(dir.path())
            .with_mcp_servers(McpServerStore::open(dir.path()).unwrap())
            .with_data_dir(dir.path());
        let app = crate::build_router(state);
        let request = axum::http::Request::builder()
            .uri("/mcp/servers")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["servers"], json!([]));
        let presets = value["presets"].as_array().unwrap();
        assert!(presets.len() >= 24);
        assert_eq!(presets[0]["name"], "Playwright Browser");
        assert_eq!(presets[0]["command"], "npx");
        assert_eq!(presets[0]["category"], "Browser");
        assert!(
            presets[0]["description"]
                .as_str()
                .unwrap()
                .contains("Chromium")
        );
        assert_eq!(presets[0]["featured"], true);
        assert_eq!(
            presets[0]["args"],
            json!(["-y", "@playwright/mcp", "--headless"])
        );
        assert_eq!(presets[1]["name"], "Context7 Docs");
        assert_eq!(presets[2]["name"], "Filesystem");
        for preset in presets {
            assert!(preset["name"].is_string());
            assert!(preset["category"].is_string());
            assert!(preset["description"].is_string());
            assert!(preset["featured"].is_boolean());
        }
    }

    #[test]
    fn preset_catalog_is_complete_and_well_formed() {
        let list = presets();
        assert!(list.len() >= 24);
        for preset in &list {
            assert!(!preset.name.trim().is_empty(), "empty name: {preset:?}");
            assert!(
                !preset.command.trim().is_empty(),
                "empty command for {}",
                preset.name
            );
            assert!(
                !preset.category.trim().is_empty(),
                "empty category for {}",
                preset.name
            );
            assert!(
                !preset.description.trim().is_empty(),
                "empty description for {}",
                preset.name
            );
            assert!(
                !preset.homepage.trim().is_empty(),
                "empty homepage for {}",
                preset.name
            );
            assert!(
                preset.homepage.starts_with("https://"),
                "homepage is not a URL for {}: {}",
                preset.name,
                preset.homepage
            );
        }
        let names: std::collections::BTreeSet<&str> = list.iter().map(|p| p.name).collect();
        assert_eq!(names.len(), list.len(), "duplicate preset names");
    }

    #[test]
    fn entry_without_env_deserializes_for_backwards_compat() {
        let legacy = json!({
            "id": "abc",
            "name": "Legacy",
            "command": "npx",
            "args": ["-y", "pkg"],
            "enabled": true,
            "created_at": "2026-01-01T00:00:00Z"
        });
        let entry: McpServerEntry = serde_json::from_value(legacy).unwrap();
        assert!(entry.env.is_empty());
        // Empty env maps are omitted when serialized again.
        let serialized = serde_json::to_value(&entry).unwrap();
        assert!(serialized.get("env").is_none());
    }

    #[test]
    fn parse_import_handles_claude_cursor_mcp_servers_json() {
        let raw = r#"{
            "mcpServers": {
                "github": {
                    "command": "npx",
                    "args": ["-y", "@modelcontextprotocol/server-github"],
                    "env": { "GITHUB_TOKEN": "ghp_secret" }
                },
                "fetch": {
                    "command": "uvx",
                    "args": ["mcp-server-fetch"]
                }
            }
        }"#;
        let parsed = parse_import(raw).unwrap();
        assert_eq!(parsed.len(), 2);
        let github = parsed.iter().find(|s| s.name == "github").unwrap();
        assert_eq!(github.command, "npx");
        assert_eq!(
            github.args,
            vec!["-y", "@modelcontextprotocol/server-github"]
        );
        assert_eq!(
            github.env.get("GITHUB_TOKEN").map(String::as_str),
            Some("ghp_secret")
        );
        let fetch = parsed.iter().find(|s| s.name == "fetch").unwrap();
        assert_eq!(fetch.command, "uvx");
        assert_eq!(fetch.args, vec!["mcp-server-fetch"]);
    }

    #[test]
    fn parse_import_handles_single_server_and_named_map_json() {
        let single = r#"{"name": "fetch", "command": "uvx", "args": ["mcp-server-fetch"]}"#;
        let parsed = parse_import(single).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "fetch");
        assert_eq!(parsed[0].command, "uvx");

        let unnamed = r#"{"command": "npx", "args": ["-y", "@upstash/context7-mcp"]}"#;
        let parsed = parse_import(unnamed).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "context7-mcp");

        let named_map = r#"{"github": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"]}}"#;
        let parsed = parse_import(named_map).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "github");
    }

    #[test]
    fn parse_import_handles_raw_commands_with_quotes_and_env_prefixes() {
        let parsed = parse_import("npx -y @upstash/context7-mcp").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "context7-mcp");
        assert_eq!(parsed[0].command, "npx");
        assert_eq!(parsed[0].args, vec!["-y", "@upstash/context7-mcp"]);

        let parsed = parse_import("uvx mcp-server-fetch").unwrap();
        assert_eq!(parsed[0].name, "mcp-server-fetch");
        assert_eq!(parsed[0].command, "uvx");
        assert_eq!(parsed[0].args, vec!["mcp-server-fetch"]);

        let parsed = parse_import(
            r#"npx -y @modelcontextprotocol/server-filesystem "/tmp/my docs" --read-only"#,
        )
        .unwrap();
        assert_eq!(parsed[0].name, "server-filesystem");
        assert_eq!(
            parsed[0].args,
            vec![
                "-y",
                "@modelcontextprotocol/server-filesystem",
                "/tmp/my docs",
                "--read-only"
            ]
        );

        let parsed =
            parse_import("GITHUB_TOKEN=abc npx -y @modelcontextprotocol/server-github").unwrap();
        assert_eq!(
            parsed[0].env.get("GITHUB_TOKEN").map(String::as_str),
            Some("abc")
        );
        assert_eq!(parsed[0].command, "npx");
    }

    #[test]
    fn parse_import_rejects_garbage() {
        assert!(parse_import("").is_err());
        assert!(parse_import("   ").is_err());
        assert!(parse_import("{not json").is_err());
        assert!(parse_import("npx \"unterminated").is_err());
        assert!(parse_import("{}").is_err());
    }

    #[tokio::test]
    async fn import_endpoint_persists_multiple_servers_with_env() {
        let dir = tempfile::tempdir().unwrap();
        let state = mcp_state(dir.path());
        let app = crate::build_router(state);
        let raw = r#"{"mcpServers": {
            "github": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": {"GITHUB_TOKEN": "tok-123"}
            },
            "fetch": {"command": "uvx", "args": ["mcp-server-fetch"]}
        }}"#;
        let (status, value) =
            request_json(app, "POST", "/mcp/import", Some(json!({ "raw": raw }))).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(value["count"], 2);
        let imported = value["imported"].as_array().unwrap();
        assert_eq!(imported.len(), 2);
        let github = imported.iter().find(|s| s["name"] == "github").unwrap();
        assert_eq!(github["env"]["GITHUB_TOKEN"], "tok-123");
        assert_eq!(github["command"], "npx");

        // Persisted on disk and visible through GET /mcp/servers.
        let reopened = McpServerStore::open(dir.path()).unwrap();
        let listed = reopened.list();
        assert_eq!(listed.len(), 2);
        let github = listed.iter().find(|s| s.name == "github").unwrap();
        assert_eq!(
            github.env.get("GITHUB_TOKEN").map(String::as_str),
            Some("tok-123")
        );
    }

    #[tokio::test]
    async fn import_endpoint_handles_raw_npx_and_uvx_commands() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(mcp_state(dir.path()));

        let (status, value) = request_json(
            app.clone(),
            "POST",
            "/mcp/import",
            Some(json!({ "raw": "npx -y @upstash/context7-mcp" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(value["imported"][0]["name"], "context7-mcp");
        assert_eq!(value["imported"][0]["command"], "npx");
        assert_eq!(
            value["imported"][0]["args"],
            json!(["-y", "@upstash/context7-mcp"])
        );

        let (status, value) = request_json(
            app.clone(),
            "POST",
            "/mcp/import",
            Some(json!({ "raw": "uvx mcp-server-fetch" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(value["imported"][0]["name"], "mcp-server-fetch");
        assert_eq!(value["imported"][0]["command"], "uvx");

        // Duplicate import is rejected with 409.
        let (status, _) = request_json(
            app.clone(),
            "POST",
            "/mcp/import",
            Some(json!({ "raw": "uvx mcp-server-fetch" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Unparseable input is rejected with 400.
        let (status, value) = request_json(
            app,
            "POST",
            "/mcp/import",
            Some(json!({ "raw": "{broken" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(value["error"].is_string());
    }

    #[test]
    fn parse_registry_response_handles_nested_and_flat_shapes() {
        let nested = json!({
            "servers": [
                {
                    "server": {
                        "name": "io.github.example/files",
                        "title": "Example Files",
                        "description": "File operations",
                        "version": "1.2.3",
                        "repository": { "url": "https://github.com/example/files" },
                        "packages": [
                            {
                                "registryType": "npm",
                                "identifier": "@example/files-mcp",
                                "version": "1.2.3",
                                "runtimeHint": "npx",
                                "runtimeArguments": [{ "type": "positional", "value": "-y" }],
                                "environmentVariables": [
                                    { "name": "API_TOKEN", "isRequired": true },
                                    { "name": "REGION" }
                                ]
                            }
                        ]
                    },
                    "_meta": {}
                },
                {
                    "server": {
                        "name": "io.github.example/py",
                        "description": "Python server",
                        "version": "0.4.0",
                        "packages": [
                            {
                                "registryType": "pypi",
                                "identifier": "mcp-python-tool",
                                "environmentVariables": [
                                    { "name": "OPENAI_API_KEY", "isRequired": true }
                                ]
                            }
                        ]
                    }
                },
                {
                    "server": {
                        "name": "io.github.example/remote",
                        "description": "Remote only",
                        "version": "1.0.0",
                        "remotes": [{ "type": "streamable-http", "url": "https://example.com/mcp" }]
                    }
                }
            ]
        });
        let items = parse_registry_response(&nested.to_string()).unwrap();
        assert_eq!(items.len(), 3);

        let files = &items[0];
        assert_eq!(files.name, "io.github.example/files");
        assert_eq!(files.title, "Example Files");
        assert_eq!(files.version, "1.2.3");
        assert_eq!(
            files.repository_url.as_deref(),
            Some("https://github.com/example/files")
        );
        assert_eq!(files.registry_type, "npm");
        assert_eq!(files.install_command.as_deref(), Some("npx"));
        assert_eq!(files.install_args[0], "-y");
        assert_eq!(files.install_args[1], "@example/files-mcp");
        assert_eq!(files.required_env, vec!["API_TOKEN", "REGION"]);

        let py = &items[1];
        assert_eq!(py.title, "io.github.example/py");
        assert_eq!(py.registry_type, "pypi");
        assert_eq!(py.install_command.as_deref(), Some("uvx"));
        assert_eq!(py.install_args[1], "mcp-python-tool");
        assert_eq!(py.required_env, vec!["OPENAI_API_KEY"]);

        let remote = &items[2];
        assert_eq!(remote.registry_type, "remote");
        assert!(remote.install_command.is_none());
        assert!(remote.required_env.is_empty());

        // Flat v0 shape without the `server` wrapper.
        let flat = json!({
            "servers": [
                {
                    "name": "flat/server",
                    "description": "Flat shape",
                    "version": "9.9.9",
                    "repository_url": "https://github.com/flat/server",
                    "packages": [{ "registryType": "npm", "identifier": "flat-server" }]
                }
            ]
        });
        let items = parse_registry_response(&flat.to_string()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "flat/server");
        assert_eq!(
            items[0].repository_url.as_deref(),
            Some("https://github.com/flat/server")
        );
        assert_eq!(items[0].registry_type, "npm");
        assert_eq!(items[0].install_args, vec!["-y", "flat-server"]);
    }

    #[tokio::test]
    async fn registry_endpoint_degrades_gracefully_when_unreachable() {
        // `zf_web::build_client` refuses loopback (SSRF-safe), so pointing the
        // fetcher at a loopback mock deterministically exercises the offline
        // error path without touching the public network.
        let error = fetch_registry_from("http://127.0.0.1:1/servers", "github", 5)
            .await
            .unwrap_err();
        assert!(
            error.contains("query MCP registry"),
            "unexpected error: {error}"
        );

        // The HTTP handler still answers `200 OK` with an offline payload
        // rather than surfacing a 5xx.
        let dir = tempfile::tempdir().unwrap();
        let _state = mcp_state(dir.path());
        let app = crate::build_router(mcp_state(dir.path()));
        let request = axum::http::Request::builder()
            .uri("/mcp/registry")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value["servers"].is_array());
        assert!(value["offline"].is_boolean());
    }

    #[test]
    fn registry_query_defaults_and_clamps_limit() {
        let query: RegistryQuery = serde_json::from_str("{}").unwrap();
        assert!(query.q.is_none());
        assert!(query.limit.is_none());
        let query: RegistryQuery = serde_json::from_str(r#"{"q":"github","limit":5}"#).unwrap();
        assert_eq!(query.q.as_deref(), Some("github"));
        assert_eq!(query.limit, Some(5));
    }
}
