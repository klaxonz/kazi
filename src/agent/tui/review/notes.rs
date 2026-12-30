//! Shared annotation editor. Ranges are keyed by immutable source line
//! positions, not by the displayed text (which may wrap or repeat).
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write;

use ratatui::crossterm::event::{
    Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::Frame;

use super::super::{markdown, theme::sanitize_terminal, ui, wrap_ranges, Input, Theme};
use super::git;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Close,
    Send(String),
    Analyze,
    Findings,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Lines,
    Hunk,
    File,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Range {
    first: usize,
    last: usize,
    kind: Kind,
}

impl Range {
    fn lines(a: usize, b: usize) -> Self {
        Self {
            first: a.min(b),
            last: a.max(b),
            kind: Kind::Lines,
        }
    }
    fn contains(self, index: usize) -> bool {
        (self.first..=self.last).contains(&index)
    }
}

struct Source {
    text: String,
    path: String,
    number: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Read,
    Edit(Range),
    Draft,
    Confirm,
    Conflict,
}

#[derive(Clone, Copy)]
enum Hit {
    Key(K),
    Source(usize),
    Editor(usize, u16),
}

#[derive(Default)]
struct Layout {
    width: usize,
    rows: Vec<(usize, String)>,
    page: usize,
    top: usize,
    budget: usize,
    hits: ui::Targets<Hit>,
}

impl Layout {
    fn prepare(&mut self, lines: &[Source], width: usize) {
        if self.width == width {
            return;
        }
        self.width = width;
        self.rows.clear();
        for (i, line) in lines.iter().enumerate() {
            let chars: Vec<_> = sanitize_terminal(&line.text).chars().collect();
            for (start, end) in wrap_ranges(&chars, width) {
                self.rows.push((i, chars[start..end].iter().collect()));
            }
        }
    }
    fn first(&self, line: usize) -> usize {
        self.rows.partition_point(|row| row.0 < line)
    }
    fn position(&self, line: usize, wrap: usize) -> usize {
        (self.first(line) + wrap).min(self.first(line + 1).saturating_sub(1))
    }
}

pub(super) struct Notes {
    title: String,
    repo: Option<String>,
    lines: Vec<Source>,
    comments: BTreeMap<Range, String>,
    undo: Vec<(Range, Option<String>)>,
    mode: Mode,
    cursor: usize,
    wrap: usize,
    selected: Option<Range>,
    anchor: Option<usize>,
    drag: Option<usize>,
    edit: Input,
    draft: Input,
    original: String,
    notice: &'static str,
    layout: RefCell<Layout>,
}

impl Notes {
    pub(super) fn answer(title: &str, source: &str) -> Self {
        let lines = source
            .lines()
            .enumerate()
            .map(|(index, text)| Source {
                text: text.into(),
                path: String::new(),
                number: Some(index + 1),
            })
            .collect();
        Self::new(title.to_owned(), None, lines)
    }

    pub(super) fn diff(s: &git::Snapshot) -> Self {
        let root = s.root.to_string_lossy();
        let path = if let Some(unc) = root.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            root.strip_prefix(r"\\?\").unwrap_or(&root).to_owned()
        };
        let files = s
            .lines
            .iter()
            .filter(|line| !line.path.is_empty())
            .map(|line| &line.path)
            .collect::<std::collections::HashSet<_>>()
            .len();
        let lines = s
            .lines
            .iter()
            .map(|row| Source {
                text: row.text.clone(),
                path: row.path.clone(),
                number: row.number,
            })
            .collect();
        let title = if s
            .comparison
            .to_lowercase()
            .starts_with(&s.target.to_lowercase())
        {
            s.comparison.clone()
        } else {
            format!("{} · {}", s.target, s.comparison)
        };
        Self::new(
            title,
            Some(format!(
                "{} · {files} {}",
                path,
                if files == 1 { "file" } else { "files" }
            )),
            lines,
        )
    }

    fn new(title: String, repo: Option<String>, lines: Vec<Source>) -> Self {
        Self {
            title,
            repo,
            lines,
            comments: BTreeMap::new(),
            undo: Vec::new(),
            mode: Mode::Read,
            cursor: 0,
            wrap: 0,
            selected: None,
            anchor: None,
            drag: None,
            edit: Input::default(),
            draft: Input::default(),
            original: String::new(),
            notice: "",
            layout: RefCell::default(),
        }
    }

    pub(super) fn focus(&mut self, index: usize) {
        self.mode = Mode::Read;
        self.cursor = index.min(self.lines.len().saturating_sub(1));
        self.wrap = 0;
        self.selected = None;
        self.anchor = None;
        self.drag = None;
        self.notice = "";
        self.layout.get_mut().hits.clear();
    }

    pub(super) fn discard_draft(&mut self) {
        self.comments.clear();
        self.undo.clear();
        self.edit = Input::default();
        self.draft = Input::default();
        self.original.clear();
        self.focus(self.cursor);
    }

    fn location(&self, range: Range) -> String {
        let lines = if range.first == range.last {
            format!("Line {}", range.first + 1)
        } else {
            format!("Lines {}-{}", range.first + 1, range.last + 1)
        };
        if self.repo.is_none() {
            return lines;
        }
        let slice = &self.lines[range.first..=range.last];
        let path = &slice[0].path;
        if path.is_empty() {
            return lines;
        }
        let mut numbers = slice.iter().filter_map(|row| row.number);
        let mut label = if range.kind == Kind::File {
            format!("{path} · File")
        } else if let Some(a) = numbers.next() {
            let b = numbers.next_back().unwrap_or(a);
            if a == b {
                format!("{path}:{a}")
            } else {
                format!("{path}:{a}-{b}")
            }
        } else {
            format!("{path} · Diff {lines}")
        };
        if range.kind == Kind::Hunk {
            label.push_str(" · Hunk");
        }
        // The same path/line may appear on both sides of the index.
        if let Some(section) = self.lines[..range.first]
            .iter()
            .rev()
            .find(|l| l.path.is_empty())
        {
            let _ = write!(label, " · {}", section.text.trim_matches('=').trim());
        }
        label
    }

    pub(super) fn feedback(&self) -> String {
        if self.comments.is_empty() {
            return String::new();
        }
        let kind = if self.repo.is_some() {
            "Git review notes"
        } else {
            "Answer feedback"
        };
        let mut text = format!("{kind} · {}", self.title);
        for (range, note) in &self.comments {
            let _ = write!(text, "\n\n{}\n", self.location(*range));
            let source = &self.lines[range.first..=range.last];
            for (i, line) in source.iter().enumerate() {
                if source.len() > 12 && (8..source.len() - 2).contains(&i) {
                    if i == 8 {
                        let _ = writeln!(text, "> … {} lines omitted …", source.len() - 10);
                    }
                    continue;
                }
                let _ = writeln!(text, "> {}", line.text);
            }
            let _ = write!(text, "Note: {note}");
        }
        text
    }

    fn active(&self) -> Range {
        if let Some(range) = self.selected {
            return range;
        }
        // A mark on the first line reopens the corresponding comment. An
        // explicit single-line selection can still annotate the header itself.
        self.comments
            .keys()
            .find(|r| r.first == self.cursor)
            .copied()
            .unwrap_or(Range::lines(self.cursor, self.cursor))
    }

    fn choose(&mut self, range: Range) {
        self.focus(range.first);
        self.selected = Some(range);
    }

    fn file(&self, index: usize) -> Range {
        let path = &self.lines[index].path;
        let first = self.lines[..index]
            .iter()
            .rposition(|l| l.path != *path)
            .map_or(0, |i| i + 1);
        let after = self.lines[index..]
            .iter()
            .position(|l| l.path != *path)
            .map_or(self.lines.len(), |i| index + i);
        Range {
            first,
            last: after - 1,
            kind: Kind::File,
        }
    }

    fn hunk(&self) -> Option<Range> {
        let file = self.file(self.cursor);
        let header = |i: &usize| self.lines[*i].text.starts_with("@@");
        let first = (file.first..=self.cursor)
            .rev()
            .find(header)
            .or_else(|| (self.cursor..=file.last).find(header))?;
        let last = (first + 1..=file.last)
            .find(header)
            .map_or(file.last, |next| next - 1);
        Some(Range {
            first,
            last,
            kind: Kind::Hunk,
        })
    }

    fn block(&self) -> Range {
        let text = |i: usize| self.lines[i].text.trim();
        let item = |s: &str| {
            let rest = s.trim_start_matches(|c: char| c.is_ascii_digit());
            ["- ", "* ", "+ "].iter().any(|p| s.starts_with(p))
                || (rest.len() < s.len() && (rest.starts_with(". ") || rest.starts_with(") ")))
        };
        let mut i = 0;
        while i <= self.cursor {
            let start = i;
            i += 1;
            if let Some((marker, _)) = markdown::fence_parts(text(start)) {
                while i < self.lines.len() {
                    i += 1;
                    if markdown::is_fence_close(text(i - 1), marker) {
                        break;
                    }
                }
            } else if !text(start).is_empty() && markdown::heading(text(start)).is_none() {
                while i < self.lines.len()
                    && !text(i).is_empty()
                    && !item(text(i))
                    && markdown::heading(text(i)).is_none()
                    && markdown::fence_parts(text(i)).is_none()
                {
                    i += 1;
                }
            }
            if self.cursor < i {
                return Range::lines(start, i - 1);
            }
        }
        Range::lines(self.cursor, self.cursor)
    }

    fn jump(&mut self, next: bool) {
        let active = self.active();
        let mut keys = self.comments.keys().copied();
        let dest = if next {
            keys.find(|r| *r > active)
                .or_else(|| self.comments.keys().next().copied())
        } else {
            keys.rfind(|r| *r < active)
                .or_else(|| self.comments.keys().next_back().copied())
        };
        if let Some(range) = dest {
            self.choose(range);
        }
    }

    fn select_line(&mut self, index: usize, extend: bool) {
        if self.lines.is_empty() {
            return;
        }
        if extend {
            self.anchor.get_or_insert(self.cursor);
        }
        self.cursor = index.min(self.lines.len() - 1);
        self.wrap = 0;
        self.selected = self.anchor.map(|start| {
            if self.repo.is_some() {
                let file = self.file(start);
                if !file.contains(self.cursor) {
                    self.cursor = self.cursor.clamp(file.first, file.last);
                    self.notice = "Select within one file";
                }
            }
            Range::lines(start, self.cursor)
        });
    }

    fn scroll(&mut self, step: isize, extend: bool) {
        let layout = self.layout.get_mut();
        let pos = layout
            .position(self.cursor, self.wrap)
            .saturating_add_signed(step)
            .min(layout.rows.len().saturating_sub(1));
        if let Some(&(line, _)) = layout.rows.get(pos) {
            let wrap = pos - layout.first(line);
            self.select_line(line, extend);
            self.wrap = wrap;
        }
    }

    fn change(&mut self, range: Range, value: Option<String>) -> Option<String> {
        match value {
            Some(text) => self.comments.insert(range, text),
            None => self.comments.remove(&range),
        }
    }

    fn preview(&mut self, rebuild: bool) {
        let generated = self.feedback();
        if generated != self.original {
            if !rebuild && self.draft.text != self.original {
                self.mode = Mode::Conflict;
                return;
            }
            self.original = generated;
            self.draft = Input::default();
            self.draft.set_text(self.original.clone());
            self.draft.home();
        }
        self.mode = Mode::Draft;
    }

    fn read_key(&mut self, key: KeyEvent) -> Action {
        let shift = key.modifiers == M::SHIFT;
        let git = self.repo.is_some();
        let page = self.layout.get_mut().page.saturating_sub(1).max(1) as isize;
        let target = self.active();
        if key.kind == KeyEventKind::Repeat
            && !matches!(key.code, K::Up | K::Down | K::PageUp | K::PageDown)
        {
            return Action::None;
        }
        if key.code == K::Char('z') && key.modifiers == M::CONTROL {
            return self.read_key(K::Char('u').into());
        }
        if !key.modifiers.is_empty() && !shift {
            return Action::None;
        }
        match key.code {
            K::Esc => return Action::Close,
            K::Char('a') if git => return Action::Analyze,
            K::Char('g') if git => return Action::Findings,
            K::Char('p') if !self.comments.is_empty() || !self.draft.text.is_empty() => {
                self.preview(false)
            }
            _ if self.lines.is_empty() => {}
            K::Up => self.select_line(self.cursor.saturating_sub(1), shift),
            K::Down => self.select_line(self.cursor + 1, shift),
            K::Home => self.select_line(0, shift),
            K::End => self.select_line(self.lines.len() - 1, shift),
            K::PageUp => self.scroll(-page, shift),
            K::PageDown => self.scroll(page, shift),
            K::Char(' ') => {
                if self.selected.is_some() {
                    self.selected = None;
                    self.anchor = None;
                } else {
                    self.select_line(self.cursor, true);
                }
            }
            K::Char('b') if !git => self.choose(self.block()),
            K::Char('f' | 'h') if git && self.lines[self.cursor].path.is_empty() => {
                self.notice = "Choose a changed file below";
            }
            K::Char('f') if git => self.choose(self.file(self.cursor)),
            K::Char('h') if git => {
                if let Some(range) = self.hunk() {
                    self.choose(range)
                } else {
                    self.notice = "No hunk in this file";
                }
            }
            K::Char(']') => self.jump(true),
            K::Char('[') => self.jump(false),
            K::Enter => {
                self.edit = Input::default();
                if let Some(text) = self.comments.get(&target) {
                    self.edit.set_text(text.clone());
                }
                self.mode = Mode::Edit(target);
            }
            K::Char('d') | K::Delete => {
                if let Some(old) = self.change(target, None) {
                    self.undo.push((target, Some(old)));
                    self.choose(target);
                    self.notice = "Note deleted";
                }
            }
            K::Char('u') => {
                if let Some((range, previous)) = self.undo.pop() {
                    self.change(range, previous);
                    self.choose(range);
                    self.notice = "Undone";
                }
            }
            _ => {}
        }
        Action::None
    }

    fn editor_mut(&mut self) -> &mut Input {
        if matches!(self.mode, Mode::Edit(_)) {
            &mut self.edit
        } else {
            &mut self.draft
        }
    }

    fn edit_key(&mut self, key: KeyEvent) -> Action {
        let plain = key.modifiers.is_empty();
        let press = plain && key.kind == KeyEventKind::Press;
        if press && key.code == K::Esc {
            self.mode = if self.mode == Mode::Confirm {
                Mode::Draft
            } else {
                Mode::Read
            };
            return Action::None;
        }
        match self.mode {
            Mode::Confirm => {
                if press && key.code == K::Char('y') && !self.draft.text.trim().is_empty() {
                    self.mode = Mode::Draft;
                    return Action::Send(self.draft.text.clone());
                }
            }
            Mode::Conflict => {
                if press && key.code == K::Char('r') {
                    self.preview(true);
                }
                if press && key.code == K::Char('k') {
                    self.original = self.feedback();
                    self.mode = Mode::Draft;
                }
            }
            Mode::Edit(range) if plain && key.code == K::Enter => {
                if press && !self.edit.text.trim().is_empty() {
                    let text = self.edit.text.trim().to_owned();
                    if self.comments.get(&range) != Some(&text) {
                        let previous = self.change(range, Some(text));
                        self.undo.push((range, previous));
                    }
                    self.choose(range);
                }
            }
            Mode::Draft if plain && key.code == K::Enter => {
                if press && !self.draft.text.trim().is_empty() {
                    self.mode = Mode::Confirm;
                }
            }
            Mode::Draft | Mode::Edit(_) => {
                let budget = self.layout.get_mut().budget.max(1);
                if matches!(key.code, K::PageUp | K::PageDown) {
                    self.editor_scroll(if key.code == K::PageUp { -1 } else { 1 });
                } else {
                    self.editor_mut().edit_key(key, budget, false);
                }
            }
            _ => {}
        }
        Action::None
    }

    fn editor_scroll(&mut self, direction: isize) {
        let layout = self.layout.get_mut();
        let budget = layout.budget.max(1);
        let step = direction * layout.page.saturating_sub(1).max(1) as isize;
        let input = self.editor_mut();
        let (rows, row, col) = input.visual_rows(budget);
        let next = row
            .saturating_add_signed(step)
            .min(rows.len().saturating_sub(1));
        if let Some(cursor) = input.caret_at_visual(next, col, budget) {
            input.set_cursor(cursor);
        }
    }

    pub(super) fn event(&mut self, event: &Event) -> Action {
        let key = match event {
            Event::Key(k) if k.kind != KeyEventKind::Release => *k,
            Event::Paste(text) if matches!(self.mode, Mode::Edit(_) | Mode::Draft) => {
                self.editor_mut().insert_str(&sanitize_terminal(
                    &text.replace("\r\n", "\n").replace('\r', "\n"),
                ));
                return Action::None;
            }
            Event::Mouse(m) => {
                let hit = self
                    .layout
                    .get_mut()
                    .hits
                    .at(Position::new(m.column, m.row));
                match m.kind {
                    MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                        let delta = if m.kind == MouseEventKind::ScrollDown {
                            1
                        } else {
                            -1
                        };
                        if self.mode == Mode::Read {
                            self.scroll(3 * delta, false);
                        } else if matches!(self.mode, Mode::Edit(_) | Mode::Draft) {
                            self.editor_scroll(delta);
                        }
                        return Action::None;
                    }
                    MouseEventKind::Down(MouseButton::Left) => match hit {
                        Some(Hit::Key(K::Char('j'))) => KeyEvent::new(K::Char('j'), M::CONTROL),
                        Some(Hit::Key(code)) => KeyEvent::from(code),
                        Some(Hit::Source(row)) if self.mode == Mode::Read => {
                            self.notice = "";
                            self.select_line(row, m.modifiers.contains(M::SHIFT));
                            self.drag = Some(row);
                            return Action::None;
                        }
                        Some(Hit::Editor(row, left))
                            if matches!(self.mode, Mode::Edit(_) | Mode::Draft) =>
                        {
                            let budget = self.layout.get_mut().budget;
                            let input = self.editor_mut();
                            if let Some(i) =
                                input.caret_at_visual(row, usize::from(m.column - left), budget)
                            {
                                input.set_cursor(i);
                            }
                            return Action::None;
                        }
                        _ => return Action::None,
                    },
                    MouseEventKind::Drag(MouseButton::Left) if self.mode == Mode::Read => {
                        if let (Some(start), Some(Hit::Source(row))) = (self.drag, hit) {
                            self.anchor = Some(start);
                            self.select_line(row, true);
                        }
                        return Action::None;
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        self.drag = None;
                        return Action::None;
                    }
                    _ => return Action::None,
                }
            }
            _ => return Action::None,
        };
        self.drag = None;
        self.notice = "";
        let old = self.mode;
        let action = if old == Mode::Read {
            self.read_key(key)
        } else {
            self.edit_key(key)
        };
        if old != self.mode {
            self.layout.get_mut().hits.clear();
        }
        action
    }

    fn controls(&self) -> Vec<(K, &'static str, &'static str)> {
        let esc = (K::Esc, "Esc", "Back");
        let enter = |s| (K::Enter, "Enter", s);
        let ch = |c, k, s| (K::Char(c), k, s);
        let newline = (K::Char('j'), "Ctrl+J", "New line");
        match self.mode {
            Mode::Edit(_) => vec![enter("Save"), newline, esc],
            Mode::Draft => vec![enter("Review send"), newline, esc],
            Mode::Confirm => vec![ch('y', "y", "Send"), esc],
            Mode::Conflict => vec![ch('k', "k", "Keep draft"), ch('r', "r", "Rebuild"), esc],
            Mode::Read => {
                let marked = self.comments.contains_key(&self.active());
                let mut keys = vec![
                    enter(if marked { "Edit note" } else { "Add note" }),
                    ch(
                        ' ',
                        "Space",
                        if self.selected.is_some() {
                            "Reset"
                        } else {
                            "Mark"
                        },
                    ),
                ];
                if self.repo.is_some() {
                    keys.extend([
                        ch('h', "h", "Hunk"),
                        ch('f', "f", "File"),
                        ch('a', "a", "Analyze"),
                        ch('g', "g", "Findings"),
                    ]);
                } else {
                    keys.push(ch('b', "b", "Block"));
                }
                if !self.comments.is_empty() {
                    keys.extend([ch('[', "[", "Prev"), ch(']', "]", "Next")]);
                    if marked {
                        keys.push(ch('d', "d", "Delete"));
                    }
                }
                if !self.undo.is_empty() {
                    keys.push(ch('u', "u", "Undo"));
                }
                if !self.comments.is_empty() || !self.draft.text.is_empty() {
                    keys.push(ch('p', "p", "Preview"));
                }
                keys.push((K::Esc, "Esc", "Close"));
                keys
            }
        }
    }

    fn footer(&self, f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout) -> u16 {
        let gap = if area.width >= 60 { 3 } else { 2 };
        let mut groups = vec![Vec::new()];
        let mut used = 0;
        for (code, key, label) in self.controls() {
            let width = (key.len() + label.len() + 1) as u16;
            if used > 0 && used + width > area.width {
                groups.push(Vec::new());
                used = 0;
            }
            groups.last_mut().unwrap().push((code, key, label));
            used += width + gap;
        }
        let height = (groups.len() as u16).min(area.height.saturating_sub(4));
        let footer = ui::bottom(area, height);
        for (i, group) in groups.into_iter().enumerate() {
            let mut row = ui::ActionRow::new(f, ui::row(footer, i as u16), t, &mut layout.hits);
            row.gap(gap);
            for (code, key, label) in group {
                row.shortcut(key, label, Hit::Key(code), false);
            }
        }
        height
    }

    fn draw_source(&self, f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout) {
        if self.lines.is_empty() {
            return;
        }
        let digits = self
            .lines
            .len()
            .max(
                self.lines
                    .iter()
                    .filter_map(|l| l.number)
                    .max()
                    .unwrap_or(0),
            )
            .to_string()
            .len();
        let width = usize::from(area.width).saturating_sub(digits + 5).max(2);
        layout.prepare(&self.lines, width);
        let pos = layout.position(self.cursor, self.wrap);
        layout.page = usize::from(area.height);
        layout.top = layout
            .top
            .min(pos)
            .max((pos + 1).saturating_sub(layout.page))
            .min(layout.rows.len().saturating_sub(layout.page));
        let selected = self.active();
        for y in 0..area.height {
            let row = layout.top + usize::from(y);
            let Some((index, text)) = layout.rows.get(row) else {
                break;
            };
            let line = &self.lines[*index];
            let here = pos == row;
            let target = ui::row(area, y);
            if selected.contains(*index) {
                ui::surface(f, target, t, ui::Role::Selected);
            }
            let marked = self.comments.keys().any(|r| r.first == *index);
            let prefix = if here { t.glyphs.prompt } else { " " };
            let mark = if marked { "*" } else { " " };
            let start = y == 0 || layout.rows[row - 1].0 != *index;
            let number = if start {
                line.number.map(|n| n.to_string()).unwrap_or_default()
            } else {
                String::new()
            };
            let color = if self.repo.is_none() {
                t.text
            } else if line.text.starts_with('+') {
                t.add
            } else if line.text.starts_with('-') {
                t.del
            } else if line.text.starts_with("@@")
                || line.text.starts_with("diff --git ")
                || line.path.is_empty()
            {
                t.accent
            } else {
                t.text
            };
            f.render_widget(
                Line::from(vec![
                    Span::styled(
                        format!("{prefix}{mark} "),
                        t.key_style().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{number:>digits$}  "), t.body().fg(t.dim)),
                    Span::styled(text.as_str(), t.body().fg(color)),
                ]),
                target,
            );
            layout.hits.add(target, Hit::Source(*index));
        }
    }

    fn draw_editor(&self, f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout) {
        if area.is_empty() {
            return;
        }
        let input = if matches!(self.mode, Mode::Edit(_)) {
            &self.edit
        } else {
            &self.draft
        };
        ui::surface(f, area, t, ui::Role::Field);
        ui::rail(f, area, t, t.accent);
        let inner = ui::inset(area, 2);
        let budget = usize::from(inner.width.saturating_sub(1)).max(1);
        let (rows, caret, col) = input.visual_rows(budget);
        let height = usize::from(inner.height);
        layout.budget = budget;
        layout.page = height;
        let first = (caret + 1).saturating_sub(height);
        for (offset, line) in rows.iter().skip(first).take(height).enumerate() {
            let target = ui::row(inner, offset as u16);
            f.render_widget(Line::styled(line.as_str(), t.body()), target);
            layout
                .hits
                .add(target, Hit::Editor(first + offset, inner.x));
        }
        if matches!(self.mode, Mode::Edit(_) | Mode::Draft) {
            f.set_cursor_position(Position::new(
                inner.x + (col.min(budget) as u16),
                inner.y + (caret - first) as u16,
            ));
        }
    }

    pub(super) fn draw(&self, f: &mut Frame, t: Theme) {
        let mut layout = self.layout.borrow_mut();
        layout.hits.clear();
        let area = f.area();
        ui::surface(f, area, t, ui::Role::Base);
        let area = ui::inset(area, if area.width >= 60 { 2 } else { 1 });
        if area.width < 24 || area.height < 9 {
            ui::section(f, ui::row(area, 0), t, "Resize", "Esc Back");
            return;
        }
        let width = usize::from(area.width);
        let title = match self.mode {
            Mode::Read if self.repo.is_some() => "Git review",
            Mode::Read => "Answer notes",
            Mode::Edit(range) if self.comments.contains_key(&range) => "Edit note",
            Mode::Edit(_) => "Add note",
            Mode::Draft => "Feedback draft",
            Mode::Confirm => "Send feedback?",
            Mode::Conflict => "Notes changed",
        };
        let count = self.comments.len();
        let meta = format!("{count} {}", if count == 1 { "note" } else { "notes" });
        ui::section(f, ui::row(area, 0), t, title, &meta);
        let hint = match self.mode {
            Mode::Confirm => "Send this draft as one message?".to_owned(),
            Mode::Conflict => "Keep edits or rebuild from notes?".to_owned(),
            Mode::Draft => "Edit freely · Esc keeps the draft".to_owned(),
            Mode::Edit(range) => self.location(range),
            Mode::Read => self.title.clone(),
        };
        let hint = ui::fit(&sanitize_terminal(&hint), width, t.glyphs.ellipsis);
        f.render_widget(Line::styled(hint, t.body().fg(t.dim)), ui::row(area, 1));
        let footer = self.footer(f, t, area, &mut layout);
        let mut top = 2;
        if let (Mode::Read, Some(repo)) = (self.mode, &self.repo) {
            let info = ui::clip_middle(&sanitize_terminal(repo), width, t.glyphs.ellipsis);
            f.render_widget(Line::styled(info, t.body().fg(t.dim)), ui::row(area, top));
            top += 1;
        }
        let end = area.height - footer;
        if area.height >= 14 {
            ui::rule(f, ui::row(area, top), t);
            top += 1;
        }
        let room = end.saturating_sub(top);
        let body = ui::band(area, top, room);
        match self.mode {
            Mode::Read => {
                let source = ui::band(body, 0, room.saturating_sub(1));
                self.draw_source(f, t, source, &mut layout);
                if !self.lines.is_empty() {
                    let active = self.active();
                    let content = if !self.notice.is_empty() {
                        self.notice
                    } else {
                        self.comments.get(&active).map_or("", String::as_str)
                    };
                    let mut status = self.location(active);
                    if !content.is_empty() {
                        let _ = write!(status, " · {content}");
                    }
                    let text = ui::fit(
                        &sanitize_terminal(&status).replace('\n', " "),
                        width,
                        t.glyphs.ellipsis,
                    );
                    f.render_widget(Line::styled(text, t.key_style()), ui::bottom(body, 1));
                }
            }
            Mode::Edit(_) => {
                let split = body.height.saturating_sub((body.height / 3).clamp(2, 6));
                self.draw_source(f, t, ui::band(body, 0, split), &mut layout);
                self.draw_editor(f, t, ui::band(body, split, body.height), &mut layout);
            }
            Mode::Draft | Mode::Confirm | Mode::Conflict => {
                self.draw_editor(f, t, body, &mut layout)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::frame_rows;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::MouseEvent;
    use ratatui::Terminal;
    use unicode_width::UnicodeWidthStr;

    fn screen(notes: &Notes, width: u16, height: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| notes.draw(frame, Theme::default()))
            .unwrap();
        frame_rows(&term)
    }
    fn key(notes: &mut Notes, code: K) -> Action {
        notes.event(&Event::Key(code.into()))
    }
    fn comment(notes: &mut Notes, text: &str) {
        assert_eq!(key(notes, K::Enter), Action::None);
        assert_eq!(notes.event(&Event::Paste(text.into())), Action::None);
        assert_eq!(key(notes, K::Enter), Action::None);
    }

    #[test]
    fn repeated_prose_list_and_code_keep_distinct_source_positions_through_reflow() {
        let mut panel = Notes::answer(
            "Answer #3",
            "重复段落\n\n- first\n- second\n\n重复段落\n\n~~~rust\nfn go(){}\n~~~",
        );
        panel.focus(8);
        key(&mut panel, K::Char('b'));
        assert_eq!(panel.active(), Range::lines(7, 9));
        comment(&mut panel, "use async");
        panel.focus(5);
        comment(&mut panel, "keep this");
        panel.focus(3);
        key(&mut panel, K::Char('b'));
        assert_eq!(panel.active(), Range::lines(3, 3));
        comment(&mut panel, "source");
        comment(&mut panel, " please");
        key(&mut panel, K::Char(']'));
        assert_eq!(panel.cursor, 5);
        key(&mut panel, K::Char('d'));
        assert!(!panel.feedback().contains("keep this"));
        key(&mut panel, K::Char('u'));
        for width in [40, 80, 120] {
            let rows = screen(&panel, width, 24);
            assert!(rows.join("\n").contains("3 notes"));
            assert_eq!(panel.active(), Range::lines(5, 5));
        }
        let text = panel.feedback();
        assert_eq!(text.matches("重复段落").count(), 1);
        assert!(text.contains("Line 4\n> - second\nNote: source please"));
        assert!(text.contains("Line 6\n> 重复段落\nNote: keep this"));
        assert!(text.contains("Lines 8-10\n> ~~~rust\n> fn go(){}\n> ~~~"));
        assert!(text.find("source please") < text.find("keep this"));
        assert!(text.find("keep this") < text.find("use async"));
    }

    #[test]
    fn mouse_drag_selects_raw_lines_and_clickable_editor_controls_do_not_send() {
        let mut panel = Notes::answer("Answer", "skip\n中文原文\nquoted\nend");
        let mouse = |panel: &mut Notes, label: &str, kind| {
            let rows = screen(panel, 80, 24);
            let (y, row) = rows
                .iter()
                .enumerate()
                .find(|(_, r)| r.contains(label))
                .unwrap();
            let x = row[..row.find(label).unwrap()].width();
            panel.event(&Event::Mouse(MouseEvent {
                kind,
                row: y as u16,
                column: x as u16,
                modifiers: M::NONE,
            }))
        };
        let down = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut panel, "quoted", down);
        mouse(
            &mut panel,
            "中文原文",
            MouseEventKind::Drag(MouseButton::Left),
        );
        mouse(
            &mut panel,
            "中文原文",
            MouseEventKind::Up(MouseButton::Left),
        );
        assert_eq!(panel.active(), Range::lines(1, 2));
        mouse(&mut panel, "Add note", down);
        panel.event(&Event::Paste("first".into()));
        mouse(&mut panel, "New line", down);
        panel.event(&Event::Paste("second".into()));
        assert_eq!(mouse(&mut panel, "Save", down), Action::None);
        assert!(panel
            .feedback()
            .contains("Lines 2-3\n> 中文原文\n> quoted\nNote: first\nsecond"));
        assert_eq!(mouse(&mut panel, "Preview", down), Action::None);
        assert_eq!(mouse(&mut panel, "Review send", down), Action::None);
        assert_eq!(mouse(&mut panel, "Back", down), Action::None);
        mouse(&mut panel, "Review send", down);
        let text = panel.feedback();
        assert_eq!(mouse(&mut panel, "y Send", down), Action::Send(text));
    }

    #[test]
    fn preview_cancel_conflict_and_confirm_preserve_user_edits_until_acknowledged() {
        let mut panel = Notes::answer("A", "a\nb");
        comment(&mut panel, "opinion");
        key(&mut panel, K::Char('p'));
        panel.event(&Event::Paste("manual\n".into()));
        let expected = format!("manual\n{}", panel.feedback());
        for code in [K::Enter, K::Esc, K::Esc] {
            assert_eq!(key(&mut panel, code), Action::None);
        }
        assert_eq!(key(&mut panel, K::Esc), Action::Close);
        panel.focus(1);
        comment(&mut panel, "extra");
        key(&mut panel, K::Char('p'));
        assert!(matches!(panel.mode, Mode::Conflict));
        key(&mut panel, K::Char('k'));
        assert_eq!(panel.draft.text, expected);
        assert_eq!(key(&mut panel, K::Enter), Action::None);
        assert_eq!(panel.event(&Event::Paste("y".into())), Action::None);
        assert_eq!(key(&mut panel, K::Enter), Action::None);
        assert_eq!(key(&mut panel, K::Char('y')), Action::Send(expected));
        panel.discard_draft();
        assert!(panel.feedback().is_empty() && panel.draft.text.is_empty());
    }

    #[test]
    fn git_hunk_and_file_never_include_the_other_side_of_the_index() {
        let mut snapshot = git::Snapshot {
            root: "repo".into(),
            target: "worktree".into(),
            comparison: "staged and unstaged".into(),
            lines: Vec::new(),
        };
        for (section, text) in [("Staged", "+retry"), ("Unstaged", "+debug")] {
            for (path, number, line) in [
                ("", None, format!("=== {section} ===")),
                ("a.rs", None, "diff --git a/a.rs b/a.rs".into()),
                ("a.rs", None, "@@ -1 +1 @@".into()),
                ("a.rs", Some(1), text.into()),
            ] {
                snapshot.lines.push(git::Row {
                    path: path.to_owned(),
                    number,
                    text: line,
                });
            }
        }
        let mut panel = Notes::diff(&snapshot);
        panel.focus(3);
        key(&mut panel, K::Char('h'));
        comment(&mut panel, "review this");
        assert!(panel.feedback().contains("a.rs:1 · Hunk · Staged"));
        assert!(!panel.feedback().contains("+debug"));
        panel.focus(7);
        key(&mut panel, K::Char('f'));
        comment(&mut panel, "remove");
        assert!(panel.feedback().contains("a.rs · File · Unstaged"));
        assert_eq!(panel.feedback().matches("+retry").count(), 1);
        panel.focus(3);
        key(&mut panel, K::Char(' '));
        key(&mut panel, K::End);
        assert_eq!(panel.active(), Range::lines(3, 3));
        let frame = screen(&panel, 80, 24).join("\n");
        assert!(frame.contains("Analyze") && frame.contains("Findings"));
        assert_eq!(key(&mut panel, K::Char('a')), Action::Analyze);
        assert_eq!(key(&mut panel, K::Char('g')), Action::Findings);
    }
}
