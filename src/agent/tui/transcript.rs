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

use crate::config::SummaryDisplay;

#[cfg(test)]
use crate::tools::checkpoint::TaskChanges;

mod diagnostic;
pub(super) use diagnostic::{first_diagnostic, is_error_diagnostic};
mod receipt;
mod render;
#[cfg(test)]
mod tests;
mod text;
mod timestamps;
mod tool;

#[cfg(test)]
use render::CacheKey;
use render::{Layout, LineCache};

pub(super) use receipt::{TaskAudit, TaskCheck, TaskReceipt, TaskStatus, TurnUsage};
pub(super) use render::Anchor;
#[cfg(test)]
pub(crate) use render::Rendered;
pub(super) use text::clip_spans;
pub use text::wrap_plain;
pub(super) use tool::label as tool_label;

/// Old sessions only retained the command envelope, without structured fields.
pub(super) fn legacy_command(text: &str) -> Option<Box<crate::llm::CommandRecord>> {
    let (code, stdout, stderr) = tool::command::legacy_parts(text)?;
    let (_, suffix) = text.rsplit_once("\n--- end (")?;
    let (ms, _) = suffix.split_once(" ms) ---")?;
    Some(Box::new(crate::llm::CommandRecord {
        code: Some(code.parse().ok()?),
        elapsed_ms: ms.parse().ok()?,
        stdout: stdout.into(),
        stderr: stderr.into(),
        ..Default::default()
    }))
}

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
    Queued,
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
    change: tool::edit::Change,
    /// Distance to the net result. Relative indices survive prefix eviction.
    receipt_offset: Option<usize>,
    revealed: bool,
    pub summary: String,
    pub intent: Option<String>,
    pub arguments: serde_json::Value,
    pub command_record: Option<Box<crate::llm::CommandRecord>>,
    awaiting_approval: bool,
    /// A producer-supplied one-line result digest for the conversation view.
    /// It is deliberately separate from the full output, which belongs in the
    /// reader and should never be used to guess a title after the fact.
    pub preview: String,
    pub state: ToolState,
    pub output: String,
    /// Ephemeral foreground command preview. Never searchable or copyable
    /// as a result, and dropped when the real ToolEnd arrives.
    // None until the shell observer confirms execution, including all time
    // spent waiting for pre-flight checks and the user's decision.
    live_tail: Option<(String, String)>,
    pub diff: Option<String>,
    pub elapsed_ms: u64,
    /// Explicit choice on the first card. Short groups start open, long
    /// ones fold automatically unless the reader has interacted with them.
    folded: Option<bool>,
    /// File whose matches are open in this search result.
    search_file: Option<usize>,
    search_offset: usize,
    /// Show this call's wrapped output in place of its compact summary excerpt.
    expanded: bool,
}

impl ToolState {
    fn pending(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

impl ToolCard {
    pub(super) fn activity_tail(&self) -> Option<&str> {
        let tail = match &self.live_tail {
            Some((out, err)) if !out.is_empty() || !err.is_empty() => {
                if err.is_empty() {
                    out
                } else {
                    err
                }
            }
            _ => &self.preview,
        };
        (!tail.is_empty()).then_some(tail)
    }

    fn covered_by_receipt(&self, command: Option<&str>) -> bool {
        self.state == ToolState::Ok
            && !self.in_review()
            && (self.change.recorded()
                || self.command_record.as_ref().is_some_and(|r| {
                    !r.background && r.code == Some(0) && Some(r.command.as_str()) == command
                }))
    }

    fn queued_command(&self) -> bool {
        self.state.pending() && self.name == "run_command" && self.live_tail.is_none()
    }

    pub(super) fn has_result(&self) -> bool {
        !self.state.pending()
            && (self.command_record.is_some()
                || self.diff.is_some()
                || !self.output.trim().is_empty())
    }
}

/// What a finished (or still running) tool row actually reported. `ToolState`
/// only records error-or-not; denial, cancellation and "not started" come back
/// as error cards with a distinctive result text, and the group summary must
/// keep those apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolOutcome {
    Queued,
    Running,
    Done,
    Failed,
    Denied,
    Cancelled,
    NotStarted,
}

impl ToolOutcome {
    fn of(card: &ToolCard) -> Self {
        if card.state == ToolState::Queued {
            return Self::Queued;
        }
        if card.state == ToolState::Running {
            return Self::Running;
        }
        if card.state == ToolState::Ok {
            return Self::Done;
        }
        // Only the engine's result prefix carries a verdict. A command's
        // stderr can mention cancellation or denial for unrelated reasons.
        let text = card.output.trim_start();
        // Review failures include a path before the verdict. Only explicit
        // deselection or Esc is a denial. A preflight or disk error remains
        // a failure even though all three cases say "NOT written".
        let declined_edit = crate::tools::is_edit_tool(&card.name)
            && text
                .strip_prefix("NOT written: ")
                .and_then(|body| body.rsplit_once(" — "))
                .is_some_and(|(_, reason)| {
                    reason.starts_with("rejected by the user.")
                        || reason
                            .starts_with("rejected by the user (the user discarded the changeset")
                });
        if text.starts_with("not started") {
            Self::NotStarted
        } else if declined_edit
            || text.starts_with("User denied ")
            || text.starts_with("User requests a revised plan")
            || text.starts_with(&format!("{} blocked by user", card.name))
            || text.starts_with("the user declined")
            || text.starts_with("rejected by the user")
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
            Self::Queued => "queued",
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

/// A tool's terminal state and the two representations shown in the UI.
pub(super) struct ToolReport {
    pub command_record: Option<Box<crate::llm::CommandRecord>>,
    pub is_error: bool,
    pub preview: String,
    pub output: String,
    pub diff: Option<String>,
    pub elapsed_ms: u64,
}

/// Counts and totals for the summary row of one tool group.
#[derive(Debug, Default)]
pub(super) struct GroupSummary<'a> {
    pub name: &'a str,
    pub total: usize,
    pub queued: usize,
    pub running: usize,
    pub done: usize,
    pub failed: usize,
    pub stopped: usize,
    /// Unique successful read_file paths. None if a path was clipped.
    pub files_read: Option<usize>,
    pub current: Option<&'a ToolCard>,
}

const OPEN_GROUP_LIMIT: usize = 5;

#[derive(Debug)]
struct QuestionFold {
    lines: usize,
    folded: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SummaryState {
    Live,
    Folded,
    Merged(usize),
    Expanded,
    Hidden,
}

#[derive(Debug)]
pub(super) struct Summary {
    pub(super) text: String,
    pub(super) state: SummaryState,
    /// Effective presentation, including while streaming.
    pub(super) expanded: bool,
    /// Retain the user's per-turn choice independently from a global override.
    auto_expanded: bool,
    merged: bool,
}

#[derive(Clone, Copy)]
enum SummaryChange {
    Display,
    Toggle(bool),
    Merge,
}

#[derive(Debug)]
enum Entry {
    Summary(Summary),
    Steering {
        text: String,
    },
    User {
        text: String,
        timestamp: Option<u64>,
        fold: Option<QuestionFold>,
    },
    Assistant {
        text: String,
        timestamp: Option<u64>,
    },
    Tool(ToolCard),
    Notice {
        level: Level,
        text: String,
    },
    TaskReceipt(TaskReceipt),
    Rule {
        label: String,
    },
}

impl Entry {
    /// Only neighbouring calls with the same presentation share a tree.
    /// A command, a search or a change always owns its result in the timeline.
    fn continues(&self, previous: &Self) -> bool {
        matches!((self, previous), (Self::Tool(next), Self::Tool(prev))
            if next.name == prev.name
            && matches!(next.name.as_str(), "read_file" | "list_dir" | "glob" | "fetch_url"))
    }

    fn task_receipt(&self) -> Option<&TaskReceipt> {
        match self {
            Self::TaskReceipt(receipt) => Some(receipt),
            _ => None,
        }
    }

    fn is_visible(&self, latest: bool, stats: crate::config::Stats) -> bool {
        match self {
            Self::TaskReceipt(receipt) => receipt.show_inline(latest, stats),
            Self::Summary(s) => s.state != SummaryState::Hidden,
            _ => true,
        }
    }

    /// Plain text used by transcript search.
    fn plain(&self) -> String {
        match self {
            Entry::Summary(_) => String::new(),
            Entry::User { text, .. } | Entry::Assistant { text, .. } => text.clone(),
            Entry::Tool(card) => {
                let mut s = format!("{} {}", card.name, card.summary);
                if let Some(intent) = &card.intent {
                    s.push(' ');
                    s.push_str(intent);
                }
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
            Entry::Notice { text, .. } | Entry::Steering { text } => text.clone(),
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

/// call_summary appends :offset or :offset+limit to paged reads. A clipped
/// path cannot identify a file, so fall back to counting calls in that case.
fn read_path(summary: &str) -> Option<&std::path::Path> {
    let summary = summary.trim();
    let path = summary
        .rsplit_once(':')
        .and_then(|(path, range)| {
            let (offset, limit) = range.split_once('+').unwrap_or((range, "0"));
            offset.parse::<usize>().ok()?;
            limit.parse::<usize>().ok()?;
            Some(path)
        })
        .unwrap_or(summary);
    (!path.is_empty() && !path.ends_with('…')).then_some(std::path::Path::new(path))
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
    /// Non-overlapping, half-open ranges of historical turns. A turn fold
    /// never changes the independent question or tool folds inside it.
    folded_turns: std::collections::BTreeMap<usize, usize>,
    command_summary: CommandSummary,
    /// For each tool entry, the index where its consecutive run starts. Every
    /// member carries the same value, so a run is found without scanning the
    /// whole group while the viewport moves through it.
    run_starts: Vec<usize>,
    round_boundary: bool,
    /// Track the entry itself because notices may arrive between fragments.
    active_summary: Option<usize>,
    summary_display: SummaryDisplay,
    pub(super) reading_prefs: crate::config::Reading,
    streaming_at: Option<u64>,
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
    display: Cell<crate::config::ToolDisplay>,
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

#[derive(Default)]
struct CommandSummary {
    // Absolute entry number so eviction never redirects updates to another row.
    entry: Option<usize>,
    task: Option<u64>,
    automatic: usize,
    manual: usize,
    untracked: bool,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            folded_turns: Default::default(),
            command_summary: Default::default(),
            run_starts: Vec::new(),
            round_boundary: false,
            active_summary: None,
            summary_display: SummaryDisplay::Auto,
            reading_prefs: Default::default(),
            streaming_at: None,
            archived: Default::default(),
            stamps: Vec::new(),
            next_stamp: 0,
            appended: 0,
            streaming: String::new(),
            live: RefCell::default(),
            last_flush: None,
            rev: Cell::new(0),
            display: Cell::new(crate::config::ToolDisplay::Smart),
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
        !self
            .entries
            .iter()
            .enumerate()
            .any(|(i, e)| e.is_visible(self.latest_index() == Some(i), self.reading_prefs.stats))
            && self.streaming.trim().is_empty()
    }

    pub(super) fn appended(&self) -> usize {
        self.appended
    }

    pub fn tool_display(&self) -> crate::config::ToolDisplay {
        self.display.get()
    }

    pub(super) fn set_reading_prefs(&mut self, prefs: crate::config::Reading) {
        if self.reading_prefs != prefs {
            self.reading_prefs = prefs;
            self.live.get_mut().take();
            self.invalidate_layout();
            self.bump();
        }
    }

    pub fn set_tool_display(&self, mode: crate::config::ToolDisplay) {
        if self.display.replace(mode) != mode {
            self.invalidate_layout();
            self.bump();
        }
    }

    pub fn details(&self) -> bool {
        self.tool_display() == crate::config::ToolDisplay::Detailed
    }

    pub fn set_details(&self, on: bool) {
        use crate::config::ToolDisplay;
        self.set_tool_display(if on {
            ToolDisplay::Detailed
        } else {
            ToolDisplay::Smart
        });
    }

    /// Called synchronously after a live or replayed tool start. Preserve
    /// the actual arguments independently from the short purpose label.
    pub(super) fn describe_call(
        &mut self,
        id: &str,
        intent: Option<String>,
        arguments: serde_json::Value,
    ) {
        let Some(index) = self.tool_index(id) else {
            return;
        };
        if let Entry::Tool(card) = &mut self.entries[index] {
            card.intent = intent;
            // Retain the complete target for folded search and narrow screens.
            // call_summary deliberately clips paths for line-oriented clients.
            if card.name == "read_file" {
                if let Some(path) = arguments["path"].as_str() {
                    card.summary = path.to_string();
                    let offset = arguments["offset"].as_u64();
                    let limit = arguments["limit"].as_u64();
                    if offset.is_some() || limit.is_some() {
                        card.summary.push_str(&format!(":{}", offset.unwrap_or(1)));
                        if let Some(n) = limit {
                            card.summary.push_str(&format!("+{n}"));
                        }
                    }
                }
            }
            card.arguments = arguments;
            if crate::tools::is_edit_tool(&card.name) {
                card.restore_edit_target();
            }
        }
    }

    fn push_entry(&mut self, entry: Entry) {
        self.appended = self.appended.saturating_add(1);
        let newest = matches!(entry, Entry::User { .. } | Entry::TaskReceipt(_));
        let index = self.entries.len();
        let run_start = if !std::mem::take(&mut self.round_boundary)
            && self
                .entries
                .last()
                .is_some_and(|last| entry.continues(last))
        {
            self.run_starts[index - 1]
        } else {
            index
        };
        // A tool can extend a group across a hidden summary even while the
        // model is still running. Refresh its header count, the old branch,
        // and all members at the automatic fold threshold.
        let previous = if run_start < index {
            Some(index - 1)
        } else if index > 0 && self.hidden_summary(index - 1) && matches!(entry, Entry::Tool(_)) {
            (0..index)
                .rfind(|&i| !self.hidden_summary(i))
                .filter(|&i| entry.continues(&self.entries[i]))
        } else {
            None
        };
        if let Some(previous) = previous {
            let head = self.run_start(previous).unwrap();
            let first = if self.run_members(head).nth(OPEN_GROUP_LIMIT - 1) == Some(previous) {
                head
            } else {
                previous
            };
            let stamp = self.alloc_stamp();
            self.stamps[head] = stamp;
            self.stamps[first..].fill(stamp);
        }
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
            let lost_summary = self.entries[..excess].iter().any(|entry| {
                matches!(
                    entry,
                    Entry::Summary(Summary {
                        state: SummaryState::Merged(_),
                        ..
                    })
                )
            });
            self.archive_entries(excess);
            self.stamps.drain(0..excess);
            self.run_starts.drain(0..excess);
            // The first survivor inherits a trimmed group's head.
            for start in &mut self.run_starts {
                *start = start.saturating_sub(excess);
            }
            self.active_summary = self.active_summary.and_then(|i| i.checked_sub(excess));
            if lost_summary {
                // The retained tail may still contain hidden segments of
                // this turn. Promote its first survivor to the new owner.
                if let Some((0, end)) = self.turn_bounds(0) {
                    if self.prompt_at(0).is_none() && (0..end).any(|i| self.hidden_summary(i)) {
                        self.set_summary_mode(0, end, SummaryChange::Merge);
                    }
                }
            }
            self.invalidate_layout();
        }
        self.bump();
    }

    pub(super) fn start_round(&mut self) {
        self.finish_summary();
        self.round_boundary = true;
    }

    pub fn push_user(&mut self, text: impl Into<String>) {
        self.push_user_at(text, None);
    }

    pub(super) fn push_user_at(&mut self, text: impl Into<String>, timestamp: Option<u64>) {
        self.finish_summary();
        self.command_summary = Default::default();
        // Replayed questions have no paste metadata. Use the same logical
        // line/character thresholds as the composer for both live and replay.
        let text = text.into();
        let lines = text.matches('\n').count() + 1;
        let fold =
            super::input::foldable_paste(lines, text.chars().count()).then_some(QuestionFold {
                lines,
                folded: true,
            });
        self.push_entry(Entry::User {
            text,
            fold,
            timestamp,
        });
    }

    pub(super) fn question_fold(&self, index: usize) -> Option<(bool, usize)> {
        match self.entries.get(index)? {
            Entry::User {
                fold: Some(fold), ..
            } => Some((fold.folded, fold.lines)),
            _ => None,
        }
    }

    pub(super) fn toggle_question(&mut self, index: usize) -> bool {
        let Some(Entry::User {
            fold: Some(fold), ..
        }) = self.entries.get_mut(index)
        else {
            return false;
        };
        fold.folded = !fold.folded;
        self.stamps[index] = self.alloc_stamp();
        self.bump();
        true
    }

    #[cfg(test)]
    pub fn push_assistant(&mut self, text: impl Into<String>) {
        self.push_assistant_at(text, None);
    }

    pub(super) fn push_assistant_at(&mut self, text: impl Into<String>, timestamp: Option<u64>) {
        self.push_entry(Entry::Assistant {
            text: text.into(),
            timestamp,
        });
    }

    #[cfg(test)]
    pub(super) fn push_task_receipt(&mut self, receipt: TaskReceipt) {
        self.push_project_receipt(receipt, &std::env::current_dir().unwrap_or_default());
    }

    pub(super) fn push_project_receipt(&mut self, mut receipt: TaskReceipt, cwd: &std::path::Path) {
        if let Some(changes) = &receipt.changes {
            let project = receipt.audit.project.get_or_insert_with(|| cwd.to_owned());
            self.record_changes(changes, receipt.undone, project);
        }
        // Match actual recorded outcomes, never a name, partial preview or
        // reused call ID. A failed or pending card must stay independently visible.
        let command = receipt.single_success_command();
        if receipt.condensed() && (receipt.changes.is_some() || command.is_some()) {
            let stamp = self.alloc_stamp();
            for (offset, (entry, revision)) in self
                .entries
                .iter_mut()
                .zip(&mut self.stamps)
                .rev()
                .enumerate()
            {
                match entry {
                    Entry::User { .. } | Entry::TaskReceipt(_) => break,
                    Entry::Tool(card) if card.covered_by_receipt(command) => {
                        card.receipt_offset = Some(offset + 1);
                        *revision = stamp;
                    }
                    _ => {}
                }
            }
        }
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

    // Keep one versioned plan in the latest receipt. It is saved atomically
    // with the chat and annotations share the existing revision checks.
    pub(super) fn store_plan(&mut self, book: Option<&super::plan_review::Book>) {
        let mut latest = book.cloned().map(Box::new);
        let live = self
            .entries
            .iter_mut()
            .rev()
            .filter_map(|entry| match entry {
                Entry::TaskReceipt(receipt) => Some(receipt),
                _ => None,
            });
        for receipt in live.chain(self.archived.iter_mut().rev()) {
            receipt.audit.plan = latest.take();
        }
    }

    pub(super) fn task_receipts(&self) -> impl Iterator<Item = &TaskReceipt> {
        self.entries
            .iter()
            .rev()
            .filter_map(Entry::task_receipt)
            .chain(self.archived.iter().rev())
    }

    fn archive_entries(&mut self, count: usize) {
        // If the question is evicted, its remaining entries must be visible.
        self.folded_turns = self
            .folded_turns
            .split_off(&count)
            .into_iter()
            .map(|(start, end)| (start - count, end - count))
            .collect();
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

    pub(super) fn supersede(&mut self, id: u64, answer: String) {
        let mut next = Some(id);
        for previous in self.archived.iter_mut().rev() {
            if Some(previous.id) != next {
                continue;
            }
            previous.audit.superseded = true;
            if previous.id == id && !answer.is_empty() {
                previous
                    .audit
                    .notes
                    .push(format!("Previous answer\n{answer}"));
            }
            next = previous.audit.retry_of.filter(|_| previous.audit.continued);
            if next.is_none() {
                break;
            }
        }
    }

    pub(super) fn restore_turn_receipts(
        &mut self,
        messages: &[crate::llm::Message],
        cwd: &std::path::Path,
    ) {
        // Replay the verified suffix in chronological order. Each receipt
        // has a fingerprint of its own turn. Stop at a gap (rewind, retry,
        // compaction or an externally modified session) rather than binding
        // an old diff or command to an unrelated question.
        let mut end = messages.len();
        let mut position = self.entries.len();
        let mut positions = Vec::new();
        let mut users = self
            .entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(i, e)| matches!(e, Entry::User { .. }).then_some(i));
        for receipt in self.archived.iter().rev() {
            let Some(turn) = &receipt.audit.turn else {
                break;
            };
            if receipt.audit.rewound || receipt.audit.superseded || !turn.matches(&messages[..end])
            {
                break;
            }
            let turns = messages[turn.start..end]
                .iter()
                .filter(|m| m.starts_turn())
                .count();
            let Some(start) = users.nth(turns.saturating_sub(1)) else {
                break;
            };
            positions.push(position);
            position = start;
            end = turn.start;
        }
        let Some(&first) = positions.last() else {
            return;
        };
        let receipts = self
            .archived
            .split_off(self.archived.len() - positions.len());
        // Preserve round boundaries when reattaching the already rendered
        // history. No extra tool invocation or provider message is created.
        let tail = self.entries.split_off(first);
        let runs = self.run_starts.split_off(first);
        self.stamps.truncate(first);
        self.appended -= tail.len();
        self.invalidate_layout();
        let mut rest = tail.into_iter().zip(runs).enumerate().peekable();
        for (position, receipt) in positions.into_iter().rev().zip(receipts) {
            while rest.peek().is_some_and(|(i, _)| first + i < position) {
                let (i, (entry, start)) = rest.next().expect("peeked entry");
                self.round_boundary = first + i == start;
                self.push_entry(entry);
            }
            self.push_project_receipt(receipt, cwd);
        }
    }

    /// If older receipts have no boundary they cannot safely be retried.
    pub(super) fn archive_history_cut(&mut self, cut: usize) {
        self.clear_view();
        for receipt in &mut self.archived {
            if receipt.audit.boundary.is_none_or(|(pos, _)| pos >= cut) {
                receipt.audit.rewound = true;
            }
        }
    }

    pub(super) fn clear_view(&mut self) {
        self.archive_entries(self.entries.len());
        self.live.get_mut().take();
        self.stamps.clear();
        self.run_starts.clear();
        self.active_summary = None;
        self.streaming.clear();
        self.streaming_at = None;
        self.invalidate_layout();
        self.bump();
    }

    #[cfg(test)]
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
                && !receipt.audit.rewound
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
            self.mark_edits_undone(index);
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

    /// Keep one visible coverage warning near the calls, including in hidden mode.
    /// Individual grants and checkpoint boundaries live in the task record.
    pub(super) fn record_command(&mut self, record: &crate::llm::CommandRecord, task: Option<u64>) {
        let summary = &mut self.command_summary;
        if summary.task != task {
            *summary = CommandSummary {
                task,
                ..Default::default()
            };
        }
        if record.automatic {
            summary.automatic += 1;
        } else {
            summary.manual += 1;
        }
        summary.untracked |= record.background || record.impact.contains("no automatic undo");
        let mut parts = Vec::new();
        for (label, n) in [("Auto", summary.automatic), ("Manual", summary.manual)] {
            if n == 1 {
                parts.push(label.to_owned());
            }
            if n > 1 {
                parts.push(format!("{label} ×{n}"));
            }
        }
        parts.push(
            if summary.untracked {
                "No automatic undo"
            } else {
                "Limited undo"
            }
            .into(),
        );
        parts.push(task.map_or_else(|| "/allow history".to_owned(), |id| format!("/task {id}")));
        let body = parts.join(" · ");
        let first = self.appended - self.entries.len();
        if let Some(index) = summary.entry.and_then(|n| n.checked_sub(first)) {
            if let Some(Entry::Notice { text, .. }) = self.entries.get_mut(index) {
                *text = body;
                self.stamps[index] = self.alloc_stamp();
                self.bump();
                return;
            }
        }
        summary.entry = Some(self.appended);
        self.push_notice(Level::Warn, body);
    }

    pub(super) fn push_steering(&mut self, text: &str) {
        self.push_entry(Entry::Steering {
            text: text.to_owned(),
        });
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

    pub(super) fn last_notice_stamp(&self) -> Option<u64> {
        if matches!(self.entries.last(), Some(Entry::Notice { .. })) {
            self.stamps.last().copied()
        } else {
            None
        }
    }

    pub(super) fn dismiss_notice(&mut self, stamp: u64) {
        if self.last_notice_stamp() == Some(stamp) {
            self.entries.pop();
            self.run_starts.pop();
            self.stamps.pop();
            self.invalidate_layout();
            self.bump();
        }
    }

    pub(super) fn rename_heading(&mut self, old: &str, name: &str) {
        let prefix = format!("{old} · ");
        for entry in &mut self.entries {
            if let Entry::Rule { label } = entry {
                if label.starts_with(&prefix) {
                    label.replace_range(..old.len(), name);
                    self.invalidate_layout();
                    self.bump();
                    return;
                }
            }
        }
    }

    pub fn push_rule(&mut self, label: impl Into<String>) {
        self.push_entry(Entry::Rule {
            label: label.into(),
        });
    }

    pub(super) fn queue_tool(&mut self, id: String, name: String, summary: String) {
        self.open_tool(id, name, summary, ToolState::Queued);
    }

    pub(super) fn mark_approval(&mut self, id: &str, waiting: bool) {
        if let Some(index) = self.tool_index(id) {
            if let Entry::Tool(card) = &mut self.entries[index] {
                card.awaiting_approval = waiting;
                self.touch_tool_run(index);
                self.bump();
            }
        }
    }

    pub(super) fn mark_running(&mut self, id: &str) {
        if let Some(index) = self.tool_index(id) {
            if let Entry::Tool(card) = &mut self.entries[index] {
                card.state = ToolState::Running;
                self.touch_tool_run(index);
                self.bump();
            }
        }
    }

    pub(super) fn queued_count(&self) -> usize {
        self.entries
            .iter()
            .rev()
            .take_while(|entry| !matches!(entry, Entry::User { .. }))
            .filter(|entry| matches!(entry, Entry::Tool(card) if card.state == ToolState::Queued))
            .count()
    }

    /// A tool call started. If an identical pending card exists (same id) it is
    /// updated instead of duplicated.
    pub fn start_tool(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
        summary: impl Into<String>,
    ) {
        self.open_tool(id.into(), name.into(), summary.into(), ToolState::Running);
    }

    fn open_tool(&mut self, id: String, name: String, summary: String, state: ToolState) {
        self.finish_summary();
        if let Some(idx) = self.tool_index(&id) {
            if let Entry::Tool(card) = &mut self.entries[idx] {
                card.state = state;
                card.summary = summary;
                card.preview.clear();
                card.output.clear();
                card.command_record = None;
                card.live_tail = None;
                card.diff = None;
                card.change = Default::default();
                card.receipt_offset = None;
                card.revealed = false;
                card.elapsed_ms = 0;
                self.touch_tool_run(idx);
                self.bump();
                return;
            }
        }
        self.push_entry(Entry::Tool(ToolCard {
            change: Default::default(),
            receipt_offset: None,
            revealed: false,
            intent: None,
            arguments: serde_json::Value::Null,
            awaiting_approval: false,
            command_record: None,
            id,
            name,
            summary,
            preview: String::new(),
            state,
            output: String::new(),
            live_tail: None,
            diff: None,
            elapsed_ms: 0,
            folded: None,
            search_file: None,
            search_offset: 0,
            expanded: false,
        }));
        // The previous single card may now be the group header.
        self.touch_tool_run(self.entries.len() - 1);
    }

    /// A batch may be waiting for approval. Only the foreground shell
    /// observer can confirm that a process has actually started.
    pub(super) fn live_command(&self) -> Option<&ToolCard> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Tool(card)
                if card.state == ToolState::Running
                    && card.name == "run_command"
                    && card.live_tail.is_some() =>
            {
                Some(card)
            }
            _ => None,
        })
    }

    pub(super) fn command_progress(&mut self, id: &str, seconds: u64, tail: &str) {
        self.command_streams(id, seconds, tail, "");
    }

    pub(super) fn command_streams(
        &mut self,
        id: &str,
        seconds: u64,
        stdout: &str,
        stderr: &str,
    ) -> usize {
        let Some(index) = self.tool_index(id) else {
            return 0;
        };
        let Entry::Tool(card) = &mut self.entries[index] else {
            return 0;
        };
        let ms = seconds.saturating_mul(1000);
        if !card.state.pending()
            || card.name != "run_command"
            || ms < card.elapsed_ms
            || (card.elapsed_ms == ms
                && card
                    .live_tail
                    .as_ref()
                    .is_some_and(|(o, e)| o == stdout && e == stderr))
        {
            return 0;
        }
        card.state = ToolState::Running;
        card.elapsed_ms = ms;
        let (out, err) = card.live_tail.get_or_insert_with(Default::default);
        // A bounded tail can rotate without growing. Count changed output,
        // never the timer-only refresh or a repeated snapshot.
        let added = |old: &str, new: &str| {
            if new.is_empty() || old == new {
                0
            } else {
                new.lines()
                    .count()
                    .saturating_sub(old.lines().count())
                    .max(1)
            }
        };
        let unread = added(out, stdout) + added(err, stderr);
        stdout.clone_into(out);
        stderr.clone_into(err);
        self.touch_tool_run(index);
        self.bump();
        unread
    }

    /// A tool call finished: fill in its card (match by id, else by the most
    /// recent still-running card of that name).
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
        self.finish_tool_with_preview(
            id,
            name,
            ToolReport {
                command_record: None,
                is_error,
                preview,
                output,
                diff,
                elapsed_ms,
            },
        );
    }

    pub(super) fn finish_tool_with_preview(&mut self, id: &str, name: &str, report: ToolReport) {
        let ToolReport {
            command_record,
            is_error,
            preview,
            output,
            diff,
            elapsed_ms,
        } = report;
        // Never recover stream boundaries by parsing process-controlled text.
        let (output, elapsed_ms) = match command_record.as_deref() {
            Some(record)
                if record.code.is_some()
                    || !record.stdout.is_empty()
                    || !record.stderr.is_empty() =>
            {
                (record.output(), record.elapsed_ms)
            }
            Some(record) => (record.notice.clone(), elapsed_ms),
            None => (output, elapsed_ms),
        };
        let idx = self.tool_index(id).or_else(|| {
            self.entries
                .iter()
                .rposition(|e| matches!(e, Entry::Tool(c) if c.name == name && c.state.pending()))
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
                card.command_record = command_record;
                card.live_tail = None;
                card.diff = diff;
                card.change = Default::default();
                card.receipt_offset = None;
                card.revealed = false;
                card.elapsed_ms = elapsed_ms;
                self.touch_tool_run(idx);
                self.bump();
                return;
            }
        }
        // no start observed (e.g. replayed events): append a finished card
        self.push_entry(Entry::Tool(ToolCard {
            change: Default::default(),
            receipt_offset: None,
            revealed: false,
            intent: None,
            arguments: serde_json::Value::Null,
            awaiting_approval: false,
            command_record,
            id: id.to_string(),
            name: name.to_string(),
            summary: String::new(),
            preview,
            state: if is_error {
                ToolState::Error
            } else {
                ToolState::Ok
            },
            output,
            live_tail: None,
            diff,
            elapsed_ms,
            folded: None,
            search_file: None,
            search_offset: 0,
            expanded: false,
        }));
        self.touch_tool_run(self.entries.len() - 1);
    }

    pub(super) fn legacy_command_record(
        &self,
        id: &str,
        text: &str,
    ) -> Option<Box<crate::llm::CommandRecord>> {
        let Entry::Tool(card) = &self.entries[self.tool_index(id)?] else {
            return None;
        };
        if card.name != "run_command" {
            return None;
        }
        let mut record = legacy_command(text)?;
        record.command = card.arguments["command"]
            .as_str()
            .unwrap_or(&card.summary)
            .to_owned();
        Some(record)
    }

    /// The pending card for this call id. A finished card is never reused: a
    /// provider may repeat ids across tasks, and merging those would rewrite
    /// history from an earlier turn.
    fn tool_index(&self, id: &str) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| matches!(e, Entry::Tool(c) if c.id == id && c.state.pending()))
    }

    pub(super) fn tool_at(&self, index: usize) -> Option<&ToolCard> {
        match self.entries.get(index)? {
            Entry::Tool(card) if card.has_result() => Some(card),
            _ => None,
        }
    }

    pub(super) fn live_at(&self, index: usize) -> bool {
        matches!(self.entries.get(index), Some(Entry::Tool(card)) if card.live_tail.is_some())
    }

    pub(super) fn toggle_output(&mut self, index: usize) -> bool {
        let already_folded = self
            .group_start(index)
            .is_some_and(|start| self.is_group_folded(start));
        let Some(Entry::Tool(card)) = self.entries.get_mut(index) else {
            return false;
        };
        if card.diff.is_some() || (!card.has_result() && card.live_tail.is_none()) {
            return false;
        }
        card.expanded = !card.expanded;
        if card.expanded && !already_folded {
            let start = self.run_start(index).unwrap();
            if let Entry::Tool(first) = &mut self.entries[start] {
                first.folded = Some(false);
            }
        }
        self.stamps[index] = self.alloc_stamp();
        self.bump();
        true
    }

    fn hidden_summary(&self, index: usize) -> bool {
        self.summary_at(index)
            .is_some_and(|s| s.state == SummaryState::Hidden)
    }

    /// Keep the original run boundaries intact. A hidden summary is a
    /// transparent gap only between compatible cards; revealing it restores
    /// both runs, including their individual user-selected fold states.
    fn run_start(&self, index: usize) -> Option<usize> {
        if !matches!(self.entries.get(index), Some(Entry::Tool(_))) {
            return None;
        }
        let mut start = self.run_starts[index];
        while start > 0 && self.hidden_summary(start - 1) {
            let Some(previous) = (0..start).rfind(|&i| !self.hidden_summary(i)) else {
                break;
            };
            if !self.entries[start].continues(&self.entries[previous]) {
                break;
            }
            start = self.run_starts[previous];
        }
        Some(start)
    }

    fn next_in_run(&self, index: usize, start: usize) -> Option<usize> {
        let next = (index + 1..self.entries.len()).find(|&i| !self.hidden_summary(i))?;
        if next == index + 1 {
            (self.run_starts[next] == self.run_starts[index]).then_some(next)
        } else {
            self.entries[next]
                .continues(&self.entries[start])
                .then_some(next)
        }
    }

    fn run_members(&self, start: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(start), move |&index| self.next_in_run(index, start))
    }

    fn group_start(&self, index: usize) -> Option<usize> {
        let start = self.run_start(index)?;
        (start < index || self.next_in_run(index, start).is_some()).then_some(start)
    }

    fn is_group_folded(&self, start: usize) -> bool {
        let Entry::Tool(card) = &self.entries[start] else {
            return false;
        };
        card.folded.unwrap_or_else(|| match self.tool_display() {
            crate::config::ToolDisplay::Detailed => false,
            crate::config::ToolDisplay::Compact => true,
            _ => {
                card.name == "fetch_url" || self.run_members(start).nth(OPEN_GROUP_LIMIT).is_some()
            }
        })
    }

    /// A completion changes its own rows and the group summary only.
    fn touch_tool_run(&mut self, index: usize) {
        let head = self.run_start(index).unwrap_or(index);
        self.stamps[head] = self.alloc_stamp();
        if head != index {
            self.stamps[index] = self.alloc_stamp();
        }
    }

    /// How one entry is currently drawn. Kept on `Transcript` because the
    /// answer depends on the neighbouring cards, not only on the entry.
    pub(super) fn tool_view(&self, index: usize) -> ToolView {
        if let Some(Entry::Tool(card)) = self.entries.get(index) {
            if !self.details()
                && !card.expanded
                && !card.revealed
                && (card.receipt_offset.is_some()
                    || (card.name == "todo_write" && card.state == ToolState::Ok))
            {
                return ToolView::Hidden;
            }
        }
        if self.tool_display() == crate::config::ToolDisplay::Hidden {
            return match self.entries.get(index) {
                Some(Entry::Tool(c))
                    if !ToolOutcome::of(c).is_failure()
                        && c.diff.is_none()
                        && !c.change.recorded()
                        && !c.in_review() =>
                {
                    ToolView::Hidden
                }
                _ => ToolView::Card,
            };
        }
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
        if self.folded_owner(index).is_some_and(|start| start != index) {
            return false;
        }
        if !entry.is_visible(self.latest_index() == Some(index), self.reading_prefs.stats) {
            return false;
        }
        match entry {
            Entry::Tool(_) => !matches!(self.tool_view(index), ToolView::Hidden),
            _ => true,
        }
    }

    /// An explicit search can reveal the original operation without
    /// changing the display mode for other turns.
    pub(super) fn reveal_operation(&mut self, index: usize) {
        if self.tool_display() == crate::config::ToolDisplay::Hidden {
            return;
        }
        if let Some(Entry::Tool(card)) = self.entries.get_mut(index) {
            if card.receipt_offset.is_some() || card.name == "todo_write" {
                card.revealed = true;
                self.stamps[index] = self.alloc_stamp();
                self.bump();
            }
        }
    }

    /// Fold or unfold the group `index` belongs to. `false` means this is not
    /// one of at least two consecutive tool rows, so there is nothing to fold.
    pub fn toggle_group(&mut self, index: usize) -> bool {
        let Some(start) = self.group_start(index) else {
            return false;
        };
        let folded = !self.is_group_folded(start);
        if let Entry::Tool(card) = &mut self.entries[start] {
            card.folded = Some(folded);
        } else {
            return false;
        }
        // Folding changes which members own rows; touch each card so the
        // visible ones remeasure without dropping the whole layout.
        for member in self.run_members(start).collect::<Vec<_>>() {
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
        if let Some(start) = self.folded_owner(index) {
            return start;
        }
        if index >= self.entries.len() || self.entry_visible(index) {
            return index;
        }
        if let Some(Entry::Tool(card)) = self.entries.get(index) {
            if let Some(offset) = card.receipt_offset {
                return index + offset;
            }
            if card.name == "todo_write" {
                return (0..index)
                    .rfind(|&i| self.entry_visible(i))
                    .or_else(|| (index + 1..self.entries.len()).find(|&i| self.entry_visible(i)))
                    .unwrap_or(self.entries.len());
            }
        }
        if self.summary_at(index).is_some() {
            let (start, end) = self.turn_bounds(index).unwrap();
            if self.summary_display == SummaryDisplay::Hidden {
                // Prefer a neighbouring question, tool or answer. A hidden
                // segment never redirects a reader into a different turn.
                let streaming = end == self.entries.len() && !self.streaming.is_empty();
                return (start..end + usize::from(streaming))
                    .filter(|&i| i == self.entries.len() || self.entry_visible(i))
                    .min_by_key(|&i| {
                        let secondary = matches!(
                            self.entries.get(i),
                            Some(Entry::Notice { .. } | Entry::TaskReceipt(_) | Entry::Rule { .. })
                        );
                        (secondary, i.abs_diff(index))
                    })
                    .unwrap_or(self.entries.len());
            }
            return (start..index)
                .find(|&i| self.summary_at(i).is_some() && self.entry_visible(i))
                .unwrap_or(index);
        }
        if self.tool_display() == crate::config::ToolDisplay::Hidden {
            return (0..index)
                .rfind(|&i| self.entry_visible(i))
                .or_else(|| (index + 1..self.entries.len()).find(|&i| self.entry_visible(i)))
                .unwrap_or(self.entries.len());
        }
        self.group_start(index).unwrap_or(index)
    }

    /// Whether `index` is the first card of a foldable group.
    pub fn is_group_header(&self, index: usize) -> bool {
        self.group_start(index).is_some_and(|start| start == index)
    }

    /// Counts for the summary row of the group containing `start`.
    pub(super) fn group_summary(&self, start: usize) -> Option<GroupSummary<'_>> {
        let start = self.group_start(start)?;
        let Entry::Tool(first) = &self.entries[start] else {
            return None;
        };
        let mut summary = GroupSummary {
            name: &first.name,
            ..Default::default()
        };
        let mut read_paths = (first.name == "read_file").then(std::collections::HashSet::new);
        for index in self.run_members(start) {
            let Entry::Tool(card) = &self.entries[index] else {
                continue;
            };
            summary.total += 1;
            match ToolOutcome::of(card) {
                ToolOutcome::Queued => summary.queued += 1,
                ToolOutcome::Running => {
                    summary.running += 1;
                    summary.current.get_or_insert(card);
                }
                ToolOutcome::Done => {
                    summary.done += 1;
                    if let Some(paths) = &mut read_paths {
                        if let Some(path) = card.arguments["path"]
                            .as_str()
                            .map(std::path::Path::new)
                            .or_else(|| read_path(&card.summary))
                        {
                            paths.insert(path);
                        } else {
                            read_paths = None;
                        }
                    }
                }
                ToolOutcome::Failed => summary.failed += 1,
                ToolOutcome::Denied | ToolOutcome::Cancelled | ToolOutcome::NotStarted => {
                    summary.stopped += 1
                }
            }
        }
        summary.files_read = read_paths.map(|paths| paths.len());
        Some(summary)
    }

    pub(super) fn is_interactable_at(&self, index: usize) -> bool {
        if let Some(start) = self.folded_owner(index) {
            return start == index;
        }
        match self.entries.get(index) {
            Some(Entry::Tool(card)) => match self.tool_view(index) {
                ToolView::Card => card.has_result() || card.live_tail.is_some(),
                ToolView::GroupHead { .. } | ToolView::GroupFailure => true,
                ToolView::Hidden => false,
            },
            Some(Entry::User { fold: Some(_), .. }) => true,
            Some(Entry::Summary(_) | Entry::TaskReceipt(_)) => self.entry_visible(index),
            _ => false,
        }
    }

    /// A task ended abnormally: nothing will ever finish these cards, so stop
    /// showing them as spinning forever.
    pub fn abandon_running(&mut self, reason: &str) {
        self.finish_summary();
        let mut touched = false;
        for index in 0..self.entries.len() {
            let changed = match &mut self.entries[index] {
                Entry::Tool(card) if card.state.pending() => {
                    card.state = ToolState::Error;
                    card.output = reason.to_string();
                    card.change = Default::default();
                    card.receipt_offset = None;
                    card.revealed = false;
                    card.expanded = false;
                    card.live_tail = None;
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

    pub(super) fn summary_display(&self) -> SummaryDisplay {
        self.summary_display
    }

    pub(super) fn set_summary_display(&mut self, mode: SummaryDisplay) {
        if self.summary_display == mode {
            return;
        }
        self.summary_display = mode;
        let mut start = 0;
        while start < self.entries.len() {
            let (_, end) = self.turn_bounds(start).unwrap();
            self.set_summary_mode(start, end, SummaryChange::Display);
            start = end;
        }
    }

    pub(super) fn summary_at(&self, index: usize) -> Option<&Summary> {
        match self.entries.get(index) {
            Some(Entry::Summary(summary)) => Some(summary),
            _ => None,
        }
    }

    pub(super) fn summary_active(&self) -> bool {
        self.active_summary.is_some()
    }

    pub(super) fn summary_delta(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(index) = self.active_summary {
            if let Some(Entry::Summary(summary)) = self.entries.get_mut(index) {
                summary.text.push_str(text);
                self.stamps[index] = self.alloc_stamp();
                self.bump();
                return;
            }
        }
        if text.trim().is_empty() {
            return;
        }
        let (expanded, auto_expanded) = self
            .entries
            .iter()
            .rev()
            .take_while(|e| !matches!(e, Entry::User { .. }))
            .find_map(|e| match e {
                Entry::Summary(s) => Some((s.expanded, s.auto_expanded)),
                _ => None,
            })
            .unwrap_or((self.summary_display == SummaryDisplay::Expanded, false));
        self.active_summary = Some(self.entries.len());
        self.push_entry(Entry::Summary(Summary {
            text: text.to_owned(),
            state: if self.summary_display == SummaryDisplay::Hidden {
                SummaryState::Hidden
            } else {
                SummaryState::Live
            },
            expanded,
            auto_expanded,
            merged: false,
        }));
    }

    pub(super) fn finish_summary(&mut self) {
        let Some(index) = self.active_summary.take() else {
            return;
        };
        if let Some(Entry::Summary(summary)) = self.entries.get_mut(index) {
            summary.state = if self.summary_display == SummaryDisplay::Hidden {
                SummaryState::Hidden
            } else if summary.expanded {
                SummaryState::Expanded
            } else {
                SummaryState::Folded
            };
            self.stamps[index] = self.alloc_stamp();
            self.bump();
        }
    }

    pub(super) fn merge_summaries(&mut self) {
        self.finish_summary();
        if let Some((start, end)) = self.turn_bounds(self.entries.len()) {
            self.set_summary_mode(start, end, SummaryChange::Merge);
        }
    }

    pub(super) fn toggle_summaries(&mut self, index: usize) -> bool {
        let Some(summary) = self.summary_at(index) else {
            return false;
        };
        if !self.entry_visible(index) {
            return false;
        }
        let (start, end) = self.turn_bounds(index).unwrap();
        self.set_summary_mode(start, end, SummaryChange::Toggle(!summary.expanded));
        true
    }

    fn set_summary_mode(&mut self, start: usize, end: usize, change: SummaryChange) {
        let merge = matches!(change, SummaryChange::Merge);
        let finished = (start..end)
            .filter(|&i| {
                self.active_summary != Some(i)
                    && self.summary_at(i).is_some_and(|s| merge || s.merged)
            })
            .count();
        let mut first = true;
        let mut regroup = false;
        let mut changed = false;
        for index in start..end {
            let Entry::Summary(s) = &mut self.entries[index] else {
                continue;
            };
            let expanded = match change {
                SummaryChange::Display => match self.summary_display {
                    SummaryDisplay::Auto => s.auto_expanded,
                    SummaryDisplay::Expanded => true,
                    SummaryDisplay::Hidden => false,
                },
                SummaryChange::Toggle(expand) => {
                    s.auto_expanded = expand;
                    expand
                }
                SummaryChange::Merge => s.expanded,
            };
            s.merged |= merge && self.active_summary != Some(index);
            let state = if self.summary_display == SummaryDisplay::Hidden {
                SummaryState::Hidden
            } else if self.active_summary == Some(index) {
                SummaryState::Live
            } else if expanded {
                SummaryState::Expanded
            } else if !s.merged {
                SummaryState::Folded
            } else if std::mem::take(&mut first) {
                SummaryState::Merged(finished)
            } else {
                SummaryState::Hidden
            };
            if s.state != state || s.expanded != expanded {
                regroup |= s.state == SummaryState::Hidden || state == SummaryState::Hidden;
                s.state = state;
                s.expanded = expanded;
                self.stamps[index] = self.alloc_stamp();
                changed = true;
            }
        }
        if regroup {
            // Hidden summaries can join neighbouring tool runs. Only cards
            // in this turn may need different group headers and branches.
            let stamp = self.alloc_stamp();
            for index in start..end {
                if matches!(self.entries[index], Entry::Tool(_)) {
                    self.stamps[index] = stamp;
                }
            }
        }
        if changed {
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
        let timestamp = self.streaming_at.take();
        if self.streaming.trim().is_empty() {
            self.streaming.clear();
            return false;
        }
        let text = std::mem::take(&mut self.streaming);
        self.last_flush = Some(self.appended);
        self.push_assistant_at(text, timestamp);
        true
    }

    pub(super) fn flushed_since(&self, appended: usize) -> Option<usize> {
        self.last_flush.filter(|&id| id >= appended)
    }

    pub fn clear(&mut self) {
        self.live.get_mut().take();
        self.entries.clear();
        self.folded_turns.clear();
        self.command_summary = Default::default();
        self.archived.clear();
        self.stamps.clear();
        self.run_starts.clear();
        self.active_summary = None;
        self.streaming.clear();
        self.streaming_at = None;
        self.invalidate_layout();
        self.bump();
    }

    fn folded_owner(&self, index: usize) -> Option<usize> {
        let (&start, &end) = self.folded_turns.range(..=index).next_back()?;
        (index < end).then_some(start)
    }

    pub(super) fn turn_folded(&self, index: usize) -> bool {
        self.folded_owner(index).is_some()
    }

    /// Only a subsequent question closes a historical turn. A receipt
    /// alone is insufficient: the latest task can still acquire notices.
    fn foldable_turn(&self, index: usize) -> Option<(usize, usize)> {
        let (start, end) = self.turn_bounds(index)?;
        self.prompt_at(start)?;
        if end == self.entries.len()
            || self.entries[start..end].iter().any(|entry| {
                matches!(entry, Entry::Tool(card)
                if card.state.pending() || card.awaiting_approval || card.in_review())
            })
        {
            return None;
        }
        Some((start, end))
    }

    pub(super) fn can_fold_turn(&self, index: usize) -> bool {
        self.foldable_turn(index).is_some()
    }

    pub(super) fn fold_turn(&mut self, index: usize) -> bool {
        let Some((start, end)) = self.foldable_turn(index) else {
            return false;
        };
        if self.turn_folded(index) {
            return false;
        }
        self.folded_turns.insert(start, end);
        // Child entries keep their original cached rows. Only the question
        // changes from rich content to a single disclosure row and back.
        self.stamps[start] = self.alloc_stamp();
        self.bump();
        true
    }

    pub(super) fn reveal_turn(&mut self, index: usize) -> bool {
        let Some(start) = self.folded_owner(index) else {
            return false;
        };
        self.folded_turns.remove(&start);
        self.stamps[start] = self.alloc_stamp();
        self.bump();
        true
    }

    /// Tools and notices stay in the turn opened by the preceding question.
    pub(super) fn turn_bounds(&self, index: usize) -> Option<(usize, usize)> {
        let entry = index.min(self.entries.len().checked_sub(1)?);
        let start = self.entries[..=entry]
            .iter()
            .rposition(|e| matches!(e, Entry::User { .. }))
            .unwrap_or(0);
        let end = self.entries[entry + 1..]
            .iter()
            .position(|e| matches!(e, Entry::User { .. }))
            .map_or(self.entries.len(), |n| entry + 1 + n);
        Some((start, end))
    }

    pub(super) fn turn_target(&self, index: usize, direction: isize) -> Option<usize> {
        let (start, end) = self.turn_bounds(index)?;
        match direction {
            -1 => self.entries[..start]
                .iter()
                .rposition(|e| matches!(e, Entry::User { .. })),
            1 => (end < self.entries.len()).then_some(end),
            _ => (start..end).rfind(|&i| self.assistant_at(i).is_some()),
        }
    }

    pub(super) fn turn_number(&self, index: usize) -> Option<(usize, usize)> {
        let (start, _) = self.turn_bounds(index)?;
        self.prompt_at(start)?;
        let questions = |entries: &[Entry]| {
            entries
                .iter()
                .filter(|e| matches!(e, Entry::User { .. }))
                .count()
        };
        let number = questions(&self.entries[..=start]);
        Some((number, number + questions(&self.entries[start + 1..])))
    }

    pub(super) fn turn_label(&self, index: usize) -> Option<String> {
        self.turn_number(index)
            .map(|(number, total)| format!("Turn {number}/{total}"))
    }

    pub(super) fn last_assistant_index(&self) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::Assistant { .. }))
    }

    /// Text of the newest assistant answer (for `/copy`).
    pub fn last_assistant(&self) -> Option<&str> {
        self.assistant_at(self.last_assistant_index()?)
    }

    /// Resolve within one task even when providers reuse call IDs.
    pub(super) fn command_log(&self, task: u64, back: usize) -> Option<usize> {
        let end = self
            .entries
            .iter()
            .position(|e| matches!(e, Entry::TaskReceipt(r) if r.id == task))?;
        self.entries[..end]
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, e)| !matches!(e, Entry::User { .. } | Entry::TaskReceipt(_)))
            .filter_map(|(index, e)| match e {
                Entry::Tool(card) if card.name == "run_command" => Some(index),
                _ => None,
            })
            .nth(back.checked_sub(1)?)
    }

    /// Index of the newest tool card with a result (Ctrl+G opens it).
    pub fn last_tool(&self) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::Tool(card) if card.has_result()))
    }

    /// Index of the newest interactive card, receipt or long question.
    pub(super) fn last_interactable(&self) -> Option<usize> {
        (0..self.entries.len()).rfind(|&index| self.is_interactable_at(index))
    }

    /// Skip ordinary questions and cards folded behind a group header.
    /// Turn navigation still reaches every question.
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

    /// Aggregate modified files and their net `+added`/`-removed` counts from
    /// file-writing/patching tool cards in chronological order of first touch.
    pub fn touched_files(&self) -> Vec<TouchedFile> {
        let mut out: Vec<TouchedFile> = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let Entry::Tool(card) = entry else {
                continue;
            };
            if card.change.undone()
                || (card.name == "delete_file" && card.output.starts_with("dry run:"))
            {
                continue;
            }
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
                    if let Some(record) = &card.command_record {
                        return Some(record.output());
                    }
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
            .enumerate()
            .filter(|(i, entry)| {
                !matches!(entry, Entry::Summary(_))
                    && entry.is_visible(self.latest_index() == Some(*i), self.reading_prefs.stats)
            })
            .map(|(_, entry)| entry.plain())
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
            .filter(|entry| !matches!(entry, Entry::Summary(_)))
            .map(Entry::plain)
            .or_else(|| self.assistant_at(idx).map(str::to_owned))
    }

    pub(super) fn assistant_at(&self, index: usize) -> Option<&str> {
        match self.entries.get(index) {
            Some(Entry::Assistant { text, .. }) => Some(text),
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
                Entry::Assistant { text, .. } => Some(text),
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

    /// An empty find field doubles as a table of contents. Keep the same
    /// absolute IDs as text search, including when old messages are evicted.
    pub(super) fn prompts(&self) -> Vec<SearchHit> {
        let base = self.appended - self.entries.len();
        self.entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, entry)| {
                let Entry::User { text, .. } = entry else {
                    return None;
                };
                let preview: String = text.trim_start().chars().take(120).collect();
                Some(SearchHit {
                    entry: base + index,
                    preview: super::theme::sanitize_terminal(&preview).replace('\n', " "),
                })
            })
            .collect()
    }

    /// Align replay with the session catalog. Tools, notices and task
    /// receipts are view entries and do not count as conversation turns.
    pub(super) fn chat_turns(
        &self,
    ) -> impl DoubleEndedIterator<Item = (usize, crate::llm::Role, &str)> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| match entry {
                Entry::User { text, .. } | Entry::Steering { text } if !text.is_empty() => {
                    Some((i, crate::llm::Role::User, text.as_str()))
                }
                Entry::Assistant { text, .. } if !text.is_empty() => {
                    Some((i, crate::llm::Role::Assistant, text.as_str()))
                }
                _ => None,
            })
    }

    pub(super) fn prompt_at(&self, index: usize) -> Option<&str> {
        match self.entries.get(index) {
            Some(Entry::User { text, .. }) => Some(text),
            _ => None,
        }
    }

    pub(super) fn hit_label(&self, hit: &SearchHit) -> &'static str {
        let Some(index) = self.resolve_hit(hit) else {
            return "Expired";
        };
        match self.entries.get(index) {
            Some(Entry::User { .. }) => "Question",
            Some(Entry::Steering { .. }) => "Steer",
            Some(Entry::Assistant { .. }) | None => "Answer",
            Some(Entry::Tool(_)) => "Tool",
            Some(Entry::TaskReceipt(_)) => "Task",
            Some(Entry::Summary(_)) => "Summary",
            Some(Entry::Notice { .. } | Entry::Rule { .. }) => "Note",
        }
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
            if !entry.is_visible(self.latest_index() == Some(i), self.reading_prefs.stats) {
                continue;
            }
            let found = match entry {
                Entry::User { text, .. }
                | Entry::Assistant { text, .. }
                | Entry::Steering { text }
                | Entry::Notice { text, .. } => preview(text),
                Entry::Rule { label } => preview(label),
                Entry::Tool(card) => preview(&card.output)
                    .or_else(|| card.diff.as_deref().and_then(preview))
                    .or_else(|| preview(&format!("{} {}", card.name, card.summary))),
                Entry::TaskReceipt(receipt) => preview(&receipt.plain()),
                Entry::Summary(_) => None,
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

#[cfg(test)]
mod display_tests {
    use super::*;
    use crate::config::ToolDisplay;

    #[test]
    fn display_preserves_call_identity_and_keeps_diagnostics_next_to_long_commands() {
        let mut t = Transcript::new();
        let command = format!("cargo test {}", "feature-".repeat(30));
        t.queue_tool("a".into(), "run_command".into(), command.clone());
        t.queue_tool("b".into(), "run_command".into(), "echo marker".into());
        t.describe_call(
            "a",
            Some("Check".into()),
            serde_json::json!({"command":command}),
        );
        let raw = "exit code: 7\n--- stdout ---\nlog\n--- stderr ---\nMISSING-DEPENDENCY\n--- end (1 ms) ---";
        t.finish_tool("a", "run_command", true, raw, None, 1);
        t.finish_tool("b", "run_command", false, "marker-result", None, 1);
        let render = |mode| {
            t.set_tool_display(mode);
            t.rendered(super::super::theme::Theme::default(), 80)
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let compact = render(ToolDisplay::Compact);
        let line = compact.lines().find(|row| row.contains("Check")).unwrap();
        assert!(
            line.contains("cargo test")
                && line.contains("exit 7")
                && line.contains("MISSING-DEPENDENCY"),
            "{compact}"
        );
        assert_eq!(compact.lines().filter(|s| !s.trim().is_empty()).count(), 2);
        let hidden = render(ToolDisplay::Hidden);
        assert!(hidden.contains("MISSING-DEPENDENCY") && !hidden.contains("echo marker"));
        let smart = render(ToolDisplay::Smart);
        assert!(smart.contains("echo marker") && !smart.contains("marker-result"));
        let detailed = render(ToolDisplay::Detailed);
        assert!(detailed.contains("marker-result"));
        assert_eq!(t.tool_at(0).unwrap().output, raw);
        assert!(t.tool_at(1).unwrap().intent.is_none());
    }
}
