//! A shell tool that runs a command inside the workspace root.
//!
//! # Security
//!
//! By default the command is executed via `sh -c` **without** a sandbox, and
//! is only meant for trusted commands. When a [`zf_sandbox::Sandbox`] backend
//! is configured with [`ShellTool::with_sandbox`], the command is passed
//! through `prepare()` first (prechecks + platform argv rewriting) and the
//! rewritten argv is executed instead. Timeouts and output truncation are
//! always enforced: a command is killed once the requested timeout elapses
//! (default 10 s, capped at 120 s), and the combined stdout/stderr stream is
//! capped at 64 KiB with a trailing `[output truncated]` marker.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_sandbox::Sandbox;

use crate::Tool;
use crate::paths;

/// Timeout applied when `timeout_ms` is absent.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
/// Upper bound for any requested timeout.
pub const MAX_TIMEOUT_MS: u64 = 120_000;
/// Maximum number of bytes kept from the combined stdout/stderr stream.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Suffix appended when the combined output exceeds [`MAX_OUTPUT_BYTES`].
const TRUNCATION_MARKER: &str = "\n[output truncated]";

/// Run commands with the workspace root as the working directory, optionally
/// through a sandbox backend.
pub struct ShellTool {
    root: PathBuf,
    sandbox: Option<Arc<dyn Sandbox>>,
}

impl ShellTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: paths::canonical_root(root)?,
            sandbox: None,
        })
    }

    /// Like [`ShellTool::new`] but routes every command through `sandbox`.
    pub fn with_sandbox(root: impl AsRef<Path>, sandbox: Arc<dyn Sandbox>) -> Result<Self> {
        Ok(Self {
            root: paths::canonical_root(root)?,
            sandbox: Some(sandbox),
        })
    }
}

fn requested_timeout_ms(args: &Value) -> u64 {
    args.get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .min(MAX_TIMEOUT_MS)
}

/// The argv used to run `script` when no sandbox backend rewrites it.
#[cfg(target_os = "windows")]
fn unsandboxed_argv(script: &str) -> Vec<String> {
    vec![
        "powershell.exe".to_string(),
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-Command".to_string(),
        script.to_string(),
    ]
}

/// The argv used to run `script` when no sandbox backend rewrites it.
#[cfg(not(target_os = "windows"))]
fn unsandboxed_argv(script: &str) -> Vec<String> {
    vec!["sh".to_string(), "-c".to_string(), script.to_string()]
}

fn render_output(stdout: Vec<u8>, stderr: Vec<u8>) -> String {
    let mut combined = stdout;
    combined.extend_from_slice(&stderr);
    let truncated = combined.len() > MAX_OUTPUT_BYTES;
    if truncated {
        combined.truncate(MAX_OUTPUT_BYTES);
    }
    let mut text = String::from_utf8_lossy(&combined).into_owned();
    if truncated {
        text.push_str(TRUNCATION_MARKER);
    }
    text
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        "Run a shell command from the workspace root. A sandbox backend, when configured, rewrites the argv before execution."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Command line passed to `sh -c`" },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_MS,
                    "description": "Kill the command after this many milliseconds (default 10000, max 120000)"
                }
            },
            "required": ["command"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let script = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ZfError::Tool("missing string field `command`".into()))?;
        let timeout_ms = requested_timeout_ms(&args);

        let (argv, cwd) = match &self.sandbox {
            Some(sandbox) => {
                let prepared = sandbox
                    .prepare(script, &self.root)
                    .await
                    .map_err(|error| ZfError::Tool(format!("sandbox rejected command: {error}")))?;
                (prepared.argv, prepared.cwd)
            }
            None => (unsandboxed_argv(script), self.root.clone()),
        };

        let mut command = tokio::process::Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let child = command.spawn().map_err(ZfError::Io)?;
        let output =
            match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
                .await
            {
                Ok(result) => result.map_err(ZfError::Io)?,
                Err(_) => {
                    return Err(ZfError::Tool(format!(
                        "command timed out after {timeout_ms}ms: {script}"
                    )));
                }
            };

        let text = render_output(output.stdout, output.stderr);
        match output.status.code() {
            Some(0) => Ok(text),
            Some(code) => Err(ZfError::Tool(format!("exit {code}: {text}"))),
            None => Err(ZfError::Tool(format!("exit by signal: {text}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_in(dir: &std::path::Path) -> ShellTool {
        ShellTool::new(dir).unwrap()
    }

    #[tokio::test]
    async fn echoes_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let out = tool
            .call(serde_json::json!({ "command": "echo hello" }))
            .await
            .unwrap();
        assert_eq!(out, "hello\n");
    }

    #[tokio::test]
    async fn runs_from_workspace_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "from root\n").unwrap();
        let tool = tool_in(dir.path());
        let out = tool
            .call(serde_json::json!({ "command": "cat marker.txt" }))
            .await
            .unwrap();
        assert_eq!(out, "from root\n");
    }

    #[tokio::test]
    async fn merges_stderr_into_output() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let out = tool
            .call(serde_json::json!({ "command": "echo out; echo err 1>&2" }))
            .await
            .unwrap();
        assert_eq!(out, "out\nerr\n");
    }

    #[tokio::test]
    async fn reports_non_zero_exit() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let err = tool
            .call(serde_json::json!({ "command": "echo boom; exit 3" }))
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("exit 3"), "{message}");
        assert!(message.contains("boom"), "{message}");
    }

    #[tokio::test]
    async fn kills_command_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let started = std::time::Instant::now();
        let err = tool
            .call(serde_json::json!({ "command": "sleep 2", "timeout_ms": 100 }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1_500),
            "command was not killed promptly: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn truncates_output_over_64kib() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let out = tool
            .call(serde_json::json!({
                "command": "head -c 70000 /dev/zero | tr '\\0' a"
            }))
            .await
            .unwrap();
        assert_eq!(out.len(), MAX_OUTPUT_BYTES + TRUNCATION_MARKER.len());
        assert!(out.ends_with(TRUNCATION_MARKER));
    }

    #[tokio::test]
    async fn rejects_missing_command_argument() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let err = tool.call(serde_json::json!({})).await.unwrap_err();
        assert!(err.to_string().contains("`command`"));
    }

    #[test]
    fn timeout_defaults_and_caps() {
        assert_eq!(requested_timeout_ms(&serde_json::json!({})), 10_000);
        assert_eq!(
            requested_timeout_ms(&serde_json::json!({ "timeout_ms": 500 })),
            500
        );
        assert_eq!(
            requested_timeout_ms(&serde_json::json!({ "timeout_ms": 999_999 })),
            MAX_TIMEOUT_MS
        );
    }

    #[test]
    fn schema_requires_command() {
        let dir = tempfile::tempdir().unwrap();
        let tool = tool_in(dir.path());
        let schema = tool.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["required"][0], "command");
        assert_eq!(
            schema["properties"]["timeout_ms"]["maximum"],
            MAX_TIMEOUT_MS
        );
    }

    #[tokio::test]
    async fn sandboxed_shell_runs_and_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = Arc::new(zf_sandbox::NoopSandbox::new());
        let tool = ShellTool::with_sandbox(dir.path(), sandbox).unwrap();

        let out = tool
            .call(serde_json::json!({ "command": "echo sandboxed" }))
            .await
            .unwrap();
        assert_eq!(out, "sandboxed\n");

        let err = tool
            .call(serde_json::json!({ "command": "rm -rf /" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("sandbox rejected"), "{err}");
    }
}
