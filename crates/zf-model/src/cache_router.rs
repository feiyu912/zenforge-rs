//! Prefix-cache-aware endpoint routing.
//!
//! A [`CacheAwareRouter`] keeps per-endpoint telemetry (in-flight load, moving
//! average TTFT, recently seen prompt prefixes) and scores every candidate so
//! that calls carrying a warm prefix stay pinned to the worker that already
//! holds that cache, while saturated workers spill over to cooler ones.
//!
//! [`CacheAwareModelClient`] wires the router into the [`ModelClient`] trait:
//! it reads the cache key off the request, picks an endpoint, holds the
//! dispatch guard across the call, and records the completion.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use zf_core::{Result, ZfError};

use crate::{CompletionRequest, CompletionResponse, ModelClient};

/// Static configuration for one cache-aware endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEndpointConfig {
    pub id: String,
    /// Maximum concurrent requests the endpoint should hold before it is
    /// considered saturated.
    pub max_concurrency: usize,
    /// Whether the endpoint can serve prompt prefixes from a local cache.
    pub supports_prefix_cache: bool,
    /// How many recent hot prefixes the endpoint remembers.
    pub hot_prefix_capacity: usize,
}

impl CacheEndpointConfig {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            max_concurrency: 1,
            supports_prefix_cache: false,
            hot_prefix_capacity: 16,
        }
    }

    pub fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = max_concurrency;
        self
    }

    pub fn with_prefix_cache(mut self, supports_prefix_cache: bool) -> Self {
        self.supports_prefix_cache = supports_prefix_cache;
        self
    }

    pub fn with_hot_prefix_capacity(mut self, hot_prefix_capacity: usize) -> Self {
        self.hot_prefix_capacity = hot_prefix_capacity;
        self
    }
}

/// Aggregate routing telemetry across all endpoints.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CacheRouterStats {
    pub total_dispatched: u64,
    pub prefix_hit_dispatches: u64,
}

impl CacheRouterStats {
    /// Fraction of dispatches that landed on an endpoint already holding the
    /// request's prefix; `0.0` when nothing has been dispatched yet.
    pub fn hit_affinity_rate(&self) -> f64 {
        if self.total_dispatched == 0 {
            return 0.0;
        }
        self.prefix_hit_dispatches as f64 / self.total_dispatched as f64
    }
}

#[derive(Debug, Clone)]
struct EndpointState {
    config: CacheEndpointConfig,
    hot_prefixes: VecDeque<String>,
    in_flight: usize,
    ewma_ttft_ms: f64,
    total_dispatched: u64,
    prefix_hit_dispatches: u64,
}

impl EndpointState {
    fn new(config: CacheEndpointConfig) -> Self {
        Self {
            config,
            hot_prefixes: VecDeque::new(),
            in_flight: 0,
            ewma_ttft_ms: 50.0,
            total_dispatched: 0,
            prefix_hit_dispatches: 0,
        }
    }

    fn is_warm(&self, prefix_key: &str) -> bool {
        self.hot_prefixes.iter().any(|p| p == prefix_key)
    }

    fn touch_prefix(&mut self, prefix_key: &str) {
        if let Some(position) = self.hot_prefixes.iter().position(|p| p == prefix_key) {
            if let Some(existing) = self.hot_prefixes.remove(position) {
                self.hot_prefixes.push_back(existing);
            }
        } else if self.config.hot_prefix_capacity > 0 {
            while self.hot_prefixes.len() >= self.config.hot_prefix_capacity {
                self.hot_prefixes.pop_front();
            }
            self.hot_prefixes.push_back(prefix_key.to_string());
        }
    }

    fn score(&self, prefix_key: Option<&str>, estimated_tokens: u64) -> f64 {
        let capacity = self.config.max_concurrency.max(1) as f64;
        let mut load_penalty = (self.in_flight as f64 / capacity) * 100.0;
        if self.in_flight >= self.config.max_concurrency {
            load_penalty += 200.0;
        }
        let latency_penalty = self.ewma_ttft_ms * 0.05;
        let prefix_bonus = match prefix_key {
            Some(key) if self.config.supports_prefix_cache && self.is_warm(key) => {
                45.0 + (estimated_tokens as f64 / 1000.0).min(30.0)
            }
            _ => 0.0,
        };
        load_penalty + latency_penalty - prefix_bonus
    }
}

impl PartialEq for EndpointState {
    fn eq(&self, other: &Self) -> bool {
        self.config == other.config
    }
}

#[derive(Debug)]
struct RouterState {
    endpoints: Vec<EndpointState>,
    total_dispatched: u64,
    prefix_hit_dispatches: u64,
}

impl RouterState {
    fn find_mut(&mut self, endpoint_id: &str) -> Option<&mut EndpointState> {
        self.endpoints
            .iter_mut()
            .find(|endpoint| endpoint.config.id == endpoint_id)
    }
}

/// Routes requests to endpoints by prefix-cache affinity and load.
///
/// Cheap to clone: every clone shares the same endpoint table and counters.
#[derive(Debug, Clone)]
pub struct CacheAwareRouter {
    state: Arc<Mutex<RouterState>>,
}

impl CacheAwareRouter {
    pub fn new(configs: Vec<CacheEndpointConfig>) -> Self {
        let endpoints = configs.into_iter().map(EndpointState::new).collect();
        Self {
            state: Arc::new(Mutex::new(RouterState {
                endpoints,
                total_dispatched: 0,
                prefix_hit_dispatches: 0,
            })),
        }
    }

    /// Adds an endpoint; registering a duplicate id is ignored.
    pub fn register_endpoint(&self, config: CacheEndpointConfig) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .endpoints
            .iter()
            .any(|endpoint| endpoint.config.id == config.id)
        {
            return;
        }
        state.endpoints.push(EndpointState::new(config));
    }

    /// Picks the lowest-scoring endpoint, or `None` when none is registered.
    pub fn select_endpoint(
        &self,
        prefix_key: Option<&str>,
        estimated_tokens: u64,
    ) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .endpoints
            .iter()
            .enumerate()
            .filter(|(_, endpoint)| endpoint.in_flight < endpoint.config.max_concurrency)
            .min_by(|(left_index, left), (right_index, right)| {
                left.score(prefix_key, estimated_tokens)
                    .partial_cmp(&right.score(prefix_key, estimated_tokens))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| left_index.cmp(right_index))
            })
            .or_else(|| {
                state
                    .endpoints
                    .iter()
                    .enumerate()
                    .min_by(|(left_index, left), (right_index, right)| {
                        left.score(prefix_key, estimated_tokens)
                            .partial_cmp(&right.score(prefix_key, estimated_tokens))
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| left_index.cmp(right_index))
                    })
            })
            .map(|(_, endpoint)| endpoint.config.id.clone())
    }

    /// Marks a dispatch in flight; dropping the returned guard releases it.
    pub fn record_dispatch(&self, endpoint_id: &str, prefix_key: Option<&str>) -> DispatchGuard {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut prefix_hit = false;
        if let Some(endpoint) = state.find_mut(endpoint_id) {
            endpoint.in_flight += 1;
            endpoint.total_dispatched += 1;
            if let Some(key) = prefix_key
                && endpoint.config.supports_prefix_cache
            {
                if endpoint.is_warm(key) {
                    endpoint.prefix_hit_dispatches += 1;
                    prefix_hit = true;
                }
                // Optimistically mark the prefix as warming on this endpoint so
                // concurrent followers with the same prefix coalesce onto it
                // instead of scattering across cold workers.
                endpoint.touch_prefix(key);
            }
        }
        state.total_dispatched += 1;
        if prefix_hit {
            state.prefix_hit_dispatches += 1;
        }
        DispatchGuard {
            router: self.clone(),
            endpoint_id: endpoint_id.to_string(),
        }
    }

    /// Records a finished call: updates the TTFT moving average and promotes
    /// the prefix to the hot set.
    pub fn record_completion(&self, endpoint_id: &str, ttft_ms: f64, prefix_key: Option<&str>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(endpoint) = state.find_mut(endpoint_id) {
            endpoint.ewma_ttft_ms = endpoint.ewma_ttft_ms * 0.7 + ttft_ms * 0.3;
            if let Some(key) = prefix_key
                && endpoint.config.supports_prefix_cache
            {
                endpoint.touch_prefix(key);
            }
        }
    }

    /// Totals across every endpoint.
    pub fn stats(&self) -> CacheRouterStats {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        CacheRouterStats {
            total_dispatched: state.total_dispatched,
            prefix_hit_dispatches: state.prefix_hit_dispatches,
        }
    }

    /// Per-endpoint stats in registration order.
    pub fn endpoint_stats(&self) -> Vec<(String, u64, u64, usize)> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .endpoints
            .iter()
            .map(|endpoint| {
                (
                    endpoint.config.id.clone(),
                    endpoint.total_dispatched,
                    endpoint.prefix_hit_dispatches,
                    endpoint.in_flight,
                )
            })
            .collect()
    }
}

/// Releases one in-flight slot on the endpoint it was created for.
#[derive(Debug)]
pub struct DispatchGuard {
    router: CacheAwareRouter,
    endpoint_id: String,
}

impl DispatchGuard {
    pub fn endpoint_id(&self) -> &str {
        &self.endpoint_id
    }
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        let mut state = self.router.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(endpoint) = state.find_mut(&self.endpoint_id) {
            endpoint.in_flight = endpoint.in_flight.saturating_sub(1);
        }
    }
}

/// A [`ModelClient`] that dispatches each call to the best-scoring endpoint
/// for the request's prompt cache key.
pub struct CacheAwareModelClient {
    clients: BTreeMap<String, Arc<dyn ModelClient>>,
    router: CacheAwareRouter,
}

impl CacheAwareModelClient {
    pub fn new(clients: BTreeMap<String, Arc<dyn ModelClient>>, router: CacheAwareRouter) -> Self {
        Self { clients, router }
    }

    /// The router shared with this client, for stats or manual dispatch.
    pub fn router(&self) -> &CacheAwareRouter {
        &self.router
    }
}

fn estimate_prompt_tokens(request: &CompletionRequest) -> u64 {
    let bytes: usize = request
        .messages
        .iter()
        .map(|message| message.content.len())
        .sum();
    (bytes as u64) / 4
}

#[async_trait]
impl ModelClient for CacheAwareModelClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let prefix_key = request.prompt_cache_key.clone();
        let prefix_key = prefix_key.as_deref();
        let estimated_tokens = estimate_prompt_tokens(&request);
        let endpoint_id = self
            .router
            .select_endpoint(prefix_key, estimated_tokens)
            .ok_or_else(|| ZfError::Model("no cache-aware endpoint registered".into()))?;
        let client = self
            .clients
            .get(&endpoint_id)
            .cloned()
            .ok_or_else(|| ZfError::Model(format!("cache-aware router chose unknown endpoint {endpoint_id}")))?;
        let started = Instant::now();
        let guard = self.router.record_dispatch(&endpoint_id, prefix_key);
        let result = client.complete(request).await;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.router
            .record_completion(&endpoint_id, elapsed_ms, prefix_key);
        drop(guard);
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use tokio::sync::mpsc;

    use super::*;
    use crate::FakeModel;
    use zf_core::Message;

    fn endpoint(id: &str, max_concurrency: usize, supports_prefix_cache: bool) -> CacheEndpointConfig {
        CacheEndpointConfig {
            id: id.to_string(),
            max_concurrency,
            supports_prefix_cache,
            hot_prefix_capacity: 8,
        }
    }

    #[test]
    fn warm_worker_at_partial_load_beats_cold_idle_worker() {
        let router = CacheAwareRouter::new(vec![
            endpoint("a", 10, true),
            endpoint("b", 10, true),
            endpoint("c", 10, true),
        ]);
        router.record_completion("a", 30.0, Some("prefix-1"));
        for _ in 0..4 {
            std::mem::forget(router.record_dispatch("a", None));
        }
        assert_eq!(
            router.select_endpoint(Some("prefix-1"), 512).as_deref(),
            Some("a")
        );
        // A cold prefix still prefers the idle, unloaded worker over a loaded one.
        assert_eq!(
            router.select_endpoint(Some("cold-prefix"), 512).as_deref(),
            Some("b")
        );
    }

    #[test]
    fn saturated_worker_spills_over() {
        let router = CacheAwareRouter::new(vec![
            endpoint("a", 2, true),
            endpoint("b", 2, true),
            endpoint("c", 2, true),
        ]);
        router.record_completion("a", 5.0, Some("prefix-1"));
        let _g1 = router.record_dispatch("a", Some("prefix-1"));
        let _g2 = router.record_dispatch("a", Some("prefix-1"));
        assert_eq!(
            router.select_endpoint(Some("prefix-1"), 512).as_deref(),
            Some("b")
        );
    }

    struct SimulatedWorker {
        id: String,
        calls: Arc<AtomicU32>,
        delay_ms: u64,
        response: &'static str,
    }

    #[async_trait]
    impl ModelClient for SimulatedWorker {
        async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            Ok(CompletionResponse::text([self.id.as_str(), self.response].join(":")))
        }
    }

    #[tokio::test]
    async fn model_client_routes_end_to_end_with_high_prefix_affinity() {
        let calls: Vec<Arc<AtomicU32>> = (0..3).map(|_| Arc::new(AtomicU32::new(0))).collect();
        let mut clients: BTreeMap<String, Arc<dyn ModelClient>> = BTreeMap::new();
        let ids = ["e0", "e1", "e2"];
        for (index, id) in ids.iter().enumerate() {
            clients.insert(
                id.to_string(),
                Arc::new(SimulatedWorker {
                    id: id.to_string(),
                    calls: Arc::clone(&calls[index]),
                    delay_ms: 5,
                    response: "ok",
                }),
            );
        }
        let router = CacheAwareRouter::new(vec![
            endpoint("e0", 8, true),
            endpoint("e1", 8, true),
            endpoint("e2", 8, true),
        ]);
        let client = Arc::new(CacheAwareModelClient::new(clients, router.clone()));

        let prefixes = ["p0", "p1", "p2"];
        // Round 0: send all 3 cold prefixes concurrently so each warms a distinct worker.
        let mut handles = Vec::new();
        for prefix in prefixes {
            let client = Arc::clone(&client);
            handles.push(tokio::spawn(async move {
                let request =
                    CompletionRequest::new(vec![Message::user(format!("{prefix} body 0"))])
                        .with_prompt_cache_key(prefix);
                client.complete(request).await.unwrap().content
            }));
        }
        let mut responses = Vec::new();
        for handle in handles {
            responses.push(handle.await.unwrap());
        }
        // Rounds 1..3: subsequent requests for each prefix stick to their warm worker.
        for round in 1..3 {
            for prefix in prefixes {
                let request =
                    CompletionRequest::new(vec![Message::user(format!("{prefix} body {round}"))])
                        .with_prompt_cache_key(prefix);
                let response = client.complete(request).await.unwrap();
                responses.push(response.content);
            }
        }
        assert_eq!(responses.len(), 9);
        assert!(responses.iter().all(|content| content.ends_with(":ok")));

        let stats = router.stats();
        assert_eq!(stats.total_dispatched, 9);
        assert!(
            stats.hit_affinity_rate() >= 0.6,
            "affinity rate {} too low: {:?}",
            stats.hit_affinity_rate(),
            stats
        );
        let per_endpoint = router.endpoint_stats();
        assert!(
            per_endpoint.iter().all(|(_, _, _, in_flight)| *in_flight == 0),
            "guards must release in-flight slots: {per_endpoint:?}"
        );
        assert!(
            calls.iter().all(|calls| calls.load(Ordering::SeqCst) > 0),
            "work should spread across all workers"
        );
    }

    #[tokio::test]
    async fn concurrent_calls_spread_across_workers_via_guards() {
        let calls: Vec<Arc<AtomicU32>> = (0..2).map(|_| Arc::new(AtomicU32::new(0))).collect();
        let mut clients: BTreeMap<String, Arc<dyn ModelClient>> = BTreeMap::new();
        for (index, id) in ["a", "b"].iter().enumerate() {
            clients.insert(
                id.to_string(),
                Arc::new(SimulatedWorker {
                    id: id.to_string(),
                    calls: Arc::clone(&calls[index]),
                    delay_ms: 20,
                    response: "ok",
                }),
            );
        }
        let router = CacheAwareRouter::new(vec![endpoint("a", 1, true), endpoint("b", 1, true)]);
        let client = Arc::new(CacheAwareModelClient::new(clients, router.clone()));

        let (tx, mut rx) = mpsc::unbounded_channel();
        for _ in 0..4 {
            let client = Arc::clone(&client);
            let tx = tx.clone();
            tokio::spawn(async move {
                let request = CompletionRequest::new(vec![Message::user("shared")])
                    .with_prompt_cache_key("prefix");
                let response = client.complete(request).await.unwrap();
                let _ = tx.send(response.content);
            });
        }
        drop(tx);
        let mut received = 0;
        while rx.recv().await.is_some() {
            received += 1;
        }
        assert_eq!(received, 4);
        assert_eq!(router.stats().total_dispatched, 4);
        assert!(
            calls.iter().all(|calls| calls.load(Ordering::SeqCst) > 0),
            "both workers should have served at least one call"
        );
    }

    #[test]
    fn fake_model_can_stand_in_for_a_single_endpoint() {
        let mut clients: BTreeMap<String, Arc<dyn ModelClient>> = BTreeMap::new();
        clients.insert(
            "only".to_string(),
            Arc::new(FakeModel::new(vec![CompletionResponse::text("hi")])),
        );
        let router = CacheAwareRouter::new(vec![endpoint("only", 1, false)]);
        let client = CacheAwareModelClient::new(clients, router.clone());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let response = runtime
            .block_on(client.complete(CompletionRequest::new(vec![Message::user("x")])))
            .unwrap();
        assert_eq!(response.content, "hi");
        assert_eq!(router.stats().total_dispatched, 1);
        assert_eq!(router.stats().hit_affinity_rate(), 0.0);
    }

    #[test]
    fn hot_prefixes_are_bounded_by_capacity() {
        let router = CacheAwareRouter::new(vec![CacheEndpointConfig {
            id: "a".to_string(),
            max_concurrency: 4,
            supports_prefix_cache: true,
            hot_prefix_capacity: 2,
        }]);
        router.record_completion("a", 10.0, Some("p1"));
        router.record_completion("a", 10.0, Some("p2"));
        router.record_completion("a", 10.0, Some("p3"));
        router.record_completion("a", 10.0, Some("p1"));
        let state = router.state.lock().unwrap();
        let endpoint = &state.endpoints[0];
        assert_eq!(endpoint.hot_prefixes.len(), 2);
        assert_eq!(
            endpoint.hot_prefixes.iter().cloned().collect::<Vec<_>>(),
            vec!["p3".to_string(), "p1".to_string()]
        );
    }

    #[test]
    fn dispatch_guard_releases_in_flight_slot_on_drop() {
        let router = CacheAwareRouter::new(vec![endpoint("a", 2, true)]);
        assert_eq!(router.select_endpoint(None, 0).as_deref(), Some("a"));
        let guard = router.record_dispatch("a", None);
        assert_eq!(router.endpoint_stats()[0].3, 1);
        drop(guard);
        assert_eq!(router.endpoint_stats()[0].3, 0);
        assert_eq!(router.stats().total_dispatched, 1);
    }

    #[test]
    fn hit_affinity_rate_is_zero_without_dispatches() {
        let stats = CacheRouterStats::default();
        assert_eq!(stats.hit_affinity_rate(), 0.0);
        let stats = CacheRouterStats {
            total_dispatched: 4,
            prefix_hit_dispatches: 3,
        };
        assert!((stats.hit_affinity_rate() - 0.75).abs() < f64::EPSILON);
    }
}
