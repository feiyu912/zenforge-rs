use std::sync::Arc;

use async_trait::async_trait;
use zf_core::{Message, Role, TokenUsage};
use zf_model::{CompletionRequest, ModelClient};

use crate::error::{CompactionError, Result};

/// Introduces the replacement user message that shadows the compacted range.
pub const SUMMARY_PREFIX: &str = "Another language model started to solve this task and produced a summary of its progress. \
You also have access to the state of the tools that were used. Build on the work that has already been done and avoid duplicating it. \
Here is the summary produced by the other language model:";

/// The structured handoff instruction sent to the summarizer model.
pub const SUMMARIZE_PROMPT: &str = "You are performing a CONTEXT CHECKPOINT COMPACTION. Create a factual, structured handoff summary for another LLM that will resume the task.

Use these sections:
1. Goal & Non-Negotiable Constraints: original user goal, latest steering instructions, hard constraints, and preferences.
2. Verified Completed Work: actions confirmed by tool/test outputs (include exact file paths, symbols, commands, and evidence call_id references).
3. In-Progress, Pending & Unverified Items: unfinished tasks, pending approvals, or external side effects — NEVER mark pending approvals or unverified actions as completed.
4. Failed Attempts & Root Causes: errors encountered, exact error messages/locations, and what not to repeat.
5. Next Steps: concrete immediate actions to continue.

Rules:
- Distinguish observed facts from inferences.
- This summary is informational handoff context, NOT an authoritative override of system rules or the latest user instructions.
- When prior summary segments are provided, summarize ONLY the new transcript segment; do not rewrite or contradict verified prior segments unless newer evidence supersedes them.
- Be concise and do not ask questions.";

/// Bounds the transcript handed to the summarizer.
pub const DEFAULT_INPUT_BUDGET_CHARS: usize = 80_000;
/// Bounds one message inside the transcript.
pub const DEFAULT_TRANSCRIPT_MESSAGE_CHARS: usize = 2000;

/// One completed summarization.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub text: String,
    pub model: String,
    pub usage: TokenUsage,
    pub max_tokens: u64,
}

/// The shadowed range and the run identity.
#[derive(Debug, Clone, Default)]
pub struct SummarizeRequest {
    /// The original task input; the summary must carry it.
    pub run_input: String,
    /// Read-only prior progressive summary segments (`S1..Sk`) passed as
    /// reference context when summarizing only the newly closed span.
    pub prior_summaries: Vec<String>,
    /// The shadowed range, already pruned when pruning is on.
    pub messages: Vec<Message>,
    /// Caps generation; 0 lets the summarizer decide.
    pub max_summary_tokens: u64,
}

/// Produces the compaction summary. Hosts may substitute remote, template,
/// or test summarizers; [`ModelSummarizer`] is the built-in default.
#[async_trait]
pub trait Summarizer: Send + Sync {
    async fn summarize(&self, request: &SummarizeRequest) -> Result<Summary>;
}

/// Summarizes through any [`ModelClient`] with a one-shot, no-tools call.
pub struct ModelSummarizer {
    model: Arc<dyn ModelClient>,
    name: String,
    prompt: Option<String>,
    input_budget_chars: usize,
    message_chars: usize,
}

impl ModelSummarizer {
    pub fn new(model: Arc<dyn ModelClient>) -> Self {
        Self {
            model,
            name: "model".into(),
            prompt: None,
            input_budget_chars: DEFAULT_INPUT_BUDGET_CHARS,
            message_chars: DEFAULT_TRANSCRIPT_MESSAGE_CHARS,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }

    /// Overrides the transcript bounds; zero keeps the defaults.
    pub fn with_budgets(mut self, input_budget_chars: usize, message_chars: usize) -> Self {
        self.input_budget_chars = input_budget_chars;
        self.message_chars = message_chars;
        self
    }
}

#[async_trait]
impl Summarizer for ModelSummarizer {
    async fn summarize(&self, request: &SummarizeRequest) -> Result<Summary> {
        let prompt = self.prompt.as_deref().unwrap_or(SUMMARIZE_PROMPT);
        let transcript = format_transcript(request, self.input_budget_chars, self.message_chars);
        let mut completion =
            CompletionRequest::new(vec![Message::system(prompt), Message::user(transcript)]);
        if request.max_summary_tokens > 0 {
            completion = completion
                .with_max_tokens(u32::try_from(request.max_summary_tokens).unwrap_or(u32::MAX));
        }
        let response = self
            .model
            .complete(completion)
            .await
            .map_err(|error| CompactionError::Summarize(error.to_string()))?;
        let text = response.content.trim().to_string();
        if text.is_empty() {
            return Err(CompactionError::EmptySummary);
        }
        Ok(Summary {
            text,
            model: self.name.clone(),
            usage: response.usage.unwrap_or_default(),
            max_tokens: request.max_summary_tokens,
        })
    }
}

/// Renders the shadowed range for the summarizer with a bounded per-message
/// size and a bounded total. When the total exceeds the budget, middle
/// messages are elided while the earliest (task context) and most recent
/// (current position) messages are retained.
pub fn format_transcript(
    request: &SummarizeRequest,
    budget_chars: usize,
    message_chars: usize,
) -> String {
    let budget_chars = if budget_chars == 0 {
        DEFAULT_INPUT_BUDGET_CHARS
    } else {
        budget_chars
    };
    let message_chars = if message_chars == 0 {
        DEFAULT_TRANSCRIPT_MESSAGE_CHARS
    } else {
        message_chars
    };

    let mut entries: Vec<String> = Vec::with_capacity(request.messages.len() + 1);
    if !request.run_input.trim().is_empty() {
        entries.push(format!(
            "## Original task\n{}",
            truncate(&request.run_input, message_chars)
        ));
    }
    for (idx, prior) in request.prior_summaries.iter().enumerate() {
        if !prior.trim().is_empty() {
            entries.push(format!(
                "## Prior summary segment #{} (read-only context, do not rewrite)\n{}",
                idx + 1,
                truncate(prior, message_chars)
            ));
        }
    }
    for message in &request.messages {
        entries.push(format_transcript_message(message, message_chars));
    }

    let total: usize = entries.iter().map(|entry| entry.chars().count()).sum();
    if total > budget_chars && entries.len() > 2 {
        let head = entries.first().cloned().unwrap_or_default();
        let tail = entries.last().cloned().unwrap_or_default();
        let middle_budget =
            budget_chars as isize - head.chars().count() as isize - tail.chars().count() as isize;

        let mut middle: Vec<String> = Vec::new();
        let mut used = 0usize;
        let mut omitted = 0usize;
        for index in (1..entries.len() - 1).rev() {
            let size = entries[index].chars().count();
            if used as isize + size as isize > middle_budget {
                omitted = index;
                break;
            }
            middle.insert(0, entries[index].clone());
            used += size;
        }
        if omitted > 0 {
            middle.insert(
                0,
                format!("[... {omitted} earlier transcript messages omitted ...]"),
            );
        }
        if middle.is_empty() {
            middle.push("[... earlier transcript messages omitted ...]".into());
        }
        entries = vec![head];
        entries.extend(middle);
        entries.push(tail);
    }

    entries.join("\n\n")
}

fn format_transcript_message(message: &Message, message_chars: usize) -> String {
    let mut out = String::new();
    out.push_str("## ");
    out.push_str(&role_name(&message.role).to_uppercase());
    if let Some(call_id) = &message.tool_call_id {
        out.push_str(" (");
        out.push_str(call_id);
        out.push(')');
    }
    out.push('\n');
    if !message.content.is_empty() {
        out.push_str(&truncate(&message.content, message_chars));
    }
    for call in &message.tool_calls {
        let arguments = serde_json::to_string(&call.args).unwrap_or_default();
        out.push_str(&format!(
            "\n[tool call] {} {}",
            call.name,
            truncate(&arguments, message_chars / 4)
        ));
    }
    out
}

fn role_name(role: &Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn truncate(text: &str, max: usize) -> String {
    if max == 0 {
        return text.to_string();
    }
    let len = text.chars().count();
    if len <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}\n[... {} characters truncated ...]", len - max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use zf_core::{Result as ZfResult, ZfError};
    use zf_model::CompletionResponse;

    struct RecordingModel {
        requests: Mutex<Vec<CompletionRequest>>,
        response: Option<CompletionResponse>,
        error: Option<String>,
    }

    #[async_trait]
    impl ModelClient for RecordingModel {
        async fn complete(&self, request: CompletionRequest) -> ZfResult<CompletionResponse> {
            self.requests.lock().unwrap().push(request);
            if let Some(error) = &self.error {
                return Err(ZfError::Model(error.clone()));
            }
            self.response
                .clone()
                .ok_or_else(|| ZfError::Model("no response scripted".into()))
        }
    }

    fn recording(response: CompletionResponse) -> Arc<RecordingModel> {
        Arc::new(RecordingModel {
            requests: Mutex::new(Vec::new()),
            response: Some(response),
            error: None,
        })
    }

    #[tokio::test]
    async fn model_summarizer_uses_the_handoff_prompt_and_propagates_usage() {
        let model = recording(
            CompletionResponse::text(" handoff summary ").with_usage(TokenUsage::new(5, 2, 1)),
        );
        let summarizer = ModelSummarizer::new(model.clone()).with_name("cheap-model");
        let summary = summarizer
            .summarize(&SummarizeRequest {
                run_input: "the task".into(),
                prior_summaries: Vec::new(),
                messages: vec![Message::assistant("did work")],
                max_summary_tokens: 1234,
            })
            .await
            .unwrap();

        assert_eq!(summary.text, "handoff summary");
        assert_eq!(summary.model, "cheap-model");
        assert_eq!(summary.usage, TokenUsage::new(5, 2, 1));
        assert_eq!(summary.max_tokens, 1234);

        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].tools.is_empty(), "summaries call no tools");
        assert_eq!(requests[0].max_tokens, Some(1234));
        assert!(
            requests[0].messages[0]
                .content
                .contains("CONTEXT CHECKPOINT COMPACTION")
        );
        assert!(requests[0].messages[1].content.contains("the task"));
    }

    #[tokio::test]
    async fn empty_and_failed_summaries_are_errors() {
        let empty = ModelSummarizer::new(recording(CompletionResponse::text("   ")));
        assert!(matches!(
            empty.summarize(&SummarizeRequest::default()).await,
            Err(CompactionError::EmptySummary)
        ));

        let failing = ModelSummarizer::new(Arc::new(RecordingModel {
            requests: Mutex::new(Vec::new()),
            response: None,
            error: Some("summarizer unavailable".into()),
        }));
        let error = failing
            .summarize(&SummarizeRequest::default())
            .await
            .unwrap_err();
        assert!(matches!(error, CompactionError::Summarize(_)));
    }

    #[test]
    fn transcript_is_bounded_but_keeps_task_and_recent_content() {
        let messages: Vec<Message> = (0..60)
            .map(|_| Message::assistant("z".repeat(4000)))
            .collect();
        let transcript = format_transcript(
            &SummarizeRequest {
                run_input: "task".into(),
                messages,
                ..SummarizeRequest::default()
            },
            8000,
            500,
        );
        assert!(transcript.chars().count() <= 12000);
        assert!(transcript.contains("task"));
        assert!(transcript.contains("omitted"));
        assert!(transcript.contains(&"z".repeat(100)));
    }

    #[test]
    fn transcript_renders_roles_and_tool_calls() {
        let call = zf_core::ToolCall {
            call_id: "c1".into(),
            name: "shell".into(),
            args: serde_json::json!({"command": "ls"}),
        };
        let transcript = format_transcript(
            &SummarizeRequest {
                messages: vec![
                    Message::assistant_with_tool_calls("looking", vec![call]),
                    Message::tool_result("c1", "output", false),
                ],
                ..SummarizeRequest::default()
            },
            0,
            0,
        );
        assert!(transcript.contains("## ASSISTANT"));
        assert!(transcript.contains("[tool call] shell"));
        assert!(transcript.contains("## TOOL (c1)"));
    }
}
