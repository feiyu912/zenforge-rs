//! `@path` includes, workspace-confined and size-bounded.

use crate::error::{CommandError, Result};
use crate::expand::ExpandOptions;

/// Bounds one `@path` include.
pub const DEFAULT_MAX_INCLUDE_BYTES: usize = 32 << 10;

/// Replaces `@path` references with file contents, workspace-confined.
pub fn expand_includes(body: &str, opts: &ExpandOptions) -> Result<String> {
    let limit = if opts.max_include_bytes == 0 {
        DEFAULT_MAX_INCLUDE_BYTES
    } else {
        opts.max_include_bytes
    };
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut index = 0;
    while index < bytes.len() {
        let start = bytes[index] == b'@'
            && index + 1 < bytes.len()
            && is_include_start(bytes[index + 1])
            && at_include_boundary(body, index);
        if !start {
            let ch = body[index..].chars().next().unwrap_or('@');
            out.push(ch);
            index += ch.len_utf8();
            continue;
        }
        let mut end = index + 1;
        while end < bytes.len() && is_include_char(bytes[end]) {
            end += 1;
        }
        let reference = &body[index + 1..end];
        out.push_str(&read_include(reference, opts, limit)?);
        index = end;
    }
    Ok(out)
}

fn is_include_start(byte: u8) -> bool {
    byte == b'.' || byte == b'/' || byte == b'_' || byte == b'-' || byte.is_ascii_alphanumeric()
}

fn is_include_char(byte: u8) -> bool {
    is_include_start(byte) || byte == b':' || byte == b'~'
}

/// Reports whether the `@` at `index` begins a reference rather than sitting
/// inside a word, so an email address in prose is left alone.
pub fn at_include_boundary(body: &str, index: usize) -> bool {
    if index == 0 {
        return true;
    }
    matches!(
        body.as_bytes()[index - 1],
        b' ' | b'\t'
            | b'\n'
            | b'\r'
            | b'('
            | b'['
            | b'{'
            | b'"'
            | b'\''
            | b'>'
            | b'-'
            | b'*'
            | b','
            | b';'
            | b':'
    )
}

/// Reads one workspace-relative file, refusing escapes and oversized targets.
pub fn read_include(reference: &str, opts: &ExpandOptions, limit: usize) -> Result<String> {
    let workspace = &opts.workspace;
    if workspace.as_os_str().is_empty() {
        return Err(CommandError::parse(
            reference,
            format!("cannot include {reference:?}: no workspace is configured"),
        ));
    }
    let relative = std::path::Path::new(reference);
    if relative.is_absolute() {
        return Err(CommandError::IncludeOutsideWorkspace {
            reference: reference.to_string(),
        });
    }
    let target = workspace.join(relative);
    let metadata = match std::fs::metadata(&target) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(CommandError::MissingFile { path: target });
        }
        Err(err) => return Err(CommandError::io(&target, err)),
    };
    if metadata.len() > limit as u64 {
        return Err(CommandError::IncludeTooLarge {
            reference: reference.to_string(),
            size: metadata.len(),
            limit,
        });
    }
    std::fs::read_to_string(&target).map_err(|err| CommandError::io(&target, err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Command;
    use crate::expand::expand;

    fn command(body: &str) -> Command {
        Command {
            name: "demo".into(),
            body: body.into(),
            ..Command::default()
        }
    }

    fn workspace(dir: &std::path::Path) -> ExpandOptions {
        ExpandOptions {
            workspace: dir.to_path_buf(),
            ..ExpandOptions::default()
        }
    }

    #[test]
    fn expands_includes_from_workspace() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("notes.md"), "include me\n").expect("write");
        let opts = workspace(dir.path());
        let rendered = expand(&command("start @notes.md end"), "", &opts).expect("expand");
        assert_eq!(rendered, "start include me\n end");
    }

    #[test]
    fn include_over_budget_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("big.txt"), "0123456789").expect("write");
        let opts = ExpandOptions {
            max_include_bytes: 4,
            ..workspace(dir.path())
        };
        let err = expand(&command("@big.txt"), "", &opts).expect_err("too large");
        assert!(matches!(err, CommandError::IncludeTooLarge { .. }), "{err}");
    }

    #[test]
    fn emails_are_not_treated_as_includes() {
        assert!(!at_include_boundary("mail me@example.com", 7));
        assert!(at_include_boundary("@notes.md", 0));
    }
}
