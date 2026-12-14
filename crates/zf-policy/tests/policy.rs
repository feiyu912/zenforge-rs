//! End-to-end tests: file loading, JSON shape, and deny-by-default through
//! the public API.

use std::io::Write;

use zf_policy::{Decision, Evaluation, Policy, PolicyError, Rule, RuleMatch, RuleSet};

const POLICY_JSON: &str = r#"{
    "rules": [
        {"decision": "allow", "match": {"command_prefix": ["git", "status"]}},
        {"decision": "deny", "match": {"command_prefix": ["git", "push"]}},
        {"decision": "prompt", "match": {"command_prefix": ["cargo", "publish"]}},
        {"decision": "allow", "match": {"tool_name": "read_file"}},
        {"decision": "deny", "match": {"tool_name": "shell"}}
    ]
}"#;

fn temp_policy(contents: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(contents.as_bytes()).unwrap();
    file.flush().unwrap();
    file
}

#[tokio::test]
async fn loads_a_policy_file_and_evaluates_against_it() {
    let file = temp_policy(POLICY_JSON);
    let rules = RuleSet::from_file(file.path()).await.unwrap();
    assert_eq!(rules.len(), 5);
    assert_eq!(rules, RuleSet::from_json_str(POLICY_JSON).unwrap());

    let policy = Policy::new(rules);
    assert_eq!(
        policy.evaluate_command_str("git status --short"),
        Evaluation {
            decision: Decision::Allow,
            matched_rule_index: Some(0),
        }
    );
    assert_eq!(
        policy.evaluate_command_str("git push origin main"),
        Evaluation {
            decision: Decision::Deny,
            matched_rule_index: Some(1),
        }
    );
    assert_eq!(
        policy.evaluate_command_str("cargo publish"),
        Evaluation {
            decision: Decision::Prompt,
            matched_rule_index: Some(2),
        }
    );
    assert_eq!(
        policy.evaluate_tool("read_file"),
        Evaluation {
            decision: Decision::Allow,
            matched_rule_index: Some(3),
        }
    );
    assert_eq!(
        policy.evaluate_tool("shell"),
        Evaluation {
            decision: Decision::Deny,
            matched_rule_index: Some(4),
        }
    );
}

#[tokio::test]
async fn unmatched_commands_and_tools_fall_back_to_deny() {
    let file = temp_policy(POLICY_JSON);
    let policy = Policy::new(RuleSet::from_file(file.path()).await.unwrap());

    assert_eq!(policy.evaluate_command_str("ls -la"), Evaluation::default());
    assert_eq!(
        policy.evaluate_argv(&["ls".to_string(), "-la".to_string()]),
        Evaluation::default()
    );
    assert_eq!(policy.evaluate_tool("browser"), Evaluation::default());
    assert_eq!(policy.evaluate_tool(""), Evaluation::default());
}

#[tokio::test]
async fn missing_file_reports_io_error_with_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent.json");
    let err = RuleSet::from_file(&path).await.unwrap_err();
    match err {
        PolicyError::Io { path: reported, .. } => assert_eq!(reported, path),
        other => panic!("expected PolicyError::Io, got {other:?}"),
    }
}

#[test]
fn command_line_evaluation_surfaces_denials_as_evaluation() {
    let policy = Policy::new(RuleSet::from_json_str(POLICY_JSON).unwrap());
    // A denied command (matched rule) reports its index.
    assert_eq!(
        policy.evaluate_command_str("git push origin main"),
        Evaluation {
            decision: Decision::Deny,
            matched_rule_index: Some(1),
        }
    );
    // A pipeline whose stages are all allowed stays allowed.
    let pipeline = Policy::from_rules(vec![
        Rule {
            decision: Decision::Allow,
            r#match: RuleMatch::CommandPrefix(vec!["git".into(), "status".into()]),
        },
        Rule {
            decision: Decision::Allow,
            r#match: RuleMatch::CommandPrefix(vec!["head".into()]),
        },
    ])
    .unwrap();
    assert_eq!(
        pipeline
            .evaluate_command_str("git status | head -n 5")
            .decision,
        Decision::Allow
    );
    // A write redirect on an allowed command is denied with no matched rule.
    assert_eq!(
        pipeline.evaluate_command_str("git status > /tmp/x"),
        Evaluation::default()
    );
}

#[test]
fn unsafe_command_error_describes_the_refusal() {
    let err = PolicyError::UnsafeCommand {
        reason: "`>` redirection can write a file",
    };
    assert!(err.to_string().contains("`>` redirection can write a file"));
}

#[test]
fn malformed_json_is_rejected() {
    let err = RuleSet::from_json_str(r#"{"rules": [}"#).unwrap_err();
    assert!(matches!(err, PolicyError::Json(_)));
}

#[test]
fn unknown_decision_is_rejected() {
    let err = RuleSet::from_json_str(
        r#"{"rules": [{"decision": "block", "match": {"tool_name": "shell"}}]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, PolicyError::Json(_)));
}

#[test]
fn unknown_match_shape_and_unknown_fields_are_rejected() {
    let err =
        RuleSet::from_json_str(r#"{"rules": [{"decision": "allow", "match": {"regex": "^git"}}]}"#)
            .unwrap_err();
    assert!(matches!(err, PolicyError::Json(_)));

    let err = RuleSet::from_json_str(
        r#"{"rules": [{"decision": "allow", "match": {"tool_name": "shell"}, "reason": "x"}]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, PolicyError::Json(_)));
}

#[test]
fn empty_prefix_in_a_file_is_rejected() {
    let err = RuleSet::from_json_str(
        r#"{"rules": [{"decision": "allow", "match": {"tool_name": "shell"}}, {"decision": "allow", "match": {"command_prefix": []}}]}"#,
    )
    .unwrap_err();
    assert!(matches!(err, PolicyError::EmptyCommandPrefix { index: 1 }));
}

#[test]
fn rule_set_serializes_as_a_rules_object() {
    let rules = RuleSet::from_json_str(POLICY_JSON).unwrap();
    let encoded = serde_json::to_value(&rules).unwrap();
    let decoded: serde_json::Value = serde_json::from_str(POLICY_JSON).unwrap();
    assert_eq!(encoded, decoded);

    let first = &rules.rules()[0];
    assert_eq!(first.decision, Decision::Allow);
    assert!(
        matches!(&first.r#match, RuleMatch::CommandPrefix(prefix) if prefix == &["git", "status"])
    );
}
