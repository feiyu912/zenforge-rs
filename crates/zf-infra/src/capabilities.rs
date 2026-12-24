//! Backend capability descriptors for local and remote inference engines.
//!
//! [`BackendCapabilities`] is a small, `serde`-friendly description of what a
//! given inference backend can do — whether it keeps a prefix KV cache across
//! requests, batches sessions continuously, constrains output with a
//! grammar/schema, and how much memory a shared model copy or a single
//! session's KV cache costs. The runtime uses it to pick the right worker for
//! a workload and to schedule multiple agent sessions over one resident model
//! instead of duplicating weights per agent.
//!
//! Presets ([`BackendCapabilities::mlx_lm`], [`BackendCapabilities::vllm`],
//! [`BackendCapabilities::sglang`], [`BackendCapabilities::llama_cpp`],
//! [`BackendCapabilities::cloud_api`]) encode the well-known profiles; any
//! field can still be overridden by constructing or mutating the struct.

use serde::{Deserialize, Serialize};

/// What an inference backend can do.
///
/// Defaults are conservative (`supports_* = false`, no shared weights, zero
/// slots): a backend must opt into prefix caching, continuous batching or
/// shared weights explicitly rather than having them assumed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendCapabilities {
    /// Short backend identifier, e.g. `"mlx-lm"`, `"vllm"`, `"sglang"`,
    /// `"llama.cpp"` or `"cloud"`.
    pub engine: String,
    /// Whether the engine keeps a reusable KV prefix cache so a warm prompt
    /// prefix (system prompt, tools, shared context) skips recomputation.
    pub supports_prefix_cache: bool,
    /// Whether the engine can batch multiple concurrent sessions in one model
    /// instance (continuous / iteration-level batching).
    pub supports_continuous_batching: bool,
    /// Whether the engine can constrain generation to a JSON schema or tool
    /// grammar (structured outputs).
    pub supports_structured_output: bool,
    /// Whether multiple concurrent sessions share a single resident copy of
    /// the model weights instead of each pulling its own copy.
    pub shared_weights: bool,
    /// Maximum number of KV-cache slots (simultaneous sessions) the engine
    /// can hold for the loaded model. `0` means unbounded / not applicable.
    pub max_kv_slots: u32,
    /// Memory cost of one session's KV cache in MiB.
    pub kv_per_session_mb: u64,
}

impl Default for BackendCapabilities {
    fn default() -> Self {
        Self {
            engine: "unknown".to_string(),
            supports_prefix_cache: false,
            supports_continuous_batching: false,
            supports_structured_output: false,
            shared_weights: false,
            max_kv_slots: 0,
            kv_per_session_mb: 0,
        }
    }
}

impl BackendCapabilities {
    /// Preset for Apple Silicon `mlx-lm` local inference.
    ///
    /// MLX keeps a prompt/prefix cache and can hold one or more KV-cache slots
    /// in unified memory; it does not do server-style continuous batching.
    pub fn mlx_lm() -> Self {
        Self {
            engine: "mlx-lm".to_string(),
            supports_prefix_cache: true,
            supports_continuous_batching: false,
            supports_structured_output: true,
            shared_weights: true,
            max_kv_slots: 8,
            kv_per_session_mb: 512,
        }
    }

    /// Preset for `vLLM` inference: paged prefix cache, continuous batching
    /// and guided/structured decoding over shared weights.
    pub fn vllm() -> Self {
        Self {
            engine: "vllm".to_string(),
            supports_prefix_cache: true,
            supports_continuous_batching: true,
            supports_structured_output: true,
            shared_weights: true,
            max_kv_slots: 64,
            kv_per_session_mb: 384,
        }
    }

    /// Preset for `SGLang` inference: RadixAttention prefix cache,
    /// continuous batching and structured outputs over shared weights.
    pub fn sglang() -> Self {
        Self {
            engine: "sglang".to_string(),
            supports_prefix_cache: true,
            supports_continuous_batching: true,
            supports_structured_output: true,
            shared_weights: true,
            max_kv_slots: 64,
            kv_per_session_mb: 384,
        }
    }

    /// Preset for `llama.cpp` / `llama-server`: prefix reuse and grammar-based
    /// structured output, single-session focused.
    pub fn llama_cpp() -> Self {
        Self {
            engine: "llama.cpp".to_string(),
            supports_prefix_cache: true,
            supports_continuous_batching: false,
            supports_structured_output: true,
            shared_weights: true,
            max_kv_slots: 4,
            kv_per_session_mb: 512,
        }
    }

    /// Preset for a hosted cloud API: stateless from the local scheduler's
    /// point of view, no local weights or KV memory to account for.
    pub fn cloud_api() -> Self {
        Self {
            engine: "cloud".to_string(),
            supports_prefix_cache: true,
            supports_continuous_batching: true,
            supports_structured_output: true,
            shared_weights: false,
            max_kv_slots: 0,
            kv_per_session_mb: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_conservative() {
        let caps = BackendCapabilities::default();
        assert_eq!(caps.engine, "unknown");
        assert!(!caps.supports_prefix_cache);
        assert!(!caps.supports_continuous_batching);
        assert!(!caps.supports_structured_output);
        assert!(!caps.shared_weights);
        assert_eq!(caps.max_kv_slots, 0);
        assert_eq!(caps.kv_per_session_mb, 0);
    }

    #[test]
    fn presets_carry_expected_engines_and_flags() {
        let mlx = BackendCapabilities::mlx_lm();
        assert_eq!(mlx.engine, "mlx-lm");
        assert!(mlx.supports_prefix_cache);
        assert!(mlx.shared_weights);

        let vllm = BackendCapabilities::vllm();
        assert_eq!(vllm.engine, "vllm");
        assert!(vllm.supports_continuous_batching);

        let sglang = BackendCapabilities::sglang();
        assert_eq!(sglang.engine, "sglang");
        assert!(sglang.supports_prefix_cache);

        let llama = BackendCapabilities::llama_cpp();
        assert_eq!(llama.engine, "llama.cpp");
        assert!(llama.supports_structured_output);

        let cloud = BackendCapabilities::cloud_api();
        assert_eq!(cloud.engine, "cloud");
        assert!(!cloud.shared_weights);
        assert_eq!(cloud.kv_per_session_mb, 0);
    }

    #[test]
    fn roundtrips_through_json() {
        for caps in [
            BackendCapabilities::mlx_lm(),
            BackendCapabilities::vllm(),
            BackendCapabilities::sglang(),
            BackendCapabilities::llama_cpp(),
            BackendCapabilities::cloud_api(),
        ] {
            let json = serde_json::to_string(&caps).unwrap();
            let back: BackendCapabilities = serde_json::from_str(&json).unwrap();
            assert_eq!(back, caps);
        }
    }
}
