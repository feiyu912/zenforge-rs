> 📚 **学习指南总目录**：[docs/LEARNING_GUIDE.md](docs/LEARNING_GUIDE.md) — 四章架构 · 工具 · 记忆 · Benchmark 路线图

# zenforge-rs

Rust 重写版 ZenForge agent runtime（学习工程，Rust 原生重新设计）。

- **基准线与迁移目标**：架构以 [openai/codex](https://github.com/openai/codex)（`codex-rs`，pinned `0a6b8355`）为参照模仿，能力清单来自 Go 版 [zenforge](https://github.com/feiyu912/zenforge)（92k 行生产代码）。
- **三方对比与课程**：全部产物在 [zenforge-learn](../zenforge-learn)（对比文档、6 节学习课讲义、交互式可视化应用）。

## Crate 地图

| crate | 职责 | 状态 |
|---|---|---|
| `zf-core` | 事件（tagged enum，含 RunResumed/RunForked/RunCancelled）/ 消息（tool_calls、tool_call_id、is_error）/ ToolSpec / 错误 / 配置 | ✅ |
| `zf-store` | JSONL 事件日志、SQLite（WAL + busy_timeout + spawn_blocking）事件/检查点/历史 | ✅ |
| `zf-model` | `ModelClient` trait、Fake、OpenAI 兼容、Anthropic（工具协议 wire 完整）、SSE 解析、瞬时错误重试 | ✅ |
| `zf-tools` | Tool trait、注册表、read_file/write_file/list_dir/shell、沙箱化 shell（`with_builtins_sandboxed`）、超时+截断 | ✅ |
| `zf-runtime` | Runner 主循环、检查点双写、resume（崩溃续号）/fork（血缘事件）、**门禁管线**（grant→policy→precheck→approval fail-closed）、broadcast 事件流、CancellationToken 取消 | ✅ |
| `zf-cli` | `zenforge-rs`：run（`--provider fake/openai/anthropic`、`--policy`、`--approve-auto`）/replay/resume/fork/tools/policy-check/workflow/mcp-tools | ✅ |
| `zf-approval` | 审批 broker（oneshot + fail-closed 超时）、grants | ✅ |
| `zf-policy` | deny-by-default 规则引擎、最长前缀、复合命令 fail-closed（等 AST） | ✅ |
| `zf-sandbox` | prechecks（16 规则）/parse_plain/Sandbox trait、macOS seatbelt（实跑验证）、Linux bwrap | ✅ |
| `zf-server` | axum HTTP + SSE（异步 POST / 增量尾随 / keep-alive） | ✅ |
| `zf-mcp` | MCP stdio 客户端（换行 JSON 帧 / initialize / tools list+call） | ✅ |
| `zf-workflow` | JSON workflow DAG 引擎（模板替换 / 失败传播 / Kahn） | ✅ |
| `zf-skills` | SKILL.md frontmatter 解析与 catalog | ✅ |
| `zf-subagent` | 子代理工具过滤 + 并发编排（保序收集） | ✅ |
| `zf-jobs` | 后台任务管理器（watch 等待语义） | ✅ |
| `zf-goals` | 目标 JSONL 事件存储（折叠物化） | ✅ |

## 快速开始

```bash
cargo build
cargo test --workspace           # 280+ 测试
cargo clippy --workspace --all-targets -- -D warnings

# 一次 agent run（脚本化 fake 模型）
mkdir -p /tmp/zf && cd /tmp/zf && echo hi > hello.txt
zenforge-rs run "demo"
zenforge-rs replay <run_id>      # 事件回放
zenforge-rs resume <run_id>      # 检查点续跑（SQLite，崩溃续号）
zenforge-rs fork <run_id>        # 派生新 run（RunForked 血缘）

# 安全门禁演示
zenforge-rs tools
zenforge-rs run "demo" --policy rules.json --approve-auto
zenforge-rs policy-check "git status && rm -rf /" --policy rules.json   # 复合命令必 Deny

# 编排
zenforge-rs workflow steps.json
zenforge-rs mcp-tools -- npx -y @modelcontextprotocol/server-filesystem /tmp

# 服务端（异步 POST + SSE）
cargo run -p zf-server -- --addr 127.0.0.1:8787
curl -s localhost:8787/health
```

## 质量门禁

`cargo fmt --check` · `cargo clippy --workspace --all-targets -- -D warnings` · `cargo test --workspace`，CI 见 `.github/workflows/ci.yml`；基准见 `cargo bench -p zf-runtime`。

## 已知边界

- 命令静态分析为过渡方案：复合命令整体拒绝，AST 级拆解（tree-sitter-bash）见 ADR-0002 的 M6c。
- 服务端 SSE 断线重连从头回放；无 last-event-id 续传。
- 审批模型为三态 + 会话级 grant，未移植 Codex 四组枚举全矩阵。

## 许可

Apache-2.0。Codex 代码仅作架构引用（不拷贝），来源与版本见各对比文档。
