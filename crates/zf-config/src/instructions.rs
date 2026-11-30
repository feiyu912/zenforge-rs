//! Hierarchical agent instruction discovery.
//!
//! Instruction files (`AGENTS.md` and compatible names) are collected from
//! the project root down to the working directory and merged into one
//! model-visible block, broader scopes first. Discovery is read-only and
//! fail-open per file: an unreadable candidate becomes a warning, never an
//! error. Invalid configuration fails loudly.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{ConfigError, Result};

/// The merged content budget (32 KiB).
pub const DEFAULT_MAX_BYTES: usize = 32 * 1024;
/// Ignore any single file larger than this (1 MiB).
pub const DEFAULT_MAX_SOURCE_BYTES: usize = 1024 * 1024;

/// Markers that locate the project root. An explicitly empty list disables
/// parent traversal so only the working directory itself is searched.
pub const DEFAULT_ROOT_MARKERS: &[&str] = &[".git"];

/// Per-directory candidates in precedence order. The first existing
/// candidate wins; `AGENTS.override.md` mirrors the override file, while
/// `ZENFORGE.md` and `CLAUDE.md` are compatibility names.
pub const DEFAULT_FILE_NAMES: &[&str] = &[
    "AGENTS.override.md",
    "AGENTS.md",
    "ZENFORGE.md",
    "CLAUDE.md",
];

/// Controls discovery. The default value uses the documented defaults.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// File or directory names identifying the project root. `None` means
    /// [`DEFAULT_ROOT_MARKERS`]; `Some(vec![])` disables traversal.
    pub root_markers: Option<Vec<String>>,
    /// Candidate instruction filenames per directory.
    pub file_names: Option<Vec<String>>,
    /// An optional user-level instruction file (the broadest scope). It is
    /// skipped silently when missing.
    pub global_path: Option<PathBuf>,
    /// Bounds the merged rendered content. Zero means the default.
    pub max_bytes: usize,
    /// Ignores any single file larger than this. Zero means the default.
    pub max_source_bytes: usize,
}

/// The scope an entry was found in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Project,
}

impl Scope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
        }
    }
}

/// One discovered instruction file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub scope: Scope,
    /// The file text after any budget truncation.
    pub content: String,
    /// Whether the budget cut this entry.
    pub truncated: bool,
}

/// A discovery result. Entries are ordered broad to specific: the global
/// file first, then project root down to the working directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Loaded {
    /// The directory carrying the root marker, or the working directory when
    /// no marker was found.
    pub project_root: PathBuf,
    pub entries: Vec<Entry>,
    pub warnings: Vec<String>,
}

impl Loaded {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Merges the discovered entries into one model-visible block stating
    /// the precedence contract.
    pub fn render(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        out.push_str("# Project instructions\n\n");
        out.push_str(
            "The following instruction files were discovered from the project root down to the working directory, broader scopes first. More specific instructions take precedence over broader ones. They do not override system, developer, or direct user instructions.\n",
        );
        for entry in &self.entries {
            out.push_str("\n## ");
            out.push_str(&entry.path.to_string_lossy());
            if entry.scope == Scope::Global {
                out.push_str(" (user-global)");
            }
            if entry.truncated {
                out.push_str(" (truncated to fit the instruction budget)");
            }
            out.push_str("\n\n");
            out.push_str(entry.content.trim());
            out.push('\n');
        }
        if !self.warnings.is_empty() {
            out.push_str("\n(Instruction discovery warnings: ");
            out.push_str(&self.warnings.join("; "));
            out.push_str(")\n");
        }
        out
    }
}

/// Searches upward from `dir` for the project root, then collects
/// instruction files root-first. `dir` is resolved to an absolute path; a
/// missing directory is an error because the caller's working directory is
/// misconfigured.
pub fn discover(dir: impl AsRef<Path>, config: &Config) -> Result<Loaded> {
    validate(config)?;
    let names: Vec<String> = config.file_names.clone().unwrap_or_else(|| {
        DEFAULT_FILE_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect()
    });
    let markers: Vec<String> = config.root_markers.clone().unwrap_or_else(|| {
        DEFAULT_ROOT_MARKERS
            .iter()
            .map(|marker| marker.to_string())
            .collect()
    });
    let max_bytes = if config.max_bytes == 0 {
        DEFAULT_MAX_BYTES
    } else {
        config.max_bytes
    };
    let max_source = if config.max_source_bytes == 0 {
        DEFAULT_MAX_SOURCE_BYTES
    } else {
        config.max_source_bytes
    };

    let abs_dir = std::path::absolute(dir.as_ref()).map_err(|error| {
        ConfigError::Invalid(format!("resolve instructions directory: {error}"))
    })?;
    if !abs_dir.is_dir() {
        return Err(ConfigError::Invalid(format!(
            "instructions directory \"{}\" is not accessible",
            abs_dir.display()
        )));
    }

    let mut warnings = Vec::new();
    let mut entries = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(global) = config
        .global_path
        .as_ref()
        .filter(|path| !path.as_os_str().is_empty())
        && let Some(entry) = read_source(global, Scope::Global, max_source, &mut warnings)
        && seen.insert(entry.path.clone())
    {
        entries.push(entry);
    }

    let (project_root, chain) = search_chain(&abs_dir, &markers);
    for current in chain {
        for name in &names {
            let candidate = current.join(name);
            let Some(entry) = read_source(&candidate, Scope::Project, max_source, &mut warnings)
            else {
                continue;
            };
            // First existing candidate wins per directory; a file already
            // collected (for example the global file) is not duplicated.
            if seen.insert(entry.path.clone()) {
                entries.push(entry);
            }
            break;
        }
    }

    let (entries, budget_warnings) = apply_budget(entries, max_bytes);
    warnings.extend(budget_warnings);
    Ok(Loaded {
        project_root,
        entries,
        warnings,
    })
}

fn validate(config: &Config) -> Result<()> {
    if let Some(names) = &config.file_names {
        for name in names {
            validate_name_component("fileNames", name)?;
        }
    }
    if let Some(markers) = &config.root_markers {
        for marker in markers {
            validate_name_component("rootMarkers", marker)?;
        }
    }
    if let Some(global) = &config.global_path
        && global.to_string_lossy().contains('\0')
    {
        return Err(ConfigError::Invalid(
            "instructions globalPath must not contain NUL".into(),
        ));
    }
    Ok(())
}

/// Rejects path syntax in per-directory candidate names before any
/// filesystem probe.
fn validate_name_component(field: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(ConfigError::Invalid(format!(
            "instructions {field} must not contain an empty name"
        )));
    }
    if value.contains('\0')
        || value.contains('/')
        || value.contains('\\')
        || value == "."
        || value == ".."
        || value.contains(':')
    {
        return Err(ConfigError::Invalid(format!(
            "instructions {field} entry \"{value}\" must be a plain filename without path syntax"
        )));
    }
    Ok(())
}

/// Returns the project root and the inclusive root-first directory chain
/// down to `dir`. With traversal disabled or no marker found, the chain is
/// `dir` alone.
fn search_chain(dir: &Path, markers: &[String]) -> (PathBuf, Vec<PathBuf>) {
    let mut root: Option<PathBuf> = None;
    if !markers.is_empty() {
        let mut current = dir.to_path_buf();
        loop {
            if markers.iter().any(|marker| current.join(marker).exists()) {
                root = Some(current.clone());
                break;
            }
            let Some(parent) = current.parent() else {
                break;
            };
            if parent == current {
                break;
            }
            current = parent.to_path_buf();
        }
    }
    let Some(root) = root else {
        return (dir.to_path_buf(), vec![dir.to_path_buf()]);
    };

    let mut chain = Vec::new();
    let mut current = dir.to_path_buf();
    loop {
        chain.push(current.clone());
        if current == root {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    chain.reverse();
    (root, chain)
}

fn read_source(
    path: &Path,
    scope: Scope,
    max_source: usize,
    warnings: &mut Vec<String>,
) -> Option<Entry> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            if scope == Scope::Project && error.kind() != std::io::ErrorKind::NotFound {
                warnings.push(format!("skipped {}: {error}", path.display()));
            }
            return None;
        }
    };
    if metadata.is_dir() {
        return None;
    }
    if metadata.len() > max_source as u64 {
        warnings.push(format!(
            "skipped {}: {} bytes exceeds maxSourceBytes {max_source}",
            path.display(),
            metadata.len()
        ));
        return None;
    }
    match fs::read(path) {
        Ok(bytes) => Some(Entry {
            path: path.to_path_buf(),
            scope,
            content: String::from_utf8_lossy(&bytes).into_owned(),
            truncated: false,
        }),
        Err(error) => {
            warnings.push(format!("skipped {}: {error}", path.display()));
            None
        }
    }
}

/// Keeps entries from most specific to broadest while they fit in
/// `max_bytes`. Once an entry no longer fits, it and every broader entry are
/// dropped whole. Truncation happens only when the most specific file alone
/// exceeds the budget. The returned slice preserves broad-first render
/// order.
fn apply_budget(entries: Vec<Entry>, max_bytes: usize) -> (Vec<Entry>, Vec<String>) {
    let mut kept: VecDeque<Entry> = VecDeque::new();
    let mut warnings = Vec::new();
    let mut omitted = Vec::new();
    let mut remaining = max_bytes;

    for index in (0..entries.len()).rev() {
        let entry = &entries[index];
        let size = entry.content.len();
        if size <= remaining {
            remaining -= size;
            kept.push_front(entry.clone());
            continue;
        }
        if kept.is_empty() && remaining > 0 {
            let mut truncated_entry = entry.clone();
            truncated_entry.content = truncate_utf8(&entry.content, remaining);
            truncated_entry.truncated = true;
            warnings.push(format!(
                "truncated {} from {size} to {} bytes",
                entry.path.display(),
                truncated_entry.content.len()
            ));
            kept.push_front(truncated_entry);
            remaining = 0;
            continue;
        }
        for broader in (0..=index).rev() {
            omitted.push(entries[broader].path.to_string_lossy().to_string());
        }
        break;
    }

    if !omitted.is_empty() {
        warnings.insert(
            0,
            format!(
                "omitted {}: instruction budget {max_bytes} bytes exhausted by more specific files",
                omitted.join(", ")
            ),
        );
    }
    (kept.into(), warnings)
}

fn truncate_utf8(content: &str, max: usize) -> String {
    if content.len() <= max {
        return content.to_string();
    }
    let mut cut = &content.as_bytes()[..max];
    while !cut.is_empty() && std::str::from_utf8(cut).is_err() {
        cut = &cut[..cut.len() - 1];
    }
    String::from_utf8_lossy(cut).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn discovers_root_first_with_first_candidate_winning() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write_file(&root.join(".git").join("HEAD"), "ref");
        write_file(&root.join("AGENTS.md"), "root rules");
        write_file(&root.join("sub").join("AGENTS.md"), "sub rules");
        write_file(&root.join("sub").join("ZENFORGE.md"), "compat rules");

        let loaded = discover(root.join("sub"), &Config::default()).unwrap();
        assert_eq!(loaded.project_root, root);
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.entries[0].content, "root rules");
        assert_eq!(loaded.entries[1].content, "sub rules");
        assert_eq!(loaded.entries[0].scope, Scope::Project);
    }

    #[test]
    fn override_file_wins_and_global_is_broadest() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write_file(&root.join(".git").join("HEAD"), "ref");
        write_file(&root.join("AGENTS.md"), "standard");
        write_file(&root.join("AGENTS.override.md"), "override");

        let loaded = discover(root, &Config::default()).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].content, "override");

        let global = tempfile::tempdir().unwrap();
        let global_path = global.path().join("AGENTS.md");
        write_file(&global_path, "global rules");
        let loaded = discover(
            root,
            &Config {
                global_path: Some(global_path),
                ..Config::default()
            },
        )
        .unwrap();
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.entries[0].scope, Scope::Global);
        assert_eq!(loaded.entries[0].content, "global rules");
        assert!(loaded.render().contains("(user-global)"));
    }

    #[test]
    fn missing_global_file_is_silent() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("AGENTS.md"), "project rules");
        let loaded = discover(
            root.path(),
            &Config {
                global_path: Some(root.path().join("absent.md")),
                ..Config::default()
            },
        )
        .unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn budget_drops_broader_files_before_truncating_specific_ones() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write_file(&root.join(".git").join("HEAD"), "ref");
        write_file(&root.join("AGENTS.md"), &"b".repeat(100));
        write_file(&root.join("mid").join("AGENTS.md"), &"m".repeat(100));
        write_file(
            &root.join("mid").join("deep").join("AGENTS.md"),
            &"d".repeat(60),
        );

        let loaded = discover(
            root.join("mid").join("deep"),
            &Config {
                max_bytes: 180,
                ..Config::default()
            },
        )
        .unwrap();
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.entries[0].content, "m".repeat(100));
        assert_eq!(loaded.entries[1].content, "d".repeat(60));
        assert!(!loaded.entries[0].truncated && !loaded.entries[1].truncated);
        let warnings = loaded.warnings.join("\n");
        assert!(warnings.contains("omitted"));
        assert!(warnings.contains(&root.join("AGENTS.md").to_string_lossy().to_string()));
        assert!(!warnings.contains("truncated"));
    }

    #[test]
    fn truncates_on_a_rune_boundary() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("AGENTS.md"), "日本語テキスト");
        let loaded = discover(
            root.path(),
            &Config {
                max_bytes: 7,
                ..Config::default()
            },
        )
        .unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].content, "日本");
        assert!(loaded.entries[0].truncated);
    }

    #[test]
    fn max_source_bytes_skips_large_files() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("AGENTS.md"), &"x".repeat(500));
        let loaded = discover(
            root.path(),
            &Config {
                max_source_bytes: 100,
                ..Config::default()
            },
        )
        .unwrap();
        assert!(loaded.is_empty());
        assert!(loaded.warnings[0].contains("maxSourceBytes"));
    }

    #[test]
    fn traversal_only_happens_with_a_marker() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("AGENTS.md"), "root rules");
        write_file(&root.path().join("sub").join("AGENTS.md"), "sub rules");

        let loaded = discover(root.path().join("sub"), &Config::default()).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].content, "sub rules");
        assert_eq!(loaded.project_root, root.path().join("sub"));

        let disabled = discover(
            root.path().join("sub"),
            &Config {
                root_markers: Some(Vec::new()),
                ..Config::default()
            },
        )
        .unwrap();
        assert_eq!(disabled.entries.len(), 1);
        assert_eq!(disabled.entries[0].content, "sub rules");
    }

    #[test]
    fn custom_markers_and_names_are_honoured() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write_file(&root.join(".project").join("marker"), "");
        write_file(&root.join("RULES.md"), "custom root");
        write_file(&root.join("deep").join("RULES.md"), "custom deep");

        let loaded = discover(
            root.join("deep"),
            &Config {
                root_markers: Some(vec![".project".into()]),
                file_names: Some(vec!["RULES.md".into()]),
                ..Config::default()
            },
        )
        .unwrap();
        assert_eq!(loaded.project_root, root);
        assert_eq!(loaded.entries.len(), 2);
    }

    #[test]
    fn rejects_path_syntax_and_missing_directories() {
        let root = tempfile::tempdir().unwrap();
        for names in [
            vec!["../evil.md".to_string()],
            vec!["sub/dir.md".into()],
            vec![String::new()],
        ] {
            assert!(
                discover(
                    root.path(),
                    &Config {
                        file_names: Some(names),
                        ..Config::default()
                    }
                )
                .is_err()
            );
        }
        assert!(
            discover(
                root.path(),
                &Config {
                    root_markers: Some(vec!["..".into()]),
                    ..Config::default()
                }
            )
            .is_err()
        );
        assert!(discover(root.path().join("absent"), &Config::default()).is_err());
    }

    #[test]
    fn render_states_the_precedence_contract() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("AGENTS.md"), "be careful");
        let loaded = discover(root.path(), &Config::default()).unwrap();
        let rendered = loaded.render();
        for expected in [
            "# Project instructions",
            "More specific instructions take precedence over broader ones",
            "do not override system, developer, or direct user instructions",
            "be careful",
        ] {
            assert!(
                rendered.contains(expected),
                "missing {expected}:\n{rendered}"
            );
        }
        assert!(Loaded::default().render().is_empty());
    }
}
