//! One immutable document per open reader. Positions and matches are byte
//! offsets in the display text. Reflow only rebuilds the row index, and
//! painting only styles the rows on screen. Clipboard text stays separate.
use std::cell::{Cell, RefCell};
use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::highlight::{Highlighter, Lang};
use super::super::input::accepted_char;
use super::super::markdown;
use super::super::theme::{sanitize_terminal, Theme};
use super::super::ui::{
    self,
    comparison::{self, Projection, Side},
};
use super::draw_shortcuts;
use crate::agent::session::catalog::Query;
mod answer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent::tui) enum Kind {
    Tool,
    Report,
    Context,
    Diagnostic,
    Session,
    Task,
    Answer,
    Table,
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
    columns: Option<Projection>,
    rich: Option<answer::Rendered>,
}

impl Layout {
    fn len(&self) -> usize {
        self.columns
            .as_ref()
            .map_or(self.rows.len(), Projection::len)
    }

    fn at(&self, index: usize) -> Option<&Row> {
        let index = match &self.columns {
            Some(columns) => columns.anchor(index)?,
            None => index,
        };
        self.rows.get(index)
    }

    fn top(&self, offset: usize) -> usize {
        self.top_with_context(offset, 0)
    }

    fn top_with_context(&self, offset: usize, preceding: usize) -> usize {
        // A rule or an empty rendered line may share its source byte with
        // another visual row. Keep the exact row while the layout is stable.
        if let Some(index) = self.rich.as_ref().and_then(|r| r.scroll_row) {
            if self
                .rows
                .get(index)
                .is_some_and(|r| r.bytes.start == offset)
            {
                return index.min(self.len().saturating_sub(self.height));
            }
        }
        let source = self
            .rows
            .partition_point(|row| row.bytes.start <= offset)
            .saturating_sub(1);
        let visual = self.columns.as_ref().map_or(source, |c| c.position(source));
        visual
            .saturating_sub(preceding.min(self.height.saturating_sub(1)))
            .min(self.len().saturating_sub(self.height))
    }

    fn paint(&self, area: Rect, top: usize, mut draw: impl FnMut(Rect, &Row, Side)) {
        if let Some(columns) = &self.columns {
            columns.paint(area, top, |rect, index, side| {
                draw(rect, &self.rows[index], side)
            });
        } else {
            for (i, row) in self
                .rows
                .iter()
                .skip(top)
                .take(area.height.into())
                .enumerate()
            {
                draw(ui::row(area, i as u16), row, Side::Full);
            }
        }
    }

    fn reflow(
        &mut self,
        text: &str,
        width: usize,
        wrap: bool,
        kind: Kind,
        headers: &[FileHeader],
        comparison: Option<&[usize]>,
    ) {
        self.rich = None;
        if self.width == width
            && self.wrap == wrap
            && self.columns.is_some() == comparison.is_some()
        {
            return;
        }
        self.width = width;
        self.wrap = wrap;
        self.rows.clear();
        let mut start = 0;
        let limit = if wrap { width } else { usize::MAX };
        let words = matches!(
            kind,
            Kind::Report | Kind::Context | Kind::Task | Kind::Answer
        );
        let mut folded = headers.iter().filter(|h| !h.expanded).peekable();
        for (index, line) in text.lines().enumerate() {
            // A folded pair occupies one row but keeps both original byte ranges.
            if let Some(header) = folded.peek().filter(|h| h.bytes.contains(&start)) {
                if header.bytes.start == start {
                    self.rows.push(Row {
                        bytes: header.bytes.clone(),
                        line_start: start,
                        number: index + 1,
                    });
                } else {
                    folded.next();
                }
                start += line.len() + 1;
                continue;
            }
            if wrap && kind == Kind::Code && !line.is_empty() {
                let indent = code_indent(line, width);
                let mut from = 0;
                while from < line.len() {
                    let space = if from == 0 {
                        width
                    } else {
                        width.saturating_sub(indent)
                    };
                    let rest = &line[from..];
                    let len = markdown::code_break(rest, space.max(1))
                        .max(rest.chars().next().unwrap().len_utf8());
                    self.rows.push(Row {
                        bytes: start + from..start + from + len,
                        line_start: start,
                        number: index + 1,
                    });
                    from += len;
                }
                start += line.len() + 1;
                continue;
            }
            let mut part = start;
            for row in super::super::split_rows(line, limit, words) {
                self.rows.push(Row {
                    bytes: part..part + row.len(),
                    line_start: start,
                    number: index + 1,
                });
                part += row.len();
            }
            start += line.len() + 1;
        }
        self.columns = comparison.map(|numbers| {
            Projection::new(self.rows.len(), |index| {
                let row = &self.rows[index];
                let side = if numbers.get(row.number - 1).copied().unwrap_or_default() == 0 {
                    Side::Full
                } else {
                    match text.as_bytes().get(row.line_start) {
                        Some(b'-') => Side::Old,
                        Some(b'+') => Side::New,
                        Some(b' ') => Side::Both,
                        _ => Side::Full,
                    }
                };
                (row.number, side)
            })
        });
    }
}

fn code_indent(line: &str, width: usize) -> usize {
    line.bytes()
        .take(width / 3)
        .take_while(|b| *b == b' ')
        .count()
}

#[derive(Debug, Clone)]
struct FileHeader {
    bytes: Range<usize>,
    old: String,
    new: String,
    distinct: usize,
    expanded: bool,
}

fn display_path(path: &str) -> String {
    if let Some(server) = path.strip_prefix(r"\\?\UNC\") {
        return format!("//{}", server.replace('\\', "/"));
    }
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if cfg!(windows) || path.starts_with(r"\\") || path.as_bytes().get(1) == Some(&b':') {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

impl FileHeader {
    fn new(bytes: Range<usize>, old: &str, new: &str) -> Self {
        let git = (old.starts_with("a/") || old == "/dev/null")
            && (new.starts_with("b/") || new == "/dev/null");
        Self {
            bytes,
            old: display_path(if git {
                old.strip_prefix("a/").unwrap_or(old)
            } else {
                old
            }),
            new: display_path(if git {
                new.strip_prefix("b/").unwrap_or(new)
            } else {
                new
            }),
            distinct: 0,
            expanded: false,
        }
    }

    fn path(&self) -> &str {
        if self.new == "/dev/null" {
            &self.old
        } else {
            &self.new
        }
    }

    fn basename(&self) -> &str {
        self.path().rsplit('/').next().unwrap_or_default()
    }

    fn name(&self, width: usize, dots: &str) -> String {
        let path = self.path();
        if path.width() > width && self.distinct > 0 {
            let tail = &path[self.distinct..];
            let room = width.saturating_sub(dots.width() + 1);
            return format!("{dots}/{}", super::list::clip_middle(tail, room, dots));
        }
        super::list::clip_middle(path, width, dots)
    }

    fn label(&self, width: usize, dots: &str) -> String {
        let prefix = if self.old == "/dev/null" {
            "Added  "
        } else if self.new == "/dev/null" {
            "Deleted  "
        } else if self.old != self.new {
            let room = width.saturating_sub(4);
            let left = (room / 2).max(room.saturating_sub(self.new.width()));
            let old = super::list::clip_middle(&self.old, left, dots);
            let new = self.name(room.saturating_sub(old.width()), dots);
            return format!("{old} -> {new}");
        } else {
            ""
        };
        format!(
            "{prefix}{}",
            self.name(width.saturating_sub(prefix.width()), dots)
        )
    }
}

/// Indexed once per patch. Zero means a header or metadata with no source line.
/// Byte offsets stay in the undecorated text for searching and reflow.
#[derive(Debug, Default)]
struct DiffIndex {
    numbers: Vec<usize>,
    before: Vec<usize>,
    files: Vec<usize>,
    headers: Vec<FileHeader>,
    hunks: Vec<usize>,
    digits: usize,
}

use super::super::ui::patch::hunk_range;

fn diff_index(text: &str) -> DiffIndex {
    let mut index = DiffIndex::default();
    let git = text.lines().any(|line| line.starts_with("diff --git "));
    let (mut old, mut new) = (0usize..0, 0usize..0);
    for line in text.lines() {
        let offset = line.as_ptr() as usize - text.as_ptr() as usize;
        // A deletion and addition can themselves look like ---/+++ headers.
        // Trust a live hunk unless a truncated excerpt starts another file.
        let pair = line.starts_with("--- ")
            && text[offset + line.len()..].starts_with("\n+++ ")
            && ((old.is_empty() && new.is_empty())
                || ((old.len(), new.len()) != (1, 1)
                    && text[offset..]
                        .lines()
                        .nth(2)
                        .is_some_and(|s| s.starts_with("@@ "))));
        let previous = old.start;
        let number = if line.starts_with("diff --git ") || pair {
            if pair {
                let next = &text[offset + line.len() + 1..];
                let next = next.lines().next().unwrap_or_default();
                let end = offset + line.len() + 1 + next.len();
                index
                    .headers
                    .push(FileHeader::new(offset..end, &line[4..], &next[4..]));
            }
            if !git || !pair {
                index.files.push(offset);
            }
            (old, new) = (0..0, 0..0);
            0
        } else if let Some(header) = line.strip_prefix("@@ ") {
            let mut fields = header.split_ascii_whitespace();
            old = fields
                .next()
                .and_then(|s| hunk_range(s, '-'))
                .unwrap_or_default();
            new = fields
                .next()
                .and_then(|s| hunk_range(s, '+'))
                .unwrap_or_default();
            index.hunks.push(offset);
            0
        } else {
            match line.as_bytes().first() {
                Some(b'-') => old.next(),
                Some(b'+') => new.next(),
                Some(b' ') => {
                    old.next();
                    new.next()
                }
                _ => None,
            }
            .unwrap_or_default()
        };
        index.numbers.push(number);
        index.before.push(if number != 0 && line.starts_with(' ') {
            previous
        } else {
            number
        });
    }
    index.digits = index
        .numbers
        .iter()
        .chain(&index.before)
        .max()
        .map_or(2, |n| n.to_string().len().max(2));
    index
}

fn gutter_label(
    row: &Row,
    numbers: &[usize],
    digits: usize,
    theme: Theme,
    target: bool,
    continuation: &'static str,
) -> Span<'static> {
    let first = row.line_start == row.bytes.start;
    let number = numbers.get(row.number - 1).copied().unwrap_or(row.number);
    let label = if number > 0 && (first || !numbers.is_empty()) {
        number.to_string()
    } else {
        String::new()
    };
    let marker = if !first {
        continuation
    } else if target {
        theme.glyphs.prompt
    } else {
        " "
    };
    let style = if target {
        theme.key_style().add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.faint)
    };
    Span::styled(
        format!("{marker}{label:>digits$} {} ", theme.glyphs.vbar),
        style,
    )
}

fn continuation(source: &str, theme: Theme, diff: bool) -> &'static str {
    match (diff, source.as_bytes().first()) {
        (true, Some(b'+')) => "+",
        (true, Some(b'-')) => "-",
        _ => theme.glyph("↪", ">"),
    }
}

fn diff_style(source: &str, number: usize, theme: Theme) -> Style {
    if number == 0
        && (source.starts_with("diff --git ")
            || source.starts_with("--- ")
            || source.starts_with("+++ "))
    {
        theme.heading_style().add_modifier(Modifier::UNDERLINED)
    } else {
        theme.diff_row_style(source)
    }
}

/// The pending review owns the verdict keys. Its patch pane only needs the
/// same width-aware source index and page movement as a standalone diff.
#[derive(Debug, Clone, Default)]
pub(super) struct PatchPreview {
    file: Option<usize>,
    clean: Option<String>,
    numbers: Vec<usize>,
    before: Vec<usize>,
    digits: usize,
    layout: Layout,
    offset: usize,
}

impl PatchPreview {
    pub(super) fn page(&mut self, direction: isize) {
        self.scroll_rows(direction.saturating_mul(self.layout.height as isize));
    }

    pub(super) fn range(&self) -> (usize, usize, usize) {
        let total = self.layout.len();
        if total == 0 || self.layout.height == 0 {
            return (0, 0, total);
        }
        let top = self.layout.top(self.offset);
        (top + 1, (top + self.layout.height).min(total), total)
    }

    pub(super) fn scroll_rows(&mut self, delta: isize) {
        let height = self.layout.height;
        let max = self.layout.len().saturating_sub(height);
        let index = self
            .layout
            .top(self.offset)
            .saturating_add_signed(delta)
            .min(max);
        if let Some(row) = self.layout.at(index) {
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
            let source = diff_index(self.clean.as_deref().unwrap_or(raw));
            self.digits = source.digits;
            self.numbers = source.numbers;
            self.before = source.before;
        }
        let text = self.clean.as_deref().unwrap_or(raw);
        let split = comparison::enabled(f.area(), area);
        let area = if split {
            comparison::header(f, ui::row(area, 0), theme);
            ui::band(area, 1, area.height)
        } else {
            area
        };
        let gutter = if usize::from(area.width) >= self.digits + 10 {
            self.digits + 4
        } else {
            0
        };
        let width = comparison::content_width(area.width, split, gutter);
        self.layout.reflow(
            text,
            width,
            true,
            Kind::Diff,
            &[],
            split.then_some(self.numbers.as_slice()),
        );
        self.layout.height = area.height as usize;
        let top = self.layout.top(self.offset);
        self.layout.paint(area, top, |rect, row, side| {
            let style = diff_style(&text[row.line_start..], self.numbers[row.number - 1], theme);
            let mut line = Line::default();
            if gutter > 0 {
                let nums = if side == Side::Old {
                    &self.before
                } else {
                    &self.numbers
                };
                line.push_span(gutter_label(
                    row,
                    nums,
                    self.digits,
                    theme,
                    false,
                    continuation(&text[row.line_start..], theme, true),
                ));
            }
            line.push_span(Span::styled(&text[row.bytes.clone()], style));
            f.render_widget(line.style(style), rect);
        });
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

/// Positions in the sanitized display, never inferred from process text.
#[derive(Debug, Clone, Default)]
struct CommandBands {
    stdout: Range<usize>,
    stderr: Range<usize>,
    diagnostic: Option<Diagnostic>,
}

#[derive(Debug, Clone, Copy)]
struct Diagnostic {
    offset: usize,
    line_start: usize,
    stream: &'static str,
    line: usize,
}

impl CommandBands {
    fn append(display: &mut String, name: &str, data: &str) -> Range<usize> {
        let start = display.len();
        if !data.is_empty() {
            display.push_str(name);
            display.push('\n');
            display.push_str(&sanitize_terminal(data));
            if !display.ends_with('\n') {
                display.push('\n');
            }
        }
        start..display.len()
    }

    /// Map the borrowed source slice into its own sanitized stream. Text
    /// searches could instead land on a repeated line or the audit header.
    fn locate(&self, record: &crate::llm::CommandRecord, hit: &str) -> Option<Diagnostic> {
        if hit.is_empty() {
            return None;
        }
        [
            ("stdout", &record.stdout, &self.stdout),
            ("stderr", &record.stderr, &self.stderr),
        ]
        .into_iter()
        .find_map(|(stream, data, band)| {
            let start = (hit.as_ptr() as usize).checked_sub(data.as_ptr() as usize)?;
            if start >= data.len() {
                return None;
            }
            let prefix = data.get(..start)?;
            let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
            // A progress update followed by CR can place the error on
            // the last wrapped segment of a very long logical line.
            let before = sanitize_terminal(prefix);
            let body = band.start + stream.len() + 1;
            let offset = body + before.len();
            let line_start = body + before.rfind('\n').map_or(0, |i| i + 1);
            (offset < band.end).then_some(Diagnostic {
                offset,
                line_start,
                stream,
                line,
            })
        })
    }

    fn style(&self, pos: usize, theme: Theme) -> Style {
        let style = if self.stdout.contains(&pos) {
            if self.stdout.start == pos {
                theme.heading_style()
            } else {
                theme.body()
            }
        } else if self.stderr.contains(&pos) {
            if self.stderr.start == pos {
                theme.heading_style().fg(theme.err)
            } else {
                theme.body().fg(theme.err)
            }
        } else {
            Style::default().fg(theme.dim)
        };
        if self.diagnostic.is_some_and(|d| d.line_start == pos) {
            style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            style
        }
    }
}

#[derive(Debug, Clone)]
pub(in crate::agent::tui) struct OutputView {
    // Keep heading parts separate so ASCII mode never rewrites the payload.
    pub(in crate::agent::tui) recovery: Option<(u64, crate::agent::tui::recovery::Recovery)>,
    pub(in crate::agent::tui) switch: Option<crate::agent::tui::session::Switch>,
    title: Vec<String>,
    kind: Kind,
    language: Lang,
    raw: String,
    display: Option<String>,
    /// Styled ranges in the horizontally scrollable table, in display bytes.
    table_styles: Vec<(Range<usize>, Style)>,
    command: Option<Box<CommandBands>>,
    offset: usize,
    /// Horizontal scroll position in logs, source files or full tables.
    column: Option<usize>,
    columns: usize,
    numbers: bool,
    source_numbers: Vec<usize>,
    before: Vec<usize>,
    jump_target: Option<usize>,
    digits: usize,
    layout: RefCell<Layout>,
    find: Find,
    sections: Vec<usize>,
    headers: Vec<FileHeader>,
    hunks: Vec<usize>,
    source_mode: bool,
    toc: Option<usize>,
    body: Cell<Rect>,
}

impl OutputView {
    /// Keep the terminal's line length in raw logs and source files. A
    /// decorative gutter would introduce extra wraps in fixed-width data.
    pub(in crate::agent::tui) fn full_width(&self) -> bool {
        matches!(
            self.kind,
            Kind::Tool | Kind::Code | Kind::Table | Kind::Diagnostic
        )
    }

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

    pub(in crate::agent::tui) fn command(
        title: String,
        record: &crate::llm::CommandRecord,
    ) -> Self {
        let mut display = sanitize_terminal(&record.audit());
        display.push_str("\n\n");
        let stdout = CommandBands::append(&mut display, "stdout", &record.stdout);
        let stderr = CommandBands::append(&mut display, "stderr", &record.stderr);
        if stdout.is_empty() && stderr.is_empty() {
            display.push_str("(no output)");
        }
        let mut view = Self::new(title, record.output());
        view.columns = display
            .lines()
            .map(UnicodeWidthStr::width)
            .max()
            .unwrap_or_default();
        view.display = Some(display);
        let mut bands = CommandBands {
            stdout,
            stderr,
            diagnostic: None,
        };
        if let Some(hit) = super::super::transcript::first_diagnostic(record) {
            bands.diagnostic = bands.locate(record, hit);
        }
        view.command = Some(Box::new(bands));
        view.jump_to_diagnostic();
        view
    }

    fn jump_to_diagnostic(&mut self) -> bool {
        let Some(target) = self.command.as_ref().and_then(|bands| bands.diagnostic) else {
            return false;
        };
        self.offset = target.offset;
        self.jump_target = Some(target.offset);
        if self.column.is_some() {
            self.column = Some(self.source_column().saturating_sub(4));
        }
        true
    }

    pub(in crate::agent::tui) fn at_diagnostic(&self) -> bool {
        self.command.is_some() && self.jump_target.is_some()
    }

    fn context_rows(&self) -> usize {
        if self.at_diagnostic() {
            2
        } else {
            0
        }
    }

    pub(in crate::agent::tui) fn subtitle(mut self, text: &str) -> Self {
        self.title.push(sanitize_terminal(text));
        self
    }

    pub(in crate::agent::tui) fn refresh_context(&mut self, agent: &crate::agent::Agent) {
        if matches!(self.kind, Kind::Context) {
            let raw = crate::agent::console::context_panel(agent);
            if self.raw != raw {
                let mut next = Self::document("Context".into(), raw, Kind::Context);
                let _ = next.search(&self.find.query);
                next.offset = self.offset;
                next.find.editing = self.find.editing.clone();
                *self = next;
            }
        }
    }

    pub(in crate::agent::tui) fn document(title: String, raw: String, kind: Kind) -> Self {
        let display = raw
            .chars()
            .any(|ch| ch.is_control() && ch != '\n')
            .then(|| sanitize_terminal(&raw));
        let text = display.as_deref().unwrap_or(&raw);
        let DiffIndex {
            numbers: source_numbers,
            before,
            files: mut sections,
            headers,
            mut hunks,
            mut digits,
        } = if kind == Kind::Diff {
            diff_index(text)
        } else {
            DiffIndex::default()
        };
        let mut columns = 0;
        if matches!(kind, Kind::Tool | Kind::Code) {
            columns = text
                .lines()
                .map(UnicodeWidthStr::width)
                .max()
                .unwrap_or_default();
        }
        if kind == Kind::Code {
            digits = text.lines().count().to_string().len().max(2);
        } else if kind == Kind::Answer {
            hunks = answer::headings(text);
            for (_, code) in markdown::fenced_blocks(text) {
                sections.push(code.as_ptr() as usize - text.as_ptr() as usize);
            }
        }
        Self {
            recovery: None,
            switch: None,
            title: vec![sanitize_terminal(&title)],
            language: Lang::Plain,
            kind,
            raw,
            display,
            table_styles: Vec::new(),
            command: None,
            offset: 0,
            column: None,
            columns,
            numbers: matches!(kind, Kind::Code | Kind::Diff),
            digits,
            source_numbers,
            before,
            jump_target: None,
            layout: RefCell::default(),
            find: Find::default(),
            sections,
            headers,
            hunks,
            toc: None,
            source_mode: false,
            body: Cell::default(),
        }
    }

    pub(in crate::agent::tui) fn raw(&self) -> &str {
        &self.raw
    }

    pub(in crate::agent::tui) fn set_project_root(&mut self, cwd: &str) {
        let root = display_path(cwd);
        for header in &mut self.headers {
            header.distinct = 0;
            for path in [&mut header.old, &mut header.new] {
                if path == "/dev/null" {
                    continue;
                }
                if let Ok(relative) = std::path::Path::new(path).strip_prefix(&root) {
                    if !relative.as_os_str().is_empty()
                        && !relative
                            .components()
                            .any(|c| c == std::path::Component::ParentDir)
                    {
                        *path = relative.to_string_lossy().into_owned();
                    }
                }
            }
        }
        // Neighbours in lexical order share the longest directory prefix.
        // Preserve the first distinguishing directory when clipping a deep path.
        let mut order: Vec<_> = (0..self.headers.len()).collect();
        order.sort_unstable_by_key(|&i| (self.headers[i].basename(), self.headers[i].path()));
        for pair in order.windows(2) {
            let a = &self.headers[pair[0]];
            let b = &self.headers[pair[1]];
            if a.basename() != b.basename() || a.path() == b.path() {
                continue;
            }
            let shared = a
                .path()
                .split_inclusive('/')
                .zip(b.path().split_inclusive('/'))
                .take_while(|(l, r)| l == r)
                .map(|(dir, _)| dir.len())
                .sum();
            for &index in pair {
                let distinct = &mut self.headers[index].distinct;
                *distinct = (*distinct).max(shared);
            }
        }
    }

    pub(in crate::agent::tui) fn query(&self) -> &str {
        &self.find.query
    }

    fn text(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.raw)
    }

    pub(in crate::agent::tui) fn scroll_rows(&mut self, delta: isize) {
        if let Some(selected) = self.toc.as_mut() {
            *selected = selected
                .saturating_add_signed(delta)
                .min(self.hunks.len() - 1);
            return;
        }
        let preceding = self.context_rows();
        self.jump_target = None;
        let layout = self.layout.get_mut();
        let max = layout.len().saturating_sub(layout.height);
        let next = layout
            .top_with_context(self.offset, preceding)
            .saturating_add_signed(delta)
            .min(max);
        if let Some(row) = layout.at(next) {
            self.offset = row.bytes.start;
            if let Some(rich) = layout.rich.as_mut() {
                rich.scroll_row = Some(next);
            }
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
        self.jump_target = None;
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
        for header in &mut self.headers {
            let hits = &self.find.hits;
            let next = hits.partition_point(|hit| hit.end <= header.bytes.start);
            let expanded = hits
                .get(next)
                .is_some_and(|hit| hit.start < header.bytes.end);
            if header.expanded != expanded {
                header.expanded = expanded;
                self.layout.get_mut().width = 0;
            }
        }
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
        let mut view = Self::document("Code".into(), code.to_owned(), Kind::Code)
            .subtitle(label)
            .subtitle(&format!("{}/{total}", index + 1));
        view.language = Lang::parse(lang);
        view
    }

    fn open_code(&self) -> Action {
        let index = self.section();
        let blocks = markdown::fenced_blocks(&self.raw);
        let Some(&(lang, code)) = blocks.get(index) else {
            return Action::Pass;
        };
        let mut view = Self::code_in(&self.raw, lang, code, index, blocks.len());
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
        self.key_in_theme(key, Theme::default())
    }

    pub(in crate::agent::tui) fn key_in_theme(&mut self, key: KeyEvent, theme: Theme) -> Action {
        use KeyCode as K;
        if self.toc.is_some() {
            return self.index_key(key.code);
        }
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
            _ if !(key.modifiers - KeyModifiers::SHIFT).is_empty() => return Action::Handled,
            K::F(3) => self.step(key.modifiers.contains(KeyModifiers::SHIFT)),
            K::Esc | K::Char('q') => return Action::Close,
            K::Char('d') if self.jump_to_diagnostic() => {}
            K::Char('c' | 'C') if self.command.is_some() && self.raw.is_empty() => {
                return Action::Feedback("No command output to copy".into());
            }
            K::Char('c' | 'C') => return Action::Copy(self.raw().to_owned()),
            K::PageUp => self.scroll_page(-1),
            K::PageDown => self.scroll_page(1),
            K::Char('g') => self.scroll_rows(isize::MIN),
            K::Char('G') => self.scroll_rows(isize::MAX),
            K::Home if !task => self.scroll_rows(isize::MIN),
            K::End if !task => self.scroll_rows(isize::MAX),
            K::Up if !task => self.scroll_rows(-1),
            K::Down if !task => self.scroll_rows(1),
            K::Char('w')
                if matches!(self.kind, Kind::Tool | Kind::Code) && key.modifiers.is_empty() =>
            {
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
            K::Char(ch @ ('m' | 'p' | 'i' | 't' | 'j' | 'k')) if self.kind == Kind::Answer => {
                return self.answer_key(ch, theme);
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
                    if matches!(self.kind, Kind::Diff | Kind::Answer) {
                        self.jump_target = Some(self.offset);
                    }
                }
            }
            _ => return Action::Pass,
        }
        Action::Handled
    }

    fn style(&self, row: &Row, theme: Theme) -> Style {
        if let Some(command) = &self.command {
            return command.style(row.line_start, theme);
        }
        let source = &self.text()[row.line_start..];
        match self.kind {
            Kind::Diff if self.jump_target == Some(row.line_start) => {
                theme.selection().add_modifier(Modifier::BOLD)
            }
            Kind::Diff => diff_style(source, self.source_numbers[row.number - 1], theme),
            Kind::Context if row.number == 1 => theme.heading_style(),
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

    fn paint_row<'a>(
        &'a self,
        row: &Row,
        theme: Theme,
        width: usize,
        gutter: usize,
        side: Side,
        lexer: &mut Highlighter,
    ) -> Line<'a> {
        let mut line = Line::default();
        let style = self.style(row, theme);
        let marker = continuation(
            &self.text()[row.line_start..],
            theme,
            self.kind == Kind::Diff,
        );
        if gutter > 0 {
            let target = self.jump_target == Some(row.line_start);
            if self.numbers && gutter > 1 {
                line.push_span(gutter_label(
                    row,
                    if side == Side::Old {
                        &self.before
                    } else {
                        &self.source_numbers
                    },
                    self.digits,
                    theme,
                    target,
                    marker,
                ));
            } else if row.bytes.start != row.line_start
                && matches!(self.kind, Kind::Diff | Kind::Code)
            {
                line.push_span(Span::styled(marker, theme.key_style()));
            } else if target && row.bytes.start == row.line_start {
                line.push_span(Span::styled(theme.glyphs.prompt, theme.key_style()));
            } else {
                line.push_span(" ");
            }
        }
        if self.kind == Kind::Code && row.line_start != row.bytes.start {
            line.push_span(" ".repeat(code_indent(&self.text()[row.line_start..], width)));
        }
        if !self.headers.is_empty() && self.text()[row.bytes.clone()].contains('\n') {
            if let Ok(i) = self
                .headers
                .binary_search_by_key(&row.line_start, |h| h.bytes.start)
            {
                let label = self.headers[i].label(width, theme.glyphs.ellipsis);
                line.push_span(Span::styled(label, style));
                return line.style(style);
            }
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
        // A token and a search hit can each straddle the other. Slice both
        // by the same display byte offsets, leaving the clipboard untouched.
        if self.kind == Kind::Table {
            let first = self
                .table_styles
                .partition_point(|(r, _)| r.end <= range.start);
            for (bytes, ink) in &self.table_styles[first..] {
                if bytes.start >= range.end {
                    break;
                }
                let visible = bytes.start.max(range.start)..bytes.end.min(range.end);
                self.append_text(&mut line, visible, *ink, theme);
            }
        } else if self.language == Lang::Plain {
            self.append_text(&mut line, range, style, theme);
        } else {
            let mut start = range.start;
            for token in lexer.line(&self.text()[range], &theme) {
                let end = start + token.content.len();
                self.append_text(&mut line, start..end, token.style, theme);
                start = end;
            }
        }
        if style.bg.is_some() {
            line = line.style(style);
        }
        line
    }

    fn append_text<'a>(
        &'a self,
        line: &mut Line<'a>,
        range: Range<usize>,
        style: Style,
        theme: Theme,
    ) {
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
    }

    pub(in crate::agent::tui) fn over_body(&self, position: ratatui::layout::Position) -> bool {
        self.body.get().contains(position)
    }

    pub(in crate::agent::tui) fn shortcuts(&self) -> &'static str {
        if self.recovery.is_some() {
            return "y confirm · Esc cancel · PgUp/PgDn review";
        }
        if let Some(choice) = &self.switch {
            return choice.keys();
        }
        match self.kind {
            Kind::Diagnostic => "c copy raw · Ctrl+F find · F3 next · PgUp/PgDn · Esc back",
            Kind::Tool if self.command.as_ref().is_some_and(|bands| bands.diagnostic.is_some()) => {
                if self.column.is_some() {
                    "d diagnostic · c copy · w wrap · Left/Right · Ctrl+F find · F3 next · Esc back"
                } else {
                    "d diagnostic · c copy · w unwrap · Ctrl+F find · F3 next · PgUp/PgDn · Esc back"
                }
            }
            Kind::Tool if self.column.is_some() => {
                "w wrap · Left/Right · Ctrl+F find · c copy · F3 next · Esc back"
            }
            Kind::Tool => "w unwrap · Ctrl+F find · c copy · F3 next · PgUp/PgDn · Esc back",
            Kind::Code if self.column.is_some() => "c copy · w wrap · Left/Right · Esc back · n numbers · Ctrl+F find · F3 next",
            Kind::Code => "c copy · w unwrap · n numbers · Esc back · Ctrl+F find · F3 next",
            Kind::Table => "c copy table · Left/Right · Esc back · Ctrl+F find · F3 next",
            Kind::Answer if self.toc.is_some() => "Up/Down select · Enter jump · Esc back",
            Kind::Answer if self.source_mode => "m render · Ctrl+F find · c copy · i contents · b code · t table · Esc back · p paragraph · j/k block",
            Kind::Answer => "m source · Ctrl+F find · c copy · i contents · b code · t table · Esc back · p paragraph · j/k block · [/] code · {/} heading",
            Kind::Session => "Enter resume · Ctrl+F find · c copy · F3 next · Esc back",
            _ => "c copy · Ctrl+F find · F3 next · PgUp/PgDn · Esc back",
        }
    }

    fn diff_title(&self, rect: Rect, badge: &str, theme: Theme, title: &str) -> Option<String> {
        if self.headers.is_empty() || (self.offset == 0 && self.jump_target.is_none()) {
            return None;
        }
        let section = self.section();
        let start = *self.sections.get(section)?;
        let i = self.headers.partition_point(|h| h.bytes.start < start);
        let header = self.headers.get(i)?;
        if self
            .sections
            .get(section + 1)
            .is_some_and(|&next| header.bytes.start >= next)
        {
            return None;
        }
        // Match clear_block's badge budget before shortening the path in the middle.
        let mut room = usize::from(rect.width.saturating_sub(6));
        if badge.width() + 14 <= room {
            room -= badge.width() + 3;
        }
        let prefix = title.strip_suffix(" changes").unwrap_or(title);
        let prefix = if prefix.width() + 23 <= room {
            prefix
        } else {
            "diff"
        };
        let name = header.name(
            room.saturating_sub(prefix.width() + 3),
            theme.glyphs.ellipsis,
        );
        Some(format!("{prefix}{}{name}", theme.separator()))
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
        let ahead = if screen.height >= 12 { 2 } else { 1 };
        let keys = if self.toc.is_some() {
            self.shortcuts()
        } else {
            keys
        };
        let footer = ui::bottom(screen, u16::from(self.editing() || !keys.is_empty()));
        let actions = actions.min(screen.height.saturating_sub(ahead + footer.height + 1));
        let notices = notice.map_or_else(Vec::new, |s| {
            super::wrap_identifier(s, usize::from(screen.width), 3)
        });
        let notice_count = (notices.len() as u16).min(
            screen
                .height
                .saturating_sub(ahead + actions + footer.height + 1),
        );
        let gap = u16::from(!footer.is_empty() && screen.height >= 16);
        let reserved = ahead + footer.height + gap + actions + notice_count;
        let panel = ui::band(screen, ahead, screen.height.saturating_sub(reserved));
        let role = match self.kind {
            Kind::Tool | Kind::Answer => ui::Role::Base,
            Kind::Diagnostic => ui::Role::WarnBg,
            _ => ui::Role::Panel,
        };
        ui::surface(f, panel, theme, role);
        // Plain source and command output use the same edges as the header.
        // Keep internal padding on tinted diagnostics and patch panels.
        let inner = if role == ui::Role::Base || panel.width < 34 {
            panel
        } else {
            ui::inset(panel, 2)
        };
        let dual = self.kind == Kind::Diff && comparison::enabled(f.area(), inner);
        let body = if dual {
            comparison::header(f, ui::row(inner, 0), theme);
            ui::band(inner, 1, inner.height)
        } else {
            inner
        };
        let gutter = if self.numbers && body.width as usize >= self.digits + 6 {
            self.digits + 4
        } else {
            usize::from(self.kind != Kind::Tool)
        };
        let width = comparison::content_width(body.width, dual, gutter);
        let mut layout = self.layout.borrow_mut();
        if self.kind == Kind::Answer && !self.source_mode {
            layout.render_answer(self.text(), width, theme);
        } else {
            layout.reflow(
                self.text(),
                width,
                self.column.is_none(),
                self.kind,
                &self.headers,
                dual.then_some(self.source_numbers.as_slice()),
            );
        }
        let total = layout.len();
        self.body.set(body);
        layout.height = body.height as usize;
        let top = layout.top_with_context(self.offset, self.context_rows());
        let end = (top + layout.height).min(total);
        let sep = theme.separator();
        let badge = if self.toc.is_some() {
            format!("{} headings", self.hunks.len())
        } else if let Some(d) = self
            .command
            .as_ref()
            .and_then(|c| c.diagnostic)
            .filter(|d| self.jump_target == Some(d.offset))
        {
            format!("Diagnostic{sep}{}:{}", d.stream, d.line)
        } else if let Some(target) = self.jump_target {
            match self.hunks.binary_search(&target) {
                Ok(heading) if self.kind == Kind::Answer => {
                    format!("heading {}/{}", heading + 1, self.hunks.len())
                }
                Err(_)
                    if self.kind == Kind::Answer
                        && self.sections.binary_search(&target).is_ok() =>
                {
                    format!("code {}/{}", self.section() + 1, self.sections.len())
                }
                Err(_) if self.kind == Kind::Answer => "p copy paragraph".into(),
                Ok(hunk) => format!("hunk {}/{}", hunk + 1, self.hunks.len()),
                Err(_) => format!("file {}/{}", self.section() + 1, self.sections.len()),
            }
        } else if !self.find.hits.is_empty() {
            format!(
                "match {}/{}{sep}{end}/{total}",
                self.find.current + 1,
                self.find.hits.len()
            )
        } else if self.kind == Kind::Diff && self.sections.len() > 1 {
            format!(
                "file {}/{}{sep}{end}/{total}",
                self.section() + 1,
                self.sections.len()
            )
        } else if total > layout.height || self.kind == Kind::Diff {
            format!("{end}/{total}")
        } else {
            String::new()
        };
        let mut title = self.title.join(sep);
        if self.toc.is_some() {
            title = "Contents".into();
        } else if self.source_mode {
            title.push_str(&format!("{sep}Markdown source"));
        } else if keys.is_empty() && self.kind == Kind::Code {
            let wrap = if self.column.is_some() {
                "w wrap"
            } else {
                "w unwrap"
            };
            title.push_str(&format!("{sep}c copy{sep}{wrap}"));
        } else if keys.is_empty() && self.kind == Kind::Table {
            title.push_str(&format!("{sep}c copy{sep}Left/Right"));
        }
        let title = self
            .diff_title(screen, &badge, theme, &title)
            .unwrap_or(title);
        let title = if self.command.is_some() && !badge.is_empty() {
            ui::fit(
                &title,
                usize::from(screen.width).saturating_sub(badge.width() + 2),
                theme.glyphs.ellipsis,
            )
        } else {
            title
        };
        ui::section(f, ui::row(screen, 0), theme, &title, &badge);
        let list = Rect::new(panel.x, panel.bottom(), panel.width, actions);
        if let Some(selected) = self.toc {
            self.draw_index(f, body, theme, selected);
        } else if layout.rich.is_some() {
            self.draw_answer(f, body, theme, &layout, top);
        } else if !body.is_empty() {
            let mut lexer = Highlighter::new(self.language);
            layout.paint(body, top, |rect, row, side| {
                let budget = usize::from(rect.width).saturating_sub(gutter).max(1);
                let line = self.paint_row(row, theme, budget, gutter, side, &mut lexer);
                f.render_widget(line, rect);
            });
        }
        for (index, line) in notices.into_iter().take(notice_count as usize).enumerate() {
            f.render_widget(
                Paragraph::new(line).style(Style::default().fg(theme.warn)),
                Rect {
                    y: list.bottom() + index as u16,
                    height: 1,
                    ..footer
                },
            );
        }
        if let Some(draft) = &self.find.editing {
            let mut remaining = footer.width.saturating_sub(9) as usize;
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
                footer.x + (prompt.width() as u16).min(footer.width.saturating_sub(1)),
                footer.y,
            ));
            f.render_widget(Paragraph::new(prompt).style(theme.key_style()), footer);
        } else {
            draw_shortcuts(f, footer, theme, keys);
        }
        (list, footer)
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use crate::agent::tui::tests::frame_rows;
    use crate::llm::CommandRecord;
    use ratatui::{backend::TestBackend, Terminal};

    fn paint(view: &OutputView, width: u16, height: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| {
            let area = frame.area();
            view.draw(frame, area, Theme::default(), 0, "", None);
        })
        .unwrap();
        frame_rows(&term)
    }

    const ERROR: &str = "FAILED api.py:2 expected 30, got 15";

    #[test]
    fn command_diagnostic_tracks_stream_and_source_line_across_resize_scroll_and_search() {
        for (n, after, stream) in [(0, 70, "stdout"), (42, 55, "stdout"), (39, 0, "stderr")] {
            let data = format!(
                "{}{ERROR}\r\n{}last entry",
                "\x1b[32mPASS\x1b[0m\t用例\r\n".repeat(n),
                "PASS other\n".repeat(after)
            );
            let mut record = CommandRecord {
                command: format!("echo {ERROR} {}", "args".repeat(40)),
                code: Some(1),
                ..Default::default()
            };
            if stream == "stdout" {
                record.stdout = data;
            } else {
                record.stdout = "ordinary stdout\n".repeat(60);
                record.stderr = data;
            }
            let mut view = OutputView::command(record.command.clone(), &record);
            for width in [80, 120, 40] {
                let rows = paint(&view, width, 18);
                assert!(
                    rows[0].contains(&format!("Diagnostic · {stream}:{}", n + 1)),
                    "{rows:?}"
                );
                assert!(
                    rows.iter().skip(1).any(|row| row.starts_with(ERROR)),
                    "{rows:?}"
                );
            }
            let initial = paint(&view, 80, 18);
            view.key(KeyCode::Home.into());
            let first = paint(&view, 80, 18);
            assert!(first.iter().any(|row| row.contains("Command (foreground)")));
            view.key(KeyCode::Char('d').into());
            assert_eq!(paint(&view, 80, 18), initial);
            view.key(KeyCode::Up.into());
            let up = paint(&view, 80, 18);
            assert_eq!(&up[3..], &initial[2..17]);
            view.search("last entry").unwrap();
            let last = paint(&view, 80, 18);
            assert!(last[0].contains("match 1/1") && last.join("\n").contains("last entry"));
            view.key(KeyCode::Char('d').into());
            assert_eq!(paint(&view, 80, 18)[0], initial[0]);
            let Action::Copy(text) = view.key(KeyCode::Char('c').into()) else {
                panic!()
            };
            assert_eq!(text, record.output());
        }
    }

    #[test]
    fn diagnostic_slice_distinguishes_repeated_lines_and_progress_updates() {
        let record = CommandRecord {
            stdout: format!("{ERROR}\n"),
            stderr: format!("{ERROR}\nseparator\n{ERROR}\n"),
            code: Some(1),
            ..Default::default()
        };
        let view = OutputView::command("Run".into(), &record);
        let bands = view.command.as_ref().unwrap();
        let d = bands
            .locate(&record, record.stderr.lines().last().unwrap())
            .unwrap();
        assert_eq!((d.stream, d.line), ("stderr", 3));
        assert!(bands.stderr.contains(&d.offset));
        assert_eq!(&view.text()[d.offset..], format!("{ERROR}\n"));
        let progress = CommandRecord {
            stdout: format!("{}\r{ERROR}\n", "progress ".repeat(200)),
            code: Some(1),
            ..Default::default()
        };
        let mut view = OutputView::command("Run".into(), &progress);
        assert!(paint(&view, 80, 8).join("\n").contains(ERROR));
        view.key(KeyCode::Char('w').into());
        assert!(paint(&view, 80, 8).join("\n").contains(ERROR));
    }

    #[test]
    fn short_logs_keep_the_audit_visible_and_unknown_failures_have_no_diagnostic() {
        let mut record = CommandRecord {
            stdout: format!("starting tests\n{ERROR}\n16 passed, 1 failed\n"),
            code: Some(1),
            ..Default::default()
        };
        let view = OutputView::command("Verify".into(), &record);
        let rows = paint(&view, 80, 30);
        assert!(rows[2].starts_with("Command (foreground)"), "{rows:?}");
        assert!(rows[0].contains("Diagnostic · stdout:2"));
        for output in ["", "ordinary output\n", "16 passed, 1 failed\n"] {
            record.stdout = output.into();
            let view = OutputView::command("Verify".into(), &record);
            let rows = paint(&view, 80, 30);
            assert!(!view.at_diagnostic() && !rows[0].contains("Diagnostic"));
            assert!(rows.join("\n").contains("exit code: 1"));
        }
    }

    #[test]
    fn command_reader_colors_by_origin_and_copies_only_the_actual_streams() {
        let mut record = CommandRecord {
            command: "python verify.py".into(),
            cwd: "work".into(),
            stdout: "Shell · marker\r\nAuto-approved fake\nstderr\n--- end (2 ms) ---".into(),
            stderr: "stdout\nactual diagnostic\n".into(),
            elapsed_ms: 9,
            code: Some(7),
            automatic: true,
            source: "allow_commands rule".into(),
            impact: "limited scan".into(),
            ..Default::default()
        };
        let mut view = OutputView::command("Verify".into(), &record);
        let theme = Theme::default();
        for w in [40, 80, 120] {
            let mut term = Terminal::new(TestBackend::new(w, 30)).unwrap();
            term.draw(|f| {
                let area = f.area();
                view.draw(f, area, theme, 0, "", None);
            })
            .unwrap();
            let rows = frame_rows(&term);
            let frame = rows.join("\n");
            for needle in [
                "python verify.py",
                "cwd: work",
                "exit code: 7",
                "limited scan",
                "allow_commands rule",
            ] {
                assert!(frame.contains(needle), "{frame}");
            }
            let color = |label: &str| {
                let y = rows.iter().position(|row| row.contains(label)).unwrap() as u16;
                term.backend().buffer()[(0, y)].fg
            };
            assert_eq!(color("actual diagnostic"), theme.err);
            assert_ne!(color("--- end (2 ms) ---"), theme.err);
        }
        let Action::Copy(text) = view.key(KeyCode::Char('c').into()) else {
            panic!()
        };
        assert_eq!(text,"Shell · marker\r\nAuto-approved fake\nstderr\n--- end (2 ms) ---\nstdout\nactual diagnostic\n");
        record.stdout.clear();
        record.stderr.clear();
        let mut empty = OutputView::command("Silent".into(), &record);
        assert!(matches!(
            empty.key(KeyCode::Char('c').into()),
            Action::Feedback(_)
        ));
    }
}

#[cfg(test)]
mod diff_tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn marker_like_source_lines_and_missing_final_newlines_keep_their_coordinates() {
        let text = "--- a/x\n+++ b/x\n@@ -77 +88 @@\n--- old\n+++ new\n\\ No newline at end of file\n@@ -0,0 +99,2 @@\n+a\n+b\n@@ -100,1 +0,0 @@\n-c";
        let parsed = diff_index(text);
        assert_eq!(parsed.files, [0]);
        assert_eq!(parsed.numbers, [0, 0, 0, 77, 88, 0, 0, 99, 100, 0, 100]);
    }

    #[test]
    fn patch_preview_range_tracks_wrapped_rows_and_resets_when_the_file_changes() {
        let mut preview = PatchPreview::default();
        let mut term = Terminal::new(TestBackend::new(28, 3)).unwrap();
        let text = format!("@@ -60 +70 @@\n-old\n+{}", "x".repeat(40));
        assert_eq!(preview.range(), (0, 0, 0));
        let mut draw = |pane: &mut PatchPreview, index, raw: &str| {
            term.draw(|f| {
                let area = f.area();
                pane.draw(f, area, Theme::default(), index, raw);
            })
            .unwrap();
            crate::agent::tui::tests::frame_rows(&term)
        };
        let rows = draw(&mut preview, 0, &text);
        assert_eq!(preview.range(), (1, 3, 4));
        assert!(rows[0].starts_with("    │ @@"));
        assert!(rows[1].starts_with(" 60 │ -old"));
        assert!(rows[2].starts_with(" 70 │ +x"));
        preview.scroll_rows(1);
        assert_eq!(preview.range(), (2, 4, 4));
        assert!(draw(&mut preview, 0, &text)[2].starts_with("+70 │ x"));
        preview.page(-1);
        assert_eq!(preview.range(), (1, 3, 4));
        preview.page(1);
        let rows = draw(&mut preview, 1, "@@ -0,0 +1234 @@\n+added");
        assert_eq!(preview.range(), (1, 2, 2));
        assert!(rows[1].starts_with(" 1234 │ +added"));
    }
}
