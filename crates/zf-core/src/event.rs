use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::RunId;
use crate::message::{Message, ToolCall};
use crate::usage::TokenUsage;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    RunStarted {
        run_id: RunId,
        prompt: String,
    },
    RunResumed {
        run_id: RunId,
        from_seq: u64,
    },
    ModelRequest {
        messages: Vec<Message>,
    },
    ModelResponse {
        content: String,
        tool_calls: Vec<ToolCall>,
        /// Provider-reported token usage for this call, when the provider
        /// included it in the response.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TokenUsage>,
    },
    /// One incremental slice of an assistant message that is still arriving.
    ///
    /// Streamed runs append these between [`Event::ModelRequest`] and the
    /// final [`Event::ModelResponse`], which keeps carrying the assembled
    /// content and tool calls.
    ModelDelta {
        content: String,
    },
    /// One incremental slice of the model's hidden reasoning (thinking)
    /// stream, kept separate from [`Event::ModelDelta`] so clients can render
    /// it as its own live trace and never mix it into the assistant answer.
    ReasoningDelta {
        content: String,
    },
    ToolCall {
        call_id: String,
        name: String,
        args: serde_json::Value,
    },
    ToolResult {
        call_id: String,
        output: String,
        is_error: bool,
    },
    RunCompleted {
        content: String,
    },
    RunFailed {
        error: String,
    },
    RunCancelled {
        run_id: RunId,
    },
    RunForked {
        run_id: RunId,
        parent_run_id: RunId,
        parent_seq: u64,
    },
    /// Mid-run human-in-the-loop steering message injected while the run is
    /// still executing.
    UserSteered {
        run_id: RunId,
        message: String,
    },
    /// The run's conversation was compacted: the oldest messages were
    /// shadowed by one summary message. `reason` is `pressure`, `overflow`
    /// or `manual`.
    ContextCompacted {
        id: String,
        reason: String,
        step: u32,
        tokens_before: u64,
        tokens_after: u64,
        shadowed_messages: usize,
        pruned_results: usize,
    },
}

impl Event {
    pub fn type_name(&self) -> &'static str {
        match self {
            Event::RunStarted { .. } => "run_started",
            Event::RunResumed { .. } => "run_resumed",
            Event::ModelRequest { .. } => "model_request",
            Event::ModelResponse { .. } => "model_response",
            Event::ModelDelta { .. } => "model_delta",
            Event::ReasoningDelta { .. } => "reasoning_delta",
            Event::ToolCall { .. } => "tool_call",
            Event::ToolResult { .. } => "tool_result",
            Event::RunCompleted { .. } => "run_completed",
            Event::RunFailed { .. } => "run_failed",
            Event::RunCancelled { .. } => "run_cancelled",
            Event::RunForked { .. } => "run_forked",
            Event::UserSteered { .. } => "user_steered",
            Event::ContextCompacted { .. } => "context_compacted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    pub seq: u64,
    pub ts: DateTime<Utc>,
    #[serde(flatten)]
    pub event: Event,
}

impl EventRecord {
    pub fn new(seq: u64, event: Event) -> Self {
        Self {
            seq,
            ts: Utc::now(),
            event,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::RunId;

    #[test]
    fn event_record_roundtrips_as_flat_json() {
        let record = EventRecord {
            seq: 7,
            ts: Utc::now(),
            event: Event::ToolResult {
                call_id: "c1".into(),
                output: "ok".into(),
                is_error: false,
            },
        };
        let line = serde_json::to_string(&record).unwrap();
        assert!(line.contains("\"type\":\"tool_result\""));
        assert!(line.contains("\"seq\":7"));
        let back: EventRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, record);
    }

    #[test]
    fn run_forked_roundtrips_with_lineage() {
        let parent = RunId::new();
        let record = EventRecord::new(
            0,
            Event::RunForked {
                run_id: RunId::new(),
                parent_run_id: parent,
                parent_seq: 3,
            },
        );
        assert_eq!(record.event.type_name(), "run_forked");
        let back: EventRecord =
            serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
        assert_eq!(back, record);
    }

    #[test]
    fn run_started_carries_run_id_and_type_name() {
        let id = RunId::new();
        let record = EventRecord::new(
            1,
            Event::RunStarted {
                run_id: id.clone(),
                prompt: "hi".into(),
            },
        );
        assert_eq!(record.event.type_name(), "run_started");
        let back: EventRecord =
            serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
        match back.event {
            Event::RunStarted { run_id, .. } => assert_eq!(run_id, id),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn run_cancelled_roundtrips_with_run_id() {
        let id = RunId::new();
        let record = EventRecord::new(2, Event::RunCancelled { run_id: id.clone() });
        assert_eq!(record.event.type_name(), "run_cancelled");

        let line = serde_json::to_string(&record).unwrap();
        assert!(line.contains("\"type\":\"run_cancelled\""));

        let back: EventRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, record);
        match back.event {
            Event::RunCancelled { run_id } => assert_eq!(run_id, id),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn model_delta_roundtrips_with_type_name() {
        let record = EventRecord::new(
            4,
            Event::ModelDelta {
                content: "partial".into(),
            },
        );
        assert_eq!(record.event.type_name(), "model_delta");

        let line = serde_json::to_string(&record).unwrap();
        assert!(line.contains("\"type\":\"model_delta\""));
        assert!(line.contains("\"content\":\"partial\""));

        let back: EventRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, record);
        match back.event {
            Event::ModelDelta { content } => assert_eq!(content, "partial"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn reasoning_delta_roundtrips_with_type_name() {
        let record = EventRecord::new(
            9,
            Event::ReasoningDelta {
                content: "thinking...".into(),
            },
        );
        assert_eq!(record.event.type_name(), "reasoning_delta");

        let line = serde_json::to_string(&record).unwrap();
        assert!(line.contains("\"type\":\"reasoning_delta\""));
        assert!(line.contains("\"content\":\"thinking...\""));

        let back: EventRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, record);
        match back.event {
            Event::ReasoningDelta { content } => assert_eq!(content, "thinking..."),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn run_resumed_roundtrips_with_from_seq() {
        let id = RunId::new();
        let record = EventRecord::new(
            5,
            Event::RunResumed {
                run_id: id.clone(),
                from_seq: 4,
            },
        );
        assert_eq!(record.event.type_name(), "run_resumed");

        let line = serde_json::to_string(&record).unwrap();
        assert!(line.contains("\"type\":\"run_resumed\""));
        assert!(line.contains("\"from_seq\":4"));

        let back: EventRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, record);
        match back.event {
            Event::RunResumed { run_id, from_seq } => {
                assert_eq!(run_id, id);
                assert_eq!(from_seq, 4);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn context_compacted_roundtrips_with_stats() {
        let record = EventRecord::new(
            6,
            Event::ContextCompacted {
                id: "cmpct_1".into(),
                reason: "pressure".into(),
                step: 2,
                tokens_before: 900,
                tokens_after: 120,
                shadowed_messages: 7,
                pruned_results: 1,
            },
        );
        assert_eq!(record.event.type_name(), "context_compacted");

        let line = serde_json::to_string(&record).unwrap();
        assert!(line.contains("\"type\":\"context_compacted\""));
        assert!(line.contains("\"tokens_before\":900"));
        assert!(line.contains("\"shadowed_messages\":7"));

        let back: EventRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, record);
    }

    #[test]
    fn model_response_usage_is_optional_and_omitted_when_absent() {
        let without = EventRecord::new(
            7,
            Event::ModelResponse {
                content: "hi".into(),
                tool_calls: Vec::new(),
                usage: None,
            },
        );
        let line = serde_json::to_string(&without).unwrap();
        assert!(!line.contains("usage"), "{line}");
        assert_eq!(serde_json::from_str::<EventRecord>(&line).unwrap(), without);

        let with = EventRecord::new(
            8,
            Event::ModelResponse {
                content: "hi".into(),
                tool_calls: Vec::new(),
                usage: Some(crate::TokenUsage::new(10, 4, 2)),
            },
        );
        let back: EventRecord =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back, with);
    }
}
