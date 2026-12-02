//! The request an operator is asked to decide, and the decision itself.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zf_core::RunId;

/// One thing the runtime wants to do, held until someone approves or denies
/// it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Identifier of this request: the hyphenated string form of a UUID v7.
    pub id: String,
    /// The run whose work is blocked on this request.
    pub run_id: RunId,
    /// What would execute if the request is approved.
    pub kind: ApprovalKind,
    /// Human-readable explanation of why approval is required.
    pub reason: String,
    /// When the request was minted.
    pub created_at: DateTime<Utc>,
}

impl ApprovalRequest {
    /// Mints a request with a fresh UUID v7 id and the current time.
    pub fn new(run_id: RunId, kind: ApprovalKind, reason: impl Into<String>) -> Self {
        Self {
            id: Uuid::now_v7().to_string(),
            run_id,
            kind,
            reason: reason.into(),
            created_at: Utc::now(),
        }
    }
}

/// The operation being authorized.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApprovalKind {
    /// A shell command, as one unparsed command line.
    ShellCommand {
        /// The command line exactly as it would be handed to the shell.
        command: String,
    },
    /// A tool call, by tool name and arguments.
    ToolCall {
        /// The tool the run wants to invoke.
        name: String,
        /// The arguments it would be invoked with.
        args: serde_json::Value,
    },
    /// A sandboxed command blocked by the sandbox profile; approving retries
    /// it once outside the sandbox.
    SandboxEscalation {
        /// The command line the sandbox refused.
        command: String,
        /// The backend that reported the denial (e.g. `seatbelt`, `bwrap`).
        backend: String,
        /// The sandbox denial text, carried for the operator's context.
        denial: String,
    },
}

/// What an approver decided about a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// Approve this one request.
    Approved,
    /// Approve this request and record a standing grant for its session.
    ApprovedForSession,
    /// Refuse the request; the reason is carried to the caller.
    Denied {
        /// Why the request was refused.
        reason: String,
    },
}

/// Who delivered a decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approver {
    /// A person answering through some approval surface.
    User,
    /// A standing rule, named for auditing.
    AutoRule(String),
}
