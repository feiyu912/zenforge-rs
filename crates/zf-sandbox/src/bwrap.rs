//! Linux bubblewrap backend (M6b).
//!
//! [`BwrapSandbox::prepare`] rewrites a command into
//!
//! ```text
//! bwrap --ro-bind / / --bind <root> <root> --chdir <root> \
//!       --unshare-all --die-with-parent -- /bin/sh -c <command>
//! ```
//!
//! The whole filesystem appears read-only and only the workspace root is
//! bind-mounted writable; `--unshare-all` drops the network with the other
//! namespaces, and `--die-with-parent` keeps the sandbox tied to the harness.
//! The flag vocabulary follows codex's bubblewrap layer
//! (`codex-rs/linux-sandbox/src/bwrap.rs:397-424`).
//!
//! Only a `bwrap` found on `PATH` is used (no vendored build). If
//! `bwrap --version` cannot run — not installed, or unprivileged user
//! namespaces are unavailable — `prepare` fails with
//! [`SandboxError::Unsupported`] rather than running unsandboxed.

use std::path::{Path, PathBuf};
use std::process::Command;

use async_trait::async_trait;

use crate::{PreparedCommand, Sandbox, SandboxError, blocks, precheck};

/// Program looked up on `PATH`.
pub const BWRAP_PROGRAM: &str = "bwrap";

/// A backend that runs commands under bubblewrap.
#[derive(Debug, Clone)]
pub struct BwrapSandbox {
    root: PathBuf,
}

impl BwrapSandbox {
    /// Create a backend whose writable root is `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The configured writable root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether `bwrap --version` succeeds on this machine.
    pub fn available() -> bool {
        Command::new(BWRAP_PROGRAM)
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }
}

/// Build the argv that wraps `command` under `root`.
///
/// Deterministic: the only interpolated values are the root path and the
/// command string.
pub fn build_argv(root: &Path, command: &str) -> Vec<String> {
    let root = root.to_string_lossy().into_owned();
    vec![
        BWRAP_PROGRAM.to_string(),
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--bind".to_string(),
        root.clone(),
        root.clone(),
        "--chdir".to_string(),
        root,
        "--unshare-all".to_string(),
        "--die-with-parent".to_string(),
        "--".to_string(),
        "/bin/sh".to_string(),
        "-c".to_string(),
        command.to_string(),
    ]
}

#[async_trait]
impl Sandbox for BwrapSandbox {
    fn name(&self) -> &'static str {
        "bwrap"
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
        if !Self::available() {
            return Err(SandboxError::Unsupported(BWRAP_PROGRAM));
        }
        Ok(PreparedCommand {
            argv: build_argv(workspace_root, command),
            cwd: workspace_root.to_path_buf(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/tmp/workspace")
    }

    #[test]
    fn argv_shape_is_deterministic() {
        assert_eq!(
            build_argv(Path::new("/tmp/workspace"), "echo hi"),
            vec![
                "bwrap",
                "--ro-bind",
                "/",
                "/",
                "--bind",
                "/tmp/workspace",
                "/tmp/workspace",
                "--chdir",
                "/tmp/workspace",
                "--unshare-all",
                "--die-with-parent",
                "--",
                "/bin/sh",
                "-c",
                "echo hi",
            ]
        );
    }

    #[test]
    fn name_is_stable() {
        assert_eq!(BwrapSandbox::new(root()).name(), "bwrap");
        assert_eq!(BwrapSandbox::new(root()).root(), root());
    }

    #[tokio::test]
    async fn blocks_rm_rf_root() {
        let err = BwrapSandbox::new(root())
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

    #[tokio::test]
    async fn prepare_never_returns_the_raw_command() {
        // Whether or not bwrap is installed, `prepare` must either wrap the
        // command in a bwrap argv or fail; it must never hand back the bare
        // `/bin/sh -c` form.
        let result = BwrapSandbox::new(root()).prepare("echo hi", &root()).await;
        match result {
            Ok(prepared) => assert_eq!(prepared.argv[0], BWRAP_PROGRAM),
            Err(err) => assert!(matches!(err, SandboxError::Unsupported(_))),
        }
    }
}
