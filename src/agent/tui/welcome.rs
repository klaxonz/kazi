use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::composer::{directory_label, ComposerAction as Action};
use super::Screen;

const STARTERS: [&str; 3] = [
    "Explain the layout of this project",
    "Review my changes for potential bugs",
    "Show me how to run the tests",
];

impl Screen {
    fn starter_index(&self) -> Option<usize> {
        STARTERS.iter().position(|text| *text == self.input.text)
    }

    pub(super) fn can_choose_prompt(&self) -> bool {
        let area = self.body_area.get();
        area.width >= 45
            && area.height >= 10
            && !self.busy
            && !self.browse.get()
            && !self.has_approval()
            && self.overlay.is_none()
            && self.transcript.is_empty()
            && (self.input.text.is_empty()
                || (self.starter_index().is_some() && self.input.cursor == self.input.chars_len()))
    }

    pub(super) fn next_prompt(&mut self) {
        let index = self
            .starter_index()
            .map_or(0, |index| (index + 1) % STARTERS.len());
        self.input.set_text(STARTERS[index].into());
    }

    pub(super) fn draw_welcome(&self, frame: &mut Frame, area: Rect) {
        if area.height < 2 || area.width < 22 || self.overlay.is_some() || self.has_approval() {
            return;
        }
        let theme = self.theme;
        let ascii = theme.glyphs.prompt == ">";
        let width = area.width.saturating_sub(4).min(52);
        let with_mark = area.height >= 12 && width >= 38 && !ascii;
        let identity_rows = if with_mark { 4 } else { 2 };
        let shortcuts = area.height >= 6 && width >= 41 && !self.browse.get();
        let prompts = self.can_choose_prompt();
        let height = identity_rows + 6 * u16::from(prompts) + 2 * u16::from(shortcuts);
        let left = area.x + (area.width - width) / 2;
        let top = area.y + (area.height - height) / 2;
        let row = |offset| Rect::new(left, top + offset, width, 1);
        let dim = Style::default().fg(theme.dim);
        let accent = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        let mut hits = self.composer_hits.borrow_mut();

        let inset = if with_mark { 10 } else { 0 };
        if with_mark {
            for (index, mark) in ["██  ▄█▀", "██▄█▀", "██▀█▄", "██  ▀█▄"].iter().enumerate()
            {
                let color = if index < 2 {
                    theme.accent
                } else {
                    theme.accent_alt
                };
                frame.render_widget(
                    Line::styled(*mark, Style::default().fg(color)),
                    row(index as u16),
                );
            }
        }
        let label = |offset| Rect::new(left + inset, top + offset, width - inset, 1);
        frame.render_widget(
            Line::from(vec![
                Span::styled("kazi", accent),
                Span::styled(concat!("  v", env!("CARGO_PKG_VERSION")), dim),
            ]),
            label(0),
        );
        let directory = label(identity_rows - 1);
        frame.render_widget(
            Line::styled(
                directory_label(&self.cwd, directory.width.into(), ascii),
                theme.body(),
            ),
            directory,
        );
        hits.add(directory, Action::Directory);
        if with_mark {
            let count = self
                .customs
                .iter()
                .filter(|command| !crate::agent::console::is_builtin_command(&command.name))
                .count();
            if count > 0 && !self.browse.get() {
                let noun = if count == 1 { "command" } else { "commands" };
                frame.render_widget(
                    Line::styled(format!("{count} project {noun}"), theme.key_style()),
                    label(1),
                );
                hits.add(label(1), Action::ctrl('k'));
            }
            frame.render_widget(Line::styled(self.session_name.as_str(), dim), label(2));
        }

        if prompts {
            let selected = self.starter_index();
            let hint = if selected.is_some() {
                " next"
            } else {
                " to fill"
            };
            let heading = "Try a prompt";
            let divider = theme
                .glyphs
                .hbar
                .repeat(usize::from(width) - heading.len() - hint.len() - 7);
            let bar = row(identity_rows + 1);
            frame.render_widget(
                Line::from(vec![
                    Span::styled(heading, theme.heading_style()),
                    Span::styled(format!("  {divider}  "), Style::default().fg(theme.border)),
                    Span::styled("Tab", theme.key_style()),
                    Span::styled(hint, dim),
                ]),
                bar,
            );
            let hint_width = 3 + hint.len() as u16;
            hits.add(
                Rect::new(bar.right() - hint_width, bar.y, hint_width, 1),
                Action::key(KeyCode::Tab),
            );
            for (index, prompt) in STARTERS.iter().enumerate() {
                let active = selected == Some(index);
                let area = row(identity_rows + 2 + index as u16);
                let marker = if active {
                    theme.glyphs.prompt
                } else {
                    theme.glyphs.open
                };
                let line = Line::from(vec![
                    Span::styled(format!(" {marker}  "), accent),
                    Span::raw(*prompt),
                ]);
                let style = if active {
                    theme.selection()
                } else {
                    theme.body().bg(theme.panel_bg)
                };
                frame.render_widget(Paragraph::new(line).style(style), area);
                hits.add(area, Action::Starter(prompt));
            }
        }
        if shortcuts {
            let mut bar = row(height - 1);
            let actions = [
                ("Ctrl+R", "Sessions", Action::ctrl('r')),
                ("F2", "Settings", Action::key(KeyCode::F(2))),
                ("F1", "Help", Action::key(KeyCode::F(1))),
            ];
            let used = actions
                .iter()
                .map(|(key, name, _)| key.len() + 1 + name.len())
                .sum::<usize>();
            let gap = (width - used as u16) / 2;
            for (key, name, action) in actions {
                let line = Line::from(vec![
                    Span::styled(key, theme.key_style()),
                    Span::styled(format!(" {name}"), dim),
                ]);
                bar.width = line.width() as u16;
                frame.render_widget(line, bar);
                hits.add(bar, action);
                bar.x = bar.right() + gap;
            }
        }
    }
}
