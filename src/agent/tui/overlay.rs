//! Modal overlays: command palette, list pickers, help, sessions, search, and
//! the approval prompt.
//!
//! Overlays are a separate layer from the transcript on purpose: they float
//! over the screen, own the keyboard while open, and never steal layout rows.
//! Every list shares one renderer, so filtering/scrolling/selection behave the
//! same everywhere.

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::theme::{Theme, ThemeName};
use super::{receipt, settings, Screen};

mod approval;
mod choices;
mod diff;
mod help;
mod list;
mod output;
mod queue;
mod sessions;
mod tasks;
#[cfg(test)]
mod tests;

pub use approval::{approval_height, draw_approval, ApprovalView, ApprovalViewport};
pub use choices::{fuzzy_score, Palette, Picker, Search};
pub use diff::{Changeset, ChangesetFile, DiffView};
pub use help::Help;
#[cfg(test)]
pub use help::{help_lines, KEY_BINDINGS};
pub use list::Hit;
pub(super) use list::{list_row, name_column, window};
pub(super) use output::{Action as ReaderAction, Kind as ReaderKind, OutputView};
pub(super) use queue::Queue;
pub use sessions::Sessions;
use tasks::Tasks;

#[derive(Debug, Clone)]
pub enum Overlay {
    Palette(Palette),
    Picker(Picker),
    Help(Help),
    Diff(DiffView),
    Output(OutputView),
    Queue(Queue),
    Sessions(Sessions),
    Search(Search),
    Changeset(Changeset),
    Settings(settings::SettingsPanel),
    Receipt(receipt::ReceiptPanel),
    Tasks(Tasks),
}

impl Overlay {
    pub(super) fn reader_mut(&mut self) -> Option<&mut OutputView> {
        match self {
            Self::Output(view) => Some(view),
            Self::Diff(view) if !view.confirm_undo => Some(&mut view.reader),
            Self::Receipt(panel) => Some(&mut panel.reader),
            Self::Sessions(browser) => browser.expanded.as_deref_mut(),
            _ => None,
        }
    }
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

/// Draw a document page or a floating control. Returns the clickable list
/// area (if the overlay is a list), so the event loop can map a mouse click to
/// a row without duplicating layout arithmetic.
pub(super) fn draw(f: &mut Frame, screen: Rect, ui: &Screen, overlay: &Overlay) -> Option<Hit> {
    let theme = ui.theme;
    dim_backdrop(f, screen, theme);
    match overlay {
        Overlay::Palette(p) => choices::draw_palette(f, screen, theme, p),
        Overlay::Picker(p) => choices::draw_picker(f, screen, ui, p),
        Overlay::Help(h) => {
            help::draw_help(f, screen, theme, h);
            None
        }
        Overlay::Diff(d) => {
            diff::draw_diff(f, screen, theme, d);
            None
        }
        Overlay::Output(view) => {
            view.draw(f, screen, theme, 0, view.shortcuts(), None);
            None
        }
        Overlay::Sessions(s) => sessions::draw_sessions(f, screen, theme, s),
        Overlay::Queue(panel) => queue::draw(f, screen, ui, panel),
        Overlay::Changeset(c) => diff::draw_changeset(f, screen, theme, c),
        Overlay::Search(s) => choices::draw_search(f, screen, theme, s),
        Overlay::Settings(panel) => settings::draw(f, screen, ui, panel),
        Overlay::Receipt(panel) => receipt::draw(f, screen, ui, panel),
        Overlay::Tasks(panel) => tasks::draw(f, screen, ui, panel),
    }
}

pub(super) fn modal_width(screen: Rect, max_width: u16) -> u16 {
    max_width
        .min(screen.width.saturating_sub(2).max(4))
        .min(screen.width.max(1))
        .max(1)
}

/// A centred rect with a width budget and exact height, never wider than the
/// screen (tiny terminals must not paint outside the buffer).
pub(super) fn centred(screen: Rect, max_width: u16, height: u16) -> Rect {
    let width = modal_width(screen, max_width);
    let height = height.min(screen.height).max(3).min(screen.height.max(1));
    Rect {
        x: screen.x + (screen.width.saturating_sub(width)) / 2,
        y: screen.y + (screen.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

pub(super) fn clear_block(
    f: &mut Frame,
    rect: Rect,
    theme: Theme,
    title: &str,
    badge: Option<&str>,
) {
    // `Clear` resets the cells inside the modal without wiping the dimmed
    // transcript around it.
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(theme.body().bg(theme.panel_bg)),
        rect,
    );
    let room = usize::from(rect.width.saturating_sub(6));
    let badge = badge.filter(|text| !text.is_empty() && text.width() + 14 <= room);
    let title = clip(
        title.trim(),
        room.saturating_sub(badge.map_or(0, |text| text.width() + 3)),
    );
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_set(theme.border_set())
        .border_style(Style::default().fg(theme.border_active))
        .title(Span::styled(
            format!(" {} {title} ", theme.glyphs.diamond),
            Style::default()
                .fg(theme.heading)
                .add_modifier(Modifier::BOLD),
        ))
        .title_alignment(Alignment::Left);
    if let Some(badge) = badge {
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

pub(super) fn draw_shortcuts(frame: &mut Frame, area: Rect, theme: Theme, text: &str) {
    let line = shortcut_line(area, theme, text, |_, _| {});
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.header_bg)),
        area,
    );
}

fn shortcut_at(area: Rect, theme: Theme, text: &str, column: u16) -> Option<String> {
    let mut found = None;
    shortcut_line(area, theme, text, |range, key| {
        if range.contains(&usize::from(column.saturating_sub(area.x))) {
            found = Some(key.to_owned());
        }
    });
    found
}

fn shortcut_line(
    area: Rect,
    theme: Theme,
    text: &str,
    mut record: impl FnMut(std::ops::Range<usize>, &str),
) -> Line<'static> {
    let ascii = theme.glyphs.prompt == ">";
    let text = if ascii {
        text.replace("↑/↓", "Up/Down").replace("↑↓", "Up/Down")
    } else {
        text.to_owned()
    };
    let mut line = Line::raw(" ");
    let mut items = text.trim().split(" · ").peekable();
    let last = text.rsplit(" · ").next().unwrap_or_default();
    let width = usize::from(area.width);
    while let Some(item) = items.next() {
        let reserve = if items.peek().is_some() && last.starts_with("Esc") {
            last.width() + 3
        } else {
            0
        };
        let gap = if line.width() > 1 { 3 } else { 0 };
        if line.width() + item.width() + gap + reserve > width {
            if item.starts_with("Esc") && line.width() + gap + 3 <= width {
                let start = line.width() + gap;
                record(start..start + 3, "Esc");
                line.push_span(Span::styled(
                    if gap > 0 { "   Esc" } else { "Esc" },
                    theme.key_style(),
                ));
            }
            continue;
        }
        if gap > 0 {
            line.push_span(Span::styled(
                if ascii { " | " } else { " · " },
                Style::default().fg(theme.border),
            ));
        }
        let (key, action) = item.split_once(' ').unwrap_or((item, ""));
        record(line.width()..line.width() + item.width(), key);
        line.push_span(Span::styled(
            key.to_owned(),
            theme.key_style().add_modifier(Modifier::BOLD),
        ));
        if !action.is_empty() {
            line.push_span(Span::styled(
                format!(" {action}"),
                Style::default().fg(theme.dim),
            ));
        }
    }
    line
}

pub(super) fn compact_commands(rows: &mut [(String, String)], width: usize) {
    let cap = width.saturating_sub(42).clamp(12, 26);
    for (command, _) in rows {
        if command.width() > cap {
            if let Some(end) = command.find(' ') {
                command.truncate(end);
            }
        }
    }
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

/// Soft-wrap a long identifier across at most `max_lines` rows of `budget`
/// columns, preferring `/` and `-`/`_`/`:` boundaries over mid-word splits.
pub(super) fn wrap_identifier(s: &str, budget: usize, max_lines: usize) -> Vec<String> {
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
