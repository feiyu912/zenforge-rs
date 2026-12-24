use serde::{Deserialize, Serialize};
use zf_core::{Message, Role};

use crate::estimator::Estimator;

pub const DEFAULT_TRIGGER_RATIO: f64 = 0.78;
pub const DEFAULT_TARGET_RATIO: f64 = 0.55;
pub const MIN_TRIGGER_RATIO: f64 = 0.3;
pub const MAX_TRIGGER_RATIO: f64 = 0.98;
pub const MIN_TARGET_RATIO: f64 = 0.2;
pub const MAX_TARGET_RATIO: f64 = 0.9;
pub const DEFAULT_KEEP_RECENT_TURNS: usize = 4;
pub const DEFAULT_MAX_TOOL_OUTPUT_CHARS: usize = 400;
pub const DEFAULT_MIN_TURNS_BETWEEN_COMPACTIONS: usize = 3;
pub const DEFAULT_HARD_CEILING_RATIO: f64 = 0.92;

fn default_min_turns_between_compactions() -> usize {
    DEFAULT_MIN_TURNS_BETWEEN_COMPACTIONS
}

fn default_hard_ceiling_ratio() -> f64 {
    DEFAULT_HARD_CEILING_RATIO
}

/// The concise condensed-history marker emitted by [`RecencySlidingStrategy`].
pub const RECENCY_MARKER_PREFIX: &str = "[older context condensed:";
/// The marker phrase used by [`ToolOutputPruneStrategy`] when shrinking an
/// oversized tool result.
pub const TOOL_OUTPUT_PRUNED_MARKER: &str = "[pruned tool output";
/// The model-free structured overview header emitted by
/// [`FullOverviewSummaryStrategy`].
pub const OVERVIEW_HEADER: &str = "# Session Overview Checkpoint";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStrategyKind {
    ToolOutputPrune,
    RecencySliding,
    FullOverviewSummary,
    #[default]
    Hybrid,
}

/// Threshold-triggered automatic compaction configuration plus the strategy
/// selection and parameters consumed by every [`CompactionStrategy`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoCompactionConfig {
    pub enabled: bool,
    pub trigger_ratio: f64,
    pub target_ratio: f64,
    pub strategy: CompactionStrategyKind,
    pub keep_recent_turns: usize,
    pub max_tool_output_chars: usize,
    /// Minimum number of turns between compactions when below the hard
    /// ceiling. Deferring compaction preserves the KV prefix cache.
    #[serde(default = "default_min_turns_between_compactions")]
    pub min_turns_between_compactions: usize,
    /// Ratio above which compaction is forced regardless of the epoch deferral.
    #[serde(default = "default_hard_ceiling_ratio")]
    pub hard_ceiling_ratio: f64,
}

impl Default for AutoCompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger_ratio: DEFAULT_TRIGGER_RATIO,
            target_ratio: DEFAULT_TARGET_RATIO,
            strategy: CompactionStrategyKind::default(),
            keep_recent_turns: DEFAULT_KEEP_RECENT_TURNS,
            max_tool_output_chars: DEFAULT_MAX_TOOL_OUTPUT_CHARS,
            min_turns_between_compactions: DEFAULT_MIN_TURNS_BETWEEN_COMPACTIONS,
            hard_ceiling_ratio: DEFAULT_HARD_CEILING_RATIO,
        }
    }
}

impl AutoCompactionConfig {
    /// Clamps ratios into their supported domains. Non-finite ratios fall
    /// back to their defaults. Zero/None fields keep their defaults.
    #[must_use]
    pub fn normalized(&self) -> Self {
        let mut cfg = self.clone();
        cfg.trigger_ratio = if cfg.trigger_ratio.is_finite() {
            cfg.trigger_ratio
                .clamp(MIN_TRIGGER_RATIO, MAX_TRIGGER_RATIO)
        } else {
            DEFAULT_TRIGGER_RATIO
        };
        cfg.target_ratio = if cfg.target_ratio.is_finite() {
            cfg.target_ratio.clamp(MIN_TARGET_RATIO, MAX_TARGET_RATIO)
        } else {
            DEFAULT_TARGET_RATIO
        };
        cfg.hard_ceiling_ratio = if cfg.hard_ceiling_ratio.is_finite() {
            cfg.hard_ceiling_ratio.clamp(0.5, 1.0)
        } else {
            DEFAULT_HARD_CEILING_RATIO
        };
        if cfg.keep_recent_turns == 0 {
            cfg.keep_recent_turns = 1;
        }
        if cfg.max_tool_output_chars == 0 {
            cfg.max_tool_output_chars = DEFAULT_MAX_TOOL_OUTPUT_CHARS;
        }
        cfg
    }

    /// The absolute token count at which compaction triggers.
    pub fn trigger_tokens(&self, context_window: usize) -> usize {
        ratio_tokens(context_window, self.normalized().trigger_ratio)
    }

    /// The absolute token count above which compaction is forced regardless
    /// of any epoch deferral.
    pub fn hard_ceiling_tokens(&self, context_window: usize) -> usize {
        ratio_tokens(context_window, self.normalized().hard_ceiling_ratio)
    }

    /// The absolute token count that compaction should aim to stay under.
    pub fn target_tokens(&self, context_window: usize) -> usize {
        ratio_tokens(context_window, self.normalized().target_ratio)
    }
}

fn ratio_tokens(context_window: usize, ratio: f64) -> usize {
    let raw = context_window as f64 * ratio;
    if raw <= 0.0 { 0 } else { raw.floor() as usize }
}

/// Outcome metadata of one compaction pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionReport {
    pub strategy_used: CompactionStrategyKind,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub saved_tokens: usize,
    pub prefix_preserved: bool,
    pub escalated: bool,
    pub pruned_tool_outputs: usize,
    pub dropped_messages: usize,
    /// Whether this compaction pass invalidated the provider's cached prefix.
    #[serde(default)]
    pub cache_invalidated: bool,
}

impl CompactionReport {
    const fn new(
        strategy_used: CompactionStrategyKind,
        before_tokens: usize,
        after_tokens: usize,
        prefix_preserved: bool,
        pruned_tool_outputs: usize,
        dropped_messages: usize,
    ) -> Self {
        Self {
            strategy_used,
            before_tokens,
            after_tokens,
            saved_tokens: before_tokens.saturating_sub(after_tokens),
            prefix_preserved,
            escalated: false,
            pruned_tool_outputs,
            dropped_messages,
            cache_invalidated: false,
        }
    }
}

/// One pluggable compaction strategy. Implementations are pure and
/// deterministic so benchmarks and replay compare apple-to-apple.
pub trait CompactionStrategy: Send + Sync {
    fn kind(&self) -> CompactionStrategyKind;

    /// Whether this strategy leaves the cached system prefix byte-stable.
    fn preserves_prefix(&self) -> bool;

    fn apply(
        &self,
        messages: &[Message],
        cfg: &AutoCompactionConfig,
        estimator: &dyn Estimator,
    ) -> (Vec<Message>, CompactionReport);
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn estimate_tokens(estimator: &dyn Estimator, messages: &[Message]) -> usize {
    usize::try_from(estimator.estimate_messages(messages)).unwrap_or(usize::MAX)
}

fn system_prefix(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .take_while(|m| m.role == Role::System)
        .cloned()
        .collect()
}

fn keep_turns(cfg: &AutoCompactionConfig) -> usize {
    cfg.keep_recent_turns.max(1)
}

/// Splits `messages` (which must not contain the system prefix) into an older
/// middle slice and a recent tail covering the last `target_turns` user turns.
///
/// A turn starts at a user message and runs until the next user message, so
/// an assistant tool call, its tool results, and the assistant reply all
/// travel with the user turn they answer. The recent tail is extended
/// backwards when the cut would otherwise orphan a tool exchange. When there
/// are fewer than `target_turns` user turns, everything is recent (`0`
/// dropped).
fn split_recent_turns(messages: &[Message], target_turns: usize) -> usize {
    if messages.is_empty() {
        return 0;
    }
    let turn_starts: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == Role::User)
        .map(|(index, _)| index)
        .collect();

    if turn_starts.len() <= target_turns {
        return 0;
    }
    let mut boundary = turn_starts[turn_starts.len() - target_turns];

    // Never start the recent tail on a tool result or on an assistant
    // tool-call message: both belong to the turn that precedes them.
    while boundary > 0 {
        let role = messages[boundary].role.clone();
        let calls = messages[boundary].tool_calls.len();
        if role == Role::Tool || (role == Role::Assistant && calls > 0) {
            boundary -= 1;
        } else {
            break;
        }
    }
    boundary
}

fn intent_summary(message: &Message, max_chars: usize) -> Option<String> {
    let text = message.content.trim();
    if text.is_empty() {
        return None;
    }
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        Some(collapsed)
    } else {
        let limited: String = collapsed.chars().take(max_chars).collect();
        Some(format!("{limited}…"))
    }
}

fn pruned_tool_content(message: &Message, max_chars: usize) -> Option<String> {
    if message.role != Role::Tool || message.content.contains(TOOL_OUTPUT_PRUNED_MARKER) {
        return None;
    }
    let total = message.content.chars().count();
    if total <= max_chars {
        return None;
    }
    let head_budget = max_chars / 2;
    let head: String = message.content.chars().take(head_budget).collect();
    let omitted = total - head_budget;
    Some(format!(
        "{head}… {TOOL_OUTPUT_PRUNED_MARKER}: {omitted} chars omitted]"
    ))
}

// ---------------------------------------------------------------------------
// Strategy A — Tool-Output Pruning (prefix-preserving, cache-friendly)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ToolOutputPruneStrategy;

impl ToolOutputPruneStrategy {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl CompactionStrategy for ToolOutputPruneStrategy {
    fn kind(&self) -> CompactionStrategyKind {
        CompactionStrategyKind::ToolOutputPrune
    }

    fn preserves_prefix(&self) -> bool {
        true
    }

    fn apply(
        &self,
        messages: &[Message],
        cfg: &AutoCompactionConfig,
        estimator: &dyn Estimator,
    ) -> (Vec<Message>, CompactionReport) {
        let before_tokens = estimate_tokens(estimator, messages);
        let system_count = system_prefix(messages).len();
        let recent_start =
            system_count + split_recent_turns(&messages[system_count..], keep_turns(cfg));

        let mut out = Vec::with_capacity(messages.len());
        let mut pruned_tool_outputs = 0usize;
        for (index, message) in messages.iter().enumerate() {
            if index < system_count || index >= recent_start {
                out.push(message.clone());
                continue;
            }
            let Some(pruned) = pruned_tool_content(message, cfg.max_tool_output_chars) else {
                out.push(message.clone());
                continue;
            };
            let mut rewritten = message.clone();
            rewritten.content = pruned;
            out.push(rewritten);
            pruned_tool_outputs += 1;
        }

        let after_tokens = estimate_tokens(estimator, &out);
        let report = CompactionReport::new(
            self.kind(),
            before_tokens,
            after_tokens,
            self.preserves_prefix(),
            pruned_tool_outputs,
            0,
        );
        (out, report)
    }
}

// ---------------------------------------------------------------------------
// Strategy B — Recency-Weighted Sliding Compression
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct RecencySlidingStrategy;

impl RecencySlidingStrategy {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl CompactionStrategy for RecencySlidingStrategy {
    fn kind(&self) -> CompactionStrategyKind {
        CompactionStrategyKind::RecencySliding
    }

    fn preserves_prefix(&self) -> bool {
        false
    }

    fn apply(
        &self,
        messages: &[Message],
        cfg: &AutoCompactionConfig,
        estimator: &dyn Estimator,
    ) -> (Vec<Message>, CompactionReport) {
        let before_tokens = estimate_tokens(estimator, messages);
        let system = system_prefix(messages);
        let rest = &messages[system.len()..];

        let boundary = split_recent_turns(rest, keep_turns(cfg));
        let middle = &rest[..boundary];
        let recent = &rest[boundary..];

        let mut intents: Vec<String> = Vec::new();
        for message in middle {
            if message.role != Role::User {
                continue;
            }
            if let Some(intent) = intent_summary(message, 80)
                && !intents.contains(&intent)
            {
                intents.push(intent);
            }
        }

        let omitted = middle.len();
        let mut out = Vec::with_capacity(system.len() + 1 + recent.len());
        out.extend(system);
        if omitted > 0 {
            let marker = if intents.is_empty() {
                format!("{RECENCY_MARKER_PREFIX} {omitted} messages omitted]")
            } else {
                format!(
                    "{RECENCY_MARKER_PREFIX} {omitted} messages omitted; intents: {}]",
                    intents.join("; ")
                )
            };
            out.push(Message::user(marker));
        }
        out.extend_from_slice(recent);

        let after_tokens = estimate_tokens(estimator, &out);
        let report = CompactionReport::new(
            self.kind(),
            before_tokens,
            after_tokens,
            self.preserves_prefix(),
            0,
            omitted,
        );
        (out, report)
    }
}

// ---------------------------------------------------------------------------
// Strategy C — Full Structured Overview Re-Summary
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct FullOverviewSummaryStrategy;

impl FullOverviewSummaryStrategy {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl CompactionStrategy for FullOverviewSummaryStrategy {
    fn kind(&self) -> CompactionStrategyKind {
        CompactionStrategyKind::FullOverviewSummary
    }

    fn preserves_prefix(&self) -> bool {
        false
    }

    fn apply(
        &self,
        messages: &[Message],
        _cfg: &AutoCompactionConfig,
        estimator: &dyn Estimator,
    ) -> (Vec<Message>, CompactionReport) {
        let before_tokens = estimate_tokens(estimator, messages);
        let system = system_prefix(messages);
        let rest = &messages[system.len()..];

        let goal = rest
            .iter()
            .find(|m| m.role == Role::User)
            .and_then(|m| intent_summary(m, 300))
            .unwrap_or_else(|| "(no explicit user goal recorded)".to_string());

        let mut key_steps: Vec<String> = Vec::new();
        for message in rest {
            match message.role {
                Role::Assistant => {
                    for call in &message.tool_calls {
                        let step = format!("tool:{}", call.name);
                        if !key_steps.contains(&step) {
                            key_steps.push(step);
                        }
                    }
                    if message.tool_calls.is_empty()
                        && let Some(step) = intent_summary(message, 80)
                    {
                        let rendered = format!("assistant:{step}");
                        if !key_steps.contains(&rendered) {
                            key_steps.push(rendered);
                        }
                    }
                }
                Role::Tool => {
                    let status = if message.is_error { "error" } else { "ok" };
                    let identifier = message
                        .tool_call_id
                        .as_deref()
                        .filter(|id| !id.is_empty())
                        .unwrap_or("call");
                    let step = format!("tool_result:{identifier} ({status})");
                    if !key_steps.contains(&step) {
                        key_steps.push(step);
                    }
                }
                Role::User | Role::System => {}
            }
        }

        let recent_state = rest
            .iter()
            .rev()
            .find_map(|m| intent_summary(m, 200))
            .unwrap_or_else(|| "(no recent state recorded)".to_string());

        let steps_text = if key_steps.is_empty() {
            "(none)".to_string()
        } else {
            key_steps.join(", ")
        };
        let overview = format!(
            "{OVERVIEW_HEADER}\n- Goal: {goal}\n- Key Steps & Tools: {steps_text}\n- Recent State: {recent_state}"
        );

        let latest_user = rest.iter().rev().find(|m| m.role == Role::User).cloned();

        let mut out = Vec::with_capacity(system.len() + 2);
        out.extend(system);
        out.push(Message::user(overview));
        if let Some(user) = latest_user {
            out.push(user);
        }

        let dropped = messages.len().saturating_sub(out.len());
        let after_tokens = estimate_tokens(estimator, &out);
        let report = CompactionReport::new(
            self.kind(),
            before_tokens,
            after_tokens,
            self.preserves_prefix(),
            0,
            dropped,
        );
        (out, report)
    }
}

// ---------------------------------------------------------------------------
// Hybrid — prune first, escalate as needed
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct HybridCompactionStrategy;

impl HybridCompactionStrategy {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl CompactionStrategy for HybridCompactionStrategy {
    fn kind(&self) -> CompactionStrategyKind {
        CompactionStrategyKind::Hybrid
    }

    fn preserves_prefix(&self) -> bool {
        true
    }

    fn apply(
        &self,
        messages: &[Message],
        cfg: &AutoCompactionConfig,
        estimator: &dyn Estimator,
    ) -> (Vec<Message>, CompactionReport) {
        let before_tokens = estimate_tokens(estimator, messages);
        let target_tokens = hybrid_target_tokens(messages, cfg, estimator);

        let (pruned, prune_report) = ToolOutputPruneStrategy.apply(messages, cfg, estimator);
        if prune_report.after_tokens <= target_tokens {
            return (pruned, prune_report);
        }

        let (slid, slid_report) = RecencySlidingStrategy.apply(&pruned, cfg, estimator);
        if slid_report.after_tokens <= target_tokens {
            let mut report = slid_report;
            report.escalated = true;
            report.pruned_tool_outputs = prune_report.pruned_tool_outputs;
            report.before_tokens = before_tokens;
            report.saved_tokens = before_tokens.saturating_sub(report.after_tokens);
            return (slid, report);
        }

        let (overview, overview_report) = FullOverviewSummaryStrategy.apply(&slid, cfg, estimator);
        let mut report = overview_report;
        report.escalated = true;
        report.pruned_tool_outputs = prune_report.pruned_tool_outputs;
        report.before_tokens = before_tokens;
        report.saved_tokens = before_tokens.saturating_sub(report.after_tokens);
        (overview, report)
    }
}

/// Derives the absolute target for the given message list. When the caller
/// supplies an explicit `context_window` the controller rewrites
/// `trigger_ratio` to `before / context_window` so this recovers the real
/// window; without one, the window is implied as `before / trigger_ratio`.
fn hybrid_target_tokens(
    messages: &[Message],
    cfg: &AutoCompactionConfig,
    estimator: &dyn Estimator,
) -> usize {
    let normalized = cfg.normalized();
    let before = estimate_tokens(estimator, messages);
    if before == 0 || normalized.trigger_ratio <= 0.0 {
        return 0;
    }
    let implied_window = before as f64 / normalized.trigger_ratio;
    (implied_window * normalized.target_ratio).floor() as usize
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

pub struct AutoCompactionController {
    config: AutoCompactionConfig,
    strategy: Box<dyn CompactionStrategy>,
}

impl AutoCompactionController {
    pub fn new(config: AutoCompactionConfig) -> Self {
        let config = config.normalized();
        let strategy: Box<dyn CompactionStrategy> = match config.strategy {
            CompactionStrategyKind::ToolOutputPrune => Box::new(ToolOutputPruneStrategy::new()),
            CompactionStrategyKind::RecencySliding => Box::new(RecencySlidingStrategy::new()),
            CompactionStrategyKind::FullOverviewSummary => {
                Box::new(FullOverviewSummaryStrategy::new())
            }
            CompactionStrategyKind::Hybrid => Box::new(HybridCompactionStrategy::new()),
        };
        Self { config, strategy }
    }

    pub const fn config(&self) -> &AutoCompactionConfig {
        &self.config
    }

    pub fn strategy(&self) -> &dyn CompactionStrategy {
        self.strategy.as_ref()
    }

    pub fn strategy_kind(&self) -> CompactionStrategyKind {
        self.strategy.kind()
    }

    pub fn should_compact(&self, used_tokens: usize, context_window: usize) -> bool {
        if !self.config.enabled || context_window == 0 {
            return false;
        }
        used_tokens >= self.config.trigger_tokens(context_window)
    }

    /// Cache-aware compaction gate.
    ///
    /// Returns `None` when no compaction is due. Otherwise runs compaction and
    /// marks the report's `cache_invalidated` flag when the cached prefix was
    /// disturbed.
    ///
    /// Deferral: once the trigger ratio is crossed, compaction is deferred
    /// while `current_turn` is within `min_turns_between_compactions` of
    /// `last_compaction_turn`, preserving the provider's KV prefix cache —
    /// unless usage has reached the hard ceiling ratio, at which point
    /// compaction is forced immediately.
    pub fn maybe_compact_with_epoch(
        &self,
        messages: &[Message],
        context_window: usize,
        estimator: &dyn Estimator,
        current_turn: usize,
        last_compaction_turn: Option<usize>,
    ) -> Option<(Vec<Message>, CompactionReport)> {
        if !self.config.enabled || context_window == 0 {
            return None;
        }
        let tokens = estimate_tokens(estimator, messages);
        if tokens < self.config.trigger_tokens(context_window) {
            return None;
        }

        let below_hard_ceiling = tokens < self.config.hard_ceiling_tokens(context_window);
        if below_hard_ceiling
            && let Some(last_turn) = last_compaction_turn
            && current_turn.saturating_sub(last_turn)
                < self.config.min_turns_between_compactions
        {
            return None;
        }

        let (compacted, mut report) = self.compact_with(messages, context_window, estimator);
        report.cache_invalidated = !report.prefix_preserved
            || report.dropped_messages > 0
            || report.pruned_tool_outputs > 0;
        Some((compacted, report))
    }

    pub fn compact(
        &self,
        messages: &[Message],
        context_window: usize,
    ) -> (Vec<Message>, CompactionReport) {
        let estimator = crate::estimator::HeuristicEstimator::new();
        self.compact_with(messages, context_window, &estimator)
    }

    /// Dispatches through the configured pluggable strategy with a caller
    /// supplied estimator. When `context_window` is nonzero the strategy sees
    /// a config whose `trigger_ratio` encodes that window (so Hybrid resolves
    /// the same target an explicit window would), while all other strategy
    /// parameters stay untouched.
    pub fn compact_with(
        &self,
        messages: &[Message],
        context_window: usize,
        estimator: &dyn Estimator,
    ) -> (Vec<Message>, CompactionReport) {
        let cfg = self.config.normalized();
        let before = estimate_tokens(estimator, messages);
        let effective_cfg = if context_window > 0 && before > 0 {
            let mut adjusted = cfg;
            let ratio = before as f64 / context_window as f64;
            if ratio.is_finite() && ratio > 0.0 {
                adjusted.trigger_ratio = ratio;
            }
            adjusted
        } else {
            cfg
        };
        self.strategy.apply(messages, &effective_cfg, estimator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulky_conversation() -> Vec<Message> {
        let mut messages = vec![
            Message::system("You are ZenForge."),
            Message::user("investigate the failing build"),
            Message::assistant_with_tool_calls(
                "checking",
                vec![zf_core::ToolCall {
                    call_id: "call_1".into(),
                    name: "shell".into(),
                    args: serde_json::json!({"cmd": "cargo test"}),
                }],
            ),
            Message::tool_result("call_1", "E".repeat(5000), false),
            Message::assistant("found the failure"),
        ];
        for i in 0..6 {
            messages.push(Message::user(format!("follow-up question {i}")));
            messages.push(Message::assistant(format!(
                "answer {i} with detail {}",
                "z".repeat(200)
            )));
        }
        messages
    }

    #[test]
    fn defaults_match_spec() {
        let cfg = AutoCompactionConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.trigger_ratio, 0.78);
        assert_eq!(cfg.target_ratio, 0.55);
        assert_eq!(cfg.strategy, CompactionStrategyKind::Hybrid);
        assert_eq!(cfg.keep_recent_turns, 4);
        assert_eq!(cfg.max_tool_output_chars, 400);
    }

    #[test]
    fn should_compact_threshold_boundaries() {
        let controller = AutoCompactionController::new(AutoCompactionConfig::default());
        assert!(!controller.should_compact(779, 1000));
        assert!(controller.should_compact(780, 1000));
        assert!(controller.should_compact(800, 1000));
        assert!(!controller.should_compact(900, 0));

        let disabled = AutoCompactionController::new(AutoCompactionConfig {
            enabled: false,
            ..AutoCompactionConfig::default()
        });
        assert!(!disabled.should_compact(999, 1000));
    }

    #[test]
    fn tool_output_prune_keeps_system_and_recent_turns() {
        let messages = bulky_conversation();
        let controller = AutoCompactionController::new(AutoCompactionConfig {
            strategy: CompactionStrategyKind::ToolOutputPrune,
            keep_recent_turns: 2,
            max_tool_output_chars: 200,
            ..AutoCompactionConfig::default()
        });
        let (out, report) = controller.compact(&messages, 1000);
        assert!(report.prefix_preserved);
        assert_eq!(out[0], messages[0]);
        assert_eq!(out.last().unwrap(), messages.last().unwrap());
        assert!(report.after_tokens < report.before_tokens);
        assert_eq!(report.pruned_tool_outputs, 1);
        assert!(report.saved_tokens > 0);
        let pruned = out
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("tool message retained");
        assert!(pruned.content.contains(TOOL_OUTPUT_PRUNED_MARKER));
        assert!(pruned.content.contains("chars omitted]"));
    }

    #[test]
    fn recency_sliding_keeps_recent_and_condenses_middle() {
        let messages = bulky_conversation();
        let controller = AutoCompactionController::new(AutoCompactionConfig {
            strategy: CompactionStrategyKind::RecencySliding,
            keep_recent_turns: 2,
            ..AutoCompactionConfig::default()
        });
        let (out, report) = controller.compact(&messages, 1000);
        assert!(!report.prefix_preserved);
        assert_eq!(report.strategy_used, CompactionStrategyKind::RecencySliding);
        assert!(report.dropped_messages > 0);
        assert_eq!(out[0], messages[0]);
        assert_eq!(out.last().unwrap(), messages.last().unwrap());
        let marker = out
            .iter()
            .find(|m| m.content.contains("older context condensed"))
            .expect("condensed marker present");
        assert!(marker.content.contains("messages omitted"));
        assert!(out.len() < messages.len());
    }

    #[test]
    fn full_overview_emits_structured_checkpoint() {
        let messages = vec![
            Message::system("sys"),
            Message::user("ship the release"),
            Message::assistant("planning"),
            Message::assistant_with_tool_calls(
                "running",
                vec![zf_core::ToolCall {
                    call_id: "call_9".into(),
                    name: "shell".into(),
                    args: serde_json::json!({}),
                }],
            ),
            Message::tool_result("call_9", "o".repeat(2000), false),
            Message::user("latest user ask"),
        ];
        let controller = AutoCompactionController::new(AutoCompactionConfig {
            strategy: CompactionStrategyKind::FullOverviewSummary,
            ..AutoCompactionConfig::default()
        });
        let (out, report) = controller.compact(&messages, 1000);
        assert_eq!(
            report.strategy_used,
            CompactionStrategyKind::FullOverviewSummary
        );
        assert_eq!(out[0].content, "sys");
        assert!(out[1].content.starts_with(OVERVIEW_HEADER));
        assert!(out[1].content.contains("- Goal: ship the release"));
        assert!(out[1].content.contains("Key Steps & Tools"));
        assert!(out[1].content.contains("Recent State"));
        assert_eq!(out.last().unwrap().content, "latest user ask");
        assert!(report.after_tokens < report.before_tokens);
    }

    #[test]
    fn hybrid_stays_on_prune_when_sufficient() {
        let messages = vec![
            Message::system("sys"),
            Message::user("run the tests"),
            Message::assistant_with_tool_calls(
                "running",
                vec![zf_core::ToolCall {
                    call_id: "call_1".into(),
                    name: "shell".into(),
                    args: serde_json::json!({}),
                }],
            ),
            Message::tool_result("call_1", "x".repeat(4000), false),
            Message::assistant("done"),
            Message::user("summarize"),
            Message::assistant("summarized"),
        ];
        let controller = AutoCompactionController::new(AutoCompactionConfig {
            keep_recent_turns: 1,
            max_tool_output_chars: 200,
            ..AutoCompactionConfig::default()
        });
        // Window 2000 => target 1100; before is ~1000 tokens but pruning the
        // old 4000-char tool result drops it to ~100, well under target, so
        // the hybrid pipeline stops at Strategy A.
        let (out, report) = controller.compact(&messages, 2000);
        assert_eq!(
            report.strategy_used,
            CompactionStrategyKind::ToolOutputPrune
        );
        assert!(!report.escalated);
        assert_eq!(report.pruned_tool_outputs, 1);
        assert!(report.after_tokens < report.before_tokens);
        assert_eq!(out.len(), messages.len());
        assert_eq!(out[0], messages[0]);
        assert_eq!(out.last().unwrap(), messages.last().unwrap());
    }

    #[test]
    fn hybrid_escalates_when_target_not_met() {
        let bulky = bulky_conversation();
        let controller = AutoCompactionController::new(AutoCompactionConfig {
            strategy: CompactionStrategyKind::Hybrid,
            keep_recent_turns: 1,
            max_tool_output_chars: 200,
            target_ratio: 0.2,
            ..AutoCompactionConfig::default()
        });
        let (out, report) = controller.compact(&bulky, 100);
        assert!(report.escalated);
        assert!(out.len() < bulky.len());
        assert!(report.after_tokens < report.before_tokens);
        assert!(matches!(
            report.strategy_used,
            CompactionStrategyKind::RecencySliding | CompactionStrategyKind::FullOverviewSummary
        ));
    }

    #[test]
    fn hybrid_reaches_full_overview_under_extreme_pressure() {
        let bulky = bulky_conversation();
        let controller = AutoCompactionController::new(AutoCompactionConfig {
            strategy: CompactionStrategyKind::Hybrid,
            keep_recent_turns: 6,
            max_tool_output_chars: 200,
            target_ratio: 0.2,
            ..AutoCompactionConfig::default()
        });
        let (out, report) = controller.compact(&bulky, 100);
        assert!(report.escalated);
        assert_eq!(
            report.strategy_used,
            CompactionStrategyKind::FullOverviewSummary
        );
        assert!(out.iter().any(|m| m.content.starts_with(OVERVIEW_HEADER)));
        assert!(report.after_tokens < report.before_tokens);
    }

    #[test]
    fn ratios_are_clamped_and_config_round_trips() {
        let cfg = AutoCompactionConfig {
            trigger_ratio: 5.0,
            target_ratio: 0.0,
            ..AutoCompactionConfig::default()
        };
        let normalized = cfg.normalized();
        assert_eq!(normalized.trigger_ratio, MAX_TRIGGER_RATIO);
        assert_eq!(normalized.target_ratio, MIN_TARGET_RATIO);

        let cfg = AutoCompactionConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AutoCompactionConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg, back);
        assert_eq!(
            serde_json::to_string(&CompactionStrategyKind::Hybrid).unwrap(),
            "\"hybrid\""
        );
        assert_eq!(
            serde_json::to_string(&CompactionStrategyKind::ToolOutputPrune).unwrap(),
            "\"tool_output_prune\""
        );
    }

    #[test]
    fn epoch_leaves_new_config_fields_at_defaults() {
        let cfg = AutoCompactionConfig::default();
        assert_eq!(cfg.min_turns_between_compactions, 3);
        assert_eq!(cfg.hard_ceiling_ratio, 0.92);
    }

    #[test]
    fn epoch_defers_compaction_between_trigger_and_hard_ceiling() {
        let messages = bulky_conversation();
        let estimator = crate::estimator::HeuristicEstimator::new();
        let tokens = estimate_tokens(&estimator, &messages);
        // A context window where `tokens` sits strictly between the trigger
        // (0.78) and the hard ceiling (0.92).
        let context_window = (tokens as f64 / 0.85) as usize;

        let controller = AutoCompactionController::new(AutoCompactionConfig::default());

        // Within the epoch window: defer to keep the KV prefix cache.
        let deferred = controller.maybe_compact_with_epoch(
            &messages,
            context_window,
            &estimator,
            /* current_turn */ 2,
            Some(0),
        );
        assert!(
            deferred.is_none(),
            "must defer compaction inside min_turns_between_compactions"
        );

        // Past the epoch window: compaction runs.
        let fired = controller.maybe_compact_with_epoch(
            &messages,
            context_window,
            &estimator,
            /* current_turn */ 3,
            Some(0),
        );
        assert!(fired.is_some(), "must compact once the epoch expires");
    }

    #[test]
    fn epoch_forces_compaction_at_or_above_hard_ceiling() {
        let messages = bulky_conversation();
        let estimator = crate::estimator::HeuristicEstimator::new();
        let tokens = estimate_tokens(&estimator, &messages);
        // Context window putting `tokens` at/above the 0.92 hard ceiling.
        let context_window = (tokens as f64 / 0.95) as usize;
        assert!(
            tokens >= controller_hard_ceiling(&context_window),
            "test setup: tokens must be at/above the hard ceiling"
        );

        let controller = AutoCompactionController::new(AutoCompactionConfig::default());
        let forced = controller.maybe_compact_with_epoch(
            &messages,
            context_window,
            &estimator,
            /* current_turn */ 1,
            Some(0),
        );
        let (_, report) = forced.expect("hard ceiling must force immediate compaction");
        assert!(
            report.cache_invalidated,
            "compaction below the prefix-preserving strategy that prunes/drops marks cache invalidated"
        );
    }

    fn controller_hard_ceiling(context_window: &usize) -> usize {
        AutoCompactionConfig::default().hard_ceiling_tokens(*context_window)
    }

    #[test]
    fn epoch_returns_none_below_trigger() {
        let messages = bulky_conversation();
        let estimator = crate::estimator::HeuristicEstimator::new();
        let tokens = estimate_tokens(&estimator, &messages);
        // Context window large enough that tokens stay below the trigger.
        let context_window = tokens * 4;
        let controller = AutoCompactionController::new(AutoCompactionConfig::default());
        let result =
            controller.maybe_compact_with_epoch(&messages, context_window, &estimator, 5, None);
        assert!(result.is_none());
    }
}
