//! Web retrieval configuration: persistence, validation, and the
//! `/config/web` handlers.
//!
//! The persisted document lives in `<data-dir>/web-config.json` (mode `0600`
//! on Unix). `GET /config/web` never returns stored API keys in plaintext; it
//! reports only whether each key is set. `POST /config/web` updates supplied
//! fields (blank keys keep the stored value) and `POST /config/web/test`
//! performs a small search against the configured providers and reports the
//! number of hits, which provider answered, and elapsed milliseconds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use zf_web::{
    WebCache, WebConfig, WebConfigUpdate, WebConfigView, WebSettings, WebToolContext, normalize_url,
};

use crate::AppState;

/// File name of the persisted web configuration inside the data dir.
pub const WEB_CONFIG_FILE: &str = "web-config.json";
/// Default query the connectivity probe sends.
pub const PROBE_QUERY: &str = "rust programming language";

/// Owns the live web configuration, its persisted file, and the shared tool
/// context (settings + cache) used by the registered web tools.
#[derive(Clone)]
pub struct WebConfigManager {
    settings: Arc<WebSettings>,
    cache: Arc<WebCache>,
    path: PathBuf,
}

impl WebConfigManager {
    /// Builds a manager around `config`, opening the cache under `data_dir`.
    pub fn new(config: WebConfig, data_dir: &Path) -> Result<Self, String> {
        let cache = WebCache::open(data_dir).map_err(|err| err.to_string())?;
        Ok(Self {
            settings: Arc::new(WebSettings::new(config)),
            cache: Arc::new(cache),
            path: data_dir.join(WEB_CONFIG_FILE),
        })
    }

    /// Loads `<data_dir>/web-config.json` (or defaults) and builds the manager.
    pub fn load(data_dir: &Path) -> Result<Self, String> {
        let config = WebConfig::load(data_dir).map_err(|err| err.to_string())?;
        Self::new(config, data_dir)
    }

    /// The live configuration snapshot (contains secrets; never serialize
    /// directly to a response).
    pub fn snapshot(&self) -> WebConfig {
        self.settings.snapshot()
    }

    /// The key-free document served by `GET /config/web`.
    pub fn view(&self) -> WebConfigView {
        self.settings.snapshot().view()
    }

    /// Shared context handed to the registered `zf-web` tools.
    pub fn tool_context(&self) -> Arc<WebToolContext> {
        Arc::new(WebToolContext::new(
            Arc::clone(&self.settings),
            Arc::clone(&self.cache),
        ))
    }

    /// Validates and applies a partial update, then persists it.
    pub async fn apply(&self, update: WebConfigUpdate) -> Result<WebConfigView, String> {
        let merged = self.snapshot().merged(&update)?;
        self.persist(&merged).await?;
        self.settings.replace(merged);
        Ok(self.view())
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
            Ok(config) => config,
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
            Ok(config) => config,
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
        tokio::fs::write(&self.path, bytes)
            .await
            .map_err(|error| format!("write {}: {error}", self.path.display()))?;
        restrict_permissions(&self.path)
            .map_err(|error| format!("chmod {}: {error}", self.path.display()))?;
        Ok(())
    }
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
/* Existing `WebProbeRequest` fields are retained for backwards compatibility. */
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
            || self.exa_api_key.is_some()
            || self.tavily_api_key.is_some()
            || self.brave_api_key.is_some()
            || self.firecrawl_url.is_some();
        let update = has_override.then_some(WebConfigUpdate {
            searxng_url: self.searxng_url,
            jina_fallback: self.jina_fallback,
            rrf_merge: self.rrf_merge,
            exa_api_key: self.exa_api_key,
            tavily_api_key: self.tavily_api_key,
            brave_api_key: self.brave_api_key,
            firecrawl_url: self.firecrawl_url,
        });
        (update, query)
    }
}

/// `GET /config/web`: the key-free configuration view.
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

/// `POST /config/web`: validate, apply, and persist. `400` on bad input.
pub async fn set_web_config(
    State(state): State<AppState>,
    Json(body): Json<WebConfigUpdate>,
) -> Response {
    let Some(manager) = state.web_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "web configuration is not managed" })),
        )
            .into_response();
    };
    match manager.apply(body).await {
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

    #[test]
    fn view_never_contains_secret_values() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(
            WebConfig {
                searxng_url: "https://searx.example".into(),
                jina_fallback: true,
                rrf_merge: true,
                exa_api_key: "exa-secret".into(),
                tavily_api_key: "tvly-secret".into(),
                brave_api_key: "brave-secret".into(),
                firecrawl_url: "http://127.0.0.1:3002".into(),
            },
            dir.path(),
        )
        .unwrap();
        let json = serde_json::to_string(&manager.view()).unwrap();
        for secret in ["exa-secret", "tvly-secret", "brave-secret"] {
            assert!(!json.contains(secret), "view leaked {secret}: {json}");
        }
        assert!(json.contains("\"exa_api_key_set\":true"));
        assert!(json.contains("\"firecrawl_url\":\"http://127.0.0.1:3002\""));
    }

    #[test]
    fn firecrawl_url_validates_and_roundtrips_through_merged() {
        let base = WebConfig::default();
        // Valid URL is trimmed of a trailing slash.
        let merged = base
            .merged(&WebConfigUpdate {
                firecrawl_url: Some("http://127.0.0.1:3002/".into()),
                ..WebConfigUpdate::default()
            })
            .unwrap();
        assert_eq!(merged.firecrawl_url, "http://127.0.0.1:3002");
        // Blank clears it; omitted keeps it.
        let cleared = merged
            .merged(&WebConfigUpdate {
                firecrawl_url: Some("   ".into()),
                ..WebConfigUpdate::default()
            })
            .unwrap();
        assert_eq!(cleared.firecrawl_url, "");
        let kept = merged.merged(&WebConfigUpdate::default()).unwrap();
        assert_eq!(kept.firecrawl_url, "http://127.0.0.1:3002");
        // Non-http scheme is rejected.
        let err = base
            .merged(&WebConfigUpdate {
                firecrawl_url: Some("ftp://nope".into()),
                ..WebConfigUpdate::default()
            })
            .unwrap_err();
        assert!(err.contains("http"), "{err}");
    }

    #[test]
    fn web_test_request_kind_validation_and_override_detection() {
        // Default kind is search; no overrides means no update doc.
        let req: WebProbeRequest = serde_json::from_str("{}").unwrap();
        let (update, query) = req.into_update();
        assert!(update.is_none() && query.is_none());

        // Any override field (including firecrawl_url) yields an update.
        let req: WebProbeRequest =
            serde_json::from_str(r#"{"kind":"fetch","url":"https://example.com","firecrawl_url":"http://127.0.0.1:3002"}"#).unwrap();
        assert_eq!(req.kind.as_deref(), Some("fetch"));
        assert_eq!(req.url.as_deref(), Some("https://example.com"));
        let (update, _query) = req.into_update();
        assert_eq!(
            update.unwrap().firecrawl_url.as_deref(),
            Some("http://127.0.0.1:3002")
        );
    }

    #[tokio::test]
    async fn apply_persists_with_owner_only_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(WebConfig::default(), dir.path()).unwrap();
        let view = manager
            .apply(WebConfigUpdate {
                searxng_url: Some("https://searx.example/".into()),
                jina_fallback: Some(true),
                rrf_merge: Some(true),
                exa_api_key: Some("exa-secret".into()),
                tavily_api_key: Some("tvly-secret".into()),
                brave_api_key: Some("brave-secret".into()),
                firecrawl_url: Some("http://127.0.0.1:3002/".into()),
            })
            .await
            .unwrap();
        assert_eq!(view.searxng_url, "https://searx.example");
        assert_eq!(view.firecrawl_url, "http://127.0.0.1:3002");
        assert!(view.exa_api_key_set);

        let saved = WebConfig::load(dir.path()).unwrap();
        assert_eq!(saved.searxng_url, "https://searx.example");
        assert_eq!(saved.firecrawl_url, "http://127.0.0.1:3002");
        assert_eq!(saved.exa_api_key, "exa-secret");
        assert!(saved.jina_fallback && saved.rrf_merge);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(WEB_CONFIG_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[tokio::test]
    async fn blank_keys_keep_existing_secrets_and_bad_urls_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::new(
            WebConfig {
                exa_api_key: "keep-me".into(),
                ..WebConfig::default()
            },
            dir.path(),
        )
        .unwrap();
        let view = manager
            .apply(WebConfigUpdate {
                exa_api_key: Some("   ".into()),
                ..WebConfigUpdate::default()
            })
            .await
            .unwrap();
        assert!(view.exa_api_key_set);
        assert_eq!(manager.snapshot().exa_api_key, "keep-me");

        let err = manager
            .apply(WebConfigUpdate {
                searxng_url: Some("ftp://nope".into()),
                ..WebConfigUpdate::default()
            })
            .await
            .unwrap_err();
        assert!(err.contains("http"), "{err}");
        assert_eq!(manager.snapshot().searxng_url, "");
    }

    #[test]
    fn load_returns_defaults_when_file_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let manager = WebConfigManager::load(dir.path()).unwrap();
        let view = manager.view();
        assert_eq!(view.searxng_url, "");
        assert!(!view.jina_fallback);
        assert!(!view.rrf_merge);
        assert!(!view.exa_api_key_set);
    }
}
