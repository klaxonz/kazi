//! One inbox per top-level task. No queue or session state crosses this
//! boundary. Withdrawal and handoff are linearized by the same short lock.
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

use super::{Agent, AgentError};

#[derive(Clone, Default)]
pub(crate) struct Steering(Arc<Inbox>);

#[derive(Default)]
struct Inbox {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Default)]
struct State {
    next: u64,
    pending: Vec<(u64, String)>,
}

impl Steering {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn push(&self, text: String) -> u64 {
        let mut state = self.lock();
        state.next += 1;
        let id = state.next;
        state.pending.push((id, text));
        drop(state);
        self.0.changed.notify_one();
        id
    }

    pub(crate) fn withdraw(&self, id: u64) -> Option<String> {
        let mut state = self.lock();
        let index = state.pending.iter().position(|(n, _)| *n == id)?;
        Some(state.pending.remove(index).1)
    }

    pub(crate) fn pending(&self) -> Vec<(u64, String)> {
        self.lock().pending.clone()
    }
    pub(crate) fn take_pending(&self) -> Vec<(u64, String)> {
        std::mem::take(&mut self.lock().pending)
    }
    pub(super) fn waiting(&self) -> bool {
        !self.lock().pending.is_empty()
    }

    pub(super) async fn wait(&self) {
        while !self.waiting() {
            self.0.changed.notified().await;
        }
    }

    /// A failed budget or cancellation check leaves everything retractable.
    /// The caller must poll the provider before yielding control after this.
    pub(super) fn commit(
        &self,
        check: impl FnOnce(&[(u64, String)]) -> Result<(), AgentError>,
    ) -> Result<Vec<(u64, String)>, AgentError> {
        let mut state = self.lock();
        if state.pending.is_empty() {
            return Ok(Vec::new());
        }
        check(&state.pending)?;
        Ok(std::mem::take(&mut state.pending))
    }
}

impl Agent {
    pub(crate) fn set_steering(&mut self, steering: Steering) {
        self.steering = steering;
    }
}
