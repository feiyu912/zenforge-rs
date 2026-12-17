//! Device pairing and bearer-token auth for the server.
//!
//! Paired devices live in `<data-dir>/devices.json` (mode `0600`) and store
//! only `sha256(token)` hex. The plaintext token is returned once by
//! `POST /pairing/complete`. Pairing codes are in-memory, single-use,
//! 6-digit numeric and expire after five minutes.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, Path as UrlPath, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::AppState;

/// File name of the paired-device table inside the data dir.
pub const DEVICES_FILE: &str = "devices.json";
/// Lifetime of one pairing code.
pub const PAIRING_TTL: Duration = Duration::minutes(5);

/// One paired device; `token_hash` is hex `sha256(token)` and is never
/// returned to clients (`Device::view` strips it).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub token_hash: String,
    pub created_at: DateTime<Utc>,
}

impl Device {
    fn view(&self) -> serde_json::Value {
        serde_json::json!({ "id": self.id, "name": self.name, "created_at": self.created_at })
    }
}

/// Paired devices persisted at `<data-dir>/devices.json` plus in-memory
/// pairing challenges. Cheap to clone; clones share the same tables.
#[derive(Clone)]
pub struct DeviceStore {
    devices: Arc<RwLock<BTreeMap<String, Device>>>,
    challenges: Arc<RwLock<BTreeMap<String, DateTime<Utc>>>>,
    path: PathBuf,
}

impl DeviceStore {
    /// Opens the store under `data_dir`; a missing file starts empty.
    pub fn open(data_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = data_dir.into().join(DEVICES_FILE);
        let devices = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                std::io::Error::new(
                    ErrorKind::InvalidData,
                    format!("parse {}: {error}", path.display()),
                )
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        Ok(Self::new(devices, path))
    }

    /// Empty, in-memory store for tests and unconfigured servers.
    pub fn in_memory() -> Self {
        Self::new(BTreeMap::new(), PathBuf::new())
    }

    fn new(devices: BTreeMap<String, Device>, path: PathBuf) -> Self {
        Self {
            devices: Arc::new(RwLock::new(devices)),
            challenges: Arc::new(RwLock::new(BTreeMap::new())),
            path,
        }
    }

    /// True when `token` matches a paired device.
    pub fn is_authorized(&self, token: &str) -> bool {
        let hash = hash_token(token);
        let devices = self.devices.read().unwrap_or_else(PoisonError::into_inner);
        devices.values().any(|device| device.token_hash == hash)
    }

    /// Issues a fresh 6-digit code valid for [`PAIRING_TTL`], replacing any
    /// pending code.
    pub fn start_pairing(&self) -> (String, DateTime<Utc>) {
        let code = format!("{:06}", pair_code());
        let expires_at = Utc::now() + PAIRING_TTL;
        let mut challenges = self
            .challenges
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        challenges.retain(|_, expiry| *expiry > Utc::now());
        challenges.insert(code.clone(), expires_at);
        (code, expires_at)
    }

    /// Consumes `code` (unknown, expired and reused codes fail), records a
    /// new device and returns `(device, plaintext_token)`.
    pub fn complete_pairing(&self, code: &str, name: &str) -> Result<(Device, String), StatusCode> {
        let mut challenges = self
            .challenges
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        match challenges.remove(code) {
            Some(expires_at) if expires_at > Utc::now() => {}
            _ => return Err(StatusCode::UNAUTHORIZED),
        }
        let token = new_token();
        let name = name.trim();
        let device = Device {
            id: Uuid::now_v7().to_string(),
            name: if name.is_empty() { "Device" } else { name }.to_string(),
            token_hash: hash_token(&token),
            created_at: Utc::now(),
        };
        let mut devices = self.devices.write().unwrap_or_else(PoisonError::into_inner);
        devices.insert(device.id.clone(), device.clone());
        if persist(&self.path, &devices).is_err() {
            devices.remove(&device.id);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Ok((device, token))
    }

    /// Every paired device.
    pub fn list(&self) -> Vec<Device> {
        let devices = self.devices.read().unwrap_or_else(PoisonError::into_inner);
        devices.values().cloned().collect()
    }

    /// Removes `id` and persists immediately; `false` when unknown or when
    /// the write fails (the in-memory table rolls back).
    pub fn revoke(&self, id: &str) -> bool {
        let mut devices = self.devices.write().unwrap_or_else(PoisonError::into_inner);
        let Some(removed) = devices.remove(id) else {
            return false;
        };
        if persist(&self.path, &devices).is_err() {
            devices.insert(removed.id.clone(), removed);
            return false;
        }
        true
    }
}

/// Hex `sha256(token)`.
fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A 6-digit numeric code from wall-clock nanos mixed with UUID entropy.
fn pair_code() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let mut mixed = nanos;
    for (shift, byte) in Uuid::now_v7().as_bytes()[..8].iter().enumerate() {
        mixed ^= u64::from(*byte) << (shift * 8);
    }
    (mixed % 1_000_000) as u32
}

/// 128 bits of bearer-token entropy as 32 hex bytes.
fn new_token() -> String {
    format!("{}{}", Uuid::now_v7().simple(), Uuid::now_v7().simple())
}

/// Writes `devices` to `path` atomically (temp file + rename), mode `0600`
/// on Unix.
fn persist(path: &Path, devices: &BTreeMap<String, Device>) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(devices).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = || std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&temp, mode())?;
        if path.exists() {
            std::fs::set_permissions(path, mode())?;
        }
    }
    std::fs::rename(&temp, path)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized" })),
    )
        .into_response()
}

/// `POST /pairing/start` — loopback or authenticated callers only.
///
/// Besides the 6-digit code it returns the host's non-loopback LAN/Tailscale
/// IPv4 (when one is detectable), a best-effort full pair URL and a scannable
/// QR-code SVG for that URL.
async fn start_pairing(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !(is_loopback(None, &headers) || valid_token(&state, &headers, None)) {
        return unauthorized();
    }
    let (code, expires_at) = state.devices.start_pairing();
    let lan_ip = local_lan_ip();
    let host = headers
        .get("host")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let pair_url = pair_url(lan_ip.as_deref(), host.as_deref(), &code);
    let qr_svg = crate::qr::svg(&pair_url).unwrap_or_default();
    Json(serde_json::json!({
        "code": code,
        "expires_at": expires_at,
        "pair_path": format!("/?pair={code}"),
        "lan_ip": lan_ip,
        "pair_url": pair_url,
        "qr_svg": qr_svg,
    }))
    .into_response()
}

/// Best-effort non-loopback LAN/Tailscale IPv4 address of the host.
///
/// Binds a UDP socket to an ephemeral port and connects it to a public
/// address: `connect` on UDP only fixes the kernel's route selection, so no
/// packet leaves the machine, and `local_addr` reports the interface address
/// that would be used. Returns `None` when there's no route (offline host).
fn local_lan_ip() -> Option<String> {
    let bind = UdpSocket::bind("0.0.0.0:0").ok()?;
    bind.connect("8.8.8.8:80").ok()?;
    let ip = bind.local_addr().ok()?.ip();
    match ip {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4.to_string()),
        _ => None,
    }
}

/// Renders a QR-code SVG for an arbitrary pair URL chosen in the console
/// (e.g. after the operator edits the Host/IP field). Only accepts `http://`
/// and `https://` URLs so it cannot be turned into a generic string encoder.
async fn render_pair_qr(Json(body): Json<PairQrRequest>) -> Response {
    let url = body.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "url must start with http:// or https://" })),
        )
            .into_response();
    }
    match crate::qr::svg(url) {
        Some(svg) => Json(serde_json::json!({ "qr_svg": svg })).into_response(),
        None => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({ "error": "url is too long to encode as a QR code" })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct PairQrRequest {
    url: String,
}

/// Builds the URL a phone should open to complete pairing. Uses the `Host`
/// header's port (defaulting to `8787`), keeps an already-routable host
/// verbatim, and substitutes the detected `lan_ip` when the request arrived
/// over loopback.
fn pair_url(lan_ip: Option<&str>, host: Option<&str>, code: &str) -> String {
    let (host_name, port) = match host {
        Some(authority) => match host_without_port(authority) {
            Some(name) => {
                let port = authority
                    .rsplit_once(':')
                    .map(|(_, port)| port)
                    .filter(|port| !port.is_empty())
                    .unwrap_or("8787");
                (name, port.to_string())
            }
            None => ("localhost".to_string(), "8787".to_string()),
        },
        None => ("localhost".to_string(), "8787".to_string()),
    };
    let target_host = match lan_ip {
        Some(ip) if matches!(host_name.as_str(), "localhost" | "127.0.0.1" | "[::1]") => {
            ip.to_string()
        }
        _ => host_name,
    };
    format!("http://{target_host}:{port}/?pair={code}")
}

#[derive(Deserialize)]
struct CompleteRequest {
    code: String,
    #[serde(default)]
    device_name: String,
}

/// `POST /pairing/complete` — exchanges a pairing code for a device token.
async fn complete_pairing(
    State(state): State<AppState>,
    Json(body): Json<CompleteRequest>,
) -> Response {
    match state
        .devices
        .complete_pairing(&body.code, &body.device_name)
    {
        Ok((device, token)) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "device": device.view(), "token": token })),
        )
            .into_response(),
        Err(status) => (
            status,
            Json(serde_json::json!({ "error": "invalid or expired pairing code" })),
        )
            .into_response(),
    }
}

/// `GET /devices` — lists paired devices without token hashes.
async fn list_devices(State(state): State<AppState>) -> Json<serde_json::Value> {
    let devices: Vec<serde_json::Value> = state.devices.list().iter().map(Device::view).collect();
    Json(serde_json::json!({ "devices": devices }))
}

/// `DELETE /devices/{id}` — revokes a device immediately and persists.
async fn remove_device(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    if state.devices.revoke(&id) {
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown device `{id}`") })),
        )
            .into_response()
    }
}

/// `GET /manifest.webmanifest` — PWA manifest, exempt from auth so the
/// console can install before the first pairing.
pub(crate) async fn manifest() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "name": "ZenForge",
        "short_name": "ZenForge",
        "start_url": "/",
        "display": "standalone",
        "orientation": "any",
        "background_color": "#09090b",
        "theme_color": "#09090b",
        "icons": [{ "src": "/favicon.svg", "sizes": "any", "type": "image/svg+xml", "purpose": "any maskable" }],
    }))
}

/// `GET /favicon.svg` — the app icon the manifest and iOS home screen point
/// at; exempt from auth so the PWA shell can render before pairing.
pub(crate) async fn favicon() -> Response {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/svg+xml"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#2D6A4F"/><text x="32" y="45" font-family="-apple-system,Helvetica,Arial,sans-serif" font-size="38" font-weight="700" text-anchor="middle" fill="#FFFFFF">Z</text></svg>"##,
    )
        .into_response()
}

/// Exempt requests: `GET /health`, `GET /`, the built PWA shell and its
/// static assets (`/assets/*`, `/favicon.svg`), `GET /manifest.webmanifest`
/// and `POST /pairing/complete` — so a fresh phone scanning the QR can load
/// the app before it has a device token. Every API route still requires auth.
fn is_exempt(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        ("GET", "/health")
            | ("GET", "/")
            | ("GET", "/manifest.webmanifest")
            | ("GET", "/favicon.svg")
            | ("POST", "/pairing/complete")
    ) || (method == "GET" && path.starts_with("/assets/"))
}

/// Router-level gate. Loopback is allowed when auth is not required
/// (`POST /pairing/start` also on loopback when it is); every other request
/// needs a valid device token via `Authorization: Bearer <token>` or
/// `?token=<token>`.
async fn require_device_auth(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let pairing_start = parts.method == Method::POST && path == "/pairing/start";
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let allowed = is_exempt(parts.method.as_str(), path)
        || (is_loopback(peer, &parts.headers) && (!state.require_auth || pairing_start))
        || valid_token(&state, &parts.headers, parts.uri.query());
    if !allowed {
        return unauthorized();
    }
    next.run(Request::from_parts(parts, body)).await
}

/// `Authorization: Bearer <token>` or `?token=<token>` matches a device.
fn valid_token(state: &AppState, headers: &HeaderMap, query: Option<&str>) -> bool {
    let from_header = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty());
    from_header
        .into_iter()
        .chain(query.and_then(query_token).as_deref())
        .any(|token| state.devices.is_authorized(token))
}

/// Extracts a non-empty `token` query parameter.
fn query_token(query: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == "token" && !value.is_empty()).then(|| value.to_string())
    })
}

/// Loopback when no `X-Forwarded-For` proxy header is present, the peer (if
/// known from connect info) is a loopback address, and `Host` is absent or
/// names a loopback host.
fn is_loopback(peer: Option<IpAddr>, headers: &HeaderMap) -> bool {
    if headers.contains_key("x-forwarded-for") || peer.is_some_and(|ip| !ip.is_loopback()) {
        return false;
    }
    match headers.get("host").and_then(|value| value.to_str().ok()) {
        None => true,
        Some(host) => host_without_port(host)
            .is_some_and(|host| matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]")),
    }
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

/// Adds the pairing/device routes to `router` (state still `AppState`) and
/// wraps every route with the auth gate.
pub(crate) fn layer(state: AppState, router: Router<AppState>) -> Router<AppState> {
    router
        .route("/pairing/start", post(start_pairing))
        .route("/pairing/complete", post(complete_pairing))
        .route("/pairing/qr", post(render_pair_qr))
        .route("/devices", get(list_devices))
        .route("/devices/{id}", delete(remove_device))
        .route("/manifest.webmanifest", get(manifest))
        .route("/favicon.svg", get(favicon))
        .route_layer(middleware::from_fn_with_state(state, require_device_auth))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::build_router;

    fn state(dir: &Path, require_auth: bool) -> AppState {
        let event_log = Arc::new(zf_store::JsonlEventLog::new(dir.join("sessions")));
        let runner = zf_runtime::Runner::new(
            Arc::new(crate::CyclingFakeModel::new(vec![
                zf_model::CompletionResponse::text("ok"),
            ])),
            zf_tools::ToolRegistry::with_builtins(dir).unwrap(),
            event_log.clone(),
            Arc::new(zf_store::MemoryCheckpointStore::default()),
            zf_core::Config {
                max_steps: 2,
                workspace_root: dir.to_path_buf(),
            },
        );
        AppState::new(Arc::new(runner), event_log)
            .with_devices(DeviceStore::open(dir).unwrap())
            .with_auth(require_auth)
    }

    fn request(uri: &str, token: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder().uri(uri).header("host", "127.0.0.1");
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        builder.body(Body::empty()).unwrap()
    }

    fn post(uri: &str, body: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// Starts and completes a pairing; returns `(code, token, device_id)`.
    async fn pair(app: &Router) -> (String, String, String) {
        let start = app
            .clone()
            .oneshot(post("/pairing/start", "{}"))
            .await
            .unwrap();
        assert_eq!(start.status(), StatusCode::OK);
        let code = json(start).await["code"].as_str().unwrap().to_string();
        let done = app
            .clone()
            .oneshot(post(
                "/pairing/complete",
                &format!(r#"{{"code":"{code}","device_name":"Laptop"}}"#),
            ))
            .await
            .unwrap();
        assert_eq!(done.status(), StatusCode::CREATED);
        let done = json(done).await;
        (
            code,
            done["token"].as_str().unwrap().to_string(),
            done["device"]["id"].as_str().unwrap().to_string(),
        )
    }

    #[tokio::test]
    async fn pairing_start_returns_scannable_qr_svg() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), false));
        let response = app.oneshot(post("/pairing/start", "{}")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = json(response).await;
        let code = value["code"].as_str().unwrap();
        let pair_path = value["pair_path"].as_str().unwrap();
        assert_eq!(pair_path, format!("/?pair={code}"));
        let pair_url = value["pair_url"].as_str().unwrap();
        assert!(
            pair_url.ends_with(&format!("/?pair={code}")),
            "pair_url must carry ?pair=<code>: {pair_url}"
        );

        let svg = value["qr_svg"].as_str().unwrap();
        assert!(svg.starts_with("<svg"), "{svg}");
        assert!(svg.contains("<rect"), "{svg}");
        assert!(svg.contains("fill=\"#000000\""), "{svg}");
        assert!(svg.contains("fill=\"#ffffff\""), "{svg}");
        // Every square module is unit-sized: matrix is a whole number of them,
        // 29 or 33 modules wide (plus 4 quiet-zone modules per side).
        let total: usize = svg
            .split("viewBox=\"0 0 ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|token| token.parse().ok())
            .expect("viewBox size");
        assert!(matches!(total, 33 | 37 | 41), "unexpected viewBox {total}");

        // Reconstruct the matrix from the rect coordinates and verify the
        // three finder patterns and their light separators.
        let mut cells = vec![vec![false; total]; total];
        for rect in svg.split("<rect ").skip(1) {
            let attr = |name: &str| -> Option<usize> {
                // `name` is like `x="`; the value runs to the next quote.
                let start = rect.find(name)? + name.len();
                rect[start..].split('"').next()?.parse().ok()
            };
            if let (Some(x), Some(y), Some(width), Some(height)) = (
                attr("x=\""),
                attr("y=\""),
                attr("width=\""),
                attr("height=\""),
            ) {
                assert_eq!((width, height), (1, 1), "module rect must be 1×1");
                cells[y][x] = true;
            }
        }
        let size = total - 8;
        for (top, left) in [(4usize, 4usize), (4, size + 4 - 7), (size + 4 - 7, 4)] {
            for r in 0..7 {
                for c in 0..7 {
                    let expected = (r == 0 || r == 6 || c == 0 || c == 6)
                        || ((2..=4).contains(&r) && (2..=4).contains(&c));
                    assert_eq!(
                        cells[top + r][left + c],
                        expected,
                        "finder at ({top},{left}) cell ({r},{c})"
                    );
                }
            }
        }
        assert!(
            !cells[4 + 7][4..4 + 8].iter().any(|&d| d),
            "light separator"
        );
        assert_eq!(value["lan_ip"].as_str().map(str::to_string), local_lan_ip());
    }

    #[tokio::test]
    async fn render_pair_qr_validates_url_and_returns_svg() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), false));
        let ok = app
            .clone()
            .oneshot(post(
                "/pairing/qr",
                r#"{"url":"http://192.168.1.23:8787/?pair=123456"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let value = json(ok).await;
        let svg = value["qr_svg"].as_str().unwrap();
        assert!(svg.starts_with("<svg") && svg.contains("<rect"), "{svg}");

        let bad = app
            .clone()
            .oneshot(post("/pairing/qr", r#"{"url":"javascript:alert(1)"}"#))
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

        let huge = app
            .oneshot(post(
                "/pairing/qr",
                &format!(r#"{{"url":"http://a/{}"}}"#, "x".repeat(600)),
            ))
            .await
            .unwrap();
        assert_eq!(huge.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn pair_url_substitutes_lan_ip_for_loopback_hosts() {
        assert_eq!(
            pair_url(Some("192.168.1.23"), Some("127.0.0.1:8787"), "123456"),
            "http://192.168.1.23:8787/?pair=123456"
        );
        assert_eq!(
            pair_url(Some("100.64.0.7"), Some("localhost:9000"), "123456"),
            "http://100.64.0.7:9000/?pair=123456"
        );
        // An explicit non-loopback host is kept verbatim.
        assert_eq!(
            pair_url(Some("192.168.1.23"), Some("10.0.0.5:8787"), "123456"),
            "http://10.0.0.5:8787/?pair=123456"
        );
        // Offline (no LAN IP): loopback host survives.
        assert_eq!(
            pair_url(None, Some("localhost:8787"), "123456"),
            "http://localhost:8787/?pair=123456"
        );
        assert_eq!(
            pair_url(Some("192.168.1.23"), None, "123456"),
            "http://192.168.1.23:8787/?pair=123456"
        );
    }

    #[tokio::test]
    async fn pairing_start_complete_and_single_use() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), false));
        let (code, token, _id) = pair(&app).await;
        assert_eq!((code.len(), token.len()), (6, 64));
        let stored = std::fs::read_to_string(dir.path().join(DEVICES_FILE)).unwrap();
        assert!(
            !stored.contains(&token),
            "plaintext token must not be stored"
        );
        assert!(stored.contains(&hash_token(&token)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(DEVICES_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "devices.json must be 0600");
        }

        let again = app
            .oneshot(post(
                "/pairing/complete",
                &format!(r#"{{"code":"{code}","device_name":"Again"}}"#),
            ))
            .await
            .unwrap();
        assert_eq!(again.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn valid_bearer_token_passes_and_list_hides_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), true));
        let (_code, token, _id) = pair(&app).await;
        let response = app
            .oneshot(request("/devices", Some(&token)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = json(response).await;
        assert_eq!(value["devices"].as_array().unwrap().len(), 1);
        assert!(value["devices"][0].get("token_hash").is_none());
    }

    #[tokio::test]
    async fn revoked_token_returns_401_on_http_and_ws() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), true));
        let (_code, token, id) = pair(&app).await;
        let revoked = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/devices/{id}"))
                    .header("host", "127.0.0.1")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(revoked.status(), StatusCode::OK);

        let http = app
            .clone()
            .oneshot(request("/devices", Some(&token)))
            .await
            .unwrap();
        assert_eq!(http.status(), StatusCode::UNAUTHORIZED);

        let ws = app
            .oneshot(
                Request::builder()
                    .uri("/ws")
                    .header("host", "127.0.0.1")
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-version", "13")
                    .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ws.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn static_shell_and_pairing_complete_are_lan_exempt_but_api_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), false));
        // A phone on the LAN (non-loopback peer) with no Bearer token can
        // load the static PWA shell and exchange its pairing code.
        for (method, uri) in [
            ("GET", "/"),
            ("GET", "/assets/app.js"),
            ("GET", "/manifest.webmanifest"),
            ("GET", "/health"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "192.168.1.23:8787")
                .header("x-forwarded-for", "192.168.1.50")
                .body(Body::empty())
                .unwrap();
            let status = app.clone().oneshot(req).await.unwrap().status();
            // No 401: exempt from auth (route-specific 404 is fine).
            assert_ne!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        }

        let start = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/pairing/start")
                    .header("host", "127.0.0.1")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let code = json(start).await["code"].as_str().unwrap().to_string();
        let complete = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/pairing/complete")
                    .header("host", "192.168.1.23:8787")
                    .header("x-forwarded-for", "192.168.1.50")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"code":"{code}"}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(complete.status(), StatusCode::CREATED);

        // Every API route still demands a token from a non-loopback peer.
        for uri in [
            "/runs",
            "/devices",
            "/config/model",
            "/ws",
            "/computer/status",
        ] {
            let req = Request::builder()
                .uri(uri)
                .header("host", "192.168.1.23:8787")
                .header("x-forwarded-for", "192.168.1.50")
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::UNAUTHORIZED,
                "LAN {uri} must require auth"
            );
        }
    }

    #[tokio::test]
    async fn missing_token_401_when_required_loopback_open_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), true));
        assert_eq!(
            app.clone()
                .oneshot(request("/devices", None))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let dir = tempfile::tempdir().unwrap();
        let app = build_router(state(dir.path(), false));
        for uri in ["/devices", "/health", "/manifest.webmanifest"] {
            assert_eq!(
                app.clone()
                    .oneshot(request(uri, None))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK
            );
        }
        let remote = Request::builder()
            .uri("/devices")
            .header("host", "example.com")
            .header("x-forwarded-for", "203.0.113.9")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.oneshot(remote).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
}
