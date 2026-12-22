//! Layer 3: offline "dreaming" that consolidates cross-session memory.
//!
//! Consolidation is deterministic on purpose: it merges near-duplicate entries
//! by token Jaccard similarity, keeps the newest of each cluster, caps the
//! survivors and renders a compact summary that can be re-injected later.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::entry::Entry;
use crate::error::Result;
use crate::format::single_line;
use crate::scope::Scope;
use crate::store::Store;

/// Default number of entries consolidation keeps.
pub const DEFAULT_DREAM_MAX_ENTRIES: usize = 40;
/// Default token Jaccard similarity at which two entries merge.
pub const DEFAULT_DREAM_SIMILARITY_THRESHOLD: f64 = 0.75;
/// Default character cap for the rendered summary.
pub const DEFAULT_DREAM_MAX_TOTAL_CHARS: usize = 600;

fn default_dream_max_entries() -> usize {
    DEFAULT_DREAM_MAX_ENTRIES
}

fn default_dream_similarity_threshold() -> f64 {
    DEFAULT_DREAM_SIMILARITY_THRESHOLD
}

fn default_dream_max_total_chars() -> usize {
    DEFAULT_DREAM_MAX_TOTAL_CHARS
}

/// Knobs for one consolidation pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DreamConfig {
    /// Maximum entries kept after consolidation.
    #[serde(default = "default_dream_max_entries")]
    pub max_entries: usize,
    /// Token Jaccard similarity at or above which two entries are
    /// near-duplicates.
    #[serde(default = "default_dream_similarity_threshold")]
    pub similarity_threshold: f64,
    /// Character cap for `consolidated_summary`.
    #[serde(default = "default_dream_max_total_chars")]
    pub max_total_chars: usize,
}

impl Default for DreamConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_DREAM_MAX_ENTRIES,
            similarity_threshold: DEFAULT_DREAM_SIMILARITY_THRESHOLD,
            max_total_chars: DEFAULT_DREAM_MAX_TOTAL_CHARS,
        }
    }
}

/// What one consolidation pass changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamReport {
    /// Entries handed to consolidation.
    pub original_count: usize,
    /// Entries that survived.
    pub kept_count: usize,
    /// Near-duplicate entries merged into a newer entry.
    pub deduplicated_count: usize,
    /// Distinct entries dropped because of `max_entries`.
    pub pruned_overflow_count: usize,
    /// Surviving entries, newest first.
    pub kept_entries: Vec<Entry>,
    /// IDs of every entry that was merged or pruned.
    pub dropped_ids: Vec<String>,
    /// A compact summary of the kept entries.
    pub consolidated_summary: String,
}

/// Consolidates `entries` without touching a store.
pub fn consolidate_cross_session(entries: &[Entry], config: &DreamConfig) -> DreamReport {
    let mut ordered: Vec<&Entry> = entries
        .iter()
        .filter(|entry| !entry.text.trim().is_empty())
        .collect();
    ordered.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });

    // NaN would make every comparison false, silently disabling deduplication.
    let threshold = if config.similarity_threshold.is_nan() {
        0.0
    } else {
        config.similarity_threshold
    };
    let max_entries = config.max_entries;
    let mut kept: Vec<&Entry> = Vec::new();
    let mut kept_tokens: Vec<HashSet<String>> = Vec::new();
    let mut dropped_ids = Vec::new();
    let mut deduplicated_count = 0;
    let mut pruned_overflow_count = 0;

    for entry in ordered {
        let tokens = tokens(&entry.text);
        let duplicate = kept.iter().enumerate().any(|(index, survivor)| {
            survivor.scope == entry.scope
                && survivor.project == entry.project
                && jaccard(&kept_tokens[index], &tokens) >= threshold
        });
        if duplicate {
            deduplicated_count += 1;
            dropped_ids.push(entry.id.clone());
            continue;
        }
        if kept.len() >= max_entries {
            pruned_overflow_count += 1;
            dropped_ids.push(entry.id.clone());
            continue;
        }
        kept.push(entry);
        kept_tokens.push(tokens);
    }

    let consolidated_summary = render_summary(&kept, config.max_total_chars);
    DreamReport {
        original_count: entries.len(),
        kept_count: kept.len(),
        deduplicated_count,
        pruned_overflow_count,
        kept_entries: kept.into_iter().cloned().collect(),
        dropped_ids,
        consolidated_summary,
    }
}

/// Lists the entries visible to `(scope, project)`, consolidates them, deletes
/// everything that was merged or pruned and returns the report.
pub async fn dream_consolidate_store(
    store: &dyn Store,
    scope: Scope,
    project: &str,
    config: &DreamConfig,
) -> Result<DreamReport> {
    let entries = store.list(scope, project).await?;
    let report = consolidate_cross_session(&entries, config);
    for id in &report.dropped_ids {
        store.delete(id).await?;
    }
    Ok(report)
}

/// Lowercased ASCII word tokens plus one token per CJK character, so similarity
/// works for Chinese text as well as English.
fn tokens(text: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let mut word = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() && !is_cjk(ch) {
            word.extend(ch.to_lowercase());
            continue;
        }
        if !word.is_empty() {
            tokens.insert(std::mem::take(&mut word));
        }
        if is_cjk(ch) {
            tokens.insert(ch.to_string());
        }
    }
    if !word.is_empty() {
        tokens.insert(word);
    }
    tokens
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
    )
}

fn jaccard(left: &HashSet<String>, right: &HashSet<String>) -> f64 {
    if left.is_empty() && right.is_empty() {
        return 1.0;
    }
    let union = left.union(right).count();
    if union == 0 {
        return 0.0;
    }
    left.intersection(right).count() as f64 / union as f64
}

/// Number of Unicode scalar values in `text`.
fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// Clips `text` to at most `max` characters, marking the cut with an ellipsis.
fn clip_chars(text: &str, max: usize) -> String {
    if char_len(text) <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    if max == 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Renders the kept entries as `- text` bullets under `# Consolidated memory`,
/// strictly within `max_chars` Unicode characters.
fn render_summary(kept: &[&Entry], max_chars: usize) -> String {
    const HEADER: &str = "# Consolidated memory";
    if kept.is_empty() || max_chars < char_len(HEADER) {
        return String::new();
    }
    let mut out = String::from(HEADER);
    let mut used = char_len(HEADER);
    for entry in kept {
        let remaining = max_chars - used;
        let prefix = 2;
        if remaining <= prefix + 1 {
            break;
        }
        let body = clip_chars(&single_line(&entry.text), remaining - prefix);
        let line_len = 1 + prefix + char_len(&body);
        if line_len > remaining {
            break;
        }
        out.push('\n');
        out.push_str("- ");
        out.push_str(&body);
        used += line_len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distill::id;
    use crate::file_store::FileStore;
    use chrono::DateTime;

    fn entry(scope: Scope, project: &str, text: &str, stamp: i64) -> Entry {
        Entry {
            id: id(scope, project, text),
            project: project.to_string(),
            created_at: DateTime::from_timestamp(stamp, 0).unwrap(),
            ..Entry::new(scope, text)
        }
    }

    fn report_texts(report: &DreamReport) -> Vec<&str> {
        report
            .kept_entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect()
    }

    #[test]
    fn default_config_matches_the_documented_values() {
        let config = DreamConfig::default();
        assert_eq!(config.max_entries, 40);
        assert_eq!(config.similarity_threshold, 0.75);
        assert_eq!(config.max_total_chars, 600);
        let parsed: DreamConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn near_duplicates_merge_into_the_newest_entry() {
        let old = entry(
            Scope::User,
            "",
            "Always run offline tests with cargo test --offline",
            1_000,
        );
        let new = entry(
            Scope::User,
            "",
            "Always run offline tests with cargo test --offline every time",
            2_000,
        );
        let distinct = entry(
            Scope::User,
            "",
            "The repository lints with clippy and denies warnings",
            1_500,
        );

        let report = consolidate_cross_session(
            &[old.clone(), distinct.clone(), new.clone()],
            &DreamConfig::default(),
        );
        assert_eq!(report.original_count, 3);
        assert_eq!(report.kept_count, 2);
        assert_eq!(report.deduplicated_count, 1);
        assert_eq!(report.pruned_overflow_count, 0);
        assert_eq!(report.dropped_ids, vec![old.id.clone()]);
        assert_eq!(
            report_texts(&report),
            vec![new.text.as_str(), distinct.text.as_str()]
        );
        assert!(
            report
                .consolidated_summary
                .starts_with("# Consolidated memory")
        );
        assert!(
            report
                .consolidated_summary
                .contains("cargo test --offline every time")
        );
        assert!(
            !report
                .consolidated_summary
                .contains("cargo test --offline\n")
        );
    }

    #[test]
    fn identical_text_merges_across_uran_normalization() {
        let first = entry(Scope::User, "", "Run make check before committing", 100);
        let second = entry(
            Scope::User,
            "",
            "  run   MAKE CHECK\nbefore committing ",
            200,
        );
        let report =
            consolidate_cross_session(&[first.clone(), second.clone()], &DreamConfig::default());
        assert_eq!(report.kept_entries, vec![second]);
        assert_eq!(report.dropped_ids, vec![first.id.clone()]);
        let distinct = entry(Scope::User, "", "Run make check after committing", 300);
        let report = consolidate_cross_session(&[first, distinct.clone()], &DreamConfig::default());
        assert_eq!(report.kept_count, 2);
        assert!(report.dropped_ids.is_empty());
    }

    #[test]
    fn distinct_scopes_and_projects_are_preserved() {
        let user = entry(
            Scope::User,
            "",
            "Prefer small focused commits always",
            1_000,
        );
        let project_a = entry(
            Scope::Project,
            "/repo/a",
            "Prefer small focused commits always",
            1_200,
        );
        let project_b = entry(
            Scope::Project,
            "/repo/b",
            "Prefer small focused commits always",
            1_400,
        );
        let report = consolidate_cross_session(
            &[user.clone(), project_a.clone(), project_b.clone()],
            &DreamConfig::default(),
        );
        assert_eq!(report.kept_count, 3);
        assert_eq!(report.deduplicated_count, 0);
        assert!(report.dropped_ids.is_empty());
        assert_eq!(
            report_texts(&report),
            vec![
                project_b.text.as_str(),
                project_a.text.as_str(),
                user.text.as_str()
            ]
        );
    }

    #[test]
    fn cjk_near_duplicates_are_similar() {
        let old = entry(
            Scope::User,
            "",
            "每个缓存行必须保持稳定以免破坏提示前缀",
            1_000,
        );
        let new = entry(
            Scope::User,
            "",
            "每个缓存行必须保持稳定，以免破坏提示前缀缓存",
            2_000,
        );
        let report =
            consolidate_cross_session(&[old.clone(), new.clone()], &DreamConfig::default());
        assert_eq!(report.kept_count, 1);
        assert_eq!(report.dropped_ids, vec![old.id]);
        assert_eq!(report.kept_entries[0].id, new.id);
    }

    #[test]
    fn max_entries_enforces_overflow_and_records_dropped_ids() {
        let entries: Vec<Entry> = (0..5)
            .map(|index| {
                entry(
                    Scope::User,
                    "",
                    &format!("Distinct memory number {index} about topic{index}"),
                    1_000 + index as i64,
                )
            })
            .collect();
        let config = DreamConfig {
            max_entries: 2,
            ..DreamConfig::default()
        };
        let report = consolidate_cross_session(&entries, &config);
        assert_eq!(report.original_count, 5);
        assert_eq!(report.kept_count, 2);
        assert_eq!(report.pruned_overflow_count, 3);
        assert_eq!(report.deduplicated_count, 0);
        assert_eq!(report.dropped_ids.len(), 3);
        assert_eq!(
            report_texts(&report),
            vec![entries[4].text.as_str(), entries[3].text.as_str()]
        );
    }

    #[test]
    fn summary_is_strictly_bounded_for_cjk_and_ascii() {
        let entries: Vec<Entry> = (0..30)
            .map(|index| {
                entry(
                    Scope::User,
                    "",
                    &format!("记住第{index}条：缓存行必须保持稳定以免破坏提示前缀和上下文"),
                    1_000 + index as i64,
                )
            })
            .collect();
        for max_total_chars in [0, 1, 5, 20, 21, 40, 100, 600] {
            let config = DreamConfig {
                max_entries: 40,
                similarity_threshold: 1.0,
                max_total_chars,
            };
            let report = consolidate_cross_session(&entries, &config);
            let len = char_len(&report.consolidated_summary);
            assert!(
                len <= max_total_chars,
                "summary len {len} exceeds {max_total_chars}"
            );
            if max_total_chars >= char_len("# Consolidated memory") && report.kept_count > 0 {
                assert!(
                    report
                        .consolidated_summary
                        .starts_with("# Consolidated memory")
                );
            }
        }
    }

    #[tokio::test]
    async fn dream_consolidate_store_cleans_up_a_file_store_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let old = entry(
            Scope::User,
            "",
            "Always run offline tests with cargo test --offline",
            1_000,
        );
        let new = entry(
            Scope::User,
            "",
            "Always run offline tests with cargo test --offline every time",
            2_000,
        );
        let unique = entry(
            Scope::User,
            "",
            "The repository lints with clippy and denies warnings",
            1_500,
        );
        let mut duplicate_on_disk = new.clone();
        duplicate_on_disk.id = "mem_disk_dup".into();
        duplicate_on_disk.created_at = DateTime::from_timestamp(2_100, 0).unwrap();

        store
            .append(vec![
                old.clone(),
                new.clone(),
                unique.clone(),
                duplicate_on_disk.clone(),
            ])
            .await
            .unwrap();

        let report = dream_consolidate_store(&store, Scope::User, "", &DreamConfig::default())
            .await
            .unwrap();
        assert_eq!(report.original_count, 4);
        assert_eq!(report.kept_count, 2);
        assert_eq!(report.deduplicated_count, 2);
        assert_eq!(report.pruned_overflow_count, 0);
        assert!(report.dropped_ids.contains(&old.id));
        assert!(report.dropped_ids.contains(&new.id));
        assert_eq!(report.kept_entries.len(), 2);

        let remaining = store.list(Scope::User, "").await.unwrap();
        assert_eq!(remaining.len(), 2);
        let remaining_ids: HashSet<String> = remaining.into_iter().map(|entry| entry.id).collect();
        assert!(remaining_ids.contains(&unique.id));
        assert!(remaining_ids.contains(&duplicate_on_disk.id));
        assert!(!remaining_ids.contains(&old.id));
        assert!(!remaining_ids.contains(&new.id));

        let raw = std::fs::read_to_string(dir.path().join(crate::store::RAW_FILE_NAME)).unwrap();
        assert!(!raw.contains(&old.id), "{raw}");
        assert!(!raw.contains(&new.id), "{raw}");
        let summary = store.summary("").await.unwrap();
        assert!(!summary.contains(&old.id), "{summary}");
    }
}
