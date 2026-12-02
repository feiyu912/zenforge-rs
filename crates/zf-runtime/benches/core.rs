//! Criterion benchmarks for the three core paths of the runtime.
//!
//! - `event_serde`: one `EventRecord` (`RunCompleted`) encoded and decoded as JSON.
//! - `policy_eval`: an allowed command and a denied command against a small rule set.
//! - `runner_loop`: one complete scripted run, from the first `ToolCall` to the
//!   final text.
//!
//! Setup is kept out of the measured closures. `runner_loop` prepares a fresh
//! `TempDir`, event log and checkpoint store per iteration on purpose: the
//! measured unit is a whole run, and reusing a workspace would reuse its logs.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use zf_core::{Config, Event, EventRecord, Message, Result, RunId, ToolCall};
use zf_model::{CompletionResponse, FakeModel};
use zf_policy::{Decision, Policy, Rule, RuleMatch, RuleSet};
use zf_redact::Redactor;
use zf_runtime::Runner;
use zf_store::{
    Checkpoint, CheckpointState, CheckpointStore, EventLog, JsonlEventLog, MemoryCheckpointStore,
    SqliteStore,
};
use zf_tools::{ReadFileTool, Tool, ToolRegistry};

fn completed_record() -> EventRecord {
    EventRecord::new(
        42,
        Event::RunCompleted {
            content: "the run completed after reading hello.txt three times; the file contents \
                      were summarised and no further tool calls were requested"
                .to_string(),
        },
    )
}

fn event_serde(c: &mut Criterion) {
    let record = completed_record();
    let line = serde_json::to_string(&record).unwrap();

    let mut group = c.benchmark_group("event_serde");
    group.bench_function("serialize_run_completed", |b| {
        b.iter(|| serde_json::to_string(black_box(&record)).unwrap());
    });
    group.bench_function("deserialize_run_completed", |b| {
        b.iter(|| serde_json::from_str::<EventRecord>(black_box(&line)).unwrap());
    });
    group.finish();
}

fn policy_rules() -> RuleSet {
    RuleSet::new(vec![
        Rule {
            decision: Decision::Allow,
            r#match: RuleMatch::CommandPrefix(vec!["git".into(), "status".into()]),
        },
        Rule {
            decision: Decision::Allow,
            r#match: RuleMatch::CommandPrefix(vec!["cargo".into(), "test".into()]),
        },
        Rule {
            decision: Decision::Deny,
            r#match: RuleMatch::CommandPrefix(vec!["git".into(), "push".into()]),
        },
    ])
    .unwrap()
}

fn policy_eval(c: &mut Criterion) {
    let policy = Policy::new(policy_rules());

    let mut group = c.benchmark_group("policy_eval");
    group.bench_function("allow_git_status", |b| {
        b.iter(|| policy.evaluate_command_str(black_box("git status")));
    });
    group.bench_function("deny_git_push", |b| {
        b.iter(|| policy.evaluate_command_str(black_box("git push origin main")));
    });
    group.finish();
}

fn read_call(call_id: &str) -> ToolCall {
    ToolCall {
        call_id: call_id.into(),
        name: "read_file".into(),
        args: serde_json::json!({ "path": "hello.txt" }),
    }
}

/// Builds a runner whose model script is three `read_file` calls followed by
/// the closing text turn.
fn scripted_runner(dir: &tempfile::TempDir) -> Runner {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(ReadFileTool::new(dir.path()).unwrap()));

    let script = vec![
        CompletionResponse::with_tool_calls("", vec![read_call("call-1")]),
        CompletionResponse::with_tool_calls("", vec![read_call("call-2")]),
        CompletionResponse::with_tool_calls("", vec![read_call("call-3")]),
        CompletionResponse::text("done"),
    ];

    Runner::new(
        Arc::new(FakeModel::new(script)),
        tools,
        Arc::new(JsonlEventLog::new(dir.path().join("sessions"))),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 8,
            workspace_root: dir.path().to_path_buf(),
        },
    )
}

fn runner_loop(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let mut group = c.benchmark_group("runner_loop");
    group.bench_function("four_turn_scripted_run", |b| {
        b.iter_batched(
            || {
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
                let runner = scripted_runner(&dir);
                (dir, runner)
            },
            |(dir, runner)| {
                let outcome = runtime.block_on(runner.run("read hello.txt")).unwrap();
                black_box((dir, outcome.content));
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

// ---------------------------------------------------------------------------
// policy_ast_eval: tree-sitter-bash AST evaluation through the policy engine
// ---------------------------------------------------------------------------

fn ast_policy() -> Policy {
    Policy::new(
        RuleSet::new(vec![
            Rule {
                decision: Decision::Allow,
                r#match: RuleMatch::CommandPrefix(vec!["git".into(), "status".into()]),
            },
            Rule {
                decision: Decision::Allow,
                r#match: RuleMatch::CommandPrefix(vec!["head".into()]),
            },
            Rule {
                decision: Decision::Deny,
                r#match: RuleMatch::CommandPrefix(vec!["rm".into()]),
            },
        ])
        .unwrap(),
    )
}

fn policy_ast_eval(c: &mut Criterion) {
    let policy = ast_policy();
    let mut group = c.benchmark_group("policy_ast_eval");
    group.bench_function("simple_command", |b| {
        b.iter(|| policy.evaluate_command_str(black_box("git status")));
    });
    group.bench_function("safe_read_only_pipe", |b| {
        b.iter(|| policy.evaluate_command_str(black_box("git status | head -n 5")));
    });
    group.bench_function("command_substitution_injection", |b| {
        // The parser must detect `$(rm -rf /)` inside double quotes and deny.
        b.iter(|| {
            let evaluation = policy.evaluate_command_str(black_box(r#"git status "$(rm -rf /)""#));
            debug_assert_eq!(evaluation.decision, Decision::Deny);
            evaluation
        });
    });
    group.finish();
}

// ---------------------------------------------------------------------------
// tool_concurrency: serial (max=1) vs concurrent (max=8) read-only tools
// ---------------------------------------------------------------------------

/// A read-only tool that sleeps for a fixed latency, standing in for an I/O
/// bound call so overlap shows up as reduced wall time.
struct SleepTool {
    latency: Duration,
}

#[async_trait]
impl Tool for SleepTool {
    fn name(&self) -> &str {
        "sleep_read"
    }
    fn description(&self) -> &str {
        "sleeps to model an I/O bound read"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object" })
    }
    fn is_read_only(&self) -> bool {
        true
    }
    async fn call(&self, _args: serde_json::Value) -> Result<String> {
        tokio::time::sleep(self.latency).await;
        Ok("read".into())
    }
}

/// A model that first requests `calls`, then answers with final text.
fn concurrency_runner(dir: &tempfile::TempDir, calls: usize) -> Runner {
    let latency = Duration::from_millis(5);
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(SleepTool { latency }));

    let batch: Vec<ToolCall> = (0..calls)
        .map(|index| ToolCall {
            call_id: format!("call-{index}"),
            name: "sleep_read".into(),
            args: serde_json::json!({}),
        })
        .collect();
    let script = vec![
        CompletionResponse::with_tool_calls("", batch),
        CompletionResponse::text("done"),
    ];

    Runner::new(
        Arc::new(FakeModel::new(script)),
        tools,
        Arc::new(JsonlEventLog::new(dir.path().join("sessions"))),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 4,
            workspace_root: dir.path().to_path_buf(),
        },
    )
}

fn tool_concurrency(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();

    let mut group = c.benchmark_group("tool_concurrency");
    group.sample_size(20);
    group.bench_function("serial_max1", |b| {
        b.iter_batched(
            || {
                let dir = tempfile::tempdir().unwrap();
                let runner = concurrency_runner(&dir, 8).with_max_tool_concurrency(1);
                (dir, runner)
            },
            |(dir, runner)| {
                let outcome = runtime.block_on(runner.run("go")).unwrap();
                black_box((dir, outcome.content));
            },
            BatchSize::SmallInput,
        );
    });
    group.bench_function("concurrent_max8", |b| {
        b.iter_batched(
            || {
                let dir = tempfile::tempdir().unwrap();
                let runner = concurrency_runner(&dir, 8).with_max_tool_concurrency(8);
                (dir, runner)
            },
            |(dir, runner)| {
                let outcome = runtime.block_on(runner.run("go")).unwrap();
                black_box((dir, outcome.content));
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

// ---------------------------------------------------------------------------
// sqlite_wal_resume_fork: 100-event log + checkpoint, then resume/fork latency
// ---------------------------------------------------------------------------

fn filler_event(seq: u64) -> EventRecord {
    EventRecord::new(
        seq,
        Event::ToolResult {
            call_id: format!("call-{seq}"),
            output: format!("output line {seq}: some representative tool payload"),
            is_error: false,
        },
    )
}

fn tool_turn_checkpoint(run_id: &RunId, seq: u64) -> Checkpoint {
    Checkpoint {
        run_id: run_id.clone(),
        seq,
        state: CheckpointState::ToolTurn,
        messages: vec![
            Message::system("You are a helpful agent. Use tools when needed."),
            Message::user("summarise the repository"),
            Message::assistant(""),
            Message::tool("collected outputs"),
        ],
    }
}

fn sqlite_wal_resume_fork(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let mut group = c.benchmark_group("sqlite_wal_resume_fork");
    group.sample_size(10);

    // Write a 100-event log plus one checkpoint to a fresh WAL database.
    group.bench_function("write_100_events_and_checkpoint", |b| {
        b.iter_batched(
            || {
                let dir = tempfile::tempdir().unwrap();
                let store = Arc::new(SqliteStore::open(dir.path().join("zf.db")).unwrap());
                (dir, store)
            },
            |(dir, store)| {
                runtime.block_on(async {
                    let run_id = RunId::new();
                    for seq in 0..100 {
                        store.append(&run_id, &filler_event(seq)).await.unwrap();
                    }
                    store
                        .save(&tool_turn_checkpoint(&run_id, 99))
                        .await
                        .unwrap();
                });
                black_box(dir);
            },
            BatchSize::SmallInput,
        );
    });

    // Resume latency: load the 100-event tail and the checkpoint, then drive a
    // one-turn continuation.
    group.bench_function("resume_after_100_events", |b| {
        b.iter_batched(
            || {
                let dir = tempfile::tempdir().unwrap();
                let store = Arc::new(SqliteStore::open(dir.path().join("zf.db")).unwrap());
                let run_id = RunId::new();
                runtime.block_on(async {
                    for seq in 0..100 {
                        store.append(&run_id, &filler_event(seq)).await.unwrap();
                    }
                    store
                        .save(&tool_turn_checkpoint(&run_id, 99))
                        .await
                        .unwrap();
                });
                let runner = Runner::new(
                    Arc::new(FakeModel::new(vec![CompletionResponse::text("resumed")])),
                    ToolRegistry::new(),
                    store.clone(),
                    store,
                    Config {
                        max_steps: 4,
                        workspace_root: dir.path().to_path_buf(),
                    },
                );
                (dir, run_id, runner)
            },
            |(dir, run_id, runner)| {
                let outcome = runtime.block_on(runner.resume(&run_id)).unwrap();
                black_box((dir, outcome.content));
            },
            BatchSize::SmallInput,
        );
    });

    // Fork latency: start a child run off the parent checkpoint.
    group.bench_function("fork_parent_checkpoint", |b| {
        b.iter_batched(
            || {
                let dir = tempfile::tempdir().unwrap();
                let store = Arc::new(SqliteStore::open(dir.path().join("zf.db")).unwrap());
                let parent = RunId::new();
                runtime.block_on(async {
                    for seq in 0..100 {
                        store.append(&parent, &filler_event(seq)).await.unwrap();
                    }
                    store
                        .save(&tool_turn_checkpoint(&parent, 99))
                        .await
                        .unwrap();
                });
                let runner = Runner::new(
                    Arc::new(FakeModel::new(vec![CompletionResponse::text("forked")])),
                    ToolRegistry::new(),
                    store.clone(),
                    store,
                    Config {
                        max_steps: 4,
                        workspace_root: dir.path().to_path_buf(),
                    },
                );
                (dir, parent, runner)
            },
            |(dir, parent, runner)| {
                let outcome = runtime.block_on(runner.fork(&parent)).unwrap();
                black_box((dir, outcome.content));
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

// ---------------------------------------------------------------------------
// redact_payload: throughput of scrubbing a 10KB multi-secret JSON event
// ---------------------------------------------------------------------------

fn secret_heavy_payload() -> serde_json::Value {
    // ~10KB event body sprinkled with every credential class the redactor
    // knows, nested inside arrays and objects to exercise the JSON walk.
    let mut findings = Vec::new();
    for index in 0..12 {
        findings.push(serde_json::json!({
            "file": format!("src/module_{index}.rs"),
            "excerpt": format!(
                "let key = \"sk-proj-abcdefghijklmnopqrstuvwxyz0123{index:02}\"; \
                 let gh = \"ghp_abcdefghijklmnopqrstuvwxyz0123456789\"; \
                 let aws = \"AKIAIOSFODNN7EXAMPLE\"; \
                 header = \"Authorization: Bearer abcdefghijklmnop1234567890\"; \
                 db = \"postgres://admin:s3cr3tpa55@db.internal:5432/app\";"
            ),
            "api_key": "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
            "access_token": concat!("xox", "b-123456789012-abcdefghijklmnop0123"),
            "count": index,
        }));
    }
    let padding = "x".repeat(4_000);
    serde_json::json!({
        "runId": "run-bench",
        "type": "tool_result",
        "findings": findings,
        "notes": format!("scan complete {padding}"),
    })
}

fn redact_payload(c: &mut Criterion) {
    let redactor = Redactor::new();
    let payload = secret_heavy_payload();
    let bytes = serde_json::to_vec(&payload).unwrap().len();

    let mut group = c.benchmark_group("redact_payload");
    group.throughput(criterion::Throughput::Bytes(bytes as u64));
    group.bench_function("redact_10kb_multi_secret_json", |b| {
        b.iter(|| redactor.redact_json(black_box(&payload)));
    });
    group.finish();
}

criterion_group!(
    benches,
    event_serde,
    policy_eval,
    runner_loop,
    policy_ast_eval,
    tool_concurrency,
    sqlite_wal_resume_fork,
    redact_payload
);
criterion_main!(benches);
