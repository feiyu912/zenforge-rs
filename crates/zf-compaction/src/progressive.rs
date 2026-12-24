//! Progressive (PEC) and APEC-inspired Async Background Compaction.
//!
//! Unlike full-history replacement compaction (which rewrites the single
//! summary message on every trigger and invalidates cached summary prefixes),
//! progressive compaction keeps previously committed summary segments
//! byte-stable and appends one new summary segment covering only the newly
//! closed contiguous history span:
//!
//! ```text
//! Before:   [System | S1 | raw_A | raw_B]
//! Snapshot: S1 (read-only context) + raw_A -> summarize -> S2
//! In-flight: foreground keeps running and produces raw_C
//! Commit:   [System | S1 | S2 | raw_B | raw_C]
//! ```
//!
//! When the total token footprint of `[S1..Sk]` exceeds
//! [`ProgressiveConfig::max_summary_prefix_tokens`], a bounded epoch
//! consolidation merges them into a fresh `S1'` so the summary prefix never
//! grows without bound.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zf_core::{Message, Role, TokenUsage};

use crate::error::{CompactionError, Result};
use crate::estimator::Estimator;
use crate::policy::PrunePolicy;
use crate::prune::prune_tool_results_with_refs;
use crate::summarizer::{SummarizeRequest, Summarizer, Summary};

/// Prefix identifying an immutable progressive summary segment.
pub const PROGRESSIVE_SUMMARY_PREFIX: &str = "[Compaction Summary #";

/// Configuration for synchronous PEC and asynchronous APEC compaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressiveConfig {
    /// Soft watermark ratio where background summarization starts (default `0.68`).
    pub soft_ratio: f64,
    /// Hard watermark ratio where foreground awaits/falls back to sync compaction (default `0.92`).
    pub hard_ratio: f64,
    /// Number of recent complete user turns kept verbatim in the tail.
    pub keep_recent_turns: usize,
    /// Minimum contiguous closed messages required before spending a summarizer call.
    pub min_span_messages: usize,
    /// Upper token budget for the accumulated `[S1..Sk]` summary prefix before
    /// consolidating into a fresh epoch.
    pub max_summary_prefix_tokens: usize,
    /// Maximum milliseconds the foreground will wait at the hard ceiling for an
    /// already in-flight background summary before falling back to sync.
    pub hard_wait_timeout_ms: u64,
    /// Maximum generation tokens requested from the summarizer.
    pub max_summary_tokens: u64,
}

impl Default for ProgressiveConfig {
    fn default() -> Self {
        Self {
            soft_ratio: 0.68,
            hard_ratio: 0.92,
            keep_recent_turns: 4,
            min_span_messages: 4,
            max_summary_prefix_tokens: 4_000,
            hard_wait_timeout_ms: 5_000,
            max_summary_tokens: 1_024,
        }
    }
}

impl ProgressiveConfig {
    pub fn soft_tokens(&self, context_window: usize) -> usize {
        ((context_window as f64) * self.soft_ratio.clamp(0.30, 0.95)).floor() as usize
    }

    pub fn hard_tokens(&self, context_window: usize) -> usize {
        let soft = self.soft_ratio.clamp(0.30, 0.95);
        let hard = self.hard_ratio.clamp(soft, 0.98);
        ((context_window as f64) * hard).floor() as usize
    }
}

/// Metadata returned when a progressive summary segment is committed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressiveCommitReport {
    pub segment_index: usize,
    pub epoch: u64,
    pub epoch_reset: bool,
    pub was_async: bool,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub saved_tokens: usize,
    pub shadowed_messages: usize,
    pub prior_summaries_preserved: usize,
    pub preserved_new_tail_messages: usize,
    pub summary_usage: TokenUsage,
}

/// Observable lifecycle counters for [`AsyncProgressiveCompactor`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncCompactionTelemetry {
    pub jobs_started: u64,
    pub jobs_committed: u64,
    pub stale_discards: u64,
    pub failures: u64,
    pub cancellations: u64,
    pub epoch_resets: u64,
    pub foreground_wait_ms: u64,
}

/// Returns true if `message` is an immutable progressive summary segment.
pub fn is_progressive_summary(message: &Message) -> bool {
    message.role == Role::User && message.content.starts_with(PROGRESSIVE_SUMMARY_PREFIX)
}

/// Splits `messages` into:
/// - `system_end`: end index of leading `System` messages
/// - `summaries_end`: end index of leading progressive summary segments
/// - `span_end`: end index of the closed compressible span `raw_A` (preserving
///   `keep_recent_turns` complete user turns in `raw_B` and never splitting a
///   tool-call/tool-result pair).
fn partition_progressive(
    messages: &[Message],
    keep_recent_turns: usize,
) -> (usize, usize, usize) {
    let system_end = messages
        .iter()
        .take_while(|m| m.role == Role::System)
        .count();
    let mut summaries_end = system_end;
    while summaries_end < messages.len() && is_progressive_summary(&messages[summaries_end]) {
        summaries_end += 1;
    }

    let body = &messages[summaries_end..];
    if body.is_empty() {
        return (system_end, summaries_end, summaries_end);
    }

    let turn_starts: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::User)
        .map(|(i, _)| i)
        .collect();

    let keep = keep_recent_turns.max(1);
    if turn_starts.len() <= keep {
        return (system_end, summaries_end, summaries_end);
    }

    let mut rel_boundary = turn_starts[turn_starts.len() - keep];
    // Never leave an orphaned tool result or tool-call message across the cut.
    while rel_boundary > 0 {
        let role = &body[rel_boundary].role;
        if *role == Role::Tool
            || (*role == Role::Assistant && !body[rel_boundary].tool_calls.is_empty())
        {
            rel_boundary -= 1;
        } else {
            break;
        }
    }

    (system_end, summaries_end, summaries_end + rel_boundary)
}

fn fnv1a64_messages(messages: &[Message]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for msg in messages {
        let role_tag: u8 = match msg.role {
            Role::System => 1,
            Role::User => 2,
            Role::Assistant => 3,
            Role::Tool => 4,
        };
        hash ^= u64::from(role_tag);
        hash = hash.wrapping_mul(PRIME);
        for b in msg.content.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(PRIME);
        }
        if let Some(cid) = &msg.tool_call_id {
            for b in cid.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(PRIME);
            }
        }
        for tc in &msg.tool_calls {
            for b in tc.call_id.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(PRIME);
            }
        }
    }
    hash
}

fn format_summary_segment(index: usize, epoch: u64, span_len: usize, text: &str) -> Message {
    Message::user(format!(
        "{PROGRESSIVE_SUMMARY_PREFIX}{index} | epoch={epoch} | shadowed={span_len}]\n{text}"
    ))
}

fn estimate_msgs(estimator: &dyn Estimator, messages: &[Message]) -> usize {
    usize::try_from(estimator.estimate_messages(messages)).unwrap_or(usize::MAX)
}

/// Synchronous Progressive Compactor (PEC): appends one new immutable summary
/// segment `S_{k+1}` covering `raw_A` while leaving `S1..Sk` byte-identical.
pub struct ProgressiveCompactor {
    config: ProgressiveConfig,
    prune_policy: PrunePolicy,
}

impl ProgressiveCompactor {
    pub fn new(config: ProgressiveConfig) -> Self {
        Self {
            config,
            prune_policy: PrunePolicy::default(),
        }
    }

    pub fn config(&self) -> &ProgressiveConfig {
        &self.config
    }

    /// Runs one synchronous PEC pass when a sufficiently large closed span exists.
    ///
    /// Returns `Ok(None)` when the history has no compressible span or when the
    /// resulting summary does not actually reduce token count.
    pub async fn compact_sync(
        &self,
        messages: &[Message],
        run_id: &str,
        run_input: &str,
        epoch: u64,
        summarizer: &dyn Summarizer,
        estimator: &dyn Estimator,
    ) -> Result<Option<(Vec<Message>, ProgressiveCommitReport)>> {
        let (system_end, summaries_end, span_end) =
            partition_progressive(messages, self.config.keep_recent_turns);
        let span_len = span_end.saturating_sub(summaries_end);
        if span_len < self.config.min_span_messages {
            return Ok(None);
        }

        let before_tokens = estimate_msgs(estimator, messages);
        let prior_summaries: Vec<String> = messages[system_end..summaries_end]
            .iter()
            .map(|m| m.content.clone())
            .collect();

        let (pruned_span, _) = prune_tool_results_with_refs(
            &messages[summaries_end..span_end],
            &self.prune_policy,
            Some(run_id),
        );

        let summary = summarizer
            .summarize(&SummarizeRequest {
                run_input: run_input.to_string(),
                prior_summaries: prior_summaries.clone(),
                messages: pruned_span,
                max_summary_tokens: self.config.max_summary_tokens,
            })
            .await?;

        self.assemble_and_maybe_consolidate(
            messages,
            system_end,
            summaries_end,
            span_end,
            epoch,
            summary,
            false,
            before_tokens,
            run_input,
            summarizer,
            estimator,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn assemble_and_maybe_consolidate(
        &self,
        messages: &[Message],
        system_end: usize,
        summaries_end: usize,
        span_end: usize,
        epoch: u64,
        summary: Summary,
        was_async: bool,
        before_tokens: usize,
        run_input: &str,
        summarizer: &dyn Summarizer,
        estimator: &dyn Estimator,
    ) -> Result<Option<(Vec<Message>, ProgressiveCommitReport)>> {
        let prior_count = summaries_end.saturating_sub(system_end);
        let span_len = span_end.saturating_sub(summaries_end);
        let new_segment = format_summary_segment(prior_count + 1, epoch, span_len, &summary.text);

        let mut summary_block: Vec<Message> = messages[system_end..summaries_end].to_vec();
        summary_block.push(new_segment);

        let mut final_epoch = epoch;
        let mut epoch_reset = false;
        let mut final_usage = summary.usage;
        let mut prior_preserved = prior_count;

        // Enforce summary prefix budget: if accumulated [S1..Sk] exceeds cap,
        // consolidate cleanly into a single fresh epoch summary S1'.
        let summary_prefix_tokens = estimate_msgs(estimator, &summary_block);
        if summary_block.len() > 1 && summary_prefix_tokens > self.config.max_summary_prefix_tokens
        {
            let consolidated = summarizer
                .summarize(&SummarizeRequest {
                    run_input: run_input.to_string(),
                    prior_summaries: Vec::new(),
                    messages: summary_block.clone(),
                    max_summary_tokens: self.config.max_summary_tokens,
                })
                .await?;
            final_epoch = epoch.saturating_add(1);
            epoch_reset = true;
            prior_preserved = 0;
            final_usage = TokenUsage::new(
                final_usage
                    .input_tokens
                    .saturating_add(consolidated.usage.input_tokens),
                final_usage
                    .output_tokens
                    .saturating_add(consolidated.usage.output_tokens),
                final_usage
                    .cached_tokens
                    .saturating_add(consolidated.usage.cached_tokens),
            );
            summary_block = vec![format_summary_segment(
                1,
                final_epoch,
                span_len,
                &consolidated.text,
            )];
        }

        let mut out = Vec::with_capacity(
            system_end + summary_block.len() + messages.len().saturating_sub(span_end),
        );
        out.extend_from_slice(&messages[..system_end]);
        out.extend(summary_block.iter().cloned());
        out.extend_from_slice(&messages[span_end..]);

        let after_tokens = estimate_msgs(estimator, &out);
        if after_tokens >= before_tokens {
            return Ok(None);
        }

        let report = ProgressiveCommitReport {
            segment_index: summary_block.len(),
            epoch: final_epoch,
            epoch_reset,
            was_async,
            before_tokens,
            after_tokens,
            saved_tokens: before_tokens.saturating_sub(after_tokens),
            shadowed_messages: span_len,
            prior_summaries_preserved: prior_preserved,
            preserved_new_tail_messages: messages.len().saturating_sub(span_end),
            summary_usage: final_usage,
        };
        Ok(Some((out, report)))
    }
}

/// Immutable snapshot captured when launching a background APEC summarization job.
#[derive(Debug, Clone)]
struct CompactionSnapshot {
    generation: u64,
    epoch: u64,
    system_end: usize,
    summaries_end: usize,
    span_end: usize,
    snapshot_len: usize,
    prefix_and_span_fingerprint: u64,
}

struct InFlightJob {
    snapshot: CompactionSnapshot,
    cancel: CancellationToken,
    handle: JoinHandle<Result<Summary>>,
}

struct AsyncState {
    epoch: u64,
    generation: u64,
    in_flight: Option<InFlightJob>,
    telemetry: AsyncCompactionTelemetry,
}

/// APEC-inspired Asynchronous Progressive Compactor.
///
/// Spawns at most one bounded background summarization job at the soft
/// watermark while the foreground continues uninterrupted, validates snapshot
/// integrity before atomic commit at a safe step boundary, and falls back to
/// verified sync compaction at the hard ceiling.
pub struct AsyncProgressiveCompactor {
    pec: ProgressiveCompactor,
    state: Mutex<AsyncState>,
}

impl AsyncProgressiveCompactor {
    pub fn new(config: ProgressiveConfig) -> Self {
        Self {
            pec: ProgressiveCompactor::new(config),
            state: Mutex::new(AsyncState {
                epoch: 0,
                generation: 0,
                in_flight: None,
                telemetry: AsyncCompactionTelemetry::default(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AsyncState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn telemetry(&self) -> AsyncCompactionTelemetry {
        self.lock().telemetry
    }

    pub fn has_in_flight(&self) -> bool {
        self.lock().in_flight.is_some()
    }

    /// Cancels and drops any pending background job cleanly (e.g. on run cancel).
    pub fn cancel_pending(&self) {
        let mut st = self.lock();
        if let Some(job) = st.in_flight.take() {
            job.cancel.cancel();
            job.handle.abort();
            st.telemetry.cancellations += 1;
        }
    }

    /// Non-blocking check at a safe step boundary: if the background job has
    /// finished, validates that `[0..span_end]` has not drifted and atomically
    /// commits `[System | S1..Sk | S_{k+1} | raw_B | raw_C]`.
    pub async fn try_commit_ready(
        &self,
        messages: &mut Vec<Message>,
        run_input: &str,
        summarizer: &dyn Summarizer,
        estimator: &dyn Estimator,
    ) -> Option<ProgressiveCommitReport> {
        let job = {
            let mut st = self.lock();
            if st
                .in_flight
                .as_ref()
                .is_some_and(|job| job.handle.is_finished())
            {
                st.in_flight.take()
            } else {
                None
            }
        }?;

        self.finalize_job(job, messages, run_input, summarizer, estimator)
            .await
    }

    /// Starts at most one background summarization job when `messages` crosses
    /// `soft_ratio` and has a valid closed span. Returns `true` if spawned.
    pub fn maybe_spawn_background(
        &self,
        messages: &[Message],
        context_window: usize,
        run_id: &str,
        run_input: &str,
        summarizer: Arc<dyn Summarizer>,
        estimator: &dyn Estimator,
    ) -> bool {
        if context_window == 0 {
            return false;
        }
        let tokens = estimate_msgs(estimator, messages);
        if tokens < self.pec.config().soft_tokens(context_window) {
            return false;
        }

        let (system_end, summaries_end, span_end) =
            partition_progressive(messages, self.pec.config().keep_recent_turns);
        if span_end.saturating_sub(summaries_end) < self.pec.config().min_span_messages {
            return false;
        }

        let mut st = self.lock();
        if st.in_flight.is_some() {
            return false;
        }
        st.generation += 1;
        let snapshot = CompactionSnapshot {
            generation: st.generation,
            epoch: st.epoch,
            system_end,
            summaries_end,
            span_end,
            snapshot_len: messages.len(),
            prefix_and_span_fingerprint: fnv1a64_messages(&messages[..span_end]),
        };

        let prior_summaries: Vec<String> = messages[system_end..summaries_end]
            .iter()
            .map(|m| m.content.clone())
            .collect();
        let (pruned_span, _) = prune_tool_results_with_refs(
            &messages[summaries_end..span_end],
            &self.pec.prune_policy,
            Some(run_id),
        );
        let req = SummarizeRequest {
            run_input: run_input.to_string(),
            prior_summaries,
            messages: pruned_span,
            max_summary_tokens: self.pec.config().max_summary_tokens,
        };

        let cancel = CancellationToken::new();
        let cancel_child = cancel.clone();
        let handle = tokio::spawn(async move {
            tokio::select! {
                _ = cancel_child.cancelled() => Err(CompactionError::Summarize("cancelled".into())),
                res = summarizer.summarize(&req) => res,
            }
        });

        st.in_flight = Some(InFlightJob {
            snapshot,
            cancel,
            handle,
        });
        st.telemetry.jobs_started += 1;
        true
    }

    /// Hard ceiling handler: when `messages` reaches `hard_ratio`, waits up to
    /// `hard_wait_timeout_ms` for any in-flight job; if still unavailable or
    /// stale, cancels it and runs verified synchronous PEC compaction.
    pub async fn enforce_hard_ceiling(
        &self,
        messages: &mut Vec<Message>,
        context_window: usize,
        run_id: &str,
        run_input: &str,
        summarizer: &dyn Summarizer,
        estimator: &dyn Estimator,
    ) -> Result<Option<ProgressiveCommitReport>> {
        if context_window == 0 {
            return Ok(None);
        }
        let tokens = estimate_msgs(estimator, messages);
        if tokens < self.pec.config().hard_tokens(context_window) {
            return Ok(None);
        }

        // First try bounded wait on any in-flight background job.
        let pending = self.lock().in_flight.take();
        if let Some(job) = pending {
            let wait_start = Instant::now();
            let timeout = Duration::from_millis(self.pec.config().hard_wait_timeout_ms);
            let snapshot = job.snapshot.clone();
            let cancel = job.cancel.clone();
            let mut handle = job.handle;

            let waited = tokio::time::timeout(timeout, &mut handle).await;
            let elapsed_ms = wait_start.elapsed().as_millis() as u64;
            self.lock().telemetry.foreground_wait_ms += elapsed_ms;

            match waited {
                Ok(Ok(Ok(summary))) => {
                    if let Some(report) = self
                        .commit_validated_summary(
                            &snapshot, summary, messages, run_input, summarizer, estimator,
                        )
                        .await
                    {
                        return Ok(Some(report));
                    }
                }
                Ok(_) => {
                    self.lock().telemetry.failures += 1;
                }
                Err(_) => {
                    cancel.cancel();
                    handle.abort();
                    self.lock().telemetry.cancellations += 1;
                }
            }
        }

        // Fallback: verified synchronous PEC compaction.
        let epoch = self.lock().epoch;
        if let Some((compacted, report)) = self
            .pec
            .compact_sync(messages, run_id, run_input, epoch, summarizer, estimator)
            .await?
        {
            *messages = compacted;
            let mut st = self.lock();
            st.epoch = report.epoch;
            if report.epoch_reset {
                st.telemetry.epoch_resets += 1;
            }
            st.telemetry.jobs_committed += 1;
            return Ok(Some(report));
        }

        Ok(None)
    }

    async fn finalize_job(
        &self,
        job: InFlightJob,
        messages: &mut Vec<Message>,
        run_input: &str,
        summarizer: &dyn Summarizer,
        estimator: &dyn Estimator,
    ) -> Option<ProgressiveCommitReport> {
        let summary = match job.handle.await {
            Ok(Ok(summary)) => summary,
            _ => {
                self.lock().telemetry.failures += 1;
                return None;
            }
        };
        self.commit_validated_summary(
            &job.snapshot,
            summary,
            messages,
            run_input,
            summarizer,
            estimator,
        )
        .await
    }

    async fn commit_validated_summary(
        &self,
        snapshot: &CompactionSnapshot,
        summary: Summary,
        messages: &mut Vec<Message>,
        run_input: &str,
        summarizer: &dyn Summarizer,
        estimator: &dyn Estimator,
    ) -> Option<ProgressiveCommitReport> {
        // Validate snapshot freshness: prefix & compacted span must be byte-identical
        // and no messages before `span_end` may have been mutated or removed.
        let current_epoch = self.lock().epoch;
        if snapshot.epoch != current_epoch
            || messages.len() < snapshot.span_end
            || fnv1a64_messages(&messages[..snapshot.span_end])
                != snapshot.prefix_and_span_fingerprint
        {
            self.lock().telemetry.stale_discards += 1;
            return None;
        }

        let before_tokens = estimate_msgs(estimator, messages);
        let new_tail_after_snapshot = messages.len().saturating_sub(snapshot.snapshot_len);

        match self
            .pec
            .assemble_and_maybe_consolidate(
                messages,
                snapshot.system_end,
                snapshot.summaries_end,
                snapshot.span_end,
                snapshot.epoch,
                summary,
                true,
                before_tokens,
                run_input,
                summarizer,
                estimator,
            )
            .await
        {
            Ok(Some((compacted, mut report))) => {
                report.preserved_new_tail_messages = new_tail_after_snapshot;
                *messages = compacted;
                let mut st = self.lock();
                st.epoch = report.epoch;
                if report.epoch_reset {
                    st.telemetry.epoch_resets += 1;
                }
                st.telemetry.jobs_committed += 1;
                let _ = snapshot.generation;
                Some(report)
            }
            Ok(None) => {
                self.lock().telemetry.stale_discards += 1;
                None
            }
            Err(_) => {
                self.lock().telemetry.failures += 1;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimator::HeuristicEstimator;
    use async_trait::async_trait;

    struct StaticSummarizer {
        delay_ms: u64,
        reply: String,
    }

    #[async_trait]
    impl Summarizer for StaticSummarizer {
        async fn summarize(&self, request: &SummarizeRequest) -> Result<Summary> {
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            Ok(Summary {
                text: format!(
                    "{} (covered={} msgs, prior={})",
                    self.reply,
                    request.messages.len(),
                    request.prior_summaries.len()
                ),
                model: "mock-summarizer".into(),
                usage: TokenUsage::new(400, 80, 0),
                max_tokens: request.max_summary_tokens,
            })
        }
    }

    fn build_long_history(turns: usize) -> Vec<Message> {
        let mut msgs = vec![Message::system("Stable system instructions")];
        for i in 0..turns {
            msgs.push(Message::user(format!("Turn {i}: inspect module {i}")));
            msgs.push(Message::assistant(format!(
                "Detailed analysis for turn {i}: {}",
                "a".repeat(300)
            )));
        }
        msgs
    }

    #[tokio::test]
    async fn pec_appends_s2_without_rewriting_s1_preserving_prefix() {
        let estimator = HeuristicEstimator::new();
        let summarizer = StaticSummarizer {
            delay_ms: 0,
            reply: "Structured handoff summary".into(),
        };
        let pec = ProgressiveCompactor::new(ProgressiveConfig {
            keep_recent_turns: 2,
            min_span_messages: 4,
            ..ProgressiveConfig::default()
        });

        let msgs = build_long_history(6);
        let (after_s1, r1) = pec
            .compact_sync(&msgs, "run-1", "goal", 0, &summarizer, &estimator)
            .await
            .unwrap()
            .expect("first PEC pass compacts");
        assert_eq!(r1.segment_index, 1);
        assert_eq!(r1.prior_summaries_preserved, 0);
        let s1_exact = after_s1[1].content.clone();
        assert!(s1_exact.starts_with(PROGRESSIVE_SUMMARY_PREFIX));

        // Append 4 more turns and run a second PEC pass.
        let mut grown = after_s1;
        for i in 6..10 {
            grown.push(Message::user(format!("Turn {i}: refine module {i}")));
            grown.push(Message::assistant(format!(
                "Refined work for turn {i}: {}",
                "b".repeat(300)
            )));
        }
        let (after_s2, r2) = pec
            .compact_sync(&grown, "run-1", "goal", 0, &summarizer, &estimator)
            .await
            .unwrap()
            .expect("second PEC pass appends S2");
        assert_eq!(r2.segment_index, 2);
        assert_eq!(r2.prior_summaries_preserved, 1);
        // S1 must be byte-for-byte identical so cached prefix [System | S1] stays hot!
        assert_eq!(after_s2[0].content, "Stable system instructions");
        assert_eq!(after_s2[1].content, s1_exact);
        assert!(after_s2[2].content.starts_with(PROGRESSIVE_SUMMARY_PREFIX));
        assert!(after_s2[2].content.contains("prior=1"));
    }

    #[tokio::test]
    async fn apec_background_job_preserves_new_foreground_messages_raw_c() {
        let estimator = HeuristicEstimator::new();
        let summarizer: Arc<dyn Summarizer> = Arc::new(StaticSummarizer {
            delay_ms: 30,
            reply: "Async handoff S1".into(),
        });
        let apec = AsyncProgressiveCompactor::new(ProgressiveConfig {
            soft_ratio: 0.50,
            hard_ratio: 0.92,
            keep_recent_turns: 2,
            min_span_messages: 4,
            ..ProgressiveConfig::default()
        });

        let mut msgs = build_long_history(6);
        let tokens = estimate_msgs(&estimator, &msgs);
        let window = ((tokens as f64) / 0.70).round() as usize;

        // Spawn background summarization at soft threshold (0ms foreground stall).
        assert!(apec.maybe_spawn_background(
            &msgs,
            window,
            "run-apec",
            "goal",
            Arc::clone(&summarizer),
            &estimator
        ));
        assert!(apec.has_in_flight());

        // While background runs, foreground keeps producing raw_C!
        msgs.push(Message::user("Latest user steer: keep API backwards-compatible"));
        msgs.push(Message::assistant("Acknowledged, preserving backwards compatibility."));

        // Wait for background job to finish, then commit cleanly at step boundary.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let report = apec
            .try_commit_ready(&mut msgs, "goal", summarizer.as_ref(), &estimator)
            .await
            .expect("background job commits cleanly");

        assert!(report.was_async);
        assert_eq!(report.preserved_new_tail_messages, 2);
        // Latest user steer (raw_C) MUST remain verbatim at the end!
        assert!(
            msgs.iter()
                .any(|m| m.content.contains("keep API backwards-compatible"))
        );
        assert_eq!(apec.telemetry().jobs_committed, 1);
    }

    #[tokio::test]
    async fn apec_discards_stale_snapshot_if_prefix_drifted() {
        let estimator = HeuristicEstimator::new();
        let summarizer: Arc<dyn Summarizer> = Arc::new(StaticSummarizer {
            delay_ms: 25,
            reply: "Stale summary".into(),
        });
        let apec = AsyncProgressiveCompactor::new(ProgressiveConfig {
            soft_ratio: 0.50,
            keep_recent_turns: 2,
            min_span_messages: 4,
            ..ProgressiveConfig::default()
        });

        let mut msgs = build_long_history(6);
        let tokens = estimate_msgs(&estimator, &msgs);
        let window = ((tokens as f64) / 0.70).round() as usize;

        assert!(apec.maybe_spawn_background(
            &msgs,
            window,
            "run-drift",
            "goal",
            Arc::clone(&summarizer),
            &estimator
        ));

        // Mutate message inside the snapshotted span to simulate external drift.
        msgs[1].content = "MUTATED BEFORE COMMIT".into();

        tokio::time::sleep(Duration::from_millis(50)).await;
        let committed = apec
            .try_commit_ready(&mut msgs, "goal", summarizer.as_ref(), &estimator)
            .await;
        assert!(committed.is_none(), "drifted snapshot must be discarded");
        assert_eq!(apec.telemetry().stale_discards, 1);
    }
}
