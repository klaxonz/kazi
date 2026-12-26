use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::render::short_model;
use super::theme::Theme;
use super::Screen;
use crate::tools::PermissionMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComposerAction {
    Directory,
    Command(&'static str),
    Follow,
    Starter(&'static str),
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

#[derive(Default)]
pub(super) struct ComposerHits(Vec<(Rect, ComposerAction)>);

impl ComposerHits {
    pub(super) fn add(&mut self, area: Rect, action: ComposerAction) {
        self.0.push((area, action));
    }

    pub(super) fn at(&self, position: Position) -> Option<ComposerAction> {
        self.0
            .iter()
            .find_map(|(rect, action)| rect.contains(position).then_some(*action))
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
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
    bordered: bool,
}

impl Draft {
    pub(super) fn height(&self) -> u16 {
        self.rows.len().min(6) as u16 + 1 + u16::from(self.bordered)
    }
}

impl Screen {
    pub(super) fn draft(&self, width: u16, bordered: bool) -> Draft {
        let padding = if bordered { 4 } else { 0 };
        let budget = usize::from(width) - padding - 1 - self.theme.glyphs.prompt.width();
        let (rows, caret_row, caret_col) = self.input.visual_rows(budget);
        Draft {
            rows,
            caret_row,
            caret_col,
            budget,
            bordered,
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

    pub(super) fn draw_input(&self, f: &mut Frame, area: Rect, draft: Draft, show_sidebar: bool) {
        let theme = self.theme;
        let bg = panel_style(theme);
        let browse = self.browse.get();
        let border_color = if browse || self.overlay.is_some() {
            theme.border
        } else if self.input.text.is_empty() && self.busy {
            theme.border_active
        } else {
            theme.accent
        };
        let border = Style::default().fg(border_color);
        let (body, inset) = if draft.bordered {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_set(theme.border_set())
                .border_style(border)
                .style(bg);
            f.render_widget(block, area);
            (
                Rect::new(area.x, area.y + 1, area.width, area.height - 2),
                2,
            )
        } else {
            f.render_widget(Block::default().style(bg), area);
            f.render_widget(
                Paragraph::new(Line::styled(
                    theme.glyphs.hbar.repeat(usize::from(area.width)),
                    border,
                )),
                Rect { height: 1, ..area },
            );
            (
                Rect::new(area.x, area.y + 1, area.width, area.height - 1),
                0,
            )
        };
        self.draw_header(f, Rect { height: 1, ..area }, show_sidebar);
        if draft.bordered {
            self.draw_hints(f, Rect::new(area.x, area.bottom() - 1, area.width, 1));
        }
        let prompt = theme.glyphs.prompt;
        let text_offset = usize::from(inset) + 1 + prompt.width();
        let first = draft.caret_row.saturating_sub(usize::from(body.height - 1));
        self.input_hit.set(Some(InputHit {
            area: body,
            budget: draft.budget,
            first,
            text_offset,
        }));
        let prompt_color = if browse { theme.dim } else { theme.accent };
        let prompt_style = Style::default()
            .fg(prompt_color)
            .add_modifier(Modifier::BOLD);
        let mut lines = Vec::with_capacity(usize::from(body.height));
        let mut ghost = self.ghost_completion();
        if self.input.text.is_empty() && !browse {
            let hints = if self.busy {
                [" Queue a follow-up", " Add a follow-up"]
            } else if self.transcript.is_empty() {
                [
                    " Ask about this project or describe a task",
                    " Describe a task",
                ]
            } else {
                [" Ask a follow-up", " Ask"]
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
                    line.spans
                        .push(Span::styled(ghost, Style::default().fg(theme.faint)));
                }
            }
            lines.push(line);
        }
        f.render_widget(
            Paragraph::new(lines).style(Style::default().fg(theme.text)),
            Rect::new(body.x + inset, body.y, body.width - 2 * inset, body.height),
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

    fn draw_hints(&self, frame: &mut Frame, area: Rect) {
        use ComposerAction as Action;

        let mut hits = self.composer_hits.borrow_mut();
        let mut footer = Header {
            frame,
            area: area.inner(Margin::new(2, 0)),
            theme: self.theme,
            hits: &mut hits,
            left_started: false,
            right_started: false,
        };
        let key = |code| Action::key(KeyCode::Char(code));
        let enter = Action::key(KeyCode::Enter);
        let tab = Action::key(KeyCode::Tab);
        if self.browse.get() {
            footer.shortcut("i", "edit", key('i'), false);
        } else if self.busy && !self.cancelling {
            footer.shortcut("Esc", "stop", Action::key(KeyCode::Esc), false);
        }
        if self.reading.get().is_some() {
            let new = self.new_lines.get();
            let label = if new == 0 {
                "Ctrl+End latest".to_owned()
            } else if self.theme.glyphs.prompt == ">" {
                format!("v {new} new | Ctrl+End")
            } else {
                format!("↓ {new} new · Ctrl+End")
            };
            let style = if new == 0 {
                self.theme.key_style()
            } else {
                self.theme.selection().add_modifier(Modifier::BOLD)
            };
            footer.place(Line::styled(label, style), Some(Action::Follow), true);
        }
        if self.save_failed {
            footer.place(
                Line::styled("Unsaved · /save", Style::default().fg(self.theme.warn)),
                Some(Action::Command("save")),
                true,
            );
        } else if let Some(text) = self.feedback_text() {
            let available = usize::from(footer.area.width.saturating_sub(5));
            if available >= 6 {
                footer.place(
                    Line::styled(super::clip(text, available), self.theme.key_style()),
                    None,
                    true,
                );
            }
        }
        if self.browse.get() {
            if let Some(index) = self.focus.get() {
                let preview = self
                    .transcript
                    .tool_at(index)
                    .is_some_and(|card| card.diff.is_none());
                let label = if matches!(
                    self.transcript.tool_view(index),
                    super::transcript::ToolView::GroupHead { folded: true }
                ) {
                    "expand"
                } else if preview {
                    "preview"
                } else {
                    "open"
                };
                footer.shortcut("Enter", label, enter, false);
                if preview {
                    footer.shortcut("e", "full", key('e'), true);
                }
                if footer.area.width >= 20 {
                    footer.shortcut("k", "prev", key('k'), false);
                    footer.shortcut("j", "next", key('j'), false);
                }
                footer.shortcut("y", "copy", key('y'), true);
            } else {
                footer.shortcut("PgUp", "scroll", Action::key(KeyCode::PageUp), false);
            }
            return;
        }
        if self.selected_suggestion().is_some() {
            footer.shortcut("Enter", "fill", enter, false);
            let action = if self.command_hints().len() > 1 && self.ghost_completion().is_none() {
                "next"
            } else {
                "complete"
            };
            footer.shortcut("Tab", action, tab, false);
        } else if self.blocked_command().is_some() {
            footer.place(
                Line::styled("Available when idle", Style::default().fg(self.theme.warn)),
                None,
                false,
            );
        } else if self.input.text.trim_start().starts_with('/') {
            footer.shortcut("Enter", "run", enter, false);
            footer.shortcut("Tab", "complete", tab, false);
        } else if self.input.text.is_empty() {
            if !self.busy {
                footer.shortcut("/", "commands", key('/'), false);
                footer.shortcut("@", "file", key('@'), false);
            }
        } else {
            footer.shortcut(
                "Enter",
                if self.busy { "queue" } else { "send" },
                enter,
                false,
            );
            footer.shortcut("Ctrl+J", "newline", Action::ctrl('j'), false);
            if self.input.text[..self.input.byte_of(self.input.cursor)]
                .split_whitespace()
                .next_back()
                .is_some_and(|token| token.starts_with('@'))
            {
                footer.shortcut("Tab", "path", tab, true);
            }
        }
        if self.input.text.is_empty() && !self.transcript.is_empty() {
            if !self.busy && self.reading.get().is_none() {
                footer.shortcut("F1", "help", Action::key(KeyCode::F(1)), true);
            }
            if self.transcript.last_tool().is_some() {
                footer.shortcut("Ctrl+E", "result", Action::ctrl('e'), true);
            }
        } else if (!self.busy && self.input.text.is_empty())
            || self.input.text.trim_start().starts_with('/')
        {
            footer.shortcut("Ctrl+K", "palette", Action::ctrl('k'), true);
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
            let full = format!("{reason} · {countdown}");
            return if full.width() <= width {
                full
            } else {
                countdown
            };
        }
        let secs = self
            .started
            .get()
            .map_or(0, |started| started.elapsed().as_secs());
        let activity = if self.compaction.is_some() || self.auto_compacting {
            "Compacting"
        } else if self.active_tools.len() > 1 {
            return format!("{} tools running {secs}s", self.active_tools.len());
        } else if let Some(name) = self.active_tools.values().next() {
            match name.as_str() {
                "read_file" | "list_dir" => "Reading",
                "search_files" | "glob" => "Searching",
                "run_command" => "Running command",
                "write_file" | "apply_patch" | "delete_file" | "move_file" => "Editing",
                "fetch_url" => "Fetching",
                "delegate" => "Delegating",
                _ => "Running tool",
            }
        } else if !self.transcript.streaming().is_empty() {
            "Generating"
        } else {
            "Waiting for reply"
        };
        let full = format!("{activity} {secs}s");
        if full.width() > width {
            format!(
                "{} {secs}s",
                activity.split_whitespace().next().unwrap_or_default()
            )
        } else {
            full
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect, show_sidebar: bool) {
        use ComposerAction as Action;

        let theme = self.theme;
        let mut hits = self.composer_hits.borrow_mut();
        let mut header = Header {
            frame: f,
            area: area.inner(Margin::new(2, 0)),
            theme,
            hits: &mut hits,
            left_started: false,
            right_started: false,
        };
        let mode_color = match self.mode {
            PermissionMode::ReadOnly => theme.warn,
            PermissionMode::Review => theme.accent,
            PermissionMode::Plan => theme.accent_alt,
            PermissionMode::Edit => theme.text,
            PermissionMode::Yolo => theme.err,
        };
        let mode = Line::styled(
            self.mode.as_str(),
            Style::default().fg(mode_color).add_modifier(Modifier::BOLD),
        );
        let context = (self.max_context > 0).then(|| {
            let tenths = self.est_tokens.saturating_mul(1000) / self.max_context;
            let (whole, decimal) = (tenths / 10, tenths % 10);
            let percent = if decimal == 0 {
                format!("{whole}%")
            } else {
                format!("{whole}.{decimal}%")
            };
            let color = theme.usage_color(self.est_tokens, self.max_context);
            Line::styled(
                percent,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )
        });
        let context_width = context.as_ref().map_or(0, |line| line.width() + 1);
        // Keep a paused queue actionable at the input, even on short terminals.
        let needs_count =
            self.queue_paused || header.frame.area().height < super::render::QUEUE_DOCK_MIN_HEIGHT;
        let queue = (!show_sidebar && needs_count && !self.queued.is_empty()).then(|| {
            let count = self.queued.len();
            if self.queue_paused {
                Line::styled(format!("{count} paused"), Style::default().fg(theme.warn))
            } else {
                Line::styled(format!("{count} queued"), Style::default().fg(theme.dim))
            }
        });
        let queue_width = queue.as_ref().map_or(0, |line| line.width() + 3);
        let cwd = self.display_cwd.as_deref().unwrap_or(&self.cwd);
        let directory_budget =
            usize::from(area.width / 3)
                .min(44)
                .min(usize::from(header.area.width).saturating_sub(
                    mode.width()
                        + context_width
                        + queue_width
                        + 6
                        + if self.busy && queue.is_some() { 24 } else { 0 },
                ));
        if !cwd.is_empty() && directory_budget >= 4 {
            header.place(
                Line::styled(
                    directory_label(cwd, directory_budget, theme.glyphs.prompt == ">"),
                    Style::default().fg(theme.text),
                ),
                Some(Action::Directory),
                false,
            );
        }
        header.place(mode, Some(Action::Command("permission")), false);

        if let Some(line) = queue {
            header.status(line, Some(Action::Command("queue")), context_width);
        }
        if self.busy {
            let spinner = theme.spinner(self.spinner.get());
            let available = usize::from(header.area.width).saturating_sub(context_width + 7);
            let label = format!("{spinner} {}", self.activity_label(available));
            let color = if self.cancelling
                || self
                    .retry_wait
                    .as_ref()
                    .is_some_and(|state| state.borrow().is_some())
            {
                theme.warn
            } else {
                theme.accent
            };
            header.status(
                Line::styled(label, Style::default().fg(color)),
                None,
                context_width,
            );
        } else if self.browse.get() {
            header.status(
                Line::styled("Browse", Style::default().fg(theme.dim)),
                None,
                context_width,
            );
        }
        let effort = self.reasoning_effort.as_deref().unwrap_or(&self.preset);
        let model = (!self.provider_model.is_empty()).then(|| {
            let mut line = Line::default();
            if let Some(provider) = &self.model_provider {
                line.spans.push(Span::styled(
                    format!("{provider}/"),
                    Style::default().fg(theme.dim),
                ));
            }
            line.spans.push(Span::styled(
                short_model(&self.provider_model),
                Style::default().fg(theme.text),
            ));
            line
        });
        if let Some(mut context) = context {
            let counts = format!(
                "  {} / {}",
                compact_tokens(self.est_tokens),
                compact_tokens(self.max_context)
            );
            let identity_width =
                effort.width() + 3 + model.as_ref().map_or(0, |line| line.width() + 3);
            if context_width + counts.width() + identity_width + 2 <= usize::from(header.area.width)
            {
                context
                    .spans
                    .push(Span::styled(counts, Style::default().fg(theme.dim)));
            }
            header.place(context, Some(Action::Command("context")), true);
        }
        header.place(
            Line::styled(effort, Style::default().fg(theme.text)),
            (!self.busy).then_some(Action::Command("effort")),
            true,
        );
        self.model_visible.set(false);
        if let Some(model) = model {
            let before = header.area.width;
            header.place(
                model,
                (!self.busy).then_some(Action::Command("model")),
                true,
            );
            self.model_visible.set(header.area.width < before);
        }

        if self.jobs_running > 0 && !show_sidebar {
            let suffix = if self.jobs_running == 1 { "" } else { "s" };
            header.place(
                Line::styled(
                    format!("{} job{suffix}", self.jobs_running),
                    Style::default().fg(theme.dim),
                ),
                Some(Action::Command("jobs")),
                false,
            );
        }
        let connecting = self
            .mcp_status
            .values()
            .filter(|status| matches!(status, super::runtime::McpStatus::Connecting))
            .count();
        if connecting > 0 {
            header.place(
                Line::styled(
                    format!("MCP connecting ({connecting})"),
                    Style::default().fg(theme.dim),
                ),
                None,
                false,
            );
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

fn compact_tokens(tokens: u64) -> String {
    let (unit, suffix) = if tokens >= 1_000_000 {
        (1_000_000, "M")
    } else if tokens >= 1_000 {
        (1_000, "k")
    } else {
        return tokens.to_string();
    };
    let whole = tokens / unit;
    let decimal = tokens % unit / (unit / 10);
    if decimal == 0 {
        format!("{whole}{suffix}")
    } else {
        format!("{whole}.{decimal}{suffix}")
    }
}

fn panel_style(theme: Theme) -> Style {
    if theme.canvas() == Color::Reset {
        Style::default()
    } else {
        Style::default().bg(theme.panel_bg)
    }
}

struct Header<'a, 'b> {
    frame: &'a mut Frame<'b>,
    area: Rect,
    theme: Theme,
    hits: &'a mut ComposerHits,
    left_started: bool,
    right_started: bool,
}

impl Header<'_, '_> {
    fn shortcut(
        &mut self,
        key: &'static str,
        label: &'static str,
        action: ComposerAction,
        right: bool,
    ) {
        self.place(
            Line::from(vec![
                Span::styled(key, self.theme.key_style().add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {label}"), Style::default().fg(self.theme.dim)),
            ]),
            Some(action),
            right,
        );
    }

    fn status(&mut self, line: Line<'_>, action: Option<ComposerAction>, reserved: usize) {
        if line.width() + reserved + 5 <= usize::from(self.area.width) {
            self.place(line, action, false);
        }
    }

    fn place(&mut self, mut line: Line<'_>, action: Option<ComposerAction>, right: bool) {
        let started = if right {
            &mut self.right_started
        } else {
            &mut self.left_started
        };
        let divider = match (*started, self.theme.glyphs.prompt == ">") {
            (false, _) => " ",
            (true, true) => " | ",
            (true, false) => " · ",
        };
        let width = line.width();
        let occupied = width + divider.width();
        // The padding at the inner end gets overwritten by the next label.
        // Keep enough room for the inner padding of both groups.
        if occupied + 2 > usize::from(self.area.width) {
            return;
        }
        let occupied = occupied as u16;
        let divider_span = Span::styled(divider, Style::default().fg(self.theme.border));
        let (x, text_x) = if right {
            line.spans.insert(0, Span::raw(" "));
            line.spans.push(divider_span);
            let x = self.area.right() - occupied - 1;
            (x, x + 1)
        } else {
            line.spans.insert(0, divider_span);
            line.spans.push(Span::raw(" "));
            (self.area.x, self.area.x + divider.width() as u16)
        };
        self.frame.render_widget(
            Paragraph::new(line).style(panel_style(self.theme)),
            Rect::new(x, self.area.y, occupied + 1, 1),
        );
        if let Some(action) = action {
            self.hits
                .add(Rect::new(text_x, self.area.y, width as u16, 1), action);
        }
        *started = true;
        self.area.width -= occupied;
        if !right {
            self.area.x += occupied;
        }
    }
}
