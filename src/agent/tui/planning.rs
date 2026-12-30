//! A plan is a proposal, separate from live todo progress and tool grants.
use super::{
    plan_review::{Action, Book, Panel},
    Level, Screen,
};
use crate::agent::Agent;
use crate::tools::{Permission, PermissionMode as Mode};
use ratatui::crossterm::event::Event;
use std::time::{Duration, Instant};

const COMPLETION_HOLD: Duration = Duration::from_secs(2);

/// The last checklist and its disposition travel with this session's task
/// archive. Never persist a monotonic clock or manufacture a review version.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Progress {
    task: u64,
    steps: Vec<(String, String)>,
    pinned: bool,
    settled: bool,
}

#[derive(Default)]
pub(super) struct Planning {
    pub book: Book,
    pub review: Option<Panel>,
    pub updated: bool,
    pub opening: bool,
    pub generated: bool,
    pub tool_failed: bool,
    pub deadline: Option<Instant>,
}

impl Planning {
    /// Check only the current screen's deadline. There are no queued hide
    /// messages to survive a switch or race with publication of a new plan.
    pub(super) fn expire(&mut self, now: Instant) {
        self.deadline.take_if(|until| *until <= now);
    }
}

// The more restrictive of the live permission and the one shown for this
// proposal. In particular a resumed session cannot restore an old Auto grant.
fn effective(permission: &Permission, book: &Book) -> Mode {
    let previous = Mode::parse(&book.authority);
    let current = permission.after_plan();
    for mode in [Mode::ReadOnly, Mode::Review, Mode::Edit] {
        if current == mode || previous == Some(mode) {
            return mode;
        }
    }
    current
}

impl Screen {
    pub(super) fn begin_plan_turn(&mut self) {
        // A follow-up immediately reclaims the row. A previous deadline can
        // never target another plan, even if task IDs or step texts repeat.
        self.planning.deadline = None;
        self.planning.updated = false;
        self.planning.tool_failed = false;
    }

    pub(super) fn update_progress(&mut self, items: Vec<(String, String)>) {
        // The engine also emits the existing snapshot on the first unrelated
        // tool round of a new task. Do not re-open or reassign it.
        if !self.planning.updated && self.todos == items {
            return;
        }
        self.todos = items;
        self.publish_progress();
    }

    fn publish_progress(&mut self) {
        let pinned = self.planning.book.progress.as_ref().is_some_and(|p| {
            p.pinned
                && (!p.settled || p.task == self.current_task)
                && p.steps
                    .iter()
                    .map(|s| &s.0)
                    .eq(self.todos.iter().map(|s| &s.0))
        });
        self.planning.deadline = None;
        self.planning.book.progress = Some(Progress {
            task: self.current_task,
            steps: self.todos.clone(),
            pinned,
            settled: false,
        });
    }

    pub(super) fn finish_progress(&mut self) {
        if self.has_approval() || self.changeset_reply.is_some() || self.question.is_some() {
            return;
        }
        let Some(progress) = self.planning.book.progress.as_mut() else {
            return;
        };
        if progress.task != self.current_task
            || self.todos.is_empty()
            || self.todos.iter().any(|s| s.1 != "completed")
            || self.planning.book.active
            || self.planning.tool_failed
        {
            return;
        }
        let Some(r) = self.transcript.task_receipt(progress.task) else {
            return;
        };
        if !r.condensed()
            || (r.audit.check_configured && r.check.is_none())
            || r.audit
                .notes
                .iter()
                .any(|n| n.starts_with("Checkpoint capture failed"))
            || r.audit.tools.iter().any(|t| t.unknown_effect())
        {
            return;
        }
        progress.settled = true;
        if !progress.pinned {
            self.planning.deadline = Some(Instant::now() + COMPLETION_HOLD);
        }
    }

    pub(super) fn plan_visible(&self) -> bool {
        !self.todos.is_empty()
            && (self.planning.deadline.is_some()
                || self.planning.book.active
                || self.planning.opening
                || self
                    .planning
                    .book
                    .progress
                    .as_ref()
                    .is_none_or(|p| p.pinned || !p.settled))
    }

    pub(super) fn plan_pinned(&self) -> bool {
        self.planning
            .book
            .progress
            .as_ref()
            .is_some_and(|p| p.pinned)
    }

    pub(super) fn pin_plan(&mut self, pinned: bool) {
        if self.todos.is_empty() {
            self.flash("No plan yet");
            return;
        }
        let previous = self.planning.book.progress.clone();
        self.planning
            .book
            .progress
            .get_or_insert_with(|| Progress {
                task: self.current_task,
                steps: self.todos.clone(),
                pinned,
                settled: false,
            })
            .pinned = pinned;
        if !self.busy && !self.record_plan_change() {
            self.planning.book.progress = previous;
            return;
        }
        self.planning.deadline = None;
        self.flash(if pinned {
            "Plan pinned · /plan unpin"
        } else {
            "Plan unpinned"
        });
    }

    pub(super) fn restore_plan(&mut self, agent: &Agent, mut book: Book) {
        let permission = &agent.ctx.permission;
        // There is no in-flight model request after a process restart.
        book.revising = false;
        if book.active {
            book.authority = effective(permission, &book).as_str().into();
            permission.set(Mode::Plan);
            self.mode = permission.get();
        }
        self.todos = book
            .progress
            .as_ref()
            .map_or_else(|| book.steps(), |p| p.steps.clone());
        self.planning = Planning::default();
        if let Some(list) = &agent.ctx.todos {
            list.replace(
                self.todos
                    .iter()
                    .map(|(content, status)| crate::tools::todo::TodoItem {
                        content: content.clone(),
                        status: status.clone(),
                    })
                    .collect(),
            );
        }
        self.planning.book = book;
    }

    pub(super) fn plan_result(&mut self, success: bool, permission: &Permission) {
        self.question = None;
        let updated = std::mem::take(&mut self.planning.updated);
        // A no-op publication can be coalesced by the engine. Keep it bound
        // to the publishing task even when its final text was unchanged.
        if updated
            && self
                .planning
                .book
                .progress
                .as_ref()
                .is_none_or(|p| p.task != self.current_task || p.steps != self.todos)
        {
            self.publish_progress();
        }
        // Keep each task's final checklist even after a later plan replaces
        // the live one. Intermediate tool results remain in message history.
        if updated && !self.todos.is_empty() {
            use std::fmt::Write;
            let mut note = String::from("Checklist");
            for (step, state) in &self.todos {
                let mark = match state.as_str() {
                    "completed" => "x",
                    "in_progress" => ">",
                    _ => " ",
                };
                let _ = write!(note, "\n[{mark}] {step}");
            }
            self.audit.notes.push(note);
        }
        let book = &mut self.planning.book;
        if !updated || self.todos.is_empty() || !success {
            // A revision request is not a version. Never approve a partial tool
            // result. An unchanged proposal is still available for editing.
            book.revising = false;
            if updated && !book.matches(book.latest(), &self.todos) {
                book.active = false;
            }
            return;
        }
        if permission.get() == Mode::Plan {
            book.authority = effective(permission, book).as_str().into();
            if book.approved.is_some() {
                book.revising = true;
            }
            book.record(&self.todos);
            book.active = true;
            self.planning.opening = true;
            self.queue_paused |= !self.queued.is_empty();
        } else if book.latest() != 0 && book.matches(book.latest(), &self.todos) {
            book.record(&self.todos);
        }
    }

    pub(super) fn show_plan_review(&mut self, permission: &Permission) -> bool {
        let book = &mut self.planning.book;
        if self.busy
            || book.latest() == 0
            || (!book.active && !self.todos.is_empty() && !book.matches(book.latest(), &self.todos))
        {
            return false;
        }
        if book.active && permission.get() == Mode::Plan {
            book.authority = effective(permission, book).as_str().into();
        }
        self.planning.review = Some(Panel::new(book));
        self.planning.opening = false;
        true
    }

    pub(super) fn record_plan_change(&mut self) -> bool {
        self.state.dirty = true;
        if let Err(e) = self.save_state() {
            self.push_notice(Level::Error, format!("Plan not saved · {e}"));
            return false;
        }
        true
    }

    pub(super) fn plan_event(&mut self, event: Event, permission: &Permission) -> Option<String> {
        let panel = self.planning.review.as_mut()?;
        let book = &mut self.planning.book;
        let action = match event {
            Event::Key(k) => panel.key(k, book),
            Event::Mouse(m) => panel.mouse(m, book),
            Event::Paste(text) => {
                panel.paste(&text);
                return None;
            }
            _ => return None,
        };
        let (version, prompt, approve) = match action {
            Action::None => return None,
            Action::Changed => {
                self.record_plan_change();
                return None;
            }
            Action::Close => {
                self.planning.review = None;
                self.flash("Review closed · /plan to reopen");
                return None;
            }
            Action::Approve { version, prompt } => (version, prompt, true),
            Action::Revise { version, prompt } => (version, prompt, false),
        };
        self.planning.review = None;
        if self.busy
            || self.rewind_conflict
            || !book.active
            || permission.get() != Mode::Plan
            || !book.matches(version, &self.todos)
            || book.approved.is_some()
            || book.revising
            || book.authority != effective(permission, book).as_str()
        {
            self.flash("Plan or permission changed · review the latest /plan");
            return None;
        }
        let authority = effective(permission, book);
        let old = book.clone();
        if approve {
            book.approved = Some(version);
            book.active = false;
        } else {
            book.revising = true;
        }
        if !self.record_plan_change() {
            self.planning.book = old;
            return None;
        }
        if approve {
            permission.end_plan();
            if permission.get() != authority {
                permission.set(authority);
            }
            self.mode = permission.get();
        }
        self.planning.generated = true;
        Some(prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        commands::run_command,
        tests::{frame_rows, stub_agent, test_screen},
        transcript::TaskStatus,
        Overlay, SessionState,
    };
    use super::*;
    use ratatui::crossterm::event::KeyCode;

    fn key(k: KeyCode) -> Event {
        Event::Key(k.into())
    }

    fn frame(s: &Screen, w: u16, h: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| s.draw(f)).unwrap();
        frame_rows(&terminal).join("\n")
    }

    fn completed(s: &mut Screen) {
        s.current_task += 1;
        s.begin_task("update the project");
        s.planning.updated = true;
        s.update_progress(vec![("verify timeout".into(), "completed".into())]);
        s.plan_result(true, &Permission::new(Mode::Review));
        s.show_task_result(TaskStatus::Completed, None);
        s.busy = false;
    }

    #[test]
    fn expiration_reclaims_the_plan_row_and_sidebar_without_moving_the_reader() {
        for (w, h) in [(80, 24), (120, 34)] {
            let mut s = test_screen();
            s.sidebar = true;
            for index in 0..80 {
                s.transcript.push_assistant(format!("message {index}"));
            }
            completed(&mut s);
            let deadline = s.planning.deadline.unwrap();
            s.planning.expire(deadline - Duration::from_millis(1));
            let first = frame(&s, w, h);
            let progress = if w == 80 { "1/1 done" } else { "1 / 1" };
            assert!(first.contains(progress), "{first}");
            s.scroll_up(20);
            frame(&s, w, h);
            let before = s.reading.get().unwrap();
            s.planning.expire(deadline);
            let after = frame(&s, w, h);
            assert!(
                !after.contains(progress) && !after.contains("Workspace"),
                "{after}"
            );
            let anchor = s.reading.get().unwrap();
            assert_eq!((anchor.entry, anchor.offset), (before.entry, before.offset));
            assert_eq!(s.todos[0].0, "verify timeout");
            s.queued.push_back("another task".into());
            let queued = frame(&s, w, h);
            assert!(
                queued.contains("another task") && !queued.contains(progress),
                "{queued}"
            );
        }
    }

    #[test]
    fn unrelated_tool_snapshots_never_revive_completed_plans_or_expire_new_ones() {
        let mut s = test_screen();
        completed(&mut s);
        let old = s.planning.deadline.unwrap();
        let saved = serde_json::to_string(&s.planning.book).unwrap();
        s.current_task += 1;
        s.begin_task("follow-up");
        assert!(!s.plan_visible());
        s.update_progress(s.todos.clone());
        assert!(!s.plan_visible());
        s.planning.updated = true;
        s.update_progress(vec![("new work".into(), "in_progress".into())]);
        s.planning.expire(old);
        assert!(s.plan_visible());
        let new = s.planning.book.clone();
        s.restore_plan(&stub_agent(), serde_json::from_str(&saved).unwrap());
        assert!(!s.plan_visible());
        assert_eq!(s.todos[0].0, "verify timeout");
        s.restore_plan(&stub_agent(), new);
        s.planning.expire(old);
        assert!(s.plan_visible());
        assert_eq!(s.todos[0].0, "new work");
    }

    #[test]
    fn unchecked_failed_and_pending_work_stays_visible_even_with_all_steps_marked_done() {
        for condition in [
            "cancel",
            "check",
            "not run",
            "denied",
            "tool",
            "proposal",
            "unfinished",
        ] {
            let mut s = test_screen();
            let permission = Permission::new(Mode::Review);
            s.current_task = 1;
            s.begin_task("verify");
            s.planning.updated = true;
            let step = if condition == "unfinished" {
                "in_progress"
            } else {
                "completed"
            };
            s.update_progress(vec![("verify timeout".into(), step.into())]);
            let mut status = TaskStatus::Completed;
            match condition {
                "cancel" => status = TaskStatus::Cancelled,
                "check" => s.task_check = Some(("test".into(), false)),
                "not run" => s.audit.check_configured = true,
                "denied" => s.audit.notes.push("Permission · Denied · command".into()),
                "tool" => s.planning.tool_failed = true,
                "proposal" => permission.set(Mode::Plan),
                _ => {}
            }
            s.plan_result(status == TaskStatus::Completed, &permission);
            s.show_task_result(status, None);
            assert!(s.planning.deadline.is_none(), "{condition}");
            s.begin_plan_turn();
            assert!(s.plan_visible(), "{condition}");
        }
    }

    #[tokio::test]
    async fn plan_pin_is_per_checklist_and_command_reopens_the_archived_steps() {
        let mut s = test_screen();
        completed(&mut s);
        s.begin_plan_turn();
        let mut sess = SessionState {
            cfg: Default::default(),
            provider: None,
            model: None,
            session_name: "sess".into(),
            config_file: None,
            jobs: None,
        };
        let perm = Permission::new(Mode::Review);
        let slot = std::sync::Arc::new(tokio::sync::Mutex::new(None));
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        run_command("plan", &mut s, &slot, &mut sess, &perm, &tx).await;
        assert!(
            matches!(&s.overlay,Some(Overlay::Work(panel)) if panel.reader().unwrap().raw().contains("[x] verify timeout"))
        );
        s.close_overlay();
        assert!(!s.plan_visible());
        run_command("plan pin", &mut s, &slot, &mut sess, &perm, &tx).await;
        s.begin_plan_turn();
        assert!(s.plan_visible() && s.plan_pinned());
        let saved = serde_json::to_string(&s.planning.book).unwrap();
        s.restore_plan(&stub_agent(), serde_json::from_str(&saved).unwrap());
        assert!(s.plan_visible() && s.plan_pinned());
        run_command("plan unpin", &mut s, &slot, &mut sess, &perm, &tx).await;
        assert!(!s.plan_visible());
        assert_eq!(perm.get(), Mode::Review);
        s.pin_plan(true);
        s.update_progress(vec![("different checklist".into(), "pending".into())]);
        assert!(s.plan_visible() && !s.plan_pinned());
    }

    #[test]
    fn approval_cannot_change_the_authority_or_the_version_under_review() {
        for base in [Mode::ReadOnly, Mode::Review, Mode::Yolo] {
            let permission = Permission::new(base);
            permission.set(Mode::Plan);
            let mut s = test_screen();
            s.todos = vec![("change timeout".into(), "pending".into())];
            s.planning.updated = true;
            s.plan_result(true, &permission);
            assert!(s.show_plan_review(&permission));
            s.plan_event(key(KeyCode::Char('a')), &permission);
            // A stale Enter cannot approve the replacement.
            s.todos[0].0 = "change retries".into();
            assert!(s.plan_event(key(KeyCode::Enter), &permission).is_none());
            assert_eq!(permission.get(), Mode::Plan);
            assert_eq!(s.planning.book.approved, None);
            s.planning.updated = true;
            s.plan_result(true, &permission);
            s.show_plan_review(&permission);
            s.plan_event(key(KeyCode::Char('a')), &permission);
            let prompt = s.plan_event(key(KeyCode::Enter), &permission).unwrap();
            assert!(prompt.starts_with("Approved plan v2"));
            assert_eq!(permission.get(), base);
            assert_eq!(s.planning.book.approved, Some(2));
        }
    }

    #[test]
    fn stored_proposal_does_not_override_session_policy() {
        let original = Permission::new(Mode::ReadOnly);
        original.set(Mode::Plan);
        let mut s = test_screen();
        s.todos = vec![("inspect".into(), "pending".into())];
        s.planning.updated = true;
        s.plan_result(true, &original);
        let session = Permission::new(Mode::Yolo);
        session.set(Mode::Plan);
        s.show_plan_review(&session);
        s.plan_event(key(KeyCode::Char('a')), &session);
        assert!(s.plan_event(key(KeyCode::Enter), &session).is_some());
        assert_eq!(session.get(), Mode::ReadOnly);
    }
}
