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
//! turn therefore costs one entry, not the whole history. The live reply has
//! its own layout, reused between deltas while the reader scrolls.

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

pub(super) use receipt::{TaskAudit, TaskCheck, TaskReceipt, TaskStatus};
pub(super) use render::Anchor;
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
    /// A producer-supplied one-line result digest for the conversation view.
    /// It is deliberately separate from the full output, which belongs in the
    /// reader and should never be used to guess a title after the fact.
    pub preview: String,
    pub state: ToolState,
    pub output: String,
    /// Ephemeral foreground command preview. Never searchable or copyable
    /// as a result, and dropped when the real ToolEnd arrives.
    live_tail: String,
    pub diff: Option<String>,
    pub elapsed_ms: u64,
    /// Whether the run of consecutive cards starting here is folded. Ignored
    /// for a lone card, so a single tool keeps its own row.
    folded: bool,
    /// Show this call's wrapped output in place of its compact summary excerpt.
    expanded: bool,
}

impl ToolCard {
    pub(super) fn has_result(&self) -> bool {
        self.state != ToolState::Running && (self.diff.is_some() || !self.output.trim().is_empty())
    }
}

/// What a finished (or still running) tool row actually reported. `ToolState`
/// only records error-or-not; denial, cancellation and "not started" come back
/// as error cards with a distinctive result text, and the group summary must
/// keep those apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolOutcome {
    Running,
    Done,
    Failed,
    Denied,
    Cancelled,
    NotStarted,
}

impl ToolOutcome {
    fn of(card: &ToolCard) -> Self {
        if card.state == ToolState::Running {
            return Self::Running;
        }
        if card.state == ToolState::Ok {
            return Self::Done;
        }
        // Only the engine's result prefix carries a verdict. A command's
        // stderr can mention cancellation or denial for unrelated reasons.
        let text = card.output.trim_start();
        if text.starts_with("not started") {
            Self::NotStarted
        } else if text.starts_with("the user declined") || text.starts_with("rejected by the user")
        {
            Self::Denied
        } else if text.starts_with("cancelled")
            || text.starts_with("(interrupted before the tool finished)")
        {
            Self::Cancelled
        } else {
            Self::Failed
        }
    }

    fn is_failure(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Denied | Self::Cancelled | Self::NotStarted
        )
    }

    fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "ok",
            Self::Failed => "failed",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
            Self::NotStarted => "not started",
        }
    }
}

/// How one entry in a run of consecutive tool cards is drawn. Collapsing is a
/// view over the entries: every card keeps its own index, so `tool_at`,
/// `diff_card`, `tool_output`, `touched_files` and search keep pointing at the
/// individual call even when the group is folded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolView {
    /// A lone card, or one card inside an opened group.
    Card,
    /// The first card of a group. Folded, it renders one summary row; opened,
    /// the same row heads the individual cards below it.
    GroupHead { folded: bool },
    /// An actionable one-line row for a failure inside a folded group.
    GroupFailure,
    /// A card folded away behind its group header.
    Hidden,
}

/// Counts and totals for the summary row of one tool group.
#[derive(Debug, Default)]
pub(super) struct GroupSummary<'a> {
    pub total: usize,
    pub running: usize,
    pub done: usize,
    pub failed: usize,
    pub reads: usize,
    pub searches: usize,
    pub fetches: usize,
    pub commands: usize,
    pub edits: usize,
    pub delegates: usize,
    pub other: usize,
    pub files: usize,
    pub elapsed_ms: u64,
    /// Prefer an active process over calls still waiting for a slot.
    pub current: Option<&'a ToolCard>,
    /// Running calls other than `current`.
    pub parallel: usize,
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
    /// Monotonic entry number, including any evicted prefix. The live
    /// answer owns the next number before and after it is committed.
    pub entry: usize,
    pub preview: String,
}

/// Path a file-changing card touched, with the size/line suffix removed.
fn edited_path(card: &ToolCard) -> Option<&str> {
    let is_edit = card.diff.is_some()
        || matches!(
            card.name.as_str(),
            "write_file" | "edit_file" | "apply_patch"
        );
    if !is_edit {
        return None;
    }
    let summary = card.summary.trim();
    let path = match summary.rsplit_once(" (") {
        Some((path, suffix)) if suffix.ends_with("B)") || suffix.ends_with(" lines)") => path,
        _ => summary,
    };
    (!path.is_empty()).then_some(path)
}

pub struct Transcript {
    entries: Vec<Entry>,
    /// For each tool entry, the index where its consecutive run starts. Every
    /// member carries the same value, so a run is found without scanning the
    /// whole group while the viewport moves through it.
    run_starts: Vec<usize>,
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
    live: RefCell<Option<render::LiveRows>>,
    last_flush: Option<usize>,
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
            run_starts: Vec::new(),
            archived: Default::default(),
            stamps: Vec::new(),
            next_stamp: 0,
            appended: 0,
            streaming: String::new(),
            live: RefCell::default(),
            last_flush: None,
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
        let run_start = if matches!(&entry, Entry::Tool(_)) {
            match self.entries.last() {
                Some(Entry::Tool(_)) => self
                    .run_starts
                    .last()
                    .copied()
                    .unwrap_or(self.entries.len()),
                _ => self.entries.len(),
            }
        } else {
            self.entries.len()
        };
        self.entries.push(entry);
        self.run_starts.push(run_start);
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
            self.run_starts.drain(0..excess);
            // Run starts are absolute indices. After a trim the surviving
            // cards may belong to a run whose head fell off, so re-anchor
            // each surviving run once; the bounded history keeps this cheap.
            let mut run = 0usize;
            for index in 0..self.entries.len() {
                if matches!(self.entries[index], Entry::Tool(_)) {
                    if index == 0 || !matches!(self.entries[index - 1], Entry::Tool(_)) {
                        run = index;
                    }
                    self.run_starts[index] = run;
                } else {
                    self.run_starts[index] = index;
                }
            }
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
        self.live.get_mut().take();
        self.stamps.clear();
        self.run_starts.clear();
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
                card.preview.clear();
                card.output.clear();
                card.live_tail.clear();
                card.diff = None;
                card.elapsed_ms = 0;
                self.touch_tool_run(idx);
                self.bump();
                return;
            }
        }
        self.push_entry(Entry::Tool(ToolCard {
            id,
            name: name.into(),
            summary: summary.into(),
            preview: String::new(),
            state: ToolState::Running,
            output: String::new(),
            live_tail: String::new(),
            diff: None,
            elapsed_ms: 0,
            folded: true,
            expanded: false,
        }));
        // The previous single card may now be the group header.
        self.touch_tool_run(self.entries.len() - 1);
    }

    pub(super) fn command_progress(&mut self, id: &str, seconds: u64, tail: &str) {
        let Some(index) = self.tool_index(id) else {
            return;
        };
        let Entry::Tool(card) = &mut self.entries[index] else {
            return;
        };
        let ms = seconds.saturating_mul(1000);
        if card.name != "run_command" || (card.elapsed_ms == ms && card.live_tail == tail) {
            return;
        }
        card.elapsed_ms = ms;
        tail.clone_into(&mut card.live_tail);
        self.touch_tool_run(index);
        self.bump();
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
        let output = output.into();
        let preview = output.lines().next().unwrap_or_default().to_owned();
        self.finish_tool_with_preview(id, name, is_error, preview, output, diff, elapsed_ms);
    }

    pub(super) fn finish_tool_with_preview(
        &mut self,
        id: &str,
        name: &str,
        is_error: bool,
        preview: impl Into<String>,
        output: impl Into<String>,
        diff: Option<String>,
        elapsed_ms: u64,
    ) {
        let preview = preview.into();
        let output = output.into();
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
                card.preview = preview;
                card.output = output;
                card.live_tail = String::new();
                card.diff = diff;
                card.elapsed_ms = elapsed_ms;
                self.touch_tool_run(idx);
                self.bump();
                return;
            }
        }
        // no start observed (e.g. replayed events): append a finished card
        self.push_entry(Entry::Tool(ToolCard {
            id: id.to_string(),
            name: name.to_string(),
            summary: String::new(),
            preview,
            state: if is_error {
                ToolState::Error
            } else {
                ToolState::Ok
            },
            output: output.into(),
            live_tail: String::new(),
            diff,
            elapsed_ms,
            folded: true,
            expanded: false,
        }));
        self.touch_tool_run(self.entries.len() - 1);
    }

    /// The pending card for this call id. A finished card is never reused: a
    /// provider may repeat ids across tasks, and merging those would rewrite
    /// history from an earlier turn.
    fn tool_index(&self, id: &str) -> Option<usize> {
        self.entries.iter().rposition(
            |e| matches!(e, Entry::Tool(c) if c.id == id && c.state == ToolState::Running),
        )
    }

    pub(super) fn tool_at(&self, index: usize) -> Option<&ToolCard> {
        match self.entries.get(index)? {
            Entry::Tool(card) if card.has_result() => Some(card),
            _ => None,
        }
    }

    pub(super) fn toggle_output(&mut self, index: usize) -> bool {
        let Some(Entry::Tool(card)) = self.entries.get_mut(index) else {
            return false;
        };
        if card.diff.is_some() || !card.has_result() {
            return false;
        }
        card.expanded = !card.expanded;
        self.stamps[index] = self.alloc_stamp();
        self.bump();
        true
    }

    /// Index where the consecutive tool run around `index` starts.
    fn run_start(&self, index: usize) -> Option<usize> {
        if !matches!(self.entries.get(index), Some(Entry::Tool(_))) {
            return None;
        }
        Some(self.run_starts.get(index).copied().unwrap_or(index))
    }

    /// The addressable group around `index`, if it has at least two cards.
    fn group_start(&self, index: usize) -> Option<usize> {
        let start = self.run_start(index)?;
        let multi = start < index || matches!(self.entries.get(index + 1), Some(Entry::Tool(_)));
        multi.then_some(start)
    }

    /// The addressable group around `index`, as `(start, len)`. Only headers
    /// need the length, so only they walk the rest of the run.
    fn group_bounds(&self, index: usize) -> Option<(usize, usize)> {
        let start = self.group_start(index)?;
        let mut end = start + 1;
        while matches!(self.entries.get(end), Some(Entry::Tool(_))) {
            end += 1;
        }
        Some((start, end - start))
    }

    fn is_group_folded(&self, start: usize) -> bool {
        matches!(&self.entries[start], Entry::Tool(card) if card.folded)
    }

    /// A completion changes its own rows and the group summary only.
    fn touch_tool_run(&mut self, index: usize) {
        let head = self.run_starts[index];
        self.stamps[head] = self.alloc_stamp();
        if head != index {
            self.stamps[index] = self.alloc_stamp();
        }
    }

    /// How one entry is currently drawn. Kept on `Transcript` because the
    /// answer depends on the neighbouring cards, not only on the entry.
    pub(super) fn tool_view(&self, index: usize) -> ToolView {
        let Some(start) = self.group_start(index) else {
            return ToolView::Card;
        };
        let folded = self.is_group_folded(start);
        if index == start {
            return ToolView::GroupHead { folded };
        }
        if folded {
            match self.entries.get(index) {
                Some(Entry::Tool(card)) if ToolOutcome::of(card).is_failure() => {
                    ToolView::GroupFailure
                }
                _ => ToolView::Hidden,
            }
        } else {
            ToolView::Card
        }
    }

    /// Whether this entry owns any row right now. A folded card behind its
    /// header does not; a folded failure keeps one actionable row.
    pub(in crate::agent::tui) fn entry_visible(&self, index: usize) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        if !entry.is_visible() {
            return false;
        }
        match entry {
            Entry::Tool(_) => !matches!(self.tool_view(index), ToolView::Hidden),
            _ => true,
        }
    }

    /// Fold or unfold the group `index` belongs to. `false` means this is not
    /// one of at least two consecutive tool rows, so there is nothing to fold.
    pub fn toggle_group(&mut self, index: usize) -> bool {
        let Some((start, len)) = self.group_bounds(index) else {
            return false;
        };
        if let Entry::Tool(card) = &mut self.entries[start] {
            card.folded = !card.folded;
        } else {
            return false;
        }
        // Folding changes which members own rows; touch each card so the
        // visible ones remeasure without dropping the whole layout.
        for member in start..start + len {
            if let Entry::Tool(card) = &mut self.entries[member] {
                card.expanded = false;
            }
            self.stamps[member] = self.alloc_stamp();
        }
        self.bump();
        true
    }

    /// Where a row for `index` actually appears: a card folded behind its
    /// group reports that group's header; everything else reports itself.
    pub fn visible_owner(&self, index: usize) -> usize {
        if index >= self.entries.len() || self.entry_visible(index) {
            return index;
        }
        self.group_start(index).unwrap_or(index)
    }

    /// Whether `index` is the first card of a foldable group.
    pub fn is_group_header(&self, index: usize) -> bool {
        self.group_start(index).is_some_and(|start| start == index)
    }

    /// Counts for the summary row of the group containing `start`.
    pub(super) fn group_summary(&self, start: usize) -> Option<GroupSummary<'_>> {
        let (start, len) = self.group_bounds(start)?;
        let mut summary = GroupSummary::default();
        let mut files: Vec<&str> = Vec::new();
        for index in start..start + len {
            let Entry::Tool(card) = &self.entries[index] else {
                continue;
            };
            summary.total += 1;
            let outcome = ToolOutcome::of(card);
            if outcome != ToolOutcome::Running {
                summary.elapsed_ms = summary.elapsed_ms.saturating_add(card.elapsed_ms);
            }
            match outcome {
                ToolOutcome::Running => {
                    summary.running += 1;
                    if summary
                        .current
                        .is_none_or(|current| current.elapsed_ms == 0)
                    {
                        summary.current = Some(card);
                    }
                }
                ToolOutcome::Done => summary.done += 1,
                _ => summary.failed += 1,
            }
            match card.name.as_str() {
                "read_file" | "list_dir" => {
                    summary.reads += usize::from(outcome == ToolOutcome::Done)
                }
                "search_files" | "glob" => {
                    summary.searches += usize::from(outcome == ToolOutcome::Done)
                }
                "fetch_url" => summary.fetches += 1,
                "run_command" | "job_output" | "job_kill" => summary.commands += 1,
                "write_file" | "edit_file" | "apply_patch" | "delete_file" | "move_file" => {
                    summary.edits += 1
                }
                "delegate" => summary.delegates += 1,
                _ => summary.other += 1,
            }
            // Only a successful edit is a file change; a denied or cancelled
            // write never touched the workspace.
            if outcome == ToolOutcome::Done {
                if let Some(path) = edited_path(card) {
                    if !files.contains(&path) {
                        files.push(path);
                    }
                }
            }
        }
        summary.parallel = summary.running.saturating_sub(1);
        summary.files = files.len();
        Some(summary)
    }

    pub(super) fn is_interactable_at(&self, index: usize) -> bool {
        match self.entries.get(index) {
            Some(Entry::Tool(card)) => match self.tool_view(index) {
                ToolView::Card => card.has_result(),
                ToolView::GroupHead { .. } | ToolView::GroupFailure => true,
                ToolView::Hidden => false,
            },
            Some(Entry::TaskReceipt(receipt)) => receipt.show_inline(),
            _ => false,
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
                    card.live_tail = String::new();
                    card.elapsed_ms = 0;
                    true
                }
                _ => false,
            };
            if changed {
                self.touch_tool_run(index);
                touched = true;
            }
        }
        if touched {
            self.bump();
        }
    }

    pub fn append_delta(&mut self, text: &str) {
        self.streaming.push_str(text);
        self.live.get_mut().take();
    }

    pub fn streaming(&self) -> &str {
        &self.streaming
    }

    /// Move streamed text into a permanent Assistant entry.
    pub fn flush_streaming(&mut self) -> bool {
        self.live.get_mut().take();
        if self.streaming.trim().is_empty() {
            self.streaming.clear();
            return false;
        }
        let text = std::mem::take(&mut self.streaming);
        self.last_flush = Some(self.appended);
        self.push_assistant(text);
        true
    }

    pub(super) fn flushed_since(&self, appended: usize) -> Option<usize> {
        self.last_flush.filter(|&id| id >= appended)
    }

    pub fn clear(&mut self) {
        self.live.get_mut().take();
        self.entries.clear();
        self.archived.clear();
        self.stamps.clear();
        self.run_starts.clear();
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
        (0..self.entries.len()).rfind(|&index| self.is_interactable_at(index))
    }

    /// Step to the next (`delta > 0`) or previous tool card, group header or
    /// task receipt. Cards folded behind a header are skipped, but the header
    /// itself stays reachable.
    pub fn step_focus(&self, from: Option<usize>, delta: isize) -> Option<usize> {
        if delta > 0 {
            let start = from.map_or(0, |index| index.saturating_add(1));
            (start..self.entries.len()).find(|&index| self.is_interactable_at(index))
        } else if delta < 0 {
            (0..from.unwrap_or(self.entries.len())).rfind(|&index| self.is_interactable_at(index))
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
        match (0..self.entries.len()).rfind(|&index| self.entry_visible(index)) {
            Some(index) => matches!(self.entries[index], Entry::Tool(_)),
            None => false,
        }
    }

    /// Aggregate modified files and their net `+added`/`-removed` counts from
    /// file-writing/patching tool cards in chronological order of first touch.
    pub fn touched_files(&self) -> Vec<TouchedFile> {
        let mut out: Vec<TouchedFile> = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let Entry::Tool(card) = entry else {
                continue;
            };
            let Some(path) = edited_path(card) else {
                continue;
            };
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
        self.entries
            .get(idx)
            .map(Entry::plain)
            .or_else(|| self.assistant_at(idx).map(str::to_owned))
    }

    pub(super) fn assistant_at(&self, index: usize) -> Option<&str> {
        match self.entries.get(index) {
            Some(Entry::Assistant { text }) => Some(text),
            None if index == self.entries.len() && !self.streaming.is_empty() => {
                Some(&self.streaming)
            }
            _ => None,
        }
    }

    /// Use the same fence boundaries as the rendered answer and code reader.
    pub fn code_block(&self, back: usize) -> Option<String> {
        self.entries
            .iter()
            .rev()
            .filter_map(|entry| match entry {
                Entry::Assistant { text } => Some(text),
                _ => None,
            })
            .flat_map(|text| super::markdown::fenced_blocks(text).into_iter().rev())
            .nth(back.checked_sub(1)?)
            .map(|(_, code)| super::theme::clipboard_text(code).into_owned())
    }

    pub(super) fn resolve_hit(&self, hit: &SearchHit) -> Option<usize> {
        self.resolve_entry(hit.entry)
    }

    /// Search results and rendered code buttons survive a stream flush or
    /// eviction of an older turn between the last draw and the next click.
    pub(super) fn resolve_entry(&self, entry: usize) -> Option<usize> {
        let index = entry.checked_sub(self.appended - self.entries.len())?;
        (index < self.entries.len() || (index == self.entries.len() && !self.streaming.is_empty()))
            .then_some(index)
    }

    /// Case-insensitive transcript search; one hit per matching entry.
    pub fn search(&self, needle: &str) -> Vec<SearchHit> {
        let needle = needle.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let Ok(query) = crate::agent::session::catalog::Query::new(needle, false) else {
            return Vec::new();
        };
        // Match the whole entry first. Most messages miss, and walking every
        // line of large tool logs on each keypress is expensive.
        let preview = |text: &str| {
            let hit = query.ranges(text).next()?;
            let start = text[..hit.start].rfind('\n').map_or(0, |i| i + 1);
            let end = text[hit.end..]
                .find('\n')
                .map_or(text.len(), |i| hit.end + i);
            query.snippet(text[start..end].trim(), 100)
        };
        let mut hits = Vec::new();
        let base = self.appended - self.entries.len();
        for (i, entry) in self.entries.iter().enumerate() {
            if !entry.is_visible() {
                continue;
            }
            let found = match entry {
                Entry::User { text } | Entry::Assistant { text } | Entry::Notice { text, .. } => {
                    preview(text)
                }
                Entry::Rule { label } => preview(label),
                Entry::Tool(card) => preview(&card.output)
                    .or_else(|| card.diff.as_deref().and_then(preview))
                    .or_else(|| preview(&format!("{} {}", card.name, card.summary))),
                Entry::TaskReceipt(receipt) => preview(&receipt.plain()),
            };
            if let Some(text) = found {
                hits.push(SearchHit {
                    entry: base + i,
                    preview: super::theme::sanitize_terminal(&text),
                });
            }
        }
        if let Some(text) = preview(&self.streaming) {
            hits.push(SearchHit {
                entry: self.appended,
                preview: super::theme::sanitize_terminal(&text),
            });
        }
        hits
    }
}
