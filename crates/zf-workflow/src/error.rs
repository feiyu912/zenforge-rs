use thiserror::Error;

/// An engine-level workflow failure.
///
/// Only a definition that cannot be read or ordered is an engine error. A
/// missing tool, a failed tool call and an unresolvable template are reported
/// per step through [`crate::StepStatus::Failed`] instead, so the independent
/// branches of a workflow still run.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WorkflowError {
    /// The definition text was not valid JSON, or did not have the expected
    /// shape.
    #[error("workflow definition is not valid JSON: {0}")]
    Parse(String),
    /// Two steps share the same id, so no step could be resolved unambiguously.
    #[error("workflow `{workflow}` declares step `{step}` more than once")]
    DuplicateStepId {
        /// Name of the workflow being ordered.
        workflow: String,
        /// The id declared more than once.
        step: String,
    },
    /// A step names a dependency that no step in the definition provides.
    #[error("workflow `{workflow}` step `{step}` depends on unknown step `{dependency}`")]
    UnknownDependency {
        /// Name of the workflow being ordered.
        workflow: String,
        /// The step holding the dangling dependency.
        step: String,
        /// The dependency id that does not exist.
        dependency: String,
    },
    /// The dependency graph is cyclic, so no topological order exists.
    #[error("workflow `{workflow}` has a dependency cycle among steps: {}", .steps.join(", "))]
    Cycle {
        /// Name of the workflow being ordered.
        workflow: String,
        /// The steps left unordered by the cycle, in definition order.
        steps: Vec<String>,
    },
}
