//! Renders a whole skill catalog as one system prompt block.

use std::path::Path;

use crate::{SkillCatalog, SkillError};

/// The heading that introduces the rendered skill list.
const BLOCK_HEADER: &str = "## Available Skills";

/// The trailing reminder appended after the rendered skills.
const BLOCK_FOOTER: &str =
    "Before calling a tool, refer to the matching skill above when it is relevant.";

/// Renders every skill in `catalog` as one system prompt block.
///
/// Returns `None` for an empty catalog. Otherwise the block starts with
/// `## Available Skills`, lists each skill (sorted by name) as
/// `### <name>\n<description>\n<body>`, and ends with a reminder to consult
/// the skills before using tools.
pub fn system_prompt_block(catalog: &SkillCatalog) -> Option<String> {
    let skills = catalog.list();
    if skills.is_empty() {
        return None;
    }

    let mut block = String::from(BLOCK_HEADER);
    for skill in skills {
        block.push_str("\n\n### ");
        block.push_str(&skill.name);
        block.push('\n');
        block.push_str(&skill.description);
        block.push('\n');
        block.push_str(&skill.body);
    }
    block.push_str("\n\n");
    block.push_str(BLOCK_FOOTER);
    block.push('\n');
    Some(block)
}

/// Loads the skills under `root` and renders them as a system prompt block.
///
/// Returns `None` when the directory contains no skills.
pub fn load_system_prompt(root: &Path) -> Result<Option<String>, SkillError> {
    let catalog = SkillCatalog::load(root)?;
    Ok(system_prompt_block(&catalog))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;

    fn write_skill(root: &Path, dir: &str, name: &str, description: &str, body: &str) {
        let dir = root.join(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n{body}"),
        )
        .unwrap();
    }

    fn two_skill_fixture() -> TempDir {
        let root = TempDir::new().unwrap();
        // Directory order is the reverse of skill-name order.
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
        root
    }

    #[test]
    fn renders_empty_catalog_as_none() {
        let root = TempDir::new().unwrap();
        let catalog = SkillCatalog::load(root.path()).unwrap();
        assert!(system_prompt_block(&catalog).is_none());
    }

    #[test]
    fn renders_all_skills_in_name_order() {
        let root = two_skill_fixture();
        let catalog = SkillCatalog::load(root.path()).unwrap();
        let block = system_prompt_block(&catalog).unwrap();

        assert!(block.starts_with("## Available Skills\n"));
        assert!(block.contains("### alpha\nFirst skill\nAlpha body."));
        assert!(block.contains("### beta\nSecond skill\nBeta body."));
        assert!(block.ends_with(
            "Before calling a tool, refer to the matching skill above when it is relevant.\n"
        ));

        let alpha = block.find("### alpha").unwrap();
        let beta = block.find("### beta").unwrap();
        assert!(alpha < beta, "skills must be sorted by name: {block}");
    }

    #[test]
    fn load_system_prompt_round_trips() {
        let root = two_skill_fixture();
        let block = load_system_prompt(root.path()).unwrap().unwrap();
        let catalog = SkillCatalog::load(root.path()).unwrap();
        assert_eq!(Some(&block), system_prompt_block(&catalog).as_ref());

        let empty = TempDir::new().unwrap();
        assert!(load_system_prompt(empty.path()).unwrap().is_none());
    }
}
