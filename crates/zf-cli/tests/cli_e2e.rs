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
