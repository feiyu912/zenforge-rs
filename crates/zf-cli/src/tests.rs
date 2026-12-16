use std::sync::Arc;

use zf_core::Config;
use zf_memory::{Entry, Scope, Store};
use zf_model::{CompletionResponse, FakeModel};
use zf_review::Decision;
use zf_runtime::Runner;
use zf_store::{JsonlEventLog, SqliteStore};
use zf_tools::ToolRegistry;

use super::*;

fn write_command(dir: &Path, relative: &str, contents: &str) {
    let path = dir.join(".zenforge/commands").join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

#[test]
fn list_commands_merges_workspace_over_user_and_expands() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write_command(
        workspace.path(),
        "review.md",
        "---\ndescription: Review changes\nargument-hint: <path>\n---\nReview $ARGUMENTS please.",
    );
    write_command(
        home.path(),
        "review.md",
        "---\ndescription: Personal review\n---\nPersonal review of $ARGUMENTS.",
    );
    write_command(
        home.path(),
        "notes.md",
        "---\ndescription: Take notes\n---\nWrite notes about $ARGUMENTS.",
    );

    let listing = list_commands(workspace.path(), Some(home.path())).unwrap();
    assert!(listing.contains("/review"), "{listing}");
    assert!(listing.contains("Review changes"), "{listing}");
    assert!(listing.contains("/notes"), "{listing}");

    // Workspace definitions shadow user ones of the same name.
    let expanded =
        expand_command(workspace.path(), Some(home.path()), "review", "src/lib.rs").unwrap();
    assert_eq!(expanded, "Review src/lib.rs please.");
}

#[test]
fn expanding_an_unknown_command_is_an_error() {
    let workspace = tempfile::tempdir().unwrap();
    let error = expand_command(workspace.path(), None, "missing", "").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no custom command named `missing`")
    );
}

#[tokio::test]
async fn review_workspace_reports_no_changes_without_a_model_call() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    git(&["commit", "--allow-empty", "-q", "-m", "init"]);

    // `FakeModel` with an empty script fails if called.
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![]));
    let outcome = review_workspace(dir.path(), model, "check").await.unwrap();
    assert_eq!(outcome.decision, Decision::Comment);
    assert!(outcome.report.contains("no workspace changes"));
}

#[tokio::test]
async fn review_workspace_feeds_the_diff_to_the_reviewer() {
    let dir = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "t@example.com"]);
    run_git(&["config", "user.name", "t"]);
    std::fs::write(dir.path().join("a.txt"), "before\n").unwrap();
    run_git(&["add", "a.txt"]);
    run_git(&["commit", "-q", "-m", "seed"]);
    std::fs::write(dir.path().join("a.txt"), "after\n").unwrap();

    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![CompletionResponse::text(
        r#"{"decision":"request_changes","summary":"leak","findings":[{"severity":"high","path":"a.txt","issue":"oops","suggestion":"fix"}]}"#,
    )]));
    let outcome = review_workspace(dir.path(), model, "review the diff")
        .await
        .unwrap();
    assert_eq!(outcome.decision, Decision::RequestChanges);
    assert!(outcome.report.contains("a.txt"), "{}", outcome.report);
    assert!(outcome.report.contains("oops"), "{}", outcome.report);
}

#[tokio::test]
async fn memory_list_and_search_filter_by_text_and_tags() {
    let dir = tempfile::tempdir().unwrap();
    let store = memory_store(dir.path());
    let first = Entry {
        id: zf_memory::id(Scope::User, "", "Always run tests offline"),
        tags: vec!["cargo".into()],
        ..Entry::new(Scope::User, "Always run tests offline")
    };
    let second = Entry {
        id: zf_memory::id(Scope::User, "", "Prefer rustls"),
        ..Entry::new(Scope::User, "Prefer rustls")
    };

    let saved = store
        .append(vec![first.clone(), second.clone()])
        .await
        .unwrap();
    assert_eq!(saved, 2);

    let all = list_memories(&store, Scope::User, "").await.unwrap();
    assert_eq!(all.len(), 2);

    let by_text = search_memories(&store, Scope::User, "", "rustls")
        .await
        .unwrap();
    assert_eq!(by_text.len(), 1);
    assert_eq!(by_text[0].text, "Prefer rustls");

    let by_tag = search_memories(&store, Scope::User, "", "cargo")
        .await
        .unwrap();
    assert_eq!(by_tag.len(), 1);
    assert_eq!(by_tag[0].text, "Always run tests offline");
}

#[tokio::test]
async fn checkpoints_list_and_rewind_continue_as_a_new_run() {
    let dir = tempfile::tempdir().unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let config = Config {
        max_steps: 4,
        workspace_root: dir.path().to_path_buf(),
    };

    // The parent run shares one SQLite store with the inspection below, so the
    // rewind reads exactly the history the parent wrote.
    let store = Arc::new(SqliteStore::open(dir.path().join("zf.db")).unwrap());
    let model: Arc<dyn ModelClient> = Arc::new(FakeModel::new(vec![CompletionResponse::text(
        "parent done",
    )]));
    let runner = Runner::new(
        model,
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log.clone(),
        store.clone(),
        config.clone(),
    );
    let outcome = runner.run("do the thing").await.unwrap();
    let run_id = outcome.run_id.0.clone();

    let rows = list_checkpoints(&store, &run_id).await.unwrap();
    assert!(!rows.is_empty(), "the run must leave checkpoint history");
    let first_seq = rows.iter().map(|row| row.seq).min().unwrap();

    // Rewind from the earliest checkpoint over the same shared store.
    let rewind_model: Arc<dyn ModelClient> =
        Arc::new(FakeModel::new(vec![CompletionResponse::text("rewound")]));
    let rewind_runner = Runner::new(
        rewind_model,
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log,
        store.clone(),
        config,
    );
    let branch = rewind_run(&rewind_runner, &store, &run_id, first_seq)
        .await
        .unwrap();
    assert_ne!(branch.run_id.0, run_id, "a rewind starts a new run");
    assert_eq!(branch.content, "rewound");

    // A seq that was never recorded is rejected rather than guessed.
    let missing = match rewind_run(&rewind_runner, &store, &run_id, 9_999).await {
        Ok(_) => panic!("an unknown seq must not rewind"),
        Err(error) => error,
    };
    assert!(missing.to_string().contains("no checkpoint at seq 9999"));
}
