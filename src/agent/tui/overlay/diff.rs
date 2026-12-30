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
#[derive(Debug, Clone, Default)]
pub struct ChangesetFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    /// Unified diff of the staged change (same renderer as `/diff`).
    pub diff: String,
    pub accepted: bool,
    pub kind: &'static str,
    pub feedback: Option<String>,
    pub hunks: Vec<bool>,
    pub focus: Option<usize>,
    pub seen: std::cell::Cell<bool>,
}

impl ChangesetFile {
    fn select(&mut self, yes: bool) {
        self.accepted = yes;
        self.hunks.fill(yes);
        if yes {
            self.feedback = None;
        }
    }
    fn selection(&self) -> String {
        if !self.accepted {
            return "Discard".into();
        }
        if self.hunks.contains(&false) {
            let list = self
                .hunks
                .iter()
                .enumerate()
                .filter(|(_, yes)| **yes)
                .map(|(i, _)| (i + 1).to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("Apply hunks {list} of {}", self.hunks.len())
        } else {
            "Apply".into()
        }
    }

    fn current_patch(&self) -> &str {
        let patch = self.patch();
        if let Some(idx) = self.focus {
            let mut headers = patch
                .match_indices("@@ -")
                .filter(|(pos, _)| *pos == 0 || patch.as_bytes()[*pos - 1] == b'\n')
                .map(|(pos, _)| pos);
            if let Some(start) = headers.nth(idx) {
                return &patch[start..headers.next().unwrap_or(patch.len())];
            }
        }
        patch
    }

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
    Block,
    Revise(String),
}

const EXTRA_KEYS: &str = "f feedback · v revise · b block task · [/] hunk · h toggle hunk";
#[derive(Debug, Clone, Default)]
struct Confirmation {
    offset: std::cell::Cell<usize>,
    limit: std::cell::Cell<usize>,
    height: std::cell::Cell<usize>,
    ready: std::cell::Cell<bool>,
}

/// The review-mode modal: every staged file with its diff, one toggle each.
/// Review is followed by a second confirmation when `Enter` submits, so a mis-click is free.
#[derive(Debug, Clone, Default)]
pub struct Changeset {
    pub files: Vec<ChangesetFile>,
    pub cursor: usize,
    preview: std::cell::RefCell<super::output::PatchPreview>,
    task: Option<u64>,
    pub conflict: bool,
    pub draft_focus: bool,
    pub draft_preview: String,
    editor: Option<(bool, String)>,
    confirm: Option<Confirmation>,
}

impl Changeset {
    pub fn new(mut files: Vec<ChangesetFile>, task: Option<u64>) -> Self {
        for file in &mut files {
            if file.kind.is_empty() {
                file.kind = if file.removed == 0 {
                    "Create"
                } else {
                    "Modify"
                };
            }
            let count = file.diff.lines().filter(|l| l.starts_with("@@ -")).count();
            if count > 1 && matches!(file.kind, "Create" | "Modify" | "Overwrite") {
                file.hunks = vec![file.accepted; count];
            }
        }
        Self {
            files,
            task,
            ..Default::default()
        }
    }

    pub fn toggle(&mut self) {
        if let Some(file) = self.files.get_mut(self.cursor) {
            file.select(!file.accepted);
        }
    }

    pub fn accept_all(&mut self) {
        for file in &mut self.files {
            file.select(true);
        }
    }

    pub fn reject_all(&mut self) {
        for file in &mut self.files {
            file.select(false);
        }
    }

    pub fn editing(&self) -> bool {
        self.editor.is_some()
    }

    pub fn paste(&mut self, text: &str) {
        if let Some((_, reason)) = &mut self.editor {
            reason.push_str(text);
        } else {
            self.confirm = None;
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.confirm.is_some() {
            self.scroll_rows(delta);
            return;
        }
        if self.editing() || self.draft_focus {
            return;
        }
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.files.len().saturating_sub(1));
    }

    pub(in crate::agent::tui) fn page(&mut self, direction: isize) {
        if let Some(page) = &mut self.confirm {
            let height = page.height.get();
            self.scroll_rows(direction.saturating_mul(height as isize));
        } else {
            self.preview.get_mut().page(direction);
        }
    }

    pub(in crate::agent::tui) fn scroll_rows(&mut self, delta: isize) {
        if let Some(page) = &mut self.confirm {
            page.offset.set(
                page.offset
                    .get()
                    .saturating_add_signed(delta)
                    .min(page.limit.get()),
            );
            page.ready.set(false);
        } else {
            self.preview.get_mut().scroll_rows(delta);
        }
    }

    pub(in crate::agent::tui) fn key(
        &mut self,
        key: KeyEvent,
        hit: Option<Hit>,
        theme: Theme,
    ) -> Option<ReviewAction> {
        if self.draft_focus
            || key.kind == KeyEventKind::Release
            || !(key.modifiers - KeyModifiers::SHIFT).is_empty()
        {
            return None;
        }
        if let Some((revision, reason)) = &mut self.editor {
            match key.code {
                KeyCode::Char(c) if !c.is_control() => reason.push(c),
                KeyCode::Backspace => {
                    reason.pop();
                }
                KeyCode::Esc => self.editor = None,
                KeyCode::Enter if key.kind == KeyEventKind::Press && !reason.trim().is_empty() => {
                    let revise = *revision;
                    let message = std::mem::take(reason);
                    self.editor = None;
                    if revise {
                        self.reject_all();
                        return Some(ReviewAction::Revise(message));
                    }
                    if let Some(file) = self.files.get_mut(self.cursor) {
                        file.select(false);
                        file.feedback = Some(message);
                    }
                }
                _ => (),
            }
            return None;
        }
        match key.code {
            KeyCode::Up => self.move_cursor(-1),
            KeyCode::Down => self.move_cursor(1),
            KeyCode::PageUp => self.page(-1),
            KeyCode::PageDown => self.page(1),
            _ if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() => return None,
            KeyCode::Esc if self.confirm.is_some() => self.confirm = None,
            KeyCode::Char('y') if self.confirm.as_ref().is_some_and(|p| p.ready.get()) => {
                let hit = hit?;
                if ui::shows_shortcut(hit.footer, theme, &self.actions(hit.footer.width), key.code)
                {
                    return Some(if self.conflict {
                        ReviewAction::Overwrite
                    } else {
                        ReviewAction::Apply
                    });
                }
            }
            _ if self.confirm.is_some() => (),
            KeyCode::Char(' ') => self.toggle(),
            KeyCode::Char('a') => self.accept_all(),
            KeyCode::Char('n') => self.reject_all(),
            KeyCode::Char('f' | 'v') => {
                self.editor = Some((key.code == KeyCode::Char('v'), String::new()))
            }
            KeyCode::Char(ch @ ('[' | ']' | 'h')) => {
                let file = self.files.get_mut(self.cursor)?;
                if file.hunks.is_empty() {
                    return None;
                }
                let idx = file.focus.unwrap_or(0);
                let next = match ch {
                    '[' => idx.saturating_sub(1),
                    ']' => (idx + 1).min(file.hunks.len() - 1),
                    _ => {
                        file.hunks[idx] = !file.hunks[idx];
                        file.accepted = file.hunks.contains(&true);
                        if file.accepted {
                            file.feedback = None;
                        }
                        idx
                    }
                };
                file.focus = Some(next);
                *self.preview.get_mut() = Default::default();
            }
            KeyCode::Esc | KeyCode::Char('b') => {
                self.reject_all();
                return Some(if key.code == KeyCode::Esc {
                    ReviewAction::Discard
                } else {
                    ReviewAction::Block
                });
            }
            code => {
                let hit = hit?;
                if hit.shown == 0
                    || hit.footer.width < 32
                    || !ui::shows_shortcut(hit.footer, theme, &self.actions(hit.footer.width), code)
                {
                    return None;
                }
                match (self.conflict, code) {
                    (true, KeyCode::Char('r')) => return Some(ReviewAction::Reread),
                    (false, KeyCode::Enter) | (true, KeyCode::Char('o')) => {
                        self.confirm = Some(Default::default())
                    }
                    _ => (),
                }
            }
        }
        None
    }

    pub(super) fn help_keys(&self) -> String {
        let mut hints = self.actions(80);
        if !self.draft_focus && self.confirm.is_none() && !self.editing() {
            hints.push_str(" · Up/Down select file · a select all · n exclude all · [/] move by hunk · h toggle hunk · b block writes");
        }
        hints
    }

    fn actions(&self, width: u16) -> String {
        if self.draft_focus {
            return "F2 review · Ctrl+C stop task".into();
        }
        if let Some((revision, _)) = &self.editor {
            return if *revision {
                "Enter request revision · Esc back"
            } else {
                "Enter reject file · Esc cancel"
            }
            .into();
        }
        if let Some(page) = &self.confirm {
            return if page.ready.get() {
                if self.tally().0 == 0 {
                    "y discard all · Esc back"
                } else {
                    "y apply · Esc back"
                }
            } else {
                "PgDn review rest · Esc back"
            }
            .into();
        }
        let count = self.tally().0;
        if self.conflict {
            "r reread · o overwrite · Esc discard".into()
        } else if width >= 80 {
            format!("Enter review {count} · Space toggle · f feedback · v revise · Esc discard")
        } else {
            format!("Enter review {count} · Esc discard")
        }
    }

    fn controls(&self) -> String {
        if self.draft_focus || self.confirm.is_some() || self.editing() {
            return String::new();
        }
        let (first, last, total) = self.preview.borrow().range();
        let mut text = "Space toggle · ↑↓ file · a all · n none".to_owned();
        if first > 1 || last < total {
            text.push_str(&format!(" · PgUp/PgDn {first}-{last}/{total}"));
        }
        text
    }

    pub(in crate::agent::tui) fn shortcut(
        &self,
        hit: Hit,
        position: Position,
        theme: Theme,
    ) -> Option<KeyEvent> {
        let keys = format!(
            "{}\n{}\n{}",
            self.actions(hit.footer.width),
            self.controls(),
            EXTRA_KEYS
        );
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

fn plain(text: &str) -> String {
    super::super::theme::sanitize_terminal(text).replace('\n', " ")
}

fn draw_confirmation(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    cs: &Changeset,
    page: &Confirmation,
    cwd: &str,
) -> Option<Hit> {
    page.ready.set(false);
    let (apply, discard) = cs.tally();
    ui::section(
        f,
        ui::row(screen, 0),
        theme,
        "Confirm changes",
        &format!("{apply} apply · {discard} discard"),
    );
    if screen.height < 5 || screen.width < 12 {
        return None;
    }
    let mixed = apply > 0 && discard > 0;
    let top = 1 + u16::from(mixed);
    if mixed {
        let hint = if screen.width >= 61 {
            "Selected files will apply. Discarded files stay unchanged."
        } else {
            "Only selected files will apply."
        };
        f.render_widget(
            Line::styled(hint, Style::default().fg(theme.warn)),
            ui::row(screen, 1),
        );
    }
    let body = ui::band(screen, top, screen.height - top - 1);
    let foot = ui::bottom(screen, 1);
    let mut lines = Vec::new();
    for row in super::super::source_rows(&format!("Project · {}", plain(cwd)), body.width as usize)
    {
        lines.push(Line::styled(row.to_owned(), theme.heading_style()));
    }
    for file in &cs.files {
        let status = if file.seen.get() { "read" } else { "unread" };
        let feedback = file
            .feedback
            .as_deref()
            .map(|text| format!(" · Feedback · {}", plain(text)))
            .unwrap_or_default();
        let text = format!(
            "{} · {} · {} · {status}{feedback}",
            file.selection(),
            file.kind,
            plain(&file.path)
        );
        let style = if file.accepted {
            theme.body()
        } else {
            Style::default().fg(theme.warn)
        };
        for row in super::super::source_rows(&text, body.width as usize) {
            lines.push(Line::styled(row.to_owned(), style));
        }
    }
    page.height.set(body.height as usize);
    page.limit
        .set(lines.len().saturating_sub(page.height.get()));
    page.offset.set(page.offset.get().min(page.limit.get()));
    page.ready
        .set(page.offset.get() == page.limit.get() && body.width >= 32 && !lines.is_empty());
    for (i, line) in lines
        .into_iter()
        .skip(page.offset.get())
        .take(page.height.get())
        .enumerate()
    {
        f.render_widget(line, ui::row(body, i as u16));
    }
    super::draw_shortcuts(f, foot, theme, &cs.actions(foot.width));
    Some(Hit {
        area: Rect::default(),
        step: 1,
        start: 0,
        shown: 0,
        feedback: Some(body),
        footer: foot,
    })
}

/// Reserve a stable, scrollable patch viewport. Switching files never moves the
/// controls. On narrow terminals the list sits above the patch.
pub(super) fn draw_changeset(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    cs: &Changeset,
    keys: bool,
    cwd: &str,
) -> Option<Hit> {
    let wide = f.area().width >= ui::layout::REVIEW && screen.width >= 94;
    let (selected, _) = cs.tally();
    if let Some(page) = &cs.confirm {
        return draw_confirmation(f, screen, theme, cs, page, cwd);
    }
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
    let editing = cs.editing() || cs.draft_focus;
    let extra = u16::from(editing || (cs.conflict && screen.height >= 10));
    if extra > 0 {
        let warning = ui::row(screen, 1);
        ui::surface(f, warning, theme, ui::Role::WarnBg);
        f.render_widget(
            Line::styled(
                {
                    let hint = if cs.draft_focus {
                        format!(" Draft  {}_", plain(&cs.draft_preview))
                    } else if let Some((revise, text)) = &cs.editor {
                        format!(
                            " {}  {}_",
                            if *revise {
                                "Revise proposal"
                            } else {
                                "File feedback"
                            },
                            plain(text)
                        )
                    } else {
                        " Check files again. Reselect partial changes after rereading.".into()
                    };
                    ui::clip_middle(&hint, warning.width as usize, theme.glyphs.ellipsis)
                },
                Style::default().fg(theme.warn),
            ),
            warning,
        );
    }
    // Apply, overwrite and discard remain visible even with hints collapsed.
    let footer_h = 1 + 2 * u16::from(!editing && keys && screen.height >= 10);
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
        if i == cs.cursor && !editing {
            file.seen.set(true);
        }
        let checked = if file.accepted && file.hunks.contains(&false) {
            "[-]"
        } else if file.accepted {
            "[x]"
        } else {
            "[ ]"
        };
        let added = format!(
            " {} +{}",
            if file.seen.get() { "read" } else { "unread" },
            file.added
        );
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
        let label_rows = u16::from(inset.height >= 3);
        if label_rows > 0 {
            let focus = file
                .focus
                .map(|idx| {
                    format!(
                        "Hunk {}/{} · {} · ",
                        idx + 1,
                        file.hunks.len(),
                        if file.hunks[idx] { "apply" } else { "skip" }
                    )
                })
                .unwrap_or_default();
            let feedback = file
                .feedback
                .as_deref()
                .map(|text| format!(" · Feedback · {}", plain(text)))
                .unwrap_or_default();
            let label = ui::clip_middle(
                &format!("{focus}{} · {name}{feedback}", file.kind),
                usize::from(inset.width),
                theme.glyphs.ellipsis,
            );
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
            .draw(f, patch, theme, cs.cursor, file.current_patch());
    }
    super::draw_shortcuts(f, ui::row(foot, 0), theme, &cs.actions(foot.width));
    if foot.height > 1 {
        super::draw_shortcuts(f, ui::row(foot, 1), theme, &cs.controls());
        super::draw_shortcuts(f, ui::row(foot, 2), theme, EXTRA_KEYS);
    }
    Some(Hit {
        area: if editing {
            Rect::default()
        } else {
            ui::band(list, 0, shown as u16)
        },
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
    fn review_feedback_and_revision_keep_their_scope() {
        let file = ChangesetFile {
            accepted: true,
            ..Default::default()
        };
        let mut panel = Changeset::new(vec![file.clone(), file], None);
        let press =
            |panel: &mut Changeset, code: KeyCode| panel.key(code.into(), None, Theme::default());
        press(&mut panel, KeyCode::Char('f'));
        panel.paste("keep this file");
        press(&mut panel, KeyCode::Enter);
        assert_eq!(panel.tally(), (1, 1));
        assert_eq!(panel.files[0].feedback.as_deref(), Some("keep this file"));
        assert!(panel.files[1].feedback.is_none());
        press(&mut panel, KeyCode::Char('v'));
        panel.paste("use another approach");
        assert_eq!(
            press(&mut panel, KeyCode::Enter),
            Some(ReviewAction::Revise("use another approach".into()))
        );
        assert_eq!(panel.tally(), (0, 2));
    }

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
                ..Default::default()
            };
            assert_eq!(file.patch(), if strip { hunk } else { raw.as_str() });
            assert_eq!(file.diff, raw);
        }
    }
}
