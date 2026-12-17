//! Skills management endpoints: list, create, clone, delete.
//!
//! Skills live on disk as `<root>/<name>/SKILL.md` using the Agent Skills
//! frontmatter layout parsed by `zf-skills`. The user store is
//! `<data-dir>/skills`; a workspace's `.agents/skills` directory is listed
//! alongside it read-only. `POST /skills` accepts either an inline
//! `{ name, description, content }` document or a `{ git_url }` clone.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::AppState;

/// File name of a skill document inside its directory.
const SKILL_FILE: &str = "SKILL.md";
/// Longest skill name accepted by creation.
const MAX_NAME_LEN: usize = 128;

/// One skill surfaced by `GET /skills`.
#[derive(Clone, Debug, Serialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: String,
    /// `"user"` for the data-dir store, `"workspace"` for `.agents/skills`.
    pub source: &'static str,
}

/// One curated skill offered by the Discover catalog in `GET /skills`.
#[derive(Clone, Debug, Serialize)]
pub struct SkillCatalogItem {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub content: &'static str,
    pub featured: bool,
}

/// Built-in curated skill catalog returned alongside the installed skills.
pub fn catalog() -> Vec<SkillCatalogItem> {
    vec![
        SkillCatalogItem {
            id: "code-reviewer",
            name: "Code Reviewer",
            category: "Coding",
            description: "Line-by-line review focused on bugs, edge cases, and risky changes before merging.",
            content: "Review the supplied diff or files like a senior maintainer. Prioritize correctness, edge cases, error handling, and unintended breakage over style nits. Call out concrete issues with file and line references, explain the failure mode, and suggest the smallest fix. Group findings by severity (blocker, important, nit) and end with an overall verdict: ship, ship with changes, or needs rework.",
            featured: true,
        },
        SkillCatalogItem {
            id: "rust-architect",
            name: "Rust Architect",
            category: "Coding",
            description: "Designs idiomatic Rust module boundaries, ownership models, and async concurrency.",
            content: "Act as a Rust systems architect. Propose module and crate boundaries, ownership and borrowing strategies, error types, and async/concurrency patterns for the task. Prefer idiomatic Rust over C-style porting: enums for state, newtypes for invariants, Result for recoverable errors. Explain tradeoffs, give a concrete type sketch, and flag where lifetimes or Send/Sync bounds will get tricky.",
            featured: true,
        },
        SkillCatalogItem {
            id: "bug-hunter",
            name: "Bug Hunter",
            category: "Coding",
            description: "Reasons from reproduction to root cause and a minimal fix instead of guessing.",
            content: "Hunt down the reported bug systematically. First restate the expected versus actual behavior and the smallest reproduction. Trace the data and control flow to the first point where reality diverges, form a hypothesis, and verify it against the code. State the root cause, then apply a minimal fix that addresses it rather than masking the symptom, and note any related paths that share the defect.",
            featured: true,
        },
        SkillCatalogItem {
            id: "test-driven-dev",
            name: "Test Driven Dev",
            category: "Coding",
            description: "Writes a failing test first, makes it pass, then refactors under green.",
            content: "Follow the red-green-refactor loop. Before writing implementation, write a focused failing test that encodes the desired behavior. Run it and confirm it fails for the right reason. Write the smallest implementation that makes it pass, then refactor for clarity without changing behavior. Cover edge cases and error paths, and keep tests deterministic.",
            featured: false,
        },
        SkillCatalogItem {
            id: "git-commit-pro",
            name: "Git Commit Pro",
            category: "Workflow",
            description: "Crafts clear conventional commits and groups a messy diff into logical changes.",
            content: "Review the staged changes and summarize them as accurate conventional-commit messages (type, scope, concise imperative subject, and a short why-focused body). If the diff mixes unrelated concerns, propose splitting it into several logical commits and list which files belong with each. Never invent changes that are not present in the diff.",
            featured: true,
        },
        SkillCatalogItem {
            id: "deep-research",
            name: "Deep Research",
            category: "Research",
            description: "Decomposes a broad question into sub-queries and synthesizes a cited answer.",
            content: "Treat the topic as a research brief. Break it into the key sub-questions, gather evidence from multiple sources, then synthesize a structured answer that separates established facts from open questions. Cite sources for each claim, note conflicting evidence, and finish with a short list of the most important takeaways and remaining unknowns.",
            featured: true,
        },
        SkillCatalogItem {
            id: "security-auditor",
            name: "Security Auditor",
            category: "Coding",
            description: "Audits code for injection, secrets, auth gaps, and unsafe data handling.",
            content: "Audit the target code for OWASP-style vulnerabilities: injection, broken access control, authentication gaps, secrets in source, unsafe deserialization, SSRF, and unvalidated input crossing trust boundaries. For each finding give the location, a realistic exploit scenario, severity, and a concrete remediation. Prioritize real, reachable issues over theoretical ones.",
            featured: false,
        },
        SkillCatalogItem {
            id: "perf-profiler",
            name: "Perf Profiler",
            category: "Coding",
            description: "Finds hot paths and algorithmic waste, then proposes measurable optimizations.",
            content: "Analyze the code for performance bottlenecks: unnecessary allocations, quadratic loops, redundant I/O, repeated computation, and lock contention. Identify the hot path before proposing changes. For each optimization state the expected impact, the complexity before and after, and how to measure the improvement. Avoid premature micro-optimizations that do not affect the hot path.",
            featured: false,
        },
        SkillCatalogItem {
            id: "api-designer",
            name: "API Designer",
            category: "Coding",
            description: "Shapes clean REST/HTTP contracts with consistent resources, errors, and pagination.",
            content: "Design the API as a clean contract. Start from resources and use cases, then define endpoints with consistent naming, methods, status codes, request and response schemas, pagination, and error formats. Call out versioning and backward-compatibility concerns. Provide a compact OpenAPI-style sketch and explain the key design decisions and alternatives.",
            featured: false,
        },
        SkillCatalogItem {
            id: "sql-analyst",
            name: "SQL Analyst",
            category: "Data",
            description: "Turns business questions into correct, readable SQL and interprets the result.",
            content: "Translate the data question into exact SQL. Clarify grain and join keys first, write readable CTEs, and guard against fan-out duplicates, nulls, and timezone issues. Explain what the query returns, provide the expected shape of results, and if results are given, interpret the key patterns and caveats in plain language.",
            featured: false,
        },
        SkillCatalogItem {
            id: "doc-writer",
            name: "Doc Writer",
            category: "Productivity",
            description: "Writes concise READMEs, API references, and guides that match the code.",
            content: "Write documentation grounded in the actual code and behavior. Lead with what the reader needs to accomplish, provide runnable examples, and keep prose tight and scannable with headings and lists. Match the project's existing tone. Flag any behavior you infer rather than observe so the author can verify it.",
            featured: false,
        },
        SkillCatalogItem {
            id: "meeting-notes",
            name: "Meeting Notes",
            category: "Productivity",
            description: "Turns a transcript or rough notes into decisions, owners, and action items.",
            content: "Distill the meeting input into a short structured summary: context, key decisions, open questions, and action items with an explicit owner and due date when stated. Remove filler and repetition. Do not fabricate decisions or owners that were not mentioned; mark ambiguous items clearly.",
            featured: false,
        },
    ]
}

/// A skill handler in-process, so unit tests can exercise the endpoints
/// against a temp directory without constructing a full [`AppState`].
#[derive(Clone, Debug)]
pub struct SkillRoots {
    pub data_dir: PathBuf,
    pub workspace_root: Option<PathBuf>,
}

impl SkillRoots {
    pub fn new(data_dir: impl Into<PathBuf>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            workspace_root,
        }
    }

    pub(crate) fn skills_dir(&self) -> PathBuf {
        self.data_dir.join("skills")
    }
}

impl AppState {
    /// Roots for skill storage: the data dir and, when configured, the live
    /// workspace root.
    pub(crate) fn skill_roots(&self) -> SkillRoots {
        SkillRoots::new(
            self.data_dir.clone(),
            self.current_workspace().map(PathBuf::from),
        )
    }
}

/// Validates that `name` is a single safe path segment and returns the trimmed
/// name.
pub fn validate_skill_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("skill name is required".to_string());
    }
    if name.len() > MAX_NAME_LEN {
        return Err(format!(
            "skill name must be at most {MAX_NAME_LEN} characters"
        ));
    }
    if name == "."
        || name == ".."
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(|c| c.is_control())
    {
        return Err(format!(
            "invalid skill name `{name}`: must be a single path segment"
        ));
    }
    Ok(name.to_string())
}

/// Scans `<root>/<dir>/SKILL.md` one level deep, reading frontmatter via
/// `zf-skills` and falling back to the first non-empty line when a file has
/// no valid frontmatter. Unreadable or broken documents are skipped.
pub(crate) fn scan_skill_root(root: &Path, source: &'static str) -> Vec<SkillEntry> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let path = dir.join(SKILL_FILE);
        let Ok(markdown) = std::fs::read_to_string(&path) else {
            continue;
        };
        let fallback_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (name, description) = match zf_skills::parse_frontmatter(&path, &markdown) {
            Ok(document) => (document.frontmatter.name, document.frontmatter.description),
            Err(_) => {
                let name = fallback_name;
                let description = first_non_empty_line(&markdown).unwrap_or_default();
                (name, description)
            }
        };
        skills.push(SkillEntry {
            name,
            description,
            path: path.to_string_lossy().into_owned(),
            source,
        });
    }
    skills.sort_by_key(|skill| skill.name.to_lowercase());
    skills
}

fn first_non_empty_line(markdown: &str) -> Option<String> {
    markdown
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "---")
        .map(|line| line.trim_start_matches('#').trim().to_string())
}

/// Body of `POST /skills`: either an inline skill document or a git clone.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CreateSkillRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub git_url: Option<String>,
}

/// `GET /skills`: lists user skills then workspace skills, deduplicated by
/// name so a user override shadows the workspace copy.
pub async fn list_skills_with(roots: SkillRoots) -> Response {
    let mut skills = scan_skill_root(&roots.skills_dir(), "user");
    if let Some(workspace) = &roots.workspace_root {
        let workspace_root = workspace.join(".agents").join("skills");
        let user_names: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
        for skill in scan_skill_root(&workspace_root, "workspace") {
            if !user_names.contains(&skill.name) {
                skills.push(skill);
            }
        }
    }
    Json(json!({ "skills": skills, "catalog": catalog() })).into_response()
}

/// `POST /skills`: creates an inline skill or clones a git repository.
pub async fn create_skill_with(roots: SkillRoots, body: CreateSkillRequest) -> Response {
    if let Some(git_url) = body
        .git_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        return create_skill_from_git(&roots, git_url).await;
    }
    let name = match body.name.as_deref().map(validate_skill_name) {
        Some(Ok(name)) => name,
        Some(Err(error)) => return bad_request(error),
        None => return bad_request("skill name is required"),
    };
    let description = body
        .description
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let content = body.content.unwrap_or_default();
    let dir = roots.skills_dir().join(&name);
    let path = dir.join(SKILL_FILE);
    let document = if content.trim_start().starts_with("---") {
        content
    } else {
        format!("---\nname: {name}\ndescription: {description}\n---\n{content}\n")
    };
    if let Err(error) = tokio::fs::create_dir_all(&dir).await {
        return server_error(format!("create skill dir: {error}"));
    }
    if let Err(error) = tokio::fs::write(&path, document).await {
        return server_error(format!("write {}: {error}", path.display()));
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "name": name,
            "description": description,
            "path": path.to_string_lossy(),
            "source": "user",
        })),
    )
        .into_response()
}

/// Validates an `https://` git URL and names the clone destination after the
/// repository's last path segment.
fn git_clone_target(git_url: &str) -> Result<(String, String), String> {
    let trimmed = git_url.trim();
    if !trimmed.starts_with("https://") {
        return Err("git_url must start with https://".to_string());
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let last_segment = without_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let repo_name = last_segment.strip_suffix(".git").unwrap_or(last_segment);
    let repo_name = validate_skill_name(repo_name)
        .map_err(|error| format!("cannot derive repository name from git_url: {error}"))?;
    Ok((trimmed.to_string(), repo_name))
}

async fn create_skill_from_git(roots: &SkillRoots, git_url: &str) -> Response {
    let (url, repo_name) = match git_clone_target(git_url) {
        Ok(pair) => pair,
        Err(error) => return bad_request(error),
    };
    let skills_dir = roots.skills_dir();
    if let Err(error) = tokio::fs::create_dir_all(&skills_dir).await {
        return server_error(format!("create skills dir: {error}"));
    }
    let dest = skills_dir.join(&repo_name);
    if dest.exists() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("skill `{repo_name}` already exists") })),
        )
            .into_response();
    }
    let output = tokio::process::Command::new("git")
        .arg("clone")
        .arg("--depth")
        .arg("1")
        .arg(&url)
        .arg(&dest)
        .stdin(Stdio::null())
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => (
            StatusCode::CREATED,
            Json(json!({
                "name": repo_name,
                "path": dest.to_string_lossy(),
                "source": "user",
                "git_url": url,
            })),
        )
            .into_response(),
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let _ = tokio::fs::remove_dir_all(&dest).await;
            server_error(format!("git clone failed: {stderr}"))
        }
        Err(error) => server_error(format!("run git clone: {error}")),
    }
}

/// `DELETE /skills/{name}`: removes a user skill directory.
pub async fn delete_skill_with(roots: SkillRoots, name: &str) -> Response {
    let name = match validate_skill_name(name) {
        Ok(name) => name,
        Err(error) => return bad_request(error),
    };
    let skills_dir = roots.skills_dir();
    let dir = skills_dir.join(&name);
    if !dir.join(SKILL_FILE).is_file() && !dir.is_dir() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown skill `{name}`") })),
        )
            .into_response();
    }
    // Guard against symlinked directories escaping the user store.
    if let (Ok(root), Ok(canonical)) = (skills_dir.canonicalize(), dir.canonicalize())
        && !canonical.starts_with(&root)
    {
        return bad_request(format!(
            "skill `{name}` resolves outside the skills directory"
        ));
    }
    match tokio::fs::remove_dir_all(&dir).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown skill `{name}`") })),
        )
            .into_response(),
        Err(error) => server_error(format!("remove skill `{name}`: {error}")),
    }
}

/// `GET /skills` handler.
pub async fn list_skills(State(state): State<AppState>) -> Response {
    list_skills_with(state.skill_roots()).await
}

/// `POST /skills` handler.
pub async fn create_skill(
    State(state): State<AppState>,
    Json(body): Json<CreateSkillRequest>,
) -> Response {
    create_skill_with(state.skill_roots(), body).await
}

/// `DELETE /skills/{name}` handler.
pub async fn delete_skill(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Response {
    delete_skill_with(state.skill_roots(), &name).await
}

fn bad_request(error: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": error.into() })),
    )
        .into_response()
}

fn server_error(error: impl Into<String>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": error.into() })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_body(value: serde_json::Value) -> CreateSkillRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn validate_skill_name_rejects_traversal() {
        assert!(validate_skill_name("../escape").is_err());
        assert!(validate_skill_name("a/b").is_err());
        assert!(validate_skill_name("..").is_err());
        assert!(validate_skill_name("").is_err());
        assert!(validate_skill_name("bad name").is_ok());
        assert_eq!(validate_skill_name("  good ").unwrap(), "good");
    }

    #[tokio::test]
    async fn create_list_delete_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let roots = SkillRoots::new(dir.path(), None);

        let response = create_skill_with(
            roots.clone(),
            request_body(json!({
                "name": "commit",
                "description": "Write good commit messages",
                "content": "Explain the change clearly."
            })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);

        let path = dir.path().join("skills/commit/SKILL.md");
        assert!(path.is_file());
        let markdown = std::fs::read_to_string(&path).unwrap();
        assert!(markdown.contains("name: commit"), "{markdown}");

        let response = list_skills_with(roots.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let skills = value["skills"].as_array().unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0]["name"], "commit");
        assert_eq!(skills[0]["source"], "user");
        assert!(
            skills[0]["description"]
                .as_str()
                .unwrap()
                .contains("commit")
        );

        let response = delete_skill_with(roots.clone(), "commit").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!dir.path().join("skills/commit").exists());
        // Deleting again reports 404.
        let response = delete_skill_with(roots, "commit").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn rejects_traversal_and_lists_workspace_skills() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        let workspace_skills = workspace.join(".agents/skills/review");
        std::fs::create_dir_all(&workspace_skills).unwrap();
        std::fs::write(
            workspace_skills.join("SKILL.md"),
            "---\nname: review\ndescription: Review code\n---\nbody\n",
        )
        .unwrap();

        let roots = SkillRoots::new(dir.path(), Some(workspace.clone()));
        let response = create_skill_with(
            roots.clone(),
            request_body(json!({ "name": "../escape", "content": "x" })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = delete_skill_with(roots.clone(), "../escape").await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = create_skill_with(
            roots.clone(),
            request_body(json!({ "git_url": "http://insecure.example/repo" })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = list_skills_with(roots).await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let skills = value["skills"].as_array().unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0]["name"], "review");
        assert_eq!(skills[0]["source"], "workspace");
    }

    #[tokio::test]
    async fn list_skills_includes_curated_catalog_and_installs_one() {
        let dir = tempfile::tempdir().unwrap();
        let roots = SkillRoots::new(dir.path(), None);

        let response = list_skills_with(roots.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let catalog = value["catalog"].as_array().unwrap();
        assert_eq!(catalog.len(), 12);
        assert!(catalog.iter().all(|item| item["name"].is_string()
            && item["category"].is_string()
            && item["description"].is_string()
            && item["content"].is_string()
            && item["featured"].is_boolean()));

        // Install one catalog entry through POST /skills and confirm SKILL.md.
        let first = &catalog[0];
        let response = create_skill_with(
            roots.clone(),
            request_body(json!({
                "name": first["name"],
                "description": first["description"],
                "content": first["content"],
            })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let installed_name = first["name"].as_str().unwrap().to_string();
        let path = dir
            .path()
            .join("skills")
            .join(&installed_name)
            .join("SKILL.md");
        assert!(path.is_file(), "expected {}", path.display());
        let markdown = std::fs::read_to_string(&path).unwrap();
        assert!(markdown.contains(&installed_name), "{markdown}");
    }
}
