# ZenForge：Dexter-1 与可插拔 Computer Use 架构设计

> 日期：2026-12-17  
> 状态：技术调研与概念设计（待进一步研讨）  
> 适用主线：ZenForge Rust Agent Harness

## 0. 文档定位与核心结论

本文综合讨论 Dexter-1 的网络架构、训练与推理机制、它和传统 Computer Use 的关系，以及面向不同硬件配置的部署方案。

**本文不是基于 ZenForge 当前仓库源码的实现审计，也不是已经确定的最终重构方案。** 下方组件名称、接口、目录、策略与阶段划分均为概念建议。实际引入时，需要检查现有 Computer Use / Browser Use 的接口、模块边界、运行时和权限机制，避免重复建设。

核心结论：

- Computer Use 是 Agent 的能力域；Dexter-1 是该能力域中可插拔的一种 VLA（Vision-Language-Action）执行策略。
- 屏幕捕获、窗口管理、鼠标键盘执行、会话与权限管理应当共享，不应为不同模型建立重复的桌面运行时。
- 本地 VLA 推理不应成为 ZenForge 的基础依赖；用户没有独立显卡时仍应能够使用传统 Computer Use。
- VLA 可以本地运行，也可以在另一台 GPU 计算机或授权的远程服务上运行；网络不可用、延迟过高或模型失败时，回退到传统控制路径。
- ZenForge Rust 主进程应负责调度、控制、权限与生命周期，而不是第一阶段就重新实现模型推理引擎。
- 首先验证真实体验与收益，再决定是否投入原生 Rust 推理后端。

## 1. Dexter-1 是什么

Dexter-1 是 Steelman Labs 于 2026 年 12 月 10 日发布的开放权重计算机操作 VLA 模型。开放模型面向局部、短时间的鼠标操作，由更强的上层 LLM 负责规划复杂任务。

| 属性 | 公开信息 |
| --- | --- |
| 发布模型 | Dexter-1 0.8B |
| 基础架构 | Qwen 3.5 |
| 初始化权重 | Holo-3.1-0.8B |
| 输入 | 文本指令、屏幕帧、光标局部图像、鼠标状态历史 |
| 输出 | 目标坐标、动作类型、任务状态 |
| 推理方式 | 单次前向传播直接输出动作预测 |
| 训练方式 | 行为克隆、对比学习 |
| 训练规模 | 约 15 亿 Token；数百小时人类操作与合成轨迹 |
| 许可证 | Apache-2.0（模型及项目代码） |
| 开放组件 | 权重、推理服务、客户端、MCP、Agent 插件 |

模型演化关系：

```mermaid
flowchart TD
  Q[Qwen 3.5 0.8B] --> H[Holo-3.1-0.8B]
  H --> D[Dexter-1 0.8B]
  D --> A[直接动作预测]
```

Dexter-1 并非用传统 LLM 全量生成文字描述每次鼠标动作，而是利用视觉语言主干的感知与语义能力，经专用动作输出头直接得到控制预测。它可以被视为 Agent 的视觉运动执行器，而不是可以独立替代上层 LLM 的通用智能体。

## 2. 模型神经网络架构

### 2.1 VLM 主干

根据公开的 Dexter-1 `processor/config.json` 与 Qwen 3.5 的模型卡：

| 模块 | 公开配置 |
| --- | --- |
| 语言层数 | 24 |
| 语言隐藏维度 | 1024 |
| FFN 中间维度 | 3584 |
| 线性注意力层 | 18（Gated DeltaNet） |
| 全注意力层 | 6（Gated Attention） |
| Full Attention 间隔 | 每 4 层 |
| 线性注意力 Head | QK 16、V 16；维度 128 |
| 全注意力 Head | Q 8、KV 2；维度 256 |
| 视觉编码器深度 | 12 |
| 视觉隐藏维度 | 768 |
| 视觉 Patch 大小 | 16 × 16 |
| 视觉输出维度 | 1024 |
| 配置精度 | BF16 |

语言主干为 Dense 混合注意力架构，并非 MoE；其基本结构如下：

```text
[
  Gated DeltaNet + FFN
  Gated DeltaNet + FFN
  Gated DeltaNet + FFN
  Gated Attention + FFN
] × 6
```

视觉编码器将多源画面映射到与语言主干对齐的特征空间。Dexter-1 的创新重点不是重新设计注意力网络，而是如何组织实时视觉、历史动作与语言信息，以及将模型输出改造成动作预测。

这里的 0.8B 是官方发布模型名称，不应直接用它推算完整视觉模型、动作头与运行时占用的全部内存。

### 2.2 输入：空间与时间信息

每次执行预测，模型获得：

1. 上层规划器传入的短指令。
2. 最新屏幕帧。
3. 约 200 ms 前的一帧。
4. 光标周围放大的区域（Fovea）。
5. 最近约 2 秒的鼠标历史，共 60 个状态。
6. 4 个学习得到的特殊 Token，用于动作和状态预测的特征读取。

公开动作模型配置还包含：

| 配置 | 值 |
| --- | --- |
| 局部裁剪尺寸 | 224 px |
| 局部渲染尺寸 | 672 px |
| 控制频率 | 30 Hz |
| 历史鼠标状态数量 | 60 |
| 帧间隔 | 200 ms |
| 动作块长度 | 4 |
| Pointer Head 隐藏维度 | 256 |
| 动作维度 | 5 |
| 坐标空间 | 像素 |

Fovea 机制用于在全局画面理解和光标附近的精细定位之间做权衡：模型不必始终处理完整屏幕的最高分辨率，又能够在移动到目标附近时获得更清晰的局部信息。局部放大本身不会创造原图中不存在的信息。

### 2.3 输出：Action Head，而非文本生成

```mermaid
flowchart TB
  I[文字指令] --> T[多模态输入序列]
  F[最新与历史画面] --> T
  C[光标局部图像] --> T
  M[鼠标历史与特殊 Token] --> T
  T --> B[Qwen 3.5 VLM Backbone]
  B --> S[Status Head]
  B --> P[Pointer Head]
  B --> G[Gesture Head]
  S --> E[动作转换与执行控制]
  P --> E
  G --> E
  E --> W[Desktop Runtime]
  W --> F
```

- Status Head：预测进行中、已完成或无法实现。
- Pointer Head：预测目标光标位置。
- Gesture Head：预测移动、按住、单击、双击、右键点击、向上或向下滚动等动作类型。

传统 Computer Use 的动作输出通常需要经由 LLM 文本解码、解析工具调用、执行工具和返回新观察；Dexter-1 通过一次前向传播直接产生动作所需的信息。

概念表达式：

```text
(status, pointer, gesture) = Policy(instruction, frames, fovea, cursor_history)
```

该表达式用于说明模型接口，不代表实际源码中的函数签名。

拖拽由按下、保持、移动、释放等事件组合而成。键盘输入、快捷键等仍应由常规原生工具负责；不要将客户端的键盘执行能力误认为 VLA 模型能够预测键盘动作。

## 3. 闭环控制、动作分块与延迟

公开模型设计每次预测产生一段可以转换为 4 个鼠标状态的动作块，由服务端按约 33 ms 的间隔安排执行。

```text
时间 (ms)    0       33       67      100      133
             |-------- 一次动作块 --------|
模型         Prediction 1                    Prediction 2
鼠标         A1      A2       A3      A4
```

- 理想鼠标状态执行频率约 30 Hz。
- 理想模型预测频率约 7.5 Hz（每 133 ms 一次）。
- 输入画面的 200 ms 历史跨度与实际推理频率不是同一概念。
- 实际周期受屏幕捕获、编解码、网络往返、推理和动作排队影响。

闭环的意义在于：执行过程中看到环境的新变化，再调整后续操作。例如，滑块在移动中可能改变位置，系统可以继续观察并修正目标，而不是假设最初计算的轨迹永远正确。

实际部署应避免已经过期的帧或动作块继续驱动鼠标。需要明确帧编号、动作所属会话、截止时间及取消语义；若模型响应过慢，暂停并重新观察，而不是无上限地排队旧动作。

## 4. 训练机制及公开评测

### 4.1 训练

官方披露采用数百小时真实人类操作及合成轨迹，结合 Behavior Cloning（行为克隆）和 Contrastive Learning（对比学习）。

行为克隆可理解为监督学习：给定目标、观察和之前的操作，学习人类接下来的动作，而不是学习如何描述动作。

下例为概念性数据结构，不是实际训练集格式：

```json
{
  "instruction": "Drag the slider to 80%",
  "screen_frames": ["current", "historical"],
  "mouse_history": [],
  "target_position": [820, 450],
  "target_gesture": "hold",
  "task_status": "running"
}
```

可将训练目标概念性地拆成位置、手势、状态以及对比学习损失。实际损失实现与权重、采集细节等未在本文核验，不应据此声称能够完全重现原训练流程。

### 4.2 官方组合系统成绩

| Benchmark | 系统 | 成功率 | 平均时间 |
| --- | --- | ---: | ---: |
| HardBench | GPT-6.2 Sol + Dexter-1 + Steelman harness | 92.1% | 120 s |
| HardBench | Claude Fable 5.2 + Claude Code | 92.0% | 378 s |
| HardBench | GPT-6.2 Sol + Codex | 87.0% | 267 s |
| ComponentBench | GPT-6.2 Sol + Dexter-1 + Steelman harness | 98.9% | 9.1 s |
| ComponentBench | 人类基线 | 100% | 4.8 s |

来源：Steelman Labs 官方模型卡及其引用的榜单。这不是一组严格控制全部变量的消融实验，不能把完整系统的提升全部归功于 Dexter-1；也不等同于模型独立完成复杂任务的成功率。

### 4.3 局限

- 需要明确、具体的单步操作指令；较长任务仍需要规划器。
- 完成状态判断并不总是可靠。
- 不直接执行文本输入及键盘快捷键。
- 实时性能受设备、画面处理与网络影响。
- 对复杂界面、不同语言、缩放比例、窗口布局、拖动及动态交互的泛化能力仍值得单独测试。
- 官方将开放的 0.8B 版本定位为预览性质，而非已经成熟的生产控制系统。

## 5. 与原有 Computer Use 的关系

两者不具有根本的架构冲突，但如果各自拥有独立的屏幕与输入控制系统，就容易发生功能重复、鼠标竞争以及权限绕过。

| 维度 | 传统 Computer Use | VLA Computer Use |
| --- | --- | --- |
| 动作决策 | 上层 LLM 通过工具调用 | 专用 VLA 根据短指令预测 |
| 感知 | 截图、可访问性树等按需信息 | 近期画面与动作状态 |
| 操作 | 主要为离散动作 | 连续闭环控制 |
| 长期规划 | 上层 LLM 能力决定 | 仍需要上层规划器 |
| 硬件依赖 | 可只用远程 LLM，无本地 GPU | 本地或远程 VLA 推理计算资源 |
| 最适合 | 一般点击、键盘、复杂任务的离散步骤 | 拖动、滑块、动态 UI 等细粒度动作 |
| 底层输入输出 | 共享 Desktop Runtime | 共享 Desktop Runtime |

**不是以 VLA 取代 Computer Use，而是将传统 LLM 控制与 VLA 控制并列为同一能力的不同后端。**

此外，Browser Use 与 Computer Use 仍需区分：浏览器 DOM、CDP、自动化 API 优先负责可结构化操作；Canvas、不可访问控件或桌面应用可以回退到视觉控制。多个后端可为一个任务协同工作，但应避免同时抢夺同一桌面或窗口的输入控制权。

## 6. ZenForge 推荐概念架构

```mermaid
flowchart TD
  A[ZenForge Agent Harness: 规划与任务管理] --> R[Action Router]
  R --> T[API / Shell / MCP]
  R --> B[Browser Use: DOM / CDP]
  R --> C[Computer Use Controller]
  C --> L[传统 LLM 执行策略]
  C --> V[VLA 执行策略]
  V --> VL[Local Inference Provider]
  V --> VR[Remote Inference Provider]
  C --> D[Desktop Runtime: 采集 / 输入 / 权限 / 会话]
  L --> D
  VL --> D
  VR --> D
  D --> O[Windows / macOS / Linux]
```

### 6.1 三层职责

**Computer Use Core / Desktop Runtime（基础能力）**

- 屏幕及窗口画面捕获。
- 鼠标、键盘和可访问性接口。
- 坐标映射、DPI、窗口焦点及多显示器。
- 会话锁、权限、审批、超时、人工接管和安全关闭。
- 统一操作记录、事件及结果验证接口。

**Computer Use Controller / Backend（执行策略，可插拔）**

- LLM discrete-action backend。
- VLA backend（Dexter-1 是一种实现）。
- 可访问性控制等其他可选策略。
- 策略路由、能力检测、任务预算、回退与错误分类。

**Inference Provider（独立部署，可选增强）**

- Local：独立进程中的 PyTorch/CUDA、MLX 或未来的 Rust 推理。
- Remote：局域网、私有服务器或用户授权的托管推理服务。
- 统一推理接口、连接管理、版本兼容和运行时健康检测。

不同推理部署方式不应强行要求不同的 VLA 控制器。Local 与 Remote 可以共用模型协议与策略，只替换通信连接和推理提供方的配置。

### 6.2 建议目录（示意）

```text
computer_use/
├── core/                    # 共用类型与能力契约
├── controller/              # 策略路由、任务生命周期
├── capture/                 # 屏幕与窗口
├── input/                   # 鼠标、键盘、坐标
├── session/                 # 独占、取消、接管
├── policy/                  # 权限、确认与风险控制
├── adapters/                # Windows/macOS/Linux
└── backends/
    ├── llm/                 # 截图 + 工具调用
    └── vla/
        ├── protocol/        # 帧与动作预测接口
        ├── dexter/          # Dexter 模型适配器
        └── providers/       # 本地/远程服务发现与连接
```

目录并非既定的 Cargo workspace 划分，应先检查现有实现并复用对应模块。

### 6.3 Rust 抽象接口（概念设计）

不要强制把传统 LLM 的一次离散动作与 VLA 连续流式操作压缩成完全相同的同步函数。可以统一任务及会话契约，同时允许 VLA 在实现内部保持异步观察和控制循环：

```rust
// 接口草案；类型、错误与事件流需结合现有仓库确定。
trait DesktopRuntime {
    async fn observe(&self, session: SessionId) -> Result<Observation>;
    async fn execute(
        &self,
        session: SessionId,
        action: DesktopAction,
    ) -> Result<ActionReceipt>;
}

trait ComputerUseBackend {
    fn capabilities(&self) -> BackendCapabilities;

    async fn run(
        &self,
        task: ComputerTask,
        session: SessionContext,
        cancel: CancellationToken,
    ) -> Result<TaskOutcome>;
}

trait VlaInferenceProvider {
    async fn predict(
        &self,
        observation: VlaObservation,
    ) -> Result<ActionPrediction>;
}
```

实现要点：执行权限仍由统一 Desktop Runtime 授予，模型不能绕过控制器直接操纵系统；一个会话应持有明确的控制租约。上述片段为 API 讨论稿，不是可直接编译的 crate；实际 trait object、Send/Sync、异步运行时和错误类型须按现有代码选择。

## 7. 低性能设备的部署与回退

### 7.1 四种运行模式

| 模式 | 工作方式 | 本机硬件 | 条件与限制 |
| --- | --- | --- | --- |
| Traditional | 截图 + LLM 决策 + 原生工具 | 较低 | 上层模型须可用；操作通常较离散 |
| Local VLA | 本机采集并在本机推理 | 取决于模型和后端 | 需要足够内存/显存及低延迟 |
| Remote VLA | 本机采集执行，远端计算 | 较低 | 网络、隐私、服务可用性 |
| Hybrid / Auto | 按任务与设备能力选择 | 不固定 | 需要统一路由与降级机制 |

最重要的是：**操作的设备和模型推理的设备可以分离。**

```mermaid
flowchart LR
  subgraph Client[普通笔记本或 Mac]
    A[屏幕采集] --> C[ZenForge Rust Client]
    C --> E[鼠标键盘执行]
  end
  C -->|画面、鼠标历史与指令| S[GPU 推理服务]
  S -->|动作预测| C
```

Dexter-1 官方设计已经提供客户端与推理服务通信、直接 SDK 接入，以及 Windows、macOS、Linux 客户端路径。可先使用其现成后端验证效果。

### 7.2 用户现有设备的部署建议

- Windows 台式机：RTX 5070 Ti 16 GB，64 GB RAM，可作为本地 VLA 测试及私有推理节点。公开的 `model.safetensors` 文件约 4.43 GB，但实际显存还包括视觉特征、激活、运行时缓存、算子工作区等，不能把文件大小直接等同于 VRAM。该机器尚未实测。
- Apple 芯片 Mac（32 GB）：可以先作为桌面操作客户端；也可测官方 MLX 路径。官方提示其本地 MLX 路径往返延迟超过 700 ms，部分操作质量会下降。
- 普通无独显设备：默认使用传统模式；仅在明确配置且授权远程推理时使用 Remote VLA。
- WSL：可作为计算环境；Windows 桌面捕获和输入控制应由有实际桌面访问权限的原生 Windows 端承担。

远程方案不是无条件优于本地。如果用户授权将屏幕送往私有节点，需要加密传输、认证、数据最小化处理和明确的传输范围；不应默认自动将桌面截图发送到公网服务。

### 7.3 量化与性能优化

| 方案 | 对内存的帮助 | 对实时性的作用 |
| --- | --- | --- |
| INT8 / INT4 量化 | 通常降低权重内存 | 取决于内核和硬件，需实测 |
| CPU 推理 | 可不依赖独显 | 可能不满足连续控制时限 |
| GPU 算子优化 | 不一定降低内存 | 有望降低推理时间 |
| 图像预处理优化 | 可减少部分中间开销 | 可降低传输与视觉计算开销，但须保证定位精度 |
| 私有远程 GPU | 本地无需承担模型内存 | 取决于 RTT、带宽与服务负载 |
| 回退传统模式 | 无 VLA 推理开销 | 功能仍可用，但不承诺等同于实时 VLA 体验 |

VLA 的价值是低延迟闭环控制，而不仅仅是模型能加载。即使 4-bit 模型能在普通 CPU 上加载，如果响应周期达到数秒，交互优势可能消失。

## 8. 打包、能力检测与运行时选择

### 8.1 可选择安装

建议默认将 VLA 服务作为独立组件，不要将 CUDA、MLX 或模型权重绑定进 ZenForge 主程序。

Cargo Features 可作为编译期隔离的辅助手段：

```toml
# 示例：具体 feature 需依实际依赖重新划分。
[features]
default = ["computer-use"]
computer-use = []
vla-client = ["computer-use"]
vla-local = ["vla-client"]
vla-remote = ["vla-client"]
```

如果本地 VLA 是独立服务，那么是否启用 CUDA/MLX 应由该服务决定，而不是主进程携带全部推理依赖。对于纯 CLI/服务器 build，甚至可进一步选择不编译桌面操作能力。

### 8.2 Capability Detection

启动及使用前按需检查：

- 桌面会话可用性、OS 适配器、屏幕及输入权限。
- 已安装模型、推理运行时、显存容量和当前资源竞争。
- 本地/远程推理服务健康状态和模型协议版本。
- 实测的端到端 p50/p95 延迟、动作块新鲜度及丢帧情况。
- 用户配置、允许的截图传输范围及任务风险。

不要仅凭 GPU 型号和显存大小就断言 VLA 可以实时运行；应使用预热后的实际观察-动作延迟确定能力。

### 8.3 选择与降级规则

```mermaid
flowchart TD
  A[收到 Computer Use 操作请求] --> X{可通过结构化 API 或 DOM 执行?}
  X -->|是| Y[优先结构化操作]
  X -->|否| B{是否适合 VLA 且用户允许?}
  B -->|否| L[传统 Computer Use]
  B -->|是| C{本地 VLA 可用且延迟合格?}
  C -->|是| V[Local VLA]
  C -->|否| D{已授权的远程 VLA 可用且延迟合格?}
  D -->|是| R[Remote VLA]
  D -->|否| L
  V --> E{执行成功且状态已验证?}
  R --> E
  E -->|是| F[返回结果]
  E -->|否| G[停止旧动作并释放按键]
  G --> H[重新观察并交给规划器]
  H --> L
```

优先级只是建议，并非固定：用户可以强制 Traditional / Local / Remote，也可以将本地优先配置改为按实际性能择优。若传统后端、桌面权限或上层模型均不可用，应返回真实的 capability unavailable，而不是声称能够自动完成任务。

## 9. 并发、安全、可靠性设计

不同后端最大的冲突不是算法，而是同时控制相同资源。

| 机制 | 要求 |
| --- | --- |
| 独占控制权 | 同一桌面会话只允许一个输入控制者；浏览器路径也要纳入资源协调 |
| 取消 | 上层 Agent 可立即取消；丢弃未消费动作块 |
| 用户接管 | 用户主动输入时停止自动动作，释放鼠标按钮和键盘状态 |
| 中断清理 | 断连、超时、错误及退出时释放按住状态，避免拖拽悬挂 |
| 动作新鲜度 | 帧与动作带会话 ID、序号、时间戳及截止时间 |
| 权限控制 | 所有后端共用同一审批策略，VLA 不得绕过权限 |
| 失败回退 | 先停止旧后端并重新观察，再由新后端继续；不要盲目重复有副作用的动作 |
| 结果验证 | 上层规划器结合截图、DOM、可访问性树等独立证据核验目标 |
| 隔离与数据 | 限定可见窗口、截图流向、模型服务身份、记录策略和留存期限 |

涉及付款、发送消息、删除文件、执行不可逆操作等高影响任务时，应在统一策略层实施必要的用户确认，不能将 VLA 的状态预测当作授权或独立完成证明。

多 Agent / Team / Swarm 模式下，各 Agent 可并行进行推理与规划，但不能默认并行争用同一桌面的鼠标键盘。需要通过独立虚拟桌面、窗口会话或独占租约实现隔离。

## 10. Rust 重写范围与实施顺序

| 组件 | 推荐处理 |
| --- | --- |
| Client 与通信 | Rust 适配原有协议，保留兼容测试 |
| 屏幕、鼠标与键盘 | 复用或逐步建设原生 Rust OS adapter |
| 任务、权限、会话与调度 | 融入 ZenForge Rust 核心 |
| 预处理 / 后处理 | 在行为等价测试通过后逐步 Rust 化 |
| 第一阶段模型推理 | 使用官方 PyTorch/CUDA 或 MLX 服务 |
| 后续本地推理 | 根据真实 profiling 判断 Candle、CUDA 或其他后端是否值得投入 |

建议实施路线：

1. **验证阶段**：在现有 5070 Ti 上启动官方推理服务，使用受控测试窗口验证点击、滚动、滑块、拖动、失败恢复；记录显存、延迟与成功率。
2. **最小接入**：作为可选 MCP 或独立服务接入 ZenForge，确认是否真正提升体验；不直接重构核心。
3. **统一契约**：检查现有 Computer Use / Browser Use 后端，抽出共享会话、Desktop Runtime 和动作路由。
4. **原生化**：在保留官方模型服务的情况下，逐步以 Rust 替换客户端与 OS 控制组件，保证协议和行为等价。
5. **分布式部署与回退**：增加授权的远程推理、性能探测、失效检测、可取消动作流、人工接管。
6. **推理优化**：只在性能测试证明有价值时再建设/移植原生推理后端；优先关注端到端延迟，而非单纯追求语言统一。

### 验收指标建议

- 基础模式在没有 GPU、模型文件或 VLA 服务时仍能工作。
- 同一任务可以在不同后端之间切换，并且不会因失效导致鼠标持续占用。
- 不同硬件下记录冷启动、预热后 p50/p95 延迟、峰值内存/显存与网络 RTT。
- 按点击、单/双击、拖拽、滑块、滚动、动态界面分类统计成功率与取消成功率。
- 将 VLA 与现有传统路径进行同一环境、同一任务、同一验证方式的对照测试。
- 对断网、帧乱序、焦点改变、用户接管、权限撤销、模型误判完成等情况进行故障注入。
- 可在用户未授权远程画面传输时关闭 Remote VLA，且日志不得无意保存敏感屏幕内容。

最终目标不是让 Dexter-1 永远成为硬编码的专用功能，而是形成可复用的 VLA 动作模型接口，让未来其他 4B/7B 或更高效模型在具备适配条件时可以替换。

## 11. 进一步讨论的设计原则

**基础能力标准化，增强能力插件化，计算资源可分离部署，执行过程统一治理。**

本原则也可考虑扩展到 ZenForge 其他模块：

| 能力域 | 基本能力 | 可选增强 |
| --- | --- | --- |
| Computer Use | 屏幕与键鼠控制 | 本地/远程 VLA |
| Browser Use | 结构化浏览器操作 | 视觉动态控制 |
| Memory | 本地存储与基本查询 | Embedding、Reranker |
| Agent 编排 | 单 Agent 生命周期 | Team、Sub-agents、Swarm |
| Model Runtime | 可接入模型服务 | 本地 GPU 推理 |

原则上，硬件性能决定能力上限，不应无故决定主程序能否启动。富计算资源设备可启用增强模块，普通设备可以用较轻量的传统路径，或在明确授权后将计算分离至更强的设备。

## 12. 参考资料

以下为本次讨论核对的公开资料；模型和部署支持可能随版本更新。

1. [Steelman Labs — Introducing Dexter-1 0.8B](https://steelmanlabs.com/blog/dexter-1-08b)：发布背景、模型环路、训练信息、局限、评测。
2. [Dexter-1 GitHub](https://github.com/Steelman-Labs/dexter)：服务端、Client、MCP、跨平台支持、直接 Harness 接入与会话行为。
3. [Dexter-1 Hugging Face 模型卡](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B)：模型来源、部署说明、评测表、动作预测频率。
4. [Dexter-1 动作模型配置](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B/blob/main/pretrained_model/config.json)：动作块、控制频率、Fovea、历史长度等。
5. [Dexter-1 主干模型配置](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B/blob/main/processor/config.json)：语言及视觉结构参数。
6. [Dexter-1 权重目录](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B/tree/main/pretrained_model)：权重文件大小。
7. [Holo-3.1-0.8B](https://huggingface.co/Hcompany/Holo-3.1-0.8B)：Dexter-1 初始化模型。
8. [Qwen3.5-0.8B](https://huggingface.co/Qwen/Qwen3.5-0.8B)：基础架构及混合注意力结构。
9. [Dexter-1 推理设置](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B/blob/main/model_settings.json)：执行与状态阈值配置。

---

**待确认**：当前 ZenForge 仓库的 Computer Use 结构、是否已实现跨平台适配和共享 Session、实时控制性能需求、第三方服务依赖与远程截图权限、实际模型延迟。上述内容需要在读取当前源码和测试前继续研讨，不代表代码已经完成或兼容性已经验证。
