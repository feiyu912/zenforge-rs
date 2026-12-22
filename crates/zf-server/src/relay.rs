//! Outbound relay client and `/config/relay` handlers.
//!
//! Desktop instances dial out to a Cloudflare Worker Relay over an outbound
//! WebSocket (`wss://<relay>/host/<host_id>?secret=<host_secret>`) so mobile
//! apps can reach the local `zf-server` without inbound firewall/VPN rules.
//! The persisted document is `<data-dir>/relay-config.json` (mode `0600` on
//! Unix); `GET /config/relay` never returns `host_secret`.
//!
//! Wire protocol (JSON text frames):
//! - client -> relay: `ping`; relay answers `pong`. The DO hibernation API may
//!   answer this itself, so the client only needs to send pings.
//! - relay -> client: `http_req` `{ id, method, path, headers, body_b64 }`.
//!   The response is `http_res` `{ id, status, headers, body_b64 }`, or for
//!   `text/event-stream` a `http_stream_start` / `http_stream_chunk` sequence
//!   ending in `http_stream_end`.
//! - relay -> client: `ws_open` / `ws_msg` / `ws_close` bridge a public
//!   WebSocket to `ws://127.0.0.1:<local_port><path>`.
//! - client -> relay: `ws_opened` / `ws_data` / `ws_closed`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::AppState;

/// File name of the persisted relay configuration inside the data dir.
pub const RELAY_CONFIG_FILE: &str = "relay-config.json";
/// Relay base URL used when the persisted config leaves `relay_url` blank.
pub const DEFAULT_RELAY_URL: &str = "https://zenforge-relay.woixuexi1314.workers.dev";
/// How often the connected client sends an application-level `ping`.
const PING_INTERVAL: Duration = Duration::from_secs(20);
/// First reconnect delay after a disconnect; doubles up to `MAX_BACKOFF`.
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// One connected outbound relay WebSocket.
type RelaySocket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

/// Builds the rustls client config anchored on the Mozilla webpki roots.
#[allow(deprecated)] // ring is the only enabled provider; no PQ provider is available here
fn relay_tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("ring provider supports default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth(),
    )
}

/// Dials the relay, using an explicit rustls connector so `wss://` verifies
/// against the bundled webpki roots instead of relying on system certs.
async fn connect_relay(
    url: &str,
) -> tokio_tungstenite::tungstenite::Result<(
    RelaySocket,
    tokio_tungstenite::tungstenite::handshake::client::Response,
)> {
    tokio_tungstenite::connect_async_tls_with_config(
        url,
        None,
        false,
        Some(tokio_tungstenite::Connector::Rustls(relay_tls_config())),
    )
    .await
}

/// Persisted relay settings. `host_secret` is never echoed by the HTTP API.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub relay_url: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub host_secret: String,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: DEFAULT_RELAY_URL.to_string(),
            host_id: random_host_id(),
            host_secret: random_secret(),
        }
    }
}

impl RelayConfig {
    /// Fills any missing generated identity with a fresh random value.
    fn ensure_identity(&mut self) {
        if self.host_id.trim().is_empty() {
            self.host_id = random_host_id();
        }
        if self.host_secret.trim().is_empty() {
            self.host_secret = random_secret();
        }
        self.relay_url = self.relay_url.trim().trim_end_matches('/').to_string();
        if self.relay_url.is_empty() {
            self.relay_url = DEFAULT_RELAY_URL.to_string();
        }
    }
}

/// Redacted view served by `GET`/`POST /config/relay` (no `host_secret`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RelayConfigView {
    pub enabled: bool,
    pub relay_url: String,
    pub host_id: String,
    pub public_url: Option<String>,
    pub state: String,
    pub last_error: Option<String>,
}

/// Body of `POST /config/relay`; omitted fields keep their stored values.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RelayConfigRequest {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub relay_url: Option<String>,
}

/// Live connection state reported in `state`: `disabled`, `connecting`,
/// `connected` or `error`.
#[derive(Clone, Debug)]
struct RuntimeState {
    state: String,
    last_error: Option<String>,
    connected_since: Option<DateTime<Utc>>,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            state: "disabled".to_string(),
            last_error: None,
            connected_since: None,
        }
    }
}

/// Holds the relay configuration, live connection state and the wake-up
/// signal that restarts the background loop whenever settings change.
pub struct RelayManager {
    path: PathBuf,
    config: Mutex<RelayConfig>,
    runtime: Mutex<RuntimeState>,
    /// Bumped by `apply_update`; the session loop compares it to its own
    /// generation to stop stale stream/WS work once settings change.
    generation: AtomicU64,
    /// Wakes the idle loop (disabled/backoff) to re-evaluate its config.
    notify: Notify,
    /// Signals the active session to tear down its socket and redial.
    refresh: Notify,
    /// Live relayed WebSocket sessions keyed by the relay's connection id
    /// (`cid`), used to fan incoming `ws_msg` / `ws_close` frames into the
    /// local bridge task.
    ws_sessions: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<WsCommand>>>>,
}

/// Command pushed into a local WebSocket bridge from an incoming relay frame.
enum WsCommand {
    Msg { data: String, binary: bool },
    Close { code: Option<u16>, reason: String },
}

impl RelayManager {
    /// Loads `<data-dir>/relay-config.json`, creating and persisting a fresh
    /// identity on first run.
    pub fn open(data_dir: impl Into<PathBuf>) -> std::io::Result<Arc<Self>> {
        let data_dir = data_dir.into();
        let path = if data_dir.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            data_dir.join(RELAY_CONFIG_FILE)
        };
        let config = if path.as_os_str().is_empty() {
            RelayConfig::default()
        } else {
            match std::fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<RelayConfig>(&bytes) {
                    Ok(mut saved) => {
                        saved.ensure_identity();
                        saved
                    }
                    Err(_) => RelayConfig::default(),
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    RelayConfig::default()
                }
                Err(error) => return Err(error),
            }
        };
        let mut config = config;
        config.ensure_identity();
        let manager = Arc::new(Self {
            path,
            config: Mutex::new(config),
            runtime: Mutex::new(RuntimeState::default()),
            generation: AtomicU64::new(0),
            notify: Notify::new(),
            refresh: Notify::new(),
            ws_sessions: Arc::new(Mutex::new(HashMap::new())),
        });
        manager.persist()?;
        Ok(manager)
    }

    fn persist(&self) -> std::io::Result<()> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        let bytes =
            serde_json::to_vec_pretty(&*self.lock_config()).map_err(std::io::Error::other)?;
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        write_private_file(&tmp, &bytes)?;
        std::fs::rename(&tmp, &self.path)
    }

    fn lock_config(&self) -> std::sync::MutexGuard<'_, RelayConfig> {
        self.config.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_runtime(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        self.runtime.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Public URL mobile apps use to reach this host via the relay.
    pub fn public_url(&self) -> Option<String> {
        let config = self.lock_config();
        if config.enabled && !config.relay_url.is_empty() {
            Some(format!(
                "{}/r/{}/",
                config.relay_url.trim_end_matches('/'),
                config.host_id
            ))
        } else {
            None
        }
    }

    /// Redacted snapshot for HTTP responses.
    pub fn view(&self) -> RelayConfigView {
        let config = self.lock_config();
        let runtime = self.lock_runtime();
        let public_url = if config.enabled && !config.relay_url.is_empty() {
            Some(format!(
                "{}/r/{}/",
                config.relay_url.trim_end_matches('/'),
                config.host_id
            ))
        } else {
            None
        };
        RelayConfigView {
            enabled: config.enabled,
            relay_url: config.relay_url.clone(),
            host_id: config.host_id.clone(),
            public_url,
            state: if runtime.state.is_empty() {
                "disabled".to_string()
            } else {
                runtime.state.clone()
            },
            last_error: runtime.last_error.clone(),
        }
    }

    /// Applies a `POST /config/relay` update, persists it and wakes the
    /// background loop so the connection reflects the new settings promptly.
    pub async fn apply_update(
        &self,
        request: &RelayConfigRequest,
    ) -> Result<RelayConfigView, String> {
        if let Some(enabled) = request.enabled {
            let mut runtime = self.lock_runtime();
            if !enabled {
                runtime.state = "disabled".to_string();
                runtime.last_error = None;
                runtime.connected_since = None;
            }
        }
        let relay_url = match request.relay_url.as_deref().map(str::trim) {
            Some("") => String::new(),
            Some(value) => {
                let parsed = reqwest::Url::parse(value)
                    .map_err(|_| format!("relay_url `{value}` is not a valid URL"))?;
                if parsed.scheme() != "http" && parsed.scheme() != "https" {
                    return Err(format!("relay_url must use http or https: {value}"));
                }
                value.trim_end_matches('/').to_string()
            }
            None => self.lock_config().relay_url.clone(),
        };
        {
            let mut config = self.lock_config();
            if let Some(enabled) = request.enabled {
                config.enabled = enabled;
            }
            config.relay_url = relay_url;
        }
        self.persist().map_err(|error| error.to_string())?;
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_waiters();
        self.refresh.notify_waiters();
        Ok(self.view())
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Resolves the WebSocket URL for the current config, or `None` when the
    /// relay is disabled / unconfigured.
    fn dial_url(&self) -> Option<String> {
        let config = self.lock_config();
        if !config.enabled || config.relay_url.trim().is_empty() {
            return None;
        }
        Some(relay_ws_url(
            &config.relay_url,
            &config.host_id,
            &config.host_secret,
        ))
    }

    /// Spawns the persistent outbound relay loop: maintains one connection,
    /// reconnects with exponential backoff, and restarts immediately when
    /// `POST /config/relay` changes settings.
    pub fn spawn_loop(self: &Arc<Self>, local_port: u16) -> tokio::task::JoinHandle<()> {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            let mut backoff = INITIAL_BACKOFF;
            loop {
                let Some(url) = manager.dial_url() else {
                    manager.set_state("disabled", None);
                    manager.notify.notified().await;
                    backoff = INITIAL_BACKOFF;
                    continue;
                };
                manager.set_state("connecting", None);
                let generation = manager.generation();
                match connect_relay(&url).await {
                    Ok((socket, _)) => {
                        backoff = INITIAL_BACKOFF;
                        manager.set_state("connected", None);
                        let reason = Arc::clone(&manager)
                            .run_session(socket, local_port, &client, generation)
                            .await;
                        if manager.generation() != generation {
                            // Settings changed: reconnect immediately (or go
                            // disabled) instead of backing off.
                            backoff = INITIAL_BACKOFF;
                            continue;
                        }
                        manager.set_state("error", Some(reason));
                    }
                    Err(error) => {
                        if manager.generation() != generation {
                            backoff = INITIAL_BACKOFF;
                            continue;
                        }
                        manager.set_state("error", Some(error.to_string()));
                    }
                }
                tokio::select! {
                    _ = manager.notify.notified() => {
                        backoff = INITIAL_BACKOFF;
                    }
                    _ = tokio::time::sleep(backoff) => {
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                    }
                }
            }
        })
    }

    fn set_state(&self, state: &str, error: Option<String>) {
        let mut runtime = self.lock_runtime();
        runtime.state = state.to_string();
        runtime.last_error = error;
        runtime.connected_since = (state == "connected").then(Utc::now);
    }

    /// Drives one connected socket until it errors, a settings update asks
    /// the loop to redial, or the remote closes it. Returns the reason the
    /// session ended.
    async fn run_session(
        self: Arc<Self>,
        socket: RelaySocket,
        local_port: u16,
        client: &reqwest::Client,
        generation: u64,
    ) -> String {
        let (mut write, mut read) = socket.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let writer = tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                if write.send(message).await.is_err() {
                    break;
                }
            }
        });

        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await;
        let reason = loop {
            tokio::select! {
                _ = self.refresh.notified() => break "relay settings changed".to_string(),
                _ = ping.tick() => {
                    if tx.send(Message::text("ping")).is_err() {
                        break "relay writer closed".to_string();
                    }
                }
                frame = read.next() => {
                    match frame {
                        Some(Ok(Message::Text(text))) => {
                            self.handle_text(&tx, local_port, client, text.as_str(), generation);
                        }
                        Some(Ok(Message::Binary(_))) | Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = tx.send(Message::Pong(payload));
                        }
                        Some(Ok(Message::Close(_))) | None => break "relay closed the connection".to_string(),
                        Some(Err(error)) => break error.to_string(),
                    }
                }
            }
        };
        drop(tx);
        let _ = writer.await;
        reason
    }

    fn handle_text(
        &self,
        tx: &mpsc::UnboundedSender<Message>,
        local_port: u16,
        client: &reqwest::Client,
        text: &str,
        generation: u64,
    ) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        let kind = value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        match kind {
            "http_req" => {
                let Ok(request) = serde_json::from_value::<ProxyHttpRequest>(value) else {
                    return;
                };
                let tx = tx.clone();
                let client = client.clone();
                if is_stream_request(&request) {
                    tokio::spawn(async move {
                        proxy_stream(tx, client, local_port, request).await;
                    });
                } else {
                    tokio::spawn(async move {
                        let frames = proxy_http_once(&client, local_port, &request).await;
                        let _ = tx.send(Message::text(frames));
                    });
                }
            }
            "ws_open" => {
                if let Ok(open) = serde_json::from_value::<WsOpen>(value) {
                    if self.generation() == generation {
                        let tx = tx.clone();
                        let sessions = Arc::clone(&self.ws_sessions);
                        let (command_tx, command_rx) = mpsc::unbounded_channel::<WsCommand>();
                        sessions
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(open.cid.clone(), command_tx);
                        tokio::spawn(async move {
                            bridge_ws(tx, sessions, local_port, open, command_rx).await;
                        });
                    } else {
                        let cid = open.cid;
                        send_ws_open_error(tx, &cid, "relay settings changed");
                    }
                }
            }
            "ws_msg" => {
                if let Ok(message) = serde_json::from_value::<WsFrame>(value) {
                    self.ws_deliver(&message);
                }
            }
            "ws_close" => {
                if let Ok(message) = serde_json::from_value::<WsFrame>(value) {
                    self.ws_deliver(&message);
                }
            }
            _ => {}
        }
    }

    /// Routes an incoming relay `ws_msg` / `ws_close` to the local bridge for
    /// its connection id.
    fn ws_deliver(&self, message: &WsFrame) {
        let sender = self
            .ws_sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&message.cid)
            .cloned();
        let Some(sender) = sender else {
            return;
        };
        let command = if message.kind == "ws_close" {
            WsCommand::Close {
                code: message.code,
                reason: message.reason.clone().unwrap_or_default(),
            }
        } else {
            WsCommand::Msg {
                data: message.data.clone().unwrap_or_default(),
                binary: message.binary,
            }
        };
        let _ = sender.send(command);
    }
}

/// Request frame from the relay for one proxied HTTP call.
#[derive(Debug, Deserialize)]
struct ProxyHttpRequest {
    id: String,
    method: String,
    path: String,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    body_b64: Option<String>,
}

/// Response frame for a buffered HTTP proxy result.
#[derive(Debug, Serialize)]
struct ProxyHttpResponse {
    #[serde(rename = "type")]
    kind: &'static str,
    id: String,
    status: u16,
    headers: HashMap<String, String>,
    body_b64: String,
}

/// First frame of a streaming (SSE) proxy response.
#[derive(Debug, Serialize)]
struct ProxyStreamStart {
    #[serde(rename = "type")]
    kind: &'static str,
    id: String,
    status: u16,
    headers: HashMap<String, String>,
}

/// One chunk of a streaming (SSE) proxy response.
#[derive(Debug, Serialize)]
struct ProxyStreamChunk {
    #[serde(rename = "type")]
    kind: &'static str,
    id: String,
    chunk_b64: String,
}

/// Terminal frame of a streaming (SSE) proxy response.
#[derive(Debug, Serialize)]
struct ProxyStreamEnd {
    #[serde(rename = "type")]
    kind: &'static str,
    id: String,
}

/// Incoming `ws_open` frame from the relay.
#[derive(Debug, Deserialize)]
struct WsOpen {
    cid: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    headers: HashMap<String, String>,
}

/// Incoming `ws_msg` / `ws_close` frame from the relay.
#[derive(Debug, Deserialize)]
struct WsFrame {
    #[serde(rename = "type", default)]
    kind: String,
    cid: String,
    #[serde(default)]
    data: Option<String>,
    #[serde(default)]
    binary: bool,
    #[serde(default)]
    code: Option<u16>,
    #[serde(default)]
    reason: Option<String>,
}

/// Outgoing `ws_msg` / `ws_close` / `ws_open_error` frame to the relay.
#[derive(Debug, Serialize)]
struct OutWsFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    cid: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    binary: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

/// Whether a request is expected to answer with an SSE stream. The relay can
/// ask for streaming explicitly; otherwise this is sniffed on the response
/// content type, so this flag is a hint for the request headers.
fn is_stream_request(request: &ProxyHttpRequest) -> bool {
    request.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("accept")
            && value.to_ascii_lowercase().contains("text/event-stream")
    })
}

/// Builds the local URL + reqwest request for a relayed HTTP call.
fn build_local_request(
    client: &reqwest::Client,
    local_port: u16,
    request: &ProxyHttpRequest,
) -> reqwest::RequestBuilder {
    let path = if request.path.starts_with('/') {
        request.path.clone()
    } else {
        format!("/{}", request.path)
    };
    let url = format!("http://127.0.0.1:{local_port}{path}");
    let method = Method::from_bytes(request.method.as_bytes()).unwrap_or(Method::GET);
    let body = request
        .body_b64
        .as_deref()
        .and_then(|encoded| BASE64.decode(encoded).ok())
        .unwrap_or_default();
    let mut builder = client.request(method, &url).body(body);
    for (name, value) in &request.headers {
        if !is_hop_by_hop(name) {
            builder = builder.header(name.as_str(), value.as_str());
        }
    }
    builder
}

/// Proxies one relayed HTTP call that expects a buffered response; returns
/// one serialized `http_res` frame (or a `502` on transport failure).
async fn proxy_http_once(
    client: &reqwest::Client,
    local_port: u16,
    request: &ProxyHttpRequest,
) -> String {
    let response = match build_local_request(client, local_port, request)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return error_response_json(&request.id, &error.to_string()),
    };
    let status = response.status().as_u16();
    let headers = collect_headers(response.headers());
    let body = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(error) => return error_response_json(&request.id, &error.to_string()),
    };
    let frame = ProxyHttpResponse {
        kind: "http_res",
        id: request.id.clone(),
        status,
        headers,
        body_b64: BASE64.encode(&body),
    };
    serde_json::to_string(&frame).expect("response frame serializes")
}

/// Proxies one relayed HTTP call, streaming the body as `http_stream_*`
/// frames when the local response is `text/event-stream`, else sending a
/// single buffered `http_res`.
async fn proxy_stream(
    tx: mpsc::UnboundedSender<Message>,
    client: reqwest::Client,
    local_port: u16,
    request: ProxyHttpRequest,
) {
    let mut response = match build_local_request(&client, local_port, &request)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            let _ = tx.send(Message::text(error_response_json(
                &request.id,
                &error.to_string(),
            )));
            return;
        }
    };
    let status = response.status().as_u16();
    let headers = collect_headers(response.headers());
    let is_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    if !is_stream {
        let body = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = tx.send(Message::text(error_response_json(
                    &request.id,
                    &error.to_string(),
                )));
                return;
            }
        };
        let frame = ProxyHttpResponse {
            kind: "http_res",
            id: request.id,
            status,
            headers,
            body_b64: BASE64.encode(&body),
        };
        let _ = tx.send(Message::text(
            serde_json::to_string(&frame).expect("response frame serializes"),
        ));
        return;
    }
    let start = ProxyStreamStart {
        kind: "http_stream_start",
        id: request.id.clone(),
        status,
        headers,
    };
    if tx
        .send(Message::text(
            serde_json::to_string(&start).expect("stream start serializes"),
        ))
        .is_err()
    {
        return;
    }
    loop {
        match response.chunk().await {
            Ok(Some(bytes)) => {
                let frame = ProxyStreamChunk {
                    kind: "http_stream_chunk",
                    id: request.id.clone(),
                    chunk_b64: BASE64.encode(&bytes),
                };
                if tx
                    .send(Message::text(
                        serde_json::to_string(&frame).expect("stream chunk serializes"),
                    ))
                    .is_err()
                {
                    return;
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    let end = ProxyStreamEnd {
        kind: "http_stream_end",
        id: request.id.clone(),
    };
    let _ = tx.send(Message::text(
        serde_json::to_string(&end).expect("stream end serializes"),
    ));
}

/// Bridges one relayed WebSocket to the local server's `/ws` endpoint.
async fn bridge_ws(
    tx: mpsc::UnboundedSender<Message>,
    sessions: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<WsCommand>>>>,
    local_port: u16,
    open: WsOpen,
    mut command_rx: mpsc::UnboundedReceiver<WsCommand>,
) {
    let path = if open.path.starts_with('/') {
        open.path.clone()
    } else {
        format!("/{}", open.path)
    };
    let url = format!("ws://127.0.0.1:{local_port}{path}");
    let mut request =
        match tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
            url.as_str(),
        ) {
            Ok(request) => request,
            Err(error) => {
                sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&open.cid);
                send_ws_open_error(&tx, &open.cid, &error.to_string());
                return;
            }
        };
    for (name, value) in &open.headers {
        if forwardable_request_header(name)
            && let (Ok(header_name), Ok(header_value)) = (
                tokio_tungstenite::tungstenite::http::HeaderName::try_from(name.as_str()),
                tokio_tungstenite::tungstenite::http::HeaderValue::try_from(value.as_str()),
            )
        {
            request.headers_mut().insert(header_name, header_value);
        }
    }
    let (mut local, _) = match tokio_tungstenite::connect_async(request).await {
        Ok(pair) => pair,
        Err(error) => {
            sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&open.cid);
            send_ws_open_error(&tx, &open.cid, &error.to_string());
            return;
        }
    };

    let cid = open.cid.clone();
    loop {
        tokio::select! {
            command = command_rx.recv() => {
                let Some(command) = command else { break };
                match command {
                    WsCommand::Msg { data, binary } => {
                        let message = if binary {
                            match BASE64.decode(data.as_bytes()) {
                                Ok(bytes) => Message::Binary(bytes.into()),
                                Err(_) => continue,
                            }
                        } else {
                            Message::text(data)
                        };
                        if local.send(message).await.is_err() {
                            break;
                        }
                    }
                    WsCommand::Close { code, reason } => {
                        let _ = local
                            .close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                code: code.unwrap_or(1000).into(),
                                reason: reason.into(),
                            }))
                            .await;
                        break;
                    }
                }
            }
            frame = local.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => {
                        send_ws_out(&tx, &cid, "ws_msg", Some(text.to_string()), Some(false), None, None);
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        send_ws_out(&tx, &cid, "ws_msg", Some(BASE64.encode(&bytes)), Some(true), None, None);
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = local.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Close(close))) => {
                        let code = close.as_ref().map(|frame| u16::from(frame.code));
                        let reason = close
                            .as_ref()
                            .map(|frame| frame.reason.to_string())
                            .unwrap_or_default();
                        send_ws_out(&tx, &cid, "ws_close", None, None, code, Some(reason.as_str()));
                        break;
                    }
                    Some(Err(_)) | None => break,
                }
            }
        }
    }

    sessions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&cid);
    send_ws_out(
        &tx,
        &cid,
        "ws_close",
        None,
        None,
        Some(1000),
        Some("local closed"),
    );
}

/// Whether a header from the relay should be forwarded to the local server.
fn forwardable_request_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !is_hop_by_hop(&lower)
        && !matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "upgrade"
                | "sec-websocket-key"
                | "sec-websocket-version"
                | "sec-websocket-extensions"
                | "sec-websocket-protocol"
        )
}

/// Sends a `ws_msg` / `ws_close` frame upstream to the relay.
#[allow(clippy::too_many_arguments)]
fn send_ws_out(
    tx: &mpsc::UnboundedSender<Message>,
    cid: &str,
    kind: &'static str,
    data: Option<String>,
    binary: Option<bool>,
    code: Option<u16>,
    reason: Option<&str>,
) {
    let frame = OutWsFrame {
        kind,
        cid,
        data,
        binary,
        code,
        reason,
        error: None,
    };
    if let Ok(json) = serde_json::to_string(&frame) {
        let _ = tx.send(Message::text(json));
    }
}

/// Reports that a relayed WebSocket could not be opened locally.
fn send_ws_open_error(tx: &mpsc::UnboundedSender<Message>, cid: &str, error: &str) {
    let frame = OutWsFrame {
        kind: "ws_open_error",
        cid,
        data: None,
        binary: None,
        code: None,
        reason: None,
        error: Some(error),
    };
    if let Ok(json) = serde_json::to_string(&frame) {
        let _ = tx.send(Message::text(json));
    }
}

fn error_response_json(id: &str, message: &str) -> String {
    let frame = ProxyHttpResponse {
        kind: "http_res",
        id: id.to_string(),
        status: StatusCode::BAD_GATEWAY.as_u16(),
        headers: HashMap::from([("content-type".to_string(), "text/plain".to_string())]),
        body_b64: BASE64.encode(message.as_bytes()),
    };
    serde_json::to_string(&frame).expect("error frame serializes")
}

/// Collects response headers into a lowercase name -> value map, skipping
/// hop-by-hop headers that should not cross the relay.
fn collect_headers(headers: &reqwest::header::HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (name, value) in headers {
        let name = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop(&name) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            out.insert(name, value.to_string());
        }
    }
    out
}

fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "upgrade"
            | "proxy-connection"
            | "te"
            | "trailer"
    )
}

/// Converts an `http(s)` relay base URL into its outbound WebSocket URL
/// with the host path and secret query, e.g.
/// `https://relay.x` -> `wss://relay.x/host/<id>?secret=<secret>`.
fn relay_ws_url(relay_url: &str, host_id: &str, host_secret: &str) -> String {
    let trimmed = relay_url.trim().trim_end_matches('/');
    let base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else if trimmed.is_empty() {
        return String::new();
    } else {
        format!("wss://{trimmed}")
    };
    format!("{base}/host/{host_id}?secret={host_secret}")
}

/// Random short host id: `zf_<12 hex>`.
fn random_host_id() -> String {
    let bytes = Uuid::now_v7();
    let hex: String = bytes
        .as_bytes()
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("zf_{hex}")
}

/// 32-byte random secret encoded as lowercase hex.
fn random_secret() -> String {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(a.as_bytes());
    bytes.extend_from_slice(b.as_bytes());
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::fs::PermissionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// `GET /config/relay`
pub async fn get_relay_config(State(state): State<AppState>) -> Response {
    let Some(relay) = state.relay.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "relay is not configured" })),
        )
            .into_response();
    };
    Json(relay.view()).into_response()
}

/// `POST /config/relay`
pub async fn update_relay_config(
    State(state): State<AppState>,
    Json(body): Json<RelayConfigRequest>,
) -> Response {
    let Some(relay) = state.relay.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "relay is not configured" })),
        )
            .into_response();
    };
    match relay.apply_update(&body).await {
        Ok(view) => Json(view).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_generates_and_persists_host_identity() {
        let dir = tempfile::tempdir().unwrap();
        let manager = RelayManager::open(dir.path()).unwrap();
        let config = manager.lock_config().clone();
        assert!(config.host_id.starts_with("zf_"));
        assert_eq!(config.host_id.len(), "zf_".len() + 12);
        assert_eq!(config.host_secret.len(), 64);
        assert!(!config.enabled);
        assert_eq!(config.relay_url, DEFAULT_RELAY_URL);

        // Persisted to disk and reloaded identically.
        let saved: RelayConfig =
            serde_json::from_slice(&std::fs::read(dir.path().join(RELAY_CONFIG_FILE)).unwrap())
                .unwrap();
        assert_eq!(saved.host_id, config.host_id);
        assert_eq!(saved.host_secret, config.host_secret);

        let reopened = RelayManager::open(dir.path()).unwrap();
        assert_eq!(reopened.lock_config().host_id, config.host_id);
    }

    #[test]
    fn view_redacts_host_secret_and_formats_public_url() {
        let dir = tempfile::tempdir().unwrap();
        let manager = RelayManager::open(dir.path()).unwrap();
        let secret = manager.lock_config().host_secret.clone();
        {
            let mut config = manager.lock_config();
            config.enabled = true;
            config.relay_url = "https://relay.example/".to_string();
        }
        let view = manager.view();
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains(&secret), "view leaked host_secret: {json}");
        assert!(!json.contains("host_secret"));
        let host_id = manager.lock_config().host_id.clone();
        assert_eq!(
            view.public_url.as_deref(),
            Some(format!("https://relay.example/r/{host_id}/").as_str())
        );
        assert_eq!(
            manager.public_url(),
            Some(format!("https://relay.example/r/{host_id}/"))
        );
    }

    #[test]
    fn missing_identity_is_filled_on_load() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(RELAY_CONFIG_FILE),
            r#"{"enabled":true,"relay_url":"https://relay.example","host_id":"","host_secret":""}"#,
        )
        .unwrap();
        let manager = RelayManager::open(dir.path()).unwrap();
        let config = manager.lock_config().clone();
        assert!(config.enabled);
        assert_eq!(config.relay_url, "https://relay.example");
        assert!(config.host_id.starts_with("zf_"));
        assert_eq!(config.host_secret.len(), 64);
    }

    #[test]
    fn public_url_is_none_when_disabled_or_unconfigured() {
        let dir = tempfile::tempdir().unwrap();
        let manager = RelayManager::open(dir.path()).unwrap();
        assert!(manager.public_url().is_none());
        manager.lock_config().enabled = true;
        assert!(manager.public_url().is_some());
        manager.lock_config().enabled = false;
        assert!(manager.public_url().is_none());
        manager.lock_config().enabled = true;
        manager.lock_config().relay_url = String::new();
        assert!(manager.public_url().is_none());
    }

    #[test]
    fn blank_relay_url_defaults_to_public_relay() {
        let dir = tempfile::tempdir().unwrap();
        let manager = RelayManager::open(dir.path()).unwrap();
        let host_id = manager.lock_config().host_id.clone();
        manager.lock_config().enabled = true;
        manager.lock_config().relay_url = String::new();
        manager.lock_config().ensure_identity();
        assert_eq!(
            manager.public_url(),
            Some(format!("{DEFAULT_RELAY_URL}/r/{host_id}/"))
        );
        let mut config = RelayConfig {
            relay_url: "   ".to_string(),
            ..Default::default()
        };
        config.ensure_identity();
        assert_eq!(config.relay_url, DEFAULT_RELAY_URL);
    }

    #[test]
    fn relay_ws_url_converts_scheme_and_appends_host_path() {
        assert_eq!(
            relay_ws_url(
                "https://relay.example.workers.dev/",
                "zf_abc123",
                "secret123"
            ),
            "wss://relay.example.workers.dev/host/zf_abc123?secret=secret123"
        );
        assert_eq!(
            relay_ws_url("http://127.0.0.1:8787", "zf_abc", "s"),
            "ws://127.0.0.1:8787/host/zf_abc?secret=s"
        );
        assert_eq!(
            relay_ws_url("wss://relay.example", "zf_abc", "s"),
            "wss://relay.example/host/zf_abc?secret=s"
        );
        assert_eq!(relay_ws_url("", "zf_abc", "s"), "");
    }

    #[test]
    fn hop_by_hop_headers_are_filtered() {
        assert!(is_hop_by_hop("Connection"));
        assert!(is_hop_by_hop("transfer-encoding"));
        assert!(!is_hop_by_hop("content-type"));
        assert!(!is_hop_by_hop("authorization"));
    }
}
