use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::composer::{directory_label, ComposerAction as Action};
use super::overlay;
use super::theme::{Theme, ThemeName};
use super::transcript::{self, clip_spans};
use super::{clip, CommandHit, Screen};

impl Screen {
    /// The dim remainder of a unique slash command, drawn after the caret so
    /// the command is discoverable before `Tab` is pressed.
    pub(super) fn ghost_completion(&self) -> Option<String> {
        if self.busy || self.browse.get() || self.input.cursor != self.input.chars_len() {
            return None;
        }
        let text = crate::agent::console::pending_command(&self.input.text)?;
        let done = crate::agent::console::command_completion_with(text, &self.customs)?;
        (done.len() > text.len()).then(|| done[text.len()..].to_string())
    }

    pub(super) fn draw(&self, f: &mut Frame) {
        let area = f.area();
        self.input_hit.set(None);
        self.command_hit.set(None);
        self.overlay_hit.set(None);
        self.approval_viewport.set(Default::default());
        self.composer_hits.borrow_mut().clear();
        f.render_widget(
            Block::default().style(self.theme.body().bg(self.theme.canvas())),
            area,
        );
        // A tiny terminal (resize in progress, split pane) cannot fit every
        // band: shrink the optional ones before asking ratatui for areas that
        // would fall outside the buffer.
        if area.width < 12 || area.height < 4 {
            self.body_area.set(Rect::default());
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
        input_rows = input_rows.min(
            area.height
                .saturating_sub(plan_rows + 1)
                .max(min_input_rows),
        );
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
        if let Some(draft) = draft.filter(|_| self.overlay.is_none()) {
            self.draw_input(f, input, draft, show_sidebar);
        }
        if let Some(sidebar) = sidebar_area {
            self.draw_sidebar(f, sidebar, &files);
        }
        if self.overlay.is_some() || approval.is_some() {
            self.composer_hits.borrow_mut().clear();
        }

        if let Some(approval) = approval {
            self.approval_viewport
                .set(overlay::draw_approval(f, input, self.theme, approval));
        } else if let Some(ov) = &self.overlay {
            // the modal's inner body is roughly the screen minus its chrome;
            // scroll handlers only need a bound, not an exact rect
            self.overlay_body.set(area.height.saturating_sub(6));
            let hit = overlay::draw(f, area, self, ov);
            self.overlay_hit.set(hit);
            if let Some(text) = self.feedback_text().filter(|_| area.height >= 10) {
                let row = Rect::new(1, area.bottom() - 1, area.width - 2, 1);
                f.render_widget(
                    Paragraph::new(clip(text, row.width as usize))
                        .centered()
                        .style(self.theme.key_style()),
                    row,
                );
            }
        } else {
            self.draw_command_hints(f, input);
        }
    }

    /// File edits and active jobs on wide screens.
    fn draw_sidebar(&self, f: &mut Frame, area: Rect, files: &[transcript::TouchedFile]) {
        let theme = self.theme;
        let block = Block::default()
            .borders(Borders::LEFT)
            .border_set(theme.border_set())
            .border_style(Style::default().fg(theme.border))
            .style(Style::default().bg(theme.panel_bg));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let row = |offset| Rect::new(inner.x, inner.y + offset, inner.width, 1);
        let width = usize::from(inner.width - 2);
        let mut hits = self.composer_hits.borrow_mut();
        let dim = Style::default().fg(theme.dim);
        let title = theme.heading_style().bg(theme.header_bg);
        f.render_widget(Paragraph::new(" workspace").style(title), row(0));
        let collapse = Rect::new(inner.right() - 4, inner.y, 4, 1);
        f.render_widget(
            Paragraph::new(if theme.glyphs.prompt == ">" {
                " >> "
            } else {
                "  » "
            })
            .style(title),
            collapse,
        );
        hits.add(collapse, Action::ctrl('b'));
        let mut offset = 2;

        if !files.is_empty() {
            f.render_widget(
                Line::styled(
                    format!(" Changes ({})", files.len()),
                    dim.add_modifier(Modifier::BOLD),
                ),
                row(offset),
            );
            offset += 1;
            let reserved = if self.jobs_running > 0 { 4 } else { 1 };
            let room = usize::from(inner.height.saturating_sub(offset + reserved));
            let count = room.saturating_sub(usize::from(files.len() > room));
            for file in files.iter().take(count) {
                let mut facts = Vec::new();
                match file.state {
                    transcript::ToolState::Error => facts.push(Span::styled(
                        theme.glyphs.err,
                        Style::default().fg(theme.err),
                    )),
                    transcript::ToolState::Running => facts.push(Span::styled(
                        theme.glyphs.play,
                        Style::default().fg(theme.accent),
                    )),
                    transcript::ToolState::Ok => {
                        if file.added > 0 {
                            facts.push(Span::styled(
                                format!(" +{}", file.added),
                                Style::default().fg(theme.add),
                            ));
                        }
                        if file.removed > 0 {
                            facts.push(Span::styled(
                                format!(" -{}", file.removed),
                                Style::default().fg(theme.del),
                            ));
                        }
                    }
                }
                let available = width.saturating_sub(spans_width(&facts) + 2);
                let path = directory_label(
                    &file.path,
                    available.saturating_sub(1),
                    theme.glyphs.prompt == ">",
                );
                let mut line = Line::from(vec![
                    Span::styled(
                        format!(
                            " {} ",
                            if file.result.is_some() {
                                theme.glyphs.open
                            } else {
                                " "
                            }
                        ),
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(path.as_str(), theme.body()),
                    Span::raw(" ".repeat(available.saturating_sub(path.width()))),
                ]);
                line.spans.extend(facts);
                f.render_widget(line, row(offset));
                if let Some(index) = file.result {
                    hits.add(row(offset), Action::Result(index));
                }
                offset += 1;
            }
            if files.len() > count {
                f.render_widget(
                    Line::styled(format!("   +{} more", files.len() - count), dim),
                    row(offset),
                );
                offset += 1;
            }
            offset += 1;
        }

        if self.jobs_running > 0 {
            f.render_widget(
                Line::styled(" Background jobs", dim.add_modifier(Modifier::BOLD)),
                row(offset),
            );
            f.render_widget(
                Line::from(vec![
                    Span::styled(
                        format!(" {} ", theme.glyphs.dot),
                        Style::default().fg(theme.accent_alt),
                    ),
                    Span::styled(format!("{} running", self.jobs_running), theme.body()),
                    Span::styled("   /jobs", theme.key_style()),
                ]),
                row(offset + 1),
            );
            hits.add(row(offset + 1), Action::Command("jobs"));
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
        let bar_bg = Style::default().bg(theme.header_bg);
        self.composer_hits
            .borrow_mut()
            .add(area, Action::Command("plan"));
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
            transcript::answer_lines(stream, theme, width as usize)
        };
        if !stream_rows.is_empty() && self.transcript.ends_with_tool() {
            stream_rows.insert(0, Line::default());
        }
        let entries = self.transcript.entries_len();
        // A fresh session has no conversation to show, so the band holds the
        // welcome instead. A plan rail alone is not a conversation either —
        // a task that has not spoken yet still gets the welcome.
        if self.transcript.is_empty() && !self.busy {
            self.body_area.set(area);
            self.hit_owner.borrow_mut().clear();
            self.reading.set(None);
            self.draw_welcome(f, area);
            return;
        }
        let height = main.height as usize;
        let appended = self.transcript.appended();
        let mut scroll = self.scroll.get();
        let mut reading = self.reading.get().filter(|_| scroll > 0);
        // New content lands below an anchored reader instead of dragging the
        // viewport: count it for the footer and keep the anchor's content.
        if let Some(pos) = reading {
            let discarded = appended.saturating_sub(entries);
            let dropped = discarded.saturating_sub(pos.appended.saturating_sub(pos.entries));
            let mut entry = pos.entry.saturating_sub(dropped);
            if entry >= entries {
                entry = entries.saturating_sub(1);
            }
            let added_entries = if appended > pos.appended && entries > 0 {
                let first_new = entries.saturating_sub(appended - pos.appended);
                (first_new..entries)
                    .map(|index| self.transcript.entry_rows(theme, width, index))
                    .sum::<usize>()
            } else {
                0
            };
            let added_stream = if stream.len() > pos.stream_bytes {
                let earlier = stream.get(..pos.stream_bytes).unwrap_or_default();
                let previous_rows = transcript::answer_lines(earlier, theme, width as usize).len();
                stream_rows.len().saturating_sub(previous_rows)
            } else {
                0
            };
            let added = added_entries.saturating_add(added_stream);
            if added > 0 {
                self.new_lines
                    .set(self.new_lines.get().saturating_add(added));
                scroll = scroll.saturating_add(added);
            }
            let rows = self.transcript.entry_rows(theme, width, entry).max(1);
            reading = Some(super::ReadingPosition {
                entry,
                offset: pos.offset.min(rows - 1),
                entries,
                appended,
                stream_bytes: stream.len(),
            });
        } else if scroll == 0 {
            self.new_lines.set(0);
        }
        let tail = scroll == 0;
        self.scroll.set(scroll);
        let stream_show = if tail { stream_rows.len() } else { 0 };
        let static_need = height.saturating_sub(stream_show);
        let anchor = match reading {
            Some(pos) => (pos.entry, pos.offset),
            None if tail => self
                .transcript
                .anchor_from_bottom(theme, width, static_need),
            None => self
                .transcript
                .anchor_from_bottom(theme, width, scroll.saturating_add(height)),
        };
        let mut window = self.transcript.viewport(theme, width, anchor, static_need);
        let (top_entry, top_offset) = window.top;
        if tail {
            self.reading.set(None);
        } else {
            self.reading.set(Some(super::ReadingPosition {
                entry: top_entry,
                offset: top_offset,
                entries,
                appended,
                stream_bytes: stream.len(),
            }));
        }
        if let Some(actions) = window.failure_actions.as_ref() {
            let row = main.y + actions.row as u16;
            let mut hits = self.composer_hits.borrow_mut();
            for &(offset, width, action) in &actions.hits {
                if !self.busy || matches!(action, Action::FailureDetails(_)) {
                    hits.add(Rect::new(main.x + offset, row, width, 1), action);
                }
            }
        }

        let mut visible: Vec<Line<'static>> = Vec::with_capacity(height);
        let mut owners: Vec<usize> = Vec::with_capacity(height);
        let highlight = self.highlight.get();
        let focus = if self.browse.get() {
            self.focus.get()
        } else {
            None
        };
        let window_owner = std::mem::take(&mut window.owner);
        for (mut line, owner) in window.lines.into_iter().zip(window_owner) {
            if highlight.is_some() && highlight == Some(owner) {
                line = line.patch_style(theme.selection());
            }
            if focus.is_some() && focus == Some(owner) {
                line = line.patch_style(focus_style(theme));
                if let Some(first) = line.spans.first_mut().filter(|span| span.content == " ") {
                    *first = Span::styled(theme.glyphs.user_bar, Style::default().fg(theme.accent));
                }
            }
            visible.push(line);
            owners.push(owner);
        }
        if tail {
            for row in stream_rows {
                visible.push(row);
                owners.push(usize::MAX);
            }
        }
        *self.hit_owner.borrow_mut() = owners;
        self.body_area.set(main);
        f.render_widget(Paragraph::new(visible), main);

        let above = self
            .transcript
            .rows_above_estimate(theme, width, top_entry)
            .saturating_add(top_offset)
            .saturating_add(stream_show.saturating_sub(height));
        let estimate = above.saturating_add(height).saturating_add(scroll);
        if estimate > height && height > 0 && bar.width > 0 {
            let max = estimate - height;
            let mut state = ScrollbarState::new(max).position(above.min(max));
            let thumb = if theme.glyphs.prompt == ">" {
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
                    .track_style(Style::default().fg(theme.border))
                    .thumb_style(Style::default().fg(theme.accent)),
                bar,
                &mut state,
            );
        }
    }

    fn draw_command_hints(&self, f: &mut Frame, input: Rect) {
        if self.browse.get() {
            return;
        }
        let mut hints = self.command_hints();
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
        let cap = avail.saturating_sub(if framed { 2 } else { 0 }).min(7);
        let sel = self.cmd_sel.get().min(hints.len() - 1);
        let (first, shown) = overlay::window(sel, hints.len(), cap);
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
        self.command_hit.set(Some(CommandHit {
            area,
            list: list_area,
            first,
        }));
        let width = usize::from(list_area.width);
        overlay::compact_commands(&mut hints, width);
        let name_width = overlay::name_column(&hints, width);
        let lines = hints
            .iter()
            .enumerate()
            .skip(first)
            .take(shown)
            .map(|(index, (cmd, help))| {
                overlay::list_row(cmd, help, name_width, index == sel, width, theme)
            })
            .collect::<Vec<_>>();
        let bg = Style::default().bg(theme.panel_bg);
        f.render_widget(Clear, area);
        if framed {
            let badge = format!("{}/{}", sel + 1, hints.len());
            let title = if self.argument_menu().is_some() {
                "Arguments"
            } else {
                "Commands"
            };
            overlay::clear_block(f, area, theme, title, Some(&badge));
        } else {
            f.render_widget(Block::default().style(bg), area);
        }
        f.render_widget(Paragraph::new(lines).style(bg), list_area);
    }
}

fn focus_style(theme: Theme) -> Style {
    if theme.name == ThemeName::Mono {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().bg(theme.surface(theme.accent, 30))
    }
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
