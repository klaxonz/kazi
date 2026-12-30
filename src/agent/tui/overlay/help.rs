use std::cell::Cell;

use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::theme::Theme;
use super::super::ui;
use super::super::wrap_ranges;
use super::super::Screen;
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
            ("Esc", "dismiss one layer · keep running tasks active"),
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
            ("! / !!", "user command · next message / local only"),
            ("Alt+N", "annotate an answer · /review for Git"),
            ("Alt+J", "user command output · insert selected lines"),
            ("Alt+I", "review @files and images · Ctrl+V paste image"),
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
            ("Ctrl+C", "stop the current task · request exit when idle"),
            (
                "/keys",
                "inspect or rebind shortcuts · /keys reset restores defaults",
            ),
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
            (
                "/plan pin|unpin",
                "keep the current progress visible or release it",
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
    ui: &Screen,
    help: &Help,
    keys: bool,
) -> Option<Hit> {
    let theme = ui.theme;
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
    let mut body = help_for(ui, help.shortcuts);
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

#[cfg(test)]
pub fn help_lines(theme: Theme, shortcuts: bool) -> Vec<Line<'static>> {
    let mut ui = super::super::tests::test_screen();
    ui.theme = theme;
    help_for(&ui, shortcuts)
}

fn help_for(ui: &Screen, shortcuts: bool) -> Vec<Line<'static>> {
    let theme = ui.theme;
    let row = |key: &str, what: &str, width: usize| {
        Line::from(vec![
            Span::styled(format!("  {key:<width$}  "), theme.key_style()),
            Span::styled(what.to_owned(), theme.body()),
        ])
    };
    if shortcuts {
        let mut lines = Vec::new();
        let browse = ui.browse.get();
        let suggestions = !browse && !ui.command_hints().is_empty();
        let title = if browse {
            "Reading"
        } else if suggestions {
            "Suggestions"
        } else if ui.busy {
            "Running"
        } else {
            "Compose"
        };
        lines.push(Line::styled(format!("  {title}"), theme.key_style()));
        let mut active: Vec<(&str, &str)> = Vec::new();
        if ui.busy && !ui.cancelling {
            active.push(("Ctrl+C", "stop current task"));
        }
        if browse {
            active.extend([
                ("Enter", "open focused item"),
                ("j / k", "next / previous item"),
                ("i", "return to draft"),
            ]);
        } else if suggestions {
            active.extend([
                ("Tab / Shift+Tab", "next / previous suggestion"),
                ("Right at end", "insert suggestion"),
            ]);
        } else {
            active.extend([
                (
                    "Enter",
                    if ui.busy {
                        "send in selected mode"
                    } else {
                        "send"
                    },
                ),
                ("Ctrl+J", "new line"),
            ]);
        }
        active.extend([
            (
                "Esc",
                if suggestions {
                    "dismiss suggestions"
                } else if browse {
                    "return to draft"
                } else {
                    "dismiss one layer · keep tasks running"
                },
            ),
            ("Ctrl+R", "switch sessions"),
            ("Ctrl+K", "find commands"),
            ("Ctrl+F", "find in chat"),
            ("F2", "settings"),
            ("/keys", "view or change bindings"),
        ]);
        lines.extend(
            active
                .iter()
                .map(|(key, what)| row(&ui.keymap.remap("chat", key), what, 16)),
        );
        let muted = ratatui::style::Style::default().fg(theme.dim);
        for (name, keys) in KEY_BINDINGS {
            lines.push(Line::default());
            let foreign = *name == "Approval and review" || (*name == "Reading" && !browse);
            let label = if *name == title {
                format!("More · {name}")
            } else {
                name.to_string()
            };
            lines.push(Line::styled(
                format!("  {label}"),
                if foreign { muted } else { theme.key_style() },
            ));
            for &(key, what) in *keys {
                let inactive = foreign
                    || (browse && *name == "Compose")
                    || (ui.busy && matches!(key, "Ctrl+T" | "Shift+Tab"))
                    || (key == "Ctrl+G" && ui.transcript.last_tool().is_none())
                    || (key == "Alt+Up" && ui.queued.is_empty())
                    || (key == "F8" && ui.input.folded().is_none() && *name == "Session")
                    || (key == "F10" && !ui.can_queue_first());
                let key = if matches!(*name, "Compose" | "Session" | "Reading") {
                    ui.keymap.remap("chat", key)
                } else {
                    key.into()
                };
                let mut line = row(&key, what, 16);
                if inactive {
                    for span in &mut line.spans {
                        span.style = muted;
                    }
                }
                lines.push(line);
            }
        }
        lines.push(Line::styled("  Reader shortcuts", muted));
        for (key, what) in [
            ("Ctrl+F", "find in the open document"),
            ("F3 / Shift+F3", "next / previous result"),
        ] {
            lines.push(row(&ui.keymap.remap("reader", key), what, 16));
        }
        lines
    } else {
        let mut commands = console::command_rows("/");
        super::command_hints(&mut commands, ui);
        commands
            .iter()
            .map(|(command, what)| row(command, what, 23))
            .collect()
    }
}

impl Screen {
    /// A temporary view over a decision. Keep the underlying panel alive,
    /// including its editing state, selection and pending reply channel.
    pub(in crate::agent::tui) fn context_help(&self, f: &mut Frame) {
        let (name, hints) = if let Some(question) = &self.question {
            ("Question", question.help_keys().to_owned())
        } else if let Some(review) = &self.planning.review {
            (
                "Plan review",
                review.help_keys(&self.planning.book).to_owned(),
            )
        } else if let Some(approval) = self.front_approval() {
            let mut hints = if self.approval_draft_focus {
                "F2 enter review · Esc deny this action".to_owned()
            } else if approval.reason_mode {
                "Enter send reason · Esc back to choices".to_owned()
            } else {
                let mut hints = "Up/Down focus a choice · Enter select focused action".to_owned();
                if approval.more {
                    hints.push_str(" · Esc back to choices · m back");
                } else {
                    hints.push_str(" · Esc deny this action");
                    if self.approval_viewport.get().offers(approval.ask.id, 'm') {
                        hints.push_str(" · m more options");
                    }
                }
                for (key, action) in [
                    ('y', "allow once"),
                    ('t', "allow same command for this task"),
                    ('a', "allow same command for this session"),
                    ('n', "deny"),
                    ('r', "give reason"),
                    ('v', "request revision"),
                    ('b', "block writes for this task"),
                ] {
                    if self.approval_viewport.get().offers(approval.ask.id, key) {
                        hints.push_str(&format!(" · {key} {action}"));
                    }
                }
                hints
            };
            hints.push_str(" · PgUp/PgDn review details · Ctrl+C stop entire task");
            ("Approval", hints)
        } else if let Some(super::Overlay::Changeset(panel)) = &self.overlay {
            ("Review changes", panel.help_keys())
        } else {
            ("BTW", self.btw.help_keys().to_owned())
        };
        let t = self.theme;
        let area = super::centred(f.area(), 68, hints.split(" · ").count() as u16 + 4);
        super::dim_backdrop(f, f.area(), t);
        super::clear_block(f, area, t, &format!("{name} shortcuts"), Some("Esc back"));
        let rows = hints
            .split(" · ")
            .map(|hint| {
                let (key, action) = hint.split_once(' ').unwrap_or((hint, ""));
                Line::from(vec![
                    Span::styled(format!("  {key:<12} "), t.key_style()),
                    Span::styled(action.to_owned(), t.body()),
                ])
            })
            .collect();
        let inner = ui::band(area, 2, area.height.saturating_sub(3));
        f.render_widget(
            Paragraph::new(wrap_help(rows, usize::from(inner.width.saturating_sub(1)))),
            inner,
        );
    }
}
