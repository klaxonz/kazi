use std::collections::HashMap;

use std::cell::Ref;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::composer::ComposerAction;
use super::super::markdown;
use super::super::theme::{Theme, ThemeName};
use super::receipt::RowActions;
use super::{clip_spans, tool, wrap_plain, Entry, Level, ToolOutcome, ToolView, Transcript};

/// Key for the full materialisation cache (`Transcript::rendered`).
#[cfg(test)]
pub(super) struct CacheKey {
    rev: u64,
    width: u16,
    theme: ThemeName,
    ascii: bool,
    details: bool,
}

#[cfg(test)]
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
#[cfg(test)]
pub(crate) struct Rendered {
    pub lines: Vec<Line<'static>>,
    /// Entry index for each row (`usize::MAX` = none).
    pub owner: Vec<usize>,
    /// Row offset of each entry, including receipts with no visible rows.
    pub starts: Vec<usize>,
}

/// What an entry's row count depends on. Colours do not change wrapping, so a
/// theme switch keeps every measured height and only repaints the viewport;
/// `ascii` is part of the key because the mono theme draws narrower glyphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MeasureKey {
    width: u16,
    ascii: bool,
    details: bool,
}

/// Entry heights are measured only as the viewport reaches them.
pub(super) struct Slot {
    stamp: u64,
    latest: bool,
    body: Option<usize>,
    /// One set per actionable row, before viewport clipping.
    actions: Vec<RowActions>,
    /// Measured independently of the first member's optional expanded output.
    group_rows: usize,
}

impl Slot {
    fn empty() -> Self {
        Self {
            stamp: 0,
            latest: false,
            body: None,
            group_rows: 0,
            actions: Vec::new(),
        }
    }
}

pub(super) struct Layout {
    key: MeasureKey,
    /// Theme of the rows currently cached (colours only; heights survive).
    theme: ThemeName,
    slots: Vec<Slot>,
    // The scrollbar uses one stable scale per layout revision. Measuring
    // another page must never change the size of the document.
    prefix: Vec<usize>,
    prefix_rev: Option<u64>,
}

impl Layout {
    fn new(key: MeasureKey, theme: ThemeName) -> Self {
        Self {
            key,
            theme,
            slots: Vec::new(),
            prefix: Vec::new(),
            prefix_rev: None,
        }
    }
}

pub(in crate::agent::tui) struct LiveRows {
    width: u16,
    theme: ThemeName,
    ascii: bool,
    gap: bool,
    entry: usize,
    pub(in crate::agent::tui) rows: Vec<Line<'static>>,
    pub(in crate::agent::tui) actions: Vec<RowActions>,
}

struct CachedLines {
    stamp: u64,
    /// Receipts render differently when they are the newest task.
    latest: bool,
    lines: Vec<Line<'static>>,
    used: u64,
}

/// Styled rows for entries near the viewport. Bounded: scrolling away drops
/// them and scrolling back renders that entry again.
#[derive(Default)]
pub(super) struct LineCache {
    map: HashMap<usize, CachedLines>,
    epoch: u64,
    key: Option<(MeasureKey, ThemeName)>,
}

/// How many off-window entries may keep styled rows around.
const CACHE_SLACK: usize = 6;
const CACHE_LIMIT: usize = 48;

impl LineCache {
    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.epoch = 0;
        self.key = None;
    }
}

/// Where a viewport starts: an entry and the row within its block (a prose
/// entry after a run of tools owns the blank separator as row 0).
pub(in crate::agent::tui) type Anchor = (usize, usize);

/// Visible rows with their owners. Actions carry a row
/// relative to `lines`, so callers never do absolute row arithmetic.
pub(in crate::agent::tui) struct Viewport {
    pub(in crate::agent::tui) lines: Vec<Line<'static>>,
    pub(in crate::agent::tui) owner: Vec<usize>,
    pub(in crate::agent::tui) actions: Vec<RowActions>,
    /// Visible row indices where a tool group's summary row was drawn. A
    /// click on one of these toggles the group; the rows below it open the
    /// individual cards.
    pub(in crate::agent::tui) group_headers: Vec<usize>,
}

impl Transcript {
    /// Render (with caching) the frozen transcript. Produces every row, so the
    /// screen uses [`Transcript::viewport`] instead; tests and one-shot copies
    /// use this to hold the whole conversation at once.
    #[cfg(test)]
    pub(crate) fn rendered(&self, theme: Theme, width: u16) -> Ref<'_, Rendered> {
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
        Ref::map(self.cache.borrow(), |c| {
            &c.as_ref().expect("cache just filled").1
        })
    }

    pub(in crate::agent::tui) fn live_rows(&self, theme: Theme, width: u16) -> Ref<'_, LiveRows> {
        let ascii = theme.glyphs.prompt == ">";
        let gap = !self.streaming.is_empty() && self.reply_gap(self.entries.len());
        let entry = self.appended;
        if self.live.borrow().as_ref().is_none_or(|cached| {
            (
                cached.width,
                cached.theme,
                cached.ascii,
                cached.gap,
                cached.entry,
            ) != (width, theme.name, ascii, gap, entry)
        }) {
            let (mut rows, mut actions) = if self.streaming.trim().is_empty() {
                (Vec::new(), Vec::new())
            } else {
                answer_lines(
                    &self.streaming,
                    theme,
                    width as usize,
                    entry,
                    self.starts_reply(self.entries.len()),
                )
            };
            if gap && !rows.is_empty() {
                rows.insert(0, Line::default());
                for action in &mut actions {
                    action.row += 1;
                }
            }
            *self.live.borrow_mut() = Some(LiveRows {
                width,
                theme: theme.name,
                ascii,
                gap,
                entry,
                rows,
                actions,
            });
        }
        Ref::map(self.live.borrow(), |cache| cache.as_ref().unwrap())
    }

    /// A search hit is indexed by entry, but a single answer can span many
    /// pages. Only lay out the selected entry, never the whole conversation.
    pub(in crate::agent::tui) fn match_row(
        &self,
        theme: Theme,
        width: u16,
        entry: usize,
        query: &crate::agent::session::catalog::Query,
    ) -> Option<usize> {
        let matches = |line: &Line<'_>| query.matches(&line.to_string());
        if entry == self.entries.len() {
            return self.live_rows(theme, width).rows.iter().position(matches);
        }
        let (lines, _, _) = self.entry_lines(
            entry,
            theme,
            usize::from(width),
            self.details.get(),
            self.latest_index() == Some(entry),
        );
        lines
            .iter()
            .position(matches)
            .map(|row| row + usize::from(self.gap_before(entry)))
    }

    /// Block rows (separator plus body) of one entry, measured on first use.
    pub(in crate::agent::tui) fn entry_rows(
        &self,
        theme: Theme,
        width: u16,
        entry: usize,
    ) -> usize {
        let mut guard = self.with_layout(theme, width);
        let Some(layout) = guard.as_mut() else {
            return 0;
        };
        if !self.entry_visible(entry) {
            return 0;
        }
        let (gap, body) = self.measure_block(layout, theme, width, entry);
        gap + body
    }

    /// Top anchor of a viewport whose bottom is `rows` rows above the end of
    /// the transcript. Walks back from the newest entry, so a fresh session
    /// measures one screenful, not its whole history.
    pub(in crate::agent::tui) fn anchor_from_bottom(
        &self,
        theme: Theme,
        width: u16,
        rows: usize,
    ) -> Anchor {
        if rows == 0 {
            return (0, 0);
        }
        let mut guard = self.with_layout(theme, width);
        let Some(layout) = guard.as_mut() else {
            return (0, 0);
        };
        let mut need = rows;
        let mut index = self.entries.len();
        while index > 0 {
            index -= 1;
            if !self.entry_visible(index) {
                continue;
            }
            let (gap, body) = self.measure_block(layout, theme, width, index);
            let block = gap + body;
            if block == 0 {
                continue;
            }
            if need > block {
                need -= block;
            } else {
                return (index, block - need);
            }
        }
        (0, 0)
    }

    /// The live reply immediately follows the last completed entry. Carry
    /// unused movement across that boundary in either direction.
    pub(in crate::agent::tui) fn shift_anchor(
        &self,
        theme: Theme,
        width: u16,
        (mut entry, mut row): Anchor,
        delta: isize,
    ) -> Anchor {
        let mut remaining = delta.unsigned_abs();
        if delta < 0 {
            while remaining > row {
                remaining -= row;
                let Some(previous) = self.previous_visible(entry) else {
                    return (entry, 0);
                };
                entry = previous;
                row = self.entry_rows(theme, width, entry);
            }
            return (entry, row - remaining);
        }
        while entry < self.entries.len() {
            let rows = self.entry_rows(theme, width, entry);
            let available = rows.saturating_sub(row);
            if remaining < available {
                break;
            }
            remaining -= available;
            entry += 1;
            row = 0;
        }
        (entry, row.saturating_add(remaining))
    }

    /// Map anchors onto a stable track without laying out unseen history.
    /// Heights known on first paint are exact. Off-screen blocks use a fixed
    /// weight until content or wrapping changes. Hidden cards occupy no space.
    pub(in crate::agent::tui) fn scroll_coordinates(
        &self,
        theme: Theme,
        width: u16,
        top: Anchor,
        tail: Anchor,
    ) -> (usize, usize) {
        let mut guard = self.with_layout(theme, width);
        let layout = guard.as_mut().unwrap();
        if layout.prefix_rev != Some(self.rev.get()) {
            layout.prefix.clear();
            layout.prefix.push(0);
            let mut total = 0;
            let latest = self.latest_index();
            let columns = usize::from(width).max(1);
            for (i, slot) in layout.slots.iter().enumerate() {
                if self.entry_visible(i) {
                    let height = slot
                        .body
                        .filter(|_| {
                            slot.stamp == self.stamps[i] && slot.latest == (latest == Some(i))
                        })
                        .unwrap_or_else(|| match &self.entries[i] {
                            Entry::User { text } => {
                                1 + usize::from(width >= 72)
                                    + estimated_plain_rows(
                                        text,
                                        columns.saturating_sub(question_inset(columns) + 1).max(1),
                                    )
                            }
                            Entry::Assistant { text } => {
                                usize::from(self.starts_reply(i))
                                    + estimated_plain_rows(text, columns)
                            }
                            _ => 1,
                        });
                    total += height + usize::from(self.gap_before(i));
                }
                layout.prefix.push(total);
            }
            layout.prefix_rev = Some(self.rev.get());
        }
        let coordinate = |(i, row): Anchor| {
            let start = layout.prefix[i];
            if row == 0 || i == self.entries.len() {
                return start + row;
            }
            let actual = layout.slots[i].body.unwrap_or(0) + usize::from(self.gap_before(i));
            start + row.saturating_mul(layout.prefix[i + 1] - start) / actual.max(1)
        };
        (coordinate(top), coordinate(tail))
    }

    /// Rows of the frozen transcript starting at `top`, laid out exactly like
    /// [`Transcript::rendered`]. Renders only the entries it touches.
    pub(in crate::agent::tui) fn viewport(
        &self,
        theme: Theme,
        width: u16,
        top: Anchor,
        rows: usize,
    ) -> Viewport {
        let mut out = Viewport {
            lines: Vec::new(),
            owner: Vec::new(),
            actions: Vec::new(),
            group_headers: Vec::new(),
        };
        if rows == 0 || self.entries.is_empty() {
            return out;
        }
        let details = self.details.get();
        let mut guard = self.with_layout(theme, width);
        let Some(layout) = guard.as_mut() else {
            return out;
        };
        let mut index = top.0;
        let mut row = top.1;
        while index < self.entries.len() && out.lines.len() < rows {
            if !self.entry_visible(index) {
                index += 1;
                row = 0;
                continue;
            }
            let (gap, body) = self.measure_block(layout, theme, width, index);
            let block = gap + body;
            if block == 0 {
                index += 1;
                row = 0;
                continue;
            }
            if row >= block {
                index += 1;
                row = 0;
                continue;
            }
            let stamp = layout.slots[index].stamp;
            let latest = layout.slots[index].latest;
            {
                let mut cache = self.lines.borrow_mut();
                let missing = cache
                    .map
                    .get(&index)
                    .is_none_or(|cached| cached.stamp != stamp || cached.latest != latest);
                if missing {
                    let (lines, _, _) =
                        self.entry_lines(index, theme, usize::from(width), details, latest);
                    self.note_render();
                    let epoch = cache.epoch.wrapping_add(1);
                    cache.epoch = epoch;
                    cache.map.insert(
                        index,
                        CachedLines {
                            stamp,
                            latest,
                            lines,
                            used: epoch,
                        },
                    );
                } else {
                    let epoch = cache.epoch.wrapping_add(1);
                    cache.epoch = epoch;
                    if let Some(cached) = cache.map.get_mut(&index) {
                        cached.used = epoch;
                    }
                }
            }
            let base = out.lines.len();
            for actions in &layout.slots[index].actions {
                let absolute = gap + actions.row;
                if absolute >= row && base + (absolute - row) < rows {
                    out.actions.push(RowActions {
                        row: base + (absolute - row),
                        hits: actions.hits.clone(),
                    });
                }
            }
            {
                let cache = self.lines.borrow();
                let Some(cached) = cache.map.get(&index) else {
                    index += 1;
                    row = 0;
                    continue;
                };
                for local in row..block {
                    if out.lines.len() >= rows {
                        break;
                    }
                    if gap == 1 && local == 0 {
                        out.lines.push(Line::default());
                        out.owner.push(usize::MAX);
                    } else if let Some(line) = cached.lines.get(local - gap) {
                        out.lines.push(line.clone());
                        out.owner.push(index);
                    }
                }
            }
            if self.is_group_header(index) {
                // The live process and its tail are part of the folded
                // header. A click there must never open the first call's
                // unrelated result, even after scrolling past the title.
                let header_rows = layout.slots[index].group_rows;
                let start = base + gap.saturating_sub(row);
                let end = base + (gap + header_rows).saturating_sub(row);
                out.group_headers.extend(start..end.min(rows));
            }
            row = 0;
            index += 1;
        }
        self.trim_cache(&out.owner);
        out
    }

    fn with_layout(&self, theme: Theme, width: u16) -> std::cell::RefMut<'_, Option<Layout>> {
        let key = MeasureKey {
            width,
            ascii: theme.glyphs.prompt == ">",
            details: self.details.get(),
        };
        if self.layout.borrow().is_none() {
            *self.layout.borrow_mut() = Some(Layout::new(key, theme.name));
        }
        let mut guard = self.layout.borrow_mut();
        {
            let layout = guard.as_mut().expect("layout just created");
            if layout.key != key {
                layout.key = key;
                layout.prefix_rev = None;
                for slot in &mut layout.slots {
                    slot.body = None;
                    slot.actions.clear();
                }
                self.lines.borrow_mut().clear();
            }
            if layout.theme != theme.name {
                layout.theme = theme.name;
                self.lines.borrow_mut().clear();
            }
            if layout.slots.len() != self.entries.len() {
                layout.slots.resize_with(self.entries.len(), Slot::empty);
            }
        }
        guard
    }

    /// Measure one entry's body when its stamp or "latest" flag moved. Styled
    /// rows are kept in the bounded line cache so a viewport that asked for
    /// them does not render the same entry twice.
    fn measure_block(
        &self,
        layout: &mut Layout,
        theme: Theme,
        width: u16,
        index: usize,
    ) -> (usize, usize) {
        let latest = self.latest_index();
        let latest_flag = latest == Some(index);
        let fresh = {
            let slot = &layout.slots[index];
            slot.body.is_none() || slot.stamp != self.stamps[index] || slot.latest != latest_flag
        };
        if fresh {
            let (lines, actions, group_rows) = self.entry_lines(
                index,
                theme,
                usize::from(width),
                self.details.get(),
                latest_flag,
            );
            self.note_render();
            let stamp = self.stamps[index];
            {
                let slot = &mut layout.slots[index];
                slot.stamp = stamp;
                slot.latest = latest_flag;
                slot.body = Some(lines.len());
                slot.actions = actions;
                slot.group_rows = group_rows;
            }
            self.store_lines(layout, theme.name, index, stamp, latest_flag, lines);
        }
        let body = layout.slots[index].body.unwrap_or(0);
        (usize::from(self.gap_before(index)), body)
    }

    fn store_lines(
        &self,
        layout: &Layout,
        theme: ThemeName,
        index: usize,
        stamp: u64,
        latest: bool,
        lines: Vec<Line<'static>>,
    ) {
        let mut cache = self.lines.borrow_mut();
        let key = (layout.key, theme);
        if cache.key != Some(key) {
            cache.map.clear();
            cache.epoch = 0;
            cache.key = Some(key);
        }
        let epoch = cache.epoch.wrapping_add(1);
        cache.epoch = epoch;
        cache.map.insert(
            index,
            CachedLines {
                stamp,
                latest,
                lines,
                used: epoch,
            },
        );
        if cache.map.len() > CACHE_LIMIT {
            let mut by_age: Vec<(u64, usize)> = cache
                .map
                .iter()
                .map(|(index, c)| (c.used, *index))
                .collect();
            by_age.sort_unstable();
            for (_, index) in by_age.into_iter().take(cache.map.len() - CACHE_LIMIT) {
                cache.map.remove(&index);
            }
        }
    }

    /// Bound styled rows to the viewport plus a little slack so memory follows
    /// the reader's position, not the session length.
    fn trim_cache(&self, owner: &[usize]) {
        let mut low = usize::MAX;
        let mut high = 0usize;
        for owner in owner {
            if *owner != usize::MAX {
                low = low.min(*owner);
                high = high.max(*owner);
            }
        }
        if low == usize::MAX {
            return;
        }
        let mut cache = self.lines.borrow_mut();
        cache
            .map
            .retain(|index, _| *index + CACHE_SLACK >= low && *index <= high + CACHE_SLACK);
    }

    /// Consecutive assistant chunks form one reply, including the live tail.
    fn starts_reply(&self, index: usize) -> bool {
        index == 0 || !matches!(self.entries[index - 1], Entry::Assistant { .. })
    }

    fn previous_visible(&self, index: usize) -> Option<usize> {
        let mut previous = index;
        while previous > 0 {
            previous -= 1;
            if self.entry_visible(previous) {
                return Some(previous);
            }
        }
        None
    }

    /// Jump to content, not the separator. The prompt's first blank row
    /// belongs to the user block, other gaps sit outside their entries.
    pub(in crate::agent::tui) fn content_offset(&self, index: usize) -> usize {
        usize::from(
            index < self.entries.len()
                && (matches!(self.entries[index], Entry::User { .. }) || self.gap_before(index)),
        )
    }

    fn reply_gap(&self, index: usize) -> bool {
        self.previous_visible(index).is_some_and(|previous| {
            matches!(self.entries[previous], Entry::Tool(_) | Entry::User { .. })
        })
    }

    fn gap_before(&self, index: usize) -> bool {
        let entry = &self.entries[index];
        if !self.entry_visible(index) || matches!(entry, Entry::User { .. }) {
            return false;
        }
        if matches!(entry, Entry::Assistant { .. }) {
            return self.reply_gap(index);
        }
        self.previous_visible(index).is_some_and(|previous| {
            let prev = &self.entries[previous];
            if matches!(entry, Entry::Tool(_)) {
                matches!(prev, Entry::Assistant { .. } | Entry::User { .. })
            } else {
                matches!(prev, Entry::Tool(_))
            }
        })
    }

    #[cfg(test)]
    pub(in crate::agent::tui) fn cached_entries(&self) -> usize {
        self.lines.borrow().map.len()
    }

    #[cfg(test)]
    fn render_all(&self, theme: Theme, width: usize) -> Rendered {
        let mut out: Vec<Line<'static>> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        let mut starts: Vec<usize> = Vec::with_capacity(self.entries.len());
        let details = self.details.get();
        let latest = self.latest_index();
        for idx in 0..self.entries.len() {
            if !self.entry_visible(idx) {
                starts.push(out.len());
                continue;
            }
            if self.gap_before(idx) {
                out.push(Line::default());
                owner.push(usize::MAX);
            }
            starts.push(out.len());
            let before = out.len();
            let (lines, _, _) = self.entry_lines(idx, theme, width, details, latest == Some(idx));
            out.extend(lines);
            owner.extend(std::iter::repeat_n(idx, out.len() - before));
        }
        Rendered {
            lines: out,
            owner,
            starts,
        }
    }
}

fn question_inset(width: usize) -> usize {
    if width >= 45 {
        8
    } else if width >= 18 {
        6
    } else {
        2
    }
}

fn estimated_plain_rows(text: &str, columns: usize) -> usize {
    text.split('\n')
        .map(|line| UnicodeWidthStr::width(line).div_ceil(columns).max(1))
        .sum::<usize>()
        .max(1)
}

fn answer_lines(
    text: &str,
    theme: Theme,
    width: usize,
    entry: usize,
    starts_reply: bool,
) -> (Vec<Line<'static>>, Vec<RowActions>) {
    let heading = usize::from(starts_reply);
    let mut actions = Vec::new();
    let (mut rows, links) = markdown::render(text, theme, width, |header| {
        let hit = |col, copy| {
            (
                col as u16,
                4,
                ComposerAction::Code {
                    entry,
                    block: header.block,
                    copy,
                },
            )
        };
        actions.push(RowActions {
            row: header.row + heading,
            hits: vec![hit(header.open, false), hit(header.copy, true)],
        });
    });
    for link in links {
        actions.push(RowActions {
            row: link.row + heading,
            hits: vec![(
                link.col as u16,
                link.width as u16,
                ComposerAction::Link(link.url),
            )],
        });
    }
    if starts_reply && !rows.is_empty() {
        rows.insert(
            0,
            Line::styled(theme.glyph("▚ kazi", "* kazi"), theme.heading_style()),
        );
    }
    (rows, actions)
}

/// A full-width surface uses the same display cells for selection and search
/// as the underlying text. Blank caps need no padding strings in the cache.
fn question(text: &str, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let pad = question_inset(width);
    let mark = Span::styled(theme.glyphs.user_bar, Style::default().fg(theme.user));
    let surface = Style::default().bg(theme.panel_bg);
    let mut lead = vec![mark.clone()];
    if pad >= 6 {
        lead.push(Span::styled(
            " You",
            theme.body().add_modifier(Modifier::BOLD),
        ));
    }
    lead.push(Span::raw(
        " ".repeat(pad.saturating_sub(super::text::spans_width(&lead))),
    ));
    let rest = vec![mark.clone(), Span::raw(" ".repeat(pad.saturating_sub(1)))];
    let mut rows = wrap_plain(text, theme.body(), width.saturating_sub(1), lead, rest);
    for line in &mut rows {
        line.style = surface;
    }
    if width >= 72 {
        let cap = Line::from(mark).style(surface);
        rows.insert(0, cap.clone());
        rows.push(cap);
    } else {
        rows.insert(0, Line::default());
    }
    rows
}

/// Render one entry's rows (without the separator that may precede it).
/// `RowActions::row` is relative to the returned rows.
impl Transcript {
    fn entry_lines(
        &self,
        index: usize,
        theme: Theme,
        width: usize,
        details: bool,
        latest: bool,
    ) -> (Vec<Line<'static>>, Vec<RowActions>, usize) {
        let mut group_rows = 0;
        let mut lines = Vec::new();
        let out = &mut lines;
        let mut actions = Vec::new();
        let entry = &self.entries[index];
        let indent = 0;
        let inner = width.saturating_sub(indent);
        match entry {
            Entry::User { text } => out.extend(question(text, theme, width)),
            Entry::Assistant { text } => {
                let id = self.appended - self.entries.len() + index;
                let (lines, actions) =
                    answer_lines(text, theme, width, id, self.starts_reply(index));
                return (lines, actions, 0);
            }
            Entry::Tool(card) => {
                let card_indent = indent + 2 * usize::from(self.group_start(index).is_some());
                match self.tool_view(index) {
                    ToolView::Hidden => return (lines, actions, group_rows),
                    ToolView::Card => {
                        let compact = self.group_start(index).is_some();
                        tool::render(card, theme, width, details, compact, card_indent, out);
                    }
                    ToolView::GroupHead { folded } => {
                        if let Some(summary) = self.group_summary(index) {
                            actions.extend(tool::render_group_head(
                                &summary, theme, width, indent, folded, details, out,
                            ));
                        }
                        group_rows = out.len();
                        if folded {
                            if !ToolOutcome::of(card).is_failure() {
                                return (lines, actions, group_rows);
                            }
                            tool::render_group_failure(card, theme, width, indent, out);
                        } else {
                            tool::render(card, theme, width, details, true, card_indent, out);
                        }
                    }
                    ToolView::GroupFailure => {
                        tool::render_group_failure(card, theme, width, indent, out)
                    }
                }
                if card.expanded {
                    actions.extend(tool::render_expanded(
                        card,
                        index,
                        theme,
                        width,
                        card_indent,
                        out,
                    ));
                }
            }
            Entry::TaskReceipt(receipt) => {
                actions.extend(receipt.render(theme, width, indent, out, latest));
            }
            Entry::Notice { level, text } => {
                let (mark, style) = match level {
                    Level::Info => (
                        if theme.glyphs.prompt == ">" {
                            "-"
                        } else {
                            "·"
                        },
                        Style::default().fg(theme.dim),
                    ),
                    Level::Success => (theme.glyphs.ok, Style::default().fg(theme.ok)),
                    Level::Warn => (theme.glyphs.warn_tri, Style::default().fg(theme.warn)),
                    Level::Error => (theme.glyphs.err, Style::default().fg(theme.err)),
                };
                let prefix = vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(format!("{mark} "), style.add_modifier(Modifier::BOLD)),
                ];
                let cont = vec![Span::raw(" ".repeat(indent + 2))];
                let body = if *level == Level::Error {
                    theme.body()
                } else {
                    style
                };
                out.extend(wrap_plain(text, body, width, prefix, cont));
            }
            Entry::Rule { label } => {
                // measure the label in columns, not bytes: a rule whose label has
                // a `·` or an em dash used to overflow the row and wrap
                let label_text = format!(" {label} ");
                let room = inner.saturating_sub(UnicodeWidthStr::width(label_text.as_str()));
                let side = room / 2;
                let bar_style = Style::default().fg(theme.border);
                out.push(Line::from(clip_spans(
                    vec![
                        Span::raw(" ".repeat(indent)),
                        Span::styled(theme.glyphs.hbar.repeat(side), bar_style),
                        Span::styled(label_text, Style::default().fg(theme.dim)),
                        Span::styled(theme.glyphs.hbar.repeat(room - side), bar_style),
                    ],
                    width,
                )));
            }
        }
        (lines, actions, group_rows)
    }
}
