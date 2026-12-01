//! Port of zenforge's `diff` package: structured unified diffs and a
//! per-turn change tracker.
//!
//! [`unified`] renders the classic git/patch three-line-context diff from
//! old text to new text using Myers' shortest-edit-script algorithm, with a
//! line budget that falls back to common prefix/suffix trimming so diffing
//! a huge generated file never goes quadratic. [`TurnDiff`] accumulates the
//! per-file changes a single turn made and renders them for review.

use std::collections::BTreeMap;

/// Combined old+new line count above which the precise Myers pass is
/// replaced by the coarse prefix/suffix fallback.
pub const MAX_DIFF_LINES: usize = 4000;

/// Unchanged lines rendered around each change group.
pub const CONTEXT_LINES: usize = 3;

/// Cap on the Myers edit distance; beyond it a diff uses the coarse
/// prefix/suffix fallback so trace memory stays bounded.
const MAX_MYERS_EDIT_DISTANCE: usize = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Equal,
    Delete,
    Insert,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Op {
    kind: OpKind,
    line: String,
}

/// Render the unified diff from `old` to `new` under the given labels.
/// Returns an empty string when the texts are equal.
pub fn unified(old: &str, new: &str, old_label: &str, new_label: &str) -> String {
    let old_lines = split_lines(old);
    let new_lines = split_lines(new);
    let ops = diff_lines(&old_lines, &new_lines);
    if !ops.iter().any(|op| op.kind != OpKind::Equal) {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(&format!("--- {}\n", label_or(old_label, "old")));
    out.push_str(&format!("+++ {}\n", label_or(new_label, "new")));
    for hunk in hunks(&ops, CONTEXT_LINES) {
        out.push_str(&hunk);
    }
    out
}

fn label_or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

/// Split on newline boundaries; a trailing newline does not produce a
/// final empty line, matching how diff tools treat complete files.
fn split_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    trimmed.split('\n').map(str::to_string).collect()
}

fn diff_lines(a: &[String], b: &[String]) -> Vec<Op> {
    if a.len() + b.len() > MAX_DIFF_LINES {
        coarse_diff(a, b)
    } else {
        myers_diff(a, b)
    }
}

/// Trim the common prefix and suffix and render everything between as one
/// delete+insert group.
fn coarse_diff(a: &[String], b: &[String]) -> Vec<Op> {
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut ops = Vec::with_capacity(a.len() + b.len());
    for line in &a[..prefix] {
        ops.push(Op {
            kind: OpKind::Equal,
            line: line.clone(),
        });
    }
    for line in &a[prefix..a.len() - suffix] {
        ops.push(Op {
            kind: OpKind::Delete,
            line: line.clone(),
        });
    }
    for line in &b[prefix..b.len() - suffix] {
        ops.push(Op {
            kind: OpKind::Insert,
            line: line.clone(),
        });
    }
    for line in &a[a.len() - suffix..] {
        ops.push(Op {
            kind: OpKind::Equal,
            line: line.clone(),
        });
    }
    ops
}

/// Classic Myers O(ND) shortest edit script with per-round trace replay.
fn myers_diff(a: &[String], b: &[String]) -> Vec<Op> {
    let n = a.len();
    let m = b.len();
    let max = n + m;
    if max == 0 {
        return Vec::new();
    }
    let offset = max as isize;
    let mut v = vec![0isize; 2 * max + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let limit = max.min(MAX_MYERS_EDIT_DISTANCE);
    let mut found: Option<usize> = None;

    for d in 0..=limit {
        let d = d as isize;
        // Snapshot diagonals k in [-d, d] before mutating them this round.
        let mut snapshot = vec![0isize; (2 * d + 1) as usize];
        let lo = (offset - d) as usize;
        snapshot.copy_from_slice(&v[lo..lo + (2 * d + 1) as usize]);
        trace.push(snapshot);

        let mut k = -d;
        while k <= d {
            let mut x = if k == -d
                || (k != d && v[(offset + k - 1) as usize] < v[(offset + k + 1) as usize])
            {
                v[(offset + k + 1) as usize]
            } else {
                v[(offset + k - 1) as usize] + 1
            };
            let mut y = x - k;
            while x < n as isize && y < m as isize && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(offset + k) as usize] = x;
            if x >= n as isize && y >= m as isize {
                found = Some(d as usize);
                break;
            }
            k += 2;
        }
        if found.is_some() {
            break;
        }
    }

    let Some(found) = found else {
        return coarse_diff(a, b);
    };

    let mut reversed: Vec<Op> = Vec::new();
    let (mut x, mut y) = (n as isize, m as isize);
    for d in (0..=found as isize).rev() {
        let window = &trace[d as usize];
        let k = x - y;
        let prev_k = if k == -d
            || (k != d && trace_value(window, d, k - 1) < trace_value(window, d, k + 1))
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = trace_value(window, d, prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            reversed.push(Op {
                kind: OpKind::Equal,
                line: a[x as usize].clone(),
            });
        }
        if d > 0 {
            if x == prev_x {
                y -= 1;
                reversed.push(Op {
                    kind: OpKind::Insert,
                    line: b[y as usize].clone(),
                });
            } else {
                x -= 1;
                reversed.push(Op {
                    kind: OpKind::Delete,
                    line: a[x as usize].clone(),
                });
            }
        }
    }
    reversed.reverse();
    reversed
}

/// Read diagonal `k` from the round-`d` window snapshot; values outside
/// the window were never written by the forward pass and read as zero.
fn trace_value(window: &[isize], d: isize, k: isize) -> isize {
    let idx = k + d;
    if idx < 0 || idx as usize >= window.len() {
        return 0;
    }
    window[idx as usize]
}

/// Group ops into unified-diff hunks with the requested context.
fn hunks(ops: &[Op], context: usize) -> Vec<String> {
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| op.kind != OpKind::Equal)
        .map(|(i, _)| i)
        .collect();
    if changes.is_empty() {
        return Vec::new();
    }

    // Group changes separated by more than 2*context equal lines.
    let mut groups: Vec<(usize, usize)> = vec![(changes[0], changes[0])];
    for &idx in &changes[1..] {
        let last = groups.last_mut().unwrap();
        let gap = idx - last.1 - 1;
        if gap > 2 * context {
            groups.push((idx, idx));
        } else {
            last.1 = idx;
        }
    }

    let mut out = Vec::new();
    for (first, last) in groups {
        let start = first.saturating_sub(context);
        let end = (last + context).min(ops.len() - 1);
        let mut old_start = 1usize;
        let mut new_start = 1usize;
        for op in &ops[..start] {
            match op.kind {
                OpKind::Equal => {
                    old_start += 1;
                    new_start += 1;
                }
                OpKind::Delete => old_start += 1,
                OpKind::Insert => new_start += 1,
            }
        }
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut body = String::new();
        for op in &ops[start..=end] {
            match op.kind {
                OpKind::Equal => {
                    body.push(' ');
                    body.push_str(&op.line);
                    body.push('\n');
                    old_count += 1;
                    new_count += 1;
                }
                OpKind::Delete => {
                    body.push('-');
                    body.push_str(&op.line);
                    body.push('\n');
                    old_count += 1;
                }
                OpKind::Insert => {
                    body.push('+');
                    body.push_str(&op.line);
                    body.push('\n');
                    new_count += 1;
                }
            }
        }
        // An empty side starts at line 0, matching `@@ -0,0 +1,N @@`.
        if old_count == 0 {
            old_start = 0;
        }
        if new_count == 0 {
            new_start = 0;
        }
        out.push(format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n{body}"
        ));
    }
    out
}

/// One file's before/after snapshot within a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    Created { new: String },
    Deleted { old: String },
    Modified { old: String, new: String },
}

impl FileChange {
    fn unified(&self, path: &str) -> String {
        match self {
            FileChange::Created { new } => unified("", new, "/dev/null", &format!("b/{path}")),
            FileChange::Deleted { old } => unified(old, "", &format!("a/{path}"), "/dev/null"),
            FileChange::Modified { old, new } => {
                unified(old, new, &format!("a/{path}"), &format!("b/{path}"))
            }
        }
    }
}

/// Accumulates the per-file changes a single turn made, mirroring Codex's
/// per-turn `TurnDiff` reporting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnDiff {
    changes: BTreeMap<String, FileChange>,
}

impl TurnDiff {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a created file. A subsequent creation of the same path keeps
    /// the earliest empty baseline.
    pub fn created(&mut self, path: impl Into<String>, new: impl Into<String>) {
        let new = new.into();
        let entry = self
            .changes
            .entry(path.into())
            .or_insert_with(|| FileChange::Created { new: String::new() });
        *entry = FileChange::Created { new };
    }

    /// Record a deleted file.
    pub fn deleted(&mut self, path: impl Into<String>, old: impl Into<String>) {
        self.changes
            .insert(path.into(), FileChange::Deleted { old: old.into() });
    }

    /// Record a modified file. The first `old` snapshot wins so the turn
    /// diff shows the whole-turn change, not the last step.
    pub fn modified(
        &mut self,
        path: impl Into<String>,
        old: impl Into<String>,
        new: impl Into<String>,
    ) {
        let path = path.into();
        let old = old.into();
        let new = new.into();
        match self.changes.get_mut(&path) {
            Some(FileChange::Modified { new: current, .. }) => *current = new,
            Some(other) => *other = FileChange::Modified { old, new },
            None => {
                self.changes.insert(path, FileChange::Modified { old, new });
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn files(&self) -> Vec<String> {
        self.changes.keys().cloned().collect()
    }

    pub fn get(&self, path: &str) -> Option<&FileChange> {
        self.changes.get(path)
    }

    /// Render all changes as one concatenated unified diff; `m` files carry
    /// `a/` and `b/` prefixes.
    pub fn render(&self) -> String {
        self.changes
            .iter()
            .map(|(path, change)| change.unified(path))
            .collect::<Vec<_>>()
            .join("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_texts_render_nothing() {
        assert!(unified("a\nb\n", "a\nb\n", "x", "y").is_empty());
    }

    #[test]
    fn renders_header_and_single_hunk() {
        let diff = unified("one\ntwo\nthree\n", "one\nTWO\nthree\n", "a/f", "b/f");
        assert!(diff.starts_with("--- a/f\n+++ b/f\n"), "{diff}");
        assert!(diff.contains("@@ -1,3 +1,3 @@"), "{diff}");
        assert!(diff.contains("-two\n+TWO\n"), "{diff}");
    }

    #[test]
    fn creation_uses_zero_start_side() {
        let diff = unified("", "hello\n", "/dev/null", "b/new");
        assert!(diff.contains("@@ -0,0 +1,1 @@"), "{diff}");
        assert!(diff.contains("+hello"), "{diff}");
    }

    #[test]
    fn multiple_change_groups_split_into_hunks() {
        let old = (0..20)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let mut new = old.clone();
        new = new
            .replace("line1\n", "LINE1\n")
            .replace("line18\n", "LINE18\n");
        let diff = unified(&old, &new, "a", "b");
        assert_eq!(diff.matches("@@ ").count(), 2, "{diff}");
    }

    #[test]
    fn coarse_fallback_handles_huge_inputs() {
        let old = (0..3000)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let new = (0..3000)
            .map(|i| (i + 1).to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let diff = unified(&old, &new, "a", "b");
        assert!(!diff.is_empty());
        assert!(diff.contains("@@ "), "{diff}");
    }

    #[test]
    fn consecutive_edits_match_diff_contract() {
        // Deleting then inserting at the same spot renders as -/+ lines.
        let diff = unified("a\nb\nc\n", "a\nc\n", "old", "new");
        assert!(diff.contains("-b\n"), "{diff}");
        assert!(!diff.contains("+b"), "{diff}");
    }

    #[test]
    fn turn_diff_tracks_create_modify_delete() {
        let mut turn = TurnDiff::new();
        turn.created("new.txt", "hi\n");
        turn.modified("edit.txt", "before\n", "after\n");
        turn.modified("edit.txt", "before\n", "after2\n");
        turn.deleted("old.txt", "bye\n");

        assert_eq!(turn.files(), vec!["edit.txt", "new.txt", "old.txt"]);
        match turn.get("edit.txt").unwrap() {
            FileChange::Modified { old, new } => {
                assert_eq!(old, "before\n");
                assert_eq!(new, "after2\n");
            }
            other => panic!("unexpected change {other:?}"),
        }

        let rendered = turn.render();
        assert!(rendered.contains("+++ b/new.txt"), "{rendered}");
        assert!(rendered.contains("--- a/old.txt"), "{rendered}");
        assert!(rendered.contains("+after2"), "{rendered}");
    }
}
