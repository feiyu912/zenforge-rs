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
    assert!(fork_lines[1].contains("\"type\":\"run_resumed\""));
    assert!(fork_lines[4].contains("\"type\":\"run_completed\""));

    let parent_events =
        std::fs::read_to_string(sessions.join(&parent_id).join("events.jsonl")).unwrap();
    assert_eq!(parent_events.lines().count(), 8, "parent log is untouched");
}
