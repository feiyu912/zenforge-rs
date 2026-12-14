//! The policy / approval gates a [`crate::Runner`] consults before a tool runs.
//!
//! A [`Gates`] value composes the three independent layers that decide
//! whether a tool call may execute:
//!
//! - [`zf_policy::Policy`] — static allow/prompt/deny rules for tool names and
//!   shell command prefixes;
//! - [`zf_approval::ApprovalBroker`] — turns a `prompt` decision into a
//!   question whose answer unblocks (or refuses) the call;
//! - [`zf_approval::GrantStore`] — approvals that outlive one request, so a
//!   session that already approved a command prefix or tool does not ask
//!   again.
//!
//! Every field is optional. `Gates::default()` installs no gates at all,
//! which is what a [`crate::Runner`] without [`crate::Runner::with_gates`] (or
//! one built with `None`) uses: no policy, no approval, no grants. Only
//! `approval_timeout` carries a value: the deadline
//! [`zf_approval::ApprovalBroker::submit_with_timeout`] applies to a pending
//! request, after which the request is denied (fail-closed).
//!
//! Sandbox wiring is deliberately limited here: the runner consults
//! [`zf_sandbox::precheck`] to reject obviously destructive shell lines, but
//! running the command through a real backend (`seatbelt`/`bwrap`) is the
//! executor's job (M6b, inside `zf-tools`' shell tool). This module never
//! spawns anything.

use std::sync::Arc;
use std::time::Duration;

use zf_approval::{ApprovalBroker, GrantStore};
use zf_policy::Policy;

/// Deadline applied to a pending approval request when none is configured.
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);

/// The policy, approval and grant layers a run consults per tool call.
#[derive(Clone)]
pub struct Gates {
    /// Static allow/prompt/deny rules. `None` means no policy constraints.
    pub policy: Option<Arc<Policy>>,
    /// Where approval requests are submitted. `None` makes every `prompt`
    /// decision fail closed.
    pub approval: Option<Arc<ApprovalBroker>>,
    /// Standing approvals that short-circuit the policy/approval path.
    pub grants: Option<Arc<GrantStore>>,
    /// How long a submitted request may stay pending before it is denied.
    pub approval_timeout: Duration,
    /// When `true`, a shell command the sandbox profile denied is escalated to
    /// one [`zf_approval::ApprovalKind::SandboxEscalation`] request and, if
    /// approved, retried outside the sandbox. Off by default: a denial then
    /// stands as a normal tool error.
    pub escalate_on_denial: bool,
    /// The unsandboxed `shell` tool an approved escalation runs the command
    /// through. Required for escalation to apply.
    pub escalation_tool: Option<Arc<dyn zf_tools::Tool>>,
}

impl Default for Gates {
    fn default() -> Self {
        Self {
            policy: None,
            approval: None,
            grants: None,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            escalate_on_denial: false,
            escalation_tool: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_gates_are_empty_with_a_thirty_second_timeout() {
        let gates = Gates::default();
        assert!(gates.policy.is_none());
        assert!(gates.approval.is_none());
        assert!(gates.grants.is_none());
        assert_eq!(gates.approval_timeout, Duration::from_secs(30));
    }

    #[test]
    fn gates_are_clonable_and_share_their_layers() {
        let gates = Gates {
            policy: Some(Arc::new(Policy::default())),
            approval: Some(Arc::new(ApprovalBroker::new())),
            grants: Some(Arc::new(GrantStore::new())),
            approval_timeout: Duration::from_millis(5),
            ..Gates::default()
        };
        let clone = gates.clone();
        assert!(Arc::ptr_eq(
            gates.approval.as_ref().unwrap(),
            clone.approval.as_ref().unwrap()
        ));
        assert_eq!(clone.approval_timeout, Duration::from_millis(5));
    }
}
