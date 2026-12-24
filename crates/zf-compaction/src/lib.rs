//! Context-window compaction: heuristic token estimation, pressure
//! detection, model-free tool-result pruning, and automatic summarization.
//!
//! This is the Rust port of ZenForge's `compaction` package. The
//! [`Compactor`] shadows the oldest messages of a conversation with one
//! summary message so a run can continue inside its model window, and
//! reports durable provenance through [`CompactionRecord`].

pub mod compactor;
pub mod error;
pub mod estimator;
pub mod overflow;
pub mod policy;
pub mod progressive;
pub mod prune;
pub mod strategy;
pub mod summarizer;

pub use compactor::{CompactRequest, CompactResult, CompactionRecord, Compactor, Config, Reason};
pub use error::{CompactionError, Result};
pub use estimator::{DEFAULT_CHARS_PER_TOKEN, Estimator, HeuristicEstimator};
pub use overflow::{is_overflow_error, text_is_overflow};
pub use policy::{Policy, Pressure, PrunePolicy};
pub use progressive::{
    AsyncCompactionTelemetry, AsyncProgressiveCompactor, PROGRESSIVE_SUMMARY_PREFIX,
    ProgressiveCommitReport, ProgressiveCompactor, ProgressiveConfig, is_progressive_summary,
};
pub use prune::{PruneStats, has_prune_marker, prune_tool_results, prune_tool_results_with_refs};
pub use strategy::{
    AutoCompactionConfig, AutoCompactionController, CompactionReport, CompactionStrategy,
    CompactionStrategyKind, FullOverviewSummaryStrategy, HybridCompactionStrategy, OVERVIEW_HEADER,
    RECENCY_MARKER_PREFIX, RecencySlidingStrategy, TOOL_OUTPUT_PRUNED_MARKER,
    ToolOutputPruneStrategy,
};
pub use summarizer::{
    DEFAULT_INPUT_BUDGET_CHARS, DEFAULT_TRANSCRIPT_MESSAGE_CHARS, ModelSummarizer,
    SUMMARIZE_PROMPT, SUMMARY_PREFIX, SummarizeRequest, Summarizer, Summary, format_transcript,
};
