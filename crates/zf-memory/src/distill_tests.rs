//! Identity determinism and the model-backed distillation path.

use std::sync::Arc;

use zf_model::{CompletionResponse, FakeModel};

use super::{Distiller, ModelDistiller, id};
use crate::digest::RunSummary;
use crate::scope::Scope;

#[test]
fn id_is_deterministic_and_normalized() {
    let first = id(Scope::User, "", "Run  tests\nwith make check");
    let again = id(Scope::User, "", "run tests with make check");
    assert_eq!(first, again);
    assert!(first.starts_with("mem_"));
    assert_eq!(first.len(), 20, "mem_ plus sixteen hex characters");

    assert_ne!(first, id(Scope::Project, "", "run tests with make check"));
    assert_ne!(
        first,
        id(Scope::Project, "/repo/a", "run tests with make check")
    );
}

#[tokio::test]
async fn model_distiller_parses_a_fenced_answer_and_honours_its_caps() {
    let answer = "```json\n{\"memories\":[{\"text\":\"use make check\",\"tags\":[\" ci \"],\"citations\":[\"Makefile\"]},{\"text\":\"   \"},{\"text\":\"second\"},{\"text\":\"third\"}]}\n```";
    let model = Arc::new(FakeModel::new(vec![CompletionResponse::text(answer)]));
    let distiller = ModelDistiller::new(model)
        .with_max_entries(2)
        .with_label("test-distiller");
    let summary = RunSummary {
        task: "fix the build".into(),
        ..RunSummary::default()
    };

    let entries = distiller.distill(&summary).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].text, "use make check");
    assert_eq!(entries[0].tags, vec!["ci"]);
    assert_eq!(entries[0].citations, vec!["Makefile"]);
    assert_eq!(entries[0].source, "test-distiller");
    assert_eq!(entries[1].text, "second");
    assert_eq!(distiller.name(), "test-distiller");
}

#[tokio::test]
async fn model_distiller_reports_invalid_answers() {
    let model = Arc::new(FakeModel::new(vec![CompletionResponse::text(
        "no json here",
    )]));
    let distiller = ModelDistiller::new(model);
    let err = distiller.distill(&RunSummary::default()).await.unwrap_err();
    assert!(err.to_string().contains("no JSON object"));
}
