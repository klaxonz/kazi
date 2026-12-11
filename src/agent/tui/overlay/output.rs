use std::cell::Cell;

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::theme::{sanitize_terminal, Theme};
use super::{centred, clear_block, clip};

#[derive(Debug, Clone)]
pub(in crate::agent::tui) struct OutputView {
    title: String,
    raw: String,
    sanitized: Option<String>,
    rows: usize,
    columns: usize,
    row: usize,
    column: usize,
    viewport: Cell<(usize, usize)>,
}

impl OutputView {
    pub(in crate::agent::tui) fn new(title: String, raw: String) -> Self {
        let sanitized = raw
            .chars()
            .any(|ch| ch.is_control() && ch != '\n')
            .then(|| sanitize_terminal(&raw));
        let text = sanitized.as_deref().unwrap_or(&raw);
        let mut rows = 0;
        let mut columns = 0;
        for line in text.lines() {
            rows += 1;
            columns = columns.max(line.width());
        }
        Self {
            title: sanitize_terminal(&title),
            raw,
            sanitized,
            rows,
            columns,
            row: 0,
            column: 0,
            viewport: Cell::new((1, 1)),
        }
    }

    pub(in crate::agent::tui) fn raw(&self) -> &str {
        &self.raw
    }

    pub(in crate::agent::tui) fn scroll_rows(&mut self, delta: isize) {
        let max = self.rows.saturating_sub(self.viewport.get().1);
        self.row = self.row.min(max).saturating_add_signed(delta).min(max);
    }

    pub(in crate::agent::tui) fn scroll_page(&mut self, direction: isize) {
        self.scroll_rows(self.viewport.get().1.max(1) as isize * direction);
    }

    pub(in crate::agent::tui) fn scroll_columns(&mut self, delta: isize) {
        let max = self.columns.saturating_sub(self.viewport.get().0);
        self.column = self.column.min(max).saturating_add_signed(delta).min(max);
    }
}

pub(super) fn draw(f: &mut Frame, screen: Rect, theme: Theme, view: &OutputView) {
    let height = view.rows.clamp(3, usize::from(u16::MAX) - 3) as u16 + 3;
    let rect = centred(
        screen,
        140,
        height.min(screen.height.saturating_sub(2).max(6)),
    );
    let body = Rect::new(
        rect.x.saturating_add(1),
        rect.y.saturating_add(1),
        rect.width.saturating_sub(2),
        rect.height.saturating_sub(3),
    );
    let width = usize::from(body.width);
    let height = usize::from(body.height);
    view.viewport.set((width, height));
    let row = view.row.min(view.rows.saturating_sub(height));
    let column = view.column.min(view.columns.saturating_sub(width));
    let end = (row + height).min(view.rows);
    let page = format!("{end}/{}", view.rows);
    let badge = (height < view.rows && width >= page.len() + 20).then_some(page.as_str());
    let title_width = width.saturating_sub(badge.map_or(4, |text| text.len() + 6));
    clear_block(f, rect, theme, &clip(&view.title, title_width), badge);
    if body.is_empty() {
        return;
    }
    f.render_widget(
        Block::default().style(Style::default().bg(theme.code_bg)),
        body,
    );
    let lines: Vec<_> = view
        .sanitized
        .as_deref()
        .unwrap_or(&view.raw)
        .lines()
        .skip(row)
        .take(height)
        .map(|line| Line::raw(visible_columns(line, column, width)))
        .collect();
    f.render_widget(
        Paragraph::new(lines).style(Style::default().fg(theme.text)),
        body,
    );
    let keys = match (view.rows > height, view.columns > width) {
        (true, true) => " Esc back · c copy · PgUp/PgDn · Left/Right",
        (true, false) => " Esc back · c copy · PgUp/PgDn",
        (false, true) => " Esc back · c copy · Left/Right",
        (false, false) => " Esc back · c copy",
    };
    f.render_widget(
        Paragraph::new(keys).style(Style::default().fg(theme.dim)),
        Rect {
            y: body.bottom(),
            height: 1,
            ..body
        },
    );
}

fn visible_columns(line: &str, start: usize, width: usize) -> String {
    let end = start + width;
    let mut column = 0;
    let mut visible = String::new();
    for ch in line.chars() {
        let next = column + ch.width().unwrap_or(0);
        if next > end {
            break;
        }
        if next > start {
            if column >= start {
                visible.push(ch);
            } else {
                visible.push(' ');
            }
        }
        column = next;
    }
    visible
}
