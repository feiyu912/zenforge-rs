# 外围 Crate 集成清单（Round 2/3 完成记录）

> 状态时点：2026-12-14（Round 3 集成完成后）。
> 判定口径：「已接线」= 主程序（`zf-cli` / `zf-server` / `zf-runtime`）实际调用且有回归测试。

| Crate / 能力 | 状态 | 主程序入口 | 回归证据 |
|---|---|---|---|
| `zf-skills` 注入 | ✅ 已接线 | CLI `run/resume/fork --skills <dir>`；Server `--skills <dir>` → `Runner::with_system_prompt`（`crates/zf-skills/src/prompt.rs`） | CLI e2e 断言 model_request 含技能名；zf-skills 15 测试 |
| `zf-goals` | ✅ 已接线 | Server `POST /goals`、`GET /goals`、`GET /goals/{id}`，默认 `JsonlGoalStore`（`<data-dir>/goals.jsonl`） | server 21 测试（创建→列表→单项、空 objective 400、无 store 404）；真机冒烟通过 |
| `zf-jobs` | ✅ 已接线 | Server 后台 run 由 `JobManager` 托管（202 返回 `job_id`），`GET /jobs`、`GET /jobs/{id}` | server 测试（提交后可见并 completed、无 manager 404） |
| `zf-subagent` | ✅ 已接线 | 内建工具 `task`（`crates/zf-subagent/src/task_tool.rs`），CLI/Server `--subagents`；task 调用走 Gates 审批管线 | 父子 run 端到端 + 审批 resolution 断言（zf-subagent 11 测试） |
| `zf-model` 流式 | ✅ 已接线 | `ModelClient::complete_streamed` + `Event::ModelDelta`；`Runner::with_streaming(true)`；CLI `--streaming`、Server `--streaming` | OpenAI/Anthropic 离线 SSE TCP mock；runner 事件顺序断言；CLI e2e 断言 model_delta 位置 |
| `zf-mcp` 工具桥 | ✅ 已接线 | `<server>.<tool>` 注册进 ToolRegistry（`crates/zf-mcp/src/bridge.rs`）；CLI `--mcp cmd...`；Server `--mcp cmd...` | ChannelTransport 假服务端注册/调用 6 测试；zf-mcp 25 测试 |

## 边角修补（Round 3）

| 项 | 实现 | 证据 |
|---|---|---|
| RAII 注销守卫 | `RunRegistration`（`crates/zf-runtime/src/runner.rs`）`Drop` 移除 token；panic 展开也清理 | `is_running` 在完成/失败/取消/panic 后均为 false |
| 202 预注册竞态 | `Runner::pre_register`（get-or-insert 复用）→ server 在返回 202 前登记并移守卫入 spawn | server 测试 `cancel_immediately_after_202_is_not_lost` |

## 后续可选项（非阻塞）

- MCP 工具桥的服务端多实例生命周期管理（进程回收策略）
- `GET /jobs` 的过滤/分页与持久化（当前内存态）
- 流式响应的 usage/限流事件
