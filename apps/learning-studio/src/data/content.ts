// 学习工作台静态内容数据（中文精简版）

export interface ArchNode {
  id: string;
  name: string;
  layer: 'UI' | 'Server' | 'Runtime' | 'Core';
  summary: string;
  files: string[];
  keyTypes: string[];
  deps: string[];
}

export const ARCH_NODES: ArchNode[] = [
  {
    id: 'desktop-ui',
    name: '桌面端界面',
    layer: 'UI',
    summary: '桌面端 React 界面层，负责渲染聊天、文件树和会话状态。',
    files: ['apps/desktop/src/renderer/ChatView.tsx', 'apps/desktop/src/renderer/App.tsx'],
    keyTypes: ['ChatView', 'useChatStream'],
    deps: ['zf-web', 'macos-shell'],
  },
  {
    id: 'macos-shell',
    name: 'macOS 壳层',
    layer: 'UI',
    summary: '原生壳层，承载 WebView、窗口管理与本地 IPC。',
    files: ['apps/desktop/src/main.ts', 'apps/desktop/src/preload.ts'],
    keyTypes: ['BrowserWindow', 'IpcBridge'],
    deps: ['zf-web'],
  },
  {
    id: 'zf-server',
    name: 'zf-server 服务端',
    layer: 'Server',
    summary: 'Axum HTTP/WebSocket 服务端，接收请求并驱动运行时。',
    files: ['crates/zf-server/src/main.rs', 'crates/zf-server/src/routes.rs'],
    keyTypes: ['Router', 'AppState'],
    deps: ['zf-runtime', 'zf-web'],
  },
  {
    id: 'zf-runtime',
    name: 'zf-runtime 运行时',
    layer: 'Runtime',
    summary: '执行循环：调度工具调用、流式拼接与状态落盘。',
    files: ['crates/zf-runtime/src/runner.rs', 'crates/zf-runtime/src/ws_mux.rs'],
    keyTypes: ['Runner', 'WsMux'],
    deps: ['zf-core', 'zf-model', 'zf-tools'],
  },
  {
    id: 'zf-core',
    name: 'zf-core 核心',
    layer: 'Core',
    summary: '共享类型、错误与会话数据结构。',
    files: ['crates/zf-core/src/lib.rs', 'crates/zf-core/src/types.rs'],
    keyTypes: ['Session', 'Message', 'Error'],
    deps: [],
  },
  {
    id: 'zf-model',
    name: 'zf-model 模型层',
    layer: 'Core',
    summary: '对接 LLM 提供方，解析 SSE 流并产出 delta 事件。',
    files: ['crates/zf-model/src/deepseek.rs', 'crates/zf-model/src/stream.rs'],
    keyTypes: ['DeepSeekClient', 'ModelDelta'],
    deps: ['zf-core'],
  },
  {
    id: 'zf-tools',
    name: 'zf-tools 工具集',
    layer: 'Core',
    summary: '内置工具定义与执行器（读写文件、Shell 等）。',
    files: ['crates/zf-tools/src/registry.rs', 'crates/zf-tools/src/bash.rs'],
    keyTypes: ['Tool', 'ToolRegistry'],
    deps: ['zf-core'],
  },
  {
    id: 'zf-memory',
    name: 'zf-memory 记忆',
    layer: 'Core',
    summary: '会话历史与长期记忆的存取与检索。',
    files: ['crates/zf-memory/src/store.rs', 'crates/zf-memory/src/recall.rs'],
    keyTypes: ['MemoryStore', 'Recall'],
    deps: ['zf-core'],
  },
  {
    id: 'zf-web',
    name: 'zf-web 前端包',
    layer: 'UI',
    summary: '共享 React 组件与 WebSocket 客户端。',
    files: ['apps/web/src/client.ts', 'apps/web/src/components/MessageList.tsx'],
    keyTypes: ['WsClient', 'MessageList'],
    deps: [],
  },
  {
    id: 'zf-subagent',
    name: 'zf-subagent 子代理',
    layer: 'Runtime',
    summary: '派生子代理任务并聚合结果回主流程。',
    files: ['crates/zf-runtime/src/subagent.rs'],
    keyTypes: ['Subagent', 'SubagentResult'],
    deps: ['zf-runtime'],
  },
];

export interface MessageFlowStep {
  step: number;
  nodeId: string;
  title: string;
  file: string;
  detail: string;
}

export const MESSAGE_FLOW_STEPS: MessageFlowStep[] = [
  {
    step: 1,
    nodeId: 'desktop-ui',
    title: '用户输入 "hello"',
    file: 'apps/desktop/src/renderer/ChatView.tsx',
    detail: 'ChatView 捕获输入并调用发送函数，构造消息载荷。',
  },
  {
    step: 2,
    nodeId: 'zf-server',
    title: 'POST /runs',
    file: 'crates/zf-server/src/routes.rs',
    detail: '客户端向服务端发起 POST /runs，携带消息与会话 ID。',
  },
  {
    step: 3,
    nodeId: 'zf-runtime',
    title: 'Runner 启动',
    file: 'crates/zf-runtime/src/runner.rs',
    detail: 'Runner 创建执行任务，准备调用模型。',
  },
  {
    step: 4,
    nodeId: 'zf-model',
    title: '调用 DeepSeek SSE',
    file: 'crates/zf-model/src/deepseek.rs',
    detail: '向 DeepSeek 发起流式请求，逐块接收 SSE。',
  },
  {
    step: 5,
    nodeId: 'zf-model',
    title: '产出 reasoning_delta / model_delta',
    file: 'crates/zf-model/src/stream.rs',
    detail: '解析流式块，生成推理与文本增量事件。',
  },
  {
    step: 6,
    nodeId: 'zf-runtime',
    title: 'ws_mux.rs 多路复用',
    file: 'crates/zf-runtime/src/ws_mux.rs',
    detail: 'WsMux 将增量事件复用并转发到 WebSocket 连接。',
  },
  {
    step: 7,
    nodeId: 'desktop-ui',
    title: 'ChatView 渲染',
    file: 'apps/desktop/src/renderer/ChatView.tsx',
    detail: 'ChatView 订阅 WebSocket，将增量拼接并渲染。',
  },
  {
    step: 8,
    nodeId: 'zf-server',
    title: 'sessions.rs 持久化',
    file: 'crates/zf-server/src/sessions.rs',
    detail: '会话结束时 sessions.rs 落盘保存历史消息。',
  },
];

export interface RustGoTopic {
  id: string;
  title: string;
  rustCode: string;
  goCode: string;
  why: string;
}

export const RUST_GO_TOPICS: RustGoTopic[] = [
  {
    id: 'workspace',
    title: 'Workspace vs Module',
    rustCode: '// Cargo workspace\n[workspace]\nmembers = ["crates/zf-core", "crates/zf-server"]',
    goCode: '// go.mod + package\nmodule github.com/zenforge/zf\ngo 1.22',
    why: 'Rust 用 workspace 管理多 crate，Go 用 module 与 package 组织。',
  },
  {
    id: 'trait',
    title: 'Trait vs Interface',
    rustCode: 'trait Tool {\n  fn run(&self) -> Result<(), Error>;\n}',
    goCode: 'type Tool interface {\n  Run() error\n}',
    why: 'Rust trait 可带默认实现与泛型约束，Go interface 隐式实现。',
  },
  {
    id: 'sync',
    title: 'Arc<RwLock> / task_local! vs Mutex / Context',
    rustCode: 'let state = Arc::new(RwLock::new(AppState::new()));',
    goCode: 'var mu sync.Mutex\ntype State struct { mu sync.Mutex }',
    why: 'Rust 用 Arc+RwLock 共享状态、task_local 传递任务上下文，Go 用 Mutex/Context。',
  },
  {
    id: 'error',
    title: 'Result/? vs err',
    rustCode: 'fn read() -> Result<String, Error> {\n  let s = fs::read_to_string(p)?;\n  Ok(s)\n}',
    goCode: 'func read() (string, error) {\n  b, err := os.ReadFile(p)\n  if err != nil { return "", err }\n  return string(b), nil\n}',
    why: 'Rust ? 自动传播错误，Go 显式判断 err。',
  },
  {
    id: 'async',
    title: 'tokio::spawn / mpsc vs Goroutine / chan',
    rustCode: 'tokio::spawn(async move {\n  tx.send(msg).await.unwrap();\n});',
    goCode: 'go func() {\n  ch <- msg\n}()',
    why: 'Rust 用 tokio + mpsc 做异步并发，Go 用 goroutine + chan。',
  },
  {
    id: 'enum',
    title: 'enum match vs struct / switch',
    rustCode: 'match delta {\n  Delta::Text(s) => render(s),\n  Delta::Reasoning(s) => think(s),\n}',
    goCode: 'switch d.Kind {\ncase "text": render(d.Text)\ncase "reasoning": think(d.Text)\n}',
    why: 'Rust enum 是代数数据类型可穷尽匹配，Go 用 struct + 类型字段 + switch。',
  },
];

export interface Pitfall {
  title: string;
  tip: string;
}

export const PITFALLS: Pitfall[] = [
  { title: '借用冲突', tip: '同时持有可变与不可变借用会编译失败，缩小作用域或 clone。' },
  { title: 'async move 所有权', tip: 'spawn 前用 move 转移所有权，必要时用 Arc 共享。' },
  { title: '? 与错误类型', tip: '确保函数返回 Result，否则 ? 无法使用。' },
  { title: '锁跨 await', tip: '不要持有 std 锁跨越 .await，改用 tokio::sync。' },
  { title: 'Go 隐式接口', tip: 'Go 接口是隐式满足的，方法签名必须完全一致。' },
];

export interface ComparisonRow {
  dim: string;
  status: 'lead' | 'parity' | 'gap';
  zenforge: string;
  goOrig: string;
  codex: string;
  dsh: string;
  score: number;
}

export const COMPARISON_ROWS: ComparisonRow[] = [
  { dim: '界面体验', status: 'lead', zenforge: '原生桌面端', goOrig: 'CLI', codex: 'CLI+TUI', dsh: 'Web', score: 9 },
  { dim: '性能', status: 'lead', zenforge: 'Rust 零开销', goOrig: 'GC 开销', codex: 'Rust', dsh: 'JS', score: 9 },
  { dim: '工具生态', status: 'parity', zenforge: '内置工具集', goOrig: '丰富', codex: '沙箱', dsh: '插件', score: 7 },
  { dim: '流式响应', status: 'lead', zenforge: 'SSE+WS 复用', goOrig: '基础', codex: '流式', dsh: '流式', score: 8 },
  { dim: '会话持久化', status: 'parity', zenforge: '落盘存储', goOrig: '有', codex: '有', dsh: '有', score: 7 },
  { dim: '子代理', status: 'parity', zenforge: '支持', goOrig: '无', codex: '支持', dsh: '支持', score: 6 },
  { dim: '记忆系统', status: 'gap', zenforge: '基础', goOrig: '无', codex: '上下文', dsh: '记忆', score: 5 },
  { dim: '多模型', status: 'gap', zenforge: 'DeepSeek', goOrig: '多模型', codex: '多模型', dsh: '多模型', score: 5 },
  { dim: '安全沙箱', status: 'gap', zenforge: '弱', goOrig: '中', codex: '强', dsh: '中', score: 4 },
  { dim: '跨平台', status: 'parity', zenforge: 'macOS 优先', goOrig: '全平台', codex: '全平台', dsh: '浏览器', score: 6 },
  { dim: '扩展性', status: 'gap', zenforge: '待完善', goOrig: '中', codex: '高', dsh: '高', score: 5 },
  { dim: '文档教程', status: 'lead', zenforge: '学习工作台', goOrig: '少', codex: '中', dsh: '中', score: 8 },
];

export interface RoadmapItem {
  priority: 'P0' | 'P1' | 'P2';
  title: string;
  desc: string;
  metric: string;
}

export const ROADMAP_ITEMS: RoadmapItem[] = [
  { priority: 'P0', title: '强化沙箱', desc: '为工具执行增加权限与隔离。', metric: '越权调用归零' },
  { priority: 'P0', title: '多模型支持', desc: '抽象 Provider 适配多家模型。', metric: '支持 ≥3 家' },
  { priority: 'P1', title: '记忆检索', desc: '实现长期记忆召回与相关度排序。', metric: '召回命中率 >80%' },
  { priority: 'P1', title: '插件扩展', desc: '开放第三方工具注册机制。', metric: '可注册插件' },
  { priority: 'P2', title: '跨平台打包', desc: '支持 Windows/Linux 桌面端。', metric: '双平台可运行' },
  { priority: 'P2', title: '性能基准', desc: '建立启动与响应基准测试。', metric: '冷启动 <1s' },
];

export interface StudyDay {
  day: number;
  title: string;
  goal: string;
  files: string[];
  focus: string;
  skip: string;
}

export const STUDY_DAYS: StudyDay[] = [
  {
    day: 1,
    title: '全局架构',
    goal: '理解分层与节点依赖。',
    files: ['crates/zf-core/src/lib.rs', 'crates/zf-server/src/main.rs'],
    focus: '节点拓扑与数据流',
    skip: '细节实现',
  },
  {
    day: 2,
    title: '服务端路由',
    goal: '读懂 POST /runs 入口。',
    files: ['crates/zf-server/src/routes.rs', 'crates/zf-server/src/sessions.rs'],
    focus: '请求处理与会话落盘',
    skip: '前端渲染',
  },
  {
    day: 3,
    title: '运行时循环',
    goal: '理解 Runner 与 WsMux。',
    files: ['crates/zf-runtime/src/runner.rs', 'crates/zf-runtime/src/ws_mux.rs'],
    focus: '调度与多路复用',
    skip: '模型协议细节',
  },
  {
    day: 4,
    title: '模型流式',
    goal: '掌握 SSE 解析与 delta。',
    files: ['crates/zf-model/src/deepseek.rs', 'crates/zf-model/src/stream.rs'],
    focus: 'delta 事件生成',
    skip: 'UI 订阅',
  },
  {
    day: 5,
    title: '工具与记忆',
    goal: '了解工具调用与记忆存取。',
    files: ['crates/zf-tools/src/registry.rs', 'crates/zf-memory/src/store.rs'],
    focus: '工具注册与存储',
    skip: '召回排序',
  },
  {
    day: 6,
    title: '前端通信',
    goal: '理清 WebSocket 订阅与渲染。',
    files: ['apps/desktop/src/renderer/ChatView.tsx', 'apps/web/src/client.ts'],
    focus: '增量拼接与渲染',
    skip: '样式细节',
  },
  {
    day: 7,
    title: '对比与规划',
    goal: '对照 Go/Codex/DSH 并规划改进。',
    files: ['crates/zf-runtime/src/runner.rs', 'crates/zf-server/src/routes.rs'],
    focus: '差距与路线图',
    skip: '全部实现',
  },
];
