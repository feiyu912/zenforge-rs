use std::sync::Arc;

use zf_core::{Config, Result, ZfError};
use zf_model::ModelClient;
use zf_runtime::Runner;
use zf_store::{CheckpointStore, EventLog};
use zf_tools::ToolRegistry;

use crate::types::{SubagentResult, SubagentTask};

/// Builds a registry containing only the tools named in `allowed`.
///
/// Names missing from `base` are skipped: a spec may narrow the base registry,
/// never widen it. Duplicate names are harmless.
pub fn filter_tools(base: &ToolRegistry, allowed: &[String]) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    for name in allowed {
        if let Some(tool) = base.get(name) {
            registry.register(tool);
        }
    }
    registry
}

/// Failure to collect a spawned subagent run.
#[derive(Debug, thiserror::Error)]
enum TaskJoinError {
    /// The child task panicked or the runtime shut down before it finished.
    #[error("subagent task failed to join: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// Runs [`SubagentTask`]s, each in a fresh [`Runner`] with its own tool
/// registry filtered down to the spec's `allowed_tools`.
///
/// Every task gets an independent run: a fresh [`zf_core::RunId`], its own
/// event-log directory, and its own checkpoint. Nothing is shared between
/// sibling runs except the immutable handles held here.
pub struct SubagentOrchestrator {
    model: Arc<dyn ModelClient>,
    event_log: Arc<dyn EventLog>,
    checkpoints: Arc<dyn CheckpointStore>,
    base_tools: Arc<ToolRegistry>,
    config: Config,
}

impl SubagentOrchestrator {
    pub fn new(
        model: Arc<dyn ModelClient>,
        event_log: Arc<dyn EventLog>,
        checkpoints: Arc<dyn CheckpointStore>,
        base_tools: Arc<ToolRegistry>,
        config: Config,
    ) -> Self {
        Self {
            model,
            event_log,
            checkpoints,
            base_tools,
            config,
        }
    }

    /// Runs one task to completion.
    ///
    /// The child prompt is the spec's system prompt, a blank line, and
    /// `Task: <task>`, so the role instructions and the work item travel
    /// together in the child's user message.
    pub async fn run_one(&self, task: SubagentTask) -> Result<SubagentResult> {
        let tools = filter_tools(&self.base_tools, &task.spec.allowed_tools);
        let runner = Runner::new(
            Arc::clone(&self.model),
            tools,
            Arc::clone(&self.event_log),
            Arc::clone(&self.checkpoints),
            self.config.clone(),
        );
        let prompt = format!("{}\n\nTask: {}", task.spec.system_prompt, task.task);
        let outcome = runner.run(&prompt).await?;
        Ok(SubagentResult {
            name: task.spec.name,
            run_id: outcome.run_id,
            output: outcome.content,
        })
    }

    /// Runs every task concurrently and returns one result per task, in input
    /// order.
    ///
    /// A task that panics is reported as [`ZfError::Run`] in its own slot; the
    /// remaining tasks are unaffected.
    pub async fn run_many(&self, tasks: Vec<SubagentTask>) -> Vec<Result<SubagentResult>> {
        let mut handles = Vec::with_capacity(tasks.len());
        for task in tasks {
            let orchestrator = Self {
                model: Arc::clone(&self.model),
                event_log: Arc::clone(&self.event_log),
                checkpoints: Arc::clone(&self.checkpoints),
                base_tools: Arc::clone(&self.base_tools),
                config: self.config.clone(),
            };
            handles.push(tokio::spawn(
                async move { orchestrator.run_one(task).await },
            ));
        }

        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            results.push(match handle.await {
                Ok(result) => result,
                Err(error) => Err(ZfError::Run(TaskJoinError::from(error).to_string())),
            });
        }
        results
    }
}
