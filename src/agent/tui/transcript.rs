//! Structured conversation transcript.
//!
//! The old TUI kept a flat `Vec<(kind, String)>` and printed tool calls as one
//! line each. This module keeps *entries* — a question, an answer, a tool card
//! with its arguments/output/diff, a notice — and renders them into styled,
//! pre-wrapped rows. Tool cards can be expanded, diffs are coloured, assistant
//! markdown is rendered, and every rendered row remembers which entry it came
//! from (mouse hit-testing).
//!
//! Rendering is cached per `(revision, width, theme, details)`, so scrolling or
//! resizing costs one pass, not one per frame. Streamed assistant text stays
//! outside the cache and is rendered by the caller each frame.

use std::cell::{Cell, RefCell};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tools::checkpoint::TaskChanges;

use super::markdown;
use super::theme::{Theme, ThemeName};

/// At most this many entries are retained; old conversations fall off the top
/// so a marathon session cannot grow memory or redraw cost without bound.
pub const MAX_ENTRIES: usize = 800;
/// Rows an expanded tool card may print.
const CARD_ROWS_EXPANDED: usize = 240;
/// Rows a collapsed tool card prints.
const CARD_ROWS_COLLAPSED: usize = 2;
/// Rows an *erroring* tool card prints while collapsed.
const CARD_ROWS_ERROR: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Ok,
    Error,
}

/// Summary of one file modified during the session, aggregated from tool
/// cards for the workspace sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchedFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub state: ToolState,
}

#[derive(Debug, Clone)]
pub struct ToolCard {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub state: ToolState,
    pub output: String,
    pub diff: Option<String>,
    pub elapsed_ms: u64,
    /// User toggled this card (click or Ctrl+E).
    pub expanded: bool,
}

#[derive(Debug)]
enum Entry {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    Tool(ToolCard),
    Notice {
        level: Level,
        text: String,
    },
    TaskResult {
        level: Level,
        text: String,
        changes: TaskChanges,
        undone: bool,
    },
    Rule {
        label: String,
    },
}

impl Entry {
    /// Plain text used by transcript search.
    fn plain(&self) -> String {
        match self {
            Entry::User { text } | Entry::Assistant { text } => text.clone(),
            Entry::Tool(card) => {
                let mut s = format!("{} {}", card.name, card.summary);
                if !card.output.is_empty() {
                    s.push(' ');
                    s.push_str(&card.output);
                }
                if let Some(d) = &card.diff {
                    s.push(' ');
                    s.push_str(d);
                }
                s
            }
            Entry::Notice { text, .. } => text.clone(),
            Entry::TaskResult { text, changes, .. } => {
                format!("{text}\nReview changes: /diff task {}", changes.epoch)
            }
            Entry::Rule { label } => label.clone(),
        }
    }
}

/// One search hit in the transcript.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub entry: usize,
    pub preview: String,
}

struct CacheKey {
    rev: u64,
    width: u16,
    theme: ThemeName,
    ascii: bool,
    details: bool,
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.rev == other.rev
            && self.width == other.width
            && self.theme == other.theme
            && self.ascii == other.ascii
            && self.details == other.details
    }
}

/// Rendered rows for the frozen part of the transcript.
pub(crate) struct Rendered {
    pub lines: Vec<Line<'static>>,
    /// Entry index for each row (`usize::MAX` = none).
    pub owner: Vec<usize>,
    /// First rendered row of each entry.
    pub starts: Vec<usize>,
}

pub struct Transcript {
    entries: Vec<Entry>,
    /// Assistant text currently being streamed (not yet an entry).
    streaming: String,
    rev: Cell<u64>,
    details: Cell<bool>,
    cache: RefCell<Option<(CacheKey, Rendered)>>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            streaming: String::new(),
            rev: Cell::new(0),
            details: Cell::new(false),
            cache: RefCell::new(None),
        }
    }
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    fn bump(&self) {
        self.rev.set(self.rev.get().wrapping_add(1));
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Nothing has happened yet: only then does the body show the welcome
    /// panel instead of an empty column of blank rows.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.streaming.trim().is_empty()
    }

    pub fn details(&self) -> bool {
        self.details.get()
    }

    pub fn set_details(&self, on: bool) {
        if self.details.get() != on {
            self.details.set(on);
            self.bump();
        }
    }

    pub fn toggle_details(&self) -> bool {
        let next = !self.details.get();
        self.set_details(next);
        next
    }

    fn push_entry(&mut self, entry: Entry) {
        self.entries.push(entry);
        if self.entries.len() > MAX_ENTRIES {
            let excess = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(0..excess);
        }
        self.bump();
    }

    pub fn push_user(&mut self, text: impl Into<String>) {
        self.push_entry(Entry::User { text: text.into() });
    }

    pub fn push_assistant(&mut self, text: impl Into<String>) {
        self.push_entry(Entry::Assistant { text: text.into() });
    }

    pub(super) fn push_task_result(&mut self, level: Level, text: String, changes: TaskChanges) {
        self.push_entry(Entry::TaskResult {
            level,
            text,
            changes,
            undone: false,
        });
    }

    pub(super) fn task_result(&self, epoch: Option<u64>) -> Option<&TaskChanges> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::TaskResult { changes, .. }
                if epoch.is_none() || epoch == Some(changes.epoch) =>
            {
                Some(changes)
            }
            _ => None,
        })
    }

    pub(super) fn task_result_epoch_at(&self, index: usize) -> Option<u64> {
        match self.entries.get(index)? {
            Entry::TaskResult { changes, .. } => Some(changes.epoch),
            _ => None,
        }
    }

    pub(super) fn can_undo_task_result(&self, epoch: u64) -> bool {
        self.entries.iter().rev().any(|entry| {
            matches!(entry, Entry::TaskResult { changes, undone: false, .. } if changes.epoch == epoch)
        })
    }

    pub(super) fn mark_task_undone(&mut self, epoch: u64) {
        for entry in self.entries.iter_mut().rev() {
            if let Entry::TaskResult {
                changes, undone, ..
            } = entry
            {
                if changes.epoch == epoch {
                    *undone = true;
                    self.bump();
                    break;
                }
            }
        }
    }

    pub fn push_notice(&mut self, level: Level, text: impl Into<String>) {
        let text = text.into();
        // split multi-line notices so wrapping stays predictable
        for (i, line) in text.lines().enumerate() {
            if i > 0 && line.trim().is_empty() {
                continue;
            }
            self.push_entry(Entry::Notice {
                level,
                text: line.to_string(),
            });
        }
        if text.trim().is_empty() {
            self.bump();
        }
    }

    pub fn push_rule(&mut self, label: impl Into<String>) {
        self.push_entry(Entry::Rule {
            label: label.into(),
        });
    }

    /// A tool call started. If an identical pending card exists (same id) it is
    /// updated instead of duplicated.
    pub fn start_tool(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
        summary: impl Into<String>,
    ) {
        let id = id.into();
        if let Some(idx) = self.tool_index(&id) {
            if let Entry::Tool(card) = &mut self.entries[idx] {
                card.state = ToolState::Running;
                card.summary = summary.into();
                self.bump();
                return;
            }
        }
        self.push_entry(Entry::Tool(ToolCard {
            id,
            name: name.into(),
            summary: summary.into(),
            state: ToolState::Running,
            output: String::new(),
            diff: None,
            elapsed_ms: 0,
            expanded: false,
        }));
    }

    /// A tool call finished: fill in its card (match by id, else by the most
    /// recent still-running card of that name).
    #[allow(clippy::too_many_arguments)]
    pub fn finish_tool(
        &mut self,
        id: &str,
        name: &str,
        is_error: bool,
        output: impl Into<String>,
        diff: Option<String>,
        elapsed_ms: u64,
    ) {
        let idx = self.tool_index(id).or_else(|| {
            self.entries.iter().rposition(
                |e| matches!(e, Entry::Tool(c) if c.name == name && c.state == ToolState::Running),
            )
        });
        if let Some(idx) = idx {
            if let Entry::Tool(card) = &mut self.entries[idx] {
                card.state = if is_error {
                    ToolState::Error
                } else {
                    ToolState::Ok
                };
                card.output = output.into();
                card.diff = diff;
                card.elapsed_ms = elapsed_ms;
                self.bump();
                return;
            }
        }
        // no start observed (e.g. replayed events): append a finished card
        self.push_entry(Entry::Tool(ToolCard {
            id: id.to_string(),
            name: name.to_string(),
            summary: String::new(),
            state: if is_error {
                ToolState::Error
            } else {
                ToolState::Ok
            },
            output: output.into(),
            diff,
            elapsed_ms,
            expanded: false,
        }));
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| matches!(e, Entry::Tool(c) if c.id == id))
    }

    /// Flip one entry's expansion. Returns `Some(new_state)` when the entry was
    /// a tool card.
    pub fn toggle_entry(&mut self, idx: usize) -> Option<bool> {
        if let Some(Entry::Tool(card)) = self.entries.get_mut(idx) {
            card.expanded = !card.expanded;
            let state = card.expanded;
            self.bump();
            return Some(state);
        }
        None
    }

    /// A task ended abnormally: nothing will ever finish these cards, so stop
    /// showing them as spinning forever.
    pub fn abandon_running(&mut self, reason: &str) {
        let mut touched = false;
        for entry in &mut self.entries {
            if let Entry::Tool(card) = entry {
                if card.state == ToolState::Running {
                    card.state = ToolState::Error;
                    card.output = reason.to_string();
                    touched = true;
                }
            }
        }
        if touched {
            self.bump();
        }
    }

    pub fn append_delta(&mut self, text: &str) {
        self.streaming.push_str(text);
    }

    pub fn streaming(&self) -> &str {
        &self.streaming
    }

    /// Move streamed text into a permanent Assistant entry.
    pub fn flush_streaming(&mut self) -> bool {
        if self.streaming.trim().is_empty() {
            self.streaming.clear();
            return false;
        }
        let text = std::mem::take(&mut self.streaming);
        self.push_assistant(text);
        true
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.streaming.clear();
        self.bump();
    }

    /// Text of the newest assistant answer (for `/copy`).
    pub fn last_assistant(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|e| match e {
            Entry::Assistant { text } => Some(text.as_str()),
            _ => None,
        })
    }

    /// Index of the newest tool card (Ctrl+E expands it).
    pub fn last_tool(&self) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| matches!(e, Entry::Tool(_)))
    }

    /// Step a focus index to the next (`delta > 0`) or previous tool card.
    /// `None` when there is nothing to focus, or when the step would leave
    /// the transcript.
    pub fn step_focus(&self, from: Option<usize>, delta: isize) -> Option<usize> {
        // Indices stay `usize` throughout: the walk is expressed as
        // "advance" / "checked_sub(1)" rather than signed arithmetic that can
        // go negative, which keeps the loop honest on every backend.
        let n = self.entries.len();
        if n == 0 || delta == 0 {
            return None;
        }
        let actionable = |i: usize| matches!(self.entries.get(i), Some(Entry::Tool(_)));
        let forward = delta > 0;
        let mut idx: Option<usize> = match from {
            Some(i) if forward => Some(i + 1),
            Some(i) => i.checked_sub(1),
            None if forward => Some(0),
            None => Some(n.saturating_sub(1)),
        };
        while let Some(i) = idx {
            if i >= n {
                break;
            }
            if actionable(i) {
                return Some(i);
            }
            idx = if forward {
                Some(i + 1)
            } else {
                i.checked_sub(1)
            };
        }
        None
    }

    /// The `back`-th newest tool card that carries a unified diff:
    /// `(name, summary, diff)`. `/diff [n]` opens it in the viewer.
    pub fn diff_card(&self, back: usize) -> Option<(String, String, String)> {
        if back == 0 {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .filter_map(|e| match e {
                Entry::Tool(card) => card
                    .diff
                    .as_ref()
                    .map(|d| (card.name.clone(), card.summary.clone(), d.clone())),
                _ => None,
            })
            .nth(back - 1)
    }

    /// Whether the frozen transcript ends in a tool row. The streaming answer
    /// that follows a run of tools gets one blank row, exactly like a frozen
    /// assistant entry does.
    pub fn ends_with_tool(&self) -> bool {
        matches!(self.entries.last(), Some(Entry::Tool(_)))
    }

    /// Aggregate modified files and their net `+added`/`-removed` counts from
    /// file-writing/patching tool cards in chronological order of first touch.
    pub fn touched_files(&self) -> Vec<TouchedFile> {
        let mut out: Vec<TouchedFile> = Vec::new();
        for entry in &self.entries {
            let Entry::Tool(card) = entry else {
                continue;
            };
            let is_edit = card.diff.is_some()
                || matches!(
                    card.name.as_str(),
                    "write_file" | "edit_file" | "apply_patch"
                );
            if !is_edit {
                continue;
            }
            let path = card
                .summary
                .split_whitespace()
                .next()
                .unwrap_or(card.summary.as_str())
                .trim();
            if path.is_empty() {
                continue;
            }
            let (add, del) = card
                .diff
                .as_deref()
                .map(crate::diff::UnifiedDiff::counts)
                .unwrap_or((0, 0));
            if let Some(existing) = out.iter_mut().find(|f| f.path == path) {
                existing.added = existing.added.saturating_add(add);
                existing.removed = existing.removed.saturating_add(del);
                existing.state = card.state;
            } else {
                out.push(TouchedFile {
                    path: path.to_string(),
                    added: add,
                    removed: del,
                    state: card.state,
                });
            }
        }
        out
    }

    /// The `back`-th newest tool card's output (for `/copy tool [n]`). A card
    /// with only a diff falls back to the patch text.
    pub fn tool_output(&self, back: usize) -> Option<String> {
        if back == 0 {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .filter_map(|e| match e {
                Entry::Tool(card) => {
                    let text = if card.output.trim().is_empty() {
                        card.diff.clone().unwrap_or_default()
                    } else {
                        card.output.clone()
                    };
                    (!text.trim().is_empty()).then_some(text)
                }
                _ => None,
            })
            .nth(back - 1)
    }

    /// Whole transcript as plain text (tests, copy, debugging).
    pub fn plain_text(&self) -> String {
        let mut out = self
            .entries
            .iter()
            .map(Entry::plain)
            .collect::<Vec<_>>()
            .join("\n");
        if !self.streaming.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&self.streaming);
        }
        out
    }

    /// Plain text of one entry, for right-click copy / actions.
    pub fn entry_text(&self, idx: usize) -> Option<String> {
        self.entries.get(idx).map(Entry::plain)
    }

    /// The `back`-th newest fenced code block across assistant answers (for
    /// `/copy code [n]`). The language label is not part of the copied text.
    pub fn code_block(&self, back: usize) -> Option<String> {
        if back == 0 {
            return None;
        }
        let mut seen = 0usize;
        for entry in self.entries.iter().rev() {
            let Entry::Assistant { text } = entry else {
                continue;
            };
            let mut blocks = Vec::new();
            let mut current: Option<String> = None;
            for line in text.lines() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("```") {
                    if current.is_some() {
                        blocks.push(current.take().unwrap_or_default());
                    } else {
                        current = Some(String::new());
                    }
                } else if let Some(block) = current.as_mut() {
                    block.push_str(line);
                    block.push('\n');
                }
            }
            for block in blocks.iter().rev() {
                seen += 1;
                if seen == back {
                    return Some(block.trim_end().to_string());
                }
            }
        }
        None
    }

    /// Case-insensitive transcript search; one hit per matching entry.
    pub fn search(&self, needle: &str) -> Vec<SearchHit> {
        let needle = needle.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let lower = needle.to_lowercase();
        let mut hits = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            let plain = entry.plain();
            if !plain.to_lowercase().contains(&lower) {
                continue;
            }
            let preview = plain
                .lines()
                .find(|l| l.to_lowercase().contains(&lower))
                .unwrap_or("")
                .trim();
            hits.push(SearchHit {
                entry: i,
                preview: clip(preview, 100),
            });
        }
        if self.streaming.to_lowercase().contains(&lower) {
            // the streaming answer is not an entry; point at the last entry
            let entry = self.entries.len().saturating_sub(1);
            hits.push(SearchHit {
                entry,
                preview: clip(self.streaming.trim(), 100),
            });
        }
        hits
    }

    /// Render (with caching) the frozen transcript.
    pub(crate) fn rendered(&self, theme: Theme, width: u16) -> std::cell::Ref<'_, Rendered> {
        let key = CacheKey {
            rev: self.rev.get(),
            width,
            theme: theme.name,
            ascii: theme.glyphs.prompt == ">",
            details: self.details.get(),
        };
        let stale = self
            .cache
            .borrow()
            .as_ref()
            .map(|(k, _)| k != &key)
            .unwrap_or(true);
        if stale {
            let rendered = self.render_all(theme, width as usize);
            *self.cache.borrow_mut() = Some((key, rendered));
        }
        std::cell::Ref::map(self.cache.borrow(), |c| {
            &c.as_ref().expect("cache just filled").1
        })
    }

    fn render_all(&self, theme: Theme, width: usize) -> Rendered {
        let mut out: Vec<Line<'static>> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        let mut starts: Vec<usize> = Vec::with_capacity(self.entries.len());
        let details = self.details.get();
        for (idx, entry) in self.entries.iter().enumerate() {
            // A run of tool rows stacks like a list; the prose that follows it
            // gets the one blank row that separates the two.
            let after_tools = idx > 0
                && matches!(self.entries.get(idx - 1), Some(Entry::Tool(_)))
                && !matches!(entry, Entry::Tool(_));
            if after_tools {
                out.push(Line::default());
                owner.push(usize::MAX);
            }
            starts.push(out.len());
            let before = out.len();
            render_entry(entry, theme, width, details, &mut out);
            owner.extend(std::iter::repeat_n(idx, out.len() - before));
        }
        Rendered {
            lines: out,
            owner,
            starts,
        }
    }
}

/// Left margin before any transcript content (the rail/corner lives in it).
const GUTTER: usize = 2;
/// Padding between a turn's tint and its text.
const PAD: usize = 2;

/// Paint a turn's tint as whole rows.
///
/// `Paragraph` styles only the cells it writes, so a background set on the
/// text stops mid-row and looks torn. Each row is therefore: the page margin
/// (no tint) → one run that carries the tint from the band's left edge past
/// the text → the turn's own spans on top of it, with their foreground kept.
fn banded(lines: Vec<Line<'static>>, bg: Color, indent: usize, width: usize) -> Vec<Line<'static>> {
    let band_w = width.saturating_sub(indent);
    lines
        .into_iter()
        .map(|line| {
            // layout: page margin → full-width tint run → the row's own spans.
            // The tint run is exactly the row's width, so the bare row is a
            // clean bar and text sits on it from the left edge.
            let mut spans = Vec::with_capacity(line.spans.len() + 2);
            if indent > 0 {
                spans.push(Span::raw(" ".repeat(indent)));
            }
            spans.push(Span::styled(String::new(), Style::default().bg(bg)));
            spans.extend(line.spans.into_iter().map(|s| {
                let style = s.style.bg(bg);
                Span::styled(s.content, style)
            }));
            spans.push(Span::styled(
                " ".repeat(band_w.saturating_sub(row_width(&spans))),
                Style::default().bg(bg),
            ));
            Line::from(spans)
        })
        .collect()
}

fn row_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

fn wrap_budget(indent: usize, width: usize) -> usize {
    width.saturating_sub(indent).max(8)
}

fn render_entry(
    entry: &Entry,
    theme: Theme,
    width: usize,
    details: bool,
    out: &mut Vec<Line<'static>>,
) {
    // Everything hangs off one margin, so a turn's tint, a tool rail and the
    // assistant's prose all start on the same column — the transcript reads
    // as one column of thought, not three competing layouts. The card's
    // `╭` sits ON the margin (not left of it), so a card's head lines up
    // with the prose above it.
    let indent = GUTTER.min(width.saturating_sub(12)).saturating_sub(1);
    render_entry_at(entry, theme, width, details, indent, out);
}

fn render_entry_at(
    entry: &Entry,
    theme: Theme,
    width: usize,
    details: bool,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let inner = width.saturating_sub(indent);
    match entry {
        Entry::User { text } => {
            // A user turn is *input*: it gets a quiet tint, a left accent bar
            // and a prompt corner so it separates cleanly from prose.
            let bg = theme.surface(theme.user, 14);
            let budget = wrap_budget(indent + PAD, width);
            let mut rows: Vec<Line<'static>> = Vec::new();
            let lines: Vec<&str> = text.split('\n').collect();
            let bar = Span::styled(
                theme.glyphs.user_bar.to_string(),
                Style::default().fg(theme.user),
            );
            for (i, src) in lines.iter().enumerate() {
                let lead = if i == 0 {
                    vec![
                        bar.clone(),
                        Span::styled(" ", Style::default()),
                        Span::styled(
                            theme.glyphs.prompt.to_string(),
                            Style::default().fg(theme.user).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" ", Style::default()),
                    ]
                } else {
                    vec![bar.clone(), Span::styled("   ", Style::default())]
                };
                let cont = vec![bar.clone(), Span::styled("   ", Style::default())];
                rows.extend(wrap_plain(
                    src,
                    Style::default().fg(theme.text),
                    budget,
                    lead,
                    cont,
                ));
            }
            out.push(Line::from(Span::styled(
                " ".repeat(indent),
                Style::default(),
            )));
            out.extend(banded(rows, bg, indent, width));
            out.push(Line::from(Span::styled(
                " ".repeat(indent),
                Style::default(),
            )));
        }
        Entry::Assistant { text } => {
            let budget = wrap_budget(indent, width);
            let rendered = markdown::render(text, theme, budget);
            out.extend(rendered.into_iter().map(|line| {
                let mut spans = Vec::with_capacity(line.spans.len() + 1);
                if indent > 0 {
                    spans.push(Span::raw(" ".repeat(indent)));
                }
                spans.extend(line.spans);
                Line::from(spans)
            }));
        }
        Entry::Tool(card) => render_tool(card, theme, width, details, indent, out),
        Entry::Notice { level, text } | Entry::TaskResult { level, text, .. } => {
            let (mark, style) = match level {
                Level::Info => ("·", Style::default().fg(theme.dim)),
                Level::Success => (theme.glyphs.ok, Style::default().fg(theme.ok)),
                Level::Warn => ("!", Style::default().fg(theme.warn)),
                Level::Error => (theme.glyphs.err, Style::default().fg(theme.err)),
            };
            let prefix = vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(format!("{mark} "), style.add_modifier(Modifier::BOLD)),
            ];
            let cont = vec![Span::raw(" ".repeat(indent + 2))];
            out.extend(wrap_plain(
                text,
                style,
                wrap_budget(indent + 2, width),
                prefix,
                cont,
            ));
            if let Entry::TaskResult {
                changes, undone, ..
            } = entry
            {
                let action = if *undone {
                    "View reverted changes"
                } else {
                    "Review changes"
                };
                out.extend(wrap_plain(
                    &format!("{action} · /diff task {}", changes.epoch),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::UNDERLINED),
                    wrap_budget(indent + 2, width),
                    vec![Span::raw(" ".repeat(indent + 2))],
                    vec![Span::raw(" ".repeat(indent + 2))],
                ));
            }
        }
        Entry::Rule { label } => {
            // measure the label in columns, not bytes: a rule whose label has
            // a `·` or an em dash used to overflow the row and wrap
            let label_text = format!(" {} {label} ", theme.glyphs.diamond);
            let room = inner.saturating_sub(UnicodeWidthStr::width(label_text.as_str()));
            let side = room / 2;
            let bar_style = Style::default().fg(theme.border);
            out.push(Line::from(clip_spans(
                vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(theme.glyphs.hbar.repeat(side), bar_style),
                    Span::styled(
                        format!(" {} ", theme.glyphs.diamond),
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(format!("{label} "), Style::default().fg(theme.dim)),
                    Span::styled(theme.glyphs.hbar.repeat(room - side), bar_style),
                ],
                width,
            )));
        }
    }
}

fn render_tool(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    details: bool,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let (glyph, gstyle) = match card.state {
        ToolState::Running => (theme.spinner(0), Style::default().fg(theme.accent)),
        ToolState::Ok => (theme.glyphs.ok, Style::default().fg(theme.ok)),
        ToolState::Error => (theme.glyphs.err, Style::default().fg(theme.err)),
    };
    let expandable =
        card.state != ToolState::Running && (card.diff.is_some() || !card.output.is_empty());
    let expanded = details || card.expanded;
    // The head is ONE row of facts: fold marker, state, tool, what it acted
    // on, its effect. This is a tool call, not a document — the rows below it
    // are the excerpt, and they hang off the same margin as the prose.
    let mut head: Vec<Span<'static>> = vec![Span::raw(" ".repeat(indent))];
    if expandable {
        head.push(Span::styled(
            format!(
                "{} ",
                if card.expanded || details {
                    theme.glyphs.fold_open
                } else {
                    theme.glyphs.fold_closed
                }
            ),
            Style::default().fg(theme.border),
        ));
    } else {
        // keep the state glyph in one column whether or not there is a fold
        head.push(Span::raw("  "));
    }
    head.push(Span::styled(format!("{glyph} "), gstyle));
    head.push(Span::styled(
        card.name.clone(),
        Style::default().fg(theme.tool).add_modifier(Modifier::BOLD),
    ));
    if !card.summary.is_empty() {
        head.push(Span::styled(
            format!(" {}", card.summary),
            Style::default().fg(theme.text),
        ));
    }
    if let Some(diff) = &card.diff {
        let (add, del) = crate::diff::UnifiedDiff::counts(diff);
        if add > 0 {
            head.push(Span::styled(
                format!(" +{add}"),
                Style::default().fg(theme.add).add_modifier(Modifier::BOLD),
            ));
        }
        if del > 0 {
            head.push(Span::styled(
                format!(" −{del}"),
                Style::default().fg(theme.del).add_modifier(Modifier::BOLD),
            ));
        }
    }
    // Sub-100ms tools (most reads) would otherwise stamp "· 0.0s" on every
    // row: a duration that measures nothing is noise.
    if card.state != ToolState::Running && card.elapsed_ms >= 100 {
        head.push(Span::styled(
            format!(" · {:.1}s", card.elapsed_ms as f64 / 1000.0),
            Style::default().fg(theme.faint),
        ));
    }
    out.push(Line::from(clip_spans(head, width)));

    let limit = if expanded {
        CARD_ROWS_EXPANDED
    } else if card.state == ToolState::Error {
        CARD_ROWS_ERROR
    } else {
        CARD_ROWS_COLLAPSED
    };
    let rail_style = if theme.name == ThemeName::Mono {
        Style::default().add_modifier(Modifier::DIM)
    } else if card.state == ToolState::Error {
        Style::default().fg(theme.surface(theme.err, 65))
    } else {
        Style::default().fg(theme.border)
    };
    let rail_first = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("  {} ", theme.glyphs.tree_elbow), rail_style),
    ];
    let rail_cont = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("  {} ", theme.glyphs.vbar), rail_style),
    ];
    let body_indent = indent + 4;

    if let Some(diff) = &card.diff {
        let rows: Vec<&str> = diff.lines().collect();
        let mut shown = rows.len().min(limit);
        if rows.len() == shown + 1 {
            shown += 1;
        }
        for (i, line) in rows.iter().take(shown).enumerate() {
            let prefix = if i == 0 {
                rail_first.clone()
            } else {
                rail_cont.clone()
            };
            let style = theme.diff_row_style(line);
            out.push(diff_row(line, style, width, indent, body_indent, prefix));
        }
        if rows.len() > shown {
            out.push(more_rows(
                rows.len() - shown,
                theme,
                width,
                indent,
                rail_style,
            ));
        }
    } else if !card.output.trim().is_empty() {
        // Folded: the content. Expanded (`Ctrl+O`): the raw result, envelope
        // and all — that view is the receipt, not the summary.
        let rows: Vec<String> = if expanded {
            card.output.lines().map(str::to_string).collect()
        } else {
            output_preview(&card.output, card.state)
        };
        let base = if card.state == ToolState::Error {
            Style::default().fg(theme.err)
        } else {
            Style::default().fg(theme.dim)
        };
        let mut shown = rows.len().min(limit);
        // The overflow marker costs a row of its own, so when exactly one line
        // is hidden, showing it is free — and the row stops ending in "… 1 more".
        if rows.len() == shown + 1 {
            shown += 1;
        }
        for (i, line) in rows.iter().take(shown).enumerate() {
            let prefix = if i == 0 {
                rail_first.clone()
            } else {
                rail_cont.clone()
            };
            let mut wrapped = wrap_plain(
                line,
                base,
                width.saturating_sub(indent),
                prefix,
                rail_cont.clone(),
            );
            out.append(&mut wrapped);
        }
        if rows.len() > shown {
            out.push(more_rows(
                rows.len() - shown,
                theme,
                width,
                indent,
                rail_style,
            ));
        }
    } else if card.state == ToolState::Running {
        out.push(Line::from(vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(format!("  {} ", theme.glyphs.tree_elbow), rail_style),
            Span::styled(
                theme.glyphs.ellipsis.to_string(),
                Style::default().fg(theme.faint),
            ),
        ]));
    }
}

/// What a *folded* tool row is worth showing: the content, not the envelope.
///
/// `run_command` answers in a fixed shape — `exit code: N`, `--- stdout ---`,
/// the output, `--- stderr ---`, the errors, `--- end (ms) ---` — because the
/// model needs the sections labelled. A human reading two folded rows does not:
/// an empty section, its header, a zero exit code and the duration are noise,
/// and together they ate the whole preview (every folded `date /t` showed
/// "exit code: 0 / --- stdout --- / … 6 more lines" and never the date).
/// Anything that is not that envelope is passed through untouched.
fn output_preview(output: &str, state: ToolState) -> Vec<String> {
    let lines: Vec<&str> = output.lines().collect();
    let sectioned = lines.iter().any(|l| {
        let t = l.trim_end();
        t == "--- stdout ---" || t == "--- stderr ---"
    });
    if !sectioned {
        return lines.iter().map(|l| l.to_string()).collect();
    }
    let mut exit = None::<String>;
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;
    for line in lines {
        let t = line.trim_end();
        if let Some(rest) = t.strip_prefix("exit code: ") {
            exit = Some(rest.trim().to_string());
            continue;
        }
        if let Some(name) = t.strip_prefix("--- ").and_then(|r| r.strip_suffix(" ---")) {
            if let Some(open) = current.take() {
                sections.push(open);
            }
            if name.starts_with("end") {
                continue;
            }
            current = Some((name.to_string(), Vec::new()));
            continue;
        }
        match current.as_mut() {
            Some((_, body)) => body.push(line.to_string()),
            None => current = Some((String::new(), vec![line.to_string()])),
        }
    }
    if let Some(open) = current.take() {
        sections.push(open);
    }
    let mut rows: Vec<String> = Vec::new();
    if let Some(code) = exit.filter(|c| c != "0") {
        rows.push(format!("exit code: {code}"));
    }
    for (_, mut body) in sections {
        while body.first().is_some_and(|l| l.trim().is_empty()) {
            body.remove(0);
        }
        while body.last().is_some_and(|l| l.trim().is_empty()) {
            body.pop();
        }
        rows.extend(body);
    }
    if rows.is_empty() && state == ToolState::Error {
        rows.push("(no output)".to_string());
    }
    rows
}

fn more_rows(
    rest: usize,
    theme: Theme,
    width: usize,
    indent: usize,
    rail_style: Style,
) -> Line<'static> {
    // No key hint: it was repeated on every folded row, and the fold marker
    // already says there is more. `F1` and browse mode own the key list.
    let text = format!(
        "{} {} more line{}",
        theme.glyphs.ellipsis,
        rest,
        if rest == 1 { "" } else { "s" }
    );
    let spans = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("  {} ", theme.glyphs.block_end), rail_style),
        Span::styled(text, Style::default().fg(theme.faint)),
    ];
    Line::from(clip_spans(spans, width))
}

fn diff_row(
    line: &str,
    style: Style,
    width: usize,
    indent: usize,
    body_indent: usize,
    prefix: Vec<Span<'static>>,
) -> Line<'static> {
    let line = super::theme::sanitize_terminal(line);
    let inner = width.saturating_sub(body_indent + indent).max(4);
    let shown = if UnicodeWidthStr::width(line.as_str()) > inner {
        clip(&line, inner)
    } else {
        line
    };
    let mut spans = prefix;
    spans.push(Span::styled(shown, style));
    if style.bg.is_some() {
        let target = width.saturating_sub(indent);
        let used = spans_width(&spans);
        if used < target {
            spans.push(Span::styled(" ".repeat(target - used), style));
        }
    }
    Line::from(clip_spans(spans, width))
}

/// Wrap plain (non-markdown) text preserving line breaks and indentation.
/// Terminal control characters from command output are stripped so an ANSI
/// escape sequence can never corrupt the screen.
pub fn wrap_plain(
    text: &str,
    style: Style,
    width: usize,
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut first = true;
    for source in text.split('\n') {
        let prefix = if first {
            first_prefix.clone()
        } else {
            cont_prefix.clone()
        };
        first = false;
        let prefix_w = spans_width(&prefix);
        let avail = width.saturating_sub(prefix_w).max(4);
        let source = super::theme::sanitize_terminal(source);
        for (k, row) in wrap_chars(&source, avail).into_iter().enumerate() {
            let mut spans = if k == 0 {
                prefix.clone()
            } else {
                cont_prefix.clone()
            };
            spans.push(Span::styled(row, style));
            out.push(Line::from(spans));
        }
    }
    if out.is_empty() {
        out.push(Line::from(first_prefix));
    }
    out
}

/// Greedy char wrap that prefers breaking at a space.
fn wrap_chars(line: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let remaining = chars.len() - start;
        if remaining <= width {
            rows.push(chars[start..].iter().collect());
            break;
        }
        let hard = start + width;
        let end = (start..hard)
            .rev()
            .find(|&i| chars[i] == ' ')
            .unwrap_or(hard);
        let end = if end == start { hard } else { end };
        rows.push(chars[start..end].iter().collect());
        start = end;
        while start < chars.len() && chars[start] == ' ' {
            start += 1;
        }
        if start >= chars.len() {
            break;
        }
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

fn spans_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

/// Trim a span list to `width` display columns, adding `…` when clipped.
pub(super) fn clip_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut out = Vec::with_capacity(spans.len());
    let mut used = 0usize;
    for span in spans {
        if used >= width {
            break;
        }
        let mut text = String::new();
        let mut clipped = false;
        for ch in span.content.chars() {
            let cw = ch.width().unwrap_or(0);
            if used + cw > width {
                clipped = true;
                break;
            }
            text.push(ch);
            used += cw;
        }
        if clipped {
            if !text.is_empty() {
                if used < width {
                    text.push('…');
                }
                out.push(Span::styled(text, span.style));
            }
            break;
        }
        out.push(Span::styled(text, span.style));
    }
    out
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn user_and_assistant_render_markdown() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.push_user("hello **there**");
        t.push_assistant("## Answer\n\n- one\n- two");
        let r = t.rendered(theme, 60);
        let text = text_of(&r.lines);
        assert!(text.contains("hello **there**"), "got: {text}");
        assert!(text.contains("Answer"));
        assert!(text.contains("• one"));
    }

    #[test]
    fn user_turn_tint_fills_its_rows() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.push_user("a short question");
        let r = t.rendered(theme, 80);
        let bg = theme.surface(theme.user, 14);
        assert_ne!(bg, ratatui::style::Color::Reset, "dark theme tints");
        // every span of the turn's own row carries the tint, and the row ends
        // with a run that reaches the reading column's edge
        let row = r
            .lines
            .iter()
            .find(|l| {
                l.spans
                    .iter()
                    .any(|s| s.content.contains("a short question"))
            })
            .expect("the turn's row");
        let last = row.spans.last().expect("a tail run");
        assert!(
            last.content.chars().all(|c| c == ' '),
            "the tint is carried by a blank run: {last:?}"
        );
        assert_eq!(last.style.bg, Some(bg));
        assert!(
            row.spans.iter().any(|s| s.style.bg == Some(bg)),
            "the turn's row is tinted"
        );
    }

    #[test]
    fn tool_card_matches_start_and_end_by_id() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "read_file", "src/main.rs");
        t.start_tool("b", "search_files", "needle");
        t.finish_tool("a", "read_file", false, "1: fn main() {}", None, 12);
        t.finish_tool("b", "search_files", true, "no matches", None, 3);
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.contains("read_file src/main.rs"), "got: {text}");
        assert!(text.contains("search_files needle"));
        assert_eq!(text.matches("read_file").count(), 1);
    }

    #[test]
    fn tool_diffs_are_rendered_with_counts() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "write_file", "src/x.rs (10B)");
        t.finish_tool(
            "a",
            "write_file",
            false,
            "wrote 10 bytes",
            Some("@@ -1,2 +1,2 @@\n old\n-new\n+new2".to_string()),
            5,
        );
        let idx = t.entries.len() - 1;
        t.toggle_entry(idx);
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.contains("+1"), "added count: {text}");
        assert!(text.contains("−1"), "removed count: {text}");
        assert!(text.contains("-new"));
        assert!(text.contains("+new2"));
        assert!(r
            .lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.style.fg == Some(theme.add)));
    }

    #[test]
    fn cards_expand_and_collapse() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "cargo test");
        let output: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        t.finish_tool("a", "run_command", false, output, None, 1200);
        let collapsed = {
            let r = t.rendered(theme, 80);
            text_of(&r.lines).clone()
        };
        assert!(collapsed.contains("more lines"), "{collapsed}");
        assert!(
            !collapsed.contains("Ctrl+O"),
            "no key hint per row: {collapsed}"
        );
        // the fold marker is the card's affordance, drawn before the tool
        // name (inside the card's corner)
        assert!(collapsed.contains("▸ ✓ run_command"), "{collapsed}");
        assert!(!collapsed.contains("line 30"));
        let idx = t.entries.len() - 1;
        assert_eq!(t.toggle_entry(idx), Some(true));
        let expanded = {
            let r = t.rendered(theme, 80);
            text_of(&r.lines).clone()
        };
        assert!(expanded.contains("line 30"));
    }

    #[test]
    fn folded_rows_show_content_not_the_envelope() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "date /t");
        t.finish_tool(
            "a",
            "run_command",
            false,
            "exit code: 0\n--- stdout ---\n2026/10/22 星期四\n--- stderr ---\n\n--- end (120 ms) ---",
            None,
            120,
        );
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.contains("2026/10/22"), "{text}");
        assert!(!text.contains("--- stdout ---"), "{text}");
        assert!(!text.contains("--- stderr ---"), "{text}");
        assert!(
            !text.contains("exit code: 0"),
            "a zero exit code is noise: {text}"
        );
        assert!(!text.contains("--- end"), "{text}");
        assert!(!text.contains("more line"), "the whole result fits: {text}");
    }

    #[test]
    fn a_failed_command_keeps_its_code_and_stderr() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "false");
        t.finish_tool(
            "a",
            "run_command",
            true,
            "exit code: 1\n--- stdout ---\n\n--- stderr ---\nboom: not found\n--- end (5 ms) ---",
            None,
            5,
        );
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.contains("exit code: 1"), "{text}");
        assert!(text.contains("boom: not found"), "{text}");
        assert!(!text.contains("--- stdout ---"), "{text}");
    }

    #[test]
    fn consecutive_tool_rows_stack_and_prose_gets_the_blank() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        for i in 0..3 {
            t.start_tool(format!("t{i}"), "run_command", format!("cmd {i}"));
            t.finish_tool(&format!("t{i}"), "run_command", false, "ok", None, 5);
        }
        let rows = t.rendered(theme, 80).lines.len();
        assert_eq!(rows, 6, "three rows of head+output, no blanks");
        t.push_assistant("done");
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.ends_with("done"), "{text}");
        // the blank belongs to the prose that follows the run, not to each row
        assert_eq!(r.lines.len(), 8, "{text}");
        assert!(r.lines[6].spans.is_empty(), "blank separator: {text}");
    }

    #[test]
    fn a_tool_row_uses_tree_connector_and_rail() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "read_file", "a.txt");
        t.finish_tool("a", "read_file", false, "one\ntwo\nthree", None, 200);
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        // head + three content rows: the third line is shown because a marker
        // would have cost the same row
        assert_eq!(text.lines().count(), 4, "{text}");
        assert!(text.starts_with(" ▸ ✓ read_file a.txt"), "{text}");
        assert!(!text.contains('╭'), "no card frame: {text}");
        assert!(text.contains(theme.glyphs.tree_elbow), "elbow: {text}");
        assert!(text.contains(theme.glyphs.vbar), "guide rail: {text}");
        assert!(!text.contains("more line"), "{text}");

        // a genuinely longer result folds, and the marker counts the rest
        let mut long = Transcript::new();
        long.start_tool("a", "run_command", "x");
        long.finish_tool("a", "run_command", false, "l1\nl2\nl3\nl4\nl5", None, 5);
        let r = long.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.contains("… 3 more lines"), "{text}");
        assert!(
            !text.contains("Ctrl+O"),
            "the key is not repeated per row: {text}"
        );
    }

    #[test]
    fn details_toggle_expands_everything() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "x");
        let output: String = (1..=20).map(|i| format!("row {i}\n")).collect();
        t.finish_tool("a", "run_command", false, output, None, 10);
        t.set_details(true);
        let r = t.rendered(theme, 80);
        assert!(text_of(&r.lines).contains("row 20"));
    }

    #[test]
    fn streaming_flushes_into_an_assistant_entry() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.append_delta("hel");
        t.append_delta("lo");
        assert_eq!(t.streaming(), "hello");
        assert!(t.flush_streaming());
        assert!(t.streaming().is_empty());
        {
            let r = t.rendered(theme, 40);
            assert_eq!(text_of(&r.lines).trim(), "hello");
        }
        assert!(!t.flush_streaming());
    }

    #[test]
    fn owner_map_points_rows_at_entries() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.push_user("question");
        t.push_assistant("answer");
        let r = t.rendered(theme, 40);
        assert_eq!(r.owner.len(), r.lines.len());
        assert_eq!(r.owner[0], 0);
        assert_eq!(r.owner[1], 0, "blank row belongs to the user entry");
        assert!(r.owner.contains(&1));
        assert_eq!(r.starts.len(), 2);
    }

    #[test]
    fn entries_are_capped() {
        let mut t = Transcript::new();
        for i in 0..(MAX_ENTRIES + 20) {
            t.push_notice(Level::Info, format!("n{i}"));
        }
        assert_eq!(t.len(), MAX_ENTRIES);
    }

    #[test]
    fn search_finds_entries_and_previews() {
        let mut t = Transcript::new();
        t.push_user("find the needle here");
        t.push_assistant("nothing");
        t.start_tool("a", "read_file", "src/needle.rs");
        let hits = t.search("NEEDLE");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].entry, 0);
        assert!(hits[0].preview.to_lowercase().contains("needle"));
        assert!(t.search("  ").is_empty());
    }

    #[test]
    fn abandoned_running_cards_stop_spinning() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "cargo test");
        t.abandon_running("(interrupted)");
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.contains("(interrupted)"), "got: {text}");
    }

    #[test]
    fn control_bytes_are_stripped_from_tool_output() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "printf");
        t.finish_tool(
            "a",
            "run_command",
            false,
            "\u{1b}[31mred\u{1b}[0m\ttext\nnext".to_string(),
            None,
            1,
        );
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(!text.contains('\u{1b}'), "escape leaked: {text:?}");
        assert!(text.contains("red"));
        assert!(text.contains("text"));
    }

    #[test]
    fn code_blocks_are_copied_newest_first() {
        let mut t = Transcript::new();
        t.push_assistant("before\n```rust\nfn a() {}\n```\nmiddle\n```python\nx = 1\n```\nafter");
        assert_eq!(t.code_block(1).as_deref(), Some("x = 1"));
        assert_eq!(t.code_block(2).as_deref(), Some("fn a() {}"));
        assert!(t.code_block(3).is_none());

        t.push_assistant("```\nsecond answer\n```");
        assert_eq!(t.code_block(1).as_deref(), Some("second answer"));
        assert_eq!(t.code_block(2).as_deref(), Some("x = 1"));
        assert!(t.code_block(0).is_none());
    }

    #[test]
    fn entry_text_exposes_one_row_for_copy() {
        let mut t = Transcript::new();
        t.push_user("question");
        t.start_tool("a", "read_file", "src/main.rs");
        t.finish_tool("a", "read_file", false, "file body", None, 1);
        assert_eq!(t.entry_text(0).as_deref(), Some("question"));
        let tool = t.entry_text(1).expect("tool entry");
        assert!(
            tool.contains("read_file") && tool.contains("file body"),
            "{tool}"
        );
        assert!(t.entry_text(99).is_none());
    }

    #[test]
    fn last_assistant_returns_the_latest_answer() {
        let mut t = Transcript::new();
        assert!(t.last_assistant().is_none());
        t.push_assistant("one");
        t.push_assistant("two");
        assert_eq!(t.last_assistant(), Some("two"));
    }

    #[test]
    fn copy_targets_walk_back_through_tool_cards() {
        let mut t = Transcript::new();
        assert!(t.tool_output(1).is_none());
        t.start_tool("a", "run_command", "cargo test");
        t.finish_tool("a", "run_command", false, "ok output", None, 1);
        t.start_tool("b", "write_file", "src/x.rs");
        t.finish_tool(
            "b",
            "write_file",
            false,
            "",
            Some("@@ -1 +1 @@\n-a\n+b".into()),
            1,
        );

        assert_eq!(t.tool_output(1).as_deref(), Some("@@ -1 +1 @@\n-a\n+b"));
        assert_eq!(t.tool_output(2).as_deref(), Some("ok output"));
        assert!(t.tool_output(3).is_none());
        assert!(t.tool_output(0).is_none());
        assert_eq!(
            t.diff_card(1).map(|(n, _, _)| n).as_deref(),
            Some("write_file")
        );
        assert!(t.diff_card(2).is_none());
    }

    #[test]
    fn long_output_wraps_within_width() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "read_file", "a.txt");
        t.finish_tool("a", "read_file", false, "x".repeat(200), None, 1);
        let r = t.rendered(theme, 40);
        for line in &r.lines {
            let w: usize = line
                .spans
                .iter()
                .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert!(w <= 40, "row too wide ({w}): {line:?}");
        }
    }

    #[test]
    fn errors_show_more_rows_while_collapsed() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "false");
        let output: String = (1..=12).map(|i| format!("err {i}\n")).collect();
        t.finish_tool("a", "run_command", true, output, None, 4);
        let r = t.rendered(theme, 80);
        let text = text_of(&r.lines);
        assert!(text.contains("err 6"), "errors show 6 rows: {text}");
        assert!(!text.contains("err 7"));
    }

    #[test]
    fn touched_files_aggregates_diffs_from_tool_cards() {
        let mut t = Transcript::new();
        t.start_tool("r1", "read_file", "src/lib.rs");
        t.finish_tool("r1", "read_file", false, "ok", None, 5);
        t.start_tool("w1", "write_file", "src/a.rs (20B)");
        t.finish_tool(
            "w1",
            "write_file",
            false,
            "wrote",
            Some("@@ -1,2 +1,3 @@\n ctx\n-old\n+new1\n+new2".into()),
            10,
        );
        t.start_tool("p1", "apply_patch", "src/a.rs");
        t.finish_tool(
            "p1",
            "apply_patch",
            false,
            "patched",
            Some("@@ -10 +10 @@\n-stale\n+fresh".into()),
            8,
        );
        t.start_tool("e1", "edit_file", "src/b.rs");
        t.finish_tool("e1", "edit_file", true, "conflict", None, 4);

        let files = t.touched_files();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!((files[0].added, files[0].removed), (3, 2));
        assert_eq!(files[0].state, ToolState::Ok);
        assert_eq!(files[1].path, "src/b.rs");
        assert_eq!(files[1].state, ToolState::Error);
    }
}
