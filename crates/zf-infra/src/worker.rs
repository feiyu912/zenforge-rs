//! Managed worker lifecycle: spawn, health-probe, budget, and stop.
//! [`ManagedWorkerSpec`] describes a local or remote inference process; the
//! [`WorkerManager`] spawns it, polls `<endpoint><health_path>` every 150ms
//! until a 2xx response (or the child exits early into [`WorkerState::Error`]),
//! enforces memory budgets, tracks sessions, and drains stdout/stderr into a
//! bounded 80-line ring buffer so verbose workers never block a pipe.
use crate::capabilities::BackendCapabilities;
use crate::hardware::ComputeBackend;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
const POLL: Duration = Duration::from_millis(150);
// Loading Dexter-1-0.8B weights into Metal VRAM can take tens of seconds, so
// the default health-probe budget leaves ample headroom.
const DEFAULT_HEALTH_TIMEOUT_MS: u64 = 90_000;
const LOG_CAP: usize = 80;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerState {
    Stopped,
    Starting,
    Ready,
    Unhealthy,
    Stopping,
    Error,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedWorkerSpec {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub endpoint: String,
    pub health_path: String,
    pub memory_mb: u64,
    pub backend: ComputeBackend,
    pub model_ref: String,
    /// Capabilities advertised by this worker's inference backend. Defaults to
    /// [`BackendCapabilities::default`] when omitted from a persisted or
    /// hand-constructed spec so existing payloads keep deserializing.
    #[serde(default)]
    pub capabilities: BackendCapabilities,
}
impl ManagedWorkerSpec {
    /// Replaces the backend capability declaration for this worker.
    pub fn with_capabilities(mut self, capabilities: BackendCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }
}
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WorkerStartOverrides {
    pub model_ref: Option<String>,
    pub backend: Option<String>,
    pub port: Option<u16>,
    pub vllm_url: Option<String>,
    pub health_timeout_ms: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerSnapshot {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub backend: ComputeBackend,
    pub model_ref: String,
    pub endpoint: String,
    pub memory_mb: u64,
    pub state: WorkerState,
    pub pid: Option<u32>,
    pub started_at: Option<DateTime<Utc>>,
    pub last_health_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub active_sessions: usize,
    pub recent_logs: Vec<String>,
    /// Capabilities advertised by this worker's backend. Omitted in older wire
    /// payloads, where `#[serde(default)]` yields [`BackendCapabilities::default`].
    #[serde(default)]
    pub capabilities: BackendCapabilities,
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn state_str(s: WorkerState) -> &'static str {
    match s {
        WorkerState::Stopped => "stopped",
        WorkerState::Starting => "starting",
        WorkerState::Ready => "ready",
        WorkerState::Unhealthy => "unhealthy",
        WorkerState::Stopping => "stopping",
        WorkerState::Error => "error",
    }
}
fn ring_push(ring: &mut VecDeque<String>, off: &mut usize, line: String) {
    if ring.len() < LOG_CAP {
        ring.push_back(line);
    } else {
        ring[*off] = line;
        *off = (*off + 1) % LOG_CAP;
    }
}
fn ring_lines(ring: &VecDeque<String>, off: usize) -> Vec<String> {
    if ring.len() < LOG_CAP {
        return ring.iter().cloned().collect();
    }
    ring.iter()
        .skip(off)
        .chain(ring.iter().take(off))
        .cloned()
        .collect()
}
fn upsert_flag(args: &mut Vec<String>, flag: &str, value: &str) {
    let prefix = format!("{flag}=");
    let mut replaced = false;
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                args[i + 1] = value.to_string();
            } else {
                args.insert(i + 1, value.to_string());
            }
            replaced = true;
            i += 2;
        } else if args[i].starts_with(&prefix) {
            args[i] = format!("{prefix}{value}");
            replaced = true;
            i += 1;
        } else {
            i += 1;
        }
    }
    if !replaced {
        args.push(flag.to_string());
        args.push(value.to_string());
    }
}
fn rebase_endpoint(endpoint: &str, port: u16) -> String {
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return endpoint.to_string();
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = authority
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(authority);
    format!("{scheme}://{host}:{port}{}", &rest[authority.len()..])
}
fn apply_overrides(spec: &ManagedWorkerSpec, o: &WorkerStartOverrides) -> ManagedWorkerSpec {
    let mut e = spec.clone();
    let remote_url_flag = match spec.kind.as_str() {
        "vla-worker" => "--vllm-url",
        "vlm-worker" | "asr-worker" => "--remote-url",
        _ => return e,
    };
    if let Some(port) = o.port {
        upsert_flag(&mut e.args, "--port", &port.to_string());
        e.endpoint = rebase_endpoint(&e.endpoint, port);
    }
    if let Some(model) = &o.model_ref {
        upsert_flag(&mut e.args, "--model", model);
        e.model_ref = model.clone();
    }
    if let Some(backend) = &o.backend {
        upsert_flag(&mut e.args, "--backend", backend);
    }
    if let Some(url) = &o.vllm_url {
        upsert_flag(&mut e.args, remote_url_flag, url);
    }
    e
}
struct WorkerRuntime {
    spec: ManagedWorkerSpec,
    active_endpoint: Option<String>,
    active_model_ref: Option<String>,
    state: WorkerState,
    pid: Option<u32>,
    child: Option<tokio::process::Child>,
    started_at: Option<DateTime<Utc>>,
    last_health_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    active_sessions: usize,
    logs: VecDeque<String>,
    log_offset: usize,
}
impl WorkerRuntime {
    fn new(spec: ManagedWorkerSpec) -> Self {
        Self {
            spec,
            active_endpoint: None,
            active_model_ref: None,
            state: WorkerState::Stopped,
            pid: None,
            child: None,
            started_at: None,
            last_health_at: None,
            last_error: None,
            active_sessions: 0,
            logs: VecDeque::with_capacity(LOG_CAP),
            log_offset: 0,
        }
    }
    fn snapshot(&self) -> WorkerSnapshot {
        WorkerSnapshot {
            id: self.spec.id.clone(),
            name: self.spec.name.clone(),
            kind: self.spec.kind.clone(),
            backend: self.spec.backend,
            model_ref: self
                .active_model_ref
                .clone()
                .unwrap_or_else(|| self.spec.model_ref.clone()),
            endpoint: self
                .active_endpoint
                .clone()
                .unwrap_or_else(|| self.spec.endpoint.clone()),
            memory_mb: self.spec.memory_mb,
            state: self.state,
            pid: self.pid,
            started_at: self.started_at,
            last_health_at: self.last_health_at,
            last_error: self.last_error.clone(),
            active_sessions: self.active_sessions,
            recent_logs: ring_lines(&self.logs, self.log_offset),
            capabilities: self.spec.capabilities.clone(),
        }
    }
}
#[derive(Default)]
struct ManagerState {
    workers: BTreeMap<String, WorkerRuntime>,
}
#[derive(Clone, Default)]
pub struct WorkerManager {
    state: Arc<Mutex<ManagerState>>,
}
impl std::fmt::Debug for WorkerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerManager").finish_non_exhaustive()
    }
}
impl Drop for WorkerManager {
    fn drop(&mut self) {
        if Arc::strong_count(&self.state) == 1
            && let Ok(mut state) = self.state.try_lock()
        {
            for w in state.workers.values_mut() {
                if let Some(pid) = w.pid.take() {
                    kill_pid(pid);
                }
            }
        }
    }
}
#[cfg(unix)]
fn kill_pid(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}
#[cfg(not(unix))]
fn kill_pid(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}
fn pump_lines<R: AsyncReadExt + Unpin + Send + 'static>(
    stream: R,
    manager: WorkerManager,
    id: String,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
            let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
            if !trimmed.is_empty()
                && let Some(w) = lock(&manager.state).workers.get_mut(&id)
            {
                ring_push(&mut w.logs, &mut w.log_offset, trimmed);
            }
            line.clear();
        }
    });
}
impl WorkerManager {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn register(&self, spec: ManagedWorkerSpec) {
        lock(&self.state)
            .workers
            .insert(spec.id.clone(), WorkerRuntime::new(spec));
    }
    pub fn list(&self) -> Vec<WorkerSnapshot> {
        lock(&self.state)
            .workers
            .values()
            .map(WorkerRuntime::snapshot)
            .collect()
    }
    pub fn get(&self, id: &str) -> Option<WorkerSnapshot> {
        lock(&self.state)
            .workers
            .get(id)
            .map(WorkerRuntime::snapshot)
    }
    pub fn logs(&self, id: &str) -> Vec<String> {
        lock(&self.state)
            .workers
            .get(id)
            .map(|w| ring_lines(&w.logs, w.log_offset))
            .unwrap_or_default()
    }
    pub fn allocated_memory_mb(&self) -> u64 {
        lock(&self.state)
            .workers
            .values()
            .filter(|w| matches!(w.state, WorkerState::Starting | WorkerState::Ready))
            .map(|w| w.spec.memory_mb)
            .sum()
    }
    fn prepare_start(
        &self,
        id: &str,
        vram_budget_mb: u64,
        overrides: Option<WorkerStartOverrides>,
    ) -> Result<(ManagedWorkerSpec, u64), String> {
        let mut state = lock(&self.state);
        let allocated: u64 = state
            .workers
            .values()
            .filter(|w| {
                w.spec.id != id && matches!(w.state, WorkerState::Starting | WorkerState::Ready)
            })
            .map(|w| w.spec.memory_mb)
            .sum();
        let worker = state
            .workers
            .get_mut(id)
            .ok_or_else(|| format!("worker '{id}' is not registered"))?;
        if matches!(
            worker.state,
            WorkerState::Starting | WorkerState::Ready | WorkerState::Stopping
        ) {
            return Err(format!(
                "worker '{id}' is already {}",
                state_str(worker.state)
            ));
        }
        let memory_mb = worker.spec.memory_mb;
        if memory_mb > 0 && vram_budget_mb > 0 && allocated + memory_mb > vram_budget_mb {
            let message = format!(
                "worker '{id}' needs {memory_mb} MiB but only {} MiB of the {vram_budget_mb} MiB budget is free",
                vram_budget_mb.saturating_sub(allocated)
            );
            worker.last_error = Some(message.clone());
            return Err(message);
        }
        let overrides = overrides.unwrap_or_default();
        let timeout_ms = overrides
            .health_timeout_ms
            .unwrap_or(DEFAULT_HEALTH_TIMEOUT_MS);
        let spec = apply_overrides(&worker.spec, &overrides);
        worker.active_endpoint = Some(spec.endpoint.clone());
        worker.active_model_ref = Some(spec.model_ref.clone());
        worker.state = WorkerState::Starting;
        worker.last_error = None;
        Ok((spec, timeout_ms))
    }
    pub async fn start(
        &self,
        id: &str,
        vram_budget_mb: u64,
        overrides: Option<WorkerStartOverrides>,
    ) -> Result<WorkerSnapshot, String> {
        let (spec, timeout_ms) = self.prepare_start(id, vram_budget_mb, overrides)?;
        let mut command = tokio::process::Command::new(&spec.command);
        command
            .args(&spec.args)
            .envs(&spec.env)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        let mut child = command.spawn().map_err(|error| {
            let message = format!("failed to spawn worker '{id}': {error}");
            self.fail_start(id, &message);
            message
        })?;
        let pid = child.id();
        if let Some(stdout) = child.stdout.take() {
            pump_lines(stdout, self.clone(), id.to_string());
        }
        if let Some(stderr) = child.stderr.take() {
            pump_lines(stderr, self.clone(), id.to_string());
        }
        if let Some(w) = lock(&self.state).workers.get_mut(id) {
            w.pid = pid;
            w.started_at = Some(Utc::now());
            w.child = Some(child);
        }
        let url = format!(
            "{}{}",
            spec.endpoint.trim_end_matches('/'),
            spec.health_path
        );
        let client = reqwest::Client::builder()
            .timeout(POLL)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if self.child_exited(id) {
                let message = format!("worker '{id}' exited before becoming ready");
                self.fail_start(id, &message);
                return Err(message);
            }
            if let Ok(response) = client.get(&url).send().await
                && response.status().is_success()
            {
                let mut state = lock(&self.state);
                if let Some(w) = state.workers.get_mut(id) {
                    w.state = WorkerState::Ready;
                    w.last_health_at = Some(Utc::now());
                    w.last_error = None;
                    return Ok(w.snapshot());
                }
                return Err(format!("worker '{id}' is not registered"));
            }
            if tokio::time::Instant::now() >= deadline {
                let message =
                    format!("worker '{id}' health check at {url} timed out after {timeout_ms} ms");
                self.fail_start(id, &message);
                return Err(message);
            }
            tokio::time::sleep(POLL).await;
        }
    }
    pub async fn stop(&self, id: &str) -> Result<WorkerSnapshot, String> {
        let (child, pid) = {
            let mut state = lock(&self.state);
            let worker = state
                .workers
                .get_mut(id)
                .ok_or_else(|| format!("worker '{id}' is not registered"))?;
            worker.state = WorkerState::Stopping;
            (worker.child.take(), worker.pid.take())
        };
        if let Some(mut child) = child {
            let _ = child.start_kill();
            let _ = child.wait().await;
        } else if let Some(pid) = pid {
            kill_pid(pid);
        }
        let mut state = lock(&self.state);
        let worker = state
            .workers
            .get_mut(id)
            .ok_or_else(|| format!("worker '{id}' is not registered"))?;
        worker.pid = None;
        worker.state = WorkerState::Stopped;
        worker.last_error = None;
        Ok(worker.snapshot())
    }
    pub async fn stop_all(&self) {
        let ids: Vec<String> = lock(&self.state)
            .workers
            .values()
            .filter(|w| w.child.is_some() || w.pid.is_some())
            .map(|w| w.spec.id.clone())
            .collect();
        for id in ids {
            let _ = self.stop(&id).await;
        }
    }
    pub fn session_started(&self, id: &str) {
        self.adjust_sessions(id, 1);
    }
    pub fn session_finished(&self, id: &str) {
        self.adjust_sessions(id, -1);
    }
    fn adjust_sessions(&self, id: &str, delta: isize) {
        if let Some(w) = lock(&self.state).workers.get_mut(id) {
            w.active_sessions = (w.active_sessions as isize + delta).max(0) as usize;
        }
    }
    fn child_exited(&self, id: &str) -> bool {
        let mut state = lock(&self.state);
        let Some(w) = state.workers.get_mut(id) else {
            return true;
        };
        w.child
            .as_mut()
            .map(|c| !matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false)
    }
    fn fail_start(&self, id: &str, message: &str) {
        let (child, pid) = {
            let mut state = lock(&self.state);
            let Some(worker) = state.workers.get_mut(id) else {
                return;
            };
            worker.state = WorkerState::Error;
            worker.last_error = Some(message.to_string());
            (worker.child.take(), worker.pid.take())
        };
        if let Some(mut child) = child {
            let _ = child.start_kill();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        } else if let Some(pid) = pid {
            kill_pid(pid);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn spec(id: &str, endpoint: &str, memory_mb: u64) -> ManagedWorkerSpec {
        ManagedWorkerSpec {
            id: id.into(),
            name: "Mock VLA".into(),
            kind: "vla-worker".into(),
            command: "sleep".into(),
            args: vec!["30".into()],
            cwd: None,
            env: BTreeMap::new(),
            endpoint: endpoint.into(),
            health_path: "/health".into(),
            memory_mb,
            backend: ComputeBackend::Cpu,
            model_ref: "mlx-community/Qwen2.5-VL-7B-Instruct-4bit".into(),
            capabilities: BackendCapabilities::default(),
        }
    }
    #[tokio::test]
    async fn budget_guard_rejects_oversized_worker() {
        let m = WorkerManager::new();
        m.register(spec("local-vla", "http://127.0.0.1:9", 6_000));
        let error = m.start("local-vla", 4_000, None).await.unwrap_err();
        assert!(error.contains("6000 MiB"), "unexpected message: {error}");
        assert_eq!(m.get("local-vla").unwrap().state, WorkerState::Stopped);
        assert_eq!(m.allocated_memory_mb(), 0);
    }
    #[tokio::test]
    async fn register_list_and_session_counters_track_worker() {
        let m = WorkerManager::new();
        assert!(m.list().is_empty());
        m.register(spec("local-vla", "http://127.0.0.1:8765", 5_600));
        m.register(spec("remote-vla", "http://10.0.0.5:8000", 0));
        assert_eq!(m.list().len(), 2);
        assert_eq!(m.get("local-vla").unwrap().state, WorkerState::Stopped);
        assert!(m.get("missing").is_none() && m.allocated_memory_mb() == 0);
        for _ in 0..2 {
            m.session_started("local-vla");
        }
        assert_eq!(m.get("local-vla").unwrap().active_sessions, 2);
        m.session_finished("local-vla");
        assert_eq!(m.get("local-vla").unwrap().active_sessions, 1);
        for _ in 0..2 {
            m.session_finished("local-vla");
        }
        assert_eq!(m.get("local-vla").unwrap().active_sessions, 0);
    }
    #[tokio::test]
    async fn start_polls_health_until_ready_and_stop_reaps_child() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    Ok((mut stream, _)) = listener.accept() => {
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut stream,
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
                    }
                }
            }
        });
        let m = WorkerManager::new();
        m.register(spec("local-vla", &format!("http://{addr}"), 5_600));
        let snapshot = m.start("local-vla", 8_000, None).await.unwrap();
        assert_eq!(snapshot.state, WorkerState::Ready);
        assert!(
            snapshot.pid.is_some()
                && snapshot.started_at.is_some()
                && snapshot.last_health_at.is_some()
        );
        assert_eq!(m.allocated_memory_mb(), 5_600);
        let stopped = m.stop("local-vla").await.unwrap();
        assert_eq!((stopped.state, stopped.pid), (WorkerState::Stopped, None));
        assert_eq!(m.allocated_memory_mb(), 0);
        let _ = tx.send(());
        server.await.unwrap();
    }

    #[test]
    fn overrides_rebase_vlm_worker_flags() {
        let mut vlm = spec("local-vlm", "http://127.0.0.1:8766", 5_200);
        vlm.kind = "vlm-worker".into();
        vlm.args = vec![
            "server.py".into(),
            "--port".into(),
            "8766".into(),
            "--backend".into(),
            "auto".into(),
        ];
        let overridden = apply_overrides(
            &vlm,
            &WorkerStartOverrides {
                port: Some(8877),
                model_ref: Some("Qwen/Qwen2.5-VL-7B-Instruct".into()),
                backend: Some("remote".into()),
                vllm_url: Some("http://192.168.1.40:8000/v1/chat/completions".into()),
                health_timeout_ms: None,
            },
        );
        assert_eq!(overridden.endpoint, "http://127.0.0.1:8877");
        assert_eq!(overridden.model_ref, "Qwen/Qwen2.5-VL-7B-Instruct");
        let args = overridden.args.join(" ");
        assert!(args.contains("--port 8877"), "{args}");
        assert!(args.contains("--backend remote"), "{args}");
        assert!(
            args.contains("--model Qwen/Qwen2.5-VL-7B-Instruct"),
            "{args}"
        );
        assert!(
            args.contains("--remote-url http://192.168.1.40:8000/v1/chat/completions"),
            "{args}"
        );
        // The VLM worker must never get the VLA-specific flag.
        assert!(!args.contains("--vllm-url"), "{args}");
    }

    #[test]
    fn overrides_rebase_asr_worker_flags() {
        let mut asr = spec("local-asr", "http://127.0.0.1:8767", 1_200);
        asr.kind = "asr-worker".into();
        asr.args = vec![
            "server.py".into(),
            "--port".into(),
            "8767".into(),
            "--backend".into(),
            "auto".into(),
        ];
        let overridden = apply_overrides(
            &asr,
            &WorkerStartOverrides {
                port: Some(8878),
                model_ref: Some("large-v3-turbo".into()),
                backend: Some("remote".into()),
                vllm_url: Some("http://192.168.1.40:8000/v1/audio/transcriptions".into()),
                health_timeout_ms: None,
            },
        );
        assert_eq!(overridden.endpoint, "http://127.0.0.1:8878");
        assert_eq!(overridden.model_ref, "large-v3-turbo");
        let args = overridden.args.join(" ");
        assert!(args.contains("--port 8878"), "{args}");
        assert!(args.contains("--backend remote"), "{args}");
        assert!(args.contains("--model large-v3-turbo"), "{args}");
        assert!(
            args.contains("--remote-url http://192.168.1.40:8000/v1/audio/transcriptions"),
            "{args}"
        );
        assert!(!args.contains("--vllm-url"), "{args}");
    }

    #[test]
    fn overrides_ignore_unknown_worker_kinds() {
        let mut other = spec("other", "http://127.0.0.1:9000", 0);
        other.kind = "custom-worker".into();
        let overridden = apply_overrides(
            &other,
            &WorkerStartOverrides {
                port: Some(9100),
                ..Default::default()
            },
        );
        assert_eq!(overridden.endpoint, "http://127.0.0.1:9000");
        assert_eq!(overridden, other);
    }
}
