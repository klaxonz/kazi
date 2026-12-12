use std::collections::HashMap;

#[cfg(test)]
use std::cell::Ref;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::markdown;
use super::super::theme::{Theme, ThemeName};
use super::receipt::FailureActions;
use super::text::spans_width;
use super::{clip_spans, tool, wrap_plain, Entry, Level, Transcript};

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
    /// Failed-receipt actions: row within the body plus its clickable hits.
    failure: Option<FailureActions>,
}

impl Slot {
    fn empty() -> Self {
        Self {
            stamp: 0,
            latest: false,
            body: None,
            failure: None,
        }
    }
}

pub(super) struct Layout {
    key: MeasureKey,
    /// Theme of the rows currently cached (colours only; heights survive).
    theme: ThemeName,
    slots: Vec<Slot>,
    measured_rows: usize,
    measured: usize,
}

impl Layout {
    fn new(key: MeasureKey, theme: ThemeName) -> Self {
        Self {
            key,
            theme,
            slots: Vec::new(),
            measured_rows: 0,
            measured: 0,
        }
    }

    /// Average measured body height, used only for the scrollbar's estimate of
    /// entries above the viewport.
    fn average(&self) -> usize {
        self.measured_rows
            .checked_div(self.measured)
            .unwrap_or(4)
            .max(1)
    }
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

/// Visible rows plus the anchor they start at. Failure actions carry a row
/// relative to `lines`, so callers never do absolute row arithmetic.
pub(in crate::agent::tui) struct Viewport {
    pub(in crate::agent::tui) lines: Vec<Line<'static>>,
    pub(in crate::agent::tui) owner: Vec<usize>,
    pub(in crate::agent::tui) failure_actions: Option<FailureActions>,
    pub(in crate::agent::tui) top: Anchor,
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
        if entry >= self.entries.len() || !self.entries[entry].is_visible() {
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
            if !self.entries[index].is_visible() {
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

    /// Move an anchor by `delta` rows (`> 0` toward newer content). `None`
    /// means the move ran past the end, i.e. the tail is in view again.
    /// Entries crossed are measured exactly; only what is scrolled through is
    /// ever rendered.
    pub(in crate::agent::tui) fn shift_anchor(
        &self,
        theme: Theme,
        width: u16,
        anchor: Anchor,
        delta: isize,
    ) -> Option<Anchor> {
        if delta == 0 || self.entries.is_empty() {
            return (delta == 0).then_some(anchor);
        }
        let mut guard = self.with_layout(theme, width);
        let layout = guard.as_mut()?;
        let mut index = anchor.0.min(self.entries.len().saturating_sub(1));
        let mut row = anchor.1;
        if delta > 0 {
            let mut remaining = delta.unsigned_abs();
            loop {
                if index >= self.entries.len() {
                    return None;
                }
                let (gap, body) = self.measure_block(layout, theme, width, index);
                let block = gap + body;
                if block == 0 {
                    index += 1;
                    row = 0;
                    continue;
                }
                let block = block.max(1);
                if row + remaining < block {
                    return Some((index, row + remaining));
                }
                remaining -= block - row;
                index += 1;
                row = 0;
            }
        }
        let mut remaining = delta.unsigned_abs();
        loop {
            if remaining <= row {
                return Some((index, row - remaining));
            }
            remaining -= row;
            // step to the previous visible entry
            loop {
                if index == 0 {
                    return Some((0, 0));
                }
                index -= 1;
                if self.entries[index].is_visible() {
                    break;
                }
            }
            let (gap, body) = self.measure_block(layout, theme, width, index);
            let block = gap + body;
            if block == 0 {
                row = 0;
                continue;
            }
            row = block;
        }
    }

    /// Rows above an entry, estimated from the average measured height. Only
    /// the scrollbar uses this; positioning never depends on it.
    pub(in crate::agent::tui) fn rows_above_estimate(
        &self,
        theme: Theme,
        width: u16,
        entry: usize,
    ) -> usize {
        let mut guard = self.with_layout(theme, width);
        let Some(layout) = guard.as_mut() else {
            return 0;
        };
        entry.saturating_mul(layout.average())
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
            failure_actions: None,
            top,
        };
        if rows == 0 || self.entries.is_empty() {
            return out;
        }
        let details = self.details.get();
        let mut guard = self.with_layout(theme, width);
        let Some(layout) = guard.as_mut() else {
            return out;
        };
        let mut index = top.0.min(self.entries.len().saturating_sub(1));
        let mut row = top.1;
        while index < self.entries.len() && out.lines.len() < rows {
            if !self.entries[index].is_visible() {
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
                    let (lines, _) = entry_lines(
                        &self.entries[index],
                        theme,
                        usize::from(width),
                        details,
                        latest,
                    );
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
            if out.failure_actions.is_none() {
                if let Some(actions) = &layout.slots[index].failure {
                    let absolute = gap + actions.row;
                    if absolute >= row {
                        let view_row = out.lines.len() + (absolute - row);
                        if view_row < rows {
                            out.failure_actions = Some(FailureActions {
                                row: view_row,
                                hits: actions.hits.clone(),
                            });
                        }
                    }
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
                layout.measured_rows = 0;
                layout.measured = 0;
                for slot in &mut layout.slots {
                    slot.body = None;
                    slot.failure = None;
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
            if let Some(body) = layout.slots[index].body.take() {
                layout.measured_rows = layout.measured_rows.saturating_sub(body);
                layout.measured = layout.measured.saturating_sub(1);
            }
            let (lines, failure) = entry_lines(
                &self.entries[index],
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
                slot.failure = failure;
            }
            layout.measured_rows += lines.len();
            layout.measured += 1;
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

    /// A prose entry after a run of tool cards starts with one blank row. The
    /// blank belongs to the entry's block so anchors never point between rows.
    fn gap_before(&self, index: usize) -> bool {
        let entry = &self.entries[index];
        if !entry.is_visible() || matches!(entry, Entry::Tool(_) | Entry::User { .. }) {
            return false;
        }
        for previous in (0..index).rev() {
            let entry = &self.entries[previous];
            if entry.is_visible() {
                return matches!(entry, Entry::Tool(_));
            }
        }
        false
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
        let mut after_tool = false;
        let latest = self.latest_index();
        for (idx, entry) in self.entries.iter().enumerate() {
            if !entry.is_visible() {
                starts.push(out.len());
                continue;
            }
            let is_tool = matches!(entry, Entry::Tool(_));
            if after_tool && !is_tool && !matches!(entry, Entry::User { .. }) {
                out.push(Line::default());
                owner.push(usize::MAX);
            }
            after_tool = is_tool;
            starts.push(out.len());
            let before = out.len();
            let (lines, _failure) = entry_lines(entry, theme, width, details, latest == Some(idx));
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

fn margin(width: usize) -> usize {
    usize::from(width >= 15)
}

pub(in super::super) fn answer_lines(text: &str, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let indent = margin(width);
    let gutter = if width >= 15 { indent + 2 } else { 0 };
    let mut rows = markdown::render(text, theme, width.saturating_sub(gutter));
    if gutter > 0 {
        let mut first = true;
        for row in &mut rows {
            if row.width() == 0 {
                continue;
            }
            let prefix = if first {
                first = false;
                Span::styled(
                    format!(" {} ", theme.glyphs.diamond),
                    Style::default().fg(theme.accent_alt),
                )
            } else {
                Span::raw(" ".repeat(gutter))
            };
            row.spans.insert(0, prefix);
        }
    }
    rows
}

/// Paint a turn's tint as whole rows.
///
/// `Paragraph` styles only the cells it writes, so a background set on the
/// text stops mid-row and looks torn. Each row is therefore: the page margin
/// (no tint) → one run that carries the tint from the band's left edge past
/// the text → the turn's own spans on top of it, with their foreground kept.
fn banded(lines: Vec<Line<'static>>, bg: Color, indent: usize, width: usize) -> Vec<Line<'static>> {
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
            spans.extend(line.spans.into_iter().map(|s| {
                let style = s.style.bg(bg);
                Span::styled(s.content, style)
            }));
            spans.push(Span::styled(
                " ".repeat(width.saturating_sub(spans_width(&spans))),
                Style::default().bg(bg),
            ));
            Line::from(spans)
        })
        .collect()
}

/// Render one entry's rows (without the separator that may precede it).
/// `FailureActions::row` is relative to the returned rows.
fn entry_lines(
    entry: &Entry,
    theme: Theme,
    width: usize,
    details: bool,
    latest: bool,
) -> (Vec<Line<'static>>, Option<FailureActions>) {
    let mut out = Vec::new();
    let failure = render_entry(entry, theme, width, details, &mut out, latest);
    (out, failure)
}

fn render_entry(
    entry: &Entry,
    theme: Theme,
    width: usize,
    details: bool,
    out: &mut Vec<Line<'static>>,
    latest: bool,
) -> Option<FailureActions> {
    let indent = margin(width);
    let inner = width.saturating_sub(indent);
    match entry {
        Entry::User { text } => {
            let bg = theme.surface(theme.user, 14);
            let prompt = Style::default().fg(theme.user).add_modifier(Modifier::BOLD);
            let rows = wrap_plain(
                text,
                theme.body(),
                inner.saturating_sub(1),
                vec![Span::styled(format!("{} ", theme.glyphs.prompt), prompt)],
                vec![Span::styled(format!("{} ", theme.glyphs.user_bar), prompt)],
            );
            out.push(Line::default());
            out.extend(banded(rows, bg, indent, width));
            out.push(Line::default());
        }
        Entry::Assistant { text } => out.extend(answer_lines(text, theme, width)),
        Entry::Tool(card) => tool::render(card, theme, width, details, indent, out),
        Entry::TaskReceipt(receipt) => return receipt.render(theme, width, indent, out, latest),
        Entry::Notice { level, text } => {
            let (mark, style) = match level {
                Level::Info => ("·", Style::default().fg(theme.dim)),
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
    None
}
