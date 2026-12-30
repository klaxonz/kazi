//! Review one resolved skill. Its instructions and the argument editor never
//! enter the slash-command dispatcher. Only a deliberate Send returns text.
use std::cell::RefCell;

use ratatui::{
    crossterm::event::{
        Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
    style::Modifier,
    text::Line,
    Frame,
};

use super::{
    mentions::{self, Mentions},
    theme::sanitize_terminal,
    transcript::wrap_plain,
    ui, Input, Theme,
};
use crate::agent::skills::{commands::Candidate, Scope};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Stay,
    Cancel,
    Send(String),
}

#[derive(Clone)]
enum Hit {
    Key(KeyEvent),
    Fill(usize, String),
    Editor(usize, u16),
}

#[derive(Default)]
struct Layout {
    hits: ui::Targets<Hit>,
    preview: Rect,
    choices: Rect,
    offset: usize,
    limit: usize,
    budget: usize,
    shown: bool,
}

pub(super) struct Panel {
    item: Candidate,
    cwd: String,
    pub(super) input: Input,
    pub(super) files: Mentions,
    selected: usize,
    failure: Option<String>,
    sent: bool,
    layout: RefCell<Layout>,
}

impl Panel {
    pub(super) fn new(item: Candidate, args: &str, cwd: &str) -> Self {
        let mut input = Input::default();
        input.text.push_str(args);
        input.cursor = input.chars_len();
        Self {
            item,
            cwd: cwd.into(),
            input,
            files: Mentions::default(),
            selected: 0,
            failure: None,
            sent: false,
            layout: RefCell::default(),
        }
    }

    pub(super) fn candidate(&self) -> &Candidate {
        &self.item
    }

    pub(super) fn failed(&self) -> bool {
        self.item.error.is_some() || self.failure.is_some()
    }

    pub(super) fn fail(&mut self, message: String) {
        self.sent = false;
        self.failure = Some(message);
        self.layout.get_mut().offset = 0;
    }

    fn choices(&self) -> (bool, Vec<String>) {
        if let Some(files) = self.files.choices(&self.input) {
            return (true, files.to_vec());
        }
        if self.input.cursor != self.input.chars_len() || mentions::token(&self.input).is_some() {
            return (false, Vec::new());
        }
        (false, self.item.suggestions(&self.input.text))
    }

    fn changed(&mut self) {
        self.selected = 0;
        self.layout.get_mut().hits.clear();
    }

    fn fill(&mut self, index: usize, displayed: Option<&str>) {
        let (files, rows) = self.choices();
        let Some(text) = rows.get(index) else { return };
        // A delayed directory result must not change the meaning of a click.
        if displayed.is_some_and(|old| old != text) {
            return;
        }
        if files {
            self.input.insert_mention(text);
        } else {
            self.input.set_text(text.clone());
        }
        self.changed();
    }

    fn scroll(&mut self, delta: isize) {
        let layout = self.layout.get_mut();
        layout.offset = layout.offset.saturating_add_signed(delta).min(layout.limit);
    }

    pub(super) fn event(&mut self, event: &Event) -> Action {
        let key = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => *key,
            Event::Paste(text) => {
                self.input.insert_str(text);
                self.changed();
                return Action::Stay;
            }
            Event::Mouse(m) => {
                let pos = Position::new(m.column, m.row);
                let layout = self.layout.get_mut();
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => match layout.hits.at(pos) {
                        Some(Hit::Key(key)) => key,
                        Some(Hit::Fill(index, text)) => {
                            self.fill(index, Some(&text));
                            return Action::Stay;
                        }
                        Some(Hit::Editor(row, left)) => {
                            let col = usize::from(m.column.saturating_sub(left));
                            if let Some(i) = self.input.caret_at_visual(row, col, layout.budget) {
                                self.input.set_cursor(i);
                                self.selected = 0;
                            }
                            return Action::Stay;
                        }
                        None => return Action::Stay,
                    },
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let up = m.kind == MouseEventKind::ScrollUp;
                        if layout.choices.contains(pos) {
                            KeyEvent::from(if up { K::Up } else { K::Down })
                        } else {
                            self.scroll(if up { -3 } else { 3 });
                            return Action::Stay;
                        }
                    }
                    _ => return Action::Stay,
                }
            }
            _ => return Action::Stay,
        };
        let press = key.kind == KeyEventKind::Press;
        let plain = key.modifiers.is_empty();
        match key.code {
            K::Esc if plain && press => return Action::Cancel,
            K::Enter if plain => {
                if press && self.layout.get_mut().shown && self.item.error.is_none() && !self.sent {
                    self.failure = None;
                    self.sent = true;
                    return Action::Send(self.input.text.clone());
                }
            }
            K::PageUp | K::PageDown if plain => {
                let step = self
                    .layout
                    .get_mut()
                    .preview
                    .height
                    .saturating_sub(1)
                    .max(1) as isize;
                self.scroll(if key.code == K::PageUp { -step } else { step });
            }
            K::Tab if plain => {
                if press {
                    self.fill(self.selected, None);
                }
            }
            _ if (plain && matches!(key.code, K::Up | K::Down))
                || super::shortcuts::backtab(key) =>
            {
                let count = self.choices().1.len();
                if count > 0 {
                    let delta = if key.code == K::Down { 1 } else { count - 1 };
                    self.selected = (self.selected + delta) % count;
                } else {
                    self.input
                        .edit_key(key, self.layout.get_mut().budget.max(1), false);
                }
            }
            _ => {
                let old = self.input.text.clone();
                self.input
                    .edit_key(key, self.layout.get_mut().budget.max(1), false);
                if self.input.text != old {
                    self.changed();
                } else {
                    self.selected = 0;
                }
            }
        }
        Action::Stay
    }

    fn preview(&self, f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout) {
        let width = usize::from(area.width);
        let mut lines = Vec::new();
        let mut paragraph =
            |text: &str, style| lines.extend(wrap_plain(text, style, width, vec![], vec![]));
        paragraph(
            &self.item.command,
            t.key_style().add_modifier(Modifier::BOLD),
        );
        if !self.item.description.is_empty() {
            paragraph(&self.item.description, t.body());
        }
        // Avoid repeating an absolute project prefix above the instructions.
        // Keep the full location scrollable if either path had to be elided.
        let path = self.item.path.to_string_lossy();
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        let cwd = self.cwd.strip_prefix(r"\\?\").unwrap_or(&self.cwd);
        let source = std::path::Path::new(path)
            .strip_prefix(cwd)
            .ok()
            .and_then(std::path::Path::to_str)
            .unwrap_or(path);
        let short = ui::clip_middle(source, width.saturating_sub(8), t.glyphs.ellipsis);
        let project = ui::clip_middle(cwd, width.saturating_sub(9), t.glyphs.ellipsis);
        paragraph(&format!("Source  {short}"), t.body().fg(t.dim));
        paragraph(&format!("Project  {project}"), t.body().fg(t.dim));
        if !self.item.body.is_empty() {
            paragraph("", t.body());
            paragraph(&self.item.body, t.body());
        }
        if short != source || project != cwd {
            paragraph("", t.body());
            paragraph("Full source", t.heading_style());
            paragraph(path, t.body().fg(t.dim));
            if project != cwd {
                paragraph("Working directory", t.heading_style());
                paragraph(cwd, t.body().fg(t.dim));
            }
        }
        layout.preview = area;
        layout.limit = lines.len().saturating_sub(usize::from(area.height));
        layout.offset = layout.offset.min(layout.limit);
        for (i, line) in lines
            .into_iter()
            .skip(layout.offset)
            .take(area.height as usize)
            .enumerate()
        {
            f.render_widget(line, ui::row(area, i as u16));
        }
    }

    fn footer(&self, f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout, complete: bool) {
        let mut row = ui::ActionRow::new(f, ui::row(area, 0), t, &mut layout.hits);
        if area.width < 60 {
            row.gap(2);
        }
        row.shortcut("Esc", "Cancel", Hit::Key(K::Esc.into()), true);
        if self.item.error.is_none() {
            row.shortcut("Enter", "Send", Hit::Key(K::Enter.into()), false);
        }
        if complete {
            row.shortcut("Tab", "Fill", Hit::Key(K::Tab.into()), false);
        }
        if area.height > 1 {
            row = ui::ActionRow::new(f, ui::row(area, 1), t, &mut layout.hits);
            row.gap(2);
        }
        if layout.limit > 0 {
            row.shortcut("PgUp", "", Hit::Key(K::PageUp.into()), false);
            row.shortcut("PgDn", "", Hit::Key(K::PageDown.into()), false);
        }
        row.shortcut(
            "Ctrl+J",
            "New line",
            Hit::Key(KeyEvent::new(K::Char('j'), M::CONTROL)),
            false,
        );
    }

    pub(super) fn draw(&self, f: &mut Frame, t: Theme) {
        let mut layout = self.layout.borrow_mut();
        layout.hits.clear();
        layout.shown = false;
        layout.choices = Rect::default();
        let area = f.area();
        ui::surface(f, area, t, ui::Role::Base);
        let area = ui::inset(ui::measure(area, 132), if area.width >= 60 { 2 } else { 1 });
        if area.width < 28 || area.height < 11 {
            ui::section(f, ui::row(area, 0), t, "Resize", "Esc Cancel");
            return;
        }
        let scope = match self.item.scope {
            Scope::Project => "Project",
            Scope::Global => "Global",
        };
        let status = if self.failed() {
            "Unavailable"
        } else {
            "Loaded"
        };
        let meta = format!("{scope} · {status}");
        ui::section(f, ui::row(area, 0), t, "Skill preview", &meta);
        let width = usize::from(area.width);
        let footer = ui::bottom(area, if width >= 72 { 1 } else { 2 });
        let mut bottom = footer.y - area.y;
        let error = self.failure.as_ref().or(self.item.error.as_ref());
        if let Some(message) = error {
            let rows = wrap_plain(message, t.body().fg(t.err), width, vec![], vec![]);
            let height = (rows.len().min(3) as u16).min(bottom.saturating_sub(7));
            bottom -= height;
            for (i, row) in rows.into_iter().take(height as usize).enumerate() {
                f.render_widget(row, ui::row(area, bottom + i as u16));
            }
        }
        let budget = width.saturating_sub(4).max(1);
        layout.budget = budget;
        let (rows, caret, col) = self.input.visual_rows(budget);
        let editor_height = (rows.len().clamp(1, 6) as u16)
            .min(bottom.saturating_sub(6))
            .max(1);
        bottom -= editor_height;
        let editor = ui::band(area, bottom, editor_height);
        bottom -= 1;
        let hint = if self.item.hint.is_empty() {
            "Free text"
        } else {
            &self.item.hint
        };
        ui::section(
            f,
            ui::row(area, bottom),
            t,
            "Arguments",
            &sanitize_terminal(hint),
        );
        let (files, suggestions) = self.choices();
        let count = suggestions.len();
        let shown = (count.min(5) as u16).min(bottom.saturating_sub(6));
        if shown > 0 {
            bottom -= 1 + shown;
            let selected = self.selected.min(count - 1);
            let (first, _) = ui::window(selected, count, usize::from(shown));
            let title = if files { "Files" } else { "Suggestions" };
            let meta = format!("{} / {}", selected + 1, count);
            ui::section(f, ui::row(area, bottom), t, title, &meta);
            layout.choices = ui::band(area, bottom + 1, shown);
            let room = width.saturating_sub(4);
            for (i, choice) in suggestions
                .iter()
                .enumerate()
                .skip(first)
                .take(shown as usize)
            {
                let label = if files {
                    mentions::label(choice, &suggestions, room, t.glyphs.ellipsis)
                } else {
                    sanitize_terminal(choice)
                };
                let row = ui::row(layout.choices, (i - first) as u16);
                f.render_widget(ui::list_row(&label, "", room, i == selected, width, t), row);
                layout.hits.add(row, Hit::Fill(i, choice.clone()));
            }
        }
        let gap = u16::from(bottom >= 7);
        if gap > 0 {
            ui::rule(f, ui::row(area, bottom - 1), t);
        }
        self.preview(f, t, ui::band(area, 1, bottom - 1 - gap), &mut layout);
        ui::surface(f, editor, t, ui::Role::Field);
        ui::rail(f, editor, t, t.accent);
        let inner = ui::inset(editor, 1);
        let first = (caret + 1).saturating_sub(editor.height as usize);
        for (i, line) in rows
            .iter()
            .skip(first)
            .take(editor.height as usize)
            .enumerate()
        {
            let row = ui::row(inner, i as u16);
            f.render_widget(Line::styled(line.as_str(), t.body()), row);
            layout.hits.add(row, Hit::Editor(first + i, inner.x));
        }
        f.set_cursor_position(Position::new(
            inner.x + col.min(budget) as u16,
            inner.y + (caret - first) as u16,
        ));
        self.footer(f, t, footer, &mut layout, shown > 0);
        layout.shown = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{skills::commands::fixture, tui::tests::frame_rows};
    use ratatui::{backend::TestBackend, crossterm::event::MouseEvent, Terminal};
    use unicode_width::UnicodeWidthStr;

    fn sample(args: &str) -> Panel {
        let item=fixture("release","---\ndescription: Release check\nargument-hint: \"[check|publish] <path>\"\n---\nRead the checklist.",Scope::Project);
        Panel::new(item, args, "C:/project")
    }

    fn draw(panel: &Panel, width: u16, height: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| panel.draw(f, Theme::default())).unwrap();
        frame_rows(&term)
    }

    fn key(panel: &mut Panel, code: K) -> Action {
        panel.event(&Event::Key(code.into()))
    }

    fn click(panel: &mut Panel, rows: &[String], label: &str) -> Action {
        let (y, row) = rows
            .iter()
            .enumerate()
            .rev()
            .find(|(_, r)| r.contains(label))
            .unwrap_or_else(|| panic!("{label}: {rows:?}"));
        let x = row[..row.find(label).unwrap()].width();
        panel.event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            row: y as u16,
            column: x as u16,
            modifiers: M::NONE,
        }))
    }

    #[test]
    fn preview_and_completion_never_send_until_a_distinct_confirmation() {
        let mut panel = sample("ch");
        assert_eq!(key(&mut panel, K::Enter), Action::Stay);
        let page = draw(&panel, 80, 24).join("\n");
        for label in [
            "Skill preview",
            "Project",
            "Loaded",
            "/skill:release",
            "SKILL.md",
            "Read the checklist.",
            "Arguments",
            "Suggestions",
            "Tab Fill",
        ] {
            assert!(page.contains(label), "{label}: {page}");
        }
        assert_eq!(key(&mut panel, K::Tab), Action::Stay);
        assert_eq!(panel.input.text, "check");
        let args = " 中文\n/skill:other\n@sync.txt:2-3";
        assert_eq!(panel.event(&Event::Paste(args.into())), Action::Stay);
        let mut repeat = KeyEvent::from(K::Enter);
        repeat.kind = KeyEventKind::Repeat;
        assert_eq!(panel.event(&Event::Key(repeat)), Action::Stay);
        draw(&panel, 120, 34);
        assert_eq!(
            key(&mut panel, K::Enter),
            Action::Send(format!("check{args}"))
        );
        assert_eq!(key(&mut panel, K::Enter), Action::Stay);
    }

    #[test]
    fn clicking_a_file_replaces_only_the_query_and_keeps_the_caret_and_suffix() {
        let mut panel = sample("检查 @se now");
        panel.input.cursor -= 4;
        assert_eq!(mentions::token(&panel.input), Some("@se"));
        panel
            .files
            .sample(&panel.input, &["文件 夹/settings.rs", "settings.toml"]);
        let rows = draw(&panel, 120, 34);
        assert_eq!(
            click(&mut panel, &rows, "文件 夹/settings.rs"),
            Action::Stay
        );
        assert_eq!(panel.input.text, r#"检查 @"文件 夹/settings.rs" now"#);
        assert_eq!(
            &panel.input.text[panel.input.byte_of(panel.input.cursor)..],
            "now"
        );
        let rows = draw(&panel, 80, 24);
        let expected = panel.input.text.clone();
        assert_eq!(
            click(&mut panel, &rows, "Enter Send"),
            Action::Send(expected)
        );
    }

    #[test]
    fn failures_keep_arguments_and_do_not_offer_send_for_an_unreadable_skill() {
        let mut panel = sample("中文");
        draw(&panel, 80, 24);
        assert_eq!(key(&mut panel, K::Enter), Action::Send("中文".into()));
        panel.fail("Skill changed".into());
        key(&mut panel, K::Char('！'));
        let rows = draw(&panel, 40, 16);
        assert!(panel.failed());
        assert!(rows.join("\n").contains("Skill changed"));
        assert_eq!(panel.input.text, "中文！");
        assert_eq!(click(&mut panel, &rows, "Cancel"), Action::Cancel);

        let mut item = panel.candidate().clone();
        item.scope = Scope::Global;
        item.error = Some("Unreadable SKILL.md".into());
        let mut panel = Panel::new(item, "keep this", "project");
        let frame = draw(&panel, 80, 24).join("\n");
        assert!(
            frame.contains("Global")
                && frame.contains("Unavailable")
                && frame.contains("Unreadable SKILL.md")
        );
        assert!(!frame.contains("Enter Send"));
        assert_eq!(key(&mut panel, K::Enter), Action::Stay);
        assert_eq!(panel.input.text, "keep this");
    }

    #[test]
    fn long_instructions_and_argument_choices_scroll_independently() {
        let mut panel = sample("");
        panel.item.body = format!("{}END OF INSTRUCTIONS", "line\n".repeat(80));
        let rows = draw(&panel, 40, 16);
        assert_eq!(click(&mut panel, &rows, "PgDn"), Action::Stay);
        assert!(panel.layout.borrow().offset > 0);
        for _ in 0..24 {
            key(&mut panel, K::PageDown);
        }
        let rows = draw(&panel, 120, 34);
        assert!(rows.join("\n").contains("END OF INSTRUCTIONS"));
        assert_eq!(click(&mut panel, &rows, "  publish"), Action::Stay);
        assert_eq!(panel.input.text, "publish");
        assert_eq!(key(&mut panel, K::Esc), Action::Cancel);
    }
}
