//! Personal preferences are never written while editing. Confirm the concrete
//! entry and scope, using the same status resolver as request construction.
use std::{cell::RefCell, fmt::Write, path::PathBuf};

use ratatui::{
    crossterm::event::{
        Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
    style::Modifier,
    text::{Line, Span},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use super::{theme::sanitize_terminal, transcript::wrap_plain, ui, Input, Theme};
use crate::agent::memory::{self, Entry, Scope};

fn scope(scope: Scope) -> &'static str {
    match scope {
        Scope::Project => "Project",
        Scope::Global => "Global",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Save,
    Update,
    Enable,
    Disable,
    Delete,
}
impl Op {
    fn label(self) -> &'static str {
        match self {
            Self::Save => "Save",
            Self::Update => "Update",
            Self::Enable => "Enable",
            Self::Disable => "Disable",
            Self::Delete => "Delete",
        }
    }
    fn done(self) -> &'static str {
        match self {
            Self::Save => "Saved",
            Self::Update => "Updated",
            Self::Enable => "Enabled",
            Self::Disable => "Disabled",
            Self::Delete => "Deleted",
        }
    }
}

struct Change {
    op: Op,
    entry: Entry,
    previous: Option<Entry>,
}

struct Editor {
    fields: [Input; 3],
    focus: usize,
    back_to_list: bool,
}

impl Editor {
    fn new(e: &Entry, back_to_list: bool) -> Self {
        let fields = [
            &e.text[..],
            &e.topic[..],
            e.expires.as_deref().unwrap_or(""),
        ]
        .map(|text| {
            let mut input = Input::default();
            input.set_text(text.into());
            input
        });
        Self {
            fields,
            focus: 0,
            back_to_list,
        }
    }

    fn apply(&self, entry: &Entry) -> Result<Entry, String> {
        let mut next = entry.clone();
        next.text = self.fields[0].text.trim().to_owned();
        next.topic = self.fields[1].text.trim().to_owned();
        if next.topic.is_empty() && entry.topic.is_empty() {
            next.topic = memory::draft(&next.text, &next.source).topic;
        }
        let date = self.fields[2].text.trim();
        next.expires = (!date.is_empty()).then(|| date.to_owned());
        memory::validate(&next)?;
        Ok(next)
    }
}

#[derive(Clone, Copy)]
enum Hit {
    Select(usize),
    Field(usize, usize, u16),
    Key(KeyEvent),
}

#[derive(Default)]
struct Layout {
    hits: ui::Targets<Hit>,
    detail: Rect,
    budget: usize,
    offset: usize,
    limit: usize,
    shown: bool,
}

struct Description {
    rows: Vec<Line<'static>>,
    // The global preference may quote a separate, effective project entry.
    project_link: Option<(usize, usize)>,
}

pub(super) struct Panel {
    cwd: PathBuf,
    turn: String,
    entries: Vec<Entry>,
    cursor: usize,
    change: Option<Change>,
    editor: Option<Box<Editor>>,
    direct: bool,
    saved: bool,
    proposal: Option<u64>,
    unavailable: bool,
    notice: String,
    layout: RefCell<Layout>,
}

impl Panel {
    pub(super) fn open(cwd: &str, turn: &str, draft: Option<Entry>) -> Self {
        let cwd = PathBuf::from(cwd);
        let records = memory::load(&cwd);
        Self::new(cwd, turn, records, draft)
    }

    fn new(
        cwd: PathBuf,
        turn: &str,
        records: Result<Vec<Entry>, String>,
        draft: Option<Entry>,
    ) -> Self {
        let (mut entries, notice, unavailable) = match records {
            Ok(rows) => (rows, String::new(), false),
            Err(error) => (Vec::new(), error, true),
        };
        entries.sort_by_key(|e| e.scope == Scope::Global);
        let mut panel = Self {
            cwd,
            turn: turn.into(),
            entries,
            cursor: 0,
            change: None,
            editor: None,
            direct: draft.is_some(),
            saved: false,
            proposal: draft.as_ref().map(|e| e.id),
            unavailable,
            notice,
            layout: RefCell::default(),
        };
        if let Some(entry) = draft {
            panel.plan(entry, None);
        }
        panel
    }

    fn plan(&mut self, mut entry: Entry, original: Option<Entry>) {
        // Only a new request may suggest an update by topic. Moving/editing
        // an existing item must never overwrite a different preference.
        let previous = original.or_else(|| memory::duplicate(&self.entries, &entry).cloned());
        if let Some(ref old) = previous {
            entry.id = old.id;
        }
        let op = if previous.is_some() {
            Op::Update
        } else {
            Op::Save
        };
        self.change = Some(Change {
            op,
            entry,
            previous,
        });
    }

    pub(super) fn saved(&self) -> bool {
        self.saved
    }

    fn reset_view(&mut self) {
        *self.layout.get_mut() = Layout::default();
    }

    fn select(&mut self, index: usize) {
        self.cursor = index.min(self.entries.len().saturating_sub(1));
        self.notice.clear();
        self.reset_view();
    }

    fn reload(&mut self, selected: Option<u64>) -> Result<(), String> {
        self.entries = memory::load(&self.cwd)?;
        self.entries.sort_by_key(|e| e.scope == Scope::Global);
        self.unavailable = false;
        let pos = selected
            .and_then(|id| self.entries.iter().position(|e| e.id == id))
            .unwrap_or(self.cursor);
        self.select(pos);
        Ok(())
    }

    fn commit(&mut self) -> Result<(), String> {
        let Some(change) = &self.change else {
            return Ok(());
        };
        let id = change.entry.id;
        let op = change.op;
        if op == Op::Delete {
            memory::remove(&self.cwd, &change.entry)?;
        } else {
            memory::save(&self.cwd, change.previous.as_ref(), change.entry.clone())?;
        }
        self.saved = true;
        self.direct = false;
        self.proposal = None;
        self.change = None;
        self.unavailable = true;
        self.reset_view();
        self.reload(Some(id))?;
        self.notice = op.done().into();
        Ok(())
    }

    fn list_key(&mut self, key: K) -> bool {
        let selected = self.entries.get(self.cursor);
        match key {
            K::Esc => return true,
            K::Char('r') => {
                let id = selected.map(|e| e.id);
                if let Err(error) = self.reload(id) {
                    self.notice = error;
                }
            }
            _ if self.unavailable => {}
            K::Up => self.select(self.cursor.saturating_sub(1)),
            K::Down => self.select(self.cursor + 1),
            K::Home => self.select(0),
            K::End => self.select(self.entries.len()),
            K::Char('n') => {
                let entry = memory::draft("", "/memory");
                self.proposal = Some(entry.id);
                self.plan(entry, None);
                self.editor = Some(Box::new(Editor::new(
                    &self.change.as_ref().unwrap().entry,
                    true,
                )));
            }
            K::Enter | K::Char('e' | 'd' | ' ') | K::Delete => {
                let Some(old) = selected.cloned() else {
                    return false;
                };
                self.proposal = None;
                let mut entry = old.clone();
                let op = match key {
                    K::Char(' ') => {
                        entry.enabled = !entry.enabled;
                        if entry.enabled {
                            Op::Enable
                        } else {
                            Op::Disable
                        }
                    }
                    K::Delete | K::Char('d') => Op::Delete,
                    _ => {
                        self.editor = Some(Box::new(Editor::new(&entry, true)));
                        Op::Update
                    }
                };
                self.change = Some(Change {
                    op,
                    entry,
                    previous: Some(old),
                });
            }
            _ => {}
        }
        if self.change.is_some() {
            self.notice.clear();
            self.reset_view();
        }
        false
    }

    fn confirm_key(&mut self, key: K) -> bool {
        let shown = self.layout.get_mut().shown;
        if key == K::Esc {
            self.change = None;
            self.notice.clear();
            self.reset_view();
            return self.direct;
        }
        if self.unavailable {
            if key == K::Char('r') {
                if let Err(error) = self.reload(None) {
                    self.notice = error;
                } else if let Some(c) = self.change.take() {
                    self.plan(c.entry, None);
                }
            }
            return false;
        }
        if key == K::Char('y') && shown {
            if let Err(error) = self.commit() {
                self.notice = error;
            }
            return false;
        }
        let Some(change) = &mut self.change else {
            return false;
        };
        if !matches!(change.op, Op::Save | Op::Update) {
            return false;
        }
        match key {
            K::Char('e') => self.editor = Some(Box::new(Editor::new(&change.entry, false))),
            K::Char('p' | 'g') => {
                let target = if key == K::Char('g') {
                    Scope::Global
                } else {
                    Scope::Project
                };
                if target == change.entry.scope {
                    return false;
                }
                let mut entry = change.entry.clone();
                entry.scope = target;
                // Changing the scope of a proposed *new* preference must
                // re-resolve duplicates without moving its former target.
                let original = if let Some(id) = self.proposal {
                    entry.id = id;
                    None
                } else {
                    change.previous.clone()
                };
                self.plan(entry, original);
            }
            _ => return false,
        }
        self.notice.clear();
        self.reset_view();
        false
    }

    fn editor_key(&mut self, key: KeyEvent) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let plain = key.modifiers.is_empty();
        match key.code {
            K::Esc if plain => {
                if editor.back_to_list {
                    self.change = None;
                }
                self.editor = None;
            }
            K::Tab if plain => editor.focus = (editor.focus + 1) % 3,
            _ if super::shortcuts::backtab(key) => editor.focus = (editor.focus + 2) % 3,
            K::Enter if plain => {
                let change = self.change.as_ref().expect("editor always has a preview");
                match editor.apply(&change.entry) {
                    Ok(mut entry) => {
                        let previous = if let Some(id) = self.proposal {
                            entry.id = id;
                            None
                        } else {
                            change.previous.clone()
                        };
                        self.plan(entry, previous);
                        self.editor = None;
                    }
                    Err(error) => {
                        self.notice = error;
                        return;
                    }
                }
            }
            code if editor.focus != 0 && super::input::is_newline(code, key.modifiers) => return,
            _ => editor.fields[editor.focus].edit_key(
                key,
                self.layout.get_mut().budget.max(1),
                false,
            ),
        }
        self.notice.clear();
        self.reset_view();
    }

    fn scroll(&mut self, delta: isize) {
        let layout = self.layout.get_mut();
        layout.offset = layout.offset.saturating_add_signed(delta).min(layout.limit);
    }

    pub(super) fn event(&mut self, event: &Event) -> bool {
        let key = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => *key,
            Event::Paste(text) => {
                if let Some(editor) = &mut self.editor {
                    let mut text =
                        sanitize_terminal(&text.replace("\r\n", "\n").replace('\r', "\n"));
                    if editor.focus != 0 {
                        text = text.replace('\n', " ");
                    }
                    editor.fields[editor.focus].insert_str(&text);
                    self.notice.clear();
                }
                return false;
            }
            Event::Mouse(m) => {
                let pos = Position::new(m.column, m.row);
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        match self.layout.get_mut().hits.at(pos) {
                            Some(Hit::Select(index)) => {
                                self.select(index);
                                return false;
                            }
                            Some(Hit::Field(field, row, left)) => {
                                if let Some(edit) = &mut self.editor {
                                    edit.focus = field;
                                    let input = &mut edit.fields[field];
                                    let col = usize::from(m.column.saturating_sub(left));
                                    if let Some(i) = input.caret_at_visual(
                                        row,
                                        col,
                                        self.layout.get_mut().budget,
                                    ) {
                                        input.set_cursor(i);
                                    }
                                }
                                return false;
                            }
                            Some(Hit::Key(key)) => key,
                            None => return false,
                        }
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let delta = if m.kind == MouseEventKind::ScrollUp {
                            -1
                        } else {
                            1
                        };
                        if self.layout.get_mut().detail.contains(pos) {
                            self.scroll(3 * delta);
                        } else if self.change.is_none() && !self.unavailable {
                            self.select(self.cursor.saturating_add_signed(delta));
                        }
                        return false;
                    }
                    _ => return false,
                }
            }
            _ => return false,
        };
        if key.kind == KeyEventKind::Repeat
            && matches!(key.code, K::Esc | K::Enter | K::Tab | K::BackTab)
        {
            return false;
        }
        if self.editor.is_some() {
            self.editor_key(key);
            return false;
        }
        if !key.modifiers.is_empty()
            || (key.kind == KeyEventKind::Repeat
                && !matches!(key.code, K::Up | K::Down | K::PageDown | K::PageUp))
        {
            return false;
        }
        if matches!(key.code, K::PageDown | K::PageUp) {
            let step = self.layout.get_mut().detail.height.saturating_sub(1).max(1) as isize;
            self.scroll(if key.code == K::PageUp { -step } else { step });
            return false;
        }
        if self.change.is_some() {
            self.confirm_key(key.code)
        } else {
            self.list_key(key.code)
        }
    }

    fn controls(&self) -> Vec<(&'static str, &'static str, KeyEvent)> {
        let key = |name, label, code| (name, label, KeyEvent::from(code));
        let mut keys = Vec::new();
        if self.unavailable {
            keys.push(key("r", "Reload", K::Char('r')));
        } else if self.editor.is_some() {
            keys.push(key("Enter", "Preview", K::Enter));
            keys.push(key("Tab", "Next field", K::Tab));
            keys.push(("Ctrl+U", "Clear", KeyEvent::new(K::Char('u'), M::CONTROL)));
            keys.push((
                "Ctrl+J",
                "New line",
                KeyEvent::new(K::Char('j'), M::CONTROL),
            ));
        } else if let Some(change) = &self.change {
            keys.push(key("y", change.op.label(), K::Char('y')));
            if matches!(change.op, Op::Save | Op::Update) {
                keys.push(key("e", "Edit", K::Char('e')));
                if change.entry.scope == Scope::Project {
                    keys.push(key("g", "Global", K::Char('g')));
                } else {
                    keys.push(key("p", "Project", K::Char('p')));
                }
            }
        } else {
            keys.push(key("n", "New", K::Char('n')));
            if let Some(e) = self.entries.get(self.cursor) {
                keys.push(key("e", "Edit", K::Char('e')));
                keys.push(key(
                    "Space",
                    if e.enabled { "Disable" } else { "Enable" },
                    K::Char(' '),
                ));
                keys.push(key("d", "Delete", K::Char('d')));
            }
            keys.push(key("r", "Reload", K::Char('r')));
        }
        keys.push(key(
            "Esc",
            if self.change.is_none() {
                "Close"
            } else {
                "Cancel"
            },
            K::Esc,
        ));
        keys
    }

    fn footer(&self, f: &mut Frame, area: Rect, t: Theme, layout: &mut Layout) -> u16 {
        let mut groups = vec![Vec::new()];
        let gap = if area.width >= 64 { 3 } else { 2 };
        let mut used = 0;
        for item in self.controls() {
            let len = (item.0.len() + item.1.len() + 1) as u16;
            if used > 0 && used + len > area.width {
                groups.push(Vec::new());
                used = 0;
            }
            groups.last_mut().unwrap().push(item);
            used += len + gap;
        }
        let height = groups.len() as u16;
        let footer = ui::bottom(area, height);
        for (i, group) in groups.into_iter().enumerate() {
            let mut row = ui::ActionRow::new(f, ui::row(footer, i as u16), t, &mut layout.hits);
            row.gap(gap);
            for (key, label, event) in group {
                row.shortcut(key, label, Hit::Key(event), false);
            }
        }
        height
    }

    fn describe(&self, t: Theme, width: usize, entries: &[Entry], entry: &Entry) -> Description {
        let mut rows = Vec::new();
        let mut project_link = None;
        let mut add = |s: &str, style| rows.extend(wrap_plain(s, style, width, vec![], vec![]));
        let status = memory::status(entries, entry, &self.turn);
        let enabled = if entry.enabled { "Enabled" } else { "Disabled" };
        let color = if status == "Active" { t.ok } else { t.warn };
        let mut header = format!("{} · {enabled}", scope(entry.scope));
        if status != enabled {
            let _ = write!(header, " · {status}");
        }
        add(&header, t.body().fg(color).add_modifier(Modifier::BOLD));
        add(&entry.text, t.body());
        let topic = if entry.topic.is_empty() {
            "None"
        } else {
            &entry.topic
        };
        let expires = entry.expires.as_deref().unwrap_or("Never");
        add(
            &format!("Topic  {topic} · Expires  {expires}"),
            t.body().fg(t.dim),
        );
        add(&format!("Source  {}", entry.source), t.body().fg(t.dim));
        match status {
            "Project wins" => {
                if let Some(index) = entries.iter().position(|other| {
                    other.scope == Scope::Project
                        && memory::overlaps(other, entry)
                        && memory::status(entries, other, &self.turn) == "Active"
                }) {
                    project_link = Some((rows.len(), index));
                    rows.extend(wrap_plain(
                        &format!("Using project preference: {}", entries[index].text),
                        t.body().fg(t.warn),
                        width,
                        vec![],
                        vec![],
                    ));
                } else {
                    add(
                        "Project preference overridden this turn.",
                        t.body().fg(t.warn),
                    );
                }
            }
            "This turn" => add(
                "Current request takes priority. Saved text stays unchanged.",
                t.body().fg(t.warn),
            ),
            "Expired" => add(
                "Not applied. Change or clear the UTC expiry date.",
                t.body().fg(t.warn),
            ),
            "Active"
                if entry.scope == Scope::Project
                    && entries.iter().any(|other| {
                        other.scope == Scope::Global
                            && memory::overlaps(other, entry)
                            && memory::status(entries, other, &self.turn) == "Project wins"
                    }) =>
            {
                add("Overrides the global preference here.", t.body().fg(t.dim))
            }
            _ => {}
        }
        Description { rows, project_link }
    }

    fn preview(&self, change: &Change, t: Theme, width: usize) -> Vec<Line<'static>> {
        let entry = &change.entry;
        if change.op == Op::Delete {
            let mut rows = self.describe(t, width, &self.entries, entry).rows;
            rows.push(Line::styled(
                "Remove this personal preference?",
                t.body().fg(t.err),
            ));
            return rows;
        }
        let mut next = self.entries.clone();
        next.retain(|e| e.id != entry.id);
        next.push(entry.clone());
        let mut rows = self.describe(t, width, &next, entry).rows;
        if let Some(old) = change.previous.as_ref().filter(|_| change.op == Op::Update) {
            rows.push(Line::default());
            rows.push(Line::styled("Previous", t.heading_style()));
            rows.extend(self.describe(t, width, &self.entries, old).rows);
        }
        rows
    }

    fn details(f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout, rows: Vec<Line<'static>>) {
        layout.detail = area;
        let height = usize::from(area.height);
        let scroll = rows.len() > height;
        let available = height.saturating_sub(usize::from(scroll));
        layout.limit = rows.len().saturating_sub(available);
        layout.offset = layout.offset.min(layout.limit);
        for (i, row) in rows
            .into_iter()
            .skip(layout.offset)
            .take(available)
            .enumerate()
        {
            f.render_widget(row, ui::row(area, i as u16));
        }
        if scroll {
            let mut nav = ui::ActionRow::new(f, ui::bottom(area, 1), t, &mut layout.hits);
            nav.shortcut("PgUp", "Up", Hit::Key(K::PageUp.into()), false);
            nav.shortcut("PgDn", "Down", Hit::Key(K::PageDown.into()), false);
            nav.place(
                Line::styled(
                    format!("{} / {}", layout.offset + 1, layout.limit + 1),
                    t.body().fg(t.dim),
                ),
                None,
                true,
            );
        }
    }

    fn list(&self, f: &mut Frame, t: Theme, body: Rect, layout: &mut Layout) {
        let Some(entry) = self.entries.get(self.cursor) else {
            f.render_widget(
                Line::styled("No saved preferences", t.heading_style()),
                ui::row(body, 0),
            );
            let tip = "Use /remember <preference> or choose New.";
            for (i, line) in wrap_plain(tip, t.body(), body.width as usize, vec![], vec![])
                .into_iter()
                .enumerate()
            {
                f.render_widget(line, ui::row(body, 2 + i as u16));
            }
            return;
        };
        let (list, detail) = if body.width >= 100 {
            let w = body.width / 2;
            (
                Rect {
                    width: w - 1,
                    ..body
                },
                Rect::new(body.x + w + 1, body.y, body.width - w - 1, body.height),
            )
        } else {
            let h = body.height.saturating_sub(8).max(3).min(body.height / 2);
            (ui::band(body, 0, h), ui::band(body, h + 1, body.height))
        };
        let (first, shown) = ui::window(self.cursor, self.entries.len(), list.height.into());
        for (i, e) in self.entries.iter().enumerate().skip(first).take(shown) {
            let selected = i == self.cursor;
            let status = memory::status(&self.entries, e, &self.turn);
            let pos = ui::row(list, (i - first) as u16);
            let label = format!(
                "{} {:<7}  ",
                if selected { t.glyphs.prompt } else { " " },
                scope(e.scope)
            );
            let left = usize::from(list.width).saturating_sub(label.width() + status.width() + 2);
            let text = t.clip(&sanitize_terminal(&e.text).replace('\n', " "), left);
            let style = if selected { t.selection() } else { t.body() };
            let badge = if selected {
                style
            } else {
                style.fg(if status == "Active" { t.ok } else { t.dim })
            };
            let gap = " ".repeat(left.saturating_sub(text.width()) + 2);
            let line = Line::from(vec![
                Span::styled(label, style.add_modifier(Modifier::BOLD)),
                Span::styled(text, style),
                Span::styled(gap, style),
                Span::styled(status, badge),
            ]);
            f.render_widget(line, pos);
            layout.hits.add(pos, Hit::Select(i));
        }
        ui::surface(f, detail, t, ui::Role::Panel);
        let detail = ui::inset(detail, 1);
        let description = self.describe(t, usize::from(detail.width), &self.entries, entry);
        let count = description.rows.len();
        Self::details(f, t, detail, layout, description.rows);
        if let Some((start, index)) = description.project_link {
            let visible = usize::from(detail.height).saturating_sub(usize::from(layout.limit > 0));
            for n in start.max(layout.offset)..count.min(layout.offset + visible) {
                layout.hits.add(
                    ui::row(detail, (n - layout.offset) as u16),
                    Hit::Select(index),
                );
            }
        }
    }

    fn fields(f: &mut Frame, t: Theme, body: Rect, layout: &mut Layout, editor: &Editor) {
        let budget = usize::from(body.width.saturating_sub(4)).max(1);
        layout.budget = budget;
        let content = body.height.saturating_sub(5).clamp(2, 9);
        let mut y = 0;
        for (index, label) in ["Content", "Topic · optional", "Expires · YYYY-MM-DD (UTC)"]
            .iter()
            .enumerate()
        {
            let focused = editor.focus == index;
            let title = ui::row(body, y);
            let style = if focused {
                t.key_style()
            } else {
                t.body().fg(t.dim)
            };
            f.render_widget(Line::styled(*label, style), title);
            let area = ui::band(body, y + 1, if index == 0 { content - 1 } else { 1 });
            y += 1 + area.height;
            if body.height >= 18 {
                y += 1;
            }
            if area.is_empty() {
                continue;
            }
            ui::surface(f, area, t, ui::Role::Field);
            if focused {
                ui::rail(f, area, t, t.accent);
            }
            let inner = ui::inset(area, 1);
            let (rows, caret, col) = editor.fields[index].visual_rows(budget);
            let first = (caret + 1).saturating_sub(inner.height as usize);
            layout.hits.add(title, Hit::Field(index, first, inner.x));
            for offset in 0..inner.height {
                let row = first + usize::from(offset);
                if let Some(line) = rows.get(row) {
                    f.render_widget(
                        Line::styled(line.as_str(), t.body()),
                        ui::row(inner, offset),
                    );
                }
                layout.hits.add(
                    ui::row(area, offset),
                    Hit::Field(index, row.min(rows.len() - 1), inner.x),
                );
            }
            if focused {
                f.set_cursor_position(Position::new(
                    inner.x + col.min(budget) as u16,
                    inner.y + (caret - first) as u16,
                ));
            }
        }
    }

    pub(super) fn draw(&self, f: &mut Frame, t: Theme) {
        let mut layout = self.layout.borrow_mut();
        layout.hits.clear();
        layout.shown = false;
        let area = f.area();
        ui::surface(f, area, t, ui::Role::Base);
        let area = ui::inset(ui::measure(area, 128), if area.width >= 58 { 2 } else { 1 });
        if area.width < 28 || area.height < 12 {
            ui::section(f, ui::row(area, 0), t, "Resize", "Esc back");
            return;
        }
        let width = usize::from(area.width);
        let title = if self.unavailable {
            "Memory unavailable".into()
        } else if self.editor.is_some() {
            "Edit memory".into()
        } else if let Some(change) = &self.change {
            format!("{} memory?", change.op.label())
        } else {
            "Personal memory".into()
        };
        let count = self
            .entries
            .iter()
            .filter(|e| e.scope == Scope::Project)
            .count();
        let meta = if let Some(change) = &self.change {
            scope(change.entry.scope).to_owned()
        } else {
            format!("{count} project · {} global", self.entries.len() - count)
        };
        ui::section(f, ui::row(area, 0), t, &title, &meta);
        let footer = self.footer(f, area, t, &mut layout);
        let root = self.cwd.to_string_lossy();
        let path = root.strip_prefix(r"\\?\").unwrap_or(&root);
        let context = if self
            .change
            .as_ref()
            .is_some_and(|c| c.entry.scope == Scope::Global)
        {
            "Global · applies across all projects".into()
        } else {
            format!("Project · {path}")
        };
        f.render_widget(
            Line::styled(
                ui::clip_middle(&context, width, t.glyphs.ellipsis),
                t.body().fg(t.dim),
            ),
            ui::row(area, 1),
        );
        let hint = if self.change.is_some() {
            "Personal settings only · repository files stay unchanged"
        } else {
            "Personal settings · /instructions shows repository rules"
        };
        let mut start = 2;
        if area.height >= 17 {
            f.render_widget(
                Line::styled(t.clip(hint, width), t.body().fg(t.dim)),
                ui::row(area, start),
            );
            start += 1;
            ui::rule(f, ui::row(area, start), t);
            start += 1;
        }
        if !self.notice.is_empty() {
            let color = if ["Saved", "Updated", "Enabled", "Disabled", "Deleted"]
                .contains(&self.notice.as_str())
            {
                t.ok
            } else {
                t.warn
            };
            f.render_widget(
                Line::styled(
                    t.clip(&sanitize_terminal(&self.notice), width),
                    t.body().fg(color),
                ),
                ui::row(area, start),
            );
            start += 1;
        }
        if self.unavailable {
            return;
        }
        let body = ui::band(area, start, area.height.saturating_sub(start + footer));
        if let Some(editor) = &self.editor {
            Self::fields(f, t, body, &mut layout, editor);
        } else if let Some(change) = &self.change {
            let rows = self.preview(change, t, width);
            Self::details(f, t, body, &mut layout, rows);
            layout.shown = true;
        } else {
            self.list(f, t, body, &mut layout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::frame_rows;
    use ratatui::{backend::TestBackend, crossterm::event::MouseEvent, Terminal};

    fn entry(id: u64, scope: Scope, text: &str) -> Entry {
        let mut entry = memory::draft(text, "/remember");
        entry.id = id;
        entry.scope = scope;
        entry
    }
    fn panel(turn: &str, draft: Option<Entry>) -> Panel {
        let records = vec![
            entry(2, Scope::Global, "language = French"),
            entry(1, Scope::Project, "language = English"),
        ];
        Panel::new("project A".into(), turn, Ok(records), draft)
    }
    fn render(panel: &Panel, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| panel.draw(f, Theme::default())).unwrap();
        frame_rows(&term)
    }
    fn key(panel: &mut Panel, code: K) -> bool {
        panel.event(&Event::Key(code.into()))
    }
    fn click(panel: &mut Panel, w: u16, h: u16, what: &str) {
        let rows = render(panel, w, h);
        let (y, row) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains(what))
            .unwrap_or_else(|| panic!("{what}: {rows:?}"));
        let x = row[..row.find(what).unwrap()].width();
        panel.event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            row: y as u16,
            column: x as u16,
            modifiers: M::NONE,
        }));
    }

    #[test]
    fn direct_preview_retargets_the_matching_record_only_after_explicit_scope_selection() {
        let mut p = panel("", Some(entry(3, Scope::Project, "language = Chinese")));
        let initial = render(&p, 80, 24).join("\n");
        for part in [
            "Update memory?",
            "Previous",
            "language = English",
            "language = Chinese",
            "y Update",
        ] {
            assert!(initial.contains(part), "{part}: {initial}");
        }
        assert_eq!(p.change.as_ref().unwrap().entry.id, 1);
        click(&mut p, 80, 24, "g Global");
        assert_eq!(p.change.as_ref().unwrap().entry.id, 2);
        // No late confirm from the old frame, paste or key repeat.
        key(&mut p, K::Char('y'));
        let global = render(&p, 120, 34).join("\n");
        assert!(global.contains("Project wins") && global.contains("language = French"));
        p.event(&Event::Paste("y".into()));
        let mut repeat = KeyEvent::from(K::Char('y'));
        repeat.kind = KeyEventKind::Repeat;
        p.event(&Event::Key(repeat));
        assert!(!p.saved());
        click(&mut p, 120, 34, "p Project");
        assert_eq!(p.change.as_ref().unwrap().entry.id, 1);
        assert!(key(&mut p, K::Esc));
        assert!(!p.saved());
    }

    #[test]
    fn editing_an_existing_item_keeps_its_own_identity_and_cannot_replace_a_peer() {
        let mut p = panel("", None);
        let original = p.entries.clone();
        assert_eq!(original[0].scope, Scope::Project);
        key(&mut p, K::Char('e'));
        key(&mut p, K::Enter);
        key(&mut p, K::Char('g'));
        let change = p.change.as_ref().unwrap();
        assert_eq!(change.previous.as_ref(), Some(&original[0]));
        assert_eq!(change.entry.id, original[0].id);
        assert_eq!(change.entry.scope, Scope::Global);
        key(&mut p, K::Esc);
        for op in [K::Char(' '), K::Char('d')] {
            key(&mut p, op);
            assert!(p.change.is_some());
            assert!(!key(&mut p, K::Esc));
        }
        assert_eq!(p.entries, original);
        assert!(!p.saved());
    }

    #[test]
    fn editor_uses_the_actual_clicked_field_and_validates_expiration_before_preview() {
        for (w, h) in [(40, 16), (80, 24), (120, 34)] {
            let mut p = panel("", None);
            click(&mut p, w, h, "n New");
            p.event(&Event::Paste("Use the project colors".into()));
            click(&mut p, w, h, "Topic");
            p.event(&Event::Paste("ui.palette".into()));
            click(&mut p, w, h, "Expires");
            p.event(&Event::Paste("2020-02-31".into()));
            key(&mut p, K::Enter);
            assert!(p.editor.is_some() && !p.notice.is_empty());
            p.event(&Event::Key(KeyEvent::new(K::Char('u'), M::CONTROL)));
            p.event(&Event::Paste("2000-01-01".into()));
            click(&mut p, w, h, "Enter Preview");
            let frame = render(&p, w, h).join("\n");
            assert!(
                frame.contains("Expired")
                    && frame.contains("ui.palette")
                    && frame.contains("2000-01-01"),
                "{frame}"
            );
            assert!(!p.saved());
        }
    }

    #[test]
    fn display_distinguishes_this_turn_from_disabled_and_overridden_preferences() {
        let mut p = panel("This time language = Spanish", None);
        let frame = render(&p, 80, 24).join("\n");
        assert!(frame.contains("This turn") && frame.contains("/instructions"));
        p.turn.clear();
        key(&mut p, K::Down);
        let global = render(&p, 120, 34).join("\n");
        assert!(global.contains("Project wins") && global.contains("Using project preference"));
        click(&mut p, 120, 34, "Using project preference");
        assert_eq!(p.cursor, 0);
        p.entries[0].enabled = false;
        let frame = render(&p, 80, 24).join("\n");
        assert!(
            frame.contains("Active")
                && frame.contains("Disabled")
                && !frame.contains("Project wins")
        );
        assert!(!p.saved());
    }
}
