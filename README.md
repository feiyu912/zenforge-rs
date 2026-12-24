[English](README.md) | [简体中文](README.zh-CN.md)

# ZenForge

**A hardware-aware personal AI agent runtime in Rust — combining a pluggable Agent Harness, real-time desktop control (ZenPilot), and local/cloud AI infrastructure in a single lightweight app.**

[![Rust Edition](https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Workspace](https://img.shields.io/badge/workspace-31%20crates-2ea44f)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-111111?logo=apple&logoTagColor=111111)](#quick-start)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](Cargo.toml)
[![Weights](https://img.shields.io/badge/bundled%20weights-0%20MB-6b7280)](#everyday-office-parallel-search--local-voice)

---

## Why ZenForge

Most AI agent tools force an awkward split: coding agents live inside a terminal and cannot drive your desktop; computer-use demos can click a screen but cannot manage a multi-crate repository or isolate parallel edits; and neither talks to your actual GPU/memory budget or lets you reach your machine from your phone behind a VPN.

| Capability | Terminal Coding Agents (Claude Code / Codex) | Computer-Use Demos | **ZenForge** |
| :--- | :--- | :--- | :--- |
| Multi-agent coding & `git worktree` isolation | Partial / single-loop | No | **TaskBoard pool + DAG + recursive subagents + `git worktree`** |
| Real-time desktop & browser control | No | Slow / brittle | **ZenPilot** (macOS `ScreenCaptureKit` 20fps + Windows in-process Win32 FFI + global Double-Esc brake) |
| Hardware-aware local/cloud infra | Cloud-only | Fixed backend | **`zf-infra`**: Apple Silicon unified memory vs. NVIDIA CUDA discrete VRAM scheduling |
| Lightweight native desktop shell | CLI only | Browser / Electron | **macOS `ZenForge.app` (25 MB)** + **Windows `ZenForge.exe` (12 MB portable)**, zero bundled weights |
| Mobile remote control behind Clash/VPN | Manual SSH / tunnel | No | **Outbound `wss://` Cloudflare Durable Object Relay + Scan-on-Phone QR** |
| Everyday office & bilingual local voice | DIY | No | **10 pre-installed Office/Life skills + 28 MCP presets + local Whisper ASR** |

---

## Screenshots

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/chat-workspace.png" alt="Main Streaming Chat & Workspace" width="100%"/>
<br/><sub><b>Main Streaming Chat &amp; Workspace</b><br/>Dual-stream reasoning &amp; tool cards, live <code>Cache XX%</code> &amp; token throughput, workspace browser</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/zenpilot.png" alt="ZenPilot Real-Time Desktop Control" width="100%"/>
<br/><sub><b>ZenPilot — Real-Time Desktop Control</b><br/>20fps screen stream, Fast / Smart toggle, physical input yield &amp; global Double-Esc brake</sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/teams.png" alt="Multi-Agent Teams & Swarm Blueprints" width="100%"/>
<br/><sub><b>Multi-Agent Teams &amp; Swarm Blueprints</b><br/>Hardware-scheduled TaskBoard / DAG / Recursive topologies with live Peer Collaboration Board</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/extensions.png" alt="Pre-installed Skills & Official MCP Registry" width="100%"/>
<br/><sub><b>Pre-installed Skills &amp; Official MCP Registry</b><br/>10 day-1 Office/Life skills, auto-distilled skill candidates, 28 MCP presets &amp; live registry</sub>
</td>
</tr>
</table>

---

## What You Can Actually Do With It

### 1. Code, Refactor & Run Collaborative Agent Swarms
- **Dual-stream turn loop**: Reasoning deltas and final answers stream separately alongside structured tool cards (`read_file`, `write_file`, `apply_patch`, `grep_files`, `find_files`, sandboxed `shell`).
- **Spontaneous subagent delegation**: The lead agent proactively spins up focused subagents (`task`) for codebase exploration, multi-file search, and bug localization without waiting to be asked.
- **Multi-mode Swarm (`zf-subagent`)**:
  - 4 ready-to-run team blueprints (`Full-Stack Engineering Team`, `Agent Swarm · Parallel Squad`, `Deep Research & Synthesis Squad`, `Bug Hunt & Security Audit`) with selectable topology (**Auto / TaskBoard / DAG / Recursive**).
  - **TaskBoard worker pool**: Atomic task claim leases, heartbeat renewal, stale-lease starvation watchdog, and deadlock detection.
  - **Depth-bounded recursive subagents**: Subagents can spawn child helpers up to `max_depth = 2`.
  - **Live peer collaboration**: Concurrent workers share a `MessageBoard` via `board_post` and `board_read` tools, and every team card displays the hardware profile, topology, Infra concurrency cap, cache hit rate, and exchanged peer messages.
  - **Real `git worktree` write isolation**: Parallel coding tasks edit isolated branches/worktrees so agents never overwrite each other.

### 2. Drive Your Desktop & Browser in Real Time (ZenPilot)
- **macOS**: Native `ScreenCaptureKit` 20fps in-memory JPEG stream (`zf-screencap`), excluding ZenForge's own overlay window.
- **Windows**: Native in-process Win32 `user32` FFI (`SetCursorPos` + `SendInput` with `KEYEVENTF_UNICODE`, zero PowerShell spawn per click/keystroke) plus automatic `cmd` → `ctrl` hotkey normalization.
- **Multi-action SSE bursts**: Executes 3–6 consecutive actions per turn instead of slow single-click round trips.
- **Fast (No-Think) vs. Smart (Thinking)**: Persistent per-session toggle — ~1s response for rapid UI control, full reasoning when complex planning is needed.
- **Hard physical safety**: Touching the physical mouse or keyboard pauses the session immediately; **Double-Esc** triggers a global physical kill switch on both macOS (`CGEventTap`) and Windows (`WH_KEYBOARD_LL`).

### 3. Decoupled Cross-Platform Layer & Unified User Data
- **`HostPlatform` (`crates/zf-core/src/platform.rs`)**: Sits above tools, shell execution, hotkeys, and prompts. Automatically injects the exact OS, default shell (`zsh` on macOS, `PowerShell` on Windows, `bash` on Linux), path separator, and modifier convention (`cmd` vs. `ctrl`) into the byte-stable static prompt prefix.
- **Windows-clean execution**: Non-sandboxed shell and slash expansions run `powershell.exe -NoProfile -NonInteractive` with `CREATE_NO_WINDOW`; MCP `npx`/`npm`/`pnpm`/`yarn` presets route cleanly via `cmd.exe /C`; folder picker supports `This PC (Drives)` drive switching and direct path entry.
- **Unified user data directory**: Always stored outside the application bundle — `~/.zenforge-rs` on macOS/Linux and `%USERPROFILE%\.zenforge-rs` on Windows (just like `~/.claude` / `~/.codex`). Replacing `ZenForge.app` or `ZenForge.exe` on upgrade never touches your chat history, API keys, memory, or skills.

### 4. Long-Session Efficiency (Caching, Auto-Compaction, 3-Layer Memory, Skill Replay)
- **Prompt Caching**: Splits prompts into a byte-stable `StaticPrefix` and volatile `DynamicTail`; forwards `cache_prefix_bytes` and `prompt_cache_key` on every live model call; emits Anthropic `cache_control: ephemeral` breakpoints and tracks OpenAI `cached_tokens` + DeepSeek `prompt_cache_hit_tokens` (displayed as `Cache XX%` in chat and team cards).
- **Pluggable Auto-Compaction**: Automatically triggers at a configurable context-window threshold (default `78%`, switchable live in **Settings → Memory**) across 4 pluggable strategies:
  - `Hybrid` (default): Prunes bulky tool outputs first to preserve the KV cache prefix, escalating only if pressure remains.
  - `ToolOutputPrune`: Prefix-preserving micro-compaction of stale tool payloads.
  - `RecencySliding`: Keeps the latest turns verbatim and condenses older middle turns.
  - `FullOverviewSummary`: Replaces history with a structured goal/state checkpoint.
- **3-Layer "Dreaming" Memory**:
  1. `SessionMemory` — per-run working scratchpad (goal, active files, steering facts) persisted to `session-memory.json` and re-injected right after compaction without invalidating the static system prefix.
  2. Cross-Session Memory — scoped `User` and `Project` facts (`ExplicitOnly` / `Auto` / `Off`).
  3. Background "Dreaming" Consolidation — deduplicates stale/redundant entries and distills a strictly character-capped **Owner Profile** (default `600 chars`) that sharpens collaboration without bloating prompts.
- **Implicit Skill Self-Optimization (`Attempt → Reflect → Build → Qualify → Replay`)**: Completed multi-step runs (≥3 tool calls) automatically distill qualified draft skills into `.candidates/` (checked for safe slugs, valid frontmatter, and zero leaked secrets), shown in **Extensions → Skills** with 1-click **Promote**. Matching prompts automatically receive a cache-safe replay hint.

### 5. Everyday Office, Parallel Search & Local Voice
- **10 pre-installed starter skills** (dynamically loaded on every run): `word-docx`, `ppt-slides`, `excel-xlsx`, `pdf-toolkit`, `data-visualization`, `daily-writing`, `meeting-notes`, `deep-research`, `code-reviewer`, and `life-planner`.
- **28 curated MCP presets + live Official MCP Registry search**.
- **8-way parallel free-first web search (`zf-web`)**: DuckDuckGo, Wikipedia, Google News RSS, Bing RSS, SearXNG, plus optional DeepSeek Search, Exa, Tavily, Brave; RRF fusion, SSRF-safe DNS pinning, L1 native Rust Readability, and BM25 passage recall (`web_find`).
- **Local-first bilingual voice (Chinese/English)**: `mlx-whisper` on Apple Silicon, `faster-whisper` (CUDA/CPU) on Windows/Linux, zero `ffmpeg` required, zero model weights bundled in the app (downloaded on demand to `~/.zenforge/workers/`).

### 6. Mobile Remote Control & Hardware-Aware Infra (`zf-infra`)
- **Phone control behind Clash/VPN**: Outbound Rust `wss://` client connects to a Cloudflare Workers + SQLite Durable Object relay (`relay/`, WebSocket Hibernation, $0 idle on Free tier). Open **Settings → Devices**, scan the QR code on iOS/Android, auto-pair, and add to Home Screen as a full-screen PWA.
- **Hardware-diverged Swarm scheduling**:
  - **Apple Silicon (`apple_unified_metal`)**: Accounts for shared unified-memory contention from active local workers (`mlx-whisper`, VLA, MLX LLM) and prioritizes shared static-prefix caching.
  - **NVIDIA Discrete GPU (`nvidia_cuda_discrete`)**: Decouples dedicated VRAM (for local CUDA/vLLM/Whisper workers) from host RAM + CPU cores so parallel `git worktree` and cloud Swarm tasks scale without starving VRAM.

---

## Architecture & Repository Layout

```mermaid
flowchart TD
    subgraph Clients["Clients"]
        MAC["macOS ZenForge.app (25 MB)<br/>Swift WKWebView + ScreenCaptureKit"]
        WIN["Windows ZenForge.exe (12 MB)<br/>Zero-dep Rust GUI + Win32 FFI"]
        MOB["Mobile PWA (iOS / Android)<br/>QR Auto-Pair"]
    end

    RELAY["Cloudflare Relay<br/>Workers + SQLite Durable Object (wss://)"]
    SRV["zf-server<br/>Axum HTTP + /ws Mux + Auth + Static UI"]

    subgraph Harness["Pluggable Base Harness (Rust)"]
        PLT["HostPlatform<br/>macOS/zsh · Windows/PowerShell · Linux/bash"]
        RT["zf-runtime<br/>Agent Loop · Checkpoints · Auto-Compaction"]
        PM["Prompt & Memory<br/>StaticPrefix Cache · SessionMemory · Dreaming Profile"]
        SW["zf-subagent<br/>TaskBoard · DAG · Recursive · Peer Board · git worktree"]
        ZP["zf-computer-use (ZenPilot)<br/>macOS SCK · Windows Win32 · Double-Esc Brake"]
        EXT["Skills, MCP & Web<br/>10 Starter Skills · Self-Optimizer · 28 MCPs · 8x Search"]
    end

    subgraph Infra["zf-infra (Hardware-Aware)"]
        CLOUD["Cloud Providers<br/>DeepSeek · OpenAI · Anthropic · OpenCode"]
        LOCAL["Local Workers (Opt-in)<br/>MLX · CUDA · vLLM · Whisper · VLA"]
    end

    MAC & WIN -->|127.0.0.1| SRV
    MOB -->|wss://| RELAY --> SRV
    SRV --> PLT --> RT
    RT --> PM & SW & ZP & EXT
    RT & SW & ZP --> Infra
```

```text
zenforge-rs/
├── crates/                 # 31 Rust crates (Edition 2024)
│   ├── zf-core             # Events, TokenUsage, HostPlatform (OS/Shell/Hotkeys/user_home_dir)
│   ├── zf-prompt           # StaticPrefix / DynamicTail layering & PromptCachePolicy traits
│   ├── zf-model            # OpenAI/DeepSeek/Anthropic streaming, cache breakpoints & usage parsing
│   ├── zf-compaction       # AutoCompactionController + 4 pluggable strategies + offline bench
│   ├── zf-memory           # SessionMemory, Cross-Session FileStore & Dreaming consolidator
│   ├── zf-subagent         # TaskBoard worker pool, DAG, RecursiveDepthGuard, MessageBoard, worktrees
│   ├── zf-skills           # Skill catalog + 5-stage SkillOptimizer (Attempt..Replay)
│   ├── zf-computer-use     # ZenPilot runtime (macOS ScreenCaptureKit + Windows Win32 FFI)
│   ├── zf-infra            # Apple Metal / NVIDIA CUDA probing, local workers & Swarm budgeting
│   ├── zf-web              # 8-way parallel free-first search, RRF, Readability, BM25
│   ├── zf-runtime          # Turn loop, live Prompt Caching, Auto-Compaction, SessionMemory
│   ├── zf-server           # Axum HTTP/WS server, Cloudflare Relay client, Skills/Teams/Memory APIs
│   └── zf-tools / zf-mcp / zf-sandbox / zf-hooks / zf-approval / zf-store / zf-cli ...
├── apps/
│   ├── desktop/            # React + TypeScript + Vite desktop & mobile PWA UI
│   ├── macos-shell/        # Native Swift WKWebView shell, ScreenCapHelper & CGEventTap Double-Esc
│   └── windows-shell/      # Zero-dep Rust GUI launcher (ZenForge.exe) + WH_KEYBOARD_LL Double-Esc
├── relay/                  # Cloudflare Workers + SQLite Durable Object remote relay
├── workers/                # Opt-in local Python workers (asr-worker, vla-worker, vlm-worker)
└── scripts/                # macOS app packaging & local signing scripts
```

---

## Quick Start

### macOS Native App

Requires macOS 14+, Rust toolchain, Node.js 20+, and Xcode Command Line Tools.

```bash
./scripts/package-macos-app.sh --install
open /Applications/ZenForge.app
```

### Windows Native Launcher (`ZenForge.exe`)

Build natively on Windows (or cross-compile from macOS with `x86_64-pc-windows-gnu` + `mingw-w64`):

```powershell
# Build UI
cd apps\desktop && npm install && npm run build && cd ..\..

# Build server + zero-dep GUI launcher
cargo build --release -p zf-server
cd apps\windows-shell && cargo build --release && cd ..\..
```

Place `ZenForge.exe` next to `bin\zf-server.exe`, `ui\` (`apps/desktop/dist`), and `workers\`, then double-click **`ZenForge.exe`** (no console window, automatic free port, global Double-Esc kill switch, user data stored in `%USERPROFILE%\.zenforge-rs`).

### CLI / Headless Server (macOS / Windows / Linux)

```bash
cd apps/desktop && npm install && npm run build && cd ../..
cargo run --release -p zf-server -- \
  --addr 127.0.0.1:8787 \
  --ui-dir apps/desktop/dist \
  --streaming --subagents --computer-use
```

### Optional: Self-Hosted Cloudflare Relay

```bash
cd relay
npm install
npx wrangler login
npx wrangler deploy
```

Paste the deployed `https://zenforge-relay.<subdomain>.workers.dev` URL into **Settings → Devices → Remote Access** and scan the QR code from your phone.

### Tests & Benchmarks

```bash
# Full 31-crate Rust workspace tests
cargo test --workspace

# Cache x Compaction x Swarm offline benchmark
cargo test -p zf-compaction --test cache_compaction_bench -- --nocapture

# Frontend & Relay tests
cd apps/desktop && npm test
cd ../relay && npm test
```

---

## Current Stage & Ongoing Independent Research

ZenForge is currently a **complete, working, pluggable v1 Base Harness**: every capability above is wired end-to-end into the live runtime behind explicit Rust traits and covered by automated tests.

At the same time, several deep systems topics are intentionally kept modular so they can be researched, measured, and pushed further independently without destabilizing the core runtime:

- **`Cache × Compaction × Swarm × Infra` co-optimization**: Studying how static-prefix caching, compaction boundaries, parallel swarm concurrency, and local VRAM/unified-memory pressure interact under real cloud & local traffic.
- **Live-API compaction A/B evaluation**: Benchmarking `ToolOutputPrune`, `RecencySliding`, `FullOverviewSummary`, and `Hybrid` on real long-running coding and research sessions beyond offline token simulations.
- **Adaptive recursive Swarm scheduling**: Refining fan-out policies, TaskBoard lease tuning, and peer-board coordination under heavy workloads.
- **Autonomous Skill Replay (Tool-as-Cache)**: Improving automatic retrieval precision and verification for self-distilled skills and deterministic helper scripts.

---

## License

Apache-2.0.
