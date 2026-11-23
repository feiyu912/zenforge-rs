//! The in-memory broker that holds requests until they are decided.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;

use crate::Result;
use crate::request::{ApprovalRequest, Approver, Decision};

/// One decision as it was delivered, kept so the approver stays auditable.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolution {
    /// The id of the request that was resolved.
    pub id: String,
    /// The decision that was delivered.
    pub decision: Decision,
    /// Who delivered it.
    pub approver: Approver,
}

struct Pending {
    /// Distinguishes this registration from a later one under the same id, so
    /// a timeout only clears the entry it registered.
    token: u64,
    request: ApprovalRequest,
    sender: oneshot::Sender<Decision>,
}

#[derive(Default)]
struct State {
    next_token: u64,
    pending: HashMap<String, Pending>,
    resolutions: Vec<Resolution>,
}

/// Holds approval requests until a decision arrives for each one.
///
/// Submission is separate from waiting: [`ApprovalBroker::submit`] registers
/// a request and returns the channel its decision will arrive on, while
/// [`ApprovalBroker::resolve`] is the surface an approval app or a standing
/// rule calls. [`ApprovalBroker::submit_with_timeout`] combines the two with
/// fail-closed semantics: no answer within the deadline is a denial.
///
/// The broker is in-memory only; requests and resolutions live as long as it
/// does.
#[derive(Default)]
pub struct ApprovalBroker {
    state: Mutex<State>,
}

impl ApprovalBroker {
    /// Creates a broker with nothing pending.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `request` and returns the channel its decision will arrive
    /// on.
    ///
    /// The caller is expected to await the receiver. A dropped receiver leaves
    /// the entry pending until it is resolved (which then reports
    /// [`crate::ApprovalError::ReceiverGone`]) or replaced by a new submission
    /// under the same id.
    ///
    /// Submitting an id that is already pending replaces the older entry: the
    /// displaced receiver fails, which a waiting
    /// [`ApprovalBroker::submit_with_timeout`] treats as a denial.
    pub fn submit(&self, request: ApprovalRequest) -> oneshot::Receiver<Decision> {
        self.register(request).2
    }

    /// Delivers `decision` to the waiter registered under `id`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ApprovalError::RequestNotFound`] when no pending
    /// request carries `id` — including a request that already timed out —
    /// and [`crate::ApprovalError::ReceiverGone`] when the waiter was
    /// dropped before the decision could be delivered.
    pub fn resolve(&self, id: &str, decision: Decision, approver: Approver) -> Result<()> {
        let pending = self.lock().pending.remove(id);
        let Some(pending) = pending else {
            return Err(crate::ApprovalError::RequestNotFound { id: id.to_owned() });
        };
        pending
            .sender
            .send(decision.clone())
            .map_err(|_| crate::ApprovalError::ReceiverGone { id: id.to_owned() })?;
        self.lock().resolutions.push(Resolution {
            id: id.to_owned(),
            decision,
            approver,
        });
        Ok(())
    }

    /// Returns the pending requests, ordered by id: UUID v7 ids sort roughly
    /// by mint time and the listing is deterministic either way.
    pub fn pending(&self) -> Vec<ApprovalRequest> {
        let state = self.lock();
        let mut out: Vec<ApprovalRequest> = state
            .pending
            .values()
            .map(|pending| pending.request.clone())
            .collect();
        out.sort_by_key(|request| request.id.clone());
        out
    }

    /// Returns the decisions this broker has delivered, in delivery order.
    pub fn resolutions(&self) -> Vec<Resolution> {
        self.lock().resolutions.clone()
    }

    /// Waits up to `timeout` for a decision, denying the request when none
    /// arrives.
    ///
    /// A timeout is fail-closed: the result is
    /// `Decision::Denied { reason: "approval timeout" }` and the pending entry
    /// is cleared, so a late [`ApprovalBroker::resolve`] reports
    /// [`crate::ApprovalError::RequestNotFound`] instead of unblocking
    /// anything. A decision that is delivered before the deadline is returned
    /// unchanged, even when it races the deadline.
    pub async fn submit_with_timeout(
        &self,
        request: ApprovalRequest,
        timeout: Duration,
    ) -> Decision {
        let (id, token, mut receiver) = self.register(request);
        match tokio::time::timeout(timeout, &mut receiver).await {
            Ok(Ok(decision)) => decision,
            Ok(Err(_)) => Decision::Denied {
                reason: "approval channel closed".to_owned(),
            },
            Err(_) => {
                if self.remove_pending(&id, token) {
                    Decision::Denied {
                        reason: "approval timeout".to_owned(),
                    }
                } else {
                    // Resolve took the entry before the deadline fired and
                    // its decision is already on the channel.
                    match receiver.await {
                        Ok(decision) => decision,
                        Err(_) => Decision::Denied {
                            reason: "approval channel closed".to_owned(),
                        },
                    }
                }
            }
        }
    }

    /// Registers `request`; returns its id, its token, and its receiver.
    fn register(&self, request: ApprovalRequest) -> (String, u64, oneshot::Receiver<Decision>) {
        let (sender, receiver) = oneshot::channel();
        let id = request.id.clone();
        let mut state = self.lock();
        state.next_token = state.next_token.wrapping_add(1);
        let token = state.next_token;
        state.pending.insert(
            id.clone(),
            Pending {
                token,
                request,
                sender,
            },
        );
        (id, token, receiver)
    }

    /// Removes the entry under `id` only if it is still the registration that
    /// `token` names.
    fn remove_pending(&self, id: &str, token: u64) -> bool {
        let mut state = self.lock();
        match state.pending.get(id) {
            Some(pending) if pending.token == token => {
                state.pending.remove(id);
                true
            }
            _ => false,
        }
    }

    /// Locks the state, recovering from a poisoned lock: the broker holds no
    /// cross-entry invariant, so the map is still usable after a panic.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
