//! Fallback search router with circuit breaking and Reciprocal Rank Fusion.
//!
//! Providers are tried in configured priority order. A provider that fails is
//! put into a temporary cooldown (default 60s); after that window expires it
//! is eligible again. When `rrf_merge` is enabled, all healthy providers are
//! queried concurrently and their ranked lists are fused by Reciprocal Rank
//! Fusion after URL normalization, so duplicate hits (e.g. different
//! `utm_*` tracking params) collapse into one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::future::join_all;
use zf_core::{Result, ZfError};

use crate::provider::{SearchHit, SearchProvider};

/// Default cooldown applied to a failing provider.
pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);
/// Default RRF constant `k`.
pub const DEFAULT_RRF_K: f64 = 60.0;

/// Removes tracking params (`utm_*` and friends) and normalizes scheme/host
/// casing and trailing slash for deduplication and cache keys.
pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut url) = reqwest::Url::parse(trimmed) else {
        return trimmed.to_string();
    };
    if let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase())
        && url.host_str() != Some(host.as_str())
    {
        let _ = url.set_host(Some(&host));
    }
    let filtered: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !is_tracking_param(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if filtered.is_empty() {
        url.set_query(None);
    } else {
        let mut serializer = url.query_pairs_mut();
        serializer.clear();
        for (k, v) in filtered {
            serializer.append_pair(&k, &v);
        }
    }
    let mut out = url.to_string();
    if let Some(pos) = out.find('#') {
        out.truncate(pos);
    }
    // Trim trailing slash on non-root paths for dedup stability, before any
    // query string.
    let scheme_end = out.find("://").map(|i| i + 3).unwrap_or(0);
    let path_start = out[scheme_end..]
        .find('/')
        .map(|i| scheme_end + i)
        .unwrap_or(out.len());
    let query_start = out.find('?').unwrap_or(out.len());
    let path = &out[path_start..query_start];
    if path.len() > 1 && path.ends_with('/') {
        let mut trimmed = String::with_capacity(out.len());
        trimmed.push_str(&out[..query_start - 1]);
        trimmed.push_str(&out[query_start..]);
        out = trimmed;
    }
    out
}

/// True for common campaign/analytics query params stripped during dedup.
pub fn is_tracking_param(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("utm_")
        || matches!(
            key.as_str(),
            "gclid" | "fbclid" | "mc_cid" | "mc_eid" | "ref" | "ref_src" | "igshid" | "spm"
        )
}

/// Fuses `lists` using Reciprocal Rank Fusion: `score = sum 1/(k + rank)`.
///
/// Each provider list is deduplicated by [`normalize_url`] while preserving
/// first-seen title/snippet, then all candidates are sorted by fused score
/// descending (ties broken by earliest best rank).
pub fn rrf_merge(lists: &[Vec<SearchHit>], k: f64) -> Vec<SearchHit> {
    let mut scores: HashMap<String, f64> = HashMap::new();
    let mut first_seen: HashMap<String, SearchHit> = HashMap::new();
    let mut best_rank: HashMap<String, usize> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for list in lists {
        let mut seen_in_list: Vec<String> = Vec::new();
        for (rank, hit) in list.iter().enumerate() {
            let key = normalize_url(&hit.url);
            if key.is_empty() || seen_in_list.contains(&key) {
                continue;
            }
            seen_in_list.push(key.clone());
            let contribution = if k <= 0.0 {
                0.0
            } else {
                1.0 / (k + rank as f64)
            };
            *scores.entry(key.clone()).or_insert(0.0) += contribution;
            let entry = best_rank.entry(key.clone()).or_insert(rank);
            if rank < *entry {
                *entry = rank;
            }
            if !first_seen.contains_key(&key) {
                let mut dedup = hit.clone();
                dedup.url = key.clone();
                first_seen.insert(key.clone(), dedup);
                order.push(key);
            }
        }
    }
    let mut merged: Vec<(SearchHit, f64, usize)> = order
        .into_iter()
        .filter_map(|key| {
            let hit = first_seen.remove(&key)?;
            let score = scores.get(&key).copied().unwrap_or(0.0);
            Some((
                hit,
                score,
                best_rank.get(&key).copied().unwrap_or(usize::MAX),
            ))
        })
        .collect();
    merged.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.2.cmp(&b.2))
    });
    merged.into_iter().map(|(hit, _, _)| hit).collect()
}

fn now_millis() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let base = START.get_or_init(Instant::now);
    base.elapsed().as_millis() as u64
}

/// Tracks per-provider cooldown deadlines after consecutive failures.
struct Breaker {
    cooldown: Duration,
    failures: Mutex<HashMap<String, (u64, u64)>>, // name -> (consecutive_failures, cooldown_until_ms)
    clock: Arc<AtomicU64>,
}

impl Breaker {
    fn new(cooldown: Duration) -> Self {
        Self {
            cooldown,
            failures: Mutex::new(HashMap::new()),
            clock: Arc::new(AtomicU64::new(0)),
        }
    }

    fn now(&self) -> u64 {
        let manual = self.clock.load(Ordering::Relaxed);
        if manual != 0 { manual } else { now_millis() }
    }

    fn is_open(&self, name: &str) -> bool {
        let map = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        match map.get(name) {
            Some((_, until)) => self.now() < *until,
            None => false,
        }
    }

    fn record_failure(&self, name: &str) {
        let mut map = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.now();
        let entry = map.entry(name.to_string()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = now + self.cooldown.as_millis() as u64;
    }

    fn record_success(&self, name: &str) {
        let mut map = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        map.remove(name);
    }
}

/// Result of a routed search, including which providers answered.
#[derive(Debug, Clone, Default)]
pub struct RoutedSearch {
    pub hits: Vec<SearchHit>,
    /// Providers that returned at least one hit (or answered successfully).
    pub providers_used: Vec<String>,
}

/// Priority-ordered fallback router.
pub struct FallbackSearchRouter {
    providers: Vec<Arc<dyn SearchProvider>>,
    breaker: Breaker,
    rrf_merge: bool,
    rrf_k: f64,
}

impl FallbackSearchRouter {
    pub fn new(providers: Vec<Arc<dyn SearchProvider>>) -> Self {
        Self {
            providers,
            breaker: Breaker::new(DEFAULT_COOLDOWN),
            rrf_merge: false,
            rrf_k: DEFAULT_RRF_K,
        }
    }

    /// While enabled, wrap the breaker cooldown for deterministic tests.
    pub fn with_cooldown(mut self, cooldown: Duration) -> Self {
        self.breaker = Breaker::new(cooldown);
        self
    }

    /// With `rrf_merge` enabled, query all non-open providers concurrently
    /// and fuse their results.
    pub fn with_rrf_merge(mut self, enabled: bool) -> Self {
        self.rrf_merge = enabled;
        self
    }

    pub fn with_rrf_k(mut self, k: f64) -> Self {
        self.rrf_k = k;
        self
    }

    /// Test hook: overrides the clock in milliseconds.
    pub fn set_clock_ms(&self, ms: u64) {
        self.breaker.clock.store(ms, Ordering::Relaxed);
    }

    /// Names of providers currently in cooldown.
    pub fn open_breakers(&self) -> Vec<String> {
        self.providers
            .iter()
            .filter(|p| self.breaker.is_open(p.name()))
            .map(|p| p.name().to_string())
            .collect()
    }

    /// Runs the search with fallback (`rrf_merge == false`) or concurrent RRF
    /// fusion (`rrf_merge == true`).
    pub async fn search(&self, query: &str, limit: usize) -> Result<RoutedSearch> {
        if self.rrf_merge {
            self.search_merged(query, limit).await
        } else {
            self.search_fallback(query, limit).await
        }
    }

    async fn search_fallback(&self, query: &str, limit: usize) -> Result<RoutedSearch> {
        let mut last_error: Option<ZfError> = None;
        for provider in &self.providers {
            if self.breaker.is_open(provider.name()) {
                continue;
            }
            let mut hits = match provider.search(query, limit).await {
                Ok(hits) => hits,
                Err(err) => {
                    self.breaker.record_failure(provider.name());
                    last_error = Some(err);
                    continue;
                }
            };
            self.breaker.record_success(provider.name());
            let mut seen = std::collections::HashSet::new();
            hits.retain(|h| seen.insert(normalize_url(&h.url)));
            if hits.is_empty() {
                // An empty successful answer is not useful; try next provider.
                continue;
            }
            hits.truncate(limit);
            return Ok(RoutedSearch {
                hits,
                providers_used: vec![provider.name().to_string()],
            });
        }
        Err(last_error.unwrap_or_else(|| {
            ZfError::Tool("WEB_PROVIDER_ERROR: no search providers available".into())
        }))
    }

    async fn search_merged(&self, query: &str, limit: usize) -> Result<RoutedSearch> {
        let healthy: Vec<&Arc<dyn SearchProvider>> = self
            .providers
            .iter()
            .filter(|p| !self.breaker.is_open(p.name()))
            .collect();
        if healthy.is_empty() {
            return Err(ZfError::Tool(
                "WEB_PROVIDER_ERROR: no search providers available".into(),
            ));
        }
        let outcomes = join_all(healthy.iter().map(|p| {
            let p = Arc::clone(p);
            async move { (p.name().to_string(), p.search(query, limit).await) }
        }))
        .await;

        let mut lists: Vec<Vec<SearchHit>> = Vec::new();
        let mut used: Vec<String> = Vec::new();
        let mut last_error: Option<ZfError> = None;
        for (name, outcome) in outcomes {
            match outcome {
                Ok(hits) => {
                    self.breaker.record_success(&name);
                    if !hits.is_empty() {
                        used.push(name);
                        lists.push(hits);
                    }
                }
                Err(err) => {
                    self.breaker.record_failure(&name);
                    last_error = Some(err);
                }
            }
        }
        if lists.is_empty() {
            return Err(last_error.unwrap_or_else(|| {
                ZfError::Tool("WEB_PROVIDER_ERROR: no results from any provider".into())
            }));
        }
        let mut hits = rrf_merge(&lists, self.rrf_k);
        hits.truncate(limit);
        Ok(RoutedSearch {
            hits,
            providers_used: used,
        })
    }
}

#[async_trait]
impl SearchProvider for FallbackSearchRouter {
    fn name(&self) -> &str {
        "router"
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        FallbackSearchRouter::search(self, query, limit)
            .await
            .map(|r| r.hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(title: &str, url: &str) -> SearchHit {
        SearchHit {
            title: title.to_string(),
            url: url.to_string(),
            snippet: String::new(),
        }
    }

    struct FakeProvider {
        name: String,
        results: Mutex<Vec<Result<Vec<SearchHit>>>>,
        calls: AtomicU64,
    }

    impl FakeProvider {
        fn new(name: &str, results: Vec<Result<Vec<SearchHit>>>) -> Arc<Self> {
            Arc::new(Self {
                name: name.to_string(),
                results: Mutex::new(results),
                calls: AtomicU64::new(0),
            })
        }
    }

    #[async_trait]
    impl SearchProvider for FakeProvider {
        fn name(&self) -> &str {
            &self.name
        }

        async fn search(&self, _query: &str, limit: usize) -> Result<Vec<SearchHit>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut list = self.results.lock().unwrap();
            let outcome = if list.len() > 1 {
                list.remove(0)
            } else {
                match list.first() {
                    Some(Ok(hits)) => Ok(hits.clone()),
                    Some(Err(err)) => Err(ZfError::Tool(err.to_string())),
                    None => Ok(Vec::new()),
                }
            };
            outcome.map(|mut hits| {
                hits.truncate(limit);
                hits
            })
        }
    }

    #[test]
    fn normalize_url_strips_tracking_params_and_trailing_slash() {
        let normalized =
            normalize_url("https://Example.COM/path/?utm_source=x&utm_medium=y&a=1#frag");
        assert_eq!(normalized, "https://example.com/path?a=1");
        let bare = normalize_url("https://example.com/");
        assert_eq!(bare, "https://example.com/");
    }

    #[test]
    fn rrf_merges_and_dedups_shared_urls() {
        let list_a = vec![
            hit("A1", "https://a.dev/1?utm_source=x"),
            hit("A2", "https://a.dev/2"),
        ];
        let list_b = vec![
            hit("A1 dup", "https://a.dev/1"),
            hit("B1", "https://b.dev/1"),
        ];
        let merged = rrf_merge(&[list_a, list_b], 60.0);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].url, "https://a.dev/1");
        // It appeared in both lists, so its fused score beats single-list hits.
        assert!(merged.iter().any(|h| h.url == "https://b.dev/1"));
    }

    #[tokio::test]
    async fn fallback_moves_to_next_provider_on_failure() {
        let failing = FakeProvider::new("fail", vec![Err(ZfError::Tool("boom".into()))]);
        let good = FakeProvider::new("good", vec![Ok(vec![hit("ok", "https://ok.dev/")])]);
        let router = FallbackSearchRouter::new(vec![failing.clone(), good.clone()]);
        let out = router.search("q", 5).await.unwrap();
        assert_eq!(out.providers_used, vec!["good"]);
        assert_eq!(out.hits[0].url, "https://ok.dev/");
        assert!(failing.calls.load(Ordering::SeqCst) == 1);
    }

    #[tokio::test]
    async fn failing_provider_cools_down_then_recovers() {
        let flaky = FakeProvider::new(
            "flaky",
            vec![
                Err(ZfError::Tool("down".into())),
                Ok(vec![hit("recovered", "https://r.dev/")]),
            ],
        );
        let router =
            FallbackSearchRouter::new(vec![flaky.clone()]).with_cooldown(Duration::from_secs(60));
        router.set_clock_ms(1_000);
        assert!(router.search("q", 5).await.is_err());
        assert_eq!(router.open_breakers(), vec!["flaky"]);
        // Cooldown active: provider skipped without calling.
        assert!(router.search("q", 5).await.is_err());
        assert_eq!(flaky.calls.load(Ordering::SeqCst), 1);
        // After cooldown: provider is tried again and succeeds.
        router.set_clock_ms(62_000);
        let out = router.search("q", 5).await.unwrap();
        assert_eq!(out.hits[0].title, "recovered");
    }

    #[tokio::test]
    async fn rrf_mode_queries_all_providers_and_fuses() {
        let a = FakeProvider::new(
            "a",
            vec![Ok(vec![
                hit("a1", "https://a.dev/1"),
                hit("a2", "https://a.dev/2"),
            ])],
        );
        let b = FakeProvider::new("b", vec![Ok(vec![hit("b1", "https://b.dev/1")])]);
        let router = FallbackSearchRouter::new(vec![a, b]).with_rrf_merge(true);
        let out = router.search("q", 10).await.unwrap();
        assert_eq!(out.providers_used.len(), 2);
        assert_eq!(out.hits.len(), 3);
    }

    #[tokio::test]
    async fn all_providers_failing_returns_error() {
        let fail = FakeProvider::new("f", vec![Err(ZfError::Tool("no".into()))]);
        let router = FallbackSearchRouter::new(vec![fail]);
        assert!(router.search("q", 5).await.is_err());
    }
}
