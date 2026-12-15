use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_tools::Tool;

use crate::board::MessageBoard;
use crate::orchestrator::SubagentOrchestrator;
use crate::team::{TaskExecution, TaskGraph, TaskRequest, TaskSpec, TeamOrchestrator};
use crate::types::{SubagentSpec, SubagentTask};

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
        SubagentSpec {
            name: role.to_string(),
            system_prompt: format!(
                "You are the `{role}` member of a team. Complete your task and answer with a concise result."
            ),
            allowed_tools: Vec::new(),
        }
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

        let board = Arc::new(MessageBoard::new());
        let orchestrator = Arc::clone(&self.orchestrator);
        let outcome = TeamOrchestrator::run_dag(
            &team_id,
            specs,
            max_concurrency,
            parsed.team_max_tokens,
            Arc::clone(&board),
            move |request: TaskRequest| {
                let orchestrator = Arc::clone(&orchestrator);
                async move { run_task(orchestrator, request).await }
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
async fn run_task(
    orchestrator: Arc<SubagentOrchestrator>,
    request: TaskRequest,
) -> Result<TaskExecution> {
    let TaskRequest {
        spec,
        predecessor_summaries,
    } = request;
    let mut prompt = String::new();
    if !predecessor_summaries.is_empty() {
        prompt.push_str("Predecessor results:\n");
        for (id, summary) in &predecessor_summaries {
            prompt.push_str(&format!("- {id}: {summary}\n"));
        }
        prompt.push('\n');
    }
    prompt.push_str(&spec.prompt);

    let result = orchestrator
        .run_one(SubagentTask {
            spec: TeamRunTool::spec_for(&spec.role),
            task: prompt,
        })
        .await?;
    let tokens_used = result.output.len() as u64;
    Ok(TaskExecution::new(result.output, tokens_used))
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
}
