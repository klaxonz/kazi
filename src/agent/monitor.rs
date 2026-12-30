//! Local, session-owned monitors. Persisted snapshots are reports only: a
//! worker can be constructed exclusively by an explicit start, never by serde.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{sleep_until, Instant};

use crate::tools::ToolCtx;

mod ci;
mod source;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Spec {
    pub source: Source,
    pub interval: Duration,
    pub limit: u64,
    pub lifetime: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Source {
    Ci,
    Status(PathBuf),
    Log(PathBuf, String),
    File(PathBuf),
    Job(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Control {
    Pause,
    Resume,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub id: u64,
    pub spec: Spec,
    pub state: String,
    pub latest: String,
    pub next: String,
    pub count: u64,
    pub reason: String,
    pub history: Vec<String>,
}

enum Event {
    Quiet,
    Progress(String),
    Changed(String),
    Done(String, String),
}

trait Probe: Send + 'static {
    fn check(
        &mut self,
        ctx: &ToolCtx,
        source: &Source,
    ) -> impl std::future::Future<Output = Result<Event, String>> + Send;
}

struct State {
    view: Snapshot,
    notices: VecDeque<String>,
    due: Option<Instant>,
    deadline: Instant,
}

impl State {
    fn record(&mut self, text: &str, announce: bool) {
        if self.view.history.len() >= 64 {
            self.view.history.remove(0);
        }
        self.view
            .history
            .push(format!("#{} · {text}", self.view.count));
        if announce {
            if self.notices.len() >= 32 {
                self.notices.pop_front();
            }
            self.notices.push_back(text.to_owned());
        }
    }

    fn stop(&mut self, reason: &str, message: &str, announce: bool) {
        if self.view.state == "Stopped" {
            return;
        }
        self.view.state = "Stopped".into();
        self.view.reason = reason.into();
        self.due = None;
        self.record(message, announce);
    }

    fn check_limits(&mut self) -> bool {
        if Instant::now() >= self.deadline {
            self.stop("lifetime reached", "Monitor lifetime reached", true);
        } else if self.view.count >= self.view.spec.limit {
            self.stop("check limit reached", "Monitor check limit reached", true);
        }
        self.view.state == "Stopped"
    }

    fn done(&mut self, result: Result<Event, String>, errors: &mut u32) {
        let mut delay = self.view.spec.interval;
        if result.is_ok() {
            if *errors > 0 {
                self.view.latest = "Source available".into();
                self.record("Source available", false);
            }
            *errors = 0;
        }
        match result {
            Ok(Event::Quiet) => {}
            Ok(Event::Progress(message)) => {
                if self.view.latest != message {
                    self.view.latest.clone_from(&message);
                    self.record(&message, false);
                }
            }
            Ok(Event::Changed(message)) => {
                self.view.latest.clone_from(&message);
                self.record(&message, true);
            }
            Ok(Event::Done(reason, message)) => {
                self.view.latest.clone_from(&message);
                self.stop(&reason, &message, true);
                return;
            }
            Err(message) => {
                *errors += 1;
                if message.to_ascii_lowercase().contains("permission denied") {
                    self.view.latest.clone_from(&message);
                    self.stop("permission denied", &message, true);
                    return;
                }
                if *errors >= 3 {
                    self.view.latest.clone_from(&message);
                    let reason = format!("3 consecutive failures · {message}");
                    self.stop(&reason, &reason, true);
                    return;
                }
                let update = format!("{message} · retry {errors}/3");
                self.view.latest.clone_from(&update);
                self.record(&update, false);
                delay = delay.saturating_mul(1 << (*errors - 1));
            }
        }
        if !self.check_limits() {
            let next = Instant::now().checked_add(delay).unwrap_or(self.deadline);
            self.due = Some(next.min(self.deadline));
        }
    }
}

pub(crate) struct Monitor {
    state: Arc<Mutex<State>>,
    signal: watch::Sender<()>,
    worker: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Monitor {
    pub(crate) fn start(id: u64, spec: Spec, ctx: ToolCtx) -> Result<Self, String> {
        if spec.interval.is_zero() || spec.lifetime.is_zero() || spec.limit == 0 {
            return Err("Interval, lifetime and check limit must be positive.".into());
        }
        let sensor = source::Sensor::new(&ctx, &spec.source)?;
        Self::launch(id, spec, ctx, sensor)
    }

    fn launch(id: u64, spec: Spec, ctx: ToolCtx, probe: impl Probe) -> Result<Self, String> {
        let handle =
            tokio::runtime::Handle::try_current().map_err(|_| "Monitor runtime unavailable.")?;
        let now = Instant::now();
        let deadline = now
            .checked_add(spec.lifetime)
            .ok_or("Monitor lifetime is too large.")?;
        let (latest, due) = match spec.source {
            Source::Log(..) => ("Listening from EOF", now + spec.interval.min(spec.lifetime)),
            Source::File(..) => ("Watching file", now + spec.interval.min(spec.lifetime)),
            _ => ("Waiting", now),
        };
        let state = Arc::new(Mutex::new(State {
            view: Snapshot {
                id,
                spec,
                state: "Running".into(),
                latest: latest.into(),
                next: String::new(),
                count: 0,
                reason: String::new(),
                history: vec![],
            },
            notices: VecDeque::new(),
            due: Some(due),
            deadline,
        }));
        let (signal, rx) = watch::channel(());
        let job = handle.spawn(run(state.clone(), rx, ctx, probe));
        Ok(Self {
            state,
            signal,
            worker: tokio::sync::Mutex::new(Some(job)),
        })
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let state = self.state.lock().unwrap();
        let mut view = state.view.clone();
        view.next = match (view.state.as_str(), state.due) {
            ("Paused", _) => "paused".into(),
            ("Stopped", _) => "—".into(),
            (_, Some(at)) if at > Instant::now() => {
                let remaining = at.saturating_duration_since(Instant::now());
                format!(
                    "in {}s",
                    remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
                )
            }
            _ => "checking…".into(),
        };
        view
    }

    pub(crate) fn control(&self, action: Control) {
        let mut state = self.state.lock().unwrap();
        match (action, state.view.state.as_str()) {
            (_, "Stopped") => return,
            (Control::Pause, "Running") => {
                state.view.state = "Paused".into();
                state.record("Paused", false);
            }
            (Control::Resume, "Paused") => {
                state.view.state = "Running".into();
                state.due = Some(Instant::now());
                state.record("Resumed", false);
            }
            (Control::Cancel, _) => state.stop("cancelled", "Monitor cancelled", false),
            _ => return,
        }
        let _ = self.signal.send(());
    }

    pub(crate) fn notices(&self) -> Vec<String> {
        self.state.lock().unwrap().notices.drain(..).collect()
    }

    fn close(&self) {
        self.state
            .lock()
            .unwrap()
            .stop("terminal closed", "Stopped · terminal closed", false);
        let _ = self.signal.send(());
    }

    pub(crate) async fn shutdown(&self) {
        self.close();
        let mut job = self.worker.lock().await;
        if let Some(worker) = job.as_mut() {
            let _ = worker.await;
        }
        *job = None;
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.close();
        if let Some(worker) = self.worker.get_mut().take() {
            worker.abort();
        }
    }
}

/// Intervals start at completion, so a slow check never queues another tick
/// or runs a catch-up burst.
async fn run(
    state: Arc<Mutex<State>>,
    mut signal: watch::Receiver<()>,
    ctx: ToolCtx,
    mut probe: impl Probe,
) {
    let mut errors = 0;
    let source = state.lock().unwrap().view.spec.source.clone();
    loop {
        let (sleep, deadline) = {
            let mut s = state.lock().unwrap();
            signal.borrow_and_update();
            if s.check_limits() {
                return;
            }
            let at = s.due.unwrap_or_else(Instant::now);
            if s.view.state == "Paused" {
                (Some(s.deadline), s.deadline)
            } else if at > Instant::now() {
                (Some(at), s.deadline)
            } else {
                s.view.count += 1;
                s.due = None;
                (None, s.deadline)
            }
        };
        if let Some(at) = sleep {
            tokio::select! {
                _ = sleep_until(at) => {}
                _ = signal.changed() => {}
                _ = revoked(&ctx), if matches!(source, Source::Ci) => {
                    // A long interval should not leave a revoked CI check
                    // looking active until the next scheduled invocation.
                    let mut s = state.lock().unwrap();
                    s.stop("permission denied", "CI permission denied", true);
                    return;
                }
            }
            continue;
        }
        let result = tokio::select! {
            biased;
            _ = signal.changed() => continue,
            _ = sleep_until(deadline) => continue,
            _ = revoked(&ctx), if matches!(source, Source::Ci) => Err("CI permission denied".into()),
            outcome = tokio::time::timeout(ctx.timeout, probe.check(&ctx, &source)) =>
                outcome.unwrap_or_else(|_| Err("Check timed out".into())),
        };
        let mut s = state.lock().unwrap();
        // Pause then resume can happen before a check yields. Never publish a
        // result or notification from a previous generation.
        if signal.has_changed().unwrap_or(true) || s.view.state != "Running" {
            continue;
        }
        if Instant::now() >= deadline {
            s.check_limits();
            return;
        }
        s.done(result, &mut errors);
    }
}

async fn revoked(ctx: &ToolCtx) {
    while !ctx.permission.blocked() && ctx.write_refusal("CI monitor").is_none() {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
