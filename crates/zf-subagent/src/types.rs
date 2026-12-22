use serde::{Deserialize, Serialize};
use zf_core::RunId;

/// A reusable description of one subagent role.
///
/// The spec narrows what a child run may do: [`Self::system_prompt`] is folded
/// into the child prompt and [`Self::allowed_tools`] filters the tools its
/// runner can see. It cannot widen the base registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSpec {
    /// Role name, copied onto the resulting [`SubagentResult`].
    pub name: String,
    /// Instructions prepended to every task given to this subagent.
    pub system_prompt: String,
    /// Names of base-registry tools this subagent may call. Unknown names are
    /// ignored.
    pub allowed_tools: Vec<String>,
}

/// One task delegated to a [`SubagentSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTask {
    /// The role that runs the task.
    pub spec: SubagentSpec,
    /// The work item handed to the child run.
    pub task: String,
    /// Which delegation edge spawned this child: `"subagent"` for the `task`
    /// tool, `"team"` for a `team_run` DAG member. Carried to the spawn hook so
    /// the UI can tell a standalone subagent from a team member.
    #[serde(default)]
    pub kind: Option<String>,
    /// How many `task` delegation edges deep this task is. The root task is `0`;
    /// a child spawned by a level-`n` subagent is `n + 1`. Used with the
    /// orchestrator's recursion limit to stop nested delegation.
    #[serde(default)]
    pub spawn_depth: usize,
}

impl SubagentTask {
    /// The delegation kind reported to the spawn hook, defaulting to
    /// `"subagent"` when the caller did not tag the task.
    pub fn kind_label(&self) -> &str {
        self.kind.as_deref().unwrap_or("subagent")
    }
}

/// What one subagent run produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentResult {
    /// The spec name that ran the task.
    pub name: String,
    /// Identifier of the child run; its events live under this id.
    pub run_id: RunId,
    /// The child run's final assistant output.
    pub output: String,
}
