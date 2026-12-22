[English](README.md) | [简体中文](README.zh-CN.md)

# ZenForge

**用 Rust 写成的个人 AI Agent 运行时 —— 感知硬件、真控桌面，Harness 可插拔、可基准测试。**

[![Rust Edition](https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Crates](https://img.shields.io/badge/workspace-31%20crates-2ea44f)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-111111?logo=apple&logoTagColor=111111)](#快速开始)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](Cargo.toml)
[![No bundled weights](https://img.shields.io/badge/%E6%A8%A1%E5%9E%8B%E6%9D%83%E9%87%8D-%E9%9B%B6%E6%89%93%E5%8C%85-6b7280)](#本地优先语音零捆绑权重)

---

## ZenForge 要解决什么问题？

现在这批 Agent 身上有四个明显的缺口：

1. **编码 Agent 被困在终端里。** Claude Code、Codex 这类工具改代码很强，但没法低延迟地操作你的桌面和浏览器。Computer-use 演示可以点屏幕，却管不了一个多 crate 的代码库，不能把并行修改隔离进各自的 `git worktree`，也跑不了带检查点和 Swarm 的长流程。
2. **Harness 通常是写死的。** 大多数运行时把单套 prompt 布局、单种压缩技巧、单个 agent 循环硬编码进去。结果就是，你很难真正研究 **Prompt Caching、Compaction、Swarm 并发和本地/云端 Infra** 之间如何相互作用，想换掉其中一块也几乎等于重写整个栈。
3. **没人真正和硬件打交道。** 几乎没有 harness 会探测 Apple Silicon 的统一内存或 NVIDIA CUDA 显存，不会按真实显存预算来调度 Swarm，也不把本地 MLX / vLLM / Whisper / VLA Worker 当作一等公民来管理。
4. **日常办公是事后才想到的。** 多数 Agent 只会写代码，不碰 Word / PPT / Excel / PDF，没有中英语音，没有免费并行网页搜索，也没法在 Clash 或 VPN 后面直接拿手机控制桌面——除非你自己去折腾内网穿透。

ZenForge 想在一套 31 个 crate 的 Rust workspace 里把这四件事一起补齐，并且以一个很小的原生应用交付（`ZenForge.app` 约 25 MB，不打包任何模型权重），每个子系统都藏在一个明确的 Rust trait 后面。

---

## 界面截图

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/chat-workspace.png" alt="主对话与工作区" width="100%"/>
<br/><sub><b>主对话与工作区</b><br/>双流式思考 + 工具卡片、实时 Token 吞吐、记忆与上下文预算</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/zenpilot.png" alt="ZenPilot 实时桌面控制" width="100%"/>
<br/><sub><b>ZenPilot —— 实时桌面控制</b><br/>20fps 屏幕流、Fast / Smart 模式、双击 Esc 急停</sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/teams.png" alt="多智能体团队与 Swarm 蓝图" width="100%"/>
<br/><sub><b>多智能体团队与 Swarm 蓝图</b><br/>一键 DAG 团队，配合真实 <code>git worktree</code> 写隔离</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/extensions.png" alt="预装技能与 MCP 预设" width="100%"/>
<br/><sub><b>预装技能与 MCP 注册表</b><br/>Office/生活入门技能、28 个精选 MCP 预设、实时注册表搜索</sub>
</td>
</tr>
</table>

---

## 今天就能用它做什么

### 写代码、重构代码

- **双流式回合循环** —— 思考与工具执行分开，模型一边想、一边把动作流式执行。工具包括 `read_file`、`write_file`、`apply_patch`、`grep_files`、`find_files`，以及受策略约束、跑在沙箱里的 `shell`。
- **自发子代理委派** —— 内置 `task` 工具让主代理可以拉起一个带过滤上下文的子代理去探索代码库或查 bug，结果以普通工具输出的形式返回。
- **多智能体团队** —— 四个开箱即用的团队蓝图（`Full-Stack Engineering Team`、`Agent Swarm · Parallel Squad`、`Deep Research & Synthesis Squad`、`Bug Hunt & Security Audit`），由租约式的 `TaskBoard` Worker 池、DAG 调度和带深度上限的递归子代理驱动。
- **真实的写隔离** —— 并发写入者会各自拿到租约分配、基于新分支的 `git worktree`，并行代理不会互相踩改同一份工作区。

### 实时操作桌面和浏览器（ZenPilot）

- **macOS 原生采集** 基于 `ScreenCaptureKit`，20fps，以内存 JPEG 帧流式输出（`zf-screencap` + `apps/macos-shell`）；同时带有 Windows 原生采集运行时。
- **SSE 多动作突发** —— 模型一次输出多个动作，运行时逐个执行并展示进度。
- **Fast（不思考）与 Smart（思考）切换** —— 按会话持久化。Fast 模式压缩推理预算与超时，适合指针级操作；Smart 模式在需要规划时花思考 token。
- **物理输入自动让出** —— 你一碰鼠标或键盘，循环立刻暂停。
- **双击 Esc 急停** —— 全局物理级刹车，不管 ZenPilot 正在做什么都能立刻停下。

### 第一天就能干的日常办公与研究活

- **10 个预装技能**，动态加载进 prompt：`word-docx`、`ppt-slides`、`excel-xlsx`、`pdf-toolkit`、`data-visualization`、`daily-writing`、`meeting-notes`、`deep-research`、`code-reviewer`、`life-planner`。
- **28 个精选 MCP 预设**（Playwright、Context7、Filesystem 等），并支持实时搜索**官方 MCP 注册表**。
- **免费优先的并行网页搜索（`zf-web`）** —— 最多 8 路并行的 `web_search` 与 `web_batch_fetch`。免 Key 提供方：DuckDuckGo、Wikipedia（按中/英文路由）、Google News RSS、Bing RSS、SearXNG；配置了 Key 时启用：DeepSeek Search、Exa、Tavily、Brave。结果用 RRF 融合，抓取做 DNS 绑定的 SSRF 防护，正文在 Rust 里过一遍 L1 Readability，并配合 BM25 段落召回（`web_find`）。

### 本地语音，支持中英混说

- **本地 Whisper ASR** —— Apple Silicon 用 `mlx-whisper`，Windows/Linux（CUDA 或 CPU）用 `faster-whisper`。不依赖 `ffmpeg`。
- **零捆绑权重** —— 25 MB 的 `ZenForge.app` 里没有任何模型，Whisper 权重按需下载到 `~/.zenforge/workers/`。

### 用手机控制电脑

- **出站 Rust `wss://` 中继客户端** —— 是桌面端主动连出去，而不是让你自己搭穿透。
- **Cloudflare Workers + SQLite Durable Object 中继**（`relay/`），开启 WebSocket Hibernation：每台桌面主机一个 DO，空闲房间在 Free 计划下花费 $0，也不和 Clash/VPN 路由打架。
- 打开 **设置 → 设备**，用 iOS 或 Android 扫码，再把网页添加到主屏，就是全屏 PWA。

### 长会话不失控

- **Prompt Caching** —— Prompt 按 `StaticPrefix` 与 `DynamicTail` 分层，前缀在字节级别保持稳定，只有尾部每回合变化。真实模型调用会透传 `cache_prefix_bytes` 和 `prompt_cache_key`，向 Anthropic 发 `cache_control` 断点，并记录 OpenAI `cached_tokens` 与 DeepSeek `prompt_cache_hit_tokens`。
- **自动压缩** —— 一个可插拔控制器，触发阈值可配（默认上下文窗口的 **78%**），内含三种策略加一种混合：
  - `ToolOutputPrune` —— 原地压缩工具输出，保留前缀
  - `RecencySliding` —— 用近期标记压缩旧回合
  - `FullOverviewSummary` —— 用结构化摘要头替换历史
  - `Hybrid` —— 随上下文压力上升在以上策略间逐级升级
- **三层记忆** —— 实时的 `SessionMemory` 草稿本（压缩后仍在，且不破坏静态前缀）、跨会话记忆存储，以及后台「Dreaming」整理：去重并把内容浓缩成严格限字的 **Owner Profile**（默认 **600 字符**）。
- **技能自优化** —— `Attempt → Reflect → Build → Qualify → Replay` 流水线（`zf-skills::optimizer`）会在后台把成功的多步运行（3 次及以上工具调用）蒸馏成候选 `SKILL.md`，带凭证泄漏检查和安全 slug；候选经审核、晋升，之后可被匹配回放。

### 把活路由到对的硬件上（`zf-infra`）

- 探测 **Apple Silicon 统一内存**（Metal）和 **NVIDIA CUDA 显存**，产出硬件画像与各后端预算份额。
- 管理本地 **MLX / vLLM / Whisper / VLA** Worker：拉起、健康轮询、日志环、显存预算约束、干净退出。
- 把硬件上限喂给 Swarm 并发规划（`POST /teams/plan`）。

---

## 当前阶段与后续独立研发

ZenForge 现在是一个**完整、可用、可插拔的 v1 Base Harness**。上面每个子系统都已经端到端接进运行时，藏在干净的 Rust trait 后面——你此刻就能编译、运行，并把它当日常驱动来用。

与此同时，有几个较深的子系统被**刻意保持可插拔**，目的是可以在不破坏核心运行时的前提下，独立研究、基准测试、逐步优化：

- **Prompt Caching × Compaction × Swarm × Infra 联合优化** —— 前缀稳定性、压缩时机、并发度与显存预算之间如何相互影响。钩子和实验接点都已在，但最优策略仍在实测中。
- **真实 API 的压缩 A/B 基准** —— 用真实服务商流量比较四种策略，而不是只看合成 token 数。
- **递归 Swarm 调度** —— 带深度上限的委派已经实现；在真实负载下的最优扇出与 TaskBoard 租约策略仍是开放问题。
- **自主技能回放** —— 候选已被蒸馏和筛选；针对某个任务该回放哪个已晋升技能，仍在持续研究。

这些都不妨碍你现在就用这个 harness——它们只是我们预计会随着更多数据而变动最多的部分。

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
        RT["Runtime<br/>Agent Loop · 检查点 · Hooks"]
        PM["Prompt / Memory / Compaction<br/>StaticPrefix · SessionMemory · Owner Profile"]
        TS["Teams / Swarm<br/>TaskBoard · DAG · git worktree"]
        ZP["ZenPilot<br/>桌面采集 · 动作突发"]
        SM["Skills / MCP<br/>10 技能 · 28 预设"]
        W["Web (zf-web)<br/>并行搜索 · RRF · Readability · BM25"]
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
# 运行完整 workspace 测试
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

### 3. 可选：自托管 Cloudflare 中继

```bash
cd relay
npm install
npx wrangler login
npx wrangler deploy
```

把部署得到的 `https://zenforge-relay.<subdomain>.workers.dev` 地址填进 **设置 → 设备 → 远程访问**，然后用手机扫码。

### 4. 测试与基准

```bash
cargo test --workspace

# Relay 协议测试
cd relay && npm test

# 桌面前端测试
cd apps/desktop && npm test
```

---

## 许可

Apache-2.0。所有核心代码均为 Rust、TypeScript 与 Swift 的独立原生实现。
