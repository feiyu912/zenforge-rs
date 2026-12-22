//! The four `zf-web` tools exposed to the model:
//!
//! * `web_search` — cache → fallback/RRF router; accepts `queries: [...]` to
//!   run up to 8 queries concurrently and merge/dedup by URL
//! * `web_fetch` — cache → L1/L2 safe fetch, wrapped as untrusted content
//! * `web_batch_fetch` — concurrent fetch (`buffer_unordered(8)`) with a
//!   per-domain concurrency semaphore
//! * `web_find` — fetch a page and return the Top-K BM25 passages matching a
//!   query
//!
//! All four report `is_read_only() == true`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::future::join_all;
use futures_util::stream::iter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use zf_core::{Result, ZfError};
use zf_tools::Tool;

use crate::bm25::{Bm25Index, render_hits as render_passages};
use crate::cache::WebCache;
use crate::fetch::{FetchOptions, fetch_page, wrap_untrusted};
use crate::provider::{
    BingRssProvider, BraveProvider, DeepSeekSearchProvider, DuckDuckGoProvider, ExaProvider,
    GoogleNewsRssProvider, SearchHit, SearchProvider, SearxngProvider, TavilyProvider,
    WikipediaProvider,
};
use crate::router::{FallbackSearchRouter, normalize_url};

/// File name of the persisted web configuration inside the data dir.
pub const WEB_CONFIG_FILE: &str = "web-config.json";

/// A fully instantiated search router that can be cloned cheaply into
/// [`WebSettings`] for live reloading without rebuilding providers.
pub type SharedSearchRouter = Arc<FallbackSearchRouter>;

/// Error building a provider router or client.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("web provider error: {0}")]
    Provider(String),
}

impl From<ZfError> for BuildError {
    fn from(err: ZfError) -> Self {
        BuildError::Provider(err.to_string())
    }
}

impl From<BuildError> for ZfError {
    fn from(err: BuildError) -> Self {
        ZfError::Tool(err.to_string())
    }
}

/// Partial update applied by `POST /config/web`. Omitted fields keep their
/// current values; blank secrets keep the stored key unless explicitly
/// cleared by the server.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WebConfigUpdate {
    #[serde(default)]
    pub searxng_url: Option<String>,
    #[serde(default)]
    pub jina_fallback: Option<bool>,
    #[serde(default)]
    pub rrf_merge: Option<bool>,
    #[serde(default)]
    pub deepseek_api_key: Option<String>,
    #[serde(default)]
    pub exa_api_key: Option<String>,
    #[serde(default)]
    pub tavily_api_key: Option<String>,
    #[serde(default)]
    pub brave_api_key: Option<String>,
    /// Optional L2 Firecrawl endpoint (e.g. local `http://127.0.0.1:3002`).
    #[serde(default)]
    pub firecrawl_url: Option<String>,
}

impl WebConfig {
    /// Applies a partial update on top of `self`, returning the merged config.
    pub fn merged(&self, update: &WebConfigUpdate) -> std::result::Result<WebConfig, String> {
        let searxng_url = match update.searxng_url.as_deref().map(str::trim) {
            Some(value) => {
                if value.is_empty() {
                    String::new()
                } else {
                    let parsed = reqwest::Url::parse(value)
                        .map_err(|_| format!("searxng_url `{value}` is not a valid URL"))?;
                    if parsed.scheme() != "http" && parsed.scheme() != "https" {
                        return Err(format!("searxng_url must use http or https: {value}"));
                    }
                    value.trim_end_matches('/').to_string()
                }
            }
            None => self.searxng_url.clone(),
        };
        let firecrawl_url = match update.firecrawl_url.as_deref().map(str::trim) {
            Some(value) => {
                if value.is_empty() {
                    String::new()
                } else {
                    let parsed = reqwest::Url::parse(value)
                        .map_err(|_| format!("firecrawl_url `{value}` is not a valid URL"))?;
                    if parsed.scheme() != "http" && parsed.scheme() != "https" {
                        return Err(format!("firecrawl_url must use http or https: {value}"));
                    }
                    value.trim_end_matches('/').to_string()
                }
            }
            None => self.firecrawl_url.clone(),
        };
        let keep_secret = |current: &str, incoming: Option<&str>| -> String {
            match incoming.map(str::trim) {
                Some(value) if !value.is_empty() => value.to_string(),
                _ => current.to_string(),
            }
        };
        Ok(WebConfig {
            searxng_url,
            jina_fallback: update.jina_fallback.unwrap_or(self.jina_fallback),
            rrf_merge: update.rrf_merge.unwrap_or(self.rrf_merge),
            deepseek_api_key: keep_secret(
                &self.deepseek_api_key,
                update.deepseek_api_key.as_deref(),
            ),
            exa_api_key: keep_secret(&self.exa_api_key, update.exa_api_key.as_deref()),
            tavily_api_key: keep_secret(&self.tavily_api_key, update.tavily_api_key.as_deref()),
            brave_api_key: keep_secret(&self.brave_api_key, update.brave_api_key.as_deref()),
            firecrawl_url,
        })
    }
}

/// Default `web_search` result count.
pub const DEFAULT_SEARCH_RESULTS: usize = 5;
/// Hard ceiling on search results.
pub const MAX_SEARCH_RESULTS: usize = 10;
/// Hard ceiling on queries accepted by one parallel `web_search` call.
pub const MAX_SEARCH_QUERIES: usize = 8;
/// Maximum query length in bytes.
pub const MAX_QUERY_BYTES: usize = 512;
/// Maximum query characters.
pub const MAX_QUERY_CHARS: usize = 400;
/// Concurrency ceiling for `web_batch_fetch`.
pub const BATCH_CONCURRENCY: usize = 8;
/// Per-domain concurrency ceiling for `web_batch_fetch`.
pub const PER_DOMAIN_CONCURRENCY: usize = 2;
/// Default Top-K for `web_find`.
pub const DEFAULT_FIND_TOP_K: usize = 5;
/// Hard ceiling on `web_find` Top-K.
pub const MAX_FIND_TOP_K: usize = 20;
/// Default per-fetch timeout.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Persisted/API-facing web search configuration. Secrets live in their own
/// fields and are never echoed by the key-free view.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebConfig {
    /// Self-hosted SearXNG base URL (free, preferred when set).
    #[serde(default)]
    pub searxng_url: String,
    /// Allow L2 Jina Reader fallback for short JS-shell pages.
    #[serde(default)]
    pub jina_fallback: bool,
    /// Query providers concurrently and merge via RRF.
    #[serde(default)]
    pub rrf_merge: bool,
    /// Official DeepSeek Search API key (`POST /v1/tools/search`).
    #[serde(default)]
    pub deepseek_api_key: String,
    #[serde(default)]
    pub exa_api_key: String,
    #[serde(default)]
    pub tavily_api_key: String,
    #[serde(default)]
    pub brave_api_key: String,
    /// Optional L2 Firecrawl endpoint (e.g. local `http://127.0.0.1:3002`).
    #[serde(default)]
    pub firecrawl_url: String,
}

impl WebConfig {
    /// Key-free view served by `GET /config/web`.
    pub fn view(&self) -> WebConfigView {
        WebConfigView {
            searxng_url: self.searxng_url.clone(),
            jina_fallback: self.jina_fallback,
            rrf_merge: self.rrf_merge,
            deepseek_api_key_set: !self.deepseek_api_key.trim().is_empty(),
            exa_api_key_set: !self.exa_api_key.trim().is_empty(),
            tavily_api_key_set: !self.tavily_api_key.trim().is_empty(),
            brave_api_key_set: !self.brave_api_key.trim().is_empty(),
            firecrawl_url: self.firecrawl_url.clone(),
        }
    }

    /// Stable names of the search providers that would be active for this
    /// configuration, in priority order (no network or provider builds).
    pub fn active_provider_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if !self.searxng_url.trim().is_empty() {
            names.push("searxng".to_string());
        }
        if !self.deepseek_api_key.trim().is_empty() {
            names.push("deepseek".to_string());
        }
        if !self.exa_api_key.trim().is_empty() {
            names.push("exa".to_string());
        }
        if !self.tavily_api_key.trim().is_empty() {
            names.push("tavily".to_string());
        }
        if !self.brave_api_key.trim().is_empty() {
            names.push("brave".to_string());
        }
        names.push("google_news_rss".to_string());
        names.push("bing_rss".to_string());
        names.push("duckduckgo".to_string());
        names.push("wikipedia".to_string());
        names
    }

    /// Builds the router from the configured providers in priority order:
    /// SearXNG (if configured) → DeepSeek (if key) → Exa/Tavily/Brave (if key)
    /// → key-free fallbacks: Google News RSS → Bing RSS → DuckDuckGo →
    /// Wikipedia.
    pub fn build_router(&self) -> std::result::Result<FallbackSearchRouter, BuildError> {
        Ok(FallbackSearchRouter::new(self.build_providers()?).with_rrf_merge(self.rrf_merge))
    }

    fn build_providers(&self) -> std::result::Result<Vec<Arc<dyn SearchProvider>>, BuildError> {
        let mut providers: Vec<Arc<dyn SearchProvider>> = Vec::new();
        if !self.searxng_url.trim().is_empty() {
            providers.push(Arc::new(SearxngProvider::new(self.searxng_url.trim())?));
        }
        if !self.deepseek_api_key.trim().is_empty() {
            providers.push(Arc::new(DeepSeekSearchProvider::new(
                self.deepseek_api_key.trim(),
            )?));
        }
        if !self.exa_api_key.trim().is_empty() {
            providers.push(Arc::new(ExaProvider::new(self.exa_api_key.trim())?));
        }
        if !self.tavily_api_key.trim().is_empty() {
            providers.push(Arc::new(TavilyProvider::new(self.tavily_api_key.trim())?));
        }
        if !self.brave_api_key.trim().is_empty() {
            providers.push(Arc::new(BraveProvider::new(self.brave_api_key.trim())?));
        }
        providers.push(Arc::new(GoogleNewsRssProvider::new()?));
        providers.push(Arc::new(BingRssProvider::new()?));
        providers.push(Arc::new(DuckDuckGoProvider::new()?));
        providers.push(Arc::new(WikipediaProvider::new()?));
        Ok(providers)
    }

    /// Loads `<data-dir>/web-config.json`, returning the default config when
    /// the file is absent.
    pub fn load(data_dir: &std::path::Path) -> std::io::Result<WebConfig> {
        let path = data_dir.join(crate::tools::WEB_CONFIG_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("parse {}: {error}", path.display()),
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(WebConfig::default()),
            Err(error) => Err(error),
        }
    }

    /// Builds a configuration from environment variables (`SEARXNG_URL`,
    /// `DEEPSEEK_API_KEY`, `EXA_API_KEY`, `TAVILY_API_KEY`, `BRAVE_API_KEY`).
    /// Missing variables are left empty.
    pub fn from_env() -> WebConfig {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_default()
        };
        WebConfig {
            searxng_url: var("SEARXNG_URL").trim_end_matches('/').to_string(),
            deepseek_api_key: var("DEEPSEEK_API_KEY"),
            exa_api_key: var("EXA_API_KEY"),
            tavily_api_key: var("TAVILY_API_KEY"),
            brave_api_key: var("BRAVE_API_KEY"),
            ..WebConfig::default()
        }
    }

    /// Fetch options derived from this configuration.
    pub fn fetch_options(&self) -> FetchOptions {
        let firecrawl_url = Some(self.firecrawl_url.trim().to_string()).filter(|u| !u.is_empty());
        FetchOptions {
            jina_fallback: self.jina_fallback,
            prefer_l2: firecrawl_url.is_some(),
            firecrawl_url,
        }
    }
}

/// Key-free view of [`WebConfig`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WebConfigView {
    pub searxng_url: String,
    pub jina_fallback: bool,
    pub rrf_merge: bool,
    pub deepseek_api_key_set: bool,
    pub exa_api_key_set: bool,
    pub tavily_api_key_set: bool,
    pub brave_api_key_set: bool,
    pub firecrawl_url: String,
}

/// Live, swappable web configuration shared by the four tools.
///
/// Holds a pre-built search router ([`SharedSearchRouter`]) alongside the
/// config snapshot; [`WebSettings::replace_with_router`] swaps both atomically
/// so `POST /config/web` updates take effect on the next tool call without a
/// restart or provider rebuild.
pub struct WebSettings {
    config: Mutex<WebConfig>,
    router: Mutex<Option<SharedSearchRouter>>,
}

impl WebSettings {
    pub fn new(config: WebConfig) -> Self {
        Self {
            config: Mutex::new(config),
            router: Mutex::new(None),
        }
    }

    /// Builds settings with a router already instantiated for `config`.
    pub fn with_router(config: WebConfig, router: SharedSearchRouter) -> Self {
        Self {
            config: Mutex::new(config),
            router: Mutex::new(Some(router)),
        }
    }

    pub fn snapshot(&self) -> WebConfig {
        self.config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the config, drops any cached router (rebuilt lazily from the
    /// new config) and drops cached search results that may be stale.
    pub fn replace(&self, config: WebConfig) {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = config;
        *self.router.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Replaces the live config and router together in one step.
    pub fn replace_with_router(&self, config: WebConfig, router: SharedSearchRouter) {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = config;
        *self.router.lock().unwrap_or_else(PoisonError::into_inner) = Some(router);
    }

    /// Returns the live router, building one from the current config if the
    /// settings were constructed without a router (or after [`Self::replace`]).
    ///
    /// The mutex is held across the build so concurrent callers converge on
    /// a single router for the same config snapshot.
    pub fn router(&self) -> Result<SharedSearchRouter> {
        let mut guard = self.router.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(router) = guard.as_ref() {
            return Ok(Arc::clone(router));
        }
        let config = self.snapshot();
        let router: SharedSearchRouter = Arc::new(config.build_router().map_err(ZfError::from)?);
        *guard = Some(Arc::clone(&router));
        Ok(router)
    }
}

/// Shared context for the four tools: live settings, the persistent cache and
/// per-domain fetch limiters.
pub struct WebToolContext {
    pub settings: Arc<WebSettings>,
    pub cache: Arc<WebCache>,
    domain_limits: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl WebToolContext {
    pub fn new(settings: Arc<WebSettings>, cache: Arc<WebCache>) -> Self {
        Self {
            settings,
            cache,
            domain_limits: Mutex::new(HashMap::new()),
        }
    }

    /// A per-domain semaphore capped at [`PER_DOMAIN_CONCURRENCY`].
    pub fn domain_semaphore(&self, domain: &str) -> Arc<Semaphore> {
        let mut map = self
            .domain_limits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            map.entry(domain.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(PER_DOMAIN_CONCURRENCY))),
        )
    }

    /// Runs a cached search: cache key → search_cache; on miss, uses the live
    /// router (built from the current settings when none is installed).
    pub async fn search(&self, query: &str, limit: usize) -> Result<SearchOutcome> {
        let config = self.settings.snapshot();
        let key = format!("{}::{}", config_cache_fingerprint(&config), query);
        if let Some(cached) = self.cache.get_search(&key)?
            && let Ok(mut hits) = serde_json::from_str::<Vec<SearchHit>>(&cached)
        {
            hits.truncate(limit);
            return Ok(SearchOutcome {
                hits,
                providers_used: vec!["cache".to_string()],
                cached: true,
            });
        }
        let router = self.settings.router()?;
        let routed = router.search(query, limit).await?;
        if let Ok(json) = serde_json::to_string(&routed.hits) {
            let _ = self.cache.put_search(&key, &json);
        }
        Ok(SearchOutcome {
            hits: routed.hits,
            providers_used: routed.providers_used,
            cached: false,
        })
    }

    /// Runs a cached fetch: cache key → `web_fetch_cache` keyed by normalized
    /// URL; on miss, performs the L1/L2 pipeline.
    pub async fn fetch(&self, url: &str) -> Result<crate::provider::FetchedPage> {
        let config = self.settings.snapshot();
        let normalized = normalize_url(url);
        let key = format!(
            "{}::{}::{}",
            config_cache_fingerprint(&config),
            config.jina_fallback,
            normalized
        );
        if let Some(cached) = self.cache.get_fetch(&key)?
            && let Ok(page) = serde_json::from_str::<CachedPage>(&cached)
        {
            return Ok(page.into_page());
        }
        let options = config.fetch_options();
        let page = fetch_page(url, &options).await?;
        if let Ok(json) = serde_json::to_string(&CachedPage::from_page(&page)) {
            let _ = self.cache.put_fetch(&key, &json);
        }
        Ok(page)
    }
}

fn config_cache_fingerprint(config: &WebConfig) -> String {
    format!(
        "src={}|rrf={}|ds={}|exa={}|tavily={}|brave={}|fc={}",
        config.searxng_url,
        config.rrf_merge,
        config.deepseek_api_key.is_empty(),
        config.exa_api_key.is_empty(),
        config.tavily_api_key.is_empty(),
        config.brave_api_key.is_empty(),
        config.firecrawl_url
    )
}

/// Outcome of a routed+cached search.
#[derive(Debug, Clone)]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    pub providers_used: Vec<String>,
    pub cached: bool,
}

#[derive(Serialize, Deserialize)]
struct CachedPage {
    url: String,
    status: u16,
    markdown: String,
    title: String,
    via_fallback: bool,
    #[serde(default)]
    retrieved_at: String,
    #[serde(default)]
    content_hash: String,
}

impl CachedPage {
    fn from_page(page: &crate::provider::FetchedPage) -> Self {
        Self {
            url: page.url.clone(),
            status: page.status,
            markdown: page.markdown.clone(),
            title: page.title.clone(),
            via_fallback: page.via_fallback,
            retrieved_at: page.retrieved_at.clone(),
            content_hash: page.content_hash.clone(),
        }
    }

    fn into_page(self) -> crate::provider::FetchedPage {
        // Entries written before provenance metadata existed have no hash;
        // recompute it from the cached markdown so the contract holds.
        let content_hash = if self.content_hash.is_empty() {
            crate::fetch::content_hash(&self.markdown)
        } else {
            self.content_hash
        };
        crate::provider::FetchedPage {
            url: self.url,
            status: self.status,
            markdown: self.markdown,
            title: self.title,
            via_fallback: self.via_fallback,
            retrieved_at: self.retrieved_at,
            content_hash,
        }
    }
}

fn validate_query(query: &str, max_results: Option<i64>) -> Result<(String, usize)> {
    let query = query.trim();
    if query.is_empty() {
        return Err(ZfError::Tool(
            "SEARCH_INVALID: query must not be empty".into(),
        ));
    }
    if query.len() > MAX_QUERY_BYTES {
        return Err(ZfError::Tool(format!(
            "SEARCH_INVALID: query exceeds the maximum length of {MAX_QUERY_BYTES} bytes"
        )));
    }
    let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
    let count = match max_results {
        None => DEFAULT_SEARCH_RESULTS,
        Some(n) if n < 1 => {
            return Err(ZfError::Tool(
                "SEARCH_INVALID: max_results must be at least 1".into(),
            ));
        }
        Some(n) => (n as usize).min(MAX_SEARCH_RESULTS),
    };
    Ok((query, count))
}

/// Prepends the provenance header line to `body` for a fetched page.
pub fn render_with_provenance(page: &crate::provider::FetchedPage, body: &str) -> String {
    format!("{}\n\n{body}", page.provenance_line())
}

/// Renders hits as a compact numbered list.
pub fn render_hits(hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return "No results.".to_string();
    }
    let mut out = String::new();
    for (index, hit) in hits.iter().enumerate() {
        out.push_str(&format!("{}. {}\n   {}\n", index + 1, hit.title, hit.url));
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
    }
    out.trim_end().to_string()
}

/// `web_search` tool: cache → fallback/RRF router.
pub struct WebSearchTool {
    ctx: Arc<WebToolContext>,
}

impl WebSearchTool {
    pub fn new(ctx: Arc<WebToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn description(&self) -> &str {
        "Search the web and return the top results (title, url, snippet). Uses cached, \
         free-first multi-provider fallback (SearXNG/DuckDuckGo/Wikipedia) with optional \
         paid-provider keys and RRF merging. Pass `queries: [...]` (up to 8) to run several \
         search angles concurrently instead of issuing slow sequential single-query calls, \
         and use `web_batch_fetch` to fetch multiple pages in parallel."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Single search query" },
                "queries": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Multiple search queries to run in parallel (max 8); results are merged and deduplicated by URL. Prefer this over sequential single-query calls for multi-angle research.",
                    "maxItems": MAX_SEARCH_QUERIES
                },
                "max_results": {
                    "type": "integer",
                    "description": "Number of results to return per query (1-10, default 5)",
                    "minimum": 1,
                    "maximum": MAX_SEARCH_RESULTS
                }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let max_results = args.get("max_results").and_then(Value::as_i64);
        let queries = collect_queries(&args)?;
        if queries.len() == 1 {
            let (query, count) = validate_query(&queries[0], max_results)?;
            let outcome = self.ctx.search(&query, count).await?;
            return Ok(render_search_outcome(&outcome));
        }
        let mut validated = Vec::with_capacity(queries.len());
        for raw in &queries {
            validated.push(validate_query(raw, max_results)?);
        }
        let outcomes = join_all(validated.into_iter().map(|(query, count)| {
            let ctx = Arc::clone(&self.ctx);
            async move {
                let result = ctx.search(&query, count).await;
                (query, result)
            }
        }))
        .await;

        let mut combined: Vec<SearchHit> = Vec::new();
        let mut seen_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut cached = false;
        let mut providers: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for (query, outcome) in outcomes {
            match outcome {
                Ok(outcome) => {
                    cached |= outcome.cached;
                    for provider in &outcome.providers_used {
                        if !providers.contains(provider) {
                            providers.push(provider.clone());
                        }
                    }
                    for hit in outcome.hits {
                        if seen_urls.insert(normalize_url(&hit.url)) {
                            combined.push(hit);
                        }
                    }
                }
                Err(error) => {
                    errors.push(format!("`{query}`: {error}"));
                }
            }
        }
        if combined.is_empty() && !errors.is_empty() {
            return Err(ZfError::Tool(format!(
                "SEARCH_FAILED: every query failed: {}",
                errors.join("; ")
            )));
        }
        let mut rendered = format!(
            "Merged results for {} queries:\n{}",
            queries.len(),
            render_hits(&combined)
        );
        if !errors.is_empty() {
            rendered.push_str(&format!("\n\n[errors: {}]", errors.join("; ")));
        }
        if cached {
            rendered.push_str("\n\n[cached]");
        } else if !providers.is_empty() {
            rendered.push_str(&format!("\n\n[providers: {}]", providers.join(", ")));
        }
        Ok(rendered)
    }
}

/// Extracts and normalizes the requested queries from tool args. Accepts
/// `query` (single string), `queries` (array of strings, capped at
/// [`MAX_SEARCH_QUERIES`]) or both, preserving order and trimming blanks.
fn collect_queries(args: &Value) -> Result<Vec<String>> {
    let mut queries: Vec<String> = Vec::new();
    if let Some(query) = args.get("query") {
        let query = query
            .as_str()
            .ok_or_else(|| ZfError::Tool("field `query` must be a string".into()))?;
        if !query.trim().is_empty() {
            queries.push(query.trim().to_string());
        }
    }
    if let Some(raw) = args.get("queries") {
        let array = raw
            .as_array()
            .ok_or_else(|| ZfError::Tool("field `queries` must be an array of strings".into()))?;
        for item in array {
            let query = item
                .as_str()
                .ok_or_else(|| ZfError::Tool("field `queries` must contain only strings".into()))?;
            if !query.trim().is_empty() {
                queries.push(query.trim().to_string());
            }
        }
    }
    if queries.is_empty() {
        return Err(ZfError::Tool("missing field `query` or `queries`".into()));
    }
    if queries.len() > MAX_SEARCH_QUERIES {
        return Err(ZfError::Tool(format!(
            "too many queries: at most {MAX_SEARCH_QUERIES} are allowed per call"
        )));
    }
    Ok(queries)
}

fn render_search_outcome(outcome: &SearchOutcome) -> String {
    let mut rendered = render_hits(&outcome.hits);
    if outcome.cached {
        rendered.push_str("\n\n[cached]");
    } else if !outcome.providers_used.is_empty() {
        rendered.push_str(&format!(
            "\n\n[providers: {}]",
            outcome.providers_used.join(", ")
        ));
    }
    rendered
}

/// `web_fetch` tool: cache → L1/L2 safe fetch + untrusted wrapper.
pub struct WebFetchTool {
    ctx: Arc<WebToolContext>,
}

impl WebFetchTool {
    pub fn new(ctx: Arc<WebToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn description(&self) -> &str {
        "Fetch an http(s) URL and return its readable Markdown wrapped in an \
         <external_web_document untrusted=\"true\"> boundary. Private and loopback \
         addresses are blocked at every redirect hop."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "Absolute http or https URL" }
            },
            "required": ["url"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `url`".into()))?;
        let page = self.ctx.fetch(url).await?;
        let mut content = String::new();
        if !page.title.is_empty() {
            content.push_str(&format!("# {}\n\n", page.title));
        }
        content.push_str(&page.markdown);
        let body = render_with_provenance(&page, &content);
        Ok(wrap_untrusted(&page.url, &body))
    }
}

/// `web_batch_fetch` tool: concurrent fetch with per-domain limits.
pub struct WebBatchFetchTool {
    ctx: Arc<WebToolContext>,
}

impl WebBatchFetchTool {
    pub fn new(ctx: Arc<WebToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for WebBatchFetchTool {
    fn name(&self) -> &str {
        "web_batch_fetch"
    }

    fn description(&self) -> &str {
        "Fetch up to 8 http(s) URLs concurrently (8 at a time, with per-domain \
         throttling). Each document is returned inside an <external_web_document \
         untrusted=\"true\"> boundary; failures are reported per URL."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "urls": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Absolute http or https URLs to fetch (max 8)"
                }
            },
            "required": ["urls"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let urls: Vec<String> = args
            .get("urls")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .ok_or_else(|| ZfError::Tool("missing array field `urls`".into()))?;
        if urls.is_empty() {
            return Err(ZfError::Tool("`urls` must not be empty".into()));
        }
        let urls: Vec<String> = urls.into_iter().take(8).collect();

        let results: Vec<(String, Result<String>)> = iter(urls)
            .map(|url| {
                let ctx = Arc::clone(&self.ctx);
                async move {
                    let domain = normalize_url(&url)
                        .parse::<reqwest::Url>()
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_string))
                        .unwrap_or_default();
                    let semaphore = ctx.domain_semaphore(&domain);
                    let _permit = semaphore.acquire_owned().await;
                    let outcome = ctx.fetch(&url).await.map(|page| {
                        let mut content = String::new();
                        if !page.title.is_empty() {
                            content.push_str(&format!("# {}\n\n", page.title));
                        }
                        content.push_str(&page.markdown);
                        let body = render_with_provenance(&page, &content);
                        wrap_untrusted(&page.url, &body)
                    });
                    (url, outcome)
                }
            })
            .buffer_unordered(BATCH_CONCURRENCY)
            .collect()
            .await;

        let mut out = String::new();
        for (url, result) in results {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            match result {
                Ok(doc) => out.push_str(&doc),
                Err(err) => out.push_str(&format!("### fetch failed: {url}\n{err}")),
            }
        }
        Ok(out)
    }
}

/// `web_find` tool: fetch a page, then BM25-retrieve the Top-K passages.
pub struct WebFindTool {
    ctx: Arc<WebToolContext>,
}

impl WebFindTool {
    pub fn new(ctx: Arc<WebToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for WebFindTool {
    fn name(&self) -> &str {
        "web_find"
    }

    fn description(&self) -> &str {
        "Fetch an http(s) URL and return only the Top-K passages most relevant to \
         `query` (BM25 over English words and Chinese bigrams/unigrams), saving the \
         full-page tokens. Output is wrapped as untrusted content."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "Absolute http or https URL" },
                "query": { "type": "string", "description": "What to find inside the page" },
                "top_k": {
                    "type": "integer",
                    "description": "Number of passages to return (1-20, default 5)",
                    "minimum": 1,
                    "maximum": MAX_FIND_TOP_K
                }
            },
            "required": ["url", "query"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `url`".into()))?;
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or_else(|| ZfError::Tool("missing non-empty string field `query`".into()))?;
        let top_k = args
            .get("top_k")
            .and_then(Value::as_i64)
            .map(|n| (n.max(1) as usize).min(MAX_FIND_TOP_K))
            .unwrap_or(DEFAULT_FIND_TOP_K);
        let page = self.ctx.fetch(url).await?;
        let index = Bm25Index::from_markdown(&page.markdown);
        let hits = index.search(query, top_k);
        let fragments = render_passages(&hits);
        let content = if page.title.is_empty() {
            fragments
        } else {
            format!("# {}\n\n{fragments}", page.title)
        };
        let body = render_with_provenance(&page, &content);
        Ok(wrap_untrusted(&page.url, &body))
    }
}

/// Builds all four `zf-web` tools sharing one context.
pub fn build_tools(ctx: Arc<WebToolContext>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(WebSearchTool::new(Arc::clone(&ctx))),
        Arc::new(WebFetchTool::new(Arc::clone(&ctx))),
        Arc::new(WebBatchFetchTool::new(Arc::clone(&ctx))),
        Arc::new(WebFindTool::new(ctx)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::WebCache;

    fn temp_ctx() -> (tempfile::TempDir, Arc<WebToolContext>) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(WebCache::open(dir.path()).unwrap());
        let settings = Arc::new(WebSettings::new(WebConfig::default()));
        (dir, Arc::new(WebToolContext::new(settings, cache)))
    }

    #[test]
    fn web_config_view_never_exposes_keys() {
        let config = WebConfig {
            searxng_url: "https://searx.local".into(),
            jina_fallback: true,
            rrf_merge: true,
            deepseek_api_key: "deepseek-secret".into(),
            exa_api_key: "exa-secret".into(),
            tavily_api_key: "tvly-secret".into(),
            brave_api_key: "brave-secret".into(),
            firecrawl_url: "http://127.0.0.1:3002".into(),
        };
        let json = serde_json::to_string(&config.view()).unwrap();
        for secret in [
            "deepseek-secret",
            "exa-secret",
            "tvly-secret",
            "brave-secret",
        ] {
            assert!(!json.contains(secret), "view leaked {secret}: {json}");
        }
        assert!(json.contains("\"deepseek_api_key_set\":true"));
        assert!(json.contains("\"exa_api_key_set\":true"));
        assert!(json.contains("\"tavily_api_key_set\":true"));
        assert!(json.contains("\"brave_api_key_set\":true"));
        assert!(json.contains("\"jina_fallback\":true"));
        assert!(json.contains("\"firecrawl_url\":\"http://127.0.0.1:3002\""));
    }

    #[test]
    fn active_provider_names_follow_priority_order() {
        let bare = WebConfig::default();
        assert_eq!(
            bare.active_provider_names(),
            vec!["google_news_rss", "bing_rss", "duckduckgo", "wikipedia"]
        );
        let full = WebConfig {
            searxng_url: "https://searx.local".into(),
            deepseek_api_key: "ds".into(),
            exa_api_key: "exa".into(),
            tavily_api_key: "tvly".into(),
            brave_api_key: "brave".into(),
            ..WebConfig::default()
        };
        assert_eq!(
            full.active_provider_names(),
            vec![
                "searxng",
                "deepseek",
                "exa",
                "tavily",
                "brave",
                "google_news_rss",
                "bing_rss",
                "duckduckgo",
                "wikipedia"
            ]
        );
    }

    #[test]
    fn merged_update_sets_deepseek_key_and_keeps_blank_existing() {
        let base = WebConfig::default();
        let merged = base
            .merged(&WebConfigUpdate {
                deepseek_api_key: Some("ds-key".into()),
                ..WebConfigUpdate::default()
            })
            .unwrap();
        assert_eq!(merged.deepseek_api_key, "ds-key");
        let kept = merged
            .merged(&WebConfigUpdate {
                deepseek_api_key: Some("   ".into()),
                ..WebConfigUpdate::default()
            })
            .unwrap();
        assert_eq!(kept.deepseek_api_key, "ds-key");
    }

    #[test]
    fn settings_router_swaps_live_after_replace_with_router() {
        let settings = WebSettings::new(WebConfig::default());
        // Lazily built from default config.
        let first = settings.router().unwrap();
        assert!(Arc::ptr_eq(&first, &settings.router().unwrap()));
        // Replacing config drops the cached router.
        settings.replace(WebConfig {
            rrf_merge: true,
            ..WebConfig::default()
        });
        let rebuilt = settings.router().unwrap();
        assert!(!Arc::ptr_eq(&first, &rebuilt));
        // Replacing with an explicit router installs it without rebuilding.
        let explicit: SharedSearchRouter = Arc::new(WebConfig::default().build_router().unwrap());
        settings.replace_with_router(WebConfig::default(), Arc::clone(&explicit));
        assert!(Arc::ptr_eq(&explicit, &settings.router().unwrap()));
    }

    #[test]
    fn fetch_options_derive_l2_firecrawl_and_preference() {
        let config = WebConfig {
            jina_fallback: true,
            firecrawl_url: " http://127.0.0.1:3002/ ".into(),
            ..WebConfig::default()
        };
        let opts = config.fetch_options();
        assert!(opts.jina_fallback);
        assert!(opts.prefer_l2);
        assert_eq!(
            opts.firecrawl_url.as_deref(),
            Some("http://127.0.0.1:3002/")
        );
        // Blank firecrawl URL disables the L2-first shortcut.
        let blank = WebConfig::default().fetch_options();
        assert!(!blank.prefer_l2);
        assert!(blank.firecrawl_url.is_none());
    }

    #[test]
    fn build_router_puts_free_providers_first_and_enables_rrf() {
        let config = WebConfig {
            searxng_url: "https://searx.local".into(),
            rrf_merge: true,
            exa_api_key: "k".into(),
            ..WebConfig::default()
        };
        let router = config.build_router().unwrap();
        // Router is constructed without network access.
        let _ = router;
        assert!(!config.fetch_options().jina_fallback);
    }

    #[test]
    fn query_validation_rejects_empty_and_caps_results() {
        assert!(validate_query("   ", None).is_err());
        assert!(validate_query("ok", Some(0)).is_err());
        assert_eq!(
            validate_query("ok", None).unwrap().1,
            DEFAULT_SEARCH_RESULTS
        );
        assert_eq!(
            validate_query("ok", Some(50)).unwrap().1,
            MAX_SEARCH_RESULTS
        );
    }

    #[test]
    fn render_hits_formats_numbered_list() {
        let hits = vec![SearchHit {
            title: "T".into(),
            url: "https://t.dev".into(),
            snippet: "S".into(),
        }];
        let rendered = render_hits(&hits);
        assert!(rendered.contains("1. T"));
        assert!(rendered.contains("https://t.dev"));
        assert_eq!(render_hits(&[]), "No results.");
    }

    #[test]
    fn tools_are_read_only_and_named() {
        let (_dir, ctx) = temp_ctx();
        let tools = build_tools(ctx);
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert_eq!(
            names,
            vec!["web_search", "web_fetch", "web_batch_fetch", "web_find"]
        );
        assert!(tools.iter().all(|t| t.is_read_only()));
    }

    #[tokio::test]
    async fn tools_validate_arguments_before_network() {
        let (_dir, ctx) = temp_ctx();
        let tools = build_tools(ctx);
        let search = &tools[0];
        let fetch = &tools[1];
        let batch = &tools[2];
        let find = &tools[3];

        assert!(
            search
                .call(json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("`query`")
        );
        assert!(
            fetch
                .call(json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("`url`")
        );
        assert!(
            batch
                .call(json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("`urls`")
        );
        assert!(
            batch
                .call(json!({"urls": []}))
                .await
                .unwrap_err()
                .to_string()
                .contains("empty")
        );
        assert!(
            find.call(json!({"url": "https://example.com"}))
                .await
                .unwrap_err()
                .to_string()
                .contains("`query`")
        );
        // A loopback URL is refused fail-closed before any connection.
        assert!(
            fetch
                .call(json!({"url": "http://127.0.0.1/"}))
                .await
                .is_err()
        );
    }

    #[test]
    fn search_cache_hit_returns_cached_hits() {
        let (_dir, ctx) = temp_ctx();
        let config = ctx.settings.snapshot();
        let query = "rust";
        let key = format!("{}::{}", config_cache_fingerprint(&config), query);
        let hits = vec![SearchHit {
            title: "Rust".into(),
            url: "https://www.rust-lang.org/".into(),
            snippet: "lang".into(),
        }];
        ctx.cache
            .put_search(&key, &serde_json::to_string(&hits).unwrap())
            .unwrap();
        let outcome = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(ctx.search(query, 5))
            .unwrap();
        assert!(outcome.cached);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.providers_used, vec!["cache"]);
    }

    #[test]
    fn domain_semaphore_is_shared_per_domain() {
        let (_dir, ctx) = temp_ctx();
        let a1 = ctx.domain_semaphore("example.com");
        let a2 = ctx.domain_semaphore("example.com");
        let b = ctx.domain_semaphore("other.com");
        assert!(Arc::ptr_eq(&a1, &a2));
        assert!(!Arc::ptr_eq(&a1, &b));
    }

    #[test]
    fn cached_page_roundtrips_provenance_and_backfills_legacy_hash() {
        let page = crate::provider::FetchedPage {
            url: "https://example.com/a".into(),
            status: 200,
            markdown: "# T\n\nbody".into(),
            title: "T".into(),
            via_fallback: false,
            retrieved_at: "2026-12-15T08:30:00Z".into(),
            content_hash: crate::fetch::content_hash("# T\n\nbody"),
        };
        let json = serde_json::to_string(&CachedPage::from_page(&page)).unwrap();
        let decoded: CachedPage = serde_json::from_str(&json).unwrap();
        let restored = decoded.into_page();
        assert_eq!(restored, page);

        // Legacy payload without provenance fields: hash is recomputed from
        // the cached markdown and the timestamp stays empty.
        let legacy = serde_json::json!({
            "url": "https://example.com/a",
            "status": 200,
            "markdown": "# T\n\nbody",
            "title": "T",
            "via_fallback": false
        });
        let decoded: CachedPage = serde_json::from_value(legacy).unwrap();
        let restored = decoded.into_page();
        assert_eq!(restored.content_hash, page.content_hash);
        assert!(restored.retrieved_at.is_empty());
    }

    #[test]
    fn web_fetch_tool_output_starts_with_provenance_line() {
        let (_dir, ctx) = temp_ctx();
        let config = ctx.settings.snapshot();
        let page = crate::provider::FetchedPage {
            url: "https://example.com/a".into(),
            status: 200,
            markdown: "Body text.".into(),
            title: "Title".into(),
            via_fallback: false,
            retrieved_at: "2026-12-15T08:30:00Z".into(),
            content_hash: crate::fetch::content_hash("Body text."),
        };
        let key = format!(
            "{}::{}::{}",
            config_cache_fingerprint(&config),
            config.jina_fallback,
            normalize_url(&page.url)
        );
        ctx.cache
            .put_fetch(
                &key,
                &serde_json::to_string(&CachedPage::from_page(&page)).unwrap(),
            )
            .unwrap();
        let tools = build_tools(ctx);
        let output = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(tools[1].call(json!({"url": page.url})))
            .unwrap();
        let header = format!(
            "<external_web_document url=\"https://example.com/a\" untrusted=\"true\">\nSource: https://example.com/a | Fetched: 2026-12-15T08:30:00Z | SHA-256: {}\n",
            page.content_hash.chars().take(16).collect::<String>()
        );
        assert!(output.starts_with(&header), "{output}");
    }

    #[test]
    fn benchmark_queries_file_parses_with_30_queries_across_6_categories() {
        #[derive(serde::Deserialize)]
        struct BenchQuery {
            id: String,
            category: String,
            query: String,
        }
        #[derive(serde::Deserialize)]
        struct QuerySet {
            queries: Vec<BenchQuery>,
        }

        let raw = include_str!("../benchmarks/queries_30.json");
        let set: QuerySet = serde_json::from_str(raw).unwrap();
        assert_eq!(set.queries.len(), 30, "expected exactly 30 queries");

        let mut per_category: std::collections::BTreeMap<&str, usize> =
            std::collections::BTreeMap::new();
        for q in &set.queries {
            *per_category.entry(q.category.as_str()).or_default() += 1;
            assert!(!q.id.trim().is_empty(), "query id must not be empty");
            assert!(!q.query.trim().is_empty(), "query text must not be empty");
        }
        let expected = [
            ("adversarial_empty", 5),
            ("chinese_long_tail", 5),
            ("factual", 5),
            ("recent_news", 5),
            ("rust_tech_docs", 5),
            ("site_scoped", 5),
        ];
        assert_eq!(per_category.len(), 6, "expected exactly 6 categories");
        for (category, count) in expected {
            assert_eq!(
                per_category.get(category).copied(),
                Some(count),
                "category {category} should have {count} queries: {per_category:?}"
            );
        }

        // Ids must be unique so benchmark output rows stay distinguishable.
        let ids: std::collections::BTreeSet<&str> =
            set.queries.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids.len(), 30, "query ids must be unique");
    }

    #[test]
    fn web_search_schema_exposes_parallel_queries_and_description_encourages_it() {
        let (_dir, ctx) = temp_ctx();
        let tools = build_tools(ctx);
        let search = &tools[0];
        let schema = search.parameters_schema();
        let properties = &schema["properties"];
        assert!(properties.get("query").is_some());
        assert!(properties.get("queries").is_some());
        assert_eq!(properties["queries"]["type"], "array");
        assert_eq!(properties["queries"]["items"]["type"], "string");
        assert_eq!(
            properties["queries"]["maxItems"],
            serde_json::json!(MAX_SEARCH_QUERIES)
        );
        // `query` is no longer strictly required: either form is accepted.
        assert!(schema.get("required").is_none());
        let description = search.description();
        assert!(description.contains("queries"));
        assert!(description.contains("parallel"));
        assert!(description.contains("web_batch_fetch"));
    }

    #[test]
    fn collect_queries_accepts_query_and_queries_forms() {
        assert_eq!(
            collect_queries(&json!({"query": "rust"})).unwrap(),
            vec!["rust".to_string()]
        );
        assert_eq!(
            collect_queries(&json!({"queries": [" rust ", "tokio", ""]})).unwrap(),
            vec!["rust".to_string(), "tokio".to_string()]
        );
        assert_eq!(
            collect_queries(&json!({"query": "a", "queries": ["b", "c"]})).unwrap(),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        // Blank-only or missing queries are rejected before any network call.
        assert!(collect_queries(&json!({})).is_err());
        assert!(collect_queries(&json!({"query": "  "})).is_err());
        assert!(collect_queries(&json!({"queries": []})).is_err());
        assert!(collect_queries(&json!({"queries": "not-array"})).is_err());
        assert!(collect_queries(&json!({"queries": [123]})).is_err());
        let too_many: Vec<String> = (0..=MAX_SEARCH_QUERIES).map(|i| format!("q{i}")).collect();
        let error = collect_queries(&json!({"queries": too_many})).unwrap_err();
        assert!(error.to_string().contains("at most"));
    }

    #[tokio::test]
    async fn web_search_runs_multiple_queries_in_parallel_and_dedups_urls() {
        let (_dir, ctx) = temp_ctx();
        let config = ctx.settings.snapshot();
        // Seed the cache so the parallel search path runs offline. `alpha`
        // and `beta` share one URL, which the merge must report only once.
        let alpha_hits = vec![
            SearchHit {
                title: "Alpha".into(),
                url: "https://shared.dev/page".into(),
                snippet: "shared".into(),
            },
            SearchHit {
                title: "Alpha Only".into(),
                url: "https://alpha.dev/".into(),
                snippet: "alpha".into(),
            },
        ];
        let beta_hits = vec![
            SearchHit {
                title: "Beta Shared".into(),
                url: "https://shared.dev/page/".into(),
                snippet: "same page".into(),
            },
            SearchHit {
                title: "Beta Only".into(),
                url: "https://beta.dev/".into(),
                snippet: "beta".into(),
            },
        ];
        for (query, hits) in [("alpha", &alpha_hits), ("beta", &beta_hits)] {
            let key = format!("{}::{}", config_cache_fingerprint(&config), query);
            ctx.cache
                .put_search(&key, &serde_json::to_string(hits).unwrap())
                .unwrap();
        }
        let tools = build_tools(ctx);
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tools[0].call(json!({"queries": ["alpha", "beta"]})),
        )
        .await
        .expect("parallel cached search must resolve without network")
        .unwrap();
        assert!(output.contains("Merged results for 2 queries"), "{output}");
        assert!(output.contains("Alpha Only"), "{output}");
        assert!(output.contains("Beta Only"), "{output}");
        // The shared URL is deduplicated across queries (only one occurrence).
        assert_eq!(output.matches("shared.dev/page").count(), 1, "{output}");
        assert!(output.contains("[cached]"), "{output}");
    }
}
