use super::super::ui;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::theme::Theme;
use super::{Hit, OutputView, ReaderKind};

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

impl ChangesetFile {
    /// The pane already names the active file. Drop a redundant matching
    /// header only. Preserve renames, creation/deletion and raw hunk lines.
    fn patch(&self) -> &str {
        let mut lines = self.diff.splitn(3, '\n');
        if let (Some(old), Some(new), Some(rest)) = (lines.next(), lines.next(), lines.next()) {
            if old.strip_prefix("--- ") == Some(&self.path)
                && new.strip_prefix("+++ ") == Some(&self.path)
                && rest.starts_with("@@ ")
            {
                return rest;
            }
        }
        &self.diff
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::agent::tui) enum ReviewAction {
    Discard,
    Reread,
    Apply,
    Overwrite,
}

/// The review-mode modal: every staged file with its diff, one toggle each.
/// Written files never land until `Enter` submits, so a mis-click is free.
#[derive(Debug, Clone, Default)]
pub struct Changeset {
    pub files: Vec<ChangesetFile>,
    pub cursor: usize,
    preview: std::cell::RefCell<super::output::PatchPreview>,
    task: Option<u64>,
    pub conflict: bool,
}

impl Changeset {
    pub fn new(files: Vec<ChangesetFile>, task: Option<u64>) -> Self {
        Self {
            files,
            cursor: 0,
            preview: Default::default(),
            task,
            conflict: false,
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
    }

    pub(in crate::agent::tui) fn page(&mut self, direction: isize) {
        self.preview.get_mut().page(direction);
    }

    pub(in crate::agent::tui) fn scroll_rows(&mut self, delta: isize) {
        self.preview.get_mut().scroll_rows(delta);
    }

    /// Mouse presses arrive here as the same visible key as a keyboard press.
    pub(in crate::agent::tui) fn key(
        &mut self,
        key: KeyEvent,
        hit: Option<Hit>,
        theme: Theme,
    ) -> Option<ReviewAction> {
        if key.kind == KeyEventKind::Release || !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return None;
        }
        match key.code {
            KeyCode::Up => self.move_cursor(-1),
            KeyCode::Down => self.move_cursor(1),
            KeyCode::PageUp => self.page(-1),
            KeyCode::PageDown => self.page(1),
            _ if key.kind != KeyEventKind::Press => return None,
            KeyCode::Char(' ') => self.toggle(),
            KeyCode::Char('a' | 'A') => self.accept_all(),
            KeyCode::Char('n' | 'N') => self.reject_all(),
            KeyCode::Esc => {
                self.reject_all();
                return Some(ReviewAction::Discard);
            }
            code if key.modifiers.is_empty() && self.tally().0 > 0 => {
                let action = match (self.conflict, code) {
                    (false, KeyCode::Enter) => ReviewAction::Apply,
                    (true, KeyCode::Char('o')) => ReviewAction::Overwrite,
                    (true, KeyCode::Char('r')) => ReviewAction::Reread,
                    _ => return None,
                };
                let hit = hit?;
                if hit.shown > 0
                    && ui::shows_shortcut(hit.footer, theme, &self.actions(hit.footer.width), code)
                {
                    return Some(action);
                }
            }
            _ => {}
        }
        None
    }

    fn actions(&self, width: u16) -> String {
        let (selected, _) = self.tally();
        if selected == 0 {
            "Space select · Esc discard".into()
        } else if self.conflict && width < 46 {
            "r reread · o overwrite · Esc discard".into()
        } else if self.conflict {
            "r reread · o overwrite selected · Esc discard".into()
        } else {
            format!("Enter apply {selected} · Esc discard")
        }
    }

    fn controls(&self) -> String {
        let (first, last, total) = self.preview.borrow().range();
        let mut text = if self.tally().0 == 0 {
            "↑↓ file".to_string()
        } else {
            "Space toggle · ↑↓ file".to_string()
        };
        if first > 1 || last < total {
            text.push_str(&format!(" · PgUp/PgDn {first}-{last}/{total}"));
        }
        if self.files.len() > 1 {
            text.push_str(" · a all · n none");
        }
        text
    }

    pub(in crate::agent::tui) fn shortcut(
        &self,
        hit: Hit,
        position: Position,
        theme: Theme,
    ) -> Option<KeyEvent> {
        if !hit.footer.contains(position) {
            return None;
        }
        let keys = format!("{}\n{}", self.actions(hit.footer.width), self.controls());
        ui::shortcut_event(hit.footer, theme, &keys, position)
    }

    /// `(accepted, rejected)` counts for the footer.
    pub fn tally(&self) -> (usize, usize) {
        let accepted = self.files.iter().filter(|f| f.accepted).count();
        (accepted, self.files.len() - accepted)
    }
}

/// Only undo state and the optional companion tool output are diff-specific.
#[derive(Debug, Clone)]
pub struct DiffView {
    pub(in super::super) reader: OutputView,
    pub(in super::super) output: Option<(String, String)>,
    pub(in super::super) undo_epoch: Option<u64>,
    pub(in super::super) confirm_undo: bool,
    pub(in super::super) undo_notice: Option<String>,
}

impl DiffView {
    pub fn new(title: impl Into<String>, diff: impl Into<String>) -> Self {
        Self {
            reader: OutputView::document("diff".into(), diff.into(), ReaderKind::Diff)
                .subtitle(&title.into()),
            output: None,
            undo_epoch: None,
            confirm_undo: false,
            undo_notice: None,
        }
    }

    pub(in super::super) fn for_task(id: u64, epoch: u64, diff: String, can_undo: bool) -> Self {
        Self {
            undo_epoch: can_undo.then_some(epoch),
            ..Self::new(format!("Task #{id} changes"), diff)
        }
    }
}

/// Reserve a stable, scrollable patch viewport. Switching files never moves the
/// controls. On narrow terminals the list sits above the patch.
pub(super) fn draw_changeset(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    cs: &Changeset,
    keys: bool,
) -> Option<Hit> {
    let wide = f.area().width >= ui::layout::REVIEW && screen.width >= 94;
    let (selected, _) = cs.tally();
    let title = if cs.conflict {
        format!("Conflict{}files changed on disk", theme.separator())
    } else if let Some(id) = cs.task {
        format!("Review changes{}Task #{id}", theme.separator())
    } else {
        "Review changes".to_owned()
    };
    let badge = format!("{selected} of {} selected", cs.files.len());
    ui::section(f, ui::row(screen, 0), theme, &title, &badge);
    if screen.height < 5 || screen.width < 12 {
        return None;
    }
    let extra = u16::from(cs.conflict && screen.height >= 10);
    if extra > 0 {
        let warning = ui::row(screen, 1);
        ui::surface(f, warning, theme, ui::Role::WarnBg);
        f.render_widget(
            Line::styled(
                " Reread before overwriting. Enter will not write.",
                Style::default().fg(theme.warn),
            ),
            warning,
        );
    }
    // Apply, overwrite and discard remain visible even with hints collapsed.
    let footer_h = 1 + u16::from(keys && screen.height >= 8);
    let foot = ui::bottom(screen, footer_h);
    let top = 1 + extra + u16::from(screen.height >= 10);
    let gap = if screen.height >= 20 {
        3
    } else {
        u16::from(screen.height >= 12)
    };
    if gap == 3 {
        ui::rule(f, ui::row(screen, screen.height - footer_h - 2), theme);
    }
    let body = ui::band(
        screen,
        top,
        screen.height.saturating_sub(top + footer_h + gap),
    );
    let (list, pane) = if wide {
        let w = (u32::from(body.width) * 28 / 100).clamp(28, 42) as u16;
        (
            Rect { width: w, ..body },
            Rect::new(body.x + w + 3, body.y, body.width - w - 3, body.height),
        )
    } else {
        let h = (cs.files.len().min(usize::from(body.height)) as u16)
            .clamp(1, (body.height / 3).max(1));
        let space = u16::from(body.height >= 6);
        (ui::band(body, 0, h), ui::band(body, h + space, body.height))
    };
    let (start, shown) = super::window(cs.cursor, cs.files.len(), usize::from(list.height));
    for (i, file) in cs.files.iter().enumerate().skip(start).take(shown) {
        let checked = if file.accepted { "[x]" } else { "[ ]" };
        let added = format!(" +{}", file.added);
        let removed = format!(" {}{} ", theme.glyph("−", "-"), file.removed);
        let room = usize::from(list.width).saturating_sub(added.width() + removed.width() + 5);
        let path = super::super::theme::sanitize_terminal(&file.path).replace('\n', " ");
        let name = ui::clip_middle(&path, room, theme.glyphs.ellipsis);
        let pad = " ".repeat(room.saturating_sub(name.width()));
        let selected = i == cs.cursor;
        let mut line = Line::from(vec![
            Span::styled(
                format!(" {checked} "),
                Style::default().fg(if file.accepted { theme.ok } else { theme.dim }),
            ),
            Span::styled(
                name,
                if selected {
                    theme.heading_style()
                } else {
                    theme.body()
                },
            ),
            Span::raw(pad),
            Span::styled(added, Style::default().fg(theme.add)),
            Span::styled(removed, Style::default().fg(theme.del)),
        ]);
        if selected {
            line.style = theme.selection();
        }
        f.render_widget(line, ui::row(list, (i - start) as u16));
    }
    if let Some(file) = cs.files.get(cs.cursor) {
        ui::surface(f, pane, theme, ui::Role::Panel);
        let name = super::super::theme::sanitize_terminal(&file.path).replace('\n', " ");
        let inset = ui::inset(pane, 1);
        let label_rows = u16::from(inset.height >= 5);
        if label_rows > 0 {
            let label = ui::clip_middle(&name, usize::from(inset.width), theme.glyphs.ellipsis);
            f.render_widget(
                Line::styled(
                    label,
                    theme.body().add_modifier(ratatui::style::Modifier::BOLD),
                ),
                ui::row(inset, 0),
            );
        }
        let patch = ui::band(inset, label_rows, inset.height);
        cs.preview
            .borrow_mut()
            .draw(f, patch, theme, cs.cursor, file.patch());
    }
    super::draw_shortcuts(f, ui::row(foot, 0), theme, &cs.actions(foot.width));
    if foot.height > 1 {
        super::draw_shortcuts(f, ui::row(foot, 1), theme, &cs.controls());
    }
    Some(Hit {
        area: ui::band(list, 0, shown as u16),
        step: 1,
        start,
        shown,
        feedback: Some(pane),
        footer: foot,
    })
}

impl DiffView {
    pub(in super::super) fn shortcuts(&self) -> &'static str {
        if self.confirm_undo {
            "y restore this task's files · Esc cancel"
        } else if self.undo_epoch.is_some() {
            "u undo · [/] file · c copy · Ctrl+F find · {/} hunk · n numbers · Esc back"
        } else if self.output.is_some() {
            "o output · c copy · Ctrl+F find · [/] file · {/} hunk · n numbers · Esc back"
        } else {
            "c copy · Ctrl+F find · [/] file · {/} hunk · n numbers · Esc back"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_identical_staged_file_headers_are_replaced_by_the_title() {
        let hunk = "@@ -1 +1 @@\n-旧\n+new\n";
        for (old, new, body, strip) in [
            ("src/app", "src/app", hunk, true),
            ("src/old", "src/app", hunk, false),
            ("src/app", "src/new", hunk, false),
            ("/dev/null", "src/app", hunk, false),
            ("src/app", "/dev/null", hunk, false),
            ("src/app", "src/app", "Binary files differ\n", false),
        ] {
            let raw = format!("--- {old}\n+++ {new}\n{body}");
            let file = ChangesetFile {
                path: "src/app".into(),
                added: 1,
                removed: 1,
                accepted: true,
                diff: raw.clone(),
            };
            assert_eq!(file.patch(), if strip { hunk } else { raw.as_str() });
            assert_eq!(file.diff, raw);
        }
    }
}
