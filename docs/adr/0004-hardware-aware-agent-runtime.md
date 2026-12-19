# ADR-0004: Hardware-Aware Unified Agent Runtime (`zf-infra`)

- **Status**: Accepted
- **Date**: 2026-12-19
- **Context**: ZenForge (`zenforge-rs`)

## 1. Decision & Positioning

**ZenForge — A Hardware-aware Agent Runtime integrating Agent Harness and AI Infrastructure.**

Rather than treating AI Infrastructure as an unrelated sidecar or a thin "local model URL" setting, ZenForge unifies three architectural layers inside a single Rust runtime:

```text
+-------------------------------------------------------------------+
| 1. Agent Harness Layer                                            |
|    Agent · Team DAG · Swarm · Always-On Bots · Memory · Skills    |
|    Tools · MCP · Web · Computer Use (Freefall/VLA) · ACP          |
+-------------------------------------------------------------------+
| 2. Unified Runtime Layer (Core)                                   |
|    Task Scheduling · Capability Routing · Context Management      |
|    Resource Allocation · Lifecycle Management · Observability     |
+-------------------------------------------------------------------+
| 3. AI Infrastructure Layer (`crates/zf-infra` + `workers/`)       |
|    Hardware Probe (Metal / CUDA / CPU / Remote)                   |
|    Model & Capability Registry · Managed Worker Lifecycle         |
|    Cache & Session Affinity · Cloud API + Local MLX / vLLM        |
+-------------------------------------------------------------------+
```

## 2. Why Agent-Aware Infrastructure?

Traditional deployments split Agent Harness and Inference Infrastructure behind a stateless HTTP wall: the harness knows task semantics (priority, latency sensitivity, subagent fan-out, session completion), while the inference server sees only anonymous HTTP completions.

Bridging them through the Unified Runtime enables:

1. **Priority-aware routing**: real-time Computer Use (`ComputerUseRealtime`) and interactive turns (`Interactive`) outrank background Bots (`BackgroundBot`) and speculative subagents (`Subagent`).
2. **Hardware-aware concurrency**: `team_run` and subagent swarms derive safe concurrency bounds from live free RAM/VRAM and active local workers instead of hardcoded constants.
3. **Capability-based model routing**: requests ask for capabilities (`Text`, `Vision`, `GuiVla`, `ToolUse`, `Reasoning`) with latency/locality hints; the router chooses between Cloud APIs, managed local Metal/MLX workers, or remote CUDA/vLLM nodes.
4. **Session-aware lifecycle**: managed workers track active session counts and memory budgets, auto-starting on demand, staying warm while runs are active, and cleanly shutting down on idle or server exit.

## 3. Crate Boundaries

- **`crates/zf-infra`** (new):
  - `hardware.rs`: cross-platform hardware probe (Apple Silicon Metal + unified RAM budget via `sysctl`, NVIDIA CUDA VRAM via `nvidia-smi`, CPU core count).
  - `registry.rs`: `ModelDescriptor` & persistent `ModelRegistry` (`infra-registry.json`) declaring capabilities, backend (`CloudApi | Mlx | Vllm | LlamaCpp | RemoteNode`), memory footprint, and endpoint.
  - `worker.rs`: `WorkerManager` — spawns, health-probes (`GET /health`), captures bounded stdout/stderr log rings, enforces memory budgets, and terminates managed local workers cleanly on stop/drop.
  - `scheduler.rs`: `CapabilityRouter` & `ResourceScheduler` — priority-aware capability routing, `recommended_swarm_concurrency`, and session affinity tracking.
- **`crates/zf-server/src/infra_api.rs`**:
  - Exposes `GET /infra/status`, `GET/POST/DELETE /infra/models`, `POST /infra/workers/{id}/start|stop`, `GET /infra/workers/{id}/logs`, and `POST /infra/route`.
  - Automatically syncs a `Ready` managed `GuiVla` worker's endpoint into `zf-computer-use` (`ComputerUseConfig`) so Freefall + Local VLA forms the first end-to-end vertical slice.
- **`workers/vla-worker/`**:
  - `uv`-managed dual-backend Python inference worker implementing `zf-computer-use`'s `/health` + `/predict` contract over **`mlx`** (Apple Silicon Metal: `Qwen2.5-VL` / `UI-TARS`), **`vllm`** (NVIDIA CUDA / remote OpenAI-compatible VLM), and **`mock`** (zero-download deterministic verification backend).

## 4. Non-Goals

ZenForge does **not** reimplement CUDA kernels, MLX, or vLLM from scratch. It orchestrates those mature inference engines as first-class managed workers under a unified, hardware-aware Rust runtime.
