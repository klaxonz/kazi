//! A plan is a proposal, separate from live todo progress and tool grants.
use super::{
    plan_review::{Action, Book, Panel},
    Level, Screen,
};
use crate::agent::Agent;
use crate::tools::{Permission, PermissionMode as Mode};
use ratatui::crossterm::event::Event;

#[derive(Default)]
pub(super) struct Planning {
    pub book: Book,
    pub review: Option<Panel>,
    pub updated: bool,
    pub opening: bool,
    pub generated: bool,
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
    pub(super) fn restore_plan(&mut self, agent: &Agent, mut book: Book) {
        let permission = &agent.ctx.permission;
        // There is no in-flight model request after a process restart.
        book.revising = false;
        if book.active {
            book.authority = effective(permission, &book).as_str().into();
            permission.set(Mode::Plan);
            self.mode = permission.get();
        }
        self.todos = book.steps();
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
        if self.busy || book.latest() == 0 {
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
    use super::super::tests::test_screen;
    use super::*;
    use ratatui::crossterm::event::KeyCode;

    fn key(k: KeyCode) -> Event {
        Event::Key(k.into())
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
