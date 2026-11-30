//! Terminal-safe, UTF-8-bounded session titles.
//!
//! Hostile control sequences (OSC/CSI/ESC, C0/C1 controls, bidi and
//! directional marks) are stripped, whitespace collapses to single spaces,
//! and the result is truncated on rune boundaries to a byte budget. Titles
//! are log-only metadata; they never enter the model surface.

/// The deterministic fallback keeps the first eight words.
pub const DEFAULT_FALLBACK_MAX_WORDS: usize = 8;
/// ... within 64 bytes.
pub const DEFAULT_FALLBACK_MAX_BYTES: usize = 64;
/// An explicit title is accepted up to 200 bytes.
pub const DEFAULT_MAX_TITLE_BYTES: usize = 200;

/// Strips escape sequences, control characters, and directional controls,
/// collapses whitespace to single spaces, and trims.
pub fn clean(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut stripped = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < chars.len() {
        let current = chars[index];

        if current == '\u{1b}' {
            match chars.get(index + 1).copied() {
                // OSC: consume until BEL, ST (ESC \) or the end.
                Some(']') => {
                    index += 2;
                    while index < chars.len() {
                        if chars[index] == '\u{7}' {
                            index += 1;
                            break;
                        }
                        if chars[index] == '\u{1b}' && chars.get(index + 1) == Some(&'\\') {
                            index += 2;
                            break;
                        }
                        index += 1;
                    }
                }
                // CSI: parameters, intermediates, then one final byte.
                Some('[') => {
                    index += 2;
                    while index < chars.len() && is_csi_parameter_or_intermediate(chars[index]) {
                        index += 1;
                    }
                    if index < chars.len() {
                        index += 1;
                    }
                }
                // Two-character ESC sequence.
                Some(next) if ('\u{40}'..='\u{5f}').contains(&next) => index += 2,
                _ => index += 1,
            }
            continue;
        }

        // The C1 CSI introducer behaves like ESC '['.
        if current == '\u{9b}' {
            index += 1;
            while index < chars.len() && is_csi_parameter_or_intermediate(chars[index]) {
                index += 1;
            }
            if index < chars.len() {
                index += 1;
            }
            continue;
        }

        if is_control(current) || is_directional(current) {
            index += 1;
            continue;
        }

        stripped.push(current);
        index += 1;
    }

    let mut collapsed = String::with_capacity(stripped.len());
    let mut last_was_space = false;
    for character in stripped.chars() {
        if character.is_whitespace() {
            if !last_was_space {
                collapsed.push(' ');
                last_was_space = true;
            }
        } else {
            collapsed.push(character);
            last_was_space = false;
        }
    }
    collapsed.trim().to_string()
}

/// Returns the longest leading rune prefix within `max_bytes`.
pub fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if max_bytes == 0 || input.len() <= max_bytes {
        return input.to_string();
    }
    let mut used = 0usize;
    let mut out = String::with_capacity(max_bytes);
    for character in input.chars() {
        let size = character.len_utf8();
        if used + size > max_bytes {
            break;
        }
        out.push(character);
        used += size;
    }
    out
}

/// Returns one terminal-safe title line within `max_bytes`.
pub fn normalize(input: &str, max_bytes: usize) -> String {
    truncate_utf8(&clean(input), max_bytes)
        .trim_end_matches(' ')
        .to_string()
}

/// Derives the deterministic first-prompt title: the first `max_words`
/// whitespace-delimited words of the cleaned text, within `max_bytes`.
pub fn fallback(input: &str, max_words: usize, max_bytes: usize) -> String {
    let max_words = if max_words == 0 {
        DEFAULT_FALLBACK_MAX_WORDS
    } else {
        max_words
    };
    let max_bytes = if max_bytes == 0 {
        DEFAULT_FALLBACK_MAX_BYTES
    } else {
        max_bytes
    };
    let cleaned = clean(input);
    let words: Vec<&str> = cleaned.split_whitespace().take(max_words).collect();
    truncate_utf8(&words.join(" "), max_bytes)
        .trim_end_matches(' ')
        .to_string()
}

fn is_csi_parameter_or_intermediate(character: char) -> bool {
    ('\u{20}'..='\u{2f}').contains(&character) || ('\u{30}'..='\u{3f}').contains(&character)
}

fn is_control(character: char) -> bool {
    matches!(
        character as u32,
        0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f..=0x9f
    )
}

fn is_directional(character: char) -> bool {
    matches!(
        character as u32,
        0x200b | 0x200e | 0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f | 0xfeff
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_strips_control_sequences_and_collapses_whitespace() {
        let input =
            "\u{1b}]0;window title\u{7}Fix\u{1b}[31m the\u{1b}[0m\n\n  bug\u{202e} \t now\0 ";
        let cleaned = clean(input);
        assert_eq!(cleaned, "Fix the bug now");
        assert!(!cleaned.contains(['\u{1b}', '\u{7}', '\0']));
    }

    #[test]
    fn clean_removes_directional_controls() {
        assert_eq!(
            clean("safe\u{202e}reversed\u{2066}isolate\u{2069}end\u{feff}"),
            "safereversedisolateend"
        );
    }

    #[test]
    fn fallback_caps_words_and_bytes() {
        assert_eq!(
            fallback(
                "one two three four five six seven eight nine ten",
                8,
                DEFAULT_FALLBACK_MAX_BYTES
            ),
            "one two three four five six seven eight"
        );

        let long = "é".repeat(100);
        let title = fallback(&long, 8, 5);
        assert!(title.len() <= 5);
        assert_eq!(title, "éé");
    }

    #[test]
    fn fallback_of_empty_input_is_empty() {
        assert_eq!(
            fallback(
                "\u{1b}[2J\u{7}   \n",
                DEFAULT_FALLBACK_MAX_WORDS,
                DEFAULT_FALLBACK_MAX_BYTES
            ),
            ""
        );
    }

    #[test]
    fn normalize_rejects_effectively_empty_titles() {
        assert_eq!(
            normalize(
                "\u{1b}]0;title\u{7}\u{202e}\u{200b}  ",
                DEFAULT_MAX_TITLE_BYTES
            ),
            ""
        );
        assert_eq!(
            normalize("  A real title  ", DEFAULT_MAX_TITLE_BYTES),
            "A real title"
        );
    }

    #[test]
    fn truncate_keeps_rune_boundaries() {
        assert_eq!(truncate_utf8("日本語テキスト", 7), "日本");
        assert_eq!(truncate_utf8("short", 100), "short");
        assert_eq!(truncate_utf8("日本語", 4), "日");
    }

    #[test]
    fn documented_defaults_do_not_drift() {
        assert_eq!(DEFAULT_FALLBACK_MAX_WORDS, 8);
        assert_eq!(DEFAULT_FALLBACK_MAX_BYTES, 64);
        assert_eq!(DEFAULT_MAX_TITLE_BYTES, 200);
    }
}
