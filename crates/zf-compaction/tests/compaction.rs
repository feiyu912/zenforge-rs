//! End-to-end compaction through the built-in model summarizer.

use std::sync::Arc;

use zf_compaction::{
    CompactRequest, Compactor, Config, Estimator, HeuristicEstimator, ModelSummarizer, Policy,
    Reason, SUMMARY_PREFIX,
};
use zf_core::{Message, TokenUsage};
use zf_model::{CompletionResponse, FakeModel};

fn pressure_policy() -> Policy {
    Policy {
        context_window: 1000,
        retain_tokens: 40,
        prune: zf_compaction::PrunePolicy {
            enabled: true,
            threshold_chars: 100,
            head_chars: 20,
            tail_chars: 10,
        },
        ..Policy::default()
    }
}

#[tokio::test]
async fn pressure_compaction_end_to_end_replaces_old_history() {
    let model = Arc::new(FakeModel::new(vec![
        CompletionResponse::text("handoff: step one done").with_usage(TokenUsage::new(9, 4, 2)),
    ]));
    let summarizer = Arc::new(ModelSummarizer::new(model).with_name("cheap-model"));
    let compactor = Compactor::new(Config {
        policy: pressure_policy(),
        summarizer: Some(summarizer),
        estimator: None,
    })
    .unwrap();

    let messages = vec![
        Message::user("original task"),
        Message::assistant_with_tool_calls(
            "working",
            vec![zf_core::ToolCall {
                call_id: "call_1".into(),
                name: "shell".into(),
                args: serde_json::json!({"command": "ls"}),
            }],
        ),
        Message::tool_result("call_1", "x".repeat(400), false),
        Message::assistant(format!("recent {}", "y".repeat(60))),
    ];

    let result = compactor
        .compact(CompactRequest {
            id: None,
            run_id: "run-e2e".into(),
            run_input: "original task".into(),
            step: 2,
            reason: Reason::Pressure,
            messages: messages.clone(),
        })
        .await
        .unwrap();

    assert!(result.messages[0].content.starts_with(SUMMARY_PREFIX));
    assert!(
        result.messages[0]
            .content
            .contains("handoff: step one done")
    );
    assert_eq!(result.record.summarizer_model, "cheap-model");
    assert_eq!(result.record.summary_usage, TokenUsage::new(9, 4, 2));
    assert_eq!(result.record.reason, "pressure");
    assert!(result.tokens_after < result.tokens_before);
    assert_eq!(
        result.messages.last().unwrap().content,
        messages.last().unwrap().content
    );
}

#[test]
fn pressure_evaluate_reports_the_threshold_crossing() {
    let compactor = Compactor::new(Config {
        policy: Policy {
            context_window: 100,
            ..Policy::default()
        },
        summarizer: Some(Arc::new(ModelSummarizer::new(Arc::new(FakeModel::new(
            vec![],
        ))))),
        estimator: None,
    })
    .unwrap();

    let estimator = HeuristicEstimator::new();
    let small = compactor.evaluate(0, &[], &[Message::user("a".repeat(40))]);
    assert!(!small.should_compact);
    assert_eq!(small.window_tokens, 100);

    let big = compactor.evaluate(10, &[], &[Message::user("a".repeat(4000))]);
    assert!(big.should_compact);
    assert!(big.ratio > 0.0);
    assert_eq!(
        big.messages_tokens,
        estimator.estimate_messages(&[Message::user("a".repeat(4000))])
    );
}
