# 第 4 章：接下来的高价值提升点与 Benchmark 路线图

前 3 章完成了从 0 到 1 的 Rust 原生重写：架构、工具与执行、记忆与协作。本章回答一个问题——**接下来做什么，收益最高、且能被数据证明**。

我们把候选升级按 ROI 分为 P0 / P1 / P2 三档，每一档都给出「可落地的工程方案」而不是愿望清单。

---

## P0：最立竿见影的工程升级

这一档的共同特征是：**改动局部、没有外部依赖、用户第一天就能感知到收益**。

### 1. OS 级沙箱加固

当前工具执行层依赖应用层路径校验（canonicalize + 前缀匹配），这在恶意 prompt 或模型幻觉下不是真正的安全边界。升级方向是把沙箱下沉到内核。

- **macOS — Seatbelt（`sandbox_init` / `sandbox-exec` 等价）**
  - 用 `SBPL` 策略声明允许的 `file-write*` 白名单：仅 workspace root、临时目录、构建产物缓存目录可写。
  - 读权限保持宽松（系统库、工具链需要），写权限严格收敛；网络通过 `network-outbound` 按需放行。
  - 违规写入立即 `SIGSYS`/`EPERM`，而不是事后审计。
- **Linux — Landlock + seccomp**
  - Landlock v3+ 提供 unprivileged 的文件系统访问控制：给子进程绑定「只读系统路径 + 可写 workspace」的规则集，且规则不可撤销——一旦 `restrict_self` 生效，子进程无法再扩权。
  - seccomp-bpf 过滤危险 syscall（如 `ptrace`、`mount`、原始 socket），与 Landlock 组合形成最小权限。
- **落地形态**
  - 抽象一个 `SandboxPolicy { writable_roots, network_allowlist, fs_read_all, deny_syscalls }`，两个平台的实现都消费同一份策略。
  - 对 `shell` / `apply_patch` 工具默认开启；提供 `--sandbox strict|permissive|off` 三档，便于排查。

为什么先做：**安全是可信度的前提**。一个会顺手 `rm -rf ~` 或外发密钥的 agent，其他能力再强也没人敢长期用。

### 2. 语义 + BM25 混合记忆召回

现有的记忆检索以关键词/向量单一通道为主，召回不稳定：纯关键词漏同义表达，纯向量漏精确标识符。

- **两路召回**
  - 稀疏通路：`Tantivy`（Rust 原生 Lucene 等价）建立 BM25 索引，擅长精确命中文件名、函数名、报错码。
  - 稠密通路：本地 embedding 模型（如 300M–1B 参数的小模型，通过 candle / ONNX Runtime 本地推理，不依赖外网）生成向量，存进 `sqlite-vec` 或内置 HNSW。
- **融合与重排**
  - 两路各自取 Top-K，用 Reciprocal Rank Fusion（RRF）融合，避免为两路分数做归一化。
  - 可选：对融合后 Top-N 做一次 cross-encoder 重排（本地小模型），进一步压 P95。
- **索引策略**
  - 增量写入：记忆条目落库时异步更新 BM25 + 向量，不阻塞对话主链路。
  - 过滤：先用 metadata（项目、时间范围、类型）做结构性裁剪，再进召回，显著减少候选集。

### 3. 文件修改 Checkpoint 一键回滚

Agent 多步编辑出错时，用户需要的是「退回到第 N 步之前」，而不是手动 `git checkout`。

- **Checkpoint 模型**
  - 每次 `apply_patch` / 写文件工具执行前，快照受影响文件的 `(path, before_hash, snapshot_blob)`，追加到会话级 checkpoint log。
  - 快照用内容寻址存储（按内容 sha256 去重），相同内容不重复落盘。
- **回滚语义**
  - step-level：回退单次工具调用。
  - turn-level：回退一整轮用户消息引发的所有编辑。
  - 回滚时先校验当前文件 hash 与 checkpoint 的 `after_hash`，不一致则提示冲突并走三方合并，而不是静默覆盖。
- **UI 交互**：在消息流每条编辑气泡上提供 `Undo` 按钮，快捷键 `Cmd/Ctrl+Z` 映射到最近一次未撤销的 checkpoint。

---

## P1：用 Benchmark 证明领先

P0 是补短板，P1 是**把优势变成可复现的数字**。没有可复现 benchmark，优化就是自说自话。设计原则：固定机器、固定 commit、重复 N≥5 次取中位数与 P95、原始数据落盘可回归。

### 被测对象

| 对象 | 说明 |
|---|---|
| `zenforge-rs` | 本项目（Rust 原生） |
| Go 原版 `zenforge` | 功能基线（92k 行） |
| `Codex CLI` | 架构参照，生态标杆 |

### 指标矩阵

| 指标 | 单位 | 测法思路 |
|---|---|---|
| 冷启动 | ms | `hyperfine --warmup 1 --runs 30 '<bin> --version'` 或空会话启动到就绪 |
| 常驻内存 | MB | 稳定态 `ps -o rss=` / `smem`，排除峰值，取会话 60s 后均值 |
| WS 首字延迟 | ms | 本地 mock LLM 服务打点：从发送 prompt 到首个 token 帧到达 |
| 30-query 联网检索成功率 | % | 固定 30 条 query 集，判定 Top-3 是否命中标注答案 |
| 30-query 检索 P95 延迟 | ms | 同上，统计端到端 P95 |
| 代码修改任务通过率 | % | SWE-bench-lite 子集或自建 20 任务集，跑 `cargo test` 判定 |
| 工具调用任务通过率 | % | 固定 tool-use trace，校验调用序列与参数正确性 |

### 测量命令与骨架

```bash
# 1) 冷启动：hyperfine 负责自动预热与统计
hyperfine --warmup 1 --runs 30 --export-json cold_start.json \
  './target/release/zenforge-rs --version'

# 2) 常驻 RSS：会话稳定后采样 30 次取中位
for i in $(seq 30); do ps -o rss= -p "$PID"; sleep 0.2; done | sort -n | awk '{a[NR]=$1} END{print a[int(NR/2)]/1024 " MB"}'

# 3) 首字延迟：mock LLM 记录 t_req 与 t_first_token
cargo run --release -- benchmark first-token --mock-llm --runs 50

# 4) 检索/任务集：统一 runner 输出 JSON，便于跨对象对比
./bench/run.sh --target zenforge-rs --suite retrieval      --out out/rs-retrieval.json
./bench/run.sh --target zenforge-rs --suite code-edit      --out out/rs-edit.json
./bench/run.sh --target codex-cli   --suite retrieval      --out out/codex-retrieval.json
```

- 所有 runner 输出**同一 schema 的 JSON**（`{target, suite, metric, samples[], p50, p95, success_rate}`），由脚本渲染成对比表与折线图。
- 把结果提交到 `bench/results/<sha>/`，让每次回归 Diff 都能被 review。
- 对外汇报只声明「可复现」的结论：附 commit、机器规格、原始样本，绝不挑最好的一次。

---

## P2：产品化与跨平台

P1 证明「快且对」，P2 解决「好用、到处能用」。

### 1. Playwright 自动化桌面 UI 回归测试

- Tauri/桌面壳暴露稳定 `data-testid` 与可注入的测试 IPC；Playwright 通过 CDP 连接真实窗口。
- 关键路径用例：新建会话 → 发送消息 → 流式渲染 → 工具调用卡片展开 → 撤销 checkpoint → 重开恢复历史。
- CI 中断言：消息条数、流式结束态、撤销后文件内容回退、WebSocket 断线重连提示。
- 截图对比按区域 mask 掉时间戳/随机 ID，阈值化 diff。

### 2. Windows / Linux 跨平台桌面封装

- 抽象 `Sandbox` trait 的三平台实现（macOS Seatbelt / Linux Landlock / Windows AppContainer 或 Job Object）。
- 路径与换行统一走 `camino`/规范化工具；进程管理改用 `portable-pty` 跨平台 API。
- 打包：`cargo-dist` 或 `tauri-bundler` 产出 `.dmg` / `.msi` / `.AppImage`，CI matrix 覆盖三平台构建与冒烟启动。

### 3. iOS TestFlight 远程协同

- 移动端作为**远程终端**连接到运行在开发机/服务器上的 agent runtime：复用 WS 协议，移动端只渲染事件流。
- 鉴权：设备配对码 + 短期 token；会话状态由服务端持有，iOS 断线重连即恢复。
- 分发：TestFlight 内测通道收集远程协同反馈，指标纳入 P1 的首字延迟与重连成功率统计。

---

## 小结

| 阶段 | 目标 | 关键交付 |
|---|---|---|
| P0 | 可信 + 可感知 | 内核级沙箱、混合召回、Checkpoint 撤销 |
| P1 | 用数据说话 | 统一 Benchmark runner 与可复现指标矩阵 |
| P2 | 规模与平台 | UI 回归、三平台封装、iOS 远程协同 |

下一步从 P0-1 沙箱策略抽象开始：它决定了后续所有工具执行的安全边界，也是唯一无法事后补救的一环。
