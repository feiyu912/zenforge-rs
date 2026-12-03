//! Runtime model-provider configuration: persistence, validation, and the
//! `/config/model` handlers.
//!
//! The active model lives behind a [`SwappableModelClient`], so a `POST
//! /config/model` rebuilds the provider client and swaps it in without a
//! restart. The chosen configuration is persisted to
//! `<data-dir>/model-config.json` (mode `0600` on Unix) so the next start
//! picks it up. The API never returns the stored key in plaintext; reads
//! only report whether one is set.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use zf_model::{AnthropicClient, FakeModel, ModelClient, OpenAiClient, SwappableModelClient};

use crate::AppState;

/// File name of the persisted configuration inside the data directory.
pub const CONFIG_FILE: &str = "model-config.json";

/// Base URL used by the OpenCode Zen (DeepSeek) preset.
pub const OPENCODE_BASE_URL: &str = "https://opencode.ai/zen/v1";
/// Model id used by the OpenCode Zen (DeepSeek) preset.
pub const OPENCODE_MODEL: &str = "deepseek-v4.1-flash";
/// API key sent when the operator leaves it blank on the OpenCode endpoint,
/// which accepts it as the anonymous/free tier credential.
pub const OPENCODE_PUBLIC_KEY: &str = "public";

/// Public OpenAI endpoint; also the default for the `openai` provider.
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const OPENAI_MODEL: &str = "gpt-4o-mini";
/// Public Anthropic endpoint; also the default for the `anthropic` provider.
const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const ANTHROPIC_MODEL: &str = "claude-sonnet-4-5";

/// Which wire protocol (and which provider) the active model speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Fake,
    Openai,
    Anthropic,
    /// OpenCode Zen speaks the OpenAI chat-completions protocol.
    Opencode,
}

impl ProviderKind {
    /// Parses the wire/storage name of a provider.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fake" => Some(Self::Fake),
            "openai" => Some(Self::Openai),
            "anthropic" => Some(Self::Anthropic),
            "opencode" => Some(Self::Opencode),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fake => "fake",
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Opencode => "opencode",
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Fake => "",
            Self::Openai => OPENAI_BASE_URL,
            Self::Anthropic => ANTHROPIC_BASE_URL,
            Self::Opencode => OPENCODE_BASE_URL,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Fake => "fake",
            Self::Openai => OPENAI_MODEL,
            Self::Anthropic => ANTHROPIC_MODEL,
            Self::Opencode => OPENCODE_MODEL,
        }
    }
}

/// Persisted provider configuration. `api_key` is stored here but never
/// serialized into an API response.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider: ProviderKind,
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
}

impl ModelConfig {
    /// The neutral starting configuration: the offline fake provider.
    pub fn fake() -> Self {
        Self {
            provider: ProviderKind::Fake,
            base_url: String::new(),
            model: ProviderKind::Fake.default_model().to_string(),
            api_key: String::new(),
        }
    }

    /// Builds the key-free view returned by `GET /config/model`.
    fn public(&self) -> ModelConfigView {
        ModelConfigView {
            provider: self.provider.as_str(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            api_key_set: !self.api_key.is_empty(),
        }
    }

    /// Builds a live model client from this configuration.
    pub fn build_client(&self) -> Result<Arc<dyn ModelClient>, String> {
        match self.provider {
            ProviderKind::Fake => Ok(Arc::new(FakeModel::new(vec![
                zf_model::CompletionResponse::text("(fake provider) no model configured"),
            ]))),
            ProviderKind::Openai | ProviderKind::Opencode => {
                if self.api_key.is_empty() {
                    return Err("api_key is required for this provider".to_string());
                }
                if self.base_url.trim().is_empty() {
                    return Err("base_url is required for this provider".to_string());
                }
                Ok(Arc::new(OpenAiClient::new(
                    self.api_key.clone(),
                    self.base_url.clone(),
                    self.model.clone(),
                )))
            }
            ProviderKind::Anthropic => {
                if self.api_key.is_empty() {
                    return Err("api_key is required for this provider".to_string());
                }
                if self.base_url.trim().is_empty() {
                    return Err("base_url is required for this provider".to_string());
                }
                Ok(Arc::new(AnthropicClient::new(
                    self.api_key.clone(),
                    self.base_url.clone(),
                    self.model.clone(),
                )))
            }
        }
    }
}

/// Key-free configuration view. There is no field that can carry the secret.
#[derive(Clone, Debug, Serialize)]
pub struct ModelConfigView {
    pub provider: &'static str,
    pub base_url: String,
    pub model: String,
    pub api_key_set: bool,
}

/// Owns the swappable client, the active configuration, and where it persists.
#[derive(Clone)]
pub struct ModelConfigManager {
    swappable: Arc<SwappableModelClient>,
    current: Arc<RwLock<ModelConfig>>,
    path: PathBuf,
}

impl ModelConfigManager {
    /// Builds a manager around an already-installed swappable client.
    pub fn new(
        swappable: Arc<SwappableModelClient>,
        current: ModelConfig,
        data_dir: &std::path::Path,
    ) -> Self {
        Self {
            swappable,
            current: Arc::new(RwLock::new(current)),
            path: data_dir.join(CONFIG_FILE),
        }
    }

    /// The client the runner calls; clone it to obtain the shared swappable.
    pub fn client(&self) -> Arc<SwappableModelClient> {
        Arc::clone(&self.swappable)
    }

    /// Loads the persisted configuration from `<data_dir>/model-config.json`.
    pub fn load(data_dir: &std::path::Path) -> std::io::Result<Option<ModelConfig>> {
        let path = data_dir.join(CONFIG_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("parse {}: {error}", path.display()),
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Returns a snapshot of the active configuration.
    pub fn snapshot(&self) -> ModelConfig {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Validates `request`, swaps in the rebuilt client, and persists it.
    ///
    /// A blank `api_key` keeps the currently stored key, so an operator can
    /// edit the URL/model without re-typing the secret. Returns the key-free
    /// view of the now-active configuration.
    pub async fn apply(&self, request: ModelConfigUpdate) -> Result<ModelConfigView, String> {
        let provider = ProviderKind::parse(&request.provider)
            .ok_or_else(|| format!("unknown provider `{}`", request.provider))?;

        let previous = self.snapshot();
        let base_url = match request.base_url.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => provider.default_base_url().to_string(),
        };
        let model = match request.model.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => provider.default_model().to_string(),
        };
        let api_key = match request.api_key.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => previous.api_key.clone(),
        };

        let mut next = ModelConfig {
            provider,
            base_url,
            model,
            api_key,
        };
        if next.provider == ProviderKind::Opencode && next.api_key.is_empty() {
            next.api_key = OPENCODE_PUBLIC_KEY.to_string();
        }

        // Build before mutating any state so a bad config leaves the running
        // model untouched.
        let client = next.build_client()?;

        self.swappable.swap(client);
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
        self.persist(&next).await?;
        Ok(next.public())
    }

    async fn persist(&self, config: &ModelConfig) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(config)
            .map_err(|error| format!("serialize model config: {error}"))?;
        if let Some(parent) = self.path.parent() {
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
fn restrict_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

/// Body of `POST /config/model`. Every field except `provider` is optional;
/// omitted or blank values fall back to the provider defaults or the stored
/// key.
#[derive(Deserialize)]
pub struct ModelConfigUpdate {
    pub provider: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

/// `GET /config/model`: the active configuration without its secret.
pub async fn get_config(State(state): State<AppState>) -> Response {
    let Some(manager) = state.model_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "model configuration is not managed" })),
        )
            .into_response();
    };
    Json(manager.snapshot().public()).into_response()
}

/// `POST /config/model`: validate, swap, and persist. `400` on a bad request.
pub async fn set_config(
    State(state): State<AppState>,
    Json(body): Json<ModelConfigUpdate>,
) -> Response {
    let Some(manager) = state.model_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "model configuration is not managed" })),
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
