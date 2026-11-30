//! Runner integration: automatic pressure compaction, overflow recovery,
//! and usage aggregation.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use zf_compaction::{
    Compactor, Config as CompactionConfig, Policy, SUMMARY_PREFIX, SummarizeRequest, Summarizer,
    Summary,
};
use zf_core::{Config, Event, Result, RunId, TokenUsage, ZfError};
use zf_model::{CompletionRequest, CompletionResponse, FakeModel, ModelClient};
use zf_runtime::Runner;
use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
use zf_tools::{ReadFileTool, ToolRegistry};

struct FixedSummarizer {
    text: &'static str,
}

#[async_trait]
impl Summarizer for FixedSummarizer {
    async fn summarize(&self, _request: &SummarizeRequest) -> zf_compaction::Result<Summary> {
        Ok(Summary {
            text: self.text.into(),
            model: "fixed-summarizer".into(),
            usage: TokenUsage::new(2, 1, 0),
            max_tokens: 0,
        })
    }
}

fn compactor(case: CompactionCase) -> Arc<Compactor> {
    let policy = match case {
        CompactionCase::Pressure => Policy {
            context_window: 10,
            ..Policy::default()
        },
        CompactionCase::OverflowOnly => Policy::default(),
    };
    Arc::new(
        Compactor::new(CompactionConfig {
            policy,
            summarizer: Some(Arc::new(FixedSummarizer { text: "summary" })),
            estimator: None,
        })
        .unwrap(),
    )
}

#[derive(Clone, Copy)]
enum CompactionCase {
    Pressure,
    OverflowOnly,
}

fn runner(
    dir: &std::path::Path,
    model: Arc<dyn ModelClient>,
    event_log: Arc<JsonlEventLog>,
    compactor: Option<Arc<Compactor>>,
    tools: ToolRegistry,
) -> Runner {
    let runner = Runner::new(
        model,
        tools,
        event_log,
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 4,
            workspace_root: dir.to_path_buf(),
        },
    );
    match compactor {
        Some(compactor) => runner.with_compaction(compactor),
        None => runner,
    }
}

#[tokio::test]
async fn pressure_compacts_before_the_first_model_call() {
    let dir = tempfile::tempdir().unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let model = Arc::new(FakeModel::new(vec![
        CompletionResponse::text("done").with_usage(TokenUsage::new(3, 2, 0)),
    ]));
    let runner = runner(
        dir.path(),
        model,
        event_log.clone(),
        Some(compactor(CompactionCase::Pressure)),
        ToolRegistry::new(),
    )
    // A realistically sized system prompt makes the shadowed range larger
    // than the replacement summary, so the compaction reduces the context.
    .with_system_prompt("x".repeat(2000));

    let outcome = runner.run("do work").await.unwrap();
    assert_eq!(outcome.content, "done");
    assert_eq!(outcome.usage, TokenUsage::new(3, 2, 0));

    let events = event_log.read_all(&outcome.run_id).await.unwrap();
    let types: Vec<&str> = events.iter().map(|event| event.event.type_name()).collect();
    assert_eq!(
        types,
        vec![
            "run_started",
            "context_compacted",
            "model_request",
            "model_response",
            "run_completed"
        ]
    );

    match &events[1].event {
        Event::ContextCompacted {
            reason,
            step,
            shadowed_messages,
            tokens_before,
            tokens_after,
            ..
        } => {
            assert_eq!(reason, "pressure");
            assert_eq!(*step, 0u32);
            assert!(*shadowed_messages >= 1usize);
            assert!(tokens_after < tokens_before);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    match &events[2].event {
        Event::ModelRequest { messages } => {
            assert!(
                messages[0].content.starts_with(SUMMARY_PREFIX),
                "the compacted history must lead with the summary"
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

struct OverflowOnce {
    calls: AtomicU32,
}

#[async_trait]
impl ModelClient for OverflowOnce {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(ZfError::Model(
                "openai returned HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\",\
                 \"message\":\"maximum context length is 8192 tokens\"}}"
                    .into(),
            ));
        }
        Ok(CompletionResponse::text("recovered").with_usage(TokenUsage::new(4, 3, 1)))
    }
}

#[tokio::test]
async fn overflow_compacts_and_retries_the_same_step() {
    let dir = tempfile::tempdir().unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = runner(
        dir.path(),
        Arc::new(OverflowOnce {
            calls: AtomicU32::new(0),
        }),
        event_log.clone(),
        Some(compactor(CompactionCase::OverflowOnly)),
        ToolRegistry::new(),
    )
    .with_system_prompt("x".repeat(2000));

    let outcome = runner.run("do a lot of work").await.unwrap();
    assert_eq!(outcome.content, "recovered");
    assert_eq!(outcome.usage, TokenUsage::new(4, 3, 1));

    let events = event_log.read_all(&outcome.run_id).await.unwrap();
    let types: Vec<&str> = events.iter().map(|event| event.event.type_name()).collect();
    assert_eq!(
        types,
        vec![
            "run_started",
            "model_request",
            "context_compacted",
            "model_request",
            "model_response",
            "run_completed"
        ],
        "recovery must not record a failed run"
    );

    match &events[2].event {
        Event::ContextCompacted { reason, .. } => assert_eq!(reason, "overflow"),
        other => panic!("unexpected event: {other:?}"),
    }
    match &events[3].event {
        Event::ModelRequest { messages } => {
            assert!(messages[0].content.starts_with(SUMMARY_PREFIX));
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

struct AlwaysOverflow;

#[async_trait]
impl ModelClient for AlwaysOverflow {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
        Err(ZfError::Model(
            "anthropic returned HTTP 413: prompt is too long".into(),
        ))
    }
}

#[tokio::test]
async fn overflow_without_a_compactor_fails_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = runner(
        dir.path(),
        Arc::new(AlwaysOverflow),
        event_log.clone(),
        None,
        ToolRegistry::new(),
    );
    let run_id = RunId::new();
    assert!(runner.run_with_id(run_id.clone(), "boom").await.is_err());

    let events = event_log.read_all(&run_id).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.event.type_name(), "run_failed");
    assert!(
        events
            .iter()
            .all(|event| !matches!(event.event, Event::ContextCompacted { .. })),
        "no compaction may run without a compactor"
    );
}

#[tokio::test]
async fn overflow_recovery_is_bounded_by_the_policy() {
    let dir = tempfile::tempdir().unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = runner(
        dir.path(),
        Arc::new(AlwaysOverflow),
        event_log.clone(),
        Some(compactor(CompactionCase::OverflowOnly)),
        ToolRegistry::new(),
    )
    .with_system_prompt("x".repeat(2000));
    let run_id = RunId::new();
    assert!(runner.run_with_id(run_id.clone(), "boom").await.is_err());

    let events = event_log.read_all(&run_id).await.unwrap();
    let compacted = events
        .iter()
        .filter(|event| matches!(event.event, Event::ContextCompacted { .. }))
        .count();
    assert_eq!(compacted, 1, "the default policy allows one recovery");
    assert_eq!(events.last().unwrap().event.type_name(), "run_failed");
}

#[tokio::test]
async fn usage_is_aggregated_across_tool_steps() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));

    let model = Arc::new(FakeModel::new(vec![
        CompletionResponse::with_tool_calls(
            "",
            vec![zf_core::ToolCall {
                call_id: "call-1".into(),
                name: "read_file".into(),
                args: serde_json::json!({"path": "hello.txt"}),
            }],
        )
        .with_usage(TokenUsage::new(10, 5, 2)),
        CompletionResponse::text("all done").with_usage(TokenUsage::new(7, 3, 0)),
    ]));

    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(ReadFileTool::new(dir.path()).unwrap()));
    let runner = runner(dir.path(), model, event_log.clone(), None, tools);

    let outcome = runner.run("read hello.txt").await.unwrap();
    assert_eq!(outcome.content, "all done");
    assert_eq!(outcome.usage, TokenUsage::new(17, 8, 2));

    let responses: Vec<TokenUsage> = event_log
        .read_all(&outcome.run_id)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.event {
            Event::ModelResponse { usage, .. } => usage,
            _ => None,
        })
        .collect();
    assert_eq!(
        responses,
        vec![TokenUsage::new(10, 5, 2), TokenUsage::new(7, 3, 0)]
    );
}
