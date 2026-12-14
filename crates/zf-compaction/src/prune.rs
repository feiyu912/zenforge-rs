use zf_core::{Message, Role};

use crate::policy::PrunePolicy;

/// Fragment every pruning marker carries, used to recognize already-pruned
/// text in persisted histories.
pub const PRUNE_MARKER_FRAGMENT: &str = "characters omitted by context compaction";

/// Aggregate effect of one pruning pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneStats {
    /// Number of tool-result messages rewritten.
    pub pruned: usize,
    /// Total Unicode scalar values removed.
    pub chars_removed: u64,
}

/// Deterministically shrinks oversized tool results by keeping a head and
/// tail budget around an explicit omission marker. Inputs are copied, never
/// mutated; non-tool messages and tool results below the threshold pass
/// through unchanged.
pub fn prune_tool_results(
    messages: &[Message],
    policy: &PrunePolicy,
) -> (Vec<Message>, PruneStats) {
    let mut stats = PruneStats::default();
    if !policy.enabled {
        return (messages.to_vec(), stats);
    }
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        if message.role != Role::Tool {
            out.push(message.clone());
            continue;
        }
        let (pruned, changed) = prune_one(message, policy);
        if changed {
            stats.pruned += 1;
            let before = message.content.chars().count() as u64;
            let after = pruned.content.chars().count() as u64;
            stats.chars_removed += before.saturating_sub(after);
        }
        out.push(pruned);
    }
    (out, stats)
}

fn prune_one(message: &Message, policy: &PrunePolicy) -> (Message, bool) {
    let runes: Vec<char> = message.content.chars().collect();
    if runes.len() <= policy.threshold_chars {
        return (message.clone(), false);
    }
    let head: String = runes[..policy.head_chars].iter().collect();
    let tail: String = runes[runes.len() - policy.tail_chars..].iter().collect();
    let omitted = runes.len() - policy.head_chars - policy.tail_chars;
    let mut pruned = message.clone();
    pruned.content = format!(
        "{head}\n... [{omitted} characters omitted by context compaction; the durable checkpoint retains this pruned form] ...\n{tail}"
    );
    (pruned, true)
}

/// Whether text already carries a compaction pruning marker.
pub fn has_prune_marker(text: &str) -> bool {
    text.contains(PRUNE_MARKER_FRAGMENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(output: &str) -> Message {
        Message::tool_result("call_1", output, false)
    }

    #[test]
    fn rewrites_only_oversized_tool_messages() {
        let policy = PrunePolicy {
            enabled: true,
            threshold_chars: 100,
            head_chars: 20,
            tail_chars: 10,
        };
        let big = "x".repeat(200);
        let messages = vec![
            Message::user("keep me"),
            tool(&big),
            tool("small output"),
            Message::assistant("keep me too"),
        ];

        let (pruned, stats) = prune_tool_results(&messages, &policy);
        assert_eq!(stats.pruned, 1);
        assert!(stats.chars_removed > 0);
        assert_eq!(pruned[0].content, "keep me");
        assert_eq!(pruned[2].content, "small output");
        assert_eq!(pruned[3].content, "keep me too");

        let content = &pruned[1].content;
        assert!(content.starts_with(&"x".repeat(20)));
        assert!(content.ends_with(&"x".repeat(10)));
        assert!(has_prune_marker(content));

        // The input is untouched.
        assert_eq!(messages[1].content, big);
    }

    #[test]
    fn disabled_policy_passes_through() {
        let messages = vec![tool(&"x".repeat(500))];
        let (pruned, stats) = prune_tool_results(&messages, &PrunePolicy::default());
        assert_eq!(stats, PruneStats::default());
        assert_eq!(pruned[0].content, messages[0].content);
    }

    #[test]
    fn pruning_counts_runes_not_bytes() {
        let policy = PrunePolicy {
            enabled: true,
            threshold_chars: 4,
            head_chars: 1,
            tail_chars: 1,
        };
        let text = "日本語テキスト".repeat(20);
        let (pruned, stats) = prune_tool_results(&[tool(&text)], &policy);
        assert_eq!(stats.pruned, 1);
        assert!(stats.chars_removed > 0);
        assert!(pruned[0].content.starts_with('日'));
        assert!(pruned[0].content.ends_with('ト'));
        assert!(has_prune_marker(&pruned[0].content));
        assert!(pruned[0].content.chars().count() < text.chars().count());
    }
}
