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

    /// Runs a small search using the live configuration and reports the
    /// outcome. Uses the cache-backed context so a warm cache answers fast.
    pub async fn probe(&self, query: Option<&str>) -> ProbeResult {
        let query = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .unwrap_or(PROBE_QUERY);
        let ctx = self.tool_context();
        let started = Instant::now();
        match ctx.search(query, 3).await {
            Ok(outcome) => ProbeResult {
                ok: true,
                hits: outcome.hits.len(),
                provider: outcome.providers_used.first().cloned().unwrap_or_default(),
                providers: outcome.providers_used,
                cached: outcome.cached,
                latency_ms: started.elapsed().as_millis() as u64,
                error: None,
            },
            Err(err) => ProbeResult {
                ok: false,
                hits: 0,
                provider: String::new(),
                providers: Vec::new(),
                cached: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(err.to_string()),
            },
        }
    }

    /// Probes a candidate config without persisting it (when `update` is
    /// supplied) so the Settings UI can test before saving.
    pub async fn probe_with(
        &self,
        update: Option<WebConfigUpdate>,
        query: Option<&str>,
    ) -> ProbeResult {
        let candidate = match update {
            Some(update) => match self.snapshot().merged(&update) {
                Ok(config) => config,
                Err(error) => {
                    return ProbeResult {
                        ok: false,
                        hits: 0,
                        provider: String::new(),
                        providers: Vec::new(),
                        cached: false,
                        latency_ms: 0,
                        error: Some(error),
                    };
                }
            },
            None => self.snapshot(),
        };
        let query = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .unwrap_or(PROBE_QUERY);
        // For transient candidates skip the persistent cache so the result
        // reflects the requested configuration.
        let started = Instant::now();
        let router = match candidate.build_router() {
            Ok(router) => router,
            Err(err) => {
                return ProbeResult {
                    ok: false,
                    hits: 0,
                    provider: String::new(),
                    providers: Vec::new(),
                    cached: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error: Some(err.to_string()),
                };
            }
        };
        match router.search(query, 3).await {
            Ok(routed) => ProbeResult {
                ok: true,
                hits: routed.hits.len(),
                provider: routed.providers_used.first().cloned().unwrap_or_default(),
                providers: routed.providers_used,
                cached: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: None,
            },
            Err(err) => ProbeResult {
                ok: false,
                hits: 0,
                provider: String::new(),
                providers: Vec::new(),
                cached: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(err.to_string()),
            },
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

/// Outcome of `POST /config/web/test`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProbeResult {
    pub ok: bool,
    /// Number of results returned for the probe query.
    pub hits: usize,
    /// The first provider that answered (or `cache`).
    pub provider: String,
    /// Every provider that contributed results.
    pub providers: Vec<String>,
    pub cached: bool,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Body of `POST /config/web/test`: optional overrides + query.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WebProbeRequest {
    #[serde(default)]
    pub query: Option<String>,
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
}

impl WebProbeRequest {
    fn into_update(self) -> (Option<WebConfigUpdate>, Option<String>) {
        let query = self.query;
        let has_override = self.searxng_url.is_some()
            || self.jina_fallback.is_some()
            || self.rrf_merge.is_some()
            || self.exa_api_key.is_some()
            || self.tavily_api_key.is_some()
            || self.brave_api_key.is_some();
        let update = has_override.then_some(WebConfigUpdate {
            searxng_url: self.searxng_url,
            jina_fallback: self.jina_fallback,
            rrf_merge: self.rrf_merge,
            exa_api_key: self.exa_api_key,
            tavily_api_key: self.tavily_api_key,
            brave_api_key: self.brave_api_key,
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

/// `POST /config/web/test`: runs a probe search and reports hits, provider
/// and latency. Always `200` with `{ok, hits, provider, latency_ms}`.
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
    let (update, query) = body.into_update();
    let result = manager.probe_with(update, query.as_deref()).await;
    Json(result).into_response()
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
            },
            dir.path(),
        )
        .unwrap();
        let json = serde_json::to_string(&manager.view()).unwrap();
        for secret in ["exa-secret", "tvly-secret", "brave-secret"] {
            assert!(!json.contains(secret), "view leaked {secret}: {json}");
        }
        assert!(json.contains("\"exa_api_key_set\":true"));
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
            })
            .await
            .unwrap();
        assert_eq!(view.searxng_url, "https://searx.example");
        assert!(view.exa_api_key_set);

        let saved = WebConfig::load(dir.path()).unwrap();
        assert_eq!(saved.searxng_url, "https://searx.example");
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
