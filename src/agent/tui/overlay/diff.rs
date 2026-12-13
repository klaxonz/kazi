use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::theme::Theme;
use super::{centred, clear_block, clip, Hit, OutputView, ReaderKind};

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
    preview: std::cell::RefCell<super::output::PatchPreview>,
    /// The checkpoint epoch this batch belongs to: shown as the task label,
    /// so it matches what `/undo` would name for the same work.
    pub epoch: Option<u64>,
    pub conflict: bool,
}

impl Changeset {
    pub fn new(files: Vec<ChangesetFile>, epoch: Option<u64>) -> Self {
        Self {
            files,
            cursor: 0,
            preview: Default::default(),
            epoch,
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
            reader: OutputView::document(
                format!("diff · {}", title.into()),
                diff.into(),
                ReaderKind::Diff,
            ),
            output: None,
            undo_epoch: None,
            confirm_undo: false,
            undo_notice: None,
        }
    }

    pub(in super::super) fn for_task(id: u64, epoch: u64, diff: String, can_undo: bool) -> Self {
        Self {
            undo_epoch: can_undo.then_some(epoch),
            ..Self::new(format!("Task {id} changes"), diff)
        }
    }
}

/// Review-mode changeset: a file list on top, the selected file's diff below,
/// and the accept/deny counts in the footer. Deliberately not a plain list —
/// the user must be able to READ what is about to be written.
pub(super) fn draw_changeset(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    cs: &Changeset,
) -> Option<Hit> {
    let rect = centred(screen, 120, screen.height.saturating_sub(2).max(6));
    let (accepted, _) = cs.tally();
    let title = if cs.conflict {
        "Conflict · disk changed · refreshed diff".to_owned()
    } else if let Some(epoch) = cs.epoch {
        format!("Pending changes · task {epoch}")
    } else {
        "Pending changes".to_owned()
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
        return None;
    }
    let list_h = (cs.files.len() as u16).clamp(1, (inner.height / 3).max(1));
    let div_h = u16::from(inner.height >= list_h + 4);
    let footer_h = if inner.height >= 7 { 2 } else { 1 };
    let [list_area, div_area, diff_area, foot_area] = Layout::vertical([
        Constraint::Length(list_h),
        Constraint::Length(div_h),
        Constraint::Min(1),
        Constraint::Length(footer_h),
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
        cs.preview
            .borrow_mut()
            .draw(f, diff_area, theme, cs.cursor, &file.diff);
    }

    let apply = if accepted == 0 {
        "Enter reject all".to_owned()
    } else {
        format!("Enter apply {accepted}")
    };
    let mut keys = vec![Line::styled(
        if cs.conflict {
            " r reread · o overwrite selected · Esc discard".to_owned()
        } else {
            format!(" {apply} · Esc cancel")
        },
        Style::default().fg(theme.warn),
    )];
    if footer_h == 2 {
        keys.push(Line::styled(
            " Up/Down file · Space toggle · a all · n none",
            Style::default().fg(theme.dim),
        ));
    }
    f.render_widget(Paragraph::new(keys), foot_area);
    Some(Hit {
        area: list_area,
        start,
        shown: cs
            .files
            .len()
            .saturating_sub(start)
            .min(usize::from(list_area.height)),
        feedback: None,
        footer: Rect::default(),
    })
}

pub(super) fn draw_diff(f: &mut Frame, screen: Rect, theme: Theme, view: &DiffView) {
    let keys = if view.confirm_undo {
        "y restore this task's files · Esc cancel"
    } else if view.undo_epoch.is_some() {
        "u undo · [/] file · c copy · Ctrl+F find · {/} hunk · n numbers · Esc back"
    } else if view.output.is_some() {
        "o output · c copy · Ctrl+F find · [/] file · {/} hunk · n numbers · Esc back"
    } else {
        "c copy · Ctrl+F find · [/] file · {/} hunk · n numbers · Esc back"
    };
    view.reader
        .draw(f, screen, theme, 0, keys, view.undo_notice.as_deref());
}
