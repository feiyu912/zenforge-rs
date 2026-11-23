//! Broker behavior: out-of-order resolution, fail-closed timeouts, and the
//! error paths.

use std::sync::Arc;
use std::time::Duration;

use zf_approval::{
    ApprovalBroker, ApprovalError, ApprovalKind, ApprovalRequest, Approver, Decision,
};
use zf_core::RunId;

fn request(run_id: &str, command: &str) -> ApprovalRequest {
    ApprovalRequest::new(
        RunId(run_id.to_owned()),
        ApprovalKind::ShellCommand {
            command: command.to_owned(),
        },
        "shell command requires approval",
    )
}

#[tokio::test]
async fn out_of_order_resolution_delivers_each_decision() {
    let broker = ApprovalBroker::new();
    let first = request("run-1", "git push origin main");
    let second = request("run-1", "rm -rf target");
    let first_id = first.id.clone();
    let second_id = second.id.clone();

    let first_receiver = broker.submit(first);
    let second_receiver = broker.submit(second);
    assert_eq!(broker.pending().len(), 2);

    // Resolution order is independent of submission order: decide the newer
    // request first.
    broker
        .resolve(
            &second_id,
            Decision::Denied {
                reason: "destructive".to_owned(),
            },
            Approver::User,
        )
        .expect("second request is pending");
    broker
        .resolve(
            &first_id,
            Decision::ApprovedForSession,
            Approver::AutoRule("git-write".to_owned()),
        )
        .expect("first request is pending");

    assert_eq!(
        second_receiver.await.expect("decision delivered"),
        Decision::Denied {
            reason: "destructive".to_owned(),
        }
    );
    assert_eq!(
        first_receiver.await.expect("decision delivered"),
        Decision::ApprovedForSession
    );
    assert!(broker.pending().is_empty());

    let resolutions = broker.resolutions();
    assert_eq!(resolutions.len(), 2);
    assert_eq!(resolutions[0].id, second_id);
    assert_eq!(
        resolutions[1].approver,
        Approver::AutoRule("git-write".to_owned())
    );
}

#[tokio::test]
async fn pending_returns_unresolved_requests() {
    let broker = ApprovalBroker::new();
    let submitted = request("run-2", "git status");
    let id = submitted.id.clone();

    let receiver = broker.submit(submitted);
    let pending = broker.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, id);
    assert_eq!(pending[0].run_id, RunId("run-2".to_owned()));
    assert_eq!(pending[0].reason, "shell command requires approval");
    assert_eq!(
        pending[0].kind,
        ApprovalKind::ShellCommand {
            command: "git status".to_owned(),
        }
    );

    broker
        .resolve(&id, Decision::Approved, Approver::User)
        .expect("request is pending");
    assert!(broker.pending().is_empty());
    assert_eq!(
        receiver.await.expect("decision delivered"),
        Decision::Approved
    );
}

#[tokio::test]
async fn timeout_is_fail_closed_and_clears_pending() {
    let broker = ApprovalBroker::new();
    let submitted = request("run-1", "git push");
    let id = submitted.id.clone();

    let decision = broker
        .submit_with_timeout(submitted, Duration::from_millis(25))
        .await;
    assert_eq!(
        decision,
        Decision::Denied {
            reason: "approval timeout".to_owned(),
        }
    );
    assert!(
        broker.pending().is_empty(),
        "a timed-out request must not stay pending"
    );
    assert!(
        broker.resolutions().is_empty(),
        "a timeout is not a delivered decision"
    );

    // A late decision has nothing left to unblock.
    let late = broker.resolve(&id, Decision::Approved, Approver::User);
    assert!(matches!(late, Err(ApprovalError::RequestNotFound { .. })));
}

#[tokio::test]
async fn decision_before_deadline_is_delivered() {
    let broker = Arc::new(ApprovalBroker::new());
    let submitted = request("run-1", "git status");
    let id = submitted.id.clone();

    let deciding = {
        let broker = Arc::clone(&broker);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            broker.resolve(&id, Decision::Approved, Approver::User)
        })
    };

    let decision = broker
        .submit_with_timeout(submitted, Duration::from_secs(5))
        .await;
    assert_eq!(decision, Decision::Approved);
    deciding
        .await
        .expect("resolver task joins")
        .expect("resolve succeeds");

    let resolutions = broker.resolutions();
    assert_eq!(resolutions.len(), 1);
    assert_eq!(resolutions[0].approver, Approver::User);
}

#[tokio::test]
async fn resolving_an_unknown_request_errors() {
    let broker = ApprovalBroker::new();
    let error = broker
        .resolve("missing", Decision::Approved, Approver::User)
        .expect_err("nothing is pending under that id");
    assert!(
        matches!(error, ApprovalError::RequestNotFound { ref id } if id == "missing"),
        "unexpected error: {error:?}"
    );
    assert_eq!(error.to_string(), "approval request missing not found");
}

#[test]
fn resolving_a_dropped_waiter_errors() {
    let broker = ApprovalBroker::new();
    let submitted = request("run-1", "git status");
    let id = submitted.id.clone();
    drop(broker.submit(submitted));

    let error = broker
        .resolve(&id, Decision::Approved, Approver::User)
        .expect_err("the waiter is gone");
    assert!(
        matches!(error, ApprovalError::ReceiverGone { .. }),
        "unexpected error: {error:?}"
    );
    assert!(broker.pending().is_empty());
}

#[tokio::test]
async fn resubmitting_an_id_replaces_the_older_waiter() {
    let broker = ApprovalBroker::new();
    let first = request("run-1", "git status");
    let id = first.id.clone();
    let displaced = broker.submit(first);

    let mut replacement = request("run-1", "git status --short");
    replacement.id = id.clone();
    let current = broker.submit(replacement);
    assert_eq!(broker.pending().len(), 1);

    // The displaced waiter is failed closed rather than left hanging.
    let displaced = tokio::time::timeout(Duration::from_millis(50), displaced)
        .await
        .expect("the displaced channel is closed promptly");
    assert!(
        displaced.is_err(),
        "the displaced waiter must not be resolved"
    );

    broker
        .resolve(&id, Decision::Approved, Approver::User)
        .expect("the replacement is pending");
    assert_eq!(
        current.await.expect("decision delivered"),
        Decision::Approved
    );
}
