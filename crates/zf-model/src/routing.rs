//! Model routing: pick a primary client by task/complexity, then fall back.
//!
//! A [`RoutingModelClient`] wraps a set of labelled clients and one policy. For
//! every call it asks the policy which clients to try, in order, and returns
//! the first response that succeeds. That single primitive covers the two
//! shapes the reference needs: a *router* that sends a call to a
//! task-specific model, and a *fallback chain* that moves to the next model
//! when the preferred one is unavailable.
//!
//! The chain is a plain ordered list, so a primary with a couple of backups is
//! just a short list; there is no separate "fallback" concept to keep in sync
//! with it.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use zf_core::{Result, ZfError};

use crate::{CompletionRequest, CompletionResponse, ModelClient};

/// What the caller knows about the call being routed.
///
/// Both fields are optional so a caller with nothing to say still routes (to
/// the default) and a policy that only looks at one of them ignores the other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteContext {
    /// The task kind, e.g. `"review"`, `"plan"`, `"chat"`.
    pub task: Option<String>,
    /// How demanding the call is. Higher means harder; policies usually map a
    /// threshold to a stronger model.
    pub complexity: Option<u8>,
}

impl RouteContext {
    /// A context carrying only a task kind.
    pub fn task(task: impl Into<String>) -> Self {
        Self {
            task: Some(task.into()),
            ..Self::default()
        }
    }

    /// A context carrying only a complexity score.
    pub fn complexity(complexity: u8) -> Self {
        Self {
            complexity: Some(complexity),
            ..Self::default()
        }
    }

    /// A context carrying both.
    pub fn new(task: impl Into<String>, complexity: u8) -> Self {
        Self {
            task: Some(task.into()),
            complexity: Some(complexity),
        }
    }
}

/// Chooses which clients to try, in order, for one call.
///
/// Returning an empty list is a configuration error the client reports as a
/// failed call; a label that names no client is skipped so one stale mapping
/// cannot take the whole route down.
pub trait RoutingPolicy: Send + Sync {
    /// The ordered labels to try for `context`.
    fn route(&self, context: &RouteContext) -> Vec<String>;
}

/// Static routing: a default client plus optional per-task and complexity
/// overrides, each becoming the head of the fallback chain.
///
/// A call resolves its primary label as: the task override if the task is
/// known, otherwise the complexity override if the score reaches
/// [`TaskRoutingPolicy::with_complexity_threshold`], otherwise the default.
/// The primary is followed by `fallback` in the order given. This is the port
/// of the reference's label lookup with the "one primary, many backups" shape.
#[derive(Debug, Clone)]
pub struct TaskRoutingPolicy {
    /// Label of the client used when nothing more specific matches.
    pub default: String,
    /// Task name to client label.
    pub tasks: BTreeMap<String, String>,
    /// Client label used when `complexity` is at or above the threshold.
    pub complex: Option<String>,
    /// The complexity score at or above which `complex` applies.
    pub complexity_threshold: u8,
    /// Backup labels tried, in order, after the primary fails.
    pub fallback: Vec<String>,
}

impl TaskRoutingPolicy {
    /// A policy that always routes to `default` with no overrides or backups.
    pub fn new(default: impl Into<String>) -> Self {
        Self {
            default: default.into(),
            tasks: BTreeMap::new(),
            complex: None,
            complexity_threshold: 0,
            fallback: Vec::new(),
        }
    }

    /// Routes calls whose task is `task` to `label`.
    pub fn with_task(mut self, task: impl Into<String>, label: impl Into<String>) -> Self {
        self.tasks.insert(task.into(), label.into());
        self
    }

    /// Routes calls at or above `threshold` to `label`.
    pub fn with_complexity_threshold(mut self, threshold: u8, label: impl Into<String>) -> Self {
        self.complexity_threshold = threshold;
        self.complex = Some(label.into());
        self
    }

    /// Appends a backup tried after the primary.
    pub fn with_fallback(mut self, label: impl Into<String>) -> Self {
        self.fallback.push(label.into());
        self
    }

    /// The primary label for `context`, before the fallback chain.
    fn primary(&self, context: &RouteContext) -> String {
        if let Some(label) = context
            .task
            .as_deref()
            .and_then(|task| self.tasks.get(task))
        {
            return label.clone();
        }
        if let (Some(label), Some(score)) = (&self.complex, context.complexity)
            && score >= self.complexity_threshold
        {
            return label.clone();
        }
        self.default.clone()
    }
}

impl RoutingPolicy for TaskRoutingPolicy {
    fn route(&self, context: &RouteContext) -> Vec<String> {
        let primary = self.primary(context);
        let mut chain = vec![primary.clone()];
        for label in &self.fallback {
            if label != &primary {
                chain.push(label.clone());
            }
        }
        chain
    }
}

/// A [`ModelClient`] that routes each call through a policy over a set of
/// labelled clients, trying the resulting chain until one succeeds.
pub struct RoutingModelClient {
    clients: BTreeMap<String, Arc<dyn ModelClient>>,
    policy: Arc<dyn RoutingPolicy>,
    context: RouteContext,
}

impl RoutingModelClient {
    /// Builds a router over `clients` (keyed by label) using `policy`.
    ///
    /// The client routes with a [`RouteContext`] whose `task` is `default_task`
    /// and no complexity; use [`RoutingModelClient::with_context`] for a richer
    /// context or [`RoutingModelClient::for_request`] to route one call.
    pub fn new(
        clients: impl IntoIterator<Item = (String, Arc<dyn ModelClient>)>,
        policy: Arc<dyn RoutingPolicy>,
        default_task: impl Into<String>,
    ) -> Self {
        Self {
            clients: clients.into_iter().collect(),
            policy,
            context: RouteContext::task(default_task),
        }
    }

    /// Replaces the default routing context every `complete` uses.
    pub fn with_context(mut self, context: RouteContext) -> Self {
        self.context = context;
        self
    }

    /// A handle that routes every call with `context`, ignoring the default.
    pub fn for_request(&self, context: RouteContext) -> RoutedModelClient {
        RoutedModelClient {
            clients: self.clients.clone(),
            policy: Arc::clone(&self.policy),
            context,
        }
    }

    /// The labels this router knows, in sorted order.
    pub fn labels(&self) -> Vec<String> {
        self.clients.keys().cloned().collect()
    }

    /// The ordered labels the policy selects for `context`, exactly as the
    /// router would try them.
    pub fn plan(&self, context: &RouteContext) -> Vec<String> {
        self.policy.route(context)
    }

    fn dispatch_sync(&self, context: &RouteContext) -> Vec<Arc<dyn ModelClient>> {
        self.policy
            .route(context)
            .into_iter()
            .filter_map(|label| self.clients.get(&label).cloned())
            .collect()
    }
}

/// A routing handle pinned to one context; returned by
/// [`RoutingModelClient::for_request`].
pub struct RoutedModelClient {
    clients: BTreeMap<String, Arc<dyn ModelClient>>,
    policy: Arc<dyn RoutingPolicy>,
    context: RouteContext,
}

impl RoutedModelClient {
    fn chain(&self) -> Vec<Arc<dyn ModelClient>> {
        self.policy
            .route(&self.context)
            .into_iter()
            .filter_map(|label| self.clients.get(&label).cloned())
            .collect()
    }
}

/// Tries each client in `chain` in order, returning the first success.
///
/// Runs the shared fallback logic for both router types. An empty chain and an
/// exhausted chain both fail with a [`ZfError::Model`], so a misconfigured
/// policy and a real outage are distinguishable.
async fn complete_chain(
    chain: Vec<Arc<dyn ModelClient>>,
    request: CompletionRequest,
) -> Result<CompletionResponse> {
    let total = chain.len();
    if total == 0 {
        return Err(ZfError::Model(
            "model routing selected no known client".into(),
        ));
    }
    let mut last_error = ZfError::Model("model routing failed".into());
    for (index, client) in chain.into_iter().enumerate() {
        match client.complete(request.clone()).await {
            Ok(response) => return Ok(response),
            Err(error) if index + 1 == total => {
                return Err(ZfError::Model(format!(
                    "all {total} routed models failed; last error: {error}"
                )));
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

#[async_trait]
impl ModelClient for RoutingModelClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        complete_chain(self.dispatch_sync(&self.context), request).await
    }
}

#[async_trait]
impl ModelClient for RoutedModelClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        complete_chain(self.chain(), request).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::fake::FakeModel;

    /// A client that always fails, counting how often it was called.
    struct FailingModel {
        calls: Arc<AtomicU32>,
    }

    #[async_trait]
    impl ModelClient for FailingModel {
        async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ZfError::Model("unavailable".into()))
        }
    }

    fn ok(text: &str) -> Arc<dyn ModelClient> {
        Arc::new(FakeModel::new(vec![CompletionResponse::text(text)]))
    }

    fn call() -> CompletionRequest {
        CompletionRequest::new(vec![zf_core::Message::user("hi")])
    }

    #[test]
    fn task_override_routes_and_falls_back_to_the_chain() {
        let policy = TaskRoutingPolicy::new("default")
            .with_task("review", "reviewer")
            .with_fallback("backup");
        assert_eq!(
            policy.route(&RouteContext::task("review")),
            vec!["reviewer", "backup"]
        );
        assert_eq!(
            policy.route(&RouteContext::task("chat")),
            vec!["default", "backup"]
        );
    }

    #[test]
    fn complexity_picks_the_strong_model_at_or_above_the_threshold() {
        let policy = TaskRoutingPolicy::new("small").with_complexity_threshold(7, "large");
        assert_eq!(policy.route(&RouteContext::complexity(6)), vec!["small"]);
        assert_eq!(policy.route(&RouteContext::complexity(7)), vec!["large"]);
        assert_eq!(policy.route(&RouteContext::complexity(9)), vec!["large"]);
        assert_eq!(policy.route(&RouteContext::default()), vec!["small"]);
    }

    #[test]
    fn a_fallback_equal_to_the_primary_is_not_tried_twice() {
        let policy = TaskRoutingPolicy::new("a")
            .with_fallback("a")
            .with_fallback("b");
        assert_eq!(policy.route(&RouteContext::default()), vec!["a", "b"]);
    }

    #[tokio::test]
    async fn routing_sends_the_call_to_the_task_specific_client() {
        let policy = Arc::new(TaskRoutingPolicy::new("default").with_task("review", "reviewer"));
        let router = RoutingModelClient::new(
            [
                ("default".to_string(), ok("from default")),
                ("reviewer".to_string(), ok("from reviewer")),
            ],
            policy,
            "chat",
        );

        let response = router.complete(call()).await.unwrap();
        assert_eq!(response.content, "from default");

        let reviewed = router
            .for_request(RouteContext::task("review"))
            .complete(call())
            .await
            .unwrap();
        assert_eq!(reviewed.content, "from reviewer");
    }

    #[tokio::test]
    async fn a_failing_primary_falls_back_to_the_next_client() {
        let calls = Arc::new(AtomicU32::new(0));
        let policy = Arc::new(TaskRoutingPolicy::new("primary").with_fallback("backup"));
        let router = RoutingModelClient::new(
            [
                (
                    "primary".to_string(),
                    Arc::new(FailingModel {
                        calls: Arc::clone(&calls),
                    }) as Arc<dyn ModelClient>,
                ),
                ("backup".to_string(), ok("rescued")),
            ],
            policy,
            "chat",
        );

        let response = router.complete(call()).await.unwrap();
        assert_eq!(response.content, "rescued");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "primary tried once");
    }

    #[tokio::test]
    async fn every_client_failing_reports_the_last_error() {
        let policy = Arc::new(TaskRoutingPolicy::new("a").with_fallback("b"));
        let router = RoutingModelClient::new(
            [
                (
                    "a".to_string(),
                    Arc::new(FailingModel {
                        calls: Arc::new(AtomicU32::new(0)),
                    }) as Arc<dyn ModelClient>,
                ),
                (
                    "b".to_string(),
                    Arc::new(FailingModel {
                        calls: Arc::new(AtomicU32::new(0)),
                    }) as Arc<dyn ModelClient>,
                ),
            ],
            policy,
            "chat",
        );

        let error = router.complete(call()).await.unwrap_err().to_string();
        assert!(error.contains("all 2 routed models failed"), "{error}");
        assert!(error.contains("unavailable"), "{error}");
    }

    #[tokio::test]
    async fn unknown_labels_are_skipped_and_an_empty_route_is_an_error() {
        // The policy names a client that was never registered; routing to it
        // alone must fail rather than silently succeed elsewhere.
        let policy = Arc::new(TaskRoutingPolicy::new("ghost"));
        let router =
            RoutingModelClient::new([("real".to_string(), ok("should not run"))], policy, "chat");
        assert_eq!(router.labels(), vec!["real".to_string()]);
        assert_eq!(router.plan(&router.context), vec!["ghost".to_string()]);

        let error = router.complete(call()).await.unwrap_err().to_string();
        assert!(error.contains("selected no known client"), "{error}");
    }
}
