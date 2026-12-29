use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::theme::sanitize_terminal;
use super::super::ui;
use super::{draw_shortcuts, Hit, Theme};
use crate::llm::{Message, Role};

/// A user turn is a safe editing boundary. Never offer intermediate tool
/// messages as branch points, and never send the selected prompt on Enter.
#[derive(Debug, Clone)]
pub struct BranchPoint {
    pub source: String,
    pub live: bool,
    pub project: String,
    pub alternative: Option<String>,
    pub messages: Vec<Message>,
    prompts: Vec<usize>,
    cursor: usize,
    pub error: Option<String>,
}

impl BranchPoint {
    pub fn new(source: String, messages: Vec<Message>) -> Self {
        let prompts: Vec<_> = messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| (m.role == Role::User).then_some(i))
            .collect();
        let cursor = prompts.len();
        Self {
            source,
            live: false,
            project: String::new(),
            alternative: None,
            messages,
            prompts,
            cursor,
            error: None,
        }
    }

    pub fn before(&self) -> Option<(usize, &str)> {
        self.prompts
            .get(self.cursor)
            .map(|&i| (self.cursor, self.messages[i].text()))
    }
    pub fn select(&mut self, index: usize) {
        self.cursor = index.min(self.prompts.len());
        self.error = None;
    }
    pub fn step(&mut self, delta: isize) {
        self.select(self.cursor.saturating_add_signed(delta));
    }

    fn keys(&self, width: u16) -> &'static str {
        if self.alternative.is_some() {
            "Tab project · Enter name branch · Esc cancel"
        } else if self.live || !self.project.is_empty() {
            "Enter name branch · Esc cancel"
        } else if width < 49 {
            "Enter branch · Esc back"
        } else {
            "Up previous · Down next · Enter branch · Esc back"
        }
    }
    pub fn shortcut(&self, hit: Hit, position: Position, theme: Theme) -> Option<KeyEvent> {
        ui::shortcut_event(hit.footer, theme, self.keys(hit.footer.width), position)
    }
}

pub(super) fn draw(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    panel: &BranchPoint,
    keys: bool,
) -> Option<Hit> {
    if screen.width < 16 || screen.height < 9 {
        return None;
    }
    let count = panel.prompts.len() + 1;
    let source = sanitize_terminal(&panel.source).replace('\n', " ");
    let title = format!(
        "Branch from {}",
        ui::fit(
            &source,
            usize::from(screen.width.saturating_sub(20)),
            theme.glyphs.ellipsis
        )
    );
    let page = ui::Collection::draw(
        f,
        screen,
        theme,
        ui::ListSpec {
            title: &title,
            meta: if panel.live {
                "Choose a starting point"
            } else {
                "Choose a question"
            },
            filter: false,
            preview: 6,
            footer: u16::from(keys),
        },
    );
    let w = page.list.width;
    let window = ui::Choices::new(page.list, panel.cursor, count, count);
    let (start, shown) = (window.first, window.shown);
    for idx in start..start + shown {
        let selected = panel.cursor == idx;
        let mark = if selected { theme.glyphs.prompt } else { " " };
        let style = if selected {
            theme.selection()
        } else {
            theme.body()
        };
        let text = if let Some(&i) = panel.prompts.get(idx) {
            let question = sanitize_terminal(panel.messages[i].text()).replace(['\r', '\n'], " ");
            let question = if question.trim().is_empty() {
                "[Attachment]"
            } else {
                question.trim()
            };
            format!("{mark} {:>2}  {question}", idx + 1)
        } else {
            format!("{mark}     Continue after the last message")
        };
        let line = window.row(idx);
        if selected {
            f.buffer_mut().set_style(line, style);
        }
        f.render_widget(Line::styled(theme.clip(&text, w as usize), style), line);
    }
    let sep = theme.separator();
    let summary = if let Some((before, _)) = panel.before() {
        if before == 0 {
            format!("Start fresh{sep}Edit question 1 before sending.")
        } else {
            format!(
                "Keep {} {}{sep}Edit question {} before sending.",
                before,
                if before == 1 { "turn" } else { "turns" },
                before + 1
            )
        }
    } else {
        format!(
            "Copy all {} messages into a new session.",
            panel.messages.len()
        )
    };
    let detail = panel
        .error
        .as_deref()
        .unwrap_or("Shared project files · no file restore or queue copy.");
    let color = if panel.error.is_some() {
        theme.err
    } else {
        theme.dim
    };
    let mut lines = vec![
        Line::styled(summary, theme.heading_style()),
        Line::styled(detail, Style::default().fg(color)),
        Line::styled(
            format!("Target · {}", sanitize_terminal(&panel.project)),
            theme.body(),
        ),
    ];
    if let Some(other) = &panel.alternative {
        lines.push(Line::styled(
            format!("Tab to use {}", sanitize_terminal(other)),
            Style::default().fg(theme.warn),
        ));
    }
    if let Some((_, text)) = panel.before().filter(|_| page.split) {
        lines.push(Line::default());
        lines.push(Line::styled(sanitize_terminal(text), theme.body()));
    }
    f.render_widget(
        Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }),
        page.detail,
    );
    draw_shortcuts(f, page.footer, theme, panel.keys(page.footer.width));
    Some(Hit::choices(window, page.footer, None))
}
