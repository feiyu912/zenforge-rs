//! Skill self-optimization loop and tool-as-cache replay matching.
//!
//! This module implements the five-stage `Attempt -> Reflect -> Build ->
//! Qualify -> Replay` pipeline: a successful multi-step attempt is reflected
//! on, turned into a `SKILL.md` candidate, qualified, and finally promoted to
//! the skills directory where it can be matched as an execution cache.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{SkillCatalog, SkillError, parse_frontmatter};

/// The file name of a skill definition.
const SKILL_FILE: &str = "SKILL.md";

/// The maximum allowed length, in characters, of a skill candidate's body.
const MAX_BODY_CHARS: usize = 8000;

/// The maximum number of characters kept in a distilled step.
const MAX_STEP_CHARS: usize = 200;

/// Tokens that indicate a leaked credential in a candidate skill.
const SECRET_MARKERS: &[&str] = &["sk-", "ghp_", "AKIA"];

/// English stop words ignored while scoring replay matches.
const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "into", "is", "it", "of",
    "on", "or", "that", "the", "this", "to", "with",
];

/// One stage of the self-optimization loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillStage {
    /// A task was attempted.
    Attempt,
    /// The attempt was reflected on for reusability.
    Reflect,
    /// A skill candidate was built.
    Build,
    /// The candidate is being qualified.
    Qualify,
    /// The candidate passed qualification and may be replayed.
    Replay,
}

/// A record of a single attempt at a task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptRecord {
    /// A short summary of the task.
    pub task_summary: String,
    /// The steps performed, in order.
    pub steps: Vec<String>,
    /// Whether the attempt succeeded.
    pub succeeded: bool,
    /// How many tool calls the attempt made.
    pub tool_calls: usize,
    /// Free-form tags describing the attempt.
    pub tags: Vec<String>,
}

/// The result of reflecting on an [`AttemptRecord`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reflection {
    /// Whether the attempt should become a reusable skill.
    pub reusable: bool,
    /// A URL-safe slug for the candidate skill.
    pub suggested_slug: String,
    /// A human-readable skill name.
    pub suggested_name: String,
    /// A one-line trigger description.
    pub trigger_description: String,
    /// The distilled, deduplicated steps.
    pub distilled_steps: Vec<String>,
    /// Why the attempt was or was not considered reusable.
    pub reason: String,
}

/// A built skill candidate awaiting qualification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillCandidate {
    /// The URL-safe slug, used as the directory name.
    pub slug: String,
    /// The human-readable skill name.
    pub name: String,
    /// The one-line description.
    pub description: String,
    /// A complete `SKILL.md` document with YAML frontmatter.
    pub markdown: String,
    /// The current pipeline stage.
    pub stage: SkillStage,
    /// Notes recorded during qualification.
    pub qualification_notes: Vec<String>,
    /// How many times this candidate has been replayed.
    pub replay_count: u64,
}

/// The outcome of qualifying a candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualificationResult {
    /// Whether the candidate passed qualification.
    pub passed: bool,
    /// Explanatory notes gathered during qualification.
    pub notes: Vec<String>,
}

/// A pluggable qualification check for skill candidates.
pub trait SkillQualifier: Send + Sync {
    /// Qualifies `candidate`, returning whether it passed and why.
    fn qualify(&self, candidate: &SkillCandidate) -> QualificationResult;
}

/// The default qualifier: validates the slug, the frontmatter, the body size,
/// and rejects leaked credentials.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultSkillQualifier;

impl DefaultSkillQualifier {
    /// Creates a new default qualifier.
    pub fn new() -> Self {
        Self
    }
}

impl SkillQualifier for DefaultSkillQualifier {
    fn qualify(&self, candidate: &SkillCandidate) -> QualificationResult {
        let mut notes = Vec::new();
        let mut passed = true;

        if !is_safe_slug(&candidate.slug) {
            passed = false;
            notes.push(format!(
                "slug `{}` is not a safe lowercase slug ([a-z0-9-] only)",
                candidate.slug
            ));
        }

        let path = Path::new(&candidate.slug).join(SKILL_FILE);
        let body = match parse_frontmatter(&path, &candidate.markdown) {
            Ok(document) => {
                if document.frontmatter.name.trim().is_empty() {
                    passed = false;
                    notes.push("frontmatter `name` is empty".to_string());
                }
                if document.frontmatter.description.trim().is_empty() {
                    passed = false;
                    notes.push("frontmatter `description` is empty".to_string());
                }
                Some(document.body)
            }
            Err(error) => {
                passed = false;
                notes.push(format!("invalid SKILL.md: {error}"));
                None
            }
        };

        match body {
            Some(body) if body.trim().is_empty() => {
                passed = false;
                notes.push("skill body is empty".to_string());
            }
            Some(body) if body.chars().count() > MAX_BODY_CHARS => {
                passed = false;
                notes.push(format!("skill body exceeds {MAX_BODY_CHARS} characters"));
            }
            _ => {}
        }

        if let Some(marker) = detect_secret(&candidate.markdown) {
            passed = false;
            notes.push(format!("candidate appears to leak a secret (`{marker}`)"));
        }

        if passed {
            notes.push("candidate passed default qualification".to_string());
        }

        QualificationResult { passed, notes }
    }
}

/// The self-optimization pipeline.
#[derive(Debug, Default, Clone, Copy)]
pub struct SkillOptimizer;

impl SkillOptimizer {
    /// Reflects on an attempt, deciding whether it is reusable and distilling
    /// it into a [`Reflection`].
    pub fn reflect(attempt: &AttemptRecord) -> Reflection {
        let distilled_steps = distill_steps(&attempt.steps);
        let reusable = attempt.succeeded && attempt.steps.len() >= 2;

        if !reusable {
            let reason = if !attempt.succeeded {
                "attempt did not succeed".to_string()
            } else {
                "attempt has fewer than two steps".to_string()
            };
            return Reflection {
                reusable: false,
                suggested_slug: String::new(),
                suggested_name: String::new(),
                trigger_description: String::new(),
                distilled_steps,
                reason,
            };
        }

        let task = attempt.task_summary.trim();
        let slug = slugify(if task.is_empty() {
            "untitled-task"
        } else {
            task
        });
        let name = slug.replace('-', " ");
        let name = if name.is_empty() {
            "untitled task".to_string()
        } else {
            name
        };
        let trigger_description = if task.is_empty() {
            format!("Apply the workflow for {}", slug.replace('-', " "))
        } else {
            format!("Use when the task resembles: {task}")
        };

        Reflection {
            reusable: true,
            suggested_slug: slug,
            suggested_name: name,
            trigger_description,
            distilled_steps,
            reason: "successful multi-step attempt is reusable".to_string(),
        }
    }

    /// Builds a [`SkillCandidate`] from a reusable [`Reflection`], or returns
    /// `None` when the reflection is not reusable or carries no steps.
    pub fn build_candidate(reflection: &Reflection) -> Option<SkillCandidate> {
        if !reflection.reusable || reflection.distilled_steps.is_empty() {
            return None;
        }

        let slug = if is_safe_slug(&reflection.suggested_slug) {
            reflection.suggested_slug.clone()
        } else {
            let derived = slugify(&reflection.suggested_slug);
            if derived.is_empty() {
                slugify(&reflection.suggested_name)
            } else {
                derived
            }
        };
        if !is_safe_slug(&slug) {
            return None;
        }

        let name = if reflection.suggested_name.trim().is_empty() {
            slug.replace('-', " ")
        } else {
            reflection.suggested_name.trim().to_string()
        };
        let description = if reflection.trigger_description.trim().is_empty() {
            format!("Reusable workflow for {name}")
        } else {
            reflection.trigger_description.trim().to_string()
        };

        let mut markdown = String::new();
        markdown.push_str("---\n");
        markdown.push_str(&format!("name: {}\n", yaml_scalar(&name)));
        markdown.push_str(&format!("description: {}\n", yaml_scalar(&description)));
        markdown.push_str("---\n");
        markdown.push_str(&format!("# {name}\n\n"));
        markdown.push_str("Steps:\n");
        for (index, step) in reflection.distilled_steps.iter().enumerate() {
            markdown.push_str(&format!("{}. {}\n", index + 1, step.trim()));
        }

        Some(SkillCandidate {
            slug,
            name,
            description,
            markdown,
            stage: SkillStage::Build,
            qualification_notes: Vec::new(),
            replay_count: 0,
        })
    }

    /// Runs `qualifier` against `candidate`, recording its notes and advancing
    /// the stage to `Replay` on pass or `Qualify` on fail.
    pub fn qualify_candidate(
        candidate: &mut SkillCandidate,
        qualifier: &dyn SkillQualifier,
    ) -> QualificationResult {
        let result = qualifier.qualify(candidate);
        candidate.qualification_notes = result.notes.clone();
        candidate.stage = if result.passed {
            SkillStage::Replay
        } else {
            SkillStage::Qualify
        };
        result
    }

    /// Promotes a qualified candidate to `<skills_root>/<slug>/SKILL.md`.
    ///
    /// Only candidates at [`SkillStage::Replay`] are promoted, and the slug is
    /// re-validated before any directory is created.
    pub fn promote_to_dir(
        candidate: &SkillCandidate,
        skills_root: &Path,
    ) -> Result<PathBuf, SkillError> {
        if candidate.stage != SkillStage::Replay {
            return Err(SkillError::NotQualified {
                stage: candidate.stage,
            });
        }
        if !is_safe_slug(&candidate.slug) {
            return Err(SkillError::InvalidSlug {
                slug: candidate.slug.clone(),
            });
        }

        let dir = skills_root.join(&candidate.slug);
        fs::create_dir_all(&dir).map_err(|source| SkillError::Io {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join(SKILL_FILE);
        fs::write(&path, &candidate.markdown).map_err(|source| SkillError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(path)
    }
}

/// A match returned by [`find_replay_match`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayMatch {
    /// The matched skill's slug.
    pub slug: String,
    /// The matched skill's name.
    pub name: String,
    /// The token-overlap score in `[0, 1]`.
    pub score: f64,
}

/// Scores token overlap between `query` and each skill's `name + description`,
/// returning the strongest match scoring at least `min_score`.
pub fn find_replay_match(
    query: &str,
    catalog: &SkillCatalog,
    min_score: f64,
) -> Option<ReplayMatch> {
    let query_tokens = tokenize(query);
    if query_tokens.is_empty() {
        return None;
    }

    let mut best: Option<ReplayMatch> = None;
    for skill in catalog.list() {
        let haystack = format!("{} {}", skill.name, skill.description);
        let skill_tokens = tokenize(&haystack);
        let score = overlap_score(&query_tokens, &skill_tokens);
        if score < min_score || score <= 0.0 {
            continue;
        }
        let better = match &best {
            Some(current) => score > current.score,
            None => true,
        };
        if better {
            best = Some(ReplayMatch {
                slug: slugify(&skill.name),
                name: skill.name.clone(),
                score,
            });
        }
    }
    best
}

/// Returns `true` when `slug` is non-empty and consists only of lowercase
/// ASCII letters, digits, and hyphens.
fn is_safe_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !slug.contains("..")
        && !slug.contains('/')
}

/// Turns arbitrary text into a lowercase, hyphenated slug.
fn slugify(input: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;
    for c in input.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            last_was_dash = false;
        } else if !last_was_dash && !slug.is_empty() {
            slug.push('-');
            last_was_dash = true;
        }
    }
    slug.trim_matches('-').to_string()
}

/// Splits text into lowercase alphanumeric tokens, dropping stop words.
fn tokenize(text: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let mut current = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            current.push(c.to_ascii_lowercase());
        } else if !current.is_empty() {
            push_token(&mut tokens, &current);
            current.clear();
        }
    }
    if !current.is_empty() {
        push_token(&mut tokens, &current);
    }
    tokens
}

fn push_token(tokens: &mut HashSet<String>, token: &str) {
    if token.len() < 2 || STOP_WORDS.contains(&token) {
        return;
    }
    tokens.insert(token.to_string());
}

/// Computes the Jaccard-style overlap between query and skill token sets.
fn overlap_score(query: &HashSet<String>, skill: &HashSet<String>) -> f64 {
    if query.is_empty() || skill.is_empty() {
        return 0.0;
    }
    let shared = query.intersection(skill).count();
    (shared as f64) / (query.len() as f64)
}

/// Distills steps into a deduplicated, trimmed list.
fn distill_steps(steps: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for step in steps {
        let cleaned = step.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            continue;
        }
        let clipped = if cleaned.chars().count() > MAX_STEP_CHARS {
            cleaned.chars().take(MAX_STEP_CHARS).collect::<String>()
        } else {
            cleaned
        };
        let key = clipped.to_lowercase();
        if seen.insert(key) {
            out.push(clipped);
        }
    }
    out
}

/// Formats a YAML scalar, quoting values that could be misparsed.
fn yaml_scalar(value: &str) -> String {
    let needs_quote = value.is_empty()
        || value.starts_with(' ')
        || value.ends_with(' ')
        || value.contains(": ")
        || value.contains('#')
        || value.contains('\n')
        || value.contains('\r')
        || value.starts_with('"')
        || value.starts_with('\'')
        || value.starts_with('[')
        || value.starts_with('{')
        || value.starts_with('-');
    if needs_quote {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        value.to_string()
    }
}

/// Returns the first secret marker present in `text`, if any.
fn detect_secret(text: &str) -> Option<&'static str> {
    SECRET_MARKERS
        .iter()
        .copied()
        .find(|marker| text.contains(marker))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn attempt(summary: &str, steps: &[&str], succeeded: bool) -> AttemptRecord {
        AttemptRecord {
            task_summary: summary.to_string(),
            steps: steps.iter().map(|s| s.to_string()).collect(),
            succeeded,
            tool_calls: steps.len(),
            tags: vec!["test".to_string()],
        }
    }

    #[test]
    fn full_five_stage_lifecycle() {
        let record = attempt(
            "Deploy service with analytics",
            &[
                "Build the release artifact",
                "Run the test suite",
                "Push the docker image",
                "Run the test suite",
            ],
            true,
        );

        assert_eq!(SkillStage::Attempt, SkillStage::Attempt);

        let reflection = SkillOptimizer::reflect(&record);
        assert!(reflection.reusable);
        assert_eq!(reflection.suggested_slug, "deploy-service-with-analytics");
        assert_eq!(reflection.distilled_steps.len(), 3);

        let mut candidate = SkillOptimizer::build_candidate(&reflection).unwrap();
        assert_eq!(candidate.stage, SkillStage::Build);
        assert_eq!(candidate.slug, "deploy-service-with-analytics");

        let result =
            SkillOptimizer::qualify_candidate(&mut candidate, &DefaultSkillQualifier::new());
        assert!(result.passed, "notes: {:?}", result.notes);
        assert_eq!(candidate.stage, SkillStage::Replay);
        assert!(!candidate.qualification_notes.is_empty());

        let root = TempDir::new().unwrap();
        let path = SkillOptimizer::promote_to_dir(&candidate, root.path()).unwrap();
        assert_eq!(path, root.path().join(&candidate.slug).join("SKILL.md"));
        assert!(path.is_file());

        let catalog = SkillCatalog::load(root.path()).unwrap();
        let matched = find_replay_match("deploy a service with analytics", &catalog, 0.3)
            .expect("expected a replay match");
        assert_eq!(matched.slug, candidate.slug);
        assert_eq!(matched.name, candidate.name);
        assert!(matched.score > 0.3);
    }

    #[test]
    fn failed_or_trivial_attempt_is_not_reusable() {
        let failed = SkillOptimizer::reflect(&attempt(
            "Fix build",
            &["Run cargo build", "Patch the error"],
            false,
        ));
        assert!(!failed.reusable);
        assert!(!failed.reason.is_empty());
        assert!(SkillOptimizer::build_candidate(&failed).is_none());

        let trivial = SkillOptimizer::reflect(&attempt("List files", &["Run ls"], true));
        assert!(!trivial.reusable);
        assert!(SkillOptimizer::build_candidate(&trivial).is_none());
    }

    #[test]
    fn qualifier_rejects_traversal_broken_frontmatter_and_secrets() {
        let qualifier = DefaultSkillQualifier::new();

        let mut traversal = SkillCandidate {
            slug: "../evil".to_string(),
            name: "evil".to_string(),
            description: "evil".to_string(),
            markdown: "---\nname: evil\ndescription: evil\n---\nBody.\n".to_string(),
            stage: SkillStage::Build,
            qualification_notes: Vec::new(),
            replay_count: 0,
        };
        let result = qualifier.qualify(&traversal);
        assert!(!result.passed);
        assert!(result.notes.iter().any(|n| n.contains("slug")));
        let stage_result = SkillOptimizer::qualify_candidate(&mut traversal, &qualifier);
        assert!(!stage_result.passed);
        assert_eq!(traversal.stage, SkillStage::Qualify);

        let broken = SkillCandidate {
            slug: "valid-slug".to_string(),
            name: "valid".to_string(),
            description: "valid".to_string(),
            markdown: "no frontmatter here".to_string(),
            stage: SkillStage::Build,
            qualification_notes: Vec::new(),
            replay_count: 0,
        };
        let result = qualifier.qualify(&broken);
        assert!(!result.passed);
        assert!(
            result
                .notes
                .iter()
                .any(|n| n.contains("frontmatter") || n.contains("invalid"))
        );

        let leaked = SkillCandidate {
            slug: "leaky".to_string(),
            name: "leaky".to_string(),
            description: "leaky".to_string(),
            markdown:
                "---\nname: leaky\ndescription: leaky\n---\nUse token sk-abcdef123456 to auth.\n"
                    .to_string(),
            stage: SkillStage::Build,
            qualification_notes: Vec::new(),
            replay_count: 0,
        };
        let result = qualifier.qualify(&leaked);
        assert!(!result.passed);
        assert!(result.notes.iter().any(|n| n.contains("secret")));
    }

    #[test]
    fn promote_requires_replay_stage_and_writes_safely() {
        let reflection = SkillOptimizer::reflect(&attempt(
            "Backup database",
            &["Dump the database", "Upload the backup"],
            true,
        ));
        let candidate = SkillOptimizer::build_candidate(&reflection).unwrap();

        let root = TempDir::new().unwrap();
        let error = SkillOptimizer::promote_to_dir(&candidate, root.path()).unwrap_err();
        assert!(matches!(error, SkillError::NotQualified { .. }));
        assert!(fs::read_dir(root.path()).unwrap().next().is_none());
    }

    #[test]
    fn replay_match_returns_none_when_below_threshold() {
        let root = TempDir::new().unwrap();
        let dir = root.path().join("alpha");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            "---\nname: alpha\ndescription: Handle alpha reports\n---\nBody.\n",
        )
        .unwrap();
        let catalog = SkillCatalog::load(root.path()).unwrap();

        assert!(find_replay_match("unrelated zebra query", &catalog, 0.5).is_none());
        assert!(find_replay_match("", &catalog, 0.0).is_none());
        let matched = find_replay_match("handle alpha reports", &catalog, 0.5).unwrap();
        assert_eq!(matched.name, "alpha");
    }

    #[test]
    fn reflect_is_case_insensitive_about_duplicate_steps_and_trims() {
        let record = AttemptRecord {
            task_summary: "  Fix Flaky CI  ".to_string(),
            steps: vec![
                " Run   the tests ".to_string(),
                "run the tests".to_string(),
                "Fix the flaky assertion".to_string(),
                "   ".to_string(),
            ],
            succeeded: true,
            tool_calls: 3,
            tags: Vec::new(),
        };
        let reflection = SkillOptimizer::reflect(&record);
        assert!(reflection.reusable);
        assert_eq!(reflection.suggested_slug, "fix-flaky-ci");
        assert_eq!(reflection.suggested_name, "fix flaky ci");
        assert!(reflection.trigger_description.contains("Fix Flaky CI"));
        assert_eq!(
            reflection.distilled_steps,
            vec!["Run the tests", "Fix the flaky assertion"]
        );
        assert_eq!(reflection.distilled_steps.len(), 2);
    }

    #[test]
    fn attempt_with_no_steps_is_not_reusable() {
        let record = attempt("Empty", &[], true);
        let reflection = SkillOptimizer::reflect(&record);
        assert!(!reflection.reusable);
        assert!(reflection.distilled_steps.is_empty());
        assert!(SkillOptimizer::build_candidate(&reflection).is_none());
    }

    #[test]
    fn build_candidate_returns_none_for_non_reusable_reflection() {
        let reflection = SkillOptimizer::reflect(&attempt("Tiny", &["Only one step"], true));
        assert!(!reflection.reusable);
        assert!(SkillOptimizer::build_candidate(&reflection).is_none());
    }

    #[test]
    fn build_candidate_derives_safe_slug_from_unsafe_suggestion() {
        let mut reflection =
            SkillOptimizer::reflect(&attempt("Do thing", &["Step one", "Step two"], true));
        reflection.suggested_slug = "Weird/Slug Name!!".to_string();
        let candidate = SkillOptimizer::build_candidate(&reflection).unwrap();
        assert_eq!(candidate.slug, "weird-slug-name");
        assert!(is_safe_slug(&candidate.slug));
    }

    #[test]
    fn build_candidate_markdown_parses_and_contains_steps() {
        let reflection = SkillOptimizer::reflect(&attempt(
            "Prepare a release",
            &["Tag the commit", "Draft the changelog"],
            true,
        ));
        let candidate = SkillOptimizer::build_candidate(&reflection).unwrap();
        let path = Path::new("SKILL.md");
        let document = parse_frontmatter(path, &candidate.markdown).unwrap();
        assert_eq!(document.frontmatter.name, candidate.name);
        assert_eq!(document.frontmatter.description, candidate.description);
        assert!(document.body.contains("1. Tag the commit"));
        assert!(document.body.contains("2. Draft the changelog"));
    }

    #[test]
    fn qualifier_rejects_oversized_body() {
        let qualifier = DefaultSkillQualifier::new();
        let body = "x".repeat(MAX_BODY_CHARS + 1);
        let candidate = SkillCandidate {
            slug: "too-long".to_string(),
            name: "too-long".to_string(),
            description: "too-long".to_string(),
            markdown: format!("---\nname: too-long\ndescription: too-long\n---\n{body}\n"),
            stage: SkillStage::Build,
            qualification_notes: Vec::new(),
            replay_count: 0,
        };
        let result = qualifier.qualify(&candidate);
        assert!(!result.passed);
        assert!(result.notes.iter().any(|n| n.contains("exceeds")));
    }

    #[test]
    fn qualifier_rejects_empty_body() {
        let qualifier = DefaultSkillQualifier::new();
        let candidate = SkillCandidate {
            slug: "empty".to_string(),
            name: "empty".to_string(),
            description: "empty".to_string(),
            markdown: "---\nname: empty\ndescription: empty\n---\n   \n".to_string(),
            stage: SkillStage::Build,
            qualification_notes: Vec::new(),
            replay_count: 0,
        };
        let result = qualifier.qualify(&candidate);
        assert!(!result.passed);
        assert!(result.notes.iter().any(|n| n.contains("body")));
    }

    #[test]
    fn qualifier_rejects_every_leaked_secret_marker() {
        let qualifier = DefaultSkillQualifier::new();
        for marker in SECRET_MARKERS {
            let candidate = SkillCandidate {
                slug: "leak".to_string(),
                name: "leak".to_string(),
                description: "leak".to_string(),
                markdown: format!(
                    "---\nname: leak\ndescription: leak\n---\nUse {marker}00000 to auth.\n"
                ),
                stage: SkillStage::Build,
                qualification_notes: Vec::new(),
                replay_count: 0,
            };
            let result = qualifier.qualify(&candidate);
            assert!(!result.passed, "expected rejection for {marker}");
            assert!(result.notes.iter().any(|n| n.contains("secret")));
        }
    }

    #[test]
    fn qualifier_rejects_empty_and_traversal_slugs() {
        let qualifier = DefaultSkillQualifier::new();
        for slug in ["", "../x", "a/b", "UPPER", "has space", "has_underscore"] {
            let candidate = SkillCandidate {
                slug: slug.to_string(),
                name: "x".to_string(),
                description: "x".to_string(),
                markdown: "---\nname: x\ndescription: x\n---\nBody.\n".to_string(),
                stage: SkillStage::Build,
                qualification_notes: Vec::new(),
                replay_count: 0,
            };
            assert!(!is_safe_slug(slug), "slug `{slug}` must be unsafe");
            assert!(!qualifier.qualify(&candidate).passed);
        }
    }

    #[test]
    fn custom_qualifier_is_pluggable() {
        struct AlwaysFail;
        impl SkillQualifier for AlwaysFail {
            fn qualify(&self, _candidate: &SkillCandidate) -> QualificationResult {
                QualificationResult {
                    passed: false,
                    notes: vec!["nope".to_string()],
                }
            }
        }

        let reflection =
            SkillOptimizer::reflect(&attempt("Some task", &["Step one", "Step two"], true));
        let mut candidate = SkillOptimizer::build_candidate(&reflection).unwrap();
        let result = SkillOptimizer::qualify_candidate(&mut candidate, &AlwaysFail);
        assert!(!result.passed);
        assert_eq!(candidate.stage, SkillStage::Qualify);
        assert_eq!(candidate.qualification_notes, vec!["nope".to_string()]);
    }

    #[test]
    fn promote_rejects_unsafe_slug_even_at_replay_stage() {
        let mut candidate = SkillOptimizer::build_candidate(&SkillOptimizer::reflect(&attempt(
            "Task",
            &["Step one", "Step two"],
            true,
        )))
        .unwrap();
        candidate.stage = SkillStage::Replay;
        candidate.slug = "../escape".to_string();

        let root = TempDir::new().unwrap();
        let error = SkillOptimizer::promote_to_dir(&candidate, root.path()).unwrap_err();
        assert!(matches!(error, SkillError::InvalidSlug { .. }));
        assert!(fs::read_dir(root.path()).unwrap().next().is_none());
    }

    #[test]
    fn replay_match_prefers_the_higher_scoring_skill() {
        let root = TempDir::new().unwrap();
        for (dir, name, description) in [
            ("bank", "bank-reconcile", "Reconcile bank statements"),
            ("invoice", "invoice-send", "Send an invoice to a customer"),
        ] {
            let path = root.path().join(dir);
            fs::create_dir_all(&path).unwrap();
            fs::write(
                path.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {description}\n---\nBody.\n"),
            )
            .unwrap();
        }
        let catalog = SkillCatalog::load(root.path()).unwrap();

        let matched = find_replay_match("reconcile bank statements", &catalog, 0.3).unwrap();
        assert_eq!(matched.slug, "bank-reconcile");
        assert_eq!(matched.name, "bank-reconcile");
        assert!(matched.score >= 0.9, "score was {}", matched.score);
    }

    #[test]
    fn stages_and_results_round_trip_through_serde() {
        let stage = SkillStage::Replay;
        let json = serde_json::to_string(&stage).unwrap();
        assert_eq!(json, "\"replay\"");

        let reflection =
            SkillOptimizer::reflect(&attempt("Serialize", &["Step one", "Step two"], true));
        let candidate = SkillOptimizer::build_candidate(&reflection).unwrap();
        let encoded = serde_json::to_string(&candidate).unwrap();
        let decoded: SkillCandidate = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.slug, candidate.slug);
        assert_eq!(decoded.stage, candidate.stage);

        let result = QualificationResult {
            passed: true,
            notes: vec!["ok".to_string()],
        };
        let encoded = serde_json::to_string(&result).unwrap();
        let decoded: QualificationResult = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, result);
    }
}
