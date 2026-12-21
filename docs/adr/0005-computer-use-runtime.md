# ZenForge Computer Use Runtime — Phase 1 (ADR 0005)

> 日期：2026-12-20
> 状态：已接受，Phase 1 实现
> 适用主线：ZenForge Rust Agent Harness
> 前置：ADR 0003（可插拔 Computer Use 与 Dexter-1 VLA）

## 1. 背景与目标

Phase 0 的 Computer Use 以一次性离散工具（`desktop_screenshot`、`desktop_action`、
`desktop_vla_task` 等）为核心，每次调用都由外层 LLM 发起，难以支撑游戏、多步网页流程、
弹窗关闭后继续交互等连续任务。Phase 1 将 Computer Use 升级为**独立、解耦的
Computer Use Runtime**：

- 一个 `ComputerUseSession` 拥有自己的闭环生命周期，可在后台连续观察、决策与执行。
- 感知、策略、动作三层彼此解耦，可以独立替换（本地 VLM、远端 VLM、Dexter-1 VLA）。
- 严格能力隔离：会话只拥有捕获、感知、决策、输入执行能力，不能跳转到 shell 或其他工具。
- 支持运行中人类 Steering（`POST /computer/session/steer`）与干净的停止/急停。

## 2. 三速循环（3-Speed Loop）

| 速度 | 层 | 典型组件 | 频率 | 职责 |
| --- | --- | --- | --- | --- |
| 慢速（Slow） | 外层 LLM Planner | Agent / `desktop_session_task` | 每次任务 | 目标任务拆解、启动/停止会话、读取结构化摘要 |
| 中速（Medium） | Perception + Policy | `PerceptionBackend` + `PolicyBackend` | 每帧/每周期 | 屏幕变化感知、步骤规划、steer 整合、选择动作或委托 VLA |
| 快速（Fast） | Action / Dexter-1 | `DesktopRuntime` + `VlaController` | 观测即执行（~30 Hz） | 指针/键盘/滚轮/拖拽的细粒度闭环执行 |

中速循环在每轮把手动 `steer` 合并进策略输入；快速循环只在缓存帧发生变化或需要细粒度
指针控制时介入，避免每个动作都调用远端 VLM。

## 3. 解耦 Trait 设计

- `PerceptionBackend`（`perception.rs`）
  - `observe(&FrameObservation, goal) -> PerceptionSnapshot`
  - 实现：`PassthroughPerceptionBackend`（零 VLM 的元数据/变化摘要）、
    `HttpVlmPerceptionBackend`（OpenAI 兼容 `/v1/chat/completions` 视觉端点）。
- `PolicyBackend`（`policy.rs`）
  - `decide(goal, perception, history, steer) -> PolicyDecision`
  - `PolicyDecision`：`ExecuteBatch(ActionBatch)`、`DelegateVla { instruction, max_cycles }`、
    `Done { summary }`、`Impossible { reason }`。
  - 实现：`HttpVlmPolicyBackend`（OpenAI 兼容视觉/文本端点，严格 JSON 解析）。
- `DesktopRuntime`（`runtime.rs`）
  - 既有捕获与输入接口，新增 `release_all_inputs()`（释放所有按住的鼠标键与键盘键）。
- `ScreenCaptureStream`（`capture.rs`）
  - 包装 `Arc<dyn DesktopRuntime>`，维护单调帧序号、FNV-1a 快速帧哈希、变化检测
    （`changed` / `unchanged_streak`）与陈旧帧丢弃统计。

三者通过 `ComputerUseSession` 组合；任一后端可单独替换，不依赖具体模型或传输方式。

## 4. 统一多输入动作协议（`ActionBatch`）

`ComputerAction` 在原有离散输入之外增加：

- `KeyDown { key }` / `KeyUp { key }`：按下/释放单个键并跟踪按住状态。
- `KeyChord { keys, hold_ms }`：按住一组键（含修饰键）指定时长后逆序释放。
- `Wait { ms }`：显式停顿。

批量协议：

- `TimedAction { action, delay_ms }`
- `ActionBatch { steps, deadline_ms }`
- `ActionFeedback { executed, elapsed_ms, stale_dropped, error }`

执行语义：批次在 `deadline_ms` 之后视为陈旧，整批丢弃并记录 `stale_dropped=true`；
每个步骤执行前检查 kill switch 与取消状态；任何中止路径都调用
`release_all_inputs()` 释放鼠标键与键盘键。

## 5. `ComputerUseSession` 生命周期与隔离

状态机：`Idle -> Running -> Completed | Stopped | Failed`。

- `SessionConfig { goal, max_steps, max_duration_ms, frame_interval_ms, max_stale_ms }`
- `SessionHandle`：`steer(msg)`、`stop()`、`snapshot()`；服务端 `VlaRuntime` 持有当前活跃
  会话的共享句柄，供 HTTP 路由与 `POST /runs/{id}/steer` 转发 steer。
- `ComputerUseSession::run(...)`：
  1. 通过 `SessionCoordinator` 获取独占 `DesktopLease`（RAII，drop/cancel/kill 自动释放）。
  2. 循环：捕获帧 → 变化门控（连续未变化超过 `max_stale_ms` 的重复帧计入丢弃）→
     感知 → 合并 steer → 策略决策。
  3. `ExecuteBatch`：按 deadline 检查陈旧、执行步骤、处理 `KeyDown` 状态并在异常时释放输入。
  4. `DelegateVla`：委托 `VlaController` 在受控 `max_cycles` 内运行 Dexter-1 快速闭环。
  5. 终止条件：`Done` / `Impossible` / 步数或时长预算 / kill switch / `stop()`。
- 指标：`SessionMetrics { frames_captured, frames_changed, stale_frames_dropped,
  perception_calls, policy_calls, actions_executed, vla_delegations, avg_perception_ms,
  avg_policy_ms, elapsed_ms }`。

能力隔离：`ComputerUseSession` 的依赖集合只包含桌面捕获/输入运行时、感知后端、
策略后端与 VLA 推理接口；会话本身不持有工具注册表、shell 或文件系统执行器，
外层的 `desktop_session_task` 只负责启动会话并返回结构化摘要与指标。
