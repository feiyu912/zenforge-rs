//! Layer 1: a compaction-surviving working scratchpad for one session.
//!
//! The scratchpad is a small, human-readable JSON document that stays on disk
//! while the conversation is compacted away. It is re-injected as a bounded
//! markdown block right after compaction so the model keeps the goal, the
//! settled facts and the constraints that must not be lost.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};
use crate::format::single_line;

/// The working memory of one session, small enough to re-inject verbatim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMemory {
    /// The session's current goal, empty when unset.
    #[serde(default)]
    pub goal: String,
    /// Facts the session has established and that must survive compaction.
    #[serde(default)]
    pub confirmed_facts: Vec<String>,
    /// Files the session has read or edited.
    #[serde(default)]
    pub active_files: Vec<String>,
    /// Rules and limits the session must respect.
    #[serde(default)]
    pub constraints: Vec<String>,
    /// Questions still open when the session was checkpointed.
    #[serde(default)]
    pub open_questions: Vec<String>,
}

impl SessionMemory {
    /// Reports whether nothing has been recorded yet.
    pub fn is_empty(&self) -> bool {
        self.goal.trim().is_empty()
            && self.confirmed_facts.is_empty()
            && self.active_files.is_empty()
            && self.constraints.is_empty()
            && self.open_questions.is_empty()
    }

    /// Records a confirmed fact, trimmed to one line and deduplicated
    /// case-insensitively.
    pub fn add_fact(&mut self, fact: impl Into<String>) {
        push_unique(&mut self.confirmed_facts, &fact.into(), true);
    }

    /// Records an active file path, deduplicated. Paths keep their exact case.
    pub fn add_file(&mut self, path: impl Into<String>) {
        push_unique(&mut self.active_files, &path.into(), false);
    }

    /// Records a constraint, trimmed to one line and deduplicated
    /// case-insensitively.
    pub fn add_constraint(&mut self, constraint: impl Into<String>) {
        push_unique(&mut self.constraints, &constraint.into(), true);
    }

    /// Renders a crisp `# Session memory` markdown block whose length in
    /// Unicode characters never exceeds `max_chars`.
    ///
    /// Sections that do not fit are cut from the end; an item that only
    /// partly fits is truncated with an ellipsis. Returns an empty string when
    /// nothing is recorded or `max_chars` is too small for the header.
    pub fn render_compact(&self, max_chars: usize) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut out = Renderer::new(max_chars);
        out.line("# Session memory");
        if !self.goal.trim().is_empty() {
            let goal = single_line(&self.goal);
            if !out.blank_then(&format!("Goal: {goal}")) {
                return out.finish();
            }
        }
        let sections: [(&str, &[String]); 4] = [
            ("Confirmed facts", &self.confirmed_facts),
            ("Active files", &self.active_files),
            ("Constraints", &self.constraints),
            ("Open questions", &self.open_questions),
        ];
        for (heading, items) in sections {
            let items: Vec<&String> = items
                .iter()
                .filter(|item| !item.trim().is_empty())
                .collect();
            if items.is_empty() {
                continue;
            }
            if !out.blank_then(&format!("## {heading}")) {
                break;
            }
            let mut complete = true;
            for item in items {
                if !out.bullet(&single_line(item)) {
                    complete = false;
                    break;
                }
            }
            if !complete {
                break;
            }
        }
        out.finish()
    }

    /// Loads the scratchpad from a JSON file, returning the default when the
    /// file does not exist yet.
    pub fn load_from_file(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(data) => Ok(serde_json::from_str(&data)?),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    /// Writes the scratchpad as pretty JSON through a temporary file and a
    /// rename, so a crash never leaves half a document behind.
    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        let data = serde_json::to_vec_pretty(self)?;
        write_atomic(path, &data)
    }
}

/// Trims to a single line, skips empty input and appends unless the value is
/// already present (case-insensitively when `fold_case` is set).
fn push_unique(target: &mut Vec<String>, value: &str, fold_case: bool) {
    let value = single_line(value);
    if value.is_empty() {
        return;
    }
    let duplicate = target.iter().any(|existing| {
        if fold_case {
            existing.to_lowercase() == value.to_lowercase()
        } else {
            existing == &value
        }
    });
    if !duplicate {
        target.push(value);
    }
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

/// Accumulates markdown lines under a strict character budget.
struct Renderer {
    out: String,
    len: usize,
    max: usize,
}

impl Renderer {
    fn new(max: usize) -> Self {
        Self {
            out: String::new(),
            len: 0,
            max,
        }
    }

    fn remaining(&self) -> usize {
        self.max.saturating_sub(self.len)
    }

    fn fits(&self, text: &str) -> bool {
        char_len(text) <= self.remaining()
    }

    /// Appends a heading line if the budget still allows it.
    fn line(&mut self, text: &str) -> bool {
        if !self.fits(text) {
            return false;
        }
        self.push(text);
        true
    }

    /// Adds a blank separator (reusing the previous newline) and then the
    /// heading, but only when the heading fits in full.
    fn blank_then(&mut self, text: &str) -> bool {
        let sep = if self.out.is_empty() || self.out.ends_with('\n') {
            0
        } else {
            1
        };
        let needed = sep + char_len(text);
        if needed > self.remaining() {
            return false;
        }
        if sep == 1 {
            self.out.push('\n');
            self.len += 1;
        }
        self.out.push_str(text);
        self.len += char_len(text);
        true
    }

    /// Appends `- text`, clipping the text with an ellipsis when only part of
    /// it fits. Returns false when not even the bullet prefix fits.
    fn bullet(&mut self, text: &str) -> bool {
        const PREFIX: &str = "- ";
        let sep = usize::from(!self.out.is_empty() && !self.out.ends_with('\n'));
        let overhead = sep + PREFIX.len() + 1;
        if overhead > self.remaining() {
            return false;
        }
        let body = clip_chars(text, self.remaining() - sep - PREFIX.len());
        if sep == 1 {
            self.out.push('\n');
        }
        self.out.push_str(PREFIX);
        self.out.push_str(&body);
        self.len += overhead - 1 + char_len(&body);
        true
    }

    fn push(&mut self, text: &str) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
            self.len += 1;
        }
        self.out.push_str(text);
        self.len += char_len(text);
    }

    fn finish(self) -> String {
        self.out
    }
}

/// Writes `data` beside `path` and renames it into place.
fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write as _;

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let (temp_path, mut temp) = create_temp(dir)?;
    let written = temp.write_all(data).and_then(|()| temp.flush());
    drop(temp);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error.into());
    }
    if let Err(error) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error.into());
    }
    Ok(())
}

fn create_temp(dir: &Path) -> Result<(PathBuf, std::fs::File)> {
    for attempt in 0..32u32 {
        let candidate = dir.join(format!(
            ".session-memory-{}-{attempt}.tmp",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(MemoryError::Io(std::io::Error::other(
        "could not create a temporary session memory file",
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_memory_is_empty_and_renders_nothing() {
        let memory = SessionMemory::default();
        assert!(memory.is_empty());
        assert_eq!(memory.render_compact(500), "");
    }

    #[test]
    fn add_methods_trim_to_one_line_and_deduplicate() {
        let mut memory = SessionMemory::default();
        memory.add_fact("  runs tests\nwith   make check ");
        memory.add_fact("RUNS TESTS WITH MAKE CHECK");
        memory.add_fact("   ");
        assert_eq!(memory.confirmed_facts, vec!["runs tests with make check"]);

        memory.add_file(" src/lib.rs ");
        memory.add_file("src/lib.rs");
        memory.add_file("SRC/lib.rs");
        assert_eq!(memory.active_files, vec!["src/lib.rs", "SRC/lib.rs"]);

        memory.add_constraint("Never run online commands");
        memory.add_constraint("never run online commands");
        assert_eq!(memory.constraints, vec!["Never run online commands"]);

        assert!(!memory.is_empty());
    }

    #[test]
    fn file_roundtrip_persists_every_section_and_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("session_memory.json");

        let loaded = SessionMemory::load_from_file(&path).unwrap();
        assert_eq!(loaded, SessionMemory::default());

        let mut memory = SessionMemory {
            goal: "Ship the memory layer".into(),
            ..SessionMemory::default()
        };
        memory.add_fact("Tests run offline");
        memory.add_file("crates/zf-memory/src/lib.rs");
        memory.add_constraint("Touch no other crate");
        memory.open_questions.push("When to dream?".into());
        memory.save_to_file(&path).unwrap();

        let mut reloaded = SessionMemory::load_from_file(&path).unwrap();
        assert_eq!(reloaded, memory);

        reloaded.add_fact("Second fact");
        reloaded.save_to_file(&path).unwrap();
        let again = SessionMemory::load_from_file(&path).unwrap();
        assert_eq!(again.confirmed_facts.len(), 2);

        let leftovers = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn render_compact_contains_the_sections_in_order() {
        let mut memory = SessionMemory {
            goal: "Ship the memory layer".into(),
            ..SessionMemory::default()
        };
        memory.add_fact("Tests run offline");
        memory.add_file("src/lib.rs");
        memory.add_constraint("Touch no other crate");
        memory.open_questions.push("When to dream?".into());

        let rendered = memory.render_compact(2000);
        assert!(rendered.starts_with("# Session memory"));
        let goal = rendered.find("Goal: Ship the memory layer").unwrap();
        let facts = rendered.find("## Confirmed facts").unwrap();
        let files = rendered.find("## Active files").unwrap();
        let constraints = rendered.find("## Constraints").unwrap();
        let questions = rendered.find("## Open questions").unwrap();
        assert!(goal < facts && facts < files && files < constraints && constraints < questions);
        assert!(rendered.contains("- Tests run offline"));
        assert!(rendered.contains("- src/lib.rs"));
        assert!(rendered.contains("- Touch no other crate"));
        assert!(rendered.contains("- When to dream?"));
    }

    #[test]
    fn render_compact_is_strictly_bounded_for_cjk_and_ascii() {
        let mut memory = SessionMemory {
            goal: "实现三层记忆架构并保证压缩后仍可恢复".repeat(4),
            ..SessionMemory::default()
        };
        for index in 0..20 {
            memory.add_fact(format!("事实{index}：缓存行必须保持稳定且不破坏提示前缀"));
            memory.add_file(format!("crates/zf-memory/src/file_{index}.rs"));
            memory.add_constraint(format!("constraint {index}: keep every answer short"));
        }
        memory.open_questions.push("还需要思考什么？".repeat(5));

        let full = char_len(&memory.render_compact(100_000));
        assert!(full > 300, "fixture must overflow budgets: {full}");

        for limit in 1..(full * 2) {
            let rendered = memory.render_compact(limit);
            assert!(
                char_len(&rendered) <= limit,
                "rendered {} chars for limit {limit}",
                char_len(&rendered)
            );
            if limit >= char_len("# Session memory") {
                assert!(rendered.starts_with("# Session memory"), "limit {limit}");
            } else {
                assert!(rendered.is_empty(), "limit {limit}");
            }
        }

        let tight = memory.render_compact(60);
        assert!(char_len(&tight) <= 60);
        assert!(tight.contains('#'), "tight render keeps a markdown heading");
        assert!(tight.contains('…') || tight.lines().all(|line| !line.ends_with('…')));
    }
}
