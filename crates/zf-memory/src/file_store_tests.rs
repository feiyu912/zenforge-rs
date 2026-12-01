//! File store behaviour: dedupe, scope filtering and persistence.

use super::FileStore;
use crate::distill::id;
use crate::entry::Entry;
use crate::scope::Scope;
use crate::store::{HEADER_LINE, RAW_FILE_NAME, Store};

fn entry(scope: Scope, project: &str, text: &str) -> Entry {
    Entry {
        id: id(scope, project, text),
        project: project.to_string(),
        ..Entry::new(scope, text)
    }
}

#[tokio::test]
async fn append_dedupes_empty_entries_and_renders_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let first = entry(Scope::User, "", "the repo runs tests with make check");
    assert_eq!(store.append(vec![first.clone()]).await.unwrap(), 1);

    let mut duplicate = first.clone();
    duplicate.run_id = "run_2".into();
    assert_eq!(store.append(vec![duplicate]).await.unwrap(), 0);

    let empty = Entry {
        id: "mem_empty".into(),
        text: "   ".into(),
        ..Entry::new(Scope::User, "")
    };
    assert_eq!(store.append(vec![empty]).await.unwrap(), 0);

    let summary = store.summary("").await.unwrap();
    assert!(summary.starts_with(HEADER_LINE));
    assert!(summary.contains("the repo runs tests with make check"));
    assert_eq!(store.list(Scope::User, "").await.unwrap().len(), 1);
}

#[tokio::test]
async fn raw_file_persists_across_stores_and_filters_by_scope() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    store
        .append(vec![
            entry(Scope::User, "", "user-level fact"),
            entry(Scope::Project, "/repo/a", "project fact for a"),
            entry(Scope::Project, "/repo/b", "project fact for b"),
        ])
        .await
        .unwrap();
    drop(store);

    let reopened = FileStore::new(dir.path());
    let visible = reopened.list(Scope::Project, "/repo/a").await.unwrap();
    let texts: Vec<&str> = visible.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(texts.len(), 2);
    assert!(texts.contains(&"user-level fact"));
    assert!(texts.contains(&"project fact for a"));
    assert!(!texts.contains(&"project fact for b"));

    let raw = std::fs::read_to_string(dir.path().join(RAW_FILE_NAME)).unwrap();
    assert_eq!(raw.matches("## mem_").count(), 3);
}

#[tokio::test]
async fn summary_respects_its_byte_budget() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path()).with_summary_bytes(300);
    for index in 0..12 {
        let text = format!("{} memory {index}", "long text ".repeat(4));
        let entry = Entry {
            id: format!("mem_{index:02}"),
            created_at: chrono::DateTime::from_timestamp(index, 0).unwrap(),
            ..Entry::new(Scope::User, text)
        };
        store.append(vec![entry]).await.unwrap();
    }
    let summary = store.summary("").await.unwrap();
    assert!(summary.len() <= 300);
    assert!(summary.starts_with(HEADER_LINE));
}
