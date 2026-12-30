//! The agent stays available for input while a disposable snapshot is
//! summarized. Only the UI loop can apply a result, under the agent lock.
use super::Screen;
use crate::agent::{
    compaction::{CompactMode, PreparedCompaction},
    Agent,
};
use crate::config::compaction::Resolved;
use tokio::{
    task::JoinHandle,
    time::{Duration, Instant},
};

#[derive(PartialEq, Eq)]
struct Key {
    session: String,
    task: u64,
    route: Option<String>,
    policy: Resolved,
    used: u64,
}

#[derive(Default)]
pub(super) struct Maintenance {
    key: Option<Key>,
    due: Option<Instant>,
    preparing: bool,
    worker: Option<JoinHandle<PreparedCompaction>>,
    checked: bool,
}

impl Drop for Maintenance {
    fn drop(&mut self) {
        self.abort();
    }
}

impl Maintenance {
    fn abort(&mut self) {
        self.due = None;
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }

    pub(super) fn interrupt(&mut self, escape: bool) -> bool {
        let active = self.worker.is_some();
        if escape || !self.preparing {
            self.abort();
            if !escape && active {
                self.key = None;
            }
        }
        escape && active
    }

    pub(super) fn sync(&mut self, screen: &Screen) {
        let p = &screen.compaction_policy;
        let policy = &p.policy;
        if screen.busy
            || !screen.queued.is_empty()
            || !policy.enabled
            || (!policy.prepare && !policy.idle)
        {
            self.abort();
            self.key = None;
            return;
        }
        let key = Key {
            session: screen.session_name.clone(),
            task: screen.current_task,
            route: screen.active_model_id(),
            policy: p.clone(),
            used: screen.est_tokens,
        };
        if self.key.as_ref() != Some(&key) {
            self.abort();
            self.checked = false;
            self.key = Some(key);
        }
        if screen.input.has_unsent()
            || screen.overlay.is_some()
            || screen.doctor.is_some()
            || screen.pending_switch.is_some()
            || screen.save_failed
        {
            self.interrupt(false);
            return;
        }
        if self.checked || self.worker.is_some() || self.due.is_some() {
            return;
        }
        if screen.est_tokens <= p.target {
            return;
        }
        if policy.idle && screen.est_tokens >= policy.idle_min_tokens {
            self.preparing = false;
            self.due = Some(Instant::now() + Duration::from_secs(policy.idle_seconds));
        } else if policy.prepare
            && screen.est_tokens >= p.trigger - p.trigger / 10
            && screen.est_tokens < p.trigger
        {
            self.preparing = true;
            // Let startup discovery and bursts of keyboard input settle.
            self.due = Some(Instant::now() + Duration::from_millis(200));
        }
    }

    pub(super) async fn wakeup(&mut self) -> Option<PreparedCompaction> {
        if let Some(worker) = &mut self.worker {
            let ready = worker.await.ok();
            self.worker = None;
            self.checked = true;
            return ready;
        }
        if let Some(deadline) = self.due {
            tokio::time::sleep_until(deadline).await;
            self.due = None;
            return None;
        }
        std::future::pending().await
    }

    pub(super) fn start(&mut self, agent: &Agent) -> bool {
        if self.checked || agent.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            self.checked = true;
            return false;
        }
        self.checked = true;
        let mode = if self.preparing {
            CompactMode::Background
        } else {
            CompactMode::Idle
        };
        let Some(plan) = agent.plan_compaction(agent.tools_est_tokens(), mode) else {
            return false;
        };
        self.worker = Some(tokio::spawn(plan.prepare()));
        true
    }

    pub(super) fn preparing(&self) -> bool {
        self.preparing
    }
}
