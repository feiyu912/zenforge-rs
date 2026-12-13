# ZenForge-RS 学习指南 · 总目录

Rust 原生重写 ZenForge agent runtime 的四章学习路线。每章独立可读，建议按序推进。

## 章节导航

| 章节 | 标题 | 核心看点 |
|---|---|---|
| [第 1 章](./guide/01-architecture-roadmap.md) | 架构与重写路线图 | 为什么 Rust 重写；以 `codex-rs` 为参照的模块拆分、迁移分期与里程碑 |
| [第 2 章](./guide/02-tools-and-execution.md) | 工具系统与执行模型 | 工具注册与 schema、`apply_patch`、shell 执行、异步调度与取消 |
| [第 3 章](./guide/03-memory-and-collaboration.md) | 记忆与多人协作 | 记忆存储与检索、上下文装配、会话状态与协作同步 |
| [第 4 章](./guide/04-optimization-benchmark.md) | 高价值提升点与 Benchmark 路线图 | P0 沙箱/混合召回/Checkpoint、P1 可复现 Benchmark、P2 跨平台与移动协同 |

## 阅读建议

- **动手派**：先读第 1 章建立全局图，再直接跳第 2 章对着源码看工具实现。
- **架构评估**：重点看第 1 章的模块边界与第 4 章的 P0 安全边界。
- **性能/汇报**：第 4 章 P1 的指标矩阵与测量命令可直接复用于对外 Benchmark。

## 相关文档

- [ADR 目录](./adr)
- [集成待办](./integration-backlog.md)
- [项目 README](../README.md)
