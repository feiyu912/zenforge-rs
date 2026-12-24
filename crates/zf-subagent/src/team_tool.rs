use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_tools::Tool;

use crate::board::MessageBoard;
use crate::builtin::spec_for_role;
use crate::orchestrator::SubagentOrchestrator;
use crate::team::{TaskExecution, TaskGraph, TaskRequest, TaskSpec, TeamOrchestrator, TeamSpec};
use crate::topology::SwarmTopologyKind;
use crate::types::{SubagentSpec, SubagentTask};
use crate::worktree::{WorktreeLease, WorktreeManager, detect_repo_root};

/// Name the tool registers under in a [`zf_tools::ToolRegistry`].
pub const TEAM_RUN_TOOL_NAME: &str = "team_run";

/// Largest `max_concurrency` a call may request.
const MAX_CONCURRENCY_LIMIT: usize = 8;
/// Concurrency used when the caller omits `max_concurrency`.
const DEFAULT_MAX_CONCURRENCY: usize = 4;

/// One task as supplied in the `team_run` JSON arguments.
#[derive(Debug, Clone, Deserialize)]
struct TaskInput {
    id: String,
    role: String,
    prompt: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    write_isolated: bool,
    #[serde(default)]
    max_tokens: Option<u64>,
    #[serde(default)]
    max_tool_calls: Option<usize>,
}

impl TaskInput {
    fn into_spec(self) -> TaskSpec {
        TaskSpec {
            id: self.id,
            role: self.role,
            prompt: self.prompt,
            depends_on: self.depends_on,
            write_isolated: self.write_isolated,
            max_tokens: self.max_tokens,
            max_tool_calls: self.max_tool_calls,
        }
    }
}

/// Full `team_run` argument object.
#[derive(Debug, Deserialize)]
struct TeamRunArgs {
    #[serde(default)]
    team_id: Option<String>,
    #[serde(default)]
    max_concurrency: Option<usize>,
    #[serde(default)]
    team_max_tokens: Option<u64>,
    /// Optional coordination topology (`task_board`, `orchestrator_dag`,
    /// `recursive_subagent`). Omitted keeps the default in-memory DAG scheduler.
    #[serde(default)]
    topology: Option<SwarmTopologyKind>,
    tasks: Vec<TaskInput>,
}

/// Built-in `team_run` tool: runs a team task DAG with bounded concurrency.
///
/// Every task is delegated to a child run through the shared
/// [`SubagentOrchestrator`], addressed by the task's `role` name. Predecessor
/// summaries are folded into each dependent's prompt so a task sees what its
/// dependencies produced. Invalid DAGs (duplicate ids, unknown dependencies,
/// cycles) are rejected before any task starts.
pub struct TeamRunTool {
    orchestrator: Arc<SubagentOrchestrator>,
}

impl TeamRunTool {
    /// Builds the tool over a subagent orchestrator.
    pub fn new(orchestrator: Arc<SubagentOrchestrator>) -> Arc<Self> {
        Arc::new(Self { orchestrator })
    }

    fn spec_for(role: &str) -> SubagentSpec {
        spec_for_role(role)
    }
}

#[async_trait]
impl Tool for TeamRunTool {
    fn name(&self) -> &str {
        TEAM_RUN_TOOL_NAME
    }

    fn description(&self) -> &str {
        "运行团队任务 DAG：按依赖关系调度多个任务，汇总结果与消息板。"
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "team_id": { "type": "string" },
                "max_concurrency": { "type": "integer", "minimum": 1, "maximum": 8 },
                "team_max_tokens": { "type": "integer", "minimum": 0 },
                "topology": {
                    "type": "string",
                    "enum": ["task_board", "orchestrator_dag", "recursive_subagent"],
                    "description": "Optional coordination topology; omitted keeps the in-memory DAG scheduler."
                },
                "tasks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "role": { "type": "string" },
                            "prompt": { "type": "string" },
                            "depends_on": {
                                "type": "array",
                                "items": { "type": "string" }
                            },
                            "write_isolated": { "type": "boolean" }
                        },
                        "required": ["id", "role", "prompt"]
                    }
                }
            },
            "required": ["tasks"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let parsed: TeamRunArgs = serde_json::from_value(args)
            .map_err(|error| ZfError::Tool(format!("team_run arguments are invalid: {error}")))?;

        let max_concurrency = parsed.max_concurrency.unwrap_or(DEFAULT_MAX_CONCURRENCY);
        if max_concurrency == 0 || max_concurrency > MAX_CONCURRENCY_LIMIT {
            return Err(ZfError::Tool(format!(
                "max_concurrency must be between 1 and {MAX_CONCURRENCY_LIMIT}, got {max_concurrency}"
            )));
        }

        let team_id = parsed
            .team_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "team".to_string());

        let specs: Vec<TaskSpec> = parsed.tasks.into_iter().map(TaskInput::into_spec).collect();
        TaskGraph::validate(&specs).map_err(|error| ZfError::Tool(error.to_string()))?;

        let workspace = self.orchestrator.workspace_root().to_path_buf();
        let board = Arc::new(MessageBoard::new());
        let orchestrator = self
            .orchestrator
            .clone_with_message_board(Arc::clone(&board), team_id.clone());
        let outcome = TeamOrchestrator::run_team(
            &team_id,
            match parsed.topology {
                Some(topology) => TeamSpec::new(specs).with_topology(topology),
                None => TeamSpec::new(specs),
            },
            max_concurrency,
            parsed.team_max_tokens,
            Arc::clone(&board),
            move |request: TaskRequest| {
                let orchestrator = Arc::clone(&orchestrator);
                let workspace = workspace.clone();
                async move { run_task(orchestrator, workspace, request).await }
            },
        )
        .await
        .map_err(|error| ZfError::Tool(error.to_string()))?;

        let summary = json!({
            "team_id": team_id,
            "total_tokens": outcome.total_tokens,
            "results": outcome.results,
            "board_messages": outcome.board_messages,
        });
        serde_json::to_string(&summary).map_err(ZfError::from)
    }
}

/// Delegates one modular task through the shared orchestrator, folding each
/// predecessor's summary into the child prompt.
///
/// `write_isolated` tasks are given a real [`WorktreeLease`] when the
/// workspace sits in a git repository; its path is injected into the prompt
/// and its diff stat appended to the result before cleanup.
async fn run_task(
    orchestrator: Arc<SubagentOrchestrator>,
    workspace: PathBuf,
    request: TaskRequest,
) -> Result<TaskExecution> {
    let TaskRequest {
        spec,
        predecessor_summaries,
        cancel: _,
    } = request;
    let mut prompt = String::new();
    if !predecessor_summaries.is_empty() {
        prompt.push_str("Predecessor results:\n");
        for (id, summary) in &predecessor_summaries {
            prompt.push_str(&format!("- {id}: {summary}\n"));
        }
        prompt.push('\n');
    }
    let lease = lease_for(workspace, spec.write_isolated);
    if let Some(lease) = &lease {
        prompt.push_str(&format!(
            "[isolated_worktree: {}]\nDo all file edits inside this worktree directory.\n\n",
            lease.path().display()
        ));
    }
    prompt.push_str(&spec.prompt);

    let result = orchestrator
        .run_one(SubagentTask {
            spec: TeamRunTool::spec_for(&spec.role),
            task: prompt,
            kind: Some("team".to_string()),
            spawn_depth: 0,
        })
        .await;
    let lease = lease;
    let result = result?;
    let mut output = result.output;
    if let Some(ref lease) = lease
        && let Ok(stat) = lease.diff_stat()
        && !stat.trim().is_empty()
    {
        output.push_str(&format!("\n\n[worktree diff]\n{stat}"));
    }
    if let Some(lease) = lease {
        let _ = lease.cleanup();
    }
    let tokens_used = output.len() as u64;
    Ok(TaskExecution::new(output, tokens_used))
}

/// Leases an isolated worktree for a task that asked for one, if the
/// workspace is inside a git repository.
fn lease_for(workspace: PathBuf, write_isolated: bool) -> Option<WorktreeLease> {
    if !write_isolated {
        return None;
    }
    let repo_root = detect_repo_root(&workspace)?;
    let manager = WorktreeManager::new(repo_root, std::env::temp_dir().join("zenforge-worktrees"));
    manager.lease_team().ok()
}

#[cfg(test)]
mod tests {
    use zf_core::Config;
    use zf_model::{CompletionResponse, FakeModel};
    use zf_store::{JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::ToolRegistry;

    use super::*;

    fn harness_tool(
        model: Arc<dyn zf_model::ModelClient>,
    ) -> (Arc<TeamRunTool>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let orchestrator = Arc::new(SubagentOrchestrator::new(
            model,
            event_log,
            Arc::new(MemoryCheckpointStore::default()),
            Arc::new(ToolRegistry::new()),
            Config::new(dir.path()),
        ));
        (TeamRunTool::new(orchestrator), dir)
    }

    #[test]
    fn schema_and_identity_describe_the_tool() {
        let (tool, _dir) = harness_tool(Arc::new(FakeModel::new(vec![])));
        assert_eq!(tool.name(), TEAM_RUN_TOOL_NAME);
        assert_eq!(tool.name(), "team_run");
        assert!(!tool.is_read_only());
        let schema = tool.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["required"], json!(["tasks"]));
        assert!(schema["properties"]["tasks"]["items"]["properties"]["id"].is_object());
    }

    #[tokio::test]
    async fn valid_dag_executes_and_returns_summary() {
        let model = Arc::new(FakeModel::new(vec![
            CompletionResponse::text("alpha done"),
            CompletionResponse::text("beta done"),
        ]));
        let (tool, _dir) = harness_tool(model);

        let output = tool
            .call(json!({
                "tasks": [
                    { "id": "a", "role": "researcher", "prompt": "first" },
                    { "id": "b", "role": "writer", "prompt": "second", "depends_on": ["a"] }
                ]
            }))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["team_id"], "team");
        assert_eq!(value["results"].as_array().unwrap().len(), 2);
        assert!(value["total_tokens"].is_u64());
        assert!(value["board_messages"].as_array().unwrap().len() >= 4);
        let statuses: Vec<&str> = value["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["status"].as_str().unwrap())
            .collect();
        assert!(statuses.iter().all(|s| *s == "succeeded"), "{statuses:?}");
    }

    #[tokio::test]
    async fn cycle_is_surfaced_as_a_tool_error() {
        let (tool, _dir) = harness_tool(Arc::new(FakeModel::new(vec![])));

        let error = tool
            .call(json!({
                "tasks": [
                    { "id": "a", "role": "coder", "prompt": "x", "depends_on": ["b"] },
                    { "id": "b", "role": "coder", "prompt": "y", "depends_on": ["a"] }
                ]
            }))
            .await
            .unwrap_err();
        assert!(
            matches!(error, ZfError::Tool(_)),
            "expected tool error: {error:?}"
        );
        assert!(
            error.to_string().contains("cycle"),
            "cycle error must surface: {error}"
        );
    }

    #[tokio::test]
    async fn out_of_range_concurrency_is_a_tool_error() {
        let (tool, _dir) = harness_tool(Arc::new(FakeModel::new(vec![])));
        let error = tool
            .call(json!({ "max_concurrency": 9, "tasks": [
                { "id": "a", "role": "coder", "prompt": "x" }
            ]}))
            .await
            .unwrap_err();
        assert!(matches!(error, ZfError::Tool(_)), "{error:?}");
        assert!(error.to_string().contains("max_concurrency"), "{error}");
    }

    #[tokio::test]
    async fn team_run_worker_posts_live_message_to_the_shared_board() {
        // The single worker calls `board_post` (proving the tool is registered
        // in its live toolset), then answers. The posted note must surface in
        // the run's `board_messages`.
        let model = Arc::new(FakeModel::new(vec![
            CompletionResponse::with_tool_calls(
                "",
                vec![zf_core::ToolCall {
                    call_id: "call-1".into(),
                    name: crate::BOARD_POST_TOOL_NAME.into(),
                    args: json!({
                        "topic": "findings",
                        "content": "auth middleware lives in auth.rs"
                    }),
                }],
            ),
            CompletionResponse::text("posted done"),
        ]));
        let (tool, _dir) = harness_tool(model);

        let output = tool
            .call(json!({
                "team_id": "live-board-team",
                "tasks": [
                    { "id": "a", "role": "researcher", "prompt": "look around" }
                ]
            }))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        let messages = value["board_messages"].as_array().unwrap();
        let posted = messages.iter().find(|message| {
            message["body"]
                .as_str()
                .is_some_and(|body| body.contains("auth middleware lives in auth.rs"))
        });
        assert!(
            posted.is_some(),
            "worker's board_post message must be recorded on the shared board: {messages:?}"
        );
        let posted = posted.unwrap();
        assert_eq!(posted["from"], "researcher");
        assert_eq!(posted["topic"], "findings");
        assert_eq!(posted["team_id"], "live-board-team");
    }

    #[tokio::test]
    async fn team_run_accepts_a_topology_override() {
        let model = Arc::new(FakeModel::new(vec![CompletionResponse::text("done")]));
        let (tool, _dir) = harness_tool(model);
        let output = tool
            .call(json!({
                "topology": "task_board",
                "tasks": [
                    { "id": "a", "role": "coder", "prompt": "work" }
                ]
            }))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["results"][0]["status"], "succeeded");
    }

    struct CapturingModel {
        prompts: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl zf_model::ModelClient for CapturingModel {
        async fn complete(
            &self,
            request: zf_model::CompletionRequest,
        ) -> Result<CompletionResponse> {
            let prompt = request
                .messages
                .iter()
                .find(|message| message.role == zf_core::Role::User)
                .map(|message| message.content.clone())
                .unwrap_or_default();
            self.prompts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(prompt.clone());
            Ok(CompletionResponse::text(prompt))
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn temp_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["config", "user.email", "team@example.test"]);
        git(dir.path(), &["config", "user.name", "Team Test"]);
        std::fs::write(dir.path().join("README.md"), "base\n").unwrap();
        git(dir.path(), &["add", "README.md"]);
        git(dir.path(), &["commit", "-q", "-m", "initial"]);
        dir
    }

    #[tokio::test]
    async fn write_isolated_injects_a_real_worktree_into_the_prompt_and_cleans_up() {
        let dir = temp_git_repo();
        let model = Arc::new(CapturingModel {
            prompts: std::sync::Mutex::new(Vec::new()),
        });
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let orchestrator = Arc::new(SubagentOrchestrator::new(
            Arc::clone(&model) as Arc<dyn zf_model::ModelClient>,
            event_log,
            Arc::new(MemoryCheckpointStore::default()),
            Arc::new(ToolRegistry::new()),
            Config::new(dir.path()),
        ));
        let tool = TeamRunTool::new(orchestrator);

        let output = tool
            .call(json!({
                "tasks": [
                    { "id": "a", "role": "coder", "prompt": "edit", "write_isolated": true }
                ]
            }))
            .await
            .unwrap();
        assert!(output.contains("isolated_worktree"), "{output}");

        let prompts = model
            .prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(prompts.len(), 1);
        let marker = "[isolated_worktree: ";
        let start = prompts[0].find(marker).expect("marker in prompt");
        let rest = &prompts[0][start + marker.len()..];
        let path = rest.split(']').next().unwrap().to_string();
        assert!(path.contains("zenforge-worktrees"), "path: {path}");
        assert!(
            !std::path::Path::new(&path).exists(),
            "worktree removed: {path}"
        );
    }
}
