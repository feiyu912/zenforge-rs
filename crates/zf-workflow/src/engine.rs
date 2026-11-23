use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use zf_tools::ToolRegistry;

use crate::error::WorkflowError;
use crate::template;
use crate::types::{
    StepDef, StepOutcome, StepStatus, WorkflowDef, WorkflowOutcome, WorkflowStatus,
};

/// Runs a [`WorkflowDef`] against a tool registry.
///
/// The engine owns no execution state: one engine may serve repeated runs, and
/// each run reads the definition it is handed.
pub struct WorkflowEngine {
    tools: Arc<ToolRegistry>,
}

impl WorkflowEngine {
    /// Builds an engine that resolves step tools in `tools`.
    pub fn new(tools: Arc<ToolRegistry>) -> Self {
        Self { tools }
    }

    /// Runs every step of `def` in dependency order.
    ///
    /// The steps are executed sequentially in a topological order of the
    /// dependency graph. Concurrency is deliberately deferred to a later
    /// milestone: a deterministic order keeps template resolution and
    /// failure isolation easy to reason about, and leaves the scheduling
    /// decision to a later change.
    ///
    /// A step whose dependency did not complete is marked
    /// [`StepStatus::Skipped`], together with every step that transitively
    /// depends on it. A step that is independent of the failure still runs.
    ///
    /// The engine returns an error only when the definition cannot be read or
    /// ordered: a malformed definition, duplicate ids, a dangling dependency
    /// or a cycle. Everything that happens to a single step — an unknown tool,
    /// a tool error, an unresolvable template — is reported in that step's
    /// [`StepOutcome`].
    pub async fn run(&self, def: &WorkflowDef) -> Result<WorkflowOutcome, WorkflowError> {
        let order = topological_order(def)?;
        let mut outcomes: HashMap<String, StepOutcome> = HashMap::with_capacity(order.len());
        let mut steps: Vec<StepOutcome> = Vec::with_capacity(order.len());

        for index in order {
            let step = &def.steps[index];
            let blocked = step.depends_on.iter().any(|dependency| {
                match outcomes.get(dependency.as_str()) {
                    Some(outcome) => outcome.status != StepStatus::Completed,
                    // Every dependency was validated and ordered before this
                    // step, so this is unreachable; treat it as blocked.
                    None => true,
                }
            });
            let outcome = if blocked {
                StepOutcome::skipped(&step.id)
            } else {
                self.run_step(step, &outcomes).await
            };
            outcomes.insert(step.id.clone(), outcome.clone());
            steps.push(outcome);
        }

        let status = if steps
            .iter()
            .all(|outcome| outcome.status == StepStatus::Completed)
        {
            WorkflowStatus::Completed
        } else {
            WorkflowStatus::Failed
        };
        Ok(WorkflowOutcome { status, steps })
    }

    /// Resolves one step's arguments and calls its tool. Every way this can go
    /// wrong becomes that step's failure, never an engine error.
    async fn run_step(
        &self,
        step: &StepDef,
        outcomes: &HashMap<String, StepOutcome>,
    ) -> StepOutcome {
        let args = match template::substitute(&step.args, outcomes) {
            Ok(args) => args,
            Err(error) => return StepOutcome::failed(&step.id, error),
        };
        let Some(tool) = self.tools.get(&step.tool) else {
            return StepOutcome::failed(&step.id, format!("unknown tool `{}`", step.tool));
        };
        match tool.call(args).await {
            Ok(output) => StepOutcome::completed(&step.id, output),
            Err(error) => StepOutcome::failed(&step.id, error.to_string()),
        }
    }
}

/// Orders the definition's steps with Kahn's algorithm.
///
/// Ready steps are visited in declaration order, so the order is deterministic
/// for a given definition. A cycle leaves the steps on the cycle unordered and
/// is reported with those ids in declaration order.
fn topological_order(def: &WorkflowDef) -> Result<Vec<usize>, WorkflowError> {
    let mut index_by_id: HashMap<&str, usize> = HashMap::with_capacity(def.steps.len());
    for (index, step) in def.steps.iter().enumerate() {
        if index_by_id.insert(step.id.as_str(), index).is_some() {
            return Err(WorkflowError::DuplicateStepId {
                workflow: def.name.clone(),
                step: step.id.clone(),
            });
        }
    }

    let mut indegree = vec![0usize; def.steps.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); def.steps.len()];
    for (index, step) in def.steps.iter().enumerate() {
        // A dependency named twice is one edge, not two.
        let mut seen: HashSet<usize> = HashSet::new();
        for dependency in &step.depends_on {
            let Some(&dependency_index) = index_by_id.get(dependency.as_str()) else {
                return Err(WorkflowError::UnknownDependency {
                    workflow: def.name.clone(),
                    step: step.id.clone(),
                    dependency: dependency.clone(),
                });
            };
            if !seen.insert(dependency_index) {
                continue;
            }
            indegree[index] += 1;
            dependents[dependency_index].push(index);
        }
    }

    let mut ready: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter(|(_, degree)| **degree == 0)
        .map(|(index, _)| index)
        .collect();
    let mut order = Vec::with_capacity(def.steps.len());
    while let Some(index) = ready.pop_front() {
        order.push(index);
        for &dependent in &dependents[index] {
            indegree[dependent] -= 1;
            if indegree[dependent] == 0 {
                ready.push_back(dependent);
            }
        }
    }

    if order.len() != def.steps.len() {
        let steps = def
            .steps
            .iter()
            .enumerate()
            .filter(|(index, _)| indegree[*index] > 0)
            .map(|(_, step)| step.id.clone())
            .collect();
        return Err(WorkflowError::Cycle {
            workflow: def.name.clone(),
            steps,
        });
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use serde_json::{Value, json};
    use zf_core::ZfError;
    use zf_tools::Tool;

    use super::*;

    struct FakeTool {
        name: &'static str,
        handler: Box<dyn Fn(Value) -> zf_core::Result<String> + Send + Sync>,
    }

    #[async_trait]
    impl Tool for FakeTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "a test tool"
        }

        fn parameters_schema(&self) -> Value {
            json!({"type": "object"})
        }

        async fn call(&self, args: Value) -> zf_core::Result<String> {
            (self.handler)(args)
        }
    }

    fn tool<F>(name: &'static str, handler: F) -> Arc<dyn Tool>
    where
        F: Fn(Value) -> zf_core::Result<String> + Send + Sync + 'static,
    {
        Arc::new(FakeTool {
            name,
            handler: Box::new(handler),
        })
    }

    fn registry(tools: Vec<Arc<dyn Tool>>) -> Arc<ToolRegistry> {
        let mut registry = ToolRegistry::new();
        for tool in tools {
            registry.register(tool);
        }
        Arc::new(registry)
    }

    fn step(id: &str, tool: &str, args: Value, depends_on: &[&str]) -> StepDef {
        StepDef {
            id: id.to_string(),
            tool: tool.to_string(),
            args,
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
        }
    }

    fn outcome_of<'a>(outcome: &'a WorkflowOutcome, id: &str) -> &'a StepOutcome {
        outcome
            .steps
            .iter()
            .find(|step| step.id == id)
            .unwrap_or_else(|| panic!("no outcome for step `{id}`"))
    }

    fn text_arg(args: &Value, path: &[&str]) -> String {
        let mut value = args;
        for key in path {
            value = &value[key];
        }
        value.as_str().unwrap_or_default().to_string()
    }

    #[tokio::test]
    async fn runs_linear_steps_and_substitutes_the_previous_output() {
        let engine = WorkflowEngine::new(registry(vec![tool("echo", |args| {
            Ok(text_arg(&args, &["text"]))
        })]));
        let def = WorkflowDef {
            name: "linear".to_string(),
            steps: vec![
                step("first", "echo", json!({"text": "hello"}), &[]),
                step(
                    "second",
                    "echo",
                    json!({"text": "got {{first.output}}"}),
                    &["first"],
                ),
            ],
        };

        let outcome = engine.run(&def).await.unwrap();
        assert_eq!(outcome.status, WorkflowStatus::Completed);
        assert!(outcome.is_completed());
        assert_eq!(
            outcome.steps,
            vec![
                StepOutcome {
                    id: "first".to_string(),
                    status: StepStatus::Completed,
                    output: Some("hello".to_string()),
                },
                StepOutcome {
                    id: "second".to_string(),
                    status: StepStatus::Completed,
                    output: Some("got hello".to_string()),
                },
            ]
        );
    }

    #[tokio::test]
    async fn orders_a_diamond_dag_topologically() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorder = {
            let calls = Arc::clone(&calls);
            tool("record", move |args| {
                let label = text_arg(&args, &["label"]);
                calls.lock().unwrap().push(label.clone());
                Ok(label)
            })
        };
        let engine = WorkflowEngine::new(registry(vec![recorder]));
        let def = WorkflowDef {
            name: "diamond".to_string(),
            steps: vec![
                step("root", "record", json!({"label": "root"}), &[]),
                step("left", "record", json!({"label": "left"}), &["root"]),
                step("right", "record", json!({"label": "right"}), &["root"]),
                step(
                    "join",
                    "record",
                    json!({"label": "join"}),
                    &["left", "right"],
                ),
            ],
        };

        let outcome = engine.run(&def).await.unwrap();
        assert_eq!(outcome.status, WorkflowStatus::Completed);
        let ran: Vec<String> = calls.lock().unwrap().clone();
        assert_eq!(ran, vec!["root", "left", "right", "join"]);

        let position = |id: &str| outcome.steps.iter().position(|step| step.id == id).unwrap();
        assert!(position("root") < position("left"));
        assert!(position("root") < position("right"));
        assert!(position("left") < position("join"));
        assert!(position("right") < position("join"));
    }

    #[tokio::test]
    async fn reports_a_cycle_instead_of_running() {
        let engine = WorkflowEngine::new(registry(Vec::new()));
        let def = WorkflowDef {
            name: "cyclic".to_string(),
            steps: vec![
                step("a", "anything", json!({}), &["b"]),
                step("b", "anything", json!({}), &["a"]),
            ],
        };

        let error = engine.run(&def).await.unwrap_err();
        assert_eq!(
            error,
            WorkflowError::Cycle {
                workflow: "cyclic".to_string(),
                steps: vec!["a".to_string(), "b".to_string()],
            }
        );
        assert!(error.to_string().contains("cycle"));
    }

    #[tokio::test]
    async fn skips_dependents_of_a_failure_and_runs_independent_branches() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorder = {
            let calls = Arc::clone(&calls);
            tool("record", move |args| {
                let label = text_arg(&args, &["label"]);
                calls.lock().unwrap().push(label.clone());
                Ok(label)
            })
        };
        let engine = WorkflowEngine::new(registry(vec![
            tool("fail", |_| Err(ZfError::Tool("boom".to_string()))),
            recorder,
        ]));
        let def = WorkflowDef {
            name: "isolation".to_string(),
            steps: vec![
                step("doomed", "fail", json!({}), &[]),
                step(
                    "dependent",
                    "record",
                    json!({"label": "dependent"}),
                    &["doomed"],
                ),
                step(
                    "transitive",
                    "record",
                    json!({"label": "transitive"}),
                    &["dependent"],
                ),
                step(
                    "independent",
                    "record",
                    json!({"label": "independent"}),
                    &[],
                ),
            ],
        };

        let outcome = engine.run(&def).await.unwrap();
        assert_eq!(outcome.status, WorkflowStatus::Failed);

        match &outcome_of(&outcome, "doomed").status {
            StepStatus::Failed { error } => assert!(error.contains("boom"), "{error}"),
            other => panic!("expected a failure, got {other:?}"),
        }
        assert_eq!(
            outcome_of(&outcome, "dependent").status,
            StepStatus::Skipped
        );
        assert_eq!(
            outcome_of(&outcome, "transitive").status,
            StepStatus::Skipped
        );

        let independent = outcome_of(&outcome, "independent");
        assert_eq!(independent.status, StepStatus::Completed);
        assert_eq!(independent.output.as_deref(), Some("independent"));
        assert_eq!(*calls.lock().unwrap(), vec!["independent"]);
    }

    #[tokio::test]
    async fn an_unknown_tool_fails_its_step_not_the_engine() {
        let engine = WorkflowEngine::new(registry(Vec::new()));
        let def = WorkflowDef {
            name: "unknown-tool".to_string(),
            steps: vec![
                step("ghost", "missing", json!({}), &[]),
                step("after", "missing", json!({}), &["ghost"]),
            ],
        };

        let outcome = engine.run(&def).await.unwrap();
        assert_eq!(outcome.status, WorkflowStatus::Failed);
        match &outcome_of(&outcome, "ghost").status {
            StepStatus::Failed { error } => {
                assert!(error.contains("unknown tool"), "{error}");
                assert!(error.contains("missing"), "{error}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        assert_eq!(outcome_of(&outcome, "after").status, StepStatus::Skipped);
    }

    #[tokio::test]
    async fn resolves_multiple_placeholders_through_nested_args() {
        let engine = WorkflowEngine::new(registry(vec![
            tool("constant", |args| Ok(text_arg(&args, &["value"]))),
            tool("capture", |args| {
                Ok(serde_json::to_string(&args).expect("args serialize"))
            }),
        ]));
        let def = WorkflowDef {
            name: "placeholders".to_string(),
            steps: vec![
                step("a", "constant", json!({"value": "A"}), &[]),
                step("b", "constant", json!({"value": "B"}), &[]),
                step(
                    "c",
                    "capture",
                    json!({
                        "text": "{{a.output}}/{{b.output}}/{{a.output}}",
                        "nested": {"tail": "<{{b.output}}>"},
                        "list": ["{{a.output}}", 7]
                    }),
                    &[],
                ),
                step("d", "capture", json!({"text": "{{missing.output}}"}), &[]),
            ],
        };

        let outcome = engine.run(&def).await.unwrap();
        assert_eq!(outcome.status, WorkflowStatus::Failed);

        let output = outcome_of(&outcome, "c").output.as_deref().unwrap();
        let captured: Value = serde_json::from_str(output).unwrap();
        assert_eq!(
            captured,
            json!({
                "text": "A/B/A",
                "nested": {"tail": "<B>"},
                "list": ["A", 7]
            })
        );

        match &outcome_of(&outcome, "d").status {
            StepStatus::Failed { error } => {
                assert!(error.contains("`missing`"), "{error}");
                assert!(error.contains("has not produced output"), "{error}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_duplicate_step_ids() {
        let engine = WorkflowEngine::new(registry(Vec::new()));
        let def = WorkflowDef {
            name: "duplicates".to_string(),
            steps: vec![
                step("a", "t", json!({}), &[]),
                step("a", "t", json!({}), &[]),
            ],
        };

        let error = engine.run(&def).await.unwrap_err();
        assert_eq!(
            error,
            WorkflowError::DuplicateStepId {
                workflow: "duplicates".to_string(),
                step: "a".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn rejects_a_dependency_on_an_unknown_step() {
        let engine = WorkflowEngine::new(registry(Vec::new()));
        let def = WorkflowDef {
            name: "dangling".to_string(),
            steps: vec![step("a", "t", json!({}), &["ghost"])],
        };

        let error = engine.run(&def).await.unwrap_err();
        assert_eq!(
            error,
            WorkflowError::UnknownDependency {
                workflow: "dangling".to_string(),
                step: "a".to_string(),
                dependency: "ghost".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn completes_an_empty_workflow() {
        let engine = WorkflowEngine::new(registry(Vec::new()));
        let def = WorkflowDef {
            name: "empty".to_string(),
            steps: Vec::new(),
        };

        let outcome = engine.run(&def).await.unwrap();
        assert_eq!(outcome.status, WorkflowStatus::Completed);
        assert!(outcome.steps.is_empty());
    }
}
