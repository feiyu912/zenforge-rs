use zf_core::{Message, ToolSpec};

use crate::error::{CompactionError, Result};
use crate::estimator::Estimator;

/// Compact at 80% of the model window.
pub const DEFAULT_THRESHOLD_RATIO: f64 = 0.8;
/// Retain roughly 16% of the window as recent context.
pub const DEFAULT_RETAIN_RATIO: f64 = 0.16;
pub const DEFAULT_MAX_SUMMARY_TOKENS: u64 = 8192;
pub const DEFAULT_COMPACTION_RETRIES: u32 = 1;
pub const DEFAULT_MAX_OVERFLOW_RETRIES: u32 = 1;

pub const DEFAULT_PRUNE_THRESHOLD_CHARS: usize = 8192;
pub const DEFAULT_PRUNE_HEAD_CHARS: usize = 4096;
pub const DEFAULT_PRUNE_TAIL_CHARS: usize = 1024;

/// Configures model-free tool-result pruning inside the shadowed range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrunePolicy {
    pub enabled: bool,
    pub threshold_chars: usize,
    pub head_chars: usize,
    pub tail_chars: usize,
}

impl PrunePolicy {
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }
}

/// Configures when and how compaction runs. A zero-valued policy takes the
/// documented defaults through [`Policy::with_defaults`]; invalid
/// combinations fail closed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Policy {
    /// The model context window in tokens. Automatic pressure compaction
    /// requires a positive window.
    pub context_window: u64,
    /// Compact when the estimated request reaches this fraction of the
    /// window. Defaults to [`DEFAULT_THRESHOLD_RATIO`].
    pub threshold_ratio: f64,
    /// Recent-context budget as a fraction of the window. Mutually
    /// exclusive with [`Policy::retain_tokens`].
    pub retain_ratio: f64,
    /// Absolute recent-context budget in tokens.
    pub retain_tokens: u64,
    /// Caps summary generation.
    pub max_summary_tokens: u64,
    /// Extra compaction attempts while pressure stays above the threshold
    /// after one compaction.
    pub compaction_retries: u32,
    /// Bounds recovery attempts after a provider reports a canonical
    /// context overflow.
    pub max_overflow_retries: u32,
    /// Tool-result pruning of the shadowed range.
    pub prune: PrunePolicy,
}

impl Policy {
    /// Validates the policy and fills zero fields with defaults. Retain
    /// ratio and retain tokens are mutually exclusive.
    pub fn with_defaults(mut self) -> Result<Self> {
        if self.threshold_ratio == 0.0 {
            self.threshold_ratio = DEFAULT_THRESHOLD_RATIO;
        }
        if !(0.0..=1.0).contains(&self.threshold_ratio) {
            return Err(CompactionError::Policy(format!(
                "thresholdRatio {} must be in (0, 1]",
                self.threshold_ratio
            )));
        }
        if self.retain_ratio != 0.0 && self.retain_tokens != 0 {
            return Err(CompactionError::Policy(
                "retainRatio and retainTokens are mutually exclusive".into(),
            ));
        }
        if self.retain_ratio == 0.0 && self.retain_tokens == 0 {
            self.retain_ratio = DEFAULT_RETAIN_RATIO;
        }
        if self.retain_ratio < 0.0 || self.retain_ratio >= 1.0 {
            return Err(CompactionError::Policy(format!(
                "retainRatio {} must be in (0, 1)",
                self.retain_ratio
            )));
        }
        if self.max_summary_tokens == 0 {
            self.max_summary_tokens = DEFAULT_MAX_SUMMARY_TOKENS;
        }
        if self.compaction_retries == 0 {
            self.compaction_retries = DEFAULT_COMPACTION_RETRIES;
        }
        if self.max_overflow_retries == 0 {
            self.max_overflow_retries = DEFAULT_MAX_OVERFLOW_RETRIES;
        }
        if self.prune.enabled {
            if self.prune.threshold_chars == 0 {
                self.prune.threshold_chars = DEFAULT_PRUNE_THRESHOLD_CHARS;
            }
            if self.prune.head_chars == 0 {
                self.prune.head_chars = DEFAULT_PRUNE_HEAD_CHARS;
            }
            if self.prune.tail_chars == 0 {
                self.prune.tail_chars = DEFAULT_PRUNE_TAIL_CHARS;
            }
            if self.prune.head_chars + self.prune.tail_chars >= self.prune.threshold_chars {
                return Err(CompactionError::Policy(format!(
                    "prune head {} + tail {} must be below threshold {}",
                    self.prune.head_chars, self.prune.tail_chars, self.prune.threshold_chars
                )));
            }
        }
        Ok(self)
    }

    /// The recent-context budget in tokens.
    pub fn retain_budget(&self) -> u64 {
        if self.retain_tokens > 0 {
            self.retain_tokens
        } else {
            (self.context_window as f64 * self.retain_ratio) as u64
        }
    }

    /// The estimated request size that triggers compaction.
    pub fn threshold_tokens(&self) -> u64 {
        (self.context_window as f64 * self.threshold_ratio) as u64
    }
}

/// One context-window measurement of a prospective model request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pressure {
    /// The configured model context window; 0 when unset.
    pub window_tokens: u64,
    /// The heuristic estimate of the whole request: system material, tool
    /// declarations, and conversation messages.
    pub estimated: u64,
    /// The conversation-only component of [`Pressure::estimated`].
    pub messages_tokens: u64,
    /// `estimated / window_tokens`; 0 when no window is configured.
    pub ratio: f64,
    /// The configured compaction threshold ratio.
    pub threshold: f64,
    /// Whether automatic compaction must run before the next model call.
    pub should_compact: bool,
}

/// Measures one prospective model request against the policy. Without a
/// positive [`Policy::context_window`] no automatic compaction is ever due;
/// forced compaction (overflow recovery, manual) remains available.
pub fn evaluate(
    policy: &Policy,
    estimator: &dyn Estimator,
    system_tokens: u64,
    tools: &[ToolSpec],
    messages: &[Message],
) -> Pressure {
    let messages_tokens = estimator.estimate_messages(messages);
    let estimated = system_tokens + estimator.estimate_tools(tools) + messages_tokens;
    let mut pressure = Pressure {
        window_tokens: policy.context_window,
        estimated,
        messages_tokens,
        ratio: 0.0,
        threshold: policy.threshold_ratio,
        should_compact: false,
    };
    if policy.context_window > 0 {
        pressure.ratio = estimated as f64 / policy.context_window as f64;
        pressure.should_compact = estimated >= policy.threshold_tokens();
    }
    pressure
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimator::HeuristicEstimator;

    #[test]
    fn defaults_match_reference_values() {
        let policy = Policy {
            context_window: 1000,
            ..Policy::default()
        }
        .with_defaults()
        .unwrap();
        assert_eq!(policy.threshold_ratio, DEFAULT_THRESHOLD_RATIO);
        assert_eq!(policy.retain_ratio, DEFAULT_RETAIN_RATIO);
        assert_eq!(policy.max_summary_tokens, DEFAULT_MAX_SUMMARY_TOKENS);
        assert_eq!(policy.compaction_retries, DEFAULT_COMPACTION_RETRIES);
        assert_eq!(policy.max_overflow_retries, DEFAULT_MAX_OVERFLOW_RETRIES);
        assert_eq!(policy.retain_budget(), 160);
        assert_eq!(policy.threshold_tokens(), 800);
    }

    #[test]
    fn rejects_invalid_combinations() {
        let cases = [
            Policy {
                threshold_ratio: 1.5,
                ..Policy::default()
            },
            Policy {
                threshold_ratio: -0.2,
                ..Policy::default()
            },
            Policy {
                retain_ratio: 0.2,
                retain_tokens: 10,
                ..Policy::default()
            },
            Policy {
                retain_ratio: 1.0,
                context_window: 100,
                ..Policy::default()
            },
            Policy {
                prune: PrunePolicy {
                    enabled: true,
                    threshold_chars: 100,
                    head_chars: 60,
                    tail_chars: 60,
                },
                ..Policy::default()
            },
        ];
        for policy in cases {
            assert!(
                policy.clone().with_defaults().is_err(),
                "accepted {policy:?}"
            );
        }
    }

    #[test]
    fn explicit_retain_tokens_win_over_ratio() {
        let policy = Policy {
            context_window: 1000,
            retain_tokens: 500,
            threshold_ratio: 0.9,
            ..Policy::default()
        }
        .with_defaults()
        .unwrap();
        assert_eq!(policy.retain_budget(), 500);
    }

    #[test]
    fn prune_defaults_are_filled_only_when_enabled() {
        let policy = Policy {
            prune: PrunePolicy {
                enabled: true,
                ..PrunePolicy::default()
            },
            ..Policy::default()
        }
        .with_defaults()
        .unwrap();
        assert_eq!(policy.prune.threshold_chars, DEFAULT_PRUNE_THRESHOLD_CHARS);
        assert_eq!(policy.prune.head_chars, DEFAULT_PRUNE_HEAD_CHARS);
        assert_eq!(policy.prune.tail_chars, DEFAULT_PRUNE_TAIL_CHARS);
    }

    #[test]
    fn evaluate_respects_window_and_threshold() {
        let estimator = HeuristicEstimator::new();
        let policy = Policy {
            context_window: 100,
            ..Policy::default()
        }
        .with_defaults()
        .unwrap();

        let small = evaluate(
            &policy,
            &estimator,
            0,
            &[],
            &[Message::user("a".repeat(40))],
        );
        assert!(!small.should_compact);
        assert_eq!(small.window_tokens, 100);
        assert!(small.messages_tokens > 0);

        let big = evaluate(
            &policy,
            &estimator,
            10,
            &[],
            &[Message::user("a".repeat(4000))],
        );
        assert!(big.should_compact);
        assert!(big.ratio > 0.0);
        assert_eq!(big.threshold, DEFAULT_THRESHOLD_RATIO);

        let windowless = evaluate(
            &Policy::default(),
            &estimator,
            0,
            &[],
            &[Message::user("a".repeat(4000))],
        );
        assert!(!windowless.should_compact);
        assert_eq!(windowless.ratio, 0.0);
    }
}
