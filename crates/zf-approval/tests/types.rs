//! Serialized shapes of the approval types.

use serde_json::json;
use uuid::Uuid;
use zf_approval::{ApprovalKind, ApprovalRequest, Approver, Decision, GrantPattern};
use zf_core::RunId;

#[test]
fn approval_kind_serializes_with_a_snake_case_tag() {
    let shell = ApprovalKind::ShellCommand {
        command: "git push".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&shell).unwrap(),
        json!({ "type": "shell_command", "command": "git push" })
    );
    assert_eq!(
        serde_json::from_value::<ApprovalKind>(
            json!({ "type": "shell_command", "command": "git push" })
        )
        .unwrap(),
        shell
    );

    let tool = ApprovalKind::ToolCall {
        name: "read_file".to_owned(),
        args: json!({ "path": "README.md" }),
    };
    assert_eq!(
        serde_json::to_value(&tool).unwrap(),
        json!({ "type": "tool_call", "name": "read_file", "args": { "path": "README.md" } })
    );
    assert_eq!(
        serde_json::from_value::<ApprovalKind>(serde_json::to_value(&tool).unwrap()).unwrap(),
        tool
    );

    let escalation = ApprovalKind::SandboxEscalation {
        command: "touch /etc/x".to_owned(),
        backend: "seatbelt".to_owned(),
        denial: "sandbox-exec: Operation not permitted".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&escalation).unwrap(),
        json!({
            "type": "sandbox_escalation",
            "command": "touch /etc/x",
            "backend": "seatbelt",
            "denial": "sandbox-exec: Operation not permitted",
        })
    );
    assert_eq!(
        serde_json::from_value::<ApprovalKind>(serde_json::to_value(&escalation).unwrap()).unwrap(),
        escalation
    );
}

#[test]
fn decision_serializes_with_a_snake_case_tag() {
    assert_eq!(
        serde_json::to_value(Decision::Approved).unwrap(),
        json!({ "decision": "approved" })
    );
    assert_eq!(
        serde_json::to_value(Decision::ApprovedForSession).unwrap(),
        json!({ "decision": "approved_for_session" })
    );

    let denied = Decision::Denied {
        reason: "destructive command".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&denied).unwrap(),
        json!({ "decision": "denied", "reason": "destructive command" })
    );
    assert_eq!(
        serde_json::from_value::<Decision>(serde_json::to_value(&denied).unwrap()).unwrap(),
        denied
    );
}

#[test]
fn approvers_serialize_as_tagged_alternatives() {
    assert_eq!(serde_json::to_value(Approver::User).unwrap(), json!("user"));
    assert_eq!(
        serde_json::to_value(Approver::AutoRule("read-only-git".to_owned())).unwrap(),
        json!({ "auto_rule": "read-only-git" })
    );

    let rule = Approver::AutoRule("read-only-git".to_owned());
    assert_eq!(
        serde_json::from_value::<Approver>(serde_json::to_value(&rule).unwrap()).unwrap(),
        rule
    );
}

#[test]
fn grant_patterns_serialize_as_tagged_alternatives() {
    let prefix = GrantPattern::CommandPrefix(vec!["git".to_owned(), "status".to_owned()]);
    assert_eq!(
        serde_json::to_value(&prefix).unwrap(),
        json!({ "command_prefix": ["git", "status"] })
    );
    assert_eq!(
        serde_json::from_value::<GrantPattern>(serde_json::to_value(&prefix).unwrap()).unwrap(),
        prefix
    );

    let tool = GrantPattern::ToolName("read_file".to_owned());
    assert_eq!(
        serde_json::to_value(&tool).unwrap(),
        json!({ "tool_name": "read_file" })
    );
    assert_eq!(
        serde_json::from_value::<GrantPattern>(serde_json::to_value(&tool).unwrap()).unwrap(),
        tool
    );
}

#[test]
fn approval_request_mints_a_uuid_v7_and_roundtrips() {
    let request = ApprovalRequest::new(
        RunId::new(),
        ApprovalKind::ShellCommand {
            command: "cargo test".to_owned(),
        },
        "the command writes to the target directory",
    );

    let id = Uuid::parse_str(&request.id).expect("the id is a hyphenated UUID");
    assert_eq!(id.get_version_num(), 7);

    let encoded = serde_json::to_string(&request).unwrap();
    let decoded: ApprovalRequest = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, request);
}
