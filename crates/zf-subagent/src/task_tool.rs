use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, RunId, ZfError};
use zf_tools::Tool;

use crate::orchestrator::SubagentOrchestrator;
use crate::types::{SubagentSpec, SubagentTask};

/// Name the tool registers under in a [`zf_tools::ToolRegistry`].
pub const TASK_TOOL_NAME: &str = "task";

/// Built-in `task` tool: dispatches one subagent task by spec name.
///
/// The roster is fixed at construction so a model can only reach the roles the
/// host installed; an unknown name is a tool error rather than a silent
/// fallback. Every call runs one child run through the shared
/// [`SubagentOrchestrator`], so the child gets its own run id, event log and
/// checkpoint.
///
/// Passing `subagent_run_id` resumes an existing child run with the new task
/// instead of starting a fresh one, so a delegated teammate keeps its
/// checkpointed conversation across calls.
pub struct TaskTool {
    orchestrator: Arc<SubagentOrchestrator>,
    roster: HashMap<String, SubagentSpec>,
}

impl TaskTool {
    /// Builds the tool over a roster of subagent specs.
    ///
    /// # Errors
    ///
    /// Returns [`ZfError::Tool`] when two specs share a name: silently letting
    /// the later one win would make the reachable role depend on input order.
    pub fn new(
        orchestrator: Arc<SubagentOrchestrator>,
        specs: Vec<SubagentSpec>,
    ) -> Result<Arc<Self>> {
        let mut roster = HashMap::with_capacity(specs.len());
        for spec in specs {
            if roster.contains_key(&spec.name) {
                return Err(ZfError::Tool(format!(
                    "duplicate subagent spec: {}",
                    spec.name
                )));
            }
            roster.insert(spec.name.clone(), spec);
        }
        Ok(Arc::new(Self {
            orchestrator,
            roster,
        }))
    }

    /// Spec names this tool can dispatch, sorted.
    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.roster.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }
}

#[async_trait]
impl Tool for TaskTool {
    fn name(&self) -> &str {
        TASK_TOOL_NAME
    }

    fn description(&self) -> &str {
        "派发子代理任务：按 spec 选择子代理角色，把 task 交给它独立运行，返回其最终输出。\
传入 subagent_run_id 可在已存在的子代理会话上继续对话（保留其历史），而不是新建一个一次性子代理。"
    }

    fn parameters_schema(&self) -> Value {
        let specs = self.names();
        json!({
            "type": "object",
            "properties": {
                "spec": {
                    "type": "string",
                    "description": format!(
                        "Registered subagent role to dispatch. Must be one of: {}",
                        specs.join(", ")
                    ),
                    "enum": specs
                },
                "task": { "type": "string" },
                "subagent_run_id": {
                    "type": "string",
                    "description": "Optional persistent child run id returned by an earlier `task` call. When given, the new task continues that child's checkpointed conversation instead of starting a disposable run."
                }
            },
            "required": ["spec", "task"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let spec_name = args
            .get("spec")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("task tool requires a `spec` string".to_string()))?;
        let task = args
            .get("task")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("task tool requires a `task` string".to_string()))?;
        let spec = self.roster.get(spec_name).cloned().ok_or_else(|| {
            ZfError::Tool(format!(
                "unknown subagent spec: {spec_name} (known: {})",
                self.names().join(", ")
            ))
        })?;
        let resume_run_id = args
            .get("subagent_run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| RunId(id.to_string()));

        let result = match resume_run_id {
            Some(run_id) => self
                .orchestrator
                .continue_one(
                    run_id,
                    SubagentTask {
                        spec,
                        task: task.to_string(),
                        kind: Some("subagent".to_string()),
                        spawn_depth: self.orchestrator.current_depth(),
                    },
                )
                .await
                .map_err(|error| {
                    ZfError::Tool(format!("subagent run failed to resume: {error}"))
                })?,
            None => self
                .orchestrator
                .run_one(SubagentTask {
                    spec,
                    task: task.to_string(),
                    kind: Some("subagent".to_string()),
                    spawn_depth: self.orchestrator.current_depth(),
                })
                .await
                .map_err(|error| ZfError::Tool(format!("subagent run failed: {error}")))?,
        };

        Ok(format!(
            "[{}] subagent_run_id={} run {}: {}",
            result.name, result.run_id, result.run_id, result.output
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use zf_core::{Config, Role};
    use zf_model::{CompletionRequest, CompletionResponse, FakeModel, ModelClient};
    use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::ToolRegistry;

    use super::*;
    use crate::builtin::builtin_specs;

    fn harness(
        model: Arc<dyn ModelClient>,
    ) -> (Arc<TaskTool>, Arc<JsonlEventLog>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let orchestrator = Arc::new(SubagentOrchestrator::new(
            model,
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Arc::new(ToolRegistry::new()),
            Config::new(dir.path()),
        ));
        let tool = TaskTool::new(orchestrator, builtin_specs()).unwrap();
        (tool, event_log, dir)
    }

    /// Echoes the last user message, recording how many messages the model
    /// saw per call so resumption can be observed as a growing transcript.
    struct TranscriptModel {
        seen: Mutex<Vec<usize>>,
    }

    #[async_trait]
    impl ModelClient for TranscriptModel {
        async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
            self.seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(request.messages.len());
            let last = request
                .messages
                .iter()
                .rev()
                .find(|message| message.role == Role::User)
                .map(|message| message.content.clone())
                .unwrap_or_default();
            Ok(CompletionResponse::text(format!("echo: {last}")))
        }
    }

    #[test]
    fn schema_offers_an_optional_subagent_run_id() {
        let (tool, _log, _dir) = harness(Arc::new(FakeModel::new(vec![])));
        let schema = tool.parameters_schema();
        assert_eq!(
            schema["properties"]["subagent_run_id"]["type"],
            json!("string")
        );
        assert_eq!(schema["required"], json!(["spec", "task"]));
    }

    #[tokio::test]
    async fn call_returns_the_child_run_id() {
        let (tool, event_log, _dir) =
            harness(Arc::new(FakeModel::new(vec![CompletionResponse::text(
                "done",
            )])));
        let output = tool
            .call(json!({ "spec": "helper", "task": "do it" }))
            .await
            .unwrap();
        assert!(output.contains("subagent_run_id="), "{output}");
        assert!(output.ends_with("done"), "{output}");

        let marker = "subagent_run_id=";
        let start = output.find(marker).unwrap() + marker.len();
        let child_id = output[start..].split_whitespace().next().unwrap();
        let records = event_log
            .read_all(&RunId(child_id.to_string()))
            .await
            .unwrap();
        assert!(!records.is_empty(), "child run must exist in the event log");
    }

    #[tokio::test]
    async fn subagent_run_id_continues_the_same_child_run() {
        let model = Arc::new(TranscriptModel {
            seen: Mutex::new(Vec::new()),
        });
        let (tool, event_log, _dir) = harness(model.clone());

        let first = tool
            .call(json!({ "spec": "helper", "task": "first task" }))
            .await
            .unwrap();
        let marker = "subagent_run_id=";
        let start = first.find(marker).unwrap() + marker.len();
        let child_id = first[start..]
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();

        let second = tool
            .call(json!({
                "spec": "helper",
                "task": "second task",
                "subagent_run_id": child_id
            }))
            .await
            .unwrap();
        assert!(
            second.contains(&format!("subagent_run_id={child_id}")),
            "resumed call must report the same child run id: {second}"
        );

        // The second call sees the first turn's messages plus the new task.
        let seen = model
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(seen.len(), 2);
        assert!(
            seen[1] > seen[0],
            "resumed run must carry the previous transcript: {seen:?}"
        );
        let records = event_log.read_all(&RunId(child_id)).await.unwrap();
        let resumed = records
            .iter()
            .filter(|record| matches!(record.event, zf_core::Event::RunResumed { .. }))
            .count();
        assert_eq!(resumed, 1, "resume must log a run_resumed event");
    }

    #[tokio::test]
    async fn resume_of_unknown_run_is_a_tool_error() {
        let (tool, _log, _dir) = harness(Arc::new(FakeModel::new(vec![])));
        let error = tool
            .call(json!({
                "spec": "helper",
                "task": "x",
                "subagent_run_id": "does-not-exist"
            }))
            .await
            .unwrap_err();
        assert!(matches!(error, ZfError::Tool(_)), "{error:?}");
        assert!(error.to_string().contains("resume"), "{error}");
    }
}
