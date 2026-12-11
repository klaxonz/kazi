use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::render::short_model;
use super::theme::{Theme, ThemeName};
use super::Screen;
use crate::tools::PermissionMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComposerAction {
    Directory,
    Permission,
    Effort,
    Command(&'static str),
    Follow,
}

#[derive(Default)]
pub(super) struct ComposerHits(Vec<(Rect, ComposerAction)>);

impl ComposerHits {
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
        let border_color = if browse {
            theme.faint
        } else if self.input.text.is_empty() {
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
        let mode = Line::styled(self.mode.as_str(), Style::default().fg(mode_color));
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
        let cwd = self.display_cwd.as_deref().unwrap_or(&self.cwd);
        let directory_budget = usize::from(area.width / 3)
            .min(44)
            .min(usize::from(header.area.width).saturating_sub(mode.width() + context_width + 6));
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
        header.place(mode, Some(Action::Permission), false);

        if self.busy {
            let spinner = theme.spinner(self.spinner.get());
            let (label, color) = if self.cancelling {
                (format!("{spinner} Cancelling…"), theme.warn)
            } else {
                let secs = self
                    .started
                    .get()
                    .map_or(0, |started| started.elapsed().as_secs());
                let activity = if self.compaction.is_some() {
                    "Compacting"
                } else {
                    "Working"
                };
                (format!("{spinner} {activity} {secs}s"), theme.accent)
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
        if !self.queued.is_empty() {
            let count = self.queued.len();
            let (label, color, action) = if self.queue_paused {
                (
                    format!("Resume queue ({count})"),
                    theme.warn,
                    Some(Action::Command("queue resume")),
                )
            } else {
                (format!("{count} queued"), theme.dim, None)
            };
            header.status(
                Line::styled(label, Style::default().fg(color)),
                action,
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
            (!self.busy).then_some(Action::Effort),
            true,
        );
        if let Some(model) = model {
            header.place(
                model,
                (!self.busy).then_some(Action::Command("model")),
                true,
            );
        }

        if self.scroll.get() > 0 {
            header.place(
                Line::styled("Paused", Style::default().fg(theme.warn)),
                Some(Action::Follow),
                false,
            );
        }
        if self.jobs_running > 0 && !show_sidebar {
            let suffix = if self.jobs_running == 1 { "" } else { "s" };
            header.place(
                Line::styled(
                    format!("{} job{suffix}", self.jobs_running),
                    Style::default().fg(theme.dim),
                ),
                None,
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

fn directory_label(path: &str, budget: usize, ascii: bool) -> String {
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
    if theme.name == ThemeName::Mono {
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
        let divider = if *started { " · " } else { " " };
        let width = line.width();
        let occupied = width + divider.width();
        // The padding at the inner end gets overwritten by the next label.
        // Keep enough room for the inner padding of both groups.
        if occupied + 2 > usize::from(self.area.width) {
            return;
        }
        let occupied = occupied as u16;
        let divider_span = Span::styled(divider, Style::default().fg(self.theme.dim));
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
                .0
                .push((Rect::new(text_x, self.area.y, width as u16, 1), action));
        }
        *started = true;
        self.area.width -= occupied;
        if !right {
            self.area.x += occupied;
        }
    }
}
