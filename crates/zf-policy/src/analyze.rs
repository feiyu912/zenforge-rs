//! Lexical shell-shape analysis: decides whether a command line is a single
//! simple command or a compound line built from shell metacharacters.
//!
//! This is a quoted-aware scan, not a shell parser: it does not validate
//! syntax and performs no expansion. It exists so the policy engine can
//! refuse compound lines outright instead of letting an argv-prefix rule
//! vouch for only the leading command (for example `git status` in
//! `git status && rm -rf /`).

/// The shape of a command line.
#[derive(Debug, PartialEq, Eq)]
pub enum CommandShape {
    /// No unquoted shell metacharacters: the line is one simple command.
    Simple,
    /// Unquoted shell metacharacters were found. `operators` lists them in
    /// first-seen order, deduplicated.
    Compound {
        /// The metacharacters that made the line compound, each one of
        /// `&&`, `||`, `;`, `|`, `` ` ``, `$(`, `)`, `<`, `>`, `>>`, `&`,
        /// or a newline.
        operators: Vec<&'static str>,
    },
}

/// Scans `command` for unquoted shell metacharacters.
///
/// Text inside single quotes, inside double quotes, and after a backslash
/// escape is ignored, so `grep ';'` and `grep "a && b"` are
/// [`CommandShape::Simple`]. Everything else that looks like an operator is
/// reported, including operators that would be invalid shell: the scan errs
/// towards calling a line compound, because the engine fails closed on
/// compound lines.
///
/// An unterminated quote does not make the line compound; the scan simply
/// runs to the end with the quote still open.
pub fn parse_shape(command: &str) -> CommandShape {
    let bytes = command.as_bytes();
    let mut operators: Vec<&'static str> = Vec::new();
    let mut quote: Option<u8> = None;
    let mut i = 0;

    while i < bytes.len() {
        let byte = bytes[i];
        match quote {
            // Single quotes are literal: the next `'` closes them and a
            // backslash escapes nothing.
            Some(b'\'') => {
                if byte == b'\'' {
                    quote = None;
                }
            }
            // Inside double quotes a backslash escapes the next byte and a
            // `"` closes the quote.
            Some(_) => {
                if byte == b'\\' {
                    i += 1;
                } else if byte == b'"' {
                    quote = None;
                }
            }
            None => match byte {
                b'\'' => quote = Some(b'\''),
                b'"' => quote = Some(b'"'),
                b'\\' => i += 1,
                b'&' => {
                    if bytes[i..].starts_with(b"&&") {
                        push(&mut operators, "&&");
                        i += 1;
                    } else {
                        push(&mut operators, "&");
                    }
                }
                b'|' => {
                    if bytes[i..].starts_with(b"||") {
                        push(&mut operators, "||");
                        i += 1;
                    } else {
                        push(&mut operators, "|");
                    }
                }
                b';' => push(&mut operators, ";"),
                b'`' => push(&mut operators, "`"),
                b'$' => {
                    if bytes[i..].starts_with(b"$(") {
                        push(&mut operators, "$(");
                        i += 1;
                    }
                }
                b')' => push(&mut operators, ")"),
                b'<' => push(&mut operators, "<"),
                b'>' => {
                    if bytes[i..].starts_with(b">>") {
                        push(&mut operators, ">>");
                        i += 1;
                    } else {
                        push(&mut operators, ">");
                    }
                }
                b'\n' => push(&mut operators, "\n"),
                _ => {}
            },
        }
        i += 1;
    }

    if operators.is_empty() {
        CommandShape::Simple
    } else {
        CommandShape::Compound { operators }
    }
}

fn push(operators: &mut Vec<&'static str>, operator: &'static str) {
    if !operators.contains(&operator) {
        operators.push(operator);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_commands_are_simple() {
        assert_eq!(parse_shape("git status"), CommandShape::Simple);
        assert_eq!(
            parse_shape("git commit -m 'two words'"),
            CommandShape::Simple
        );
        assert_eq!(parse_shape(""), CommandShape::Simple);
    }

    #[test]
    fn quoted_and_escaped_metacharacters_are_ignored() {
        assert_eq!(parse_shape("grep ';'"), CommandShape::Simple);
        assert_eq!(parse_shape(r#"grep "a && b | c""#), CommandShape::Simple);
        assert_eq!(parse_shape(r"grep \; \&\& \|"), CommandShape::Simple);
    }

    #[test]
    fn operators_are_reported_deduplicated_in_first_seen_order() {
        assert_eq!(
            parse_shape("a && b && c"),
            CommandShape::Compound {
                operators: vec!["&&"]
            }
        );
        assert_eq!(
            parse_shape("a; b | c > d"),
            CommandShape::Compound {
                operators: vec![";", "|", ">"]
            }
        );
        assert_eq!(
            parse_shape("a >> b > c"),
            CommandShape::Compound {
                operators: vec![">>", ">"]
            }
        );
        assert_eq!(
            parse_shape("echo $(a) $(b)"),
            CommandShape::Compound {
                operators: vec!["$(", ")"]
            }
        );
        assert_eq!(
            parse_shape("a || b & c < d `e`\nf"),
            CommandShape::Compound {
                operators: vec!["||", "&", "<", "`", "\n"]
            }
        );
    }

    #[test]
    fn unterminated_quote_stays_simple() {
        assert_eq!(parse_shape("git commit -m \"oops"), CommandShape::Simple);
    }
}
