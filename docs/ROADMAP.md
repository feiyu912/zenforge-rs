# ZenForge Harness Evolution Roadmap

> **Design Principle**: ZenForge is a **modular, pluggable Base Agent Harness** tightly coupled with **AI Infrastructure (`zf-infra`)**.
> Every major capability below is designed behind explicit Rust traits and feature gates so individual subsystems can be benchmarked, swapped, and pushed to extreme optimization — **incrementally, one milestone at a time**, never as a risky big-bang rewrite.

---

## Status Overview

| Pillar | Area | Target Crates | Status |
| :--- | :--- | :--- | :--- |
| **0** | **Product-Grade Bilingual README + Real Screenshots** | `README.md`, `README.zh-CN.md`, `docs/screenshots/` | ✅ Done |
| **1** | **Prompt Engineering & Prompt Caching Architecture** | `zf-prompt`, `zf-model`, `zf-server` | ✅ Done |
| **2** | **Auto-Compaction & Pluggable 3-Strategy Compaction** | `zf-compaction`, `zf-runtime`, `zf-server` | ✅ Done |
| **3** | **Pluggable Multi-Mode Swarm + Autonomous Subagents + Infra Coupling** | `zf-subagent`, `zf-infra`, `zf-server` | ✅ Done |
| **4** | **3-Layer "Human Dreaming" Memory Architecture** | `zf-memory`, `zf-server` | ✅ Done |
| **5** | **Skill Self-Optimization & Tool-as-Cache Replay Loop** | `zf-skills`, `zf-tools`, `zf-server` | ✅ Done |
| **6** | **Independent Research Track: `Cache × Compaction × Swarm × Infra`** | `zf-compaction/tests/`, `docs/research/` | ✅ Done |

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

- [x] **1.1 Static vs. Dynamic Prompt Layering (`zf-prompt/src/cache.rs`, `zf-server/src/prompt_builder.rs`)**:
  - Split assembled prompts into a **byte-stable Static Prefix** (base harness rules, tool schemas, stable workspace instructions, skill index) and a **Dynamic Tail** (live timestamps, volatile status, recent dynamic memory updates).
  - Guarantee deterministic ordering of tools, skills, and instruction blocks so prefix hashes never jitter between turns.
- [x] **1.2 Provider-Aware Cache Breakpoints (`zf-model`)**:
  - Add pluggable `PromptCachePolicy` trait supporting Anthropic `cache_control` breakpoints, OpenAI/DeepSeek automatic prefix-caching layout, and local MLX/vLLM prefix-cache hints.
- [x] **1.3 Cache Telemetry & Savings Accounting (`zf-prompt/src/cache.rs`, `zf-model`)**:
  - Record `cached_tokens` (Anthropic `cache_read_input_tokens`, OpenAI `prompt_tokens_details.cached_tokens`, DeepSeek `prompt_cache_hit_tokens`), cache hit ratio, and uncached savings.

---

## Pillar 2 — Auto-Compaction & Pluggable 3-Strategy Compaction

**Goal**: Never hit context wall or silently degrade on long sessions; keep all 3 compaction strategies pluggable so they can be A/B tested and combined.

- [x] **2.1 Threshold-Triggered Auto-Compaction (`zf-compaction/src/strategy.rs`, `zf-server/src/runtime_config.rs`)**:
  - Automatically trigger compaction before a model call when estimated context utilization exceeds a configurable threshold (default `0.78`), configurable via `POST /config/runtime`.
- [x] **2.2 Pluggable `CompactionStrategy` Trait (`zf-compaction/src/strategy.rs`)**:
  - Expose a clean trait so strategies can be selected, chained, or benchmarked via config:
    1. **Strategy A — Tool-Output Pruning (Micro-Compaction)**: Compact bulky/stale tool outputs (file dumps, long shell logs, old search payloads) into terse references while keeping conversation turns and the cached prefix intact.
    2. **Strategy B — Recency-Weighted Sliding Compression**: Keep the most recent `N` turns verbatim and progressively compress or evict older middle turns.
    3. **Strategy C — Full Structured Overview Re-Summary**: Generate a holistic structured checkpoint (goal, confirmed facts, modified files, decisions, open blockers, next steps) and reset the message history cleanly.
    4. **Hybrid Pipeline**: Run Strategy A first (cheapest, cache-friendly), escalate to Strategy B or C only when pressure remains high.
- [x] **2.3 Compaction Evaluation Hook (`CompactionReport`, `cache_compaction_bench.rs`)**:
  - Log before/after tokens, cache-hit preservation, and escalation status so we can empirically compare strategies per workload.

---

## Pillar 3 — Pluggable Multi-Mode Agent Swarm, Spontaneous Subagents & Infra Coupling

**Goal**: Match the right execution topology to the task automatically — massive parallel swarm for research/analysis, focused worktree-isolated subagents for coding — and tie scheduling directly into `zf-infra` and Prompt Caching.

- [x] **3.1 Spontaneous Subagent Delegation (`zf-server/src/prompt_builder.rs`)**:
  - Bake automatic delegation heuristics into the core harness so the lead agent proactively spawns lightweight subagents for codebase exploration, multi-file search, bug localization, and small self-contained tasks **without the user explicitly asking for subagents**.
- [x] **3.2 Mode-Aware Execution (`ExecutionMode`, `recommend_execution_mode` in `zf-subagent/src/topology.rs`)**:
  - **Research / Analysis / Bug-Hunt Mode**: Parallel read-only fan-out swarm over codebase slices, logs, or web sources.
  - **Coding / Implementation Mode**: Linear lead orchestrator + isolated **Git Worktree** subagents (`write_isolated`) with automated diff verification and merge-back.
- [x] **3.3 Pluggable `SwarmTopologyKind` (`zf-subagent/src/topology.rs`)**:
  1. **Task Board + Lease/Mutex Topology**: Shared task board with atomic claim leases, heartbeat TTLs, and a **starvation/deadlock watchdog** (`reclaim_stale_leases`, `detect_deadlocked_tasks`) so idle workers never stall behind locked tasks.
  2. **Orchestrator / Hierarchical DAG Topology**: Lead planner fans out typed role workers and synthesizes results.
  3. **Recursive Subagents Topology**: Depth-bounded (`RecursiveDepthGuard`) subagents capable of spawning their own helper subagents for deep research trees.
- [x] **3.4 Deep `zf-infra` & Cache Coupling (`plan_swarm`, `POST /teams/plan`)**:
  - Couple swarm concurrency and worker placement directly with `zf-infra` hardware telemetry (Apple Silicon unified memory / NVIDIA VRAM budget, local worker queue depth, remote API rate limits) and shared static prompt prefixes so parallel agents reuse the same KV prefix.

---

## Pillar 4 — 3-Layer "Human Dreaming" Memory Architecture

**Goal**: Deepen understanding of the user and ongoing projects across time while keeping prompt footprint strictly bounded and zero-distraction.

- [x] **4.1 Layer 1 — Session Memory (`zf-memory/src/session_memory.rs`)**:
  - Structured per-session working memory (current goal, key findings, file map, active constraints) with atomic persistence and bounded compact rendering across compaction boundaries.
- [x] **4.2 Layer 2 — Cross-Session Memory (Durable Facts)**:
  - Scoped `User` and `Project` memories (`zf-memory`) with explicit/auto policy gates.
- [x] **4.3 Layer 3 — "Dreaming" Consolidation Pass (`zf-memory/src/dream.rs`, `zf-server/src/memory_profile.rs`)**:
  - Periodic **"Dreaming" consolidator** (`dream_consolidate_store`) that deduplicates near-identical entries (CJK + ASCII Jaccard similarity), prunes overflow entries, and merges Cross-Session Memory into a strictly character-bounded `OwnerProfile` (`default 600 chars`).

---

## Pillar 5 — Skill Self-Optimization & Tool-as-Cache Replay Loop

**Goal**: Treat distilled skills and verified deterministic scripts as a higher-level execution cache — turning expensive multi-step reasoning into fast, repeatable replay.

- [x] **5.1 Implicit 5-Stage Lifecycle (`zf-skills/src/optimizer.rs`, `POST /skills/optimize`, `GET /skills/replay`)**:
  1. **Attempt**: Capture multi-step task attempts (`AttemptRecord`).
  2. **Reflect**: Identify reusable patterns and distill deduplicated steps (`SkillOptimizer::reflect`).
  3. **Build**: Draft a candidate `SKILL.md` (`SkillOptimizer::build_candidate`).
  4. **Qualify**: Run pluggable `SkillQualifier` (`DefaultSkillQualifier` checks slug safety, YAML frontmatter, body bounds, secret leakage) before promotion.
  5. **Replay**: Match incoming queries against qualified skills via `find_replay_match` (Tool-as-Cache).
- [x] **5.2 Pluggable `SkillQualifier` Trait**:
  - Pluggable qualification hook so custom verifiers can be swapped in without coupling to the core runtime.

---

## Pillar 6 — Independent Research Track: `Cache × Compaction × Swarm × Infra`

**Goal**: Treat the interaction between **Prompt Caching**, **Compaction**, **Swarm / `/go` Goal Loops**, and **Local/Remote Inference Infra** as a dedicated, pluggable research module.

- [x] Reproducible offline benchmark harness (`crates/zf-compaction/tests/cache_compaction_bench.rs` — 8 benchmark tests).
- [x] Quantitative comparison of prefix-preserving compaction vs. full-summary compaction + 5-agent swarm shared-prefix hit rate (`95.0%` hit rate verified).
- [x] Research note (`docs/research/cache-compaction-swarm-infra.md`) documenting pluggable trait composition and open optimization questions.
