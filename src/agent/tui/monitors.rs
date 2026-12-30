//! Confirm and manage session-owned checks. Polling and permissions belong to
//! the monitor service. A redraw or a delayed click must never start a check.
use std::cell::RefCell;

use ratatui::{
    crossterm::event::{Event, KeyCode as K, KeyEventKind, MouseButton, MouseEventKind},
    layout::{Position, Rect},
};

use super::ui;
use crate::agent::monitor::{Control, Snapshot, Source, Spec};

mod parse;
mod render;

pub(super) enum Action {
    Stay,
    Close,
    Start(Spec),
    Control(u64, Control),
}

enum View {
    Start(Spec),
    List,
    Cancel(u64),
    Invalid,
}

#[derive(Clone, Copy)]
enum Hit {
    Select(u64),
    Key(K),
}

#[derive(Default)]
struct Layout {
    hits: ui::Targets<Hit>,
    list: Rect,
    offset: usize,
    page: usize,
    limit: usize,
    shown: bool,
}

pub(super) struct Panel {
    cwd: String,
    session: String,
    view: View,
    rows: Vec<Snapshot>,
    selected: Option<u64>,
    failure: Option<String>,
    pending: bool,
    layout: RefCell<Layout>,
}

impl Panel {
    pub(super) fn open(
        cwd: &str,
        session: &str,
        verb: &str,
        args: &str,
        rows: Vec<Snapshot>,
    ) -> Self {
        let (view, selected, failure) = match parse::request(verb, args) {
            Ok(parse::Request::Start(spec)) => (View::Start(spec), None, None),
            Ok(parse::Request::List(id)) => {
                (View::List, id.or_else(|| rows.last().map(|r| r.id)), None)
            }
            Err(message) => (View::Invalid, None, Some(message)),
        };
        Self {
            cwd: cwd.into(),
            session: session.into(),
            rows,
            view,
            selected,
            failure,
            pending: false,
            layout: RefCell::default(),
        }
    }

    fn current(&self) -> Option<&Snapshot> {
        let id = self.selected?;
        self.rows.iter().find(|r| r.id == id)
    }

    fn reset(&mut self) {
        *self.layout.get_mut() = Layout::default();
        self.failure = None;
        self.pending = false;
    }

    pub(super) fn refresh(&mut self, rows: Vec<Snapshot>) {
        self.rows = rows;
        // Selection and button targets are IDs, not offsets into a mutable list.
        // Never retarget a missing check to a different running check.
        if let View::Cancel(_) = self.view {
            if !self.current().is_some_and(active) {
                self.view = View::List;
                self.reset();
            }
        }
    }

    pub(super) fn fail(&mut self, message: String) {
        self.reset();
        self.failure = Some(message);
    }

    pub(super) fn started(&mut self, id: u64) {
        self.view = View::List;
        self.selected = Some(id);
        self.reset();
    }

    fn select(&mut self, id: u64) {
        if matches!(self.view, View::List) && self.rows.iter().any(|r| r.id == id) {
            self.selected = Some(id);
            self.reset();
        }
    }

    fn scroll(&mut self, delta: isize) {
        let layout = self.layout.get_mut();
        layout.offset = layout.offset.saturating_add_signed(delta).min(layout.limit);
    }

    pub(super) fn event(&mut self, event: &Event) -> Action {
        let key = match event {
            Event::Key(k)
                if k.modifiers.is_empty()
                    && (k.kind == KeyEventKind::Press
                        || (k.kind == KeyEventKind::Repeat
                            && matches!(k.code, K::Up | K::Down | K::PageUp | K::PageDown))) =>
            {
                k.code
            }
            Event::Mouse(m) => {
                let pos = Position::new(m.column, m.row);
                let layout = self.layout.get_mut();
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => match layout.hits.at(pos) {
                        Some(Hit::Select(id)) => {
                            self.select(id);
                            return Action::Stay;
                        }
                        Some(Hit::Key(key)) => key,
                        None => return Action::Stay,
                    },
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let up = m.kind == MouseEventKind::ScrollUp;
                        if !layout.list.contains(pos) {
                            self.scroll(if up { -3 } else { 3 });
                            return Action::Stay;
                        }
                        if up {
                            K::Up
                        } else {
                            K::Down
                        }
                    }
                    _ => return Action::Stay,
                }
            }
            _ => return Action::Stay,
        };
        let layout = self.layout.get_mut();
        match key {
            K::Esc if matches!(self.view, View::Cancel(_)) => {
                self.view = View::List;
                self.reset();
            }
            K::Esc => return Action::Close,
            K::Home => layout.offset = 0,
            K::End => layout.offset = layout.limit,
            K::PageUp | K::PageDown => {
                let step = layout.page.saturating_sub(1).max(1) as isize;
                self.scroll(if key == K::PageUp { -step } else { step });
            }
            K::Up | K::Down => {
                let up = key == K::Up;
                if matches!(self.view, View::List) && self.rows.len() > 1 {
                    let index = self.rows.iter().position(|r| self.selected == Some(r.id));
                    let count = self.rows.len();
                    let next = index.map_or(0, |i| (i + if up { count - 1 } else { 1 }) % count);
                    self.select(self.rows[next].id);
                } else {
                    self.scroll(if up { -1 } else { 1 });
                }
            }
            _ if !layout.shown || self.pending => {}
            K::Char('y') => match &self.view {
                View::Start(spec) => {
                    self.pending = true;
                    return Action::Start(spec.clone());
                }
                View::Cancel(id) if self.current().is_some_and(active) => {
                    let id = *id;
                    self.view = View::List;
                    self.reset();
                    return Action::Control(id, Control::Cancel);
                }
                _ => {}
            },
            K::Char('p' | 'r' | 'c') if matches!(self.view, View::List) => {
                let Some(row) = self.current().filter(|r| active(r)) else {
                    return Action::Stay;
                };
                let id = row.id;
                let action = match (key, row.state.as_str()) {
                    (K::Char('p'), "Running") => Action::Control(id, Control::Pause),
                    (K::Char('r'), "Paused") => Action::Control(id, Control::Resume),
                    (K::Char('c'), _) => {
                        self.view = View::Cancel(id);
                        Action::Stay
                    }
                    _ => return Action::Stay,
                };
                self.reset();
                return action;
            }
            _ => {}
        }
        Action::Stay
    }
}

fn active(row: &Snapshot) -> bool {
    matches!(row.state.as_str(), "Running" | "Paused")
}

#[cfg(test)]
mod tests;
