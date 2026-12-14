//! Approval requests, the broker that carries them, and the errors approval
//! operations report.
//!
//! An [`ApprovalRequest`] names what a run wants to do and why it needs a
//! person's word; a [`Decision`] is that word. [`ApprovalBroker`] holds one
//! pending request per id and delivers decisions fail-closed: a request
//! nobody answers is a request that is denied. Session-scoped standing grants
//! follow in this crate.

mod broker;
mod request;

pub use broker::{ApprovalBroker, Resolution};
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
