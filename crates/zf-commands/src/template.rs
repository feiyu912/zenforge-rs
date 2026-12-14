//! Argument handling: `$ARGUMENTS` and positional substitution.

/// Replaces `$ARGUMENTS` and `$1..$9` in one pass, so substituted text is never
/// scanned again. A positional beyond the arguments given expands to nothing.
pub fn substitute_arguments(body: &str, args: &str) -> String {
    let positional = split_arguments(args);
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(index) = rest.find('$') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        if let Some(stripped) = tail.strip_prefix("$$") {
            out.push('$');
            rest = stripped;
            continue;
        }
        if let Some(stripped) = tail.strip_prefix("$ARGUMENTS") {
            out.push_str(args);
            rest = stripped;
            continue;
        }
        let digit = tail.as_bytes().get(1).copied();
        if let Some(digit @ b'1'..=b'9') = digit {
            let position = usize::from(digit - b'1');
            if let Some(value) = positional.get(position) {
                out.push_str(value);
            }
            rest = &tail[2..];
            continue;
        }
        out.push('$');
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

/// Splits a shell-like argument string, honouring simple quoting.
pub fn split_arguments(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in args.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match quote {
            Some(active) => {
                if ch == active {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '\\' => escaped = true,
                '\'' | '"' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        out.push(std::mem::take(&mut current));
                    }
                }
                c => current.push(c),
            },
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_arguments_and_positionals() {
        let body = "all=$ARGUMENTS first=$1 second=$2 third=$3 esc=$$";
        assert_eq!(
            substitute_arguments(body, "alpha beta"),
            "all=alpha beta first=alpha second=beta third= esc=$"
        );
    }

    #[test]
    fn positional_args_honour_quotes() {
        assert_eq!(
            split_arguments(r#"one "two three" four"#),
            vec!["one", "two three", "four"]
        );
        let text = substitute_arguments("$2", r#"'kept phrase' tail"#);
        assert_eq!(text, "tail");
    }
}
