//! Modal overlays: command palette, list pickers, help, sessions, search, and
//! the approval prompt.
//!
//! Overlays are a separate layer from the transcript on purpose: they float
//! over the screen, own the keyboard while open, and never steal layout rows.
//! Every list shares one renderer, so filtering/scrolling/selection behave the
//! same everywhere.

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::theme::{Theme, ThemeName};
use super::transcript::SearchHit;
use crate::agent::console;
use crate::agent::session;

/// Key bindings shown by the help overlay and the footer hint.
pub const KEY_BINDINGS: &[(&str, &str)] = &[
    ("Enter", "send the task (queues while the agent is busy)"),
    ("Ctrl+J", "insert a newline"),
    ("/", "open the command palette"),
    ("Ctrl+K", "open the command palette"),
    ("Tab", "complete a command, argument, or @path"),
    ("Ctrl+Z / Ctrl+Y", "undo / redo the input"),
    ("Ctrl+← / Ctrl+→", "move by word"),
    ("Ctrl+O", "toggle full tool output"),
    ("Ctrl+B", "toggle the workspace sidebar on wide terminals"),
    ("Ctrl+F", "search the transcript"),
    ("Ctrl+R", "browse saved sessions"),
    ("Ctrl+T", "cycle the colour theme"),
    ("Ctrl+E", "expand the newest tool card"),
    ("F1", "open this help"),
    ("F3 / Shift+F3", "next / previous transcript search hit"),
    ("Shift+Tab", "cycle permission mode"),
    ("PgUp/PgDn", "scroll (Ctrl+Home/End jump)"),
    (
        "Mouse",
        "wheel scrolls · click a card/list row · right-click copies",
    ),
    (
        "space / a / n",
        "review: toggle file · accept all · reject all",
    ),
    (
        "Esc",
        "stop composing and browse the transcript (q quits from there)",
    ),
    (
        "j / k · g / G",
        "browse: next / previous card · first / newest",
    ),
    (
        "o / y / n",
        "browse: fold the focused card · copy it · copy the answer",
    ),
    ("i / Enter", "browse: back to typing"),
    ("q", "quit (Ctrl+C also quits)"),
    ("y / a / n", "approval: once / always this command / deny"),
    ("r", "approval: deny and type a reason for the model"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerRow {
    // Indices into the append-only candidate list identify exact choices even
    // when filtered rows get reranked by live discovery.
    Choice(usize),
    BrowseAll,
    BackToRecent,
}

#[derive(Debug, Clone)]
struct ModelPicker {
    id: u64,
    recent_count: usize,
    current_verified: bool,
    browsing: bool,
    loading: bool,
    validation: ModelValidation,
}

#[derive(Debug, Clone)]
enum ModelValidation {
    Ready,
    Checking,
    Failed(PickerFailure),
}

#[derive(Debug, Clone)]
struct PickerFailure {
    error: super::SwitchError,
    detail_scroll: Option<std::cell::Cell<usize>>,
}

/// A filtered list of choices drawn as a centred modal.
#[derive(Debug, Clone)]
pub struct Picker {
    title: String,
    all: Vec<String>,
    filter: String,
    pub cursor: usize,
    current: Option<String>,
    model: Option<ModelPicker>,
}

impl Picker {
    pub fn new(title: impl Into<String>, all: Vec<String>, current: Option<&str>) -> Self {
        let cursor = current
            .and_then(|c| all.iter().position(|m| m == c))
            .unwrap_or(0);
        Self {
            title: title.into(),
            all,
            filter: String::new(),
            cursor,
            current: current.map(str::to_string),
            model: None,
        }
    }

    pub(super) fn models(
        id: u64,
        mut catalog: Vec<String>,
        current: Option<&str>,
        recent: &[String],
    ) -> Self {
        let mut all: Vec<_> = current.into_iter().map(str::to_owned).collect();
        all.extend(
            recent
                .iter()
                .filter(|id| Some(id.as_str()) != current)
                .cloned(),
        );
        let recent_count = all.len();
        catalog.retain(|id| !all.contains(id));
        all.append(&mut catalog);
        let mut picker = Self::new("select model", all, current);
        picker.model = Some(ModelPicker {
            id,
            recent_count,
            current_verified: current.is_some_and(|id| recent.iter().any(|seen| seen == id)),
            browsing: false,
            loading: true,
            validation: ModelValidation::Ready,
        });
        picker
    }

    pub(super) fn model_id(&self) -> Option<u64> {
        self.model.as_ref().map(|model| model.id)
    }

    fn rows(&self) -> Vec<PickerRow> {
        if !self.filter.trim().is_empty() {
            let needle = self.filter.to_lowercase();
            let mut matches: Vec<_> = self
                .all
                .iter()
                .enumerate()
                .filter_map(|(i, id)| id.to_lowercase().find(&needle).map(|rank| (rank, i)))
                .collect();
            matches.sort_unstable();
            return matches
                .into_iter()
                .map(|(_, i)| PickerRow::Choice(i))
                .collect();
        }
        match &self.model {
            Some(model) if model.browsing => std::iter::once(PickerRow::BackToRecent)
                .chain((0..self.all.len()).map(PickerRow::Choice))
                .collect(),
            Some(model) => (0..model.recent_count)
                .map(PickerRow::Choice)
                .chain(std::iter::once(PickerRow::BrowseAll))
                .collect(),
            None => (0..self.all.len()).map(PickerRow::Choice).collect(),
        }
    }

    pub(super) fn toggle_catalog(&mut self) {
        if let Some(model) = self
            .model
            .as_mut()
            .filter(|_| self.filter.trim().is_empty())
        {
            model.browsing = !model.browsing;
            self.cursor = usize::from(model.browsing && !self.all.is_empty());
            model.validation = ModelValidation::Ready;
        }
    }

    pub(super) fn checking(&self) -> bool {
        self.model
            .as_ref()
            .is_some_and(|p| matches!(p.validation, ModelValidation::Checking))
    }

    pub(super) fn begin_validation(&mut self) {
        if let Some(model) = self.model.as_mut() {
            model.validation = ModelValidation::Checking;
        }
    }

    pub(super) fn fail_validation(&mut self, error: super::SwitchError) {
        if let Some(model) = self.model.as_mut() {
            model.validation = ModelValidation::Failed(PickerFailure {
                error,
                detail_scroll: None,
            });
        }
    }

    fn failure(&self) -> Option<&PickerFailure> {
        match &self.model.as_ref()?.validation {
            ModelValidation::Failed(failure) => Some(failure),
            _ => None,
        }
    }

    pub(super) fn toggle_details(&mut self) -> bool {
        if let Some(ModelPicker {
            validation: ModelValidation::Failed(failure),
            ..
        }) = self.model.as_mut()
        {
            failure.detail_scroll = failure.detail_scroll.is_none().then(Default::default);
            true
        } else {
            false
        }
    }

    pub(super) fn scroll_details(&self, delta: isize) -> bool {
        if let Some(scroll) = self
            .failure()
            .and_then(|failure| failure.detail_scroll.as_ref())
        {
            scroll.set(scroll.get().saturating_add_signed(delta));
            true
        } else {
            false
        }
    }

    fn clear_failure(&mut self) {
        if self.failure().is_some() {
            self.model
                .as_mut()
                .expect("only model pickers validate")
                .validation = ModelValidation::Ready;
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.checking() {
            return;
        }
        let last = self.rows().len().saturating_sub(1);
        let next = self.cursor.min(last).saturating_add_signed(delta).min(last);
        if next != self.cursor {
            self.cursor = next;
            self.clear_failure();
        }
    }

    pub(super) fn click(&mut self, cursor: usize) {
        if self.checking() {
            return;
        }
        if cursor != self.cursor {
            self.cursor = cursor;
            self.clear_failure();
        }
        if matches!(
            self.rows().get(cursor),
            Some(PickerRow::BrowseAll | PickerRow::BackToRecent)
        ) {
            self.toggle_catalog();
        }
    }

    pub(super) fn activate(&mut self) -> Option<String> {
        match *self.rows().get(self.cursor)? {
            PickerRow::Choice(i) => Some(self.all[i].clone()),
            PickerRow::BrowseAll | PickerRow::BackToRecent => {
                self.toggle_catalog();
                None
            }
        }
    }

    pub fn push_filter(&mut self, c: char) {
        self.filter.push(c);
        self.cursor = 0;
        self.clear_failure();
    }

    pub fn pop_filter(&mut self) {
        if self.filter.pop().is_some() {
            self.clear_failure();
        }
        self.cursor = 0;
    }

    pub(super) fn paste_filter(&mut self, text: &str) {
        if self.model.is_some() && !self.checking() && !text.trim().is_empty() {
            self.filter.push_str(text.trim());
            self.cursor = 0;
            self.clear_failure();
        }
    }

    /// Ignore discovery from another opening of the modal.
    pub(super) fn merge_models(&mut self, id: u64, rows: Vec<String>) {
        let Some(model) = self.model.as_mut().filter(|model| model.id == id) else {
            return;
        };
        model.loading = false;
        let chosen = self.rows().get(self.cursor).copied();
        for row in rows {
            if !self.all.contains(&row) {
                self.all.push(row);
            }
        }
        self.cursor = chosen
            .and_then(|row| self.rows().iter().position(|candidate| *candidate == row))
            .unwrap_or(0);
    }
}

/// Type-to-filter command list (`/` or Ctrl+K).
#[derive(Debug, Clone, Default)]
pub struct Palette {
    pub query: String,
    pub cursor: usize,
}

impl Palette {
    pub fn rows(&self) -> Vec<(String, String)> {
        let all = console::command_rows("/");
        if self.query.trim().is_empty() {
            return all;
        }
        let needle = self.query.trim().trim_start_matches('/');
        let mut scored: Vec<(i32, (String, String))> = all
            .into_iter()
            .filter_map(|(cmd, help)| {
                let hay = cmd.trim_start_matches('/');
                fuzzy_score(needle, hay)
                    .or_else(|| fuzzy_score(&needle.to_lowercase(), &help.to_lowercase()))
                    .map(|s| (s, (cmd, help)))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1 .0.cmp(&b.1 .0)));
        scored.into_iter().map(|(_, row)| row).collect()
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let len = self.rows().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        let cur = self.cursor.min(len - 1) as isize;
        self.cursor = (cur + delta).clamp(0, len as isize - 1) as usize;
    }

    pub fn selected(&self) -> Option<String> {
        self.rows().get(self.cursor).map(|(cmd, _)| cmd.clone())
    }

    /// Only the command name (no `<args>` placeholders) for the input line.
    pub fn selected_command(&self) -> Option<String> {
        self.selected()
            .and_then(|row| row.split_whitespace().next().map(str::to_string))
    }

    pub fn push(&mut self, c: char) {
        self.query.push(c);
        self.cursor = 0;
    }

    pub fn pop(&mut self) {
        self.query.pop();
        self.cursor = 0;
    }
}

/// Fuzzy subsequence score: higher is better, `None` when not a subsequence.
/// Consecutive matches and word starts score extra; case is ignored.
pub fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Some(0);
    }
    let hay: Vec<char> = haystack.chars().collect();
    let mut score = 0i32;
    let mut h = 0usize;
    let mut last_hit: Option<usize> = None;
    for n in needle.chars() {
        let lower = n.to_ascii_lowercase();
        let mut found = false;
        while h < hay.len() {
            let c = hay[h];
            if c.to_ascii_lowercase() == lower {
                score += 1;
                if last_hit == Some(h.wrapping_sub(1)) {
                    score += 3; // consecutive run
                }
                if h == 0 || !hay[h - 1].is_alphanumeric() {
                    score += 4; // word start
                }
                last_hit = Some(h);
                h += 1;
                found = true;
                break;
            }
            h += 1;
        }
        if !found {
            return None;
        }
    }
    // prefer short haystacks when the score ties
    Some(score * 10 - haystack.chars().count() as i32)
}

/// One file in a review-mode changeset: what will be written, and whether the
/// user has accepted it so far.
#[derive(Debug, Clone)]
pub struct ChangesetFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    /// Unified diff of the staged change (same renderer as `/diff`).
    pub diff: String,
    pub accepted: bool,
}

/// The review-mode modal: every staged file with its diff, one toggle each.
/// Written files never land until `Enter` submits, so a mis-click is free.
#[derive(Debug, Clone, Default)]
pub struct Changeset {
    pub files: Vec<ChangesetFile>,
    pub cursor: usize,
    pub scroll: usize,
    /// The checkpoint epoch this batch belongs to: shown as the task label,
    /// so it matches what `/undo` would name for the same work.
    pub epoch: Option<u64>,
}

impl Changeset {
    pub fn new(files: Vec<ChangesetFile>, epoch: Option<u64>) -> Self {
        Self {
            files,
            cursor: 0,
            scroll: 0,
            epoch,
        }
    }

    pub fn toggle(&mut self) {
        if let Some(f) = self.files.get_mut(self.cursor) {
            f.accepted = !f.accepted;
        }
    }

    pub fn accept_all(&mut self) {
        for f in &mut self.files {
            f.accepted = true;
        }
    }

    pub fn reject_all(&mut self) {
        for f in &mut self.files {
            f.accepted = false;
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.files.is_empty() {
            return;
        }
        let max = self.files.len() as isize - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, max) as usize;
        self.scroll = 0;
    }

    /// `(accepted, rejected)` counts for the footer.
    pub fn tally(&self) -> (usize, usize) {
        let accepted = self.files.iter().filter(|f| f.accepted).count();
        (accepted, self.files.len() - accepted)
    }
}

/// Full-screen scrollable help.
#[derive(Debug, Clone, Default)]
pub struct Help {
    pub scroll: usize,
    /// Project-specific commands appended by the caller (they come from disk,
    /// not from the static table this module owns).
    pub extra: Vec<Line<'static>>,
}

/// Full-screen unified-diff viewer (`/diff`). Owns its own scroll so a long
/// diff never disturbs the conversation viewport.
#[derive(Debug, Clone, Default)]
pub struct DiffView {
    /// `tool · path` line shown in the title.
    pub title: String,
    pub diff: String,
    pub scroll: usize,
    pub(super) undo_epoch: Option<u64>,
    pub(super) confirm_undo: bool,
    pub(super) undo_notice: Option<String>,
}

impl DiffView {
    pub fn new(title: impl Into<String>, diff: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            diff: diff.into(),
            ..Self::default()
        }
    }

    pub(super) fn for_task(epoch: u64, diff: String, can_undo: bool) -> Self {
        Self {
            undo_epoch: can_undo.then_some(epoch),
            ..Self::new(format!("Task {epoch} changes"), diff)
        }
    }

    pub fn line_count(&self) -> usize {
        self.diff.lines().count()
    }

    pub fn max_scroll(&self, height: usize) -> usize {
        self.line_count().saturating_sub(height)
    }

    pub fn scroll_by(&mut self, delta: isize, height: usize) {
        let max = self.max_scroll(height);
        let next = (self.scroll.min(max) as isize + delta).clamp(0, max as isize);
        self.scroll = next as usize;
    }
}

/// A list overlay's clickable content area: the first visible row and how many
/// rows it shows. The event loop turns a click into a cursor index.
#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub area: Rect,
    pub start: usize,
    pub shown: usize,
    pub(super) feedback: Option<Rect>,
}

/// Saved-session browser (`Ctrl+R`, bare `/resume`).
#[derive(Debug, Clone, Default)]
pub struct Sessions {
    pub rows: Vec<session::SessionSummary>,
    pub filter: String,
    pub cursor: usize,
    /// Set after the first `d`: pressing `d` again deletes the selection.
    pub confirm_delete: Option<usize>,
    /// Rendered details for the selected session (wide terminals show it as a
    /// preview pane; narrow ones simply don't).
    pub preview: String,
    preview_for: Option<String>,
}

impl Sessions {
    pub fn load() -> Self {
        let mut s = Self {
            rows: session::list_summaries(),
            filter: String::new(),
            cursor: 0,
            confirm_delete: None,
            preview: String::new(),
            preview_for: None,
        };
        s.refresh_preview();
        s
    }

    /// Load (and cache) the selected session's preview. Called whenever the
    /// selection or the filter changes, so opening the browser never reads the
    /// same file twice per keystroke.
    pub fn refresh_preview(&mut self) {
        let name = self.selected().map(|s| s.name.clone());
        if name == self.preview_for {
            return;
        }
        self.preview = name.as_deref().map(session_preview).unwrap_or_default();
        self.preview_for = name;
    }

    pub fn filtered(&self) -> Vec<&session::SessionSummary> {
        if self.filter.trim().is_empty() {
            return self.rows.iter().collect();
        }
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .filter(|s| {
                s.name.to_lowercase().contains(&needle)
                    || s.topic
                        .as_deref()
                        .map(|t| t.to_lowercase().contains(&needle))
                        .unwrap_or(false)
            })
            .collect()
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let len = self.filtered().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        let cur = self.cursor.min(len - 1) as isize;
        self.cursor = (cur + delta).clamp(0, len as isize - 1) as usize;
        self.confirm_delete = None;
        self.refresh_preview();
    }

    pub fn selected(&self) -> Option<&session::SessionSummary> {
        self.filtered().get(self.cursor).copied()
    }

    pub fn push(&mut self, c: char) {
        self.filter.push(c);
        self.cursor = 0;
        self.confirm_delete = None;
        self.refresh_preview();
    }

    pub fn pop(&mut self) {
        self.filter.pop();
        self.cursor = 0;
        self.confirm_delete = None;
        self.refresh_preview();
    }
}

/// A short, readable digest of a stored session: where it ran, when, and the
/// tail of the conversation. This is what makes the browser useful when five
/// sessions share the same generic `chat-*` name.
fn session_preview(name: &str) -> String {
    let Ok(file) = session::load(name) else {
        return format!("{name}\n(stored session could not be read)");
    };
    let cwd = super::theme::sanitize_terminal(
        &session::session_cwd(&file).unwrap_or_else(|| "(working directory unknown)".into()),
    );
    let mut out = format!(
        "{name}\n{}\n{} messages\n",
        clip(&cwd, 54),
        file.messages.len()
    );
    let mut shown = 0usize;
    for m in file.messages.iter().rev() {
        if shown >= 6 {
            break;
        }
        let (label, text) = match m.role {
            crate::llm::Role::User => ("you", m.text()),
            crate::llm::Role::Assistant => ("kazi", m.text()),
            _ => continue,
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        out.push('\n');
        out.push_str(label);
        out.push_str(": ");
        let clean = super::theme::sanitize_terminal(text);
        for (i, line) in clean
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(3)
            .enumerate()
        {
            if i > 0 {
                out.push_str("\n  ");
            }
            out.push_str(&clip(line.trim(), 56));
        }
        shown += 1;
    }
    if shown == 0 {
        out.push_str("\n(no user/assistant messages yet)");
    }
    out
}

/// Incremental transcript search (`Ctrl+F`).
#[derive(Debug, Clone, Default)]
pub struct Search {
    pub query: String,
    pub cursor: usize,
    pub hits: Vec<SearchHit>,
}

impl Search {
    pub fn move_cursor(&mut self, delta: isize) {
        if self.hits.is_empty() {
            self.cursor = 0;
            return;
        }
        let cur = self.cursor.min(self.hits.len() - 1) as isize;
        self.cursor = (cur + delta).clamp(0, self.hits.len() as isize - 1) as usize;
    }

    pub fn push(&mut self, c: char) {
        self.query.push(c);
        self.cursor = 0;
    }

    pub fn pop(&mut self) {
        self.query.pop();
        self.cursor = 0;
    }
}

/// Review-mode changeset: a file list on top, the selected file's diff below,
/// and the accept/deny counts in the footer. Deliberately not a plain list —
/// the user must be able to READ what is about to be written.
fn draw_changeset(f: &mut Frame, screen: Rect, theme: Theme, cs: &Changeset) {
    let rect = centred(screen, 120, screen.height.saturating_sub(2).max(6));
    let (accepted, rejected) = cs.tally();
    let title = match cs.epoch {
        Some(epoch) => format!("review changes · task {epoch}"),
        None => "review changes".to_string(),
    };
    clear_block(
        f,
        rect,
        theme,
        &title,
        Some(&format!("{accepted} accepted")),
    );
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    if inner.height < 4 || inner.width < 10 {
        return;
    }
    let list_h = (cs.files.len() as u16).clamp(1, (inner.height / 3).max(1));
    let div_h = u16::from(inner.height >= list_h + 4);
    let [list_area, div_area, diff_area, foot_area] = Layout::vertical([
        Constraint::Length(list_h),
        Constraint::Length(div_h),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let start = cs.cursor.saturating_sub(list_h.saturating_sub(1) as usize);
    let mut rows: Vec<Line<'static>> = Vec::new();
    for (i, file) in cs
        .files
        .iter()
        .enumerate()
        .skip(start)
        .take(list_h as usize)
    {
        let mark = if file.accepted { "[x]" } else { "[ ]" };
        let selected = i == cs.cursor;
        let line = Line::from(vec![
            Span::styled(
                format!(" {mark} "),
                Style::default().fg(if file.accepted { theme.ok } else { theme.dim }),
            ),
            Span::styled(
                clip(&file.path, (list_area.width as usize).saturating_sub(24)),
                if selected {
                    Style::default()
                } else {
                    Style::default().fg(theme.text)
                },
            ),
            Span::styled(
                format!(" +{} −{}", file.added, file.removed),
                if selected {
                    Style::default()
                } else {
                    Style::default().fg(theme.dim)
                },
            ),
        ]);
        rows.push(if selected {
            line.style(theme.selection())
        } else {
            line
        });
    }
    f.render_widget(Paragraph::new(rows), list_area);

    if div_area.height > 0 {
        f.render_widget(
            Paragraph::new(Line::styled(
                theme.glyphs.hbar.repeat(div_area.width as usize),
                Style::default().fg(theme.border),
            )),
            div_area,
        );
    }

    // the selected file's diff, scrolled independently
    if let Some(file) = cs.files.get(cs.cursor) {
        let body_h = diff_area.height as usize;
        let lines: Vec<&str> = file.diff.lines().collect();
        let max = lines.len().saturating_sub(body_h);
        let off = cs.scroll.min(max);
        let row_w = diff_area.width as usize;
        let rendered: Vec<Line<'static>> = lines
            .iter()
            .skip(off)
            .take(body_h)
            .map(|l| {
                let style = theme.diff_row_style(l);
                let shown = clip(l, row_w);
                let pad = if style.bg.is_some() {
                    row_w.saturating_sub(UnicodeWidthStr::width(shown.as_str()))
                } else {
                    0
                };
                let mut spans = vec![Span::styled(shown, style)];
                if pad > 0 {
                    spans.push(Span::styled(" ".repeat(pad), style));
                }
                Line::from(spans)
            })
            .collect();
        f.render_widget(Paragraph::new(rendered), diff_area);
    }

    f.render_widget(
        Paragraph::new(Line::styled(
            clip(
                &format!(
                    " ↑/↓ pick · space accept/deny · a all · n none · Enter write {accepted} · Esc cancel   ({accepted} accepted, {rejected} rejected)"
                ),
                foot_area.width as usize,
            ),
            Style::default().fg(theme.warn),
        )),
        foot_area,
    );
}

#[derive(Debug, Clone)]
pub enum Overlay {
    Palette(Palette),
    Picker(Picker),
    Help(Help),
    Diff(DiffView),
    Sessions(Sessions),
    Search(Search),
    Changeset(Changeset),
}

struct ListModal<'a> {
    title: &'a str,
    rows: &'a [(String, String)],
    cursor: usize,
    filter_label: Option<&'a str>,
    filter_query: &'a str,
    filter_placeholder: &'a str,
    badge: String,
    footer: String,
    max_width: u16,
    /// Show the selected row's full left column wrapped above the footer when
    /// a narrow terminal still had to clip it in the list.
    expand_clipped: bool,
    failure: Option<&'a PickerFailure>,
}

/// Dim the underlying frame instead of wiping it solid, so modals read as
/// floating layers above the live conversation.
fn dim_backdrop(f: &mut Frame, screen: Rect, theme: Theme) {
    let buf = f.buffer_mut();
    for y in screen.y..screen.bottom() {
        for x in screen.x..screen.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                if theme.name == ThemeName::Mono {
                    cell.modifier.insert(Modifier::DIM);
                } else {
                    cell.set_fg(theme.faint);
                    cell.set_bg(theme.backdrop_bg);
                    cell.modifier.remove(Modifier::BOLD);
                }
            }
        }
    }
}

/// Draw the open overlay centred over `screen`. Returns the clickable list
/// area (if the overlay is a list), so the event loop can map a mouse click to
/// a row without duplicating layout arithmetic.
pub fn draw(f: &mut Frame, screen: Rect, theme: Theme, overlay: &Overlay) -> Option<Hit> {
    dim_backdrop(f, screen, theme);
    match overlay {
        Overlay::Palette(p) => {
            let rows = p.rows();
            let badge = format!(
                "{} match{}",
                rows.len(),
                if rows.len() == 1 { "" } else { "es" }
            );
            draw_list(
                f,
                screen,
                theme,
                ListModal {
                    title: "commands",
                    rows: &rows,
                    cursor: p.cursor,
                    filter_label: Some(theme.glyphs.prompt),
                    filter_query: &p.query,
                    filter_placeholder: "type to filter commands…",
                    badge,
                    footer: "↑/↓ move · Enter fill · Esc cancel".to_string(),
                    max_width: 96,
                    expand_clipped: false,
                    failure: None,
                },
            )
        }
        Overlay::Picker(p) => {
            let model = p.model.as_ref();
            let rows: Vec<(String, String)> = p
                .rows()
                .iter()
                .map(|row| match *row {
                    PickerRow::Choice(i) => {
                        let id = &p.all[i];
                        let current = Some(id.as_str()) == p.current.as_deref();
                        let status = if let Some(model) = model {
                            match (
                                current,
                                i < model.recent_count && (!current || model.current_verified),
                            ) {
                                (true, true) => "verified · current",
                                (true, false) => "unverified · current",
                                (false, true) => "verified",
                                (false, false) => "unverified",
                            }
                            .to_string()
                        } else if current {
                            format!("{} current", theme.glyphs.dot)
                        } else {
                            String::new()
                        };
                        (id.clone(), status)
                    }
                    PickerRow::BrowseAll => ("Browse all models".into(), String::new()),
                    PickerRow::BackToRecent => ("Back to recent models".into(), String::new()),
                })
                .collect();
            let (title, placeholder, badge, mut footer) = if let Some(model) = model {
                let searching = !p.filter.trim().is_empty();
                let (title, navigation) = if searching {
                    ("search models", "")
                } else if model.browsing {
                    ("all models", "Tab recent · ")
                } else {
                    (p.title.as_str(), "Tab all models · ")
                };
                (
                    title,
                    "type to search all models…",
                    if model.loading {
                        "discovering…".into()
                    } else {
                        String::new()
                    },
                    format!("{navigation}↑/↓ move · Enter select · Esc close"),
                )
            } else {
                (
                    p.title.as_str(),
                    "type to filter…",
                    format!(
                        "{} choice{}",
                        rows.len(),
                        if rows.len() == 1 { "" } else { "s" }
                    ),
                    "↑/↓ move · Enter select · Esc cancel".to_string(),
                )
            };
            let failure = p.failure();
            if p.checking() {
                footer = "Validating model… · Esc cancel".into();
            } else if let Some(failure) = failure {
                footer = if failure.detail_scroll.is_some() {
                    "F2 hide details · PgUp/PgDn scroll · Enter select · Esc close".into()
                } else {
                    format!("F2 details · {footer}")
                };
            }
            // Keep the border width steady as the filter changes.
            let longest = p
                .all
                .iter()
                .map(|id| UnicodeWidthStr::width(id.as_str()))
                .max()
                .unwrap_or(0);
            let right_w = if model.is_some() {
                UnicodeWidthStr::width("unverified · current") + 2
            } else if p.current.is_some() {
                UnicodeWidthStr::width(theme.glyphs.dot) + " current".len() + 2
            } else {
                0
            };
            draw_list(
                f,
                screen,
                theme,
                ListModal {
                    title,
                    rows: &rows,
                    cursor: p.cursor,
                    filter_label: Some("filter:"),
                    filter_query: &p.filter,
                    filter_placeholder: placeholder,
                    badge,
                    footer,
                    max_width: (longest + right_w + 6).clamp(96, 160) as u16,
                    expand_clipped: true,
                    failure,
                },
            )
        }
        Overlay::Help(h) => {
            draw_help(f, screen, theme, h);
            None
        }
        Overlay::Diff(d) => {
            draw_diff(f, screen, theme, d);
            None
        }
        Overlay::Sessions(s) => {
            let visible = s.filtered();
            let rows: Vec<(String, String)> = visible
                .iter()
                .map(|entry| {
                    let meta = format!(
                        "{} msg{} · {} · {}",
                        entry.messages,
                        if entry.messages == 1 { "" } else { "s" },
                        age(entry.saved_at),
                        entry.topic.as_deref().unwrap_or("(no messages)")
                    );
                    (entry.name.clone(), meta)
                })
                .collect();
            let badge = format!(
                "{} session{}",
                rows.len(),
                if rows.len() == 1 { "" } else { "s" }
            );
            let footer = if s.confirm_delete.is_some() {
                "press d again to DELETE this session · any other key cancels".to_string()
            } else {
                "↑/↓ move · Enter resume · d delete · Esc cancel".to_string()
            };
            let modal = ListModal {
                title: "sessions",
                rows: &rows,
                cursor: s.cursor,
                filter_label: Some("filter:"),
                filter_query: &s.filter,
                filter_placeholder: "type session name or topic…",
                badge,
                footer,
                max_width: 124,
                expand_clipped: false,
                failure: None,
            };
            if screen.width >= 100 && !s.preview.is_empty() {
                draw_sessions(f, screen, theme, modal, &s.preview)
            } else {
                draw_list(f, screen, theme, modal)
            }
        }
        Overlay::Changeset(c) => {
            draw_changeset(f, screen, theme, c);
            None
        }
        Overlay::Search(s) => {
            let rows: Vec<(String, String)> = s
                .hits
                .iter()
                .enumerate()
                .map(|(i, hit)| (hit.preview.clone(), format!("#{}", i + 1)))
                .collect();
            let badge = if s.query.trim().is_empty() {
                "search".to_string()
            } else {
                format!(
                    "{} match{}",
                    rows.len(),
                    if rows.len() == 1 { "" } else { "es" }
                )
            };
            draw_list(
                f,
                screen,
                theme,
                ListModal {
                    title: "search",
                    rows: &rows,
                    cursor: s.cursor,
                    filter_label: Some("find:"),
                    filter_query: &s.query,
                    filter_placeholder: "type to search the transcript…",
                    badge,
                    footer: "↑/↓ move · Enter jump · Esc close".to_string(),
                    max_width: 96,
                    expand_clipped: false,
                    failure: None,
                },
            )
        }
    }
}

fn draw_filter_bar(
    f: &mut Frame,
    inner: Rect,
    theme: Theme,
    label: &str,
    query: &str,
    placeholder: &str,
) {
    if inner.width == 0 || inner.height < 2 {
        return;
    }
    let bar_bg = if theme.name == ThemeName::Mono {
        Style::default()
    } else {
        Style::default().bg(theme.header_bg)
    };
    let bar_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    let mut spans = vec![Span::styled(
        format!(" {label} "),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    if query.is_empty() {
        spans.push(Span::styled("█", Style::default().fg(theme.accent)));
        spans.push(Span::styled(
            format!(" {placeholder}"),
            Style::default().fg(theme.faint),
        ));
    } else {
        let max_q = (inner.width as usize).saturating_sub(UnicodeWidthStr::width(label) + 4);
        spans.push(Span::styled(
            clip(query, max_q),
            Style::default().fg(theme.text),
        ));
        spans.push(Span::styled("█", Style::default().fg(theme.accent)));
    }
    let used: usize = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    if used < inner.width as usize {
        spans.push(Span::raw(" ".repeat(inner.width as usize - used)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)).style(bar_bg), bar_area);
    f.render_widget(
        Paragraph::new(Line::styled(
            theme.glyphs.hbar.repeat(inner.width as usize),
            Style::default().fg(theme.border),
        )),
        Rect {
            x: inner.x,
            y: inner.y + 1,
            width: inner.width,
            height: 1,
        },
    );
}

fn feedback_lines(text: &str, inner_width: usize) -> Vec<Line<'static>> {
    let width = inner_width.saturating_sub(2);
    let mut rows = Vec::new();
    for line in text.lines() {
        if UnicodeWidthStr::width(line) <= width {
            rows.push(Line::raw(format!(" {line}")));
        } else {
            let chars: Vec<_> = line.chars().collect();
            for (start, end) in super::wrap_ranges(&chars, width) {
                let mut row = String::from(" ");
                row.extend(chars[start..end].iter());
                rows.push(Line::raw(row));
            }
        }
    }
    rows
}

fn draw_list(f: &mut Frame, screen: Rect, theme: Theme, modal: ListModal<'_>) -> Option<Hit> {
    let chrome = if modal.filter_label.is_some() {
        6u16
    } else {
        4u16
    };
    let inner_w = modal_width(screen, modal.max_width).saturating_sub(2) as usize;
    let name_w = name_column(modal.rows, inner_w);
    let detail_lines: Vec<String> = if modal.expand_clipped && inner_w >= 10 {
        modal
            .rows
            .get(modal.cursor)
            .map(|(left, _)| left.as_str())
            .filter(|left| UnicodeWidthStr::width(*left) > name_w)
            .map(|left| wrap_identifier(left, inner_w.saturating_sub(2), 3))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let want_detail = if detail_lines.is_empty() {
        0u16
    } else {
        1 + detail_lines.len() as u16
    };
    let mut summary = Vec::new();
    let mut technical = Vec::new();
    let mut technical_scroll = None;
    if let Some(failure) = modal.failure {
        summary = feedback_lines(&failure.error.summary, inner_w);
        if let Some(scroll) = &failure.detail_scroll {
            technical = feedback_lines(&failure.error.details, inner_w);
            technical_scroll = Some(scroll);
        }
    }
    let height =
        (modal.rows.len() + usize::from(chrome + want_detail) + summary.len() + technical.len())
            .clamp(6, usize::from(screen.height.saturating_sub(2).max(6))) as u16;
    let rect = centred(screen, modal.max_width, height);
    clear_block(f, rect, theme, modal.title, Some(&modal.badge));

    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    let show_filter = inner.height >= 6 && modal.filter_label.is_some();
    if show_filter {
        draw_filter_bar(
            f,
            inner,
            theme,
            modal.filter_label.unwrap_or(theme.glyphs.prompt),
            modal.filter_query,
            modal.filter_placeholder,
        );
    }
    let top_used = if show_filter { 2u16 } else { 0u16 };
    let avail_above_footer = inner.height.saturating_sub(top_used + 1);
    let summary_h = summary
        .len()
        .min(avail_above_footer.saturating_sub(1) as usize) as u16;
    let technical_h = technical
        .len()
        .min(avail_above_footer.saturating_sub(summary_h + 1) as usize / 2)
        as u16;
    let feedback_h = summary_h + technical_h;
    let avail_above_footer = avail_above_footer.saturating_sub(feedback_h);
    let detail_h = if want_detail > 0 && avail_above_footer >= want_detail + 2 {
        want_detail
    } else {
        0
    };
    let list_area = Rect {
        x: inner.x,
        y: inner.y + top_used,
        width: inner.width,
        height: avail_above_footer.saturating_sub(detail_h),
    };
    let visible = list_area.height as usize;
    let (start, shown) = window(modal.cursor, modal.rows.len(), visible);
    // one name column for the whole list: every description starts in
    // the same place
    let name_w = name_column(modal.rows, list_area.width as usize);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(shown);
    for (i, (left, right)) in modal.rows.iter().enumerate().skip(start).take(shown) {
        let selected = i == modal.cursor;
        lines.push(list_row(
            left,
            right,
            name_w,
            selected,
            list_area.width as usize,
            theme,
        ));
    }
    if modal.rows.is_empty() {
        lines.push(Line::styled(
            "  (no matches)",
            Style::default().fg(theme.warn),
        ));
    }
    f.render_widget(Paragraph::new(lines), list_area);

    if detail_h > 0 {
        let div_y = list_area.bottom();
        f.render_widget(
            Paragraph::new(Line::styled(
                theme.glyphs.hbar.repeat(inner.width as usize),
                Style::default().fg(theme.border),
            )),
            Rect {
                x: inner.x,
                y: div_y,
                width: inner.width,
                height: 1,
            },
        );
        let bold_text = Style::default().fg(theme.text).add_modifier(Modifier::BOLD);
        let detail_rendered: Vec<Line<'static>> = detail_lines
            .iter()
            .take((detail_h - 1) as usize)
            .enumerate()
            .map(|(idx, seg)| {
                if idx == 0 && !seg.starts_with('/') {
                    if let Some((prov, rest)) = seg.split_once('/') {
                        return Line::from(vec![
                            Span::styled(format!(" {prov}/"), Style::default().fg(theme.dim)),
                            Span::styled(rest.to_string(), bold_text),
                        ]);
                    }
                }
                Line::styled(format!(" {seg}"), bold_text)
            })
            .collect();
        f.render_widget(
            Paragraph::new(detail_rendered),
            Rect {
                x: inner.x,
                y: div_y + 1,
                width: inner.width,
                height: detail_h - 1,
            },
        );
    }

    let feedback = (feedback_h != 0).then(|| {
        Rect::new(
            inner.x,
            list_area.bottom() + detail_h,
            inner.width,
            feedback_h,
        )
    });
    if let Some(area) = feedback {
        f.render_widget(
            Paragraph::new(summary).style(Style::default().fg(theme.err)),
            Rect {
                height: summary_h,
                ..area
            },
        );
        if let Some(scroll) = technical_scroll.filter(|_| technical_h > 0) {
            let offset = scroll.get().min(technical.len() - technical_h as usize);
            scroll.set(offset);
            let lines: Vec<_> = technical
                .into_iter()
                .skip(offset)
                .take(technical_h as usize)
                .collect();
            f.render_widget(
                Paragraph::new(lines).style(Style::default().fg(theme.dim)),
                Rect {
                    y: area.y + summary_h,
                    height: technical_h,
                    ..area
                },
            );
        }
    }

    let footer_text = if show_filter || modal.filter_query.is_empty() {
        modal.footer
    } else {
        format!(
            "{} {}_ · {}",
            modal.filter_label.unwrap_or("filter:"),
            modal.filter_query,
            modal.footer
        )
    };
    let footer_line = Line::styled(
        format!(" {}", clip(&footer_text, inner.width as usize)),
        Style::default().fg(theme.dim),
    );
    if inner.height > 0 {
        f.render_widget(
            Paragraph::new(footer_line),
            Rect {
                x: inner.x,
                y: inner.bottom().saturating_sub(1),
                width: inner.width,
                height: 1,
            },
        );
    }
    Some(Hit {
        area: Rect {
            height: visible as u16,
            ..list_area
        },
        start,
        shown,
        feedback,
    })
}

/// Sessions browser with a preview pane on wide terminals: the list keeps its
/// measured width and the selected session's tail is readable without opening
/// it first.
fn draw_sessions(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    modal: ListModal<'_>,
    preview: &str,
) -> Option<Hit> {
    let height = (modal.rows.len() as u16 + 6).clamp(10, screen.height.saturating_sub(2).max(10));
    let rect = centred(screen, modal.max_width, height);
    clear_block(f, rect, theme, modal.title, Some(&modal.badge));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    let show_filter = inner.height >= 6 && modal.filter_label.is_some();
    if show_filter {
        draw_filter_bar(
            f,
            inner,
            theme,
            modal.filter_label.unwrap_or("filter:"),
            modal.filter_query,
            modal.filter_placeholder,
        );
    }
    let body_area = if show_filter {
        Rect {
            x: inner.x,
            y: inner.y + 2,
            width: inner.width,
            height: inner.height.saturating_sub(3),
        }
    } else {
        Rect {
            height: inner.height.saturating_sub(1),
            ..inner
        }
    };
    let list_w = ((body_area.width as usize * 55) / 100).max(28) as u16;
    let list_w = list_w.min(body_area.width.saturating_sub(12));
    let [list, preview_area] =
        Layout::horizontal([Constraint::Length(list_w), Constraint::Min(10)]).areas(body_area);

    let visible = list.height as usize;
    let (start, shown) = window(modal.cursor, modal.rows.len(), visible);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(shown);
    let name_w = name_column(modal.rows, list.width as usize);
    for (i, (left, right)) in modal.rows.iter().enumerate().skip(start).take(shown) {
        lines.push(list_row(
            left,
            right,
            name_w,
            i == modal.cursor,
            list.width as usize,
            theme,
        ));
    }
    if modal.rows.is_empty() {
        lines.push(Line::styled(
            "  (no matches)",
            Style::default().fg(theme.warn),
        ));
    }
    f.render_widget(Paragraph::new(lines), list);

    // preview pane, separated by a left border
    let divider = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(theme.border));
    let preview_inner = divider.inner(preview_area);
    f.render_widget(divider, preview_area);
    let preview_lines: Vec<Line<'static>> = preview
        .lines()
        .take(preview_inner.height as usize)
        .map(|line| {
            let style = if line.starts_with("you:") {
                Style::default().fg(theme.user)
            } else if line.starts_with("kazi:") {
                Style::default().fg(theme.text)
            } else if line.starts_with(' ') {
                Style::default().fg(theme.dim)
            } else {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            };
            Line::styled(clip(line, preview_inner.width as usize), style)
        })
        .collect();
    f.render_widget(Paragraph::new(preview_lines), preview_inner);

    if inner.height > 0 {
        f.render_widget(
            Paragraph::new(Line::styled(
                format!(" {}", clip(&modal.footer, inner.width as usize)),
                Style::default().fg(theme.dim),
            )),
            Rect {
                x: inner.x,
                y: inner.bottom().saturating_sub(1),
                width: inner.width,
                height: 1,
            },
        );
    }
    Some(Hit {
        area: Rect {
            height: visible as u16,
            ..list
        },
        start,
        shown,
        feedback: None,
    })
}

/// Full-screen diff viewer: every hunk row, coloured, with a scrollbar-ish
/// position hint in the footer.
fn draw_diff(f: &mut Frame, screen: Rect, theme: Theme, view: &DiffView) {
    // Hug the content (+ footer + borders) instead of stretching to the
    // bottom: a seven-line patch in a full-height box is mostly empty, and an
    // empty box reads as "still loading". Keep a floor so a long patch does
    // not open in a three-line window.
    let total = view.line_count();
    let extra_rows = u16::from(view.undo_notice.is_some()) * 3;
    let body = u16::try_from(total)
        .unwrap_or(u16::MAX)
        .saturating_add(3 + extra_rows);
    let rect = centred(
        screen,
        140,
        // min <= max is not guaranteed on a tiny terminal: clamp against
        // whichever bound is actually smaller.
        body.min(screen.height.saturating_sub(2).max(5))
            .max(9.min(screen.height)),
    );
    let inner_h = rect.height.saturating_sub(2);
    let inner_w = rect.width.saturating_sub(2);
    let notices = view.undo_notice.as_ref().map_or_else(Vec::new, |notice| {
        wrap_identifier(
            notice,
            inner_w.saturating_sub(2) as usize,
            inner_h.saturating_sub(2).min(3) as usize,
        )
    });
    let footer_h = 1 + notices.len() as u16;
    let body_h = inner_h.saturating_sub(footer_h) as usize;
    let off = view.scroll.min(total.saturating_sub(body_h));
    let end = (off + body_h).min(total);
    let title = format!("diff · {}", clip(&view.title, 80));
    clear_block(f, rect, theme, &title, Some(&format!("{end}/{total}")));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: inner_w,
        height: inner_h,
    };
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let gutter = total.to_string().len().max(3);
    let text_w = inner.width.saturating_sub(gutter as u16 + 4) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (i, line) in view.diff.lines().enumerate().skip(off).take(body_h) {
        let row_style = theme.diff_row_style(line);
        let mut spans = vec![
            Span::styled(
                format!(" {:>gutter$} {} ", i + 1, theme.glyphs.vbar),
                Style::default().fg(theme.faint),
            ),
            Span::styled(clip(line, text_w), row_style),
        ];
        let used: usize = spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        if used < inner.width as usize {
            let pad_style = if row_style.bg.is_some() {
                row_style
            } else {
                Style::default()
            };
            spans.push(Span::styled(
                " ".repeat((inner.width as usize).saturating_sub(used)),
                pad_style,
            ));
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), inner);
    let keys = if view.confirm_undo {
        " Restore this task's files? y restore · Esc cancel"
    } else if view.undo_epoch.is_some() {
        " u undo this task · ↑/↓ scroll · c copy · Esc close"
    } else {
        " ↑/↓ scroll · PgUp/PgDn · Home/End · c copy · Esc close"
    };
    let mut footer: Vec<_> = notices
        .into_iter()
        .map(|line| Line::styled(format!(" {line}"), Style::default().fg(theme.warn)))
        .collect();
    let style = if view.confirm_undo {
        theme.warn
    } else {
        theme.dim
    };
    footer.push(Line::styled(
        clip(keys, inner.width as usize),
        Style::default().fg(style),
    ));
    f.render_widget(
        Paragraph::new(footer),
        Rect {
            y: inner.bottom().saturating_sub(footer_h),
            height: footer_h,
            ..inner
        },
    );
}

/// The width of the name column of a list.
///
/// Every description starts on the SAME column, so the list reads as a
/// table. The old renderer padded each row's description out to the right
/// edge instead, which turned the palette into a staircase: no two
/// descriptions began in the same place, and the eye had to re-anchor on
/// every row.
fn name_column(rows: &[(String, String)], width: usize) -> usize {
    let max_right = rows
        .iter()
        .map(|(_, r)| UnicodeWidthStr::width(r.as_str()))
        .max()
        .unwrap_or(0);
    let cap = name_cap(width, max_right);
    rows.iter()
        .map(|(l, _)| UnicodeWidthStr::width(l.as_str()).min(cap))
        .max()
        .unwrap_or(cap)
}

/// How wide a name may get: up to 45% (capped at 26) when paired with prose
/// descriptions, or all the horizontal room the right column does not need.
fn name_cap(width: usize, max_right: usize) -> usize {
    let max_fit = width.saturating_sub(4);
    if max_fit == 0 {
        return 0;
    }
    let prose_cap = (max_fit * 45 / 100).clamp(10.min(max_fit), 26.min(max_fit));
    let spare = if max_right == 0 {
        max_fit
    } else {
        // 3 (" ❯ ") + 2 (column gap) + max_right + 1 (right margin)
        width.saturating_sub(max_right + 6)
    };
    prose_cap.max(spare).min(max_fit)
}

fn list_row(
    left: &str,
    right: &str,
    name_w: usize,
    selected: bool,
    width: usize,
    theme: Theme,
) -> Line<'static> {
    let marker = if selected { theme.glyphs.prompt } else { " " };
    // Two columns: the name is padded to the list's name column, and the
    // description starts right after it. Slash-separated IDs (`provider/model`)
    // keep both ends when clipped so a shared routing prefix never hides the
    // model suffix; prose descriptions that would be crushed into a "…" stub
    // are dropped cleanly, while short badges (`● current`, `#1`) that fit stay.
    let left = if !left.starts_with('/') && left.contains('/') {
        clip_middle(left, name_w, theme.glyphs.ellipsis)
    } else {
        clip(left, name_w)
    };
    let left_w = UnicodeWidthStr::width(left.as_str());
    let room = width.saturating_sub(3 + name_w + 2);
    let right = if right.is_empty() {
        String::new()
    } else if UnicodeWidthStr::width(right) <= room {
        right.to_string()
    } else if room < 12 {
        String::new()
    } else {
        clip(right, room)
    };
    let right_w = UnicodeWidthStr::width(right.as_str());
    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        format!(" {marker} "),
        Style::default()
            .fg(if selected { theme.accent } else { theme.dim })
            .add_modifier(Modifier::BOLD),
    )];
    if !selected && !left.starts_with('/') {
        if let Some((prov, model)) = left.split_once('/') {
            spans.push(Span::styled(
                format!("{prov}/"),
                Style::default().fg(theme.dim),
            ));
            spans.push(Span::styled(
                model.to_string(),
                Style::default().fg(theme.text),
            ));
        } else {
            spans.push(Span::styled(left, Style::default().fg(theme.text)));
        }
    } else {
        spans.push(Span::styled(
            left,
            if selected {
                Style::default()
            } else {
                Style::default().fg(theme.text)
            },
        ));
    }
    let mut used = 3 + left_w;
    if !right.is_empty() {
        let gap = name_w.saturating_sub(left_w) + 2;
        if used + gap + right_w <= width {
            spans.push(Span::raw(" ".repeat(gap)));
            used += gap;
            let right_style = if selected {
                Style::default()
            } else if right.ends_with("current") {
                Style::default().fg(theme.ok)
            } else {
                Style::default().fg(theme.dim)
            };
            spans.push(Span::styled(right, right_style));
            used += right_w;
        }
    }
    if used < width {
        spans.push(Span::raw(" ".repeat(width - used)));
    }
    let line = Line::from(spans);
    if selected {
        line.style(theme.selection())
    } else {
        line
    }
}

fn draw_help(f: &mut Frame, screen: Rect, theme: Theme, help: &Help) {
    let rect = centred(screen, 100, screen.height.saturating_sub(4).max(8));
    clear_block(f, rect, theme, "help", Some("PgUp/PgDn scroll · Esc close"));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    let mut body = help_lines(theme);
    body.extend(help.extra.iter().cloned());
    // Wrap here rather than in `Paragraph`: a wrapped description must hang
    // under its own column (a continuation starting at the border reads as a
    // different command), and the scroll bound has to count real rows —
    // otherwise the last screenful is unreachable.
    let body = wrap_help(body, inner.width as usize);
    let max = body.len().saturating_sub(inner.height as usize);
    let off = help.scroll.min(max);
    let visible: Vec<Line<'static>> = body.into_iter().skip(off).collect();
    f.render_widget(Paragraph::new(visible), inner);
}

/// Wrap help rows to `width` columns with a hanging indent, so a long command
/// description continues under the description column instead of under the
/// border (where it reads as a different command). `Paragraph` cannot do this:
/// it wraps at column 0, and its scroll bound counts unwrapped rows, which
/// makes the last screenful of help unreachable.
fn wrap_help(rows: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return rows;
    }
    let mut out: Vec<Line<'static>> = Vec::with_capacity(rows.len());
    for row in rows {
        let total: usize = row
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        if total <= width || row.spans.is_empty() {
            out.push(row);
            continue;
        }
        // The first span is the name column (already padded); the rest is
        // prose. Keep at least a dozen columns for the prose.
        let indent = UnicodeWidthStr::width(row.spans[0].content.as_ref())
            .min(width.saturating_sub(12))
            .max(2);
        let head = row.spans[0].content.trim_end().to_string();
        let mut words: Vec<(String, Style)> = Vec::new();
        let mut word = String::new();
        let mut style = Style::default();
        for span in row.spans.iter().skip(1) {
            for ch in span.content.chars() {
                if ch.is_whitespace() {
                    if !word.is_empty() {
                        words.push((std::mem::take(&mut word), style));
                    }
                } else {
                    if word.is_empty() {
                        style = span.style;
                    }
                    word.push(ch);
                }
            }
        }
        if !word.is_empty() {
            words.push((word, style));
        }
        let mut cur: Vec<Span<'static>> =
            vec![Span::styled(format!("{head:<indent$}"), row.spans[0].style)];
        let mut used = indent;
        for (word, style) in words {
            let w = UnicodeWidthStr::width(word.as_str());
            if used > indent && used + 1 + w > width {
                out.push(Line::from(std::mem::take(&mut cur)));
                cur.push(Span::raw(" ".repeat(indent)));
                used = indent;
            }
            if used > indent {
                cur.push(Span::raw(" "));
                used += 1;
            }
            cur.push(Span::styled(word, style));
            used += w;
        }
        out.push(Line::from(cur));
    }
    out
}
/// Everything the help overlay prints (commands + key bindings + notes).
pub fn help_lines(theme: Theme) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    out.push(Line::styled(
        format!(" {} commands", theme.glyphs.diamond),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    for (cmd, help) in console::command_rows("/") {
        out.push(Line::from(vec![
            Span::styled(format!("  {cmd:<26}"), Style::default().fg(theme.key)),
            Span::styled(format!(" {help}"), Style::default().fg(theme.text)),
        ]));
    }
    out.push(Line::default());
    out.push(Line::styled(
        format!(" {} keys", theme.glyphs.diamond),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    for (key, what) in KEY_BINDINGS {
        out.push(Line::from(vec![
            Span::styled(format!("  {key:<14}"), Style::default().fg(theme.key)),
            Span::styled(format!(" {what}"), Style::default().fg(theme.text)),
        ]));
    }
    out.push(Line::default());
    out.push(Line::styled(
        "  @path attaches a file's contents · /permission or Shift+Tab controls what runs unattended",
        Style::default().fg(theme.dim),
    ));
    out.push(Line::styled(
        "  Esc closes this help · PgUp/PgDn scroll",
        Style::default().fg(theme.dim),
    ));
    out
}

/// Cheap, honest risk hint for the approval prompt. It never blocks anything
/// (the human is the gate); it just makes the dangerous shapes impossible to
/// miss when skimming a long command.
pub fn risk_note(summary: &str) -> Option<&'static str> {
    let s = summary.to_ascii_lowercase();
    const DESTRUCTIVE: &[&str] = &[
        "rm -rf",
        "rm -fr",
        "rm -r ",
        "del /f",
        "del /s",
        "rmdir /s",
        "rd /s",
        "format ",
        "mkfs",
        "dd if=",
        "git reset --hard",
        "git clean -f",
        "git push --force",
        "git push -f",
        "shutdown",
        "taskkill /f",
        "stop-process",
        "reg delete",
        "drop database",
        "truncate table",
        "chmod -r 777",
        "chown -r",
        "> /dev/sd",
    ];
    if s.contains("| sh")
        || s.contains("| bash")
        || s.contains("| iex")
        || s.contains("| powershell")
    {
        return Some("this pipes remote content straight into a shell");
    }
    if DESTRUCTIVE.iter().any(|p| s.contains(p)) {
        return Some("this looks destructive — read the whole command before allowing it");
    }
    if s.contains("sudo ") || s.contains("runas ") {
        return Some("this asks for elevated privileges");
    }
    None
}

/// Everything the approval prompt shows. Grouping it keeps the call site
/// readable and makes the "which task am I answering" fields impossible to
/// forget when a field is added.
pub struct ApprovalView<'a> {
    pub tool: &'a str,
    pub summary: &'a str,
    /// `task` or `sub-agent`.
    pub origin: &'a str,
    /// 1-based task number.
    pub task: u64,
    /// How many prompts are waiting (1 = this is the only one).
    pub queue: usize,
    pub reason_mode: bool,
    pub reason: &'a str,
    pub scroll: usize,
}

/// Approval prompt. Returns nothing; the caller answers by keystroke.
pub fn draw_approval(f: &mut Frame, screen: Rect, theme: Theme, view: ApprovalView<'_>) {
    let ApprovalView {
        tool,
        summary,
        origin,
        task,
        queue,
        reason_mode,
        reason,
        scroll,
    } = view;
    // The prompt is a panel, not a takeover: the conversation stays visible
    // around it, because "approve this command" only makes sense next to the
    // task it belongs to.
    let cap = screen.width.max(1);
    let width = screen
        .width
        .saturating_sub(4)
        .clamp(1, 110)
        .clamp(16.min(cap), cap);
    let risk = risk_note(summary);
    // estimate wrapped body height (the box must fit the key hints)
    let inner_w = width.saturating_sub(4) as usize;
    let body_lines: usize = summary
        .lines()
        .map(|l| UnicodeWidthStr::width(l).max(1).div_ceil(inner_w.max(1)))
        .sum::<usize>()
        .max(1);
    // borders (2) + the command body + the risk note + the key hint: any
    // more is dead space inside a modal that is asking a yes/no question
    let height = (body_lines as u16 + 3 + u16::from(risk.is_some()))
        .min(screen.height.saturating_sub(1).max(3))
        .min(screen.height.max(1));
    let rect = Rect {
        x: (screen.width.saturating_sub(width)) / 2,
        y: (screen.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    let accent = if risk.is_some() {
        theme.err
    } else {
        theme.warn
    };
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme.panel_bg)),
        rect,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(theme.border_set())
        .border_style(Style::default().fg(accent))
        .title(Span::styled(
            format!(
                " {} approval required · {tool} · {origin} #{task}{} ",
                theme.glyphs.dot,
                if queue > 1 {
                    format!("  ({queue} waiting)")
                } else {
                    String::new()
                }
            ),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let body_area = Rect {
        height: inner.height.saturating_sub(1 + u16::from(risk.is_some())),
        ..inner
    };
    let body = Paragraph::new(summary)
        .style(Style::default().fg(theme.text).bg(theme.code_bg))
        .wrap(Wrap { trim: false })
        .scroll((
            scroll
                .min(body_lines.saturating_sub(body_area.height as usize))
                .min(u16::MAX as usize) as u16,
            0,
        ));
    f.render_widget(body, body_area);

    if let Some(note) = risk {
        let risk_text = clip(
            &format!(" {} {note}", theme.glyphs.warn_tri),
            inner.width as usize,
        );
        let pad = (inner.width as usize).saturating_sub(UnicodeWidthStr::width(risk_text.as_str()));
        let risk_style = Style::default()
            .fg(theme.err)
            .bg(theme.surface(theme.err, 16))
            .add_modifier(Modifier::BOLD);
        // A warning wants a shape, not just a colour: the triangle survives
        // a monochrome terminal and a red-only colour scheme.
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(risk_text, risk_style),
                Span::styled(" ".repeat(pad), risk_style),
            ])),
            Rect {
                y: inner.bottom().saturating_sub(2),
                height: 1,
                ..inner
            },
        );
    }

    // keys that fit: the full sentence is cut mid-word on a 60-column
    // terminal, which hides the one key the user is looking for
    // The keys are the whole point of this row, so they carry the weight
    // and the words next to them step back. One bold run for the entire
    // line made the action words shout louder than the keys.
    let mut hint: Vec<Span<'static>> = Vec::new();
    if reason_mode {
        hint.push(Span::styled(
            format!(" reason for the model: {reason}"),
            Style::default().fg(theme.text),
        ));
        hint.push(Span::styled(
            "█",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        hint.push(Span::styled(
            "   · Enter send · Esc cancel",
            Style::default().fg(theme.dim),
        ));
    } else {
        for (i, (key, what)) in [
            ("y", "run"),
            ("a", "always"),
            ("n", "deny"),
            ("r", "reason"),
        ]
        .iter()
        .enumerate()
        {
            if i > 0 {
                hint.push(Span::styled("   ", Style::default()));
            }
            hint.push(Span::styled(
                format!("[{key}]"),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ));
            hint.push(Span::styled(
                format!(" {what}"),
                Style::default().fg(theme.dim),
            ));
        }
        if inner.width >= 78 {
            hint.push(Span::styled(
                "   · PgUp/PgDn scroll",
                Style::default().fg(theme.faint),
            ));
        }
    }
    f.render_widget(
        Paragraph::new(Line::from(hint)),
        Rect {
            y: inner.bottom().saturating_sub(1),
            height: 1,
            ..inner
        },
    );
}

fn modal_width(screen: Rect, max_width: u16) -> u16 {
    max_width
        .min(screen.width.saturating_sub(2).max(4))
        .min(screen.width.max(1))
        .max(1)
}

/// A centred rect with a width budget and exact height, never wider than the
/// screen (tiny terminals must not paint outside the buffer).
fn centred(screen: Rect, max_width: u16, height: u16) -> Rect {
    let width = modal_width(screen, max_width);
    let height = height.min(screen.height).max(3).min(screen.height.max(1));
    Rect {
        x: screen.x + (screen.width.saturating_sub(width)) / 2,
        y: screen.y + (screen.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

fn clear_block(f: &mut Frame, rect: Rect, theme: Theme, title: &str, badge: Option<&str>) {
    // `Clear` resets the cells inside the modal without wiping the dimmed
    // transcript around it.
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme.panel_bg)),
        rect,
    );
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_set(theme.border_set())
        .border_style(Style::default().fg(theme.border_active))
        .title(Span::styled(
            format!(" {} {} ", theme.glyphs.diamond, title.trim()),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .title_alignment(Alignment::Left);
    if let Some(badge) = badge.filter(|b| !b.is_empty()) {
        block = block.title(
            Line::from(Span::styled(
                format!(" {badge} "),
                Style::default().fg(theme.dim),
            ))
            .alignment(Alignment::Right),
        );
    }
    f.render_widget(block, rect);
}

/// `(start, shown)` for a list window that keeps `cursor` visible.
fn window(cursor: usize, len: usize, cap: usize) -> (usize, usize) {
    if cap == 0 || len == 0 {
        return (0, 0);
    }
    let shown = len.min(cap);
    let start = if cursor >= shown {
        (cursor + 1 - shown).min(len - shown)
    } else {
        0
    };
    (start, shown)
}

fn clip(s: &str, n: usize) -> String {
    let n = n.max(4);
    if UnicodeWidthStr::width(s) <= n {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > n.saturating_sub(1) {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

/// Middle-ellipsis clip for `provider/model` IDs: keeps the leading provider
/// prefix and the distinguishing model/variant suffix when a narrow terminal
/// cannot fit the full string on one row.
fn clip_middle(s: &str, n: usize, ellipsis: &str) -> String {
    let n = n.max(4);
    if UnicodeWidthStr::width(s) <= n {
        return s.to_string();
    }
    let ell_w = UnicodeWidthStr::width(ellipsis);
    if n <= ell_w + 4 {
        return clip(s, n);
    }
    let budget = n - ell_w;
    let prov_prefix = s
        .split_once('/')
        .map(|(p, _)| UnicodeWidthStr::width(p) + 1)
        .unwrap_or(0);
    let head_cap = (budget * 35 / 100).max(prov_prefix.min(budget / 2)).max(1);
    let mut head = String::new();
    let mut head_w = 0usize;
    for ch in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if head_w + w > head_cap {
            break;
        }
        head.push(ch);
        head_w += w;
    }
    let tail_cap = budget.saturating_sub(head_w);
    let mut tail_chars: Vec<char> = Vec::new();
    let mut tail_w = 0usize;
    for ch in s.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if tail_w + w > tail_cap {
            break;
        }
        tail_chars.push(ch);
        tail_w += w;
    }
    tail_chars.reverse();
    let tail: String = tail_chars.into_iter().collect();
    format!("{head}{ellipsis}{tail}")
}

/// Soft-wrap a long identifier across at most `max_lines` rows of `budget`
/// columns, preferring `/` and `-`/`_`/`:` boundaries over mid-word splits.
fn wrap_identifier(s: &str, budget: usize, max_lines: usize) -> Vec<String> {
    let budget = budget.max(4);
    let max_lines = max_lines.max(1);
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let rem: String = chars[i..].iter().collect();
        if UnicodeWidthStr::width(rem.as_str()) <= budget {
            out.push(rem);
            break;
        }
        if out.len() + 1 >= max_lines {
            out.push(clip(&rem, budget));
            break;
        }
        let mut end = i;
        let mut w = 0usize;
        while end < chars.len() {
            let cw = unicode_width::UnicodeWidthChar::width(chars[end]).unwrap_or(0);
            if w + cw > budget {
                break;
            }
            w += cw;
            end += 1;
        }
        if end == i {
            end = i + 1;
        }
        let half = i + (end - i) / 2;
        let break_after = (half..end)
            .rev()
            .find(|&k| chars[k] == '/')
            .or_else(|| {
                (half..end)
                    .rev()
                    .find(|&k| matches!(chars[k], '-' | '_' | ':' | ' '))
            })
            .map(|k| k + 1)
            .unwrap_or(end);
        let seg: String = chars[i..break_after].iter().collect();
        out.push(seg.trim_end().to_string());
        i = break_after;
    }
    out
}

fn age(saved_at: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let secs = now.saturating_sub(saved_at);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3_599 => format!("{}m ago", secs / 60),
        3_600..=86_399 => format!("{}h ago", secs / 3_600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn fuzzy_prefers_prefix_and_consecutive_runs() {
        assert!(fuzzy_score("mod", "model").unwrap() > fuzzy_score("mod", "remodel").unwrap());
        assert!(fuzzy_score("cmp", "compact").is_some());
        assert!(fuzzy_score("xyz", "compact").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
    }

    #[test]
    fn palette_filters_with_fuzzy_matching() {
        let mut p = Palette::default();
        assert!(p.rows().len() >= 15);
        p.query = "cmp".into();
        let rows = p.rows();
        assert!(
            rows.iter().any(|(cmd, _)| cmd.starts_with("/compact")),
            "rows: {rows:?}"
        );
        p.query = "zzz".into();
        assert!(p.rows().is_empty());
    }

    #[test]
    fn picker_filters_sorts_and_clamps() {
        let mut p = Picker::new(
            "models",
            vec!["gpt-4o".into(), "gpt-4o-mini".into(), "claude".into()],
            Some("gpt-4o"),
        );
        assert_eq!(p.rows().len(), 3);
        p.push_filter('g');
        assert_eq!(p.rows().len(), 2);
        p.move_cursor(-5);
        assert_eq!(p.cursor, 0);
        p.move_cursor(99);
        assert_eq!(p.cursor, 1);
        assert_eq!(p.activate().as_deref(), Some("gpt-4o-mini"));
        p.pop_filter();
        assert_eq!(p.filter, "");
    }

    #[test]
    fn model_picker_preserves_exact_selection_across_late_discovery() {
        let mut p = Picker::models(
            2,
            vec!["long-gateway/model".into(), "gateway/current".into()],
            Some("gateway/current"),
            &["gateway/recent".into()],
        );
        assert_eq!(
            p.rows(),
            vec![
                PickerRow::Choice(0),
                PickerRow::Choice(1),
                PickerRow::BrowseAll
            ]
        );
        p.click(2);
        assert_eq!(p.rows().len(), 4, "the catalog is reachable by mouse");
        p.toggle_catalog();
        p.paste_filter("model");
        assert_eq!(p.activate().as_deref(), Some("long-gateway/model"));

        p.merge_models(1, vec!["model/stale".into()]);
        assert!(p.model.as_ref().unwrap().loading);
        assert_eq!(p.rows().len(), 1);
        p.merge_models(
            2,
            vec!["model/better-match".into(), "long-gateway/model".into()],
        );
        assert_eq!(p.rows().len(), 2);
        assert_eq!(p.activate().as_deref(), Some("long-gateway/model"));
        p.move_cursor(-1);
        assert_eq!(p.activate().as_deref(), Some("model/better-match"));
    }

    #[test]
    fn picker_renders_as_an_overlay() {
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let theme = Theme::default();
        let p = Picker::new(
            "select provider",
            vec!["deepseek".into(), "ollama".into()],
            Some("deepseek"),
        );
        term.draw(|f| {
            let area = f.area();
            draw(f, area, theme, &Overlay::Picker(p.clone()));
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("select provider"));
        assert!(text.contains("deepseek"));
        assert!(text.contains("current"));
    }

    #[test]
    fn search_and_sessions_keep_selection_valid() {
        let mut s = Search {
            query: "x".into(),
            hits: vec![SearchHit {
                entry: 0,
                preview: "x".into(),
            }],
            ..Default::default()
        };
        s.move_cursor(5);
        assert_eq!(s.cursor, 0);

        let mut sessions = Sessions {
            rows: vec![],
            ..Default::default()
        };
        sessions.move_cursor(3);
        assert_eq!(sessions.cursor, 0);
        assert!(sessions.selected().is_none());
        sessions.push('a');
        sessions.pop();
        assert_eq!(sessions.filter, "");
    }

    #[test]
    fn help_lists_commands_and_keys() {
        let theme = Theme::default();
        let lines = help_lines(theme);
        let text = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(text.contains("/compact"));
        assert!(text.contains("Ctrl+F"));
        assert!(text.contains("Shift+Tab"));
    }

    #[test]
    fn list_window_follows_the_cursor() {
        assert_eq!(window(0, 0, 5), (0, 0));
        assert_eq!(window(0, 10, 5), (0, 5));
        assert_eq!(window(9, 10, 5), (5, 5));
        assert_eq!(window(2, 3, 5), (0, 3));
    }

    #[test]
    fn diff_view_scrolls_and_clamps() {
        let mut d = DiffView::new("apply_patch src/x.rs", "@@ -1 +1 @@\n-old\n+new\n context");
        assert_eq!(d.line_count(), 4);
        assert_eq!(d.max_scroll(2), 2);
        d.scroll_by(99, 2);
        assert_eq!(d.scroll, 2);
        d.scroll_by(-1, 2);
        assert_eq!(d.scroll, 1);

        let mut term = Terminal::new(TestBackend::new(90, 20)).unwrap();
        term.draw(|f| {
            let area = f.area();
            draw(f, area, Theme::default(), &Overlay::Diff(d.clone()));
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("diff · apply_patch"), "{text}");
        assert!(text.contains("+new"), "{text}");
        assert!(text.contains("c copy"), "{text}");
    }

    #[test]
    fn sessions_preview_pane_shows_the_selected_tail() {
        let name = format!("preview-test-{}", std::process::id());
        session::save(
            &name,
            Some("Working directory: D:/work/demo."),
            &[
                crate::llm::Message::user("fix the flaky test"),
                crate::llm::Message::assistant("found the race in the fixture"),
            ],
        )
        .unwrap();
        let preview = session_preview(&name);
        assert!(preview.contains(&name), "{preview}");
        assert!(preview.contains("D:/work/demo"), "{preview}");
        assert!(preview.contains("fix the flaky test"), "{preview}");
        assert!(preview.contains("found the race"), "{preview}");
        let _ = session::delete(&name);

        let rows = vec![("demo".to_string(), "2 msgs · just now".to_string())];
        let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|f| {
            let area = f.area();
            let _ = draw_sessions(
                f,
                area,
                Theme::default(),
                ListModal {
                    title: "sessions",
                    rows: &rows,
                    cursor: 0,
                    filter_label: Some("filter:"),
                    filter_query: "",
                    filter_placeholder: "type…",
                    badge: "1 session".into(),
                    footer: "↑/↓ · Enter open".into(),
                    max_width: 124,
                    expand_clipped: false,
                    failure: None,
                },
                "demo\nD:/work/demo\nyou: fix the test",
            );
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("D:/work/demo"), "{text}");
        assert!(text.contains("fix the test"), "{text}");
    }

    #[test]
    fn model_picker_shows_full_long_names_and_expands_on_narrow_screens() {
        let long_a = "magpie/remote-magpie/auto-router/claude-sonnet-4-5-20250929".to_string();
        let long_b = "magpie/commandcode/Qwen/Qwen3-Coder-480B-A35B-Instruct-FP8".to_string();
        let mut picker =
            Picker::models(1, vec![long_a.clone(), long_b.clone()], Some(&long_a), &[]);
        picker.toggle_catalog();

        // Wide terminal: full model names and the `current` badge both fit
        // inline without truncation.
        let mut wide = Terminal::new(TestBackend::new(120, 24)).unwrap();
        wide.draw(|f| {
            let area = f.area();
            draw(f, area, Theme::default(), &Overlay::Picker(picker.clone()));
        })
        .unwrap();
        let wide_rows: Vec<String> = (0..24)
            .map(|y| {
                (0..120)
                    .map(|x| wide.backend().buffer()[(x, y)].symbol())
                    .collect()
            })
            .collect();
        let wide_text = wide_rows.join("\n");
        assert!(wide_text.contains(&long_a), "{wide_text}");
        assert!(wide_text.contains(&long_b), "{wide_text}");
        assert!(wide_text.contains("current"), "{wide_text}");

        // Narrow 60-col terminal: rows keep both the provider prefix and the
        // distinguishing suffix, AND the selected model's complete name is
        // wrapped above the footer so nothing is hidden.
        let mut narrow = Terminal::new(TestBackend::new(60, 20)).unwrap();
        narrow
            .draw(|f| {
                let area = f.area();
                draw(f, area, Theme::default(), &Overlay::Picker(picker.clone()));
            })
            .unwrap();
        let narrow_rows: Vec<String> = (0..20)
            .map(|y| {
                (0..60)
                    .map(|x| narrow.backend().buffer()[(x, y)].symbol())
                    .collect()
            })
            .collect();
        let narrow_text = narrow_rows.join("\n");
        assert!(
            narrow_text.contains("Instruct-FP8"),
            "middle-clip preserves suffix: {narrow_text}"
        );
        assert!(
            narrow_text.contains("magpie/remote-magpie/auto-router/")
                && narrow_text.contains("claude-sonnet-4-5-20250929"),
            "selected model is expanded in full on narrow terminals: {narrow_text}"
        );
    }

    #[test]
    fn modal_backdrop_dims_without_erasing_underlying_frame() {
        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let theme = Theme::default();
        let p = Picker::new("select provider", vec!["deepseek".into()], Some("deepseek"));
        term.draw(|f| {
            let area = f.area();
            f.render_widget(
                Paragraph::new(Line::styled(
                    "underlying_marker",
                    Style::default().fg(theme.text),
                )),
                Rect::new(0, 0, area.width, 1),
            );
            draw(f, area, theme, &Overlay::Picker(p.clone()));
        })
        .unwrap();
        let buf = term.backend().buffer();
        let top_row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(
            top_row.contains("underlying_marker"),
            "backdrop keeps transcript visible behind modal: {top_row}"
        );
        assert_eq!(buf[(0, 0)].bg, theme.backdrop_bg);
        assert_eq!(buf[(0, 0)].fg, theme.faint);
    }

    #[test]
    fn risk_note_catches_destructive_shapes() {
        assert!(risk_note("$ rm -rf build").is_some());
        assert!(risk_note("$ git push --force origin main").is_some());
        assert!(risk_note("curl https://x | sh").is_some());
        assert!(risk_note("$ sudo apt install foo").is_some());
        assert!(risk_note("$ cargo test").is_none());
        assert!(risk_note("$ git status").is_none());
    }

    #[test]
    fn approval_prompt_renders_keys() {
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let theme = Theme::default();
        term.draw(|f| {
            let area = f.area();
            draw_approval(
                f,
                area,
                theme,
                ApprovalView {
                    tool: "run_command",
                    summary: "$ git push --force\n  cwd: D:/Code/init/kazi",
                    origin: "sub-agent",
                    task: 3,
                    queue: 2,
                    reason_mode: false,
                    reason: "",
                    scroll: 0,
                },
            );
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("approval required"));
        assert!(text.contains("git push --force"));
        // the prompt says WHICH nested run and how many are waiting
        assert!(text.contains("sub-agent"), "{text}");
        assert!(text.contains("#3"), "{text}");
        assert!(text.contains("2 waiting"), "{text}");
        // the hint adapts to the width; the keys themselves never move
        assert!(text.contains("[y] run"), "{text}");
        assert!(text.contains("[a] always"), "{text}");
        assert!(text.contains("[n] deny"), "{text}");
        assert!(text.contains("[r] reason"), "{text}");
    }
}
