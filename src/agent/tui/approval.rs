use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};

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
    pub conflict: bool,
    pub reply: tokio::sync::oneshot::Sender<crate::tools::ReviewOutcome>,
}

/// Channel-based [`Reviewer`](crate::tools::Reviewer): the agent asks, the
/// changeset overlay answers, and a dismissed prompt writes nothing.
pub struct TuiReviewer {
    tx: tokio::sync::mpsc::UnboundedSender<ChangesetAsk>,
}

impl TuiReviewer {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<ChangesetAsk>) -> Self {
        Self { tx }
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
    /// Explicit selection belongs to this prompt, never to the whole queue.
    pub(super) selection: Option<char>,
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
    pub(super) fn push_approval(&mut self, mut approval: PendingApproval) {
        approval.selection = None;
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
                format!("Approval queued for {label} #{task} · {queued_behind} ahead"),
            );
        }
    }

    /// Scrolling the command never changes the selected decision.
    pub(super) fn scroll_approval(&mut self, delta: isize) {
        let viewport = self.approval_viewport.get();
        if let Some(p) = self
            .front_approval_mut()
            .filter(|p| p.ask.id == viewport.id)
        {
            p.scroll = p
                .scroll
                .min(viewport.limit)
                .saturating_add_signed(delta)
                .min(viewport.limit);
        }
    }

    /// Deny every pending prompt — used when the screen is tearing down, so no
    /// agent task is left waiting on a oneshot nobody will answer.
    pub(super) fn deny_pending_approvals(&mut self, reason: &str) {
        while let Some(p) = self.approvals.pop_front() {
            let _ = p.ask.reply.send(Decision::Deny(Some(reason.to_string())));
        }
        self.approval_draft_focus = false;
        self.approval_viewport.set(Default::default());
    }
}

/// Answer the modal approval prompt (y/a/n/r/Esc).
pub(super) fn handle_approval(screen: &mut Screen, key: &ratatui::crossterm::event::KeyEvent) {
    if key.kind == KeyEventKind::Release {
        return;
    }
    let viewport = screen.approval_viewport.get();
    let page = viewport.page as isize;
    match key.code {
        KeyCode::PageUp => return screen.scroll_approval(-page),
        KeyCode::PageDown => return screen.scroll_approval(page),
        _ => {}
    }
    // A request arriving while the composer owns a draft cannot reinterpret
    // the rest of that input as permission shortcuts.
    if screen.approval_draft_focus {
        match key.code {
            KeyCode::Esc => {}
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
        let Some(p) = screen.front_approval_mut() else {
            return;
        };
        if key.kind != KeyEventKind::Press
            && !matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Backspace)
        {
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
            if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                return;
            }
            let choice = match key.code {
                KeyCode::Up | KeyCode::Down => {
                    // A held arrow from a previous request must not preselect an answer.
                    if viewport.id != p.ask.id
                        || viewport.page == 0
                        || (key.kind == KeyEventKind::Repeat && p.selection.is_none())
                    {
                        return;
                    }
                    let keys = ['y', 'a', 'n', 'r'];
                    let index = p
                        .selection
                        .and_then(|selected| keys.iter().position(|&key| key == selected));
                    let index = if key.code == KeyCode::Down {
                        index.map_or(0, |i| (i + 1).min(keys.len() - 1))
                    } else {
                        index.map_or(keys.len() - 1, |i| i.saturating_sub(1))
                    };
                    p.selection = Some(keys[index]);
                    return;
                }
                KeyCode::Enter => {
                    let Some(selected) = p.selection else { return };
                    KeyCode::Char(selected)
                }
                other => other,
            };
            decision = match choice {
                KeyCode::Char('y') | KeyCode::Char('Y') if viewport.offers(p.ask.id, 'y') => {
                    Some(Decision::Allow)
                }
                KeyCode::Char('a') | KeyCode::Char('A') if viewport.offers(p.ask.id, 'a') => {
                    Some(Decision::AllowSession)
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    Some(Decision::Deny(None))
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    p.selection = None;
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
            Decision::AllowSession => "allowed (this command, this session)",
            Decision::Deny(None) => "denied",
            Decision::Deny(Some(_)) => "denied with a reason",
        };
        screen.audit.notes.push(format!(
            "{} · {} · {verdict} · {}",
            p.ask.origin.label(),
            p.ask.tool,
            p.ask.summary
        ));
        let feedback = match &decision {
            Decision::AllowSession => Some((
                Level::Info,
                "This command is allowed for this session.".to_string(),
            )),
            // Main shell calls already include the reason on their result card.
            Decision::Deny(Some(reason))
                if !reason.trim().is_empty()
                    && (p.ask.origin != AskOrigin::Main || p.ask.tool != "run_command") =>
            {
                Some((Level::Warn, format!("Denied · {reason}")))
            }
            _ => None,
        };
        let _ = p.ask.reply.send(decision);
        screen.approval_viewport.set(Default::default());
        if screen.approvals.is_empty() {
            screen.approval_draft_focus = false;
        }
        if let Some((level, text)) = feedback {
            screen.push_notice(level, text);
        }
    }
}
