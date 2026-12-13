# 第 1 章：全景架构与 7 天渐进式阅读路线（怎么看这个代码库）

> 本章目标：先建立"系统怎么跑起来"的全局地图，再用 7 天从外到里读完关键代码。读完你会知道：一条用户消息如何从桌面端进入 Rust 服务端，被 Agent 循环处理，流式推回界面，最后落盘成可回放的会话。

## 1. 全景架构

整个项目可以理解为三层：**桌面壳（展示 + 输入）→ 服务端（HTTP / WebSocket 网关）→ 运行时（Agent Loop 与能力库）**。

```mermaid
flowchart TD
    subgraph APP["桌面端"]
        MAC["ZenForge.app (WKWebView + React)"]
        VIEW["ChatView.tsx / App.tsx"]
        MAC --> VIEW
    end

    subgraph SERVER["服务端 zf-server"]
        HTTP["REST: POST /runs / GET /runs/{id}/history"]
        WS["/ws & /api/remote.mux (WebSocket 多路复用)"]
        PB["prompt_builder.rs"]
        SS["sessions.rs (按 Turn 持久化)"]
    end

    subgraph RUNTIME["运行时 zf-runtime"]
        RUNNER["Runner (Agent Loop)"]
        LOOP["模型调用 → 工具调用 → 检查点"]
        RUNNER --> LOOP
    end

    subgraph CORE["能力库 crates"]
        ZC["zf-core (事件、消息、RunId)"]
        ZM["zf-model (OpenAI / DeepSeek 客户端)"]
        ZT["zf-tools (读写文件、Shell、搜索)"]
        ZMEM["zf-memory"]
        ZWEB["zf-web (抓取、搜索)"]
        ZSUB["zf-subagent"]
        ZMCP["zf-mcp"]
        ZST["zf-store (Checkpoint / EventLog)"]
        ZSB["zf-sandbox"]
        ZAP["zf-approval"]
    end

    VIEW -- "POST /runs" --> HTTP
    VIEW <-- "WS 订阅 run 流" --> WS
    HTTP -- "构造 Prompt" --> PB
    PB --> RUNNER
    RUNNER -- "流式事件 EventRecord" --> WS
    RUNNER --> LOOP
    RUNNER --> ZC
    RUNNER --> ZM
    RUNNER --> ZT
    RUNNER --> ZMEM
    RUNNER --> ZWEB
    RUNNER --> ZSUB
    RUNNER --> ZMCP
    RUNNER --> ZAP
    RUNNER -- "Turn 检查点" --> ZST
    ZT --> ZSB
    ZAP --> ZSB
    ZST --> SS
    SS --> HTTP
```

一句话理解各层职责：

| 层 | 负责 | 关键 crate / 目录 |
| --- | --- | --- |
| 桌面壳 | 启动 `zf-server`、用 WKWebView 加载 React 前端 | `apps/macos-shell/`, `apps/desktop/` |
| 服务端 | 提供 REST 与 WebSocket，管理 run 状态、会话历史、审批 | `crates/zf-server/` |
| 运行时 | 驱动 Agent Loop：调模型、执行工具、重试、压缩、检查点 | `crates/zf-runtime/` |
| 能力库 | 事件定义、模型客户端、工具、记忆、网络、子代理、MCP、存储、沙箱、审批 | `crates/zf-*/` |

## 2. Day 1 → Day 7 渐进式阅读路线

原则：**第一遍只追"数据怎么流动"，不深挖每个分支和配置项。** 下表列出每天要看的真实文件、重点与可跳过部分。

| 天 | 主题 | 必读文件 | 第一遍重点看什么 | 可先跳过什么 |
| --- | --- | --- | --- | --- |
| Day 1 | 全局入口 | `apps/macos-shell/ZenForgeLauncher.swift`、`apps/desktop/src/App.tsx` | 原生壳如何拉起 `zf-server` 并挂载 `WKWebView`；前端顶层如何维护会话、订阅 `WebSocketMux` | AppDelegate 里的菜单、磁盘权限等样板代码 |
| Day 2 | 桌面界面 | `apps/desktop/src/components/ChatView.tsx`、`apps/desktop/src/api.ts` | 输入框 `onSubmit(prompt)` 如何触发发送；`POST /runs` 与 WS 订阅帧的格式 | 大量样式、滚动、快捷键细节 |
| Day 3 | 服务端 HTTP 与 WS | `crates/zf-server/src/lib.rs`、`crates/zf-server/src/ws_mux.rs` | 路由表（`/runs`、`/ws`）；`GET /ws` 升级后如何 `subscribe` 到 `run` 流、如何把事件推给前端 | origin 校验细节、所有 route 的完整列表、测试模块 |
| Day 4 | Prompt 与会话 | `crates/zf-server/src/prompt_builder.rs`、`crates/zf-server/src/sessions.rs` | 服务端如何把用户输入 + 系统提示拼成发送给 Runner 的 prompt；`sessions.rs` 如何把 checkpoint 的 messages 归并成一个 `HistoryTurn` | prompt 里每个模板片段的文案、分页/排序细节 |
| Day 5 | 事件与模型 | `crates/zf-core/src/event.rs`、`crates/zf-model/src/lib.rs` | `Event` 枚举有哪些变体（`ModelDelta`、`ReasoningDelta`、工具事件…）；模型客户端如何请求 OpenAI / DeepSeek 并返回流式增量 | 序列化字段顺序、单元测试 |
| Day 6 | Agent Loop | `crates/zf-runtime/src/runner.rs` | `Runner` 的构造与 `run()`：发送模型 → 收集 `StreamDelta` → 执行工具 → 写检查点 → 产出 `RunOutcome` | 预算、压缩、子代理等扩展方法，先看主干 |
| Day 7 | 周边能力与网络/存储 | `crates/zf-web/src/lib.rs`、`crates/zf-tools/src/lib.rs`、`crates/zf-store/src/lib.rs`、`crates/zf-subagent/src/lib.rs`、`crates/zf-mcp/src/lib.rs`、`crates/zf-sandbox/src/lib.rs`、`crates/zf-approval/src/lib.rs` | 每个 crate 的 `lib.rs` 只看模块声明与 `pub use`，知道它能做什么即可；`zf-web` 看 `lib.rs` 导出的 provider/router/cache 模块 | 各 crate 内部实现与测试，第二遍再按需深入 |

阅读技巧：每打开一个文件，先看文件顶部 `//!` 注释和 `pub` 项，再顺着 grep 一处调用点跳转，形成"一条线"而不是"一片面"。

## 3. 一条消息的全链路追踪

以在输入框输入 `"hello"` 并回车为例：

1. **前端发起**：`apps/desktop/src/components/ChatView.tsx` 捕获输入并调用 `onSubmit(prompt)`；`App.tsx` 的 `handleSubmit` 先乐观更新界面（置 `isStreaming`、插入用户消息），再调用 `api.createRun(prompt)`，即 `POST /runs`（见 `apps/desktop/src/api.ts`）。
2. **服务端接收**：`crates/zf-server/src/lib.rs` 中 `/runs` 的处理器启动后台 run，经 `prompt_builder.rs` 组装 prompt 后交给 `zf-runtime` 的 `Runner`（`crates/zf-runtime/src/runner.rs`）。
3. **调用模型**：`Runner` 通过 `zf-model` 的 `ModelClient` 请求 OpenAI / DeepSeek 的 SSE 流；流式片段 `StreamDelta::Text` / `StreamDelta::Reasoning` 被映射为事件 `Event::ModelDelta` / `Event::ReasoningDelta`（`runner.rs` 中 `to_event` 附近，`event.rs` 定义）。
4. **事件回推**：这些 `EventRecord` 写入 run 的 `events.jsonl` 并广播；前端在 `api.ts` 的 `WebSocketMux` 中订阅 `stream: "run"`，`crates/zf-server/src/ws_mux.rs` 的 `subscribe` 处理器按 `run_id` 尾随该日志，把新事件通过 `/ws` 推给浏览器。
5. **界面实时渲染**：`ChatView.tsx` 收到 `reasoning_delta`（思考区）与 `model_delta`（正文区）增量，逐字拼接到对应消息气泡，用户看到"正在思考 / 正在输出"。
6. **落盘成 Turn**：Agent Loop 在每步边界写 `Checkpoint` 到 `zf-store`（`EventLog` + `CheckpointStore`）；run 结束后 `crates/zf-server/src/sessions.rs` 的 `history` 会从最新 checkpoint 读取消息，用 `HistoryTurn` 把一次"用户提问 + 推理 + 工具步骤 + 最终回答"归并为一个 Turn，供 `GET /runs/{run_id}/history` 与刷新后回放。

记住三个关键衔接点：`api.createRun` ↔ `POST /runs`；`WebSocketMux` 订阅 ↔ `ws_mux.rs` 的 `subscribe`；`Checkpoint` ↔ `sessions.rs` 的 `HistoryTurn`。理解了它们，后续章节的细节都能挂到这条主干上。
