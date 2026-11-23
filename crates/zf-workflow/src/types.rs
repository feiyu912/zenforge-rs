use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::WorkflowError;

/// A declarative workflow: a name and the steps to run.
///
/// The definition is plain JSON data; it holds no execution state. The same
/// definition can be run any number of times through
/// [`crate::WorkflowEngine::run`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDef {
    /// Human-readable workflow name, used in error messages.
    pub name: String,
    /// Every step, in declaration order. Execution follows the dependency
    /// graph, not this order.
    pub steps: Vec<StepDef>,
}

/// One step of a [`WorkflowDef`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepDef {
    /// Unique id inside the definition; templates refer to it.
    pub id: String,
    /// Name of the tool to call, as registered in `zf_tools::ToolRegistry`.
    pub tool: String,
    /// Tool arguments. String values may contain `{{<step_id>.output}}`
    /// placeholders that are replaced with an earlier step's output.
    #[serde(default)]
    pub args: Value,
    /// Ids of the steps that must complete before this one runs.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

impl WorkflowDef {
    /// Parses a workflow definition from a JSON string.
    ///
    /// A syntax error or a shape mismatch is reported as
    /// [`WorkflowError::Parse`]. Graph problems (duplicate ids, dangling
    /// dependencies, cycles) are detected by the engine when it runs the
    /// definition.
    pub fn from_json_str(input: &str) -> Result<Self, WorkflowError> {
        serde_json::from_str(input).map_err(|error| WorkflowError::Parse(error.to_string()))
    }
}

/// Status of a whole workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStatus {
    /// Every step completed.
    Completed,
    /// At least one step failed; dependents may have been skipped.
    Failed,
}

/// Status of one step after a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StepStatus {
    /// The tool ran and returned output.
    Completed,
    /// The step did not complete: the tool was unknown, the call failed, a
    /// template could not be resolved, or a dependency did not complete.
    Failed {
        /// Human-readable failure reason.
        error: String,
    },
    /// A dependency failed or was skipped, so the step never ran.
    Skipped,
}

/// The settled outcome of one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    /// The step's id.
    pub id: String,
    /// What happened to the step, flattened beside `id` so the JSON shape is
    /// `{"id": ..., "status": "completed", ...}`.
    #[serde(flatten)]
    pub status: StepStatus,
    /// The tool's text output, present only for a completed step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

impl StepOutcome {
    pub(crate) fn completed(id: &str, output: String) -> Self {
        Self {
            id: id.to_string(),
            status: StepStatus::Completed,
            output: Some(output),
        }
    }

    pub(crate) fn failed(id: &str, error: impl Into<String>) -> Self {
        Self {
            id: id.to_string(),
            status: StepStatus::Failed {
                error: error.into(),
            },
            output: None,
        }
    }

    pub(crate) fn skipped(id: &str) -> Self {
        Self {
            id: id.to_string(),
            status: StepStatus::Skipped,
            output: None,
        }
    }
}

/// The settled outcome of one workflow run.
///
/// Steps are listed in execution order, which is a topological order of the
/// dependency graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowOutcome {
    /// `Completed` only when every step completed.
    pub status: WorkflowStatus,
    /// One outcome per declared step.
    pub steps: Vec<StepOutcome>,
}

impl WorkflowOutcome {
    /// Reports whether every step completed.
    pub fn is_completed(&self) -> bool {
        self.status == WorkflowStatus::Completed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const LINEAR: &str = r#"{
        "name": "greet",
        "steps": [
            {"id": "load", "tool": "read_file", "args": {"path": "name.txt"}},
            {"id": "greet", "tool": "say", "args": {"text": "hi {{load.output}}"},
             "depends_on": ["load"]}
        ]
    }"#;

    #[test]
    fn from_json_str_parses_steps_and_defaults() {
        let def = WorkflowDef::from_json_str(LINEAR).unwrap();
        assert_eq!(def.name, "greet");
        assert_eq!(def.steps.len(), 2);
        assert_eq!(def.steps[0].id, "load");
        assert_eq!(def.steps[0].args, json!({"path": "name.txt"}));
        assert!(def.steps[0].depends_on.is_empty());
        assert_eq!(def.steps[1].depends_on, vec!["load"]);
    }

    #[test]
    fn from_json_str_rejects_invalid_json() {
        let error = WorkflowDef::from_json_str("{not json").unwrap_err();
        assert!(matches!(error, WorkflowError::Parse(_)), "{error}");
    }

    #[test]
    fn from_json_str_rejects_a_missing_tool() {
        let error = WorkflowDef::from_json_str(r#"{"name":"x","steps":[{"id":"a"}]}"#).unwrap_err();
        assert!(matches!(error, WorkflowError::Parse(_)), "{error}");
    }

    #[test]
    fn outcomes_serialize_with_a_status_tag() {
        let outcome = WorkflowOutcome {
            status: WorkflowStatus::Failed,
            steps: vec![
                StepOutcome::completed("a", "out".to_string()),
                StepOutcome::failed("b", "boom"),
                StepOutcome::skipped("c"),
            ],
        };
        let encoded = serde_json::to_value(&outcome).unwrap();
        assert_eq!(encoded["status"], "failed");
        assert_eq!(encoded["steps"][0]["status"], "completed");
        assert_eq!(encoded["steps"][0]["output"], "out");
        assert_eq!(encoded["steps"][1]["status"], "failed");
        assert_eq!(encoded["steps"][1]["error"], "boom");
        assert_eq!(encoded["steps"][2]["status"], "skipped");
        assert!(encoded["steps"][2].get("output").is_none());

        let decoded: WorkflowOutcome = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, outcome);
    }
}
