//! One-shot HTTP/1.1 listener that replays a canned `text/event-stream`.
//!
//! Streaming has to be exercised over a real socket: `reqwest` only produces a
//! byte stream for a live response, and a hand-written loopback listener keeps
//! the tests offline and free of new dependencies.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Serves exactly one request with the SSE `body`, then closes the connection.
pub(crate) struct SseServer {
    base_url: String,
    request: tokio::task::JoinHandle<String>,
}

impl SseServer {
    /// Binds an ephemeral loopback port and answers the first connection with
    /// `HTTP/1.1 200` plus `content-type: text/event-stream`. The response has
    /// no content length and the socket closes afterwards, so the client's
    /// body stream ends at end-of-file exactly as a provider's would.
    pub(crate) async fn start(body: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind an ephemeral loopback port");
        let address = listener.local_addr().expect("read the bound address");
        let body = body.to_string();

        let request = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept one connection");
            let request = read_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\n\
                 content-type: text/event-stream\r\n\
                 cache-control: no-cache\r\n\
                 connection: close\r\n\
                 \r\n{body}"
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write the response");
            socket.shutdown().await.expect("close the connection");
            request
        });

        Self {
            base_url: format!("http://{address}"),
            request,
        }
    }

    /// Base URL a provider client should be pointed at.
    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Waits for the exchange to finish and returns the raw request bytes, so
    /// tests can assert on what actually went over the wire.
    pub(crate) async fn request(self) -> String {
        self.request.await.expect("the server task must not panic")
    }
}

/// Reads one request head plus its declared body.
async fn read_request(socket: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];

    loop {
        if let Some(head_end) = find(&request, b"\r\n\r\n") {
            let expected = match content_length(&request[..head_end]) {
                Some(length) => head_end + 4 + length,
                None => head_end + 4,
            };
            if request.len() >= expected {
                break;
            }
        }
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }

    String::from_utf8_lossy(&request).into_owned()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(head: &[u8]) -> Option<usize> {
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    head.lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())
}
