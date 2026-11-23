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

impl StdioTransport {
    /// Spawns `program` with `args`, piping stdin/stdout and inheriting stderr.
    pub fn spawn(program: &str, args: &[&str]) -> Result<Self> {
        let mut command = Command::new(program);
        command.args(args);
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
}
