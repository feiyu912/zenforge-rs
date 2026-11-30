use serde::{Deserialize, Serialize};

/// Provider-reported token usage for one model call.
///
/// This is the billing truth a host records next to the heuristic
/// [`compaction`] estimates: `input_tokens` is the whole prompt (including
/// any cached prefix), `output_tokens` the generated completion, and
/// `cached_tokens` the cached *subset* of `input_tokens`. Providers that do
/// not report caching leave it zero.
///
/// [`compaction`]: ../zf_compaction/index.html
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cached_tokens: u64,
}

impl TokenUsage {
    pub const fn new(input_tokens: u64, output_tokens: u64, cached_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            cached_tokens,
        }
    }

    /// Total tokens billed for the call (`input + output`).
    pub const fn total(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Folds another call's usage into this running total.
    pub fn merge(&mut self, other: TokenUsage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(other.cached_tokens);
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_omits_zero_cached() {
        let usage = TokenUsage::new(11, 7, 0);
        let line = serde_json::to_string(&usage).unwrap();
        assert!(!line.contains("cached_tokens"), "{line}");
        assert_eq!(serde_json::from_str::<TokenUsage>(&line).unwrap(), usage);

        let cached = TokenUsage::new(100, 20, 64);
        let line = serde_json::to_string(&cached).unwrap();
        assert!(line.contains("\"cached_tokens\":64"), "{line}");
        assert_eq!(serde_json::from_str::<TokenUsage>(&line).unwrap(), cached);
    }

    #[test]
    fn missing_fields_default_to_zero() {
        let usage: TokenUsage = serde_json::from_str("{}").unwrap();
        assert_eq!(usage, TokenUsage::default());
        assert_eq!(usage.total(), 0);
    }

    #[test]
    fn total_and_merge_saturate() {
        let mut usage = TokenUsage::new(10, 5, 3);
        assert_eq!(usage.total(), 15);
        usage.merge(TokenUsage::new(4, 2, 1));
        assert_eq!(usage, TokenUsage::new(14, 7, 4));

        let mut maxed = TokenUsage::new(u64::MAX, 1, 0);
        maxed.merge(TokenUsage::new(1, 1, 0));
        assert_eq!(maxed.input_tokens, u64::MAX);
        assert_eq!(maxed.total(), u64::MAX);
    }
}
