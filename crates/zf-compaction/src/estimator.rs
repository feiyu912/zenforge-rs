use zf_core::{Message, ToolSpec};

/// The fixed heuristic ratio used when no estimator is configured. It
/// matches the common four-characters-per-token rule of thumb.
pub const DEFAULT_CHARS_PER_TOKEN: u64 = 4;

/// Approximate per-message role/framing overhead, in tokens.
pub const MESSAGE_OVERHEAD_TOKENS: u64 = 4;

/// Heuristic token counts for request components. Pressure decisions use
/// these estimates; provider-reported usage remains the billing truth.
pub trait Estimator: Send + Sync {
    fn estimate_text(&self, text: &str) -> u64;
    fn estimate_messages(&self, messages: &[Message]) -> u64;
    fn estimate_tools(&self, tools: &[ToolSpec]) -> u64;
}

/// A deterministic, dependency-free estimator that prices text at a fixed
/// characters-per-token ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeuristicEstimator {
    pub chars_per_token: u64,
}

impl Default for HeuristicEstimator {
    fn default() -> Self {
        Self {
            chars_per_token: DEFAULT_CHARS_PER_TOKEN,
        }
    }
}

impl HeuristicEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    fn ratio(&self) -> u64 {
        if self.chars_per_token == 0 {
            DEFAULT_CHARS_PER_TOKEN
        } else {
            self.chars_per_token
        }
    }
}

impl Estimator for HeuristicEstimator {
    /// Prices one text value, counting Unicode scalar values (not bytes).
    fn estimate_text(&self, text: &str) -> u64 {
        if text.is_empty() {
            return 0;
        }
        let chars = text.chars().count() as u64;
        chars.div_ceil(self.ratio())
    }

    /// Prices conversation state, including tool-call arguments and a
    /// per-call framing overhead.
    fn estimate_messages(&self, messages: &[Message]) -> u64 {
        let mut total = 0u64;
        for message in messages {
            total += MESSAGE_OVERHEAD_TOKENS;
            total += self.estimate_text(&message.content);
            for call in &message.tool_calls {
                total += self.estimate_text(&call.name);
                let arguments = serde_json::to_string(&call.args).unwrap_or_default();
                total += self.estimate_text(&arguments);
                total += MESSAGE_OVERHEAD_TOKENS;
            }
        }
        total
    }

    /// Prices the tool declarations of one request.
    fn estimate_tools(&self, tools: &[ToolSpec]) -> u64 {
        let mut total = 0u64;
        for spec in tools {
            total += self.estimate_text(&spec.name);
            total += self.estimate_text(&spec.description);
            let schema = serde_json::to_string(&spec.parameters).unwrap_or_default();
            total += self.estimate_text(&schema);
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zf_core::{Message, ToolCall};

    #[test]
    fn text_is_rune_based_and_rounds_up() {
        let estimator = HeuristicEstimator::new();
        assert_eq!(estimator.estimate_text(&"abcd".repeat(10)), 10);
        assert_eq!(estimator.estimate_text("abcde"), 2);
        assert_eq!(estimator.estimate_text(""), 0);
        // Four multibyte runes are four runes, one token.
        assert_eq!(estimator.estimate_text("日本語文"), 1);
    }

    #[test]
    fn zero_ratio_falls_back_to_the_default() {
        let estimator = HeuristicEstimator { chars_per_token: 0 };
        assert_eq!(estimator.estimate_text(&"a".repeat(8)), 2);
    }

    #[test]
    fn messages_include_overhead_and_tool_arguments() {
        let estimator = HeuristicEstimator::new();
        let text = "a".repeat(40);
        assert_eq!(
            estimator.estimate_messages(&[Message::user(&text)]),
            10 + MESSAGE_OVERHEAD_TOKENS
        );

        let call = ToolCall {
            call_id: "c1".into(),
            name: "shell".into(),
            args: serde_json::json!({"command": "ls"}),
        };
        let with_call = Message::assistant_with_tool_calls("", vec![call]);
        // Empty content + overhead + name + arguments + call overhead.
        assert!(estimator.estimate_messages(&[with_call]) > MESSAGE_OVERHEAD_TOKENS);
    }

    #[test]
    fn tools_price_name_description_and_schema() {
        let estimator = HeuristicEstimator::new();
        let spec = ToolSpec {
            name: "tool".into(),
            description: "x".repeat(40),
            parameters: serde_json::json!({"type": "object"}),
        };
        assert!(estimator.estimate_tools(&[spec]) > 10);
    }
}
