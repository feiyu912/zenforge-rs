//! System-prompt assembly and session titles.
//!
//! This is the Rust port of ZenForge's Go `prompt` and `sessiontitle`
//! packages, both of which shape the text a run emits at its edges:
//!
//! * [`prompt`] is an ordered, uniquely named prompt registry with strict
//!   `{{variable}}` interpolation and a runtime-context snapshot;
//! * [`sessiontitle`] derives terminal-safe, UTF-8-bounded titles from
//!   hostile model or user text.

pub mod cache;
pub mod prompt;
pub mod sessiontitle;

pub use cache::{
    AnthropicEphemeralPolicy, CacheHints, CacheMetrics, CachePolicy, CacheTier, LayeredPrompt,
    LayeredSection, LocalKvPrefixPolicy, NoCachePolicy, OpenAiPrefixPolicy, PromptCachePolicy,
};
pub use prompt::{
    Context, ContextSnapshotPrefix, OrderContextApprovalPolicy, OrderContextDelegation,
    OrderContextSandboxPolicy, OrderDeliverables, OrderDeploymentPolicy, OrderFileReference,
    OrderHarnessIdentity, OrderHarnessSource, OrderHookContext, OrderMemoryContext,
    OrderPersonaPrefix, OrderPersonaSuffix, OrderPlanPolicy, OrderProjectRules,
    OrderRuntimeContext, OrderSkillCatalog, OrderStructuredOutput, OrderToolBase, OrderToolsSDK,
    OrderWebSurface, PromptError, Registry, RenderedSection, Section, interpolate, join_sections,
};
pub use sessiontitle::{
    DEFAULT_FALLBACK_MAX_BYTES, DEFAULT_FALLBACK_MAX_WORDS, DEFAULT_MAX_TITLE_BYTES, clean,
    fallback, normalize, truncate_utf8,
};
