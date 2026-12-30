//! The dashboard paints a snapshot. Only the runtime owns sessions and
//! approval senders, and it must recheck both IDs before applying a decision.
use std::path::PathBuf;

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::input::Input;
use super::theme::{sanitize_terminal, Theme};
use super::ui::{self, ActionRow, Targets};
use crate::tools::{Decision, PermissionMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum State {
    Waiting,
    Running,
    Completed,
    Failed,
    Stopped,
    Idle,
}

#[derive(Debug, Clone)]
pub(super) struct Approval {
    pub id: u64,
    pub tool: String,
    pub summary: String,
    pub origin: String,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone)]
pub(super) struct Row {
    pub id: u64,
    pub title: String,
    pub cwd: PathBuf,
    pub branch: String,
    pub model: String,
    pub mode: PermissionMode,
    pub state: State,
    pub activity: String,
    pub preview: String,
    pub elapsed: String,
    pub pinned: bool,
    pub approval: Option<Approval>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NewTask {
    pub title: String,
    pub cwd: PathBuf,
    pub worktree: bool,
    pub model: String,
    pub mode: PermissionMode,
    pub prompt: String,
    pub enter: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Back,
    Open(u64),
    Stop(u64),
    Close(u64),
    Retry(u64),
    Pin(u64),
    Rename(u64, String),
    Reply(u64, String),
    Approve(u64, u64, Decision),
    New(NewTask),
    Quit,
}

#[derive(Default)]
pub(super) struct Dashboard {
    selected: Option<u64>,
    rows: Vec<Row>,
    order: Vec<u64>,
    by_directory: bool,
    top: usize,
    page: usize,
    filter: Input,
    view: View,
    hits: Targets<Target>,
    message: String,
    budget: usize,
    confirm_visible: bool,
}

#[derive(Default)]
enum View {
    #[default]
    List,
    Find,
    New(Box<Form>),
    Edit {
        id: u64,
        rename: bool,
        input: Box<Input>,
    },
    Review {
        id: u64,
        ask: u64,
        offset: usize,
        ready: bool,
    },
    Confirm(Action),
}

#[derive(Clone, Copy)]
enum Target {
    Select(u64),
    Key(KeyCode),
    Field(usize),
    Review(u64, u64),
    Decide(u64, u64, bool),
}

struct Form {
    fields: [Input; 4],
    focus: usize,
    mode: PermissionMode,
    worktree: bool,
    enter: bool,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::Idle => "Idle",
        }
    }

    fn busy(self) -> bool {
        matches!(self, Self::Waiting | Self::Running)
    }

    fn style(self, theme: Theme) -> Style {
        Style::default().fg(match self {
            Self::Waiting => theme.warn,
            Self::Running => theme.accent,
            Self::Failed => theme.err,
            _ => theme.dim,
        })
    }
}

fn input(value: &str) -> Input {
    let mut field = Input::default();
    field.set_text(value.to_owned());
    field
}

impl Dashboard {
    pub(super) fn select(&mut self, id: u64) {
        self.hits = Targets::default();
        self.selected = Some(id);
    }

    pub(super) fn feedback(&mut self, message: impl Into<String>) {
        self.message = message.into();
    }

    pub(super) fn is_editing(&self) -> bool {
        !matches!(self.view, View::List)
    }

    pub(super) fn clear_editor(&mut self) {
        self.view = View::List;
        self.hits = Targets::default();
        self.confirm_visible = false;
        self.message.clear();
    }

    pub(super) fn confirm_quit(&mut self, rows: &[Row]) {
        self.clear_editor();
        self.rows = rows.to_vec();
        self.view = View::Confirm(Action::Quit);
    }

    pub(super) fn new_task(&mut self, row: &Row) {
        self.clear_editor();
        self.view = View::New(Box::new(Form {
            fields: [
                input(""),
                input(""),
                input(&row.cwd.to_string_lossy()),
                input(&row.model),
            ],
            focus: 0,
            mode: row.mode,
            worktree: false,
            enter: true,
        }));
    }
}

const PROMPT: usize = 0;
const TITLE: usize = 1;
const DIRECTORY: usize = 2;
const WORKTREE: usize = 3;
const MODEL: usize = 4;
const PERMISSION: usize = 5;
const DESTINATION: usize = 6;
const LABELS: [&str; 7] = [
    "Prompt",
    "Title",
    "Directory",
    "Worktree",
    "Model",
    "Permission",
    "After start",
];

impl Form {
    fn field(&self) -> Option<usize> {
        match self.focus {
            PROMPT | TITLE | DIRECTORY => Some(self.focus),
            MODEL => Some(3),
            _ => None,
        }
    }

    fn change(&mut self, step: isize) {
        match self.focus {
            WORKTREE => self.worktree = !self.worktree,
            PERMISSION => {
                let modes = PermissionMode::ALL;
                let index = modes.iter().position(|mode| *mode == self.mode).unwrap();
                self.mode =
                    modes[(index as isize + step).rem_euclid(modes.len() as isize) as usize];
            }
            DESTINATION => self.enter = !self.enter,
            _ => {}
        }
    }

    fn submit(&self) -> Result<NewTask, &'static str> {
        let [prompt, title, cwd, model] = &self.fields;
        if cwd.text.trim().is_empty() {
            return Err("Enter a directory.");
        }
        if model.text.trim().is_empty() {
            return Err("Enter a model.");
        }
        Ok(NewTask {
            title: title.text.trim().into(),
            cwd: cwd.text.trim().into(),
            model: model.text.trim().into(),
            prompt: prompt.text.clone(),
            mode: self.mode,
            worktree: self.worktree,
            enter: self.enter,
        })
    }
}

impl Dashboard {
    fn selected_row(&self) -> Option<&Row> {
        let id = self.selected?;
        self.rows
            .iter()
            .find(|r| r.id == id && self.order.contains(&id))
    }

    fn approval(&self, id: u64, ask: u64) -> Option<&Approval> {
        self.rows
            .iter()
            .find(|r| r.id == id)?
            .approval
            .as_ref()
            .filter(|a| a.id == ask)
    }

    fn review(&mut self, id: u64, ask: u64) {
        if self.approval(id, ask).is_some() {
            self.view = View::Review {
                id,
                ask,
                offset: 0,
                ready: false,
            };
            self.hits = Targets::default();
        }
    }

    fn decide(&mut self, id: u64, ask: u64, allow: bool) -> Action {
        let View::Review {
            id: owner,
            ask: request,
            ready,
            ..
        } = self.view
        else {
            return Action::None;
        };
        if (owner, request) != (id, ask) || self.approval(id, ask).is_none() {
            self.feedback("Request expired. Return to the dashboard.");
            return Action::None;
        }
        if allow && !ready {
            self.feedback("Read the full request before allowing.");
            return Action::None;
        }
        self.clear_editor();
        Action::Approve(
            id,
            ask,
            if allow {
                Decision::Allow
            } else {
                Decision::Deny(None)
            },
        )
    }

    fn paste(&mut self, value: String) {
        let (field, multiline) = match &mut self.view {
            View::Find => (&mut self.filter, false),
            View::New(form) => {
                let Some(i) = form.field() else { return };
                (&mut form.fields[i], i == PROMPT)
            }
            View::Edit { input, rename, .. } => (input.as_mut(), !*rename),
            _ => return,
        };
        let clean = sanitize_terminal(&value);
        if multiline {
            field.insert_str(&clean);
        } else {
            field.insert_str(&clean.replace('\n', " "));
        }
    }

    pub(super) fn event(&mut self, event: Event) -> Action {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.key(KeyCode::Up.into()),
                MouseEventKind::ScrollDown => self.key(KeyCode::Down.into()),
                MouseEventKind::Down(MouseButton::Left) => {
                    let p = Position::new(mouse.column, mouse.row);
                    match self.hits.at(p) {
                        Some(Target::Select(id)) => {
                            self.select(id);
                            self.message.clear();
                            Action::None
                        }
                        Some(Target::Key(code)) => self.key(code.into()),
                        Some(Target::Review(id, ask)) => {
                            self.review(id, ask);
                            Action::None
                        }
                        Some(Target::Decide(id, ask, allow)) => self.decide(id, ask, allow),
                        Some(Target::Field(field)) => {
                            if let View::New(form) = &mut self.view {
                                form.focus = field;
                                form.change(1);
                            }
                            Action::None
                        }
                        None => Action::None,
                    }
                }
                _ => Action::None,
            },
            Event::Paste(value) => {
                self.paste(value);
                Action::None
            }
            Event::Resize(..) => {
                self.hits = Targets::default();
                self.confirm_visible = false;
                if let View::Review { ready, .. } = &mut self.view {
                    *ready = false;
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    fn key(&mut self, key: KeyEvent) -> Action {
        use KeyCode::*;
        // Never interpret a click on a previous page as an editor action.
        self.hits = Targets::default();
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let plain = key.modifiers.is_empty();
        let press = key.kind == KeyEventKind::Press;
        self.message.clear();
        if key.code == Esc || (ctrl && key.code == Char('c')) {
            if !press {
                return Action::None;
            }
            if self.is_editing() {
                if matches!(self.view, View::Find) {
                    self.filter.clear();
                }
                self.clear_editor();
            } else if ctrl {
                self.view = View::Confirm(Action::Quit);
            } else if !self.filter.text.is_empty() {
                self.filter.clear();
            } else {
                return Action::Back;
            }
            return Action::None;
        }
        let page = self.page.max(1);
        match &mut self.view {
            View::New(form) => {
                match key.code {
                    Tab | BackTab => {
                        let step =
                            if key.code == BackTab || key.modifiers.contains(KeyModifiers::SHIFT) {
                                LABELS.len() - 1
                            } else {
                                1
                            };
                        form.focus = (form.focus + step) % LABELS.len();
                    }
                    Enter if plain && press => match form.submit() {
                        Ok(task) => return Action::New(task),
                        Err(reason) => self.feedback(reason),
                    },
                    Left | Right | Char(' ') if form.field().is_none() && plain && press => {
                        form.change(if key.code == Left { -1 } else { 1 });
                    }
                    _ => {
                        if let Some(i) = form.field() {
                            if i == PROMPT && super::input::is_newline(key.code, key.modifiers) {
                                form.fields[i].newline();
                            } else {
                                form.fields[i].edit_key(key, self.budget, false);
                            }
                        }
                    }
                }
                return Action::None;
            }
            View::Edit { id, input, rename } => {
                if plain && key.code == Enter && press {
                    let text = input.text.clone();
                    if text.trim().is_empty() {
                        self.feedback("Enter some text first.");
                    } else if *rename {
                        return Action::Rename(*id, text.trim().to_owned());
                    } else {
                        return Action::Reply(*id, text);
                    }
                } else if !*rename && super::input::is_newline(key.code, key.modifiers) {
                    input.newline();
                } else {
                    input.edit_key(key, self.budget, false);
                }
                return Action::None;
            }
            View::Find if !matches!(key.code, Up | Down | PageUp | PageDown) => {
                if plain && key.code == Enter {
                    self.clear_editor();
                } else {
                    self.filter.edit_key(key, self.budget, false);
                }
                return Action::None;
            }
            View::Confirm(action) => {
                if self.confirm_visible && plain && press && key.code == Char('y') {
                    let result = std::mem::replace(action, Action::None);
                    self.clear_editor();
                    return result;
                }
                if plain && key.code == Char('n') {
                    self.clear_editor();
                }
                return Action::None;
            }
            View::Review {
                id, ask, offset, ..
            } => {
                let (id, ask) = (*id, *ask);
                if !plain {
                    return Action::None;
                }
                match key.code {
                    Char('y' | 'n') if press => return self.decide(id, ask, key.code == Char('y')),
                    Down => *offset = offset.saturating_add(1),
                    Up => *offset = offset.saturating_sub(1),
                    PageDown => *offset = offset.saturating_add(page),
                    PageUp => *offset = offset.saturating_sub(page),
                    Home => *offset = 0,
                    End => *offset = usize::MAX,
                    _ => {}
                }
                return Action::None;
            }
            View::Find | View::List => {}
        }
        if !plain && !(ctrl && key.code == Char('n')) {
            return Action::None;
        }
        if matches!(key.code, Up | Down | Home | End | PageUp | PageDown) {
            let here = self
                .order
                .iter()
                .position(|&id| Some(id) == self.selected)
                .unwrap_or(0);
            let target = match key.code {
                Up => here.saturating_sub(1),
                Down => here + 1,
                Home => 0,
                End => self.order.len(),
                PageUp => here.saturating_sub(page),
                _ => here + page,
            };
            if let Some(&id) = self.order.get(target).or_else(|| self.order.last()) {
                self.select(id);
            }
            return Action::None;
        }
        if !press {
            return Action::None;
        }
        match key.code {
            Char('/') => self.view = View::Find,
            Char('g') => self.by_directory = !self.by_directory,
            Char('n') => {
                if let Some(row) = self.selected_row().or_else(|| self.rows.first()).cloned() {
                    self.new_task(&row);
                }
            }
            _ => {
                let Some(row) = self.selected_row() else {
                    return Action::None;
                };
                let id = row.id;
                match key.code {
                    Enter => return Action::Open(id),
                    Char('p') => return Action::Pin(id),
                    Char('t') => return Action::Retry(id),
                    Char('x') if row.state.busy() => self.view = View::Confirm(Action::Stop(id)),
                    Char('d') => self.view = View::Confirm(Action::Close(id)),
                    Char('e' | 'r') => {
                        let rename = key.code == Char('e');
                        self.view = View::Edit {
                            id,
                            rename,
                            input: Box::new(input(if rename { &row.title } else { "" })),
                        };
                    }
                    Char('a') => {
                        if let Some(ask) = &row.approval {
                            self.review(id, ask.id);
                        }
                    }
                    _ => {}
                }
            }
        }
        Action::None
    }
}

fn plain(text: &str) -> String {
    sanitize_terminal(text).replace('\n', " ")
}

fn by_id(rows: &[Row], id: u64) -> Option<&Row> {
    rows.iter().find(|r| r.id == id)
}

fn print(f: &mut Frame, area: Rect, theme: Theme, text: &str, ink: Style) {
    if !area.is_empty() {
        f.render_widget(
            Line::styled(theme.clip(&plain(text), area.width as usize), ink),
            area,
        );
    }
}

fn char_key(ch: char) -> Target {
    Target::Key(KeyCode::Char(ch))
}

fn field(f: &mut Frame, area: Rect, value: &Input, active: bool, t: Theme) {
    if area.is_empty() {
        return;
    }
    let (lines, y, x) = value.visual_rows(usize::from(area.width.saturating_sub(1)).max(1));
    let start = if active {
        (y + 1).saturating_sub(area.height as usize)
    } else {
        0
    };
    for (i, line) in lines
        .iter()
        .skip(start)
        .take(area.height as usize)
        .enumerate()
    {
        print(f, ui::row(area, i as u16), t, line, t.body());
    }
    if active {
        f.set_cursor_position(Position::new(
            area.x + (x as u16).min(area.width - 1),
            area.y + (y - start) as u16,
        ));
    }
}

fn caption(row: &Row, t: Theme) -> String {
    let mut parts = vec![format!("#{} {}", row.id, row.title)];
    if !row.branch.is_empty() {
        parts.push(row.branch.clone());
    }
    parts.push(row.model.clone());
    parts.push(row.mode.as_str().into());
    parts.join(t.separator())
}

impl Dashboard {
    pub(super) fn draw(&mut self, f: &mut Frame, t: Theme, rows: &[Row], active: u64) {
        self.rows = rows.to_vec();
        self.hits = Targets::default();
        self.confirm_visible = false;
        let screen = f.area();
        ui::surface(f, screen, t, ui::Role::Base);
        let area = ui::layout::workspace(ui::measure(screen, 144));
        if area.width < 23 || area.height < 9 {
            if let View::Review { ready, .. } = &mut self.view {
                *ready = false;
            }
            print(
                f,
                ui::row(area, 0),
                t,
                "Enlarge dashboard",
                t.heading_style(),
            );
            print(f, ui::bottom(area, 1), t, "Esc Back", t.key_style());
            return;
        }
        self.page = usize::from(area.height.saturating_sub(6));
        let last = ui::bottom(area, 1);
        let inner = ui::band(area, 0, area.height - 2);
        if !self.message.is_empty() {
            print(
                f,
                ui::row(area, area.height - 2),
                t,
                &self.message,
                Style::default().fg(t.warn),
            );
        }
        self.budget = area.width.saturating_sub(15).max(1).into();
        match &mut self.view {
            View::List | View::Find => self.draw_list(f, t, area, active),
            View::New(form) => {
                form.draw(f, t, inner, &mut self.hits);
                let mut bar = ActionRow::new(f, last, t, &mut self.hits);
                bar.shortcut("Enter", "Start", Target::Key(KeyCode::Enter), false);
                bar.shortcut("Esc", "Cancel", Target::Key(KeyCode::Esc), true);
                bar.shortcut("Tab", "Next", Target::Key(KeyCode::Tab), false);
                bar.shortcut(
                    t.glyph("←/→", "L/R"),
                    "Change",
                    Target::Key(KeyCode::Right),
                    false,
                );
            }
            View::Edit { id, rename, input } => {
                let Some(row) = by_id(rows, *id) else {
                    print(
                        f,
                        ui::row(inner, 0),
                        t,
                        "Task closed. Esc Back",
                        t.heading_style(),
                    );
                    return;
                };
                let rename = *rename;
                let title = if rename { "Rename" } else { "Reply to" };
                ui::section(
                    f,
                    ui::row(inner, 0),
                    t,
                    &format!("{title} #{} {}", id, plain(&row.title)),
                    row.state.label(),
                );
                print(
                    f,
                    ui::row(inner, 1),
                    t,
                    &row.cwd.to_string_lossy(),
                    Style::default().fg(t.dim),
                );
                let h = (inner.height / 2).min(8);
                if !rename {
                    preview_lines(f, ui::band(inner, 3, h - 1), t, &row.preview);
                }
                let y = if rename { 3 } else { h + 2 };
                let hint = if rename {
                    "New title"
                } else if row.state.busy() {
                    "Reply will queue until this task is ready"
                } else {
                    "Reply now"
                };
                print(f, ui::row(inner, y), t, hint, t.key_style());
                self.budget = usize::from(inner.width - 1);
                field(f, ui::band(inner, y + 1, inner.height), input, true, t);
                let mut bar = ActionRow::new(f, last, t, &mut self.hits);
                bar.shortcut(
                    "Enter",
                    if rename { "Save" } else { "Send" },
                    Target::Key(KeyCode::Enter),
                    false,
                );
                bar.shortcut("Esc", "Cancel", Target::Key(KeyCode::Esc), true);
            }
            View::Review {
                id,
                ask,
                offset,
                ready,
            } => {
                let Some((row, request)) = by_id(rows, *id)
                    .and_then(|r| r.approval.as_ref().filter(|a| a.id == *ask).map(|a| (r, a)))
                else {
                    *ready = false;
                    print(
                        f,
                        ui::row(inner, 0),
                        t,
                        "Request expired. Esc Back",
                        t.heading_style(),
                    );
                    let mut bar = ActionRow::new(f, last, t, &mut self.hits);
                    bar.shortcut("Esc", "Back", Target::Key(KeyCode::Esc), false);
                    return;
                };
                let mut lines = Vec::new();
                let width = usize::from(inner.width);
                let mut add = |label: &str, value: &str, ink: Style| {
                    let mut first = true;
                    for source in sanitize_terminal(value).split('\n') {
                        for row in super::split_rows(source, width.saturating_sub(11).max(1), true)
                        {
                            let caption = if first { label } else { "" };
                            first = false;
                            lines.push(Line::from(vec![
                                Span::styled(format!("{caption:<11}"), Style::default().fg(t.dim)),
                                Span::styled(row.to_owned(), ink),
                            ]));
                        }
                    }
                };
                add(
                    "Task",
                    &format!("#{} {}", row.id, row.title),
                    t.heading_style(),
                );
                add("Directory", &request.cwd.to_string_lossy(), t.body());
                add("Scope", &request.origin, t.body());
                add("Tool", &request.tool, t.body());
                add(
                    if request.tool == "run_command" {
                        "Command"
                    } else {
                        "Request"
                    },
                    &request.summary,
                    t.body(),
                );
                let body = ui::band(inner, 2, inner.height);
                let capacity = usize::from(body.height);
                let end = lines.len().saturating_sub(capacity);
                *offset = (*offset).min(end);
                *ready = *offset == end;
                self.page = capacity.saturating_sub(1);
                ui::section(
                    f,
                    ui::row(inner, 0),
                    t,
                    &format!("Review #{} / request #{}", id, ask),
                    "Once only",
                );
                for (i, line) in lines.into_iter().skip(*offset).take(capacity).enumerate() {
                    f.render_widget(line, ui::row(body, i as u16));
                }
                if self.message.is_empty() {
                    let hint = if end == 0 {
                        "Applies to this operation only. Denying it lets the task continue."
                    } else if *ready {
                        "End of request. Applies to this operation only."
                    } else {
                        "Scroll down to review the full request before allowing."
                    };
                    print(
                        f,
                        ui::row(area, area.height - 2),
                        t,
                        hint,
                        Style::default().fg(t.dim),
                    );
                }
                let mut bar = ActionRow::new(f, last, t, &mut self.hits);
                bar.gap(2);
                if *ready {
                    bar.shortcut("y", "Allow once", Target::Decide(*id, *ask, true), false);
                } else {
                    bar.shortcut("PgDn", "More", Target::Key(KeyCode::PageDown), false);
                }
                bar.shortcut("n", "Deny", Target::Decide(*id, *ask, false), false);
                bar.shortcut("Esc", "Back", Target::Key(KeyCode::Esc), true);
                if *offset > 0 {
                    bar.shortcut("PgUp", "Previous", Target::Key(KeyCode::PageUp), false);
                }
            }
            View::Confirm(action) => {
                let mut text = Vec::new();
                let (title, button) = match *action {
                    Action::Stop(id) | Action::Close(id) => {
                        let Some(row) = by_id(rows, id) else {
                            print(
                                f,
                                ui::row(inner, 0),
                                t,
                                "Task closed. Esc Back",
                                t.heading_style(),
                            );
                            return;
                        };
                        text.push(caption(row, t));
                        text.push(row.cwd.display().to_string());
                        if matches!(action, Action::Stop(_)) {
                            text.push("Stop this run. Its conversation stays open.".into());
                            ("Stop task?", "Confirm stop")
                        } else {
                            text.push("Stop this task and close its view. Saved history stays on disk. Unsent drafts may be lost.".into());
                            ("Close task?", "Confirm close")
                        }
                    }
                    Action::Quit => {
                        let running: Vec<_> = rows.iter().filter(|row| row.state.busy()).collect();
                        text.push(format!("Stop {} active tasks and exit. Save eligible conversations. Unsent drafts may be lost.",running.len()));
                        text.extend(running.iter().map(|row| {
                            format!(
                                "#{} {}{}{}",
                                row.id,
                                row.title,
                                t.separator(),
                                row.state.label()
                            )
                        }));
                        ("Quit Kazi?", "Confirm quit")
                    }
                    _ => unreachable!(),
                };
                ui::section(f, ui::row(inner, 0), t, title, "");
                for (i, line) in super::transcript::wrap_plain(
                    &text.join("\n"),
                    t.body(),
                    inner.width as usize,
                    vec![],
                    vec![],
                )
                .into_iter()
                .take(inner.height as usize - 2)
                .enumerate()
                {
                    f.render_widget(line, ui::row(inner, 2 + i as u16));
                }
                let mut bar = ActionRow::new(f, last, t, &mut self.hits);
                self.confirm_visible = true;
                bar.shortcut("y", button, char_key('y'), false);
                bar.shortcut("Esc", "Cancel", Target::Key(KeyCode::Esc), true);
            }
        }
    }
}

fn preview_lines(f: &mut Frame, area: Rect, t: Theme, source: &str) {
    let lines =
        super::transcript::wrap_plain(source, t.body(), area.width as usize, vec![], vec![]);
    let start = lines.len().saturating_sub(area.height as usize);
    for (i, row) in lines.into_iter().skip(start).enumerate() {
        f.render_widget(row, ui::row(area, i as u16));
    }
}

impl Form {
    fn draw(&self, f: &mut Frame, t: Theme, area: Rect, hits: &mut Targets<Target>) {
        let dim = Style::default().fg(t.dim);
        ui::section(f, ui::row(area, 0), t, "New task", "Separate conversation");
        let prompt_h = area.height.saturating_sub(13).clamp(1, 5);
        let gap = u16::from(area.height >= 21);
        let mut y = if area.height >= 13 { 2 } else { 1 };
        let mut places = Vec::new();
        for i in 0..LABELS.len() {
            let h = if i == PROMPT { prompt_h } else { 1 };
            places.push((y, h));
            y += h + gap;
        }
        let body = ui::band(area, 1, area.height.saturating_sub(3).max(1));
        let (at, h) = places[self.focus];
        let shift = (at + h).saturating_sub(body.height + 1);
        for (i, (offset, h)) in places.iter().copied().enumerate() {
            if offset <= shift {
                continue;
            }
            let line = ui::band(body, offset - shift - 1, h);
            if line.is_empty() {
                continue;
            }
            let focused = self.focus == i;
            if focused {
                f.buffer_mut().set_style(line, t.selection());
            }
            let label = if focused {
                format!("{} {}", t.glyphs.prompt, LABELS[i])
            } else {
                format!("  {}", LABELS[i])
            };
            print(
                f,
                ui::row(line, 0),
                t,
                &label,
                if focused { t.key_style() } else { dim },
            );
            hits.add(line, Target::Field(i));
            let value = Rect::new(line.x + 14, line.y, line.width - 14, line.height);
            let choice = match i {
                WORKTREE => Some(if self.worktree { "Yes" } else { "No" }),
                PERMISSION => Some(self.mode.as_str()),
                DESTINATION => Some(if self.enter {
                    "Enter chat"
                } else {
                    "Stay here"
                }),
                _ => None,
            };
            if let Some(label) = choice {
                print(f, ui::row(value, 0), t, &format!("< {label} >"), t.body());
            } else {
                let data = &self.fields[if i == MODEL { 3 } else { i }];
                if data.text.is_empty() && !focused {
                    print(
                        f,
                        ui::row(value, 0),
                        t,
                        match i {
                            TITLE => "Automatic",
                            PROMPT => "Optional",
                            _ => "Required",
                        },
                        dim,
                    );
                } else {
                    field(f, value, data, focused, t);
                }
            }
        }
        let help = match self.focus {
            PROMPT => "Write the first message or start an empty chat. Shift+Enter adds a line.",
            TITLE => "Name the task or leave it blank.",
            DIRECTORY | WORKTREE if self.worktree => {
                "Directory is the new Git worktree path. Start from the active project."
            }
            DIRECTORY => "Shared or existing directory. Ctrl+U clears the path.",
            WORKTREE => "Use an existing directory or create an isolated Git worktree.",
            MODEL => "Enter provider/model. Ctrl+U clears the current value.",
            PERMISSION if self.mode == PermissionMode::Yolo => {
                "Auto-approve all commands and edits without asking."
            }
            PERMISSION => "Choose the permissions for this task only.",
            _ => "Enter the new chat or stay here to start more tasks.",
        };
        let help_area = ui::bottom(area, 2);
        for (i, line) in super::transcript::wrap_plain(
            help,
            if self.focus == PERMISSION && self.mode == PermissionMode::Yolo {
                Style::default().fg(t.warn)
            } else {
                dim
            },
            help_area.width as usize,
            vec![],
            vec![],
        )
        .into_iter()
        .take(2)
        .enumerate()
        {
            f.render_widget(line, ui::row(help_area, i as u16));
        }
    }
}

impl Dashboard {
    fn draw_list(&mut self, f: &mut Frame, t: Theme, area: Rect, active: u64) {
        let dim = Style::default().fg(t.dim);
        let searching = matches!(self.view, View::Find);
        let filter = self.filter.text.to_lowercase();
        let mut shown: Vec<_> = self
            .rows
            .iter()
            .filter(|r| {
                filter.is_empty()
                    || [
                        &r.title,
                        &r.activity,
                        &r.model,
                        &r.branch,
                        &r.cwd.display().to_string(),
                        &r.preview,
                    ]
                    .iter()
                    .any(|v| v.to_lowercase().contains(&filter))
            })
            .collect();
        shown.sort_by(|a, b| {
            b.pinned.cmp(&a.pinned).then_with(|| {
                if self.by_directory {
                    a.cwd.cmp(&b.cwd)
                } else {
                    a.state.cmp(&b.state)
                }
            })
        });
        self.order = shown.iter().map(|r| r.id).collect();
        if !self.selected.is_some_and(|id| self.order.contains(&id)) {
            self.selected = self
                .order
                .contains(&active)
                .then_some(active)
                .or_else(|| self.order.first().copied());
        }
        let selected = shown.iter().copied().find(|r| Some(r.id) == self.selected);
        let mut header = ActionRow::new(f, ui::row(area, 0), t, &mut self.hits);
        header.place(Line::styled("Dashboard", t.heading_style()), None, false);
        // While typing a search, 'n' belongs to the query.
        if !searching {
            header.shortcut("n", "New task", char_key('n'), true);
        }
        header.gap(2);
        for state in [
            State::Waiting,
            State::Running,
            State::Failed,
            State::Completed,
        ] {
            let n = self.rows.iter().filter(|r| r.state == state).count();
            if n > 0 {
                header.place(
                    Line::styled(format!("{n} {}", state.label()), state.style(t)),
                    None,
                    false,
                );
            }
        }
        if searching {
            let line = ui::row(area, 1);
            print(f, line, t, "Find", t.key_style());
            let input_rect = Rect::new(line.x + 6, line.y, line.width - 6, 1);
            self.budget = usize::from(input_rect.width - 1);
            field(f, input_rect, &self.filter, true, t);
        } else {
            let mut bar = ActionRow::new(f, ui::row(area, 1), t, &mut self.hits);
            bar.gap(2);
            bar.shortcut(
                "g",
                if self.by_directory {
                    "Group by status"
                } else {
                    "Group by directory"
                },
                char_key('g'),
                false,
            );
            bar.shortcut("/", "Find", char_key('/'), false);
            if !filter.is_empty() {
                bar.place(
                    Line::styled(t.clip(&self.filter.text, bar.room(false)), t.body()),
                    Some(char_key('/')),
                    false,
                );
            }
        }
        let preview_h = if area.height >= 26 {
            9
        } else if area.height >= 18 {
            6
        } else {
            3
        };
        let list_y = if area.height >= 22 { 3 } else { 2 };
        let list = ui::band(
            area,
            list_y,
            area.height.saturating_sub(preview_h + list_y + 3).max(1),
        );
        let mut entries = Vec::new();
        let mut previous = String::new();
        let mut focus = 0;
        for row in &shown {
            let group = if row.pinned {
                "Pinned".to_owned()
            } else if self.by_directory {
                row.cwd.display().to_string()
            } else {
                row.state.label().to_owned()
            };
            if group != previous {
                previous = group.clone();
                entries.push((Some(group), *row));
            }
            if Some(row.id) == self.selected {
                focus = entries.len();
            }
            entries.push((None, *row));
        }
        let cap = list.height as usize;
        self.page = cap.saturating_sub(1);
        self.top = self.top.min(entries.len().saturating_sub(cap)).min(focus);
        if focus >= self.top + cap {
            self.top = focus + 1 - cap;
        }
        if focus == self.top && self.top > 0 && cap > 1 && entries[self.top - 1].0.is_some() {
            self.top -= 1;
        }
        if entries.is_empty() {
            print(f, ui::row(list, 0), t, "No matching tasks", dim);
        }
        for (index, (header, row)) in entries.iter().skip(self.top).take(cap).enumerate() {
            let line = ui::row(list, index as u16);
            if let Some(name) = header {
                let ink = if self.by_directory || row.pinned {
                    dim
                } else {
                    row.state.style(t)
                };
                print(f, line, t, name, ink.add_modifier(Modifier::BOLD));
            } else {
                self.hits.add(line, Target::Select(row.id));
                draw_task(
                    f,
                    line,
                    t,
                    row,
                    Some(row.id) == self.selected,
                    self.by_directory || row.pinned,
                );
            }
        }
        let divider = list_y + list.height;
        ui::rule(f, ui::row(area, divider), t);
        let preview = ui::band(area, divider + 1, area.height.saturating_sub(divider + 3));
        if let Some(row) = selected {
            print(
                f,
                ui::row(preview, 0),
                t,
                &caption(row, t),
                t.heading_style(),
            );
            let cwd = row.approval.as_ref().map_or(&row.cwd, |a| &a.cwd);
            let path = ui::clip_middle(
                &plain(&cwd.to_string_lossy()),
                usize::from(area.width).saturating_sub(11),
                t.glyphs.ellipsis,
            );
            print(
                f,
                ui::row(preview, 1),
                t,
                &format!("Directory  {path}"),
                dim,
            );
            let mut at = 2;
            if let Some(ask) = &row.approval {
                let label = if ask.tool == "run_command" {
                    "Command"
                } else {
                    &ask.tool
                };
                print(
                    f,
                    ui::row(preview, 2),
                    t,
                    &format!(
                        "{label:<11}{}",
                        ask.summary.lines().next().unwrap_or_default()
                    ),
                    t.body(),
                );
                print(
                    f,
                    ui::row(preview, 3),
                    t,
                    &format!("Scope      {}", ask.origin),
                    Style::default().fg(t.warn),
                );
                at = 4;
            }
            preview_lines(f, ui::band(preview, at, preview.height), t, &row.preview);
        }
        let extra = ui::row(area, area.height - 2);
        if self.message.is_empty() && !searching {
            let mut bar = ActionRow::new(f, extra, t, &mut self.hits);
            bar.gap(2);
            if let Some(r) = selected {
                bar.shortcut(
                    "p",
                    if r.pinned { "Unpin" } else { "Pin" },
                    char_key('p'),
                    false,
                );
                bar.shortcut("e", "Rename", char_key('e'), false);
                if r.state.busy() {
                    bar.shortcut("x", "Stop", char_key('x'), false);
                } else {
                    bar.shortcut("t", "Retry", char_key('t'), false);
                }
                bar.shortcut("d", "Close", char_key('d'), false);
            }
            bar.shortcut(
                t.glyph("↓", "Down"),
                "Next",
                Target::Key(KeyCode::Down),
                true,
            );
            bar.shortcut(
                t.glyph("↑", "Up"),
                "Previous",
                Target::Key(KeyCode::Up),
                true,
            );
        }
        let mut footer = ActionRow::new(f, ui::bottom(area, 1), t, &mut self.hits);
        footer.gap(2);
        footer.shortcut(
            "Esc",
            if filter.is_empty() { "Back" } else { "Clear" },
            Target::Key(KeyCode::Esc),
            true,
        );
        if searching {
            footer.shortcut("Enter", "Apply", Target::Key(KeyCode::Enter), false);
        } else if let Some(row) = selected {
            if let Some(ask) = &row.approval {
                footer.shortcut("a", "Review", Target::Review(row.id, ask.id), false);
            }
            footer.shortcut("Enter", "Open", Target::Key(KeyCode::Enter), false);
            footer.shortcut("r", "Reply", char_key('r'), false);
        }
    }
}

fn draw_task(f: &mut Frame, area: Rect, t: Theme, row: &Row, selected: bool, show_state: bool) {
    let width = area.width as usize;
    let title_width = (width / 3).clamp(10, 34);
    let elapsed = t.clip(
        &plain(&row.elapsed),
        width.saturating_sub(title_width + 8).min(12),
    );
    let text_width = width.saturating_sub(title_width + elapsed.width() + 6);
    // The approval envelope also includes the cwd and policy. Give those
    // their own space in the preview and review instead of repeating them.
    let brief = row.activity.lines().next().unwrap_or_default();
    let status = if show_state {
        format!("{}{}{}", row.state.label(), t.separator(), brief)
    } else {
        brief.to_string()
    };
    let title = t.clip(&plain(&row.title), title_width);
    let activity = t.clip(&plain(&status), text_width);
    let body = if selected {
        t.body().add_modifier(Modifier::BOLD)
    } else {
        t.body()
    };
    let mut line = Line::from(vec![
        Span::styled(
            if selected {
                format!("{} ", t.glyphs.prompt)
            } else {
                "  ".into()
            },
            t.key_style(),
        ),
        Span::styled(title.clone(), body),
        Span::raw(" ".repeat(title_width - title.width() + 2)),
        Span::styled(
            activity.clone(),
            if show_state {
                row.state.style(t)
            } else {
                Style::default().fg(t.dim)
            },
        ),
        Span::raw(" ".repeat(text_width - activity.width() + 2)),
        Span::styled(elapsed, Style::default().fg(t.dim)),
    ]);
    if selected {
        line.style = t.selection();
    }
    f.render_widget(line, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::theme::ThemeName;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::MouseEvent;
    use ratatui::Terminal;

    fn task(id: u64, name: &str, state: State) -> Row {
        Row {
            id,
            title: name.into(),
            state,
            cwd: "C:/src/kazi".into(),
            branch: "main".into(),
            model: "local/test".into(),
            mode: PermissionMode::Edit,
            elapsed: "12s".into(),
            pinned: false,
            approval: None,
            activity: "Inspect configuration".into(),
            preview: format!("Last line of {name}"),
        }
    }

    fn tasks() -> Vec<Row> {
        let mut login = task(2, "login", State::Waiting);
        login.approval = Some(Approval {
            id: 42,
            cwd: "C:/src/kazi/auth".into(),
            tool: "run_command".into(),
            summary: "$ cargo test auth".into(),
            origin: "Main #4 · once".into(),
        });
        vec![
            task(1, "sync", State::Running),
            login,
            task(3, "export", State::Running),
        ]
    }

    fn frame(
        board: &mut Dashboard,
        rows: &[Row],
        width: u16,
        height: u16,
        theme: Theme,
    ) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| board.draw(frame, theme, rows, 1))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .into()
            })
            .collect()
    }

    fn paint(board: &mut Dashboard, rows: &[Row]) -> Vec<String> {
        frame(board, rows, 80, 24, Theme::default())
    }

    fn click(rows: &[String], label: &str) -> Event {
        let (y, x) = rows
            .iter()
            .enumerate()
            .find_map(|(i, s)| s.find(label).map(|at| (i, s[..at].width())))
            .unwrap_or_else(|| panic!("no {label} in {}", rows.join("\n")));
        Event::Mouse(MouseEvent {
            column: x as u16,
            row: y as u16,
            kind: MouseEventKind::Down(MouseButton::Left),
            modifiers: KeyModifiers::NONE,
        })
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(code.into())
    }

    #[test]
    fn dashboard_keeps_mouse_and_keyboard_bound_to_the_original_approval() {
        let mut d = Dashboard::default();
        let mut rows = tasks();
        let first = paint(&mut d, &rows);
        let select = click(&first, "login");
        rows[2].state = State::Completed;
        rows.reverse();
        assert_eq!(d.event(select), Action::None);
        let second = paint(&mut d, &rows);
        assert!(second.iter().any(|line| line.contains("❯ login")));
        assert_eq!(d.event(click(&second, "Review")), Action::None);
        // A queued key cannot approve an unpainted or superseded prompt.
        assert_eq!(d.event(key(KeyCode::Char('y'))), Action::None);
        let review = paint(&mut d, &rows);
        for label in [
            "login",
            "C:/src/kazi/auth",
            "cargo test auth",
            "Main #4",
            "Allow once",
            "Deny",
        ] {
            assert!(review.join("\n").contains(label), "{label}");
        }
        let allow = click(&review, "y Allow once");
        rows[1].approval.as_mut().unwrap().id = 43;
        assert!(paint(&mut d, &rows).join("\n").contains("Request expired"));
        assert_eq!(d.event(allow), Action::None);
        assert_eq!(d.event(key(KeyCode::Char('y'))), Action::None);
        d.event(key(KeyCode::Esc));
        let list = paint(&mut d, &rows);
        d.event(click(&list, "Review"));
        let review = paint(&mut d, &rows);
        assert_eq!(
            d.event(click(&review, "n Deny")),
            Action::Approve(2, 43, Decision::Deny(None))
        );
        assert_eq!(d.event(click(&review, "n Deny")), Action::None);
    }

    #[test]
    fn dashboard_long_commands_need_review_after_resize() {
        let mut d = Dashboard::default();
        let mut rows = tasks();
        rows[1].approval.as_mut().unwrap().summary =
            format!("{}LAST COMMAND", "检查同步配置\n".repeat(100));
        d.select(2);
        paint(&mut d, &rows);
        d.event(key(KeyCode::Char('a')));
        let top = paint(&mut d, &rows).join("\n");
        assert!(top.contains("Scroll down") && !top.contains("Allow once"));
        assert_eq!(d.event(key(KeyCode::Char('y'))), Action::None);
        d.event(key(KeyCode::End));
        let last = paint(&mut d, &rows);
        assert!(last.join("\n").contains("LAST COMMAND"));
        let allow = click(&last, "y Allow once");
        d.event(Event::Resize(40, 16));
        assert_eq!(d.event(allow), Action::None);
        assert_eq!(d.event(key(KeyCode::Char('y'))), Action::None);
        d.event(key(KeyCode::End));
        let small = frame(&mut d, &rows, 40, 16, Theme::for_name(ThemeName::Mono));
        assert_eq!(
            d.event(click(&small, "y Allow once")),
            Action::Approve(2, 42, Decision::Allow)
        );
    }

    #[test]
    fn dashboard_routes_replies_and_confirmations_by_id_across_reorders() {
        let mut d = Dashboard::default();
        let mut rows = tasks();
        d.select(3);
        paint(&mut d, &rows);
        d.event(key(KeyCode::Char('r')));
        d.event(Event::Paste("导出\n第二行".into()));
        rows[2].state = State::Completed;
        rows.rotate_left(1);
        let editor = paint(&mut d, &rows);
        assert!(editor.join("\n").contains("Reply to #3 export"));
        assert_eq!(
            d.event(click(&editor, "Send")),
            Action::Reply(3, "导出\n第二行".into())
        );
        d.clear_editor();
        d.select(1);
        paint(&mut d, &rows);
        for (trigger, expected) in [('x', Action::Stop(1)), ('d', Action::Close(1))] {
            d.event(key(KeyCode::Char(trigger)));
            assert_eq!(d.event(key(KeyCode::Char('y'))), Action::None);
            rows.reverse();
            let prompt = paint(&mut d, &rows).join("\n");
            assert!(prompt.contains("#1 sync"));
            assert_eq!(d.event(key(KeyCode::Char('y'))), expected);
            paint(&mut d, &rows);
        }
        d.confirm_quit(&rows);
        let frame = paint(&mut d, &rows).join("\n");
        for label in [
            "2 active tasks",
            "#1 sync",
            "#2 login",
            "Unsent drafts",
            "Confirm quit",
        ] {
            assert!(frame.contains(label), "{frame}");
        }
        assert_eq!(d.event(key(KeyCode::Char('y'))), Action::Quit);
    }

    #[test]
    fn dashboard_form_keeps_new_task_settings_and_prompt_on_launch_failure() {
        let mut d = Dashboard::default();
        let rows = tasks();
        let list = paint(&mut d, &rows);
        d.event(click(&list, "New task"));
        d.event(Event::Paste("排查超时".into()));
        let form = paint(&mut d, &rows);
        let clear = Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for (label, value) in [
            ("Title", "timeout"),
            ("Directory", "C:/src/fix"),
            ("Model", "local/other"),
        ] {
            d.event(click(&form, label));
            d.event(clear.clone());
            d.event(Event::Paste(value.into()));
            paint(&mut d, &rows);
        }
        for label in ["Worktree", "Permission", "After start"] {
            d.event(click(&form, label));
        }
        let task = NewTask {
            title: "timeout".into(),
            cwd: "C:/src/fix".into(),
            worktree: true,
            model: "local/other".into(),
            mode: PermissionMode::Review,
            prompt: "排查超时".into(),
            enter: false,
        };
        assert_eq!(d.event(key(KeyCode::Enter)), Action::New(task.clone()));
        d.feedback("Could not create directory");
        let error = paint(&mut d, &rows);
        assert!(error.join("\n").contains("Could not create directory"));
        assert_eq!(d.event(click(&error, "Start")), Action::New(task));
        d.clear_editor();
        assert!(!d.is_editing());
    }

    #[test]
    fn dashboard_filter_grouping_and_narrow_layout_keep_selection() {
        for (w, h, theme) in [
            (40, 16, ThemeName::Mono),
            (80, 24, ThemeName::Dark),
            (120, 34, ThemeName::Light),
        ] {
            let mut d = Dashboard::default();
            let mut rows = tasks();
            for id in 4..30 {
                rows.push(task(id, &format!("archive-{id}"), State::Idle));
            }
            let t = Theme::for_name(theme);
            frame(&mut d, &rows, w, h, t);
            d.event(key(KeyCode::End));
            let end = frame(&mut d, &rows, w, h, t);
            assert!(end
                .iter()
                .any(|line| line.contains("archive-29") && line.contains(t.glyphs.prompt)));
            assert_eq!(d.event(key(KeyCode::Enter)), Action::Open(29));
            assert_eq!(frame(&mut d, &rows, w, h, t), end);
            d.event(key(KeyCode::Char('/')));
            d.event(Event::Paste("LOGIN".into()));
            let find = frame(&mut d, &rows, w, h, t).join("\n");
            assert!(!find.contains("New task"));
            assert_eq!(d.order, [2]);
            d.event(key(KeyCode::Esc));
            d.event(key(KeyCode::Char('g')));
            let grouped = frame(&mut d, &rows, w, h, t).join("\n");
            assert!(grouped.contains("C:/src/kazi"));
            assert_eq!(d.event(key(KeyCode::Char('p'))), Action::Pin(2));
        }
    }
}
