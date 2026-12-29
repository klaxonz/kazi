//! Explicit scope for file-only undo, including checkpoints from other chats.
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::Frame;
use std::cell::Cell;

use super::super::theme::sanitize_terminal;
use super::super::ui;
use super::{centred, clear_block, draw_shortcuts, Hit, Theme};
use crate::tools::checkpoint::UndoPreview;

#[derive(Debug, Clone)]
pub struct Review {
    pub(crate) preview: UndoPreview,
    offset: Cell<usize>,
    limit: Cell<usize>,
    ready: Cell<bool>,
}

impl Review {
    pub(crate) fn new(preview: UndoPreview) -> Self {
        Self {
            preview,
            offset: Cell::new(0),
            limit: Cell::new(0),
            ready: Cell::new(false),
        }
    }

    pub fn step(&self, delta: isize) {
        self.offset.set(
            self.offset
                .get()
                .saturating_add_signed(delta)
                .min(self.limit.get()),
        );
    }

    pub fn can_apply(&self) -> bool {
        self.ready.get()
    }

    fn keys(&self) -> &'static str {
        if !self.ready.get() {
            "Esc cancel"
        } else if self.limit.get() > 0 {
            "y confirm · Esc cancel · ↑/↓ scroll"
        } else {
            "y confirm · Esc cancel"
        }
    }

    pub fn shortcut(&self, hit: Hit, position: Position, theme: Theme) -> Option<KeyEvent> {
        ui::shortcut_event(hit.footer, theme, self.keys(), position)
    }
}

pub(super) fn draw(f: &mut Frame, screen: Rect, theme: Theme, panel: &Review) -> Option<Hit> {
    panel.ready.set(false);
    if screen.width < 26 || screen.height < 9 {
        let rect = centred(screen, 48, 4);
        ui::sheet(f, rect, theme, "Undo", "");
        let inner = ui::inset(rect, 1);
        f.render_widget(
            Line::styled("Enlarge to review", theme.body()),
            ui::row(inner, 1),
        );
        let footer = ui::bottom(inner, 1);
        draw_shortcuts(f, footer, theme, "Esc cancel");
        return Some(Hit::footer(footer));
    }
    let full = centred(screen, 110, screen.height);
    let width = usize::from(full.width.saturating_sub(4));
    let dim = Style::default().fg(theme.dim);
    let warning = Style::default().fg(theme.warn);
    let mut lines = Vec::new();
    let mut row = |text: String, style: Style| {
        for line in super::super::source_rows(&text, width) {
            lines.push(Line::styled(line.to_owned(), style));
        }
    };
    let mut count = 0;
    for task in &panel.preview.epochs {
        let session = task
            .meta
            .as_ref()
            .and_then(|m| m.session.as_deref())
            .unwrap_or("Unknown session");
        let when = if task.meta.is_none() {
            "Unknown run"
        } else if !task.same_launch {
            "Previous run"
        } else {
            "This run"
        };
        let owner = if task.same_session {
            "Current chat"
        } else if task
            .meta
            .as_ref()
            .and_then(|m| m.session.as_ref())
            .is_some()
        {
            "Other chat"
        } else {
            "Unknown chat"
        };
        row(
            format!(
                "{}{sep}{owner}{sep}{when}",
                sanitize_terminal(session),
                sep = theme.separator()
            ),
            if task.same_session && task.same_launch {
                theme.heading_style()
            } else {
                warning
            },
        );
        if let Some(meta) = &task.meta {
            row(
                theme.clip(
                    &sanitize_terminal(&meta.task).replace(['\r', '\n'], " "),
                    width,
                ),
                dim,
            );
        }
        if task.paths.is_empty() {
            row("No file changes".into(), dim);
        }
        for (i, path) in task.paths.iter().enumerate() {
            let remove = task.removes(i);
            let path = sanitize_terminal(&path.display().to_string());
            let action = if remove { "Remove " } else { "Restore" };
            row(
                format!("{action}  {path}"),
                if remove { warning } else { theme.body() },
            );
            if let Some(diff) = task.diffs.get(i) {
                for line in diff.lines() {
                    row(
                        sanitize_terminal(line),
                        if line.starts_with('-') || line.starts_with("Later edit") {
                            warning
                        } else {
                            dim
                        },
                    );
                }
            }
            count += 1;
        }
    }
    let hint = if count == 0 {
        "Skip these checkpoints. Chats stay unchanged."
    } else {
        "Files backed up first · /undo restore reverses this · chats unchanged."
    };
    let notes: Vec<_> = super::super::source_rows(hint, width).collect();
    let capacity = usize::from(screen.height.saturating_sub(6))
        .saturating_sub(notes.len())
        .max(1);
    let shown = lines.len().min(capacity);
    let base = (shown + notes.len() + 4) as u16;
    let pad = usize::from(screen.height >= base + 6);
    let rect = centred(screen, 110, base + (pad * 2) as u16);
    let at = |y: usize| Rect::new(rect.x + 2, rect.y + y as u16, width as u16, 1);
    let limit = lines.len() - shown;
    let top = panel.offset.get().min(limit);
    panel.limit.set(limit);
    panel.offset.set(top);
    let badge = format!("{}–{} of {}", top + 1, top + shown, lines.len());
    let title = if count == 0 {
        "Skip empty checkpoints?"
    } else {
        "Undo file changes?"
    };
    clear_block(f, rect, theme, title, (limit > 0).then_some(badge.as_str()));
    for (n, line) in lines.into_iter().skip(top).take(shown).enumerate() {
        f.render_widget(line, at(n + 1 + pad));
    }
    for (n, note) in notes.iter().enumerate() {
        let notice = at(shown + 2 + n + pad);
        ui::surface(f, notice, theme, ui::Role::WarnBg);
        f.render_widget(Line::styled(*note, warning), notice);
    }
    let footer = at(shown + notes.len() + 2 + pad * 2);
    panel.ready.set(footer.y < rect.bottom().saturating_sub(1));
    if panel.can_apply()
        && !ui::shows_shortcut(
            footer,
            theme,
            panel.keys(),
            ratatui::crossterm::event::KeyCode::Char('y'),
        )
    {
        panel.ready.set(false);
    }
    draw_shortcuts(f, footer, theme, panel.keys());
    Some(Hit {
        step: 1,
        area: Rect::default(),
        start: 0,
        shown,
        feedback: None,
        footer,
    })
}
