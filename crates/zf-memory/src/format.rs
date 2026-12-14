//! The on-disk block format: rendering, parsing and flattening.

use chrono::{DateTime, SecondsFormat, Utc};

use crate::entry::Entry;
use crate::scope::{Scope, parse_scope};

/// Renders one entry as a human-readable, greppable markdown block.
pub fn render_entry(entry: &Entry) -> String {
    let mut out = String::new();
    out.push_str(&format!("\n## {}\n", entry.id));
    out.push_str(&format!("- scope: {}\n", entry.scope.as_str()));
    if !entry.project.is_empty() {
        out.push_str(&format!("- project: {}\n", entry.project));
    }
    if !entry.run_id.is_empty() {
        out.push_str(&format!("- run: {}\n", entry.run_id));
    }
    if !entry.source.is_empty() {
        out.push_str(&format!("- source: {}\n", entry.source));
    }
    let created = entry
        .created_at
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    out.push_str(&format!("- created: {created}\n"));
    if !entry.tags.is_empty() {
        out.push_str(&format!("- tags: {}\n", entry.tags.join(", ")));
    }
    for citation in &entry.citations {
        out.push_str(&format!("- citation: {citation}\n"));
    }
    out.push_str(&format!("- text: {}\n", single_line(&entry.text)));
    out
}

/// Renders the injected form: a citation-tagged bullet naming its run.
pub fn render_summary_line(entry: &Entry) -> String {
    let mut line = format!("\n- {}", single_line(&entry.text));
    if !entry.run_id.is_empty() {
        line.push_str(&format!(" (run {})", entry.run_id));
    }
    if !entry.citations.is_empty() {
        line.push_str(&format!(" [{}]", entry.citations.join(", ")));
    }
    line
}

/// Flattens text so a block cannot inject new structure.
pub fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses the block format, skipping anything malformed rather than failing:
/// one bad block must not hide every memory.
pub fn parse_raw(text: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut current: Option<Entry> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(id) = trimmed.strip_prefix("## ") {
            flush(&mut entries, current.take());
            current = Some(Entry {
                id: id.trim().to_string(),
                ..Entry::new(Scope::User, "")
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(value) = trimmed.strip_prefix("- scope: ") {
            if let Ok(scope) = parse_scope(value) {
                entry.scope = scope;
            }
        } else if let Some(value) = trimmed.strip_prefix("- project: ") {
            entry.project = value.trim().to_string();
        } else if let Some(value) = trimmed.strip_prefix("- run: ") {
            entry.run_id = value.trim().to_string();
        } else if let Some(value) = trimmed.strip_prefix("- source: ") {
            entry.source = value.trim().to_string();
        } else if let Some(value) = trimmed.strip_prefix("- created: ") {
            if let Ok(parsed) = DateTime::parse_from_rfc3339(value.trim()) {
                entry.created_at = parsed.with_timezone(&Utc);
            }
        } else if let Some(value) = trimmed.strip_prefix("- tags: ") {
            for tag in value.split(',') {
                if !tag.trim().is_empty() {
                    entry.tags.push(tag.trim().to_string());
                }
            }
        } else if let Some(value) = trimmed.strip_prefix("- citation: ") {
            entry.citations.push(value.trim().to_string());
        } else if let Some(value) = trimmed.strip_prefix("- text: ") {
            entry.text = value.trim().to_string();
        }
    }
    flush(&mut entries, current);
    entries
}

fn flush(entries: &mut Vec<Entry>, current: Option<Entry>) {
    let Some(entry) = current else {
        return;
    };
    if !entry.text.trim().is_empty() && !entry.id.is_empty() {
        entries.push(entry);
    }
}

/// Orders entries oldest first, breaking ties by ID so the result is stable.
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Entry {
        Entry {
            id: "mem_abc".into(),
            scope: Scope::Project,
            project: "/repo/a".into(),
            run_id: "run_1".into(),
            text: "run tests\nwith make check".into(),
            created_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            source: "model".into(),
            tags: vec!["ci".into(), "testing".into()],
            citations: vec!["Makefile".into()],
        }
    }

    #[test]
    fn render_and_parse_round_trip() {
        let entry = sample();
        let parsed = parse_raw(&render_entry(&entry));
        assert_eq!(parsed.len(), 1);
        let mut expected = entry.clone();
        expected.text = single_line(&entry.text);
        assert_eq!(parsed[0], expected);
    }

    #[test]
    fn malformed_blocks_are_skipped_and_sorting_is_stable() {
        let raw = "## mem_ok\n- text: kept\n\n## mem_empty\n- text:   \n";
        assert_eq!(parse_raw(raw).len(), 1);

        let mut entries = vec![
            Entry {
                id: "b".into(),
                ..Entry::new(Scope::User, "second")
            },
            Entry {
                id: "a".into(),
                ..Entry::new(Scope::User, "first")
            },
        ];
        sort_entries(&mut entries);
        assert_eq!(
            entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert_eq!(single_line(" a \n b\tc "), "a b c");
    }
}
