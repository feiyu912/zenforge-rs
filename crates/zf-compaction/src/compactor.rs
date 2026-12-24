use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zf_core::{Message, Role, TokenUsage, ToolSpec};

use crate::error::{CompactionError, Result};
use crate::estimator::{Estimator, HeuristicEstimator};
use crate::policy::{Policy, Pressure, evaluate};
use crate::prune::{PruneStats, prune_tool_results};
use crate::summarizer::{SUMMARY_PREFIX, SummarizeRequest, Summarizer, Summary};

/// Classifies why one compaction ran, so replay explains every shadowed
/// range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Automatic step-boundary compaction at the threshold.
    Pressure,
    /// Recovery after a provider context-overflow error.
    Overflow,
    /// An explicit host- or command-triggered compaction.
    Manual,
}

impl Reason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Reason::Pressure => "pressure",
            Reason::Overflow => "overflow",
            Reason::Manual => "manual",
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Reason {
    type Err = CompactionError;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "pressure" => Ok(Reason::Pressure),
            "overflow" => Ok(Reason::Overflow),
            "manual" => Ok(Reason::Manual),
            other => Err(CompactionError::InvalidReason(other.to_string())),
        }
    }
}

/// Durable provenance for one compaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionRecord {
    pub id: String,
    pub step: u32,
    pub reason: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
    pub shadowed_count: usize,
    pub pruned_results: usize,
    pub chars_removed: u64,
    pub summarizer_model: String,
    pub summary_usage: TokenUsage,
    pub created_at: DateTime<Utc>,
}

/// One compaction invocation.
#[derive(Debug, Clone)]
pub struct CompactRequest {
    /// Pre-assigned identity so callers can emit lifecycle events before
    /// invoking [`Compactor::compact`]; empty generates a new id.
    pub id: Option<String>,
    /// The owning run, recorded for correlation.
    pub run_id: String,
    /// The original task input; the summary must carry it.
    pub run_input: String,
    pub step: u32,
    pub reason: Reason,
    pub messages: Vec<Message>,
}

/// The rewritten message list plus durable provenance.
#[derive(Debug, Clone)]
pub struct CompactResult {
    /// The complete replacement history: one summary user message followed
    /// by the retained recent context.
    pub messages: Vec<Message>,
    pub record: CompactionRecord,
    pub summary: Summary,
    /// The model-free pruning applied to the shadowed range.
    pub prune: PruneStats,
    /// Conversation-only estimates.
    pub tokens_before: u64,
    pub tokens_after: u64,
}

/// Assembles a [`Compactor`]. The policy is validated with defaults; a
/// summarizer is required because compaction cannot shadow a range safely
/// without one.
#[derive(Clone)]
pub struct Config {
    pub policy: Policy,
    pub summarizer: Option<Arc<dyn Summarizer>>,
    pub estimator: Option<Arc<dyn Estimator>>,
}

/// Executes context compaction over a run's message history. It is
/// stateless between calls; durable provenance lives in the returned
/// [`CompactionRecord`] that the caller persists in run state.
pub struct Compactor {
    policy: Policy,
    summarizer: Arc<dyn Summarizer>,
    estimator: Arc<dyn Estimator>,
}

impl Compactor {
    /// Validates the configuration and returns a ready compactor.
    pub fn new(config: Config) -> Result<Self> {
        let policy = config.policy.with_defaults()?;
        let Some(summarizer) = config.summarizer else {
            return Err(CompactionError::MissingSummarizer);
        };
        let estimator = config
            .estimator
            .unwrap_or_else(|| Arc::new(HeuristicEstimator::new()));
        Ok(Self {
            policy,
            summarizer,
            estimator,
        })
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    pub fn estimator(&self) -> &dyn Estimator {
        self.estimator.as_ref()
    }

    /// Measures pressure for one prospective model request.
    pub fn evaluate(
        &self,
        system_tokens: u64,
        tools: &[ToolSpec],
        messages: &[Message],
    ) -> Pressure {
        evaluate(
            &self.policy,
            self.estimator.as_ref(),
            system_tokens,
            tools,
            messages,
        )
    }

    /// Applies the model-free tool-result pruner to a complete history. It
    /// runs before summarization, so a pruning pass alone can bring a run
    /// back under the pressure threshold. Inputs are copied, never mutated.
    pub fn prune(&self, messages: &[Message]) -> (Vec<Message>, PruneStats) {
        prune_tool_results(messages, &self.policy.prune)
    }

    /// The index of the first retained message under the configured
    /// retention budget. The boundary never splits an assistant tool-call
    /// turn from its tool results.
    pub fn retain_boundary(&self, messages: &[Message]) -> usize {
        self.retain_boundary_with(messages, self.policy.retain_budget())
    }

    fn retain_boundary_with(&self, messages: &[Message], budget: u64) -> usize {
        if messages.is_empty() {
            return 0;
        }
        let mut boundary = messages.len();
        let mut accumulated = 0u64;
        for index in (0..messages.len()).rev() {
            let cost = self
                .estimator
                .estimate_messages(&messages[index..index + 1]);
            if accumulated + cost > budget && boundary < messages.len() {
                break;
            }
            accumulated += cost;
            boundary = index;
        }
        while boundary > 0 && boundary < messages.len() && messages[boundary].role == Role::Tool {
            boundary -= 1;
        }
        boundary
    }

    /// Shadows the oldest messages outside the recent-context budget and
    /// replaces them with one summary user message. Overflow recovery
    /// bypasses the retention budget and keeps only the newest well-formed
    /// turn group.
    pub async fn compact(&self, request: CompactRequest) -> Result<CompactResult> {
        if request.messages.is_empty() {
            return Err(CompactionError::NothingToCompact);
        }
        let (pruned, prune_stats) = prune_tool_results(&request.messages, &self.policy.prune);
        let budget = if request.reason == Reason::Overflow {
            0
        } else {
            self.policy.retain_budget()
        };
        let boundary = self.retain_boundary_with(&pruned, budget);
        if boundary == 0 {
            return Err(CompactionError::NothingToCompact);
        }
        let shadowed = &pruned[..boundary];
        let retained = &pruned[boundary..];

        let summary = self
            .summarizer
            .summarize(&SummarizeRequest {
                run_input: request.run_input,
                prior_summaries: Vec::new(),
                messages: shadowed.to_vec(),
                max_summary_tokens: self.policy.max_summary_tokens,
            })
            .await?;

        let id = request
            .id
            .filter(|id| !id.is_empty())
            .unwrap_or_else(new_compaction_id);
        let mut out = Vec::with_capacity(retained.len() + 1);
        out.push(Message::user(format!(
            "{SUMMARY_PREFIX}\n\n{}",
            summary.text
        )));
        out.extend_from_slice(retained);

        let tokens_before = self.estimator.estimate_messages(&request.messages);
        let tokens_after = self.estimator.estimate_messages(&out);
        if tokens_after >= tokens_before {
            return Err(CompactionError::NoReduction {
                before: tokens_before,
                after: tokens_after,
            });
        }

        let record = CompactionRecord {
            id,
            step: request.step,
            reason: request.reason.as_str().to_string(),
            tokens_before,
            tokens_after,
            shadowed_count: shadowed.len(),
            pruned_results: prune_stats.pruned,
            chars_removed: prune_stats.chars_removed,
            summarizer_model: summary.model.clone(),
            summary_usage: summary.usage,
            created_at: Utc::now(),
        };
        Ok(CompactResult {
            messages: out,
            record,
            summary,
            prune: prune_stats,
            tokens_before,
            tokens_after,
        })
    }
}

/// A unique durable compaction identity.
pub fn new_compaction_id() -> String {
    let simple = Uuid::now_v7().simple().to_string();
    format!("cmpct_{}", &simple[..16])
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use zf_core::ToolCall;

    struct FixedSummarizer {
        summary: Summary,
        error: Option<String>,
        requests: Mutex<Vec<SummarizeRequest>>,
    }

    impl FixedSummarizer {
        fn new(text: &str) -> Arc<Self> {
            Arc::new(Self {
                summary: Summary {
                    text: text.into(),
                    model: "summarizer-model".into(),
                    usage: TokenUsage::new(11, 7, 0),
                    max_tokens: 8192,
                },
                error: None,
                requests: Mutex::new(Vec::new()),
            })
        }

        fn failing(message: &str) -> Arc<Self> {
            Arc::new(Self {
                summary: Summary {
                    text: String::new(),
                    model: String::new(),
                    usage: TokenUsage::default(),
                    max_tokens: 0,
                },
                error: Some(message.into()),
                requests: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl Summarizer for FixedSummarizer {
        async fn summarize(&self, request: &SummarizeRequest) -> Result<Summary> {
            self.requests.lock().unwrap().push(request.clone());
            if let Some(error) = &self.error {
                return Err(CompactionError::Summarize(error.clone()));
            }
            Ok(self.summary.clone())
        }
    }

    fn build_compactor(policy: Policy, summarizer: Arc<dyn Summarizer>) -> Compactor {
        Compactor::new(Config {
            policy,
            summarizer: Some(summarizer),
            estimator: None,
        })
        .unwrap()
    }

    fn tool_result(id: &str, content: &str) -> Message {
        Message::tool_result(id, content, false)
    }

    fn assistant_with_call(id: &str, name: &str) -> Message {
        Message::assistant_with_tool_calls(
            "working",
            vec![ToolCall {
                call_id: id.into(),
                name: name.into(),
                args: serde_json::json!({}),
            }],
        )
    }

    #[test]
    fn new_requires_a_summarizer_and_a_valid_policy() {
        assert!(matches!(
            Compactor::new(Config {
                policy: Policy::default(),
                summarizer: None,
                estimator: None,
            }),
            Err(CompactionError::MissingSummarizer)
        ));
        assert!(matches!(
            Compactor::new(Config {
                policy: Policy {
                    threshold_ratio: 2.0,
                    ..Policy::default()
                },
                summarizer: Some(FixedSummarizer::new("x")),
                estimator: None,
            }),
            Err(CompactionError::Policy(_))
        ));
    }

    #[test]
    fn retain_boundary_keeps_tool_pairs_together() {
        let compactor = build_compactor(
            Policy {
                context_window: 1000,
                retain_tokens: 60,
                ..Policy::default()
            },
            FixedSummarizer::new("summary"),
        );
        let messages = vec![
            Message::user("a".repeat(400)),
            assistant_with_call("call_1", "shell"),
            tool_result("call_1", &"b".repeat(80)),
            Message::assistant("c".repeat(80)),
        ];
        assert_eq!(compactor.retain_boundary(&messages), 1);

        let tight = build_compactor(
            Policy {
                context_window: 1000,
                retain_tokens: 50,
                ..Policy::default()
            },
            FixedSummarizer::new("summary"),
        );
        assert_eq!(tight.retain_boundary(&messages), 1);
        assert_eq!(compactor.retain_boundary(&[]), 0);
    }

    #[tokio::test]
    async fn compact_produces_replacement_and_record() {
        let summarizer = FixedSummarizer::new("did step one; next is step two");
        let compactor = build_compactor(
            Policy {
                context_window: 1000,
                retain_tokens: 40,
                prune: crate::policy::PrunePolicy {
                    enabled: true,
                    threshold_chars: 100,
                    head_chars: 20,
                    tail_chars: 10,
                },
                ..Policy::default()
            },
            summarizer.clone(),
        );
        let messages = vec![
            Message::user("original task"),
            assistant_with_call("call_1", "shell"),
            tool_result("call_1", &"x".repeat(400)),
            Message::assistant(format!("recent answer {}", "y".repeat(40))),
        ];

        let result = compactor
            .compact(CompactRequest {
                id: None,
                run_id: "run_1".into(),
                run_input: "original task".into(),
                step: 3,
                reason: Reason::Pressure,
                messages: messages.clone(),
            })
            .await
            .unwrap();

        assert_eq!(result.messages[0].role, Role::User);
        assert!(result.messages[0].content.starts_with(SUMMARY_PREFIX));
        assert!(result.messages[0].content.contains("did step one"));
        assert_eq!(
            result.messages.last().unwrap().content,
            messages.last().unwrap().content
        );
        assert!(result.record.id.starts_with("cmpct_"));
        assert_eq!(result.record.step, 3);
        assert_eq!(result.record.reason, "pressure");
        assert_eq!(result.record.shadowed_count, 3);
        assert_eq!(result.record.summarizer_model, "summarizer-model");
        assert_eq!(result.record.summary_usage, TokenUsage::new(11, 7, 0));
        assert_eq!(result.prune.pruned, 1);
        assert!(result.tokens_after < result.tokens_before);

        let requests = summarizer.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].run_input, "original task");
        assert!(crate::prune::has_prune_marker(
            &requests[0].messages[2].content
        ));

        // The retained history never starts with a dangling tool result.
        assert_ne!(result.messages[0].role, Role::Tool);
    }

    #[tokio::test]
    async fn compact_rejects_empty_and_non_reducing_histories() {
        let compactor = build_compactor(Policy::default(), FixedSummarizer::new("s"));
        assert!(matches!(
            compactor
                .compact(CompactRequest {
                    id: None,
                    run_id: "r".into(),
                    run_input: String::new(),
                    step: 0,
                    reason: Reason::Manual,
                    messages: Vec::new(),
                })
                .await,
            Err(CompactionError::NothingToCompact)
        ));

        // A summary longer than the original cannot reduce the estimate.
        let huge = build_compactor(Policy::default(), FixedSummarizer::new(&"s".repeat(10_000)));
        let error = huge
            .compact(CompactRequest {
                id: Some("cmpct_fixed".into()),
                run_id: "r".into(),
                run_input: "task".into(),
                step: 1,
                reason: Reason::Manual,
                messages: vec![Message::user("tiny"), Message::assistant("ok")],
            })
            .await
            .unwrap_err();
        assert!(matches!(error, CompactionError::NoReduction { .. }));
    }

    #[tokio::test]
    async fn compact_propagates_summarizer_failure() {
        let compactor = build_compactor(
            Policy {
                context_window: 1000,
                retain_tokens: 10,
                ..Policy::default()
            },
            FixedSummarizer::failing("summarizer unavailable"),
        );
        let error = compactor
            .compact(CompactRequest {
                id: None,
                run_id: "r".into(),
                run_input: String::new(),
                step: 0,
                reason: Reason::Pressure,
                messages: vec![Message::user("a".repeat(4000)), Message::assistant("ok")],
            })
            .await
            .unwrap_err();
        assert!(matches!(error, CompactionError::Summarize(_)));
    }

    #[test]
    fn reason_parses_and_renders() {
        for reason in [Reason::Pressure, Reason::Overflow, Reason::Manual] {
            assert_eq!(reason.as_str().parse::<Reason>().unwrap(), reason);
        }
        assert!(matches!(
            "bogus".parse::<Reason>(),
            Err(CompactionError::InvalidReason(_))
        ));
        assert_eq!(Reason::Overflow.to_string(), "overflow");
    }
}
