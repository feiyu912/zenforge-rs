use std::path::{Path, PathBuf};
use std::process::Command;

use zf_core::{Result, ZfError};

/// Runs one git command in `dir` and returns its stdout on success.
fn run_git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|error| ZfError::Tool(format!("git {} failed to spawn: {error}", args[0])))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ZfError::Tool(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A leased `git worktree` directory handed to one write-capable team member.
///
/// Parallel coding agents each get their own branch checked out in its own
/// directory, so their uncommitted edits can never land on the same working
/// tree. [`Self::cleanup`] removes the directory and deletes the branch; it
/// is idempotent so a leaked lease (e.g. after a panic) can be reaped safely.
#[derive(Debug, Clone)]
pub struct WorktreeLease {
    repo_root: PathBuf,
    branch: String,
    dir: PathBuf,
    active: bool,
}

impl WorktreeLease {
    /// Creates `dir` as a worktree on a new `branch` rooted at `HEAD`.
    ///
    /// The branch is created with `-b`, so it must not already exist. The
    /// parent of `dir` must exist (`git worktree add` creates the leaf).
    pub fn create(repo_root: &Path, branch_name: &str, dir: &Path) -> Result<Self> {
        let dir_str = dir
            .to_str()
            .ok_or_else(|| ZfError::Tool("worktree path is not valid UTF-8".to_string()))?;
        run_git(
            repo_root,
            &["worktree", "add", "-b", branch_name, dir_str, "HEAD"],
        )?;
        Ok(Self {
            repo_root: repo_root.to_path_buf(),
            branch: branch_name.to_string(),
            dir: dir.to_path_buf(),
            active: true,
        })
    }

    /// The directory checked out on [`Self::branch`].
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// The branch created for this lease.
    pub fn branch(&self) -> &str {
        &self.branch
    }

    /// The repository this lease was created from.
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// `git diff --stat HEAD` inside the worktree: staged and unstaged edits
    /// to tracked files against the base commit. Untracked files are not
    /// included.
    pub fn diff_stat(&self) -> Result<String> {
        Ok(run_git(&self.dir, &["diff", "--stat", "HEAD"])?
            .trim_end_matches('\n')
            .to_string())
    }

    /// Removes the worktree directory and force-deletes its branch.
    ///
    /// Safe to call more than once: an already-reaped lease is a no-op, and a
    /// worktree or branch a previous partial cleanup already removed is
    /// treated as success rather than an error.
    pub fn cleanup(mut self) -> Result<()> {
        self.reap()?;
        self.active = false;
        Ok(())
    }

    fn reap(&self) -> Result<()> {
        if let Some(dir_str) = self.dir.to_str() {
            // `--force` drops the checkout even with uncommitted edits; it may
            // already be gone, which is fine.
            let worktree = Command::new("git")
                .args(["worktree", "remove", "--force", dir_str])
                .current_dir(&self.repo_root)
                .output()
                .map_err(|error| {
                    ZfError::Tool(format!("git worktree remove failed to spawn: {error}"))
                })?;
            // Prune stale metadata too, in case the directory was deleted out
            // from under git by a crashed previous run.
            let _ = Command::new("git")
                .args(["worktree", "prune"])
                .current_dir(&self.repo_root)
                .output();
            if !worktree.status.success() {
                let stderr = String::from_utf8_lossy(&worktree.stderr);
                if !stderr.contains("not a working tree")
                    && !stderr.contains("No such file or directory")
                {
                    return Err(ZfError::Tool(format!(
                        "git worktree remove failed: {}",
                        stderr.trim()
                    )));
                }
            }
        }
        // `git branch -D` succeeds when the branch is gone already ("error:
        // branch ... not found" would be an error), so only ignore missing.
        let branch = Command::new("git")
            .args(["branch", "-D", &self.branch])
            .current_dir(&self.repo_root)
            .output()
            .map_err(|error| ZfError::Tool(format!("git branch -D failed to spawn: {error}")))?;
        if !branch.status.success() {
            let stderr = String::from_utf8_lossy(&branch.stderr);
            if !stderr.contains("not found") {
                return Err(ZfError::Tool(format!(
                    "git branch -D failed: {}",
                    stderr.trim()
                )));
            }
        }
        Ok(())
    }
}

impl Drop for WorktreeLease {
    fn drop(&mut self) {
        if self.active {
            // Best effort: a lease dropped without cleanup() must not leave a
            // worktree or branch behind. Errors are swallowed because Drop
            // cannot report them; callers that need to observe failures call
            // cleanup() explicitly.
            let _ = self.reap();
        }
    }
}

/// Resolves the git repository root containing `dir` (`git rev-parse
/// --show-toplevel`), or `None` when `dir` is not inside a work tree.
pub fn detect_repo_root(dir: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if root.is_empty() {
        return None;
    }
    Some(PathBuf::from(root))
}

/// A short, filesystem- and branch-safe token for naming a fresh worktree
/// branch or directory.
pub fn short_id() -> String {
    let raw = zf_core::RunId::new().0;
    let tail = raw.rsplit('-').next().unwrap_or(&raw);
    tail.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect()
}

/// Creates and tracks [`WorktreeLease`]s for one repository.
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    repo_root: PathBuf,
    base_dir: PathBuf,
}

impl WorktreeManager {
    /// Creates a manager rooted at `repo_root` that puts worktrees under
    /// `base_dir`.
    pub fn new(repo_root: impl Into<PathBuf>, base_dir: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
            base_dir: base_dir.into(),
        }
    }

    /// Leases a worktree for `branch_name` at `<base_dir>/<branch_name>`.
    ///
    /// # Errors
    ///
    /// Returns [`ZfError::Tool`] if the directory cannot be created or git
    /// refuses the worktree (for example because the branch exists already).
    pub fn lease(&self, branch_name: &str) -> Result<WorktreeLease> {
        std::fs::create_dir_all(&self.base_dir)?;
        let dir = self.base_dir.join(branch_name);
        WorktreeLease::create(&self.repo_root, branch_name, &dir)
    }

    /// The directory worktrees are created under.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Leases a fresh worktree on a unique `zf-team-<short>` branch.
    ///
    /// Used when a team task asks for isolated writes: the caller gets a
    /// private checkout and never has to invent a collision-free branch name.
    pub fn lease_team(&self) -> Result<WorktreeLease> {
        let branch = format!("zf-team-{}", short_id());
        self.lease(&branch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git spawn");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Initializes a throwaway repository with one committed file and a
    /// deterministic identity so tests never depend on the host git config.
    fn temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["config", "user.email", "team@example.test"]);
        git(dir.path(), &["config", "user.name", "Team Test"]);
        std::fs::write(dir.path().join("README.md"), "base\n").unwrap();
        git(dir.path(), &["add", "README.md"]);
        git(dir.path(), &["commit", "-q", "-m", "initial"]);
        dir
    }

    #[test]
    fn two_parallel_worktrees_edit_without_conflict_and_clean_up() {
        let repo = temp_repo();
        let worktrees = repo.path().join("worktrees");
        // Keep the throwaway worktree directory out of `git status` so the
        // "main tree is clean" assertion below observes only tracked edits.
        std::fs::write(repo.path().join(".git/info/exclude"), "worktrees/\n").unwrap();
        let manager = WorktreeManager::new(repo.path(), &worktrees);

        let coder = manager.lease("team/coder").unwrap();
        let tester = manager.lease("team/tester").unwrap();
        assert_ne!(coder.path(), tester.path());
        assert!(coder.path().join("README.md").exists());

        // Each agent writes the same filename in its own checkout: no clobber.
        std::fs::write(coder.path().join("README.md"), "coder edit\n").unwrap();
        std::fs::write(tester.path().join("README.md"), "tester edit\n").unwrap();
        std::fs::write(tester.path().join("tests.txt"), "one\ntwo\n").unwrap();

        // Neither checkout sees the other's edits, and the main tree is clean.
        assert_eq!(
            std::fs::read_to_string(coder.path().join("README.md")).unwrap(),
            "coder edit\n"
        );
        assert_eq!(
            std::fs::read_to_string(tester.path().join("README.md")).unwrap(),
            "tester edit\n"
        );
        assert!(!coder.path().join("tests.txt").exists());
        assert_eq!(git(repo.path(), &["status", "--porcelain"]), "");

        let coder_stat = coder.diff_stat().unwrap();
        assert!(coder_stat.contains("README.md"), "stat was: {coder_stat}");
        assert!(coder_stat.contains("1 insertion"), "stat was: {coder_stat}");

        // `diff --stat HEAD` reports committed vs worktree; untracked files
        // are not part of it, so tester's tracked edit shows and tests.txt
        // does not.
        let tester_stat = tester.diff_stat().unwrap();
        assert!(tester_stat.contains("README.md"), "stat was: {tester_stat}");
        assert!(
            !tester_stat.contains("tests.txt"),
            "stat was: {tester_stat}"
        );

        let coder_path = coder.path().to_path_buf();
        let tester_path = tester.path().to_path_buf();
        coder.cleanup().unwrap();
        tester.cleanup().unwrap();

        assert!(!coder_path.exists(), "cleanup must remove the worktree dir");
        assert!(
            !tester_path.exists(),
            "cleanup must remove the worktree dir"
        );
        let branches = git(repo.path(), &["branch", "--list"]);
        assert!(!branches.contains("team/coder"), "branches: {branches}");
        assert!(!branches.contains("team/tester"), "branches: {branches}");
        let listed = git(repo.path(), &["worktree", "list"]);
        assert!(
            !listed.contains("team/coder") && !listed.contains("team/tester"),
            "worktrees: {listed}"
        );
    }

    #[test]
    fn duplicate_branch_is_refused() {
        let repo = temp_repo();
        let worktrees = repo.path().join("worktrees");
        let manager = WorktreeManager::new(repo.path(), &worktrees);

        let first = manager.lease("team/one").unwrap();
        let error = manager.lease("team/one").unwrap_err();
        assert!(error.to_string().contains("git worktree add"), "{error}");

        first.cleanup().unwrap();
    }
}
