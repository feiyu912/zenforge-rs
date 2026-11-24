//! Conservative "plain command" detection.
//!
//! [`parse_plain`] accepts a command line only when a POSIX shell would hand
//! the words to a single program unchanged: no pipelines, lists, redirections,
//! command substitution, globbing, brace or tilde expansion, and no comment.
//! Quoting is honoured, so metacharacters inside single or double quotes do not
//! reject the command (except `$` and backticks, which a double-quoted string
//! still expands).
//!
//! The check is a hand-written quote-aware scan followed by [`shell_words`]
//! tokenisation; nothing is expanded. Anything outside the accepted subset
//! returns `None` so callers can fail closed or escalate to approval.

/// Characters that, unquoted, mean the command is not a single simple command.
const UNQUOTED_REJECT: &[char] = &[
    ';', '&', '|', '<', '>', '(', ')', '{', '}', '$', '`', '\n', '\r', '*', '?', '[',
];

/// Split `command` on unquoted single `|` characters.
///
/// `||` (logical OR) is treated as a separator too, but
/// [`split_pipeline`] reports it so callers can distinguish a real pipeline
/// from two sequential commands.
pub(crate) fn split_pipeline(command: &str) -> (Vec<String>, Vec<bool>) {
    let mut segments = Vec::new();
    let mut is_pipe = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if !in_single => {
                current.push(c);
                escaped = true;
            }
            '\'' if !in_double => {
                in_single = !in_single;
                current.push(c);
            }
            '"' if !in_single => {
                in_double = !in_double;
                current.push(c);
            }
            '|' if !in_single && !in_double => {
                segments.push(std::mem::take(&mut current));
                let single = chars.peek() != Some(&'|');
                if !single {
                    chars.next();
                }
                is_pipe.push(single);
            }
            _ => current.push(c),
        }
    }
    segments.push(current);
    (segments, is_pipe)
}

/// Split one pipeline segment into words, tolerating unbalanced quotes.
pub(crate) fn split_words(text: &str) -> Vec<String> {
    match shell_words::split(text) {
        Ok(words) => words,
        Err(_) => text.split_whitespace().map(str::to_owned).collect(),
    }
}

/// Return the last path component of a program word, lowercased.
pub(crate) fn program_basename(word: &str) -> String {
    let base = word.rsplit('/').next().unwrap_or(word);
    base.to_ascii_lowercase()
}

/// Quote-aware scan for unquoted control characters that can bypass checks.
pub(crate) fn has_control_chars(command: &str) -> bool {
    command
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
}

/// Parse `command` as one simple command.
///
/// Returns the `shell_words` tokens when the command contains no shell
/// metacharacters, expansions, or rewrites outside quotes; `None` otherwise.
pub fn parse_plain(command: &str) -> Option<Vec<String>> {
    if command.trim().is_empty() {
        return None;
    }
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut word_start = true;
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if escaped {
            escaped = false;
            word_start = false;
            i += 1;
            continue;
        }
        if c == '\\' && !in_single {
            // `\ ` / `\<tab>` outside double quotes alters word splitting.
            if !in_double && chars.get(i + 1).is_some_and(|n| *n == ' ' || *n == '\t') {
                return None;
            }
            escaped = true;
            i += 1;
            continue;
        }
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '$' || c == '`' {
                // Still expanded inside double quotes.
                return None;
            }
            i += 1;
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                word_start = false;
            }
            '"' => {
                in_double = true;
                word_start = false;
            }
            ' ' | '\t' => word_start = true,
            _ if UNQUOTED_REJECT.contains(&c) => return None,
            '~' | '#' if word_start => return None,
            '=' if word_start && chars.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic()) => {
                // zsh `=cmd` expansion (see Go safety/bashast/prechecks.go).
                return None;
            }
            _ => word_start = false,
        }
        i += 1;
    }
    if in_single || in_double || escaped {
        return None;
    }
    let words = shell_words::split(command).ok()?;
    if words.is_empty() || words[0].is_empty() {
        return None;
    }
    Some(words)
}

/// Split a composite command into pipeline segments for rule scanning.
pub(crate) fn pipeline_segments(command: &str) -> Vec<(String, bool)> {
    let (segments, ops) = split_pipeline(command);
    let mut out = Vec::with_capacity(segments.len());
    for (idx, segment) in segments.into_iter().enumerate() {
        // `ops[idx]` describes the separator *after* segment `idx`.
        let followed_by_pipe = ops.get(idx).copied().unwrap_or(false);
        out.push((segment, followed_by_pipe));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_simple_commands() {
        assert_eq!(
            parse_plain("git status"),
            Some(vec!["git".to_string(), "status".to_string()])
        );
        assert_eq!(
            parse_plain("ls -la"),
            Some(vec!["ls".to_string(), "-la".to_string()])
        );
        // Quoted metacharacters do not reject; argv is still literal.
        assert_eq!(
            parse_plain("sh -c \"echo hi\""),
            Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "echo hi".to_string()
            ])
        );
        assert_eq!(
            parse_plain("grep 'a;b' file.txt"),
            Some(vec![
                "grep".to_string(),
                "a;b".to_string(),
                "file.txt".to_string()
            ])
        );
    }

    #[test]
    fn rejects_adr_injection_matrix() {
        for command in [
            "a; b",
            "a | b",
            "a > f",
            "a && b",
            "$(id)",
            "`id`",
            "a &",
            "a\nb",
            "cat *",
            "echo a\\ b",
            "echo $(id)",
            "echo $HOME",
            "echo \"$(id)\"",
            "echo `id`",
            "rm -rf ./target && echo done",
            "a || b",
            "echo hi > out",
            "echo hi < in",
            "a;b",
            "{ a; }",
            "echo ~/secret",
            "ls # comment",
            "=cmd arg",
            "echo [abc]",
        ] {
            assert_eq!(parse_plain(command), None, "should reject: {command:?}");
        }
    }

    #[test]
    fn rejects_unbalanced_quotes() {
        assert_eq!(parse_plain("echo 'oops"), None);
        assert_eq!(parse_plain("echo \"oops"), None);
        assert_eq!(parse_plain("   "), None);
    }

    #[test]
    fn pipeline_split_is_quote_aware() {
        let (segments, ops) = split_pipeline("echo 'a|b' | sh");
        assert_eq!(segments, vec!["echo 'a|b' ", " sh"]);
        assert_eq!(ops, vec![true]);
        let (segments, ops) = split_pipeline("a || b");
        assert_eq!(segments, vec!["a ", " b"]);
        assert_eq!(ops, vec![false]);
    }

    #[test]
    fn control_characters_are_detected() {
        assert!(has_control_chars("echo \x01"));
        assert!(!has_control_chars("echo ok\t\n"));
    }
}
