[English](README.md) | [简体中文](README.zh-CN.md)

# ZenForge

**用 Rust 构建的硬件感知个人 AI Agent 运行时——把可插拔 Agent Harness、实时桌面操控（ZenPilot）与本地/云端 AI 基础设施整合进一个轻量原生应用中。**

[![Rust Edition](https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Workspace](https://img.shields.io/badge/workspace-31%20crates-2ea44f)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-111111?logo=apple&logoTagColor=111111)](#快速开始)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](Cargo.toml)
[![Weights](https://img.shields.io/badge/%E6%8D%86%E7%BB%91%E6%A8%A1%E5%9E%8B%E6%9D%83%E9%87%8D-0%20MB-6b7280)](#5-日常办公并行搜索与本地中英语音)

---

## 为什么做 ZenForge

现有的 Agent 工具普遍存在几处割裂：终端里的编程 Agent 控不了桌面和浏览器；能点屏幕的 Computer-Use Demo 又管不了大型代码库、做不到多 Agent 隔离改代码；大多数框架既不感知你的 Apple Silicon 统一内存或 NVIDIA 独立显存，也没法在 Clash/VPN 环境下让手机直接远程操控电脑。

| 能力维度 | 终端编程 Agent（Claude Code / Codex） | 桌面操控 Demo | **ZenForge** |
| :--- | :--- | :--- | :--- |
| 多 Agent 协作与 `git worktree` 写隔离 | 单主循环 / 有限并发 | 无 | **TaskBoard 抢单池 + DAG + 递归子代理 + `git worktree`** |
| 低延迟桌面与浏览器操控 | 无 | 慢 / 易失控 | **ZenPilot**（macOS `ScreenCaptureKit` 20fps + Windows 进程内 Win32 FFI + 双端全局双击 `Esc` 急停） |
| 硬件感知本地/云端调度 | 纯云端 | 写死后端 | **`zf-infra`**：按 Apple 统一内存与 NVIDIA 独立显存分别调度 |
| 轻量原生桌面应用 | 纯命令行 | 浏览器 / Electron | **macOS `ZenForge.app`（25 MB）** + **Windows `ZenForge.exe`（12 MB 绿色包）**，零模型权重打包 |
| Clash/VPN 下手机远程控制 | 需手动搭隧道 | 无 | **出站 `wss://` Cloudflare Durable Object 中继 + 扫码自动配对** |
| 日常办公与本地中英语音 | 需自行折腾 | 无 | **预装 10 项日常/办公技能 + 28 个 MCP 预设 + 本地 Whisper 语音** |

---

## 界面截图

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/chat-workspace.png" alt="主对话与工作区" width="100%"/>
<br/><sub><b>主对话与工作区</b><br/>双流式思考与工具卡片、实时 <code>Cache XX%</code> 与 Token 吞吐、跨平台工作区切换</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/zenpilot.png" alt="ZenPilot 实时桌面操控" width="100%"/>
<br/><sub><b>ZenPilot —— 实时桌面操控</b><br/>20fps 画面流、Fast / Smart 模式切换、键鼠介入自动让出与全局双击 Esc 急停</sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/teams.png" alt="多智能体团队与 Swarm 蓝图" width="100%"/>
<br/><sub><b>多智能体团队与 Swarm 蓝图</b><br/>按硬件预算调度的 TaskBoard / DAG / 递归拓扑与实时队友协作看板</sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/extensions.png" alt="预装技能与 MCP 注册表" width="100%"/>
<br/><sub><b>预装技能与官方 MCP 注册表</b><br/>开箱即用的 10 项办公/生活技能、自动提炼候选技能、28 个 MCP 预设与实时搜索</sub>
</td>
</tr>
</table>

---

## 现在就能用它完成什么

### 1. 写代码、重构与多智能体并行协作
- **双流式执行循环**：思考流（`reasoning_delta`）与正文流独立渲染，内置 `read_file`、`write_file`、`apply_patch`、`grep_files`、`find_files` 与沙箱化 `shell`。
- **自发子代理委派**：主 Agent 在面对代码库探索、多文件检索、Bug 定位等子任务时，会主动派生轻量 `task` 子代理并行处理，无需用户每次手动提醒。
- **多模式 Swarm（`zf-subagent`）**：
  - 内置 4 套开箱团队蓝图（`Full-Stack Engineering Team`、`Agent Swarm · Parallel Squad`、`Deep Research & Synthesis Squad`、`Bug Hunt & Security Audit`），启动前可切换拓扑（**Auto / TaskBoard / DAG / Recursive**）。
  - **`TaskBoard` 并发抢单池**：原子租约认领、心跳续租、超时防饥饿回收与死锁检测。
  - **深度受限递归子代理**：支持子代理继续派生下级研究助手（`max_depth = 2`），防止无限递归。
  - **并行实时协作**：每个并发 Worker 自动获得共享看板工具 `board_post` / `board_read`，运行卡片直接呈现硬件优化档位（`Apple Unified · Metal` / `NVIDIA CUDA · Discrete`）、并发上限、缓存命中率以及队友之间实时交换的协作消息。
  - **真实 `git worktree` 写隔离**：并发编码任务各自在独立分支和 worktree 中修改，互不覆盖。

### 2. 实时操作桌面与浏览器（ZenPilot）
- **macOS**：原生 `ScreenCaptureKit` 20fps 内存 JPEG 流（`zf-screencap`），自动屏蔽 ZenForge 自身悬浮控制条。
- **Windows**：纯进程内 Win32 `user32` FFI 驱动（`SetCursorPos` + `SendInput` + `KEYEVENTF_UNICODE`），点击、拖拽、滚轮与中英文输入零 PowerShell 进程启动开销，并自动将误发的 `cmd+` 快捷键转换为 `ctrl+`。
- **SSE 多动作连续执行**：单轮规划可连续下发 3–6 个动作，显著降低操作延迟。
- **Fast（无思考）/ Smart（思考）双档切换**：按会话持久化——日常高频点按选 Fast（约 1 秒响应），复杂多步规划切 Smart。
- **双端物理级安全急停**：人手一动鼠标或键盘立即暂停；macOS（`CGEventTap`）与 Windows（`WH_KEYBOARD_LL`）均支持**全局双击 `Esc` 强制急停**。

### 3. 外层平台解耦（`HostPlatform`）与统一数据目录
- **系统抽象凌驾于工具之上（`crates/zf-core/src/platform.rs`）**：自动识别 `macOS / zsh / cmd`、`Windows / PowerShell / ctrl`、`Linux / bash / ctrl`，将宿主平台规范写入字节稳定的静态 Prompt 前缀，避免模型在 Windows 上误敲 Unix 命令或 `Cmd` 快捷键。
- **Windows 全链路适配**：无沙箱 Shell 与斜杠展开走 `powershell.exe -NoProfile -NonInteractive` + `CREATE_NO_WINDOW`（不闪黑框）；MCP 的 `npx`/`npm`/`pnpm`/`yarn` 自动通过 `cmd.exe /C` 启动；文件夹选择器支持 `This PC (Drives)` 盘符切换与路径栏直接粘贴跳转。
- **统一独立的数据目录**：所有聊天记录、SQLite 检查点、API Key、记忆、技能与中继身份统一存放在用户主目录——macOS/Linux 为 `~/.zenforge-rs`，Windows 为 `%USERPROFILE%\.zenforge-rs`（与 `~/.claude`、`~/.codex` 一致）。以后覆盖升级 `ZenForge.app` 或 `ZenForge.exe` 绝不丢失任何历史记录和配置。

### 4. 长会话效率闭环（Prompt Caching + 自动压缩 + 三层记忆 + 技能回放）
- **Prompt Caching**：严格区分字节稳定的 `StaticPrefix` 与每轮变化的 `DynamicTail`；每次模型调用实时透传 `cache_prefix_bytes` 与 `prompt_cache_key`，支持 Anthropic `cache_control` 断点，并解析 OpenAI `cached_tokens` 与 DeepSeek `prompt_cache_hit_tokens`（聊天与团队面板直接展示 `Cache XX%`）。
- **可插拔自动压缩**：上下文达到阈值（默认 `78%`，可在 **Settings → Memory** 实时调整）自动触发，内置 4 种可插拔策略：
  - `Hybrid`（默认）：优先裁剪冗长的历史工具输出以保留 KV 缓存前缀，仅在压力仍超标时再逐级升级。
  - `ToolOutputPrune`：原地压缩旧工具返回结果，不破坏前缀缓存。
  - `RecencySliding`：原文保留最近多轮对话，折叠更早的中间轮次。
  - `FullOverviewSummary`：提炼目标、进展与关键结论的结构化检查点。
- **三层「做梦式」记忆架构**：
  1. `SessionMemory`：单会话工作便签（目标、读写过的文件、用户中途指令），持久化至 `session-memory.json`，压缩后自动回注且不破坏静态前缀。
  2. 跨会话记忆：按 `User` / `Project` 作用域存储持久事实（支持 `ExplicitOnly` / `Auto` / `Off`）。
  3. 后台「做梦」整理：定期对跨会话记忆做中英文去重清理，并自主提炼成严格限字的 **Owner Profile**（默认上限 `600 字`），持续加深对主人的理解但不拖累 Prompt 体积。
- **隐性技能自优化（`Attempt → Reflect → Build → Qualify → Replay`）**：3 步以上的成功任务结束后，后台非阻塞自动提炼候选技能并校验格式与敏感信息，存入 `.candidates/`；在 **Extensions → Skills** 中可一键 **Promote** 正式启用，后续匹配任务会自动收到不破坏前缀缓存的回放提示。

### 5. 日常办公、并行搜索与本地中英语音
- **开箱预装 10 项高频技能**（每轮动态热加载进 Prompt）：`word-docx`（Word）、`ppt-slides`（PPT）、`excel-xlsx`（Excel 公式与图表）、`pdf-toolkit`（PDF 读写合并导出）、`data-visualization`（数据图表）、`daily-writing`（邮件/周报/双语润色）、`meeting-notes`（会议纪要）、`deep-research`（深度研究）、`code-reviewer`（代码审查）、`life-planner`（行程与方案对比）。
- **28 个精选 MCP 预设 + 官方 MCP 注册表实时搜索**。
- **8 路免费优先并行搜索（`zf-web`）**：内置 DuckDuckGo、Wikipedia、Google News RSS、Bing RSS、SearXNG，可选接入 DeepSeek Search / Exa / Tavily / Brave；支持 RRF 融合、DNS 绑定防 SSRF、Rust 原生 Readability 正文抽取与 BM25 段落召回（`web_find`）。
- **本地优先中英混说语音**：Apple Silicon 走 `mlx-whisper`，Windows/Linux 走 `faster-whisper`（自动吃 NVIDIA CUDA），不依赖 `ffmpeg`；安装包内 **0 MB 捆绑模型权重**，按需下载至 `~/.zenforge/workers/`。

### 6. 手机远程控制与硬件感知基础设施（`zf-infra`）
- **Clash/VPN 环境下也能直连的手机远程控制**：桌面端主动通过 Rust `wss://` 外连 Cloudflare Workers + SQLite Durable Object 中继（`relay/`，启用 WebSocket Hibernation，Free 计划空闲零费用）。在 **Settings → Devices** 手机扫码即可自动配对，添加到主屏幕即全屏应用体验。
- **按硬件物理特性分叉调度**：
  - **Apple Silicon（`apple_unified_metal`）**：从统一内存池实时扣除活跃本地 Worker 占用，控制并发防 Metal 内存抖动，优先共享静态前缀缓存。
  - **NVIDIA 独显（`nvidia_cuda_discrete`）**：将独立显存（供本地 CUDA / vLLM / Whisper 使用）与主机 RAM/CPU 解耦，并行 `git worktree` 与云端 Swarm 扩展不挤占显存。

---

## 架构与仓库结构

```mermaid
flowchart TD
    subgraph Clients["客户端"]
        MAC["macOS ZenForge.app (25 MB)<br/>Swift WKWebView + ScreenCaptureKit"]
        WIN["Windows ZenForge.exe (12 MB)<br/>零依赖 Rust GUI + Win32 FFI"]
        MOB["移动端 PWA (iOS / Android)<br/>扫码自动配对"]
    end

    RELAY["Cloudflare Relay<br/>Workers + SQLite Durable Object (wss://)"]
    SRV["zf-server<br/>Axum HTTP + /ws 多路复用 + 鉴权 + 静态 UI"]

    subgraph Harness["可插拔 Base Harness (Rust)"]
        PLT["HostPlatform<br/>macOS/zsh · Windows/PowerShell · Linux/bash"]
        RT["zf-runtime<br/>Agent Loop · 检查点 · 自动压缩"]
        PM["Prompt 与记忆<br/>静态前缀缓存 · SessionMemory · 做梦整理"]
        SW["zf-subagent<br/>TaskBoard · DAG · 递归 · 协作看板 · git worktree"]
        ZP["zf-computer-use (ZenPilot)<br/>macOS SCK · Windows Win32 · 双击 Esc 急停"]
        EXT["Skills / MCP / Web<br/>10 预装技能 · 自优化回放 · 28 MCP · 8 路搜索"]
    end

    subgraph Infra["zf-infra（硬件感知基础设施）"]
        CLOUD["云端模型<br/>DeepSeek · OpenAI · Anthropic · OpenCode"]
        LOCAL["本地 Worker（按需安装）<br/>MLX · CUDA · vLLM · Whisper · VLA"]
    end

    MAC & WIN -->|127.0.0.1| SRV
    MOB -->|wss://| RELAY --> SRV
    SRV --> PLT --> RT
    RT --> PM & SW & ZP & EXT
    RT & SW & ZP --> Infra
```

```text
zenforge-rs/
├── crates/                 # 31 个 Rust crates（Edition 2024）
│   ├── zf-core             # 核心事件、TokenUsage、HostPlatform（OS/Shell/快捷键/user_home_dir）
│   ├── zf-prompt           # StaticPrefix / DynamicTail 分层与可插拔 PromptCachePolicy
│   ├── zf-model            # OpenAI/DeepSeek/Anthropic 流式解析、缓存断点与缓存命中统计
│   ├── zf-compaction       # AutoCompactionController + 4 种可插拔策略 + 离线压测基准
│   ├── zf-memory           # SessionMemory、跨会话 FileStore 与后台 Dreaming 整理引擎
│   ├── zf-subagent         # TaskBoard 并发池、DAG、RecursiveDepthGuard、MessageBoard、worktree
│   ├── zf-skills           # 技能目录与 5 阶段 SkillOptimizer（Attempt..Replay）
│   ├── zf-computer-use     # ZenPilot 运行时（macOS ScreenCaptureKit + Windows 进程内 Win32 FFI）
│   ├── zf-infra            # Apple Metal / NVIDIA CUDA 探测、本地 Worker 与 Swarm 硬件预算
│   ├── zf-web              # 8 路免费优先并行搜索、RRF、Readability、BM25
│   ├── zf-runtime          # 主循环、实时 Prompt Caching、自动压缩与 SessionMemory 保留
│   ├── zf-server           # Axum HTTP/WS 服务端、Cloudflare 中继客户端与全套管理 API
│   └── zf-tools / zf-mcp / zf-sandbox / zf-hooks / zf-approval / zf-store / zf-cli ...
├── apps/
│   ├── desktop/            # React + TypeScript + Vite 桌面与移动端 PWA 前端
│   ├── macos-shell/        # 原生 Swift WKWebView 启动壳、ScreenCapHelper 与 CGEventTap 急停
│   └── windows-shell/      # 零依赖 Rust 无黑框启动器（ZenForge.exe）与 WH_KEYBOARD_LL 急停
├── relay/                  # Cloudflare Workers + SQLite Durable Object 远程中继
├── workers/                # 可选本地 Python Worker（asr-worker、vla-worker、vlm-worker）
└── scripts/                # macOS 应用打包与本地签名脚本
```

---

## 快速开始

### macOS 原生应用

前置条件：macOS 14+、Rust toolchain、Node.js 20+、Xcode Command Line Tools。

```bash
./scripts/package-macos-app.sh --install
open /Applications/ZenForge.app
```

### Windows 原生启动器（`ZenForge.exe`）

在 Windows 上原生构建（或从 macOS 通过 `x86_64-pc-windows-gnu` + `mingw-w64` 交叉编译）：

```powershell
# 构建前端
cd apps\desktop && npm install && npm run build && cd ..\..

# 构建服务端与零依赖无黑框 GUI 启动器
cargo build --release -p zf-server
cd apps\windows-shell && cargo build --release && cd ..\..
```

将 `ZenForge.exe` 与 `bin\zf-server.exe`、`ui\`（`apps/desktop/dist`）、`workers\` 放在同一目录，双击 **`ZenForge.exe`** 即可运行（无黑框、自动分配空闲端口、全局双击 `Esc` 急停，数据统一保存在 `%USERPROFILE%\.zenforge-rs`）。

### 全平台 CLI / 服务端

```bash
cd apps/desktop && npm install && npm run build && cd ../..
cargo run --release -p zf-server -- \
  --addr 127.0.0.1:8787 \
  --ui-dir apps/desktop/dist \
  --streaming --subagents --computer-use
```

### 可选：自托管 Cloudflare 远程中继

```bash
cd relay
npm install
npx wrangler login
npx wrangler deploy
```

将部署输出的 `https://zenforge-relay.<subdomain>.workers.dev` 填入 **设置 → 设备 → 远程访问**，手机扫码即可连接。

### 全量测试与基准

```bash
# 全仓 31 个 Rust crate 测试
cargo test --workspace

# Cache x Compaction x Swarm 离线基准测试
cargo test -p zf-compaction --test cache_compaction_bench -- --nocapture

# 前端与中继测试
cd apps/desktop && npm test
cd ../relay && npm test
```

---

## 当前阶段与后续独立研发

ZenForge 目前是一套**完整可运行、模块可插拔的初版 Base Harness**：上述所有能力均已端到端接进真实运行主循环，并配有自动化测试保障。

同时，以下几个核心方向被刻意解耦在清晰的 Rust trait 之后，便于后续作为独立课题深入研究、实测并持续向极限优化，而不会牵一发动全身：

- **`Cache × Compaction × Swarm × Infra` 联合优化**：在真实云端与本地混合负载下，系统研究前缀缓存命中率、压缩时机、Swarm 并发度与显存/统一内存压力之间的最优平衡。
- **真实 API 压缩策略 A/B 实测**：在长周期真实编码与研究任务中对比 `ToolOutputPrune`、`RecencySliding`、`FullOverviewSummary` 与 `Hybrid` 的实际省 Token 效果与任务完成率。
- **自适应递归 Swarm 调度**：优化多层级子代理扇出策略、TaskBoard 租约参数以及队友看板协作效率。
- **自主技能回放（Tool-as-Cache）**：持续提升自提炼技能与确定性脚本的自动验证质量及检索命中精度。

---

## 许可

Apache-2.0。
