use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::watch;
use zf_core::{Result, ZfError};

use crate::Tool;

/// Maximum number of entries the read-only result cache holds.
const MAX_CACHE_ENTRIES: usize = 512;
/// TTL applied to network-backed read-only tools (`web_search` / `web_fetch`).
const NETWORK_TTL: Duration = Duration::from_secs(30);

/// Point-in-time counters describing how much work [`SharedToolCache`] avoided.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolCacheStats {
    pub total_calls: u64,
    pub cache_hits: u64,
    pub singleflight_coalesced: u64,
    pub misses: u64,
    pub invalidations: u64,
}

/// One resolved singleflight outcome shared with every waiter.
type FlightOutcome = std::result::Result<String, String>;

/// The state of one in-flight call key.
enum Flight {
    /// A leader is currently executing; followers await its broadcast.
    Leading,
    /// The leader finished and its outcome is latched in the slot's watch
    /// channel so any waiter that has not been woken yet still sees the result.
    Completed,
}

/// Internal singleflight slot: the shared flight state plus the watch sender
/// used to wake followers and hand them the latched outcome. The channel's
/// initial value is `None` (not ready); the leader publishes `Some(outcome)`.
struct FlightSlot {
    state: Flight,
    tx: Option<watch::Sender<Option<FlightOutcome>>>,
}

/// A cached successful read-only tool output.
#[derive(Debug, Clone)]
struct CacheEntry {
    output: String,
    epoch: u64,
    stored_at: Instant,
    ttl: Option<Duration>,
}

impl CacheEntry {
    fn is_fresh(&self, epoch: u64) -> bool {
        if self.epoch != epoch {
            return false;
        }
        match self.ttl {
            Some(ttl) => self.stored_at.elapsed() <= ttl,
            None => true,
        }
    }
}

/// The mutable state guarded by the cache's mutex: result cache and in-flight
/// flight slots.
#[derive(Default)]
struct CacheState {
    cache: HashMap<String, CacheEntry>,
    flights: HashMap<String, FlightSlot>,
}

/// A shared, thread-safe tool execution cache with singleflight
/// deduplication, a bounded read-only result cache, and automatic
/// write-invalidation.
///
/// Cloning shares the same underlying state via `Arc`.
#[derive(Clone)]
pub struct SharedToolCache {
    state: Arc<Mutex<CacheState>>,
    epoch: Arc<AtomicU64>,
    total_calls: Arc<AtomicU64>,
    cache_hits: Arc<AtomicU64>,
    singleflight_coalesced: Arc<AtomicU64>,
    misses: Arc<AtomicU64>,
    invalidations: Arc<AtomicU64>,
}

impl Default for SharedToolCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedToolCache {
    /// Creates an empty cache with a fresh workspace epoch.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(CacheState::default())),
            epoch: Arc::new(AtomicU64::new(0)),
            total_calls: Arc::new(AtomicU64::new(0)),
            cache_hits: Arc::new(AtomicU64::new(0)),
            singleflight_coalesced: Arc::new(AtomicU64::new(0)),
            misses: Arc::new(AtomicU64::new(0)),
            invalidations: Arc::new(AtomicU64::new(0)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current workspace epoch. Reads only serve cache entries matching
    /// this epoch; mutating writes bump it.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Snapshot of the cumulative execution counters.
    pub fn stats(&self) -> ToolCacheStats {
        ToolCacheStats {
            total_calls: self.total_calls.load(Ordering::SeqCst),
            cache_hits: self.cache_hits.load(Ordering::SeqCst),
            singleflight_coalesced: self.singleflight_coalesced.load(Ordering::SeqCst),
            misses: self.misses.load(Ordering::SeqCst),
            invalidations: self.invalidations.load(Ordering::SeqCst),
        }
    }

    /// Total calls avoided by the cache: direct cache hits plus singleflight
    /// coalesces.
    pub fn duplicate_calls_saved(&self) -> u64 {
        self.cache_hits.load(Ordering::SeqCst) + self.singleflight_coalesced.load(Ordering::SeqCst)
    }

    /// Runs `tool` with `args`, applying caching, singleflight and invalidation.
    ///
    /// - Non-read-only tools always execute directly and bump the workspace
    ///   epoch (recording an invalidation) so subsequent local reads never
    ///   serve stale data.
    /// - Read-only tools serve a fresh cache entry when present, coalesce
    ///   concurrent identical calls onto one leader via singleflight, and
    ///   otherwise execute and cache the successful output.
    pub async fn execute(&self, tool: &dyn Tool, args: Value) -> Result<String> {
        self.total_calls.fetch_add(1, Ordering::SeqCst);

        if !tool.is_read_only() {
            let outcome = tool.call(args).await;
            // Invalidate every cached read and advance the epoch so in-flight
            // reads from the old epoch cannot repopulate the cache.
            self.epoch.fetch_add(1, Ordering::SeqCst);
            self.invalidations.fetch_add(1, Ordering::SeqCst);
            self.lock().cache.clear();
            return outcome;
        }

        let key = canonical_key(tool.name(), &args);
        let ttl = self.ttl_for(tool.name());

        // Fast path: fresh cache entry within the current epoch.
        {
            let mut state = self.lock();
            let epoch = self.epoch.load(Ordering::SeqCst);
            if let Some(entry) = state.cache.get(&key) {
                if entry.is_fresh(epoch) {
                    let output = entry.output.clone();
                    drop(state);
                    self.cache_hits.fetch_add(1, Ordering::SeqCst);
                    return Ok(output);
                }
                state.cache.remove(&key);
            }
        }

        // Singleflight: claim leadership or subscribe to the leader's result.
        enum Role {
            Leader,
            Follower(watch::Receiver<Option<FlightOutcome>>),
        }
        let role = {
            let mut state = self.lock();
            let start_new_leader = match state.flights.get(&key) {
                None => true,
                Some(slot) => matches!(slot.state, Flight::Completed),
            };

            if start_new_leader {
                let (tx, _rx) = watch::channel(None);
                state.flights.insert(
                    key.clone(),
                    FlightSlot {
                        state: Flight::Leading,
                        tx: Some(tx),
                    },
                );
                Role::Leader
            } else {
                // A leader is already executing this key; subscribe to wakeups.
                let slot = state.flights.get(&key).expect("flight exists");
                Role::Follower(slot.tx.as_ref().expect("leading flight has sender").subscribe())
            }
        };

        match role {
            Role::Leader => {
                // Cancel-safety guard: if the leader future is dropped mid-await
                // (e.g. by team early termination), remove the leading slot so
                // followers wake immediately and future callers can start fresh.
                struct FlightGuard {
                    state: Arc<Mutex<CacheState>>,
                    key: String,
                    completed: bool,
                }
                impl Drop for FlightGuard {
                    fn drop(&mut self) {
                        if !self.completed {
                            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                            state.flights.remove(&self.key);
                        }
                    }
                }
                let mut guard = FlightGuard {
                    state: Arc::clone(&self.state),
                    key: key.clone(),
                    completed: false,
                };

                self.misses.fetch_add(1, Ordering::SeqCst);
                let start_epoch = self.epoch.load(Ordering::SeqCst);
                let outcome = tool.call(args).await;
                let result: FlightOutcome = match &outcome {
                    Ok(output) => Ok(output.clone()),
                    Err(error) => Err(error.to_string()),
                };

                let mut state = self.lock();
                if let Ok(output) = &outcome {
                    let current_epoch = self.epoch.load(Ordering::SeqCst);
                    // Only cache if no mutating write invalidated the workspace
                    // while this read was in flight.
                    if current_epoch == start_epoch {
                        if state.cache.len() >= MAX_CACHE_ENTRIES && !state.cache.contains_key(&key)
                        {
                            evict_one(&mut state);
                        }
                        state.cache.insert(
                            key.clone(),
                            CacheEntry {
                                output: output.clone(),
                                epoch: start_epoch,
                                stored_at: Instant::now(),
                                ttl,
                            },
                        );
                    }
                }
                if let Some(slot) = state.flights.get_mut(&key) {
                    slot.state = Flight::Completed;
                    // Publish the latched result and drop the sender, which
                    // wakes every current and future subscriber.
                    let _ = slot.tx.take().map(|tx| tx.send(Some(result)));
                }
                guard.completed = true;
                drop(state);
                outcome
            }
            Role::Follower(mut rx) => {
                let outcome = loop {
                    // The channel starts as `None`; wait for the leader's value.
                    if let Some(outcome) = rx.borrow_and_update().clone() {
                        break outcome;
                    }
                    if rx.changed().await.is_err() {
                        // Sender dropped after publishing; read the final value.
                        if let Some(outcome) = rx.borrow().clone() {
                            break outcome;
                        }
                        break Err("leader dropped without publishing a result".to_string());
                    }
                };
                self.singleflight_coalesced.fetch_add(1, Ordering::SeqCst);
                outcome.map_err(ZfError::Tool)
            }
        }
    }

    fn ttl_for(&self, tool_name: &str) -> Option<Duration> {
        match tool_name {
            "web_search" | "web_fetch" => Some(NETWORK_TTL),
            _ => None,
        }
    }
}

fn evict_one(state: &mut CacheState) {
    if let Some(key) = state.cache.keys().next().cloned() {
        state.cache.remove(&key);
    }
}

/// Builds a canonical cache key: tool name plus JSON arguments with object
/// keys recursively sorted so key order no longer affects identity.
pub fn canonical_key(tool_name: &str, args: &Value) -> String {
    let canonical = canonicalize(args);
    format!("{tool_name}:{canonical}")
}

/// Recursively sorts every JSON object's keys into a deterministic string.
fn canonicalize(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            let mut out = String::from("{");
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(*key).unwrap_or_default());
                out.push(':');
                out.push_str(&canonicalize(&map[*key]));
            }
            out.push('}');
            out
        }
        _ => serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::AtomicUsize;

    /// A read-only tool that holds the leader inside `call` until the test
    /// releases a gated watch flag, maximising the overlap window so all
    /// followers reach the singleflight gate before the leader completes.
    struct GatedReadTool {
        gate: Arc<watch::Sender<bool>>,
        calls: Arc<AtomicUsize>,
        value: String,
    }

    impl GatedReadTool {
        async fn wait_for_release(&self) {
            let mut rx = self.gate.subscribe();
            let _ = rx.wait_for(|open| *open).await;
        }
    }

    #[async_trait]
    impl Tool for GatedReadTool {
        fn name(&self) -> &str {
            "slow_read"
        }
        fn description(&self) -> &str {
            "test read-only tool"
        }
        fn parameters_schema(&self) -> Value {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "a": { "type": "integer" },
                    "b": { "type": "integer" }
                }
            })
        }
        fn is_read_only(&self) -> bool {
            true
        }
        async fn call(&self, _args: Value) -> Result<String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.wait_for_release().await;
            Ok(self.value.clone())
        }
    }

    /// A read-only tool that records how many times it executed and returns a
    /// mutable counter so tests can observe re-execution after invalidation.
    struct CountingReadTool {
        calls: Arc<AtomicUsize>,
        value: Arc<Mutex<String>>,
    }

    #[async_trait]
    impl Tool for CountingReadTool {
        fn name(&self) -> &str {
            "counting_read"
        }
        fn description(&self) -> &str {
            "test read tool"
        }
        fn parameters_schema(&self) -> Value {
            serde_json::json!({ "type": "object" })
        }
        fn is_read_only(&self) -> bool {
            true
        }
        async fn call(&self, _args: Value) -> Result<String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.value.lock().unwrap().clone())
        }
    }

    /// A mutating tool that writes a new value into shared state.
    struct MutatingTool {
        value: Arc<Mutex<String>>,
    }

    #[async_trait]
    impl Tool for MutatingTool {
        fn name(&self) -> &str {
            "mutating"
        }
        fn description(&self) -> &str {
            "test mutating tool"
        }
        fn parameters_schema(&self) -> Value {
            serde_json::json!({ "type": "object" })
        }
        async fn call(&self, args: Value) -> Result<String> {
            let next = args
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            *self.value.lock().unwrap() = next;
            Ok("ok".to_string())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ten_concurrent_identical_reads_run_the_tool_once_and_coalesce_nine() {
        let cache = SharedToolCache::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let (gate, _rx) = watch::channel(false);
        let gate = Arc::new(gate);
        let tool = Arc::new(GatedReadTool {
            gate: Arc::clone(&gate),
            calls: Arc::clone(&calls),
            value: "shared result".to_string(),
        });
        let args = serde_json::json!({ "a": 1, "b": 2 });

        // Spawn every caller; the leader blocks inside `call` on the gate, so
        // all 9 followers reach the singleflight gate while it is in flight.
        let mut handles = Vec::new();
        for _ in 0..10 {
            let cache = cache.clone();
            let tool = Arc::clone(&tool);
            let args = args.clone();
            handles.push(tokio::spawn(async move {
                cache.execute(tool.as_ref(), args).await.unwrap()
            }));
        }

        // Wait until the leader has entered `call` and followers have had a
        // chance to register as waiters (the call is held open meanwhile).
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let flights = cache.lock().flights.len();
            if calls.load(Ordering::SeqCst) == 1 && flights == 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "leader never entered the tool"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // Give the 9 followers a brief moment to subscribe, then release.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = gate.send(true);

        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.await.unwrap());
        }

        assert!(
            results.iter().all(|r| r == "shared result"),
            "every caller must receive the leader's output: {results:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "only the leader may run the underlying tool"
        );
        let stats = cache.stats();
        assert_eq!(stats.total_calls, 10);
        assert_eq!(stats.singleflight_coalesced, 9);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.cache_hits, 0);
        assert_eq!(cache.duplicate_calls_saved(), 9);
    }

    #[tokio::test]
    async fn subsequent_identical_read_is_a_cache_hit() {
        let cache = SharedToolCache::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let tool = CountingReadTool {
            calls: Arc::clone(&calls),
            value: Arc::new(Mutex::new("cached".to_string())),
        };
        let args = serde_json::json!({ "a": 1 });

        let first = cache.execute(&tool, args.clone()).await.unwrap();
        assert_eq!(first, "cached");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let second = cache.execute(&tool, args.clone()).await.unwrap();
        assert_eq!(second, "cached");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "second identical read must hit the cache, not re-run the tool"
        );

        let stats = cache.stats();
        assert_eq!(stats.cache_hits, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.total_calls, 2);
        assert_eq!(cache.duplicate_calls_saved(), 1);
    }

    #[tokio::test]
    async fn mutating_write_invalidates_epoch_and_forces_read_reexecution() {
        let cache = SharedToolCache::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(Mutex::new("before".to_string()));
        let reader = CountingReadTool {
            calls: Arc::clone(&calls),
            value: Arc::clone(&shared),
        };
        let writer = MutatingTool {
            value: Arc::clone(&shared),
        };

        let first = cache.execute(&reader, serde_json::json!({})).await.unwrap();
        assert_eq!(first, "before");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Mutating write advances the epoch and clears the cache.
        cache
            .execute(&writer, serde_json::json!({ "value": "after" }))
            .await
            .unwrap();
        let stats = cache.stats();
        assert_eq!(stats.invalidations, 1);
        assert_eq!(cache.epoch(), 1);

        // Next read must re-run the tool and see the updated value.
        let second = cache.execute(&reader, serde_json::json!({})).await.unwrap();
        assert_eq!(second, "after");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "read must re-execute after a mutating write"
        );
    }

    #[test]
    fn canonical_key_is_argument_order_independent() {
        let a = serde_json::json!({ "b": 1, "a": 2 });
        let b = serde_json::json!({ "a": 2, "b": 1 });
        assert_eq!(canonical_key("tool", &a), canonical_key("tool", &b));

        let nested_a = serde_json::json!({ "outer": { "y": 1, "x": 2 }, "z": [3, { "d": 4, "c": 5 }] });
        let nested_b = serde_json::json!({ "z": [3, { "c": 5, "d": 4 }], "outer": { "x": 2, "y": 1 } });
        assert_eq!(
            canonical_key("tool", &nested_a),
            canonical_key("tool", &nested_b)
        );
    }

    #[tokio::test]
    async fn canonical_key_order_independence_serves_the_same_cache_entry() {
        let cache = SharedToolCache::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let tool = CountingReadTool {
            calls: Arc::clone(&calls),
            value: Arc::new(Mutex::new("same".to_string())),
        };

        cache
            .execute(&tool, serde_json::json!({ "b": 1, "a": 2 }))
            .await
            .unwrap();
        cache
            .execute(&tool, serde_json::json!({ "a": 2, "b": 1 }))
            .await
            .unwrap();

        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "key order must not change cache identity"
        );
        assert_eq!(cache.stats().cache_hits, 1);
    }
}
