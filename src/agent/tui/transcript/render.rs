use std::collections::HashMap;

use std::cell::Ref;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::composer::ComposerAction;
use super::super::markdown;
use super::super::theme::{Theme, ThemeName};
use super::receipt::RowActions;
use super::{
    clip_spans, tool, wrap_plain, Entry, Level, SummaryState, ToolOutcome, ToolView, Transcript,
};

mod summary;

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
            details: self.details(),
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
                answer_lines(&self.streaming, theme, width as usize, entry)
            };
            self.decorate_time(self.entries.len(), &mut rows, theme, usize::from(width));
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
            let (rows, _) = answer_lines(&self.streaming, theme, usize::from(width), self.appended);
            return rows
                .iter()
                .position(matches)
                .map(|row| row + usize::from(self.reply_gap(entry)));
        }
        let (lines, _, _) = self.entry_body(
            entry,
            theme,
            usize::from(width),
            self.details(),
            self.latest_index() == Some(entry),
        );
        lines
            .iter()
            .position(matches)
            .map(|row| row + self.gap_before(entry))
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

    /// Both drawing and dragging use this scale without laying out unseen history.
    /// Heights known on first paint are exact. Off-screen blocks use a fixed
    /// weight until content or wrapping changes. Hidden cards occupy no space.
    fn scroll_layout(&self, theme: Theme, width: u16) -> std::cell::RefMut<'_, Layout> {
        let mut layout = std::cell::RefMut::map(self.with_layout(theme, width), |l| {
            l.as_mut().expect("layout just created")
        });
        if layout.prefix_rev != Some(self.rev.get()) {
            let layout = &mut *layout;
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
                            Entry::User { .. } if self.turn_folded(i) => 1,
                            Entry::User { .. }
                                if matches!(self.question_fold(i), Some((true, _))) =>
                            {
                                3
                            }
                            Entry::User { text, .. } | Entry::Assistant { text, .. } => {
                                estimated_plain_rows(text, columns.saturating_sub(2).max(1))
                            }
                            Entry::Summary(s) if s.expanded => {
                                estimated_plain_rows(&s.text, columns.saturating_sub(4).max(1))
                            }
                            _ => 1,
                        });
                    total += height + self.gap_before(i);
                }
                layout.prefix.push(total);
            }
            layout.prefix_rev = Some(self.rev.get());
        }
        layout
    }

    /// Seek on the same scale as the thumb. Equal offsets belong to hidden
    /// entries. Skip them and measure only the block under the pointer.
    pub(in crate::agent::tui) fn scroll_anchor(
        &self,
        theme: Theme,
        width: u16,
        position: usize,
    ) -> Anchor {
        let mut layout = self.scroll_layout(theme, width);
        let i = layout.prefix.partition_point(|&start| start <= position) - 1;
        let offset = position - layout.prefix[i];
        if offset == 0 || i == self.entries.len() {
            return (i, offset);
        }
        let estimate = layout.prefix[i + 1] - layout.prefix[i];
        let (gap, body) = self.measure_block(&mut layout, theme, width, i);
        let actual = gap + body;
        let row = offset.saturating_mul(actual).div_ceil(estimate);
        (i, row.min(actual.saturating_sub(1)))
    }

    pub(in crate::agent::tui) fn scroll_coordinates(
        &self,
        theme: Theme,
        width: u16,
        top: Anchor,
        tail: Anchor,
    ) -> (usize, usize) {
        let layout = self.scroll_layout(theme, width);
        let coordinate = |(i, row): Anchor| {
            let start = layout.prefix[i];
            if row == 0 || i == self.entries.len() {
                return start + row;
            }
            let actual = layout.slots[i].body.unwrap_or(0) + self.gap_before(i);
            start + row.saturating_mul(layout.prefix[i + 1] - start) / actual.max(1)
        };
        // A previously unseen block can contain more rows than its estimate.
        // Keep the last reading position distinct from the live tail.
        let range = coordinate(tail).max(usize::from(tail != (0, 0)));
        let above = if top < tail {
            coordinate(top).min(range.saturating_sub(1))
        } else {
            range
        };
        (above, range)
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
        let details = self.details();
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
                    if local < gap {
                        out.lines.push(Line::default());
                        out.owner.push(usize::MAX);
                    } else if let Some(line) = cached.lines.get(local - gap) {
                        out.lines.push(line.clone());
                        out.owner.push(index);
                    }
                }
            }
            if self.is_group_header(index) {
                // The first child shares its owner's index with the title.
                // Only the title toggles the whole tree.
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
            details: self.details(),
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
                self.details(),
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
        (self.gap_before(index), body)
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

    /// Separators have no owner, selection or click target. Search and
    /// keyboard navigation always land on the first content row.
    pub(in crate::agent::tui) fn content_offset(&self, index: usize) -> usize {
        if index < self.entries.len() {
            self.gap_before(index)
        } else {
            0
        }
    }

    pub(in crate::agent::tui) fn reply_gap(&self, index: usize) -> bool {
        self.previous_visible(index).is_some_and(|previous| {
            if self.reading_prefs.density == crate::config::Density::Compact {
                // Unlike questions and cards, adjacent answers have no
                // leading marker or distinct surface to separate them.
                return matches!(self.entries[previous], Entry::Assistant { .. });
            }
            matches!(
                self.entries[previous],
                Entry::Tool(_) | Entry::Summary(_) | Entry::User { .. } | Entry::Assistant { .. }
            )
        })
    }

    pub(in crate::agent::tui) fn animate_tool(
        &self,
        owner: usize,
        line: &mut Line<'static>,
        theme: Theme,
        tick: usize,
    ) {
        match self.entries.get(owner) {
            Some(Entry::Summary(s)) if s.state == SummaryState::Live => {
                summary::animate(line, tick);
            }
            Some(Entry::Tool(card))
                if card.state == super::ToolState::Running || self.is_group_header(owner) =>
            {
                tool::animate(line, theme, tick);
            }
            _ => {}
        }
    }

    fn gap_before(&self, index: usize) -> usize {
        if !self.entry_visible(index) {
            return 0;
        }
        if matches!(self.entries[index], Entry::Assistant { .. }) {
            return usize::from(self.reply_gap(index));
        }
        if self.reading_prefs.density == crate::config::Density::Compact {
            return 0;
        }
        let Some(previous) = self.previous_visible(index) else {
            return 0;
        };
        let prev = &self.entries[previous];
        match &self.entries[index] {
            Entry::User { .. } => 1,
            Entry::Tool(card)
                if matches!(prev, Entry::Tool(previous) if previous.name == card.name)
                    && !self.details() =>
            {
                0
            }
            Entry::Tool(_) => usize::from(
                matches!(prev, Entry::Assistant { .. } | Entry::User { .. })
                    || (matches!(prev, Entry::Tool(_))
                        && self.run_starts[index] != self.run_starts[previous]
                        && self.run_start(index) != self.run_start(previous)),
            ),
            Entry::TaskReceipt(_) => usize::from(!matches!(prev, Entry::TaskReceipt(_))),
            _ => usize::from(matches!(
                prev,
                Entry::Tool(_) | Entry::User { .. } | Entry::Assistant { .. }
            )),
        }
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
        let details = self.details();
        let latest = self.latest_index();
        for idx in 0..self.entries.len() {
            if !self.entry_visible(idx) {
                starts.push(out.len());
                continue;
            }
            for _ in 0..self.gap_before(idx) {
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
) -> (Vec<Line<'static>>, Vec<RowActions>) {
    let inset = width.saturating_sub(1).min(2);
    let mut actions = Vec::new();
    let (mut rows, links) = markdown::render(text, theme, width.saturating_sub(inset), |header| {
        let hit = |col, copy| {
            (
                (col + inset) as u16,
                4,
                ComposerAction::Code {
                    entry,
                    block: header.block,
                    copy,
                },
            )
        };
        actions.push(RowActions {
            row: header.row,
            hits: vec![hit(header.open, false), hit(header.copy, true)],
        });
    });
    for link in links {
        actions.push(RowActions {
            row: link.row,
            hits: vec![(
                (link.col + inset) as u16,
                link.width as u16,
                ComposerAction::Link(link.url),
            )],
        });
    }
    for row in &mut rows {
        if !row.spans.is_empty() {
            row.spans.insert(0, Span::raw(" ".repeat(inset)));
        }
    }
    (rows, actions)
}

/// A collapsed turn is a single question row. Keep failures and the
/// disclosure visible even when the original prompt is thousands of cells.
fn turn_summary(text: &str, entries: &[Entry], theme: Theme, width: usize) -> Line<'static> {
    let commands = entries
        .iter()
        .filter_map(Entry::task_receipt)
        .find_map(|r| r.turn_command_outcomes());
    let (mut failed, mut exit) = commands.unwrap_or_default();
    let mut incomplete = false;
    let mut answered = false;
    let mut error = false;
    let mut warning = false;
    for entry in entries {
        match entry {
            Entry::Assistant { text, .. } => answered |= !text.trim().is_empty(),
            Entry::Tool(card) => {
                answered = false;
                match (ToolOutcome::of(card), card.command_record.as_deref()) {
                    (ToolOutcome::Failed | ToolOutcome::Done, Some(record))
                        if card.name == "run_command" =>
                    {
                        // Replays may have only the original command, with no
                        // receipt. Apply the same diagnostic test as the audit.
                        if commands.is_none() {
                            if super::first_diagnostic(record)
                                .is_some_and(super::is_error_diagnostic)
                                || (record.code.is_none() && card.state == super::ToolState::Error)
                            {
                                failed += 1;
                            } else {
                                exit = exit.or(record.code.filter(|&n| n != 0));
                            }
                        }
                    }
                    (ToolOutcome::Failed, _) => failed += 1,
                    (ToolOutcome::Done, _) => {}
                    _ => incomplete = true,
                }
            }
            Entry::TaskReceipt(receipt) => {
                answered |= receipt.status == super::TaskStatus::Completed;
                error |= receipt.status.failure().is_some() || receipt.check_failed();
                incomplete |= receipt.status != super::TaskStatus::Completed;
            }
            Entry::Notice {
                level: Level::Error,
                ..
            } => error = true,
            Entry::Notice {
                level: Level::Warn, ..
            } => warning = true,
            _ => {}
        }
    }
    let mut facts = Vec::new();
    if failed != 0 {
        facts.push(format!("{failed} failed"));
    } else if error {
        facts.push("failed".into());
    } else if warning && exit.is_none() {
        facts.push("warning".into());
    }
    if let Some(code) = exit {
        facts.push(format!("exit {code}"));
    }
    if incomplete || !answered {
        facts.push("incomplete".into());
    }
    let mark = theme.glyph("▸ ", "> ");
    let expand = "Expand";
    let status = if facts.is_empty() {
        String::new()
    } else {
        format!("{}{}", facts.join(theme.separator()), theme.separator())
    };
    let room = width.saturating_sub(mark.width() + expand.width() + 2);
    let status = theme.clip(&status, room.saturating_sub(4));
    let prompt = super::super::render::prompt_summary(
        text,
        room.saturating_sub(status.width()),
        theme.glyphs.ellipsis,
    );
    let ink = if failed > 0 || error {
        theme.err
    } else {
        theme.warn
    };
    let spans = vec![
        Span::styled(mark, Style::default().fg(theme.user)),
        Span::styled(prompt, theme.body()),
        Span::raw("  "),
        Span::styled(status, Style::default().fg(ink)),
        Span::styled(expand, theme.key_style()),
    ];
    Line::from(clip_spans(spans, width)).style(Style::default().bg(theme.panel_bg))
}

/// A single leading mark distinguishes the question even in monochrome.
/// Continuations, answers and the editor share the same text column.
fn question(
    text: &str,
    theme: Theme,
    width: usize,
    fold: Option<(bool, usize)>,
) -> Vec<Line<'static>> {
    let limit = if matches!(fold, Some((true, _))) {
        2
    } else {
        usize::MAX
    };
    let mut rows: Vec<_> = text
        .split('\n')
        .enumerate()
        .flat_map(|(i, line)| {
            let mut plain = super::super::theme::sanitize_terminal(line);
            // A single pasted log line may be megabytes long. A folded preview
            // only needs its first two rows and one row of lookahead.
            if limit == 2 {
                if let Some((end, _)) = plain.char_indices().nth(width * 3) {
                    plain.truncate(end);
                }
            }
            let prefix = if i == 0 {
                Span::styled(theme.glyph("› ", "> "), Style::default().fg(theme.user))
            } else {
                Span::raw("  ")
            };
            markdown::wrap_spans(
                vec![Span::styled(plain, theme.body())],
                width,
                vec![prefix],
                vec![Span::raw("  ")],
            )
        })
        .take(limit)
        .collect();
    if let Some((closed, n)) = fold {
        let unit = if n == 1 { "line" } else { "lines" };
        let (mark, action) = if closed {
            (theme.glyph("▸", ">"), "Expand")
        } else {
            (theme.glyph("▾", "v"), "Collapse")
        };
        let label = format!("  {mark} {n} {unit}{}{action}", theme.separator());
        rows.push(Line::from(Span::styled(
            theme.clip(&label, width),
            Style::default().fg(theme.dim),
        )));
    }
    for row in &mut rows {
        // Line style covers empty rows and trailing cells, bounded by the
        // transcript rect. Frame-local selection can replace this background.
        row.style = Style::default().bg(theme.panel_bg);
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
        let (mut rows, actions, groups) = self.entry_body(index, theme, width, details, latest);
        self.decorate_time(index, &mut rows, theme, width);
        (rows, actions, groups)
    }

    fn entry_body(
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
        let indent = if width >= 20 { 2 } else { 0 };
        let inner = width.saturating_sub(indent);
        match entry {
            Entry::User { text, .. } => {
                if let Some(&end) = self.folded_turns.get(&index) {
                    out.push(turn_summary(
                        text,
                        &self.entries[index + 1..end],
                        theme,
                        width,
                    ));
                } else {
                    out.extend(question(text, theme, width, self.question_fold(index)));
                }
            }
            Entry::Assistant { text, .. } => {
                let id = self.appended - self.entries.len() + index;
                let (lines, actions) = answer_lines(text, theme, width, id);
                return (lines, actions, 0);
            }
            Entry::Summary(segment) => {
                out.extend(summary::render(segment, theme, width, indent));
            }
            Entry::Tool(card) => {
                use crate::config::ToolDisplay;
                let mode = self.tool_display();
                let view = self.tool_view(index);
                if view == ToolView::Hidden {
                    return (lines, actions, group_rows);
                }
                if card.name == "search_files" && card.state == super::ToolState::Ok {
                    actions.extend(tool::search::render(
                        card, index, theme, width, mode, indent, out,
                    ));
                    return (lines, actions, group_rows);
                }
                let compact = mode == ToolDisplay::Compact && !card.expanded;
                let smart_success = mode == ToolDisplay::Smart
                    && card.state == super::ToolState::Ok
                    && !card.expanded;
                if !compact && !smart_success && tool::command::has_panel(card) {
                    actions.extend(tool::command::render(
                        card, index, theme, width, indent, details, out,
                    ));
                    return (lines, actions, group_rows);
                }
                if let ToolView::GroupHead { folded } = view {
                    if let Some(summary) = self.group_summary(index) {
                        tool::render_group_head(&summary, theme, width, indent, folded, out);
                    }
                    group_rows = out.len();
                    if folded && !ToolOutcome::of(card).is_failure() {
                        return (lines, actions, group_rows);
                    }
                }
                let branch = self
                    .group_start(index)
                    .map(|start| self.next_in_run(index, start).is_none());
                let card_indent = indent + 2 * usize::from(branch.is_some());
                if matches!(
                    view,
                    ToolView::GroupFailure | ToolView::GroupHead { folded: true }
                ) {
                    tool::render_group_failure(card, theme, width, indent + 2, None, out);
                } else {
                    let heading = out.len();
                    tool::render(card, theme, width, mode, branch, card_indent, out);
                    if card.state == super::ToolState::Error
                        && card.command_record.is_some()
                        && card.output.trim().is_empty()
                    {
                        actions.push(RowActions {
                            row: heading,
                            hits: vec![(
                                card_indent as u16,
                                out[heading].width() as u16,
                                super::super::composer::ComposerAction::Result(index),
                            )],
                        });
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
                actions.extend(receipt.render(
                    theme,
                    width,
                    indent,
                    out,
                    latest,
                    self.reading_prefs.stats,
                ));
            }
            Entry::Steering { text } => {
                let padding = vec![Span::raw(" ".repeat(indent + 2))];
                out.extend(wrap_plain(
                    &format!("Steer delivered{}{text}", theme.separator()),
                    Style::default().fg(theme.dim),
                    width,
                    padding.clone(),
                    padding,
                ));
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
