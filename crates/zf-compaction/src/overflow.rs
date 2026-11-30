use zf_core::ZfError;

/// Conservative substrings that identify a canonical provider
/// context-overflow failure across OpenAI- and Anthropic-compatible
/// endpoints.
pub const OVERFLOW_MARKERS: [&str; 7] = [
    "context_length_exceeded",
    "maximum context length",
    "prompt is too long",
    "context window",
    "input is too long",
    "too many tokens",
    "reduce the length",
];

/// Whether a model-call failure is a canonical context-window overflow that
/// compaction can recover from.
///
/// A provider error that carries an HTTP status is only an overflow when the
/// status is 400 or 413; untyped in-stream errors are matched conservatively
/// by message text.
pub fn is_overflow_error(error: &ZfError) -> bool {
    let ZfError::Model(message) = error else {
        return false;
    };
    if let Some(status) = http_status(message)
        && status != 400
        && status != 413
    {
        return false;
    }
    text_is_overflow(message)
}

/// Whether free-form text names a context overflow.
pub fn text_is_overflow(text: &str) -> bool {
    let lower = text.to_lowercase();
    OVERFLOW_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// Extracts the status code from the provider error prefix `... HTTP 400: ...`.
fn http_status(text: &str) -> Option<u16> {
    let start = text.find("HTTP ")? + "HTTP ".len();
    let rest = &text[start..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.len() != 3 {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_canonical_overflows() {
        let openai = ZfError::Model(
            "openai returned HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\",\
             \"message\":\"This model's maximum context length is 8192 tokens\"}}"
                .into(),
        );
        assert!(is_overflow_error(&openai));

        let anthropic = ZfError::Model(
            "anthropic returned HTTP 400: prompt is too long: 250000 tokens > 200000 maximum"
                .into(),
        );
        assert!(is_overflow_error(&anthropic));

        let in_stream = ZfError::Model(
            "openai provider error (invalid_request_error): Please reduce the length of the messages or completion".into(),
        );
        assert!(is_overflow_error(&in_stream));
    }

    #[test]
    fn rejects_non_overflow_failures() {
        let rate_limited =
            ZfError::Model("openai returned HTTP 429: context_length_exceeded lookalike".into());
        assert!(!is_overflow_error(&rate_limited));

        let unrelated = ZfError::Model("openai returned HTTP 400: invalid tool schema".into());
        assert!(!is_overflow_error(&unrelated));

        assert!(!is_overflow_error(&ZfError::Model(
            "connection refused".into()
        )));
        assert!(!is_overflow_error(&ZfError::Io(std::io::Error::other(
            "disk"
        ))));
    }

    #[test]
    fn parses_only_a_three_digit_status() {
        assert_eq!(http_status("HTTP 413: too large"), Some(413));
        assert_eq!(http_status("HTTP 4130: nope"), None);
        assert_eq!(http_status("no status here"), None);
    }
}
