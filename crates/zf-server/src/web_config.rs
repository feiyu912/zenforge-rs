//! Web retrieval configuration: persistence, validation, and the
//! `/config/web` handlers.
//!
//! The persisted document lives in `<data-dir>/web-config.json` (mode `0600`
//! on Unix). `GET /config/web` never returns stored API keys in plaintext; it
//! reports only whether each key is set plus the ordered `active_providers`
//! list. `POST /config/web` updates supplied fields (an explicit blank value
//! clears the field, an omitted field keeps the stored value), persists
//! atomically, and hot-swaps the live search router so the new providers take
//! effect on the next tool call without a restart. `POST /config/web/test`
//! performs a small search against the configured providers and reports the
//! number of hits, which provider answered, and elapsed milliseconds.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use zf_web::{WebCache, WebConfig, WebConfigUpdate, WebSettings, WebToolContext, normalize_url};

use crate::AppState;
use crate::model_config::ModelConfig;

/// File name of the persisted web configuration inside the data dir.
pub const WEB_CONFIG_FILE: &str = "web-config.json";
/// Default query the connectivity probe sends.
pub const PROBE_QUERY: &str = "rust programming language";

/// Redacted web configuration view served by `GET`/`POST /config/web`.
///
/// Secrets are represented only by `has_*_key` / `*_set` booleans and never
/// echoed. The legacy `jina_fallback` / `rrf_merge` / `firecrawl_url` and
/// `*_api_key_set` fields stay for the built-in console and older clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WebConfigResponse {
    pub searxng_url: String,
    pub jina_fallback: bool,
    pub rrf_merge: bool,
    pub firecrawl_url: String,
    pub has_deepseek_key: bool,
    pub has_tavily_key: bool,
    pub has_brave_key: bool,
    pub has_exa_key: bool,
    pub exa_api_key_set: bool,
    pub tavily_api_key_set: bool,
    pub brave_api_key_set: bool,
    /// Search providers active for this configuration, in priority order.
    pub active_providers: Vec<String>,
}

impl From<&WebConfig> for WebConfigResponse {
    fn from(config: &WebConfig) -> Self {
        let has_deepseek_key = !config.deepseek_api_key.trim().is_empty();
        let has_tavily_key = !config.tavily_api_key.trim().is_empty();
        let has_brave_key = !config.brave_api_key.trim().is_empty();
        let has_exa_key = !config.exa_api_key.trim().is_empty();
        Self {
            searxng_url: config.searxng_url.clone(),
            jina_fallback: config.jina_fallback,
            rrf_merge: config.rrf_merge,
            firecrawl_url: config.firecrawl_url.clone(),
            has_deepseek_key,
            has_tavily_key,
            has_brave_key,
            has_exa_key,
            exa_api_key_set: has_exa_key,
            tavily_api_key_set: has_tavily_key,
            brave_api_key_set: has_brave_key,
            active_providers: config.active_provider_names(),
        }
    }
}

/// Body of `POST /config/web`. Every field is optional: `None` preserves the
/// stored value, `Some("")` (or whitespace) clears it.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WebConfigRequest {
    #[serde(default)]
    pub searxng_url: Option<String>,
    #[serde(default)]
    pub jina_fallback: Option<bool>,
    #[serde(default)]
    pub rrf_merge: Option<bool>,
    #[serde(default)]
    pub firecrawl_url: Option<String>,
    #[serde(default)]
    pub deepseek_api_key: Option<String>,
    #[serde(default)]
    pub tavily_api_key: Option<String>,
    #[serde(default)]
    pub brave_api_key: Option<String>,
    #[serde(default)]
    pub exa_api_key: Option<String>,
}

impl WebConfigRequest {
    /// Whether any field was supplied (used to distinguish "no-op" bodies).
    pub fn is_empty(&self) -> bool {
        self.searxng_url.is_none()
            && self.jina_fallback.is_none()
            && self.rrf_merge.is_none()
            && self.firecrawl_url.is_none()
            && self.deepseek_api_key.is_none()
            && self.tavily_api_key.is_none()
            && self.brave_api_key.is_none()
            && self.exa_api_key.is_none()
    }

    /// Applies this request onto `config`, returning the merged document.
    /// Explicit blanks clear the corresponding field.
    pub fn apply_to(&self, config: &WebConfig) -> Result<WebConfig, String> {
        let searxng_url = match self.searxng_url.as_deref().map(str::trim) {
            Some("") => String::new(),
            Some(value) => {
                let parsed = reqwest::Url::parse(value)
                    .map_err(|_| format!("searxng_url `{value}` is not a valid URL"))?;
                if parsed.scheme() != "http" && parsed.scheme() != "https" {
                    return Err(format!("searxng_url must use http or https: {value}"));
                }
                value.trim_end_matches('/').to_string()
            }
            None => config.searxng_url.clone(),
        };
        let firecrawl_url = match self.firecrawl_url.as_deref().map(str::trim) {
            Some("") => String::new(),
            Some(value) => {
                let parsed = reqwest::Url::parse(value)
                    .map_err(|_| format!("firecrawl_url `{value}` is not a valid URL"))?;
                if parsed.scheme() != "http" && parsed.scheme() != "https" {
                    return Err(format!("firecrawl_url must use http or https: {value}"));
                }
                value.trim_end_matches('/').to_string()
            }
            None => config.firecrawl_url.clone(),
        };
        let field = |current: &str, incoming: Option<&str>| -> String {
            match incoming.map(str::trim) {
                Some(value) => value.to_string(),
                None => current.to_string(),
            }
        };
        Ok(WebConfig {
            searxng_url,
            jina_fallback: self.jina_fallback.unwrap_or(config.jina_fallback),
            rrf_merge: self.rrf_merge.unwrap_or(config.rrf_merge),
            deepseek_api_key: field(&config.deepseek_api_key, self.deepseek_api_key.as_deref()),
            exa_api_key: field(&config.exa_api_key, self.exa_api_key.as_deref()),
            tavily_api_key: field(&config.tavily_api_key, self.tavily_api_key.as_deref()),
            brave_api_key: field(&config.brave_api_key, self.brave_api_key.as_deref()),
            firecrawl_url,
        })
    }
}

/// Merges persisted values with env vars (`SEARXNG_URL`, `DEEPSEEK_API_KEY`,
/// `TAVILY_API_KEY`, `BRAVE_API_KEY`, `EXA_API_KEY`) and reuses the model API
/// key when the model points at `api.deepseek.com` and no dedicated DeepSeek
/// key is configured.
fn effective_tools_config(persisted: &WebConfig, model_config: Option<&ModelConfig>) -> WebConfig {
    let from_env = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let prefer_env_or = |current: &str, env_name: &str| {
        let current = current.trim();
        if !current.is_empty() {
            current.to_string()
        } else {
            from_env(env_name).unwrap_or_default()
        }
    };
    let searxng_url = prefer_env_or(&persisted.searxng_url, "SEARXNG_URL");
    let deepseek_api_key = {
        let configured = prefer_env_or(&persisted.deepseek_api_key, "DEEPSEEK_API_KEY");
        if !configured.is_empty() {
            configured
        } else {
            model_config
                .map(|model| {
                    if model.base_url.contains("api.deepseek.com") {
                        model.api_key.trim().to_string()
                    } else {
                        String::new()
                    }
                })
                .unwrap_or_default()
        }
    };
    WebConfig {
        searxng_url,
        jina_fallback: persisted.jina_fallback,
        rrf_merge: persisted.rrf_merge,
        deepseek_api_key,
        exa_api_key: prefer_env_or(&persisted.exa_api_key, "EXA_API_KEY"),
        tavily_api_key: prefer_env_or(&persisted.tavily_api_key, "TAVILY_API_KEY"),
        brave_api_key: prefer_env_or(&persisted.brave_api_key, "BRAVE_API_KEY"),
        firecrawl_url: persisted.firecrawl_url.clone(),
    }
}

/// Owns the live web configuration, its persisted file, and the shared tool
/// context (settings + cache) used by the registered web tools.
///
/// `persisted` is the on-disk document (redacted for `GET /config/web` and
/// the base for `POST /config/web` merges). `settings` holds the effective
/// config (`persisted` merged with env vars / a DeepSeek model key) that
/// backs the live search router and cache fingerprint.
#[derive(Clone)]
pub struct WebConfigManager {
    persisted: Arc<Mutex<WebConfig>>,
    settings: Arc<WebSettings>,
    cache: Arc<WebCache>,
    path: PathBuf,
}

impl WebConfigManager {
    /// Builds a manager around `config`, opening the cache under `data_dir`
    /// and priming the live router.
    pub fn new(config: WebConfig, data_dir: &Path) -> Result<Self, String> {
        let router = Arc::new(config.build_router().map_err(|err| err.to_string())?);
        Self::with_parts(config.clone(), config, router, data_dir)
    }

    fn with_parts(
        persisted: WebConfig,
        effective: WebConfig,
        router: zf_web::SharedSearchRouter,
        data_dir: &Path,
    ) -> Result<Self, String> {
        let cache = WebCache::open(data_dir).map_err(|err| err.to_string())?;
        Ok(Self {
            persisted: Arc::new(Mutex::new(persisted)),
            settings: Arc::new(WebSettings::with_router(effective, router)),
            cache: Arc::new(cache),
            path: data_dir.join(WEB_CONFIG_FILE),
        })
    }

    /// Loads `<data_dir>/web-config.json` (or defaults) and builds the manager.
    pub fn load(data_dir: &Path) -> Result<Self, String> {
        let config = WebConfig::load(data_dir).map_err(|err| err.to_string())?;
        Self::new(config, data_dir)
    }

    /// Builds a manager from a merged tools config (persisted + env + model
    /// key), priming the live router from it. `persisted` remains the source
    /// of the redacted view and of subsequent `POST /config/web` merges.
    pub fn from_effective_config(
        persisted: WebConfig,
        effective: WebConfig,
        data_dir: &Path,
    ) -> Result<Self, String> {
        let router = Arc::new(effective.build_router().map_err(|err| err.to_string())?);
        Self::with_parts(persisted, effective, router, data_dir)
    }

    /// Loads the persisted config, merges env vars + an optional DeepSeek
    /// model key, and primes the live router from the merged result.
    pub fn load_effective(
        data_dir: &Path,
        model_config: Option<&ModelConfig>,
    ) -> Result<Self, String> {
        let persisted = WebConfig::load(data_dir).map_err(|err| err.to_string())?;
        let effective = effective_tools_config(&persisted, model_config);
        Self::from_effective_config(persisted, effective, data_dir)
    }

    /// The persisted configuration snapshot (contains secrets; never serialize
    /// directly to a response).
    pub fn snapshot(&self) -> WebConfig {
        self.persisted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The effective configuration currently backing the live search router.
    pub fn effective_snapshot(&self) -> WebConfig {
        self.settings.snapshot()
    }

    /// The redacted document served by `GET /config/web` (reflects the
    /// persisted config, not env/model-derived keys).
    pub fn view(&self) -> WebConfigResponse {
        WebConfigResponse::from(&self.snapshot())
    }

    /// The merged [`WebConfig`] handed to the web tools, combining persisted
    /// values with the environment variables (`SEARXNG_URL`,
    /// `DEEPSEEK_API_KEY`, `TAVILY_API_KEY`, `BRAVE_API_KEY`, `EXA_API_KEY`)
    /// and reusing the model API key when the model points at
    /// `api.deepseek.com` and no dedicated DeepSeek key is set.
    pub fn to_web_tools_config(&self, model_config: Option<&ModelConfig>) -> WebConfig {
        effective_tools_config(&self.snapshot(), model_config)
    }

    /// Shared context handed to the registered `zf-web` tools.
    pub fn tool_context(&self) -> Arc<WebToolContext> {
        Arc::new(WebToolContext::new(
            Arc::clone(&self.settings),
            Arc::clone(&self.cache),
        ))
    }

    /// Validates and applies a partial update, persists it atomically, and
    /// hot-swaps the live router so the change takes effect immediately.
    pub async fn apply(&self, update: WebConfigUpdate) -> Result<WebConfigResponse, String> {
        let merged = self.snapshot().merged(&update)?;
        self.commit(merged).await
    }

    /// Validates and applies a [`WebConfigRequest`], persists it atomically,
    /// and hot-swaps the live router.
    pub async fn apply_request(
        &self,
        request: &WebConfigRequest,
    ) -> Result<WebConfigResponse, String> {
        let merged = request.apply_to(&self.snapshot())?;
        self.commit(merged).await
    }

    async fn commit(&self, merged: WebConfig) -> Result<WebConfigResponse, String> {
        let router = Arc::new(merged.build_router().map_err(|err| err.to_string())?);
        self.persist(&merged).await?;
        *self
            .persisted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = merged.clone();
        self.settings.replace_with_router(merged.clone(), router);
        Ok(WebConfigResponse::from(&merged))
    }

    /// Runs a real `web_search` against the configured search backends and
    /// returns the provider, hit count, and top results.
    pub async fn test_search(
        &self,
        query: Option<&str>,
        update: Option<WebConfigUpdate>,
    ) -> WebTestResult {
        let query = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .unwrap_or(PROBE_QUERY);
        let started = Instant::now();
        let config = match Self::merge_candidate(&self.snapshot(), update) {
            Ok(config) => effective_tools_config(&config, None),
            Err(error) => return WebTestResult::search_error(error, started),
        };
        let router = match config.build_router() {
            Ok(router) => router,
            Err(err) => return WebTestResult::search_error(err.to_string(), started),
        };
        match router.search(query, 5).await {
            Ok(routed) => WebTestResult {
                ok: true,
                elapsed_ms: started.elapsed().as_millis() as u64,
                provider: routed.providers_used.first().cloned().unwrap_or_default(),
                count: routed.hits.len(),
                results: routed
                    .hits
                    .into_iter()
                    .map(|h| SearchResultItem {
                        title: h.title,
                        url: h.url,
                        snippet: h.snippet,
                    })
                    .collect(),
                extractor: String::new(),
                title: String::new(),
                chars: 0,
                preview_markdown: String::new(),
                error: None,
            },
            Err(err) => WebTestResult::search_error(err.to_string(), started),
        }
    }

    /// Runs a real `web_fetch` (L1/L2 layered extraction) against `url` and
    /// returns extractor identity, title, char count and a preview.
    pub async fn test_fetch(
        &self,
        url: Option<&str>,
        update: Option<WebConfigUpdate>,
    ) -> WebTestResult {
        let started = Instant::now();
        let Some(url) = url.map(str::trim).filter(|u| !u.is_empty()) else {
            return WebTestResult::fetch_error(
                "WEB_INVALID_URL: `url` is required for a fetch test",
                started,
            );
        };
        let config = match Self::merge_candidate(&self.snapshot(), update) {
            Ok(config) => effective_tools_config(&config, None),
            Err(error) => return WebTestResult::fetch_error(error, started),
        };
        let options = config.fetch_options();
        match zf_web::fetch_page(url, &options).await {
            Ok(page) => {
                let preview: String = page.markdown.chars().take(4000).collect();
                let extractor = if page.via_fallback {
                    if options.prefer_l2 {
                        "firecrawl"
                    } else {
                        "jina"
                    }
                } else {
                    "l1-native"
                };
                WebTestResult {
                    ok: true,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    provider: extractor.to_string(),
                    count: 1,
                    results: Vec::new(),
                    extractor: extractor.to_string(),
                    title: page.title,
                    chars: page.markdown.chars().count(),
                    preview_markdown: preview,
                    error: None,
                }
            }
            Err(err) => WebTestResult::fetch_error(err.to_string(), started),
        }
    }

    fn merge_candidate(
        current: &WebConfig,
        update: Option<WebConfigUpdate>,
    ) -> Result<WebConfig, String> {
        match update {
            Some(update) => current.merged(&update),
            None => Ok(current.clone()),
        }
    }

    async fn persist(&self, config: &WebConfig) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(config)
            .map_err(|error| format!("serialize web config: {error}"))?;
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| format!("create data dir: {error}"))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        create_private_file(&tmp).map_err(|error| format!("create {}: {error}", tmp.display()))?;
        tokio::fs::write(&tmp, &bytes)
            .await
            .map_err(|error| format!("write {}: {error}", tmp.display()))?;
        restrict_permissions(&tmp).map_err(|error| format!("chmod {}: {error}", tmp.display()))?;
        tokio::fs::rename(&tmp, &self.path).await.map_err(|error| {
            format!(
                "rename {} -> {}: {error}",
                tmp.display(),
                self.path.display()
            )
        })?;
        Ok(())
    }
}

/// Creates the temp file owner-only before secrets are written, so there is
/// no world-readable window.
#[cfg(unix)]
fn create_private_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map(|_| ())
}

#[cfg(not(unix))]
fn create_private_file(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Restricts the config file to the owner (mode `0600`) on Unix.
#[cfg(unix)]
fn restrict_permissions(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// One search result row in a `POST /config/web/test` response.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SearchResultItem {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Unified outcome of `POST /config/web/test` for both test kinds.
///
/// For `"search"`: `{ok, elapsed_ms, provider, count, results}`; for `"fetch"`:
/// `{ok, elapsed_ms, extractor, title, chars, preview_markdown}`. Fields not
/// applicable to the requested kind are emitted as empty/zero so the response
/// shape is stable.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WebTestResult {
    pub ok: bool,
    pub elapsed_ms: u64,
    pub provider: String,
    pub count: usize,
    pub results: Vec<SearchResultItem>,
    pub extractor: String,
    pub title: String,
    pub chars: usize,
    pub preview_markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl WebTestResult {
    fn search_error(error: impl Into<String>, started: Instant) -> Self {
        Self {
            ok: false,
            elapsed_ms: started.elapsed().as_millis() as u64,
            provider: String::new(),
            count: 0,
            results: Vec::new(),
            extractor: String::new(),
            title: String::new(),
            chars: 0,
            preview_markdown: String::new(),
            error: Some(error.into()),
        }
    }

    fn fetch_error(error: impl Into<String>, started: Instant) -> Self {
        Self::search_error(error, started)
    }
}

/// Body of `POST /config/web/test`.
///
/// `kind` selects the test: `"search"` (default for legacy bodies) runs the
/// real search router; `"fetch"` runs the L1/L2 fetch extractor on `url`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WebProbeRequest {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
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
    #[serde(default)]
    pub firecrawl_url: Option<String>,
}

impl WebProbeRequest {
    fn into_update(self) -> (Option<WebConfigUpdate>, Option<String>) {
        let query = self.query;
        let has_override = self.searxng_url.is_some()
            || self.jina_fallback.is_some()
            || self.rrf_merge.is_some()
            || self.deepseek_api_key.is_some()
            || self.exa_api_key.is_some()
            || self.tavily_api_key.is_some()
            || self.brave_api_key.is_some()
            || self.firecrawl_url.is_some();
        let update = has_override.then_some(WebConfigUpdate {
            searxng_url: self.searxng_url,
            jina_fallback: self.jina_fallback,
            rrf_merge: self.rrf_merge,
            deepseek_api_key: self.deepseek_api_key,
            exa_api_key: self.exa_api_key,
            tavily_api_key: self.tavily_api_key,
            brave_api_key: self.brave_api_key,
            firecrawl_url: self.firecrawl_url,
        });
        (update, query)
    }
}

/// `GET /config/web`: the redacted configuration view.
pub async fn get_web_config(State(state): State<AppState>) -> Response {
    let Some(manager) = state.web_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "web configuration is not managed" })),
        )
            .into_response();
    };
    Json(manager.view()).into_response()
}

/// `POST /config/web`: validate, apply, persist, and hot-reload. `400` on bad
/// input.
pub async fn set_web_config(
    State(state): State<AppState>,
    Json(body): Json<WebConfigRequest>,
) -> Response {
    let Some(manager) = state.web_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "web configuration is not managed" })),
        )
            .into_response();
    };
    match manager.apply_request(&body).await {
        Ok(view) => Json(view).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

/// `POST /config/web/test`: runs a real search or fetch test.
///
/// `kind: "search"` (default) runs the configured search router; `kind:
/// "fetch"` runs the L1/L2 fetch extractor against `url`. Invalid input
/// (unknown kind, missing query/url) is rejected with `400`.
pub async fn test_web_config(
    State(state): State<AppState>,
    Json(body): Json<WebProbeRequest>,
) -> Response {
    let Some(manager) = state.web_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "web configuration is not managed" })),
        )
            .into_response();
    };
    let kind = body
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .unwrap_or("search")
        .to_ascii_lowercase();
    let url = body.url.clone();
    let (update, query) = body.into_update();
    match kind.as_str() {
        "search" => {
            if query.as_deref().is_some_and(|q| q.trim().is_empty()) {
                return bad_request("`query` must not be blank for a search test");
            }
            Json(manager.test_search(query.as_deref(), update).await).into_response()
        }
        "fetch" => {
            if url.as_deref().is_none_or(|u| u.trim().is_empty()) {
                return bad_request("`url` is required for a fetch test");
            }
            Json(manager.test_fetch(url.as_deref(), update).await).into_response()
        }
        other => bad_request(&format!(
            "unknown test kind `{other}` (expected `search` or `fetch`)"
        )),
    }
}

fn bad_request(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

/// Convenience for tests/integration: the normalized cache key of a URL.
pub fn cache_key_for_url(url: &str) -> String {
    normalize_url(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_config::ProviderKind;

    #[test]
    fn view_never_contains_secret_values() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(
            WebConfig {
                searxng_url: "https://searx.example".into(),
                jina_fallback: true,
                rrf_merge: true,
                deepseek_api_key: "deepseek-secret".into(),
                exa_api_key: "exa-secret".into(),
                tavily_api_key: "tvly-secret".into(),
                brave_api_key: "brave-secret".into(),
                firecrawl_url: "http://127.0.0.1:3002".into(),
            },
            dir.path(),
        )
        .unwrap();
        let json = serde_json::to_string(&manager.view()).unwrap();
        for secret in [
            "deepseek-secret",
            "exa-secret",
            "tvly-secret",
            "brave-secret",
        ] {
            assert!(!json.contains(secret), "view leaked {secret}: {json}");
        }
        assert!(json.contains("\"has_deepseek_key\":true"));
        assert!(json.contains("\"has_tavily_key\":true"));
        assert!(json.contains("\"has_brave_key\":true"));
        assert!(json.contains("\"has_exa_key\":true"));
        assert!(json.contains("\"searxng_url\":\"https://searx.example\""));
        assert!(json.contains("\"active_providers\":["));
    }

    #[test]
    fn active_providers_follow_priority_order() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(
            WebConfig {
                deepseek_api_key: "ds".into(),
                exa_api_key: "exa".into(),
                ..WebConfig::default()
            },
            dir.path(),
        )
        .unwrap();
        assert_eq!(
            manager.view().active_providers,
            vec![
                "deepseek",
                "exa",
                "google_news_rss",
                "bing_rss",
                "duckduckgo",
                "wikipedia"
            ]
        );
    }

    #[tokio::test]
    async fn apply_request_persists_and_clears_explicit_blanks() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(WebConfig::default(), dir.path()).unwrap();
        let first = manager
            .apply_request(&WebConfigRequest {
                searxng_url: Some("https://searx.example/".into()),
                deepseek_api_key: Some("ds-secret".into()),
                tavily_api_key: Some("tvly-secret".into()),
                ..WebConfigRequest::default()
            })
            .await
            .unwrap();
        assert_eq!(first.searxng_url, "https://searx.example");
        assert!(first.has_deepseek_key);
        assert!(first.has_tavily_key);

        // Omitted fields keep their values; an explicit blank clears one.
        let second = manager
            .apply_request(&WebConfigRequest {
                deepseek_api_key: Some(String::new()),
                ..WebConfigRequest::default()
            })
            .await
            .unwrap();
        assert!(!second.has_deepseek_key);
        assert!(second.has_tavily_key);
        assert_eq!(second.searxng_url, "https://searx.example");

        // Persisted file survives reload and reflects the cleared key.
        let saved = WebConfig::load(dir.path()).unwrap();
        assert_eq!(saved.searxng_url, "https://searx.example");
        assert_eq!(saved.deepseek_api_key, "");
        assert_eq!(saved.tavily_api_key, "tvly-secret");

        // Invalid URL is rejected without mutating persisted state.
        let err = manager
            .apply_request(&WebConfigRequest {
                searxng_url: Some("ftp://not-valid".into()),
                ..WebConfigRequest::default()
            })
            .await
            .unwrap_err();
        assert!(err.contains("http"), "{err}");
        assert_eq!(
            WebConfig::load(dir.path()).unwrap().searxng_url,
            "https://searx.example"
        );
    }

    #[tokio::test]
    async fn commit_updates_live_snapshot_and_router_without_restart() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(WebConfig::default(), dir.path()).unwrap();
        let _ = manager
            .apply_request(&WebConfigRequest {
                deepseek_api_key: Some("live-ds".into()),
                ..WebConfigRequest::default()
            })
            .await
            .unwrap();
        // The shared settings/context handed to the tools observe the new key.
        let ctx = manager.tool_context();
        assert_eq!(ctx.settings.snapshot().deepseek_api_key, "live-ds");
        assert_eq!(manager.snapshot().deepseek_api_key, "live-ds");
        assert!(manager.view().has_deepseek_key);
        assert_eq!(
            manager.view().active_providers.first().map(String::as_str),
            Some("deepseek")
        );
    }

    #[test]
    fn to_web_tools_config_prefers_persisted_then_model_deepseek_key() {
        let model = ModelConfig {
            provider: ProviderKind::Openai,
            base_url: "https://api.deepseek.com/v1".into(),
            model: "deepseek-chat".into(),
            api_key: "model-secret".into(),
            context_window: 0,
        };

        // Persisted key wins.
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(
            WebConfig {
                deepseek_api_key: "persisted".into(),
                ..WebConfig::default()
            },
            dir.path(),
        )
        .unwrap();
        let tools = manager.to_web_tools_config(Some(&model));
        assert_eq!(tools.deepseek_api_key, "persisted");

        // Empty persisted key + DeepSeek base URL reuses the model key.
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(WebConfig::default(), dir.path()).unwrap();
        let tools = manager.to_web_tools_config(Some(&model));
        assert_eq!(tools.deepseek_api_key, "model-secret");

        // Non-DeepSeek model base URL does not leak its key.
        let other = ModelConfig {
            base_url: "https://api.openai.com/v1".into(),
            api_key: "openai-secret".into(),
            ..model
        };
        let tools = manager.to_web_tools_config(Some(&other));
        assert_eq!(tools.deepseek_api_key, "");
    }

    #[test]
    fn load_returns_defaults_when_file_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::load(dir.path()).unwrap();
        let view = manager.view();
        assert_eq!(view.searxng_url, "");
        assert!(!view.has_deepseek_key);
        assert!(!view.has_tavily_key);
        assert!(!view.has_brave_key);
        assert!(!view.has_exa_key);
        assert_eq!(
            view.active_providers,
            vec!["google_news_rss", "bing_rss", "duckduckgo", "wikipedia"]
        );
    }
}
