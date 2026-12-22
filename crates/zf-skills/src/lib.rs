//! Agent Skills discovery and rendering.
//!
//! A skill is a directory containing a `SKILL.md` file: YAML frontmatter
//! delimited by `---` lines followed by instruction text. This crate only
//! discovers and renders skills; it never executes them.

mod catalog;
mod frontmatter;
mod optimizer;
mod prompt;

use std::io;
use std::path::PathBuf;

pub use catalog::{Skill, SkillCatalog};
pub use frontmatter::{SkillDocument, SkillFrontmatter, parse_frontmatter};
pub use optimizer::{
    AttemptRecord, DefaultSkillQualifier, QualificationResult, Reflection, ReplayMatch,
    SkillCandidate, SkillOptimizer, SkillQualifier, SkillStage, find_replay_match,
};
pub use prompt::{load_system_prompt, system_prompt_block};
use thiserror::Error;

/// Errors produced while loading or parsing skills.
#[derive(Debug, Error)]
pub enum SkillError {
    /// A file or directory could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// The document does not start with a `---` frontmatter block.
    #[error("missing YAML frontmatter in {path} (expected the file to start with `---`)")]
    MissingFrontmatter {
        /// The skill file being parsed.
        path: PathBuf,
    },

    /// The frontmatter block is never closed by a second `---` line.
    #[error("unterminated YAML frontmatter in {path} (missing closing `---`)")]
    UnterminatedFrontmatter {
        /// The skill file being parsed.
        path: PathBuf,
    },

    /// The frontmatter block is not valid YAML.
    #[error("invalid YAML frontmatter in {path}: {source}")]
    InvalidYaml {
        /// The skill file being parsed.
        path: PathBuf,
        /// The YAML parser error.
        #[source]
        source: serde_yaml_ng::Error,
    },

    /// A required frontmatter field is absent or blank.
    #[error("frontmatter in {path} is missing required field `{field}`")]
    MissingField {
        /// The skill file being parsed.
        path: PathBuf,
        /// The missing field name.
        field: &'static str,
    },

    /// Two skill directories declare the same skill name.
    #[error("duplicate skill name `{name}` found in {first} and {second}")]
    DuplicateName {
        /// The duplicated skill name.
        name: String,
        /// The first file declaring the name.
        first: PathBuf,
        /// The second file declaring the name.
        second: PathBuf,
    },

    /// A candidate was promoted before reaching [`optimizer::SkillStage::Replay`].
    #[error("skill candidate is at stage {stage:?} and must reach Replay before promotion")]
    NotQualified {
        /// The stage the candidate was at when promotion was attempted.
        stage: optimizer::SkillStage,
    },

    /// A candidate's slug is empty or contains unsafe path characters.
    #[error("unsafe skill slug `{slug}`")]
    InvalidSlug {
        /// The rejected slug.
        slug: String,
    },
}
