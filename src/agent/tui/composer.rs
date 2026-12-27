use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::render::short_model;
use super::ui;
use super::Screen;
use crate::tools::PermissionMode;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ComposerAction {
    Link(std::sync::Arc<str>),
    QueueItem(usize),
    Directory,
    RecentSession(String),
    Example(usize),
    Permissions,
    Effort,
    Command(&'static str),
    Follow,
    Result(usize),
    Code {
        entry: usize,
        block: usize,
        copy: bool,
    },
    FailureDetails(u64),
    TaskDetails(u64),
    TaskPatch {
        id: u64,
        undo: bool,
    },
    ToggleSidebarSection(super::render::SidebarSection),
    Key(KeyEvent),
}

impl ComposerAction {
    pub(super) fn key(code: KeyCode) -> Self {
        Self::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    pub(super) fn ctrl(letter: char) -> Self {
        Self::Key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL))
    }
}

pub(super) type ComposerHits = ui::Targets<ComposerAction>;

impl ComposerHits {
    pub(super) fn link_at(&self, pos: Position) -> Option<(Rect, &str)> {
        match self.find(pos)? {
            (rect, ComposerAction::Link(url)) => Some((rect, url)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct InputHit {
    area: Rect,
    budget: usize,
    first: usize,
    text_offset: usize,
}

pub(super) struct Draft {
    rows: Vec<String>,
    caret_row: usize,
    caret_col: usize,
    budget: usize,
    with_status: bool,
}

impl Draft {
    pub(super) fn height(&self, roomy: bool) -> u16 {
        self.rows.len().min(6) as u16
            + if !self.with_status {
                0
            } else if roomy {
                4
            } else {
                2
            }
    }
}

impl Screen {
    pub(super) fn draft(&self, width: u16, with_status: bool) -> Draft {
        let padding = if with_status { 4 } else { 0 };
        let budget = usize::from(width)
            .saturating_sub(padding + 1 + self.theme.glyphs.prompt.width())
            .max(1);
        let (rows, caret_row, caret_col) = self.input.visual_rows(budget);
        Draft {
            rows,
            caret_row,
            caret_col,
            budget,
            with_status,
        }
    }

    pub(super) fn focus_input(&self) {
        self.browse.set(false);
        self.focus.set(None);
    }

    pub(super) fn click_input(&mut self, position: Position) -> bool {
        let Some(hit) = self
            .input_hit
            .get()
            .filter(|hit| hit.area.contains(position))
        else {
            return false;
        };
        self.focus_input();
        let row = hit.first + usize::from(position.y - hit.area.y);
        let col = usize::from(position.x - hit.area.x).saturating_sub(hit.text_offset);
        if let Some(index) = self.input.caret_at_visual(row, col, hit.budget) {
            self.input.set_cursor(index);
        }
        true
    }

    pub(super) fn draw_input(&self, f: &mut Frame, area: Rect, draft: Draft, home: bool) {
        if area.is_empty() {
            return;
        }
        let theme = self.theme;
        if self.overlay.as_ref().is_some_and(super::Overlay::is_docked) {
            // Use the original draft, never the query, while the menu has focus.
            ui::surface(f, area, theme, ui::Role::Field);
            let content = ui::inset(area, 2);
            let y = if area.height >= 3 { 1 } else { 0 };
            let value = if self.input.text.is_empty() {
                "Empty"
            } else {
                &self.input.text
            };
            let raw =
                super::theme::sanitize_terminal(value).replace('\n', theme.glyph(" ↵ ", " / "));
            let preview = ui::fit(
                &raw,
                usize::from(content.width.saturating_sub(7)),
                theme.glyphs.ellipsis,
            );
            let line = Line::from(vec![
                Span::styled("Draft  ", Style::default().fg(theme.faint)),
                Span::styled(preview, Style::default().fg(theme.dim)),
            ]);
            f.render_widget(line, ui::row(content, y));
            return;
        }
        let browse = self.browse.get() || self.overlay.is_some();
        let active = if browse { theme.faint } else { theme.accent };
        let inset = if draft.with_status { 2 } else { 0 };
        let status = draft.with_status && area.height >= 2;
        let pad = u16::from(status && area.height >= draft.rows.len().min(6) as u16 + 4);
        let extra = if status && area.height >= 3 {
            2 + 2 * pad
        } else {
            u16::from(status)
        };
        let body = ui::band(area, pad, area.height.saturating_sub(extra).max(1));
        ui::surface(f, area, theme, ui::Role::Field);
        if draft.with_status {
            ui::rail(f, area, theme, active);
        }
        if status {
            let info = ui::inset(ui::row(area, area.height - 1 - pad), inset);
            self.draw_metadata(f, info, home);
        }

        let prompt = theme.glyphs.prompt;
        let text_offset = usize::from(inset) + 1 + prompt.width();
        let first = draft
            .caret_row
            .saturating_sub(usize::from(body.height.saturating_sub(1)));
        self.input_hit.set(Some(InputHit {
            area: body,
            budget: draft.budget,
            first,
            text_offset,
        }));
        let prompt_style = Style::default().fg(active).add_modifier(Modifier::BOLD);
        let mut lines = Vec::with_capacity(usize::from(body.height));
        let mut ghost = (!browse).then(|| self.ghost_completion()).flatten();
        if self.input.text.is_empty() && !browse {
            let hints = if self.busy {
                [" Queue a follow-up", " Add a task"]
            } else if self.queue_paused && !self.queued.is_empty() {
                [" Send a new task", " New task"]
            } else if self.transcript.is_empty() {
                [" What should we work on?", " Describe a task"]
            } else {
                [" Ask a follow-up", " Message"]
            };
            ghost = hints
                .into_iter()
                .find(|hint| hint.width() <= draft.budget)
                .map(str::to_owned);
        }
        for (index, text) in draft
            .rows
            .iter()
            .enumerate()
            .skip(first)
            .take(usize::from(body.height))
        {
            let lead = if index == first {
                Span::styled(prompt, prompt_style)
            } else {
                Span::raw(" ")
            };
            let mut line = Line::from(vec![lead, Span::raw(" "), Span::raw(text.as_str())]);
            if index == draft.caret_row {
                if let Some(ghost) = ghost
                    .take()
                    .filter(|ghost| text.width() + ghost.width() <= draft.budget)
                {
                    line.push_span(Span::styled(ghost, Style::default().fg(theme.faint)));
                }
            }
            lines.push(line);
        }
        f.render_widget(
            Paragraph::new(lines).style(Style::default().fg(if self.overlay.is_some() {
                theme.dim
            } else {
                theme.text
            })),
            ui::inset(body, inset),
        );
        if !browse {
            f.set_cursor_position(Position::new(
                (body.x + (text_offset + draft.caret_col) as u16).min(body.right() - 1),
                body.y + (draft.caret_row - first) as u16,
            ));
        }
    }

    pub(super) fn blocked_command(&self) -> Option<&str> {
        let verb = self.input.text.split_whitespace().next()?;
        (self.busy && verb.starts_with('/') && !crate::agent::console::works_while_busy(verb))
            .then_some(verb)
    }

    pub(super) fn has_generated_name(&self) -> bool {
        self.session_name
            .strip_prefix("chat-")
            .is_some_and(|id| id.len() == 8 && id.bytes().all(|c| c.is_ascii_hexdigit()))
    }

    /// The header carries persistent location and navigation. The editor
    /// status line is reserved for the current operation and model.
    pub(super) fn draw_session_heading(&self, f: &mut Frame, area: Rect, home: bool) {
        use ComposerAction as Action;
        if area.is_empty() {
            return;
        }
        let t = self.theme;
        let mut hits = self.composer_hits.borrow_mut();
        let mut bar = ui::ActionRow::new(f, area, t, &mut hits);
        let page =
            self.overlay.as_ref().is_some_and(super::Overlay::is_page) && !self.has_approval();
        if page {
            let exit = match &self.overlay {
                Some(super::Overlay::Changeset(_)) => "Discard",
                Some(super::Overlay::Diff(d)) if d.confirm_undo => "Cancel",
                _ => "Back",
            };
            bar.shortcut("Esc", exit, Action::key(KeyCode::Esc), true);
        } else if self.has_approval() || self.overlay.is_some() {
            // The focused decision or filter owns all shortcuts.
        } else if area.width >= 74 {
            bar.shortcut("F2", "Settings", Action::key(KeyCode::F(2)), true);
            bar.shortcut("Ctrl+R", "Sessions", Action::ctrl('r'), true);
        } else {
            bar.shortcut("Ctrl+R", "", Action::ctrl('r'), true);
        }
        bar.gap(2);
        if !home && area.width >= 40 {
            bar.place(Line::from(ui::tag(t, "K", t.accent)), None, false);
        }
        let cwd = self.display_cwd.as_deref().unwrap_or(&self.cwd);
        let cwd = super::theme::sanitize_terminal(cwd).replace('\n', " ");
        let title = if self.has_generated_name() || self.session_name.is_empty() {
            if home {
                "New session".into()
            } else {
                "Session".into()
            }
        } else {
            super::theme::sanitize_terminal(&self.session_name).replace('\n', " ")
        };
        if !cwd.is_empty() {
            let budget = bar.room(false);
            let reserve = (title.width() + 5).min(budget / 2);
            let label = directory_label(&cwd, budget.saturating_sub(reserve).min(60), t.ascii());
            let ink = if home { t.text } else { t.faint };
            bar.place(
                Line::styled(label, Style::default().fg(ink)),
                (!page).then_some(Action::Directory),
                false,
            );
            if bar.room(false) >= 7 {
                bar.place(
                    Line::styled("/", Style::default().fg(t.border)),
                    None,
                    false,
                );
            } else {
                return;
            }
        }
        let title = ui::fit(&title, bar.room(false), t.glyphs.ellipsis);
        bar.place(
            Line::styled(title, t.body().add_modifier(Modifier::BOLD)),
            (!page).then(|| Action::ctrl('r')),
            false,
        );
    }

    /// Persistent settings stay at fixed positions as the activity footer changes.
    fn draw_metadata(&self, f: &mut Frame, area: Rect, home: bool) {
        use ComposerAction as Action;
        let t = self.theme;
        let mut hits = self.composer_hits.borrow_mut();
        let mut bar = ui::ActionRow::new(f, area, t, &mut hits);
        let (mode, ink) = match self.mode {
            PermissionMode::ReadOnly => ("Read-only", t.warn),
            PermissionMode::Review => ("Review", t.accent),
            PermissionMode::Plan => ("Plan", t.accent_alt),
            PermissionMode::Edit => ("Edit", t.accent),
            PermissionMode::Yolo if area.width >= 40 => ("Auto-approve", t.err),
            PermissionMode::Yolo => ("YOLO", t.err),
        };
        bar.place(
            Line::styled(mode, Style::default().fg(ink).add_modifier(Modifier::BOLD)),
            (!self.busy).then_some(Action::Permissions),
            false,
        );
        let typing = !self.input.text.is_empty();
        let commands = self.input.text.trim_start().starts_with('/');
        let selecting = self.selected_suggestion().is_some();
        if self.overlay.is_none()
            && !self.browse.get()
            && !commands
            && !selecting
            && area.width >= 38
        {
            let (key, action, code) = if self.busy {
                ("Enter", "Queue", KeyCode::Enter)
            } else if typing {
                (
                    "Enter",
                    if self.queue_paused && !self.queued.is_empty() {
                        "Send now"
                    } else {
                        "Send"
                    },
                    KeyCode::Enter,
                )
            } else if home && self.can_choose_prompt() {
                ("Tab", "Example", KeyCode::Tab)
            } else {
                ("/", "Commands", KeyCode::Char('/'))
            };
            let label = format!("{key} {action}");
            bar.place(
                Line::styled(
                    label,
                    Style::default()
                        .fg(if typing { t.accent } else { t.dim })
                        .add_modifier(Modifier::BOLD),
                ),
                (typing || !self.busy).then(|| Action::key(code)),
                true,
            );
        }
        let show_usage = self.max_context > 0 && (!home || self.est_tokens > 0);
        let usage = if show_usage {
            let tenths = self.est_tokens.saturating_mul(1000) / self.max_context;
            if tenths % 10 == 0 {
                format!("{}%", tenths / 10)
            } else {
                format!("{}.{}%", tenths / 10, tenths % 10)
            }
        } else {
            String::new()
        };
        let dim = Style::default().fg(t.dim);
        let effort = self.reasoning_effort.as_deref().unwrap_or(&self.preset);
        let effort = super::theme::sanitize_terminal(effort).replace('\n', " ");
        let reserve = if show_usage { usage.width() + 2 } else { 0 };
        let separator = t.glyph("·", "|");
        bar.gap(1);
        let available = bar.room(false).saturating_sub(reserve);
        let mut model =
            super::theme::sanitize_terminal(&short_model(&self.provider_model)).replace('\n', " ");
        // A long provider alias must never push the model identifier out of view.
        if let Some(nick) = self.model_provider.as_deref().filter(|nick| {
            area.width >= 80
                && !nick.is_empty()
                && *nick != model
                && nick.width() + 1 + model.width() <= available.saturating_sub(2)
        }) {
            let nick = super::theme::sanitize_terminal(nick).replace('\n', " ");
            model = format!("{nick}/{model}");
        }
        if !model.is_empty() && available >= 6 {
            let label = ui::fit(&model, available - 2, t.glyphs.ellipsis);
            bar.place(
                Line::styled(separator, Style::default().fg(t.faint)),
                None,
                false,
            );
            bar.place(
                Line::styled(label, dim),
                (!self.busy).then_some(Action::Command("model")),
                false,
            );
        }
        bar.gap(2);
        if !effort.is_empty() && effort.width() + 3 + reserve <= bar.room(false) {
            bar.place(
                Line::styled(separator, Style::default().fg(t.faint)),
                None,
                false,
            );
            bar.place(
                Line::styled(effort, dim),
                (!self.busy && self.reasoning_effort.is_none()).then_some(Action::Effort),
                false,
            );
        }
        if show_usage {
            let color = if self.est_tokens.saturating_mul(100) / self.max_context < 60 {
                t.faint
            } else {
                t.usage_color(self.est_tokens, self.max_context)
            };
            let mut line = Line::default();
            if bar.room(false) >= usage.width() + 8 {
                line = ui::progress(t, 7, self.est_tokens, self.max_context, color);
                line.push_span(" ");
            }
            line.push_span(Span::styled(usage, Style::default().fg(color)));
            bar.place(line, Some(Action::Command("context")), false);
        }
    }

    pub(super) fn draw_status(&self, frame: &mut Frame, area: Rect, show_sidebar: bool) {
        use ComposerAction as Action;
        if area.is_empty() {
            return;
        }
        let theme = self.theme;
        let dim = Style::default().fg(theme.dim);
        let mut hits = self.composer_hits.borrow_mut();
        let mut bar = ui::ActionRow::new(frame, area, theme, &mut hits);
        let key = |c| Action::key(KeyCode::Char(c));
        let enter = Action::key(KeyCode::Enter);
        let tab = Action::key(KeyCode::Tab);
        let esc = Action::key(KeyCode::Esc);
        let browsing = self.browse.get();
        let typing = !self.input.text.is_empty();
        let suggestions = self.command_hints().len();
        let completing = !browsing && suggestions > 0;
        let mention = completing && self.mentions.choices(&self.input).is_some();

        // Keep the action on Esc unambiguous, even in a narrow split.
        if browsing {
            bar.shortcut("i", "edit", key('i'), false);
        } else if completing {
            bar.shortcut("Esc", "hide", esc.clone(), true);
        } else if self.input.has_parked_draft() {
            bar.shortcut("Esc", "restore draft", esc.clone(), true);
        } else if self.busy && !self.cancelling {
            bar.shortcut("Esc", "Stop", esc.clone(), true);
        }
        if self.reading.get().is_some() {
            let n = self.new_lines.get();
            let ascii = theme.glyphs.prompt == ">";
            let label = if n > 0 {
                if ascii {
                    format!("v {n} new | Ctrl+End")
                } else {
                    format!("↓ {n} new · Ctrl+End")
                }
            } else if bar.area.width >= 43 {
                if ascii {
                    "v Back to latest | Ctrl+End".into()
                } else {
                    "↓ Back to latest · Ctrl+End".into()
                }
            } else {
                "Ctrl+End latest".into()
            };
            let label = if label.width() <= usize::from(bar.area.width) {
                label
            } else {
                "Ctrl+End".into()
            };
            bar.place(
                Line::styled(label, theme.selection().add_modifier(Modifier::BOLD)),
                Some(Action::Follow),
                true,
            );
        }
        if self.save_failed {
            bar.place(
                Line::styled(
                    format!("Unsaved{}/save", theme.separator()),
                    Style::default().fg(theme.warn),
                ),
                Some(Action::Command("save")),
                true,
            );
        } else if let Some(message) = self.feedback_text() {
            let available = usize::from(bar.area.width.saturating_sub(5));
            if available >= 6 {
                bar.place(
                    Line::styled(theme.clip(message, available), theme.key_style()),
                    None,
                    true,
                );
            }
        }
        if browsing {
            if let Some(index) = self.focus.get() {
                let label = if matches!(
                    self.transcript.tool_view(index),
                    super::transcript::ToolView::GroupHead { folded: true }
                ) {
                    "expand"
                } else if self
                    .transcript
                    .tool_at(index)
                    .is_some_and(|card| card.diff.is_none())
                {
                    "preview"
                } else {
                    "open"
                };
                bar.shortcut("Enter", label, enter, false);
                bar.shortcut("y", "copy", key('y'), false);
            } else {
                bar.shortcut("PgUp", "scroll", Action::key(KeyCode::PageUp), false);
            }
            return;
        }
        if self.selected_suggestion().is_some() {
            if suggestions > 1 {
                let arrows = if theme.glyphs.prompt == ">" {
                    "Up/Down"
                } else {
                    "↑/↓"
                };
                bar.place(Line::styled(arrows, theme.key_style()), None, false);
            }
            if mention {
                bar.shortcut("Tab/Enter", "insert", tab, false);
            } else {
                bar.shortcut("Enter", "insert", enter, false);
                if suggestions > 1 {
                    bar.shortcut(
                        "Tab",
                        if self.ghost_completion().is_none() {
                            "next"
                        } else {
                            "complete"
                        },
                        tab,
                        false,
                    );
                }
            }
            return;
        }
        if self.input.text.trim_start().starts_with('/') {
            if let Some(token) =
                crate::agent::console::pending_command(&self.input.text).filter(|token| {
                    !crate::agent::console::is_builtin_command(token)
                        && !self.customs.iter().any(|c| c.name == *token)
                })
            {
                if self.hints_hidden
                    && !super::overlay::command_rows(token, &self.customs).is_empty()
                {
                    bar.shortcut("Tab", "complete", tab, false);
                } else {
                    bar.place(Line::styled("No matching command", dim), None, false);
                    bar.shortcut("Ctrl+K", "commands", Action::ctrl('k'), false);
                }
            } else if self.blocked_command().is_some() {
                bar.place(
                    Line::styled(
                        "Wait for the task to finish",
                        Style::default().fg(theme.warn),
                    ),
                    None,
                    false,
                );
            } else {
                let cmd = self.input.text.trim_start();
                if cmd == "/undo" || cmd.starts_with("/undo ") {
                    bar.shortcut("Enter", "review files", enter, false);
                    bar.place(
                        Line::styled(
                            format!(
                                "Includes other sessions and previous runs{}keeps chat history",
                                theme.separator()
                            ),
                            dim,
                        ),
                        None,
                        false,
                    );
                    return;
                }
                if cmd == "/rewind" || cmd.starts_with("/rewind ") {
                    let arg = cmd.strip_prefix("/rewind").unwrap_or_default().trim();
                    let label = if arg.is_empty() {
                        "Choose a question, then review chat and file changes".into()
                    } else if arg == "1" {
                        "Restore files and remove the last task from this run".into()
                    } else if arg.parse::<usize>().is_ok_and(|n| n > 1) {
                        format!("Restore files and remove the last {arg} tasks from this run")
                    } else {
                        "Use /rewind or /rewind <positive count>".into()
                    };
                    bar.shortcut(
                        "Enter",
                        if arg.is_empty() { "choose" } else { "rewind" },
                        enter,
                        false,
                    );
                    bar.place(
                        Line::styled(
                            label,
                            Style::default().fg(if arg.is_empty() {
                                theme.dim
                            } else {
                                theme.warn
                            }),
                        ),
                        None,
                        false,
                    );
                    return;
                }
                if cmd == "/rename" || cmd.starts_with("/rename ") {
                    let arg = cmd.trim_start_matches("/rename").trim();
                    let hint = if arg.is_empty() {
                        format!("Current name{}{}", theme.separator(), self.session_name)
                    } else {
                        let name = crate::agent::console::slugify(arg);
                        format!(
                            "Save as {name}{}keep {}",
                            theme.separator(),
                            self.session_name
                        )
                    };
                    bar.shortcut(
                        "Enter",
                        if arg.is_empty() {
                            "name session"
                        } else {
                            "save"
                        },
                        enter,
                        false,
                    );
                    bar.place(
                        Line::styled(
                            theme.clip(&hint, usize::from(bar.area.width.saturating_sub(6))),
                            dim,
                        ),
                        None,
                        false,
                    );
                    return;
                }
                if cmd == "/branch" || cmd.starts_with("/branch ") {
                    bar.shortcut(
                        "Enter",
                        if cmd.trim() == "/branch --from" {
                            "choose question"
                        } else {
                            "branch"
                        },
                        enter,
                        false,
                    );
                    if cmd.trim() != "/branch --from" {
                        bar.place(
                            Line::styled("/branch --from to revise an earlier question", dim),
                            None,
                            false,
                        );
                    }
                    return;
                }
                bar.shortcut("Enter", "run", enter, false);
                if self.input.text.ends_with(' ')
                    && matches!(
                        self.input.text.trim(),
                        "/model"
                            | "/provider"
                            | "/usage"
                            | "/resume"
                            | "/permission"
                            | "/effort"
                            | "/yolo"
                            | "/theme"
                            | "/details"
                            | "/sidebar"
                            | "/queue"
                            | "/find"
                            | "/retry"
                            | "/compact"
                    )
                {
                    bar.shortcut("Tab", "options", tab, false);
                }
            }
            return;
        }
        if typing {
            if area.width < 42 {
                bar.shortcut(
                    "Enter",
                    if self.busy { "Queue" } else { "Send" },
                    enter,
                    false,
                );
            }
            if self.input.text[..self.input.byte_of(self.input.cursor)]
                .rsplit(char::is_whitespace)
                .next()
                .is_some_and(|token| token.starts_with('@'))
            {
                bar.shortcut("Tab", "complete path", tab, false);
            } else if self.can_choose_prompt() {
                bar.shortcut("Tab", "next example", tab, false);
            } else if !self.busy {
                bar.shortcut("Ctrl+J", "new line", Action::ctrl('j'), false);
            }
        }
        if self.busy {
            let available = usize::from(bar.area.width.saturating_sub(7));
            let command = (!self.cancelling
                && self.active_tools.values().any(|name| name == "run_command"))
            .then(|| self.transcript.live_command())
            .flatten();
            // The command row already has a timer. Keep a compact status when
            // the user has scrolled away, otherwise offer live output controls.
            if let Some(command) = command {
                if self.reading.get().is_some() {
                    let seconds = command.elapsed_ms / 1000;
                    let suffix = if seconds > 0 {
                        format!("  {seconds}s")
                    } else {
                        String::new()
                    };
                    let title =
                        super::theme::sanitize_terminal(&command.summary).replace('\n', " ");
                    let label = theme.clip(&title, available.saturating_sub(suffix.width()));
                    bar.place(
                        Line::styled(
                            format!("{} {label}{suffix}", theme.spinner(self.spinner.get())),
                            Style::default().fg(theme.accent),
                        ),
                        None,
                        false,
                    );
                } else {
                    let label = if self.transcript.details() {
                        "less output"
                    } else {
                        "more output"
                    };
                    bar.shortcut("Ctrl+O", label, Action::ctrl('o'), false);
                }
            } else {
                let label = format!(
                    "{} {}",
                    theme.spinner(self.spinner.get()),
                    self.activity_label(available)
                );
                let waiting = self
                    .retry_wait
                    .as_ref()
                    .is_some_and(|state| state.borrow().is_some());
                let color = if self.cancelling || waiting {
                    theme.warn
                } else {
                    theme.accent
                };
                bar.place(Line::styled(label, Style::default().fg(color)), None, false);
            }
        }
        let show_queue = !show_sidebar
            && !self.queued.is_empty()
            && bar.frame.area().height < super::render::QUEUE_DOCK_MIN_HEIGHT;
        if show_queue {
            let (label, color) = if self.queue_paused {
                ("paused", theme.warn)
            } else {
                ("waiting", theme.dim)
            };
            bar.place(
                Line::styled(
                    format!("{} {label}", self.queued.len()),
                    Style::default().fg(color),
                ),
                Some(Action::Command("queue")),
                false,
            );
        }
        if self.feedback_text().is_none() && !self.save_failed && !completing {
            if let Some((_, url)) = self.link_pointer.and_then(|pos| bar.hits.link_at(pos)) {
                let budget = usize::from(bar.area.width).saturating_sub(21);
                if budget >= 14 {
                    let target = theme.clip(url, budget);
                    bar.place(
                        Line::from(vec![
                            Span::styled(target, dim),
                            Span::styled("  Click to copy", theme.body()),
                        ]),
                        None,
                        true,
                    );
                    return;
                }
            }
        }
        if !show_sidebar && self.jobs_running > 0 {
            let suffix = if self.jobs_running == 1 { "" } else { "s" };
            bar.place(
                Line::styled(format!("{} job{suffix}", self.jobs_running), dim),
                Some(Action::Command("jobs")),
                false,
            );
        }
        let connecting = self
            .mcp_status
            .values()
            .filter(|state| matches!(state, super::runtime::McpStatus::Connecting))
            .count();
        if connecting > 0 {
            bar.place(
                Line::styled(format!("Connecting to MCP ({connecting})"), dim),
                None,
                false,
            );
        }
        if self.reading.get().is_none()
            && !self.busy
            && self.feedback_text().is_none()
            && !self.save_failed
            && !typing
            && !self.transcript.is_empty()
        {
            bar.shortcut("Ctrl+K", "Commands", Action::ctrl('k'), false);
            bar.shortcut("Ctrl+F", "Find", Action::ctrl('f'), false);
            bar.shortcut("F1", "Shortcuts", Action::key(KeyCode::F(1)), true);
        }
    }

    fn activity_label(&self, width: usize) -> String {
        if self.cancelling {
            return format!("Cancelling{}", self.theme.glyphs.ellipsis);
        }
        if let Some(wait) = self.retry_wait.as_ref().and_then(|state| *state.borrow()) {
            let seconds = wait
                .until
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis()
                .div_ceil(1000);
            let reason = if wait.rate_limited {
                "Rate limited"
            } else {
                "Request failed"
            };
            let countdown = format!("Retry {}/{} in {seconds}s", wait.attempt, wait.limit);
            let full = format!("{reason}{}{countdown}", self.theme.separator());
            return if full.width() <= width {
                full
            } else {
                countdown
            };
        }
        let secs = self
            .activity_since
            .filter(|_| self.compaction.is_none())
            .or_else(|| self.started.get())
            .map_or(0, |started| started.elapsed().as_secs());
        let activity = if self.compaction.is_some() || self.auto_compacting {
            "Compacting"
        } else if self.active_tools.len() > 1 {
            return format!("{} tools pending", self.active_tools.len());
        } else if let Some(name) = self.active_tools.values().next() {
            match name.as_str() {
                "read_file" | "list_dir" => "Reading",
                "search_files" | "glob" => "Searching",
                "run_command" => return "Command queued".into(),
                "write_file" | "apply_patch" | "delete_file" | "move_file" => "Editing",
                "fetch_url" => "Fetching",
                "delegate" => "Delegating",
                _ => "Running tool",
            }
        } else if !self.transcript.streaming().is_empty() {
            "Writing a reply"
        } else {
            "Waiting for a reply"
        };
        if secs == 0 {
            return activity.into();
        }
        let full = format!("{activity} ({secs}s)");
        if full.width() > width {
            format!(
                "{} {secs}s",
                activity.split_whitespace().next().unwrap_or_default()
            )
        } else {
            full
        }
    }
}

pub(super) fn directory_label(path: &str, budget: usize, ascii: bool) -> String {
    if path.width() <= budget {
        return path.to_owned();
    }
    let prefix = if ascii { "..." } else { "…" };
    let mut tail_width = 0;
    let mut start = path.len();
    for (index, ch) in path.char_indices().rev() {
        tail_width += ch.width().unwrap_or(0);
        if prefix.width() + tail_width > budget {
            break;
        }
        start = index;
    }
    let tail = &path[start..];
    let tail = tail
        .find(std::path::is_separator)
        .map_or(tail, |index| &tail[index..]);
    format!("{prefix}{tail}")
}
