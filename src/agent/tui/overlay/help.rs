use std::cell::Cell;

use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::theme::Theme;
use super::super::wrap_ranges;
use super::{centred, clear_block};
use crate::agent::console;

/// Key bindings shown by the help overlay and the footer hint.
pub const KEY_BINDINGS: &[(&str, &str)] = &[
    ("Enter", "send the task (queues while the agent is busy)"),
    ("Ctrl+J", "insert a newline"),
    ("/", "show slash command suggestions"),
    ("Ctrl+K", "open the command palette"),
    ("Tab on welcome", "fill or cycle through example tasks"),
    (
        "Enter on /...",
        "fill the suggested command before running it",
    ),
    ("@path", "attach a file to the task"),
    ("Tab", "complete a command, argument, or @path"),
    ("Ctrl+Z / Ctrl+Y", "undo / redo the input"),
    ("Ctrl+← / Ctrl+→", "move by word"),
    (
        "Ctrl+O",
        "switch between compact and detailed tool previews",
    ),
    ("Ctrl+B", "toggle the workspace sidebar on wide terminals"),
    (
        "Ctrl+F",
        "find in the transcript or reader · Enter search · Ctrl+U clear",
    ),
    ("Ctrl+R", "browse saved sessions"),
    ("F2 / F3 / Tab", "sessions · star / preview / favorites"),
    ("F5 / F6 / F7", "models · test / set default / set backup"),
    ("Ctrl+T", "cycle the colour theme"),
    ("Ctrl+E", "read a search hit or open the latest tool result"),
    ("Space / e", "browse: fold tools / read the full result"),
    (
        "w",
        "tool output: toggle wrapping · Left/Right pan unwrapped lines",
    ),
    ("g / G / c", "reader: first page / last page / copy content"),
    (
        "b / n",
        "answer: open code · code or diff: toggle line numbers",
    ),
    (
        "[ / ]",
        "previous / next file or code block · { / } diff hunk",
    ),
    ("o", "tool diff: read the original output"),
    ("F1", "open keyboard shortcuts"),
    ("F2", "open settings"),
    (
        "F3 / Shift+F3",
        "open search or jump to the next / previous hit",
    ),
    ("/tasks [filter]", "find a task, inspect its changes or open details"),
    ("/queue", "edit, reorder, remove or pause follow-ups"),
    ("/save", "retry saving this conversation"),
    ("Ctrl+P", "switch to the next permission mode"),
    ("Shift+Tab", "next reasoning preset while idle"),
    ("Shift+↑/↓", "next / previous reasoning preset while idle"),
    ("PgUp/PgDn", "scroll (Ctrl+Home/End jump)"),
    (
        "Mouse",
        "wheel scrolls · click a tool to preview · Ctrl+click for source · right-click copies · Open / Copy on a code block",
    ),
    (
        "space / a / n",
        "pending changes: toggle file · accept all · reject all",
    ),
    (
        "Esc",
        "interrupt work, close a panel, or switch between input and browsing",
    ),
    (
        "j / k · g / G",
        "browse: next / previous item · first / newest",
    ),
    ("y / n", "browse: copy the focused item / copy the answer"),
    (
        "Enter / i",
        "browse: toggle a tool preview or open a diff or task / type",
    ),
    ("Ctrl+C", "quit and save the session"),
    (
        "y / a / n",
        "approval: once / same command this session / deny",
    ),
    ("r", "approval: deny and type a reason for the model"),
];

/// Full-screen scrollable help.
#[derive(Debug, Clone, Default)]
pub struct Help {
    pub scroll: usize,
    pub shortcuts: bool,
    pub limit: Cell<usize>,
    /// Project-specific commands appended by the caller (they come from disk,
    /// not from the static table this module owns).
    pub extra: Vec<Line<'static>>,
}

impl Help {
    pub fn scroll_by(&mut self, delta: isize) {
        let limit = self.limit.get();
        self.scroll = self
            .scroll
            .min(limit)
            .saturating_add_signed(delta)
            .min(limit);
    }

    pub fn switch_page(&mut self) {
        self.shortcuts = !self.shortcuts;
        self.scroll = 0;
    }
}

pub(super) fn draw_help(f: &mut Frame, screen: Rect, theme: Theme, help: &Help) {
    let rect = centred(screen, 100, screen.height.saturating_sub(4).max(8));
    let (title, keys) = if help.shortcuts {
        (
            "help · shortcuts",
            "Tab commands · PgUp/PgDn scroll · Esc close",
        )
    } else {
        (
            "help · commands",
            "Tab shortcuts · PgUp/PgDn scroll · Esc close",
        )
    };
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(3),
    };
    let mut body = help_lines(theme, help.shortcuts);
    if !help.shortcuts {
        body.extend(help.extra.iter().cloned());
    }
    // Wrap here rather than in `Paragraph`: a wrapped description must hang
    // under its own column (a continuation starting at the border reads as a
    // different command), and the scroll bound has to count real rows —
    // otherwise the last screenful is unreachable.
    let body = wrap_help(body, inner.width as usize);
    let max = body.len().saturating_sub(inner.height as usize);
    help.limit.set(max);
    let off = help.scroll.min(max);
    let end = (off + usize::from(inner.height)).min(body.len());
    clear_block(
        f,
        rect,
        theme,
        title,
        Some(&format!("{end}/{}", body.len())),
    );
    let visible: Vec<Line<'static>> = body
        .into_iter()
        .skip(off)
        .take(usize::from(inner.height))
        .collect();
    f.render_widget(Paragraph::new(visible), inner);
    super::draw_shortcuts(
        f,
        Rect {
            y: inner.bottom(),
            height: 1,
            ..inner
        },
        theme,
        keys,
    );
}

/// Wrap help rows to `width` columns with a hanging indent, so a long command
/// description continues under the description column instead of under the
/// border (where it reads as a different command). `Paragraph` cannot do this:
/// it wraps at column 0, and its scroll bound counts unwrapped rows, which
/// makes the last screenful of help unreachable.
fn wrap_help(rows: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return rows;
    }
    let mut out: Vec<Line<'static>> = Vec::with_capacity(rows.len());
    for row in rows {
        if row.width() <= width || row.spans.len() != 2 {
            out.push(row);
            continue;
        }
        let head = &row.spans[0];
        let description = &row.spans[1];
        let stacked = head.width() + 16 > width;
        let indent = if stacked {
            4.min(width - 1)
        } else {
            head.width()
        };
        if stacked {
            let chars = head.content.trim_end().chars().collect::<Vec<_>>();
            for (start, end) in wrap_ranges(&chars, width) {
                out.push(Line::styled(
                    chars[start..end].iter().collect::<String>(),
                    head.style,
                ));
            }
        }
        let chars = description.content.chars().collect::<Vec<_>>();
        for (start, end) in wrap_ranges(&chars, width - indent) {
            let prefix = if start == 0 && !stacked {
                head.clone()
            } else {
                Span::raw(" ".repeat(indent))
            };
            out.push(Line::from(vec![
                prefix,
                Span::styled(
                    chars[start..end].iter().collect::<String>(),
                    description.style,
                ),
            ]));
        }
    }
    out
}

pub fn help_lines(theme: Theme, shortcuts: bool) -> Vec<Line<'static>> {
    let row = |key: &str, what: &str, width: usize| {
        Line::from(vec![
            Span::styled(format!("  {key:<width$}  "), theme.key_style()),
            Span::styled(what.to_owned(), theme.body()),
        ])
    };
    if shortcuts {
        KEY_BINDINGS
            .iter()
            .map(|(key, what)| row(key, what, 16))
            .collect()
    } else {
        console::command_rows("/")
            .iter()
            .map(|(command, what)| row(command, what, 23))
            .collect()
    }
}
