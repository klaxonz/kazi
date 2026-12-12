use std::sync::Arc;

use ratatui::crossterm::event::KeyCode;

use super::input::accepted_char;
use super::transcript::Level;
use super::{overlay, Screen};
use crate::tools::{Approver, Decision};

/// Approval request travelling from the agent task to the UI loop.
pub struct ApprovalAsk {
    /// Monotonic id: the prompt answers *this* request, not "whatever arrived
    /// last" (two sources can queue up while the screen is busy).
    pub id: u64,
    /// 1-based task number it belongs to, shown to the user.
    pub task: u64,
    pub origin: AskOrigin,
    /// Tool that wants to run (`run_command`, ...).
    pub tool: String,
    pub summary: String,
    pub reply: tokio::sync::oneshot::Sender<Decision>,
}

/// Where an approval request came from. The main task and a `delegate`
/// sub-task used to be indistinguishable in the prompt — and a provider switch
/// could interleave their questions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskOrigin {
    /// The conversation the user is looking at.
    Main,
    /// A nested `delegate` run.
    SubAgent,
}

impl AskOrigin {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Main => "task",
            Self::SubAgent => "sub-agent",
        }
    }
}

/// Ids handed out to [`ApprovalAsk`]s (one counter per process is enough).
static NEXT_ASK_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Same for task numbers, so "task #7" is stable across prompts.
static NEXT_TASK_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn next_ask_id() -> u64 {
    NEXT_ASK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub fn next_task_id() -> u64 {
    NEXT_TASK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Review-mode request travelling from the agent task to the UI loop.
pub struct ChangesetAsk {
    /// Absolute paths, index-aligned with `files`, so the verdict can be
    /// mapped back without re-deriving anything from display strings.
    pub paths: Vec<std::path::PathBuf>,
    pub files: Vec<overlay::ChangesetFile>,
    /// The checkpoint epoch the staged batch belongs to (`None` outside a
    /// run): the overlay shows it, matching `/undo`'s task numbering.
    pub epoch: Option<u64>,
    pub conflict: bool,
    pub reply: tokio::sync::oneshot::Sender<crate::tools::ReviewOutcome>,
}

/// Channel-based [`Reviewer`](crate::tools::Reviewer): the agent asks, the
/// changeset overlay answers, and a dismissed prompt writes nothing.
pub struct TuiReviewer {
    tx: tokio::sync::mpsc::UnboundedSender<ChangesetAsk>,
    /// Same handle the engine checkpoints through, for the task label.
    checkpoints: Option<std::sync::Arc<crate::tools::checkpoint::Checkpointing>>,
}

impl TuiReviewer {
    pub fn new(
        tx: tokio::sync::mpsc::UnboundedSender<ChangesetAsk>,
        checkpoints: Option<std::sync::Arc<crate::tools::checkpoint::Checkpointing>>,
    ) -> Self {
        Self { tx, checkpoints }
    }
}

#[async_trait::async_trait]
impl crate::tools::Reviewer for TuiReviewer {
    async fn review(
        &self,
        cwd: &std::path::Path,
        changes: &[crate::tools::checkpoint::StagedChange],
    ) -> crate::tools::ReviewOutcome {
        self.ask(cwd, changes, None).await
    }

    async fn review_current(
        &self,
        cwd: &std::path::Path,
        changes: &mut [crate::tools::checkpoint::StagedChange],
    ) -> crate::tools::ReviewOutcome {
        let mut outcome = self.review(cwd, changes).await;
        loop {
            let mut conflict = outcome.note.as_deref() == Some("reread");
            for change in changes.iter_mut().filter(|c| outcome.is_accepted(&c.path)) {
                let current = match change.disk_text() {
                    Ok(current) => current,
                    Err(error) => return crate::tools::ReviewOutcome::reject_all(changes, error),
                };
                if current != change.before {
                    change.before = current;
                    conflict = true;
                }
            }
            if !conflict {
                return outcome;
            }
            outcome = self.ask(cwd, changes, Some(&outcome)).await;
        }
    }
}

impl TuiReviewer {
    async fn ask(
        &self,
        cwd: &std::path::Path,
        changes: &[crate::tools::checkpoint::StagedChange],
        previous: Option<&crate::tools::ReviewOutcome>,
    ) -> crate::tools::ReviewOutcome {
        let files = changes
            .iter()
            .map(|c| {
                let diff = c.diff(cwd);
                let (added, removed) = diff.as_ref().map_or((0, 0), |d| (d.added, d.removed));
                overlay::ChangesetFile {
                    path: c.display_path(cwd),
                    added,
                    removed,
                    diff: diff.map(|d| d.text).unwrap_or_default(),
                    accepted: previous.is_none_or(|p| p.is_accepted(&c.path)),
                }
            })
            .collect();
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        if self
            .tx
            .send(ChangesetAsk {
                conflict: previous.is_some(),
                paths: changes.iter().map(|c| c.path.clone()).collect(),
                files,
                epoch: self.checkpoints.as_ref().and_then(|cp| cp.current_epoch()),
                reply: rtx,
            })
            .is_err()
        {
            // UI gone: fail closed, nothing is written
            return crate::tools::ReviewOutcome::reject_all(
                changes,
                "the review prompt could not be shown; no files were written",
            );
        }
        rrx.await.unwrap_or_else(|_| {
            crate::tools::ReviewOutcome::reject_all(
                changes,
                "the review prompt was dismissed; no files were written",
            )
        })
    }
}

/// Session-scoped "always allow" memory. Shared by every approver instance so
/// it survives in-TUI agent rebuilds (`/provider`, `/model`) instead of
/// forgetting approvals halfway through a session.
pub type SessionAllows = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// Channel-based approver for the TUI: the agent asks over a channel, the
/// main loop renders the question and answers with a keystroke. Never touches
/// stdin (raw mode owns it) and remembers "always" for the exact command.
pub struct TuiApprover {
    tx: tokio::sync::mpsc::UnboundedSender<ApprovalAsk>,
    session_allows: SessionAllows,
    /// Task this approver belongs to (one per agent, so a rebuild gets a new
    /// one and a prompt always names its task).
    task: u64,
    origin: AskOrigin,
}

impl TuiApprover {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<ApprovalAsk>) -> Self {
        Self::with_allows(tx, SessionAllows::default())
    }

    pub fn with_allows(
        tx: tokio::sync::mpsc::UnboundedSender<ApprovalAsk>,
        session_allows: SessionAllows,
    ) -> Self {
        Self {
            tx,
            session_allows,
            task: next_task_id(),
            origin: AskOrigin::Main,
        }
    }

    pub fn origin(mut self, origin: AskOrigin) -> Self {
        self.origin = origin;
        self
    }
}

#[async_trait::async_trait]
impl Approver for TuiApprover {
    fn origin(&self) -> Option<String> {
        (self.origin == AskOrigin::SubAgent).then(|| "sub-agent".to_string())
    }

    fn scoped(&self, label: &str) -> Option<Arc<dyn Approver>> {
        let origin = match label {
            "sub-agent" => AskOrigin::SubAgent,
            _ => AskOrigin::Main,
        };
        Some(Arc::new(Self {
            tx: self.tx.clone(),
            session_allows: self.session_allows.clone(),
            task: self.task,
            origin,
        }))
    }

    async fn decide(&self, tool: &str, summary: &str) -> Decision {
        let key = crate::tools::approval_key(summary);
        if !key.is_empty()
            && self
                .session_allows
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|p| p == &key)
        {
            return Decision::Allow;
        }
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        if self
            .tx
            .send(ApprovalAsk {
                id: next_ask_id(),
                task: self.task,
                origin: self.origin.clone(),
                tool: tool.to_string(),
                summary: summary.to_string(),
                reply: rtx,
            })
            .is_err()
        {
            return Decision::Deny(None); // UI gone: fail closed
        }
        match rrx.await {
            Ok(Decision::AllowSession) => {
                if !key.is_empty() {
                    self.session_allows
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(key);
                }
                Decision::Allow
            }
            Ok(d) => d,
            Err(_) => Decision::Deny(None),
        }
    }
}

pub(super) struct PendingApproval {
    pub(super) ask: ApprovalAsk,
    /// `r` was pressed: the next Enter denies with the typed reason.
    pub(super) reason_mode: bool,
    pub(super) reason: String,
    /// First body row shown (long commands are scrollable).
    pub(super) scroll: usize,
}

impl Screen {
    pub(super) fn front_approval(&self) -> Option<&PendingApproval> {
        self.approvals.front()
    }

    pub(super) fn front_approval_mut(&mut self) -> Option<&mut PendingApproval> {
        self.approvals.front_mut()
    }

    pub(super) fn has_approval(&self) -> bool {
        !self.approvals.is_empty()
    }

    /// Queue a prompt, telling the user when one was already on screen: two
    /// requests used to overwrite each other, and the overwritten one was
    /// denied without a word.
    pub(super) fn push_approval(&mut self, approval: PendingApproval) {
        let queued_behind = self.approvals.len();
        if queued_behind == 0 {
            self.approval_draft_focus =
                self.overlay.is_none() && !self.browse.get() && !self.input.text.is_empty();
        }
        let label = approval.ask.origin.label().to_string();
        let task = approval.ask.task;
        self.approvals.push_back(approval);
        if queued_behind > 0 {
            self.push_notice(
                Level::Info,
                format!("+1 approval queued ({label}, task #{task}, {queued_behind} pending)"),
            );
        }
    }

    /// Deny every pending prompt — used when the screen is tearing down, so no
    /// agent task is left waiting on a oneshot nobody will answer.
    pub(super) fn deny_pending_approvals(&mut self, reason: &str) {
        while let Some(p) = self.approvals.pop_front() {
            let _ = p.ask.reply.send(Decision::Deny(Some(reason.to_string())));
        }
        self.approval_draft_focus = false;
    }
}

/// Answer the modal approval prompt (y/a/n/r/Esc).
pub(super) fn handle_approval(screen: &mut Screen, key: &ratatui::crossterm::event::KeyEvent) {
    // A request arriving while the composer owns a draft cannot reinterpret
    // the rest of that input as permission shortcuts.
    if screen.approval_draft_focus {
        match key.code {
            KeyCode::Esc | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Up | KeyCode::Down => {}
            KeyCode::Tab => {
                screen.approval_draft_focus = false;
                return;
            }
            _ => {
                match key.code {
                    KeyCode::Backspace => screen.input.backspace(),
                    KeyCode::Delete => screen.input.delete(),
                    KeyCode::Left => screen.input.left(),
                    KeyCode::Right => screen.input.right(),
                    code => {
                        if let Some(ch) = accepted_char(&code, key.modifiers) {
                            screen.input.insert(ch);
                        }
                    }
                }
                return;
            }
        }
    }
    let mut decision: Option<Decision> = None;
    {
        let viewport = screen.approval_viewport.get();
        // Always answer the OLDEST pending prompt: the queue order is the
        // order the agents asked in, so "y" can only ever approve the command
        // printed on screen.
        let Some(p) = screen.front_approval_mut() else {
            return;
        };
        let delta = match key.code {
            KeyCode::PageUp => Some(-(viewport.page as isize)),
            KeyCode::PageDown => Some(viewport.page as isize),
            KeyCode::Up => Some(-1),
            KeyCode::Down => Some(1),
            _ => None,
        };
        if let Some(delta) = delta {
            p.scroll = p
                .scroll
                .min(viewport.limit)
                .saturating_add_signed(delta)
                .min(viewport.limit);
            return;
        }
        if p.reason_mode {
            match key.code {
                KeyCode::Enter => {
                    let reason = std::mem::take(&mut p.reason);
                    decision = Some(Decision::Deny(Some(reason)));
                }
                KeyCode::Esc => {
                    p.reason_mode = false;
                    p.reason.clear();
                }
                KeyCode::Backspace => {
                    p.reason.pop();
                }
                code => {
                    if let Some(ch) = accepted_char(&code, key.modifiers) {
                        p.reason.push(ch);
                    }
                }
            }
        } else {
            decision = match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => Some(Decision::Allow),
                KeyCode::Char('a') | KeyCode::Char('A') => Some(Decision::AllowSession),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    Some(Decision::Deny(None))
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    p.reason_mode = true;
                    p.reason.clear();
                    None
                }
                _ => None,
            };
        }
    }
    if let Some(decision) = decision {
        let Some(p) = screen.approvals.pop_front() else {
            return;
        };
        let verdict = match &decision {
            Decision::Allow => "allowed",
            Decision::AllowSession => "allowed (always, this command)",
            Decision::Deny(None) => "denied",
            Decision::Deny(Some(_)) => "denied with a reason",
        };
        screen.audit.notes.push(format!(
            "{} · {} · {verdict} · {}",
            p.ask.origin.label(),
            p.ask.tool,
            p.ask.summary
        ));
        let _ = p.ask.reply.send(decision);
        let more = screen.approvals.len();
        if more == 0 {
            screen.approval_draft_focus = false;
        }
        screen.push_notice(
            if verdict.starts_with("denied") {
                Level::Warn
            } else {
                Level::Info
            },
            format!(
                "approval: {verdict} ({}, task #{}){}",
                p.ask.origin.label(),
                p.ask.task,
                if more > 0 {
                    format!(" — {more} more waiting")
                } else {
                    String::new()
                }
            ),
        );
    }
}
