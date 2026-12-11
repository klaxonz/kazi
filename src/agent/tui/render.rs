use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::theme::{Theme, ThemeName};
use super::transcript::{self, clip_spans};
use super::{clip, CommandHit, Screen};
use super::{markdown, overlay};

impl Screen {
    /// The dim remainder of a unique slash command, drawn after the caret so
    /// the command is discoverable before `Tab` is pressed.
    pub(super) fn ghost_completion(&self) -> Option<String> {
        if self.busy || self.browse.get() || self.input.cursor != self.input.chars_len() {
            return None;
        }
        let text = &self.input.text;
        crate::agent::console::pending_command(text)?;
        let done = crate::agent::console::command_completion(text)?;
        (done.len() > text.len()).then(|| done[text.len()..].to_string())
    }

    pub(super) fn draw(&self, f: &mut Frame) {
        let area = f.area();
        self.input_hit.set(None);
        self.command_hit.set(None);
        self.pill_rect.set(None);
        self.composer_hits.borrow_mut().clear();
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
        let files = if self.sidebar && area.width >= 116 && area.height >= 15 {
            self.transcript.touched_files()
        } else {
            Vec::new()
        };
        let bordered_input = area.height >= 9 && area.width >= 20;
        let min_input_rows = 2 + u16::from(bordered_input);
        let (mut input_rows, draft) = if let Some(view) = &approval {
            (overlay::approval_height(area, view), None)
        } else {
            let draft = self.draft(area.width, bordered_input);
            (draft.height(), Some(draft))
        };
        while plan_rows + pill_rows + input_rows + 1 > area.height {
            if pill_rows > 0 {
                pill_rows = 0;
            } else if input_rows > min_input_rows {
                input_rows -= 1;
            } else {
                break;
            }
        }
        let [main_area, input] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(input_rows)]).areas(area);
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
        if let Some(draft) = draft.filter(|_| self.overlay.is_none()) {
            self.draw_input(f, input, draft, show_sidebar);
        }
        if let Some(sb) = sidebar_area {
            self.draw_sidebar(f, sb, &files);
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

    fn draw_command_hints(&self, f: &mut Frame, input: Rect) {
        if self.browse.get() {
            return;
        }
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
            width: band.width.min(72),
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
        self.command_hit.set(Some(CommandHit {
            area,
            list: list_area,
            first,
        }));
        let window = &hints[first..first + shown];
        let cmd_w = window
            .iter()
            .map(|(c, _)| UnicodeWidthStr::width(c.as_str()))
            .max()
            .unwrap_or(8);
        let lead_w = 3 + cmd_w + 1;
        let help_w = (list_area.width as usize).saturating_sub(lead_w);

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
                    " Commands ",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ));
            f.render_widget(block, area);
        } else {
            f.render_widget(Block::default().style(bg), area);
        }
        f.render_widget(Paragraph::new(lines).style(bg), list_area);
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
