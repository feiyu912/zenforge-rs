/// Failure modes of validation, summarization and compaction.
#[derive(Debug, thiserror::Error)]
pub enum CompactionError {
    /// The policy is internally inconsistent (bad ratio, conflicting retain
    /// forms, prune head+tail at or above the threshold, ...).
    #[error("invalid compaction policy: {0}")]
    Policy(String),
    /// A compactor cannot operate without a summarizer.
    #[error("compaction summarizer is required")]
    MissingSummarizer,
    /// The requested compaction reason is not one of pressure/overflow/manual.
    #[error("unsupported compaction reason: {0}")]
    InvalidReason(String),
    /// Retention already covers the whole history, so nothing can be shadowed.
    #[error("compaction has no shadowable message range")]
    NothingToCompact,
    /// The rewritten history is not smaller, so committing it is pointless.
    #[error(
        "compaction did not reduce the estimated context: before {before} tokens, after {after} tokens"
    )]
    NoReduction { before: u64, after: u64 },
    /// The summarizer call failed; the message carries the provider detail.
    #[error("compaction summarize: {0}")]
    Summarize(String),
    /// The summarizer returned only whitespace.
    #[error("compaction summarize returned an empty summary")]
    EmptySummary,
}

pub type Result<T> = std::result::Result<T, CompactionError>;
