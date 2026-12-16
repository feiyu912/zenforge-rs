# zenforge-rs

> 📚 **新手源码导读 · Rust/Go 对照 · Codex CLI / DSH 对标指南**：[docs/LEARNING_GUIDE.md](docs/LEARNING_GUIDE.md)
> 🎓 **交互式可视化学习站**：`cd apps/learning-studio && npm run dev`（架构拓扑动画 · Rust/Go 双栏实验室 · 12 维度对比看板 · 7 天打卡）

**ZenForge (`zenforge-rs`)** 是一个用 **Rust (Edition 2024)** 从零构建的现代化多端 AI Agent 底座与桌面工作台——以原生单二进制内核、可插拔工具与安全闸门为核心，对标 [openai/codex](https://github.com/openai/codex) 与 DSH/Qoder 桌面体验，并包含独立打包的 **20 MB 原生 macOS 桌面应用（`ZenForge.app`）** 与 **局域网扫码即用的移动端 PWA**。

---

## 核心特性

- **双流式 Agent 内核与结构化多轮记忆**：独立 `reasoning_delta` 思考流 + `model_delta` 正文流；按 Turn 持久化思考过程、工具卡片与真实 Token 吞吐（`⚡ tok/s`）；重启后自动识别孤儿任务为 `interrupted`。
- **可配置 1M 上下文窗口与真实 `/compact` 压缩**：按模型自定义上下文上限（默认 `1M`），实时拆分 `System prompt / System tools / Skills / Messages` 占比，支持一键 `Compress context` 摘要压缩。
- **Codex / DSH 级记忆内核（`zf-memory` + `prompt_builder`）**：每轮动态组装 System Prompt，自动分层发现 `<data_dir>/AGENTS.md` 与 `<workspace>/AGENTS.md|CLAUDE.md`；默认 `ExplicitOnly` 写入闸门（可选 `Auto` / `Off`），支持去重更新、遗忘删除与设置页可视化管理。
- **DSH 风格多模型路由与 7 档推理强度**：支持 OpenCode、DeepSeek、OpenAI、Anthropic、Ollama、OpenRouter 等多配置热切换、单独探活测试与 `off / auto / low / medium / high / xhigh / max` 7 档推理强度。
- **免费优先互联网检索引擎（`zf-web`）**：多源检索（SearXNG / Bing RSS / DuckDuckGo / Wikipedia + 可选 Exa / Tavily / Brave）+ RRF 融合 + SQLite 缓存 + DNS 绑定防 SSRF + L1 Rust 原生 Readability HTML→Markdown + L2 Jina Reader / Firecrawl Local + BM25 `web_find`，内置设置页实时搜索/抓取测试。
- **多智能体协同与后台 Bot**：
  - 内置 4 个专职子智能体（`researcher / coder / reviewer / helper`）与 `SUBAGENT` 专属卡片；
  - `zf-subagent` 支持 DAG 拓扑调度、共享 `MessageBoard`、真实 Git Worktree 写隔离（`write_isolated`）与 `TEAM DAG` 卡片；
  - `BotSupervisor` 支持 Cron 定时触发、硬 Token/工具/时长预算与 `tokio::task_local!` 命名空间记忆隔离。
- **Computer Use 2.0 可插拔内核（`zf-computer-use`）**：
  - 统一 `DesktopRuntime` + RAII 独占 `SessionLease` + 60 帧鼠标历史缓冲；
  - 吸收 `freefall` 核心理念：macOS Accessibility UI 控件树（`desktop_ax_tree`）、**后台操控不抢鼠标**（`desktop_background_action`）、**Dry-Run 预演模式**、高危动作硬确认与**全局双击 `Esc` 物理急停**；
  - 可插拔 `VlaInferenceProvider`（支持本机/局域网 Dexter-1 30Hz 动作块闭环推理，自动回退传统模式，见 [ADR-0003](docs/adr/0003-pluggable-computer-use-vla.md)）。
- **原生桌面端 + 移动端 PWA + 语音输入**：
  - **20 MB 原生 `ZenForge.app`**（Swift Cocoa + `WKWebView` + 内置 Release `zf-server` + macOS 原生 `Speech.framework` 实时语音输入）；
  - **4 套主题瞬切**（Warm Cream / Obsidian Dark / Midnight Slate / Pure Light）、智能吸底防抖滚动、右侧 Git Diff / Approvals / Artifacts / Desktop 面板、24 项 Extensions（12 Skills + 12 MCP）一键发现页；
  - 局域网安全扫码自动配对（本机 `127.0.0.1` 免登，局域网强制 Bearer Token 鉴权），`< 768px` 自动切换手机抽屉与底部安全区 Tab 栏；另附原生 SwiftUI 客户端源码（`apps/apple/`）。

---

## 仓库结构

```text
zenforge-rs/
├── crates/                 # 30 个 Rust workspace crates（Edition 2024）
│   ├── zf-core             # 核心事件（含 reasoning_delta）、消息、错误与配置
│   ├── zf-runtime          # Agent Loop、动态 SystemPromptProvider、检查点、门禁与取消
│   ├── zf-model            # OpenAI/DeepSeek/Anthropic 流式解析、重试与热切换
│   ├── zf-tools            # 内置工具、沙箱化 shell、超时与输出截断
│   ├── zf-memory           # 作用域记忆、去重更新、删除与摘要蒸馏
│   ├── zf-compaction       # 上下文窗口压缩与摘要
│   ├── zf-web              # 免费优先搜索路由、RRF、DNS 防 SSRF、Readability/Firecrawl、BM25
│   ├── zf-computer-use     # 可插拔 DesktopRuntime、SessionLease、AX 后台模式、Dry-Run、VLA 路由
│   ├── zf-subagent         # 4 个内置专职子智能体、DAG 编排、MessageBoard、Git Worktree 隔离
│   ├── zf-mcp              # MCP stdio 客户端与 ArtifactSink 自动截图落盘
│   ├── zf-sandbox / zf-policy / zf-approval / zf-redact
│   ├── zf-store / zf-jobs / zf-goals / zf-schedule / zf-skills / zf-workflow ...
│   ├── zf-server           # Axum HTTP + /ws 多路复用 + 静态 UI 托管 + 鉴权配对
│   └── zf-cli              # CLI 与 `zenforge-rs acp`（JSON-RPC 2.0 IDE 协议）
├── apps/
│   ├── desktop/            # React + TypeScript + Vite 桌面与移动端 PWA 前端
│   ├── macos-shell/        # 原生 Swift WKWebView 启动壳（内置语音桥 + 双击 Esc 急停）
│   ├── learning-studio/    # 交互式可视化源码学习与 Rust/Go 对照站
│   └── apple/              # 原生 SwiftUI Mac / iOS 客户端源码（含扫码配对）
├── scripts/
│   └── package-macos-app.sh # 一键打包、签名并安装 /Applications/ZenForge.app
└── docs/
    ├── LEARNING_GUIDE.md   # 4 章新手源码导读、Rust/Go 对照与 Codex/DSH 对标手册
    └── adr/                # 架构决策记录（含 Computer Use 2.0 / VLA 设计）
```

---

## 快速开始

### 1. 一键打包并安装 macOS 桌面应用（推荐）

前置条件：macOS 14+、Rust toolchain、Node.js 20+、Xcode Command Line Tools。

```bash
# 构建前端、Release 后端、原生 Swift 壳并安装到 /Applications/ZenForge.app
./scripts/package-macos-app.sh --install

# 双击启动，或命令行打开
open /Applications/ZenForge.app
```

### 2. 纯命令行 / 服务端开发运行

```bash
# 构建并运行全量 Rust 测试与 Clippy 质量门禁
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# 构建桌面前端
cd apps/desktop && npm install && npm run build && cd ../..

# 启动服务端（自动探测 apps/desktop/dist 与 ~/.zenforge-rs 配置）
cargo run --release --bin zf-server -- \
  --addr 127.0.0.1:8787 \
  --subagents \
  --browser \
  --computer-use
```

### 3. 启动交互式学习站（Learning Studio）

```bash
cd apps/learning-studio
npm install
npm run dev
# 访问 http://127.0.0.1:5174
```

### 4. CLI 与 IDE ACP 协议

```bash
cargo run --bin zenforge-rs -- run "Inspect this workspace"
cargo run --bin zenforge-rs -- replay <run_id>
cargo run --bin zenforge-rs -- resume <run_id>
cargo run --bin zenforge-rs -- acp
```

---

## 质量门禁

- **格式与静态检查**：`cargo fmt --all -- --check` · `cargo clippy --workspace --all-targets -- -D warnings`
- **单元测试**：`cargo test --workspace`（覆盖核心运行时、记忆策略、联网检索、Computer Use 2.0、多智能体 DAG、WebSocket 多路复用与 HTTP 路由）
- **前端类型与构建**：`cd apps/desktop && npx tsc --noEmit && npm run build`

---

## 许可

Apache-2.0。架构参考了 Codex CLI、DSH 与 Freefall 等开源项目的设计思想，所有核心代码均为独立 Rust/TypeScript/Swift 原生实现。
