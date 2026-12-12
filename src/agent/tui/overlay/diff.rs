use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::theme::Theme;
use super::{centred, clear_block, clip, draw_shortcuts, wrap_identifier, Hit};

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
    pub conflict: bool,
}

impl Changeset {
    pub fn new(files: Vec<ChangesetFile>, epoch: Option<u64>) -> Self {
        Self {
            files,
            cursor: 0,
            scroll: 0,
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
        self.scroll = 0;
    }

    /// `(accepted, rejected)` counts for the footer.
    pub fn tally(&self) -> (usize, usize) {
        let accepted = self.files.iter().filter(|f| f.accepted).count();
        (accepted, self.files.len() - accepted)
    }
}

/// Full-screen unified-diff viewer (`/diff`). Owns its own scroll so a long
/// diff never disturbs the conversation viewport.
#[derive(Debug, Clone, Default)]
pub struct DiffView {
    /// `tool · path` line shown in the title.
    pub title: String,
    pub diff: String,
    pub scroll: usize,
    pub(in super::super) undo_epoch: Option<u64>,
    pub(in super::super) confirm_undo: bool,
    pub(in super::super) undo_notice: Option<String>,
}

impl DiffView {
    pub fn new(title: impl Into<String>, diff: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            diff: diff.into(),
            ..Self::default()
        }
    }

    pub(in super::super) fn for_task(id: u64, epoch: u64, diff: String, can_undo: bool) -> Self {
        Self {
            undo_epoch: can_undo.then_some(epoch),
            ..Self::new(format!("Task {id} changes"), diff)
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

/// Full-screen diff viewer: every hunk row, coloured, with a scrollbar-ish
/// position hint in the footer.
pub(super) fn draw_diff(f: &mut Frame, screen: Rect, theme: Theme, view: &DiffView) {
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
    if view.confirm_undo {
        footer.push(Line::styled(
            clip(keys, inner.width as usize),
            Style::default().fg(theme.warn),
        ));
    } else {
        draw_shortcuts(
            f,
            Rect {
                y: inner.bottom() - 1,
                height: 1,
                ..inner
            },
            theme,
            keys,
        );
    }
    f.render_widget(
        Paragraph::new(footer),
        Rect {
            y: inner.bottom().saturating_sub(footer_h),
            height: footer_h,
            ..inner
        },
    );
}
