//! Library surface behind the `zenforge-rs` binary.
//!
//! The binary owns argument parsing and process wiring; this module holds the
//! actions that need more than a few lines and are worth testing without
//! spawning a process: custom-command discovery/expansion, workspace review,
//! memory read/search, and rewinding a run to a historical checkpoint.
//!
//! Every action binds to the real Wave 2D crates (`zf-commands`, `zf-review`,
//! `zf-memory`) and the SQLite checkpoint history (`zf-store`). The model those
//! actions drive is injected, so the binary can pass its provider-backed client
//! while tests pass a scripted one.

pub mod acp;
pub mod chat;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use zf_core::RunId;
use zf_memory::{Entry, FileStore, Scope, Store};
use zf_model::ModelClient;
use zf_review::{ModelReviewer, Request, Reviewer};
use zf_runtime::Runner;
use zf_store::SqliteStore;

/// Split a raw command line into [`join_args`] input; kept so the binary can
/// forward textual arguments without re-deriving them.
pub fn split_args(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

// ---- custom slash commands ------------------------------------------------

/// Lists the merged custom-command catalogs, one `describe` line per command.
///
/// The workspace catalog (`<workspace>/.zenforge/commands`) shadows the
/// per-user catalog (`<home>/.zenforge/commands`), so a checked-in command
/// wins over a personal one of the same name. Either directory missing is an
/// empty layer, not an error.
pub fn list_commands(workspace: &Path, home: Option<&Path>) -> anyhow::Result<String> {
    let catalog = load_catalog(workspace, home)?;
    Ok(catalog.list())
}

/// Expands the custom command `name` with `args` into its task text.
///
/// Inline shell is never run here: a checked-in command must not become an
/// execution primitive on its own, so `allow_bash` stays `false`. `@path`
/// includes resolve against `workspace`.
pub fn expand_command(
    workspace: &Path,
    home: Option<&Path>,
    name: &str,
    args: &str,
) -> anyhow::Result<String> {
    let catalog = load_catalog(workspace, home)?;
    let command = catalog
        .get(name)
        .with_context(|| format!("no custom command named `{name}`"))?;
    let options = zf_commands::ExpandOptions {
        allow_bash: false,
        workspace: workspace.to_path_buf(),
        ..zf_commands::ExpandOptions::default()
    };
    zf_commands::expand(command, args, &options)
        .with_context(|| format!("expand custom command `{name}`"))
}

fn load_catalog(workspace: &Path, home: Option<&Path>) -> anyhow::Result<zf_commands::Catalog> {
    let workspace_dir = workspace.join(".zenforge/commands");
    let user_dir = home
        .map(|home| home.join(".zenforge/commands"))
        .unwrap_or_default();
    zf_commands::load_layers(&workspace_dir, &user_dir).context("load custom slash commands")
}

// ---- workspace review -----------------------------------------------------

/// Runs one structured review over the workspace's uncommitted changes.
///
/// The request carries the diff of tracked changes (`git diff HEAD`) plus any
/// new untracked paths, so the reviewer sees exactly what the run would have
/// changed. The reviewer is the port's [`ModelReviewer`], so the verdict is
/// strict JSON and a failed call is an error, never an implicit approval.
/// Returns the formatted findings and the overall decision.
pub async fn review_workspace(
    workspace: &Path,
    model: Arc<dyn ModelClient>,
    task: &str,
) -> anyhow::Result<WorkspaceReview> {
    let diff = git_output(workspace, &["diff", "HEAD"])?;
    let untracked = git_output(workspace, &["ls-files", "--others", "--exclude-standard"])?;
    let untracked_files: Vec<String> = untracked
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect();

    let mut files: Vec<String> = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/")
            && rest != "/dev/null"
            && !files.iter().any(|file| file == rest)
        {
            files.push(rest.to_string());
        }
    }
    files.extend(untracked_files);

    if diff.trim().is_empty() && files.is_empty() {
        return Ok(WorkspaceReview {
            decision: zf_review::Decision::Comment,
            report: "no workspace changes to review".to_string(),
        });
    }

    let request = Request {
        task: task.to_string(),
        files,
        diff,
        ..Request::default()
    };
    let reviewer = ModelReviewer::new(model);
    let verdict = reviewer
        .review(&request)
        .await
        .context("review the workspace changes")?;
    let report = zf_review::format_findings(&verdict, zf_review::DEFAULT_FINDINGS_BUDGET);
    Ok(WorkspaceReview {
        decision: verdict.decision,
        report,
    })
}

/// One workspace review's outcome.
pub struct WorkspaceReview {
    /// The reviewer's overall decision.
    pub decision: zf_review::Decision,
    /// The rendered findings (empty when there is nothing to report).
    pub report: String,
}

/// Runs `git` in `workspace` and returns stdout, failing on a non-zero exit.
fn git_output(workspace: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(workspace)
        .output()
        .with_context(|| format!("run `git {}`", args.join(" ")))?;
    if !output.status.success() {
        anyhow::bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---- memory ---------------------------------------------------------------

/// A memory store bound to `dir`.
pub fn memory_store(dir: impl Into<PathBuf>) -> FileStore {
    FileStore::new(dir)
}

/// Lists the memories visible to `project`, newest first.
pub async fn list_memories(
    store: &FileStore,
    scope: Scope,
    project: &str,
) -> anyhow::Result<Vec<Entry>> {
    store.list(scope, project).await.context("list memories")
}

/// Lists the memories whose text contains `query` (case-insensitively),
/// newest first.
pub async fn search_memories(
    store: &FileStore,
    scope: Scope,
    project: &str,
    query: &str,
) -> anyhow::Result<Vec<Entry>> {
    let needle = query.trim().to_lowercase();
    let mut matches: Vec<Entry> = store
        .list(scope, project)
        .await
        .context("list memories")?
        .into_iter()
        .filter(|entry| {
            needle.is_empty()
                || entry.text.to_lowercase().contains(&needle)
                || entry
                    .tags
                    .iter()
                    .any(|tag| tag.to_lowercase().contains(&needle))
        })
        .collect();
    matches.sort_by_key(|entry| std::cmp::Reverse(entry.created_at));
    Ok(matches)
}

// ---- time travel ----------------------------------------------------------

/// One historical checkpoint of a run, as listed by `checkpoints`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRow {
    /// The checkpoint's own sequence number.
    pub seq: u64,
    /// Every recorded state, comma-joined when a seq was saved more than once.
    pub state: String,
    /// How many messages the checkpoint carried.
    pub messages: usize,
}

/// Lists a run's SQLite `checkpoint_history`, one row per saved checkpoint in
/// save order.
pub async fn list_checkpoints(
    store: &SqliteStore,
    run_id: &str,
) -> anyhow::Result<Vec<CheckpointRow>> {
    let history = store
        .load_history(&RunId(run_id.to_string()))
        .await
        .with_context(|| format!("load checkpoints for run `{run_id}`"))?;
    let mut rows: Vec<CheckpointRow> = Vec::new();
    for checkpoint in history {
        let state = format!("{:?}", checkpoint.state).to_lowercase();
        match rows.last_mut() {
            Some(row) if row.seq == checkpoint.seq => {
                if !row.state.split(',').any(|part| part == state) {
                    row.state.push(',');
                    row.state.push_str(&state);
                }
                row.messages = checkpoint.messages.len();
            }
            _ => rows.push(CheckpointRow {
                seq: checkpoint.seq,
                state,
                messages: checkpoint.messages.len(),
            }),
        }
    }
    Ok(rows)
}

/// Rewinds `run_id` to the state recorded at `seq` and continues it as a new
/// run.
///
/// The history row at `seq` is restored into a fresh run's checkpoint, then
/// `runner` drives on from those messages under a brand-new [`RunId`], so the
/// branch is reproducible from the durable history alone and the source run's
/// events are untouched.
pub async fn rewind_run(
    runner: &Runner,
    store: &SqliteStore,
    run_id: &str,
    seq: u64,
) -> anyhow::Result<zf_runtime::RunOutcome> {
    let source = RunId(run_id.to_string());
    let checkpoint = store
        .load_at(&source, seq)
        .await
        .with_context(|| format!("load checkpoint {seq} of run `{run_id}`"))?
        .with_context(|| format!("run `{run_id}` has no checkpoint at seq {seq}"))?;

    let target = RunId::new();
    store
        .seed_restored(&target, seq, checkpoint.messages)
        .await
        .with_context(|| format!("seed rewound run from `{run_id}` seq {seq}"))?;

    runner
        .resume(&target)
        .await
        .with_context(|| format!("continue rewound run from `{run_id}` seq {seq}"))
}

/// Resolves the per-user config/home directory the way [`zf_config`] does, for
/// command catalog discovery.
pub fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Joins a command's trailing arguments into one space-separated string, the
/// form [`zf_commands::expand`] substitutes for `$ARGUMENTS`.
pub fn join_args(args: &[String]) -> String {
    args.join(" ")
}

#[cfg(test)]
mod tests;
