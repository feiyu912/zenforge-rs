//! Layered prompt assembly and prompt-cache policy hints.
//!
//! A prompt is assembled from independently named [`LayeredSection`]s, each
//! tagged with a [`CacheTier`]. `StaticPrefix` sections form the cacheable
//! head of the prompt and are hashed into a deterministic
//! [`LayeredPrompt::prefix_hash`]; `DynamicTail` sections carry per-turn
//! context that may change without invalidating that prefix.
//!
//! A pluggable [`PromptCachePolicy`] turns the assembled prompt into
//! [`CacheHints`] a model provider can act on: an Anthropic-style ephemeral
//! `cache_control` breakpoint, an OpenAI- or local-KV-style prefix key, or
//! nothing at all.

use std::fmt;

/// Where a section sits relative to the cache breakpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheTier {
    /// Part of the cacheable prefix; byte-stable across turns.
    StaticPrefix,
    /// Per-turn context; changing it never invalidates the prefix hash.
    DynamicTail,
}

/// One named section of a layered prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayeredSection {
    pub name: String,
    pub order: i32,
    pub tier: CacheTier,
    pub content: String,
}

impl LayeredSection {
    pub fn new(
        name: impl Into<String>,
        order: i32,
        tier: CacheTier,
        content: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            order,
            tier,
            content: content.into(),
        }
    }

    pub fn static_prefix(name: impl Into<String>, order: i32, content: impl Into<String>) -> Self {
        Self::new(name, order, CacheTier::StaticPrefix, content)
    }

    pub fn dynamic_tail(name: impl Into<String>, order: i32, content: impl Into<String>) -> Self {
        Self::new(name, order, CacheTier::DynamicTail, content)
    }
}

/// An assembled two-tier prompt with a stable prefix hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayeredPrompt {
    pub static_prefix: String,
    pub dynamic_tail: String,
    pub prefix_hash: String,
}

impl LayeredPrompt {
    /// Assembles sections into a cacheable prefix and a dynamic tail.
    ///
    /// Non-empty trimmed bodies are joined with `"\n\n"`; sections within each
    /// tier are ordered deterministically by `(order, name)`, so input order
    /// never affects the result. `prefix_hash` is a 64-bit FNV-1a digest of
    /// the static prefix rendered as 16 lowercase hex digits.
    pub fn assemble(sections: &[LayeredSection]) -> Self {
        let mut static_sections: Vec<&LayeredSection> = sections
            .iter()
            .filter(|section| section.tier == CacheTier::StaticPrefix)
            .collect();
        let mut dynamic_sections: Vec<&LayeredSection> = sections
            .iter()
            .filter(|section| section.tier == CacheTier::DynamicTail)
            .collect();

        static_sections.sort_by_key(|section| (section.order, section.name.as_str()));
        dynamic_sections.sort_by_key(|section| (section.order, section.name.as_str()));

        let static_prefix = join_bodies(static_sections);
        let dynamic_tail = join_bodies(dynamic_sections);
        let prefix_hash = fnv1a64_hex(static_prefix.as_bytes());

        Self {
            static_prefix,
            dynamic_tail,
            prefix_hash,
        }
    }

    /// Joins the static prefix and dynamic tail cleanly with `"\n\n"`.
    pub fn combined(&self) -> String {
        match (self.static_prefix.is_empty(), self.dynamic_tail.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.static_prefix.clone(),
            (true, false) => self.dynamic_tail.clone(),
            (false, false) => format!("{}\n\n{}", self.static_prefix, self.dynamic_tail),
        }
    }

    /// Byte length of the cacheable static prefix.
    pub fn static_prefix_bytes(&self) -> usize {
        self.static_prefix.len()
    }
}

fn join_bodies(sections: Vec<&LayeredSection>) -> String {
    let bodies: Vec<&str> = sections
        .into_iter()
        .map(|section| section.content.trim())
        .filter(|body| !body.is_empty())
        .collect();
    bodies.join("\n\n")
}

/// 64-bit FNV-1a, hex-encoded as 16 lowercase digits.
fn fnv1a64_hex(bytes: &[u8]) -> String {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:016x}")
}

/// Provider-facing cache hints derived from an assembled prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheHints {
    pub enable_ephemeral_breakpoint: bool,
    pub prefix_hash: String,
    pub prefix_bytes: usize,
    pub prompt_cache_key: Option<String>,
}

/// Turns an assembled prompt into provider-specific cache hints.
pub trait PromptCachePolicy: Send + Sync {
    /// Stable policy name, e.g. `"anthropic_ephemeral"`.
    fn name(&self) -> &'static str;

    /// Computes the cache hints for `prompt`.
    fn hints(&self, prompt: &LayeredPrompt) -> CacheHints;
}

/// Anthropic prompt caching: an ephemeral `cache_control` breakpoint on the
/// static prefix.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnthropicEphemeralPolicy;

impl PromptCachePolicy for AnthropicEphemeralPolicy {
    fn name(&self) -> &'static str {
        "anthropic_ephemeral"
    }

    fn hints(&self, prompt: &LayeredPrompt) -> CacheHints {
        CacheHints {
            enable_ephemeral_breakpoint: true,
            prefix_hash: prompt.prefix_hash.clone(),
            prefix_bytes: prompt.static_prefix_bytes(),
            prompt_cache_key: None,
        }
    }
}

/// OpenAI prompt caching: automatic prefix caching keyed by the prefix hash.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiPrefixPolicy;

impl PromptCachePolicy for OpenAiPrefixPolicy {
    fn name(&self) -> &'static str {
        "openai_prefix"
    }

    fn hints(&self, prompt: &LayeredPrompt) -> CacheHints {
        CacheHints {
            enable_ephemeral_breakpoint: false,
            prefix_hash: prompt.prefix_hash.clone(),
            prefix_bytes: prompt.static_prefix_bytes(),
            prompt_cache_key: Some(format!("{}:{}", self.name(), prompt.prefix_hash)),
        }
    }
}

/// Local KV prefix caching: reuse the on-disk KV cache for the prefix hash.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalKvPrefixPolicy;

impl PromptCachePolicy for LocalKvPrefixPolicy {
    fn name(&self) -> &'static str {
        "local_kv_prefix"
    }

    fn hints(&self, prompt: &LayeredPrompt) -> CacheHints {
        CacheHints {
            enable_ephemeral_breakpoint: false,
            prefix_hash: prompt.prefix_hash.clone(),
            prefix_bytes: prompt.static_prefix_bytes(),
            prompt_cache_key: Some(format!("{}:{}", self.name(), prompt.prefix_hash)),
        }
    }
}

/// No prompt caching; hints carry only the prefix identity.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCachePolicy;

impl PromptCachePolicy for NoCachePolicy {
    fn name(&self) -> &'static str {
        "none"
    }

    fn hints(&self, prompt: &LayeredPrompt) -> CacheHints {
        CacheHints {
            enable_ephemeral_breakpoint: false,
            prefix_hash: prompt.prefix_hash.clone(),
            prefix_bytes: prompt.static_prefix_bytes(),
            prompt_cache_key: None,
        }
    }
}

/// A provider-selected policy, or a caller-supplied custom implementation.
#[derive(Clone)]
pub enum CachePolicy {
    AnthropicEphemeral(AnthropicEphemeralPolicy),
    OpenAiPrefix(OpenAiPrefixPolicy),
    LocalKvPrefix(LocalKvPrefixPolicy),
    NoCache(NoCachePolicy),
    Custom(std::sync::Arc<dyn PromptCachePolicy>),
}

impl fmt::Debug for CachePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AnthropicEphemeral(policy) => {
                f.debug_tuple("AnthropicEphemeral").field(policy).finish()
            }
            Self::OpenAiPrefix(policy) => f.debug_tuple("OpenAiPrefix").field(policy).finish(),
            Self::LocalKvPrefix(policy) => f.debug_tuple("LocalKvPrefix").field(policy).finish(),
            Self::NoCache(policy) => f.debug_tuple("NoCache").field(policy).finish(),
            Self::Custom(policy) => f.debug_tuple("Custom").field(&policy.name()).finish(),
        }
    }
}

impl CachePolicy {
    pub fn anthropic_ephemeral() -> Self {
        Self::AnthropicEphemeral(AnthropicEphemeralPolicy)
    }

    pub fn openai_prefix() -> Self {
        Self::OpenAiPrefix(OpenAiPrefixPolicy)
    }

    pub fn local_kv_prefix() -> Self {
        Self::LocalKvPrefix(LocalKvPrefixPolicy)
    }

    pub fn no_cache() -> Self {
        Self::NoCache(NoCachePolicy)
    }

    pub fn custom(policy: impl PromptCachePolicy + 'static) -> Self {
        Self::Custom(std::sync::Arc::new(policy))
    }
}

impl PromptCachePolicy for CachePolicy {
    fn name(&self) -> &'static str {
        match self {
            Self::AnthropicEphemeral(policy) => policy.name(),
            Self::OpenAiPrefix(policy) => policy.name(),
            Self::LocalKvPrefix(policy) => policy.name(),
            Self::NoCache(policy) => policy.name(),
            Self::Custom(policy) => policy.name(),
        }
    }

    fn hints(&self, prompt: &LayeredPrompt) -> CacheHints {
        match self {
            Self::AnthropicEphemeral(policy) => policy.hints(prompt),
            Self::OpenAiPrefix(policy) => policy.hints(prompt),
            Self::LocalKvPrefix(policy) => policy.hints(prompt),
            Self::NoCache(policy) => policy.hints(prompt),
            Self::Custom(policy) => policy.hints(prompt),
        }
    }
}

impl fmt::Display for CachePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Prompt-cache effectiveness for a run: how many input tokens were served
/// from cache versus sent uncached.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheMetrics {
    pub input_tokens: u64,
    pub cached_tokens: u64,
}

impl CacheMetrics {
    pub const fn new(input_tokens: u64, cached_tokens: u64) -> Self {
        Self {
            input_tokens,
            cached_tokens,
        }
    }

    /// Ratio of cached to total input tokens, clamped to `0.0..=1.0`; `0.0`
    /// when no input tokens were reported.
    pub fn hit_rate(&self) -> f64 {
        if self.input_tokens == 0 {
            return 0.0;
        }
        (self.cached_tokens as f64 / self.input_tokens as f64).clamp(0.0, 1.0)
    }

    /// Input tokens that were not served from cache, saturating at zero.
    pub fn uncached_input_tokens(&self) -> u64 {
        self.input_tokens.saturating_sub(self.cached_tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_sections() -> Vec<LayeredSection> {
        vec![
            LayeredSection::static_prefix("identity", -1000, "You are ZenForge."),
            LayeredSection::static_prefix("tools", 1000, "Tool guidance."),
            LayeredSection::dynamic_tail("runtime", 0, "cwd=/tmp"),
            LayeredSection::dynamic_tail("memory", -5, "remembered fact"),
        ]
    }

    #[test]
    fn prefix_hash_is_deterministic_across_reordered_inputs() {
        let forward = LayeredPrompt::assemble(&sample_sections());
        let mut reversed = sample_sections();
        reversed.reverse();
        let backward = LayeredPrompt::assemble(&reversed);

        assert_eq!(forward.prefix_hash, backward.prefix_hash);
        assert_eq!(forward.static_prefix, backward.static_prefix);
        assert_eq!(forward.dynamic_tail, backward.dynamic_tail);
        assert_eq!(forward.prefix_hash.len(), 16);
    }

    #[test]
    fn static_prefix_is_ordered_by_order_then_name() {
        let prompt = LayeredPrompt::assemble(&[
            LayeredSection::static_prefix("b", 5, "second"),
            LayeredSection::static_prefix("a", 5, "first"),
            LayeredSection::static_prefix("early", 0, "zero"),
        ]);
        assert_eq!(prompt.static_prefix, "zero\n\nfirst\n\nsecond");
    }

    #[test]
    fn empty_and_whitespace_bodies_are_dropped() {
        let prompt = LayeredPrompt::assemble(&[
            LayeredSection::static_prefix("a", 0, "  "),
            LayeredSection::static_prefix("b", 1, " real "),
            LayeredSection::dynamic_tail("c", 0, ""),
        ]);
        assert_eq!(prompt.static_prefix, "real");
        assert_eq!(prompt.dynamic_tail, "");
    }

    #[test]
    fn dynamic_tail_changes_leave_prefix_hash_and_bytes_stable() {
        let base = LayeredPrompt::assemble(&sample_sections());
        let mut changed = sample_sections();
        for section in &mut changed {
            if section.tier == CacheTier::DynamicTail {
                section.content.push_str(" changed!");
            }
        }
        let mutated = LayeredPrompt::assemble(&changed);

        assert_eq!(base.prefix_hash, mutated.prefix_hash);
        assert_eq!(base.static_prefix_bytes(), mutated.static_prefix_bytes());
        assert_ne!(base.dynamic_tail, mutated.dynamic_tail);
        assert_ne!(base.combined(), mutated.combined());
    }

    #[test]
    fn static_prefix_changes_change_the_hash() {
        let base = LayeredPrompt::assemble(&sample_sections());
        let changed = LayeredPrompt::assemble(&[LayeredSection::static_prefix(
            "identity",
            -1000,
            "You are someone else.",
        )]);
        assert_ne!(base.prefix_hash, changed.prefix_hash);
    }

    #[test]
    fn combined_joins_prefix_and_tail_cleanly() {
        let both = LayeredPrompt::assemble(&sample_sections());
        assert_eq!(
            both.combined(),
            "You are ZenForge.\n\nTool guidance.\n\nremembered fact\n\ncwd=/tmp"
        );

        let only_static =
            LayeredPrompt::assemble(&[LayeredSection::static_prefix("only", 0, "static")]);
        assert_eq!(only_static.combined(), "static");

        let only_dynamic =
            LayeredPrompt::assemble(&[LayeredSection::dynamic_tail("only", 0, "dynamic")]);
        assert_eq!(only_dynamic.combined(), "dynamic");

        let empty = LayeredPrompt::assemble(&[]);
        assert_eq!(empty.combined(), "");
        assert_eq!(empty.prefix_hash, fnv1a64_hex(b""));
    }

    #[test]
    fn fnv1a_matches_a_known_vector() {
        // Canonical FNV-1a 64-bit test vector for "foobar".
        assert_eq!(fnv1a64_hex(b"foobar"), "85944171f73967e8");
    }

    #[test]
    fn anthropic_ephemeral_policy_enables_breakpoint() {
        let prompt = LayeredPrompt::assemble(&sample_sections());
        let policy = AnthropicEphemeralPolicy;
        let hints = policy.hints(&prompt);

        assert_eq!(policy.name(), "anthropic_ephemeral");
        assert!(hints.enable_ephemeral_breakpoint);
        assert_eq!(hints.prefix_hash, prompt.prefix_hash);
        assert_eq!(hints.prefix_bytes, prompt.static_prefix_bytes());
        assert_eq!(hints.prompt_cache_key, None);
    }

    #[test]
    fn openai_prefix_policy_sets_prefix_key_without_breakpoint() {
        let prompt = LayeredPrompt::assemble(&sample_sections());
        let policy = OpenAiPrefixPolicy;
        let hints = policy.hints(&prompt);

        assert_eq!(policy.name(), "openai_prefix");
        assert!(!hints.enable_ephemeral_breakpoint);
        assert_eq!(hints.prefix_hash, prompt.prefix_hash);
        assert_eq!(hints.prefix_bytes, prompt.static_prefix_bytes());
        assert_eq!(
            hints.prompt_cache_key.as_deref(),
            Some(format!("openai_prefix:{}", prompt.prefix_hash).as_str())
        );
    }

    #[test]
    fn local_kv_prefix_policy_sets_prefix_key_without_breakpoint() {
        let prompt = LayeredPrompt::assemble(&sample_sections());
        let policy = LocalKvPrefixPolicy;
        let hints = policy.hints(&prompt);

        assert_eq!(policy.name(), "local_kv_prefix");
        assert!(!hints.enable_ephemeral_breakpoint);
        assert_eq!(hints.prefix_hash, prompt.prefix_hash);
        assert_eq!(
            hints.prompt_cache_key.as_deref(),
            Some(format!("local_kv_prefix:{}", prompt.prefix_hash).as_str())
        );
    }

    #[test]
    fn no_cache_policy_emits_no_breakpoint_and_no_key() {
        let prompt = LayeredPrompt::assemble(&sample_sections());
        let policy = NoCachePolicy;
        let hints = policy.hints(&prompt);

        assert_eq!(policy.name(), "none");
        assert!(!hints.enable_ephemeral_breakpoint);
        assert_eq!(hints.prefix_hash, prompt.prefix_hash);
        assert_eq!(hints.prefix_bytes, prompt.static_prefix_bytes());
        assert_eq!(hints.prompt_cache_key, None);
    }

    #[test]
    fn cache_policy_enum_dispatches_to_built_in_policies() {
        let prompt = LayeredPrompt::assemble(&sample_sections());
        assert_eq!(
            CachePolicy::anthropic_ephemeral().name(),
            "anthropic_ephemeral"
        );
        assert!(
            CachePolicy::anthropic_ephemeral()
                .hints(&prompt)
                .enable_ephemeral_breakpoint
        );
        assert_eq!(CachePolicy::openai_prefix().name(), "openai_prefix");
        assert_eq!(CachePolicy::local_kv_prefix().name(), "local_kv_prefix");
        assert_eq!(CachePolicy::no_cache().name(), "none");
        assert_eq!(CachePolicy::no_cache().to_string(), "none");
    }

    #[test]
    fn cache_policy_supports_custom_implementations() {
        struct Custom;
        impl PromptCachePolicy for Custom {
            fn name(&self) -> &'static str {
                "custom"
            }

            fn hints(&self, prompt: &LayeredPrompt) -> CacheHints {
                CacheHints {
                    enable_ephemeral_breakpoint: false,
                    prefix_hash: prompt.prefix_hash.clone(),
                    prefix_bytes: prompt.static_prefix_bytes(),
                    prompt_cache_key: Some("custom-key".into()),
                }
            }
        }

        let prompt = LayeredPrompt::assemble(&sample_sections());
        let policy = CachePolicy::custom(Custom);
        assert_eq!(policy.name(), "custom");
        assert_eq!(
            policy.hints(&prompt).prompt_cache_key.as_deref(),
            Some("custom-key")
        );
    }

    #[test]
    fn cache_metrics_hit_rate_and_uncached() {
        let metrics = CacheMetrics::new(100, 25);
        assert_eq!(metrics.uncached_input_tokens(), 75);
        assert!((metrics.hit_rate() - 0.25).abs() < f64::EPSILON);

        let full = CacheMetrics::new(50, 50);
        assert!((full.hit_rate() - 1.0).abs() < f64::EPSILON);
        assert_eq!(full.uncached_input_tokens(), 0);

        let empty = CacheMetrics::new(0, 0);
        assert_eq!(empty.hit_rate(), 0.0);
        assert_eq!(empty.uncached_input_tokens(), 0);

        // Cached tokens over-reporting input tokens clamp to 1.0 and zero uncached.
        let over = CacheMetrics::new(10, 40);
        assert_eq!(over.hit_rate(), 1.0);
        assert_eq!(over.uncached_input_tokens(), 0);
    }
}
