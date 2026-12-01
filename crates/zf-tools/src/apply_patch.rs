//! Port of zenforge's `applypatch` package.
//!
//! Implements the Codex/zenforge `*** Begin Patch` grammar: add, update,
//! delete and move operations with context-based fuzzy matching. Every path
//! is resolved through [`crate::paths`] so patches cannot escape the
//! workspace root.
//!
//! The grammar, parser mode machine, and the four-pass line matcher mirror
//! `zenforge/applypatch` and Codex's `apply-patch` crate. The applier works
//! directly against the filesystem under the workspace root.

use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};

use crate::Tool;
use crate::paths;

/// Patch envelope markers.
pub const BEGIN_PATCH: &str = "*** Begin Patch";
pub const END_PATCH: &str = "*** End Patch";
pub const ADD_FILE: &str = "*** Add File: ";
pub const DELETE_FILE: &str = "*** Delete File: ";
pub const UPDATE_FILE: &str = "*** Update File: ";
pub const MOVE_TO: &str = "*** Move to: ";
pub const END_OF_FILE: &str = "*** End of File";
pub const CHANGE_CONTEXT: &str = "@@ ";

/// One file operation parsed from a patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub kind: HunkKind,
    /// Affected path; for a move this is the source.
    pub path: String,
    /// Destination for an update hunk carrying `*** Move to:`.
    pub move_path: Option<String>,
    /// New body for an add hunk.
    pub contents: String,
    /// Ordered `@@`-delimited sections of an update hunk.
    pub chunks: Vec<Chunk>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkKind {
    Add,
    Delete,
    Update,
}

/// One `@@`-delimited change section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chunk {
    /// Optional `@@ <text>` locator that anchors the chunk.
    pub context: Option<String>,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
    /// Anchor the chunk at the end of the file.
    pub end_of_file: bool,
}

impl Chunk {
    fn push_context(&mut self, line: &str) {
        self.old_lines.push(line.to_string());
        self.new_lines.push(line.to_string());
    }

    fn is_empty(&self) -> bool {
        self.old_lines.is_empty() && self.new_lines.is_empty()
    }
}

/// Summary of what a patch changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyResult {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
}

impl ApplyResult {
    /// Render the git-style summary the reference tool returns.
    pub fn summary(&self) -> String {
        let mut out = String::from("Success. Updated the following files:\n");
        for path in &self.added {
            out.push_str(&format!("A {path}\n"));
        }
        for path in &self.modified {
            out.push_str(&format!("M {path}\n"));
        }
        for path in &self.deleted {
            out.push_str(&format!("D {path}\n"));
        }
        out
    }
}

fn invalid(message: impl Into<String>) -> ZfError {
    ZfError::Tool(format!("invalid patch: {}", message.into()))
}

fn invalid_hunk(line: usize, message: impl Into<String>) -> ZfError {
    ZfError::Tool(format!("invalid hunk at line {line}, {}", message.into()))
}

/// Parse a patch document into ordered hunks.
///
/// Markers tolerate surrounding whitespace and an optional `<<'EOF' … EOF`
/// heredoc wrapper (which models sometimes emit around shell-style input).
pub fn parse(text: &str) -> Result<Vec<Hunk>> {
    let trimmed = text.trim();
    let mut lines: Vec<&str> = trimmed.split('\n').collect();
    if let Some(unwrapped) = unwrap_heredoc(&lines) {
        lines = unwrapped;
    }
    if lines.first().map(|l| l.trim()) != Some(BEGIN_PATCH) {
        return Err(invalid(format!(
            "The first line of the patch must be '{BEGIN_PATCH}'"
        )));
    }
    if lines.last().map(|l| l.trim()) != Some(END_PATCH) {
        return Err(invalid(format!(
            "The last line of the patch must be '{END_PATCH}'"
        )));
    }
    let body = &lines[1..lines.len() - 1];
    Parser::new(body).parse()
}

fn unwrap_heredoc<'a>(lines: &[&'a str]) -> Option<Vec<&'a str>> {
    if lines.len() < 4 {
        return None;
    }
    let first = lines[0];
    let last = lines[lines.len() - 1];
    let wrapped = matches!(first, "<<EOF" | "<<'EOF'" | "<<\"EOF\"") && last.ends_with("EOF");
    wrapped.then(|| lines[1..lines.len() - 1].to_vec())
}

struct Parser<'a> {
    lines: &'a [&'a str],
    index: usize,
    hunks: Vec<Hunk>,
}

impl<'a> Parser<'a> {
    fn new(lines: &'a [&'a str]) -> Self {
        Self {
            lines,
            index: 0,
            hunks: Vec::new(),
        }
    }

    fn number(&self) -> usize {
        self.index + 2
    }

    fn parse(mut self) -> Result<Vec<Hunk>> {
        while self.index < self.lines.len() {
            let raw = self.lines[self.index];
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                self.index += 1;
            } else if let Some(path) = trimmed.strip_prefix(ADD_FILE) {
                self.ensure_update_not_pending()?;
                self.hunks.push(Hunk {
                    kind: HunkKind::Add,
                    path: path.trim().to_string(),
                    move_path: None,
                    contents: String::new(),
                    chunks: Vec::new(),
                });
                self.index += 1;
                self.parse_add_body()?;
            } else if let Some(path) = trimmed.strip_prefix(DELETE_FILE) {
                self.ensure_update_not_pending()?;
                self.hunks.push(Hunk {
                    kind: HunkKind::Delete,
                    path: path.trim().to_string(),
                    move_path: None,
                    contents: String::new(),
                    chunks: Vec::new(),
                });
                self.index += 1;
            } else if let Some(path) = trimmed.strip_prefix(UPDATE_FILE) {
                self.ensure_update_not_pending()?;
                let mut hunk = Hunk {
                    kind: HunkKind::Update,
                    path: path.trim().to_string(),
                    move_path: None,
                    contents: String::new(),
                    chunks: Vec::new(),
                };
                self.index += 1;
                self.parse_update_body(&mut hunk)?;
                if hunk.move_path.is_none() && hunk.chunks.is_empty() {
                    return Err(invalid_hunk(
                        self.number() - 1,
                        format!("Update file hunk for path '{}' is empty", hunk.path),
                    ));
                }
                self.hunks.push(hunk);
            } else {
                return Err(invalid_hunk(
                    self.number(),
                    format!("'{}' is not a valid hunk header", trimmed),
                ));
            }
        }
        Ok(self.hunks)
    }

    fn ensure_update_not_pending(&self) -> Result<()> {
        if let Some(last) = self.hunks.last()
            && last.kind == HunkKind::Update
            && last.move_path.is_none()
            && last.chunks.is_empty()
        {
            return Err(invalid_hunk(
                self.number(),
                format!("Update file hunk for path '{}' is empty", last.path),
            ));
        }
        Ok(())
    }

    fn parse_add_body(&mut self) -> Result<()> {
        loop {
            let Some(raw) = self.lines.get(self.index).copied() else {
                if self.hunks.last().is_some_and(|h| h.contents.is_empty()) {
                    let path = &self.hunks.last().unwrap().path;
                    return Err(invalid_hunk(
                        self.number(),
                        format!("Add file hunk for path '{path}' requires at least one line"),
                    ));
                }
                return Ok(());
            };
            let trimmed = raw.trim();
            if is_hunk_header(trimmed) {
                let number = self.number();
                let hunk = self.hunks.last().unwrap();
                if hunk.contents.is_empty() {
                    return Err(invalid_hunk(
                        number,
                        format!(
                            "Add file hunk for path '{}' requires at least one line",
                            hunk.path
                        ),
                    ));
                }
                return Ok(());
            }
            let Some(stripped) = raw.strip_prefix('+') else {
                return Err(invalid_hunk(
                    self.number(),
                    format!("'{}' is not a valid hunk header", trimmed),
                ));
            };
            let hunk = self.hunks.last_mut().unwrap();
            hunk.contents.push_str(stripped);
            hunk.contents.push('\n');
            self.index += 1;
        }
    }

    fn parse_update_body(&mut self, hunk: &mut Hunk) -> Result<()> {
        loop {
            let Some(raw) = self.lines.get(self.index).copied() else {
                return Ok(());
            };
            let trimmed = raw.trim();
            if is_hunk_header(trimmed) {
                return Ok(());
            }
            let content = raw.trim_end_matches('\r');
            let trimmed_end = content.trim_end_matches([' ', '\t']);

            if hunk.chunks.last().is_some_and(|c| c.end_of_file) {
                if trimmed_end.is_empty() {
                    self.index += 1;
                    continue;
                }
                if trimmed_end != "@@" && !trimmed_end.starts_with(CHANGE_CONTEXT) {
                    return Err(invalid_hunk(
                        self.number(),
                        format!(
                            "Expected update hunk to start with a @@ context marker, got: '{content}'"
                        ),
                    ));
                }
            }

            if hunk.chunks.is_empty()
                && hunk.move_path.is_none()
                && trimmed_end.starts_with(MOVE_TO)
            {
                hunk.move_path = Some(
                    trimmed_end
                        .strip_prefix(MOVE_TO)
                        .unwrap()
                        .trim()
                        .to_string(),
                );
                self.index += 1;
                continue;
            }

            if trimmed_end == "@@" || trimmed_end.starts_with(CHANGE_CONTEXT) {
                if hunk.chunks.last().is_some_and(Chunk::is_empty) {
                    return Err(invalid_hunk(
                        self.number(),
                        format!("Unexpected line found in update hunk: '{content}'"),
                    ));
                }
                let context = trimmed_end
                    .strip_prefix(CHANGE_CONTEXT)
                    .map(|c| c.to_string());
                hunk.chunks.push(Chunk {
                    context,
                    ..Chunk::default()
                });
                self.index += 1;
                continue;
            }

            if trimmed_end == END_OF_FILE {
                let Some(last) = hunk.chunks.last_mut() else {
                    return Err(invalid_hunk(
                        self.number(),
                        "Update hunk does not contain any lines",
                    ));
                };
                if last.is_empty() {
                    return Err(invalid_hunk(
                        self.number(),
                        "Update hunk does not contain any lines",
                    ));
                }
                last.end_of_file = true;
                self.index += 1;
                continue;
            }

            if hunk.chunks.is_empty() {
                hunk.chunks.push(Chunk::default());
            }
            let last = hunk.chunks.last_mut().unwrap();
            if content.is_empty() {
                last.push_context("");
            } else if let Some(rest) = content.strip_prefix(' ') {
                last.push_context(rest);
            } else if let Some(rest) = content.strip_prefix('+') {
                last.new_lines.push(rest.to_string());
            } else if let Some(rest) = content.strip_prefix('-') {
                last.old_lines.push(rest.to_string());
            } else {
                return Err(invalid_hunk(
                    self.number(),
                    format!("Unexpected line found in update hunk: '{content}'"),
                ));
            }
            self.index += 1;
        }
    }
}

fn is_hunk_header(trimmed: &str) -> bool {
    trimmed.starts_with(ADD_FILE)
        || trimmed.starts_with(DELETE_FILE)
        || trimmed.starts_with(UPDATE_FILE)
}

/// Apply parsed hunks against `root`. Every path is resolved through
/// [`crate::paths`], so neither the patch body nor a move target can escape
/// the workspace.
pub fn apply(root: &Path, hunks: &[Hunk]) -> Result<ApplyResult> {
    if hunks.is_empty() {
        return Err(ZfError::Tool("No files were modified.".into()));
    }
    let mut result = ApplyResult::default();
    for hunk in hunks {
        match hunk.kind {
            HunkKind::Add => {
                let target = paths::resolve_for_write(root, &hunk.path)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(ZfError::Io)?;
                }
                fs::write(&target, hunk.contents.as_bytes()).map_err(ZfError::Io)?;
                result.added.push(hunk.path.clone());
            }
            HunkKind::Delete => {
                let target = paths::resolve_in_root(root, &hunk.path)?;
                if target.is_dir() {
                    return Err(ZfError::Tool(format!(
                        "Failed to delete file {}: path is a directory",
                        hunk.path
                    )));
                }
                fs::remove_file(&target).map_err(ZfError::Io)?;
                result.deleted.push(hunk.path.clone());
            }
            HunkKind::Update => {
                let target = paths::resolve_in_root(root, &hunk.path)?;
                let original = fs::read_to_string(&target).map_err(ZfError::Io)?;
                let updated = derive_new_contents(&hunk.path, &original, &hunk.chunks)?;
                if let Some(move_to) = &hunk.move_path {
                    let destination = paths::resolve_for_write(root, move_to)?;
                    if let Some(parent) = destination.parent() {
                        fs::create_dir_all(parent).map_err(ZfError::Io)?;
                    }
                    fs::write(&destination, updated.as_bytes()).map_err(ZfError::Io)?;
                    fs::remove_file(&target).map_err(ZfError::Io)?;
                    // The reference summary reports the source path.
                    result.modified.push(hunk.path.clone());
                } else {
                    fs::write(&target, updated.as_bytes()).map_err(ZfError::Io)?;
                    result.modified.push(hunk.path.clone());
                }
            }
        }
    }
    Ok(result)
}

/// Apply the chunks to `contents`, normalizing line endings to LF and always
/// ending with a newline.
fn derive_new_contents(path: &str, contents: &str, chunks: &[Chunk]) -> Result<String> {
    let mut original: Vec<String> = contents.split('\n').map(str::to_string).collect();
    if original.last().is_some_and(|l| l.is_empty()) {
        original.pop();
    }
    let replacements = compute_replacements(&original, path, chunks)?;
    let mut lines = original;
    for &(start, old_len, ref new_lines) in replacements.iter().rev() {
        lines.splice(start..start + old_len, new_lines.iter().cloned());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    Ok(out)
}

type Replacement = (usize, usize, Vec<String>);

fn compute_replacements(
    original: &[String],
    path: &str,
    chunks: &[Chunk],
) -> Result<Vec<Replacement>> {
    let mut replacements: Vec<Replacement> = Vec::new();
    let mut index = 0usize;

    for chunk in chunks {
        if let Some(context) = &chunk.context {
            match seek_sequence(original, std::slice::from_ref(context), index, false) {
                Some(found) => index = found + 1,
                None => {
                    return Err(ZfError::Tool(format!(
                        "Failed to find context '{context}' in {path}"
                    )));
                }
            }
        }

        if chunk.old_lines.is_empty() {
            // An insert-only chunk appends after the final line.
            replacements.push((original.len(), 0, chunk.new_lines.clone()));
            continue;
        }

        let mut pattern = chunk.old_lines.clone();
        let mut new_lines = chunk.new_lines.clone();
        let mut found = seek_sequence(original, &pattern, index, chunk.end_of_file);
        if found.is_none() && pattern.last().is_some_and(|l| l.is_empty()) {
            pattern.pop();
            if new_lines.last().is_some_and(|l| l.is_empty()) {
                new_lines.pop();
            }
            found = seek_sequence(original, &pattern, index, chunk.end_of_file);
        }
        let Some(start) = found else {
            return Err(ZfError::Tool(format!(
                "Failed to find expected lines in {path}:\n{}",
                chunk.old_lines.join("\n")
            )));
        };
        replacements.push((start, pattern.len(), new_lines));
        index = start + pattern.len();
    }

    replacements.sort_by_key(|r| r.0);
    Ok(replacements)
}

/// Find `pattern` in `lines` at or after `start`, trying progressively looser
/// matches: exact, trailing-whitespace, surrounding-whitespace, and finally
/// Unicode-punctuation-normalized, so a patch authored against an ASCII
/// rendering still applies to typographic source.
fn seek_sequence(lines: &[String], pattern: &[String], start: usize, eof: bool) -> Option<usize> {
    if pattern.is_empty() {
        return Some(start);
    }
    if pattern.len() > lines.len() {
        return None;
    }
    let search_start = if eof {
        lines.len() - pattern.len()
    } else {
        start
    };
    let last = lines.len() - pattern.len();
    let matchers: [fn(&str, &str) -> bool; 4] = [
        |a, b| a == b,
        |a, b| a.trim_end() == b.trim_end(),
        |a, b| a.trim() == b.trim(),
        |a, b| normalize_punctuation(a) == normalize_punctuation(b),
    ];
    for matches in matchers {
        for index in search_start..=last {
            let window = &lines[index..index + pattern.len()];
            if window
                .iter()
                .zip(pattern)
                .all(|(have, want)| matches(have, want))
            {
                return Some(index);
            }
        }
    }
    None
}

/// Map typographic dashes, quotes and spaces to ASCII, mirroring git's
/// tolerance.
fn normalize_punctuation(line: &str) -> String {
    line.trim()
        .chars()
        .map(|ch| match ch {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

/// A workspace tool that applies one `*** Begin Patch` document.
pub struct ApplyPatchTool {
    root: PathBuf,
}

impl ApplyPatchTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: paths::canonical_root(root)?,
        })
    }
}

#[async_trait]
impl Tool for ApplyPatchTool {
    fn name(&self) -> &str {
        "apply_patch"
    }

    fn description(&self) -> &str {
        "Apply a `*** Begin Patch` document (Add/Update/Delete/Move) to files under the workspace root."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patch": {
                    "type": "string",
                    "description": "The patch text, bounded by `*** Begin Patch` and `*** End Patch`"
                }
            },
            "required": ["patch"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let patch = args
            .get("patch")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `patch`".into()))?;
        let hunks = parse(patch)?;
        let result = apply(&self.root, &hunks)?;
        Ok(result.summary())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(dir: &tempfile::TempDir) -> PathBuf {
        paths::canonical_root(dir.path()).unwrap()
    }

    fn apply_str(dir: &tempfile::TempDir, patch: &str) -> Result<ApplyResult> {
        let hunks = parse(patch)?;
        apply(&root(dir), &hunks)
    }

    #[test]
    fn parses_add_update_delete_and_move() {
        let patch = "\
*** Begin Patch
*** Add File: new.txt
+hello
+world
*** Update File: old.txt
*** Move to: moved.txt
@@
 keep
-before
+after
*** Delete File: gone.txt
*** End Patch
";
        let hunks = parse(patch).unwrap();
        assert_eq!(hunks.len(), 3);
        assert_eq!(hunks[0].kind, HunkKind::Add);
        assert_eq!(hunks[0].contents, "hello\nworld\n");
        assert_eq!(hunks[1].kind, HunkKind::Update);
        assert_eq!(hunks[1].move_path.as_deref(), Some("moved.txt"));
        assert_eq!(hunks[1].chunks[0].context, None);
        assert_eq!(hunks[1].chunks[0].old_lines, vec!["keep", "before"]);
        assert_eq!(hunks[1].chunks[0].new_lines, vec!["keep", "after"]);
        assert_eq!(hunks[2].kind, HunkKind::Delete);
    }

    #[test]
    fn parses_heredoc_wrapper() {
        let patch = "<<'EOF'\n*** Begin Patch\n*** Add File: a.txt\n+x\n*** End Patch\nEOF";
        let hunks = parse(patch).unwrap();
        assert_eq!(hunks.len(), 1);
    }

    #[test]
    fn rejects_missing_begin_marker() {
        let err = parse("*** Add File: a.txt\n+x\n*** End Patch").unwrap_err();
        assert!(err.to_string().contains("first line"), "{err}");
    }

    #[test]
    fn rejects_empty_update_hunk() {
        let err = parse("*** Begin Patch\n*** Update File: a.txt\n*** End Patch").unwrap_err();
        assert!(err.to_string().contains("is empty"), "{err}");
    }

    #[test]
    fn applies_add_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gone.txt"), "old\n").unwrap();
        let result = apply_str(
            &dir,
            "*** Begin Patch\n*** Add File: made.txt\n+created\n*** Delete File: gone.txt\n*** End Patch",
        )
        .unwrap();
        assert_eq!(result.added, vec!["made.txt"]);
        assert_eq!(result.deleted, vec!["gone.txt"]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("made.txt")).unwrap(),
            "created\n"
        );
        assert!(!dir.path().join("gone.txt").exists());
    }

    #[test]
    fn applies_context_update() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let result = apply_str(
            &dir,
            "*** Begin Patch\n*** Update File: a.txt\n@@\n one\n-two\n+TWO\n three\n*** End Patch",
        )
        .unwrap();
        assert_eq!(result.modified, vec!["a.txt"]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\nTWO\nthree\n"
        );
    }

    #[test]
    fn applies_move() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("src.txt"), "keep\nold\n").unwrap();
        let result = apply_str(
            &dir,
            "*** Begin Patch\n*** Update File: src.txt\n*** Move to: dst.txt\n@@\n keep\n-old\n+new\n*** End Patch",
        )
        .unwrap();
        assert_eq!(result.modified, vec!["src.txt"]);
        assert!(!dir.path().join("src.txt").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("dst.txt")).unwrap(),
            "keep\nnew\n"
        );
    }

    #[test]
    fn fuzzy_matches_trailing_whitespace() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "line   \nnext\n").unwrap();
        let result = apply_str(
            &dir,
            "*** Begin Patch\n*** Update File: a.txt\n@@\n-line\n+replaced\n*** End Patch",
        )
        .unwrap();
        assert_eq!(result.modified, vec!["a.txt"]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "replaced\nnext\n"
        );
    }

    #[test]
    fn rejects_missing_context_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "present\n").unwrap();
        let err = apply_str(
            &dir,
            "*** Begin Patch\n*** Update File: a.txt\n@@\n-absent\n+replaced\n*** End Patch",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("Failed to find expected lines"),
            "{err}"
        );
    }

    #[test]
    fn rejects_patch_that_escapes_root() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let hunks = parse(&format!(
            "*** Begin Patch\n*** Add File: {}/evil.txt\n+x\n*** End Patch",
            outside.path().display()
        ))
        .unwrap();
        let err = apply(&root(&dir), &hunks).unwrap_err();
        assert!(err.to_string().contains("escapes workspace"), "{err}");
        assert!(!outside.path().join("evil.txt").exists());
    }

    #[test]
    fn rejects_move_that_escapes_root() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("src.txt"), "x\n").unwrap();
        let hunks = parse(&format!(
            "*** Begin Patch\n*** Update File: src.txt\n*** Move to: {}/moved.txt\n@@\n-x\n+y\n*** End Patch",
            outside.path().display()
        ))
        .unwrap();
        let err = apply(&root(&dir), &hunks).unwrap_err();
        assert!(err.to_string().contains("escapes workspace"), "{err}");
        assert!(dir.path().join("src.txt").exists());
    }

    #[tokio::test]
    async fn tool_applies_patch_and_reports_summary() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ApplyPatchTool::new(dir.path()).unwrap();
        let out = tool
            .call(json!({
                "patch": "*** Begin Patch\n*** Add File: hi.txt\n+hi\n*** End Patch"
            }))
            .await
            .unwrap();
        assert!(out.contains("A hi.txt"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("hi.txt")).unwrap(),
            "hi\n"
        );
        assert!(!tool.is_read_only());
    }
}
