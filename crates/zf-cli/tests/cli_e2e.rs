use std::process::Command;

#[test]
fn run_then_replay_produces_event_log() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .args(["run", "read hello.txt and finish"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("content: task complete"));
    assert!(stdout.contains("events: 8"));

    let sessions = dir.path().join(".zenforge-rs/sessions");
    let run_dir = std::fs::read_dir(&sessions)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let events_path = run_dir.join("events.jsonl");
    assert!(events_path.exists());
    let text = std::fs::read_to_string(&events_path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 8);
    assert!(lines[0].contains("\"type\":\"run_started\""));
    assert!(lines[3].contains("\"type\":\"tool_call\""));
    assert!(lines[4].contains("\"type\":\"tool_result\""));
    assert!(lines[7].contains("\"type\":\"run_completed\""));

    let run_id = run_dir.file_name().unwrap().to_str().unwrap().to_string();
    let replay = Command::new(bin)
        .args(["replay", &run_id])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(replay.status.success());
    let replay_stdout = String::from_utf8_lossy(&replay.stdout);
    assert!(replay_stdout.contains("tool_call"));
    assert!(replay_stdout.contains("run_completed"));
}

fn field(stdout: &str, key: &str) -> String {
    let prefix = format!("{key}: ");
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("missing `{key}:` line in stdout:\n{stdout}"))
        .to_string()
}

#[test]
fn resume_completed_run_uses_sqlite_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let run = Command::new(bin)
        .args(["run", "read hello.txt and finish", "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let run_stdout = String::from_utf8_lossy(&run.stdout);
    let run_id = field(&run_stdout, "run_id");
    assert!(
        dir.path().join("zfdata/zenforge.db").exists(),
        "run must persist SQLite checkpoints"
    );

    let resume = Command::new(bin)
        .args(["resume", &run_id, "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        resume.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&resume.stderr)
    );
    let resume_stdout = String::from_utf8_lossy(&resume.stdout);
    assert_eq!(field(&resume_stdout, "run_id"), run_id);
    assert_eq!(field(&resume_stdout, "content"), "task complete");
    assert_eq!(field(&resume_stdout, "events"), "8");

    let missing = Command::new(bin)
        .args(["resume", "no-such-run", "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        !missing.status.success(),
        "resuming an unknown run must fail"
    );
}

#[test]
fn fork_starts_new_run_in_its_own_session_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let run = Command::new(bin)
        .args(["run", "read hello.txt and finish"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(run.status.success());
    let parent_id = field(&String::from_utf8_lossy(&run.stdout), "run_id");

    let fork = Command::new(bin)
        .args(["fork", &parent_id])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        fork.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&fork.stderr)
    );
    let fork_stdout = String::from_utf8_lossy(&fork.stdout);
    let fork_id = field(&fork_stdout, "run_id");
    assert_ne!(fork_id, parent_id);
    assert_eq!(field(&fork_stdout, "content"), "fork done");
    assert_eq!(field(&fork_stdout, "events"), "5");

    let sessions = dir.path().join(".zenforge-rs/sessions");
    let fork_events =
        std::fs::read_to_string(sessions.join(&fork_id).join("events.jsonl")).unwrap();
    let fork_lines: Vec<&str> = fork_events.lines().collect();
    assert_eq!(fork_lines.len(), 5);
    assert!(fork_lines[0].contains("\"type\":\"run_started\""));
    assert!(fork_lines[1].contains("\"type\":\"run_forked\""));
    assert!(
        fork_lines[1].contains(&parent_id),
        "lineage must name the parent"
    );
    assert!(fork_lines[4].contains("\"type\":\"run_completed\""));

    let parent_events =
        std::fs::read_to_string(sessions.join(&parent_id).join("events.jsonl")).unwrap();
    assert_eq!(parent_events.lines().count(), 8, "parent log is untouched");
}

#[test]
fn tools_lists_the_builtin_registry() {
    let dir = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .arg("tools")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for name in ["list_dir", "read_file", "shell", "write_file"] {
        let line = format!("{name}: ");
        assert!(stdout.contains(&line), "missing `{line}` in:\n{stdout}");
    }
    assert!(stdout.contains("Run a shell command"));
}

fn latest_run_events(dir: &std::path::Path) -> String {
    let sessions = dir.join(".zenforge-rs/sessions");
    let run_dir = std::fs::read_dir(&sessions)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .max_by_key(|path| std::fs::metadata(path).unwrap().modified().unwrap())
        .expect("at least one run directory");
    std::fs::read_to_string(run_dir.join("events.jsonl")).unwrap()
}

#[test]
fn run_with_a_denying_policy_reports_the_tool_result_as_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    // An empty rule set denies every tool and command.
    std::fs::write(dir.path().join("deny.json"), r#"{"rules": []}"#).unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .args(["run", "read hello.txt", "--policy", "deny.json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    // The denial is visible to the model, so the scripted run still completes.
    assert!(stdout.contains("content: task complete"));

    let events = latest_run_events(dir.path());
    let tool_result = events
        .lines()
        .find(|line| line.contains("\"type\":\"tool_result\""))
        .expect("a tool result");
    assert!(tool_result.contains("\"is_error\":true"), "{tool_result}");
    assert!(tool_result.contains("denied by policy"), "{tool_result}");
}

#[test]
fn policy_check_prints_the_evaluation_as_json() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("policy.json"),
        r#"{"rules": [{"decision": "allow", "match": {"command_prefix": ["git", "status"]}}]}"#,
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let allowed = Command::new(bin)
        .args([
            "policy-check",
            "--policy",
            "policy.json",
            "git",
            "status",
            "--short",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(allowed.status.success());
    let stdout = String::from_utf8_lossy(&allowed.stdout);
    assert!(stdout.contains("\"decision\": \"allow\""), "{stdout}");
    assert!(stdout.contains("\"matched_rule_index\": 0"), "{stdout}");

    let denied = Command::new(bin)
        .args(["policy-check", "--policy", "policy.json", "git", "push"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(denied.status.success());
    let stdout = String::from_utf8_lossy(&denied.stdout);
    assert!(stdout.contains("\"decision\": \"deny\""), "{stdout}");
}

#[test]
fn run_with_skills_puts_the_rendered_block_in_the_model_request() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let skill_dir = dir.path().join("skills/demo");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\ndescription: A demo skill\n---\nFollow the demo instructions.\n",
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .args(["run", "read hello.txt and finish", "--skills", "skills"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let events = latest_run_events(dir.path());
    let request = events
        .lines()
        .find(|line| line.contains("\"type\":\"model_request\""))
        .expect("a model request must be recorded");
    assert!(request.contains("demo-skill"), "{request}");
    assert!(
        request.contains("Follow the demo instructions."),
        "{request}"
    );
}

#[test]
fn run_with_streaming_records_a_delta_between_request_and_response() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .args(["run", "read hello.txt and finish", "--streaming"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("content: task complete"), "{stdout}");

    let events = latest_run_events(dir.path());
    let lines: Vec<&str> = events.lines().collect();
    // The fake model answers with its whole content as one delta, so the final
    // turn must read request, delta, response in that order.
    let delta = lines
        .iter()
        .position(|line| {
            line.contains("\"type\":\"model_delta\"") && line.contains("task complete")
        })
        .expect("the streamed turn must record its delta");
    assert!(delta > 0, "a delta always follows its request");
    assert!(
        lines[delta - 1].contains("\"type\":\"model_request\""),
        "delta at {delta} must follow the request: {}",
        lines[delta - 1]
    );
    assert!(
        lines[delta + 1].contains("\"type\":\"model_response\""),
        "delta at {delta} must precede the response: {}",
        lines[delta + 1]
    );
}

#[test]
fn run_help_advertises_the_wiring_flags() {
    let dir = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .args(["run", "--help"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for flag in ["--skills", "--streaming", "--subagents", "--mcp"] {
        assert!(stdout.contains(flag), "missing {flag} in:\n{stdout}");
    }
}

#[test]
fn workflow_runs_a_definition_on_the_builtin_tools() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    std::fs::write(
        dir.path().join("flow.json"),
        r#"{
            "name": "read-hello",
            "steps": [
                {"id": "load", "tool": "read_file", "args": {"path": "hello.txt"}},
                {"id": "list", "tool": "list_dir", "args": {}, "depends_on": ["load"]}
            ]
        }"#,
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .args(["workflow", "flow.json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("load: completed"), "{stdout}");
    assert!(stdout.contains("list: completed"), "{stdout}");
    assert!(stdout.contains("workflow: completed"), "{stdout}");
}

#[test]
fn checkpoints_lists_history_and_rewind_branches_a_new_run() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let run = Command::new(bin)
        .args(["run", "read hello.txt and finish", "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let run_id = field(&String::from_utf8_lossy(&run.stdout), "run_id");

    let listing = Command::new(bin)
        .args(["checkpoints", &run_id, "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        listing.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let listing_stdout = String::from_utf8_lossy(&listing.stdout);
    // The first line is `seq N state messages=M`; take its seq as the rewind
    // target.
    let seq = listing_stdout
        .lines()
        .find_map(|line| line.strip_prefix("seq "))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no checkpoint rows in:\n{listing_stdout}"));

    let rewind = Command::new(bin)
        .args(["rewind", &run_id, "--seq", seq, "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        rewind.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rewind.stderr)
    );
    let rewind_stdout = String::from_utf8_lossy(&rewind.stdout);
    assert!(rewind_stdout.contains(&format!("source: {run_id}@{seq}")));
    let branch_id = field(&rewind_stdout, "run_id");
    assert_ne!(branch_id, run_id, "a rewind starts a new run");
    assert_eq!(field(&rewind_stdout, "content"), "rewind done");
}

#[test]
fn rewinding_an_unknown_seq_fails() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let run = Command::new(bin)
        .args(["run", "read hello.txt and finish", "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(run.status.success());
    let run_id = field(&String::from_utf8_lossy(&run.stdout), "run_id");

    let rewind = Command::new(bin)
        .args(["rewind", &run_id, "--seq", "9999", "--data-dir", "zfdata"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!rewind.status.success(), "an unknown seq must fail");
    assert!(
        String::from_utf8_lossy(&rewind.stderr).contains("no checkpoint at seq 9999"),
        "stderr: {}",
        String::from_utf8_lossy(&rewind.stderr)
    );
}

#[test]
fn commands_lists_and_expands_custom_slash_commands() {
    let dir = tempfile::tempdir().unwrap();
    let command_dir = dir.path().join(".zenforge/commands");
    std::fs::create_dir_all(&command_dir).unwrap();
    std::fs::write(
        command_dir.join("review.md"),
        "---\ndescription: Review the change\nargument-hint: <path>\n---\nReview $ARGUMENTS now.",
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let listing = Command::new(bin)
        .args(["commands"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        listing.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&listing.stderr)
    );
    assert!(String::from_utf8_lossy(&listing.stdout).contains("/review"));

    let expanded = Command::new(bin)
        .args(["commands", "review", "src/lib.rs"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(expanded.status.success());
    assert_eq!(
        String::from_utf8_lossy(&expanded.stdout).trim(),
        "Review src/lib.rs now."
    );
}

#[test]
fn memory_lists_seeded_entries_with_a_query_filter() {
    let dir = tempfile::tempdir().unwrap();
    let memory_dir = dir.path().join("mem");
    std::fs::create_dir_all(&memory_dir).unwrap();
    // The raw store is plain markdown; seed two user memories in its format.
    std::fs::write(
        memory_dir.join("raw_memories.md"),
        "## mem_aaaaaaaaaaaaaaaa\n- scope: user\n- text: Always run tests offline\n\
         \n## mem_bbbbbbbbbbbbbbbb\n- scope: user\n- text: Prefer rustls\n",
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let all = Command::new(bin)
        .args(["memory", "--dir", "mem"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        all.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&all.stderr)
    );
    let all_stdout = String::from_utf8_lossy(&all.stdout);
    assert!(
        all_stdout.contains("Always run tests offline"),
        "{all_stdout}"
    );
    assert!(all_stdout.contains("Prefer rustls"), "{all_stdout}");

    let filtered = Command::new(bin)
        .args(["memory", "--dir", "mem", "--query", "rustls"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(filtered.status.success());
    let filtered_stdout = String::from_utf8_lossy(&filtered.stdout);
    assert!(
        filtered_stdout.contains("Prefer rustls"),
        "{filtered_stdout}"
    );
    assert!(
        !filtered_stdout.contains("Always run tests offline"),
        "{filtered_stdout}"
    );
}

#[test]
fn review_reports_no_changes_for_a_clean_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.name", "ZenForge Test"]);
    run_git(&["config", "user.email", "test@zenforge.local"]);
    let commit = run_git(&["commit", "--allow-empty", "-q", "-m", "init"]);
    assert!(
        commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
    let bin = env!("CARGO_BIN_EXE_zenforge-rs");

    let output = Command::new(bin)
        .args(["review"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("no workspace changes to review"),
        "{stdout}"
    );
    assert!(stdout.contains("decision: comment"), "{stdout}");
}
