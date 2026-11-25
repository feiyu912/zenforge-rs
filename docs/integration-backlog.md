# 外围 Crate 集成清单（Round 2 P1-R2-5 遗留项）

> 状态时点：2026-12-14（Round 2 修复完成后）。
> 判定口径：「已接线」= 主程序（`zf-cli` / `zf-server` / `zf-runtime`）实际调用且有回归测试；「库就绪」= crate 自身测试完备，但主程序尚未消费。

| Crate / 能力 | 状态 | 现有入口 | 下一阶段集成动作 |
|---|---|---|---|
| `zf-skills` | 库就绪 | `SkillCatalog::load` / `render`（12 测试） | 在 system prompt 组装处注入 catalog 渲染文本；CLI `--skills <dir>`；测试：prompt 事件含技能段 |
| `zf-goals` | 库就绪 | `GoalStore` JSONL 事件折叠（7 测试） | 挂到服务器：`POST/GET /goals`；Runner 完成后按 goal 关联 run；测试：创建→更新→列表往返 |
| `zf-jobs` | 库就绪 | `JobManager submit/status/wait`（8 测试） | 服务端后台 run 改由 JobManager 托管（替换手写 spawn+状态表）；`GET /jobs`；测试：并发任务状态迁移 |
| `zf-subagent` | 库就绪 | `SubagentOrchestrator`（5 测试，真并发） | 暴露为内建工具 `task`（模型可调用子代理）；allowed_tools 过滤接入 Gates 管线；测试：端到端父 run 触发子 run |
| `zf-model::SseParser` | 解析器就绪 | 增量 SSE 解析（跨块测试） | 接入 OpenAI/Anthropic 流式响应：新增 `ModelClient::complete_streamed`；Runner `ModelDelta` 事件；测试：mock 流服务器 |
| `zf-mcp` 工具桥 | 客户端就绪 | `McpClient list_tools/call_tool` | 把 MCP 工具注册进 `ToolRegistry`（名字前缀 `<server>.<tool>`）；服务端配置 `--mcp <cmd>`；测试：假 MCP server 的工具被模型调用 |

## 顺序建议

1. **SseParser → 流式**（协议层最后一块，影响面最大）
2. **MCP 工具桥**（扩展工具面，接口已稳定）
3. **subagent 工具**（依赖 Gates 与工具桥）
4. **skills 注入**（纯 prompt 组装）
5. **jobs 托管 + goals 端点**（服务端治理面）

每项完成时按既有节奏：回归测试 → `cargo test/clippy` 全绿 → 对比文档与学习课同步。
