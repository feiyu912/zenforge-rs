//! MCP server management endpoints: list, create, delete, presets.
//!
//! Server entries are persisted atomically in `<data-dir>/mcp-servers.json`.
//! `GET /mcp/servers` also returns a built-in preset catalog the console can
//! offer as one-click starting points.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::AppState;

/// File name of the persisted server list inside the data dir.
pub const MCP_SERVERS_FILE: &str = "mcp-servers.json";

/// One configured stdio MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerEntry {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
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
        },
        McpServerPreset {
            name: "Context7 Docs",
            command: "npx",
            args: &["-y", "@upstash/context7-mcp"],
            category: "Docs & Search",
            description: "Pull up-to-date library documentation into the model's context on demand.",
            featured: true,
        },
        McpServerPreset {
            name: "Filesystem",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-filesystem", "."],
            category: "Coding",
            description: "Read, write, and search files through the reference filesystem server.",
            featured: true,
        },
        McpServerPreset {
            name: "GitHub",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-github"],
            category: "Coding",
            description: "Manage repositories, issues, and pull requests with the GitHub API.",
            featured: true,
        },
        McpServerPreset {
            name: "Sequential Thinking",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-sequential-thinking"],
            category: "Productivity",
            description: "Structured multi-step reasoning scratchpad for complex planning tasks.",
            featured: true,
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
        },
        McpServerPreset {
            name: "SQLite",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-sqlite", "data.db"],
            category: "Data",
            description: "Run read and write SQL queries against a local SQLite database.",
            featured: false,
        },
        McpServerPreset {
            name: "PostgreSQL",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-postgres"],
            category: "Data",
            description: "Inspect schemas and query a PostgreSQL database in read-only mode.",
            featured: false,
        },
        McpServerPreset {
            name: "Fetch Web",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-fetch"],
            category: "Docs & Search",
            description: "Fetch web pages and convert their content to clean markdown.",
            featured: false,
        },
        McpServerPreset {
            name: "Memory Graph",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-memory"],
            category: "Productivity",
            description: "Persist notes as a knowledge graph that survives across conversations.",
            featured: false,
        },
        McpServerPreset {
            name: "Puppeteer",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-puppeteer"],
            category: "Browser",
            description: "Automate a browser and scrape rendered pages with Puppeteer.",
            featured: false,
        },
        McpServerPreset {
            name: "Slack",
            command: "npx",
            args: &["-y", "@modelcontextprotocol/server-slack"],
            category: "Productivity",
            description: "Read channels and post messages in a Slack workspace.",
            featured: false,
        },
    ]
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
    pub enabled: Option<bool>,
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
        let name = request.name.as_deref().map(str::trim).unwrap_or_default();
        if name.is_empty() {
            return Err("server name is required".to_string());
        }
        let command = request
            .command
            .as_deref()
            .map(str::trim)
            .unwrap_or_default();
        if command.is_empty() {
            return Err("server command is required".to_string());
        }
        let entry = McpServerEntry {
            id: Uuid::now_v7().to_string(),
            name: name.to_string(),
            command: command.to_string(),
            args: request
                .args
                .into_iter()
                .map(|arg| arg.trim().to_string())
                .filter(|arg| !arg.is_empty())
                .collect(),
            enabled: request.enabled.unwrap_or(true),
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
            enabled: None,
        }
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
        assert_eq!(presets.len(), 12);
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
}
