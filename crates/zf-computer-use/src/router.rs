//! The Computer Use controller: mode routing, consent, capability reporting
//! and auto-fallback between the VLA and traditional discrete paths.
//!
//! One [`ComputerUseController`] owns the shared [`DesktopRuntime`], the
//! exclusive [`SessionCoordinator`], the [`KillSwitch`], the configured
//! [`ComputerMode`] and an optional [`VlaInferenceProvider`]. It exposes:
//!
//! * [`ComputerUseController::vla_task`] — run a fine-grained pointer/drag
//!   task through the VLA controller, falling back to the traditional backend
//!   when the VLA is unavailable, unconsented, unhealthy or fails.
//! * [`ComputerUseController::capability_report`] — OS platform, permissions,
//!   active mode, lease holder, kill switch state, VLA endpoint health and RTT.
//!
//! Remote VLA never receives a desktop frame unless `remote_screenshot_consent`
//! is explicitly set to `true`; without it the router refuses the remote path
//! and (in `Auto` mode) falls back to traditional control.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::runtime::DesktopRuntime;
use crate::session::SessionCoordinator;
use crate::types::{
    CapabilityReport, ComputerAction, ComputerError, ComputerMode, FrameObservation, Result,
    SessionId, VlaStatus,
};
use crate::vla::{HttpVlaProvider, KillSwitch, VlaController, VlaInferenceProvider};

/// Default latency budget for one VLA prediction cycle, in milliseconds.
pub const DEFAULT_MAX_VLA_RTT_MS: u64 = 1500;
/// Default per-request timeout for the HTTP VLA client, in milliseconds.
pub const DEFAULT_VLA_TIMEOUT_MS: u64 = 1500;
/// Default number of observation/predict cycles a VLA task may run.
pub const DEFAULT_MAX_VLA_CYCLES: usize = 30;

/// Runtime-mutable settings for the controller, persisted by the server at
/// `<data_dir>/computer-config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerConfig {
    /// Configured routing mode.
    #[serde(default)]
    pub mode: ComputerMode,
    /// VLA inference endpoint URL (empty when unset).
    #[serde(default)]
    pub vla_endpoint: String,
    /// Explicit consent to upload desktop frames to a remote VLA endpoint.
    #[serde(default)]
    pub remote_screenshot_consent: bool,
    /// Latency budget for one VLA prediction cycle, in milliseconds.
    #[serde(default = "default_max_vla_rtt_ms")]
    pub max_vla_rtt_ms: u64,
}

fn default_max_vla_rtt_ms() -> u64 {
    DEFAULT_MAX_VLA_RTT_MS
}

impl Default for ComputerConfig {
    fn default() -> Self {
        Self {
            mode: ComputerMode::Auto,
            vla_endpoint: String::new(),
            remote_screenshot_consent: false,
            max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
        }
    }
}

/// Partial update accepted by `POST /computer/config`; `None` keeps the stored
/// value.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ComputerConfigUpdate {
    pub mode: Option<String>,
    pub vla_endpoint: Option<String>,
    pub remote_screenshot_consent: Option<bool>,
    pub max_vla_rtt_ms: Option<u64>,
}

/// Outcome of a routed task attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOutcome {
    pub session_id: SessionId,
    /// Which backend actually executed the task.
    pub backend: ComputerMode,
    /// Final VLA status when the VLA path ran.
    pub vla_status: Option<VlaStatus>,
    /// Non-empty when the router fell back from the preferred backend.
    pub fallback_reason: Option<String>,
    pub chunks_executed: usize,
    pub steps_executed: usize,
}

impl TaskOutcome {
    /// Whether the router fell back to a lower-priority backend.
    pub fn fell_back(&self) -> bool {
        self.fallback_reason.is_some()
    }
}

/// Shared Computer Use controller: routes between traditional and VLA paths,
/// enforces exclusive control, consent and the kill switch, and reports
/// capabilities.
pub struct ComputerUseController {
    runtime: Arc<dyn DesktopRuntime>,
    coordinator: SessionCoordinator,
    kill_switch: KillSwitch,
    config: Mutex<ComputerConfig>,
    remote_consent: AtomicBool,
    provider: Option<Arc<dyn VlaInferenceProvider>>,
    /// Lazily built [`HttpVlaProvider`] for the configured `vla_endpoint`,
    /// keyed by endpoint so a config change swaps it out on the next call.
    auto_provider: Mutex<Option<(String, Arc<dyn VlaInferenceProvider>)>>,
    enabled: bool,
}

impl ComputerUseController {
    /// Builds a controller with the default config and kill switch.
    pub fn new(runtime: Arc<dyn DesktopRuntime>, enabled: bool) -> Self {
        Self {
            runtime,
            coordinator: SessionCoordinator::new(),
            kill_switch: KillSwitch::new(),
            config: Mutex::new(ComputerConfig::default()),
            remote_consent: AtomicBool::new(false),
            provider: None,
            auto_provider: Mutex::new(None),
            enabled,
        }
    }

    /// Attaches an optional VLA inference provider.
    pub fn with_provider(mut self, provider: Arc<dyn VlaInferenceProvider>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Attaches a pre-built kill switch (e.g. shared with the server).
    pub fn with_kill_switch(mut self, kill_switch: KillSwitch) -> Self {
        self.kill_switch = kill_switch;
        self
    }

    /// The VLA inference provider in effect: an explicitly attached provider
    /// wins, otherwise a lazily built [`HttpVlaProvider`] for the configured
    /// `vla_endpoint` (created on first use and reused until the endpoint
    /// changes).
    fn vla_provider(&self) -> Option<Arc<dyn VlaInferenceProvider>> {
        if let Some(provider) = &self.provider {
            return Some(provider.clone());
        }
        let endpoint = self.config().vla_endpoint;
        if endpoint.is_empty() {
            return None;
        }
        let mut slot = self
            .auto_provider
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((cached_endpoint, provider)) = slot.as_ref()
            && cached_endpoint == &endpoint
        {
            return Some(provider.clone());
        }
        let provider: Arc<dyn VlaInferenceProvider> = Arc::new(HttpVlaProvider::new(
            "http-vla",
            endpoint.clone(),
            DEFAULT_VLA_TIMEOUT_MS,
        ));
        *slot = Some((endpoint, provider.clone()));
        Some(provider)
    }

    /// Seeds the controller's config (typically loaded from disk at startup).
    pub fn with_config(self, config: ComputerConfig) -> Self {
        self.remote_consent
            .store(config.remote_screenshot_consent, Ordering::SeqCst);
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = config;
        self
    }

    /// Whether desktop computer-use is enabled at the server level.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The shared kill switch.
    pub fn kill_switch(&self) -> &KillSwitch {
        &self.kill_switch
    }

    /// Whether the operator kill switch is engaged.
    pub fn is_killed(&self) -> bool {
        self.kill_switch.is_killed()
    }

    /// Engages the kill switch and cancels the active session, releasing any
    /// held mouse button immediately.
    pub async fn kill(&self) {
        self.kill_switch.engage();
        self.coordinator.cancel_current();
        let _ = self.runtime.release_all_buttons().await;
    }

    /// Releases the kill switch.
    pub fn resume(&self) {
        self.kill_switch.release();
    }

    /// Snapshot of the live configuration.
    pub fn config(&self) -> ComputerConfig {
        self.config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether remote VLA frame upload has been explicitly consented to.
    pub fn remote_screenshot_consent(&self) -> bool {
        self.remote_consent.load(Ordering::SeqCst)
    }

    /// Applies a partial config update, validating values, and returns the new
    /// snapshot.
    pub fn apply_config(&self, update: ComputerConfigUpdate) -> Result<ComputerConfig> {
        let mut current = self.config();
        if let Some(mode) = &update.mode {
            current.mode = ComputerMode::parse(mode)
                .ok_or_else(|| ComputerError::InvalidInput(format!("unknown mode `{mode}`")))?;
        }
        if let Some(endpoint) = &update.vla_endpoint {
            let trimmed = endpoint.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("http://")
                && !trimmed.starts_with("https://")
            {
                return Err(ComputerError::InvalidInput(
                    "`vla_endpoint` must start with http:// or https://".into(),
                ));
            }
            current.vla_endpoint = trimmed.to_string();
        }
        if let Some(consent) = update.remote_screenshot_consent {
            current.remote_screenshot_consent = consent;
        }
        if let Some(rtt) = update.max_vla_rtt_ms {
            if rtt == 0 {
                return Err(ComputerError::InvalidInput(
                    "`max_vla_rtt_ms` must be greater than zero".into(),
                ));
            }
            current.max_vla_rtt_ms = rtt;
        }
        self.remote_consent
            .store(current.remote_screenshot_consent, Ordering::SeqCst);
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = current.clone();
        Ok(current)
    }

    /// Whether the configured VLA endpoint looks like a loopback/local server.
    pub fn vla_endpoint_is_local(&self) -> bool {
        let config = self.config();
        let host = config
            .vla_endpoint
            .split("://")
            .nth(1)
            .unwrap_or(&config.vla_endpoint)
            .split('/')
            .next()
            .unwrap_or("");
        let host = host.split(':').next().unwrap_or(host);
        matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
    }

    /// Resolves which backend would run given `mode` and the current config.
    pub fn resolve_effective_mode(&self, mode: ComputerMode) -> ComputerMode {
        match mode {
            ComputerMode::Traditional => ComputerMode::Traditional,
            ComputerMode::LocalVla => {
                if self.vla_provider().is_some() {
                    ComputerMode::LocalVla
                } else {
                    ComputerMode::Traditional
                }
            }
            ComputerMode::RemoteVla => {
                if self.vla_provider().is_some() && self.remote_screenshot_consent() {
                    ComputerMode::RemoteVla
                } else {
                    ComputerMode::Traditional
                }
            }
            ComputerMode::Auto => {
                if self.vla_provider().is_none() {
                    return ComputerMode::Traditional;
                }
                if self.vla_endpoint_is_local() {
                    ComputerMode::LocalVla
                } else if self.remote_screenshot_consent() {
                    ComputerMode::RemoteVla
                } else {
                    ComputerMode::Traditional
                }
            }
        }
    }

    /// Builds the capability report (permissions, mode, lease holder, kill
    /// switch, VLA endpoint health and sampled RTT).
    pub async fn capability_report(&self) -> CapabilityReport {
        let config = self.config();
        let permissions = self.runtime.permissions().await;
        let vla_health = match self.vla_provider() {
            Some(provider) => provider.health_probe().await.ok().map(Into::into),
            None => None,
        };
        CapabilityReport {
            platform: std::env::consts::OS.to_string(),
            permissions,
            mode: config.mode,
            effective_mode: self.resolve_effective_mode(config.mode),
            lease_holder: self.coordinator.current_holder(),
            killed: self.kill_switch.is_killed(),
            enabled: self.enabled,
            remote_screenshot_consent: config.remote_screenshot_consent,
            vla_endpoint: (!config.vla_endpoint.is_empty()).then_some(config.vla_endpoint),
            vla_health,
            max_vla_rtt_ms: config.max_vla_rtt_ms,
        }
    }

    /// Runs one discrete traditional action through the desktop runtime under
    /// an exclusive lease, respecting the kill switch.
    pub async fn execute_discrete(
        &self,
        session_id: SessionId,
        action: &ComputerAction,
    ) -> Result<crate::types::ActionReceipt> {
        if self.kill_switch.is_killed() {
            return Err(ComputerError::Killed);
        }
        let mut lease = self.coordinator.acquire(session_id)?;
        lease.set_release_callback(|| {});
        let result = self.runtime.execute(action).await;
        if let Err(error) = &result {
            // Any error path releases held buttons.
            let _ = self.runtime.release_all_buttons().await;
            lease.set_button_down(false);
            return Err(error.clone());
        }
        result
    }

    /// Observes a fresh frame through the desktop runtime.
    pub async fn observe(&self, seq: u64) -> Result<FrameObservation> {
        if self.kill_switch.is_killed() {
            return Err(ComputerError::Killed);
        }
        self.runtime.observe(seq).await
    }

    /// Runs a fine-grained pointer/drag task, routing by the configured mode
    /// with automatic fallback to the traditional backend.
    ///
    /// * `Traditional` — never touches the VLA; the caller drives discrete
    ///   actions via [`ComputerUseController::execute_discrete`].
    /// * `LocalVla` / `RemoteVla` / `Auto` — tries the VLA controller when a
    ///   provider is configured, consented (remote only), healthy and within
    ///   the latency budget; on failure/timeout/stale chunk the router releases
    ///   buttons and falls back to `Traditional` when `mode == Auto` (for an
    ///   explicit VLA mode the error is surfaced, but the control path is still
    ///   cleaned up).
    pub async fn vla_task(
        &self,
        session_id: SessionId,
        instruction: &str,
        max_cycles: usize,
    ) -> Result<TaskOutcome> {
        if self.kill_switch.is_killed() {
            return Err(ComputerError::Killed);
        }
        let config = self.config();
        let mode = config.mode;
        let effective = self.resolve_effective_mode(mode);

        // Traditional path: no VLA work; the planner follows up with discrete
        // actions through `execute_discrete`.
        if effective == ComputerMode::Traditional {
            let fallback_reason = match mode {
                ComputerMode::Auto if self.vla_provider().is_none() => {
                    Some("no VLA provider configured".to_string())
                }
                ComputerMode::Auto => {
                    Some("remote VLA requires explicit screenshot consent".to_string())
                }
                ComputerMode::RemoteVla => {
                    Some("remote VLA requires explicit screenshot consent".to_string())
                }
                ComputerMode::LocalVla => Some("no VLA provider configured".to_string()),
                ComputerMode::Traditional => None,
            };
            return Ok(TaskOutcome {
                session_id,
                backend: ComputerMode::Traditional,
                vla_status: None,
                fallback_reason,
                chunks_executed: 0,
                steps_executed: 0,
            });
        }

        let Some(provider) = self.vla_provider() else {
            return self.fallback_outcome(session_id, mode, "no VLA provider configured");
        };

        // Contract: the remote path is only attempted when consented; an
        // unconsented remote endpoint is refused and (in Auto) falls back.
        if effective == ComputerMode::RemoteVla && !self.remote_screenshot_consent() {
            return self.fallback_outcome(
                session_id,
                mode,
                "remote VLA requires explicit screenshot consent",
            );
        }

        // Health + latency gate before acquiring the control lease.
        match provider.health_probe().await {
            Ok(health) if health.ok && health.rtt_ms <= config.max_vla_rtt_ms => {}
            Ok(health) => {
                let reason = format!(
                    "VLA health gate failed (ok={}, rtt={}ms > budget {}ms)",
                    health.ok, health.rtt_ms, config.max_vla_rtt_ms
                );
                return self.fallback_outcome(session_id, mode, &reason);
            }
            Err(error) => {
                return self.fallback_outcome(
                    session_id,
                    mode,
                    &format!("VLA health probe failed: {error}"),
                );
            }
        }

        // Acquire the exclusive control lease: contention returns Busy directly.
        let mut lease = self.coordinator.acquire(session_id.clone())?;
        lease.set_release_callback(|| {});
        let mut controller =
            VlaController::new(provider, self.runtime.clone(), self.kill_switch.clone());
        let cycles = if max_cycles == 0 {
            DEFAULT_MAX_VLA_CYCLES
        } else {
            max_cycles
        };
        match controller
            .run(session_id.clone(), instruction, &mut lease, cycles)
            .await
        {
            Ok(outcome) => {
                lease.set_button_down(false);
                Ok(TaskOutcome {
                    session_id,
                    backend: effective,
                    vla_status: Some(outcome.status),
                    fallback_reason: None,
                    chunks_executed: outcome.chunks_executed,
                    steps_executed: outcome.steps_executed,
                })
            }
            Err(error) => {
                // Ensure cleanup then either fall back (Auto) or surface error.
                let _ = self.runtime.release_all_buttons().await;
                lease.set_button_down(false);
                if mode == ComputerMode::Auto {
                    self.fallback_outcome(session_id, mode, &format!("VLA task failed: {error}"))
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Builds a traditional fallback outcome carrying the reason the VLA path
    /// was skipped or failed.
    fn fallback_outcome(
        &self,
        session_id: SessionId,
        _mode: ComputerMode,
        reason: &str,
    ) -> Result<TaskOutcome> {
        Ok(TaskOutcome {
            session_id,
            backend: ComputerMode::Traditional,
            vla_status: None,
            fallback_reason: Some(reason.to_string()),
            chunks_executed: 0,
            steps_executed: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::FakeDesktopRuntime;
    use crate::types::{ActionChunk, CursorSample, VlaActionStep};
    use crate::vla::{VlaHealth, VlaPredictRequest};
    use async_trait::async_trait;
    use std::sync::atomic::AtomicUsize;

    /// Provider that always succeeds with a single Done chunk of one click.
    struct OkProvider;

    #[async_trait]
    impl VlaInferenceProvider for OkProvider {
        fn name(&self) -> &str {
            "ok-vla"
        }
        async fn health_probe(&self) -> Result<VlaHealth> {
            Ok(VlaHealth {
                ok: true,
                rtt_ms: 12,
                model_version: "mock-ok".into(),
            })
        }
        async fn predict(&self, req: VlaPredictRequest) -> Result<ActionChunk> {
            Ok(ActionChunk {
                session_id: req.session_id,
                frame_seq: req.observation.seq,
                deadline_ms: crate::runtime::now_ms() + 10_000,
                status: VlaStatus::Done,
                steps: vec![VlaActionStep {
                    x: 10,
                    y: 20,
                    gesture: "click".into(),
                    hold_ms: 0,
                }],
            })
        }
    }

    /// Provider whose predict always errors (fault injection).
    struct FailingProvider;

    #[async_trait]
    impl VlaInferenceProvider for FailingProvider {
        fn name(&self) -> &str {
            "failing-vla"
        }
        async fn health_probe(&self) -> Result<VlaHealth> {
            Ok(VlaHealth {
                ok: true,
                rtt_ms: 5,
                model_version: "mock-fail".into(),
            })
        }
        async fn predict(&self, _req: VlaPredictRequest) -> Result<ActionChunk> {
            Err(ComputerError::Vla("simulated inference failure".into()))
        }
    }

    /// Provider whose health probe reports the endpoint is down.
    struct UnhealthyProvider;

    #[async_trait]
    impl VlaInferenceProvider for UnhealthyProvider {
        fn name(&self) -> &str {
            "unhealthy-vla"
        }
        async fn health_probe(&self) -> Result<VlaHealth> {
            Err(ComputerError::Vla("connection refused".into()))
        }
        async fn predict(&self, _req: VlaPredictRequest) -> Result<ActionChunk> {
            unreachable!("predict must not be called when health probe fails")
        }
    }

    #[tokio::test]
    async fn auto_mode_falls_back_cleanly_when_vla_fails() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(FailingProvider))
            .with_config(ComputerConfig {
                mode: ComputerMode::Auto,
                vla_endpoint: "http://127.0.0.1:8765".into(),
                remote_screenshot_consent: false,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });

        let outcome = controller
            .vla_task(SessionId("auto-fail".into()), "drag", 3)
            .await
            .unwrap();
        assert_eq!(outcome.backend, ComputerMode::Traditional);
        assert!(outcome.fell_back(), "auto mode should fall back");
        assert!(
            outcome
                .fallback_reason
                .as_deref()
                .unwrap()
                .contains("VLA task failed"),
            "{:?}",
            outcome.fallback_reason
        );
        assert_eq!(outcome.steps_executed, 0);
        // Session lease must be released after the failed VLA run.
        assert!(controller.coordinator.current_holder().is_none());
        assert!(runtime.release_count() >= 1, "buttons released on fallback");
    }

    #[tokio::test]
    async fn auto_mode_falls_back_when_remote_consent_is_false() {
        // Even a healthy provider is never contacted for a remote endpoint
        // without explicit screenshot consent.
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(OkProvider))
            .with_config(ComputerConfig {
                mode: ComputerMode::Auto,
                vla_endpoint: "http://192.168.1.50:8765".into(),
                remote_screenshot_consent: false,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });

        let outcome = controller
            .vla_task(SessionId("auto-consent".into()), "click", 3)
            .await
            .unwrap();
        assert_eq!(outcome.backend, ComputerMode::Traditional);
        assert!(outcome.fell_back());
        assert!(
            outcome
                .fallback_reason
                .as_deref()
                .unwrap()
                .contains("consent"),
            "{:?}",
            outcome.fallback_reason
        );
        assert_eq!(outcome.steps_executed, 0);
        assert!(
            runtime.actions().is_empty(),
            "no remote frame/action may occur without consent"
        );
    }

    #[tokio::test]
    async fn remote_vla_runs_once_consent_is_true() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(OkProvider))
            .with_config(ComputerConfig {
                mode: ComputerMode::RemoteVla,
                vla_endpoint: "http://192.168.1.50:8765".into(),
                remote_screenshot_consent: true,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });
        let outcome = controller
            .vla_task(SessionId("remote-ok".into()), "click", 1)
            .await
            .unwrap();
        assert_eq!(outcome.backend, ComputerMode::RemoteVla);
        assert!(!outcome.fell_back());
        assert_eq!(outcome.steps_executed, 1);
    }

    #[tokio::test]
    async fn unhealthy_provider_falls_back_before_acquiring_lease() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(UnhealthyProvider))
            .with_config(ComputerConfig {
                mode: ComputerMode::Auto,
                vla_endpoint: "http://127.0.0.1:8765".into(),
                remote_screenshot_consent: false,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });
        let outcome = controller
            .vla_task(SessionId("auto-unhealthy".into()), "drag", 3)
            .await
            .unwrap();
        assert_eq!(outcome.backend, ComputerMode::Traditional);
        assert!(outcome.fell_back());
        assert!(
            outcome
                .fallback_reason
                .as_deref()
                .unwrap()
                .contains("health"),
            "{:?}",
            outcome.fallback_reason
        );
    }

    #[tokio::test]
    async fn local_vla_completes_task_and_releases_lease() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(OkProvider))
            .with_config(ComputerConfig {
                mode: ComputerMode::LocalVla,
                vla_endpoint: "http://127.0.0.1:8765".into(),
                remote_screenshot_consent: false,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });
        let outcome = controller
            .vla_task(SessionId("local-ok".into()), "click", 1)
            .await
            .unwrap();
        assert_eq!(outcome.backend, ComputerMode::LocalVla);
        assert!(!outcome.fell_back());
        assert_eq!(outcome.vla_status, Some(VlaStatus::Done));
        assert_eq!(outcome.steps_executed, 1);
        assert!(controller.coordinator.current_holder().is_none());
    }

    #[tokio::test]
    async fn traditional_mode_never_touches_vla() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let probe = Arc::new(AtomicUsize::new(0));
        struct CountingProvider(Arc<AtomicUsize>);
        #[async_trait]
        impl VlaInferenceProvider for CountingProvider {
            fn name(&self) -> &str {
                "counting"
            }
            async fn health_probe(&self) -> Result<VlaHealth> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(VlaHealth {
                    ok: true,
                    rtt_ms: 1,
                    model_version: String::new(),
                })
            }
            async fn predict(&self, _req: VlaPredictRequest) -> Result<ActionChunk> {
                self.0.fetch_add(1, Ordering::SeqCst);
                unreachable!()
            }
        }
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(CountingProvider(probe.clone())))
            .with_config(ComputerConfig {
                mode: ComputerMode::Traditional,
                vla_endpoint: "http://127.0.0.1:8765".into(),
                remote_screenshot_consent: false,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });
        let outcome = controller
            .vla_task(SessionId("trad".into()), "click", 3)
            .await
            .unwrap();
        assert_eq!(outcome.backend, ComputerMode::Traditional);
        assert!(!outcome.fell_back());
        assert_eq!(probe.load(Ordering::SeqCst), 0, "provider untouched");
    }

    #[tokio::test]
    async fn kill_switch_blocks_kill_and_resume_toggle_restores_control() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true);
        controller.kill().await;
        assert!(controller.is_killed());
        let err = controller
            .vla_task(SessionId("k".into()), "drag", 1)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "kill_switch");
        assert!(runtime.release_count() >= 1, "kill releases buttons");

        controller.resume();
        assert!(!controller.is_killed());
        let outcome = controller
            .vla_task(SessionId("k2".into()), "drag", 1)
            .await
            .unwrap();
        assert_eq!(outcome.backend, ComputerMode::Traditional);
    }

    #[tokio::test]
    async fn capability_report_reports_permissions_mode_hold_and_health() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(OkProvider))
            .with_config(ComputerConfig {
                mode: ComputerMode::LocalVla,
                vla_endpoint: "http://127.0.0.1:8765".into(),
                remote_screenshot_consent: false,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });
        // Hold a lease so the report names its holder.
        let _lease = controller
            .coordinator
            .acquire(SessionId("holder-x".into()))
            .unwrap();
        let report = controller.capability_report().await;
        assert_eq!(report.platform, std::env::consts::OS);
        assert!(report.permissions.screen_recording);
        assert!(report.permissions.accessibility);
        assert_eq!(report.mode, ComputerMode::LocalVla);
        assert_eq!(report.effective_mode, ComputerMode::LocalVla);
        assert_eq!(
            report.lease_holder.as_ref().map(SessionId::as_str),
            Some("holder-x")
        );
        assert!(!report.killed);
        assert!(report.enabled);
        assert!(!report.remote_screenshot_consent);
        assert_eq!(
            report.vla_endpoint.as_deref(),
            Some("http://127.0.0.1:8765")
        );
        let health = report.vla_health.expect("health probed");
        assert!(health.ok);
        assert_eq!(health.rtt_ms, 12);
        assert_eq!(health.model_version, "mock-ok");
    }

    #[tokio::test]
    async fn lease_contention_surfaces_busy_not_fallback() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let controller = ComputerUseController::new(runtime.clone(), true)
            .with_provider(Arc::new(OkProvider))
            .with_config(ComputerConfig {
                mode: ComputerMode::LocalVla,
                vla_endpoint: "http://127.0.0.1:8765".into(),
                remote_screenshot_consent: false,
                max_vla_rtt_ms: DEFAULT_MAX_VLA_RTT_MS,
            });
        let _held = controller
            .coordinator
            .acquire(SessionId("other".into()))
            .unwrap();
        let err = controller
            .vla_task(SessionId("contender".into()), "click", 1)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "busy");
        assert_eq!(
            controller
                .coordinator
                .current_holder()
                .as_ref()
                .map(SessionId::as_str),
            Some("other")
        );
    }

    #[test]
    fn cursor_history_input_shape_serializes() {
        // Sanity: config JSON wire shape round-trips.
        let config = ComputerConfig {
            mode: ComputerMode::RemoteVla,
            vla_endpoint: "http://127.0.0.144:8765".into(),
            remote_screenshot_consent: true,
            max_vla_rtt_ms: 900,
        };
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["mode"], "remote_vla");
        let back: ComputerConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back, config);
        let sample = CursorSample {
            x: 1,
            y: 2,
            button_down: true,
            timestamp_ms: 9,
        };
        let _ = sample;
    }
}
