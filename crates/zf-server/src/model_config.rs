//! Runtime model-provider configuration: persistence, validation, and the
//! `/config/model` handlers.
//!
//! The active model lives behind a [`SwappableModelClient`], so a `POST
//! /config/model` rebuilds the provider client and swaps it in without a
//! restart. The chosen configuration is persisted to
//! `<data-dir>/model-config.json` (mode `0600` on Unix) so the next start
//! picks it up. The API never returns the stored key in plaintext; reads
//! only report whether one is set.
//!
//! The file holds a list of named [`ModelProfile`]s plus the
//! `active_profile` id and the run-wide `reasoning_effort`. A legacy
//! single-config document (the [`ModelConfig`] shape written by earlier
//! versions) still parses: on load it is folded into one `default` profile.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use zf_core::Message;
use zf_model::{
    AnthropicClient, CompletionRequest, FakeModel, ModelClient, OpenAiClient, SwappableModelClient,
};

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

/// Profile id given to the automatically created profile.
pub const DEFAULT_PROFILE_ID: &str = "default";
/// How long the connectivity probe waits for the provider to answer.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Default model context window (1M tokens) when a profile does not set one.
pub const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;
/// Smallest context window accepted for a profile.
const MIN_CONTEXT_WINDOW: u64 = 4_096;
/// Largest context window accepted for a profile.
const MAX_CONTEXT_WINDOW: u64 = 10_000_000;

fn default_context_window() -> u64 {
    DEFAULT_CONTEXT_WINDOW
}

/// Normalizes a requested context window: `None`/`0` keeps the current value
/// (`fallback`), and non-zero values are clamped to the accepted range.
fn resolve_context_window(requested: Option<u64>, fallback: u64) -> u64 {
    match requested {
        Some(0) | None => fallback_clamped(fallback),
        Some(value) => value.clamp(MIN_CONTEXT_WINDOW, MAX_CONTEXT_WINDOW),
    }
}

fn fallback_clamped(value: u64) -> u64 {
    if value == 0 {
        DEFAULT_CONTEXT_WINDOW
    } else {
        value.clamp(MIN_CONTEXT_WINDOW, MAX_CONTEXT_WINDOW)
    }
}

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

/// How hard the active model is asked to think. `Auto` leaves the choice to
/// the provider and `Off` disables reasoning; the rest are advisory hints
/// surfaced to the client and stored in the config file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Off,
    #[default]
    Auto,
    Low,
    Medium,
    High,
    #[serde(alias = "extra_high", alias = "extrahigh")]
    Xhigh,
    #[serde(alias = "maximum")]
    Max,
}

impl ReasoningEffort {
    /// Parses the storage/wire name; `None` for anything unknown.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" => Some(Self::Auto),
            "off" | "none" | "disabled" => Some(Self::Off),
            "auto" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "x_high" | "extra_high" | "extrahigh" | "extra-high" => Some(Self::Xhigh),
            "max" | "maximum" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    fn to_model_effort(self) -> zf_model::ReasoningEffort {
        match self {
            Self::Off => zf_model::ReasoningEffort::Off,
            Self::Auto => zf_model::ReasoningEffort::Auto,
            Self::Low => zf_model::ReasoningEffort::Low,
            Self::Medium => zf_model::ReasoningEffort::Medium,
            Self::High => zf_model::ReasoningEffort::High,
            Self::Xhigh => zf_model::ReasoningEffort::XHigh,
            Self::Max => zf_model::ReasoningEffort::Max,
        }
    }
}

/// Effort levels the active provider/model honours; the fake offline provider
/// only accepts `auto`.
pub fn supported_efforts(provider: ProviderKind) -> Vec<&'static str> {
    match provider {
        ProviderKind::Fake => vec!["auto"],
        ProviderKind::Openai | ProviderKind::Anthropic | ProviderKind::Opencode => {
            vec!["off", "auto", "low", "medium", "high", "xhigh", "max"]
        }
    }
}

/// Persisted provider configuration for one profile. `api_key` is stored but
/// never serialized into an API response.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider: ProviderKind,
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
}

impl ModelConfig {
    /// The neutral starting configuration: the offline fake provider.
    pub fn fake() -> Self {
        Self {
            provider: ProviderKind::Fake,
            base_url: String::new(),
            model: ProviderKind::Fake.default_model().to_string(),
            api_key: String::new(),
            context_window: DEFAULT_CONTEXT_WINDOW,
        }
    }

    /// Applies a legacy `(provider, base_url, model, api_key)` update on top
    /// of `self`, returning the updated configuration.
    fn merged(&self, request: &ModelConfigMerge) -> Result<ModelConfig, String> {
        let provider = ProviderKind::parse(&request.provider)
            .ok_or_else(|| format!("unknown provider `{}`", request.provider))?;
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
            _ => self.api_key.clone(),
        };
        let context_window = resolve_context_window(request.context_window, self.context_window);
        Ok(ModelConfig {
            provider,
            base_url,
            model,
            api_key,
            context_window,
        })
    }

    /// Fills the OpenCode public-key fallback for a key-less OpenCode config.
    fn with_provider_fallback(mut self) -> ModelConfig {
        if self.provider == ProviderKind::Opencode && self.api_key.is_empty() {
            self.api_key = OPENCODE_PUBLIC_KEY.to_string();
        }
        self
    }

    /// Builds a live model client from this configuration with default
    /// (`Auto`) reasoning effort.
    pub fn build_client(&self) -> Result<Arc<dyn ModelClient>, String> {
        self.build_client_with_effort(ReasoningEffort::Auto)
    }

    /// Builds a live model client from this configuration with an explicit
    /// reasoning effort forwarded to the underlying provider.
    pub fn build_client_with_effort(
        &self,
        effort: ReasoningEffort,
    ) -> Result<Arc<dyn ModelClient>, String> {
        let model_effort = Some(effort.to_model_effort());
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
                Ok(Arc::new(
                    OpenAiClient::new(
                        self.api_key.clone(),
                        self.base_url.clone(),
                        self.model.clone(),
                    )
                    .with_reasoning_effort(model_effort),
                ))
            }
            ProviderKind::Anthropic => {
                if self.api_key.is_empty() {
                    return Err("api_key is required for this provider".to_string());
                }
                if self.base_url.trim().is_empty() {
                    return Err("base_url is required for this provider".to_string());
                }
                Ok(Arc::new(
                    AnthropicClient::new(
                        self.api_key.clone(),
                        self.base_url.clone(),
                        self.model.clone(),
                    )
                    .with_reasoning_effort(model_effort),
                ))
            }
        }
    }
}

/// The four legacy update fields, with `provider` already required.
#[derive(Clone, Debug)]
struct ModelConfigMerge {
    provider: String,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    context_window: Option<u64>,
}

/// One named, selectable provider configuration.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelProfile {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(flatten)]
    pub config: ModelConfig,
}

impl ModelProfile {
    /// Builds a profile from a config, deriving the name from the model id.
    fn from_config(id: impl Into<String>, config: ModelConfig) -> Self {
        let name = format!("{} · {}", config.provider.as_str(), config.model);
        Self {
            id: id.into(),
            name,
            config,
        }
    }
}

/// Key-free configuration view of the active profile. There is no field that
/// can carry the secret.
#[derive(Clone, Debug, Serialize)]
pub struct ModelConfigView {
    pub provider: &'static str,
    pub base_url: String,
    pub model: String,
    pub api_key_set: bool,
    pub context_window: u64,
}

/// Key-free view of one stored profile.
#[derive(Clone, Debug, Serialize)]
pub struct ModelProfileView {
    pub id: String,
    pub name: String,
    pub provider: &'static str,
    pub base_url: String,
    pub model: String,
    pub api_key_set: bool,
    pub active: bool,
    pub context_window: u64,
}

impl ModelProfile {
    fn public(&self, active: bool) -> ModelProfileView {
        ModelProfileView {
            id: self.id.clone(),
            name: self.name.clone(),
            provider: self.config.provider.as_str(),
            base_url: self.config.base_url.clone(),
            model: self.config.model.clone(),
            api_key_set: !self.config.api_key.is_empty(),
            active,
            context_window: self.config.context_window,
        }
    }
}

/// Full key-free `GET /config/model` document.
#[derive(Clone, Debug, Serialize)]
pub struct ModelConfigDocument {
    #[serde(flatten)]
    pub active: ModelConfigView,
    pub active_profile: String,
    pub reasoning_effort: &'static str,
    /// Effort levels the active provider/model honours.
    pub supported_efforts: Vec<&'static str>,
    pub profiles: Vec<ModelProfileView>,
    pub context_window: u64,
}

/// The persisted document shape: profiles, the active pointer, and the
/// reasoning effort. Legacy single-config files deserialize through this
/// structure's custom loader.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredConfig {
    #[serde(default)]
    pub profiles: Vec<ModelProfile>,
    #[serde(default)]
    pub active_profile: String,
    #[serde(default)]
    pub reasoning_effort: ReasoningEffort,
}

impl StoredConfig {
    /// Wraps a single legacy `ModelConfig` as the one `default` profile.
    pub fn from_legacy(config: ModelConfig) -> Self {
        Self {
            profiles: vec![ModelProfile::from_config(DEFAULT_PROFILE_ID, config)],
            active_profile: DEFAULT_PROFILE_ID.to_string(),
            reasoning_effort: ReasoningEffort::default(),
        }
    }

    /// Parses a stored document, accepting both the profiles shape and the
    /// legacy single-config shape.
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|error| format!("invalid JSON: {error}"))?;
        if value.get("profiles").is_some() {
            let mut stored: StoredConfig =
                serde_json::from_value(value).map_err(|error| format!("parse: {error}"))?;
            stored.normalize();
            Ok(stored)
        } else {
            let legacy: ModelConfig =
                serde_json::from_value(value).map_err(|error| format!("parse: {error}"))?;
            Ok(Self::from_legacy(legacy))
        }
    }

    /// Repairs an empty profile list or a dangling active pointer.
    fn normalize(&mut self) {
        if self.profiles.is_empty() {
            self.profiles.push(ModelProfile::from_config(
                DEFAULT_PROFILE_ID,
                ModelConfig::fake(),
            ));
        }
        if self.active_profile.trim().is_empty()
            || !self.profiles.iter().any(|p| p.id == self.active_profile)
        {
            self.active_profile = self.profiles[0].id.clone();
        }
    }

    /// The active profile, falling back to the first stored profile.
    fn active(&self) -> Option<&ModelProfile> {
        self.profiles
            .iter()
            .find(|profile| profile.id == self.active_profile)
            .or_else(|| self.profiles.first())
    }

    /// The key-free view served to clients.
    fn document(&self) -> ModelConfigDocument {
        let active = self.active();
        let config = active
            .map(|profile| profile.config.clone())
            .unwrap_or_else(ModelConfig::fake);
        let id = active
            .map(|profile| profile.id.clone())
            .unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string());
        ModelConfigDocument {
            active: ModelConfigView {
                provider: config.provider.as_str(),
                base_url: config.base_url.clone(),
                model: config.model.clone(),
                api_key_set: !config.api_key.is_empty(),
                context_window: config.context_window,
            },
            active_profile: id,
            reasoning_effort: self.reasoning_effort.as_str(),
            supported_efforts: supported_efforts(config.provider),
            profiles: self
                .profiles
                .iter()
                .map(|profile| profile.public(profile.id == self.active_profile))
                .collect(),
            context_window: config.context_window,
        }
    }
}

/// Owns the swappable client, the stored profile document, and where it
/// persists.
#[derive(Clone)]
pub struct ModelConfigManager {
    swappable: Arc<SwappableModelClient>,
    stored: Arc<RwLock<StoredConfig>>,
    path: PathBuf,
}

impl ModelConfigManager {
    /// Builds a manager around an already-installed swappable client. The
    /// supplied `current` config becomes the active `default` profile.
    pub fn new(
        swappable: Arc<SwappableModelClient>,
        current: ModelConfig,
        data_dir: &std::path::Path,
    ) -> Self {
        Self {
            swappable,
            stored: Arc::new(RwLock::new(StoredConfig::from_legacy(current))),
            path: data_dir.join(CONFIG_FILE),
        }
    }

    /// Builds a manager from an already-loaded profile document.
    pub fn from_stored(
        swappable: Arc<SwappableModelClient>,
        stored: StoredConfig,
        data_dir: &std::path::Path,
    ) -> Self {
        let mut stored = stored;
        stored.normalize();
        Self {
            swappable,
            stored: Arc::new(RwLock::new(stored)),
            path: data_dir.join(CONFIG_FILE),
        }
    }

    /// The client the runner calls; clone it to obtain the shared swappable.
    pub fn client(&self) -> Arc<SwappableModelClient> {
        Arc::clone(&self.swappable)
    }

    /// Loads the persisted configuration from `<data_dir>/model-config.json`.
    ///
    /// Accepts the profiles document as well as the legacy single-config
    /// shape; returns `None` when no file exists.
    pub fn load(data_dir: &std::path::Path) -> std::io::Result<Option<StoredConfig>> {
        let path = data_dir.join(CONFIG_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => StoredConfig::parse(&bytes).map(Some).map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("parse {}: {error}", path.display()),
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Returns a snapshot of the active profile's configuration.
    pub fn snapshot(&self) -> ModelConfig {
        self.stored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .active()
            .map(|profile| profile.config.clone())
            .unwrap_or_else(ModelConfig::fake)
    }

    /// The key-free full document served by `GET /config/model`.
    pub fn document(&self) -> ModelConfigDocument {
        self.stored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .document()
    }

    /// The current reasoning effort.
    pub fn reasoning_effort(&self) -> ReasoningEffort {
        self.stored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .reasoning_effort
    }

    /// Applies a `POST /config/model` update against the active profile, or
    /// the full document mutation when profiles are supplied.
    ///
    /// A request carrying `profiles` replaces the profile list (with any
    /// `active_profile`/`reasoning_effort` fields applied); otherwise the
    /// legacy `provider`/`base_url`/`model`/`api_key` fields update the
    /// currently active profile in place. A blank `api_key` keeps the
    /// currently stored key. Returns the resulting document.
    pub async fn apply(&self, request: ModelConfigUpdate) -> Result<ModelConfigDocument, String> {
        let mut next = self
            .stored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        if let Some(profiles) = request.profiles {
            next.profiles = profiles
                .into_iter()
                .map(|mut profile| {
                    profile.config.context_window = fallback_clamped(profile.config.context_window);
                    profile
                })
                .collect();
            if let Some(id) = request
                .active_profile
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                next.active_profile = id.to_string();
            }
            if let Some(effort) = request
                .reasoning_effort
                .as_deref()
                .and_then(ReasoningEffort::parse)
            {
                next.reasoning_effort = effort;
            }
            next.normalize();
        } else {
            if let Some(effort) = request
                .reasoning_effort
                .as_deref()
                .and_then(ReasoningEffort::parse)
            {
                next.reasoning_effort = effort;
            }
            // A bare `active_profile` switches profiles without editing fields.
            if request.provider.is_none()
                && let Some(id) = request
                    .active_profile
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
            {
                if !next.profiles.iter().any(|profile| profile.id == id) {
                    return Err(format!("unknown profile `{id}`"));
                }
                next.active_profile = id.to_string();
            }
            if let Some(requested) = request.provider.as_deref() {
                let target_id = request
                    .active_profile
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .unwrap_or(next.active_profile.as_str())
                    .to_string();

                let previous = next
                    .profiles
                    .iter()
                    .find(|profile| profile.id == target_id)
                    .map(|profile| profile.config.clone())
                    .unwrap_or_else(ModelConfig::fake);
                let config = previous
                    .merged(&ModelConfigMerge {
                        provider: requested.to_string(),
                        base_url: request.base_url.clone(),
                        model: request.model.clone(),
                        api_key: request.api_key.clone(),
                        context_window: request.context_window,
                    })?
                    .with_provider_fallback();

                let name = format!("{} · {}", config.provider.as_str(), config.model);
                match next.profiles.iter_mut().find(|p| p.id == target_id) {
                    Some(profile) => {
                        profile.config = config;
                        if profile.name.trim().is_empty() {
                            profile.name = name;
                        }
                    }
                    None => next.profiles.push(ModelProfile {
                        id: target_id.clone(),
                        name,
                        config,
                    }),
                }
                next.active_profile = target_id;
                // Validate by building the client before mutating anything.
                let active = next.active().expect("active profile just ensured");
                active.config.build_client()?;
            } else if let Some(effort) = request
                .reasoning_effort
                .as_deref()
                .and_then(ReasoningEffort::parse)
            {
                next.reasoning_effort = effort;
            }
        }

        next.normalize();
        let active = next
            .active()
            .ok_or_else(|| "no model profile configured".to_string())?;
        let client = active
            .config
            .build_client_with_effort(next.reasoning_effort)?;

        self.swappable.swap(client);
        *self.stored.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
        self.persist(&next).await?;
        Ok(next.document())
    }

    /// Switches the active profile to `id` and rebuilds the client.
    pub async fn activate_profile(&self, id: &str) -> Result<ModelConfigDocument, String> {
        let mut next = self
            .stored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let profile = next
            .profiles
            .iter()
            .find(|profile| profile.id == id)
            .cloned()
            .ok_or_else(|| format!("unknown profile `{id}`"))?;
        let client = profile
            .config
            .build_client_with_effort(next.reasoning_effort)?;
        next.active_profile = id.to_string();
        self.swappable.swap(client);
        *self.stored.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
        self.persist(&next).await?;
        Ok(next.document())
    }

    /// Deletes the profile `id`; the active profile cannot be removed.
    pub async fn delete_profile(&self, id: &str) -> Result<ModelConfigDocument, String> {
        let mut next = self
            .stored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if id == next.active_profile {
            return Err("cannot delete the active profile".to_string());
        }
        let before = next.profiles.len();
        next.profiles.retain(|profile| profile.id != id);
        if next.profiles.len() == before {
            return Err(format!("unknown profile `{id}`"));
        }
        next.normalize();
        *self.stored.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
        self.persist(&next).await?;
        Ok(next.document())
    }

    /// Sets the reasoning effort and persists it.
    pub async fn set_reasoning_effort(
        &self,
        effort: ReasoningEffort,
    ) -> Result<ModelConfigDocument, String> {
        let mut next = self
            .stored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        next.reasoning_effort = effort;
        *self.stored.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
        self.persist(&next).await?;
        Ok(next.document())
    }

    /// Probes the provider of a candidate configuration with a tiny prompt.
    ///
    /// Resolves the candidate from the request when it names a configured
    /// profile or carries provider fields; otherwise probes the active
    /// profile. Returns the reply text on success.
    pub async fn probe(&self, request: ModelProbeRequest) -> Result<String, String> {
        let config = self.candidate_config(&request)?;
        let client = config.build_client()?;
        let prompt =
            CompletionRequest::new(vec![Message::user("Reply with the single word: pong")]);
        match tokio::time::timeout(PROBE_TIMEOUT, client.complete(prompt)).await {
            Ok(Ok(response)) => Ok(response.content.trim().to_string()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err(format!(
                "provider did not answer within {}s",
                PROBE_TIMEOUT.as_secs()
            )),
        }
    }

    /// Resolves which config the probe should test.
    fn candidate_config(&self, request: &ModelProbeRequest) -> Result<ModelConfig, String> {
        let stored = self.stored.read().unwrap_or_else(PoisonError::into_inner);
        let base = request
            .profile_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .and_then(|id| {
                stored
                    .profiles
                    .iter()
                    .find(|profile| profile.id == id)
                    .map(|profile| profile.config.clone())
            })
            .or_else(|| stored.active().map(|profile| profile.config.clone()))
            .unwrap_or_else(ModelConfig::fake);
        let base_context_window = base.context_window;

        let has_override = request.provider.is_some()
            || request.base_url.is_some()
            || request.model.is_some()
            || request.api_key.is_some()
            || request.context_window.is_some();
        if !has_override {
            return Ok(base.with_provider_fallback());
        }
        let update = ModelConfigMerge {
            provider: request
                .provider
                .clone()
                .unwrap_or_else(|| base.provider.as_str().to_string()),
            base_url: request.base_url.clone(),
            model: request.model.clone(),
            api_key: request.api_key.clone(),
            context_window: request.context_window.or(Some(base_context_window)),
        };
        Ok(base.merged(&update)?.with_provider_fallback())
    }

    async fn persist(&self, config: &StoredConfig) -> Result<(), String> {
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

/// Body of `POST /config/model`.
///
/// Legacy shape: `provider` plus optional `base_url`/`model`/`api_key`
/// updates the active profile. Profile shape: `profiles`,
/// `active_profile` and `reasoning_effort` replace the stored document.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ModelConfigUpdate {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub profiles: Option<Vec<ModelProfile>>,
    #[serde(default)]
    pub active_profile: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

impl ModelConfigUpdate {
    /// Builds a legacy single-profile update from the four canonical fields.
    pub fn legacy(
        provider: impl Into<String>,
        base_url: Option<String>,
        model: Option<String>,
        api_key: Option<String>,
    ) -> Self {
        Self {
            provider: Some(provider.into()),
            base_url,
            model,
            api_key,
            ..Self::default()
        }
    }
}

/// Body of `POST /config/model/test`: optionally overrides fields or names a
/// profile to probe instead of the active one.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ModelProbeRequest {
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
}

/// `GET /config/model`: the active configuration, profiles, and reasoning
/// effort, all key-free.
pub async fn get_config(State(state): State<AppState>) -> Response {
    let Some(manager) = state.model_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "model configuration is not managed" })),
        )
            .into_response();
    };
    Json(manager.document()).into_response()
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

/// `POST /config/model/test`: quick connectivity probe against the active or
/// candidate provider. `200` with `{ok: true, reply}` or `{ok: false, error}`.
pub async fn test_config(
    State(state): State<AppState>,
    Json(body): Json<ModelProbeRequest>,
) -> Response {
    let Some(manager) = state.model_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "model configuration is not managed" })),
        )
            .into_response();
    };
    match manager.probe(body).await {
        Ok(reply) => Json(serde_json::json!({ "ok": true, "reply": reply })).into_response(),
        Err(error) => Json(serde_json::json!({ "ok": false, "error": error })).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_document_parses_as_one_default_profile() {
        let legacy = serde_json::json!({
            "provider": "openai",
            "base_url": "http://example.invalid/v1",
            "model": "gpt-x",
            "api_key": "sk-legacy",
        });
        let stored = StoredConfig::parse(legacy.to_string().as_bytes()).unwrap();
        assert_eq!(stored.profiles.len(), 1);
        assert_eq!(stored.active_profile, "default");
        assert_eq!(stored.profiles[0].config.provider, ProviderKind::Openai);
        assert_eq!(stored.profiles[0].config.api_key, "sk-legacy");
        assert_eq!(stored.reasoning_effort, ReasoningEffort::Auto);
    }

    #[test]
    fn reasoning_effort_parses_and_rejects_unknown_values() {
        assert_eq!(ReasoningEffort::parse("HIGH"), Some(ReasoningEffort::High));
        assert_eq!(ReasoningEffort::parse(""), Some(ReasoningEffort::Auto));
        assert_eq!(ReasoningEffort::parse("extreme"), None);
        assert_eq!(ReasoningEffort::Auto.as_str(), "auto");
        assert_eq!(ReasoningEffort::parse("off"), Some(ReasoningEffort::Off));
        assert_eq!(
            ReasoningEffort::parse("extra_high"),
            Some(ReasoningEffort::Xhigh)
        );
        assert_eq!(
            ReasoningEffort::parse("extrahigh"),
            Some(ReasoningEffort::Xhigh)
        );
        assert_eq!(
            ReasoningEffort::parse("xhigh"),
            Some(ReasoningEffort::Xhigh)
        );
        assert_eq!(
            ReasoningEffort::parse("maximum"),
            Some(ReasoningEffort::Max)
        );
        assert_eq!(ReasoningEffort::Max.as_str(), "max");
        assert_eq!(
            supported_efforts(ProviderKind::Fake),
            vec!["auto"],
            "fake only supports auto"
        );
        assert_eq!(supported_efforts(ProviderKind::Anthropic).len(), 7);
    }

    #[test]
    fn document_view_never_carries_the_api_key() {
        let stored = StoredConfig {
            profiles: vec![ModelProfile {
                id: "p1".into(),
                name: "work".into(),
                config: ModelConfig {
                    provider: ProviderKind::Anthropic,
                    base_url: "https://api.anthropic.com".into(),
                    model: "claude".into(),
                    api_key: "sk-secret".into(),
                    context_window: DEFAULT_CONTEXT_WINDOW,
                },
            }],
            active_profile: "p1".into(),
            reasoning_effort: ReasoningEffort::Medium,
        };
        let json = serde_json::to_string(&stored.document()).unwrap();
        assert!(!json.contains("sk-secret"));
        assert!(json.contains("\"api_key_set\":true"));
        assert!(json.contains("\"reasoning_effort\":\"medium\""));
        assert!(json.contains("\"context_window\":1000000"));
    }

    #[test]
    fn legacy_documents_default_the_context_window_to_one_million() {
        // A legacy stored profile without `context_window` parses with the 1M default.
        let legacy = serde_json::json!({
            "provider": "openai",
            "base_url": "http://example.invalid/v1",
            "model": "gpt-x",
            "api_key": "sk-legacy",
        });
        let stored = StoredConfig::parse(legacy.to_string().as_bytes()).unwrap();
        assert_eq!(
            stored.profiles[0].config.context_window,
            DEFAULT_CONTEXT_WINDOW
        );
        assert_eq!(stored.document().context_window, DEFAULT_CONTEXT_WINDOW);
    }

    #[test]
    fn context_window_merges_and_clamps() {
        let base = ModelConfig::fake();
        assert_eq!(base.context_window, 1_000_000);

        // `0` and `None` keep the existing value.
        let kept = base
            .merged(&ModelConfigMerge {
                provider: "fake".into(),
                base_url: None,
                model: None,
                api_key: None,
                context_window: Some(0),
            })
            .unwrap();
        assert_eq!(kept.context_window, 1_000_000);
        let kept = base
            .merged(&ModelConfigMerge {
                provider: "fake".into(),
                base_url: None,
                model: None,
                api_key: None,
                context_window: None,
            })
            .unwrap();
        assert_eq!(kept.context_window, 1_000_000);

        // Explicit values persist, and out-of-range values are clamped.
        let custom = base
            .merged(&ModelConfigMerge {
                provider: "fake".into(),
                base_url: None,
                model: None,
                api_key: None,
                context_window: Some(200_000),
            })
            .unwrap();
        assert_eq!(custom.context_window, 200_000);
        let too_small = base
            .merged(&ModelConfigMerge {
                provider: "fake".into(),
                base_url: None,
                model: None,
                api_key: None,
                context_window: Some(1),
            })
            .unwrap();
        assert_eq!(too_small.context_window, MIN_CONTEXT_WINDOW);
        let too_large = base
            .merged(&ModelConfigMerge {
                provider: "fake".into(),
                base_url: None,
                model: None,
                api_key: None,
                context_window: Some(99_000_000),
            })
            .unwrap();
        assert_eq!(too_large.context_window, MAX_CONTEXT_WINDOW);
    }
}
