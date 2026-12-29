use std::cell::Cell;

use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::theme::Theme;
use super::super::ui;
use super::super::wrap_ranges;
use super::Hit;
use crate::agent::console;

type Keys = &'static [(&'static str, &'static str)];

/// Put the actions that change the next submission on the first screen.
/// A key may have a different role in a reader, a review or a session list.
pub const KEY_BINDINGS: &[(&str, Keys)] = &[
    (
        "Compose",
        &[
            ("Enter", "send · queue while running"),
            ("Ctrl+J", "new line"),
            ("/", "commands"),
            ("@path", "attach a file"),
            (
                "Tab / Shift+Tab",
                "suggestions · next / previous · Tab fills one",
            ),
            ("→ at end", "insert highlighted suggestion"),
            ("Ctrl+P", "preview permissions · Enter applies"),
            (
                "Shift+Tab",
                "idle without suggestions · next reasoning level",
            ),
            ("Ctrl+T", "idle · select a model for this chat"),
            (
                "Esc",
                "close suggestions or a panel first, then stop work or switch focus",
            ),
        ],
    ),
    (
        "Session",
        &[
            ("F1 / F2", "shortcuts / settings"),
            ("F1 in a menu", "show or hide this menu’s shortcuts"),
            ("Tab in help", "switch between commands and shortcuts"),
            ("Ctrl+F", "find in chat · Enter jumps · Tab inserts"),
            ("Ctrl+R", "switch sessions or search across chats"),
            ("F6", "find previous input · Enter inserts at the caret"),
            ("F7", "expand or shrink the editor"),
            ("F8", "fold or unfold the latest large paste"),
            ("F9", "stash, restore or swap drafts in this chat"),
            ("F10", "add a message to the front of the queue"),
            ("Alt+Up", "manage queued tasks"),
            ("Alt+M", "next message · queue, steer, stop & send, BTW"),
            ("Alt+U", "withdraw pending steering or recover missed text"),
            ("Alt+B", "ask aside · Alt+C copy · Alt+A add · Alt+X close"),
            ("Alt+Down", "append to the paused queue"),
            ("Ctrl+O", "cycle tool display for this session"),
            ("Alt+S", "cycle thinking summaries · session only"),
            ("Ctrl+G", "open the latest tool result"),
            ("Ctrl+B", "show or hide the sidebar on wide screens"),
            ("Ctrl+K", "find commands · Enter choose · Tab insert"),
            (
                "F4 /agents",
                "switch agents · r retries a failed read-only task",
            ),
            ("Ctrl+N", "new session · immediate while running"),
            ("F11", "open task dashboard"),
            ("Alt+Left / Right", "previous or next open session"),
            ("/theme", "preview theme · Enter applies"),
            ("F5 /tasks", "task history · F2 expand retry attempts"),
            ("/retry", "regenerate · confirm possible repeated effects"),
            (
                "/retry continue",
                "continue using saved answers and tool results",
            ),
            ("/retry edit", "edit the prompt · Esc restores the draft"),
            ("/retry queue", "retry first · resume the rest on success"),
            ("/retry skip", "review the next message before skipping"),
            ("/queue", "edit, reorder, remove or pause follow-ups"),
            ("/save", "retry saving this conversation"),
            (
                "/saveas",
                "save an independent copy · /reload reads the disk copy",
            ),
            ("/clear", "hide or restore the chat view"),
            (
                "F12 in sessions",
                "manage names, branches, exports and archives",
            ),
            ("/undo restore", "review the most recent file recovery"),
            ("Ctrl+C", "stop the current task or quit when idle"),
            ("Ctrl+D", "delete forward or quit on empty input"),
        ],
    ),
    (
        "Editing and selection",
        &[
            ("Ctrl+Z / Ctrl+Y", "undo / redo"),
            (
                "Ctrl+Z in queue",
                "restore a removed message before closing",
            ),
            ("Home / End", "start / end of the logical line"),
            ("Ctrl+← / Ctrl+→", "move by word"),
            ("Ctrl+A / Ctrl+E", "start / end of draft"),
            ("Ctrl+U / Ctrl+X", "delete to start / end of draft"),
            ("Ctrl+W", "delete previous word"),
            (
                "↑/↓",
                "move by display row, then history · Esc restores draft",
            ),
            ("Shift+↑/↓", "move by display row without recalling history"),
            (
                "Enter on one-line /...",
                "open a view or insert an action for review",
            ),
            ("Tab on welcome", "cycle through examples"),
            ("F2 / F3 / Tab", "sessions · star / preview / favourites"),
            ("F4 in sessions", "branch at a question or the end"),
            ("F6 / F7", "models · confirm saving default / backup"),
            ("F8", "models · confirm retry of failed task"),
            ("F9", "models · send test without history"),
            ("Ctrl+E in Find", "open selected search hit"),
        ],
    ),
    (
        "Approval and review",
        &[
            ("F2", "enter pending review · keep your draft"),
            ("y / t / a", "allow once / same command this task / session"),
            ("n / r / v", "deny / give reason / request revision"),
            (
                "b / Ctrl+C",
                "block commands and edits for task / stop task",
            ),
            (
                "Space / a / n",
                "toggle one file / select all / exclude all",
            ),
            ("f / [ ] / h", "file feedback / browse hunks / toggle hunk"),
            ("Enter / y", "check selected and discarded files / confirm"),
            ("/allow", "effective rules · history · revoke N · clear"),
            (
                "/plan on|off",
                "pause execution or restore previous permissions",
            ),
        ],
    ),
    (
        "Reading",
        &[
            ("PgUp/PgDn", "scroll · Ctrl+Home/End jumps"),
            (
                "F3 / Shift+F3",
                "open search or go to the next / previous hit",
            ),
            ("j / k · g / G", "next / previous item · first / newest"),
            ("[ / ] · a", "previous / next turn · start of answer"),
            ("/answer · m", "open latest answer · switch Markdown source"),
            ("i · { / }", "answer outline · previous / next heading"),
            ("c / p", "copy source / current paragraph in answer"),
            ("b / t", "open code / table from the answer"),
            ("w · ← / →", "toggle wrapping in code · pan horizontally"),
            ("Space / e", "fold tools / read the full result"),
            ("y / n", "copy the focused item / copy the answer"),
            ("Enter / i", "open the focused item / type"),
            ("g / G / c", "reader · first page / last page / copy"),
            ("w", "wrap tool output · Left/Right pans unwrapped lines"),
            (
                "b / n",
                "open code in an answer / toggle line numbers in code or diff",
            ),
            (
                "[ / ]",
                "previous / next file or code block · { / } changes hunk",
            ),
            ("o", "show the original tool output from a diff"),
            (
                "Mouse",
                "wheel scrolls · click previews · Ctrl+click opens source · right-click copies",
            ),
        ],
    ),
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

impl Help {
    fn keys(&self) -> &'static str {
        if self.shortcuts {
            "Tab commands · PgUp/PgDn scroll · Esc close"
        } else {
            "Tab shortcuts · PgUp/PgDn scroll · Esc close"
        }
    }

    pub(in super::super) fn shortcut(&self, hit: Hit, pos: Position, t: Theme) -> Option<KeyEvent> {
        ui::shortcut_event(hit.footer, t, self.keys(), pos)
    }
}

pub(super) fn draw_help(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    help: &Help,
    keys: bool,
) -> Option<Hit> {
    let title = if help.shortcuts {
        "Keyboard shortcuts"
    } else {
        "Commands"
    };
    let page = ui::Collection::draw(
        f,
        screen,
        theme,
        ui::ListSpec {
            title,
            meta: "",
            filter: false,
            preview: 0,
            footer: u16::from(keys),
        },
    );
    let inner = page.list;
    let mut body = help_lines(theme, help.shortcuts);
    if !help.shortcuts {
        body.extend(help.extra.iter().cloned());
    }
    let body = wrap_help(body, inner.width.saturating_sub(1) as usize);
    let max = body.len().saturating_sub(inner.height as usize);
    help.limit.set(max);
    let off = help.scroll.min(max);
    let end = (off + usize::from(inner.height)).min(body.len());
    ui::section(
        f,
        ui::row(screen, 0),
        theme,
        title,
        &format!("{end}/{}", body.len()),
    );
    let visible: Vec<_> = body
        .into_iter()
        .skip(off)
        .take(usize::from(inner.height))
        .collect();
    f.render_widget(Paragraph::new(visible), inner);
    super::draw_shortcuts(f, page.footer, theme, help.keys());
    Some(Hit {
        area: Rect::default(),
        start: 0,
        shown: usize::from(inner.height),
        step: 1,
        feedback: None,
        footer: page.footer,
    })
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
        let mut lines = Vec::new();
        for (name, keys) in KEY_BINDINGS {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::styled(format!("  {name}"), theme.key_style()));
            lines.extend(keys.iter().map(|(key, what)| row(key, what, 16)));
        }
        lines
    } else {
        console::command_rows("/")
            .iter()
            .map(|(command, what)| row(command, what, 23))
            .collect()
    }
}
