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
    pub snapshot: Option<Vec<u8>>,
    invalid_snapshot: bool,
    pub title: Option<String>,
    pub persist_queue: bool,
    pub pending_history: Option<crate::agent::context::History>,
    pub inflight: Option<FollowUp>,
    direct: Option<FollowUp>,
    recovery_stamp: Option<u64>,
    pub step: bool,
    pub retry_parent: Option<u64>,
    pub continuing: bool,
    pub confirmed: Option<u64>,
    pub dirty: bool,
    tasks_readonly: bool,
    queue_readonly: bool,
    task_revision: Option<u64>,
    queue_revision: Option<u64>,
    queue_baseline: Option<u64>,
    queue_dirty: bool,
    draft_due: Option<Instant>,
    last_error: Option<String>,
}

impl State {
    pub(super) fn adopt_copy(&mut self, name: &str) {
        *self = Self {
            enabled: self.enabled,
            persist_queue: self.persist_queue,
            dirty: true,
            queue_dirty: self.persist_queue,
            snapshot: session::snapshot(name).ok().flatten(),
            ..Default::default()
        };
    }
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
    #[serde(skip)]
    pub attachments: super::attach::Review,
    #[serde(default)]
    pub screenshots: usize,
    pub text: String,
    pub target: Option<Target>,
    pub progress: Progress,
    #[serde(default)]
    pub last_attempt: Option<u64>,
    #[serde(default)]
    pub edited_from: Option<u64>,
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
    #[serde(default)]
    screenshots: (usize, usize),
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
        Err(e) if e.kind() == io::ErrorKind::NotFound && expected.is_none() => Ok(()),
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

fn document(data: impl Serialize) -> Result<Vec<u8>, String> {
    serde_json::to_vec(&Document { version: 1, data }).map_err(|e| e.to_string())
}

/// Deletion must recognize the same document versions and payloads as resume.
pub(in crate::agent) fn validate_saved_state(dir: &Path) -> Result<(), String> {
    type Queue = SavedQueue<VecDeque<FollowUp>, String, FollowUp>;
    load::<VecDeque<TaskReceipt>>(&dir.join("tasks.json"), &mut None)
        .map_err(|e| format!("tasks.json · {e}"))?;
    load::<Queue>(&dir.join("queue.json"), &mut None).map_err(|e| format!("queue.json · {e}"))?;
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
        let _guard = match session::lock() {
            Ok(lock) => lock,
            Err(e) => {
                self.save_failed = true;
                self.rewind_conflict = true;
                self.push_notice(Level::Error, e.to_string());
                return;
            }
        };
        self.restore_state_locked(agent);
    }

    /// Keep the selected conversation and its task/queue versions together.
    pub(super) fn restore_state_locked(&mut self, agent: &Agent) {
        let private =
            !self.state.persist_queue && (!self.queued.is_empty() || self.input.has_unsent());
        self.cwd = agent.ctx.cwd.display().to_string();
        self.current_task = 0;
        self.todos.clear();
        self.planning = Default::default();
        if let Some(todos) = &agent.ctx.todos {
            todos.replace(Vec::new());
        }
        self.goal = None;
        self.goal_active = false;
        self.goal_launch = false;
        self.state = State {
            enabled: true,
            ..State::default()
        };
        match session::snapshot(&self.session_name) {
            Ok(snapshot) => {
                if let Some(file) = snapshot
                    .as_deref()
                    .and_then(|bytes| session::decode(bytes).ok())
                {
                    self.state.title = file.meta.title;
                    if let Some(mut goal) = file.meta.goal {
                        if goal.state == crate::agent::goal::State::Running {
                            goal.pause("Interrupted · inspect the workspace and previous effects before resuming");
                        }
                        self.goal = Some(std::sync::Arc::new(std::sync::Mutex::new(goal)));
                    }
                    if agent.history.msgs != file.messages
                        || file
                            .meta
                            .project
                            .as_deref()
                            .is_some_and(|p| !session::same_project(Path::new(p), &agent.ctx.cwd))
                    {
                        self.state.invalid_snapshot = true;
                        self.rewind_conflict = true;
                        self.push_notice(Level::Warn, super::rewind::CHANGED);
                    }
                    let path = session::sessions_dir()
                        .unwrap()
                        .join(format!("{}.viewed", self.session_name));
                    if !path.exists()
                        || std::fs::read_to_string(&path).is_ok_and(|s| s.parse::<u64>().is_ok())
                    {
                        let _ = session::replace_file(
                            &path,
                            session::now_secs().to_string().as_bytes(),
                        );
                    }
                }
                self.state.snapshot = snapshot;
            }
            Err(error) => {
                self.rewind_conflict = true;
                self.push_notice(Level::Error, error);
            }
        }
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
                if let Some(plan) = receipts.back_mut().and_then(|r| r.audit.plan.take()) {
                    self.restore_plan(agent, *plan);
                }
                self.transcript.restore_tasks(receipts);
                self.transcript
                    .restore_turn_receipts(&agent.history.msgs, &agent.ctx.cwd);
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
                self.input.attachments.restore(saved.screenshots.0);
                if let Some(stash) = &mut self.input.stash {
                    stash.attachments.restore(saved.screenshots.1);
                }
                for item in &mut self.queued {
                    item.attachments.restore(item.screenshots)
                }
                // The in-memory interrupted form differs from an on-disk
                // running record. Navigation alone must never publish it.
                self.state.queue_baseline =
                    self.queue_document().ok().map(|bytes| revision(&bytes));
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

    pub(super) fn check_current(&mut self) -> Result<(), String> {
        if self.state.invalid_snapshot
            || session::snapshot(&self.session_name)? != self.state.snapshot
            || (!self.state.tasks_readonly
                && check_revision(&self.state_path("tasks.json")?, self.state.task_revision)
                    .is_err())
            || (!self.state.queue_readonly
                && check_revision(&self.state_path("queue.json")?, self.state.queue_revision)
                    .is_err())
        {
            self.rewind_conflict = true;
            self.queue_paused |= !self.queued.is_empty();
            self.save_failed = true;
            return Err(super::rewind::CHANGED.into());
        }
        self.rewind_conflict = false;
        Ok(())
    }

    pub(super) fn save_state(&mut self) -> Result<(), String> {
        if !self.state.enabled {
            return Ok(());
        }
        self.write_bundle(None, false)
    }

    fn queue_document(&self) -> Result<Vec<u8>, String> {
        let (draft, cursor) = self.input.saved_draft();
        document(SavedQueue {
            items: &self.queued,
            draft,
            screenshots: (
                self.input.original_draft().attachments.shots.len(),
                self.input
                    .original_draft()
                    .stash
                    .as_deref()
                    .map_or(0, |s| s.attachments.shots.len()),
            ),
            stashed: self.input.stashed_draft(),
            cursor,
            running: self.state.inflight.as_ref().or(self.state.direct.as_ref()),
        })
    }

    // Before writing anything, validate all three versions under the same
    // process-independent lock. An untouched view never becomes a writer.
    pub(super) fn write_bundle(
        &mut self,
        agent: Option<&Agent>,
        force: bool,
    ) -> Result<(), String> {
        let tasks = self.state.dirty && !self.state.tasks_readonly;
        let queue =
            self.state.persist_queue && (self.state.queue_dirty || self.state.draft_due.is_some());
        let queue_bytes = if queue {
            let bytes = self.queue_document()?;
            if Some(revision(&bytes)) == self.state.queue_baseline {
                self.state.queue_dirty = false;
                self.state.draft_due = None;
                None
            } else {
                Some(bytes)
            }
        } else {
            None
        };
        if agent.is_none() && !tasks && queue_bytes.is_none() {
            return Ok(());
        }
        let previous = self
            .state
            .snapshot
            .as_deref()
            .map(session::decode)
            .transpose()?;
        let goal = self.goal.as_ref().map(|g| g.lock().unwrap().clone());
        let chat = agent.is_some_and(|a| match &previous {
            Some(f) => {
                f.messages != a.history.msgs
                    || f.meta.title != self.state.title
                    || f.meta.context != a.context_state()
                    || f.meta.goal != goal
            }
            None => force || !a.history.msgs.is_empty() || self.state.persist_queue || tasks,
        });
        if !chat && !tasks && queue_bytes.is_none() && !force {
            return Ok(());
        }
        let _guard = session::lock().map_err(|e| e.to_string())?;
        self.check_current()?;
        let id = &self.session_name;
        let mut changes = Vec::new();
        let mut task_revision = None;
        let mut queue_revision = None;
        let mut snapshot = None;
        if tasks {
            if self.planning.book.progress.is_some()
                || self.planning.book.latest() != 0
                || !self.planning.book.requirements.is_empty()
            {
                self.transcript.store_plan(Some(&self.planning.book));
            }
            let mut receipts: Vec<_> = self.transcript.task_receipts().take(MAX_ENTRIES).collect();
            receipts.reverse();
            if !receipts.is_empty() {
                let bytes = document(receipts)?;
                task_revision = Some(revision(&bytes));
                changes.push((self.state_path("tasks.json")?, bytes));
            }
        }
        if let Some(bytes) = queue_bytes {
            queue_revision = Some(revision(&bytes));
            changes.push((self.state_path("queue.json")?, bytes));
        }
        if chat {
            let a = agent.unwrap();
            let mut meta = previous
                .as_ref()
                .map(|f| f.meta.clone())
                .unwrap_or_default();
            if previous
                .as_ref()
                .is_none_or(|f| f.messages != a.history.msgs)
            {
                meta.active = session::activity_time();
            }
            if self.state.title != meta.title
                && self
                    .state
                    .title
                    .as_deref()
                    .is_some_and(session::name_exists)
            {
                return Err("Name in use · choose another".into());
            }
            meta.title = self.state.title.clone();
            meta.context = a.context_state();
            meta.goal = goal;
            meta.project = Some(a.ctx.cwd.display().to_string());
            let bytes = session::encode(&session::SessionFile {
                version: session::SESSION_VERSION,
                name: id.clone(),
                meta,
                system: a.history.system.clone(),
                messages: a.history.msgs.clone(),
                saved_at: session::now_secs(),
            })?;
            snapshot = Some(bytes.clone());
            changes.push((
                session::sessions_dir()
                    .map_err(|e| e.to_string())?
                    .join(format!("{id}.json")),
                bytes,
            ));
        }
        if !changes.is_empty() {
            session::commit(id, changes)?;
        }
        if tasks {
            self.state.dirty = false;
        }
        if queue {
            self.state.queue_dirty = false;
            self.state.draft_due = None;
        }
        if task_revision.is_some() {
            self.state.task_revision = task_revision;
        }
        if queue_revision.is_some() {
            self.state.queue_revision = queue_revision;
            self.state.queue_baseline = queue_revision;
        }
        if snapshot.is_some() {
            self.state.snapshot = snapshot;
        }
        Ok(())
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
            let _guard = session::lock().map_err(|e| e.to_string())?;
            self.check_current()?;
            let path = self.state_path("queue.json")?;
            check_revision(&path, self.state.queue_revision)?;
            match std::fs::remove_file(path) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.to_string()),
            }
            self.state.persist_queue = false;
            self.state.queue_revision = None;
            self.state.queue_baseline = None;
            self.state.queue_dirty = false;
            self.state.draft_due = None;
        }
        Ok(())
    }

    pub(super) fn persist_pending(&mut self) -> Result<(), String> {
        if self.state.persist_queue && self.state.queue_revision.is_none() {
            self.state.queue_dirty = true;
        }
        if self.state.persist_queue && (self.state.queue_dirty || self.state.draft_due.is_some()) {
            self.write_bundle(None, false)?;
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
            && (!self.input.text.trim().is_empty() || !self.input.attachments.shots.is_empty())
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
        if let Some(text) = self.submit_draft() {
            self.enqueue(text);
            self.queued.rotate_right(1);
        }
    }

    pub(super) fn enqueue(&mut self, text: String) {
        if self.cancelling {
            self.queue_paused = true;
        }
        let attachments = std::mem::take(&mut self.attach.outgoing);
        self.queued.push_back(FollowUp {
            screenshots: attachments.shots.len(),
            attachments,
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
        if receipt.audit.goal_mode {
            self.flash("Review /goal · use /goal resume for paused work");
            return None;
        }
        if receipt.audit.rewound {
            self.flash("This task was rewound. Enter a new prompt.");
            return None;
        }
        if !receipt.pending_followup() {
            self.state.retry_parent = Some(id);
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
        let head = self.queued.front()?;
        let retry = head.last_attempt.or(head.edited_from);
        if let Some(id) = retry {
            if self.state.confirmed.take() != Some(id)
                && self
                    .transcript
                    .task_receipt(id)
                    .is_none_or(|r| r.review_before_retry())
            {
                self.queue_paused = true;
                self.ask_recovery(id, super::recovery::Recovery::Head);
                return None;
            }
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
        self.state.retry_parent = retry;
        self.state.step |= previous != Progress::Pending || retry.is_some();
        self.state.inflight.as_ref().map(|task| task.text.clone())
    }

    // A direct prompt is only a recovery record. It must never take part in
    // normal queue dispatch, task numbering, or automatic retries.
    pub(super) fn record_direct_task(&mut self, text: &str) {
        if self.state.enabled && self.state.inflight.is_none() {
            self.state.direct = Some(FollowUp {
                screenshots: self.attach.direct_images,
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
