[English](README.md) | [简体中文](README.zh-CN.md)

<div align="center">

# ⚡ ZenForge

### 硬件感知的个人 AI Agent 运行时

**在 Rust 中统一 Agent Harness、桌面控制（ZenPilot）与本地/云端 AI 基础设施。**

[![Rust Edition](https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Crates](https://img.shields.io/badge/workspace-31%20crates-2ea44f)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-111111?logo=apple&logoTagColor=111111)](#快速开始)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](Cargo.toml)
[![Native App](https://img.shields.io/badge/ZenForge.app-24%20MB-ff69b4)](#为什么选择-zenforge)

[为什么选择 ZenForge](#为什么选择-zenforge) · [界面截图](#界面截图) · [核心能力](#当前已具备的核心能力) · [架构](#架构) · [快速开始](#快速开始) · [路线图](docs/ROADMAP.md)

</div>

---

## 为什么选择 ZenForge

大多数编码与桌面 Agent 都把 **Agent Harness**（运行时、记忆、工具、编排）与 **AI 基础设施**（硬件探测、本地 Worker、模型路由）割裂为两个世界，需要你自己拼接。ZenForge 将两者统一进同一个 **24 MB 原生桌面运行时**，以 **Rust（31 个 crate，Edition 2024）** 从零构建 —— 并且 **不打包任何模型权重**（本地推理 Worker 为按需启用），让核心保持小巧、快速，完全属于你。

ZenForge 作为一个 **干净、模块化、可插拔的 Base Harness** 而设计：每个核心子系统 —— Computer Use、记忆、上下文压缩、Swarm、Web 搜索、推理 Worker —— 都位于明确的 Rust trait 之后。子系统可以增量地替换、基准测试与极致优化，无需推倒重写。

---

## 界面截图

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/chat-workspace.png" alt="主对话与工作区" width="100%"/>
<br/><sub><b>主对话与工作区</b><br/>双流式思考 + 工具卡片、实时 Token 吞吐、记忆与上下文预算</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/zenpilot.png" alt="ZenPilot 独立实时桌面控制" width="100%"/>
<br/><sub><b>ZenPilot —— 独立实时桌面控制</b><br/>原生 20fps 屏幕流、Fast / Smart 模式、双击 Esc 急停</sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/teams.png" alt="多智能体团队与 Swarm 蓝图" width="100%"/>
<br/><sub><b>多智能体团队与 Swarm 蓝图</b><br/>一键 DAG 团队，配合真实 <code>git worktree</code> 写隔离</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/extensions.png" alt="预装 Office/生活技能与官方 MCP 注册表" width="100%"/>
<br/><sub><b>预装技能与官方 MCP 注册表</b><br/>Office/生活入门技能、精选 MCP 预设、实时注册表搜索</sub>
</td>
</tr>
</table>

---

## 当前已具备的核心能力

### 🖥️ ZenPilot —— 独立实时桌面控制
- macOS 原生 **`ScreenCaptureKit`** 20fps 内存 JPEG 流（`zf-screencap`），以及 Windows 原生运行时。
- **SSE 流式多动作突发**，让 Computer Use 平滑地逐步执行。
- 每个会话可持久化切换 **Fast（不思考）** 与 **Smart（思考）** 模式。
- **物理鼠标/键盘自动暂停** —— 你一触碰机器，控制循环立即让出。
- 全局 **双击 Esc 物理急停** —— 每个动作的物理级刹车。

### 🎙️ 本地优先语音输入（零捆绑权重）
- 跨平台本地 Whisper ASR：Apple Silicon 上使用 **`mlx-whisper`**，Windows/Linux（CUDA/CPU）上使用 **`faster-whisper`** —— **完全不需要 `ffmpeg`**。
- 优雅降级到原生方案，保持 `ZenForge.app` 约 **24 MB**。

### 📱 基于 Cloudflare Relay 的移动端远程访问
- 内置出站 Rust **`wss://`** 中继客户端。
- 零成本的 **Cloudflare Workers + SQLite Durable Object** 中继（`relay/`，WebSocket Hibernation）—— 空闲房间在免费计划下花费 $0。
- **手机扫码自动配对** —— 无需 VPN，无 Clash 路由冲突，在 iOS 与 Android 上以全屏 PWA 方式工作。

### 🧠 自主 Owner Profile 记忆（硬预算）
- 后台增量分析历史对话，浓缩为一份精简的 **Owner Profile**。
- 严格受可配置字符预算（默认 **`600 字符`**）上限约束，Prompt 永不膨胀。

### 🧩 10 个预装 Office 与生活技能 + 实时 MCP 注册表
- 开箱即用，动态加载进 Prompt：
  **Word（`.docx`）**、**PowerPoint（`.pptx`）**、**Excel（`.xlsx`）**、**PDF**、**数据可视化**、**日常写作**、**会议纪要**、**深度研究**、**代码评审**、**生活规划**。
- 内置 **27 个精选 MCP 预设** + 实时 **官方 MCP 注册表** 搜索。

### 👥 多智能体团队与 Git Worktree 隔离
- 4 个一键公司/集群蓝图：
  - `Full-Stack Engineering Team`
  - `Agent Swarm · Parallel Squad`
  - `Deep Research & Synthesis Squad`
  - `Bug Hunt & Security Audit`
- **DAG 调度** 配合真实的 **`git worktree`** 写隔离。

### 🔎 免费优先的并行 Web 搜索引擎（`zf-web`）
- **8 路并行** 的 `web_search` 与 `web_batch_fetch`。
- DeepSeek Search + Google News RSS + Bing RSS + DuckDuckGo + Wikipedia + SearXNG。
- **RRF 融合**、防 SSRF 的 **DNS 绑定**、L1 原生 Rust Readability + BM25 段落召回。

### ⚙️ 硬件感知 AI 基础设施（`zf-infra`）
- 自动探测 **Apple Silicon 统一内存** / **NVIDIA CUDA 显存**。
- 管理本地 **MLX / vLLM / Whisper / VLA** Worker，并动态路由能力。

---

## 架构

```mermaid
flowchart TD
    subgraph Clients["客户端"]
        D["桌面端 — ZenForge.app<br/>(macOS / Windows)"]
        M["移动端 PWA<br/>(iOS / Android，扫码配对)"]
    end

    R["Cloudflare Relay<br/>Workers + SQLite Durable Object<br/>(wss:// · WebSocket Hibernation)"]
    S["zf-server<br/>Axum HTTP + /ws 多路复用<br/>鉴权 · 配对 · 静态 UI"]

    subgraph Harness["Agent Harness"]
        RT["Runtime<br/>Agent Loop · 检查点"]
        PM["Prompt / Memory<br/>Owner Profile · 上下文压缩"]
        TS["Teams / Swarm<br/>DAG · git worktree"]
        ZP["ZenPilot<br/>Computer Use · 屏幕流"]
        SM["Skills / MCP<br/>10 技能 · 27 预设"]
        W["Web (zf-web)<br/>并行搜索 · RRF · Readability"]
    end

    subgraph Infra["zf-infra"]
        CLOUD["云端模型<br/>DeepSeek · OpenAI · Anthropic"]
        LOCAL["本地 Worker<br/>MLX · CUDA · vLLM · Whisper · VLA"]
    end

    D -->|本地 127.0.0.1| S
    D -.->|可选远程| R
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

## 快速开始

### 1. macOS 原生应用（推荐）

> 前置条件：macOS 14+、Rust toolchain、Node.js 20+、Xcode Command Line Tools。

```bash
# 构建前端、Release 后端与原生 Swift 壳，并安装到 /Applications/ZenForge.app
./scripts/package-macos-app.sh --install

# 启动
open /Applications/ZenForge.app
```

### 2. CLI / 服务端（全平台）

```bash
# 构建并运行全 workspace 测试
cargo test --workspace

# 构建桌面前端
cd apps/desktop && npm install && npm run build && cd ../..

# 启动服务端（自动探测 apps/desktop/dist 与 ~/.zenforge-rs 配置）
cargo run -p zf-server -- \
  --addr 127.0.0.1:8787 \
  --subagents \
  --browser \
  --computer-use
```

### 3. 可选：自托管 Cloudflare Relay

```bash
cd relay
npm install
npx wrangler login
npx wrangler deploy
```

然后将部署得到的 `https://zenforge-relay.<subdomain>.workers.dev` 地址粘贴到 **设置 → 设备 → 远程访问**，并用手机扫描二维码。

---

## 路线图

ZenForge 作为 **可插拔 Base Harness** 持续演进 —— 每个支柱都位于明确的 Rust trait 之后，一个里程碑一个里程碑地落地。即将到来：

- **Prompt 缓存架构** —— 字节稳定的静态前缀 + 针对各提供商的缓存断点。
- **自动压缩 · 三策略框架** —— 工具输出裁剪、按新近度加权的滑动压缩、完整结构化重摘要。
- **多模式 Swarm + 基础设施耦合** —— 自发子智能体、研究/编码双拓扑、硬件感知并发。
- **三层「做梦」记忆** —— 会话便签、跨会话事实、周期性整合。
- **技能自优化回放闭环** —— `Attempt → Reflect → Build → Qualify → Replay`（Tool-as-Cache）。

完整路线图见 **[Harness 演进路线图 →](docs/ROADMAP.md)**。

---

## 许可

Apache-2.0。所有核心代码均为 Rust、TypeScript 与 Swift 的独立原生实现。
