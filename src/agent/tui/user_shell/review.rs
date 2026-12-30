//! Read-only browser for commands explicitly run by the user. The cursor and
//! range refer to original pipe lines, never headers or wrapped display rows.
use std::cell::RefCell;

use ratatui::crossterm::event::{
    Event, KeyCode as K, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
};
use ratatui::layout::Position;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::Frame;
use unicode_width::UnicodeWidthChar;

use super::super::{
    theme::{clipboard_text, sanitize_terminal, Theme},
    ui,
};
use super::Entry;
use crate::llm::CommandRecord;
use crate::tools::shell::approval_text;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Close,
    Insert(String),
    Recall(usize),
}

#[derive(Clone, Copy)]
enum Hit {
    Key(K),
    Row(usize),
}

struct Row {
    line: usize,
    text: String,
}

#[derive(Default)]
struct Layout {
    id: Option<u64>,
    width: usize,
    digits: usize,
    stdout: usize,
    total: usize,
    rows: Vec<Row>,
    top: usize,
    page: usize,
    hits: ui::Targets<Hit>,
}

impl Layout {
    // Finished records are immutable. Reflow only on a resize or history jump.
    fn prepare(&mut self, entry: &Entry, width: usize) {
        self.hits.clear();
        if self.id == Some(entry.id) && self.width == width {
            return;
        }
        self.id = Some(entry.id);
        self.width = width;
        self.rows.clear();
        self.top = 0;
        let record = &entry.record;
        self.stdout = record.stdout.lines().count();
        self.total = self.stdout + record.stderr.lines().count();
        self.digits = self.total.to_string().len();
        let room = width.saturating_sub(self.digits + 11).max(2);
        for (line, raw) in output(record).enumerate() {
            let text = sanitize_terminal(raw);
            let mut start = 0;
            let mut used = 0;
            for (offset, ch) in text.char_indices() {
                let cells = ch.width().unwrap_or(0);
                if used + cells > room {
                    self.rows.push(Row {
                        line,
                        text: text[start..offset].into(),
                    });
                    start = offset;
                    used = 0;
                }
                used += cells;
            }
            self.rows.push(Row {
                line,
                text: text[start..].into(),
            });
        }
    }

    fn first(&self, line: usize) -> usize {
        self.rows.partition_point(|r| r.line < line)
    }

    fn position(&self, line: usize, wrap: usize) -> usize {
        (self.first(line) + wrap).min(self.first(line + 1).saturating_sub(1))
    }
}

fn output(record: &CommandRecord) -> impl Iterator<Item = &str> {
    record.stdout.lines().chain(record.stderr.lines())
}

pub(super) struct Review {
    index: usize,
    cursor: usize,
    wrap: usize,
    anchor: Option<usize>,
    dragging: bool,
    layout: RefCell<Layout>,
}

impl Review {
    pub(super) fn new(index: usize) -> Self {
        Self {
            index,
            cursor: 0,
            wrap: 0,
            anchor: None,
            dragging: false,
            layout: RefCell::default(),
        }
    }

    fn selection(&self) -> (usize, usize) {
        let other = self.anchor.unwrap_or(self.cursor);
        (self.cursor.min(other), self.cursor.max(other))
    }

    fn focus_row(&mut self, index: usize) {
        let layout = self.layout.get_mut();
        let index = index.min(layout.rows.len().saturating_sub(1));
        if let Some(row) = layout.rows.get(index) {
            self.cursor = row.line;
            self.wrap = index - layout.first(self.cursor);
        }
    }

    fn scroll(&mut self, delta: isize) {
        let current = self.layout.get_mut().position(self.cursor, self.wrap);
        self.focus_row(current.saturating_add_signed(delta));
    }

    pub(super) fn event(&mut self, event: &Event, entries: &[Entry]) -> Action {
        let Some(entry) = entries.get(self.index) else {
            return Action::Close;
        };
        // Ignore stale mouse/insert actions after the history changes.
        if self.layout.get_mut().id.is_some_and(|id| id != entry.id) {
            return Action::Close;
        }
        let (key, extend, repeat) = match event {
            Event::Key(k)
                if k.kind != KeyEventKind::Release && (k.modifiers - M::SHIFT).is_empty() =>
            {
                self.dragging = false;
                (
                    k.code,
                    k.modifiers.contains(M::SHIFT),
                    k.kind == KeyEventKind::Repeat,
                )
            }
            Event::Mouse(m) => {
                let hit = self
                    .layout
                    .get_mut()
                    .hits
                    .at(Position::new(m.column, m.row));
                match m.kind {
                    MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                        self.scroll(if m.kind == MouseEventKind::ScrollDown {
                            3
                        } else {
                            -3
                        });
                        return Action::None;
                    }
                    MouseEventKind::Down(MouseButton::Left) => match hit {
                        Some(Hit::Key(code)) => (code, false, false),
                        Some(Hit::Row(row)) => {
                            self.dragging = true;
                            if m.modifiers.contains(M::SHIFT) {
                                self.anchor.get_or_insert(self.cursor);
                            }
                            self.focus_row(row);
                            return Action::None;
                        }
                        None => return Action::None,
                    },
                    MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                        if let Some(Hit::Row(row)) = hit {
                            self.anchor.get_or_insert(self.cursor);
                            self.focus_row(row);
                        }
                        return Action::None;
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        self.dragging = false;
                        return Action::None;
                    }
                    _ => return Action::None,
                }
            }
            _ => return Action::None,
        };
        let layout = self.layout.get_mut();
        let total = layout.total;
        if extend
            && matches!(
                key,
                K::Up | K::Down | K::Home | K::End | K::PageUp | K::PageDown
            )
        {
            self.anchor.get_or_insert(self.cursor);
        }
        match key {
            K::Esc => return Action::Close,
            K::Left | K::Char('[') if self.index > 0 => *self = Self::new(self.index - 1),
            K::Right | K::Char(']') if self.index + 1 < entries.len() => {
                *self = Self::new(self.index + 1)
            }
            K::Char('r') if !repeat && !extend => return Action::Recall(self.index),
            _ if total == 0 => {}
            K::Home => self.focus_row(0),
            K::End => self.focus_row(usize::MAX),
            K::Up | K::Down => {
                self.cursor = self
                    .cursor
                    .saturating_add_signed(if key == K::Up { -1 } else { 1 })
                    .min(total - 1);
                self.wrap = 0;
            }
            K::PageUp | K::PageDown => {
                let page = layout.page.saturating_sub(1).max(1) as isize;
                self.scroll(if key == K::PageUp { -page } else { page });
            }
            K::Char(' ') if !repeat => {
                self.anchor = if self.anchor.is_some() {
                    None
                } else {
                    Some(self.cursor)
                };
            }
            K::Enter if !repeat && !extend => {
                let (first, last) = self.selection();
                let selected = output(&entry.record)
                    .skip(first)
                    .take(last - first + 1)
                    .map(clipboard_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                if !selected.is_empty() {
                    return Action::Insert(selected);
                }
            }
            _ => {}
        }
        Action::None
    }

    pub(super) fn draw(&self, f: &mut Frame, t: Theme, entries: &[Entry]) {
        let area = f.area();
        ui::surface(f, area, t, ui::Role::Base);
        let area = ui::inset(area, if area.width >= 60 { 2 } else { 1 });
        let mut layout = self.layout.borrow_mut();
        layout.hits.clear();
        let Some(entry) = entries.get(self.index) else {
            ui::section(f, ui::row(area, 0), t, "No user commands", "Esc Close");
            return;
        };
        let width = usize::from(area.width);
        if width < 22 || area.height < 9 {
            *layout = Layout::default();
            ui::section(f, ui::row(area, 0), t, "Esc Close", "Resize");
            return;
        }
        layout.prepare(entry, width);
        let record = &entry.record;
        let scope = entry.scope.label();
        let title = if width >= 36 { "User command" } else { "User" };
        ui::section(
            f,
            ui::row(area, 0),
            t,
            &format!("{title} #{}", entry.id),
            scope,
        );
        let (status, color) = match record.code {
            Some(code) => (format!("exit {code}"), if code == 0 { t.ok } else { t.err }),
            None if !record.notice.is_empty() => (approval_text(&record.notice, false), t.warn),
            None => ("No exit code".into(), t.warn),
        };
        let notice = if record.code.is_some() && !record.notice.is_empty() {
            format!(" · {}", approval_text(&record.notice, false))
        } else {
            String::new()
        };
        let count = format!("{} / {}", self.index + 1, entries.len());
        let status = format!("{status}{notice} · {} ms", record.elapsed_ms);
        let line = ui::row(area, 1);
        f.render_widget(
            Line::styled(
                ui::fit(
                    &status,
                    width.saturating_sub(count.len() + 2),
                    t.glyphs.ellipsis,
                ),
                t.body().fg(color),
            ),
            line,
        );
        ui::end(f, line, &count, t.body().fg(t.dim));
        for (row, label, value) in [(2, "Command", &record.command), (3, "cwd", &record.cwd)] {
            let text = ui::clip_middle(
                &approval_text(value, false),
                width.saturating_sub(9),
                t.glyphs.ellipsis,
            );
            f.render_widget(
                Line::from(vec![
                    Span::styled(format!("{label:<9}"), t.body().fg(t.dim)),
                    Span::styled(text, t.body()),
                ]),
                ui::row(area, row),
            );
        }
        let footer = ui::bottom(area, 3);
        let rules = area.height >= 13;
        let start = 4 + u16::from(rules);
        if rules {
            ui::rule(f, ui::row(area, 4), t);
            ui::rule(f, ui::row(area, area.height - 4), t);
        }
        let body = ui::band(
            area,
            start,
            area.height - start - footer.height - u16::from(rules),
        );
        layout.page = body.height as usize;
        let current = layout.position(self.cursor, self.wrap);
        layout.top = layout
            .top
            .min(current)
            .max((current + 1).saturating_sub(layout.page))
            .min(layout.rows.len().saturating_sub(layout.page));
        let (first, last) = self.selection();
        if layout.rows.is_empty() {
            f.render_widget(
                Line::styled("(no output)", t.body().fg(t.dim)),
                ui::row(body, 0),
            );
        }
        for y in 0..body.height {
            let i = layout.top + usize::from(y);
            let Some(row) = layout.rows.get(i) else { break };
            let line = row.line;
            let stderr = line >= layout.stdout;
            let stream = if stderr { "stderr" } else { "stdout" };
            let start = y == 0 || layout.rows[i - 1].line != line;
            let prefix = if start {
                format!("{stream} {:>digits$}", line + 1, digits = layout.digits)
            } else {
                " ".repeat(layout.digits + 7)
            };
            let marker = if i == current { t.glyphs.prompt } else { " " };
            let target = ui::row(body, y);
            let selected = (first..=last).contains(&line);
            if selected {
                ui::surface(f, target, t, ui::Role::Selected);
            }
            let mut style = t.body();
            if selected {
                style = style.add_modifier(Modifier::BOLD);
            }
            let color = if stderr { t.err } else { t.dim };
            f.render_widget(
                Line::from(vec![
                    Span::styled(format!("{marker} "), t.key_style()),
                    Span::styled(format!("{prefix}  "), style.fg(color)),
                    Span::styled(row.text.as_str(), style),
                ]),
                target,
            );
            layout.hits.add(target, Hit::Row(i));
        }
        let total = layout.total;
        let mut controls = ui::ActionRow::new(f, ui::row(footer, 0), t, &mut layout.hits);
        if self.index > 0 {
            controls.shortcut("[", "Older", Hit::Key(K::Left), false);
        }
        if self.index + 1 < entries.len() {
            controls.shortcut("]", "Newer", Hit::Key(K::Right), false);
        }
        let selection = if total == 0 {
            String::new()
        } else if first == last {
            format!("Line {} / {total}", first + 1)
        } else {
            format!("Lines {}-{} / {total}", first + 1, last + 1)
        };
        controls.place(Line::styled(selection, t.body().fg(t.dim)), None, true);
        let mut actions = ui::ActionRow::new(f, ui::row(footer, 1), t, &mut layout.hits);
        actions.shortcut("Esc", "Close", Hit::Key(K::Esc), true);
        if total > 0 {
            actions.shortcut(
                "Enter",
                if width >= 50 {
                    "Insert to draft"
                } else {
                    "Insert"
                },
                Hit::Key(K::Enter),
                false,
            );
        }
        actions.shortcut("r", "Recall", Hit::Key(K::Char('r')), false);
        if total > 0 {
            let mut nav = ui::ActionRow::new(f, ui::row(footer, 2), t, &mut layout.hits);
            nav.shortcut(
                "Space",
                if self.anchor.is_some() {
                    "Reset"
                } else {
                    "Mark"
                },
                Hit::Key(K::Char(' ')),
                false,
            );
            nav.shortcut(
                t.glyph("↑", "Up"),
                t.glyph("Up", ""),
                Hit::Key(K::Up),
                false,
            );
            nav.shortcut(
                t.glyph("↓", "Down"),
                t.glyph("Down", ""),
                Hit::Key(K::Down),
                false,
            );
            nav.shortcut(
                "PgUp",
                if width < 50 { "" } else { "Prev" },
                Hit::Key(K::PageUp),
                false,
            );
            nav.shortcut(
                "PgDn",
                if width < 50 { "" } else { "Next" },
                Hit::Key(K::PageDown),
                false,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Scope;
    use super::*;
    use crate::agent::tui::tests::frame_rows;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyEvent, MouseEvent};
    use ratatui::Terminal;

    fn sample(id: u64, scope: Scope) -> Entry {
        Entry {
            id,
            scope,
            record: CommandRecord {
                command: "python test.py".into(),
                cwd: "D:/project".into(),
                stdout: "PRIVATE\n\tkeep 1\r\nkeep 2\n".into(),
                stderr: "\x1b[31mproblem\x1b[0m\nother".into(),
                code: Some(9),
                elapsed_ms: 24,
                ..CommandRecord::default()
            },
        }
    }

    fn draw(panel: &Review, entries: &[Entry], width: u16, height: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| panel.draw(f, Theme::default(), entries))
            .unwrap();
        frame_rows(&term)
    }

    fn key(code: K) -> Event {
        Event::Key(KeyEvent::new(code, M::NONE))
    }

    #[test]
    fn insert_only_the_marked_lines_across_pipes_then_recall_the_right_record() {
        let entries = [sample(1, Scope::Shared), sample(2, Scope::Local)];
        let mut panel = Review::new(1);
        let screen = draw(&panel, &entries, 80, 24).join("\n");
        for text in [
            "User command #2",
            "Local only",
            "exit 9",
            "D:/project",
            "stdout",
            "stderr",
            "Insert to draft",
            "Recall",
        ] {
            assert!(screen.contains(text), "{text}: {screen}");
        }
        for code in [K::Down, K::Char(' '), K::Down, K::Down] {
            assert_eq!(panel.event(&key(code), &entries), Action::None);
        }
        assert!(draw(&panel, &entries, 40, 16)
            .join("\n")
            .contains("Lines 2-4 / 5"));
        assert_eq!(
            panel.event(&key(K::Enter), &entries),
            Action::Insert("\tkeep 1\nkeep 2\nproblem".into())
        );
        panel.event(&key(K::Left), &entries);
        let older = draw(&panel, &entries, 80, 24).join("\n");
        assert!(older.contains("Shared") && older.contains("Line 1 / 5"));
        assert_eq!(panel.event(&key(K::Char('r')), &entries), Action::Recall(0));
        assert_eq!(panel.event(&key(K::Esc), &entries), Action::Close);
    }

    #[test]
    fn mouse_drag_and_insert_use_only_shown_lines() {
        let entries = [sample(1, Scope::Next)];
        for (width, height) in [(40, 16), (80, 24), (120, 34)] {
            let mut panel = Review::new(0);
            let rows = draw(&panel, &entries, width, height);
            let mouse = |label: &str, kind| {
                let row = rows.iter().position(|row| row.contains(label)).unwrap();
                Event::Mouse(MouseEvent {
                    kind,
                    modifiers: M::NONE,
                    row: row as u16,
                    column: rows[row].find(label).unwrap() as u16,
                })
            };
            let down = MouseEventKind::Down(MouseButton::Left);
            let drag = MouseEventKind::Drag(MouseButton::Left);
            assert_eq!(panel.event(&mouse("keep 2", down), &entries), Action::None);
            panel.event(&mouse("keep 1", drag), &entries);
            panel.event(
                &mouse("keep 1", MouseEventKind::Up(MouseButton::Left)),
                &entries,
            );
            draw(&panel, &entries, width, height);
            assert_eq!(
                panel.event(&mouse("Insert", down), &entries),
                Action::Insert("\tkeep 1\nkeep 2".into())
            );
        }
    }

    #[test]
    fn wrapping_and_resize_do_not_truncate_or_duplicate_output() {
        let mut item = sample(3, Scope::Local);
        let text = format!("{}终点", " 中英文  ".repeat(12000));
        item.record.stdout = format!("before\n{text}\nafter");
        let entries = [item];
        let mut panel = Review::new(0);
        draw(&panel, &entries, 40, 16);
        panel.event(&key(K::Down), &entries);
        panel.event(&key(K::PageDown), &entries);
        draw(&panel, &entries, 120, 34);
        assert_eq!(panel.event(&key(K::Enter), &entries), Action::Insert(text));
        panel.event(&key(K::End), &entries);
        let end = draw(&panel, &entries, 40, 16).join("\n");
        assert!(end.contains("终点") && end.contains("other"));
        assert_eq!(
            panel.event(&key(K::Enter), &entries),
            Action::Insert("other".into())
        );
    }

    #[test]
    fn status_text_is_never_inserted_as_pipe_data() {
        let mut item = sample(1, Scope::Local);
        item.record = CommandRecord {
            notice: "Stopped by user".into(),
            ..Default::default()
        };
        let entries = [item];
        let mut panel = Review::new(0);
        let screen = draw(&panel, &entries, 80, 24).join("\n");
        assert!(screen.contains("Stopped by user") && screen.contains("(no output)"));
        assert!(!screen.contains("Insert to draft"));
        assert_eq!(panel.event(&key(K::Enter), &entries), Action::None);
        assert_eq!(
            panel.event(&key(K::Enter), &[sample(2, Scope::Next)]),
            Action::Close
        );
    }
}
