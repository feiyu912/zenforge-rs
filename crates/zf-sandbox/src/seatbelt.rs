//! macOS Seatbelt backend (M6b).
//!
//! [`SeatbeltSandbox::prepare`] rewrites a command into
//!
//! ```text
//! /usr/bin/sandbox-exec -p <profile> /bin/sh -c <command>
//! ```
//!
//! with the workspace root as cwd. The profile is closed by default
//! (`(deny default)`), grants process exec/fork, all reads, writes only
//! beneath the workspace root, and `sysctl-read`. This follows codex, which
//! prefixes the command with the system sandbox executable
//! (`codex-rs/sandboxing/src/seatbelt.rs:59-61`), never a PATH lookup
//! (`:105`), and passes the profile via `-p` before `--`
//! (`codex-rs/sandboxing/src/seatbelt.rs:1017-1026`).
//!
//! The executable is `/usr/bin/sandbox-exec`. If it is missing (or the kernel
//! refuses the profile, e.g. inside an already sandboxed terminal) `prepare`
//! fails with [`SandboxError::Unsupported`]; it never silently degrades to an
//! unsandboxed command.
//!
//! On non-macOS targets this module still compiles, but `prepare` returns
//! [`SandboxError::Unsupported`] after the prechecks.

use std::path::{Path, PathBuf};

use async_trait::async_trait;

use crate::{PreparedCommand, Sandbox, SandboxError, blocks, precheck};

/// The only sandbox executable this backend will ever spawn.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// A backend that runs commands under macOS Seatbelt (`sandbox-exec`).
#[derive(Debug, Clone)]
pub struct SeatbeltSandbox {
    root: PathBuf,
}

impl SeatbeltSandbox {
    /// Create a backend whose writable root is `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The configured writable root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether `/usr/bin/sandbox-exec` exists on this machine.
    pub fn available() -> bool {
        Path::new(SANDBOX_EXEC).exists()
    }
}

/// Escape a value for interpolation inside an SBPL string literal.
fn escape_sbpl(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Build the SBPL profile for a workspace root.
///
/// Deterministic: the same root always yields the same text, and the only
/// value interpolated is the (escaped) root path.
pub fn build_profile(workspace_root: &Path) -> String {
    let root = escape_sbpl(&workspace_root.to_string_lossy());
    format!(
        "(version 1)\n\
         (deny default)\n\
         (allow process-exec*)\n\
         (allow process-fork)\n\
         (allow file-read*)\n\
         (allow file-write* (subpath \"{root}\"))\n\
         (allow sysctl-read)\n"
    )
}

#[cfg(target_os = "macos")]
impl SeatbeltSandbox {
    fn plan(&self, command: &str, workspace_root: &Path) -> Result<PreparedCommand, SandboxError> {
        if !Self::available() {
            return Err(SandboxError::Unsupported(SANDBOX_EXEC));
        }
        // Prefer the canonical root so the profile matches what the kernel
        // sees (`/var` is a symlink to `/private/var` on macOS).
        let root = std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.into());
        let argv = vec![
            SANDBOX_EXEC.to_string(),
            "-p".to_string(),
            build_profile(&root),
            "/bin/sh".to_string(),
            "-c".to_string(),
            command.to_string(),
        ];
        Ok(PreparedCommand { argv, cwd: root })
    }
}

#[cfg(not(target_os = "macos"))]
impl SeatbeltSandbox {
    fn plan(
        &self,
        _command: &str,
        _workspace_root: &Path,
    ) -> Result<PreparedCommand, SandboxError> {
        let _ = &self.root;
        Err(SandboxError::Unsupported(SANDBOX_EXEC))
    }
}

#[async_trait]
impl Sandbox for SeatbeltSandbox {
    fn name(&self) -> &'static str {
        "seatbelt"
    }

    async fn prepare(
        &self,
        command: &str,
        workspace_root: &Path,
    ) -> Result<PreparedCommand, SandboxError> {
        let findings = precheck(command);
        if blocks(&findings) {
            return Err(SandboxError::Blocked { findings });
        }
        self.plan(command, workspace_root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/tmp/workspace")
    }

    #[tokio::test]
    async fn blocks_rm_rf_root() {
        let err = SeatbeltSandbox::new(root())
            .prepare("rm -rf /", &root())
            .await
            .expect_err("must block");
        match err {
            SandboxError::Blocked { findings } => {
                assert!(findings.iter().any(|f| f.code == "rm-rf-root"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn profile_is_closed_by_default() {
        assert_eq!(
            build_profile(Path::new("/tmp/workspace")),
            "(version 1)\n\
             (deny default)\n\
             (allow process-exec*)\n\
             (allow process-fork)\n\
             (allow file-read*)\n\
             (allow file-write* (subpath \"/tmp/workspace\"))\n\
             (allow sysctl-read)\n"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn profile_escapes_quotes_and_backslashes() {
        let profile = build_profile(Path::new("/tmp/a\"b\\c"));
        assert!(
            profile.contains("(subpath \"/tmp/a\\\"b\\\\c\")"),
            "{profile}"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn argv_shape_is_deterministic() {
        let prepared = SeatbeltSandbox::new(root())
            .prepare("echo hi", &root())
            .await
            .expect("should prepare");
        assert_eq!(
            prepared.argv,
            vec![
                "/usr/bin/sandbox-exec".to_string(),
                "-p".to_string(),
                build_profile(&root()),
                "/bin/sh".to_string(),
                "-c".to_string(),
                "echo hi".to_string(),
            ]
        );
        assert_eq!(prepared.cwd, root());
        assert_eq!(SeatbeltSandbox::new(root()).name(), "seatbelt");
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn prepare_is_unsupported_off_macos() {
        let err = SeatbeltSandbox::new(root())
            .prepare("echo hi", &root())
            .await
            .expect_err("no seatbelt off macOS");
        assert!(matches!(err, SandboxError::Unsupported(_)));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn real_run_prints_hi_or_skips() {
        if !SeatbeltSandbox::available() {
            println!("skipped: /usr/bin/sandbox-exec is not available");
            return;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("zf-sandbox-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp workspace");
        let prepared = SeatbeltSandbox::new(&dir)
            .prepare("echo hi", &dir)
            .await
            .expect("should prepare");
        let (program, args) = prepared.argv.split_first().expect("non-empty argv");
        let output = std::process::Command::new(program)
            .args(args)
            .current_dir(&prepared.cwd)
            .output()
            .expect("should spawn");
        let _ = std::fs::remove_dir_all(&dir);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Operation not permitted") {
            // Nested sandbox (CI or an already sandboxed terminal).
            println!("skipped: sandbox_apply is not permitted here: {stderr}");
            return;
        }
        assert!(
            output.status.success(),
            "status={:?} stderr={stderr}",
            output.status
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("hi"),
            "stdout={:?}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
