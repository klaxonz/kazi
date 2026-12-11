use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::theme::{Theme, ThemeName};
use super::transcript::{self, clip_spans};
use super::{clip, InputHit, Screen};
use super::{markdown, overlay};
use crate::tools::PermissionMode;

impl Screen {
    fn input_rows(&self, width: u16, bordered: bool) -> u16 {
        // grow with the *wrapped* row count (a long single-line task wraps);
        // bordered cards spend 2 rows for top/bottom frames, hairline spends 1
        let prompt_w = UnicodeWidthStr::width(self.theme.glyphs.prompt) + 1;
        let pad = if bordered { 4usize } else { 0usize };
        let budget = (width as usize).saturating_sub(pad + prompt_w).max(4);
        let overhead = if bordered { 2u16 } else { 1u16 };
        (self.input.visual_rows(budget).0.len().clamp(1, 6) as u16) + overhead
    }

    /// The dim remainder of a unique slash command, drawn after the caret so
    /// the command is discoverable before `Tab` is pressed.
    pub(super) fn ghost_completion(&self) -> Option<String> {
        if self.busy
            || self.overlay.is_some()
            || self.has_approval()
            || self.input.cursor != self.input.chars_len()
        {
            return None;
        }
        let text = &self.input.text;
        crate::agent::console::pending_command(text)?;
        let done = crate::agent::console::command_completion(text)?;
        (done.len() > text.len()).then(|| done[text.len()..].to_string())
    }

    pub(super) fn draw(&self, f: &mut Frame) {
        let area = f.area();
        // A tiny terminal (resize in progress, split pane) cannot fit every
        // band: shrink the optional ones before asking ratatui for areas that
        // would fall outside the buffer.
        if area.width < 12 || area.height < 4 {
            return;
        }
        let approval = self.front_approval().map(|pending| overlay::ApprovalView {
            tool: &pending.ask.tool,
            summary: &pending.ask.summary,
            origin: pending.ask.origin.label(),
            task: pending.ask.task,
            queue: self.approvals.len(),
            reason_mode: pending.reason_mode,
            reason: &pending.reason,
            scroll: pending.scroll,
            draft: self
                .approval_draft_focus
                .then_some(self.input.text.as_str()),
        });
        let plan_rows = u16::from(!self.todos.is_empty());
        let mut pill_rows = u16::from(self.pill_visible() && area.width > 40);
        let mut status_rows = u16::from(approval.is_none());
        let files = if self.sidebar && area.width >= 116 && area.height >= 15 {
            self.transcript.touched_files()
        } else {
            Vec::new()
        };
        let bordered_input = area.height.saturating_sub(1) >= 8 && area.width >= 20;
        let min_input = if bordered_input { 3u16 } else { 2u16 };
        let mut input_rows = match &approval {
            Some(view) => overlay::approval_height(area, view),
            None => self.input_rows(area.width, bordered_input),
        };
        // Priority when the terminal is too short: drop the status line, then
        // the pill, before taking rows from the composer.
        while plan_rows + pill_rows + input_rows + status_rows + 1 > area.height {
            if status_rows > 0 {
                status_rows = 0;
            } else if pill_rows > 0 {
                pill_rows = 0;
            } else if input_rows > min_input {
                input_rows -= 1;
            } else {
                break;
            }
        }
        let [main_area, input, status] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(input_rows),
            Constraint::Length(status_rows),
        ])
        .areas(area);
        let show_sidebar = self.sidebar
            && area.width >= 116
            && main_area.height >= 10
            && (!files.is_empty() || self.jobs_running > 0);
        let (workspace, sidebar_area) = if show_sidebar {
            let sidebar_w = (area.width / 4).clamp(28, 36);
            let [ws, sb] = Layout::horizontal([Constraint::Min(76), Constraint::Length(sidebar_w)])
                .areas(main_area);
            (ws, Some(sb))
        } else {
            (main_area, None)
        };
        let [plan, body] =
            Layout::vertical([Constraint::Length(plan_rows), Constraint::Min(1)]).areas(workspace);

        self.draw_plan(f, plan);
        self.draw_body(f, body);
        if pill_rows > 0 {
            self.draw_new_pill(f, body);
        }
        if approval.is_none() && self.overlay.is_none() {
            self.draw_input(f, input, bordered_input);
        } else {
            self.input_hit.set(None);
        }
        if let Some(sb) = sidebar_area {
            self.draw_sidebar(f, sb, &files);
        }
        if status.height > 0 {
            self.draw_status(f, status, show_sidebar);
        }

        if let Some(approval) = approval {
            overlay::draw_approval(f, input, self.theme, approval);
            self.overlay_hit.set(None);
        } else if let Some(ov) = &self.overlay {
            // the modal's inner body is roughly the screen minus its chrome;
            // scroll handlers only need a bound, not an exact rect
            self.overlay_body.set(area.height.saturating_sub(6));
            let hit = overlay::draw(f, area, self, ov);
            self.overlay_hit.set(hit);
        } else {
            self.overlay_hit.set(None);
            self.draw_command_hints(f, input);
        }
    }

    /// The project directory and examples for a new conversation.
    fn draw_welcome(&self, f: &mut Frame, area: Rect) {
        if area.height < 3 || area.width < 24 {
            return;
        }
        let theme = self.theme;
        let lines = vec![
            Line::styled(
                concat!("kazi v", env!("CARGO_PKG_VERSION")),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Line::styled(self.cwd.as_str(), Style::default().fg(theme.dim)),
            Line::default(),
            Line::styled(
                "Try: explain the layout of this project",
                Style::default().fg(theme.text),
            ),
            Line::styled(
                "     find and fix the failing test",
                Style::default().fg(theme.text),
            ),
        ];
        f.render_widget(
            Paragraph::new(lines),
            Rect {
                x: area.x + 2,
                width: area.width - 2,
                ..area
            },
        );
    }

    /// File edits and active jobs on wide screens.
    fn draw_sidebar(&self, f: &mut Frame, area: Rect, files: &[transcript::TouchedFile]) {
        let theme = self.theme;
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(theme.border_set())
            .border_style(Style::default().fg(theme.border))
            .style(Style::default().bg(theme.panel_bg))
            .title(Span::styled(
                format!(" {} workspace ", theme.glyphs.diamond),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 12 || inner.height < 4 {
            return;
        }
        let w = inner.width.saturating_sub(2) as usize;
        let mut lines: Vec<Line<'static>> = Vec::new();

        if !files.is_empty() {
            lines.push(Line::from(clip_spans(
                vec![
                    Span::raw(" "),
                    Span::styled(
                        format!("{} ", theme.glyphs.diamond),
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!("Changes ({})", files.len()),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                ],
                inner.width as usize,
            )));
            for file in files.iter().take(8) {
                let badge_w = if file.state == transcript::ToolState::Error {
                    2
                } else {
                    let a = if file.added > 0 {
                        format!("+{}", file.added).len()
                    } else {
                        0
                    };
                    let d = if file.removed > 0 {
                        format!("−{}", file.removed).chars().count()
                    } else {
                        0
                    };
                    a + d + usize::from(a > 0 && d > 0)
                };
                let path_room = w.saturating_sub(badge_w + 1).max(6);
                let path_shown = clip(&file.path, path_room);
                let path_w = UnicodeWidthStr::width(path_shown.as_str());
                let gap = w.saturating_sub(path_w + badge_w).max(1);
                let mut row = vec![
                    Span::raw(" "),
                    Span::styled(path_shown, Style::default().fg(theme.text)),
                    Span::raw(" ".repeat(gap)),
                ];
                if file.state == transcript::ToolState::Error {
                    row.push(Span::styled(
                        theme.glyphs.err.to_string(),
                        Style::default().fg(theme.err),
                    ));
                } else {
                    if file.added > 0 {
                        row.push(Span::styled(
                            format!("+{}", file.added),
                            Style::default().fg(theme.add),
                        ));
                        if file.removed > 0 {
                            row.push(Span::raw(" "));
                        }
                    }
                    if file.removed > 0 {
                        row.push(Span::styled(
                            format!("−{}", file.removed),
                            Style::default().fg(theme.del),
                        ));
                    }
                }
                lines.push(Line::from(clip_spans(row, inner.width as usize)));
            }
            if files.len() > 8 {
                lines.push(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        format!("{} +{} more", theme.glyphs.ellipsis, files.len() - 8),
                        Style::default().fg(theme.faint),
                    ),
                ]));
            }
        }

        if self.jobs_running > 0 {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    format!("{} ", theme.glyphs.diamond),
                    Style::default().fg(theme.accent),
                ),
                Span::styled(
                    "Activity",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::from(Span::styled(
                format!(" {} running", self.jobs_running),
                Style::default().fg(theme.accent),
            )));
        }

        let reserve_hint = inner.height as usize > lines.len() + 1;
        let body_h = if reserve_hint {
            inner.height.saturating_sub(1)
        } else {
            inner.height
        };
        f.render_widget(
            Paragraph::new(lines.into_iter().take(body_h as usize).collect::<Vec<_>>()),
            Rect {
                height: body_h,
                ..inner
            },
        );
        if reserve_hint {
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw(" "),
                    Span::styled("Ctrl+B hide", Style::default().fg(theme.faint)),
                ])),
                Rect {
                    x: inner.x,
                    y: inner.bottom().saturating_sub(1),
                    width: inner.width,
                    height: 1,
                },
            );
        }
    }

    /// The one status line under the composer.
    ///
    /// Left: what kazi is doing (or may do). Middle: a hint, and only when
    /// there is a decision to make — keys you already know are not repeated
    /// here. Right: the facts worth a glance (model, background jobs, paused
    /// tail, context budget). Everything is all-or-nothing and the facts
    /// yield to the state, which is the thing the eye needs first.
    fn draw_status(&self, f: &mut Frame, area: Rect, show_sidebar: bool) {
        let theme = self.theme;
        let width = area.width as usize;
        let bar_bg = if theme.name == ThemeName::Mono {
            Style::default()
        } else {
            Style::default().bg(theme.panel_bg)
        };
        f.render_widget(Block::default().style(bar_bg), area);
        // Build the row in priority order: state, then the hint that answers
        // "what can I press now", then the facts. A narrow terminal keeps the
        // interrupt key and the budget percentage; the model is the first fact
        // to go, because `/status` can always name it in full.
        let mut spans = self.status_left();
        let mut used = spans_width(&spans);
        let context_reserve = if self.est_tokens > 0 { 10 } else { 0 };
        let hint_room = width.saturating_sub(used + 5 + context_reserve);
        if let Some(hint) = self.status_hint(hint_room) {
            spans.push(Span::styled(" · ", Style::default().fg(theme.border)));
            used += 3 + spans_width(&hint);
            spans.extend(hint);
        }
        let right_cap = width.saturating_sub(used + 2);
        let right = self.status_right(right_cap as u16, show_sidebar);
        let right_w = spans_width(&right) as u16;
        let left_room = width.saturating_sub(right_w as usize + 1);
        if !self.session_name.is_empty() && !is_auto_session_name(&self.session_name) {
            let name_width = UnicodeWidthStr::width(self.session_name.as_str());
            if used + 3 + name_width <= left_room {
                spans.push(Span::styled(
                    format!(" · {}", self.session_name),
                    Style::default().fg(theme.faint),
                ));
            }
        }
        let [l, r] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(right_w)]).areas(area);
        f.render_widget(
            Paragraph::new(Line::from(clip_spans(spans, l.width as usize))).style(bar_bg),
            l,
        );
        if right_w > 0 {
            f.render_widget(
                Paragraph::new(Line::from(right))
                    .style(bar_bg)
                    .alignment(Alignment::Right),
                r,
            );
        }
    }

    /// Permission and what the session is doing now.
    fn status_left(&self) -> Vec<Span<'static>> {
        let theme = self.theme;
        let mut spans = vec![Span::raw(" ")];
        let color = mode_color(theme, self.mode);
        let mut pill = if theme.name == ThemeName::Mono {
            Style::default()
        } else {
            Style::default().fg(color).bg(theme.surface(color, 18))
        };
        if self.mode == PermissionMode::Yolo {
            pill = pill.add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(
            format!(" {} {} ", theme.glyphs.dot, self.mode.as_str()),
            pill,
        ));
        if self.has_approval() {
            spans.push(Span::styled(
                " · awaiting approval",
                Style::default().fg(theme.warn),
            ));
        } else if self.busy {
            spans.push(Span::raw(" · "));
            if self.cancelling {
                spans.push(Span::styled(
                    format!("{} cancelling…", theme.spinner(self.spinner.get())),
                    Style::default().fg(theme.warn),
                ));
            } else {
                let secs = self
                    .started
                    .get()
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0);
                let action = if self.compaction.is_some() {
                    "compacting"
                } else {
                    "working"
                };
                spans.push(Span::styled(
                    format!("{} {action}", theme.spinner(self.spinner.get())),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!(" {secs}s"),
                    Style::default().fg(theme.faint),
                ));
            }
        }
        if !self.queued.is_empty() {
            let (label, color) = if self.queue_paused {
                ("paused in queue", theme.warn)
            } else {
                ("queued", theme.accent)
            };
            spans.push(Span::styled(
                format!(" · {} {label}", self.queued.len()),
                Style::default().fg(color),
            ));
        }
        let mcp_connecting = self
            .mcp_status
            .values()
            .filter(|status| matches!(status, super::runtime::McpStatus::Connecting))
            .count();
        if mcp_connecting > 0 {
            spans.push(Span::styled(
                format!(" · MCP connecting ({mcp_connecting})"),
                Style::default().fg(theme.dim),
            ));
        }
        // The viewport's own state belongs next to the mode, not among the
        // facts: "paused" is about the reader, not about the model.
        if self.scroll.get() > 0 {
            spans.push(Span::styled(" · paused", Style::default().fg(theme.warn)));
        }
        if self.transcript.details() {
            spans.push(Span::styled(" · details", Style::default().fg(theme.faint)));
        }
        spans
    }

    /// The hint slot. Empty most of the time: the composer's own affordances
    /// (a `/` dropdown, Tab completion, the approval modal's keys) teach at
    /// the point of use, and a permanent key strip is a wall nobody reads.
    /// Hints are added in priority order and the first one that does not fit
    /// ends the line — never a half-spelled key.
    fn status_hint(&self, room: usize) -> Option<Vec<Span<'static>>> {
        let theme = self.theme;
        let pairs: Vec<(&str, &str)> = if self.has_approval() || self.overlay.is_some() {
            Vec::new()
        } else if self.browse.get() {
            if let Some(index) = self.focus.get() {
                let action = if self.transcript.task_receipt_at(index).is_some() {
                    "task details"
                } else if self
                    .transcript
                    .tool_at(index)
                    .is_some_and(|card| card.diff.is_some())
                {
                    "view changes"
                } else {
                    "view output"
                };
                vec![("Enter", action), ("j/k", "move"), ("i", "type")]
            } else {
                vec![("j/k", "move"), ("i", "type")]
            }
        } else if self.busy {
            vec![("Esc", "interrupt")]
        } else if self.queue_paused {
            vec![("/queue resume", "send follow-ups")]
        } else if self.input.text.trim().is_empty() {
            vec![("/", "commands"), ("F2", "settings")]
        } else {
            Vec::new()
        };
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut used = 0usize;
        for (key, what) in pairs {
            let piece = UnicodeWidthStr::width(key) + 1 + UnicodeWidthStr::width(what);
            let sep = if spans.is_empty() { 0 } else { 3 };
            if used + sep + piece > room {
                break;
            }
            if sep > 0 {
                spans.push(Span::styled(" · ", Style::default().fg(theme.border)));
            }
            spans.push(Span::styled(key.to_string(), theme.key_style()));
            spans.push(Span::styled(
                format!(" {what}"),
                Style::default().fg(theme.dim),
            ));
            used += sep + piece;
        }
        (!spans.is_empty()).then_some(spans)
    }

    /// The right cluster: facts, in order of what a glance is worth. Groups
    /// are dropped from the front — never cut — until the row fits in `cap`.
    fn status_right(&self, cap: u16, show_sidebar: bool) -> Vec<Span<'static>> {
        let theme = self.theme;
        let mut groups: Vec<(bool, Vec<Span<'static>>)> = Vec::new();
        let model = short_model(&self.provider_model);
        if !model.is_empty() {
            groups.push((
                false,
                vec![Span::styled(model, Style::default().fg(theme.faint))],
            ));
        }
        if self.jobs_running > 0 && !show_sidebar {
            groups.push((
                false,
                vec![Span::styled(
                    format!(
                        "{} job{}",
                        self.jobs_running,
                        if self.jobs_running == 1 { "" } else { "s" }
                    ),
                    Style::default().fg(theme.accent),
                )],
            ));
        }
        if self.est_tokens > 0 {
            let pct = self
                .est_tokens
                .saturating_mul(100)
                .checked_div(self.max_context)
                .unwrap_or(0);
            let bar_color = theme.usage_color(self.est_tokens, self.max_context);
            let mut filled = ((pct as usize * 5) / 100).min(5);
            if filled == 0 {
                filled = 1;
            }
            groups.push((
                true,
                vec![
                    Span::styled(
                        theme.glyphs.meter_fill.repeat(filled),
                        Style::default().fg(bar_color),
                    ),
                    Span::styled(
                        theme.glyphs.meter_empty.repeat(5 - filled),
                        Style::default().fg(theme.faint),
                    ),
                ],
            ));
            groups.push((
                false,
                vec![
                    Span::styled("ctx ", Style::default().fg(theme.faint)),
                    Span::styled(format!("{pct}%"), Style::default().fg(bar_color)),
                ],
            ));
        }
        while !groups.is_empty() {
            let total = groups
                .iter()
                .map(|(_, group)| spans_width(group))
                .sum::<usize>()
                + (groups.len() - 1) * 3
                + 1;
            if total <= cap as usize {
                break;
            }
            if let Some(pos) = groups.iter().position(|(drop_first, _)| *drop_first) {
                groups.remove(pos);
            } else {
                groups.remove(0);
            }
        }
        if groups.is_empty() {
            return Vec::new();
        }
        let mut spans = Vec::new();
        for (i, (_, group)) in groups.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(" · ", Style::default().fg(theme.border)));
            }
            spans.extend(group);
        }
        spans.push(Span::raw(" "));
        spans
    }

    /// The plan as a compass, not a map: how far along, and the one step that
    /// is in flight (or next). A row per step turned a 20-row terminal into a
    /// checklist with no conversation left; the full list is `/plan`.
    fn draw_plan(&self, f: &mut Frame, area: Rect) {
        if area.height == 0 || self.todos.is_empty() {
            return;
        }
        let theme = self.theme;
        let bar_bg = if theme.name == ThemeName::Mono {
            Style::default()
        } else {
            Style::default().bg(theme.panel_bg)
        };
        f.render_widget(Block::default().style(bar_bg), area);
        let done = self.todos.iter().filter(|(_, s)| s == "completed").count();
        let total = self.todos.len();
        let width = area.width as usize;
        let meter_reserve = if width >= 56 { 8usize } else { 0usize };
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(
                format!("{} ", theme.glyphs.diamond),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                "plan",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {done}/{total}"), Style::default().fg(theme.faint)),
        ];
        let active = self
            .todos
            .iter()
            .find(|(_, s)| s == "in_progress")
            .or_else(|| self.todos.iter().find(|(_, s)| s != "completed"));
        let used = spans_width(&spans);
        if let Some((content, status)) = active {
            let (mark, color) = if status == "in_progress" {
                (theme.glyphs.play, theme.accent)
            } else {
                (theme.glyphs.open_circle, theme.faint)
            };
            // the count is fixed; the label gets what is left, and only if a
            // label still means something at that width
            let room = width.saturating_sub(used + 5 + meter_reserve);
            if room >= 10 {
                spans.push(Span::styled(
                    format!("  {mark} "),
                    Style::default().fg(color),
                ));
                let style = if status == "in_progress" {
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.dim)
                };
                spans.push(Span::styled(clip(content, room), style));
            }
        } else {
            spans.push(Span::styled(
                format!("  {} done", theme.glyphs.ok),
                Style::default().fg(theme.ok),
            ));
        }
        if meter_reserve > 0 {
            let filled = (done * 6 / total.max(1)).min(6);
            let left_w = spans_width(&spans);
            let gap = width.saturating_sub(left_w + 7).max(1);
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(
                theme.glyphs.meter_fill.repeat(filled),
                Style::default().fg(theme.ok),
            ));
            spans.push(Span::styled(
                theme.glyphs.meter_empty.repeat(6 - filled),
                Style::default().fg(theme.faint),
            ));
            spans.push(Span::raw(" "));
        }
        f.render_widget(
            Paragraph::new(Line::from(clip_spans(spans, width))).style(bar_bg),
            area,
        );
    }

    fn draw_body(&self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let [main, bar] =
            Layout::horizontal([Constraint::Min(10), Constraint::Length(1)]).areas(area);
        let width = main.width.max(10);
        self.body_width.set(width);
        let stream = self.transcript.streaming();
        let mut stream_rows = if stream.trim().is_empty() {
            Vec::new()
        } else {
            markdown::render(stream, theme, width as usize)
        };
        if !stream_rows.is_empty() && self.transcript.ends_with_tool() {
            stream_rows.insert(0, Line::default());
        }
        let cache = self.transcript.rendered(theme, width);
        let static_len = cache.lines.len();
        // A fresh session has no conversation to show, so the band holds the
        // welcome instead. A plan rail alone is not a conversation either —
        // a task that has not spoken yet still gets the welcome.
        if self.transcript.is_empty() && !self.busy {
            drop(cache);
            self.body_area.set(main);
            self.hit_owner.borrow_mut().clear();
            self.last_total.set(0);
            self.draw_welcome(f, main);
            return;
        }
        let total = static_len + stream_rows.len();
        // a scrolled reader keeps their place as new output arrives
        let grew = total.saturating_sub(self.last_total.replace(total));
        if grew > 0 && self.scroll.get() > 0 {
            self.scroll.set(self.scroll.get() + grew);
            self.new_lines
                .set(self.new_lines.get().saturating_add(grew));
        }
        let height = main.height as usize;
        let (start, end, off) = scroll_range(total, height, self.scroll.get());
        self.scroll.set(off);

        let mut visible: Vec<Line<'static>> = Vec::with_capacity(end.saturating_sub(start));
        let mut owners: Vec<usize> = Vec::with_capacity(end.saturating_sub(start));
        let highlight = self.highlight.get();
        let focus = if self.browse.get() {
            self.focus.get()
        } else {
            None
        };
        for i in start..end {
            if i < static_len {
                let owner = cache.owner.get(i).copied().unwrap_or(usize::MAX);
                let mut line = cache.lines[i].clone();
                if highlight.is_some() && highlight == Some(owner) {
                    line = line.patch_style(theme.selection());
                }
                if focus.is_some() && focus == Some(owner) {
                    line = line.patch_style(focus_style(theme));
                }
                visible.push(line);
                owners.push(owner);
            } else if let Some(row) = stream_rows.get(i - static_len) {
                visible.push(row.clone());
                owners.push(usize::MAX);
            }
        }
        drop(cache);
        *self.hit_owner.borrow_mut() = owners;
        self.body_area.set(main);
        f.render_widget(Paragraph::new(visible), main);

        if total > height && height > 0 && bar.width > 0 {
            let mut state = ScrollbarState::new(total.saturating_sub(height)).position(start);
            let thumb = if theme.name == ThemeName::Mono {
                "#"
            } else {
                "▐"
            };
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None)
                    .track_symbol(Some(theme.glyphs.vbar))
                    .thumb_symbol(thumb)
                    .style(Style::default().fg(theme.border)),
                bar,
                &mut state,
            );
        }
    }

    /// True while a follow-the-tail pill is worth drawing: the reader is
    /// scrolled up and rows have arrived since. The events loop also uses
    /// this to decide whether a click could hit the pill.
    pub(super) fn pill_visible(&self) -> bool {
        self.scroll.get() > 0 && self.new_lines.get() > 0 && !self.has_approval()
    }

    /// A floating "↓ N new" pill on the transcript's last row: the reader can
    /// stay where they are and still know output is arriving behind them.
    fn draw_new_pill(&self, f: &mut Frame, body: Rect) {
        let new = self.new_lines.get();
        if !self.pill_visible() || body.height < 3 || body.width < 32 {
            self.pill_rect.set(None);
            return;
        }
        let theme = self.theme;
        let label = format!(" ↓ {new} new · Ctrl+End ");
        let w = (UnicodeWidthStr::width(label.as_str()) as u16).min(body.width);
        let band = body;
        let x = band.x + band.width.saturating_sub(w + 2).max(1);
        let rect = Rect {
            x,
            y: body.bottom().saturating_sub(1),
            width: w,
            height: 1,
        };
        self.pill_rect.set(Some(rect));
        let style = if theme.name == ThemeName::Mono {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
                .fg(Color::Black)
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD)
        };
        f.render_widget(Paragraph::new(Line::from(Span::styled(label, style))), rect);
    }

    /// The composer: a rounded elevated card (falling back to a hairline on
    /// ultra-short terminals) with focus-state border colour and cursor hit-map.
    fn draw_input(&self, f: &mut Frame, area: Rect, bordered: bool) {
        let theme = self.theme;
        let band = area;
        if area.height == 0 || band.width < 8 {
            self.input_hit.set(None);
            return;
        }
        let blocked = self.has_approval() || self.overlay.is_some() || self.browse.get();
        let border_color = if blocked {
            theme.faint
        } else if !self.input.text.is_empty() {
            theme.accent
        } else {
            theme.border_active
        };
        let panel_bg = if theme.name == ThemeName::Mono {
            Style::default()
        } else {
            Style::default().bg(theme.panel_bg)
        };
        let inner = if bordered {
            let mut block = Block::default()
                .borders(Borders::ALL)
                .border_set(theme.border_set())
                .border_style(Style::default().fg(border_color))
                .style(panel_bg);
            let title = if self.browse.get() {
                Some(" browse · i to type ")
            } else if self.busy && !blocked {
                Some(" queue follow-up ")
            } else {
                None
            };
            if let Some(title) = title {
                block = block.title(Span::styled(title, Style::default().fg(border_color)));
            }
            f.render_widget(block, band);
            Rect {
                x: band.x + 2,
                y: band.y + 1,
                width: band.width.saturating_sub(4),
                height: band.height.saturating_sub(2),
            }
        } else {
            let rule_w = band.width as usize;
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    theme.glyphs.hbar.repeat(rule_w),
                    Style::default().fg(border_color),
                ))),
                Rect { height: 1, ..band },
            );
            Rect {
                y: band.y + 1,
                height: band.height.saturating_sub(1),
                ..band
            }
        };
        if inner.height == 0 || inner.width < 4 {
            self.input_hit.set(None);
            return;
        }
        let prompt = format!("{} ", theme.glyphs.prompt);
        let prompt_w = UnicodeWidthStr::width(prompt.as_str());
        let budget = (inner.width as usize).saturating_sub(prompt_w).max(1);
        let (rows, caret_row, caret_col) = self.input.visual_rows(budget);
        let visible_rows = inner.height as usize;
        let first = caret_row.saturating_sub(visible_rows.saturating_sub(1));
        self.input_hit.set(Some(InputHit {
            area: Rect {
                height: visible_rows as u16,
                ..inner
            },
            budget,
            first,
            prompt: prompt_w,
        }));

        let text_area = Rect {
            height: visible_rows as u16,
            ..inner
        };
        let text_style = if theme.name == ThemeName::Mono {
            Style::default().fg(theme.text)
        } else {
            Style::default().fg(theme.text).bg(theme.panel_bg)
        };
        if blocked && self.input.text.trim().is_empty() {
            self.input_hit.set(None);
            return;
        }
        if self.input.text.trim().is_empty() {
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        prompt,
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        clip(
                            if self.busy {
                                "Queue a follow-up…"
                            } else {
                                "Ask kazi…"
                            },
                            (inner.width as usize).saturating_sub(prompt_w),
                        ),
                        Style::default().fg(theme.faint),
                    ),
                ]))
                .style(panel_bg),
                text_area,
            );
            if !self.has_approval() && self.overlay.is_none() && !self.browse.get() {
                f.set_cursor_position(ratatui::layout::Position {
                    x: inner.x + prompt_w as u16,
                    y: inner.y,
                });
            }
        } else {
            let mut lines: Vec<Line> = Vec::new();
            for (i, text) in rows.iter().enumerate().skip(first).take(visible_rows) {
                let lead = if i == first {
                    Span::styled(
                        prompt.clone(),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::raw(" ".repeat(prompt_w))
                };
                lines.push(Line::from(vec![lead, Span::raw(text.clone())]));
            }
            if let Some(ghost) = self.ghost_completion() {
                if caret_row >= first && caret_row < first.saturating_add(visible_rows) {
                    if let Some(line) = lines.get_mut(caret_row - first) {
                        let used: usize = line
                            .spans
                            .iter()
                            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
                            .sum();
                        if used + UnicodeWidthStr::width(ghost.as_str()) <= inner.width as usize {
                            line.spans
                                .push(Span::styled(ghost, Style::default().fg(theme.faint)));
                        }
                    }
                }
            }
            f.render_widget(Paragraph::new(lines).style(text_style), text_area);
            if !self.has_approval() && self.overlay.is_none() && !self.browse.get() {
                let x = (inner.x as usize + prompt_w + caret_col) as u16;
                let y = inner.y + (caret_row - first) as u16;
                f.set_cursor_position(ratatui::layout::Position {
                    x: x.min(inner.right().saturating_sub(1)),
                    y: y.min(inner.bottom().saturating_sub(1)),
                });
            }
        }
    }

    fn draw_command_hints(&self, f: &mut Frame, input: Rect) {
        let hints = self.command_hints();
        if hints.is_empty() {
            return;
        }
        let band = input;
        // The dropdown hangs directly above the composer in the same column.
        let top = 1u16.min(input.y);
        let avail = input.y.saturating_sub(top) as usize;
        if avail == 0 {
            return;
        }
        let theme = self.theme;
        let framed = avail >= 4 && band.width >= 24;
        let cap = if framed {
            avail.saturating_sub(2).min(10)
        } else {
            avail.min(10)
        };
        let shown = hints.len().min(cap);
        if shown == 0 {
            return;
        }
        let height = shown as u16 + if framed { 2 } else { 0 };
        let area = Rect {
            x: band.x,
            y: input.y - height,
            width: band.width,
            height,
        };
        let list_area = if framed {
            Rect {
                x: area.x + 1,
                y: area.y + 1,
                width: area.width.saturating_sub(2),
                height: area.height.saturating_sub(2),
            }
        } else {
            area
        };
        let sel = self.cmd_sel.get().min(hints.len().saturating_sub(1));
        let first = if hints.len() > shown {
            sel.saturating_sub(shown - 1).min(hints.len() - shown)
        } else {
            0
        };
        let window = &hints[first..first + shown];
        let cmd_w = window
            .iter()
            .map(|(c, _)| UnicodeWidthStr::width(c.as_str()))
            .max()
            .unwrap_or(8);
        let lead_w = 3 + cmd_w + 1;
        let help_w = (list_area.width as usize).saturating_sub(lead_w).max(8);

        let mut lines: Vec<Line> = Vec::with_capacity(shown);
        for (offset, (cmd, help)) in window.iter().enumerate() {
            let i = first + offset;
            let selected = i == sel;
            let mut spans = vec![
                Span::styled(
                    format!(" {} ", if selected { theme.glyphs.prompt } else { " " }),
                    if selected {
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.dim)
                    },
                ),
                Span::styled(
                    {
                        let w = UnicodeWidthStr::width(cmd.as_str());
                        format!("{cmd}{} ", " ".repeat(cmd_w.saturating_sub(w)))
                    },
                    if selected {
                        Style::default().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.key)
                    },
                ),
                Span::styled(
                    clip(help, help_w),
                    if selected {
                        Style::default()
                    } else {
                        Style::default().fg(theme.dim)
                    },
                ),
            ];
            let used = spans_width(&spans);
            if used < list_area.width as usize {
                spans.push(Span::raw(" ".repeat(list_area.width as usize - used)));
            }
            let line = Line::from(spans);
            lines.push(if selected {
                line.style(theme.selection())
            } else {
                line
            });
        }
        let bg = if theme.name == ThemeName::Mono {
            Style::default()
        } else {
            Style::default().bg(theme.header_bg)
        };
        f.render_widget(Clear, area);
        if framed {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_set(theme.border_set())
                .border_style(Style::default().fg(theme.border_active))
                .style(bg)
                .title(Span::styled(
                    format!(" {} commands ", theme.glyphs.diamond),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ))
                .title(
                    Line::from(Span::styled(
                        format!(" {shown}/{} ", hints.len()),
                        Style::default().fg(theme.dim),
                    ))
                    .alignment(Alignment::Right),
                );
            f.render_widget(block, area);
        } else {
            f.render_widget(Block::default().style(bg), area);
        }
        f.render_widget(Paragraph::new(lines).style(bg), list_area);
    }
}

fn mode_color(theme: Theme, mode: PermissionMode) -> Color {
    match mode {
        PermissionMode::ReadOnly => theme.warn,
        PermissionMode::Review => theme.accent,
        PermissionMode::Plan => theme.accent_alt,
        PermissionMode::Edit => theme.text,
        PermissionMode::Yolo => theme.err,
    }
}

/// Browse mode's focus marker. A whole-row reverse video would fight the
/// turn tints and the diff colours, so focus is a left bar: every row of the
/// focused entry gets its first two columns swapped, which reads as a cursor
/// gutter without hiding any foreground colour.
fn focus_style(theme: Theme) -> Style {
    if theme.name == ThemeName::Mono {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().bg(theme.surface(theme.accent, 30))
    }
}

fn scroll_range(total: usize, height: usize, off: usize) -> (usize, usize, usize) {
    let off = off.min(total.saturating_sub(height));
    let end = total.saturating_sub(off);
    let start = end.saturating_sub(height);
    (start, end, off)
}

fn spans_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

/// The model as a human says it: the last path segment of a `provider/model`
/// string, because `clinepass/cline-pass/deepseek-v4.1-flash` is three names
/// for one thing and the status line is not a config dump. A last segment too
/// short to identify anything (`v1`) keeps its parent.
pub(super) fn short_model(model: &str) -> String {
    let parts: Vec<&str> = model.split('/').filter(|p| !p.is_empty()).collect();
    match parts.len() {
        0 => model.to_string(),
        1 => parts[0].to_string(),
        n if parts[n - 1].len() >= 6 => parts[n - 1].to_string(),
        n => format!("{}/{}", parts[n - 2], parts[n - 1]),
    }
}

/// `chat-<hex>` is the autosave default (see `session::default_name`), not a name
/// a human chose: showing it in the status line spends thirteen columns saying
/// nothing. A named session (`/rename`, `/new topic`, `--resume`) still shows.
fn is_auto_session_name(name: &str) -> bool {
    name.strip_prefix("chat-")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_hexdigit()))
}
