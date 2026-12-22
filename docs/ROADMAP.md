# ZenForge Harness Evolution Roadmap

> **Design Principle**: ZenForge is a **modular, pluggable Base Agent Harness** tightly coupled with **AI Infrastructure (`zf-infra`)**.
> Every major capability below is designed behind explicit Rust traits and feature gates so individual subsystems can be benchmarked, swapped, and pushed to extreme optimization — **incrementally, one milestone at a time**, never as a risky big-bang rewrite.

---

## Status Overview

| Pillar | Area | Target Crates | Status |
| :--- | :--- | :--- | :--- |
| **0** | **Product-Grade Bilingual README + Real Screenshots** | `README.md`, `README.zh-CN.md`, `docs/screenshots/` | ✅ Done |
| **1** | **Prompt Engineering & Prompt Caching Architecture** | `zf-prompt`, `zf-model`, `zf-server` | 📋 Planned |
| **2** | **Auto-Compaction & Pluggable 3-Strategy Compaction** | `zf-compaction`, `zf-runtime`, `zf-server` | 📋 Planned |
| **3** | **Pluggable Multi-Mode Swarm + Autonomous Subagents + Infra Coupling** | `zf-subagent`, `zf-infra`, `zf-runtime` | 📋 Planned |
| **4** | **3-Layer "Human Dreaming" Memory Architecture** | `zf-memory`, `zf-server` | 🟡 Layer 2/3 Foundation Done (`OwnerProfile`), Layer 1 + Dreaming Pass Planned |
| **5** | **Skill Self-Optimization & Tool-as-Cache Replay Loop** | `zf-skills`, `zf-tools`, `zf-runtime` | 📋 Planned |
| **6** | **Independent Research Track: `Cache × Compaction × Swarm × Infra`** | `docs/research/`, benchmarks | 🔬 Pluggable Research Track |

---

## Pillar 0 — Product-Grade Bilingual Documentation & Visuals (Now)

- [x] Capture crisp, real product screenshots of ZenForge (`docs/screenshots/`):
  - Main Workspace & Streaming Chat
  - ZenPilot Standalone Desktop Control
  - Multi-Agent Teams & Extensions (Pre-installed Office/Life Skills + MCP)
- [x] Write market-ready **English `README.md`** with product positioning, architecture diagram, feature showcase, quickstart, and screenshots.
- [x] Write matching **Chinese `README.zh-CN.md`** linked cleanly from the top of `README.md`.

---

## Pillar 1 — Prompt Engineering & Prompt Caching Architecture

**Goal**: Maximize KV / Prompt Cache hit rate across multi-turn chats, `/go` goal loops, and parallel subagent swarms — cutting latency and token spend dramatically.

- [ ] **1.1 Static vs. Dynamic Prompt Layering (`zf-prompt`)**:
  - Split assembled prompts into a **byte-stable Static Prefix** (base harness rules, tool schemas, stable workspace instructions, skill index) and a **Dynamic Tail** (live timestamps, volatile status, recent dynamic memory updates).
  - Guarantee deterministic ordering of tools, skills, and instruction blocks so prefix hashes never jitter between turns.
- [ ] **1.2 Provider-Aware Cache Breakpoints (`zf-model`)**:
  - Add pluggable `PromptCachePolicy` trait supporting Anthropic `cache_control` breakpoints, OpenAI/DeepSeek automatic prefix-caching layout, and local MLX/vLLM prefix-cache hints.
- [ ] **1.3 Cache Telemetry & Savings Accounting (`zf-telemetry`, `zf-server`)**:
  - Record `cached_input_tokens`, cache hit ratio, and estimated cost/latency savings per turn and per swarm run, exposed in UI & telemetry.

---

## Pillar 2 — Auto-Compaction & Pluggable 3-Strategy Compaction

**Goal**: Never hit context wall or silently degrade on long sessions; keep all 3 compaction strategies pluggable so they can be A/B tested and combined.

- [ ] **2.1 Threshold-Triggered Auto-Compaction (`zf-runtime`)**:
  - Automatically trigger compaction before a model call when estimated context utilization exceeds a configurable threshold (e.g., `78%` of active model context window), with clear UI event notifications.
- [ ] **2.2 Pluggable `CompactionStrategy` Trait (`zf-compaction`)**:
  - Expose a clean trait so strategies can be selected, chained, or benchmarked via config:
    1. **Strategy A — Tool-Output Pruning (Micro-Compaction)**: Compact bulky/stale tool outputs (file dumps, long shell logs, old search payloads) into terse references while keeping conversation turns and the cached prefix intact.
    2. **Strategy B — Recency-Weighted Sliding Compression**: Keep the most recent `N` turns verbatim and progressively compress or evict older middle turns.
    3. **Strategy C — Full Structured Overview Re-Summary**: Generate a holistic structured checkpoint (goal, confirmed facts, modified files, decisions, open blockers, next steps) and reset the message history cleanly.
    4. **Hybrid Pipeline**: Run Strategy A first (cheapest, cache-friendly), escalate to Strategy B or C only when pressure remains high.
- [ ] **2.3 Compaction Evaluation Hook**:
  - Log before/after tokens, cache-hit preservation, and task-completion quality so we can empirically determine the best default per workload.

---

## Pillar 3 — Pluggable Multi-Mode Agent Swarm, Spontaneous Subagents & Infra Coupling

**Goal**: Match the right execution topology to the task automatically — massive parallel swarm for research/analysis, focused worktree-isolated subagents for coding — and tie scheduling directly into `zf-infra` and Prompt Caching.

- [ ] **3.1 Spontaneous Subagent Delegation (Core Harness Behavior)**:
  - Bake automatic delegation heuristics into the core harness so the lead agent proactively spawns lightweight subagents for codebase exploration, multi-file search, bug localization, and small self-contained tasks **without the user explicitly asking for subagents**.
- [ ] **3.2 Mode-Aware Execution (Research vs. Coding)**:
  - **Research / Analysis / Bug-Hunt Mode**: Parallel read-only fan-out swarm over codebase slices, logs, or web sources.
  - **Coding / Implementation Mode**: Linear lead orchestrator + isolated **Git Worktree** subagents (`write_isolated`) with automated diff verification and merge-back.
- [ ] **3.3 Pluggable `SwarmTopology` Trait (`zf-subagent`)**:
  1. **Task Board + Lease/Mutex Topology**: Shared task board with atomic claim leases, heartbeat TTLs, and a **starvation/deadlock watchdog** so idle workers never stall behind locked tasks.
  2. **Orchestrator / Hierarchical DAG Topology**: Lead planner fans out typed role workers and synthesizes results.
  3. **Recursive Subagents Topology**: Depth-bounded (`max_depth`) subagents capable of spawning their own helper subagents for deep research trees.
- [ ] **3.4 Deep `zf-infra` & Cache Coupling**:
  - Couple swarm concurrency and worker placement directly with `zf-infra` hardware telemetry (Apple Silicon unified memory / NVIDIA VRAM budget, local worker queue depth, remote API rate limits) and shared static prompt prefixes so 5–20 parallel agents reuse the same KV prefix.

---

## Pillar 4 — 3-Layer "Human Dreaming" Memory Architecture

**Goal**: Deepen understanding of the user and ongoing projects across time while keeping prompt footprint strictly bounded and zero-distraction.

- [ ] **4.1 Layer 1 — Session Memory (Working Scratchpad)**:
  - Structured per-session working memory (current goal, key findings, file map, active constraints) automatically maintained and preserved across compaction boundaries.
- [x] **4.2 Layer 2 — Cross-Session Memory (Durable Facts)**:
  - Scoped `User` and `Project` memories (`zf-memory`) with explicit/auto policy gates.
- [ ] **4.3 Layer 3 — "Dreaming" Consolidation Pass (`memory_profile.rs` → `zf-memory`)**:
  - Upgrade the current `OwnerProfile` distiller into a full periodic **"Dreaming" consolidator** that re-organizes, deduplicates, prunes stale entries, and merges Cross-Session Memory into a razor-sharp, strictly character-bounded portrait (`default 600 chars`) that enhances collaboration without ever derailing active project execution.

---

## Pillar 5 — Skill Self-Optimization & Tool-as-Cache Replay Loop

**Goal**: Treat distilled skills and verified deterministic scripts as a higher-level execution cache — turning expensive multi-step reasoning into fast, repeatable replay.

- [ ] **5.1 Implicit 5-Stage Lifecycle (`Attempt → Reflect → Build → Qualify → Replay`)**:
  1. **Attempt**: Solve a non-trivial or recurring task normally (e.g., disassembling/analyzing binaries, parsing a complex repo subsystem, generating structured reports).
  2. **Reflect**: Identify repeatable steps, failure modes, and reusable scripts/recipes.
  3. **Build**: Draft a candidate `SKILL.md` or cached deterministic helper script.
  4. **Qualify**: Run automated verification checks (syntax, determinism, output quality) before promoting out of draft status.
  5. **Replay**: Automatically surface and reuse the qualified skill/tool on future matching tasks (Tool-as-Cache).
- [ ] **5.2 Pluggable `SkillOptimizer` Hook**:
  - Opt-in / configurable so it runs quietly in the background without interfering with fast one-off tasks.

---

## Pillar 6 — Independent Research Track: `Cache × Compaction × Swarm × Infra`

**Goal**: Treat the interaction between **Prompt Caching**, **Compaction**, **Swarm / `/go` Goal Loops**, and **Local/Remote Inference Infra** as a dedicated, pluggable research module.

- [ ] Define reproducible benchmark harness (token cost, cache hit %, wall-clock latency, task success rate on long `/go` runs).
- [ ] Study prefix-preserving compaction vs. full-summary compaction under parallel swarm load.
- [ ] Feed validated policies back into ZenForge as pluggable traits without hard-coupling experimental heuristics into the core runtime.
