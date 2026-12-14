//! Small text helpers shared by request and finding rendering.
//!
//! Every bounded renderer goes through these, so a large diff cannot crowd
//! out the task and a multi-line issue cannot break an injected instruction.

/// Flattens text to one whitespace-normalised line.
pub(crate) fn single_line(text: &str) -> String {
    text.replace('\n', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Truncates to `limit` bytes on a character boundary and marks the cut.
pub(crate) fn clip(text: &str, limit: usize) -> String {
    if limit == 0 || text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated]", &text[..end])
}

/// The last `n` values, or all of them when `n` is zero or too large.
pub(crate) fn last_n(values: &[String], n: usize) -> &[String] {
    if n == 0 || values.len() <= n {
        return values;
    }
    &values[values.len() - n..]
}

/// Removes duplicates while keeping first-seen order.
pub(crate) fn dedupe(values: &[String]) -> Vec<&str> {
    let mut seen = std::collections::HashSet::with_capacity(values.len());
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        if seen.insert(value.as_str()) {
            out.push(value.as_str());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_flattens_and_collapses_whitespace() {
        assert_eq!(single_line("a\nb\t c  d\n"), "a b c d");
        assert_eq!(single_line("  "), "");
    }

    #[test]
    fn clip_marks_truncation_and_respects_char_boundaries() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("abcdef", 3), "abc\n[truncated]");
        // A multi-byte character at the boundary must not panic or split.
        let text = "éééé";
        let clipped = clip(text, 3);
        assert!(clipped.starts_with("é"));
        assert!(clipped.ends_with("[truncated]"));
        assert_eq!(clip(text, 0), text);
    }

    #[test]
    fn last_n_keeps_the_tail_and_tolerates_zero() {
        let values = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(last_n(&values, 2), ["b", "c"]);
        assert_eq!(last_n(&values, 0).len(), 3);
        assert_eq!(last_n(&values, 99).len(), 3);
    }

    #[test]
    fn dedupe_keeps_first_seen_order() {
        let values = vec!["/a".to_string(), "/b".to_string(), "/a".to_string()];
        assert_eq!(dedupe(&values), ["/a", "/b"]);
    }
}
