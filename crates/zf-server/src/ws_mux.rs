//! Multiplexed WebSocket transport for the console.
//!
//! One socket carries many named streams (`run`, `approvals`, `jobs`) and
//! operator commands (`resolve_approval`, `cancel_run`). Every stream is a
//! task feeding the writer over one channel, so a slow stream never blocks the
//! reader and closing the socket aborts them all.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use zf_approval::{Approver, Decision};
use zf_core::{Event as RunEvent, EventRecord, RunId};
use zf_wire::StreamCursor;

use crate::{AppState, read_from};

const HEARTBEAT: Duration = Duration::from_secs(20);
const RUN_POLL: Duration = Duration::from_millis(30);
const SNAPSHOT_POLL: Duration = Duration::from_millis(150);
const CHANNEL_CAPACITY: usize = 64;

/// Upgrades `GET /ws` (and its `/api/remote.mux` alias) to a multiplexed
/// socket after the origin trust fence passes.
pub(crate) async fn handle(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !origin_trusted(&headers) {
        return (StatusCode::FORBIDDEN, "untrusted origin").into_response();
    }
    ws.on_upgrade(move |socket| serve(socket, state))
}

/// Rejects a present `Origin` whose host is neither the requested `Host` nor
/// a loopback name. A missing `Origin` is allowed: non-browser clients omit
/// it and carry no forged-origin risk.
fn origin_trusted(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get("origin").and_then(|value| value.to_str().ok()) else {
        return true;
    };
    let Some(origin_host) = origin_host(origin) else {
        return false;
    };
    if is_loopback(&origin_host) {
        return true;
    }
    headers
        .get("host")
        .and_then(|value| value.to_str().ok())
        .and_then(host_without_port)
        .is_some_and(|host| host == origin_host)
}

fn origin_host(origin: &str) -> Option<String> {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))?;
    host_without_port(rest.split(['/', '?', '#']).next().unwrap_or(""))
}

/// Lowercase host of a `host[:port]` authority, keeping IPv6 brackets.
fn host_without_port(authority: &str) -> Option<String> {
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        format!("[{}]", bracketed.split(']').next()?)
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
            .to_owned()
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn ready_frame() -> String {
    serde_json::json!({
        "op": "ready",
        "protocol": "zenforge-ws-mux/1",
        "streams": ["run", "approvals", "jobs"],
    })
    .to_string()
}

fn error_frame(id: Option<&str>, message: impl Into<String>) -> String {
    serde_json::json!({ "op": "error", "id": id, "message": message.into() }).to_string()
}

#[derive(Deserialize)]
struct ClientFrame {
    op: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    approval_id: Option<String>,
    #[serde(default)]
    decision: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    after_seq: Option<u64>,
}

/// Serves one upgraded socket: the reader loop owns the subscription table
/// and the write half, which multiplexes stream output with the 20s ping.
async fn serve(socket: WebSocket, state: AppState) {
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::channel::<String>(CHANNEL_CAPACITY);

    let writer = tokio::spawn(async move {
        let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        let mut ready = Some(ready_frame());
        loop {
            tokio::select! {
                frame = async { match ready.take() { Some(f) => Some(f), None => rx.recv().await } } => {
                    let Some(frame) = frame else { break };
                    if sink.send(Message::text(frame)).await.is_err() {
                        break;
                    }
                }
                _ = heartbeat.tick() => {
                    if sink.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut tasks: HashMap<String, JoinHandle<()>> = HashMap::new();
    while let Some(Ok(message)) = source.next().await {
        match message {
            Message::Text(text) => {
                for frame in route(&text, &state, &tx, &mut tasks).await {
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    drop(tx);
    tasks.into_values().for_each(|task| task.abort());
    writer.abort();
}

/// Routes one client frame: subscriptions manage tasks, commands answer with
/// an ack, and anything malformed or unknown answers `{"op":"error"}`.
async fn route(
    text: &str,
    state: &AppState,
    tx: &mpsc::Sender<String>,
    tasks: &mut HashMap<String, JoinHandle<()>>,
) -> Vec<String> {
    let frame: ClientFrame = match serde_json::from_str(text) {
        Ok(frame) => frame,
        Err(error) => return vec![error_frame(None, format!("invalid frame: {error}"))],
    };
    let id = frame.id.as_deref();
    match frame.op.as_str() {
        "ping" => vec![serde_json::json!({ "op": "pong" }).to_string()],
        "subscribe" => subscribe(frame, state, tx, tasks),
        "unsubscribe" => {
            if let Some(old) = frame.id.and_then(|id| tasks.remove(&id)) {
                old.abort();
            }
            Vec::new()
        }
        "resolve_approval" => vec![resolve_ack(&frame, state)],
        "cancel_run" => vec![cancel_ack(&frame, state)],
        other => vec![error_frame(id, format!("unknown op `{other}`"))],
    }
}

fn subscribe(
    frame: ClientFrame,
    state: &AppState,
    tx: &mpsc::Sender<String>,
    tasks: &mut HashMap<String, JoinHandle<()>>,
) -> Vec<String> {
    let Some(id) = frame.id.clone() else {
        return vec![error_frame(None, "subscribe requires `id`")];
    };
    if let Some(old) = tasks.remove(&id) {
        old.abort();
    }
    let task = match frame.stream.as_deref() {
        Some("run") => {
            let Some(run_id) = frame.run_id.clone() else {
                return vec![error_frame(Some(&id), "run stream requires `run_id`")];
            };
            spawn_run(
                state.clone(),
                id.clone(),
                run_id,
                frame.after_seq,
                tx.clone(),
            )
        }
        Some("approvals") => spawn_snapshot(id.clone(), "approvals", state.clone(), tx.clone()),
        Some("jobs") => spawn_snapshot(id.clone(), "jobs", state.clone(), tx.clone()),
        Some(other) => return vec![error_frame(Some(&id), format!("unknown stream `{other}`"))],
        None => return vec![error_frame(Some(&id), "stream is required")],
    };
    tasks.insert(id, task);
    Vec::new()
}

/// Tails `events.jsonl` for `run_id` from `after_seq`, emitting one `event`
/// frame per record and one `eof` frame once the run reaches a terminal event.
fn spawn_run(
    state: AppState,
    id: String,
    run_id: String,
    after_seq: Option<u64>,
    tx: mpsc::Sender<String>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut cursor = StreamCursor::resolve(None, after_seq).unwrap_or_default();
        let path = state.event_log.events_path(&RunId(run_id.clone()));
        let (mut offset, mut partial, mut terminal) = (0u64, Vec::new(), false);
        loop {
            let mut fresh = false;
            if let Ok(bytes) = read_from(&path, offset).await
                && !bytes.is_empty()
            {
                fresh = true;
                offset += bytes.len() as u64;
                partial.extend_from_slice(&bytes);
                let mut frames = Vec::new();
                while let Some(newline) = partial.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = partial.drain(..=newline).collect();
                    let line = String::from_utf8_lossy(&line[..line.len() - 1]);
                    let Ok(record) = serde_json::from_str::<EventRecord>(&line) else {
                        continue;
                    };
                    if !cursor.wants(record.seq) {
                        continue;
                    }
                    cursor.observe(record.seq);
                    terminal |= matches!(
                        record.event,
                        RunEvent::RunCompleted { .. }
                            | RunEvent::RunFailed { .. }
                            | RunEvent::RunCancelled { .. }
                    );
                    frames.push(
                        serde_json::json!({
                            "op": "event",
                            "id": id,
                            "stream": "run",
                            "run_id": run_id,
                            "data": record,
                        })
                        .to_string(),
                    );
                }
                for frame in frames {
                    if tx.send(frame).await.is_err() {
                        return;
                    }
                }
            }
            if terminal && !fresh {
                if matches!(state.run_status(&run_id), Some(crate::RunStatus::Running)) {
                    terminal = false;
                } else {
                    let eof = serde_json::json!({ "op": "eof", "id": id, "stream": "run" });
                    let _ = tx.send(eof.to_string()).await;
                    return;
                }
            }
            tokio::time::sleep(RUN_POLL).await;
        }
    })
}

/// Emits one `snapshot` frame now, then another whenever the source changes.
fn spawn_snapshot(
    id: String,
    stream: &'static str,
    state: AppState,
    tx: mpsc::Sender<String>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last: Option<String> = None;
        loop {
            let data = match stream {
                "approvals" => serde_json::to_value(
                    state
                        .approvals
                        .as_ref()
                        .map(|broker| broker.pending())
                        .unwrap_or_default(),
                ),
                _ => serde_json::to_value(
                    state
                        .jobs
                        .as_ref()
                        .map(|jobs| jobs.list())
                        .unwrap_or_default(),
                ),
            }
            .expect("snapshot serializes");
            let json = data.to_string();
            if last.as_deref() != Some(&json) {
                let frame = serde_json::json!({
                    "op": "snapshot",
                    "id": id,
                    "stream": stream,
                    "data": data,
                });
                if tx.send(frame.to_string()).await.is_err() {
                    return;
                }
                last = Some(json);
            }
            tokio::time::sleep(SNAPSHOT_POLL).await;
        }
    })
}

fn parse_decision(frame: &ClientFrame) -> Result<Decision, String> {
    match frame.decision.as_deref() {
        Some("approved") => Ok(Decision::Approved),
        Some("approved_for_session") => Ok(Decision::ApprovedForSession),
        Some("denied") => Ok(Decision::Denied {
            reason: frame.reason.clone().unwrap_or_default(),
        }),
        Some(other) => Err(format!("unknown decision `{other}`")),
        None => Err("`decision` is required".to_owned()),
    }
}

fn resolve_ack(frame: &ClientFrame, state: &AppState) -> String {
    let approval_id = frame.approval_id.clone().unwrap_or_default();
    let outcome = parse_decision(frame).and_then(|decision| {
        let broker = state
            .approvals
            .as_ref()
            .ok_or_else(|| "approvals are not configured".to_owned())?;
        broker
            .resolve(&approval_id, decision, Approver::User)
            .map_err(|error| error.to_string())
    });
    let (ok, error) = match outcome {
        Ok(()) => (true, None),
        Err(error) => (false, Some(error)),
    };
    serde_json::json!({
        "op": "ack",
        "action": "resolve_approval",
        "ok": ok,
        "approval_id": approval_id,
        "error": error,
    })
    .to_string()
}

fn cancel_ack(frame: &ClientFrame, state: &AppState) -> String {
    let run_id = frame.run_id.clone().unwrap_or_default();
    let (ok, error) = if run_id.is_empty() {
        (false, Some("`run_id` is required".to_owned()))
    } else if state.run_status(&run_id).is_none() {
        (false, Some(format!("unknown run `{run_id}`")))
    } else {
        state.runner.cancel_run(&RunId(run_id.clone()));
        (true, None)
    };
    serde_json::json!({
        "op": "ack",
        "action": "cancel_run",
        "ok": ok,
        "run_id": run_id,
        "error": error,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream as StdTcpStream;
    use std::sync::Arc;

    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpStream;
    use tokio_tungstenite::tungstenite::Message as TM;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
    use zf_approval::{ApprovalBroker, ApprovalKind, ApprovalRequest};
    use zf_core::{Config, Event, EventRecord, RunId};
    use zf_jobs::JobManager;
    use zf_model::CompletionResponse;
    use zf_runtime::Runner;
    use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::ToolRegistry;

    use super::*;

    type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

    struct Harness {
        _dir: tempfile::TempDir,
        state: AppState,
        broker: Arc<ApprovalBroker>,
        port: u16,
    }

    async fn harness() -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(ApprovalBroker::new());
        let jobs = Arc::new(JobManager::new());
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(crate::CyclingFakeModel::new(vec![
                CompletionResponse::text("done"),
            ])),
            ToolRegistry::with_builtins(dir.path()).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let state = AppState::with_services(
            Arc::new(runner),
            event_log,
            Some(broker.clone()),
            Some(jobs),
            None,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = crate::build_router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Harness {
            _dir: dir,
            state,
            broker,
            port,
        }
    }

    async fn connect(h: &Harness, path: &str) -> Client {
        let url = format!("ws://127.0.0.1:{}{path}", h.port);
        let (mut client, _) = connect_async(url).await.unwrap();
        assert_eq!(recv_json(&mut client).await["op"], "ready");
        client
    }

    async fn send_json(client: &mut Client, value: serde_json::Value) {
        client.send(TM::text(value.to_string())).await.unwrap();
    }

    async fn recv_json(client: &mut Client) -> serde_json::Value {
        match client.next().await.unwrap().unwrap() {
            TM::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("expected text frame, got {other:?}"),
        }
    }

    fn raw_upgrade_status(port: u16, origin: &str) -> u16 {
        let mut stream = StdTcpStream::connect(("127.0.0.1", port)).unwrap();
        let request = format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {origin}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut buf = [0u8; 64];
        let n = stream.read(&mut buf).unwrap();
        String::from_utf8_lossy(&buf[..n])
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    fn approval(reason: &str) -> ApprovalRequest {
        ApprovalRequest::new(
            RunId::new(),
            ApprovalKind::ToolCall {
                name: "read_file".into(),
                args: serde_json::json!({}),
            },
            reason,
        )
    }

    #[tokio::test]
    async fn ready_ping_pong_and_remote_mux_alias() {
        let h = harness().await;
        let url = format!("ws://127.0.0.1:{}/api/remote.mux", h.port);
        let (mut client, _) = connect_async(url).await.unwrap();
        let ready = recv_json(&mut client).await;
        assert_eq!(ready["op"], "ready");
        assert_eq!(ready["protocol"], "zenforge-ws-mux/1");
        assert_eq!(
            ready["streams"],
            serde_json::json!(["run", "approvals", "jobs"])
        );

        send_json(&mut client, serde_json::json!({ "op": "ping" })).await;
        assert_eq!(recv_json(&mut client).await["op"], "pong");

        send_json(&mut client, serde_json::json!({ "op": "bogus" })).await;
        assert_eq!(recv_json(&mut client).await["op"], "error");

        client.send(TM::text("not json")).await.unwrap();
        assert_eq!(recv_json(&mut client).await["op"], "error");
    }

    #[tokio::test]
    async fn origin_fence_rejects_foreign_and_allows_loopback() {
        let h = harness().await;
        let port = h.port;
        let status =
            tokio::task::spawn_blocking(move || raw_upgrade_status(port, "https://evil.example"))
                .await
                .unwrap();
        assert_eq!(status, 403);

        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:8080".parse().unwrap());
        for allowed in [
            "http://127.0.0.1",
            "http://127.0.0.1:8080",
            "http://localhost:5173",
            "http://[::1]:3000",
        ] {
            headers.insert("origin", allowed.parse().unwrap());
            assert!(origin_trusted(&headers), "{allowed} should be trusted");
        }
        headers.remove("origin");
        assert!(origin_trusted(&headers));
    }

    #[tokio::test]
    async fn multiplexed_run_approvals_jobs_after_seq_and_unsubscribe() {
        let h = harness().await;
        let mut client = connect(&h, "/ws").await;

        send_json(
            &mut client,
            serde_json::json!({ "op": "subscribe", "id": "a1", "stream": "approvals" }),
        )
        .await;
        let snapshot = recv_json(&mut client).await;
        assert_eq!(snapshot["op"], "snapshot");
        assert_eq!(snapshot["id"], "a1");
        assert_eq!(snapshot["stream"], "approvals");
        assert_eq!(snapshot["data"], serde_json::json!([]));

        let _pending = h.broker.submit(approval("needs a human"));
        let update = recv_json(&mut client).await;
        assert_eq!(update["op"], "snapshot");
        assert_eq!(update["data"].as_array().unwrap().len(), 1);

        send_json(
            &mut client,
            serde_json::json!({ "op": "subscribe", "id": "j1", "stream": "jobs" }),
        )
        .await;
        let jobs = recv_json(&mut client).await;
        assert_eq!(jobs["id"], "j1");
        assert_eq!(jobs["stream"], "jobs");

        let run_id = RunId("run-1".into());
        for (seq, event) in [
            Event::RunStarted {
                run_id: run_id.clone(),
                prompt: "hi".into(),
            },
            Event::RunCompleted {
                content: "ok".into(),
            },
        ]
        .into_iter()
        .enumerate()
        {
            h.state
                .event_log
                .append(&run_id, &EventRecord::new(seq as u64, event))
                .await
                .unwrap();
        }
        send_json(&mut client, serde_json::json!({ "op": "subscribe", "id": "r1", "stream": "run", "run_id": "run-1", "after_seq": 0 })).await;
        let first = recv_json(&mut client).await;
        assert_eq!(first["op"], "event");
        assert_eq!(first["id"], "r1");
        assert_eq!(first["stream"], "run");
        assert_eq!(first["run_id"], "run-1");
        assert_eq!(first["data"]["seq"], 1);
        assert_eq!(first["data"]["type"], "run_completed");
        assert_eq!(recv_json(&mut client).await["op"], "eof");

        send_json(
            &mut client,
            serde_json::json!({ "op": "unsubscribe", "id": "a1" }),
        )
        .await;
        send_json(&mut client, serde_json::json!({ "op": "ping" })).await;
        assert_eq!(recv_json(&mut client).await["op"], "pong");
    }

    #[tokio::test]
    async fn resolve_approval_and_cancel_run_acks() {
        let h = harness().await;
        let mut client = connect(&h, "/ws").await;

        let request = approval("why");
        let _rx = h.broker.submit(request.clone());
        send_json(
            &mut client,
            serde_json::json!({ "op": "resolve_approval", "approval_id": request.id, "decision": "approved" }),
        )
        .await;
        let ack = recv_json(&mut client).await;
        assert_eq!(ack["op"], "ack");
        assert_eq!(ack["action"], "resolve_approval");
        assert_eq!(ack["ok"], true);
        assert_eq!(ack["approval_id"], request.id);
        assert!(h.broker.pending().is_empty());

        send_json(
            &mut client,
            serde_json::json!({ "op": "resolve_approval", "approval_id": "missing", "decision": "denied", "reason": "no" }),
        )
        .await;
        let ack = recv_json(&mut client).await;
        assert_eq!(ack["ok"], false);
        assert!(ack["error"].is_string());

        send_json(
            &mut client,
            serde_json::json!({ "op": "cancel_run", "run_id": "nope" }),
        )
        .await;
        let ack = recv_json(&mut client).await;
        assert_eq!(ack["action"], "cancel_run");
        assert_eq!(ack["ok"], false);

        let run_id = RunId::new();
        let _registration = h.state.runner.pre_register(&run_id);
        let state = h.state.clone();
        let id = run_id.0.clone();
        tokio::spawn(async move {
            let _ = crate::drive_run(state, run_id, "hi".into(), Vec::new()).await;
        });
        while h.state.run_status(&id).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        send_json(
            &mut client,
            serde_json::json!({ "op": "cancel_run", "run_id": id }),
        )
        .await;
        let ack = recv_json(&mut client).await;
        assert_eq!(ack["action"], "cancel_run");
        assert_eq!(ack["ok"], true);
    }
}
