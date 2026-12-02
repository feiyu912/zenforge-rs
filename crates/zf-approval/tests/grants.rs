//! Grant matching: argv prefixes, tool names, and session isolation.

use zf_approval::{ApprovalKind, ApprovalRequest, GrantPattern, GrantStore};
use zf_core::RunId;

fn shell_request(command: &str) -> ApprovalRequest {
    ApprovalRequest::new(
        RunId("run-1".to_owned()),
        ApprovalKind::ShellCommand {
            command: command.to_owned(),
        },
        "shell command requires approval",
    )
}

fn tool_request(name: &str) -> ApprovalRequest {
    ApprovalRequest::new(
        RunId("run-1".to_owned()),
        ApprovalKind::ToolCall {
            name: name.to_owned(),
            args: serde_json::json!({ "path": "README.md" }),
        },
        "tool call requires approval",
    )
}

fn git_status_grant() -> GrantPattern {
    GrantPattern::CommandPrefix(vec!["git".to_owned(), "status".to_owned()])
}

#[test]
fn command_prefix_matches_the_start_of_argv() {
    let store = GrantStore::new();
    store.grant("session-a", git_status_grant());

    assert!(store.is_granted("session-a", &shell_request("git status")));
    assert!(store.is_granted("session-a", &shell_request("git   status  --short")));
}

#[test]
fn command_prefix_requires_a_whole_word_match() {
    let store = GrantStore::new();
    store.grant("session-a", git_status_grant());

    assert!(!store.is_granted("session-a", &shell_request("git statuses")));
    assert!(!store.is_granted("session-a", &shell_request("git")));
    assert!(!store.is_granted("session-a", &shell_request("git checkout status")));
    assert!(!store.is_granted("session-a", &shell_request("sudo git status")));
}

#[test]
fn empty_command_prefix_never_grants() {
    let store = GrantStore::new();
    store.grant("session-a", GrantPattern::CommandPrefix(Vec::new()));

    assert!(!store.is_granted("session-a", &shell_request("git status")));
    assert!(!store.is_granted("session-a", &shell_request("")));
}

#[test]
fn tool_name_grants_match_by_equality() {
    let store = GrantStore::new();
    store.grant("session-a", GrantPattern::ToolName("read_file".to_owned()));

    assert!(store.is_granted("session-a", &tool_request("read_file")));
    assert!(!store.is_granted("session-a", &tool_request("write_file")));
    assert!(!store.is_granted("session-a", &tool_request("read_file_extra")));
}

#[test]
fn grants_are_isolated_per_session() {
    let store = GrantStore::new();
    store.grant("session-a", git_status_grant());

    assert!(store.is_granted("session-a", &shell_request("git status --short")));
    assert!(!store.is_granted("session-b", &shell_request("git status --short")));
}

#[test]
fn a_grant_only_covers_its_own_kind() {
    let commands = GrantStore::new();
    commands.grant("session-a", git_status_grant());
    // A command prefix does not authorize a tool call, even one named like
    // the command.
    assert!(!commands.is_granted("session-a", &tool_request("git status")));
    assert!(!commands.is_granted("session-a", &tool_request("git")));

    let tools = GrantStore::new();
    tools.grant("session-a", GrantPattern::ToolName("git status".to_owned()));
    // A tool-name grant does not authorize a shell command.
    assert!(!tools.is_granted("session-a", &shell_request("git status")));
}

#[test]
fn a_command_prefix_covers_matching_sandbox_escalations() {
    let store = GrantStore::new();
    store.grant("session-a", git_status_grant());

    let escalation = ApprovalRequest::new(
        RunId("run-1".to_owned()),
        ApprovalKind::SandboxEscalation {
            command: "git status --short".to_owned(),
            backend: "seatbelt".to_owned(),
            denial: "sandbox-exec: Operation not permitted".to_owned(),
        },
        "sandboxed command was denied",
    );
    assert!(store.is_granted("session-a", &escalation));
}

#[test]
fn granting_the_same_pattern_twice_keeps_it_working() {
    let store = GrantStore::new();
    store.grant("session-a", git_status_grant());
    store.grant("session-a", git_status_grant());

    assert!(store.is_granted("session-a", &shell_request("git status")));
}
