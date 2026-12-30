//! User-entered commands live outside the transcript, input history and agent.
//! Only a deliberate chat submission may consume a pending shared result.
mod review;
mod runner;
use super::{
    theme::{sanitize_terminal, Theme},
    ui, Input, Screen,
};
use crate::{llm::CommandRecord, tools::ToolCtx};
use ratatui::{
    crossterm::event::{
        Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::Line,
    Frame,
};
use review::{Action, Review};
use runner::Running;
use std::cell::RefCell;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Local,
    Next,
    Shared,
}
impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::Local => "Local only",
            Self::Next => "Next message",
            Self::Shared => "Shared",
        }
    }
}
struct Entry {
    id: u64,
    record: CommandRecord,
    scope: Scope,
}
struct Edit {
    scope: Scope,
    input: Input,
    confirm: bool,
    error: Option<String>,
    scroll: usize,
}
struct Active {
    run: Running,
    scope: Scope,
    command: String,
}
#[derive(Clone, Copy)]
enum Hit {
    Key(K),
    Output,
    Toggle,
}
#[derive(Default)]
pub(super) struct Shell {
    edit: Option<Box<Edit>>,
    active: Option<Active>,
    entries: Vec<Entry>,
    review: Option<Review>,
    receipt: bool,
    pub(super) send_next: bool,
    hits: RefCell<Vec<(Rect, Hit)>>,
}
impl Shell {
    pub(super) fn modal(&self) -> bool {
        self.edit.is_some() || self.review.is_some() || self.running()
    }
    pub(super) fn running(&self) -> bool {
        self.active.is_some()
    }
    pub(super) fn stop(&mut self) {
        if let Some(active) = &mut self.active {
            active.run.stop()
        }
    }
    pub(super) fn poll(&mut self) {
        if let Some(active) = &mut self.active {
            if let Some(record) = active.run.poll() {
                let id = self.entries.len() as u64 + 1;
                self.entries.push(Entry {
                    id,
                    record,
                    scope: active.scope,
                });
                self.receipt = true;
                self.active = None;
                self.hits.borrow_mut().clear();
            }
        }
    }
    pub(super) fn add_to_message(&mut self, expanded: &mut String) {
        self.receipt = false;
        if !std::mem::take(&mut self.send_next) {
            return;
        }
        for entry in self.entries.iter_mut().filter(|e| e.scope == Scope::Next) {
            expanded.push_str("\n\n");
            expanded.push_str(&runner::share(&entry.record));
            entry.scope = Scope::Shared;
        }
    }
    pub(super) fn rows(&self, input: &str) -> u16 {
        if self.receipt {
            4
        } else if input.starts_with('!') || self.entries.iter().any(|e| e.scope == Scope::Next) {
            1
        } else {
            0
        }
    }
    fn button(&self, f: &mut Frame, area: &mut Rect, t: Theme, label: &str, hit: Hit) {
        use unicode_width::UnicodeWidthStr;
        let width = label.width() as u16;
        if width > area.width {
            return;
        }
        let r = Rect { width, ..*area };
        f.render_widget(Line::styled(label, t.key_style()), r);
        self.hits.borrow_mut().push((r, hit));
        let used = area.width.min(width + 3);
        area.x += used;
        area.width -= used;
    }
    fn pick(&self, event: &Event) -> Option<Hit> {
        let Event::Mouse(m) = event else { return None };
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }
        self.hits
            .borrow()
            .iter()
            .find(|(area, _)| area.contains(Position::new(m.column, m.row)))
            .map(|(_, h)| *h)
    }
    pub(super) fn receipt(&self, f: &mut Frame, area: Rect, t: Theme, draft: &str) {
        self.hits.borrow_mut().clear();
        if area.is_empty() {
            return;
        }
        let area = ui::inset(area, 3);
        let mut r = ui::row(area, 0);
        if draft.starts_with('!') {
            f.render_widget(
                Line::styled(
                    "Text · Enter sends to model · no command will run",
                    t.key_style(),
                ),
                r,
            );
            return;
        }
        let Some(e) = self.entries.last() else { return };
        let pending = self
            .entries
            .iter()
            .filter(|e| e.scope == Scope::Next)
            .count();
        let record = &e.record;
        let result = record.code.map_or_else(
            || sanitize_terminal(&record.notice),
            |c| format!("exit {c}"),
        );
        let tag = if self.receipt {
            let extra = if pending > 1 || (pending > 0 && e.scope == Scope::Local) {
                format!(" · {pending} pending")
            } else {
                String::new()
            };
            format!("You ran #{} · {result} · {}{extra}", e.id, e.scope.label())
        } else {
            format!("{pending} command result(s) · Next message")
        };
        let len = r.width.saturating_sub(15);
        f.render_widget(
            Line::styled(
                ui::fit(&tag, len.into(), t.glyphs.ellipsis),
                t.body().add_modifier(Modifier::BOLD),
            ),
            r,
        );
        r.x += len;
        r.width -= len;
        self.button(f, &mut r, t, "Alt+J Output", Hit::Output);
        if area.height > 1 {
            let command = format!(
                "$ {}",
                crate::tools::shell::approval_text(&record.command, false)
            );
            f.render_widget(
                Line::styled(
                    ui::fit(&command, area.width.into(), t.glyphs.ellipsis),
                    t.body(),
                ),
                ui::row(area, 1),
            );
            let tail = record
                .stderr
                .lines()
                .rev()
                .chain(record.stdout.lines().rev())
                .filter(|s| !s.trim().is_empty())
                .take(2)
                .collect::<Vec<_>>();
            for (i, s) in tail.into_iter().rev().enumerate() {
                f.render_widget(
                    Line::styled(
                        ui::fit(&sanitize_terminal(s), area.width.into(), t.glyphs.ellipsis),
                        Style::default().fg(t.dim),
                    ),
                    ui::row(area, i as u16 + 2),
                );
            }
        }
    }
    fn start_edit(&mut self, scope: Scope, command: String) {
        let mut input = Input::default();
        input.set_text(command);
        self.edit = Some(Box::new(Edit {
            scope,
            input,
            confirm: false,
            error: None,
            scroll: 0,
        }));
        self.hits.borrow_mut().clear();
    }
    fn open(&mut self) -> bool {
        let Some(i) = self.entries.len().checked_sub(1) else {
            return false;
        };
        self.review = Some(Review::new(i));
        true
    }
    pub(super) fn draw(&self, f: &mut Frame, t: Theme, cwd: &str, mode: &str) {
        self.hits.borrow_mut().clear();
        if let Some(panel) = &self.review {
            panel.draw(f, t, &self.entries);
            return;
        }
        let area = ui::inset(ui::layout::workspace(f.area()), 3);
        if area.height < 6 || area.width < 20 {
            f.render_widget(Line::styled("Resize · Ctrl+C stop", t.key_style()), area);
            return;
        }
        let row = |y| ui::row(area, y);
        let w = usize::from(area.width);
        let edit = self.edit.as_deref();
        let (scope, cmd) = if let Some(e) = edit {
            (e.scope, e.input.text.as_str())
        } else if let Some(a) = &self.active {
            (a.scope, a.command.as_str())
        } else {
            return;
        };
        let confirm = edit.is_some_and(|e| e.confirm);
        let title = if self.running() {
            "Running"
        } else if confirm {
            "Run this command?"
        } else {
            "User command"
        };
        f.render_widget(
            Line::styled(
                format!("{title} · {} · {mode}", scope.label()),
                t.key_style().add_modifier(Modifier::BOLD),
            ),
            row(0),
        );
        let mut footer = row(area.height - 1);
        ui::rule(f, row(1), t);
        let mut lines = Vec::new();
        let mut add = |raw: &str, style: Style| {
            for line in sanitize_terminal(raw).split('\n') {
                for s in super::split_rows(line, w, true) {
                    lines.push(Line::styled(s.to_owned(), style))
                }
            }
        };
        add(
            &format!("cwd: {}", crate::tools::shell::approval_text(cwd, false)),
            Style::default().fg(t.dim),
        );
        let explain = if scope == Scope::Next {
            "Command, cwd, status and limited output go with your next message."
        } else {
            "Command and output stay here. Only selected lines can be shared."
        };
        add(explain, Style::default().fg(t.dim));
        add(
            "Direct execution · Changes may not be undoable.",
            Style::default().fg(t.warn),
        );
        for risk in crate::tools::shell::command_risks(cmd) {
            add(risk, Style::default().fg(t.warn))
        }
        if let Some(e) = edit {
            if let Some(error) = &e.error {
                add(error, Style::default().fg(t.err))
            }
        }
        let prefix = if scope == Scope::Next { "! " } else { "!! " };
        let mut caret = None;
        if let Some(e) = edit.filter(|e| !e.confirm) {
            let (rows, y, x) = e.input.visual_rows(w.saturating_sub(4).max(1));
            caret = Some((lines.len() + y, x + prefix.len()));
            for (i, text) in rows.into_iter().enumerate() {
                let prefix = if i == 0 {
                    prefix
                } else {
                    &"   "[..prefix.len()]
                };
                lines.push(Line::styled(
                    format!("{prefix}{}", sanitize_terminal(&text)),
                    t.body().add_modifier(Modifier::BOLD),
                ))
            }
        } else {
            add(
                &format!("$ {}", crate::tools::shell::approval_text(cmd, false)),
                t.body().add_modifier(Modifier::BOLD),
            );
        }
        let available = usize::from(area.height - 4);
        let offset = if let Some((y, _)) = caret {
            (y + 1).saturating_sub(available)
        } else {
            edit.map_or(0, |e| e.scroll.min(lines.len().saturating_sub(1)))
        };
        let more = lines.len() > available;
        let mut y = 2;
        for line in lines.into_iter().skip(offset).take(available) {
            f.render_widget(line, row(y));
            y += 1
        }
        if let Some((cy, cx)) = caret {
            f.set_cursor_position(Position::new(
                area.x + cx as u16,
                area.y + 2 + (cy - offset) as u16,
            ))
        }
        if let Some(active) = &self.active {
            let tail = active.run.tail();
            let room = usize::from(area.height.saturating_sub(y + 2));
            for s in tail
                .lines()
                .rev()
                .take(room)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                f.render_widget(
                    Line::styled(
                        ui::fit(&sanitize_terminal(s), w, t.glyphs.ellipsis),
                        t.body(),
                    ),
                    row(y),
                );
                y += 1
            }
            self.button(f, &mut footer, t, "Ctrl+C Stop", Hit::Key(K::Char('c')));
        } else if confirm {
            if more {
                f.render_widget(
                    Line::styled("PgUp/PgDn scroll command", t.key_style()),
                    row(area.height - 2),
                )
            }
            self.button(f, &mut footer, t, "y Run once", Hit::Key(K::Char('y')));
            self.button(f, &mut footer, t, "Esc Edit", Hit::Key(K::Esc));
            self.button(f, &mut footer, t, "Ctrl+C Cancel", Hit::Key(K::Char('c')));
        } else {
            self.button(f, &mut footer, t, "Enter Review", Hit::Key(K::Enter));
            self.button(f, &mut footer, t, "Esc Send as text", Hit::Key(K::Esc));
            self.button(
                f,
                &mut footer,
                t,
                if scope == Scope::Local {
                    "Share next"
                } else {
                    "Local only"
                },
                Hit::Toggle,
            );
            self.button(f, &mut footer, t, "Ctrl+C Cancel", Hit::Key(K::Char('c')));
        }
    }
}

impl Screen {
    fn shell_available(&self) -> bool {
        self.overlay.is_none()
            && !self.exit_pending()
            && self.question.is_none()
            && !self.planning.opening
            && self.planning.review.is_none()
            && !self.contextual_keys
            && self.doctor.is_none()
            && !self.btw.open()
            && !self.attach.open
            && !self.has_approval()
            && !self.browse.get()
    }
    pub(super) fn shell_event(&mut self, event: &Event, ctx: Option<&ToolCtx>) -> bool {
        let ctx = ctx.filter(|_| !self.busy);
        if let Some(panel) = self.shell.review.as_mut() {
            match panel.event(event, &self.shell.entries) {
                Action::None => {}
                Action::Close => self.shell.review = None,
                Action::Insert(text) => {
                    self.shell.review = None;
                    // Output is quoted data, never a file request or a slash action.
                    if text.contains('@') || text.trim_start().starts_with('/') {
                        if self.input.attachments.len() != 0 {
                            self.flash("Insert this output in a draft without attachments");
                            return true;
                        }
                        self.input.attachments.literal = true;
                    }
                    self.input.insert_str(&text);
                    self.draft_changed();
                    self.flash("Selected output added to draft · review before sending");
                }
                Action::Recall(index) => {
                    if let Some(e) = self.shell.entries.get(index) {
                        let scope = if e.scope == Scope::Local {
                            Scope::Local
                        } else {
                            Scope::Next
                        };
                        let cmd = e.record.command.clone();
                        self.shell.review = None;
                        self.shell.start_edit(scope, cmd)
                    }
                }
            }
            return true;
        }
        let hit = self.shell.pick(event);
        if !self.shell.modal() {
            if !self.shell_available() {
                return false;
            }
            let Event::Key(k) = event else {
                return matches!(hit, Some(Hit::Output)) && self.shell.open();
            };
            if k.kind != KeyEventKind::Press {
                return false;
            }
            if k.modifiers == M::ALT && k.code == K::Char('j') {
                if !self.shell.open() {
                    self.flash("No user commands in this session")
                }
                return true;
            }
            if k.code != K::Char('!')
                || !(k.modifiers - M::SHIFT).is_empty()
                || !self.input.text.is_empty()
            {
                return false;
            }
            self.shell.start_edit(Scope::Next, String::new());
            return true;
        }
        if self.shell.running() {
            if matches!(hit, Some(Hit::Key(K::Char('c'))))
                || matches!(event,Event::Key(k) if k.code==K::Char('c')&&k.modifiers==M::CONTROL)
            {
                self.shell.stop()
            }
            return true;
        }
        let Some(edit) = self.shell.edit.as_mut() else {
            return true;
        };
        let key = match (event, hit) {
            (_, Some(Hit::Key(code))) => KeyEvent::new(
                code,
                if code == K::Char('c') {
                    M::CONTROL
                } else {
                    M::NONE
                },
            ),
            (_, Some(Hit::Toggle)) => {
                edit.scope = if edit.scope == Scope::Next {
                    Scope::Local
                } else {
                    Scope::Next
                };
                return true;
            }
            (Event::Key(k), _) if k.kind == KeyEventKind::Press => *k,
            (Event::Mouse(m), _) if edit.confirm => {
                match m.kind {
                    MouseEventKind::ScrollDown => edit.scroll = edit.scroll.saturating_add(1),
                    MouseEventKind::ScrollUp => edit.scroll = edit.scroll.saturating_sub(1),
                    _ => {}
                }
                return true;
            }
            (Event::Paste(text), _) if !edit.confirm => {
                if text.chars().any(char::is_control) {
                    edit.error = Some("Paste one command without control characters".into())
                } else {
                    edit.input.insert_str(text)
                }
                return true;
            }
            _ => return true,
        };
        edit.error = None;
        let plain = key.modifiers.is_empty();
        match key.code {
            K::Char('c') if key.modifiers == M::CONTROL => self.shell.edit = None,
            K::Esc if edit.confirm => {
                edit.confirm = false;
                edit.scroll = 0
            }
            K::Esc => {
                let prefix = if edit.scope == Scope::Next { "!" } else { "!!" };
                self.input
                    .insert_str(&format!("{prefix}{}", edit.input.text));
                self.shell.edit = None;
                self.draft_changed()
            }
            K::PageDown if edit.confirm => edit.scroll = edit.scroll.saturating_add(3),
            K::PageUp if edit.confirm => edit.scroll = edit.scroll.saturating_sub(3),
            K::Char('y') if edit.confirm && plain => {
                if let Some(ctx) = ctx {
                    let cmd = edit.input.text.trim();
                    match runner::start(ctx, cmd) {
                        Ok(run) => {
                            self.shell.active = Some(Active {
                                run,
                                scope: edit.scope,
                                command: cmd.to_owned(),
                            });
                            self.shell.edit = None;
                            self.shell.receipt = false;
                        }
                        Err(e) => {
                            edit.error = Some(e);
                            edit.confirm = false
                        }
                    }
                } else {
                    edit.error = Some("Session is busy".into())
                }
            }
            _ if edit.confirm => {}
            K::Char('!')
                if edit.input.text.is_empty()
                    && edit.scope == Scope::Next
                    && (key.modifiers - M::SHIFT).is_empty() =>
            {
                edit.scope = Scope::Local
            }
            K::Backspace if edit.input.text.is_empty() && plain => {
                if edit.scope == Scope::Local {
                    edit.scope = Scope::Next
                } else {
                    self.shell.edit = None
                }
            }
            K::Enter if plain => {
                if let Some(ctx) = ctx {
                    match runner::check(ctx, edit.input.text.trim()) {
                        Ok(()) => {
                            edit.confirm = true;
                            edit.scroll = 0
                        }
                        Err(e) => edit.error = Some(e),
                    }
                } else {
                    edit.error = Some("Session is busy".into())
                }
            }
            K::Enter | K::Tab => {}
            _ if super::input::is_newline(key.code, key.modifiers) => {}
            _ => edit.input.edit_key(key, usize::MAX, false),
        }
        self.shell.hits.borrow_mut().clear();
        true
    }
}
