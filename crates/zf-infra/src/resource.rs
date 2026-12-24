//! Multi-dimensional resource scheduler with shared-weight vs. per-session KV
//! accounting, live memory/VRAM backpressure, priority queueing, and
//! deadlock-free lease suspension for recursive subagents.

use std::collections::{BTreeMap, BinaryHeap};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::hardware::HardwareProfile;
use crate::scheduler::TaskPriority;

/// Multi-dimensional resource demand declared by a task or agent worker.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResourceDemand {
    pub cpu_cores: f32,
    pub ram_mb: u64,
    pub accelerator_memory_mb: u64,
    pub api_slots: u32,
    pub io_weight: f32,
}

impl ResourceDemand {
    /// Lightweight cloud API agent: low CPU/RAM, zero local VRAM, 1 API slot.
    pub const fn cloud_agent() -> Self {
        Self {
            cpu_cores: 0.25,
            ram_mb: 128,
            accelerator_memory_mb: 0,
            api_slots: 1,
            io_weight: 0.1,
        }
    }

    /// Heavy local build/test task (e.g. `cargo build` / `cargo test`).
    pub const fn rust_compile() -> Self {
        Self {
            cpu_cores: 2.0,
            ram_mb: 2_048,
            accelerator_memory_mb: 0,
            api_slots: 0,
            io_weight: 0.8,
        }
    }

    /// Incremental KV cache session against an already-resident shared local model.
    pub const fn local_inference_session(kv_mb: u64) -> Self {
        Self {
            cpu_cores: 0.5,
            ram_mb: 256,
            accelerator_memory_mb: kv_mb,
            api_slots: 0,
            io_weight: 0.1,
        }
    }

    /// Real-time desktop computer-use loop (capture + GUI action + model).
    pub const fn computer_use() -> Self {
        Self {
            cpu_cores: 1.0,
            ram_mb: 512,
            accelerator_memory_mb: 512,
            api_slots: 1,
            io_weight: 0.4,
        }
    }
}

/// Physical and logical resource ceiling managed by [`MultiResourceScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResourceCapacity {
    pub cpu_cores: f32,
    pub ram_mb: u64,
    pub accelerator_memory_mb: u64,
    pub api_slots: u32,
    /// When `true` (Apple Silicon unified memory), host RAM and accelerator
    /// memory draw from one shared memory pool (`ram_mb`).
    /// When `false` (NVIDIA discrete GPU), VRAM and host RAM are accounted
    /// separately while still enforcing both ceilings.
    pub unified_memory: bool,
}

impl ResourceCapacity {
    /// Derives a [`ResourceCapacity`] from a probed [`HardwareProfile`].
    pub fn from_hardware(hw: &HardwareProfile, api_slots: u32) -> Self {
        let unified_memory = hw.accelerators.iter().any(|a| a.unified_memory);
        let vram_budget_mb = hw.total_vram_budget_mb();
        // Reserve 15% of host RAM for the OS and desktop UI.
        let usable_ram_mb = (hw.ram_total_mb * 85) / 100;
        Self {
            cpu_cores: (hw.cpu_cores.max(1) as f32),
            ram_mb: usable_ram_mb.max(1_024),
            accelerator_memory_mb: if unified_memory {
                vram_budget_mb.min(usable_ram_mb)
            } else {
                vram_budget_mb
            },
            api_slots: api_slots.max(1),
            unified_memory,
        }
    }
}

/// Real-time host pressure telemetry fed into [`MultiResourceScheduler`] for
/// dynamic backpressure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PressureSample {
    /// Host RAM pressure in `0.0..=1.0`.
    pub memory_pressure: f32,
    /// Accelerator VRAM pressure in `0.0..=1.0`.
    pub vram_pressure: f32,
    /// Normalized CPU load in `0.0..=1.0`.
    pub cpu_load_ratio: f32,
}

/// Best-effort non-blocking host pressure probe. Never fails.
pub fn sample_live_pressure() -> PressureSample {
    // Conservative zero-overhead fallback; platform probes can override via
    // `MultiResourceScheduler::update_pressure`.
    PressureSample::default()
}

/// Observable snapshot of scheduler capacity, allocations, and backpressure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub total_capacity: ResourceCapacity,
    pub effective_capacity: ResourceCapacity,
    pub pressure: PressureSample,
    pub shared_weights_mb: u64,
    pub allocated_cpu_cores: f32,
    pub allocated_ram_mb: u64,
    pub allocated_accelerator_memory_mb: u64,
    pub allocated_api_slots: u32,
    pub active_leases: usize,
    pub queued_waiters: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WaiterEntry {
    priority_rank: u8,
    seq: u64,
}

impl Ord for WaiterEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Higher priority_rank first; ties broken by smaller seq (FIFO).
        self.priority_rank
            .cmp(&other.priority_rank)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl PartialOrd for WaiterEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn priority_rank(priority: TaskPriority) -> u8 {
    match priority {
        TaskPriority::ComputerUseRealtime => 4,
        TaskPriority::Interactive => 3,
        TaskPriority::Subagent => 2,
        TaskPriority::BackgroundBot => 1,
    }
}

struct SchedulerState {
    capacity: ResourceCapacity,
    pressure: PressureSample,
    shared_weights: BTreeMap<String, u64>,
    allocated_cpu_cores: f32,
    allocated_ram_mb: u64,
    allocated_accelerator_memory_mb: u64,
    allocated_api_slots: u32,
    active_leases: usize,
    next_seq: u64,
    waiters: BinaryHeap<WaiterEntry>,
    active_waiter_seqs: BTreeMap<u64, u8>,
}

impl SchedulerState {
    fn shared_weights_mb(&self) -> u64 {
        self.shared_weights.values().copied().sum()
    }

    fn effective_capacity(&self) -> ResourceCapacity {
        let mem_scale = if self.pressure.memory_pressure > 0.80 {
            let excess = ((self.pressure.memory_pressure - 0.80) / 0.20).clamp(0.0, 1.0);
            (1.0 - excess * 0.70).max(0.25)
        } else {
            1.0
        };
        let vram_scale = if self.pressure.vram_pressure > 0.85 {
            let excess = ((self.pressure.vram_pressure - 0.85) / 0.15).clamp(0.0, 1.0);
            (1.0 - excess * 0.75).max(0.20)
        } else {
            1.0
        };
        let cpu_scale = if self.pressure.cpu_load_ratio > 0.85 {
            0.70
        } else {
            1.0
        };

        let mut eff = self.capacity;
        eff.cpu_cores = (eff.cpu_cores * cpu_scale).max(0.5);
        eff.ram_mb = ((eff.ram_mb as f32) * mem_scale).round() as u64;
        eff.accelerator_memory_mb = if eff.unified_memory {
            ((eff.accelerator_memory_mb as f32) * mem_scale.min(vram_scale)).round() as u64
        } else {
            ((eff.accelerator_memory_mb as f32) * vram_scale).round() as u64
        };
        eff
    }

    fn can_fit(&self, demand: ResourceDemand) -> bool {
        let eff = self.effective_capacity();
        if self.allocated_cpu_cores + demand.cpu_cores > eff.cpu_cores + 1e-4 {
            return false;
        }
        if self.allocated_api_slots.saturating_add(demand.api_slots) > eff.api_slots {
            return false;
        }
        let shared = self.shared_weights_mb();
        if eff.unified_memory {
            let total_mem = shared
                .saturating_add(self.allocated_ram_mb)
                .saturating_add(self.allocated_accelerator_memory_mb)
                .saturating_add(demand.ram_mb)
                .saturating_add(demand.accelerator_memory_mb);
            if total_mem > eff.ram_mb {
                return false;
            }
            let total_accel = shared
                .saturating_add(self.allocated_accelerator_memory_mb)
                .saturating_add(demand.accelerator_memory_mb);
            if demand.accelerator_memory_mb > 0 && total_accel > eff.accelerator_memory_mb {
                return false;
            }
        } else {
            if self.allocated_ram_mb.saturating_add(demand.ram_mb) > eff.ram_mb {
                return false;
            }
            let total_vram = shared
                .saturating_add(self.allocated_accelerator_memory_mb)
                .saturating_add(demand.accelerator_memory_mb);
            if demand.accelerator_memory_mb > 0 && total_vram > eff.accelerator_memory_mb {
                return false;
            }
        }
        true
    }

    fn allocate(&mut self, demand: ResourceDemand) {
        self.allocated_cpu_cores += demand.cpu_cores;
        self.allocated_ram_mb = self.allocated_ram_mb.saturating_add(demand.ram_mb);
        self.allocated_accelerator_memory_mb = self
            .allocated_accelerator_memory_mb
            .saturating_add(demand.accelerator_memory_mb);
        self.allocated_api_slots = self.allocated_api_slots.saturating_add(demand.api_slots);
        self.active_leases += 1;
    }

    fn release(&mut self, demand: ResourceDemand) {
        self.allocated_cpu_cores = (self.allocated_cpu_cores - demand.cpu_cores).max(0.0);
        self.allocated_ram_mb = self.allocated_ram_mb.saturating_sub(demand.ram_mb);
        self.allocated_accelerator_memory_mb = self
            .allocated_accelerator_memory_mb
            .saturating_sub(demand.accelerator_memory_mb);
        self.allocated_api_slots = self.allocated_api_slots.saturating_sub(demand.api_slots);
        self.active_leases = self.active_leases.saturating_sub(1);
    }

    fn purge_stale_head(&mut self) {
        while let Some(top) = self.waiters.peek() {
            if !self.active_waiter_seqs.contains_key(&top.seq) {
                self.waiters.pop();
            } else {
                break;
            }
        }
    }

    fn highest_waiting_rank(&mut self) -> Option<u8> {
        self.purge_stale_head();
        self.waiters.peek().map(|entry| entry.priority_rank)
    }
}

/// Thread-safe multi-resource admission controller and scheduler.
#[derive(Clone)]
pub struct MultiResourceScheduler {
    state: Arc<Mutex<SchedulerState>>,
    notify: Arc<Notify>,
}

impl std::fmt::Debug for MultiResourceScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultiResourceScheduler")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl MultiResourceScheduler {
    pub fn new(capacity: ResourceCapacity) -> Self {
        Self {
            state: Arc::new(Mutex::new(SchedulerState {
                capacity,
                pressure: PressureSample::default(),
                shared_weights: BTreeMap::new(),
                allocated_cpu_cores: 0.0,
                allocated_ram_mb: 0,
                allocated_accelerator_memory_mb: 0,
                allocated_api_slots: 0,
                active_leases: 0,
                next_seq: 0,
                waiters: BinaryHeap::new(),
                active_waiter_seqs: BTreeMap::new(),
            })),
            notify: Arc::new(Notify::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SchedulerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a resident shared model's weight footprint once so N concurrent
    /// sessions only pay incremental KV cache memory.
    pub fn register_shared_model(&self, model_id: impl Into<String>, weights_mb: u64) {
        self.lock().shared_weights.insert(model_id.into(), weights_mb);
    }

    /// Unregisters a shared model when its worker stops and wakes waiters.
    pub fn unregister_shared_model(&self, model_id: &str) {
        self.lock().shared_weights.remove(model_id);
        self.notify.notify_waiters();
    }

    /// Updates live pressure telemetry and wakes waiters if headroom opened up.
    pub fn update_pressure(&self, sample: PressureSample) {
        self.lock().pressure = sample;
        self.notify.notify_waiters();
    }

    /// Non-blocking admission attempt.
    pub fn try_acquire(&self, demand: ResourceDemand) -> Option<ResourceLease> {
        let mut state = self.lock();
        if state.can_fit(demand) {
            state.allocate(demand);
            Some(ResourceLease {
                scheduler: self.clone(),
                demand,
                released: false,
            })
        } else {
            None
        }
    }

    /// Priority-ordered async acquisition with cancel-safe waiter cleanup.
    pub async fn acquire(&self, demand: ResourceDemand, priority: TaskPriority) -> ResourceLease {
        let rank = priority_rank(priority);
        let seq = {
            let mut state = self.lock();
            if state.active_waiter_seqs.is_empty() && state.can_fit(demand) {
                state.allocate(demand);
                return ResourceLease {
                    scheduler: self.clone(),
                    demand,
                    released: false,
                };
            }
            let seq = state.next_seq;
            state.next_seq = state.next_seq.wrapping_add(1);
            state.waiters.push(WaiterEntry {
                priority_rank: rank,
                seq,
            });
            state.active_waiter_seqs.insert(seq, rank);
            seq
        };

        struct WaiterCleanup {
            state: Arc<Mutex<SchedulerState>>,
            notify: Arc<Notify>,
            seq: u64,
            active: bool,
        }
        impl Drop for WaiterCleanup {
            fn drop(&mut self) {
                if self.active {
                    let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.active_waiter_seqs.remove(&self.seq);
                    state.purge_stale_head();
                    drop(state);
                    self.notify.notify_waiters();
                }
            }
        }
        let mut cleanup = WaiterCleanup {
            state: Arc::clone(&self.state),
            notify: Arc::clone(&self.notify),
            seq,
            active: true,
        };

        loop {
            let notified = self.notify.notified();
            {
                let mut state = self.lock();
                let top_rank = state.highest_waiting_rank().unwrap_or(0);
                // Only admit if no strictly higher-priority waiter is ahead of us.
                if rank >= top_rank && state.can_fit(demand) {
                    state.active_waiter_seqs.remove(&seq);
                    state.purge_stale_head();
                    state.allocate(demand);
                    cleanup.active = false;
                    drop(state);
                    // Cascade wakeup to remaining waiters if capacity remains.
                    self.notify.notify_waiters();
                    return ResourceLease {
                        scheduler: self.clone(),
                        demand,
                        released: false,
                    };
                }
            }
            notified.await;
        }
    }

    pub fn snapshot(&self) -> ResourceSnapshot {
        let mut state = self.lock();
        state.purge_stale_head();
        ResourceSnapshot {
            total_capacity: state.capacity,
            effective_capacity: state.effective_capacity(),
            pressure: state.pressure,
            shared_weights_mb: state.shared_weights_mb(),
            allocated_cpu_cores: state.allocated_cpu_cores,
            allocated_ram_mb: state.allocated_ram_mb,
            allocated_accelerator_memory_mb: state.allocated_accelerator_memory_mb,
            allocated_api_slots: state.allocated_api_slots,
            active_leases: state.active_leases,
            queued_waiters: state.active_waiter_seqs.len(),
        }
    }
}

/// RAII resource lease that releases allocated capacity on drop.
pub struct ResourceLease {
    scheduler: MultiResourceScheduler,
    demand: ResourceDemand,
    released: bool,
}

impl ResourceLease {
    pub fn demand(&self) -> ResourceDemand {
        self.demand
    }

    /// Releases held capacity immediately and returns a [`SuspendedLease`] that
    /// can re-acquire the same demand after awaiting child subagents, preventing
    /// parent-waits-on-child slot deadlocks in recursive swarms.
    pub fn suspend(mut self) -> SuspendedLease {
        if !self.released {
            self.scheduler.lock().release(self.demand);
            self.released = true;
            self.scheduler.notify.notify_waiters();
        }
        SuspendedLease {
            scheduler: self.scheduler.clone(),
            demand: self.demand,
        }
    }
}

impl Drop for ResourceLease {
    fn drop(&mut self) {
        if !self.released {
            self.scheduler.lock().release(self.demand);
            self.released = true;
            self.scheduler.notify.notify_waiters();
        }
    }
}

/// A suspended parent lease whose slots have been returned to the scheduler
/// while waiting on recursive children.
pub struct SuspendedLease {
    scheduler: MultiResourceScheduler,
    demand: ResourceDemand,
}

impl SuspendedLease {
    pub async fn resume(self, priority: TaskPriority) -> ResourceLease {
        self.scheduler.acquire(self.demand, priority).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_agents_and_rust_compile_coexist_under_multi_resource_limits() {
        let cap = ResourceCapacity {
            cpu_cores: 8.0,
            ram_mb: 16_384,
            accelerator_memory_mb: 16_384,
            api_slots: 12,
            unified_memory: false,
        };
        let sched = MultiResourceScheduler::new(cap);

        // 10 concurrent cloud agents consume minimal CPU/RAM and 10 API slots.
        let mut cloud_leases = Vec::new();
        for _ in 0..10 {
            cloud_leases.push(
                sched
                    .try_acquire(ResourceDemand::cloud_agent())
                    .expect("cloud agent fits"),
            );
        }
        // 2 Rust compile tasks fit in remaining 5.5 CPU cores (each needs 2.0).
        let c1 = sched
            .try_acquire(ResourceDemand::rust_compile())
            .expect("compile 1 fits");
        let c2 = sched
            .try_acquire(ResourceDemand::rust_compile())
            .expect("compile 2 fits");
        // 3rd compile exceeds remaining 1.5 CPU cores even though API slots remain.
        assert!(sched.try_acquire(ResourceDemand::rust_compile()).is_none());

        drop(c1);
        drop(c2);
        drop(cloud_leases);
        assert_eq!(sched.snapshot().active_leases, 0);
    }

    #[test]
    fn shared_weights_accounted_once_for_apple_unified_and_nvidia_discrete() {
        // Apple Unified: 32 GB total -> 24 GB usable, 12 GB shared model weights, 8 x 512 MB KV fits!
        let apple = MultiResourceScheduler::new(ResourceCapacity {
            cpu_cores: 10.0,
            ram_mb: 24_576,
            accelerator_memory_mb: 22_000,
            api_slots: 16,
            unified_memory: true,
        });
        apple.register_shared_model("qwen-7b-mlx", 12_000);
        let mut sessions = Vec::new();
        for _ in 0..8 {
            sessions.push(
                apple
                    .try_acquire(ResourceDemand::local_inference_session(512))
                    .expect("8 KV sessions share 1x weights on Apple Unified"),
            );
        }
        assert_eq!(apple.snapshot().shared_weights_mb, 12_000);
        assert_eq!(apple.snapshot().allocated_accelerator_memory_mb, 4_096);
        drop(sessions);

        // NVIDIA Discrete: 16 GB VRAM + 64 GB RAM, 10 GB shared model weights,
        // 8 x 512 MB KV fits in VRAM while 16 GB host RAM remains unaffected by weights.
        let nvidia = MultiResourceScheduler::new(ResourceCapacity {
            cpu_cores: 16.0,
            ram_mb: 56_000,
            accelerator_memory_mb: 15_000,
            api_slots: 32,
            unified_memory: false,
        });
        nvidia.register_shared_model("vllm-8b", 10_000);
        let mut nv_sessions = Vec::new();
        for _ in 0..8 {
            nv_sessions.push(
                nvidia
                    .try_acquire(ResourceDemand::local_inference_session(512))
                    .expect("8 KV sessions fit in discrete VRAM"),
            );
        }
        assert_eq!(nvidia.snapshot().allocated_accelerator_memory_mb, 4_096);
        assert_eq!(nvidia.snapshot().allocated_ram_mb, 8 * 256);
    }

    #[test]
    fn live_backpressure_throttles_and_recovers() {
        let sched = MultiResourceScheduler::new(ResourceCapacity {
            cpu_cores: 8.0,
            ram_mb: 8_192,
            accelerator_memory_mb: 8_192,
            api_slots: 8,
            unified_memory: true,
        });
        let held = sched
            .try_acquire(ResourceDemand::rust_compile())
            .expect("initial compile fits");
        // Spike memory pressure to 95% -> effective RAM shrinks sharply.
        sched.update_pressure(PressureSample {
            memory_pressure: 0.95,
            vram_pressure: 0.95,
            cpu_load_ratio: 0.5,
        });
        assert!(
            sched.try_acquire(ResourceDemand::rust_compile()).is_none(),
            "high pressure must throttle heavy admissions"
        );
        // Relieve pressure -> admissions resume.
        sched.update_pressure(PressureSample::default());
        assert!(sched.try_acquire(ResourceDemand::rust_compile()).is_some());
        drop(held);
    }

    #[tokio::test]
    async fn higher_priority_wakes_before_background() {
        let sched = MultiResourceScheduler::new(ResourceCapacity {
            cpu_cores: 4.0,
            ram_mb: 4_096,
            accelerator_memory_mb: 0,
            api_slots: 1,
            unified_memory: false,
        });
        let blocker = sched
            .try_acquire(ResourceDemand::cloud_agent())
            .expect("blocker holds sole slot");

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        let s1 = sched.clone();
        let o1 = Arc::clone(&order);
        let bg = tokio::spawn(async move {
            let _lease = s1
                .acquire(ResourceDemand::cloud_agent(), TaskPriority::BackgroundBot)
                .await;
            o1.lock().unwrap().push("bg");
        });

        // Give bg a moment to enqueue first.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let s2 = sched.clone();
        let o2 = Arc::clone(&order);
        let fg = tokio::spawn(async move {
            let _lease = s2
                .acquire(ResourceDemand::cloud_agent(), TaskPriority::Interactive)
                .await;
            o2.lock().unwrap().push("interactive");
        });

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        drop(blocker);

        fg.await.unwrap();
        bg.await.unwrap();
        assert_eq!(*order.lock().unwrap(), vec!["interactive", "bg"]);
    }

    #[tokio::test]
    async fn parent_suspend_prevents_recursive_subagent_deadlock() {
        // Only 2 API slots total: 2 parents hold both slots simultaneously,
        // each suspends its lease to spawn 2 children, then resumes cleanly.
        let sched = MultiResourceScheduler::new(ResourceCapacity {
            cpu_cores: 8.0,
            ram_mb: 8_192,
            accelerator_memory_mb: 0,
            api_slots: 2,
            unified_memory: false,
        });

        let mut parents = Vec::new();
        for _ in 0..2 {
            let s = sched.clone();
            parents.push(tokio::spawn(async move {
                let lease = s
                    .acquire(ResourceDemand::cloud_agent(), TaskPriority::Interactive)
                    .await;
                let suspended = lease.suspend();
                let mut children = Vec::new();
                for _ in 0..2 {
                    let cs = s.clone();
                    children.push(tokio::spawn(async move {
                        let _child_lease = cs
                            .acquire(ResourceDemand::cloud_agent(), TaskPriority::Subagent)
                            .await;
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }));
                }
                for child in children {
                    child.await.unwrap();
                }
                let _resumed = suspended.resume(TaskPriority::Interactive).await;
            }));
        }

        let joined = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            for p in parents {
                p.await.unwrap();
            }
        })
        .await;
        assert!(joined.is_ok(), "recursive parents must not deadlock");
        assert_eq!(sched.snapshot().active_leases, 0);
    }
}
