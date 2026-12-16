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

#[tokio::test]
async fn save_deduped_avoids_duplicates_and_merges_tags() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let task = Entry {
        scope: Scope::User,
        tags: vec!["ci".into()],
        source: "agent".into(),
        ..Entry::new(Scope::User, "Always run tests offline")
    };
    let (id, created) = store.save_deduped(task).await.unwrap();
    assert!(created);
    assert!(id.starts_with("mem_"));

    // Same text with different case/whitespace and an extra tag: refreshed
    // in place, no duplicate block, tags merged.
    let repeat = Entry {
        scope: Scope::User,
        tags: vec!["ci".into(), "testing".into()],
        source: "agent".into(),
        ..Entry::new(Scope::User, "  always   RUN tests\noffline ")
    };
    let (repeat_id, created) = store.save_deduped(repeat).await.unwrap();
    assert_eq!(repeat_id, id);
    assert!(!created);

    let stored = store.list(Scope::User, "").await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].tags,
        vec!["ci".to_string(), "testing".to_string()]
    );
    let raw = std::fs::read_to_string(dir.path().join(RAW_FILE_NAME)).unwrap();
    assert_eq!(raw.matches("## mem_").count(), 1);

    // Same text in a different scope is a distinct memory.
    let project = Entry {
        scope: Scope::Project,
        project: "/repo/a".into(),
        ..Entry::new(Scope::Project, "always run tests offline")
    };
    let (project_id, created) = store.save_deduped(project).await.unwrap();
    assert!(created);
    assert_ne!(project_id, id);
    assert_eq!(
        store.list(Scope::Project, "/repo/a").await.unwrap().len(),
        2
    );
}

#[tokio::test]
async fn delete_removes_entry_from_disk_and_updates_summary() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let (first, _) = store
        .save_deduped(Entry::new(Scope::User, "first memory"))
        .await
        .unwrap();
    let (second, _) = store
        .save_deduped(Entry::new(Scope::User, "second memory"))
        .await
        .unwrap();

    assert!(store.delete(&first).await.unwrap());
    assert!(!store.delete(&first).await.unwrap());

    let remaining = store.list(Scope::User, "").await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, second);
    let raw = std::fs::read_to_string(dir.path().join(RAW_FILE_NAME)).unwrap();
    assert!(!raw.contains("first memory"), "{raw}");
    assert!(raw.contains("second memory"), "{raw}");
    let summary = store.summary("").await.unwrap();
    assert!(!summary.contains("first memory"), "{summary}");
    assert!(summary.contains("second memory"), "{summary}");
}
