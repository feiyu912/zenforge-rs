//! Agent Client Protocol (ACP) adapter: newline-delimited JSON-RPC 2.0 over
//! stdio.
//!
//! ACP is a JSON-RPC 2.0 protocol spoken between an editor/client and an
//! agent. This adapter handles one connection at a time: each request reads a
//! single JSON line and answers with a single JSON line, and every diagnostic
//! goes to stderr only so stdout stays a pure JSON-RPC stream.
//!
//! Supported methods:
//!
//! * `initialize` — handshake; returns `protocolVersion`, `agentInfo` and
//!   `capabilities`.
//! * `session/new` — creates a session id and reports the available modes.
//! * `session/prompt` — runs the prompt through the configured [`Runner`],
//!   emitting `session/update` notifications as the run progresses and
//!   answering with `stopReason`.
//! * `session/cancel` — cancels the active run.
//!
//! Unknown methods answer `-32601` and malformed JSON answers `-32700`; the
//! connection keeps serving subsequent lines after either.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::broadcast;
use zf_core::{Event, EventRecord, RunId};
use zf_runtime::Runner;

/// Protocol version this adapter speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// Agent name reported in `initialize.agentInfo`.
pub const AGENT_NAME: &str = "zenforge-rs";
/// Agent version reported in `initialize.agentInfo`.
pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// JSON-RPC error codes this adapter emits.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// What one session remembers from `session/new`.
#[derive(Clone, Debug, Default)]
struct Session {
    #[allow(dead_code)]
    cwd: Option<PathBuf>,
}

/// The agent side of an ACP connection.
pub struct AcpServer {
    runner: Arc<Runner>,
    sessions: HashMap<String, Session>,
    /// Run id of the in-flight prompt, so `session/cancel` cancels the run
    /// whose token was registered before the drive started.
    active_run: Option<RunId>,
    next_session: AtomicU64,
}

/// Runs the ACP adapter over an already-built [`Runner`].
///
/// `reader` and `writer` are generic so the binary can hand it process stdio
/// while tests drive it with in-memory buffers.
pub async fn serve<R, W>(runner: Arc<Runner>, reader: R, mut writer: W) -> anyhow::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut server = AcpServer {
        runner,
        sessions: HashMap::new(),
        active_run: None,
        next_session: AtomicU64::new(1),
    };
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await.context("read ACP line")? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let frames = server.handle_line(trimmed).await;
        for frame in frames {
            let mut bytes = serde_json::to_vec(&frame)?;
            bytes.push(b'\n');
            writer.write_all(&bytes).await.context("write ACP line")?;
            writer.flush().await.context("flush ACP line")?;
        }
    }
    Ok(())
}

impl AcpServer {
    /// Handles one raw JSON line and returns every frame to write, in order:
    /// zero or more `session/update` notifications followed by the response
    /// (notifications get no response).
    async fn handle_line(&mut self, line: &str) -> Vec<Value> {
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("acp: invalid JSON: {error}");
                return vec![error_response(Value::Null, PARSE_ERROR, "parse error")];
            }
        };
        let id = value.get("id").cloned();
        let method = match value.get("method").and_then(Value::as_str) {
            Some(method) => method,
            None => {
                return vec![error_response(
                    id.unwrap_or(Value::Null),
                    INVALID_REQUEST,
                    "missing `method`",
                )];
            }
        };
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        let id = id.unwrap_or(Value::Null);
        eprintln!("acp: request method={method}");
        match method {
            "initialize" => vec![ok_response(id, self.handle_initialize(params))],
            "session/new" => match self.handle_session_new(params) {
                Ok(result) => vec![ok_response(id, result)],
                Err(message) => vec![error_response(id, INVALID_PARAMS, &message)],
            },
            "session/prompt" => {
                let (stop_reason, mut updates) = match self.handle_session_prompt(params).await {
                    Ok(pair) => pair,
                    Err(message) => return vec![error_response(id, INVALID_PARAMS, &message)],
                };
                // ACP streams notifications before the response; the response
                // carries the request id and is written last.
                updates.push(ok_response(id, json!({ "stopReason": stop_reason })));
                updates
            }
            "session/cancel" => {
                self.handle_session_cancel(params);
                vec![ok_response(id, json!({}))]
            }
            other => vec![error_response(
                id,
                METHOD_NOT_FOUND,
                &format!("method not found: {other}"),
            )],
        }
    }

    fn handle_initialize(&self, _params: Value) -> Value {
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "agentInfo": {
                "name": AGENT_NAME,
                "version": AGENT_VERSION,
            },
            "capabilities": {
                "loadSession": false,
                "promptCapabilities": {
                    "image": false,
                    "audio": false,
                    "embeddedContext": false,
                },
            },
        })
    }

    fn handle_session_new(&mut self, params: Value) -> Result<Value, String> {
        let cwd = params.get("cwd").and_then(Value::as_str).map(PathBuf::from);
        let session_id = format!("sess_{}", self.next_session.fetch_add(1, Ordering::SeqCst));
        self.sessions.insert(session_id.clone(), Session { cwd });
        Ok(json!({
            "sessionId": session_id,
            "modes": {
                "currentModeId": "default",
                "availableModes": [
                    { "id": "default", "name": "Default" },
                ],
            },
        }))
    }

    /// Runs one prompt: emits `session/update` notification frames for each
    /// run event as it arrives and returns `(stopReason, update_frames)`.
    async fn handle_session_prompt(
        &mut self,
        params: Value,
    ) -> Result<(&'static str, Vec<Value>), String> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| "session/prompt requires `sessionId`".to_string())?
            .to_string();
        if !self.sessions.contains_key(&session_id) {
            return Err(format!("unknown session: {session_id}"));
        }
        let prompt = extract_prompt(&params)?;
        let run_id = RunId::new();
        self.active_run = Some(run_id.clone());
        let mut events = self.runner.subscribe();
        // Register the cancellation token before the run drives, so a cancel
        // that arrives while the run is in flight reaches the same token.
        let registration = self.runner.pre_register(&run_id);
        let runner = Arc::clone(&self.runner);
        let run_id_owned = run_id.clone();
        let mut run_future: Pin<
            Box<dyn Future<Output = zf_core::Result<zf_runtime::RunOutcome>> + Send + '_>,
        > = Box::pin(async move {
            let _registration = registration;
            runner.run_with_id(run_id_owned, &prompt).await
        });
        let mut frames: Vec<Value> = Vec::new();
        let mut stop_reason = "end_turn";
        let mut failure: Option<String> = None;
        loop {
            tokio::select! {
                result = &mut run_future => {
                    match result {
                        Ok(outcome) => {
                            drain_updates(&mut frames, &session_id, &mut events);
                            frames.push(update_notification(
                                &session_id,
                                json!({
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": outcome.content },
                                }),
                            ));
                            stop_reason = "end_turn";
                        }
                        Err(error) => {
                            let message = error.to_string();
                            drain_updates(&mut frames, &session_id, &mut events);
                            if message.contains("cancelled") {
                                stop_reason = "cancelled";
                            } else {
                                failure = Some(format!("run failed: {message}"));
                            }
                        }
                    }
                    break;
                }
                event = events.recv() => {
                    if let Ok(record) = event {
                        push_update(&mut frames, &session_id, &record.event);
                    }
                }
            }
        }
        self.active_run = None;
        if let Some(message) = failure {
            return Err(message);
        }
        Ok((stop_reason, frames))
    }

    fn handle_session_cancel(&mut self, params: Value) {
        let session_id = params.get("sessionId").and_then(Value::as_str);
        if let Some(run_id) = self.active_run.clone()
            && (session_id.is_none() || session_id.is_some_and(|id| self.sessions.contains_key(id)))
        {
            self.runner.cancel_run(&run_id);
        }
    }
}

/// Drains queued subscriber events into `session/update` frames.
fn drain_updates(
    frames: &mut Vec<Value>,
    session_id: &str,
    events: &mut broadcast::Receiver<EventRecord>,
) {
    while let Ok(record) = events.try_recv() {
        push_update(frames, session_id, &record.event);
    }
}

/// Converts one run event into zero or more ACP `session/update` notification
/// frames.
fn push_update(frames: &mut Vec<Value>, session_id: &str, event: &Event) {
    match event {
        Event::ModelDelta { content } if !content.is_empty() => {
            frames.push(update_notification(
                session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": content },
                }),
            ));
        }
        Event::ToolCall {
            call_id,
            name,
            args,
        } => {
            frames.push(update_notification(
                session_id,
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": call_id,
                    "title": format!("{name}({})", summarize_args(args)),
                    "kind": tool_kind(name),
                    "status": "pending",
                }),
            ));
        }
        Event::ToolResult {
            call_id,
            output,
            is_error,
        } => {
            frames.push(update_notification(
                session_id,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": if *is_error { "failed" } else { "completed" },
                    "content": [{
                        "type": "content",
                        "content": { "type": "text", "text": output },
                    }],
                }),
            ));
        }
        _ => {}
    }
}

fn update_notification(session_id: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update,
        },
    })
}

fn summarize_args(args: &Value) -> String {
    let compact = serde_json::to_string(args).unwrap_or_default();
    match compact.char_indices().nth(120) {
        Some((idx, _)) => format!("{}…", &compact[..idx]),
        None => compact,
    }
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "read_file" | "list_dir" | "grep_files" | "find_files" => "read",
        "web_fetch" | "web_search" => "search",
        "write_file" | "apply_patch" => "edit",
        "shell" => "execute",
        _ => "other",
    }
}

/// Pulls the prompt text out of an ACP `session/prompt` params object.
///
/// ACP sends `prompt: [{type:"text", text:"..."}, ...]`; inline clients may
/// send a bare string. Either way at least one non-empty text part must be
/// present.
fn extract_prompt(params: &Value) -> Result<String, String> {
    let raw = params
        .get("prompt")
        .ok_or_else(|| "session/prompt requires `prompt`".to_string())?;
    if let Some(text) = raw.as_str() {
        if text.trim().is_empty() {
            return Err("session/prompt `prompt` is empty".to_string());
        }
        return Ok(text.to_string());
    }
    let blocks = raw
        .as_array()
        .ok_or_else(|| "session/prompt `prompt` must be a string or array".to_string())?;
    let mut parts: Vec<String> = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text")
            && let Some(text) = block.get("text").and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            parts.push(text.to_string());
        }
    }
    if parts.is_empty() {
        return Err("session/prompt carried no text content".to_string());
    }
    Ok(parts.join("\n"))
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

/// Builds a `Runner` over a temp workspace for tests, returned with its temp
/// dir so the caller keeps it alive.
#[cfg(test)]
fn test_runner(script: Vec<zf_model::CompletionResponse>) -> (Arc<Runner>, tempfile::TempDir) {
    use zf_model::FakeModel;
    use zf_store::{JsonlEventLog, SqliteStore};
    use zf_tools::ToolRegistry;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let checkpoints = Arc::new(SqliteStore::open(dir.path().join("zenforge.db")).unwrap());
    let runner = Runner::new(
        Arc::new(FakeModel::new(script)),
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log,
        checkpoints,
        zf_core::Config {
            max_steps: 8,
            workspace_root: dir.path().to_path_buf(),
        },
    );
    (Arc::new(runner), dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zf_model::CompletionResponse;

    /// Parses the JSON lines a [`serve`] call wrote into `output`.
    fn parse_lines(output: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(output)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("each line is a JSON frame"))
            .collect()
    }

    #[tokio::test]
    async fn initialize_returns_protocol_version_and_agent_info() {
        let (runner, _dir) = test_runner(vec![]);
        let mut input = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n",
        );
        let mut output = Vec::new();
        serve(runner, &mut input, &mut output).await.unwrap();

        let frames = parse_lines(&output);
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert_eq!(frame["jsonrpc"], "2.0");
        assert_eq!(frame["id"], 1);
        assert_eq!(frame["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(frame["result"]["agentInfo"]["name"], AGENT_NAME);
        assert_eq!(frame["result"]["agentInfo"]["version"], AGENT_VERSION);
        assert!(frame["result"]["capabilities"].is_object());
    }

    #[tokio::test]
    async fn session_new_then_prompt_runs_the_runner_and_answers_end_turn() {
        let (runner, _dir) = test_runner(vec![
            CompletionResponse::with_tool_calls(
                "",
                vec![zf_core::ToolCall {
                    call_id: "call-1".into(),
                    name: "read_file".into(),
                    args: json!({ "path": "hello.txt" }),
                }],
            ),
            CompletionResponse::text("task complete"),
        ]);
        let mut input = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/new\",\"params\":{\"cwd\":\"/tmp\",\"mcpServers\":[]}}\n\
              {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"sess_1\",\"prompt\":[{\"type\":\"text\",\"text\":\"read hello.txt\"}]}}\n",
        );
        let mut output = Vec::new();
        serve(runner, &mut input, &mut output).await.unwrap();

        let frames = parse_lines(&output);
        // The session/new result comes first; the prompt result comes last.
        assert_eq!(frames[0]["id"], 1);
        assert_eq!(frames[0]["result"]["sessionId"], "sess_1");
        assert!(frames[0]["result"]["modes"].is_object());
        let last = frames.last().unwrap();
        assert_eq!(last["id"], 2);
        assert_eq!(last["result"]["stopReason"], "end_turn");
        // Run events were streamed as `session/update` notifications.
        assert!(
            frames.iter().any(|f| f["method"] == "session/update"
                && f["params"]["update"]["sessionUpdate"] == "tool_call"),
            "expected a tool_call session/update: {frames:?}"
        );
        assert!(
            frames.iter().any(|f| f["method"] == "session/update"
                && f["params"]["update"]["sessionUpdate"] == "tool_call_update"),
            "expected a tool_call_update session/update: {frames:?}"
        );
    }

    #[tokio::test]
    async fn unknown_method_answers_method_not_found_error() {
        let (runner, _dir) = test_runner(vec![]);
        let mut input =
            Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"bogus/method\"}\n");
        let mut output = Vec::new();
        serve(runner, &mut input, &mut output).await.unwrap();

        let frames = parse_lines(&output);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["id"], 7);
        assert_eq!(frames[0]["error"]["code"], METHOD_NOT_FOUND);
        assert!(frames[0].get("result").is_none());
    }

    #[tokio::test]
    async fn malformed_json_answers_parse_error_and_keeps_going() {
        let (runner, _dir) = test_runner(vec![]);
        let mut input =
            Cursor::new(b"not json\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"initialize\"}\n");
        let mut output = Vec::new();
        serve(runner, &mut input, &mut output).await.unwrap();

        let frames = parse_lines(&output);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["error"]["code"], PARSE_ERROR);
        assert_eq!(frames[1]["id"], 3);
        assert!(frames[1]["result"]["protocolVersion"].is_number());
    }

    #[tokio::test]
    async fn session_prompt_rejects_unknown_session() {
        let (runner, _dir) = test_runner(vec![]);
        let mut input = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"missing\",\"prompt\":\"hi\"}}\n",
        );
        let mut output = Vec::new();
        serve(runner, &mut input, &mut output).await.unwrap();

        let frames = parse_lines(&output);
        assert_eq!(frames[0]["error"]["code"], INVALID_PARAMS);
        assert!(
            frames[0]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unknown session")
        );
    }
}
