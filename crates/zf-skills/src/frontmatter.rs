//! Parsing of the YAML frontmatter and body of a `SKILL.md` document.

use std::path::Path;

use serde::Deserialize;

use crate::SkillError;

/// The frontmatter delimiter shared by all Agent Skills files.
const DELIMITER: &str = "---";

/// The required fields of a skill's frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFrontmatter {
    /// The unique skill name.
    pub name: String,
    /// The one-line description shown to the model.
    pub description: String,
}

/// A parsed `SKILL.md` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDocument {
    /// The parsed frontmatter.
    pub frontmatter: SkillFrontmatter,
    /// The instruction text after the closing `---`, trimmed.
    pub body: String,
}

/// Deserialization target for the raw frontmatter mapping. Fields are optional
/// so that missing ones can be reported with a specific error instead of a
/// generic serde message. Unknown fields are ignored, as the Agent Skills
/// convention allows extra metadata such as `license` or `metadata`.
#[derive(Debug, Deserialize)]
struct RawFrontmatter {
    name: Option<String>,
    description: Option<String>,
}

/// Parses a `SKILL.md` document.
///
/// The document must start with a `---` line, contain a YAML mapping with at
/// least `name` and `description`, and close the frontmatter with another
/// `---` line. Everything after the closing line is the body; a later `---`
/// line is treated as ordinary body text.
pub fn parse_frontmatter(path: &Path, markdown: &str) -> Result<SkillDocument, SkillError> {
    let source = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);

    let Some(opening) = source.split_inclusive('\n').next() else {
        return Err(SkillError::MissingFrontmatter {
            path: path.to_path_buf(),
        });
    };
    if !is_delimiter(opening) {
        return Err(SkillError::MissingFrontmatter {
            path: path.to_path_buf(),
        });
    }

    let rest = &source[opening.len()..];
    let mut offset = 0;
    let mut close = None;
    for segment in rest.split_inclusive('\n') {
        if is_delimiter(segment) {
            close = Some(offset);
            break;
        }
        offset += segment.len();
    }
    let close = close.ok_or_else(|| SkillError::UnterminatedFrontmatter {
        path: path.to_path_buf(),
    })?;

    let yaml = &rest[..close];
    let closing_line = rest[close..]
        .split_inclusive('\n')
        .next()
        .unwrap_or_default();
    let body = rest[close + closing_line.len()..].trim();

    if yaml.trim().is_empty() {
        return Err(SkillError::MissingField {
            path: path.to_path_buf(),
            field: "name",
        });
    }

    let raw: RawFrontmatter =
        serde_yaml_ng::from_str(yaml).map_err(|source| SkillError::InvalidYaml {
            path: path.to_path_buf(),
            source,
        })?;

    let name = require_field(path, raw.name, "name")?;
    let description = require_field(path, raw.description, "description")?;

    Ok(SkillDocument {
        frontmatter: SkillFrontmatter { name, description },
        body: body.to_string(),
    })
}

/// Returns `true` when the line is exactly the frontmatter delimiter, ignoring
/// line endings and trailing whitespace.
fn is_delimiter(line: &str) -> bool {
    line.trim_end() == DELIMITER
}

fn require_field(
    path: &Path,
    value: Option<String>,
    field: &'static str,
) -> Result<String, SkillError> {
    match value {
        Some(value) if !value.trim().is_empty() => Ok(value.trim().to_string()),
        _ => Err(SkillError::MissingField {
            path: path.to_path_buf(),
            field,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn path() -> PathBuf {
        PathBuf::from("skills/demo/SKILL.md")
    }

    #[test]
    fn parses_frontmatter_and_body() {
        let markdown = "---\nname: commit\ndescription: Write a good commit message\n---\nBody line one.\nBody line two.\n";
        let document = parse_frontmatter(&path(), markdown).unwrap();
        assert_eq!(document.frontmatter.name, "commit");
        assert_eq!(
            document.frontmatter.description,
            "Write a good commit message"
        );
        assert_eq!(document.body, "Body line one.\nBody line two.");
    }

    #[test]
    fn accepts_extra_frontmatter_fields() {
        let markdown = "---\nname: review\nlicense: MIT\nmetadata:\n  owner: platform\ndescription: Review code\n---\nbody";
        let document = parse_frontmatter(&path(), markdown).unwrap();
        assert_eq!(document.frontmatter.name, "review");
        assert_eq!(document.frontmatter.description, "Review code");
    }

    #[test]
    fn rejects_missing_frontmatter() {
        let error = parse_frontmatter(&path(), "# Not a skill\nbody").unwrap_err();
        assert!(
            matches!(error, SkillError::MissingFrontmatter { ref path } if path.ends_with("SKILL.md")),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn rejects_unterminated_frontmatter() {
        let error = parse_frontmatter(&path(), "---\nname: x\ndescription: y\n").unwrap_err();
        assert!(
            matches!(error, SkillError::UnterminatedFrontmatter { .. }),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn rejects_missing_fields() {
        let error = parse_frontmatter(&path(), "---\nname: only-name\n---\nbody").unwrap_err();
        assert!(
            matches!(
                error,
                SkillError::MissingField {
                    field: "description",
                    ..
                }
            ),
            "unexpected error: {error}"
        );

        let error = parse_frontmatter(&path(), "---\ndescription: only-description\n---\nbody")
            .unwrap_err();
        assert!(
            matches!(error, SkillError::MissingField { field: "name", .. }),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn rejects_invalid_yaml() {
        let error = parse_frontmatter(&path(), "---\nname: [unclosed\n---\nbody").unwrap_err();
        assert!(
            matches!(error, SkillError::InvalidYaml { .. }),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn keeps_delimiter_lines_in_body() {
        let markdown =
            "---\nname: demo\ndescription: Demo skill\n---\nFirst.\n\n---\n\nAfter a rule.\n";
        let document = parse_frontmatter(&path(), markdown).unwrap();
        assert_eq!(document.body, "First.\n\n---\n\nAfter a rule.");
    }
}
