use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::Frame;

use super::super::{
    theme::{sanitize_terminal, Theme},
    transcript::wrap_plain,
    ui,
};
use super::{compare::Change, label, Book, Hit, Panel, Version};

struct Row {
    step: Option<usize>,
    line: Line<'static>,
}

struct Page {
    width: usize,
    rows: Vec<Row>,
    theme: Theme,
}

impl Page {
    fn section(&mut self, title: String) {
        if !self.rows.is_empty() {
            self.rows.push(Row {
                step: None,
                line: Line::default(),
            });
        }
        self.rows.push(Row {
            step: None,
            line: Line::styled(title, self.theme.heading_style()),
        });
    }
    fn add(&mut self, step: Option<usize>, prefix: String, style: Style, text: &str, body: Style) {
        let prefix = Span::styled(prefix, style);
        let indent = prefix.width().min(8);
        self.rows.extend(
            wrap_plain(
                text,
                body,
                self.width,
                vec![prefix],
                vec![Span::raw(" ".repeat(indent))],
            )
            .into_iter()
            .map(|line| Row { step, line }),
        );
    }
    fn notes(&mut self, version: u64, v: &Version, heading: &str) {
        if v.notes.is_empty() {
            return;
        }
        self.section(heading.to_owned());
        for note in &v.notes {
            self.add(
                None,
                format!(
                    "  {}{}",
                    label(version, note.selection),
                    self.theme.separator()
                ),
                self.theme.body().fg(self.theme.accent_alt),
                &note.text,
                self.theme.body(),
            );
        }
    }
}

impl Panel {
    fn rows(&self, t: Theme, book: &Book, width: usize) -> Vec<Row> {
        let mut page = Page {
            rows: Vec::new(),
            width,
            theme: t,
        };
        let Some(v) = book.version(self.version) else {
            return page.rows;
        };
        let old_no = self.version.saturating_sub(1);
        let old = book.version(old_no);
        let diff = &self.diff;
        let sep = t.separator();
        let done = v.steps.iter().filter(|(_, s)| s == "completed").count();
        let mut title = format!("Steps{sep}{done} of {} complete", v.steps.len());
        if old.is_some() {
            title.push_str(&format!("{sep}compared with v{old_no}"));
        }
        page.section(title);
        for (i, (text, status)) in v.steps.iter().enumerate() {
            let (state, ink) = match status.as_str() {
                "completed" => (t.glyphs.ok, t.ok),
                "in_progress" => (t.glyphs.play, t.accent),
                _ => (t.glyphs.open_circle, t.dim),
            };
            let change = diff.changes.get(i).copied().unwrap_or(Change::Same);
            let (kind, color) = match change {
                Change::Added => ("Added  ", t.add),
                Change::Changed(_) => ("Changed  ", t.warn),
                Change::Same => ("", ink),
            };
            let mark = if self.cursor == i {
                t.glyphs.prompt
            } else {
                " "
            };
            page.add(
                Some(i),
                format!("{mark} {state} {}. {kind}", i + 1),
                t.body().fg(color),
                text,
                t.body(),
            );
            if let (Some(prev), Change::Changed(j)) = (old, change) {
                page.add(
                    None,
                    format!("    v{old_no} step {}{sep}", j + 1),
                    t.body().fg(t.del),
                    &prev.steps[j].0,
                    t.body().fg(t.dim),
                );
            }
        }
        if let Some(prev) = old {
            for &i in &diff.removed {
                page.add(
                    None,
                    format!("  Removed  v{old_no} step {}{sep}", i + 1),
                    t.body().fg(t.del),
                    &prev.steps[i].0,
                    t.body().fg(t.dim),
                );
            }
        }
        page.notes(self.version, v, "Review notes");
        if let Some(prev) = old {
            page.notes(old_no, prev, "Previous feedback");
        }
        if !v.requirements.is_empty() {
            page.section("Requirements".into());
            for text in &v.requirements {
                page.add(
                    None,
                    format!("  {} ", t.glyphs.bullet),
                    t.body().fg(t.accent_alt),
                    text,
                    t.body(),
                );
            }
        }
        page.rows
    }

    pub(in crate::agent::tui) fn draw(&self, f: &mut Frame, area: Rect, t: Theme, book: &Book) {
        let mut targets = self.hits.borrow_mut();
        targets.clear();
        if area.is_empty() {
            return;
        }
        ui::surface(f, area, t, ui::Role::Panel);
        let space = ui::inset(ui::measure(area, 116), 2);
        let width = usize::from(space.width);
        let sep = t.separator();
        let editable = book.editable(self.version);
        let status = if self.version != book.latest() {
            format!("Historical version{sep}read-only")
        } else if book.approved == Some(self.version) {
            "Approved".into()
        } else if book.revising {
            "Revision requested".into()
        } else if !editable {
            "Read-only".into()
        } else {
            "Awaiting approval".into()
        };
        ui::section(
            f,
            ui::row(space, 0),
            t,
            &format!("Plan review{sep}v{}", self.version),
            &status,
        );
        ui::rule(f, ui::row(space, 1), t);
        let extra = if self.editor.is_some() {
            5
        } else if self.confirmation.is_some() {
            3
        } else {
            0
        };
        let footer = ui::bottom(space, extra + 3);
        let body = ui::band(space, 2, space.height.saturating_sub(5 + extra));
        let rows = self.rows(t, book, width);
        let height = usize::from(body.height);
        let max = rows.len().saturating_sub(height);
        self.page.set(height.saturating_sub(1).max(1));
        self.limit.set(max);
        let mut top = self.offset.get().min(max);
        if self.follow.replace(false) {
            if let Some(pos) = rows.iter().position(|r| r.step == Some(self.cursor)) {
                if pos < top || pos >= top + height {
                    top = pos.saturating_sub(height / 3).min(max);
                }
            }
        }
        self.offset.set(top);
        let (a, b) = self.selection();
        for (y, row) in rows.into_iter().skip(top).take(height).enumerate() {
            let rect = ui::row(body, y as u16);
            if let Some(step) = row.step {
                if (a..=b).contains(&step) {
                    f.buffer_mut().set_style(rect, t.selection());
                }
                targets.add(rect, Hit::Step(step));
            }
            f.render_widget(row.line, rect);
        }
        ui::rule(f, ui::row(footer, 0), t);
        let controls = ui::bottom(footer, 2);
        let mut buttons = ui::ActionRow::new(f, ui::row(controls, 0), t, &mut targets);
        buttons.gap(3);
        let enter = Hit::Key(KeyCode::Enter);
        let esc = Hit::Key(KeyCode::Esc);
        if let Some((scope, input)) = &self.editor {
            buttons.shortcut("Enter", "Save", enter, false);
            buttons.shortcut("Esc", "Cancel", esc, false);
            let heading = if scope.is_some() {
                "Comment"
            } else {
                "Feedback"
            };
            ui::section(
                f,
                ui::row(footer, 1),
                t,
                &format!("{heading}{sep}{}", label(self.version, *scope)),
                "Shift+Enter newline",
            );
            self.budget.set(width.saturating_sub(1).max(1));
            let (text, y, x) = input.visual_rows(self.budget.get());
            let field = ui::band(footer, 2, 4);
            let first = y.saturating_add(1).saturating_sub(field.height as usize);
            for (i, line) in text
                .iter()
                .skip(first)
                .take(field.height as usize)
                .enumerate()
            {
                f.render_widget(
                    Line::styled(sanitize_terminal(line), t.body()),
                    ui::row(field, i as u16),
                );
            }
            if !field.is_empty() {
                f.set_cursor_position(Position::new(
                    field.x + x.min(field.width as usize - 1) as u16,
                    field.y + (y - first) as u16,
                ));
            }
        } else if let Some(c) = &self.confirmation {
            buttons.shortcut("Enter", "Confirm", enter, false);
            buttons.shortcut("Esc", "Cancel", esc, false);
            let (title, info) = if c.approve {
                (
                    "Approve & start",
                    format!(
                        "Start under {} permissions. Tool approvals still apply.",
                        sanitize_terminal(&c.authority)
                    ),
                )
            } else {
                (
                    "Request revision",
                    "Send feedback and stay in Plan. No implementation.".into(),
                )
            };
            ui::section(
                f,
                ui::row(footer, 1),
                t,
                &format!("{title}{sep}v{}", c.version),
                "",
            );
            f.render_widget(Line::styled(info, t.body().fg(t.warn)), ui::row(footer, 2));
        } else {
            let key = |c| Hit::Key(KeyCode::Char(c));
            if editable {
                buttons.shortcut("c", "Comment", key('c'), false);
                buttons.shortcut("g", "Feedback", key('g'), false);
                buttons.shortcut("r", "Revise", key('r'), false);
                buttons.shortcut("a", "Approve & start", key('a'), false);
            }
            buttons.shortcut("Esc", "Exit", esc, true);
            let mut nav = ui::ActionRow::new(f, ui::row(controls, 1), t, &mut targets);
            nav.gap(2);
            if self.version > 1 {
                nav.shortcut("[", "Previous", key('['), false);
            }
            if self.version < book.latest() {
                nav.shortcut("]", "Next", key(']'), false);
            }
            if max > 0 {
                nav.shortcut("PgUp", "", Hit::Key(KeyCode::PageUp), false);
                nav.shortcut("PgDn", "", Hit::Key(KeyCode::PageDown), false);
            }
            let hint = format!(
                "{} step{sep}Shift+{} range{sep}{}",
                t.glyph("↑↓", "Up/Down"),
                t.glyph("↑↓", "Up/Down"),
                label(self.version, Some((a, b)))
            );
            nav.place(Line::styled(hint, t.body().fg(t.dim)), None, false);
        }
    }
}
