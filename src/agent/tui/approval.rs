use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::input::accepted_char;
use super::transcript::Level;
use super::{overlay, Screen};
use crate::tools::{shell::CommandApproval, Approver, Decision};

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
    pub command: Option<CommandApproval>,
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

impl ApprovalAsk {
    fn can_scope(&self) -> bool {
        self.origin == AskOrigin::Main
            && self.tool == "run_command"
            && self.command.as_ref().is_some_and(|cmd| cmd.scoped)
    }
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
            let mut conflict = outcome.intent == crate::tools::ReviewIntent::Reread;
            for change in changes.iter_mut().filter(|c| outcome.is_accepted(&c.path)) {
                match change.refresh() {
                    Ok(changed) => conflict |= changed,
                    Err(error) => return crate::tools::ReviewOutcome::reject_all(changes, error),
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
                let prior = previous.and_then(|p| p.files.iter().find(|f| f.path == c.path));
                let diff = c.diff(cwd);
                let (added, removed) = diff.as_ref().map_or((0, 0), |d| (d.added, d.removed));
                overlay::ChangesetFile {
                    path: c.display_path(cwd),
                    added,
                    removed,
                    diff: diff.map(|d| d.text).unwrap_or_default(),
                    // A fresh diff can have different hunk boundaries. Never
                    // silently expand a partial verdict into whole-file consent.
                    accepted: previous.is_none()
                        || prior.is_some_and(|f| f.accepted && !f.hunks.contains(&false)),
                    kind: c.kind(),
                    feedback: prior.and_then(|f| f.feedback.clone()),
                    ..Default::default()
                }
            })
            .collect();
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        if self
            .tx
            .send(ChangesetAsk {
                conflict: previous.is_some() || changes.iter().any(|c| c.shared_conflict),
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

/// Only transports the decision. A display summary cannot identify a grant.
pub struct TuiApprover {
    tx: tokio::sync::mpsc::UnboundedSender<ApprovalAsk>,
    /// Task this approver belongs to (one per agent, so a rebuild gets a new
    /// one and a prompt always names its task).
    task: u64,
    origin: AskOrigin,
}

impl TuiApprover {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<ApprovalAsk>) -> Self {
        Self {
            tx,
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
            task: self.task,
            origin,
        }))
    }

    async fn decide(&self, tool: &str, summary: &str) -> Decision {
        self.ask(tool, summary, None).await
    }

    async fn decide_command(&self, summary: &str, command: CommandApproval) -> Decision {
        self.ask("run_command", summary, Some(command)).await
    }
}

impl TuiApprover {
    async fn ask(&self, tool: &str, summary: &str, command: Option<CommandApproval>) -> Decision {
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        if self
            .tx
            .send(ApprovalAsk {
                id: next_ask_id(),
                task: self.task,
                origin: self.origin.clone(),
                tool: tool.to_string(),
                summary: summary.to_string(),
                command,
                reply: rtx,
            })
            .is_err()
        {
            return Decision::Deny(None); // UI gone: fail closed
        }
        rrx.await.unwrap_or(Decision::Deny(None))
    }
}

pub(super) struct PendingApproval {
    pub(super) ask: ApprovalAsk,
    /// Explicit selection belongs to this prompt, never to the whole queue.
    pub(super) selection: Option<char>,
    /// Secondary choices belong to exactly one request, including while a
    /// denial reason is being edited. Never carry this into the next ask.
    pub(super) more: bool,
    /// The reason editor belongs to this request. A 'v' selection asks for
    /// revision, otherwise the text is a constraint on a denial.
    pub(super) reason_mode: bool,
    pub(super) reason: String,
    /// First body row shown (long commands are scrollable).
    pub(super) scroll: usize,
}

impl Screen {
    /// Both kinds of review take the same focus precautions, including when
    /// the preceding review was already dismissed before this one arrived.
    pub(super) fn needs_review_focus(&mut self) -> bool {
        std::mem::replace(&mut self.review_seen, true)
            || !self.input.text.is_empty()
            || self.input.has_unsent()
            || self.overlay.is_some()
    }

    pub(super) fn pending_review_key(&mut self, key: KeyEvent) -> bool {
        let Some(overlay::Overlay::Changeset(panel)) = &mut self.overlay else {
            return false;
        };
        if !panel.draft_focus {
            return false;
        }
        if key.code == KeyCode::F(2)
            && key.modifiers.is_empty()
            && key.kind == KeyEventKind::Press
            && self.overlay_hit.get().is_some()
        {
            panel.draft_focus = false;
            // Never dispatch a following key using the pending view's hits.
            self.overlay_hit.set(None);
        } else if key.kind != KeyEventKind::Release {
            self.input.edit_key(key, usize::MAX, false);
            panel.draft_preview = self.input.text.clone();
        }
        true
    }

    pub(super) fn paste_review(&mut self, text: &str) -> bool {
        if let Some(pending) = self.front_approval_mut() {
            if pending.reason_mode {
                pending.reason.push_str(text);
            } else {
                pending.selection = None;
                pending.more = false;
                self.approval_draft_focus = true;
                self.approval_viewport.set(Default::default());
                self.input.paste(text);
            }
            return true;
        }
        if let Some(overlay::Overlay::Changeset(panel)) = &mut self.overlay {
            panel.paste(text);
            if !panel.editing() {
                panel.draft_focus = true;
                self.overlay_hit.set(None);
                self.input.paste(text);
                panel.draft_preview = self.input.text.clone();
            }
            return true;
        }
        false
    }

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
        approval.more = false;
        if crate::tools::is_edit_tool(&approval.ask.tool) {
            approval
                .ask
                .summary
                .push_str(&format!("\n  cwd: {}", self.cwd));
        }
        let queued_behind = self.approvals.len();
        if queued_behind == 0 {
            self.approval_draft_focus = self.needs_review_focus();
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

    pub(super) fn prune_approvals(&mut self) {
        let old = self.front_approval().map(|p| p.ask.id);
        self.approvals.retain(|p| !p.ask.reply.is_closed());
        if old != self.front_approval().map(|p| p.ask.id) {
            self.approval_viewport.set(Default::default());
            // A keystroke or mouse press may still be in flight for the old
            // question. Require a deliberate F2 before the next grant.
            self.approval_draft_focus = self.has_approval();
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

/// An explicit review key transfers focus but never grants permission.
pub(super) fn handle_approval(screen: &mut Screen, key: &KeyEvent) {
    if key.kind == KeyEventKind::Release {
        return;
    }
    if screen
        .front_approval()
        .is_none_or(|ask| ask.ask.reply.is_closed())
    {
        screen.prune_approvals();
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
            KeyCode::F(2)
                if key.modifiers.is_empty()
                    && key.kind == KeyEventKind::Press
                    && screen
                        .front_approval()
                        .is_some_and(|p| viewport.id == p.ask.id && viewport.page > 0) =>
            {
                screen.approval_draft_focus = false;
                screen.approval_viewport.set(Default::default());
                return;
            }
            _ => {
                screen.input.edit_key(*key, usize::MAX, false);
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
                    if p.selection == Some('v') && p.reason.trim().is_empty() {
                        return;
                    }
                    let reason = std::mem::take(&mut p.reason);
                    decision = Some(if p.selection == Some('v') {
                        Decision::Revise(reason)
                    } else {
                        Decision::Deny(Some(reason))
                    });
                }
                KeyCode::Esc => {
                    p.selection = None;
                    p.reason_mode = false;
                    p.reason.clear();
                    screen.approval_viewport.set(Default::default());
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
                    let keys = viewport.choices();
                    if keys.is_empty() {
                        return;
                    }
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
            let toggle_more =
                matches!(choice, KeyCode::Char('m' | 'M')) && viewport.offers(p.ask.id, 'm');
            if toggle_more || (choice == KeyCode::Esc && p.more) {
                p.more = !p.more;
                p.selection = None;
                screen.approval_viewport.set(Default::default());
                return;
            }
            decision = match choice {
                KeyCode::Char('y') | KeyCode::Char('Y') if viewport.offers(p.ask.id, 'y') => {
                    Some(Decision::Allow)
                }
                KeyCode::Char('t' | 'T') if p.ask.can_scope() && viewport.offers(p.ask.id, 't') => {
                    Some(Decision::AllowTask)
                }
                KeyCode::Char('a' | 'A') if p.ask.can_scope() && viewport.offers(p.ask.id, 'a') => {
                    Some(Decision::AllowSession)
                }
                KeyCode::Char('b' | 'B') if viewport.offers(p.ask.id, 'b') => {
                    Some(Decision::BlockTask)
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    Some(Decision::Deny(None))
                }
                KeyCode::Char(c @ ('r' | 'R' | 'v' | 'V'))
                    if viewport.offers(p.ask.id, c.to_ascii_lowercase()) =>
                {
                    p.selection = Some(c.to_ascii_lowercase());
                    p.reason_mode = true;
                    p.reason.clear();
                    screen.approval_viewport.set(Default::default());
                    None
                }
                _ => None,
            };
        }
    }
    if let Some(decision) = decision {
        resolve(screen, decision);
    }
}

pub(super) fn resolve(screen: &mut Screen, decision: Decision) {
    let Some(p) = screen.approvals.pop_front() else {
        return;
    };
    let verdict = match &decision {
        Decision::Allow => "manually allowed once".to_string(),
        Decision::AllowTask => "manually allowed for this task".to_string(),
        Decision::AllowSession => "manually allowed for this session".to_string(),
        Decision::Deny(None) => "denied".to_string(),
        Decision::Deny(Some(reason)) => format!("denied · {reason}"),
        Decision::Revise(reason) => format!("revision requested · {reason}"),
        Decision::BlockTask => "blocked commands and writes for this task".to_string(),
    };
    let feedback = match &decision {
        Decision::BlockTask => Some((
            Level::Warn,
            "Commands and writes blocked for the rest of this task.".into(),
        )),
        Decision::Revise(_) => Some((
            Level::Info,
            "Revision requested · further commands require review.".into(),
        )),
        Decision::AllowTask => Some((Level::Info, "This command is allowed for this task.".into())),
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
    screen.approval_viewport.set(Default::default());
    screen.approval_draft_focus = !screen.approvals.is_empty();
    if p.ask.reply.send(decision).is_err() {
        screen.flash("Approval expired");
        return;
    }
    screen.audit.notes.push(format!(
        "{} · {} · {verdict} · {}",
        p.ask.origin.label(),
        p.ask.tool,
        p.ask.summary
    ));
    if let Some((level, text)) = feedback {
        screen.push_notice(level, text);
    }
}
