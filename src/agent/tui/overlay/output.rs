use std::cell::Cell;

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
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
    rows: Cell<usize>,
    wrap: bool,
    report: bool,
    columns: usize,
    row: usize,
    column: usize,
    viewport: Cell<(usize, usize)>,
}

impl OutputView {
    pub(in crate::agent::tui) fn report(title: &str, text: String) -> Self {
        let mut view = Self::new(title.into(), text);
        view.wrap = true;
        view.columns = 0;
        view.report = true;
        view
    }
    pub(in crate::agent::tui) fn diagnostic(title: String, raw: String, display: String) -> Self {
        Self::build(title, raw, Some(sanitize_terminal(&display)), true)
    }

    pub(in crate::agent::tui) fn new(title: String, raw: String) -> Self {
        let sanitized = raw
            .chars()
            .any(|ch| ch.is_control() && ch != '\n')
            .then(|| sanitize_terminal(&raw));
        Self::build(title, raw, sanitized, false)
    }

    fn build(title: String, raw: String, sanitized: Option<String>, wrap: bool) -> Self {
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
            rows: Cell::new(rows),
            wrap,
            report: false,
            columns: if wrap { 0 } else { columns },
            row: 0,
            column: 0,
            viewport: Cell::new((1, 1)),
        }
    }

    pub(in crate::agent::tui) fn raw(&self) -> &str {
        &self.raw
    }

    pub(in crate::agent::tui) fn scroll_rows(&mut self, delta: isize) {
        let max = self.rows.get().saturating_sub(self.viewport.get().1);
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
    let text = view.sanitized.as_deref().unwrap_or(&view.raw);
    let max_width = if view.wrap { 92 } else { 140 };
    let wrapped = view.wrap.then(|| {
        let width = usize::from(super::modal_width(screen, max_width).saturating_sub(2));
        let mut lines = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let style = match index {
                _ if view.report => theme.body(),
                0 => theme.heading_style(),
                1 => Style::default().fg(theme.dim),
                _ => theme.body(),
            };
            lines.extend(super::super::transcript::wrap_plain(
                line,
                style,
                width.saturating_sub(4),
                vec![Span::raw(" ")],
                vec![Span::raw("    ")],
            ));
        }
        lines
    });
    if let Some(lines) = &wrapped {
        view.rows.set(lines.len());
    }
    let rows = view.rows.get();
    let height = rows.clamp(3, usize::from(u16::MAX) - 3) as u16 + 3;
    let rect = centred(
        screen,
        max_width,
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
    let row = view.row.min(rows.saturating_sub(height));
    let column = view.column.min(view.columns.saturating_sub(width));
    let end = (row + height).min(rows);
    let page = format!("{end}/{rows}");
    let badge = (height < rows && width >= page.len() + 20).then_some(page.as_str());
    let title_width = width.saturating_sub(badge.map_or(4, |text| text.len() + 6));
    clear_block(f, rect, theme, &clip(&view.title, title_width), badge);
    if body.is_empty() {
        return;
    }
    f.render_widget(
        Block::default().style(Style::default().bg(theme.code_bg)),
        body,
    );
    let lines: Vec<_> = if let Some(lines) = wrapped {
        lines.into_iter().skip(row).take(height).collect()
    } else {
        text.lines()
            .skip(row)
            .take(height)
            .map(|line| Line::raw(visible_columns(line, column, width)))
            .collect()
    };
    f.render_widget(
        Paragraph::new(lines).style(Style::default().fg(theme.text)),
        body,
    );
    let keys = match (rows > height, view.columns > width) {
        (true, _) if view.wrap && !view.report => " Esc back · c copy raw · PgUp/PgDn",
        (false, _) if view.wrap && !view.report => " Esc back · c copy raw",
        (true, true) => " Esc back · c copy · PgUp/PgDn · Left/Right",
        (true, false) => " Esc back · c copy · PgUp/PgDn",
        (false, true) => " Esc back · c copy · Left/Right",
        (false, false) => " Esc back · c copy",
    };
    super::draw_shortcuts(
        f,
        Rect {
            y: body.bottom(),
            height: 1,
            ..body
        },
        theme,
        keys,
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
