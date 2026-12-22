[English](README.md) | [简体中文](README.zh-CN.md)

<div align="center">

# ⚡ ZenForge

### Hardware-Aware Personal AI Agent Runtime

**Integrating Agent Harness, Desktop Control (ZenPilot), and Local/Cloud AI Infrastructure in Rust.**

[![Rust Edition](https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Crates](https://img.shields.io/badge/workspace-31%20crates-2ea44f)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-111111?logo=apple&logoTagColor=111111)](#quick-start)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](Cargo.toml)
[![Native App](https://img.shields.io/badge/ZenForge.app-24%20MB-ff69b4)](#why-zenforge)

[Why ZenForge](#why-zenforge) · [Screenshots](#screenshots) · [Capabilities](#core-capabilities-today) · [Architecture](#architecture) · [Quick Start](#quick-start) · [Roadmap](docs/ROADMAP.md)

</div>

---

## Why ZenForge

Most coding and desktop agents treat the **Agent Harness** (runtime, memory, tools, orchestration) and the **AI Infrastructure** (hardware probing, local workers, model routing) as two separate worlds that you have to glue together yourself. ZenForge unifies both into a single, cohesive **24 MB native desktop runtime** written in **Rust (31 crates, Edition 2024)** — with **zero bundled model weights** (local inference workers are opt-in), so the core stays small, fast, and yours.

Built as a **clean, modular, pluggable Base Harness**: every core subsystem — Computer Use, Memory, Compaction, Swarm, Web Search, Inference Workers — sits behind explicit Rust traits. Subsystems can be swapped, benchmarked, or pushed to extreme optimization incrementally, without a big-bang rewrite.

---

## Screenshots

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/chat-workspace.png" alt="Main Streaming Chat & Workspace" width="100%"/>
<br/><sub><b>Main Streaming Chat & Workspace</b><br/>Dual-stream reasoning + tool cards, live token throughput, memory &amp; context budget</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/zenpilot.png" alt="ZenPilot Standalone Real-Time Desktop Control" width="100%"/>
<br/><sub><b>ZenPilot — Standalone Real-Time Desktop Control</b><br/>Native 20 fps screen stream, Fast / Smart modes, Double-Esc emergency brake</sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/teams.png" alt="Multi-Agent Teams & Swarm Blueprints" width="100%"/>
<br/><sub><b>Multi-Agent Teams &amp; Swarm Blueprints</b><br/>One-click DAG teams with real <code>git worktree</code> write isolation</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/extensions.png" alt="Pre-installed Office/Life Skills & Official MCP Registry" width="100%"/>
<br/><sub><b>Pre-installed Skills &amp; Official MCP Registry</b><br/>Office/Life starter skills, curated MCP presets, live registry search</sub>
</td>
</tr>
</table>

---

## Core Capabilities (Today)

### 🖥️ ZenPilot — Standalone Real-Time Desktop Control
- Native macOS **`ScreenCaptureKit`** 20 fps in-memory JPEG stream (`zf-screencap`) plus a native Windows runtime.
- **SSE streaming multi-action bursts** for smooth, step-by-step computer use.
- Persistent **Fast (No-Think)** vs **Smart (Thinking)** toggle per session.
- **Physical mouse / keyboard auto-pause** — the loop yields the instant you touch the machine.
- Global **Double-Esc Emergency Brake** — a physical kill switch for every action.

### 🎙️ Local-First Voice Input (Zero Bundled Weights)
- Cross-platform local Whisper ASR: **`mlx-whisper`** on Apple Silicon, **`faster-whisper`** on Windows/Linux (CUDA/CPU) — **100% `ffmpeg`-free**.
- Graceful native fallback, keeping `ZenForge.app` at **~24 MB**.

### 📱 Remote Mobile Access via Cloudflare Relay
- Built-in outbound Rust **`wss://`** relay client.
- Zero-cost **Cloudflare Workers + SQLite Durable Object** relay (`relay/`, WebSocket Hibernation) — idle rooms cost $0 on the Free Plan.
- **Scan-on-Phone QR Auto-Pairing** — no VPN, no Clash routing conflicts, works as a full-screen mobile PWA on iOS & Android.

### 🧠 Autonomous Owner Profile Memory (Hard-Budgeted)
- Background incremental analysis of past conversations into a concise **Owner Profile**.
- Strictly capped under a configurable character budget (default **`600 chars`**) so prompts never bloat.

### 🧩 10 Pre-Installed Office & Life Skills + Live MCP Registry
- Ships ready on day 1, dynamically loaded into the prompt:
  **Word (`.docx`)**, **PowerPoint (`.pptx`)**, **Excel (`.xlsx`)**, **PDF**, **Data Visualization**, **Daily Writing**, **Meeting Notes**, **Deep Research**, **Code Review**, and **Life Planner**.
- **27 curated MCP presets** + live **Official MCP Registry** search built in.

### 👥 Multi-Agent Teams & Git Worktree Isolation
- 4 one-click company / swarm blueprints:
  - `Full-Stack Engineering Team`
  - `Agent Swarm · Parallel Squad`
  - `Deep Research & Synthesis Squad`
  - `Bug Hunt & Security Audit`
- **DAG scheduling** with real **`git worktree`** write isolation.

### 🔎 Free-First Parallel Web Search Engine (`zf-web`)
- **8-way parallel** `web_search` & `web_batch_fetch`.
- DeepSeek Search + Google News RSS + Bing RSS + DuckDuckGo + Wikipedia + SearXNG.
- **RRF fusion**, SSRF-safe **DNS pinning**, L1 native Rust Readability + BM25 passage recall.

### ⚙️ Hardware-Aware AI Infra (`zf-infra`)
- Auto-detects **Apple Silicon unified memory** / **NVIDIA CUDA VRAM**.
- Manages local **MLX / vLLM / Whisper / VLA** workers and routes capabilities dynamically.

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
        RT["Runtime<br/>Agent Loop · Checkpoints"]
        PM["Prompt / Memory<br/>Owner Profile · Compaction"]
        TS["Teams / Swarm<br/>DAG · git worktree"]
        ZP["ZenPilot<br/>Computer Use · Screen stream"]
        SM["Skills / MCP<br/>10 Skills · 27 Presets"]
        W["Web (zf-web)<br/>Parallel Search · RRF · Readability"]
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

### 1. macOS Native App (recommended)

> Requirements: macOS 14+, Rust toolchain, Node.js 20+, Xcode Command Line Tools.

```bash
# Build frontend, release backend, and native Swift shell; install to /Applications/ZenForge.app
./scripts/package-macos-app.sh --install

# Launch
open /Applications/ZenForge.app
```

### 2. CLI / Server (all platforms)

```bash
# Build and run the workspace test suite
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

### 3. Optional Self-Hosted Cloudflare Relay

```bash
cd relay
npm install
npx wrangler login
npx wrangler deploy
```

Then paste the deployed `https://zenforge-relay.<subdomain>.workers.dev` URL into **Settings → Devices → Remote Access** and scan the QR code from your phone.

---

## Roadmap

ZenForge evolves as a **pluggable Base Harness** — every pillar lands behind explicit Rust traits, one milestone at a time. Upcoming pillars include:

- **Prompt Caching Architecture** — byte-stable static prefix + provider-aware cache breakpoints.
- **Auto-Compaction · 3-Strategy Framework** — tool-output pruning, recency-weighted sliding compression, and full structured re-summary.
- **Multi-Mode Swarm + Infra Coupling** — spontaneous subagents, research vs. coding topologies, hardware-aware concurrency.
- **3-Layer "Dreaming" Memory** — session scratchpad, cross-session facts, and periodic consolidation.
- **Skill Self-Optimization Replay Loop** — `Attempt → Reflect → Build → Qualify → Replay` (Tool-as-Cache).

See the full **[Harness Evolution Roadmap →](docs/ROADMAP.md)**.

---

## License

Apache-2.0. All core code is an independent native implementation in Rust, TypeScript, and Swift.
