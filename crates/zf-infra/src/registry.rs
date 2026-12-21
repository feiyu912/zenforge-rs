//! Model & capability registry.
//!
//! A [`ModelDescriptor`] declares one model the runtime can route to: which
//! capabilities it satisfies, which [`ComputeBackend`] it runs on, its memory
//! footprint and where to reach it. [`ModelRegistry`] stores descriptors in a
//! thread-safe table and persists them atomically to
//! `<data_dir>/infra-registry.json`.
//!
//! On first load (no registry file yet) the registry is seeded with a small
//! set of built-in descriptors, one of which matches the probed local
//! [`ComputeBackend`] so local routing works out of the box. Built-ins are
//! marked with [`ModelDescriptor::builtin`]; user entries are preserved across
//! restarts, and removing a built-in removes it from the persisted set so it
//! does not silently reappear.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::hardware::ComputeBackend;

/// File name of the persisted registry inside its data directory.
pub const REGISTRY_FILE: &str = "infra-registry.json";

/// Identifier of the built-in cloud model descriptor.
pub const CLOUD_PRIMARY_ID: &str = "cloud-primary";
/// Identifier of the built-in Dexter-1 0.8B local VLA descriptor.
pub const LOCAL_VLA_DEXTER_ID: &str = "local-vla-dexter-1-0.8b";
/// Identifier of the built-in Qwen2.5-VL local VLA descriptor.
pub const LOCAL_VLA_QWEN_VL_ID: &str = "local-vla-qwen25-vl-7b";
/// Identifier of the built-in Qwen2.5-VL local VLM descriptor (perception + policy).
pub const LOCAL_VLM_QWEN_VL_ID: &str = "local-vlm-qwen25-vl-7b";
/// Identifier of the built-in local ASR (speech-to-text) descriptor.
pub const LOCAL_ASR_WHISPER_ID: &str = "local-asr-whisper-turbo";
/// Identifier of the built-in UI-TARS local VLA descriptor.
pub const LOCAL_VLA_UI_TARS_ID: &str = "local-vla-ui-tars-7b";
/// Identifier of the built-in Qwen2.5-Coder local LLM descriptor.
pub const LOCAL_CODER_QWEN_CODER_ID: &str = "local-coder-qwen25-14b";

/// What a model can do. A request asks for one of these and routing picks a
/// model whose `capabilities` include it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCapability {
    /// Plain text generation.
    Text,
    /// Image/screenshot understanding.
    Vision,
    /// Direct GUI action prediction (vision-language-action).
    GuiVla,
    /// Speech-to-text transcription.
    SpeechToText,
    /// Tool calling against structured specs.
    ToolUse,
    /// Extended reasoning / planning.
    Reasoning,
}

/// One routable model in the [`ModelRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDescriptor {
    /// Stable identifier used by the router and API.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Compute backend the model runs on.
    pub backend: ComputeBackend,
    /// Capabilities this model satisfies.
    pub capabilities: Vec<ModelCapability>,
    /// Memory footprint in MiB; `0` for hosted cloud models.
    pub memory_mb: u64,
    /// Maximum context window in tokens.
    pub context_window: u64,
    /// Endpoint URL, when the model is reached over HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Reference understood by the runtime (e.g. an MLX hub repo id or a
    /// cloud model name).
    pub model_ref: String,
    /// Identifier of the managed worker hosting this model, when local.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    /// Whether the descriptor is enabled for routing.
    pub enabled: bool,
    /// Whether this descriptor was seeded by the registry rather than added
    /// by the user.
    #[serde(default)]
    pub builtin: bool,
}

impl ModelDescriptor {
    /// Reports whether the descriptor advertises `capability`.
    pub fn has_capability(&self, capability: ModelCapability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// Reports whether the descriptor runs on local hardware.
    pub fn is_local(&self) -> bool {
        self.backend.is_local()
    }
}

/// Errors reported by registry operations.
#[derive(Debug, Error)]
pub enum RegistryError {
    /// Reading or writing the persisted registry file failed.
    #[error("registry I/O error at {path}: {source}")]
    Io {
        /// Path involved in the failed operation.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The persisted registry file could not be parsed.
    #[error("corrupt registry {path}: {message}")]
    Corrupt {
        /// Path of the unreadable registry file.
        path: String,
        /// Parser error message.
        message: String,
    },
    /// A descriptor id or field was rejected by validation.
    #[error("invalid model descriptor: {0}")]
    Invalid(String),
}

/// Result type for registry operations.
pub type Result<T> = std::result::Result<T, RegistryError>;

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegistryFile {
    #[serde(default)]
    models: BTreeMap<String, ModelDescriptor>,
}

/// Thread-safe, optionally file-backed model registry.
///
/// Clones share one table behind an `Arc<RwLock<..>>`, so a change made
/// through any clone is visible to the others. With a `path`, every mutation
/// writes the full table atomically (temp file + rename); without one (see
/// [`ModelRegistry::in_memory`]) the registry is purely in memory.
#[derive(Clone, Debug)]
pub struct ModelRegistry {
    models: Arc<RwLock<BTreeMap<String, ModelDescriptor>>>,
    path: Option<PathBuf>,
}

impl ModelRegistry {
    /// Creates an in-memory registry seeded with built-ins for `backend`.
    pub fn in_memory(backend: ComputeBackend) -> Self {
        let mut models = BTreeMap::new();
        for descriptor in builtin_descriptors(backend) {
            models.insert(descriptor.id.clone(), descriptor);
        }
        Self {
            models: Arc::new(RwLock::new(models)),
            path: None,
        }
    }

    /// Opens (creating if needed) the registry at `<dir>/infra-registry.json`.
    ///
    /// When no file exists yet the registry is seeded with built-ins for
    /// `backend` and the seeded table is written to disk immediately so that a
    /// later removal of a built-in is remembered. When a file exists, its
    /// contents are loaded verbatim (built-ins that were removed stay
    /// removed).
    pub fn open(dir: impl AsRef<Path>, backend: ComputeBackend) -> Result<Self> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir).map_err(|source| RegistryError::Io {
            path: dir.display().to_string(),
            source,
        })?;
        let path = dir.join(REGISTRY_FILE);
        if path.exists() {
            let bytes = std::fs::read(&path).map_err(|source| RegistryError::Io {
                path: path.display().to_string(),
                source,
            })?;
            let parsed: RegistryFile =
                serde_json::from_slice(&bytes).map_err(|error| RegistryError::Corrupt {
                    path: path.display().to_string(),
                    message: error.to_string(),
                })?;
            return Ok(Self {
                models: Arc::new(RwLock::new(parsed.models)),
                path: Some(path),
            });
        }
        let registry = Self {
            models: Arc::new(RwLock::new(
                builtin_descriptors(backend)
                    .into_iter()
                    .map(|descriptor| (descriptor.id.clone(), descriptor))
                    .collect(),
            )),
            path: Some(path),
        };
        registry.persist()?;
        Ok(registry)
    }

    /// Returns every descriptor, ordered by id.
    pub fn list(&self) -> Vec<ModelDescriptor> {
        let models = self.read_models();
        models.values().cloned().collect()
    }

    /// Returns the descriptor with `id`, if present.
    pub fn get(&self, id: &str) -> Option<ModelDescriptor> {
        self.read_models().get(id).cloned()
    }

    /// Inserts or replaces a descriptor and persists the registry.
    pub fn upsert(&self, descriptor: ModelDescriptor) -> Result<ModelDescriptor> {
        if descriptor.id.trim().is_empty() {
            return Err(RegistryError::Invalid("id must not be empty".to_string()));
        }
        let mut models = self.write_models();
        models.insert(descriptor.id.clone(), descriptor.clone());
        self.persist_locked(&models)?;
        Ok(descriptor)
    }

    /// Removes the descriptor with `id`, returning whether it existed.
    pub fn remove(&self, id: &str) -> Result<bool> {
        let mut models = self.write_models();
        let removed = models.remove(id).is_some();
        if removed {
            self.persist_locked(&models)?;
        }
        Ok(removed)
    }

    /// Returns the path of the persisted registry, if file-backed.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Writes the current table atomically to disk.
    fn persist(&self) -> Result<()> {
        let models = self.read_models();
        self.persist_locked(&models)
    }

    fn persist_locked(&self, models: &BTreeMap<String, ModelDescriptor>) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = RegistryFile {
            models: models.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|error| RegistryError::Corrupt {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".{REGISTRY_FILE}.{}.tmp", Uuid::now_v7()));
        std::fs::write(&tmp, &bytes).map_err(|source| RegistryError::Io {
            path: tmp.display().to_string(),
            source,
        })?;
        std::fs::rename(&tmp, path).map_err(|source| RegistryError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Ok(())
    }

    fn read_models(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, ModelDescriptor>> {
        self.models.read().expect("model registry lock poisoned")
    }

    fn write_models(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<String, ModelDescriptor>> {
        self.models.write().expect("model registry lock poisoned")
    }
}

fn local_vla_backend(backend: ComputeBackend) -> ComputeBackend {
    match backend {
        ComputeBackend::Metal | ComputeBackend::Cuda => backend,
        _ => ComputeBackend::Cpu,
    }
}

/// Built-in descriptors seeded into an empty registry.
///
/// Local descriptors pick `Metal` on Apple Silicon, `Cuda` when present, and
/// `Cpu` otherwise, so the registry always contains a candidate matching the
/// host's primary local backend.
pub fn builtin_descriptors(backend: ComputeBackend) -> Vec<ModelDescriptor> {
    let local_backend = local_vla_backend(backend);
    vec![
        ModelDescriptor {
            id: CLOUD_PRIMARY_ID.to_string(),
            name: "Cloud Primary".to_string(),
            backend: ComputeBackend::CloudApi,
            capabilities: vec![
                ModelCapability::Text,
                ModelCapability::Vision,
                ModelCapability::ToolUse,
                ModelCapability::Reasoning,
            ],
            memory_mb: 0,
            context_window: 1_000_000,
            endpoint: None,
            model_ref: "cloud-primary".to_string(),
            worker_id: None,
            enabled: true,
            builtin: true,
        },
        // Recommended Vision model: the managed `local-vlm` worker speaks the
        // OpenAI vision chat protocol for the ComputerUseSession loop. It is
        // seeded directly after `cloud-primary` so it wins Vision routing.
        ModelDescriptor {
            id: LOCAL_VLM_QWEN_VL_ID.to_string(),
            name: "Qwen2.5-VL 7B (local VLM)".to_string(),
            backend: local_backend,
            capabilities: vec![ModelCapability::Vision],
            memory_mb: 5_200,
            context_window: 32_768,
            endpoint: None,
            model_ref: "mlx-community/Qwen2.5-VL-7B-Instruct-4bit".to_string(),
            worker_id: Some("local-vlm".to_string()),
            enabled: true,
            builtin: true,
        },
        // Local-first speech-to-text: the managed `local-asr` worker speaks the
        // OpenAI /v1/audio/transcriptions contract for zh + en code-switching
        // voice input.
        ModelDescriptor {
            id: LOCAL_ASR_WHISPER_ID.to_string(),
            name: "Whisper large-v3-turbo (local ASR)".to_string(),
            backend: local_backend,
            capabilities: vec![ModelCapability::SpeechToText],
            memory_mb: 1_200,
            context_window: 0,
            endpoint: None,
            model_ref: "mlx-community/whisper-large-v3-turbo".to_string(),
            worker_id: Some("local-asr".to_string()),
            enabled: true,
            builtin: true,
        },
        ModelDescriptor {
            id: LOCAL_VLA_DEXTER_ID.to_string(),
            name: "Dexter-1 0.8B (VLA)".to_string(),
            backend: local_backend,
            capabilities: vec![ModelCapability::Vision, ModelCapability::GuiVla],
            memory_mb: 4_800,
            context_window: 32_768,
            endpoint: None,
            model_ref: "SteelmanLabs/Dexter-1-0.8B".to_string(),
            worker_id: Some("local-vla".to_string()),
            enabled: true,
            builtin: true,
        },
        ModelDescriptor {
            id: LOCAL_VLA_QWEN_VL_ID.to_string(),
            name: "Qwen2.5-VL 7B (local VLA)".to_string(),
            backend: local_backend,
            capabilities: vec![ModelCapability::Vision, ModelCapability::GuiVla],
            memory_mb: 5_600,
            context_window: 32_768,
            endpoint: None,
            model_ref: "mlx-community/Qwen2.5-VL-7B-Instruct-4bit".to_string(),
            worker_id: Some("local-vla".to_string()),
            enabled: true,
            builtin: true,
        },
        ModelDescriptor {
            id: LOCAL_VLA_UI_TARS_ID.to_string(),
            name: "UI-TARS 1.5 7B (local VLA)".to_string(),
            backend: local_backend,
            capabilities: vec![ModelCapability::Vision, ModelCapability::GuiVla],
            memory_mb: 5_800,
            context_window: 16_384,
            endpoint: None,
            model_ref: "mlx-community/UI-TARS-1.5-7B-4bit".to_string(),
            worker_id: Some("local-vla".to_string()),
            enabled: true,
            builtin: true,
        },
        ModelDescriptor {
            id: LOCAL_CODER_QWEN_CODER_ID.to_string(),
            name: "Qwen2.5-Coder 14B (local LLM)".to_string(),
            backend: local_backend,
            capabilities: vec![ModelCapability::Text, ModelCapability::ToolUse],
            memory_mb: 9_200,
            context_window: 32_768,
            endpoint: None,
            model_ref: "mlx-community/Qwen2.5-Coder-14B-Instruct-4bit".to_string(),
            worker_id: Some("local-llm".to_string()),
            enabled: true,
            builtin: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_registry_is_seeded_with_builtins() {
        let registry = ModelRegistry::in_memory(ComputeBackend::Metal);
        let models = registry.list();
        assert_eq!(models.len(), 7);
        let cloud = registry.get(CLOUD_PRIMARY_ID).unwrap();
        assert_eq!(cloud.backend, ComputeBackend::CloudApi);
        assert_eq!(cloud.context_window, 1_000_000);
        assert!(cloud.has_capability(ModelCapability::Reasoning));

        let vlm = registry.get(LOCAL_VLM_QWEN_VL_ID).unwrap();
        assert_eq!(vlm.name, "Qwen2.5-VL 7B (local VLM)");
        assert_eq!(vlm.backend, ComputeBackend::Metal);
        assert_eq!(vlm.memory_mb, 5_200);
        assert!(vlm.has_capability(ModelCapability::Vision));
        assert!(!vlm.has_capability(ModelCapability::GuiVla));
        assert_eq!(vlm.worker_id.as_deref(), Some("local-vlm"));
        assert_eq!(vlm.model_ref, "mlx-community/Qwen2.5-VL-7B-Instruct-4bit");

        let dexter = registry.get(LOCAL_VLA_DEXTER_ID).unwrap();
        assert_eq!(dexter.name, "Dexter-1 0.8B (VLA)");
        assert_eq!(dexter.backend, ComputeBackend::Metal);
        assert_eq!(dexter.memory_mb, 4_800);
        assert!(dexter.has_capability(ModelCapability::GuiVla));
        assert_eq!(dexter.worker_id.as_deref(), Some("local-vla"));
        assert_eq!(dexter.model_ref, "SteelmanLabs/Dexter-1-0.8B");
        // Dexter-1 is the primary built-in VLA ahead of Qwen2.5-VL.
        let first_vla = models
            .iter()
            .find(|model| model.has_capability(ModelCapability::GuiVla))
            .unwrap();
        assert_eq!(first_vla.id, LOCAL_VLA_DEXTER_ID);

        let vla = registry.get(LOCAL_VLA_QWEN_VL_ID).unwrap();
        assert_eq!(vla.backend, ComputeBackend::Metal);
        assert_eq!(vla.memory_mb, 5_600);
        assert!(vla.has_capability(ModelCapability::GuiVla));
        assert_eq!(vla.worker_id.as_deref(), Some("local-vla"));
        assert_eq!(vla.model_ref, "mlx-community/Qwen2.5-VL-7B-Instruct-4bit");

        let ui_tars = registry.get(LOCAL_VLA_UI_TARS_ID).unwrap();
        assert_eq!(ui_tars.model_ref, "mlx-community/UI-TARS-1.5-7B-4bit");

        let coder = registry.get(LOCAL_CODER_QWEN_CODER_ID).unwrap();
        assert_eq!(coder.memory_mb, 9_200);
        assert!(coder.has_capability(ModelCapability::ToolUse));

        let asr = registry.get(LOCAL_ASR_WHISPER_ID).unwrap();
        assert_eq!(asr.name, "Whisper large-v3-turbo (local ASR)");
        assert_eq!(asr.backend, ComputeBackend::Metal);
        assert_eq!(asr.memory_mb, 1_200);
        assert!(asr.has_capability(ModelCapability::SpeechToText));
        assert_eq!(asr.worker_id.as_deref(), Some("local-asr"));
    }

    #[test]
    fn builtin_local_backend_tracks_host_backend() {
        for (host, expected) in [
            (ComputeBackend::Metal, ComputeBackend::Metal),
            (ComputeBackend::Cuda, ComputeBackend::Cuda),
            (ComputeBackend::Cpu, ComputeBackend::Cpu),
            (ComputeBackend::CloudApi, ComputeBackend::Cpu),
        ] {
            let registry = ModelRegistry::in_memory(host);
            let vla = registry.get(LOCAL_VLA_QWEN_VL_ID).unwrap();
            assert_eq!(vla.backend, expected, "host backend {host:?}");
            let dexter = registry.get(LOCAL_VLA_DEXTER_ID).unwrap();
            assert_eq!(dexter.backend, expected, "host backend {host:?}");
            let vlm = registry.get(LOCAL_VLM_QWEN_VL_ID).unwrap();
            assert_eq!(vlm.backend, expected, "host backend {host:?}");
            let asr = registry.get(LOCAL_ASR_WHISPER_ID).unwrap();
            assert_eq!(asr.backend, expected, "host backend {host:?}");
        }
    }

    #[test]
    fn upsert_and_get_roundtrip_custom_descriptor() {
        let registry = ModelRegistry::in_memory(ComputeBackend::Cpu);
        let custom = ModelDescriptor {
            id: "remote-coder".to_string(),
            name: "Remote Coder".to_string(),
            backend: ComputeBackend::RemoteNode,
            capabilities: vec![ModelCapability::Text, ModelCapability::ToolUse],
            memory_mb: 0,
            context_window: 128_000,
            endpoint: Some("http://10.0.0.5:8000".to_string()),
            model_ref: "coder-32b".to_string(),
            worker_id: None,
            enabled: true,
            builtin: false,
        };
        registry.upsert(custom.clone()).unwrap();
        assert_eq!(registry.get("remote-coder"), Some(custom));
        assert_eq!(registry.list().len(), 8);
    }

    #[test]
    fn upsert_rejects_empty_id() {
        let registry = ModelRegistry::in_memory(ComputeBackend::Cpu);
        let bad = ModelDescriptor {
            id: "  ".to_string(),
            name: "Bad".to_string(),
            backend: ComputeBackend::Cpu,
            capabilities: vec![],
            memory_mb: 0,
            context_window: 0,
            endpoint: None,
            model_ref: "bad".to_string(),
            worker_id: None,
            enabled: true,
            builtin: false,
        };
        assert!(matches!(
            registry.upsert(bad),
            Err(RegistryError::Invalid(_))
        ));
    }

    #[test]
    fn remove_reports_whether_entry_existed() {
        let registry = ModelRegistry::in_memory(ComputeBackend::Metal);
        assert!(registry.remove(LOCAL_VLA_UI_TARS_ID).unwrap());
        assert!(!registry.remove(LOCAL_VLA_UI_TARS_ID).unwrap());
        assert!(registry.get(LOCAL_VLA_UI_TARS_ID).is_none());
        assert_eq!(registry.list().len(), 6);
    }

    #[test]
    fn open_persists_builtins_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ModelRegistry::open(dir.path(), ComputeBackend::Metal).unwrap();
        assert!(registry.path().unwrap().ends_with(REGISTRY_FILE));
        registry.remove(LOCAL_VLA_UI_TARS_ID).unwrap();

        let custom = ModelDescriptor {
            id: "my-local".to_string(),
            name: "My Local".to_string(),
            backend: ComputeBackend::Metal,
            capabilities: vec![ModelCapability::Text],
            memory_mb: 4_000,
            context_window: 8_192,
            endpoint: Some("http://127.0.0.1:9000".to_string()),
            model_ref: "my-model".to_string(),
            worker_id: Some("local-llm".to_string()),
            enabled: true,
            builtin: false,
        };
        registry.upsert(custom.clone()).unwrap();

        let reopened = ModelRegistry::open(dir.path(), ComputeBackend::Cpu).unwrap();
        assert_eq!(reopened.get("my-local"), Some(custom));
        assert!(
            reopened.get(LOCAL_VLA_UI_TARS_ID).is_none(),
            "a removed builtin must not silently reappear"
        );
        assert!(reopened.get(CLOUD_PRIMARY_ID).is_some());
    }

    #[test]
    fn open_reports_corrupt_registry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(REGISTRY_FILE), b"{not json").unwrap();
        let error = ModelRegistry::open(dir.path(), ComputeBackend::Cpu).unwrap_err();
        assert!(matches!(error, RegistryError::Corrupt { .. }));
    }

    #[test]
    fn capability_serializes_snake_case() {
        let json = serde_json::to_value(ModelCapability::GuiVla).unwrap();
        assert_eq!(json, serde_json::json!("gui_vla"));
        let parsed: ModelCapability =
            serde_json::from_value(serde_json::json!("tool_use")).unwrap();
        assert_eq!(parsed, ModelCapability::ToolUse);
    }

    #[test]
    fn descriptor_roundtrips_through_json() {
        let registry = ModelRegistry::in_memory(ComputeBackend::Cuda);
        for descriptor in registry.list() {
            let json = serde_json::to_string(&descriptor).unwrap();
            let back: ModelDescriptor = serde_json::from_str(&json).unwrap();
            assert_eq!(back, descriptor);
        }
    }
}
