//! VLA (Vision-Language-Action) inference plumbing: the provider trait, the
//! HTTP client for a local/remote Dexter-1-compatible server, and the closed
//! loop 30 Hz chunk executor.
//!
//! A provider is pluggable via [`VlaInferenceProvider`]; [`HttpVlaProvider`]
//! speaks JSON over `reqwest` to a local (MLX/CUDA, `127.0.0.1`) or an
//! authorized remote/LAN inference server. [`VlaController`] drives the loop:
//! observe → predict → execute up to 16 steps per chunk at ~33 ms intervals,
//! checking the kill switch and cancellation between every step and releasing
//! mouse buttons on any abort.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::runtime::DesktopRuntime;
use crate::session::SessionLease;
use crate::types::{
    ActionChunk, ComputerAction, ComputerError, FrameObservation, Result, SessionId, VlaActionStep,
    VlaStatus,
};

/// Default per-prediction timeout for an HTTP VLA request.
pub const DEFAULT_TIMEOUT_MS: u64 = 1500;
/// Default delay between predicted steps (~30 Hz control rate).
pub const STEP_INTERVAL_MS: u64 = 33;
/// Maximum steps executed from a single chunk before re-observing.
pub const MAX_STEPS_PER_CHUNK: usize = 16;

/// Health outcome of one inference endpoint probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VlaHealth {
    pub ok: bool,
    pub rtt_ms: u64,
    pub model_version: String,
}

/// Request sent to a VLA inference provider for one prediction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VlaPredictRequest {
    pub session_id: SessionId,
    pub instruction: String,
    pub observation: FrameObservation,
    /// Recent cursor state history (oldest first), up to 60 samples.
    pub cursor_history: Vec<crate::types::CursorSample>,
    /// Latest cursor sample, duplicated for convenience.
    pub cursor: crate::types::CursorSample,
}

/// Pluggable VLA inference backend.
#[async_trait]
pub trait VlaInferenceProvider: Send + Sync {
    /// Human-readable provider name (`local-vla`, `remote-vla`, …).
    fn name(&self) -> &str;

    /// Probes endpoint health and measures round-trip latency.
    async fn health_probe(&self) -> Result<VlaHealth>;

    /// Predicts one action chunk for a single observation.
    async fn predict(&self, req: VlaPredictRequest) -> Result<ActionChunk>;
}

/// JSON wire shape a Dexter-1-compatible HTTP server accepts/exposes.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HttpHealthResponse {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    model_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HttpPredictResponse {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    frame_seq: u64,
    #[serde(default)]
    deadline_ms: u64,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    steps: Vec<HttpStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HttpStep {
    x: i32,
    y: i32,
    #[serde(default)]
    gesture: String,
    #[serde(default)]
    hold_ms: u64,
}

/// HTTP client for a Dexter-1-compatible inference server.
pub struct HttpVlaProvider {
    name: String,
    endpoint: String,
    bearer_token: Option<String>,
    timeout_ms: u64,
    client: reqwest::Client,
}

impl HttpVlaProvider {
    /// Creates a provider targeting `endpoint` (e.g. `http://127.0.0.1:8765`).
    pub fn new(name: impl Into<String>, endpoint: impl Into<String>, timeout_ms: u64) -> Self {
        Self {
            name: name.into(),
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            bearer_token: None,
            timeout_ms,
            client: build_client(timeout_ms),
        }
    }

    /// Attaches a bearer token sent in the `Authorization` header.
    pub fn with_bearer(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    /// The configured latency budget in milliseconds.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    /// The configured endpoint URL.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Applies the bearer header when configured.
    fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.bearer_token {
            Some(token) if !token.is_empty() => request.bearer_auth(token),
            _ => request,
        }
    }
}

/// Builds a `reqwest` client bounded by `timeout_ms`.
fn build_client(timeout_ms: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms.max(1)))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Debug, Clone, Serialize)]
struct HttpObservation<'a> {
    seq: u64,
    timestamp_ms: u64,
    width: u32,
    height: u32,
    png_base64: String,
    cursor: &'a crate::types::CursorSample,
}

#[derive(Debug, Clone, Serialize)]
struct HttpPredictRequest<'a> {
    session_id: &'a SessionId,
    instruction: &'a str,
    observation: HttpObservation<'a>,
    cursor_history: &'a [crate::types::CursorSample],
    cursor: &'a crate::types::CursorSample,
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[async_trait]
impl VlaInferenceProvider for HttpVlaProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn health_probe(&self) -> Result<VlaHealth> {
        let url = format!("{}/health", self.endpoint);
        let started = Instant::now();
        let response = self
            .authorize(self.client.get(&url))
            .send()
            .await
            .map_err(|error| ComputerError::Vla(format!("health request failed: {error}")))?;
        let rtt_ms = started.elapsed().as_millis() as u64;
        if !response.status().is_success() {
            return Err(ComputerError::Vla(format!(
                "health request returned HTTP {}",
                response.status()
            )));
        }
        let body: HttpHealthResponse = response
            .json()
            .await
            .map_err(|error| ComputerError::Vla(format!("invalid health response: {error}")))?;
        Ok(VlaHealth {
            ok: body.ok,
            rtt_ms,
            model_version: body.model_version,
        })
    }

    async fn predict(&self, req: VlaPredictRequest) -> Result<ActionChunk> {
        let url = format!("{}/predict", self.endpoint);
        let wire = HttpPredictRequest {
            session_id: &req.session_id,
            instruction: &req.instruction,
            observation: HttpObservation {
                seq: req.observation.seq,
                timestamp_ms: req.observation.timestamp_ms,
                width: req.observation.width,
                height: req.observation.height,
                png_base64: encode_base64(&req.observation.png_bytes),
                cursor: &req.observation.cursor,
            },
            cursor_history: &req.cursor_history,
            cursor: &req.cursor,
        };
        let response = self
            .authorize(self.client.post(&url))
            .json(&wire)
            .send()
            .await
            .map_err(|error| ComputerError::Vla(format!("predict request failed: {error}")))?;
        if !response.status().is_success() {
            return Err(ComputerError::Vla(format!(
                "predict request returned HTTP {}",
                response.status()
            )));
        }
        let body: HttpPredictResponse = response
            .json()
            .await
            .map_err(|error| ComputerError::Vla(format!("invalid predict response: {error}")))?;
        Ok(convert_chunk(req.session_id, req.observation.seq, body))
    }
}

/// Converts the wire response into an [`ActionChunk`]. A missing server
/// `deadline_ms` falls back to `now + DEFAULT_TIMEOUT_MS` so a well-formed
/// response is never treated as instantly stale.
fn convert_chunk(session_id: SessionId, frame_seq: u64, body: HttpPredictResponse) -> ActionChunk {
    let deadline_ms = if body.deadline_ms == 0 {
        crate::runtime::now_ms() + DEFAULT_TIMEOUT_MS
    } else {
        body.deadline_ms
    };
    let status = match body
        .status
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("done") => VlaStatus::Done,
        Some("impossible") => VlaStatus::Impossible,
        _ => VlaStatus::Running,
    };
    let steps = body
        .steps
        .into_iter()
        .map(|step| VlaActionStep {
            x: step.x,
            y: step.y,
            gesture: if step.gesture.is_empty() {
                "move".into()
            } else {
                step.gesture
            },
            hold_ms: step.hold_ms,
        })
        .collect();
    ActionChunk {
        session_id: body.session_id.map(SessionId).unwrap_or(session_id),
        frame_seq: body.frame_seq.max(frame_seq),
        deadline_ms,
        status,
        steps,
    }
}

/// Cooperative cancellation/kill signal shared by the controller and router.
#[derive(Clone)]
pub struct KillSwitch {
    engaged: Arc<AtomicBool>,
    tx: Arc<watch::Sender<bool>>,
}

impl KillSwitch {
    /// Creates a kill switch that starts disengaged.
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self {
            engaged: Arc::new(AtomicBool::new(false)),
            tx: Arc::new(tx),
        }
    }

    /// Engages the kill switch; watchers observe `true`.
    pub fn engage(&self) {
        self.engaged.store(true, Ordering::SeqCst);
        // `send_replace` updates the stored value even with zero receivers.
        self.tx.send_replace(true);
    }

    /// Releases the kill switch.
    pub fn release(&self) {
        self.engaged.store(false, Ordering::SeqCst);
        self.tx.send_replace(false);
    }

    /// Whether the kill switch is currently engaged.
    pub fn is_killed(&self) -> bool {
        self.engaged.load(Ordering::SeqCst)
    }

    /// A receiver that flips to `true` when engaged.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

impl Default for KillSwitch {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs the closed-loop VLA execution against one session.
pub struct VlaController {
    provider: Arc<dyn VlaInferenceProvider>,
    runtime: Arc<dyn DesktopRuntime>,
    kill_switch: KillSwitch,
}

/// Summary returned after a VLA run finishes or stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VlaRunOutcome {
    pub session_id: SessionId,
    pub chunks_executed: usize,
    pub steps_executed: usize,
    pub status: VlaStatus,
    /// Whether the run stopped because a button was released on abort.
    pub aborted: bool,
}

impl VlaController {
    /// Builds a controller bound to one provider and runtime.
    pub fn new(
        provider: Arc<dyn VlaInferenceProvider>,
        runtime: Arc<dyn DesktopRuntime>,
        kill_switch: KillSwitch,
    ) -> Self {
        Self {
            provider,
            runtime,
            kill_switch,
        }
    }

    /// The provider name this controller drives.
    pub fn provider_name(&self) -> &str {
        self.provider.name()
    }

    /// Runs the closed loop for `session_id` over `lease`.
    ///
    /// Each cycle observes a fresh frame, asks the provider for a chunk, then
    /// executes up to [`MAX_STEPS_PER_CHUNK`] steps at ~33 ms intervals,
    /// stopping as soon as the kill switch engages, the lease is cancelled, the
    /// provider reports `Done`/`Impossible`, or an error occurs. Any error or
    /// abort releases all mouse buttons before returning.
    pub async fn run(
        &mut self,
        session_id: SessionId,
        instruction: &str,
        lease: &mut SessionLease,
        max_cycles: usize,
    ) -> Result<VlaRunOutcome> {
        let mut frame_seq: u64 = 0;
        let mut chunks_executed = 0usize;
        let mut steps_executed = 0usize;
        let mut last_status = VlaStatus::Running;
        let mut cursor_history = crate::session::CursorHistory::new();

        let result: Result<VlaRunOutcome> = async {
            for _ in 0..max_cycles {
                if let Err(error) = check_control(&self.kill_switch, lease) {
                    self.release_on_abort(lease).await;
                    return Err(error);
                }

                let observation = self.runtime.observe(frame_seq).await?;
                cursor_history.push(observation.cursor);
                let req = VlaPredictRequest {
                    session_id: session_id.clone(),
                    instruction: instruction.to_string(),
                    cursor: observation.cursor,
                    cursor_history: cursor_history.samples().iter().copied().collect(),
                    observation: observation.clone(),
                };

                let chunk = match self.provider.predict(req).await {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        self.release_on_abort(lease).await;
                        return Err(error);
                    }
                };

                // Reject stale chunks before they can drive the pointer.
                if chunk.is_stale(crate::runtime::now_ms(), frame_seq)
                    || !chunk.matches_session(&session_id)
                {
                    self.release_on_abort(lease).await;
                    return Err(ComputerError::StaleChunk(format!(
                        "chunk frame {} deadline {} for session {}",
                        chunk.frame_seq, chunk.deadline_ms, chunk.session_id
                    )));
                }

                last_status = chunk.status;
                for step in chunk.steps.iter().take(MAX_STEPS_PER_CHUNK) {
                    if let Err(error) = check_control(&self.kill_switch, lease) {
                        self.release_on_abort(lease).await;
                        return Err(error);
                    }
                    self.execute_step(step, lease).await?;
                    steps_executed += 1;
                    tokio::time::sleep(Duration::from_millis(STEP_INTERVAL_MS)).await;
                }
                chunks_executed += 1;
                frame_seq += 1;

                if matches!(chunk.status, VlaStatus::Done | VlaStatus::Impossible) {
                    break;
                }
            }
            Ok(VlaRunOutcome {
                session_id: session_id.clone(),
                chunks_executed,
                steps_executed,
                status: last_status,
                aborted: false,
            })
        }
        .await;

        if let Err(error) = &result {
            self.release_on_abort(lease).await;
            if matches!(error, ComputerError::Killed | ComputerError::Cancelled) {
                return Ok(VlaRunOutcome {
                    session_id,
                    chunks_executed,
                    steps_executed,
                    status: last_status,
                    aborted: true,
                });
            }
        }
        result
    }

    /// Executes one predicted step as a discrete pointer/gesture action and
    /// tracks held-button state on the lease.
    async fn execute_step(&self, step: &VlaActionStep, lease: &mut SessionLease) -> Result<()> {
        let gesture = step.gesture.trim().to_ascii_lowercase();
        let action = match gesture.as_str() {
            "click" => ComputerAction::Click {
                x: step.x,
                y: step.y,
            },
            "double_click" | "doubleclick" | "double-click" => ComputerAction::DoubleClick {
                x: step.x,
                y: step.y,
            },
            "right_click" | "rightclick" | "right-click" => ComputerAction::RightClick {
                x: step.x,
                y: step.y,
            },
            "hold" | "mouse_down" | "press" => {
                lease.set_button_down(true);
                ComputerAction::MouseDown {
                    x: step.x,
                    y: step.y,
                }
            }
            "release" | "mouse_up" | "let_go" => {
                lease.set_button_down(false);
                ComputerAction::MouseUp {
                    x: step.x,
                    y: step.y,
                }
            }
            "scroll" | "scroll_up" | "scroll_down" => {
                let dy = if gesture == "scroll_up" { 1 } else { -1 };
                ComputerAction::Scroll { dx: 0, dy }
            }
            _ => ComputerAction::Move {
                x: step.x,
                y: step.y,
            },
        };
        let receipt = self.runtime.execute(&action).await?;
        if !receipt.ok {
            return Err(ComputerError::Runtime(receipt.detail));
        }
        Ok(())
    }

    /// Releases every held mouse button after an abort/error and clears the
    /// lease's button flag.
    async fn release_on_abort(&self, lease: &mut SessionLease) {
        lease.set_button_down(false);
        let _ = self.runtime.release_all_buttons().await;
    }
}

/// Checks the kill switch and lease cancellation state, returning the matched
/// error when control must stop.
fn check_control(kill_switch: &KillSwitch, lease: &SessionLease) -> Result<()> {
    if kill_switch.is_killed() {
        return Err(ComputerError::Killed);
    }
    if lease.is_cancelled() {
        return Err(ComputerError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::FakeDesktopRuntime;
    use crate::session::SessionCoordinator;
    use std::sync::Mutex;

    /// Mock provider that replays a fixed sequence of chunks.
    struct MockVlaProvider {
        name: String,
        chunks: Mutex<Vec<ActionChunk>>,
        delay_ms: u64,
    }

    impl MockVlaProvider {
        fn new(chunks: Vec<ActionChunk>) -> Self {
            Self {
                name: "mock-vla".into(),
                chunks: Mutex::new(chunks),
                delay_ms: 0,
            }
        }

        fn with_delay(mut self, delay_ms: u64) -> Self {
            self.delay_ms = delay_ms;
            self
        }
    }

    #[async_trait]
    impl VlaInferenceProvider for MockVlaProvider {
        fn name(&self) -> &str {
            &self.name
        }

        async fn health_probe(&self) -> Result<VlaHealth> {
            Ok(VlaHealth {
                ok: true,
                rtt_ms: self.delay_ms,
                model_version: "mock-0.1".into(),
            })
        }

        async fn predict(&self, req: VlaPredictRequest) -> Result<ActionChunk> {
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            let mut chunks = self.chunks.lock().unwrap();
            if chunks.is_empty() {
                return Ok(ActionChunk {
                    session_id: req.session_id,
                    frame_seq: req.observation.seq,
                    deadline_ms: crate::runtime::now_ms() + 10_000,
                    status: VlaStatus::Done,
                    steps: Vec::new(),
                });
            }
            let mut chunk = chunks.remove(0);
            chunk.session_id = req.session_id;
            chunk.frame_seq = req.observation.seq;
            Ok(chunk)
        }
    }

    fn chunk(status: VlaStatus, steps: Vec<VlaActionStep>, ttl_ms: u64) -> ActionChunk {
        ActionChunk {
            session_id: SessionId("placeholder".into()),
            frame_seq: 0,
            deadline_ms: crate::runtime::now_ms() + ttl_ms,
            status,
            steps,
        }
    }

    #[test]
    fn stale_chunk_past_deadline_is_rejected() {
        let stale = ActionChunk {
            session_id: SessionId("s".into()),
            frame_seq: 5,
            deadline_ms: 100,
            status: VlaStatus::Running,
            steps: vec![],
        };
        assert!(stale.is_stale(200, 5), "now past deadline → stale");
        // frame_seq older than current observation → stale even if deadline is future.
        let old_frame = ActionChunk {
            frame_seq: 3,
            deadline_ms: 10_000,
            ..stale.clone()
        };
        assert!(old_frame.is_stale(50, 7), "older frame seq → stale");
        // Fresh chunk passes.
        let fresh = ActionChunk {
            frame_seq: 7,
            deadline_ms: 10_000,
            ..stale
        };
        assert!(!fresh.is_stale(50, 7));
    }

    #[tokio::test]
    async fn mock_provider_completes_multi_step_action_chunk() {
        let steps = vec![
            VlaActionStep {
                x: 100,
                y: 200,
                gesture: "move".into(),
                hold_ms: 0,
            },
            VlaActionStep {
                x: 110,
                y: 210,
                gesture: "click".into(),
                hold_ms: 0,
            },
            VlaActionStep {
                x: 120,
                y: 220,
                gesture: "move".into(),
                hold_ms: 0,
            },
            VlaActionStep {
                x: 130,
                y: 230,
                gesture: "click".into(),
                hold_ms: 0,
            },
        ];
        let provider = Arc::new(MockVlaProvider::new(vec![chunk(
            VlaStatus::Done,
            steps,
            10_000,
        )]));
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let kill = KillSwitch::new();
        let mut controller = VlaController::new(provider, runtime.clone(), kill);

        let coordinator = SessionCoordinator::new();
        let sid = SessionId("sess-1".into());
        let mut lease = coordinator.acquire(sid.clone()).unwrap();
        lease.set_release_callback(|| {});

        let outcome = controller
            .run(sid.clone(), "click the button", &mut lease, 5)
            .await
            .unwrap();
        assert_eq!(outcome.chunks_executed, 1);
        assert_eq!(outcome.steps_executed, 4);
        assert_eq!(outcome.status, VlaStatus::Done);
        assert_eq!(runtime.actions().len(), 4);
    }

    #[tokio::test]
    async fn abort_on_kill_releases_held_button() {
        // A hold step, then a delay so the kill switch fires mid-chunk.
        let steps = vec![
            VlaActionStep {
                x: 50,
                y: 60,
                gesture: "hold".into(),
                hold_ms: 0,
            },
            VlaActionStep {
                x: 70,
                y: 80,
                gesture: "move".into(),
                hold_ms: 0,
            },
        ];
        let provider = Arc::new(
            MockVlaProvider::new(vec![chunk(VlaStatus::Running, steps, 10_000)]).with_delay(40),
        );
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let kill = KillSwitch::new();
        let mut controller = VlaController::new(provider, runtime.clone(), kill.clone());

        let coordinator = SessionCoordinator::new();
        let sid = SessionId("sess-kill".into());
        let mut lease = coordinator.acquire(sid.clone()).unwrap();
        lease.set_release_callback(|| {});

        let kill_probe = kill.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            kill_probe.engage();
        });

        let outcome = controller.run(sid, "drag", &mut lease, 5).await.unwrap();
        assert!(outcome.aborted, "kill switch aborts the loop");
        assert!(runtime.release_count() >= 1, "buttons released on abort");
        assert!(!lease.button_down());
    }
}
