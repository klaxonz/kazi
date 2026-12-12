//! Structured conversation transcript.
//!
//! The old TUI kept a flat `Vec<(kind, String)>` and printed tool calls as one
//! line each. This module keeps *entries* — a question, an answer, a tool card
//! with its arguments/output/diff, a notice — and renders them into styled,
//! pre-wrapped rows. Tool cards can be expanded, diffs are coloured, assistant
//! markdown is rendered, and every rendered row remembers which entry it came
//! from (mouse hit-testing).
//!
//! Layout is windowed: each entry's height is measured once per revision and
//! cached, while styled rows are rendered only for the entries in the visible
//! window (plus a small slack) and dropped when the window moves away. A new
//! turn therefore costs one entry, not the whole history. Streamed assistant
//! text stays outside this cache and is rendered by the caller each frame.

use std::cell::{Cell, RefCell};

use crate::tools::checkpoint::TaskChanges;

mod receipt;
mod render;
#[cfg(test)]
mod tests;
mod text;
mod tool;

#[cfg(test)]
use render::CacheKey;
use render::{Layout, LineCache};
use text::clip;

pub(super) use receipt::{TaskAudit, TaskCheck, TaskReceipt, TaskStatus};
pub(super) use render::answer_lines;
#[cfg(test)]
pub(crate) use render::Rendered;
pub(super) use text::clip_spans;
pub use text::wrap_plain;
pub(super) use tool::label as tool_label;

/// At most this many entries are retained; old conversations fall off the top
/// so a marathon session cannot grow memory or redraw cost without bound.
pub const MAX_ENTRIES: usize = 800;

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
    pub result: Option<usize>,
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
}

impl ToolCard {
    pub(super) fn has_result(&self) -> bool {
        self.state != ToolState::Running && (self.diff.is_some() || !self.output.trim().is_empty())
    }
}

#[derive(Debug)]
enum Entry {
    User { text: String },
    Assistant { text: String },
    Tool(ToolCard),
    Notice { level: Level, text: String },
    TaskReceipt(TaskReceipt),
    Rule { label: String },
}

impl Entry {
    fn task_receipt(&self) -> Option<&TaskReceipt> {
        match self {
            Self::TaskReceipt(receipt) => Some(receipt),
            _ => None,
        }
    }

    fn is_visible(&self) -> bool {
        match self {
            Self::TaskReceipt(receipt) => receipt.show_inline(),
            _ => true,
        }
    }

    fn is_interactable(&self) -> bool {
        match self {
            Self::Tool(card) => card.has_result(),
            Self::TaskReceipt(receipt) => receipt.show_inline(),
            _ => false,
        }
    }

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
            Entry::TaskReceipt(receipt) => receipt.plain(),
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

pub struct Transcript {
    entries: Vec<Entry>,
    // Older and resumed receipts are addressable via /task without adding
    // synthetic rows to the replayed conversation.
    archived: std::collections::VecDeque<TaskReceipt>,
    /// Per-entry revision. A cached row height (and its rendered lines) stays
    /// valid until this moves, so appending a turn never re-renders history.
    stamps: Vec<u64>,
    next_stamp: u64,
    appended: usize,
    /// Assistant text currently being streamed (not yet an entry).
    streaming: String,
    rev: Cell<u64>,
    details: Cell<bool>,
    /// Full materialisation cache for `rendered` (tests, one-shot copies).
    #[cfg(test)]
    cache: RefCell<Option<(CacheKey, Rendered)>>,
    /// Windowed layout: heights and styled rows are measured on demand for the
    /// viewport and a little slack above/below it, never for the whole history.
    layout: RefCell<Option<Layout>>,
    lines: RefCell<LineCache>,
    /// Newest entry that reads the "latest task" rendering; `None` in the cell
    /// means "not computed", the dirty flag makes recomputation explicit.
    latest_cache: Cell<Option<usize>>,
    latest_dirty: Cell<bool>,
    #[cfg(test)]
    renders: Cell<usize>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            archived: Default::default(),
            stamps: Vec::new(),
            next_stamp: 0,
            appended: 0,
            streaming: String::new(),
            rev: Cell::new(0),
            details: Cell::new(false),
            #[cfg(test)]
            cache: RefCell::new(None),
            layout: RefCell::new(None),
            lines: RefCell::new(LineCache::default()),
            latest_cache: Cell::new(None),
            latest_dirty: Cell::new(true),
            #[cfg(test)]
            renders: Cell::new(0),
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

    fn alloc_stamp(&mut self) -> u64 {
        self.next_stamp = self.next_stamp.wrapping_add(1);
        self.next_stamp
    }

    /// Drop the measured layout and every cached rendered row.
    fn invalidate_layout(&self) {
        *self.layout.borrow_mut() = None;
        self.lines.borrow_mut().clear();
        self.latest_dirty.set(true);
    }

    fn latest_index(&self) -> Option<usize> {
        if self.latest_dirty.get() {
            let latest = self
                .entries
                .iter()
                .rposition(|entry| matches!(entry, Entry::TaskReceipt(_) | Entry::User { .. }));
            self.latest_cache.set(latest);
            self.latest_dirty.set(false);
        }
        self.latest_cache.get()
    }

    fn note_render(&self) {
        #[cfg(test)]
        self.renders.set(self.renders.get().wrapping_add(1));
    }

    #[cfg(test)]
    pub(in crate::agent::tui) fn entry_renders(&self) -> usize {
        self.renders.get()
    }

    #[cfg(test)]
    pub(in crate::agent::tui) fn reset_entry_renders(&self) {
        self.renders.set(0);
    }

    pub(super) fn entries_len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Nothing has happened yet: only then does the body show the welcome
    /// panel instead of an empty column of blank rows.
    pub fn is_empty(&self) -> bool {
        !self.entries.iter().any(Entry::is_visible) && self.streaming.trim().is_empty()
    }

    pub(super) fn appended(&self) -> usize {
        self.appended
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

    fn push_entry(&mut self, entry: Entry) {
        self.appended = self.appended.saturating_add(1);
        let newest = matches!(entry, Entry::User { .. } | Entry::TaskReceipt(_));
        self.entries.push(entry);
        let stamp = self.alloc_stamp();
        self.stamps.push(stamp);
        if newest {
            self.latest_cache.set(Some(self.entries.len() - 1));
            self.latest_dirty.set(false);
        }
        if self.entries.len() > MAX_ENTRIES {
            let excess = self.entries.len() - MAX_ENTRIES;
            self.archive_entries(excess);
            self.stamps.drain(0..excess);
            self.invalidate_layout();
        }
        self.bump();
    }

    pub fn push_user(&mut self, text: impl Into<String>) {
        self.push_entry(Entry::User { text: text.into() });
    }

    pub fn push_assistant(&mut self, text: impl Into<String>) {
        self.push_entry(Entry::Assistant { text: text.into() });
    }

    pub(super) fn push_task_receipt(&mut self, receipt: TaskReceipt) {
        self.push_entry(Entry::TaskReceipt(receipt));
    }

    pub(super) fn task_receipt_at(&self, index: usize) -> Option<&TaskReceipt> {
        self.entries.get(index)?.task_receipt()
    }

    pub(super) fn task_receipt(&self, id: u64) -> Option<&TaskReceipt> {
        self.task_receipts().find(|receipt| receipt.id == id)
    }

    pub(super) fn last_task_receipt(&self) -> Option<&TaskReceipt> {
        self.task_receipts().next()
    }

    pub(super) fn task_receipts(&self) -> impl Iterator<Item = &TaskReceipt> {
        self.entries
            .iter()
            .rev()
            .filter_map(Entry::task_receipt)
            .chain(self.archived.iter().rev())
    }

    fn archive_entries(&mut self, count: usize) {
        for entry in self.entries.drain(..count) {
            if let Entry::TaskReceipt(receipt) = entry {
                self.archived.push_back(receipt);
                if self.archived.len() > MAX_ENTRIES {
                    self.archived.pop_front();
                }
            }
        }
    }

    pub(super) fn restore_tasks(&mut self, receipts: std::collections::VecDeque<TaskReceipt>) {
        self.archived = receipts;
    }

    pub(super) fn clear_view(&mut self) {
        self.archive_entries(self.entries.len());
        self.stamps.clear();
        self.streaming.clear();
        self.invalidate_layout();
        self.bump();
    }

    pub(super) fn task_result(&self, epoch: Option<u64>) -> Option<&TaskChanges> {
        self.task_receipt_for_epoch(epoch)?.changes.as_ref()
    }

    pub(super) fn task_receipt_for_epoch(&self, epoch: Option<u64>) -> Option<&TaskReceipt> {
        self.task_receipts().find(|receipt| {
            receipt
                .changes
                .as_ref()
                .is_some_and(|changes| epoch.is_none_or(|epoch| changes.epoch == epoch))
        })
    }

    pub(super) fn task_result_epoch_at(&self, index: usize) -> Option<u64> {
        Some(self.task_receipt_at(index)?.changes.as_ref()?.epoch)
    }

    pub(super) fn can_undo_task_result(&self, epoch: u64) -> bool {
        self.task_receipts().any(|receipt| {
            !receipt.undone
                && receipt
                    .changes
                    .as_ref()
                    .is_some_and(|changes| changes.epoch == epoch && !changes.historical())
        })
    }

    pub(super) fn mark_task_undone(&mut self, epoch: u64) {
        let index = (0..self.entries.len())
            .rev()
            .find(|&index| self.task_result_epoch_at(index) == Some(epoch));
        if let Some(index) = index {
            if let Entry::TaskReceipt(receipt) = &mut self.entries[index] {
                receipt.undone = true;
                self.stamps[index] = self.alloc_stamp();
                self.bump();
            }
        } else if let Some(receipt) = self
            .archived
            .iter_mut()
            .rev()
            .find(|r| r.changes.as_ref().is_some_and(|c| c.epoch == epoch))
        {
            receipt.undone = true;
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
                card.output.clear();
                card.diff = None;
                card.elapsed_ms = 0;
                self.stamps[idx] = self.alloc_stamp();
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
                self.stamps[idx] = self.alloc_stamp();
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
        }));
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| matches!(e, Entry::Tool(c) if c.id == id))
    }

    pub(super) fn tool_at(&self, index: usize) -> Option<&ToolCard> {
        match self.entries.get(index)? {
            Entry::Tool(card) if card.has_result() => Some(card),
            _ => None,
        }
    }

    /// A task ended abnormally: nothing will ever finish these cards, so stop
    /// showing them as spinning forever.
    pub fn abandon_running(&mut self, reason: &str) {
        let mut touched = false;
        for index in 0..self.entries.len() {
            let changed = match &mut self.entries[index] {
                Entry::Tool(card) if card.state == ToolState::Running => {
                    card.state = ToolState::Error;
                    card.output = reason.to_string();
                    true
                }
                _ => false,
            };
            if changed {
                self.stamps[index] = self.alloc_stamp();
                touched = true;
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
        self.archived.clear();
        self.stamps.clear();
        self.streaming.clear();
        self.invalidate_layout();
        self.bump();
    }

    /// Text of the newest assistant answer (for `/copy`).
    pub fn last_assistant(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|e| match e {
            Entry::Assistant { text } => Some(text.as_str()),
            _ => None,
        })
    }

    /// Index of the newest tool card with a result (Ctrl+E opens it).
    pub fn last_tool(&self) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::Tool(card) if card.has_result()))
    }

    /// Index of the newest tool card or task receipt for transcript browsing.
    pub(super) fn last_interactable(&self) -> Option<usize> {
        self.entries.iter().rposition(Entry::is_interactable)
    }

    /// Step to the next (`delta > 0`) or previous tool card or task receipt.
    pub fn step_focus(&self, from: Option<usize>, delta: isize) -> Option<usize> {
        if delta > 0 {
            let start = from.map_or(0, |index| index.saturating_add(1));
            self.entries
                .get(start..)?
                .iter()
                .position(Entry::is_interactable)
                .map(|offset| start + offset)
        } else if delta < 0 {
            self.entries
                .get(..from.unwrap_or(self.entries.len()))?
                .iter()
                .rposition(Entry::is_interactable)
        } else {
            None
        }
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
        matches!(
            self.entries.iter().rev().find(|entry| entry.is_visible()),
            Some(Entry::Tool(_))
        )
    }

    /// Aggregate modified files and their net `+added`/`-removed` counts from
    /// file-writing/patching tool cards in chronological order of first touch.
    pub fn touched_files(&self) -> Vec<TouchedFile> {
        let mut out: Vec<TouchedFile> = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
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
            let summary = card.summary.trim();
            let path = match summary.rsplit_once(" (") {
                Some((path, suffix)) if suffix.ends_with("B)") || suffix.ends_with(" lines)") => {
                    path
                }
                _ => summary,
            };
            if path.is_empty() {
                continue;
            }
            let (add, del) = card
                .diff
                .as_deref()
                .map(crate::diff::UnifiedDiff::counts)
                .unwrap_or((0, 0));
            let result = card.has_result().then_some(index);
            if let Some(existing) = out.iter_mut().find(|f| f.path == path) {
                existing.added = existing.added.saturating_add(add);
                existing.removed = existing.removed.saturating_add(del);
                existing.state = card.state;
                existing.result = result;
            } else {
                out.push(TouchedFile {
                    path: path.to_string(),
                    added: add,
                    removed: del,
                    state: card.state,
                    result,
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
            .filter(|entry| entry.is_visible())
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
            if !entry.is_visible() {
                continue;
            }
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
}
