//! Run-scoped, redaction-respecting recoverable evidence reader tool.
//!
//! When context compaction prunes a large historical tool result, the pruned
//! marker embeds `call_id=<id>`. The model can call `read_evidence` with that
//! `call_id` plus an optional character `offset` and `limit` to retrieve a
//! bounded slice of the persisted, already-redacted `Event::ToolResult` from
//! the run's [`EventLog`], without ever reading across runs or bypassing
//! redaction.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Event, Result, RunId, ZfError};
use zf_store::EventLog;
use zf_tools::Tool;

pub const READ_EVIDENCE_TOOL_NAME: &str = "read_evidence";
const DEFAULT_SLICE_LIMIT: usize = 4_000;
const MAX_SLICE_LIMIT: usize = 16_000;

/// Read-only tool bound to a single `run_id` and its durable [`EventLog`].
pub struct ReadEvidenceTool {
    run_id: RunId,
    events: Arc<dyn EventLog>,
}

impl ReadEvidenceTool {
    pub fn new(run_id: RunId, events: Arc<dyn EventLog>) -> Self {
        Self { run_id, events }
    }
}

#[async_trait]
impl Tool for ReadEvidenceTool {
    fn name(&self) -> &str {
        READ_EVIDENCE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Read a bounded slice of a previously pruned tool result from this run's redacted EventLog by `call_id`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "call_id": {
                    "type": "string",
                    "description": "The tool call_id referenced in a compaction pruning marker."
                },
                "offset": {
                    "type": "integer",
                    "description": "Character offset to start reading from (default 0)."
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum characters to return (default 4000, max 16000)."
                }
            },
            "required": ["call_id"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let call_id = args
            .get("call_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("read_evidence requires non-empty `call_id`".into()))?;
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_SLICE_LIMIT)
            .clamp(1, MAX_SLICE_LIMIT);

        let records = self.events.read_all(&self.run_id).await?;
        let found = records.into_iter().rev().find_map(|rec| match rec.event {
            Event::ToolResult {
                call_id: cid,
                output,
                is_error,
            } if cid == call_id => Some((rec.seq, output, is_error)),
            _ => None,
        });

        let Some((seq, output, is_error)) = found else {
            return Err(ZfError::Tool(format!(
                "no persisted tool result found in run {} for call_id `{call_id}`",
                self.run_id
            )));
        };

        let chars: Vec<char> = output.chars().collect();
        let total_chars = chars.len();
        let start = offset.min(total_chars);
        let end = start.saturating_add(limit).min(total_chars);
        let slice: String = chars[start..end].iter().collect();

        serde_json::to_string(&json!({
            "run_id": self.run_id.0.as_str(),
            "call_id": call_id,
            "event_seq": seq,
            "is_error": is_error,
            "redacted": true,
            "offset": start,
            "returned_chars": end.saturating_sub(start),
            "total_chars": total_chars,
            "has_more": end < total_chars,
            "content": slice,
        }))
        .map_err(|e| ZfError::Tool(format!("failed to serialize evidence slice: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use zf_core::EventRecord;
    use zf_store::JsonlEventLog;

    #[tokio::test]
    async fn recovers_bounded_slice_scoped_to_own_run() {
        let dir = tempfile::tempdir().unwrap();
        let log: Arc<dyn EventLog> = Arc::new(JsonlEventLog::new(dir.path()));
        let run_a = RunId::new();
        let run_b = RunId::new();

        log.append(
            &run_a,
            &EventRecord {
                seq: 7,
                ts: Utc::now(),
                event: Event::ToolResult {
                    call_id: "call_42".into(),
                    output: "HEADER_0123456789_FOOTER".into(),
                    is_error: false,
                },
            },
        )
        .await
        .unwrap();

        let tool_a = ReadEvidenceTool::new(run_a.clone(), Arc::clone(&log));
        let raw = tool_a
            .call(json!({"call_id": "call_42", "offset": 7, "limit": 10}))
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["content"], "0123456789");
        assert_eq!(parsed["event_seq"], 7);
        assert_eq!(parsed["has_more"], true);
        assert_eq!(parsed["redacted"], true);

        // Cross-run isolation: run_b cannot read run_a's evidence.
        let tool_b = ReadEvidenceTool::new(run_b, log);
        assert!(tool_b.call(json!({"call_id": "call_42"})).await.is_err());
    }
}
