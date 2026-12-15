use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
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
        "派发子代理任务：按 spec 选择子代理角色，把 task 交给它独立运行，返回其最终输出。"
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
                "task": { "type": "string" }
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

        let result = self
            .orchestrator
            .run_one(SubagentTask {
                spec,
                task: task.to_string(),
            })
            .await
            .map_err(|error| ZfError::Tool(format!("subagent run failed: {error}")))?;

        Ok(format!(
            "[{}] run {}: {}",
            result.name, result.run_id, result.output
        ))
    }
}
