# ADR-0002: Shell 安全与 sandbox（M6 选型与实施计划）

- 日期：2026-12-14
- 状态：Proposed（M6a 可立即开工；M6b 平台后端按 §4.2 顺序；bash AST 校验单列 M6c，不在本里程碑交付）
- 范围：`crates/zf-tools`（shell 工具）、`crates/zf-policy`（判定）、`crates/zf-sandbox`（后端）
- 参考实现：codex `0a6b8355`（`/Users/kaicheng/coding/zenmind-develop/reference/codex`）；Go zenforge `6e1f9e8` 工作区（多个安全文件有未提交修改，行号快照见 §8）

## 摘要

| 决策 | 内容 | 一句话依据 |
|---|---|---|
| D1 M6a | 不解析 bash AST：移植 Go 的 prechecks，加 `shell_words` 单命令判定，复用 `zf-policy` 的 `command_prefix` 三态规则 | 无内核特性、跨平台、fail closed；Go 的可见收益主要来自这两层（`prechecks.go:24-41`、`policy/shell.go:96-136`） |
| D2 AST（M6c） | 主选 `tree-sitter-bash`，备选 `brush-parser`；排除 `yash-syntax`（GPL-3.0-or-later）与 `conch-parser`（2019 停更） | Codex 已用 tree-sitter-bash 做保守命令提取（`shell-command/src/bash.rs:29-95`）；brush 是 MIT 纯 Rust 类型化 AST |
| D3 macOS | `/usr/bin/sandbox-exec` + 内嵌 SBPL，`-p <profile> -DKEY=VALUE ... -- <cmd>` 的 argv 重写 | Codex 的精确做法（`sandboxing/src/seatbelt.rs:59-61`、`:1017-1026`）；本机 2026-12-14 实测可用 |
| D4 Linux | 首发 `bwrap`（能表达 `.git` 只读与 net namespace），`landlock` 作为无 userns 环境的后续回退；`seccomp` 暂不引入 | Codex 首选 bwrap（`linux_run_main.rs:201-221`、`bwrap.rs:319-420`）；Landlock 无法做可写根内的只读 carve-out（Go `linuxsandbox/policy.go:54-66` 直接报错） |
| D5 接口 | `Sandbox::prepare(CommandSpec) -> Result<PreparedCommand, SandboxError>`，argv 纯重写；无沙箱是显式 `Backend::None`，失败不静默降级 | Codex `SandboxBackend::prepare(&mut exec, ...)` 只改 argv（`manager.rs:323-330`、`seatbelt.rs:24-64`） |

## 上下文与现状

- 我们的 shell 工具当前只做 `sh -c`、超时（默认 10 s、上限 120 s）与 64 KiB 截断，文件头明说"not sandboxed"：`crates/zf-tools/src/shell.rs:1-10`、命令构造在 `:100-121`。
- `zf-sandbox` 仍是空壳：`crates/zf-sandbox/src/lib.rs:1`。
- `zf-policy` 正在并行实现（M5）：`Decision { Allow, Prompt, Deny }`、`RuleMatch::CommandPrefix`、`shell_words` 分词、无法分词即拒绝的 fail-closed 语义，见工作区 `crates/zf-policy/src/lib.rs:3-46`、`src/rule.rs:10-46`、`src/error.rs:40-45`；`engine.rs` 在 2026-12-14 快照中尚未出现。
- `zf-approval` 仍是 stub：`crates/zf-approval/src/lib.rs:1`。因此 M6a 的 `Prompt` 结果只能以错误形式返回（fail closed），等 M5 的审批通道落地后再变成可交互审批。
- Go 版已有一套完整实现可供对照：`mvdan.cc/sh/v3 v3.13.1`（`go.mod:14`）的完整 bash AST（`safety/bashast/`）、AST + legacy 双层校验器（`safety/bashsec/`）、以及 sandbox 抽象与六个后端（`sandbox/`）。

## 1. Q1：Rust 侧 bash 静态分析有哪些选择

### 1.1 事实数据（抓取时间 2026-12-14）

来源：`curl -s https://crates.io/api/v1/crates/<name>`（版本、发布时间、license、下载量）；`gh api repos/<owner>/<repo>`（last commit、archived）；`tree-sitter-bash` 的 `src/node-types.json` 取自 tag `v0.25.1`。

| crate | 最新版 | 发布时间 | license | 仓库最近提交 | 累计下载 | 备注 |
|---|---|---|---|---|---|---|
| `tree-sitter-bash` | 0.25.1 | 2025-12-02 | MIT | 2025-12-02 | 31,013,717 | 构建依赖 `cc`（需 C 工具链），见其 v0.25.1 `Cargo.toml`；Codex 固定 `0.25`（`reference/codex/codex-rs/Cargo.toml:579`） |
| `tree-sitter`（runtime） | 0.27.3 | 2026-12-14 | MIT | 未查询 | 68,690,489 | Codex 固定 `0.25.10`（`reference/codex/codex-rs/Cargo.toml:578`），我们需锁版本 |
| `brush-parser` | 0.5.0 | 2026-11-26 | MIT | 2026-12-11 | 1,199,196 | 纯 Rust（`peg`），MSRV 1.88；0.x，升级需读 migrations（`brush-parser/src/lib.rs:8-13`） |
| `yash-syntax` | 0.25.0 | 2026-09-06 | **GPL-3.0-or-later** | 2026-12-13（push） | 67,413 | 与 Apache-2.0 发布不兼容；见 `yash-syntax/Cargo.toml:11` |
| `conch-parser` | 0.1.1 | 2019-05-15 | （未核实） | 无发布近七年 | 27,638 | 事实停更，排除 |
| `shell-words` | 1.1.1 | 2025-12-10 | MIT/Apache-2.0 | - | 201,626,797 | 只做词法拆分，不做语法；`zf-policy` 已依赖 |
| `shlex` | 2.0.1 | 2026-05-17 | MIT OR Apache-2.0 | - | 1,278,982,604 | 同上；Codex 用 1.x/2.x API 做 tokenize/join（`parse_command.rs:6-13`） |

"mvdan 风格 sh 解析的 Rust 等价物"：不存在直接的 Rust 移植。按语义最接近的是 `brush-parser`（bash 语义、类型化 AST、MIT）；按"POSIX 语法 + 精确 AST"接近的是 `yash-syntax`（但许可证不可用）。这一点是基于上述 crates.io 检索与 Codex 依赖清单的结论，不是出处引用。

### 1.2 能拿到什么 AST 粒度

`tree-sitter-bash` v0.25.1 共 62 个 named node type（`node-types.json`），关键节点齐全：

| 构造 | tree-sitter-bash | brush-parser | yash-syntax |
|---|---|---|---|
| 命令 / argv | `command`、`command_name`、`word`、`string`、`raw_string`、`concatenation` | `SimpleCommand`（前缀/后缀项）`ast.rs:1163` | `SimpleCommand` `syntax.rs:595` |
| 管道 | `pipeline`、`list` | `Pipeline` `ast.rs:307` | `Pipeline` `syntax.rs:725` |
| 重定向 / heredoc | `file_redirect`、`heredoc_redirect`、`herestring_redirect`、`heredoc_body` | `IoRedirect`（File/HereDocument/HereString）`ast.rs:1539`；`RedirectList` `ast.rs:1508` | `Redir`/`HereDoc`/`RedirBody` `syntax.rs:483-552` |
| 变量展开 | `expansion`、`simple_expansion`、`concatenation`（只是语法节点，不求值） | `WordPiece`/`Parameter`（`brush-parser/src/word.rs:41-212`）、`Array`（`ast.rs:1461`） | `WordUnit`/`Param`/`BracedParam` `syntax.rs:268-439` |
| 子 shell | `subshell` | `SubshellCommand` `ast.rs:532` | `CompoundCommand::Subshell` `syntax.rs:669` |
| 命令替换 / 进程替换 | `command_substitution`、`process_substitution` | `ProcessSubstitutionKind` `ast.rs:1313` | 有 backquote 单元（`syntax.rs:281`），进程替换非 POSIX（未验证是否覆盖） |
| 控制流 / 函数 | `if_statement`、`for_statement`、`c_style_for_statement`、`while_statement`、`case_statement`、`function_definition` | `IfClauseCommand`/`ForClauseCommand`/`CaseClauseCommand`/`FunctionBody` `ast.rs:562-1060` | `FullCompoundCommand`/`FunctionDefinition`/`CaseItem` `syntax.rs:651-714` |
| 源码位置 | 全部节点有 byte range | `SourceSpan`（`brush-parser/src/lib.rs:35` 导出） | `SourceLocation`（trait） |

注意：三者都**不做求值**。Go 能判断"这条命令实际会执行什么"，一半功劳在自定义 walker 的变量作用域与占位符（`safety/bashast/walker.go:21-66`、`types.go:48-51`），不在 mvdan 本身。Rust 侧无论选谁，都要自己写同样的保守 walker。

### 1.3 评估与结论

- `tree-sitter-bash`：容错 concrete syntax tree，节点种类覆盖完整，能与 Codex 的"只允许 word-only 命令"白名单逐条对应地移植（`shell-command/src/bash.rs:29-95`：`ALLOWED_KINDS` 在 `:36-50`，标点白名单在 `:52`，其余一律返回 `None`）。缺点：需要 `cc` 编译 C 语法；运行时与 grammar 的版本必须锁（Codex 锁 0.25.10/0.25）。它给的是 CST，语义（哪一段是 argv、哪一段是重定向目标）要自己走节点，可参考 Codex `parse_plain_command_from_node`（`bash.rs:159-...`）。
- `brush-parser`：纯 Rust、类型化 AST、带 span，API 是 `Parser::parse_program() -> ast::Program`（`brush-parser/src/parser/mod.rs:81-144`）。它的 AST 已经把 `SimpleCommand`/重定向/词片段分开，写校验器比 CST 省力；风险是 0.x 的 API 变动（0.4 → 0.5 有专门迁移文档）和 PEG 解析在恶意深嵌套输入上的开销（未验证）。
- `yash-syntax`：AST 质量最高（POSIX 完整语法、参数展开模型精细），但 **GPL-3.0-or-later 与我们的 Apache-2.0 分发冲突**，直接排除；这是一条许可证结论，不是技术结论。另外它的 `CompoundCommand` 里留了 `TODO [[ ]]`（`syntax.rs:688`），说明 bash 扩展本就不在其目标内。
- `conch-parser`：2019 年后无版本，排除。
- 结论：M6a 不需要解析器；M6c 先按 Codex 的路线用 `tree-sitter-bash` 做保守白名单，等需要"逐 argv 判定"时再评估是否换成 `brush-parser` 的类型化 AST。两者都保留在依赖白名单外，等 M6c 的 spike 结果再定。

Codex 侧对"任意 shell 字符串解析"本身也保持悲观：`shell-command/src/parse_command.rs:44-53` 直接写明这段解析"复杂、不适合手工修改"，默认降级为 `Unknown`。这支持我们先做保守判定、不追求完整语义的路线。

## 2. Q2：macOS seatbelt 后端怎么接

### 2.1 Codex 的实际做法

- 后端只负责"准备 argv"：`SandboxBackend::prepare(&mut exec, cwd, policy_cwd)`（`sandboxing/src/manager.rs:323-330`），seatbelt 的实现在 `sandboxing/src/seatbelt.rs:24-64`；它把 `exec.command` 整体替换为 `sandbox-exec` + 生成参数（`seatbelt.rs:59-61`）。
- 可执行文件路径写死为 `/usr/bin/sandbox-exec`，注释说明这是为了防 PATH 注入（`seatbelt.rs:101-105`）。
- profile 不是运行时读文件，而是编译期 `include_str!` 进二进制：base、network、preferences、read-only platform defaults（`seatbelt.rs:66-73`），并按用途分三种形态 `Process / ProcessWithInheritedTerminal / FileSystemHelper`（`seatbelt.rs:80-86`）。
- 参数拼装：`["-p", full_policy]`，随后每个路径参数是 `-D<KEY>=<path>`，然后 `--`，最后是内层命令（`seatbelt.rs:1009-1026`）。路径永远经 `(param "...")` 引用，不把路径原文插进策略文本。
- base profile 的结构：`(deny default)`（`seatbelt_base_policy.sbpl:8`），允许 `process-exec`/`process-fork`/`signal (target same-sandbox)`（`:11-13`），`/dev/null` 写（`:18-21`），一长串 `sysctl-read` 白名单（`:24-77`），pty 相关（`:107-117`）。
- 网络是独立文件，只有开启时才追加：`seatbelt_network_policy.sbpl:1-31`（AF_SYSTEM、mach-lookup 白名单、`net.routetable` sysctl）；TLS 需要的 `com.apple.TrustEvaluationAgent` 只作为一行常量单独拼（`seatbelt.rs:68-70`）。
- 写权限的边界处理：可写根经 `(subpath (param ...))` 放行，再对"祖先目录"追加 `deny file-write-unlink`，防止 rename 把受保护子树搬出 carve-out（`seatbelt.rs:815-851`、`:974-991`）；另外对 fcntl 80/110 和 `TIOCSTI` 做显式 deny（`:993-1006`）。
- 只读平台默认路径（`/usr/lib`、`/System/Library/Frameworks` 等）是单独文件，按需 include（`seatbelt_read_only_platform_defaults.sbpl:4-41`）。

Go 版是同一套思路的独立实现，可作对照：`sandbox/seatbelt/policy.go:20-21`（默认保护 `.git`/`.zenforge`）、`:55-70`（`Argument()` 先输出 `-D` 再输出 `-p`）、`:71` 起 `BuildPolicy`、`:159-170`（对受保护路径 `deny file-write*`）；`:247-253` 的注释解释为什么 base policy 要逐字保留——"Seatbelt 策略由内核编译器编译，改写措辞就是另一条规则"。执行点在 `sandbox/seatbelt/seatbelt.go:380`。

### 2.2 我们怎么接

1. 在 `zf-sandbox` 内维护 `sbpl/base.sbpl`（从 Codex 的 base + read-only platform defaults 裁剪，保留 Apache-2.0 归属说明）与 `sbpl/network.sbpl`，用 `include_str!` 编译进二进制；不引入运行时模板文件。
2. 生成器只接受结构化 policy（writable_roots / readable_roots / read_only_paths / protected_names / allow_network），把每个路径变成 `-D` 参数；参数用 `BTreeMap` 保证 argv 顺序确定，便于 golden 测试。
3. 默认姿态与 Codex 对齐：`(deny default)` + 进程/sysctl/dev 白名单 + 全盘只读（编码 agent 需要读系统头文件与工具链）或最小平台默认；写只给 workspace 根与临时目录；`.git`、`.zenforge` 在可写根内显式 deny。
4. 网络默认不加；`allow_network = true` 时才追加 network sbpl。
5. 失败要显式：`sandbox-exec` 不存在或 profile 被内核拒绝时返回 `SandboxError::Unavailable/Policy`，由上层决定拒绝执行，不静默降级。

本机验证（2026-12-14，macOS 26.7.3 / Darwin 25.6.0）：`/usr/bin/sandbox-exec` 存在（`-rwxr-xr-x root wheel`），用最小 profile 跑 `/bin/echo ok` 输出 `ok`、退出码 0。`sandbox-exec` 长期被社区视为 deprecated，但 Apple 官方文档的当前状态与未来移除时间点**未验证**；本文只验证了本机可用性。这是后端长期风险，不是当前阻塞。

### 2.3 `Sandbox` trait 建议（argv 重写形态）

```rust
// crates/zf-sandbox/src/lib.rs（M6b 草案）
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// None = 继承父进程环境；Some = 用这份完整环境替换。
    pub env: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedCommand {
    /// [0] 即 argv[0]；seatbelt/bwrap 时是隔离器，None 时是原程序。
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Option<BTreeMap<String, String>>,
    pub backend: Backend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend { None, Seatbelt, Bwrap, Landlock }

pub trait Sandbox: Send + Sync {
    fn backend(&self) -> Backend;
    fn prepare(&self, command: CommandSpec) -> Result<PreparedCommand, SandboxError>;
}
```

argv 重写思路：`prepare` 只做三件事——确定最终 argv[0]、在原始 argv 前插入隔离器参数、原样保留 cwd/env。不做字符串拼接式"命令行"，不经过 shell。seatbelt 实现示意：

```rust
const MACOS_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

impl Sandbox for SeatbeltSandbox {
    fn backend(&self) -> Backend { Backend::Seatbelt }

    fn prepare(&self, cmd: CommandSpec) -> Result<PreparedCommand, SandboxError> {
        // built.text 只含 (param "X") 引用，路径全部在 params 里。
        let built = build_sbpl(&self.policy)?;
        let mut args = Vec::with_capacity(2 + built.params.len() + cmd.args.len() + 1);
        args.push("-p".to_string());
        args.push(built.text);
        for (key, value) in &built.params {
            args.push(format!("-D{key}={value}"));
        }
        args.push("--".to_string());
        args.extend(cmd.args);
        Ok(PreparedCommand {
            program: MACOS_SANDBOX_EXEC.to_string(),
            args,
            cwd: cmd.cwd,
            env: cmd.env,
            backend: Backend::Seatbelt,
        })
    }
}
```

`-p` 在 `-D` 之前是照 Codex 的顺序（`seatbelt.rs:1017-1023`）；Go 的顺序相反也能工作（`policy.go:55-70`），两者选一后由 golden 测试锁住。

## 3. Q3：Linux 后端三条路

### 3.1 对比

| 维度 | Landlock（`landlock` crate） | bubblewrap（外部 `bwrap`） | seccomp |
|---|---|---|---|
| 机制 | 进程级 LSM 规则（路径 beneath + 权限位） | user/mount/pid/net namespace + bind mount | 系统调用 BPF 过滤 |
| 内核/环境要求 | Linux 5.13+（ABI v1，通用资料，本次未逐版本核实）；网络权限需更高 ABI（具体版本**未验证**） | 需要 unprivileged user namespace；容器/发行版可能关闭 | `no_new_privs`；任意内核 |
| 能表达 | 读/写/执行/删除等路径权限；更高 ABI 增加设备 ioctl 等（Codex 用 `ABI::V5`，逐项版本表**未核实**） | 只读 bind、tmpfs 遮蔽、`/proc`、`/dev`、net namespace、`--cap-drop ALL`、`--chdir` | syscall 黑/白名单（网络、ptrace 等） |
| 不能表达 | 可写根内的只读 carve-out（如 `.git` 只读）、路径隐藏、mount 视图 | 需要外部二进制/内核支持；不能细粒度到 syscall 参数（需 seccomp 补） | 任何路径语义 |
| 部署依赖 | 纯 Rust 库，无外部程序 | 系统 `bwrap` 或自带编译（Codex 自带 vendored C 源码） | 库（seccompiler 已归档）或手写 BPF |
| Codex 用法 | 仅 legacy 兼容模式：`seccomp.rs:150-177`（`ABI::V5`、`path_beneath_rules(&["/"], ro)`、`writable_roots` rw、`restrict_self`，`NotEnforced` 即报错）；`linux.rs:112-118` 定义 `LegacyLandlock`，`:154-156` 说明有托管网络时不用它 | 首选：`linux_run_main.rs:201-221` 描述"先 bwrap 造文件系统视图，再 seccomp，再 exec"；`:482-580` 外层 bwrap，`:470-480` 内层 seccomp；flag 构造在 `linux-sandbox/src/bwrap.rs:319-420`（`--new-session`、`--die-with-parent`、`--unshare-user`、`--unshare-pid`、`--unshare-ipc`、`--unshare-net`、`--proc`、`--dev`、`--bind`/`--ro-bind`、`--cap-drop ALL`、`--chdir`、`--`） | 用于网络隔离：`seccomp.rs:45-...` `apply_sandbox_policies_to_current_thread`、`:137-146` `PR_SET_NO_NEW_PRIVS`、`:186-...` 网络过滤器 |
| Go 用法 | 一等公民：`sandbox/landlock/`（`ruleset.go` 319 行、`enforce_linux.go` 144 行），由 `sandbox/linuxsandbox` 在 helper 子进程里应用，并明确拒绝 carve-out（`linuxsandbox/policy.go:54-66`）；包注释解释"必须在 exec 命令的那个进程里安装，否则限制的是 agent 不是命令"（`linuxsandbox/policy.go:1-13`） | 存在 `sandbox/bwrap/`（`bwrap.go` 464 行 + `policy.go` 280 行） | 自写 BPF：`sandbox/seccomp/filter.go`（336 行） |
| 我们的适配量 | 中：需要 helper 自重启 + 规则序列化；回退面小 | 小：只需拼 argv；与 macOS 后端同构 | 大：过滤器设计与架构适配；且库选择有坑 |

`landlock` crate 现状：0.4.8（2026-11-20 发布，仓库同日提交，25,149,954 下载；crate 元数据 license 为 `MIT OR Apache-2.0`；GitHub API 的 license 字段显示 `NOASSERTION`，以 crate 元数据为准）。API 用 Context7（docs.rs 0.4.3 文档，2026-12-14 查询）核对过：`Ruleset::default().handle_access(AccessFs::from_all(abi))?.create()?.add_rules(path_beneath_rules(paths, access))?.restrict_self()?`，与 Codex 的 legacy 代码一致（`seccomp.rs:161-173`）。

`seccompiler` 的状态需要注意：crates.io 最新 0.5.0（2025-03-07），GitHub 仓库 **archived=true**（`rust-vmm/seccompiler`，最后 push 2026-08-18）。因此不建议新代码依赖它；若 M6c 需要 syscall 过滤，优先评估 `libseccomp 0.4.0`（2025-04-05，MIT OR Apache-2.0）或直接用 `--unshare-net` 达成同等网络隔离。

### 3.2 取舍与建议

- **M6b 的 Linux 首发选 bwrap**，理由按权重排序：
  1. 需求上必须能做"workspace 可写、`.git` 只读"的 carve-out，Landlock 明确做不到（Go `linuxsandbox/policy.go:54-66` 宁可报错也不放宽策略）；bwrap 用 `--ro-bind` 一条 flag 解决。
  2. 与 Codex、Go 的既有实现同构，argv 生成可逐条对照，测试成本最低。
  3. 网络隔离用 `--unshare-net` 就够，避免立刻引入 seccomp 过滤器。
- **Landlock 作为回退路线，不在 M6b 首发**：当探测到 `bwrap --unshare-user` 不可用（受限容器、关闭 userns 的发行版、WSL1——Codex 对此有专门告警，`sandboxing/src/bwrap.rs:33-45`），策略可选"拒绝执行"或"降级到 landlock（无 carve-out 能力）"，降级必须在结果元数据里留痕。
- **seccomp 不进入 M6b**；M6c 若需要，选 libseccomp 而不是已归档的 seccompiler。
- bwrap 的来源：Codex 的做法是优先系统 PATH 里的 `bwrap`，找不到再用 vendored C 源码编译的 bundled 版本（`sandboxing/src/bwrap.rs:25-46`、`:202-231`；`codex-rs/bwrap/build.rs:14-15` 列出 `bubblewrap.c`/`bind-mount.c`/`network.c`/`utils.c`，`:37-40` 探测 libcap，`:51-53` 用 `cc` 编译；`bwrap/src/main.rs:8-28` 调 `bwrap_main`）。我们 M6b 只支持系统 `bwrap`，bundled 编译留到需要"零依赖安装"时再评估——它会把构建复杂度从 Cargo 依赖提升到 C 工具链 + libcap。
- 与 agent 进程的关系：隔离必须发生在子进程，不能限制 agent 自身。Codex 通过 helper 可执行文件实现（`sandboxing/src/linux.rs:242` 把命令改写成 helper argv，`:290-314` 传 `--sandbox-policy-cwd`/`--permission-profile` 等，`:244-251` 设 `arg0`，helper 名在 `:262`）；Go 同样以 `linux-sandbox` 子命令自重启（`sandbox/linuxsandbox/policy.go:26-27`）。我们选 bwrap 后不需要自重启 helper，`bwrap` 本身就是 helper。

## 4. Q4：推荐实施分两波

### 4.1 M6a：跨平台最小可用（无内核特性）

**目标**：shell 工具在 spawn 前完成一次 fail-closed 判定；不引入解析器、不依赖 seatbelt/bwrap/landlock。**非目标**：AST 校验、重定向/替换的语义分析、真实隔离。

判定顺序（与 Go `policy/shell.go:96-136` 的骨架一致，去掉 AST 分支）：

1. 硬 prechecks（移植 Go）：控制字符、Unicode 空白、反斜杠转义空白、zsh `~[`、zsh `=cmd`、未加引号的 brace expansion → `Deny`（Go 的规则在 `safety/bashast/prechecks.go:8-41`，硬阻断集合在 `:111-124`）。
2. 单命令判定 `parse_plain`：命令行必须是一个"shell 会原样交给单个程序"的形式。出现未加引号的 `;`、`&`、`|`、`<`、`>`、`(`、`)`、`{`、`}`、`$`、反引号、换行、`*`、`?`、`[` 之一即视为不可静态判定 → `Prompt`（审批通道未就绪时表现为 `Deny`）。
3. 对 `parse_plain` 成功的 argv：deny 前缀 → `Deny`；只读白名单（Go `policy/shell.go:55-64` 的集合，Rust 侧维护同一份）→ `Allow`；`Policy::evaluate_argv` 的 `command_prefix` → `Allow`/`Prompt`/`Deny`（`crates/zf-policy/src/lib.rs:15-17` 已定义的语义：最长前缀胜出）。
4. 默认 → `Prompt`（无审批通道则 `Deny`）。

另外两个保守规则（M6a 的已知短板，必须显式化）：

- 解释器/包装器作为 argv[0]（`sh`、`bash`、`zsh`、`python*`、`node`、`perl`、`ruby`、`env`、`nice`、`timeout`、`command`、`nohup`、`xargs`）→ 一律 `Prompt`。Go 对这些有专门解包与内嵌程序检测（`safety/bashsec/bash_wrappers.go:13-47`、`safety/bashast/embedded.go:8-46`），M6a 不做，就不能假装它们安全。
- `Prompt` 在没有审批 broker 时不能"等用户"，只能返回错误——这是 `zf-approval` 仍为 stub（`crates/zf-approval/src/lib.rs:1`）时的唯一诚实行为。

接口草案：

```rust
// crates/zf-policy/src/prechecks.rs（M6a）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecheckFailure {
    pub reason: &'static str,
    /// true = 无论策略如何都拒绝；false = 只升级审批（M6a 暂无 false 用例）
    pub hard: bool,
}

pub fn precheck(command: &str) -> Result<(), PrecheckFailure>;

// crates/zf-policy/src/plain.rs（M6a）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainCommand {
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainReject {
    pub reason: String,
    /// 出现该字符/构造的字节位置，便于错误信息定位
    pub at: usize,
}

/// 只接受“一个程序 + 字面量参数”的形式；调用 shell_words::split 之前
/// 先做一次引号感知的字符扫描，拒绝一切展开、替换、重定向与组合算子。
pub fn parse_plain(command: &str) -> Result<PlainCommand, PlainReject>;

// crates/zf-policy/src/shell.rs（M6a）
use crate::{Decision, Policy}; // Decision 复用 rule.rs:10-23
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct ShellConfig {
    pub auto_allow_read_only: bool,
    /// 审批通道是否可用；false 时 Prompt 折叠为 Deny。
    pub approval_available: bool,
    pub read_only_commands: BTreeSet<&'static str>,
}

#[derive(Debug, Clone)]
pub struct ShellReview {
    pub decision: Decision,
    pub reason: String,
    pub rule_key: String,
    pub fingerprint: String,
    /// Some 仅当命令是一个可静态判定的单命令。
    pub argv: Option<Vec<String>>,
}

pub fn review(command: &str, policy: &Policy, cfg: &ShellConfig) -> ShellReview;
```

shell 工具接线（判定必须在 `prepare`/spawn 之前，且失败不产生子进程）：

```rust
// crates/zf-tools/src/shell.rs（M6a 改造点）
let review = zf_policy::shell::review(script, &self.policy, &self.policy_config);
let decision = match (review.decision, self.policy_config.approval_available) {
    // 审批通道未就绪时，Prompt 折叠为 Deny（fail closed）。
    (zf_policy::Decision::Prompt, false) => zf_policy::Decision::Deny,
    (decision, _) => decision,
};
match decision {
    zf_policy::Decision::Allow => {}
    zf_policy::Decision::Prompt => {
        return Err(ZfError::Tool(format!(
            "command requires approval: {} (rule {})", review.reason, review.rule_key
        )));
    }
    zf_policy::Decision::Deny => {
        return Err(ZfError::Tool(format!(
            "command blocked: {} (rule {})", review.reason, review.rule_key
        )));
    }
}
// 之后才是 tokio::process::Command::new("sh") ...
```

文件清单（M6a）：

| 文件 | 动作 | 内容 |
|---|---|---|
| `crates/zf-policy/src/prechecks.rs` | 新建 | Go prechecks 的逐条移植（正则 + 引号感知扫描）及其单元测试 |
| `crates/zf-policy/src/plain.rs` | 新建 | `parse_plain` + `PlainReject`；用 `shell-words` 做最终分词 |
| `crates/zf-policy/src/shell.rs` | 新建 | `review` 流水线、只读集合、解释器/包装器集合、指纹与 rule_key |
| `crates/zf-policy/src/lib.rs` | 修改 | 导出新模块；保持 `Decision` 唯一来源 |
| `crates/zf-policy/Cargo.toml` | 修改 | 已有 `shell-words`（当前工作区）；补 `regex = "1"` 仅当选择正则实现 |
| `crates/zf-tools/src/shell.rs` | 修改 | 注入 `Policy`/`ShellConfig`；spawn 前判定；更新文件头"not sandboxed"的表述 |
| `crates/zf-tools/src/lib.rs` | 修改 | `with_builtins` 之外增加可注入 policy 的构造，避免测试与 CLI 互相绑死 |
| `crates/zf-tools/Cargo.toml` | 修改 | 增加 `zf-policy` 依赖 |

测试策略（M6a，全部无需特权，CI 全平台可跑）：

- prechecks 表驱动用例，逐条对应 Go 测试：`TestParseForSecurityPrechecks`（`safety/bashast/parser_test.go:224`）、`TestReviewBashSecurityHardBlocksPrecheckFailures`（`safety/bashsec/bash_security_test.go:189`）。
- `parse_plain` 拒绝矩阵：`a; b`、`a | b`、`a > f`、`a && b`、`$(id)`、`` `id` ``、`a &`、`a\nb`、`cat *`、`echo a\ b`；接受矩阵：`git status`、`ls -la`、`sh -c "echo hi"`（引号内的元字符不影响分词，但 argv[0]=sh 会触发解释器规则）。
- 决策矩阵：deny 前缀优先、最长前缀胜出、只读白名单、无审批时 Prompt→Deny、非法命令不 spawn。
- 集成：用一个临时目录 + 会写文件的"诱饵命令"，断言被 Deny 时文件不存在（证明没有执行）。

### 4.2 M6b：平台后端（macOS seatbelt、Linux bwrap 二选一优先）

**范围**：只做"进程隔离"，不做 AST；macOS 首发 seatbelt，Linux 首发 bwrap；`Backend::None` 必须显式配置，不能因为探测失败而自动变 None。Landlock 与 seccomp 留到 M6c。

```rust
// crates/zf-sandbox/src/lib.rs（M6b 草案，接 §2.3 的 trait）
pub mod bwrap;   // cfg(target_os = "linux")
pub mod none;
#[cfg(target_os = "macos")]
pub mod seatbelt;

use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct SandboxPolicy {
    pub writable_roots: Vec<PathBuf>,
    pub readable_roots: Vec<PathBuf>,
    /// 可写根内必须保持只读的路径（`.git`、`.zenforge` 等）。
    pub read_only_paths: Vec<PathBuf>,
    pub allow_network: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("sandbox policy is invalid: {0}")]
    Policy(String),
    #[error("sandbox backend unavailable: {0}")]
    Unavailable(&'static str),
    #[error("sandbox io error: {0}")]
    Io(#[from] std::io::Error),
}

/// 平台分派：macOS -> Seatbelt，Linux -> Bwrap，其他 -> None。
/// `strict = true` 时，选中的后端不可用会返回 Err，而不是 None。
pub fn for_platform(policy: SandboxPolicy, strict: bool) -> Result<Box<dyn Sandbox>, SandboxError>;

pub struct NoneSandbox;

impl Sandbox for NoneSandbox {
    fn backend(&self) -> Backend { Backend::None }
    fn prepare(&self, command: CommandSpec) -> Result<PreparedCommand, SandboxError> {
        Ok(PreparedCommand {
            program: command.program,
            args: command.args,
            cwd: command.cwd,
            env: command.env,
            backend: Backend::None,
        })
    }
}
```

bwrap 后端示意（flag 顺序对齐 Codex `linux-sandbox/src/bwrap.rs:319-420`）：

```rust
impl Sandbox for BwrapSandbox {
    fn backend(&self) -> Backend { Backend::Bwrap }

    fn prepare(&self, cmd: CommandSpec) -> Result<PreparedCommand, SandboxError> {
        let mut args: Vec<String> = vec![
            "--new-session".into(),
            "--die-with-parent".into(),
            "--unshare-user".into(),
            "--unshare-pid".into(),
            "--unshare-ipc".into(),
        ];
        if !self.policy.allow_network {
            args.push("--unshare-net".into());
        }
        // 整个根先只读挂入，再把可写根 bind 回来；可在可写根内重新 ro-bind 受保护路径。
        args.extend(["--ro-bind".into(), "/".into(), "/".into()]);
        for root in &self.policy.writable_roots {
            let p = root.to_string_lossy().into_owned();
            args.extend(["--bind".into(), p.clone(), p]);
        }
        for path in &self.policy.read_only_paths {
            let p = path.to_string_lossy().into_owned();
            args.extend(["--ro-bind-try".into(), p.clone(), p]);
        }
        args.extend(["--dev".into(), "/dev".into(), "--proc".into(), "/proc".into()]);
        args.extend(["--chdir".into(), cmd.cwd.to_string_lossy().into_owned()]);
        args.extend(["--cap-drop".into(), "ALL".into(), "--".into()]);
        args.extend(cmd.args);
        Ok(PreparedCommand {
            program: self.bwrap_program.clone(), // 默认 "bwrap"，绝对路径优先
            args,
            cwd: cmd.cwd,
            env: cmd.env,
            backend: Backend::Bwrap,
        })
    }
}
```

文件清单（M6b）：

| 文件 | 动作 | 内容 |
|---|---|---|
| `crates/zf-sandbox/src/lib.rs` | 重写 | `Backend`/`CommandSpec`/`PreparedCommand`/`Sandbox`/`SandboxError`/`for_platform` |
| `crates/zf-sandbox/src/policy.rs` | 新建 | `SandboxPolicy` 校验（根必须是绝对路径；`read_only_paths` 必须在某个可写根内，否则无意义） |
| `crates/zf-sandbox/src/seatbelt.rs` | 新建 | SBPL 生成、`-p`/`-D` 参数、`/usr/bin/sandbox-exec` 常量、可用性探测 |
| `crates/zf-sandbox/src/sbpl/base.sbpl` | 新建 | 从 Codex/Go 移植的 closed-by-default 基础策略（保留来源与 license 注释） |
| `crates/zf-sandbox/src/sbpl/network.sbpl` | 新建 | 网络放行策略，`allow_network` 时追加 |
| `crates/zf-sandbox/src/bwrap.rs` | 新建 | bwrap argv 生成与 `bwrap --version`/探测 |
| `crates/zf-sandbox/src/none.rs` | 新建 | 显式无隔离后端 |
| `crates/zf-sandbox/Cargo.toml` | 修改 | `thiserror`；平台相关代码用 `cfg`，不引入新系统库 |
| `crates/zf-tools/src/shell.rs` | 修改 | `prepare` 后 spawn；把 `backend` 写入错误信息与（后续）结果元数据 |
| `crates/zf-tools/Cargo.toml`、`crates/zf-tools/src/lib.rs` | 修改 | 依赖与构造注入 |
| `crates/zf-cli/src/main.rs` | 修改（可选） | 读取 `sandbox`/`policy` 配置并传给 `with_builtins` |

测试策略（M6b）：

- 纯函数测试（所有平台，CI 必跑）：SBPL 文本 golden（参数顺序、`--` 位置、无路径插值）、bwrap argv golden（只读根/可写根/网络开关三组）、policy 校验错误。
- macOS 集成测试（`#[cfg(target_os = "macos")]`）：探测 `sandbox-exec` 可用性；执行"写可写根成功 / 写根外失败 / 写 `.git` 失败 / 断网失败"。嵌套沙箱（CI 或已被沙箱的终端）会报 `sandbox-exec: sandbox_apply: Operation not permitted`，此时打印 skipped 并返回 Ok——Codex 的测试就是这个模式（`sandboxing/src/seatbelt_tests.rs:2908-2910`，同样的字符串断言见 `:56`）。
- Linux 集成测试（`#[cfg(target_os = "linux")]`）：先探 `bwrap --unshare-user --unshare-pid --ro-bind / / -- /bin/true`；非零退出即 skipped。通过后断言与 macOS 同构的四条（写边界、`.git` 只读、`--unshare-net` 下 `nc`/`curl` 失败、`/proc` 可见）。
- CI 降级：不建 `#[ignore]`（否则本地也不跑），而是运行时 probe + 明确日志；CI 只要求"要么通过、要么打印 skipped 的原因"。GitHub Actions 的 `macos-latest` 能否嵌套 `sandbox-exec`、`ubuntu-latest` 是否允许 unprivileged userns，**均未验证**（zenforge-rs 目前还没有 CI 工作流）。
- 负向测试必须证明"失败不降级"：把 `bwrap_program` 指向不存在的路径，断言 `prepare` 返回 `Unavailable` 而不是原命令。

## 5. Q5：与 Go zenforge 的差异清单

Go 的完整度来自三层叠加：mvdan 的语法树（`go.mod:14` 的 `mvdan.cc/sh/v3 v3.13.1`）、自定义 walker（把变量、重定向、子命令抽成 `SimpleCommand`，`safety/bashast/types.go:11-40`）、以及 AST 失败时仍可用的 legacy 正则校验（`safety/bashsec/bash_legacy.go:9-...`，`bash_legacy_validators.go` 714 行）。Rust 侧短期只做第一层之下的一小段。

| # | 能力 | Go 证据 | M6a 前 | M6a 后 | 补齐步骤 |
|---|---|---|---|---|---|
| 1 | 硬 prechecks（控制字符/Unicode 空白/反斜杠空白/zsh 展开/brace） | `safety/bashast/prechecks.go:24-41`、`:111-124` | 无 | **等价** | M6a |
| 2 | 单命令 argv + 前缀允许/拒绝 | `policy/shell.go:96-136`；`zf-policy/src/lib.rs:15-17`（工作区） | 无（直接 `sh -c`） | **近似等价**（复杂命令一律 Prompt） | M6a |
| 3 | 只读命令自动放行 | `policy/shell.go:55-90` | 无 | **近似**（仅单命令） | M6a |
| 4 | 完整 bash AST + 结构检测（control/redirection/substitution） | `safety/bashast/parser.go:14-63`、`:65-90` | 无 | 无 | M6c-1 |
| 5 | argv 提取 + 变量作用域/占位符 | `safety/bashast/walker.go:21-66`、`types.go:42-51` | 无 | 无 | M6c-2 |
| 6 | 内嵌解释器检测（python -c、node -e、awk、jq…） | `safety/bashast/embedded.go:8-46`；解释器表 `bash_ast.go:202-224` | 无 | 无（解释器 argv[0] 一律 Prompt） | M6c-2 |
| 7 | wrapper 解包（env/nice/timeout/command/stdbuf） | `safety/bashsec/bash_wrappers.go:13-47` | 无 | 无（一律 Prompt） | M6c-2 |
| 8 | heredoc 程序判定 | `safety/bashsec/bash_ast.go:274-304` | 无 | 无（含 heredoc 即非单命令） | M6c-2 |
| 9 | 重定向语义（`/dev/null` 放行、输入重定向阻断、输出重定向审批） | `safety/bashsec/bash_ast.go:226-256`、`:321-335` | 无 | 粗粒度（一律 Prompt） | M6c-1 |
| 10 | 危险内建命令表 | `safety/bashsec/bash_security.go:109-...`、`bash_ast.go:337-342` | 无 | 无（被 `sh -c` 包住时走 Prompt） | M6c-2 |
| 11 | legacy 14 项校验器 | `safety/bashsec/bash_legacy.go:35-...` | 无 | 无 | M6c-3 |
| 12 | 指纹/审批/standing grant | `safety/bashsec/bash_security.go:45-90`；`policy/shell.go:96-136`；`tools/shell/shell.go:176-207` | 无 | 三态，但 `Prompt` 只是错误 | M5 审批通道 |
| 13 | 平台隔离后端 | `sandbox/seatbelt/`、`sandbox/bwrap/`、`sandbox/landlock/`、`sandbox/linuxsandbox/`、`sandbox/docker/`、`sandbox/containerhub/` | 无 | 无 | M6b + 后续 |
| 14 | 会话/状态抽象与假实现 | `sandbox/interface.go:36-40`、`:61-75`；`sandbox/state.go:8-15`；`sandbox/fake/fake.go:11-42` | 无 | 无 | M6b 之后（先做无会话的最小 `prepare`） |

**短期等价度的诚实表述**：M6a 后，Go 的 prechecks 与"简单命令"路径基本等价；差异在于 Go 对复杂命令仍可能静态证明安全后放行（AST 路径），而我们一律要求审批/拒绝。安全姿态上我们更严，可用性上更差——这是刻意的 fail-closed 取舍。M6a 的验收标准建议写成"Go 的负向测试用例 100% 不被 Allow；Go 的正向简单命令用例 100% Allow"，而不是"决策完全一致"。

**逐步补齐路线**：

- M6c-1：接 `tree-sitter-bash`，先只做"word-only 白名单 + 结构标志位"。可直接对照 Codex 的 `try_parse_word_only_commands_sequence`（`shell-command/src/bash.rs:29-95`：允许节点 `:36-50`、允许标点 `:52`、逐节点拒绝 `:61-79`），再补 `HasControlStructure/HasRedirection/HasCommandSubstitution` 三个布尔（对应 Go `parser.go:65-90`）。解析预算：Go 用 50 ms goroutine 超时（`parser.go:12`、`:27-41`），Rust 的同步解析不可取消，改为输入长度上限（建议 16 KiB）+ 节点数上限，超限记 `TooComplex`。
- M6c-2：argv 提取与语义化——重定向对象、wrapper 解包、内嵌解释器、heredoc 程序，对应 Go 的 `walker.go`、`bash_wrappers.go`、`embedded.go`、`bash_ast.go:274-304`。这一层做完，"`python3 -c` 与 `python3 <<PY` 一视同仁"才成立。
- M6c-3：变量作用域与占位符（`walker.go:21-66`、`types.go:48-51`）加 legacy 校验器全量移植；用 Go 的测试名做差分语料：`TestReviewBashSecurityHardBlocksPrecheckFailures`、`TestReviewBashSecurityWrapperCommands`、`TestReviewHeredocIntoAnInterpreterIsNotFree`、`TestReviewBashSecurityBlocksDangerousBuiltins`（`safety/bashsec/bash_security_test.go:189/205/247/141`）。
- 验收：建立一份 JSON 语料（command + 期望 decision），Go 与 Rust 各跑一遍；允许 Rust 更严（Allow→Prompt 可接受），不允许 Rust 更松（Go=Block 而 Rust=Allow 即失败）。

## 6. 风险与未验证项

- `sandbox-exec` 长期被视为 deprecated（Apple 官方状态**未验证**）；本机 macOS 26.7.3 实测可用，但未来版本移除的时间点**未验证**。缓解：后端抽象已允许替换为 App Sandbox/EndpointSecurity 等，M6b 不把 seatbelt 写进策略层。
- Linux `bwrap` 依赖 unprivileged user namespace；GitHub Actions 的 `ubuntu-latest`、Docker 容器、WSL1 是否允许**未验证**（Codex 对 WSL1 有专门告警：`sandboxing/src/bwrap.rs:33-45`）。所以测试必须运行时探测并跳过。
- `tree-sitter-bash` 需要 `cc` 编译 C 语法；我们的 CI 镜像是否自带 C 工具链**未验证**。这是 M6c 选型的主要可移植性风险。
- `tree-sitter` 运行时与 grammar 必须锁版本（Codex 锁 `0.25.10`/`0.25`，`codex-rs/Cargo.toml:578-579`）；升级要跑 grammar 的 node kind 兼容测试。
- `brush-parser` 仍是 0.x；0.4→0.5 已有迁移文档，后续破坏性变更概率**未评估**。
- `landlock` crate 的精确 SPDX 已按 crate 元数据核对为 `MIT OR Apache-2.0`，但网络权限的 ABI 细节**未核实**；Landlock 无法做可写根内 carve-out 已在 Go 侧确认（`linuxsandbox/policy.go:54-66`）。
- `seccompiler` 已归档（GitHub archived，最后 push 2026-08-18；最后发布 0.5.0 于 2025-03-07）；替代 `libseccomp 0.4.0` 是否需要系统 libseccomp 头文件**未验证**。
- Seatbelt profile 体积/argv 长度上限**未验证**。Codex 的 seatbelt 目录里有 daemon 与 scratch 等额外机制（`sandboxing/src/seatbelt_daemon.rs:1-7`、`seatbelt_scratch.rs:1-40`），但它们解决的是 socket 保护与临时目录访问，不是 profile 体积；本文不据此推断长度阈值，M6b 需要实测最小 policy 的 argv 长度。
- `zf-policy` 的 `engine.rs` 在 2026-12-14 快照中尚未出现，`Policy::evaluate_argv` 的最终签名可能微调；M6a 应把调用点收敛在 `zf-policy/src/shell.rs` 一处。
- `zf-approval` 仍是 stub；M6a 的 `Prompt` 只能表现为错误，审批可用性是 M5 的交付。
- Go 仓库工作区有未提交修改（`policy/shell.go`、`safety/bashsec/bash_ast.go`、`bash_security.go`、`bash_security_test.go`、`tools/shell/shell.go`），本文 Go 行号是 2026-12-14 工作区快照，不保证与 `6e1f9e8` 提交一致。
- M6a 的 `parse_plain` 会把一部分合法命令（glob、`~`、管道）升级为审批；这是可用性成本，需要在上线后用拒绝原因分布来调白名单，而不是先放宽。

## 7. 后果

**正向**：

- M6a 只依赖纯 Rust 字符串处理，任何平台、任何 CI 都能完整测试，能先把"明显危险/明显未授权"的路径堵住。
- M6b 与 Codex/Go 的 argv 形态同构，seatbelt 与 bwrap 两个后端的 `prepare` 都是纯函数式 argv 重写，golden 测试覆盖大部分逻辑，平台集成测试只验证"内核确实执行了策略"。
- 判定与隔离分层：策略层（`zf-policy`）不知道 seatbelt/bwrap 的存在，后端（`zf-sandbox`）不知道 approval 的存在。

**负向/待办**：

- M6a 不是沙箱，只是判定；文档与工具描述必须继续明说（现在 `shell.rs:6-10` 的表述是对的）。
- 复杂命令默认不可用，早期体验会偏紧；需要审批通道（M5）尽快补齐。
- Linux 在无 userns 环境（部分容器）会没有可用后端，直到 landlock 回退落地；M6b 的选择是显式失败，不是静默降级。
- 从 Codex/Go 移植 SBPL 文本需要保留来源注释与 Apache-2.0 归属说明（Codex 仓库为 Apache-2.0，见 `LICENSE:1`；base policy 注释又标注了 Chromium 出处，见 `seatbelt_base_policy.sbpl:3-5`）；这是发布前必须处理的合规项。

## 8. 证据索引与快照

**代码快照**：

- Codex：`reference/codex`，commit `0a6b8355dbfc9a9b2de6e5754051211cd02b64ec`（2026-12-11）。引用的路径均相对该仓库根。
- Go zenforge：`/Users/kaicheng/coding/zenmind-develop/zenforge`，HEAD `6e1f9e8`（2026-09-24）；工作区中 `policy/shell.go`、`safety/bashsec/bash_ast.go`、`safety/bashsec/bash_security.go`、`safety/bashsec/bash_security_test.go`、`tools/shell/shell.go` 有未提交修改，行号取自 2026-12-14 工作区。
- zenforge-rs：`crates/zf-tools/src/shell.rs` 已提交（`git log` 中 `m4: shell tool with timeout and output truncation`）；`crates/zf-policy/src/{error.rs,rule.rs}` 与 `lib.rs` 的改动在 2026-12-14 尚未提交。

**本文引用的 codex 证据（file:line）**：

- `codex-rs/Cargo.toml:578-580`（tree-sitter 版本锁定）
- `codex-rs/sandboxing/src/manager.rs:323-330`（`SandboxBackend::prepare` 形状）、`:106-126`（`SandboxExecRequest`）、`:51-65`（平台选择）
- `codex-rs/sandboxing/src/seatbelt.rs:17-64`（prepare/argv 重写）、`:80-86`（profile 形态）、`:66-73`（include_str）、`:101-105`（绝对路径）、`:1009-1026`（`-p`/`-D`/`--`）、`:815-851`（祖先保护）、`:974-1006`（deny unlink / fcntl / TIOCSTI）、`:68-70`（TLS mach-lookup）
- `codex-rs/sandboxing/src/seatbelt_base_policy.sbpl:8-117`；`seatbelt_network_policy.sbpl:1-31`；`seatbelt_read_only_platform_defaults.sbpl:4-41`
- `codex-rs/sandboxing/src/seatbelt_tests.rs:56`、`:2908-2910`（嵌套沙箱跳过）
- `codex-rs/sandboxing/src/seatbelt_daemon.rs:1-7`；`seatbelt_scratch.rs:1-40`（大策略/临时目录）
- `codex-rs/sandboxing/src/linux.rs:112-118`、`:154-156`、`:168-257`、`:262`、`:274-315`（helper argv）
- `codex-rs/sandboxing/src/bwrap.rs:25-46`（系统 bwrap 查找与告警）、`:202-231`（PATH 查找）
- `codex-rs/linux-sandbox/src/lib.rs:1-5`、`:60-63`；`linux_run_main.rs:201-221`（三段式流程）、`:470-480`（内层 seccomp 后 exec）、`:482-580`（外层 bwrap）
- `codex-rs/linux-sandbox/src/bwrap.rs:319-420`（bwrap flags）
- `codex-rs/linux-sandbox/src/seccomp.rs:1-5`、`:17-34`、`:137-146`（no_new_privs）、`:150-177`（legacy landlock）、`:186-...`（网络过滤器）
- `codex-rs/bwrap/build.rs:14-15`、`:37-40`、`:51-53`；`codex-rs/bwrap/src/main.rs:8-28`
- `codex-rs/shell-command/src/bash.rs:11-20`、`:29-95`（word-only 白名单）
- `codex-rs/shell-command/src/parse_command.rs:6-13`、`:44-53`（解析复杂度声明）
- `codex-rs/execpolicy/src/parser.rs:36-80`（解析的是 Starlark 策略文件，不是 bash）
- `codex-rs/execpolicy-rules/src/decision.rs:9-19`（Allow/Prompt/PromptUser/Forbidden）、`policy.rs:317-340`（`check`）
- `codex-rs/shell-command/src/command_safety/is_dangerous_command.rs:50-82`（危险命令启发式）
- `LICENSE:1`（Codex 仓库为 Apache-2.0；SBPL 文本移植的归属依据）

**本文引用的 Go zenforge 证据（file:line）**：

- `go.mod:14`（mvdan v3.13.1）
- `safety/bashast/parser.go:12`、`:14-63`、`:65-90`、`:92-102`
- `safety/bashast/prechecks.go:8-14`、`:24-41`、`:111-124`
- `safety/bashast/types.go:11-40`、`:48-51`
- `safety/bashast/embedded.go:8-46`
- `safety/bashast/walker.go:21-66`、`:70-76`
- `safety/bashsec/bash_security.go:45-90`、`:109-...`
- `safety/bashsec/bash_ast.go:10-27`、`:162-193`（`reviewASTCommand`）、`:202-224`、`:226-256`（重定向）、`:274-304`（heredoc）、`:321-335`、`:337-342`
- `safety/bashsec/bash_legacy.go:9-...`、`:35-...`；`bash_legacy_validators.go`（714 行）
- `safety/bashsec/bash_wrappers.go:13-47`
- `policy/shell.go:23-43`、`:55-90`、`:96-136`
- `tools/shell/shell.go:176-207`
- `sandbox/interface.go:36-40`、`:61-75`；`sandbox/state.go:8-15`；`sandbox/fake/fake.go:11-42`
- `sandbox/seatbelt/policy.go:20-21`、`:55-70`、`:71`、`:159-170`、`:247-253`；`sandbox/seatbelt/seatbelt.go:23-35`、`:380`
- `sandbox/linuxsandbox/policy.go:1-13`、`:26-27`、`:32-52`、`:54-66`、`:99-116`
- `sandbox/landlock/ruleset.go`、`enforce_linux.go`；`sandbox/seccomp/filter.go`；`sandbox/bwrap/bwrap.go`、`policy.go`；`sandbox/containerhub/adapter.go:24-47`

**本文引用的 zenforge-rs 证据（file:line）**：

- `crates/zf-tools/src/shell.rs:1-10`、`:100-121`
- `crates/zf-tools/src/lib.rs:21-35`（`with_builtins`）
- `crates/zf-sandbox/src/lib.rs:1`
- `crates/zf-approval/src/lib.rs:1`
- `crates/zf-policy/src/lib.rs:3-46`、`src/rule.rs:10-46`、`src/error.rs:40-45`（工作区未提交）

## 9. 复现命令（2026-12-14）

```sh
# crate 元数据与发布时间
for c in tree-sitter-bash brush-parser yash-syntax conch-parser shell-words landlock seccompiler; do
  curl -s "https://crates.io/api/v1/crates/$c" -H "User-Agent: zenforge-rs-research" \
    | python3 -c 'import sys,json;d=json.load(sys.stdin);c=d["crate"];print(c["name"],c["max_version"],c["updated_at"],c["downloads"])'
done

# 仓库维护状态（gh 已登录）
gh api repos/tree-sitter/tree-sitter-bash --jq '{pushed,archived}'
gh api repos/reubeno/brush --jq '{pushed,archived}'
gh api repos/rust-vmm/seccompiler --jq '{pushed,archived}'

# tree-sitter-bash 节点种类（tag v0.25.1）
curl -s https://raw.githubusercontent.com/tree-sitter/tree-sitter-bash/v0.25.1/src/node-types.json \
  | python3 -c 'import sys,json;d=json.load(sys.stdin);print(len([t for t in d if t.get("named")]))'

# macOS seatbelt 可用性（本机实测通过）
ls -l /usr/bin/sandbox-exec
/usr/bin/sandbox-exec -p '(version 1)(deny default)(allow process-exec)(allow file-read*)(allow sysctl-read)(allow file-write-data (literal "/dev/null"))' /bin/echo ok
```

## 10. 决策记录

- 接受 D1-D5 后，M6a 的分支可以独立合入；M6b 的 macOS 部分可先于 Linux 合入，因为 seatbelt 不需要内核特性协商。
- 若 M6c 的 tree-sitter spike 因 C 工具链或 ABI 锁定失败，回退到 brush-parser，不改变本文的 trait 与分层。
- 若 M6b 发现 bwrap 在目标部署环境不可用且不可接受显式失败，再单独立 ADR 引入 Landlock 回退（而不是在本 ADR 里预先放宽）。

