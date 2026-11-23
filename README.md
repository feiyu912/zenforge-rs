# zenforge-rs

Rust 重写版 ZenForge agent runtime（学习工程，Rust 原生重新设计）。

- **基准线与迁移目标**：架构以 [openai/codex](https://github.com/openai/codex)（`codex-rs`，pinned `0a6b8355`）为参照模仿，能力清单来自 Go 版 [zenforge](https://github.com/feiyu912/zenforge)（92k 行生产代码）。
- **三方对比与课程**：全部产物在 [zenforge-learn](../zenforge-learn)（对比文档、学习课讲义、交互式可视化应用）。

## Crate 地图

| crate | 职责 | 状态 |
|---|---|---|
| `zf-core` | 事件（tagged enum）/ 消息（含 tool_calls、tool_call_id）/ 错误 / 配置 / ID | ✅ |
| `zf-store` | JSONL 事件日志、SQLite（WAL）事件+检查点+历史、内存检查点 | ✅ |
| `zf-model` | `ModelClient` trait、Fake、OpenAI 兼容、Anthropic、SSE 解析、重试 | ✅ |
| `zf-tools` | Tool trait、注册表（with_builtins）、read_file/write_file/list_dir/shell | ✅ |
| `zf-runtime` | Runner 主循环、检查点双写、resume/fork | ✅（审批/策略管线集成中） |
| `zf-cli` | `zenforge-rs` 二进制：run/replay/resume/fork | ✅ |
| `zf-approval` | 审批 broker（oneshot + fail-closed 超时）、grants | ✅ |
| `zf-policy` | deny-by-default 规则引擎、最长前缀、复合命令 fail-closed | ✅ |
| `zf-sandbox` | 判定层（prechecks / parse_plain / Sandbox trait）| 🚧 M6a |
| `zf-server` | axum HTTP + SSE 事件流 | ✅ MVP |
| `zf-mcp` | MCP stdio 客户端（握手 / tools list / call） | ✅ |
| `zf-workflow` | JSON workflow DAG 引擎（模板替换 / 失败传播） | ✅ |
| `zf-skills` | SKILL.md 发现与渲染 | ✅ |
| `zf-subagent` | 子代理过滤与并发编排 | ✅ |
| `zf-jobs` | 后台任务管理器 | ✅ |
| `zf-goals` | 目标 JSONL 事件存储 | ✅ |

## 快速开始

```bash
cargo build
cargo test --workspace

# 一次完整的 agent run（脚本化 fake 模型：读 hello.txt 后收尾）
mkdir -p /tmp/zf && cd /tmp/zf && echo hi > hello.txt
/path/to/zenforge-rs/target/debug/zenforge-rs run "demo"
zenforge-rs replay <run_id>
zenforge-rs resume <run_id>    # SQLite 检查点续跑
zenforge-rs fork <run_id>      # 从检查点派生新 run

# HTTP/SSE 服务
cargo run -p zf-server -- --addr 127.0.0.1:8787
curl -s localhost:8787/health
```

## 质量门禁

`cargo fmt --check` · `cargo clippy --workspace --all-targets -- -D warnings` · `cargo test --workspace`（当前 200+ 测试），CI 见 `.github/workflows/ci.yml`。

## 许可

Apache-2.0。Codex 代码仅作架构引用（不拷贝），来源与版本见各对比文档。
