//! One command definition: front matter plus body.

use std::path::{Path, PathBuf};

use crate::error::{CommandError, Result};
use crate::layer::Layer;

/// Front matter keys this parser accepts. An unknown key is an error, because a
/// silently ignored `allowed-tools` is a security surprise.
const FRONT_MATTER_KEYS: [&str; 4] = ["description", "argument-hint", "allowed-tools", "run-bash"];

/// One canned task: a prompt template with optional metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Command {
    /// Invocation name, including any namespace prefix (`git:commit`).
    pub name: String,
    /// The template body.
    pub body: String,
    /// Shown in listings.
    pub description: String,
    /// Documents the arguments, e.g. `<path>`.
    pub argument_hint: String,
    /// Optional tool restriction declared by the definition.
    pub allowed_tools: Vec<String>,
    /// Permits inline shell (`!`cmd``) in the body.
    pub allow_bash: bool,
    /// Catalog this definition came from.
    pub layer: Layer,
    /// Where the definition was read from.
    pub path: PathBuf,
    /// Marks a user definition a workspace definition of the same name replaced.
    /// Such a definition is listed but never resolves.
    pub shadowed: bool,
}

/// Turns `git/commit.md` into `git:commit` and `review.md` into `review`.
pub fn name_from_path(relative: impl AsRef<Path>) -> String {
    let relative = relative.as_ref();
    let stem = relative
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut parts: Vec<String> = Vec::new();
    if let Some(parent) = relative.parent() {
        for part in parent.components() {
            let text = part.as_os_str().to_string_lossy();
            if text.is_empty() || text == "." {
                continue;
            }
            parts.push(text.into_owned());
        }
    }
    if stem.trim().is_empty() {
        return String::new();
    }
    parts.push(stem);
    if parts.iter().any(|p| p.trim().is_empty()) {
        return String::new();
    }
    parts.join(":")
}

/// Parses a definition: optional `---` front matter, then the body.
pub fn parse(name: &str, raw: &str) -> Result<Command> {
    let mut command = Command {
        name: name.to_string(),
        ..Command::default()
    };
    let normalized = raw.replace("\r\n", "\n");
    let mut body = normalized.as_str();
    if body.starts_with("---\n") {
        let rest = &body["---\n".len()..];
        let Some(end) = rest.find("\n---") else {
            return Err(CommandError::parse(
                name,
                "front matter is not closed with ---",
            ));
        };
        let block = &rest[..end];
        let after = &rest[end + "\n---".len()..];
        body = after.strip_prefix('\n').unwrap_or(after);
        apply_front_matter(&mut command, name, block)?;
    }
    command.body = body.trim().to_string();
    if command.body.is_empty() {
        return Err(CommandError::parse(name, "command has an empty body"));
    }
    Ok(command)
}

/// Reads `key: value` lines out of a front matter block.
fn apply_front_matter(command: &mut Command, name: &str, block: &str) -> Result<()> {
    for line in block.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            return Err(CommandError::parse(
                name,
                format!("front matter line {trimmed:?} is not key: value"),
            ));
        };
        let key = key.trim().to_ascii_lowercase();
        if !FRONT_MATTER_KEYS.contains(&key.as_str()) {
            return Err(CommandError::parse(
                name,
                format!("unknown front matter key {key:?}"),
            ));
        }
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        match key.as_str() {
            "description" => command.description = value.to_string(),
            "argument-hint" => command.argument_hint = value.to_string(),
            "run-bash" => {
                command.allow_bash = match value {
                    "true" => true,
                    "false" => false,
                    other => {
                        return Err(CommandError::parse(
                            name,
                            format!("run-bash must be true or false, got {other:?}"),
                        ));
                    }
                };
            }
            "allowed-tools" => {
                command.allowed_tools = value
                    .split(',')
                    .map(str::trim)
                    .filter(|tool| !tool.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_front_matter_and_body() {
        let raw = "---\ndescription: Review a diff\nargument-hint: <path>\nallowed-tools: Read, Grep\nrun-bash: true\n---\n\nLook at $ARGUMENTS\n";
        let command = parse("review", raw).expect("parse");
        assert_eq!(command.description, "Review a diff");
        assert_eq!(command.argument_hint, "<path>");
        assert_eq!(command.allowed_tools, vec!["Read", "Grep"]);
        assert!(command.allow_bash);
        assert_eq!(command.body, "Look at $ARGUMENTS");
        assert_eq!(command.layer, Layer::Workspace);
    }

    #[test]
    fn parses_body_without_front_matter() {
        let command = parse("plain", "\nJust a prompt.\n").expect("parse");
        assert_eq!(command.body, "Just a prompt.");
        assert!(command.description.is_empty());
        assert!(!command.allow_bash);
    }

    #[test]
    fn rejects_unknown_key_and_empty_body() {
        let err = parse("bad", "---\nmodel: opus\n---\nbody").expect_err("unknown key");
        assert!(
            err.to_string().contains("unknown front matter key"),
            "{err}"
        );
        let err = parse("empty", "---\ndescription: x\n---\n   \n").expect_err("empty body");
        assert!(err.to_string().contains("empty body"), "{err}");
    }

    #[test]
    fn names_from_nested_paths() {
        assert_eq!(name_from_path("review.md"), "review");
        assert_eq!(name_from_path("git/commit.md"), "git:commit");
        assert_eq!(name_from_path("a/b/c.md"), "a:b:c");
    }
}
