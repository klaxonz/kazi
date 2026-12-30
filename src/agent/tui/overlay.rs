//! Full-page collections and readers, docked filters and focused decisions.
//! The top view owns input. Every list publishes its actual row geometry so
//! wheel, keyboard and mouse share both the cursor and the visible window.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::theme::{Theme, ThemeName};
use super::{receipt, settings, Screen};

mod approval;
mod branch;
mod edit;
pub(super) use edit::{Editor, Field};
pub(super) mod rewind;
mod undo;
pub(super) use branch::BranchPoint;
pub(super) use undo::Review as UndoReview;
mod choices;
pub(super) use choices::{command_rows, ModelAction};
mod diff;
mod help;
mod list;
mod output;
mod queue;
mod recall;
pub(super) use recall::Recall;
mod sessions;
mod tasks;
mod work;
pub(super) use work::{job_reader, Work};
#[cfg(test)]
mod tests;

pub use approval::{approval_height, draw_approval, ApprovalView, ApprovalViewport};
pub use choices::{fuzzy_score, Palette, Picker, Search};
pub(super) use diff::ReviewAction;
pub use diff::{Changeset, ChangesetFile, DiffView};
pub use help::Help;
#[cfg(test)]
pub use help::{help_lines, KEY_BINDINGS};
pub use list::Hit;
pub(super) use list::{list_row, name_column, window};
pub(super) use output::{Action as ReaderAction, Kind as ReaderKind, OutputView};
pub(super) use queue::Queue;
pub(super) use sessions::age;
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
    Recall(Recall),
    Sessions(Sessions),
    Branch(BranchPoint),
    Edit(Editor),
    Undo(UndoReview),
    Rewind(Box<super::rewind::HistoryReview>),
    Search(Search),
    Changeset(Changeset),
    Settings(settings::SettingsPanel),
    Receipt(receipt::ReceiptPanel),
    Tasks(Tasks),
    Work(Work),
}

impl Overlay {
    /// A resize can skip an entire overlay while leaving its state intact.
    /// Only Esc may dismiss it until a fresh frame publishes its geometry.
    pub(super) fn accepts_key(&self, hit: Option<Hit>, key: KeyEvent, theme: Theme) -> bool {
        if key.code == KeyCode::Enter
            && !key.modifiers.is_empty()
            && !matches!(self, Self::Queue(q) if q.editor.is_some())
        {
            return false;
        }
        if matches!(key.code, KeyCode::F(_))
            && !key.modifiers.is_empty()
            && !(key.code == KeyCode::F(5)
                && key.modifiers == KeyModifiers::SHIFT
                && matches!(self, Self::Picker(p) if p.model_id().is_some() && !p.confirming()))
            && !(key.code == KeyCode::F(3)
                && key.modifiers == KeyModifiers::SHIFT
                && matches!(
                    self,
                    Self::Output(_) | Self::Diff(_) | Self::Receipt(_) | Self::Sessions(_)
                ))
        {
            return false;
        }
        if key.code == KeyCode::Esc {
            return true;
        }
        let Some(hit) = hit else { return false };
        match self {
            Self::Diff(d) if d.confirm_undo && matches!(key.code, KeyCode::Char('y' | 'Y')) => {
                key.kind == KeyEventKind::Press
                    && (key.modifiers - KeyModifiers::SHIFT).is_empty()
                    && super::ui::shows_shortcut(
                        hit.footer,
                        theme,
                        d.shortcuts(),
                        KeyCode::Char('y'),
                    )
            }
            _ => true,
        }
    }

    /// A prompt that needs a decision always owns its controls. Reader
    /// search owns the same space while the query is being edited.
    pub(super) fn can_toggle_keys(&self) -> bool {
        match self {
            Self::Undo(_) | Self::Edit(_) | Self::Recall(_) => false,
            Self::Picker(p) => !p.confirming(),
            Self::Rewind(r) => !r.panel.reviewing(),
            Self::Sessions(s) => {
                !s.confirming_delete() && !s.expanded.as_ref().is_some_and(|v| v.editing())
            }
            Self::Output(v) => !v.editing(),
            Self::Diff(d) => !d.confirm_undo && !d.reader.editing(),
            Self::Receipt(p) => !p.reader.editing(),
            _ => true,
        }
    }

    pub(super) fn is_docked(&self) -> bool {
        matches!(self, Self::Palette(_) | Self::Search(_))
    }

    pub(super) fn is_page(&self) -> bool {
        matches!(
            self,
            Self::Output(_)
                | Self::Diff(_)
                | Self::Receipt(_)
                | Self::Picker(_)
                | Self::Tasks(_)
                | Self::Work(_)
                | Self::Branch(_)
                | Self::Sessions(_)
                | Self::Settings(_)
                | Self::Queue(_)
                | Self::Recall(_)
                | Self::Rewind(_)
                | Self::Changeset(_)
                | Self::Help(_)
        )
    }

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
pub(super) fn dim_backdrop(f: &mut Frame, screen: Rect, theme: Theme) {
    let buf = f.buffer_mut();
    for y in screen.y..screen.bottom() {
        for x in screen.x..screen.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.modifier
                    .remove(Modifier::BOLD | Modifier::UNDERLINED | Modifier::REVERSED);
                cell.modifier.insert(Modifier::DIM);
                if theme.name != ThemeName::Mono {
                    cell.set_fg(theme.faint);
                    cell.set_bg(theme.backdrop_bg);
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
    if overlay.is_page() {
        super::ui::surface(f, screen, theme, super::ui::Role::Base);
    } else if !overlay.is_docked() {
        dim_backdrop(f, screen, theme);
    }
    let keys = ui.menu_keys;
    match overlay {
        Overlay::Palette(p) => choices::draw_palette(f, screen, ui, p, keys),
        Overlay::Picker(p) => choices::draw_picker(f, screen, ui, p),
        Overlay::Help(h) => help::draw_help(f, screen, ui, h, keys),
        Overlay::Diff(d) => {
            let hints = ui.keymap.remap("reader", d.shortcuts());
            let (_, footer) = d.reader.draw(
                f,
                screen,
                theme,
                0,
                if keys || d.confirm_undo { &hints } else { "" },
                d.undo_notice.as_deref(),
            );
            Some(Hit::footer(footer))
        }
        Overlay::Output(view) => {
            let hints = ui.keymap.remap("reader", view.shortcuts());
            let (_, footer) = view.draw(f, screen, theme, 0, if keys { &hints } else { "" }, None);
            Some(Hit::footer(footer))
        }
        Overlay::Edit(panel) => edit::draw(f, screen, ui, panel),
        Overlay::Undo(panel) => undo::draw(f, screen, theme, panel),
        Overlay::Rewind(review) => rewind::draw(f, screen, theme, &review.panel, keys),
        Overlay::Branch(panel) => branch::draw(f, screen, theme, panel, keys),
        Overlay::Sessions(s) => sessions::draw_sessions(f, screen, theme, s, keys, &ui.keymap),
        Overlay::Recall(panel) => recall::draw(f, screen, ui, panel),
        Overlay::Queue(panel) => queue::draw(f, screen, ui, panel),
        Overlay::Changeset(c) => diff::draw_changeset(f, screen, theme, c, keys, &ui.cwd),
        Overlay::Search(s) => choices::draw_search(f, screen, ui, s),
        Overlay::Settings(panel) => settings::draw(f, screen, ui, panel),
        Overlay::Receipt(panel) => receipt::draw(f, screen, ui, panel),
        Overlay::Tasks(panel) => tasks::draw(f, screen, ui, panel),
        Overlay::Work(panel) => work::draw(f, screen, theme, panel, keys),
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
    super::ui::sheet(f, rect, theme, title, badge.unwrap_or_default());
}

pub(super) use super::ui::draw_shortcuts;

/// Attach chat bindings only to built-in commands. Do this on the display
/// copy, leaving command text, completion indices and project prose intact.
pub(super) fn command_hints(rows: &mut [(String, String)], screen: &super::Screen) {
    let map = &screen.keymap;
    for (usage, help) in rows {
        let Some(name) = usage.split_whitespace().next() else {
            continue;
        };
        if !crate::agent::console::is_builtin_command(name) {
            continue;
        }
        if screen.busy && matches!(name, "/exit" | "/quit") {
            *help = "review stopping work before quitting".into();
            continue;
        }
        let Some(key) = map.command(name) else {
            *help = map.remap("chat", help);
            continue;
        };
        let (body, suffix) = match help.rsplit_once(" (") {
            Some((body, hint))
                if hint.starts_with("Ctrl+")
                    || hint.starts_with("Alt+")
                    || hint.starts_with('F') =>
            {
                (
                    body,
                    if hint.contains("temporary") {
                        " temporary"
                    } else {
                        ""
                    },
                )
            }
            _ => (help.as_str(), ""),
        };
        *help = format!("{key}{suffix}  {body}");
    }
}

pub(super) fn compact_commands(rows: &mut [(String, String)], width: usize) {
    let cap = width.saturating_sub(43).clamp(12, 26);
    for (command, _) in rows {
        if command.width() > cap {
            if let Some(end) = command.find(' ') {
                command.truncate(end);
            }
        }
    }
}

use super::clip;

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
