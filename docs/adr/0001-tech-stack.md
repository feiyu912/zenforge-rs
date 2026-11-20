# ADR-0001: zenforge-rs 技术选型

- 日期：2026-12-11
- 状态：Accepted（M1 基线；每个候选在对应里程碑用 Context7 核对当前 API 后可修订）
- 上下文：把 Go 版 zenforge（92k 行生产代码）以 Rust 原生方式重写，架构以 Codex CLI 为基准（reference/codex @ 0a6b8355）。本 ADR 只锁 M1 垂直切片所需的最小选型。

## 决策与理由

| 关注点 | 选型 | 为什么 | Go / Codex 对照 |
|---|---|---|---|
| 异步运行时 | tokio（rt-multi-thread） | 事实标准；任务模型直接对应 goroutine | Go runtime 调度 goroutine；codex-rs 同样用 tokio |
| 通道 | tokio::sync::{mpsc, broadcast, watch} | 有界 mpsc 自带背压；broadcast 做事件订阅；watch 做状态/取消 | Go channel 无类型化背压语义；Rust 按用途分型 |
| 异步 trait 对象 | async-trait 0.1 | 原生 async fn in trait 对 dyn 不兼容；需要 Box<dyn ModelClient> 注入 | Go 接口天然动态派发；Rust 需宏补齐 |
| 错误 | thiserror 枚举（库）+ anyhow（CLI 边） | 错误即类型；调用方可枚举处理；边界处聚合上下文 | Go errors.Is/As + fmt.Errorf %w |
| ID | uuid v7（时间有序） | 生成即有序，目录/日志排序友好 | Go 侧 uuid v4；codex 用 UUID，rollout 文件按时间组织 |
| 时间 | chrono DateTime<Utc>（RFC3339 序列化） | 事件 ts 可读、可排序 | Go time.RFC3339 |
| 事件序列化 | serde internally-tagged enum（tag="type", flatten 进 EventRecord） | 单一事件枚举 + 行式 JSONL；schema 演进靠新增 variant | Go 侧事件为结构体 + type 字段手写编解码 |
| 存储 | M1：JSONL（每 run 一文件）；M2：SQLite（rusqlite bundled 候选） | 行式追加、崩溃可回放；SQLite 提供查询与事务 | Go 用 modernc.org/sqlite（纯 Go）；codex rollout 也是 JSONL 行式 |
| CLI | clap 4 derive | 子命令 + 帮助生成，编译期声明 | Go flag/cobra 风格 |
| 工具 schema | params 用 serde_json::Value 起手；M4 引入 schemars 自动派生 | M1 只需一个工具；过早引入派生器会锁定形状 | Go 侧用反射 + jsonschema 推断 |

## 与 Codex 的对齐点（M1 范围）

- 会话/轮次/事件均以「行式记录」持久化（对照 codex rollout 的基本形态；具体 item 结构 M2 定稿）。
- 主循环按「边界写事件 + 写检查点」双写（codex 偏 rollout 单写；zenforge 的检查点语义是迁移侧增量，M2 融合评估）。
- 模型/工具均为 trait 边界注入，便于测试替身（fake model 先行）。

## 后果

- 正向：所有依赖均为生态主流 crate；dyn trait 注入留足测试与替换空间。
- 负向/待验证：async-trait 的 boxed future 有分配开销（M3 评估泛型零分配路径）；chrono 后续可能被 jiff 类库替代（保持 ts 序列化为 RFC3339 即可平滑替换）。
