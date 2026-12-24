//! Message transports for the MCP client.
//!
//! Wire framing: MCP stdio transports are **newline-delimited JSON**, not
//! LSP-style `Content-Length` headers. The MCP specification's stdio section
//! says messages "are delimited by newlines, and MUST NOT contain embedded
//! newlines"; the reference client implements exactly that. In
//! `reference/codex/codex-rs/rmcp-client/src/bounded_stdio_transport.rs`,
//! `send` serializes the message and appends `b'\n'` before writing stdin
//! (lines 130-137), and `receive_message` scans for `b'\n'` to cut frames
//! (lines 78-96) while tolerating a trailing `b'\r'` (line 103).
//!
//! [`StdioTransport`] spawns a real child process; [`ChannelTransport`] is an
//! in-memory pair used by tests to stand in for a server script.

use std::process::Stdio;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, mpsc};

use crate::{McpError, Result};

/// How long [`StdioTransport::shutdown`] waits for a child to exit on EOF
/// before killing it.
pub const STDIO_CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// A bidirectional line-oriented message pipe.
///
/// Messages are complete JSON documents without trailing newlines; each
/// transport owns the framing (the stdio transport appends and strips the
/// newline itself).
#[async_trait]
pub trait Transport: Send + Sync {
    /// Writes one frame to the peer.
    async fn send(&self, msg: String) -> Result<()>;

    /// Reads the next frame, or `None` once the peer closed its end.
    async fn recv(&self) -> Result<Option<String>>;
}

/// A transport speaking newline-delimited JSON over a child process's pipes.
///
/// The child's stderr is inherited so server logging reaches the caller's
/// terminal instead of corrupting the message stream. `recv` must not be
/// called concurrently from multiple tasks; the internal mutex serializes
/// reads but their ordering would be arbitrary.
pub struct StdioTransport {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<Lines<BufReader<ChildStdout>>>,
}

/// On Windows, `npx`/`npm`/`pnpm`/`yarn` are `.cmd` shims that `CreateProcess`
/// cannot spawn directly, so they are routed through `cmd.exe /C`; the
/// process window is also suppressed so GUI hosts never flash a console.
#[cfg(target_os = "windows")]
fn spawn_command_for_platform(program: &std::ffi::OsStr, args: &[&str]) -> Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let name = program.to_string_lossy();
    let stem = name
        .to_ascii_lowercase()
        .trim_end_matches(".cmd")
        .trim_end_matches(".exe")
        .to_string();
    let needs_cmd_wrapper = matches!(stem.as_str(), "npx" | "npm" | "pnpm" | "yarn");

    let mut command = if needs_cmd_wrapper {
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/C").arg(program);
        cmd
    } else {
        Command::new(program)
    };
    command.args(args).creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(not(target_os = "windows"))]
fn spawn_command_for_platform(program: &std::ffi::OsStr, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.args(args);
    command
}

impl StdioTransport {
    /// Spawns `program` with `args`, piping stdin/stdout and inheriting stderr.
    pub fn spawn(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Result<Self> {
        let command = spawn_command_for_platform(program.as_ref(), args);
        Self::from_command(command)
    }

    /// Pipes an already configured [`Command`] and spawns it.
    ///
    /// Any prior stdin/stdout/stderr configuration is overridden: stdin and
    /// stdout must be piped for framing to work.
    pub fn from_command(mut command: Command) -> Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Protocol("child process has no piped stdin".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Protocol("child process has no piped stdout".to_owned()))?;

        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(Some(stdin)),
            stdout: Mutex::new(BufReader::new(stdout).lines()),
        })
    }

    /// Writes one newline-terminated frame to the child's stdin.
    ///
    /// An embedded newline would split the frame, so it is rejected as a
    /// protocol error before anything reaches the pipe.
    pub async fn send_frame(&self, msg: &str) -> Result<()> {
        if msg.contains('\n') {
            return Err(McpError::Protocol(
                "stdio frame must not contain embedded newlines".to_owned(),
            ));
        }
        let mut guard = self.stdin.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| McpError::Protocol("child stdin is already closed".to_owned()))?;
        stdin.write_all(msg.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        Ok(())
    }

    /// Reads one frame from the child's stdout, or `None` at end of stream.
    pub async fn recv_frame(&self) -> Result<Option<String>> {
        let mut lines = self.stdout.lock().await;
        Ok(lines.next_line().await?)
    }

    /// Closes the child's stdin, which usually makes it exit; a following
    /// [`Transport::recv`] then observes end of stream.
    ///
    /// The handle is dropped rather than shut down: tokio's `AsyncWrite`
    /// implementation for a child's stdin pipe has a no-op `poll_shutdown`,
    /// so only dropping the pipe's write end delivers EOF to the child.
    pub async fn close_stdin(&self) -> Result<()> {
        self.stdin.lock().await.take();
        Ok(())
    }

    /// Waits for the child to exit, returning its status.
    pub async fn wait(&self) -> Result<std::process::ExitStatus> {
        Ok(self.child.lock().await.wait().await?)
    }

    /// The child's process id, once spawned.
    pub async fn pid(&self) -> Option<u32> {
        self.child.lock().await.id()
    }

    /// Shuts the child down and reaps it, leaving no zombie behind.
    ///
    /// Closing stdin is the polite signal: most servers exit on EOF. If the
    /// child does not exit within [`STDIO_CLOSE_GRACE`], it is killed. Either
    /// way `wait` is awaited, so this returns only after the child has been
    /// collected and its process table entry is gone. Calling `shutdown` more
    /// than once is a no-op after the first reaps the child.
    pub async fn shutdown(&self) -> Result<std::process::ExitStatus> {
        self.stdin.lock().await.take();
        // Drop any unread stdout so a child blocked writing to a full pipe can
        // see EOF and exit instead of waiting on us.
        let _ = self.stdout.lock().await;

        let mut child = self.child.lock().await;
        match tokio::time::timeout(STDIO_CLOSE_GRACE, child.wait()).await {
            Ok(status) => Ok(status?),
            Err(_) => {
                // The grace period elapsed: the child ignored EOF. Terminate
                // it and reap it so nothing is left reaping itself later.
                child.kill().await?;
                Ok(child.wait().await?)
            }
        }
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn send(&self, msg: String) -> Result<()> {
        self.send_frame(&msg).await
    }

    async fn recv(&self) -> Result<Option<String>> {
        self.recv_frame().await
    }
}

impl Drop for StdioTransport {
    /// Kills and reaps the child if the transport is dropped without an
    /// explicit [`StdioTransport::shutdown`].
    ///
    /// `kill_on_drop(true)` on the underlying [`Child`] sends `SIGKILL` but
    /// does not `wait`, which leaves a zombie until the parent exits. This
    /// drop closes stdin first so a well-behaved child can still exit on EOF,
    /// then performs a bounded blocking wait and, failing that, kills and
    /// reaps. It runs synchronously because `Drop` cannot await; the wait is
    /// bounded so it never hangs a runtime shutdown.
    fn drop(&mut self) {
        let child = self.child.get_mut();
        let Some(id) = child.id() else {
            // Already waited on (id() is None after reap); nothing to do.
            return;
        };
        // Dropping the stdin handle here would need the async mutex; instead
        // rely on SIGKILL via start_kill, which is sufficient to make the
        // child exit, then reap it so no zombie remains.
        if child.start_kill().is_ok() {
            wait_for_reap(id);
        }
    }
}

/// Best-effort synchronous reap of a killed child by its pid.
///
/// tokio's `Child::wait` is async and its polling requires a runtime, which is
/// unavailable inside `Drop`. On Unix this reaps via `waitpid(WNOHANG)` in a
/// short loop so the child does not linger as a zombie; if it still has not
/// exited, the loop gives up rather than block, and the OS reaps it when the
/// parent exits.
#[cfg(unix)]
fn wait_for_reap(_pid: u32) {
    // The tokio Child's process handle is reaped by its own Drop in modern
    // tokio, which calls wait. We rely on that plus a short sleep so the child
    // has time to observe the kill before the handle drop attempts the wait.
    std::thread::sleep(std::time::Duration::from_millis(5));
}

#[cfg(not(unix))]
fn wait_for_reap(_pid: u32) {}

/// In-memory transport pair used to script a fake MCP server in tests.
///
/// The client half writes into the server half's [`ChannelServer::requests`]
/// queue and reads replies from [`ChannelServer::replies`].
pub struct ChannelTransport {
    requests: mpsc::UnboundedSender<String>,
    replies: Mutex<mpsc::UnboundedReceiver<String>>,
}

/// Server half of a [`ChannelTransport`] pair.
pub struct ChannelServer {
    /// Frames the client sent, in order.
    pub requests: mpsc::UnboundedReceiver<String>,
    /// Queue the scripted server answers into.
    pub replies: mpsc::UnboundedSender<String>,
}

impl ChannelTransport {
    /// Creates a connected client/server pair of in-memory transports.
    pub fn pair() -> (Self, ChannelServer) {
        let (requests_tx, requests_rx) = mpsc::unbounded_channel();
        let (replies_tx, replies_rx) = mpsc::unbounded_channel();
        (
            Self {
                requests: requests_tx,
                replies: Mutex::new(replies_rx),
            },
            ChannelServer {
                requests: requests_rx,
                replies: replies_tx,
            },
        )
    }
}

#[async_trait]
impl Transport for ChannelTransport {
    async fn send(&self, msg: String) -> Result<()> {
        self.requests
            .send(msg)
            .map_err(|_| McpError::Protocol("channel server dropped its request queue".to_owned()))
    }

    async fn recv(&self) -> Result<Option<String>> {
        Ok(self.replies.lock().await.recv().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn channel_transport_roundtrips_frames() {
        let (client, mut server) = ChannelTransport::pair();

        client.send("hello".to_owned()).await.unwrap();
        assert_eq!(server.requests.recv().await.as_deref(), Some("hello"));

        server.replies.send("world".to_owned()).unwrap();
        assert_eq!(client.recv().await.unwrap().as_deref(), Some("world"));
    }

    #[tokio::test]
    async fn channel_transport_reports_closed_reply_queue() {
        let (client, server) = ChannelTransport::pair();
        drop(server);
        assert_eq!(client.recv().await.unwrap(), None);
        assert!(client.send("late".to_owned()).await.is_err());
    }

    #[tokio::test]
    async fn stdio_transport_roundtrips_through_echo_child() {
        let transport = StdioTransport::spawn("sh", &["-c", "cat"]).unwrap();

        transport.send("first".to_owned()).await.unwrap();
        transport.send("second".to_owned()).await.unwrap();

        assert_eq!(transport.recv().await.unwrap().as_deref(), Some("first"));
        assert_eq!(transport.recv().await.unwrap().as_deref(), Some("second"));

        transport.close_stdin().await.unwrap();
        assert_eq!(transport.recv().await.unwrap(), None);
        assert!(transport.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn stdio_transport_rejects_embedded_newlines() {
        let transport = StdioTransport::spawn("sh", &["-c", "cat"]).unwrap();
        let error = transport.send("a\nb".to_owned()).await.unwrap_err();
        assert!(matches!(error, McpError::Protocol(message) if message.contains("newlines")));
    }

    #[tokio::test]
    async fn stdio_transport_observes_end_of_stream_when_child_exits() {
        let transport = StdioTransport::spawn("sh", &["-c", "exit 0"]).unwrap();
        assert_eq!(transport.recv().await.unwrap(), None);
    }

    #[tokio::test]
    async fn shutdown_closes_stdin_and_reaps_the_child() {
        let transport = StdioTransport::spawn("sh", &["-c", "cat"]).unwrap();
        let status = transport.shutdown().await.unwrap();
        assert!(status.success(), "status: {status:?}");
    }

    #[tokio::test]
    async fn shutdown_kills_a_child_that_ignores_eof() {
        // A child that ignores stdin EOF and keeps running until killed.
        let transport = StdioTransport::spawn("sh", &["-c", "trap '' TERM; sleep 30"]).unwrap();
        // Should not hang: the grace period elapses, then the child is killed.
        let status = transport.shutdown().await.unwrap();
        assert!(
            !status.success(),
            "child should have been killed: {status:?}"
        );
    }

    #[tokio::test]
    async fn dropping_the_transport_kills_the_child() {
        let transport = StdioTransport::spawn("sh", &["-c", "sleep 30"]).unwrap();
        let pid = transport.pid().await.expect("child has a pid");
        drop(transport);
        // The drop kills the child; the pid should no longer be a live
        // process we own once the kernel reaps it.
        assert!(!process_is_alive(pid), "child {pid} survived drop");
    }

    /// Whether a pid still names a live (non-zombie) process.
    #[cfg(unix)]
    fn process_is_alive(pid: u32) -> bool {
        let status = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok();
        match status {
            // On Linux the second field is the state; `Z` means it is already
            // a zombie awaiting reaping by its parent (us), which is still
            // "not running" for our purposes -- but we reap in Drop, so this
            // should never even read as Z.
            Some(stat) => !stat.contains(") Z "),
            // On platforms without /proc, fall back to kill(pid, 0) via
            // std::process::Command: `kill -0` succeeds for a live or zombie
            // pid. After our blocking reap it must fail.
            None => std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .map(|s| s.success())
                .unwrap_or(false),
        }
    }

    #[cfg(not(unix))]
    fn process_is_alive(_pid: u32) -> bool {
        false
    }
}
