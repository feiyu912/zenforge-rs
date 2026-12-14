//! Manager behaviour: summary injection and run recording.

use std::sync::Arc;

use zf_model::{CompletionResponse, FakeModel};

use super::Manager;
use crate::digest::RunSummary;
use crate::distill::ModelDistiller;
use crate::file_store::FileStore;
use crate::scope::Scope;
use crate::store::Store;

#[tokio::test]
async fn record_distills_stores_and_summarizes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FileStore::new(dir.path()));
    let answer = r#"{"memories":[{"text":"use make check","citations":["Makefile"]}]}"#;
    let model = Arc::new(FakeModel::new(vec![
        CompletionResponse::text(answer),
        CompletionResponse::text(answer),
    ]));
    let manager = Manager::new(store.clone())
        .with_distiller(Arc::new(ModelDistiller::new(model)))
        .with_scope(Scope::Project)
        .with_project("/repo/a");

    let summary = RunSummary {
        run_id: "run_1".into(),
        task: "fix the build".into(),
        ..RunSummary::default()
    };
    assert_eq!(manager.record(&summary).await.unwrap(), 1);
    // The same learning discovered twice is one memory.
    assert_eq!(manager.record(&summary).await.unwrap(), 0);

    let injected = manager.summary().await.unwrap();
    assert!(injected.contains("use make check"));
    assert!(injected.contains("(run run_1)"));
    assert_eq!(
        store.list(Scope::Project, "/repo/a").await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn manager_without_store_or_distiller_is_inert() {
    let manager = Manager::empty();
    assert_eq!(manager.summary().await.unwrap(), "");
    assert_eq!(manager.record(&RunSummary::default()).await.unwrap(), 0);
}
