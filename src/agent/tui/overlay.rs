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
use ratatui::widgets::{Block, Borders, Clear};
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
mod sessions;
#[cfg(test)]
mod tests;

pub use approval::{approval_height, draw_approval, ApprovalView};
pub use choices::{fuzzy_score, Palette, Picker, Search};
pub use diff::{Changeset, ChangesetFile, DiffView};
pub use help::{help_lines, Help, KEY_BINDINGS};
pub use list::Hit;
pub(super) use output::OutputView;
pub use sessions::Sessions;

#[derive(Debug, Clone)]
pub enum Overlay {
    Palette(Palette),
    Picker(Picker),
    Help(Help),
    Diff(DiffView),
    Output(OutputView),
    Sessions(Sessions),
    Search(Search),
    Changeset(Changeset),
    Settings(settings::SettingsPanel),
    Receipt(receipt::ReceiptPanel),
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
pub(super) fn draw(f: &mut Frame, screen: Rect, ui: &Screen, overlay: &Overlay) -> Option<Hit> {
    let theme = ui.theme;
    dim_backdrop(f, screen, theme);
    match overlay {
        Overlay::Palette(p) => choices::draw_palette(f, screen, theme, p),
        Overlay::Picker(p) => choices::draw_picker(f, screen, theme, p),
        Overlay::Help(h) => {
            help::draw_help(f, screen, theme, h);
            None
        }
        Overlay::Diff(d) => {
            diff::draw_diff(f, screen, theme, d);
            None
        }
        Overlay::Output(view) => {
            output::draw(f, screen, theme, view);
            None
        }
        Overlay::Sessions(s) => sessions::draw_sessions(f, screen, theme, s),
        Overlay::Changeset(c) => {
            diff::draw_changeset(f, screen, theme, c);
            None
        }
        Overlay::Search(s) => choices::draw_search(f, screen, theme, s),
        Overlay::Settings(panel) => settings::draw(f, screen, ui, panel),
        Overlay::Receipt(panel) => receipt::draw(f, screen, ui, *panel),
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
