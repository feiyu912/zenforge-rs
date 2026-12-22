[English](README.md) | [简体中文](README.zh-CN.md)

# ZenForge

**A personal AI agent runtime written in Rust — with hardware awareness, real desktop control, and a pluggable harness you can actually benchmark.**

[![Rust Edition](https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Crates](https://img.shields.io/badge/workspace-31%20crates-2ea44f)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-111111?logo=apple&logoTagColor=111111)](#quick-start)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](Cargo.toml)
[![No bundled weights](https://img.shields.io/badge/model%20weights-none%20bundled-6b7280)](#local-first-voice-and-zero-bundled-weights)

---

## What problem does ZenForge solve?

Four gaps in the current crop of agents:

1. **Coding agents live in a terminal.** Claude Code, Codex, and similar tools are great at editing a repo. They can't really drive your desktop or a browser at low latency. Computer-use demos can click a screen, but they can't manage a multi-crate codebase, isolate concurrent edits in `git worktree`s, or run long structured workflows with checkpoints and swarms.
2. **The harness is usually hard-coded.** Under the hood, most runtimes bake in one prompt layout, one compaction trick, and one agent loop. That makes it nearly impossible to study how **Prompt Caching, Compaction, Swarm concurrency, and local/cloud Infra** actually interact, or to swap one piece without rewriting the whole stack.
3. **Nobody talks to the actual hardware.** Almost no harness probes Apple Silicon unified memory or NVIDIA CUDA VRAM, schedules swarms against real memory budgets, or manages local MLX / vLLM / Whisper / VLA workers as first-class citizens.
4. **Everyday work is an afterthought.** Most agents only write code. They don't handle Word / PPT / Excel / PDF, don't do bilingual local voice, don't do free parallel web search, and don't let you control your desktop from your phone behind Clash or a VPN without manually setting up a tunnel.

ZenForge is the attempt to close all four in one 31-crate Rust workspace, shipped as a small native app (25 MB `ZenForge.app`, no model weights bundled), where every subsystem sits behind an explicit trait.

---

## Screenshots

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/chat-workspace.png" alt="Main streaming chat and workspace" width="100%"/>
<br/><sub><b>Main streaming chat &amp; workspace</b><br/>Dual-stream reasoning + tool cards, live token throughput, memory and context budget</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/zenpilot.png" alt="ZenPilot real-time desktop control" width="100%"/>
<br/><sub><b>ZenPilot — real-time desktop control</b><br/>20 fps screen stream, Fast / Smart modes, Double-Esc emergency brake</sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/teams.png" alt="Multi-agent teams and swarm blueprints" width="100%"/>
<br/><sub><b>Multi-agent teams &amp; swarm blueprints</b><br/>One-click DAG teams with real <code>git worktree</code> write isolation</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/extensions.png" alt="Pre-installed skills and MCP presets" width="100%"/>
<br/><sub><b>Pre-installed skills &amp; MCP registry</b><br/>Office/life starter skills, 28 curated MCP presets, live registry search</sub>
</td>
</tr>
</table>

---

## What you can do with it today

### Ship and refactor code

- **Dual-stream turn loop** — reasoning and tool execution are separated so the model can think while actions stream. Available tools include `read_file`, `write_file`, `apply_patch`, `grep_files`, `find_files`, and a policy-gated, sandboxed `shell`.
- **Spontaneous subagent delegation** — built-in `task` tool lets the main agent spin up a filtered-context subagent to explore the codebase or hunt a bug; results come back as ordinary tool output.
- **Multi-agent teams** — four ready-made squads (`Full-Stack Engineering Team`, `Agent Swarm · Parallel Squad`, `Deep Research & Synthesis Squad`, `Bug Hunt & Security Audit`) driven by a lease-based `TaskBoard` worker pool, DAG scheduling, and depth-bounded recursive subagents.
- **Real write isolation** — concurrent writers get their own leased `git worktree` on a fresh branch, so parallel agents don't stomp on each other's edits.

### Operate your desktop and browser in real time (ZenPilot)

- **Native macOS capture** via `ScreenCaptureKit` at 20 fps, streamed as in-memory JPEG frames (`zf-screencap` + `apps/macos-shell`). A native Windows capture runtime is included too.
- **SSE multi-action bursts** — the model emits several actions at once and the runtime executes them step by step with visible progress.
- **Fast (No-Think) vs Smart (Think) toggle** — persistent per session. Fast mode trims the reasoning budget and timeout for pointer-level work; Smart mode spends thinking tokens when the task needs planning.
- **Auto-yield on physical input** — the loop pauses the moment you touch your mouse or keyboard.
- **Double-Esc emergency brake** — a global kill switch that halts ZenPilot regardless of what it's doing.

### Everyday office and research work on day 1

- **10 pre-installed skills** that load dynamically into the prompt: `word-docx`, `ppt-slides`, `excel-xlsx`, `pdf-toolkit`, `data-visualization`, `daily-writing`, `meeting-notes`, `deep-research`, `code-reviewer`, `life-planner`.
- **28 curated MCP presets** (Playwright, Context7, Filesystem, and more) plus search against the **official MCP Registry**.
- **Free-first parallel web search (`zf-web`)** — up to 8-way parallel `web_search` and `web_batch_fetch`. Key-free providers: DuckDuckGo, Wikipedia (zh/en routed), Google News RSS, Bing RSS, SearXNG. Keyed providers when present: DeepSeek Search, Exa, Tavily, Brave. Results are fused with RRF, fetches are SSRF-guarded with DNS pinning, and page text is reduced in Rust with an L1 Readability pass plus BM25 passage recall (`web_find`).

### Talk to it locally, in mixed Chinese and English

- **Local Whisper ASR** — `mlx-whisper` on Apple Silicon, `faster-whisper` on Windows/Linux (CUDA or CPU). No `ffmpeg` dependency.
- **Zero bundled weights** — the 25 MB `ZenForge.app` contains no models. Whisper weights are downloaded on demand into `~/.zenforge/workers/`.

### Control your computer from your phone

- **Outbound Rust `wss://` relay client** — the desktop connects out to a relay instead of you running a tunnel.
- **Cloudflare Workers + SQLite Durable Object relay** (`relay/`) with WebSocket Hibernation: one DO per desktop host, idle rooms cost $0 on the Free Plan, no Clash/VPN routing conflict.
- Open **Settings → Devices**, scan the QR code on iOS or Android, and add the page to your home screen as a full-screen PWA.

### Stay bounded on long sessions

- **Prompt caching** — prompts are layered into byte-stable `StaticPrefix` and `DynamicTail` tiers, so only the tail changes between turns. On live model calls the runtime forwards `cache_prefix_bytes` and `prompt_cache_key`, emits Anthropic `cache_control` breakpoints, and tracks OpenAI `cached_tokens` / DeepSeek `prompt_cache_hit_tokens`.
- **Auto-compaction** — one pluggable controller with a configurable trigger threshold (default **78%** of the context window) and three strategies plus a hybrid:
  - `ToolOutputPrune` — shrinks tool outputs in place, preserving the prefix
  - `RecencySliding` — condenses old turns with a recency marker
  - `FullOverviewSummary` — replaces history with a structured summary header
  - `Hybrid` — escalates between the above as pressure grows
- **Three-layer memory** — a live `SessionMemory` working scratchpad that survives compaction without disturbing the static prefix, a cross-session memory store, and background "Dreaming" consolidation that deduplicates memories and distills a strictly character-capped **Owner Profile** (default **600 chars**).
- **Skill self-optimization** — the `Attempt → Reflect → Build → Qualify → Replay` pipeline (`zf-skills::optimizer`) distills successful multi-step runs (3+ tool calls) into candidate `SKILL.md` files in the background, with token-leak checks and safe slugs. Candidates are reviewed, promoted, and matched for replay later.

### Route work to the right hardware (`zf-infra`)

- Probes **Apple Silicon unified memory** (Metal) and **NVIDIA CUDA VRAM**, producing a hardware profile and per-backend budget shares.
- Manages local **MLX / vLLM / Whisper / VLA** workers: spawn, health-poll, bounded logs, memory budget enforcement, clean shutdown.
- Feeds hardware limits into swarm concurrency planning (`POST /teams/plan`).

---

## Current stage & ongoing research

ZenForge today is a **complete, working, pluggable v1 Base Harness**. Every subsystem above is wired end-to-end in the runtime behind a clean Rust trait — you can build, run, and use it as a daily driver right now.

At the same time, a few deep subsystems are deliberately kept pluggable so they can be researched, benchmarked, and optimized independently without destabilizing the core:

- **Prompt Caching × Compaction × Swarm × Infra co-optimization** — how prefix stability, compaction timing, concurrency, and memory budgets interact. The hooks and experiments exist; the best policies are still being measured.
- **Real-API compaction A/B benchmarks** — comparing the four strategies against real provider traffic rather than synthetic token counts.
- **Recursive swarm scheduling** — depth-bounded delegation is implemented; optimal fan-out and task-board leasing policy under real workloads is still open.
- **Autonomous skill replay** — candidates are distilled and qualified; deciding which promoted skill replays best against a given task is ongoing research.

Nothing here blocks using the harness — these are the parts we expect to change the most as better data comes in.

---

## Architecture

```mermaid
flowchart TD
    subgraph Clients["Clients"]
        D["Desktop — ZenForge.app<br/>(macOS / Windows)"]
        M["Mobile PWA<br/>(iOS / Android, QR pair)"]
    end

    R["Cloudflare Relay<br/>Workers + SQLite Durable Object<br/>(wss:// · WebSocket Hibernation)"]
    S["zf-server<br/>Axum HTTP + /ws multiplex<br/>Auth · Pairing · Static UI"]

    subgraph Harness["Agent Harness"]
        RT["Runtime<br/>Agent Loop · Checkpoints · Hooks"]
        PM["Prompt / Memory / Compaction<br/>StaticPrefix · SessionMemory · Owner Profile"]
        TS["Teams / Swarm<br/>TaskBoard · DAG · git worktree"]
        ZP["ZenPilot<br/>Desktop capture · Action bursts"]
        SM["Skills / MCP<br/>10 Skills · 28 Presets"]
        W["Web (zf-web)<br/>Parallel search · RRF · Readability · BM25"]
    end

    subgraph Infra["zf-infra"]
        CLOUD["Cloud Models<br/>DeepSeek · OpenAI · Anthropic"]
        LOCAL["Local Workers<br/>MLX · CUDA · vLLM · Whisper · VLA"]
    end

    D -->|local 127.0.0.1| S
    D -.->|optional remote| R
    M -->|wss://| R --> S
    S --> RT
    RT --> PM & TS & ZP & SM & W
    RT --> Infra
    PM --> Infra
    TS --> Infra
    ZP --> Infra
    W --> Infra
```

---

## Quick Start

### 1. macOS native app (recommended)

> Requirements: macOS 14+, Rust toolchain, Node.js 20+, Xcode Command Line Tools.

```bash
# Build frontend, release backend, and native Swift shell; install to /Applications/ZenForge.app
./scripts/package-macos-app.sh --install

# Launch
open /Applications/ZenForge.app
```

### 2. CLI / server (all platforms)

```bash
# Run the full workspace test suite
cargo test --workspace

# Build the desktop frontend
cd apps/desktop && npm install && npm run build && cd ../..

# Start the server (auto-detects apps/desktop/dist and ~/.zenforge-rs config)
cargo run -p zf-server -- \
  --addr 127.0.0.1:8787 \
  --subagents \
  --browser \
  --computer-use
```

### 3. Optional: self-hosted Cloudflare relay

```bash
cd relay
npm install
npx wrangler login
npx wrangler deploy
```

Paste the deployed `https://zenforge-relay.<subdomain>.workers.dev` URL into **Settings → Devices → Remote Access**, then scan the QR code from your phone.

### 4. Benchmarks and tests

```bash
cargo test --workspace

# Relay protocol tests
cd relay && npm test

# Desktop frontend tests
cd apps/desktop && npm test
```

---

## License

Apache-2.0. Core code is an independent native implementation in Rust, TypeScript, and Swift.
