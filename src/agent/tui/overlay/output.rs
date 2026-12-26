//! One immutable document per open reader. Positions and matches are byte
//! offsets in the display text. Reflow only rebuilds the row index, and
//! painting only styles the rows on screen. Clipboard text stays separate.
use std::cell::{Cell, RefCell};
use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::input::accepted_char;
use super::super::markdown;
use super::super::theme::{sanitize_terminal, Theme};
use super::{centred, clear_block, draw_shortcuts, modal_width};
use crate::agent::session::catalog::Query;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent::tui) enum Kind {
    Tool,
    Report,
    Diagnostic,
    Session,
    Task,
    Answer,
    Code,
    Diff,
}

#[derive(Debug, Clone)]
struct Row {
    bytes: Range<usize>,
    line_start: usize,
    number: usize,
}

#[derive(Debug, Clone, Default)]
struct Layout {
    width: usize,
    wrap: bool,
    height: usize,
    rows: Vec<Row>,
}

impl Layout {
    fn top(&self, offset: usize) -> usize {
        self.rows
            .partition_point(|row| row.bytes.start <= offset)
            .saturating_sub(1)
            .min(self.rows.len().saturating_sub(self.height))
    }

    fn reflow(&mut self, text: &str, width: usize, wrap: bool) {
        if self.width == width && self.wrap == wrap {
            return;
        }
        self.width = width;
        self.wrap = wrap;
        self.rows.clear();
        let mut start = 0;
        let limit = if wrap { width } else { usize::MAX };
        for (index, line) in text.lines().enumerate() {
            let mut part = start;
            for row in super::super::source_rows(line, limit) {
                self.rows.push(Row {
                    bytes: part..part + row.len(),
                    line_start: start,
                    number: index + 1,
                });
                part += row.len();
            }
            start += line.len() + 1;
        }
    }
}

/// The pending review owns the verdict keys. Its patch pane only needs the
/// same width-aware source index and page movement as a standalone diff.
#[derive(Debug, Clone, Default)]
pub(super) struct PatchPreview {
    file: Option<usize>,
    clean: Option<String>,
    layout: Layout,
    offset: usize,
}

impl PatchPreview {
    pub(super) fn page(&mut self, direction: isize) {
        let height = self.layout.height;
        let max = self.layout.rows.len().saturating_sub(height);
        let index = self
            .layout
            .top(self.offset)
            .saturating_add_signed(direction * height as isize)
            .min(max);
        if let Some(row) = self.layout.rows.get(index) {
            self.offset = row.bytes.start;
        }
    }

    pub(super) fn draw(
        &mut self,
        f: &mut Frame,
        area: Rect,
        theme: Theme,
        index: usize,
        raw: &str,
    ) {
        if self.file != Some(index) {
            self.file = Some(index);
            self.offset = 0;
            self.layout.width = 0;
            self.clean = raw
                .chars()
                .any(|ch| ch.is_control() && ch != '\n')
                .then(|| sanitize_terminal(raw));
        }
        let text = self.clean.as_deref().unwrap_or(raw);
        self.layout
            .reflow(text, usize::from(area.width).max(1), true);
        self.layout.height = area.height as usize;
        let top = self.layout.top(self.offset);
        let rows: Vec<_> = self
            .layout
            .rows
            .iter()
            .skip(top)
            .take(self.layout.height)
            .map(|row| {
                let style = theme.diff_row_style(&text[row.line_start..]);
                Line::styled(&text[row.bytes.clone()], style)
            })
            .collect();
        f.render_widget(Paragraph::new(rows), area);
    }
}

#[derive(Debug, Clone, Default)]
struct Find {
    query: String,
    editing: Option<String>,
    hits: Vec<Range<usize>>,
    current: usize,
}

pub(in crate::agent::tui) enum Action {
    Handled,
    Pass,
    Close,
    Copy(String),
    Code(Box<OutputView>),
    Feedback(String),
}

#[derive(Debug, Clone)]
pub(in crate::agent::tui) struct OutputView {
    title: String,
    kind: Kind,
    raw: String,
    display: Option<String>,
    offset: usize,
    /// Only unwrapped tool output has a horizontal scroll position.
    column: Option<usize>,
    columns: usize,
    numbers: bool,
    digits: usize,
    layout: RefCell<Layout>,
    find: Find,
    sections: Vec<usize>,
    hunks: Vec<usize>,
    body: Cell<Rect>,
}

impl OutputView {
    pub(in crate::agent::tui) fn report(title: &str, text: String) -> Self {
        Self::document(title.into(), text, Kind::Report)
    }

    pub(in crate::agent::tui) fn diagnostic(title: String, raw: String, display: String) -> Self {
        let mut view = Self::document(title, raw, Kind::Diagnostic);
        view.display = Some(sanitize_terminal(&display));
        view
    }

    pub(in crate::agent::tui) fn new(title: String, raw: String) -> Self {
        Self::document(title, raw, Kind::Tool)
    }

    pub(in crate::agent::tui) fn document(title: String, raw: String, kind: Kind) -> Self {
        let display = raw
            .chars()
            .any(|ch| ch.is_control() && ch != '\n')
            .then(|| sanitize_terminal(&raw));
        let text = display.as_deref().unwrap_or(&raw);
        let mut sections = Vec::new();
        let mut hunks = Vec::new();
        let mut columns = 0;
        let mut count = 0usize;
        if matches!(kind, Kind::Code | Kind::Diff | Kind::Tool) {
            let mut start = 0;
            let git =
                kind == Kind::Diff && text.lines().any(|line| line.starts_with("diff --git "));
            for line in text.lines() {
                count += 1;
                if kind == Kind::Tool {
                    columns = columns.max(line.width());
                } else if kind == Kind::Diff {
                    if line.starts_with("diff --git ")
                        || (!git
                            && line.starts_with("--- ")
                            && text[start + line.len()..].starts_with("\n+++ "))
                    {
                        sections.push(start);
                    } else if line.starts_with("@@") {
                        hunks.push(start);
                    }
                }
                start += line.len() + 1;
            }
        } else if kind == Kind::Answer {
            for (_, code) in markdown::fenced_blocks(text) {
                sections.push(code.as_ptr() as usize - text.as_ptr() as usize);
            }
        }
        Self {
            title: sanitize_terminal(&title),
            kind,
            raw,
            display,
            offset: 0,
            column: None,
            columns,
            numbers: matches!(kind, Kind::Code | Kind::Diff),
            digits: count.to_string().len().max(2),
            layout: RefCell::default(),
            find: Find::default(),
            sections,
            hunks,
            body: Cell::default(),
        }
    }

    pub(in crate::agent::tui) fn raw(&self) -> &str {
        &self.raw
    }

    pub(in crate::agent::tui) fn query(&self) -> &str {
        &self.find.query
    }

    fn text(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.raw)
    }

    pub(in crate::agent::tui) fn scroll_rows(&mut self, delta: isize) {
        let layout = self.layout.borrow();
        let max = layout.rows.len().saturating_sub(layout.height);
        let next = layout
            .top(self.offset)
            .saturating_add_signed(delta)
            .min(max);
        if let Some(row) = layout.rows.get(next) {
            self.offset = row.bytes.start;
        }
    }

    pub(in crate::agent::tui) fn scroll_page(&mut self, direction: isize) {
        let height = self.layout.borrow().height.max(1);
        self.scroll_rows(height as isize * direction);
    }

    fn source_column(&self) -> usize {
        self.text()[..self.offset]
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .width()
    }

    fn horizontal(&self, width: usize) -> usize {
        self.column
            .unwrap_or_default()
            .min(self.columns.saturating_sub(width))
    }

    fn scroll_columns(&mut self, delta: isize) {
        let width = self.layout.borrow().width;
        self.column = Some(
            self.horizontal(width)
                .saturating_add_signed(delta)
                .min(self.columns.saturating_sub(width)),
        );
    }

    pub(in crate::agent::tui) fn editing(&self) -> bool {
        self.find.editing.is_some()
    }

    pub(in crate::agent::tui) fn paste(&mut self, text: &str) {
        if let Some(draft) = &mut self.find.editing {
            draft.push_str(&sanitize_terminal(text).replace('\n', " "));
        }
    }

    fn locate(&mut self, index: usize) {
        self.find.current = index;
        self.offset = self.find.hits[index].start;
        if self.column.is_some() {
            self.column = Some(self.source_column().saturating_sub(4));
        }
    }

    pub(in crate::agent::tui) fn search(&mut self, query: &str) -> Result<(), String> {
        let query = query.trim();
        let regex = if self.kind == Kind::Session {
            query.strip_prefix("--regex ")
        } else {
            None
        };
        let hits = if query.is_empty() {
            Vec::new()
        } else {
            Query::new(regex.unwrap_or(query), regex.is_some())?
                .ranges(self.text())
                .collect()
        };
        self.find = Find {
            query: query.to_owned(),
            hits,
            ..Find::default()
        };
        if !self.find.hits.is_empty() {
            self.locate(0);
        } else if !query.is_empty() {
            return Err("No matches".into());
        }
        Ok(())
    }

    fn step(&mut self, backwards: bool) {
        let len = self.find.hits.len();
        if len == 0 {
            self.find.editing = Some(String::new());
        } else {
            self.locate((self.find.current + if backwards { len - 1 } else { 1 }) % len);
        }
    }

    fn section(&self) -> usize {
        self.sections
            .partition_point(|&start| start <= self.offset)
            .saturating_sub(1)
    }

    pub(in crate::agent::tui) fn code(lang: &str, code: &str, index: usize, total: usize) -> Self {
        let label = if lang.is_empty() { "text" } else { lang };
        Self::document(
            format!("Code · {label} · {}/{total}", index + 1),
            code.to_owned(),
            Kind::Code,
        )
    }

    fn open_code(&self) -> Action {
        let index = self.section();
        let blocks = markdown::fenced_blocks(&self.raw);
        let Some(&(lang, code)) = blocks.get(index) else {
            return Action::Pass;
        };
        let mut view = Self::code(lang, code, index, blocks.len());
        if view.search(&self.find.query).is_ok() && !view.find.hits.is_empty() {
            let relative = self.offset.saturating_sub(self.sections[index]);
            if let Ok(hit) = view
                .find
                .hits
                .binary_search_by_key(&relative, |hit| hit.start)
            {
                view.locate(hit);
            }
        }
        Action::Code(Box::new(view))
    }

    pub(in crate::agent::tui) fn key(&mut self, key: KeyEvent) -> Action {
        use KeyCode as K;
        if let Some(draft) = &mut self.find.editing {
            match key.code {
                K::Esc => self.find.editing = None,
                K::Enter => {
                    let query = self.find.editing.take().unwrap_or_default();
                    if let Err(error) = self.search(&query) {
                        return Action::Feedback(error);
                    }
                }
                K::Backspace => {
                    draft.pop();
                }
                K::Char('u') if key.modifiers == KeyModifiers::CONTROL => draft.clear(),
                code => {
                    if let Some(ch) = accepted_char(&code, key.modifiers) {
                        draft.push(ch);
                    }
                }
            }
            return Action::Handled;
        }
        let task = self.kind == Kind::Task;
        match key.code {
            K::Char('f') if key.modifiers == KeyModifiers::CONTROL => {
                self.find.editing = Some(self.find.query.clone())
            }
            K::F(3) => self.step(key.modifiers.contains(KeyModifiers::SHIFT)),
            K::Esc | K::Char('q') => return Action::Close,
            K::Char('c' | 'C') => return Action::Copy(self.raw().to_owned()),
            K::PageUp => self.scroll_page(-1),
            K::PageDown => self.scroll_page(1),
            K::Char('g') => self.scroll_rows(isize::MIN),
            K::Char('G') => self.scroll_rows(isize::MAX),
            K::Home if !task => self.scroll_rows(isize::MIN),
            K::End if !task => self.scroll_rows(isize::MAX),
            K::Up if !task => self.scroll_rows(-1),
            K::Down if !task => self.scroll_rows(1),
            K::Char('w') if self.kind == Kind::Tool && key.modifiers.is_empty() => {
                self.column = self
                    .column
                    .is_none()
                    .then(|| self.source_column().saturating_sub(4));
            }
            K::Left if self.column.is_some() => self.scroll_columns(-8),
            K::Right if self.column.is_some() => self.scroll_columns(8),
            K::Char('n') if matches!(self.kind, Kind::Code | Kind::Diff) => {
                self.numbers = !self.numbers
            }
            K::Char('b') if self.kind == Kind::Answer && key.modifiers.is_empty() => {
                return self.open_code()
            }
            K::Char(ch @ ('[' | ']' | '{' | '}')) => {
                let starts = if matches!(ch, '[' | ']') {
                    &self.sections
                } else {
                    &self.hunks
                };
                if !starts.is_empty() {
                    let index = if matches!(ch, ']' | '}') {
                        starts.partition_point(|&start| start <= self.offset) % starts.len()
                    } else {
                        (starts.partition_point(|&start| start < self.offset) + starts.len() - 1)
                            % starts.len()
                    };
                    self.offset = starts[index];
                }
            }
            _ => return Action::Pass,
        }
        Action::Handled
    }

    fn style(&self, row: &Row, theme: Theme) -> Style {
        let source = &self.text()[row.line_start..];
        match self.kind {
            Kind::Diff
                if source.starts_with("diff --git ")
                    || source.starts_with("--- ")
                    || source.starts_with("+++ ") =>
            {
                theme.heading_style().add_modifier(Modifier::UNDERLINED)
            }
            Kind::Diff => theme.diff_row_style(source),
            Kind::Diagnostic if row.number == 1 => theme.heading_style().fg(theme.err),
            Kind::Task if row.number == 1 => {
                let color = if source.starts_with("Task complete") {
                    theme.ok
                } else if source.starts_with("Task cancelled")
                    || source.starts_with("Finished with a failed check")
                {
                    theme.warn
                } else {
                    theme.err
                };
                theme.heading_style().fg(color)
            }
            Kind::Task if source.starts_with("Check    Failed") || source.starts_with("Reason") => {
                Style::default().fg(theme.err).add_modifier(Modifier::BOLD)
            }
            Kind::Task if source.starts_with("Running again") => Style::default().fg(theme.warn),
            Kind::Diagnostic if row.number == 2 => Style::default().fg(theme.dim),
            _ => theme.body(),
        }
    }

    fn paint_row<'a>(&'a self, row: &Row, theme: Theme, width: usize, gutter: usize) -> Line<'a> {
        let mut line = Line::default();
        let style = self.style(row, theme);
        if gutter > 0 {
            let label = if self.numbers {
                let number = if row.line_start == row.bytes.start {
                    row.number.to_string()
                } else {
                    String::new()
                };
                format!(
                    " {number:>digits$} {} ",
                    theme.glyphs.vbar,
                    digits = self.digits
                )
            } else {
                " ".into()
            };
            line.push_span(Span::styled(label, Style::default().fg(theme.faint)));
        }
        let mut range = row.bytes.clone();
        if self.column.is_some() && self.columns > width {
            let start = self.horizontal(width);
            let mut column = 0;
            for (byte, ch) in self.text()[row.bytes.clone()].char_indices() {
                let next = column + ch.width().unwrap_or(0);
                if next > start + width {
                    range.end = row.bytes.start + byte;
                    break;
                }
                if column < start {
                    range.start = row.bytes.start + byte + ch.len_utf8();
                    if next > start {
                        line.push_span(Span::raw(" "));
                    }
                }
                column = next;
            }
        }
        let first = self.find.hits.partition_point(|hit| hit.end <= range.start);
        let mut pos = range.start;
        for (index, hit) in self
            .find
            .hits
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, hit)| hit.start < range.end)
        {
            if hit.start > pos {
                line.push_span(Span::styled(&self.text()[pos..hit.start], style));
            }
            let selected = if index == self.find.current {
                theme.selection().add_modifier(Modifier::BOLD)
            } else {
                style.add_modifier(Modifier::UNDERLINED)
            };
            pos = hit.end.min(range.end);
            line.push_span(Span::styled(
                &self.text()[hit.start.max(range.start)..pos],
                selected,
            ));
        }
        if pos < range.end {
            line.push_span(Span::styled(&self.text()[pos..range.end], style));
        }
        if style.bg.is_some() {
            line = line.style(style);
        }
        line
    }

    pub(in crate::agent::tui) fn over_body(&self, position: ratatui::layout::Position) -> bool {
        self.body.get().contains(position)
    }

    pub(in crate::agent::tui) fn shortcuts(&self) -> &'static str {
        match self.kind {
            Kind::Diagnostic => "c copy raw · Ctrl+F find · F3 next · PgUp/PgDn · Esc back",
            Kind::Tool if self.column.is_some() => {
                "w wrap · Left/Right · Ctrl+F find · c copy · F3 next · Esc back"
            }
            Kind::Tool => "w unwrap · Ctrl+F find · c copy · F3 next · PgUp/PgDn · Esc back",
            Kind::Code => "c copy · n numbers · Ctrl+F find · F3 next · PgUp/PgDn · Esc back",
            Kind::Answer if !self.sections.is_empty() => {
                "b code · [/] block · Ctrl+F find · c copy · F3 next · Esc back"
            }
            Kind::Session => "Enter resume · Ctrl+F find · c copy · F3 next · Esc back",
            _ => "c copy · Ctrl+F find · F3 next · PgUp/PgDn · Esc back",
        }
    }

    pub(in crate::agent::tui) fn is_page(&self) -> bool {
        matches!(self.kind, Kind::Answer | Kind::Code | Kind::Tool)
    }

    /// Return space for task actions between the document and its footer.
    pub(in crate::agent::tui) fn draw(
        &self,
        f: &mut Frame,
        screen: Rect,
        theme: Theme,
        actions: u16,
        keys: &str,
        notice: Option<&str>,
    ) -> (Rect, Rect) {
        let page = self.is_page();
        let max_width = if self.kind == Kind::Diff { 160 } else { 103 };
        let inner = if page {
            screen.width
        } else {
            modal_width(screen, max_width).saturating_sub(2)
        };
        let gutter = if self.numbers {
            self.digits + 4
        } else {
            usize::from(self.kind != Kind::Tool)
        };
        let width = (inner as usize).saturating_sub(gutter).max(1);
        let mut layout = self.layout.borrow_mut();
        layout.reflow(self.text(), width, self.column.is_none());
        let total = layout.rows.len();
        let notices = notice
            .filter(|_| !page)
            .map_or_else(Vec::new, |s| super::wrap_identifier(s, width, 3));
        let inset = u16::from(!page);
        let max_height = if page {
            screen.height
        } else {
            screen.height.saturating_sub(2).max(6).min(screen.height)
        };
        let actions = actions.min(max_height.saturating_sub(4));
        let notice_count = (notices.len() as u16).min(max_height.saturating_sub(4 + actions));
        let reserved = 2 + inset + actions + notice_count;
        let rect = if page {
            screen
        } else {
            let height = (total.clamp(2, u16::MAX as usize) as u16)
                .saturating_add(reserved)
                .min(max_height);
            centred(screen, max_width, height)
        };
        let body = Rect::new(
            rect.x + inset,
            rect.y + 1,
            inner,
            rect.height.saturating_sub(reserved),
        );
        self.body.set(body);
        layout.height = body.height as usize;
        let top = layout.top(self.offset);
        let end = (top + layout.height).min(total);
        let badge = if !self.find.hits.is_empty() {
            format!(
                "match {}/{} · {end}/{total}",
                self.find.current + 1,
                self.find.hits.len()
            )
        } else if self.kind == Kind::Diff && self.sections.len() > 1 {
            format!(
                "file {}/{} · {end}/{total}",
                self.section() + 1,
                self.sections.len()
            )
        } else if total > layout.height || self.kind == Kind::Diff {
            format!("{end}/{total}")
        } else {
            String::new()
        };
        if page {
            let header = Rect { height: 1, ..rect };
            let room = usize::from(inner.saturating_sub(3));
            let badge = if badge.width() + 8 <= room {
                badge.as_str()
            } else {
                ""
            };
            let title = super::clip(
                notice.unwrap_or(&self.title),
                room.saturating_sub(badge.width()),
            );
            f.render_widget(
                Paragraph::new(format!(" {title}"))
                    .style(theme.heading_style().bg(theme.header_bg)),
                header,
            );
            if !badge.is_empty() {
                f.render_widget(
                    Line::styled(format!("{badge} "), theme.key_style()).right_aligned(),
                    header,
                );
            }
        } else {
            clear_block(f, rect, theme, &self.title, Some(&badge));
        }
        let list = Rect::new(body.x, body.bottom(), inner, actions);
        let footer = Rect::new(body.x, rect.bottom().saturating_sub(1 + inset), inner, 1);
        if !body.is_empty() {
            let background = if matches!(self.kind, Kind::Answer | Kind::Tool) {
                theme.canvas()
            } else {
                theme.code_bg
            };
            f.render_widget(
                Block::default().style(Style::default().bg(background)),
                body,
            );
            let lines: Vec<_> = layout.rows[top..end]
                .iter()
                .map(|row| self.paint_row(row, theme, width, gutter))
                .collect();
            f.render_widget(Paragraph::new(lines), body);
        }
        for (index, line) in notices.into_iter().take(notice_count as usize).enumerate() {
            f.render_widget(
                Paragraph::new(line).style(Style::default().fg(theme.warn)),
                Rect {
                    y: list.bottom() + index as u16,
                    ..footer
                },
            );
        }
        if let Some(draft) = &self.find.editing {
            let mut remaining = inner.saturating_sub(9) as usize;
            let mut start = draft.len();
            for (i, ch) in draft.char_indices().rev() {
                let Some(left) = remaining.checked_sub(ch.width().unwrap_or(0)) else {
                    break;
                };
                remaining = left;
                start = i;
            }
            let prompt = format!(" Find: {}", &draft[start..]);
            f.set_cursor_position((
                footer.x + (prompt.width() as u16).min(inner.saturating_sub(1)),
                footer.y,
            ));
            f.render_widget(Paragraph::new(prompt).style(theme.key_style()), footer);
        } else {
            draw_shortcuts(f, footer, theme, keys);
        }
        (list, footer)
    }
}
