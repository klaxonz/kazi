//! Answer feedback and repository review share a source-anchored notebook.
//! A model review gets only the chosen snapshot, never the live agent tools.
mod findings;
mod git;
mod notes;
mod view;
use super::{Agent, Input, Overlay, Screen};
use findings::{Finding, Fixes};
use git::Snapshot;
use notes::Notes;
use ratatui::{
    crossterm::event::{
        Event, KeyCode as K, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
};
use std::{cell::RefCell, collections::HashMap, path::PathBuf, sync::Arc};

const SCOPES: [(&str, &str); 6] = [
    ("staged", "Staged · HEAD to index"),
    ("unstaged", "Unstaged · index to working tree"),
    ("worktree", "All tracked · staged and unstaged separately"),
    ("base", "Base branch · merge base to HEAD"),
    ("commit", "Single commit · first parent to commit"),
    ("pr", "Pull request · number or URL · read only"),
];
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Closed,
    Picker,
    Target,
    Answer,
    Diff,
    Findings,
    Discuss,
    Response,
    Fixes,
}
#[derive(Default)]
struct Book {
    answers: HashMap<(usize, String), Notes>,
    snapshots: Vec<Case>,
}
struct Case {
    source: Arc<Snapshot>,
    notes: Notes,
    items: Vec<Finding>,
    cursor: usize,
    plan: Option<Fixes>,
    applied: bool,
    report: bool,
    reply: String,
}
enum Ready {
    Snapshot(Arc<Snapshot>),
    Findings(Vec<Finding>),
    Reply(String),
    Plan(Fixes),
    Apply,
}
struct Pending {
    task: tokio::task::JoinHandle<()>,
    rx: tokio::sync::oneshot::Receiver<Result<Ready, String>>,
    label: &'static str,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.task.abort()
    }
}
#[derive(Clone, Copy)]
enum Hit {
    Key(K),
    Scope(usize),
    Finding(usize),
}
#[derive(Default)]
pub(super) struct State {
    books: HashMap<(String, String), Book>,
    key: (String, String),
    answer: Option<(usize, String)>,
    case: usize,
    page: Page,
    scope: usize,
    field: Input,
    offset: usize,
    pending: Option<Pending>,
    status: String,
    return_to: Page,
    hits: RefCell<Vec<(Rect, Hit)>>,
    sending: bool,
    conflict: bool,
}
impl Screen {
    pub(super) fn begin_review(&mut self, arg: &str) {
        if self.busy {
            self.flash("Finish the active task before reviewing");
            return;
        }
        let state = &mut self.review;
        state.key = (self.cwd.clone(), self.session_name.clone());
        state.conflict = self
            .customs
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case("/review"));
        state.status.clear();
        state.offset = 0;
        state.return_to = Page::Closed;
        state.page = Page::Picker;
        let book = state.books.entry(state.key.clone()).or_default();
        if arg == "answer" {
            let t = &self.transcript;
            let index = if let Some(Overlay::Output(v)) = &self.overlay {
                (0..t.entries_len())
                    .rev()
                    .find(|i| t.assistant_at(*i) == Some(v.raw()))
            } else {
                self.focus
                    .get()
                    .filter(|i| t.assistant_at(*i).is_some())
                    .or_else(|| t.last_assistant_index())
            };
            let Some((i, source)) = index.and_then(|i| t.assistant_at(i).map(|text| (i, text)))
            else {
                state.page = Page::Closed;
                self.flash("Open an answer to annotate it");
                return;
            };
            let id = t.appended() - t.entries_len() + i;
            let key = (id, source.to_owned());
            book.answers
                .entry(key.clone())
                .or_insert_with(|| Notes::answer(&format!("Answer #{}", id + 1), source));
            state.answer = Some(key);
            state.page = Page::Answer;
        } else if arg == "last" {
            if book.snapshots.is_empty() {
                state.status = "No previous diff review".into()
            } else {
                state.case = state.case.min(book.snapshots.len() - 1);
                state.page = Page::Diff
            }
        } else if !arg.is_empty() {
            state.load(arg.to_owned())
        }
    }
    pub(super) fn review_event(&mut self, event: &Event, agent: Option<&Agent>) -> Option<String> {
        match self.review.event(event, agent) {
            Ok(Some(text)) => {
                self.attach.outgoing.literal = true;
                self.review.sending = true;
                Some(text)
            }
            Ok(None) => None,
            Err(e) => {
                self.review.status = e;
                None
            }
        }
    }
}
impl State {
    pub(super) fn open(&self) -> bool {
        self.page != Page::Closed
    }
    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn finish_send(&mut self, accepted: bool) {
        if !std::mem::take(&mut self.sending) {
            return;
        }
        if accepted {
            self.answer_mut().discard_draft();
            self.page = Page::Closed;
        } else {
            self.status = "Not sent · feedback retained".into()
        }
    }
    fn answer_mut(&mut self) -> &mut Notes {
        self.books
            .get_mut(&self.key)
            .unwrap()
            .answers
            .get_mut(self.answer.as_ref().unwrap())
            .unwrap()
    }
    fn current(&self) -> &Case {
        &self.books[&self.key].snapshots[self.case]
    }
    fn current_mut(&mut self) -> &mut Case {
        &mut self.books.get_mut(&self.key).unwrap().snapshots[self.case]
    }
    fn job(
        &mut self,
        label: &'static str,
        future: impl std::future::Future<Output = Result<Ready, String>> + Send + 'static,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = tx.send(future.await);
        });
        self.pending = Some(Pending { task, rx, label })
    }
    fn load(&mut self, target: String) {
        let root = PathBuf::from(&self.key.0);
        self.page = Page::Picker;
        self.job("Reading Git snapshot", async move {
            let s = tokio::task::spawn_blocking(move || git::snapshot(&root, &target))
                .await
                .map_err(|e| e.to_string())??;
            Ok(Ready::Snapshot(Arc::new(s)))
        })
    }
    pub(super) fn poll(&mut self, agent: Option<&Agent>) {
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        let ready = match pending.rx.try_recv() {
            Ok(r) => r,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => return,
            Err(_) => Err("Review cancelled".into()),
        };
        self.pending = None;
        self.offset = 0;
        self.status.clear();
        match ready {
            Err(e) => self.status = e,
            Ok(Ready::Snapshot(s)) => {
                if let Some(agent) = agent {
                    if let Err(error) = crate::tools::file::ensure_sandbox(
                        agent.ctx.sandbox_root.as_deref(),
                        &s.root,
                    ) {
                        self.status = error.0;
                        return;
                    }
                }
                let list = &mut self.books.get_mut(&self.key).unwrap().snapshots;
                self.case = if let Some(idx) = list.iter().position(|case| case.source == s) {
                    idx
                } else {
                    list.push(Case {
                        notes: Notes::diff(&s),
                        source: s,
                        items: vec![],
                        plan: None,
                        applied: false,
                        report: false,
                        reply: String::new(),
                        cursor: 0,
                    });
                    list.len() - 1
                };
                self.page = Page::Diff
            }
            Ok(Ready::Findings(items)) => {
                let case = self.current_mut();
                case.items = items;
                case.cursor = 0;
                case.report = true;
                case.plan = None;
                case.applied = false;
                self.page = Page::Findings;
            }
            Ok(Ready::Reply(reply)) => {
                let discussing = self.page == Page::Discuss;
                let case = self.current_mut();
                case.reply = reply;
                if discussing {
                    case.items[case.cursor].discussion = case.reply.clone()
                }
                self.page = Page::Response;
            }
            Ok(Ready::Plan(plan)) => {
                self.current_mut().plan = Some(plan);
                self.page = Page::Fixes
            }
            Ok(Ready::Apply) => {
                let case = self.current_mut();
                let result = agent
                    .ok_or_else(|| "Busy · no changes".to_string())
                    .and_then(|a| case.plan.as_ref().unwrap().apply(&a.ctx));
                case.applied = result.is_ok();
                self.page = Page::Findings;
                self.status = result
                    .map_or_else(|e| e, |_| "Applied to working tree only · v Recheck".into());
            }
        }
    }
    fn ask(&mut self, agent: &Agent, question: String, report: bool) {
        let s = self.current().source.clone();
        let provider = agent.provider.clone();
        let budget = agent.max_context_tokens();
        self.job("Read-only review", async move {
            fresh(s.clone()).await?;
            let text = findings::ask(provider, budget, &s, &question, report).await?;
            if report {
                Ok(Ready::Findings(findings::parse(&text, &s)?))
            } else {
                Ok(Ready::Reply(text))
            }
        })
    }
    fn event(&mut self, event: &Event, agent: Option<&Agent>) -> Result<Option<String>, String> {
        let key = match event {
            Event::Key(k) if k.kind == KeyEventKind::Press => Some(k.code),
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let hit =
                    self.hits.borrow().iter().find_map(|(r, k)| {
                        r.contains(Position::new(m.column, m.row)).then_some(*k)
                    });
                match hit {
                    Some(Hit::Key(code)) => Some(code),
                    Some(Hit::Scope(i)) if !self.waiting() => {
                        self.scope = i;
                        Some(K::Enter)
                    }
                    Some(Hit::Finding(i)) if !self.waiting() && self.page == Page::Findings => {
                        self.current_mut().cursor = i;
                        return Ok(None);
                    }
                    _ => None,
                }
            }
            Event::Mouse(m) if m.kind == MouseEventKind::ScrollDown => Some(K::Down),
            Event::Mouse(m) if m.kind == MouseEventKind::ScrollUp => Some(K::Up),
            _ => None,
        };
        if self.waiting() {
            if key == Some(K::Esc) {
                self.pending = None;
                self.status = "Cancelled · no changes".into()
            }
            return Ok(None);
        }
        if matches!(event,Event::Key(k) if k.modifiers==M::CONTROL && k.code==K::Char('c')) {
            self.page = Page::Closed;
            return Ok(None);
        }
        if matches!(self.page, Page::Diff | Page::Answer) {
            let answer = self.page == Page::Answer;
            let action = if answer {
                self.answer_mut().event(event)
            } else {
                self.current_mut().notes.event(event)
            };
            if matches!(event, Event::Key(_) | Event::Mouse(_)) {
                self.status.clear()
            }
            match action {
                notes::Action::Close => {
                    self.page = if answer { Page::Closed } else { self.return_to };
                    self.return_to = Page::Closed;
                }
                notes::Action::Send(text) if answer => return Ok(Some(text)),
                notes::Action::Send(text) => {
                    self.return_to = Page::Diff;
                    self.ask(agent.ok_or("Agent busy")?, text, false)
                }
                notes::Action::Analyze if !answer => self.ask(
                    agent.ok_or("Agent busy")?,
                    self.current().notes.feedback(),
                    true,
                ),
                notes::Action::Findings if !answer => {
                    if self.current().report {
                        self.page = Page::Findings;
                        self.return_to = Page::Closed
                    } else {
                        self.status = "a Analyze first".into()
                    }
                }
                _ => {}
            }
            return Ok(None);
        }
        if matches!(self.page, Page::Target | Page::Discuss) {
            if let Event::Paste(text) = event {
                self.field.insert_str(text);
                return Ok(None);
            }
        }
        let Some(key) = key else { return Ok(None) };
        self.status.clear();
        match self.page {
            Page::Picker => match key {
                K::Esc => self.page = Page::Closed,
                K::Up => self.scope = self.scope.saturating_sub(1),
                K::Down => self.scope = (self.scope + 1).min(SCOPES.len() - 1),
                K::Char('l') if !self.books[&self.key].snapshots.is_empty() => {
                    self.case = self.books[&self.key].snapshots.len() - 1;
                    self.page = Page::Diff
                }
                K::Enter => {
                    if self.scope < 3 {
                        self.load(SCOPES[self.scope].0.into())
                    } else {
                        self.page = Page::Target;
                        self.field = Input::default()
                    }
                }
                _ => {}
            },
            Page::Target | Page::Discuss => match key {
                K::Esc => {
                    self.page = if self.page == Page::Target {
                        Page::Picker
                    } else {
                        Page::Findings
                    }
                }
                K::Enter if !self.field.text.trim().is_empty() => {
                    if self.page == Page::Target {
                        self.load(format!(
                            "{} {}",
                            SCOPES[self.scope].0,
                            self.field.text.trim()
                        ))
                    } else {
                        let case = self.current();
                        let item = &case.items[case.cursor];
                        let q = format!(
                            "Discuss row {}: {}. Impact: {}\n{}\n{}",
                            item.row, item.evidence, item.impact, item.discussion, self.field.text
                        );
                        self.return_to = Page::Findings;
                        self.ask(agent.ok_or("Agent busy")?, q, false)
                    }
                }
                _ => {
                    if let Event::Key(k) = event {
                        self.field.edit_key(*k, 80, false)
                    }
                }
            },
            Page::Findings => self.finding_event(key, agent)?,
            Page::Response | Page::Fixes => match key {
                K::Esc => {
                    self.page = if self.page == Page::Fixes {
                        Page::Findings
                    } else {
                        self.return_to
                    };
                    self.return_to = Page::Closed;
                    self.offset = 0
                }
                K::Down | K::PageDown => self.offset += if key == K::Down { 1 } else { 6 },
                K::Up | K::PageUp => {
                    self.offset = self.offset.saturating_sub(if key == K::Up { 1 } else { 6 })
                }
                K::Char('y') if self.page == Page::Fixes => {
                    let source = self.current().source.clone();
                    self.job("Checking snapshot before write", async move {
                        fresh(source).await?;
                        Ok(Ready::Apply)
                    })
                }
                _ => {}
            },
            _ => {}
        }
        Ok(None)
    }
    fn finding_event(&mut self, key: K, agent: Option<&Agent>) -> Result<(), String> {
        let case = self.current_mut();
        if key == K::Esc {
            self.page = Page::Diff;
            self.return_to = Page::Closed;
            return Ok(());
        }
        if case.items.is_empty() {
            return Ok(());
        }
        let item = &mut case.items[case.cursor];
        match key {
            K::Down => case.cursor = (case.cursor + 1).min(case.items.len() - 1),
            K::Up => case.cursor = case.cursor.saturating_sub(1),
            K::Enter => {
                case.notes.focus(item.row - 1);
                self.return_to = Page::Findings;
                self.page = Page::Diff
            }
            K::Char('i') => {
                item.ignored = !item.ignored;
                item.selected = false
            }
            K::Char(' ') if !case.applied => {
                if item.patch(&case.source).is_none() {
                    return Err("No exact single-line fix · discuss or edit manually".into());
                }
                item.selected = !item.selected;
                item.ignored = false
            }
            K::Char('d') => {
                self.page = Page::Discuss;
                self.field = Input::default()
            }
            K::Char('f') if !case.applied => {
                let s = case.source.clone();
                let items = case.items.clone();
                let ctx = agent.ok_or("Agent busy")?.ctx.clone();
                self.job("Checking selected fixes", async move {
                    fresh(s.clone()).await?;
                    tokio::task::spawn_blocking(move || {
                        Fixes::prepare(&s, &items, &ctx).map(Ready::Plan)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                })
            }
            K::Char('v') if case.applied => {
                case.plan
                    .as_ref()
                    .unwrap()
                    .recheck(&case.source, &mut case.items);
                self.status = "Rechecked working tree · original Git scope unchanged".into()
            }
            _ => {}
        }
        Ok(())
    }
}
async fn fresh(s: Arc<Snapshot>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || git::fresh(&s))
        .await
        .map_err(|e| e.to_string())?
}
