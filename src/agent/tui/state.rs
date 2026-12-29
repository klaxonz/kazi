//! Versioned session companions. Neither the search index nor the model sees
//! unsent drafts, receipts, or the checkpoint's private restore targets.
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::transcript::{Level, TaskReceipt, TaskStatus, MAX_ENTRIES};
use super::{Agent, Overlay, Screen};
use crate::agent::session;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct State {
    pub enabled: bool,
    pub persist_queue: bool,
    pub pending_history: Option<crate::agent::context::History>,
    pub inflight: Option<FollowUp>,
    direct: Option<FollowUp>,
    recovery_stamp: Option<u64>,
    pub step: bool,
    pub dirty: bool,
    tasks_readonly: bool,
    queue_readonly: bool,
    task_revision: Option<u64>,
    queue_revision: Option<u64>,
    queue_dirty: bool,
    draft_due: Option<Instant>,
    last_error: Option<String>,
}

impl State {
    pub(super) fn reset_for_switch(&mut self) {
        *self = Self {
            enabled: self.enabled,
            ..Self::default()
        };
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq, Clone)]
pub(super) struct Target {
    pub model: String,
    #[serde(alias = "preset")]
    pub effort: String,
    #[serde(default)]
    pub output: String,
    pub permission: String,
    pub cwd: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
pub(super) enum Progress {
    #[default]
    Pending,
    Running,
    Failed,
    Interrupted,
}

impl Progress {
    pub(super) fn label(&self) -> Option<&'static str> {
        match self {
            Self::Pending => None,
            Self::Failed => Some("Failed"),
            Self::Interrupted | Self::Running => Some("Interrupted"),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub(super) struct FollowUp {
    pub text: String,
    pub target: Option<Target>,
    pub progress: Progress,
    #[serde(default)]
    pub last_attempt: Option<u64>,
}

#[cfg(test)]
impl From<&str> for FollowUp {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Self::default()
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SavedQueue<T, S, R> {
    items: T,
    draft: S,
    #[serde(skip_serializing_if = "Option::is_none")]
    stashed: Option<(S, usize)>,
    cursor: usize,
    running: Option<R>,
}

#[derive(Serialize, Deserialize)]
struct Document<T> {
    version: u32,
    data: T,
}

fn revision(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hash = DefaultHasher::new();
    hash.write(bytes);
    hash.finish()
}

fn check_revision(path: &Path, expected: Option<u64>) -> Result<(), String> {
    match std::fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
        Ok(bytes) if expected == Some(revision(&bytes)) => Ok(()),
        Ok(_) => Err(format!(
            "{} changed on disk. Original preserved. Reopen the session to review it.",
            path.display()
        )),
    }
}

fn load<T: serde::de::DeserializeOwned>(
    path: &Path,
    stamp: &mut Option<u64>,
) -> Result<Option<T>, String> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(bytes) => bytes,
    };
    let doc: Document<T> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if doc.version != 1 {
        return Err(format!("unknown version {}", doc.version));
    }
    *stamp = Some(revision(&bytes));
    Ok(Some(doc.data))
}

fn save(path: &Path, data: impl Serialize, stamp: &mut Option<u64>) -> Result<(), String> {
    let bytes = serde_json::to_vec(&Document { version: 1, data }).map_err(|e| e.to_string())?;
    check_revision(path, *stamp)?;
    std::fs::create_dir_all(path.parent().expect("state directory"))
        .and_then(|_| session::replace_file(path, &bytes))
        .map_err(|e| format!("{} · {e}", path.display()))?;
    *stamp = Some(revision(&bytes));
    Ok(())
}

/// The session browser runs this on its background loader. Never transfer
/// unsent text into the session catalog, snippets, or search results.
pub(super) fn pending_label(name: &str) -> Option<&'static str> {
    let path = session::state_dir(name).ok()?.join("queue.json");
    let saved: SavedQueue<VecDeque<FollowUp>, String, FollowUp> = load(&path, &mut None).ok()??;
    if saved.running.is_some()
        || saved
            .items
            .iter()
            .any(|i| matches!(i.progress, Progress::Interrupted | Progress::Running))
    {
        Some("Interrupted")
    } else if !saved.items.is_empty() {
        Some("Paused")
    } else if !saved.draft.is_empty() || saved.stashed.is_some() {
        Some("Draft")
    } else {
        None
    }
}

impl Screen {
    fn state_path(&self, file: &str) -> Result<PathBuf, String> {
        session::state_dir(&self.session_name)
            .map(|dir| dir.join(file))
            .map_err(|e| e.to_string())
    }

    pub(super) fn restore_state(&mut self, agent: &Agent) {
        let private =
            !self.state.persist_queue && (!self.queued.is_empty() || self.input.has_unsent());
        self.current_task = 0;
        self.state = State {
            enabled: true,
            ..State::default()
        };
        let tasks = self
            .state_path("tasks.json")
            .and_then(|path| load::<VecDeque<TaskReceipt>>(&path, &mut self.state.task_revision));
        match tasks {
            Ok(Some(mut receipts))
                if receipts.len() <= MAX_ENTRIES
                    && receipts.iter().all(|r| r.id > 0 && r.id < u64::MAX)
                    && receipts
                        .iter()
                        .zip(receipts.iter().skip(1))
                        .all(|(a, b)| a.id < b.id) =>
            {
                if let Some(cp) = &agent.ctx.checkpointing {
                    for receipt in &mut receipts {
                        if let Some(changes) = &receipt.changes {
                            receipt.undone |= cp.was_undone(changes.epoch);
                        }
                    }
                }
                self.current_task = receipts.back().map_or(0, |receipt| receipt.id);
                self.transcript.restore_tasks(receipts);
            }
            Ok(None) => (),
            other => {
                self.state.tasks_readonly = true;
                let reason = other
                    .err()
                    .unwrap_or_else(|| "invalid task sequence".into());
                self.push_notice(
                    Level::Warn,
                    format!("Task archive read-only · {reason}. New receipts stay in memory."),
                );
            }
        }
        type Queue = SavedQueue<VecDeque<FollowUp>, String, FollowUp>;
        match self
            .state_path("queue.json")
            .and_then(|path| load::<Queue>(&path, &mut self.state.queue_revision))
        {
            // Another process may have enabled persistence while this
            // session was parked. Never overwrite or persist private input.
            Ok(Some(_)) if private => {
                self.state.queue_readonly = true;
                self.queue_paused = !self.queued.is_empty();
                self.push_notice(
                    Level::Warn,
                    "A saved queue also exists. Your local draft and queue stay in memory.",
                );
            }
            Ok(Some(mut saved))
                if saved
                    .items
                    .iter()
                    .all(|item| item.progress != Progress::Running)
                    && saved
                        .running
                        .as_ref()
                        .is_none_or(|item| item.progress == Progress::Running)
                    && saved
                        .items
                        .iter()
                        .chain(saved.running.iter())
                        .all(|item| item.target.is_some() && !item.text.trim().is_empty()) =>
            {
                self.state.persist_queue = true;
                if let Some(mut task) = saved.running.take() {
                    task.progress = Progress::Interrupted;
                    // A previous failure receipt cannot describe a later
                    // attempt that was still running when this process exited.
                    task.last_attempt = None;
                    saved.items.push_front(task);
                }
                self.queued = saved.items;
                self.queue_paused = !self.queued.is_empty();
                // Loading a draft is not an edit. The first Undo should undo
                // the user's next change, never erase the recovered text.
                self.input.text = saved.draft;
                self.input.set_cursor(saved.cursor);
                self.input.load_stash(saved.stashed);
                if !self.input.text.is_empty() || self.queue_paused {
                    self.show_restored_queue();
                    self.state.recovery_stamp = self.transcript.last_notice_stamp();
                }
            }
            Ok(None) => (),
            other => {
                self.state.queue_readonly = true;
                let reason = other.err().unwrap_or_else(|| "invalid queue item".into());
                self.push_notice(
                    Level::Warn,
                    format!("Queue archive read-only · {reason}. File preserved."),
                );
            }
        }
    }

    fn show_restored_queue(&mut self) {
        let draft = !self.input.text.is_empty();
        let count = self.queued.len();
        if count == 0 {
            if draft {
                self.push_notice(Level::Info, "Draft restored. Nothing sent.");
            }
            return;
        }
        let prefix = if draft { "Draft restored. " } else { "" };
        let noun = if count == 1 { "message" } else { "messages" };
        let mut message = format!("{prefix}Queue paused ({count} {noun}). ");
        let retry = self
            .queued
            .iter()
            .enumerate()
            .find_map(|(i, item)| item.progress.label().map(|label| (i + 1, label)));
        let level = if let Some((number, label)) = retry {
            message.push_str(&format!(
                "{label} message #{number}. Review it in /queue before retrying."
            ));
            Level::Warn
        } else {
            message.push_str("Review with /queue.");
            Level::Info
        };
        self.push_notice(level, message);
    }

    pub(super) fn sync_undo(&mut self, agent: &Agent) {
        let Some(cp) = &agent.ctx.checkpointing else {
            return;
        };
        let undone: Vec<_> = self
            .transcript
            .task_receipts()
            .filter(|r| !r.undone)
            .filter_map(|r| r.changes.as_ref())
            .map(|c| c.epoch)
            .filter(|&epoch| cp.was_undone(epoch))
            .collect();
        for epoch in undone {
            self.transcript.mark_task_undone(epoch);
            self.state.dirty = true;
        }
    }

    pub(super) fn save_state(&mut self) -> Result<(), String> {
        if !self.state.enabled {
            return Ok(());
        }
        let queue = self.persist_pending();
        if self.state.dirty && !self.state.tasks_readonly {
            let mut tasks: Vec<_> = self.transcript.task_receipts().take(MAX_ENTRIES).collect();
            tasks.reverse();
            if !tasks.is_empty() {
                save(
                    &self.state_path("tasks.json")?,
                    tasks,
                    &mut self.state.task_revision,
                )?;
            }
            self.state.dirty = false;
        }
        queue
    }

    pub(super) fn set_persistence(&mut self, on: bool) -> Result<(), String> {
        if !self.state.enabled {
            return Err("Queue persistence requires local session storage.".into());
        }
        if self.state.queue_readonly {
            return Err("Queue archive is read-only. File preserved.".into());
        }
        if on == self.state.persist_queue {
            return Ok(());
        }
        if on {
            self.state.persist_queue = true;
            self.state.queue_dirty = true;
            if let Err(error) = self.persist_pending() {
                self.state.persist_queue = false;
                return Err(error);
            }
        } else {
            let path = self.state_path("queue.json")?;
            check_revision(&path, self.state.queue_revision)?;
            match std::fs::remove_file(path) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.to_string()),
            }
            self.state.persist_queue = false;
            self.state.queue_revision = None;
            self.state.queue_dirty = false;
            self.state.draft_due = None;
        }
        Ok(())
    }

    pub(super) fn persist_pending(&mut self) -> Result<(), String> {
        if self.state.persist_queue && (self.state.queue_dirty || self.state.draft_due.is_some()) {
            let (draft, cursor) = self.input.saved_draft();
            let queue = SavedQueue {
                items: &self.queued,
                draft,
                stashed: self.input.stashed_draft(),
                cursor,
                running: self.state.inflight.as_ref().or(self.state.direct.as_ref()),
            };
            save(
                &self.state_path("queue.json")?,
                queue,
                &mut self.state.queue_revision,
            )?;
            self.state.queue_dirty = false;
            self.state.draft_due = None;
        }
        Ok(())
    }

    pub(super) fn draft_changed(&mut self) {
        if self.state.persist_queue {
            self.state.draft_due = Some(Instant::now() + Duration::from_millis(350));
        }
    }

    pub(super) fn draft_pending(&self) -> bool {
        self.state.draft_due.is_some()
    }

    pub(super) fn queue_changed(&mut self) {
        // A restoration hint is meaningful until work resumes or the list changes.
        if let Some(stamp) = self.state.recovery_stamp.take() {
            self.transcript.dismiss_notice(stamp);
        }
        self.state.queue_dirty = self.state.persist_queue;
    }

    pub(super) fn flush_pending(&mut self) {
        if !(self.state.queue_dirty
            || self
                .state
                .draft_due
                .is_some_and(|deadline| Instant::now() >= deadline))
        {
            return;
        }
        if let Err(error) = self.persist_pending() {
            self.queue_paused = true;
            self.state.queue_dirty = false;
            self.state.draft_due = Some(Instant::now() + Duration::from_secs(5));
            if self.state.last_error.as_ref() != Some(&error) {
                self.push_notice(
                    Level::Warn,
                    format!("Queue paused · save failed · {error}. Retry with /save."),
                );
                self.state.last_error = Some(error);
            }
        } else {
            self.state.last_error = None;
        }
    }

    pub(super) fn target(&self) -> Target {
        Target {
            model: self
                .active_model_id()
                .unwrap_or_else(|| self.provider_model.clone()),
            effort: self.effort_label().into(),
            output: self.output_label(),
            permission: self.mode.as_str().into(),
            cwd: self.cwd.clone(),
        }
    }

    pub(super) fn can_queue_first(&self) -> bool {
        (self.busy || self.queue_paused)
            && !self.input.is_command()
            && !self.input.previewing()
            && !self.input.has_parked_draft()
            && !self.input.text.trim().is_empty()
            && self.queued.front().is_some_and(|item| {
                item.progress == Progress::Pending
                    && item
                        .target
                        .as_ref()
                        .is_none_or(|target| target == &self.target())
            })
    }

    pub(super) fn queue_first(&mut self) {
        if !self.can_queue_first() {
            self.flash("Check the draft and waiting messages in /queue first");
            return;
        }
        if let Some(text) = self.input.submit() {
            self.enqueue(text);
            self.queued.rotate_right(1);
        }
    }

    pub(super) fn enqueue(&mut self, text: String) {
        if self.cancelling {
            self.queue_paused = true;
        }
        self.queued.push_back(FollowUp {
            text,
            target: Some(self.target()),
            ..Default::default()
        });
        self.queue_changed();
    }

    // A saved receipt can outlive its queue entry. Never replay the old
    // prompt after the user edited or removed the corresponding follow-up.
    pub(super) fn queued_attempt(&self, receipt: &TaskReceipt) -> Option<usize> {
        self.queued
            .iter()
            .position(|item| item.last_attempt == Some(receipt.id) && item.text == receipt.goal)
    }

    pub(super) fn retry_task(&mut self, id: u64, switch_model: bool) -> Option<String> {
        let receipt = self.transcript.task_receipt(id)?;
        if receipt.audit.rewound {
            self.flash("This task was rewound. Enter a new prompt.");
            return None;
        }
        if !receipt.pending_followup() {
            return Some(receipt.goal.clone());
        }
        let Some(pos) = self.queued_attempt(receipt) else {
            self.flash("This version is no longer in /queue");
            return None;
        };
        if pos != 0 {
            self.flash("That task moved in the queue · review /queue first");
            return None;
        }
        if switch_model {
            let model = self.target().model;
            if let Some(target) = self.queued[0].target.as_mut() {
                target.model = model;
            }
            self.queue_changed();
        }
        self.state.step = true;
        self.queue_paused = false;
        self.next_queued_task()
    }

    pub(super) fn next_queued_task(&mut self) -> Option<String> {
        if self.busy
            || self.rewind_conflict
            || self.exit_pending()
            || self.queue_paused
            || self.state.inflight.is_some()
            || self.queued.is_empty()
            || matches!(
                self.overlay,
                Some(Overlay::Queue(_) | Overlay::Undo(_) | Overlay::Rewind(_))
            )
        {
            return None;
        }
        if self
            .queued
            .front()?
            .target
            .as_ref()
            .is_some_and(|t| t != &self.target())
        {
            self.queue_paused = true;
            self.push_notice(Level::Warn, "Queue paused · model, reasoning, output limit, permission or folder changed. Open /queue to check the target. Press t to use current settings for the selected task.");
            return None;
        }
        let mut item = self.queued.pop_front()?;
        let previous = item.progress;
        item.progress = Progress::Running;
        self.state.inflight = Some(item);
        self.queue_changed();
        if let Err(error) = self.persist_pending() {
            // No work started. Preserve the original status and receipt.
            let mut item = self.state.inflight.take().expect("just staged");
            item.progress = previous;
            self.queued.push_front(item);
            self.queue_paused = true;
            self.state.step = false;
            self.push_notice(
                Level::Warn,
                format!("Queue paused before starting · {error}"),
            );
            return None;
        }
        // Resuming a previously attempted message retries just that item.
        self.state.step |= previous != Progress::Pending;
        self.state.inflight.as_ref().map(|task| task.text.clone())
    }

    // A direct prompt is only a recovery record. It must never take part in
    // normal queue dispatch, task numbering, or automatic retries.
    pub(super) fn record_direct_task(&mut self, text: &str) {
        if self.state.enabled && self.state.inflight.is_none() {
            self.state.direct = Some(FollowUp {
                text: text.into(),
                progress: Progress::Running,
                target: Some(self.target()),
                ..Default::default()
            });
            self.queue_changed();
            self.flush_pending();
        }
    }

    pub(super) fn finish_queued(&mut self, status: &TaskStatus) {
        if self.state.direct.take().is_some() {
            self.queue_changed();
        }
        let Some(mut item) = self.state.inflight.take() else {
            return;
        };
        if !matches!(status, TaskStatus::Completed) || matches!(self.task_check, Some((_, false))) {
            item.progress = if matches!(status, TaskStatus::Cancelled) {
                Progress::Interrupted
            } else {
                Progress::Failed
            };
            if self.audit.queued {
                item.last_attempt = Some(self.current_task);
            }
            // A review may be stacked on top of an open queue editor.
            for panel in self
                .overlay
                .iter_mut()
                .chain(self.overlay_parents.iter_mut())
            {
                if let Overlay::Queue(panel) = panel {
                    for (index, _) in &mut panel.removed {
                        *index += 1;
                    }
                    if !self.queued.is_empty() {
                        panel.cursor += 1;
                    }
                }
            }
            self.queued.push_front(item);
            self.queue_paused = true;
        }
        let single = std::mem::take(&mut self.state.step);
        if self
            .queued
            .front()
            .is_some_and(|next| single || next.progress != Progress::Pending)
        {
            self.queue_paused = true;
        }
        self.queue_changed();
    }
}
