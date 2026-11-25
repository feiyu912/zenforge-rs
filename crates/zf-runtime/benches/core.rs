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

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use zf_core::{Config, Event, EventRecord, ToolCall};
use zf_model::{CompletionResponse, FakeModel};
use zf_policy::{Decision, Policy, Rule, RuleMatch, RuleSet};
use zf_runtime::Runner;
use zf_store::{JsonlEventLog, MemoryCheckpointStore};
use zf_tools::{ReadFileTool, ToolRegistry};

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

criterion_group!(benches, event_serde, policy_eval, runner_loop);
criterion_main!(benches);
