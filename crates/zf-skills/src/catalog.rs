//! Filesystem catalog of Agent Skills.
//!
//! `SkillCatalog::load` scans one level of directories below a root, reading
//! each `SKILL.md` it finds. It only discovers and renders skills; nothing is
//! executed.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{SkillError, parse_frontmatter};

/// The file name of a skill definition.
const SKILL_FILE: &str = "SKILL.md";

/// One discovered skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// The unique skill name from the frontmatter.
    pub name: String,
    /// The one-line description from the frontmatter.
    pub description: String,
    /// The path of the `SKILL.md` file that defined the skill.
    pub path: PathBuf,
    /// The instruction text after the frontmatter.
    pub body: String,
}

/// An immutable set of skills loaded from a directory tree.
#[derive(Debug, Clone, Default)]
pub struct SkillCatalog {
    /// Sorted by skill name.
    skills: Vec<Skill>,
}

impl SkillCatalog {
    /// Scans `root/<dir>/SKILL.md` (exactly one directory level) and loads
    /// every skill found. Entries that are not directories, and directories
    /// without a `SKILL.md`, are skipped. Duplicate skill names are an error.
    pub fn load(root: impl AsRef<Path>) -> Result<Self, SkillError> {
        let root = root.as_ref();
        let entries = fs::read_dir(root).map_err(|source| SkillError::Io {
            path: root.to_path_buf(),
            source,
        })?;

        let mut by_name: BTreeMap<String, Skill> = BTreeMap::new();
        for entry in entries {
            let entry = entry.map_err(|source| SkillError::Io {
                path: root.to_path_buf(),
                source,
            })?;
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let path = dir.join(SKILL_FILE);
            if !path.is_file() {
                continue;
            }
            let markdown = fs::read_to_string(&path).map_err(|source| SkillError::Io {
                path: path.clone(),
                source,
            })?;
            let document = parse_frontmatter(&path, &markdown)?;
            let name = document.frontmatter.name;
            let skill = Skill {
                name: name.clone(),
                description: document.frontmatter.description,
                path: path.clone(),
                body: document.body,
            };
            if let Some(existing) = by_name.get(&name) {
                return Err(SkillError::DuplicateName {
                    name,
                    first: existing.path.clone(),
                    second: path,
                });
            }
            by_name.insert(name, skill);
        }

        Ok(Self {
            skills: by_name.into_values().collect(),
        })
    }

    /// Returns all skills, sorted by name.
    pub fn list(&self) -> &[Skill] {
        &self.skills
    }

    /// Returns the skill with the given name, if present.
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|skill| skill.name == name)
    }

    /// Renders a skill as prompt text:
    /// `## Skill: <name>\n<description>\n\n<body>`.
    pub fn render(&self, name: &str) -> Option<String> {
        self.get(name).map(|skill| {
            format!(
                "## Skill: {}\n{}\n\n{}",
                skill.name, skill.description, skill.body
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;

    fn write_skill(root: &Path, dir: &str, name: &str, description: &str, body: &str) {
        let dir = root.join(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(SKILL_FILE),
            format!("---\nname: {name}\ndescription: {description}\n---\n{body}"),
        )
        .unwrap();
    }

    fn fixture() -> TempDir {
        let root = TempDir::new().unwrap();
        // Deliberately named so that directory order differs from name order.
        write_skill(
            root.path(),
            "b-second",
            "beta",
            "Second skill",
            "Beta body.",
        );
        write_skill(
            root.path(),
            "a-first",
            "alpha",
            "First skill",
            "Alpha body.",
        );
        // Ignored: a plain file and a directory without SKILL.md.
        fs::write(root.path().join("notes.txt"), "not a skill").unwrap();
        fs::create_dir_all(root.path().join("empty")).unwrap();
        root
    }

    #[test]
    fn loads_skills_sorted_by_name() {
        let root = fixture();
        let catalog = SkillCatalog::load(root.path()).unwrap();
        let names: Vec<&str> = catalog
            .list()
            .iter()
            .map(|skill| skill.name.as_str())
            .collect();
        assert_eq!(names, ["alpha", "beta"]);
        assert_eq!(catalog.list()[0].description, "First skill");
        assert_eq!(catalog.list()[0].body, "Alpha body.");
        assert!(catalog.list()[0].path.ends_with("a-first/SKILL.md"));
    }

    #[test]
    fn gets_and_renders_a_skill() {
        let root = fixture();
        let catalog = SkillCatalog::load(root.path()).unwrap();

        let skill = catalog.get("beta").unwrap();
        assert_eq!(skill.description, "Second skill");
        assert_eq!(
            catalog.render("beta").unwrap(),
            "## Skill: beta\nSecond skill\n\nBeta body."
        );

        assert!(catalog.get("missing").is_none());
        assert!(catalog.render("missing").is_none());
    }

    #[test]
    fn rejects_duplicate_names() {
        let root = TempDir::new().unwrap();
        write_skill(root.path(), "one", "same", "First copy", "body");
        write_skill(root.path(), "two", "same", "Second copy", "body");

        let error = SkillCatalog::load(root.path()).unwrap_err();
        assert!(
            matches!(error, SkillError::DuplicateName { ref name, .. } if name == "same"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn reports_missing_root() {
        let root = TempDir::new().unwrap();
        let error = SkillCatalog::load(root.path().join("absent")).unwrap_err();
        assert!(
            matches!(error, SkillError::Io { .. }),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn propagates_invalid_skill_files() {
        let root = TempDir::new().unwrap();
        let dir = root.path().join("broken");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(SKILL_FILE), "no frontmatter here").unwrap();

        let error = SkillCatalog::load(root.path()).unwrap_err();
        assert!(
            matches!(error, SkillError::MissingFrontmatter { .. }),
            "unexpected error: {error}"
        );
    }
}
