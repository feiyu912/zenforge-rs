//! Approval requests, the broker that carries them, and standing grants.
//!
//! The module is fail-closed: a request nobody decides is a request that is
//! denied. [`ApprovalBroker`] registers one pending request per id and hands
//! its caller a channel; [`ApprovalBroker::resolve`] delivers the decision
//! that unblocks it, and [`ApprovalBroker::submit_with_timeout`] turns an
//! unanswered request into [`Decision::Denied`] with reason
//! `"approval timeout"`, clearing the pending entry so nothing stale can be
//! resolved later.
//!
//! [`GrantStore`] remembers approvals that outlive a single request: a
//! session may hold a command prefix or a tool name, and
//! [`GrantStore::is_granted`] answers whether a request falls inside one of
//! them.
//!
//! The Go implementation this crate follows is `approval/broker.go`
//! (`PendingBroker` and `WithTimeout`) and `approval/store.go`
//! (`GrantStore`).

mod broker;
mod grants;
mod request;

pub use broker::{ApprovalBroker, Resolution};
pub use grants::{GrantPattern, GrantStore};
pub use request::{ApprovalKind, ApprovalRequest, Approver, Decision};

use thiserror::Error;

/// Errors produced by approval operations.
#[derive(Debug, Error)]
pub enum ApprovalError {
    /// No pending request carries the id that was given to resolve.
    #[error("approval request {id} not found")]
    RequestNotFound {
        /// The id that was looked up.
        id: String,
    },

    /// The request is pending, but its receiver was dropped, so the decision
    /// cannot be delivered.
    #[error("approval request {id} is no longer waiting for a decision")]
    ReceiverGone {
        /// The id whose receiver is gone.
        id: String,
    },
}

/// Result type for approval operations.
pub type Result<T> = std::result::Result<T, ApprovalError>;
