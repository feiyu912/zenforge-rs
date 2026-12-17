# 第 2 章：用本仓库真实代码学 Rust vs Go（零基础对照手册）

不讲抽象语法，逐条拿 `zenforge-rs` 的真实代码和等价 Go 写法对照，看清 Rust 的「啰嗦」背后在保证什么。

## 1. Workspace Crates vs Go Module / Packages

```toml
# 根目录 Cargo.toml
[workspace]
members = ["crates/zf-core", "crates/zf-tools", "crates/zf-runtime", ...]
[workspace.dependencies]
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync"] }
zf-core = { path = "crates/zf-core" }
# crates/zf-tools/Cargo.toml → zf-core = { workspace = true }
```

```go
// Go：一个 go.mod 管所有 package（目录）
module github.com/you/zenforge
require github.com/you/zenforge/zf-zf-core v0.0.0
```

**差异**：Rust 的 crate 是**编译单元 + `pub` 可见性边界**，本仓库拆 `zf-core/zf-tools/zf-runtime` 后反向依赖编译期就报错；Go 的 package 边界只靠约定和 `internal/`。

## 2. `trait` + `Arc<dyn Trait>` vs `interface`

```rust
// crates/zf-tools/src/lib.rs
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn is_read_only(&self) -> bool { false }
    async fn call(&self, args: Value) -> Result<String>;
}
registry.register(Arc::new(ReadFileTool::new(root)?)); // 装箱成 dyn
// crates/zf-model/src/lib.rs:  pub trait ModelClient: Send + Sync { async fn complete(..); }
// crates/zf-web/src/router.rs: providers: Vec<Arc<dyn SearchProvider>>,
```

```go
type Tool interface {
    Name() string
    IsReadOnly() bool
    Call(args json.RawMessage) (string, error)
}
providers := []SearchProvider{searxng} // interface 本身就是引用，无需 Arc
```

**差异**：Rust trait 是**名义类型**，必须显式 `impl Tool for X`；Go interface 是**结构化/隐式**，方法对上就满足。Rust 共享多态要手写 `Arc<dyn Trait>`，`Send + Sync` 强迫你证明能跨线程共享。

## 3. 所有权、共享状态与任务上下文

```rust
// crates/zf-server/src/runtime_config.rs
pub struct RuntimeConfigManager { current: Arc<RwLock<RuntimeConfig>>, path: PathBuf }
pub fn snapshot(&self) -> RuntimeConfig {
    self.current.read().unwrap_or_else(PoisonError::into_inner).clone()
}
// crates/zf-server/src/memory_tools.rs —— 作用域值绑定到当前 task
tokio::task_local! { pub static SCOPED_MEMORY_NAMESPACE: String; }
SCOPED_MEMORY_NAMESPACE.scope(String::from("bot-alpha"), async { /* 钉死在 bot-alpha */ }).await;
```

```go
type RuntimeConfigManager struct { mu sync.RWMutex; current RuntimeConfig }
func (m *RuntimeConfigManager) Snapshot() RuntimeConfig {
    m.mu.RLock(); defer m.mu.RUnlock(); return m.current
}
ctx = context.WithValue(ctx, nsKey{}, "bot-alpha") // 层层显式透传
if ns, ok := ctx.Value(nsKey{}).(string); ok { /* ... */ }
```

**差异**：`task_local!` 隐式绑定 task、跨 `await` 自动继承；`context.Value` 显式手传，更适合超时/取消。

## 4. 错误处理（`Result<T, ZfError>` + `?` vs `(val, err)`）

```rust
// crates/zf-core/src/error.rs
#[derive(Debug, thiserror::Error)]
pub enum ZfError {
    #[error("model error: {0}")] Model(String),
    #[error("io error: {0}")] Io(#[from] std::io::Error),
}
pub type Result<T> = std::result::Result<T, ZfError>;
let resp = model.complete(req).await?; // ? 自动 return Err
```

```go
type ZfError struct { Kind, Msg string; Err error }
func (e *ZfError) Error() string { return e.Kind + ": " + e.Msg }
resp, err := model.Complete(ctx, req)
if err != nil { return nil, &ZfError{Kind: "model", Msg: err.Error(), Err: err} }
```

**差异**：Rust 的 `match err { ZfError::Io(_) => .. }` 穷尽匹配，**漏分支编译失败**；Go 是扁平 `error`，靠 `errors.Is/As` 归类。`?` 还自动用 `From` 转换错误类型。

## 5. 异步并发与通信（`tokio::spawn` + `mpsc` vs goroutine + `chan` + `select`）

```rust
// crates/zf-server/src/ws_mux.rs —— 读写分离，帧通道 + 心跳
let (tx, mut rx) = mpsc::channel::<String>(CHANNEL_CAPACITY);
tokio::spawn(async move {
    let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    loop {
        tokio::select! {
            frame = rx.recv() => { let Some(f) = frame else { break }; sink.send(Message::text(f)).await.ok(); }
            _ = heartbeat.tick() => { sink.send(Message::Ping(Default::default())).await.ok(); }
        }
    }
});
// crates/zf-runtime/src/runner.rs —— 流式 delta 与取消同时监听
let (tx, mut rx) = mpsc::unbounded_channel::<StreamDelta>();
tokio::select! {
    _ = cancel.cancelled() => return self.finish_cancelled(..).await,
    Some(d) = rx.recv() => self.emit(seq, run_id, delta_event(d)).await?,
    res = &mut model_fut => break res,
}
```

```go
frames := make(chan string, 64)
go func() {
    ticker := time.NewTicker(20 * time.Second)
    for {
        select {
        case frame, ok := <-frames:
            if !ok { return }
            _ = sink.WriteMessage(websocket.TextMessage, []byte(frame))
        case <-ticker.C:
            _ = sink.WriteMessage(websocket.PingMessage, nil)
        }
    }
}()
```

**差异**：Rust `select!` 分支公平轮询，且 `tx` move 进任务后**编译期保证无并发写**；Go `chan` 自带锁，但闭包会悄悄捕获所有变量（循环变量捕获是经典坑）。

## 6. 枚举与模式匹配（`enum Event`、`enum MemoryPolicy` vs `struct` + type switch）

```rust
// crates/zf-core/src/event.rs —— 带数据的 tagged union
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    RunStarted { run_id: RunId, prompt: String },
    ModelDelta { content: String },
    ToolCall { call_id: String, name: String, args: Value },
}
// crates/zf-server/src/runtime_config.rs
pub enum MemoryPolicy { #[default] ExplicitOnly, Auto, Off }
match policy { MemoryPolicy::Off => "off", MemoryPolicy::Auto => "auto", _ => "explicit_only" }
```

```go
type Event struct { Type, RunID, Prompt, Content string `json:"type"` }
switch e.Type {
case "run_started": handleStarted(e.RunID, e.Prompt)
case "model_delta":  handleDelta(e.Content)
default:             log.Printf("unknown event: %s", e.Type)
}
```

**差异**：Rust 枚举**封闭**，新增 `Event::ReasoningDelta` 会让所有没补分支的 `match` 立刻编译失败；Go `struct` 开放，`default` 静默吞掉拼写错误和新类型。

## 5 条实战：Rust / Go 初学者常见避坑清单

1. **别跨 `await` 持锁**：`std::sync::RwLock` 的 guard 不是 `Send`，会编译不过；先 `clone` 出快照（本仓库 `snapshot()` 即此套路）或改用 `tokio::sync::RwLock`。Go 的 `RLock` 也要在阻塞点前 `Unlock`，否则死锁。
2. **`Arc<dyn Trait>` 不免费**：堆分配 + 虚调用。热路径用泛型 `fn run<M: ModelClient>`，只在容器边界装箱（`Vec<Arc<dyn SearchProvider>>`）。
3. **`?` 不等于处理错误**：它只是提前 `return`。需要日志/降级就显式 `match` 或 `map_err`；Go 的 `if err != nil` 同样别写成空 `_`。
4. **`tokio::spawn` 不传播 panic/取消**：任务 panic 留在被丢弃的 `JoinHandle` 里，`task_local!` scope 也**不会继承进子 task**；Go goroutine panic 会直接打挂进程。两边都要显式处理任务失败。
5. **穷尽匹配是 Rust 最大的安全网**：新增枚举变体=所有 `match` 立即编译失败。Go 漏 `case` 不报错——把状态集中成 `const` 并在 `default` 打「未知类型」告警日志。

**下一步**：带着这 6 组对照，去 `crates/zf-tools/src/lib.rs`、`crates/zf-server/src/ws_mux.rs`、`crates/zf-runtime/src/runner.rs` 逐行验证。
