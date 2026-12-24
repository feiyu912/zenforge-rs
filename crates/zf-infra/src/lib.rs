//! `zf-infra`: the AI Infrastructure layer of the ZenForge hardware-aware
//! unified agent runtime (see `docs/adr/0004-hardware-aware-agent-runtime.md`).
//!
//! The crate is split into four cooperating modules:
//!
//! * [`hardware`] — cross-platform hardware probe: CPU/RAM facts, accelerator
//!   detection (`Metal` unified memory on Apple Silicon, `Cuda` VRAM on NVIDIA
//!   hosts, `Cpu` otherwise) and their budgeted shares.
//! * [`registry`] — persistent model & capability registry declaring which
//!   models exist, which [`registry::ModelCapability`] each satisfies, which
//!   backend it runs on, its memory footprint and its endpoint.
//! * [`worker`] — managed worker lifecycle: spawn local inference processes,
//!   poll `<endpoint><health_path>` until ready, keep a bounded log ring,
//!   enforce memory budgets, track sessions and terminate cleanly.
//! * [`scheduler`] — capability router and resource scheduler:
//!   priority-aware [`scheduler::InfraManager::route`] decisions, hardware-
//!   aware [`scheduler::InfraManager::recommended_swarm_concurrency`] and a
//!   unified [`scheduler::InfraStatus`] snapshot.
//!
//! All types are plain `serde`-friendly data so `zf-server` can expose them
//! over its HTTP surface without extra adapters.

pub mod capabilities;
pub mod hardware;
pub mod registry;
pub mod resource;
pub mod scheduler;
pub mod worker;

pub use capabilities::BackendCapabilities;
pub use hardware::{AcceleratorInfo, ComputeBackend, HardwareProfile, probe_local_hardware};
pub use registry::{ModelCapability, ModelDescriptor, ModelRegistry};
pub use resource::{
    MultiResourceScheduler, PressureSample, ResourceCapacity, ResourceDemand, ResourceLease,
    ResourceSnapshot, SuspendedLease, sample_live_pressure,
};
pub use scheduler::{
    CapabilityRequest, InfraManager, InfraStatus, RoutingDecision, TaskPriority,
    local_asr_venv_installed,
};
pub use worker::{
    ManagedWorkerSpec, WorkerManager, WorkerSnapshot, WorkerStartOverrides, WorkerState,
};
