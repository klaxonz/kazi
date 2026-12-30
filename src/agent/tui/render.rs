use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::composer::ComposerAction as Action;
use super::scrollbar::Scrollbar;
use super::theme::{Theme, ThemeName};
use super::transcript::{clip_spans, Anchor};
use super::{overlay, ui};
use super::{CommandHit, ReadingPosition, Screen};

mod sidebar;
pub(super) use sidebar::{SidebarFolds, SidebarSection};

pub(super) const QUEUE_DOCK_MIN_HEIGHT: u16 = 9;

/// A literal first sentence shared by the pinned header and folded turns.
/// Keep file names and version numbers intact when looking for a full stop.
pub(super) fn prompt_summary(text: &str, width: usize, ellipsis: &str) -> String {
    let text = text.trim_start();
    let (line, rest) = text.split_once('\n').unwrap_or((text, ""));
    let clean = super::theme::sanitize_terminal(line);
    let line = clean.trim();
    let mut sentence = line;
    let mut more = !rest.trim().is_empty();
    for (i, mark) in line.char_indices() {
        let tail = &line[i + mark.len_utf8()..];
        if matches!(mark, '。' | '！' | '？')
            || (matches!(mark, '.' | '!' | '?') && tail.starts_with(char::is_whitespace))
        {
            more |= !tail.trim().is_empty();
            if more {
                sentence = line[..i].trim_end();
            }
            break;
        }
    }
    if more && ellipsis.width() <= width {
        let prefix = ui::fit(sentence, width - ellipsis.width(), "");
        format!("{prefix}{ellipsis}")
    } else {
        ui::fit(sentence, width, ellipsis)
    }
}

impl Screen {
    /// hit_owner includes inert spacing (MAX) and the live stream (entries_len).
    /// A question, even just its last line, or two visible turns disqualify
    /// the header. Never infer the viewport's owner from keyboard focus.
    pub(super) fn pinned_question(&self) -> Option<usize> {
        if self.overlay.is_some() || self.has_approval() || self.exit_pending() {
            return None;
        }
        let transcript = &self.transcript;
        let live = transcript.entries_len();
        let owners = self.hit_owner.borrow();
        let mut visible = owners.iter().copied().filter(|&i| i <= live).peekable();
        let (start, end) = transcript.turn_bounds(*visible.peek()?)?;
        transcript.prompt_at(start)?;
        let mut has_content = false;
        for i in visible {
            if i <= start || (i >= end && !(i == live && end == live)) {
                return None;
            }
            has_content |= if i == live {
                !transcript.streaming().is_empty()
            } else {
                transcript.assistant_at(i).is_some() || transcript.tool_at(i).is_some()
            };
        }
        has_content.then_some(start)
    }

    pub(super) fn back_to_question(&mut self, index: usize) {
        let Some((start, _)) = self.transcript.turn_bounds(index) else {
            return;
        };
        if self.transcript.prompt_at(start).is_none() {
            return;
        }
        self.transcript.reveal_turn(start);
        self.highlight.set(None);
        // Returning while generating must leave the draft and Stop in place.
        if !self.busy || self.browse.get() {
            self.browse.set(true);
            self.focus.set(Some(start));
        }
        self.scroll_to_entry(start);
    }

    fn draw_pinned_heading(&self, f: &mut Frame, area: Rect) -> bool {
        if area.is_empty() {
            return false;
        }
        let Some(index) = self.pinned_question() else {
            return false;
        };
        let Some((number, _)) = self.transcript.turn_number(index) else {
            return false;
        };
        let theme = self.theme;
        let sub = Style::default().fg(theme.dim);
        let mut hits = self.composer_hits.borrow_mut();
        let mut bar = ui::ActionRow::new(f, area, theme, &mut hits);
        bar.gap(2);
        if area.width >= 32 {
            bar.place(
                Line::styled("F1", sub),
                Some(Action::key(ratatui::crossterm::event::KeyCode::F(1))),
                true,
            );
        }
        let turn = format!("Turn {number}");
        let key = if self.browse.get() { "p" } else { "Alt+P" };
        let mut action = format!("{key} Back to question");
        let goal_room = if self.goal.is_some() { 16 } else { 0 };
        if action.width() + turn.width() + 2 + goal_room > bar.room(true) {
            action = format!("{key} Back");
        }
        if goal_room > 0 && action.width() + turn.width() + goal_room > bar.room(true) {
            action = key.to_owned();
        }
        bar.place(
            Line::styled(action, theme.key_style().add_modifier(Modifier::BOLD)),
            Some(Action::OriginalQuestion(index)),
            true,
        );
        // A long result replaces the usual session header. Keep the goal
        // accessible without losing this turn's back target or shortcut.
        let available = bar.room(true).saturating_sub(turn.width() + 2);
        if let Some(progress) = self.goal_heading(available.min(30)) {
            bar.place(progress, Some(Action::Command("goal")), true);
        }
        if area.width >= 40 && bar.room(false) >= turn.width() + 10 {
            bar.place(Line::from(ui::tag(theme, "K", theme.accent)), None, false);
        }
        bar.place(Line::styled(turn, sub), None, false);
        let width = bar.room(false);
        if width >= 6 {
            if let Some(text) = self.transcript.prompt_at(index) {
                let summary = prompt_summary(text, width, theme.glyphs.ellipsis);
                bar.place(Line::styled(summary, sub), None, false);
            }
        }
        true
    }

    /// The dim remainder of a unique slash command, drawn after the caret so
    /// the command is discoverable before `Tab` is pressed.
    pub(super) fn ghost_completion(&self) -> Option<String> {
        if self.hints_hidden
            || self.busy
            || self.browse.get()
            || self.input.cursor != self.input.chars_len()
        {
            return None;
        }
        let text = crate::agent::console::pending_command(&self.input.text)?;
        let done = crate::agent::console::command_completion_with(text, &self.customs)?;
        (done.len() > text.len()).then(|| done[text.len()..].to_string())
    }

    pub(super) fn draw(&self, f: &mut Frame) {
        if let Some(panel) = &self.doctor {
            panel.draw(f, f.area(), self.theme);
            return;
        }
        if let Some(panel) = &self.checks.panel {
            panel.draw(f, self.theme);
            return;
        }
        if let Some(panel) = &self.skill {
            panel.draw(f, self.theme);
            return;
        }
        if let Some((panel, _)) = &self.memory {
            panel.draw(f, self.theme);
            return;
        }
        if self.review.open() {
            self.review.draw(f, self.theme);
            return;
        }
        if self.shell.modal() {
            self.shell
                .draw(f, self.theme, &self.cwd, &format!("{:?}", self.mode));
            return;
        }
        self.draw_workspace(f);
        self.draw_attachments(f);
        if self.contextual_keys {
            self.context_help(f);
        }
        self.draw_exit_prompt(f);
    }

    fn draw_workspace(&self, f: &mut Frame) {
        let area = f.area();
        let scrollbar = self.scrollbar.take();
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
        if let Some(question) = &self.question {
            question.draw(f, self.theme);
            return;
        }
        if let Some(panel) = &self.planning.review {
            panel.draw(f, area, self.theme, &self.planning.book);
            return;
        }
        // Full pages own their scroll and hit regions. Do not reflow the
        // hidden conversation until the reader returns to it.
        if let Some(page) = self
            .overlay
            .as_ref()
            .filter(|p| p.is_page() && !self.has_approval())
        {
            let content = match page {
                // Keep the original line length for raw logs and source code.
                overlay::Overlay::Output(view) if view.full_width() => area,
                _ => ui::layout::workspace(area),
            };
            let header = ui::Header::new(content, false);
            self.draw_session_heading(f, header.nav, false, false);
            ui::rule(f, header.rule, self.theme);
            self.overlay_body.set(header.body.height.saturating_sub(4));
            self.overlay_hit
                .set(overlay::draw(f, header.body, self, page));
            // Notifications belong to the space between navigation and page.
            // Never hide an actionable list item or part of a patch under one.
            if let Some(text) = self.feedback_text() {
                let notice = if !header.rule.is_empty() {
                    header.rule
                } else if header.body.y > header.nav.bottom() {
                    Rect {
                        y: header.nav.bottom(),
                        ..header.nav
                    }
                } else {
                    Rect::default()
                };
                if !notice.is_empty() {
                    ui::surface(f, notice, self.theme, ui::Role::Base);
                    f.render_widget(
                        Line::styled(
                            self.theme.clip(text, notice.width.into()),
                            self.theme.key_style(),
                        )
                        .centered(),
                        notice,
                    );
                }
            }
            return;
        }
        let approval = self.front_approval().map(|pending| overlay::ApprovalView {
            id: pending.ask.id,
            selection: pending.selection,
            tool: &pending.ask.tool,
            summary: &pending.ask.summary,
            origin: pending.ask.origin.label(),
            task: pending.ask.task,
            queue: self.approvals.len(),
            command: pending.ask.command.as_ref(),
            more: pending.more,
            reason_mode: pending.reason_mode,
            reason: &pending.reason,
            scroll: pending.scroll,
            draft: self
                .approval_draft_focus
                .then_some(self.input.text.as_str()),
        });
        let dock = approval.is_none()
            && self
                .overlay
                .as_ref()
                .is_some_and(overlay::Overlay::is_docked);
        let plan_visible = self.plan_visible();
        let home = self.shell.rows(&self.input.text) == 0
            && !self.input.expanded
            && self.transcript.is_empty()
            && !self.busy
            && !self.has_approval()
            && !plan_visible
            && self.queued.is_empty()
            && self.jobs_running == 0
            && self.overlay.is_none()
            && !self.browse.get()
            && area.width >= 47
            && area.height >= 16
            && !self.input.is_command()
            && self.command_hints().is_empty();
        let sidebar_room = self.sidebar
            && !dock
            && approval.is_none()
            && area.width >= ui::layout::SIDEBAR
            && area.height >= 15;
        let files = if sidebar_room {
            self.transcript.touched_files()
        } else {
            Vec::new()
        };
        let show_sidebar = sidebar_room
            && (plan_visible
                || !files.is_empty()
                || self.jobs_running > 0
                || !self.workers.rows.is_empty()
                || self.workers.preparing > 0
                || !self.queued.is_empty());
        let column = ui::layout::workspace(area);
        let header = ui::Header::new(column, home);
        let page = if area.height > 24 && !home {
            // No second horizontal rule above a chat. The navigation row
            // and one empty line already separate it from the transcript.
            ui::band(column, 2, column.height)
        } else {
            header.body
        };
        // The workspace rail belongs to the transcript. Measure the draft
        // against the full page so even a multiline editor clears both columns.
        let (workspace, rail) = if show_sidebar {
            let (main, rail) = ui::layout::with_sidebar(page, area.width);
            (main, Some(rail))
        } else {
            (page, None)
        };
        let footer_rows = if approval.is_some()
            || (dock
                && self.input.text.is_empty()
                && !self.menu_keys
                && self.feedback_text().is_none())
        {
            0
        } else {
            ui::layout::footer_rows(area)
        };
        let with_status = footer_rows > 0;
        let plan_rows = u16::from(!show_sidebar && plan_visible && workspace.height >= 7);
        let draft = approval
            .is_none()
            .then(|| self.draft(page.width, with_status));
        // Keep the prompt on the reading axis. Measure and draw command
        // continuations at the same width, even on an ultra-wide screen.
        let approval_width = workspace.width.min(96);
        let desired = if dock {
            // A docked filter needs only one line for a parked draft.
            u16::from(!self.input.text.is_empty()) + u16::from(self.menu_keys)
        } else if let Some(view) = &approval {
            overlay::approval_height(
                Rect {
                    width: approval_width,
                    ..workspace
                },
                view,
            )
        } else {
            draft.as_ref().map_or(1, |d| {
                d.height().min(workspace.height.saturating_sub(5).max(7))
            })
        };
        let available = workspace.height.saturating_sub(footer_rows + plan_rows + 1);
        let delivery = self
            .delivery_status()
            .filter(|_| self.overlay.is_none() && area.height >= 9);
        let delivery_rows = u16::from(delivery.is_some());
        let queue_rows = u16::from(
            !show_sidebar && area.height >= QUEUE_DOCK_MIN_HEIGHT && !self.queued.is_empty(),
        );
        let aside_rows = if approval.is_none() && self.overlay.is_none() {
            self.btw
                .height(page.width)
                .min(available.saturating_sub(queue_rows + delivery_rows + 3))
        } else {
            0
        };
        let shell_rows = if approval.is_none()
            && self.overlay.is_none()
            && !self.btw.open()
            && area.height >= 10
        {
            self.shell
                .rows(&self.input.text)
                .min(available.saturating_sub(queue_rows + delivery_rows + aside_rows + 3))
        } else {
            0
        };
        let dock_rows = queue_rows + delivery_rows + aside_rows + shell_rows;
        let input_rows = desired
            .min(available.saturating_sub(dock_rows))
            .max(u16::from(!dock));
        let (plan, main) = ui::layout::split(workspace, plan_rows);
        let main_height = main
            .height
            .saturating_sub(input_rows + dock_rows + footer_rows);
        let (body, dock_area) = ui::layout::split(main, main_height);
        if let Some(mut rail) = rail {
            rail.height = body.height;
            self.draw_sidebar(f, rail, &files);
        }
        let (queue, editor) = ui::layout::split(
            Rect {
                width: page.width,
                ..dock_area
            },
            queue_rows,
        );
        let (shell, editor) = ui::layout::split(editor, shell_rows);
        self.shell.receipt(f, shell, self.theme, &self.input.text);
        let (aside, editor) = ui::layout::split(editor, aside_rows);
        let (route, editor) = ui::layout::split(editor, delivery_rows);
        let (status, mut input) = ui::layout::split(editor, footer_rows);
        let status = ui::inset(status, if status.width >= 30 { 3 } else { 0 });
        let body = ui::inset(
            body,
            u16::from((with_status || approval.is_some() || dock) && body.width >= 20),
        );
        self.draw_plan(f, ui::inset(plan, u16::from(plan.width >= 40) * 3));
        let suggestions = if self.overlay.is_none() && approval.is_none() && !self.browse.get() {
            self.command_hints()
        } else {
            Vec::new()
        };
        let menu = (dock || !suggestions.is_empty())
            .then(|| ui::Menu::new(body, (!dock).then_some(suggestions.len())));
        self.draw_body(f, menu.map_or(body, |m| m.history), scrollbar);
        if home {
            self.draw_welcome(f, body);
        }
        self.draw_queue_dock(f, ui::inset(queue, u16::from(queue.width >= 40) * 3));
        if self.overlay.is_some() || approval.is_some() {
            self.composer_hits.borrow_mut().clear();
        }
        if let Some(text) = delivery {
            let route = ui::inset(route, u16::from(route.width >= 40) * 3);
            let label = self
                .theme
                .clip(&super::theme::sanitize_terminal(&text), route.width.into());
            f.render_widget(Line::styled(label, self.theme.key_style()), route);
            self.composer_hits.borrow_mut().add(
                route,
                Action::Key(ratatui::crossterm::event::KeyEvent::new(
                    ratatui::crossterm::event::KeyCode::Char('u'),
                    ratatui::crossterm::event::KeyModifiers::ALT,
                )),
            );
        }
        self.btw.draw(f, aside, self.theme);
        let pinned = self.draw_pinned_heading(f, header.nav);
        let location_in_editor = draft
            .filter(|_| self.overlay.is_none() || dock)
            .is_some_and(|draft| self.draw_input(f, input, draft, pinned));
        if !pinned {
            self.draw_session_heading(f, header.nav, home, location_in_editor);
        }
        if let Some(view) = approval {
            input.width = approval_width;
            if dock_rows == 0 && self.reading.get().is_none() && area.height >= 24 {
                input.y = input.y.min(
                    body.y
                        .saturating_add(self.hit_owner.borrow().len() as u16 + 1),
                );
            }
            self.approval_viewport
                .set(overlay::draw_approval(f, input, self.theme, view));
        } else if let Some(ov) = &self.overlay {
            self.overlay_body.set(area.height.saturating_sub(6));
            let bounds = if dock { body } else { area };
            self.overlay_hit.set(overlay::draw(f, bounds, self, ov));
            if let Some(text) = self.feedback_text().filter(|_| area.height >= 10) {
                let row = if dock {
                    status
                } else {
                    ui::bottom(workspace, 1)
                };
                f.render_widget(
                    Paragraph::new(self.theme.clip(text, row.width.into()))
                        .centered()
                        .style(self.theme.key_style()),
                    row,
                );
            }
        } else {
            if footer_rows > 0 {
                self.draw_status(f, status, show_sidebar, !suggestions.is_empty());
            }
            if let Some(menu) = menu {
                self.draw_command_hints(f, menu, suggestions);
            }
        }
    }

    /// Keep the current step and the completed count on one line.
    fn draw_plan(&self, f: &mut Frame, area: Rect) {
        if area.is_empty() || !self.plan_visible() {
            return;
        }
        self.composer_hits
            .borrow_mut()
            .add(area, Action::Command("plan"));
        let step = self
            .todos
            .iter()
            .find(|(_, status)| status == "in_progress")
            .or_else(|| self.todos.iter().find(|(_, status)| status != "completed"));
        let mut spans = self.plan_status(area.width.into());
        if let Some((text, status)) = step {
            sidebar::append_preview(
                &mut spans,
                text,
                status != "in_progress",
                usize::from(area.width),
                self.theme,
            );
        }
        f.render_widget(Line::from(clip_spans(spans, area.width.into())), area);
    }

    /// The queue editor already shows the next message.
    fn draw_queue_dock(&self, f: &mut Frame, area: Rect) {
        if area.is_empty() || matches!(self.overlay, Some(overlay::Overlay::Queue(_))) {
            return;
        }
        let width = usize::from(area.width);
        let dim = Style::default().fg(self.theme.dim);
        let mut spans = self.queue_status(width);
        let room = width.saturating_sub(spans_width(&spans));
        if let Some(item) = self.queued.front().filter(|_| room >= 10) {
            let prefix = if self.queued.len() > 1 {
                "   1. "
            } else {
                "   "
            };
            spans.push(Span::styled(prefix, dim));
            spans.extend(sidebar::queue_preview(
                item,
                room - prefix.len(),
                self.theme,
                self.theme.body(),
            ));
            if self.queue_paused && room >= 24 {
                let mut preview = clip_spans(spans, width - 9);
                preview.push(Span::styled("   Alt+Up", self.theme.key_style()));
                spans = preview;
            }
        }
        self.composer_hits
            .borrow_mut()
            .add(area, Action::Command("queue"));
        f.render_widget(Line::from(clip_spans(spans, width)), area);
    }

    /// Only the live edge borrows these rows. They have no entry id, copy
    /// action, search hit or serialized representation.
    fn waiting_rows(&self, width: u16) -> Option<Vec<Line<'static>>> {
        if !self.busy
            || self.cancelling
            || self.has_approval()
            || !self.active_tools.is_empty()
            // Hidden summaries use the normal waiting animation. In visible
            // modes a segment may end one frame before the next tool arrives.
            || (self.transcript.summary_display() != crate::config::SummaryDisplay::Hidden
                && (self.transcript.summary_active()
                    || self.transcript.entries_len().checked_sub(1)
                        .is_some_and(|i| self.transcript.summary_at(i).is_some())))
            || self.workers.preparing > 0
            || self.compaction.is_some()
            || self.auto_compacting
            || self
                .retry_wait
                .as_ref()
                .is_some_and(|s| s.borrow().is_some())
        {
            return None;
        }
        let t = self.theme;
        let tick = self.spinner.get();
        let started = self.started.get()?;
        let secs = self.activity_since.unwrap_or(started).elapsed().as_secs();
        let mut spans = vec![
            Span::raw("  "),
            Span::styled(
                if t.ascii() {
                    t.spinner(tick / 2)
                } else {
                    ["✳", "✴", "✳", "✶"][(tick / 4) % 4]
                },
                Style::default().fg(t.accent),
            ),
            Span::raw(" "),
        ];
        // Sweep a narrow highlight across a fixed label, then let it rest.
        // Plain terminals use a rotating mark so motion survives colour loss.
        for (i, ch) in "Thinking".chars().enumerate() {
            let distance = (tick % 22).abs_diff(i + 2).min(4) as u16;
            let color = Theme::blend(t.accent, t.dim, distance * 25);
            spans.push(Span::styled(ch.to_string(), Style::default().fg(color)));
        }
        spans.push(Span::styled(t.glyphs.ellipsis, Style::default().fg(t.dim)));
        if secs > 0 {
            let elapsed = format!("  {secs}s");
            if spans_width(&spans) + elapsed.len() <= usize::from(width) {
                spans.push(Span::styled(elapsed, Style::default().fg(t.faint)));
            }
        }
        let mut rows = Vec::with_capacity(2);
        if self.transcript.reply_gap(self.transcript.entries_len()) {
            rows.push(Line::default());
        }
        rows.push(Line::from(spans));
        Some(rows)
    }

    fn draw_body(&self, f: &mut Frame, main: Rect, previous: Option<Scrollbar>) {
        let theme = self.theme;
        let width = main.width.max(10);
        self.body_width.set(width);
        if self.transcript.is_empty() && !self.busy {
            self.body_area.set(main);
            self.hit_owner.borrow_mut().clear();
            self.group_headers.borrow_mut().clear();
            self.scroll_to_bottom();
            return;
        }
        let height = usize::from(main.height);
        if height == 0 {
            self.body_area.set(main);
            self.hit_owner.borrow_mut().clear();
            self.group_headers.borrow_mut().clear();
            return;
        }
        let live = self.transcript.live_rows(theme, width);
        let waiting = if live.rows.is_empty() {
            self.waiting_rows(width)
        } else {
            None
        };
        let stream = waiting.as_ref().unwrap_or(&live.rows);
        let entries = self.transcript.entries_len();
        let tail = if stream.len() >= height {
            (entries, stream.len() - height)
        } else {
            self.transcript
                .anchor_from_bottom(theme, width, height - stream.len())
        };
        let prior = self.reading.get();
        let anchor = prior.map_or(tail, |pos| {
            self.restore_position(pos, width, live.rows.len())
        });
        let delta = self.pending_scroll.replace(0);
        // Clamp both before and after movement. A shorter block (e.g. a
        // finished tool or a folded run) must not leave a partially empty page.
        let top = self
            .transcript
            .shift_anchor(theme, width, anchor.min(tail), delta)
            .min(tail);
        let mut window = self.transcript.viewport(theme, width, top, height);
        *self.group_headers.borrow_mut() = std::mem::take(&mut window.group_headers);
        let paused = top < tail;
        let pinned = prior.filter(|p| {
            self.busy
                && paused
                && p.width == width
                && p.height == height
                && p.details == self.transcript.tool_display()
        });
        let frozen = window.lines.len();
        let start = if top.0 == entries { top.1 } else { 0 };
        let fixed_hits = window.actions.iter().map(|a| (a.row, &a.hits));
        let live_hits = live.actions.iter().filter_map(|a| {
            let row = frozen + a.row.checked_sub(start)?;
            (row < height).then_some((row, &a.hits))
        });
        for (row, actions) in fixed_hits.chain(live_hits) {
            let mut hits = self.composer_hits.borrow_mut();
            for (offset, width, action) in actions {
                if !self.busy
                    || matches!(
                        action,
                        Action::FailureDetails(_)
                            | Action::Result(_)
                            | Action::Code { .. }
                            | Action::Link(_)
                    )
                {
                    hits.add(
                        Rect::new(main.x + offset, main.y + row as u16, *width, 1),
                        action.clone(),
                    );
                }
            }
        }

        let highlight = self.highlight.get();
        let focus = if self.browse.get() {
            // Reconcile paging and mouse-wheel motion before drawing the
            // selection and the footer. Keep focus while its row is visible.
            let current = self
                .focus
                .get()
                .filter(|i| window.owner.contains(i))
                .or_else(|| window.owner.iter().copied().find(|&i| i < entries));
            self.focus.set(current);
            current
        } else {
            None
        };
        let turn = focus
            .and_then(|i| self.transcript.turn_bounds(i))
            .filter(|&(start, _)| self.transcript.prompt_at(start).is_some());
        let mut highlights = Vec::new();
        let mut whole_row = |line: &Line<'_>, owner: usize, index: usize| {
            if highlight != Some(owner) {
                return false;
            }
            let Some(query) = &self.match_query else {
                return true;
            };
            let text = self.transcript.highlight_text(owner, line);
            for range in query.ranges(&text) {
                let start = text[..range.start].width().min(main.width.into()) as u16;
                let len = text[range].width().min(usize::from(main.width - start)) as u16;
                highlights.push(Rect::new(main.x + start, main.y + index as u16, len, 1));
            }
            false
        };
        for (index, (line, &owner)) in window.lines.iter_mut().zip(&window.owner).enumerate() {
            if self.busy {
                self.transcript
                    .animate_tool(owner, line, theme, self.spinner.get());
            }
            if let Some((start, end)) = turn {
                let selected = (start..end).contains(&owner);
                if theme.name == ThemeName::Mono {
                    if !selected && owner < entries {
                        line.style = line.style.add_modifier(Modifier::DIM);
                    }
                } else if selected && focus != Some(owner) {
                    let strength = if owner == start { 65 } else { 35 };
                    line.style = line.style.bg(theme.surface(theme.sel_bg, strength));
                }
            }
            if whole_row(line, owner, index) {
                // Explicit span backgrounds (questions, code, diffs) otherwise
                // paint over the jump highlight. Change only this frame's copy.
                for span in &mut line.spans {
                    span.style = span.style.patch(theme.selection());
                }
                line.style = line.style.patch(theme.selection());
            }
            if focus.is_some() && focus == Some(owner) {
                let style = if self.transcript.prompt_at(owner).is_some() {
                    theme.selection()
                } else {
                    focus_style(theme)
                };
                line.style = line.style.patch(style);
                if let Some(first) = line.spans.first_mut().filter(|span| span.content == " ") {
                    *first = Span::styled(theme.glyphs.user_bar, Style::default().fg(theme.accent));
                }
            }
        }
        // Rendering each Line applies its surface across the complete row
        // without allocating right-padding strings for every cached turn.
        for (i, line) in window.lines.iter().enumerate() {
            let row = ui::row(main, i as u16);
            f.render_widget(line, row);
            // Ratatui resets the second cell of a wide glyph while drawing.
            // Reapply the question surface after text, before search highlights.
            if self.transcript.prompt_at(window.owner[i]).is_some() {
                f.buffer_mut().set_style(row, line.style);
            }
        }
        for (i, line) in stream.iter().skip(start).take(height - frozen).enumerate() {
            let y = main.y + (frozen + i) as u16;
            let row = Rect {
                y,
                height: 1,
                ..main
            };
            f.render_widget(line, row);
            if waiting.is_some() {
                continue;
            }
            if whole_row(line, entries, frozen + i) {
                f.buffer_mut().set_style(row, theme.selection());
            }
            window.owner.push(entries);
        }
        if let Some(pos) = self
            .link_pointer
            .filter(|_| self.overlay.is_none() && !self.has_approval())
        {
            if let Some((rect, _)) = self.composer_hits.borrow().link_at(pos) {
                f.buffer_mut()
                    .set_style(rect, Style::default().add_modifier(Modifier::UNDERLINED));
            }
        }
        for area in highlights {
            // A match inside the focused question still needs its own mark.
            let style = if focus.is_some() {
                theme.selection().add_modifier(Modifier::UNDERLINED)
            } else {
                theme.selection()
            };
            f.buffer_mut().set_style(area, style);
        }
        let mut thumb = pinned.map_or(0, |p| p.thumb);
        if self.overlay.is_none() && !self.has_approval() && !self.exit_pending() {
            let scale = self.transcript.scroll_coordinates(theme, width, top, tail);
            if let Some(bar) = Scrollbar::layout(main, f.area().right(), scale, thumb, previous) {
                bar.paint(f, theme, paused);
                thumb = bar.length();
                self.scrollbar.set(Some(bar));
            }
        }
        if paused {
            self.reading.set(Some(ReadingPosition {
                entry: top.0,
                offset: top.1,
                rows: self.block_rows(width, top.0, stream.len()),
                width,
                ascii: theme.glyphs.prompt == ">",
                details: self.transcript.tool_display(),
                streaming: top.0 == entries,
                stream_rows: live.rows.len(),
                stream_bytes: self.transcript.streaming().len(),
                entries,
                appended: self.transcript.appended(),
                height,
                thumb,
            }));
        } else {
            self.scroll_to_bottom();
        }
        *self.hit_owner.borrow_mut() = window.owner;
        self.body_area.set(main);
    }

    fn block_rows(&self, width: u16, entry: usize, live: usize) -> usize {
        if entry == self.transcript.entries_len() {
            live.max(1)
        } else {
            self.transcript.entry_rows(self.theme, width, entry).max(1)
        }
    }

    /// Translate the previous anchor through eviction, a stream flush and
    /// reflow before applying any wheel input received since the last frame.
    fn restore_position(&self, pos: ReadingPosition, width: u16, live: usize) -> Anchor {
        let t = &self.transcript;
        let entries = t.entries_len();
        let base = t.appended() - entries;
        let flushed = t.flushed_since(pos.appended);
        let changed = pos.width != width
            || pos.ascii != (self.theme.glyphs.prompt == ">")
            || pos.details != t.tool_display();
        let first_new = pos.appended.saturating_sub(base).min(entries);
        let mut added: usize = (first_new..entries)
            .map(|i| t.entry_rows(self.theme, width, i))
            .sum();
        if flushed.is_some() {
            added = added.saturating_sub(pos.stream_rows).saturating_add(live);
        } else if t.streaming().len() > pos.stream_bytes && !changed {
            added += live.saturating_sub(pos.stream_rows);
        }
        self.new_lines
            .set(self.new_lines.get().saturating_add(added));
        let id = if pos.streaming {
            flushed.unwrap_or(t.appended())
        } else {
            pos.appended - pos.entries + pos.entry
        };
        let source = id.saturating_sub(base).min(entries);
        let entry = t.visible_owner(source);
        let rows = self.block_rows(width, entry, live);
        let offset = if id < base || (source != entry && t.summary_at(source).is_some()) {
            0
        } else if changed && pos.rows != rows {
            t.assistant_at(entry)
                .and_then(|text| self.reflow_answer(text, entry, pos, width, rows))
                .unwrap_or_else(|| pos.offset.saturating_mul(rows) / pos.rows)
        } else {
            pos.offset
        };
        (entry, offset.min(rows - 1))
    }

    /// A table can grow by dozens of rows when it stacks. Locate the
    /// original Markdown block first, scaling only within that block.
    fn reflow_answer(
        &self,
        text: &str,
        entry: usize,
        pos: ReadingPosition,
        width: u16,
        rows: usize,
    ) -> Option<usize> {
        let gap = self.transcript.content_offset(entry);
        if pos.offset <= gap {
            return Some(pos.offset);
        }
        if pos.width == width && pos.ascii == (self.theme.glyphs.prompt == ">") {
            return None;
        }
        let index = |w: u16| {
            super::markdown::preview_index(text, self.theme, usize::from(w.saturating_sub(2)))
        };
        let before = index(pos.width);
        let after = index(width);
        let block = before
            .partition_point(|&(_, top)| top + gap <= pos.offset)
            .checked_sub(1)?;
        let (src, old_top) = before[block];
        let target = after
            .partition_point(|&(line, _)| line <= src)
            .checked_sub(1)?;
        let new_top = after[target].1;
        let height = |map: &[(usize, usize)], i: usize, total: usize| {
            let end = map.get(i + 1).map_or(total, |&(_, row)| row + gap);
            end.saturating_sub(map[i].1 + gap).max(1)
        };
        let offset = pos.offset - (gap + old_top);
        Some(
            gap + new_top
                + offset.saturating_mul(height(&after, target, rows))
                    / height(&before, block, pos.rows),
        )
    }

    fn draw_command_hints(&self, f: &mut Frame, menu: ui::Menu, mut hints: Vec<(String, String)>) {
        let list_area = menu.choices;
        if list_area.is_empty() || hints.is_empty() {
            return;
        }
        let theme = self.theme;
        let sel = self.cmd_sel.get().min(hints.len() - 1);
        let (first, shown) = overlay::window(sel, hints.len(), usize::from(list_area.height));
        self.command_hit.set(Some(CommandHit {
            area: menu.panel,
            list: list_area,
            first,
        }));
        menu.paint(f, theme);
        let width = usize::from(list_area.width);
        let files = self.mentions.choices(&self.input);
        let file_list = files.is_some();
        let label = if file_list {
            "Files"
        } else if self.argument_menu().is_some() {
            "Argument"
        } else {
            "Command"
        };
        let count = format!("{} / {}", sel + 1, hints.len());
        let multiple = hints.len() > 1;
        let meta = if width < 32 {
            count
        } else if file_list || self.argument_menu().is_some() || width < 52 {
            if multiple {
                format!("Tab/Shift+Tab · {count}")
            } else {
                format!("Tab fill · {count}")
            }
        } else {
            let verb = hints[sel].0.split_whitespace().next().unwrap_or_default();
            let action = if self.busy && !crate::agent::console::works_while_busy(verb) {
                "Idle only"
            } else if verb.starts_with("/skill:") {
                "Enter preview"
            } else if super::commands::runs_on_selection(verb) {
                "Enter run"
            } else {
                "Enter insert"
            };
            let navigation = if multiple {
                "Tab/Shift+Tab"
            } else {
                "Tab complete"
            };
            format!("{action} · {navigation} · {count}")
        };
        ui::section(f, ui::inset(menu.query, 1), theme, label, &meta);
        if !file_list {
            overlay::command_hints(&mut hints, self);
            overlay::compact_commands(&mut hints, width);
        }
        let name_width = overlay::name_column(&hints, width);
        let lines = hints
            .iter()
            .enumerate()
            .skip(first)
            .take(shown)
            .map(|(index, (cmd, help))| {
                let file_label;
                let label = if let Some(files) = files {
                    file_label =
                        super::mentions::label(cmd, files, name_width, theme.glyphs.ellipsis);
                    &file_label
                } else {
                    cmd
                };
                overlay::list_row(label, help, name_width, index == sel, width, theme)
            })
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(lines), list_area);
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

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::super::tests::{frame_rows, test_screen};
    use super::ui::layout::sidebar_width;

    fn draw(screen: &crate::agent::tui::Screen, width: u16, height: u16) -> Terminal<TestBackend> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| screen.draw(frame)).unwrap();
        term
    }

    fn seed_paragraphs(screen: &mut crate::agent::tui::Screen, count: usize) {
        for index in 0..count {
            screen.transcript.push_assistant(format!(
                "Paragraph {index}: {}",
                "mixed 中文 and english words that wrap. ".repeat(6)
            ));
        }
    }

    #[test]
    fn pinned_summary_is_literal_sanitized_and_cell_bounded() {
        use super::prompt_summary;
        assert_eq!(
            prompt_summary("  v2.7 fixes x.rs. Next", 40, "…"),
            "v2.7 fixes x.rs…"
        );
        assert_eq!(prompt_summary("\n> 原文\n日志", 20, "…"), "> 原文…");
        assert_eq!(prompt_summary("\x1b[31m甲乙丙丁\x1b[0m", 7, "…"), "甲乙丙…");
        assert_eq!(prompt_summary("What changed?", 20, "…"), "What changed?");
        assert_eq!(prompt_summary("abcd. Next", 4, "…"), "abc…");
        assert_eq!(prompt_summary("中文标点。下一句", 7, "..."), "中文...");
    }

    #[test]
    fn pinned_header_tracks_the_visible_turn_and_releases_its_hit_on_return() {
        use ratatui::layout::Position;
        use unicode_width::UnicodeWidthStr;

        for (width, height) in [(80, 24), (120, 34)] {
            let mut s = test_screen();
            s.git_branch = Some("main".into());
            for n in 1..=4 {
                s.transcript.push_user(format!("Question {n}"));
                s.transcript.push_assistant(format!("Answer {n}"));
            }
            let question = s.transcript.entries_len();
            s.transcript.push_user("整理同步方案。请解释断网风险。");
            seed_paragraphs(&mut s, 40);
            let rows = frame_rows(&draw(&s, width, height));
            let header = &rows[0];
            assert!(header.contains("Turn 5  整理同步方案…"), "{header}");
            assert!(header.contains("Alt+P Back to question") && header.contains("F1"));
            assert!(rows[height as usize - 2].contains("📁 tmp  ⑂ main"));
            assert_eq!(s.pinned_question(), Some(question));
            let body = s.body_area.get();
            let x = header.split_once("Back").unwrap().0.width() as u16;
            let hit = s.composer_hits.borrow().at(Position::new(x, 0));
            assert_eq!(hit, Some(super::Action::OriginalQuestion(question)));
            s.back_to_question(question);
            let rows = frame_rows(&draw(&s, width, height));
            assert!(s.browse.get() && s.focus.get() == Some(question));
            assert!(rows[0].contains("sess"), "{rows:?}");
            assert!(rows.iter().any(|row| row.contains("请解释断网风险。")));
            assert!(s.pinned_question().is_none());
            assert_ne!(s.composer_hits.borrow().at(Position::new(x, 0)), hit);
            assert_eq!(s.body_area.get().y, body.y);

            s.transcript.push_user("第三点呢？");
            s.transcript.push_assistant("A short follow-up");
            s.scroll_to_bottom();
            let rows = frame_rows(&draw(&s, width, height));
            assert!(rows.iter().any(|line| line.contains("Paragraph 39")));
            assert!(rows.iter().any(|line| line.contains("第三点呢？")));
            assert!(rows[0].contains("sess") && s.pinned_question().is_none());
        }
    }

    #[test]
    fn streaming_and_tools_share_the_pinned_turn_without_taking_the_draft() {
        let mut s = test_screen();
        s.theme = super::Theme::for_name(super::ThemeName::Mono);
        s.transcript
            .push_user("Inspect config.py\nCheck this first");
        s.busy = true;
        s.transcript
            .append_delta(&"Incremental response.\n\n".repeat(60));
        let rows = frame_rows(&draw(&s, 80, 24));
        assert!(rows[0].contains("Turn 1  Inspect config.py..."), "{rows:?}");
        assert_eq!(s.pinned_question(), Some(0));
        s.back_to_question(0);
        assert!(!s.browse.get());
        let rows = frame_rows(&draw(&s, 80, 24));
        assert!(rows.iter().any(|row| row.contains("Check this first")));
        assert!(s.pinned_question().is_none());
        s.transcript.flush_streaming();
        for i in 0..32 {
            let id = i.to_string();
            s.transcript
                .start_tool(&id, "write_file", format!("file-{i}"));
            s.transcript
                .finish_tool(&id, "write_file", false, "written", None, 2);
        }
        s.scroll_to_bottom();
        for width in [32, 40, 80] {
            let rows = frame_rows(&draw(&s, width, 18));
            assert_eq!(s.pinned_question(), Some(0));
            assert!(
                rows[0].contains("Turn 1") && rows[0].contains("Alt+P Back"),
                "{rows:?}"
            );
        }

        use crate::agent::tui::{next_ask_id, ApprovalAsk, AskOrigin, PendingApproval};
        use ratatui::layout::Position;
        let (reply, _rx) = tokio::sync::oneshot::channel();
        s.push_approval(PendingApproval {
            ask: ApprovalAsk {
                command: None,
                id: next_ask_id(),
                task: 1,
                origin: AskOrigin::Main,
                tool: "run_command".into(),
                summary: "$ cargo test".into(),
                reply,
            },
            selection: None,
            more: false,
            reason_mode: false,
            reason: String::new(),
            scroll: 0,
        });
        let rows = frame_rows(&draw(&s, 80, 24));
        assert!(s.pinned_question().is_none() && !rows[0].contains("Back"));
        assert!(!rows[0].contains("Alt+P"));
        let hits = s.composer_hits.borrow();
        assert!((0..80).all(|x| !matches!(
            hits.at(Position::new(x, 0)),
            Some(super::Action::OriginalQuestion(_))
        )));
    }

    fn viewport(s: &super::Screen, term: &Terminal<TestBackend>) -> Vec<String> {
        let r = s.body_area.get();
        frame_rows(term)[usize::from(r.y)..usize::from(r.bottom())].to_vec()
    }

    fn thumb(term: &Terminal<TestBackend>, x: u16, height: u16) -> Vec<u16> {
        let theme = super::Theme::default();
        (0..height)
            .filter(|&y| {
                let cell = &term.backend().buffer()[(x, y)];
                cell.symbol() == theme.glyphs.vbar && cell.fg != theme.border
            })
            .collect()
    }

    fn hover(s: &super::Screen, column: u16, row: u16) {
        use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        s.scrollbar_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    #[test]
    fn the_scrollbar_keeps_full_width_text_and_wide_character_tails_intact() {
        use super::{Modifier, Rect, Scrollbar};
        let body = Rect::new(0, 0, 8, 4);
        assert!(Scrollbar::layout(body, 8, (1, 4), 0, None).is_none());
        let mut term = Terminal::new(TestBackend::new(9, 4)).unwrap();
        term.draw(|f| {
            let buf = f.buffer_mut();
            buf[(7, 0)].set_symbol("A");
            buf[(6, 1)].set_symbol("界");
            buf[(6, 2)].set_symbol("好");
            buf[(7, 3)].set_symbol("Z");
            let bar = Scrollbar::layout(body, 9, (2, 4), 0, None).unwrap();
            assert_eq!(bar.length(), 2);
            bar.paint(f, super::Theme::default(), true);
        })
        .unwrap();
        let buf = term.backend().buffer();
        for (x, y, symbol) in [(7, 0, "A"), (6, 1, "界"), (6, 2, "好"), (7, 3, "Z")] {
            let cell = &buf[(x, y)];
            assert_eq!(cell.symbol(), symbol);
            assert!(!cell.modifier.contains(Modifier::UNDERLINED));
        }
        for y in [1, 2] {
            assert_eq!(buf[(7, y)].symbol(), " ");
            assert_eq!(buf[(8, y)].symbol(), "│");
        }
    }

    #[test]
    fn scrolling_cannot_change_the_document_length_or_overshoot_either_end() {
        let mut s = test_screen();
        for i in 0..38 {
            s.transcript.push_assistant(format!("row-{i:02}"));
        }
        s.busy = true;
        let mut term = draw(&s, 80, 24);
        let body = s.body_area.get();
        let h = usize::from(body.height);
        let x = body.right() + 1;
        let scrollbar = |term: &Terminal<TestBackend>| thumb(term, x, body.bottom());
        assert!(scrollbar(&term).is_empty());
        hover(&s, x, body.y);
        term.draw(|frame| s.draw(frame)).unwrap();
        let initial = scrollbar(&term);
        assert_eq!(initial.last(), Some(&(body.bottom() - 1)));
        assert!(initial.len() > 2);
        hover(&s, body.x, body.y);
        let mut expected = Vec::new();
        for i in 0..38 {
            if i > 0 {
                expected.push(String::new());
            }
            expected.push(format!("row-{i:02}"));
        }
        for step in 1..=80 {
            s.scroll_up(1);
            term.draw(|frame| s.draw(frame)).unwrap();
            assert_eq!(scrollbar(&term).len(), initial.len());
            let first = expected.len().saturating_sub(h + step);
            assert!(viewport(&s, &term)[0].contains(&expected[first]));
        }
        assert_eq!(scrollbar(&term).first(), Some(&body.y));
        s.scroll_down(1);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(viewport(&s, &term)[0].trim().is_empty());
        assert_eq!(scrollbar(&term).first(), Some(&(body.y + 1)));
        assert!(viewport(&s, &term)[1].contains("row-01"));
        s.scroll_to_top();
        term.draw(|frame| s.draw(frame)).unwrap();
        expected.push(String::new());
        for i in 38..90 {
            s.transcript.append_delta(&format!("row-{i:02}  \n"));
            expected.push(format!("row-{i:02}"));
        }
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(scrollbar(&term).len(), initial.len());
        assert!(viewport(&s, &term)[0].contains("row-00"));
        assert_eq!(s.new_lines.get(), 53);
        s.scroll_to_top();
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(scrollbar(&term).len(), initial.len());
        for page in 1..=expected.len().div_ceil(s.page_rows()) {
            s.scroll_down(s.page_rows());
            term.draw(|frame| s.draw(frame)).unwrap();
            let first = (page * s.page_rows()).min(expected.len() - h);
            for (i, row) in viewport(&s, &term).iter().enumerate() {
                assert!(row.contains(&expected[first + i]), "{page}/{i}: {row}");
            }
        }
        assert!(s.reading.get().is_none());
        assert_eq!(s.new_lines.get(), 0);
        assert!(scrollbar(&term).is_empty());
        hover(&s, x, body.y);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(scrollbar(&term).last(), Some(&(body.bottom() - 1)));
    }

    #[test]
    fn live_only_rows_survive_flush_and_a_new_reply_between_frames() {
        let mut s = test_screen();
        s.busy = true;
        for i in 0..50 {
            s.transcript.append_delta(&format!("live-{i:02}  \n"));
        }
        let mut term = draw(&s, 60, 16);
        s.scroll_up(7);
        term.draw(|frame| s.draw(frame)).unwrap();
        let height = usize::from(s.body_area.get().height);
        let before = viewport(&s, &term);
        assert!(before[height - 1].contains("live-42"));
        s.transcript.append_delta("live-50  \n");
        s.flush_streaming();
        s.transcript.append_delta("new reply");
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(&viewport(&s, &term)[..height], &before[..height]);
        assert_eq!(s.new_lines.get(), 3);
        s.scroll_to_entry(0);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(viewport(&s, &term)[0].contains("live-00"));
        assert!(viewport(&s, &term)[1].contains("live-01"));
        s.scroll_down(usize::MAX);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(viewport(&s, &term)[height - 1].contains("new reply"));
        assert!(s.reading.get().is_none());
    }

    #[test]
    fn folding_and_tail_search_fill_the_last_page_and_keep_failures_reachable() {
        let mut s = test_screen();
        for i in 0..24 {
            s.transcript.push_assistant(format!("history {i}"));
        }
        for i in 0..20 {
            let id = format!("t{i}");
            s.transcript
                .start_tool(&id, "read_file", format!("file{i}.rs"));
            s.transcript
                .finish_tool(&id, "read_file", i == 9, "result", None, 1);
        }
        s.transcript.push_assistant("last line");
        s.toggle_tools(24);
        let mut term = draw(&s, 80, 14);
        let height = usize::from(s.body_area.get().height);
        let expanded = viewport(&s, &term).join("\n");
        assert!(
            expanded.contains("file0.rs") && expanded.contains("file1.rs"),
            "{expanded}"
        );
        s.toggle_tools(24);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(s.reading.get().is_none());
        assert!(viewport(&s, &term)[height - 1].contains("last line"));
        s.scroll_to_top();
        term.draw(|frame| s.draw(frame)).unwrap();
        s.scroll_to_entry(44);
        term.draw(|frame| s.draw(frame)).unwrap();
        let tail = viewport(&s, &term);
        assert!(tail[0].contains("history"));
        assert!(tail[height - 1].contains("last line"));
        assert!(tail[height - 3].contains("file9.rs"));
        assert!(!tail.join("\n").contains("Ctrl+End"));
    }

    #[test]
    fn ultrawide_transcript_and_input_share_a_column_with_and_without_the_sidebar() {
        use ratatui::layout::Position;
        let mut s = test_screen();
        s.input.set_text("draft".into());
        let text = "界".repeat(500);
        for _ in 0..35 {
            s.transcript.push_assistant(&text);
        }
        s.transcript.append_delta(&text);
        let mut term = draw(&s, 270, 72);
        let area = s.body_area.get();
        assert_eq!((area.x, area.width), (3, 264));
        let rows = frame_rows(&term);
        let bottom = usize::from(area.bottom());
        // The last saved answer and the live one should have identical wrapping.
        let check_answers = |rows: &[String], width: u16| {
            let per_row = usize::from(width - 2) / 2;
            let count = text.chars().count().div_ceil(per_row);
            for end in [bottom, bottom - count - 1] {
                for (i, row) in rows[end - count..end].iter().enumerate() {
                    assert_eq!(row.find('界'), Some(usize::from(area.x + 2)));
                    let remaining = text.chars().count() - i * per_row;
                    assert_eq!(row.matches('界').count(), remaining.min(per_row));
                }
            }
        };
        check_answers(&rows, area.width);
        assert!(thumb(&term, area.right() + 1, area.bottom()).is_empty());
        hover(&s, area.right() + 1, area.y);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(
            thumb(&term, area.right() + 1, area.bottom()).last(),
            Some(&(area.bottom() - 1))
        );
        let y = rows.iter().position(|row| row.contains("draft")).unwrap() as u16;
        assert!(!s.click_input(Position::new(0, area.bottom() - 1)));
        assert!(s.click_input(Position::new(area.x, y)));
        assert_eq!(s.input.cursor, 0);
        assert!(!s.click_input(Position::new(area.right() + 1, y)));
        assert!(s.click_input(Position::new(area.right() - 1, y)));
        assert_eq!(s.input.cursor, 5);
        s.sidebar = true;
        s.jobs_running = 1;
        term.draw(|frame| s.draw(frame)).unwrap();
        let body = s.body_area.get();
        assert_eq!((body.x, body.width), (3, 225));
        assert_eq!(body.bottom(), area.bottom());
        assert!(s.click_input(Position::new(body.right() + 1, y)));
        assert!(s.click_input(Position::new(area.right() - 1, y)));
        assert!(!s.click_input(Position::new(area.right() + 1, y)));
        assert!(s.click_input(Position::new(body.right() - 1, y)));
        let rows = frame_rows(&term);
        check_answers(&rows, body.width);
        let (i, header) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains("Workspace"))
            .unwrap();
        let x = unicode_width::UnicodeWidthStr::width(header.split_once("Ctrl+B").unwrap().0);
        assert_eq!(
            s.composer_hits
                .borrow()
                .at(Position::new(x as u16, i as u16)),
            Some(super::Action::ctrl('b'))
        );
    }

    #[test]
    fn live_tool_output_counts_while_reading_without_moving_the_anchor() {
        let mut s = test_screen();
        seed_paragraphs(&mut s, 30);
        s.transcript.start_tool("a", "run_command", "check");
        s.update_command_output("a", 1, "first", "");
        let mut term = draw(&s, 80, 24);
        s.scroll_up(12);
        term.draw(|frame| s.draw(frame)).unwrap();
        let anchor = s.reading.get().unwrap().entry;
        s.update_command_output("a", 2, "first", "");
        assert_eq!(s.new_lines.get(), 0);
        s.update_command_output("a", 2, "first\nsecond", "error");
        s.update_command_output("a", 3, "first\nsecond", "error");
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(s.reading.get().unwrap().entry, anchor);
        assert_eq!(s.new_lines.get(), 2);
        s.scroll_to_bottom();
        s.update_command_output("a", 4, "third", "error");
        assert_eq!(s.new_lines.get(), 0);
    }

    #[test]
    fn flushing_the_stream_does_not_count_the_answer_twice() {
        let mut screen = test_screen();
        seed_paragraphs(&mut screen, 30);
        let mut term = draw(&screen, 80, 24);
        screen.scroll_up(12);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let anchor = screen.reading.get().expect("scrolled").entry;
        assert_eq!(screen.new_lines.get(), 0);

        for index in 0..8 {
            let delta = format!("第{index}段仍在生成的中文回答，内容继续。");
            screen.transcript.append_delta(&delta);
            term.draw(|frame| screen.draw(frame)).unwrap();
        }
        let streamed = screen.new_lines.get();
        assert!(streamed > 0, "streaming rows land below the anchor");

        assert!(screen.transcript.flush_streaming());
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(
            screen.new_lines.get(),
            streamed,
            "the flushed answer is not new output again"
        );
        assert_eq!(screen.reading.get().expect("still scrolled").entry, anchor);

        // The next frame has nothing left to count.
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.new_lines.get(), streamed);
    }

    #[test]
    fn a_stream_taller_than_the_body_follows_its_tail_and_reads_back() {
        let mut screen = test_screen();
        seed_paragraphs(&mut screen, 4);
        screen.transcript.push_user("count");
        let mut term = draw(&screen, 40, 12);
        let height = screen.body_area.get().height as usize;
        for index in 0..30 {
            let delta = format!("stream{index:02}\n\n");
            screen.transcript.append_delta(&delta);
        }
        term.draw(|frame| screen.draw(frame)).unwrap();
        let width = screen.body_width.get();
        let total = screen.transcript.live_rows(screen.theme, width).rows.len();
        assert!(total > height, "{total} stream rows in {height}");

        // The tail follows the newest rows of the live answer.
        let tail = frame_rows(&term).join("\n");
        assert!(tail.contains("stream29"), "{tail}");
        assert!(
            !tail.contains("stream00"),
            "tail starts at the top:\n{tail}"
        );
        assert_eq!(tail.matches("stream29").count(), 1, "{tail}");
        assert_eq!(screen.hit_owner.borrow().len(), height);
        assert!(
            screen
                .hit_owner
                .borrow()
                .iter()
                .all(|owner| *owner == screen.transcript.entries_len()),
            "live rows keep the streaming slot as their owner"
        );

        // One screen up reads earlier rows of the same answer.
        screen.scroll_up(height);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let earlier = frame_rows(&term).join("\n");
        assert!(
            earlier.matches("stream").count() > 0,
            "an earlier screen of the live answer:\n{earlier}"
        );
        assert!(!earlier.contains("stream29"), "{earlier}");
        let position = screen.reading.get().expect("inside the live answer");
        assert!(position.streaming);
        assert_eq!(position.offset, total - 2 * height);
        assert_eq!(screen.hit_owner.borrow().len(), height);

        // Crossing the top of the live text lands in the frozen history and
        // still fills the screen from both blocks.
        screen.scroll_up(total);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let above = frame_rows(&term).join("\n");
        assert!(!screen.reading.get().unwrap().streaming, "{above}");
        assert!(!above.contains("stream29"), "{above}");
        assert_eq!(screen.hit_owner.borrow().len(), height);

        // Scrolling back down returns to the live tail without duplicates.
        screen.scroll_down(total * 2);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let tail = frame_rows(&term).join("\n");
        assert!(tail.contains("stream29"), "{tail}");
        assert_eq!(tail.matches("stream29").count(), 1, "{tail}");
        assert!(screen.reading.get().is_none());
        assert_eq!(screen.new_lines.get(), 0);
        assert_eq!(screen.hit_owner.borrow().len(), height);
    }

    #[test]
    fn a_short_live_answer_scrolls_up_and_returns_to_the_tail_cleanly() {
        let mut screen = test_screen();
        seed_paragraphs(&mut screen, 10);
        let mut term = draw(&screen, 60, 16);
        let height = screen.body_area.get().height as usize;
        screen.transcript.append_delta("short answer");
        term.draw(|frame| screen.draw(frame)).unwrap();
        let streamed = screen
            .transcript
            .live_rows(screen.theme, screen.body_width.get())
            .rows
            .len();
        assert!(streamed < height, "{streamed} rows is not short");

        screen.scroll_up(1);
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.hit_owner.borrow().len(), height);
        assert!(!screen.reading.get().expect("scrolled").streaming);

        screen.scroll_down(1);
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(
            screen.hit_owner.borrow().len(),
            height,
            "the tail must not leave a blank row below the answer"
        );
        assert!(screen.reading.get().is_none());
        assert_eq!(screen.new_lines.get(), 0);
    }

    #[test]
    fn a_resize_keeps_the_reader_on_the_same_entry_without_new_output() {
        let mut screen = test_screen();
        seed_paragraphs(&mut screen, 60);
        let mut term = draw(&screen, 160, 24);
        screen.scroll_up(80);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let anchor = screen.reading.get().expect("scrolled").entry;
        assert_eq!(screen.new_lines.get(), 0);

        for width in [60u16, 80, 120, 160, 60] {
            let mut resized = draw(&screen, width, 24);
            let position = screen.reading.get().expect("still scrolled");
            assert_eq!(position.entry, anchor, "{width} columns");
            assert_eq!(screen.new_lines.get(), 0, "{width} columns is not output");
            assert!(
                position.offset < position.rows.max(1),
                "{width}: offset {} exceeds {} rows",
                position.offset,
                position.rows
            );
            // The anchor stays put on the next frame too.
            resized.draw(|frame| screen.draw(frame)).unwrap();
            assert_eq!(screen.reading.get().unwrap().entry, anchor);
            assert_eq!(screen.new_lines.get(), 0);
        }
    }

    #[test]
    fn changing_table_height_does_not_lose_the_next_section_or_inflate_output() {
        let mut screen = test_screen();
        let mut message = String::from(
            "Name | Project | Result | Notes | Reviewer | Date\n---|---|---|---|---|---\n",
        );
        for i in 0..30 {
            message.push_str(&format!(
                "Group {i} | 中文排版回归 | 成功 | 核对不同尺寸下的内容和输出 | Li | 2026-01-01\n"
            ));
        }
        message.push_str("\n## Anchor-23\n\n");
        message.push_str(&"This is a separate paragraph.\n\n".repeat(60));
        screen.transcript.push_user("Inspect the report");
        screen.transcript.push_assistant(message);
        let _ = draw(&screen, 160, 29);
        let width = screen.body_width.get();
        let row = screen
            .transcript
            .match_row(
                screen.theme,
                width,
                1,
                &crate::agent::session::catalog::Query::new("Anchor-23", false).unwrap(),
            )
            .unwrap();
        screen.position_row(1, row, 0);
        for (width, height) in [(160, 29), (60, 20), (120, 28), (80, 24), (160, 29)] {
            let term = draw(&screen, width, height);
            let lines = viewport(&screen, &term);
            assert!(
                lines.iter().take(3).any(|s| s.contains("Anchor-23")),
                "{width} {lines:?}"
            );
            assert_eq!(screen.new_lines.get(), 0);
        }
    }

    #[test]
    fn preview_density_keeps_the_reader_inside_the_same_entry() {
        let mut screen = test_screen();
        screen.transcript.push_user("read the module");
        screen
            .transcript
            .start_tool("t1", "read_file", "src/lib.rs");
        screen.transcript.finish_tool(
            "t1",
            "read_file",
            false,
            (1..=40)
                .map(|line| format!("{line}: a line of source that wraps at this width\n"))
                .collect::<String>(),
            None,
            12,
        );
        seed_paragraphs(&mut screen, 10);
        let mut term = draw(&screen, 80, 24);
        screen.scroll_to_entry(1);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let anchor = screen.reading.get().expect("scrolled").entry;
        assert_eq!(anchor, 1);
        assert_eq!(screen.new_lines.get(), 0);

        screen.transcript.set_details(true);
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.reading.get().unwrap().entry, anchor);
        assert_eq!(screen.new_lines.get(), 0, "density is not new output");
        screen.transcript.set_details(false);
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.reading.get().unwrap().entry, anchor);
        assert_eq!(screen.new_lines.get(), 0);
    }

    #[test]
    fn sidebar_toggles_keep_the_reader_and_never_recount_the_body() {
        let mut screen = test_screen();
        screen.sidebar = true;
        screen.transcript.push_user("patch it");
        screen
            .transcript
            .start_tool("t1", "apply_patch", "a/deep/module/src/context.rs");
        screen.transcript.finish_tool(
            "t1",
            "apply_patch",
            false,
            "ok",
            Some("@@ -1 +1 @@\n-old\n+new".into()),
            1,
        );
        seed_paragraphs(&mut screen, 40);
        let mut term = draw(&screen, 120, 24);
        assert!(frame_rows(&term).join("\n").contains("Workspace"));
        screen.scroll_up(20);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let anchor = screen.reading.get().expect("scrolled").entry;

        screen.sidebar = false;
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.reading.get().unwrap().entry, anchor);
        assert_eq!(screen.new_lines.get(), 0);
        assert!(!frame_rows(&term).join("\n").contains("Workspace"));

        screen.sidebar = true;
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.reading.get().unwrap().entry, anchor);
        assert_eq!(screen.new_lines.get(), 0);
    }

    #[test]
    fn sidebar_keeps_every_section_actionable_at_minimum_height() {
        use ratatui::layout::Position;
        use unicode_width::UnicodeWidthStr;

        use super::{Action, SidebarSection};

        let mut s = test_screen();
        s.sidebar = true;
        s.todos = (0..20)
            .map(|i| {
                let status = match i {
                    0..=15 => "completed",
                    16 => "in_progress",
                    _ => "pending",
                };
                (format!("step {i}"), status.into())
            })
            .collect();
        for i in 0..20 {
            let id = format!("id-{i}");
            s.transcript
                .start_tool(&id, "apply_patch", format!("file-{i}.rs"));
            s.transcript.finish_tool(
                &id,
                "apply_patch",
                false,
                "ok",
                Some("@@ -1 +1 @@\n-a\n+b".into()),
                1,
            );
        }
        s.jobs_running = 1;
        s.queue_paused = true;
        s.queued.push_back("first follow-up".into());
        s.queued.push_back("second follow-up".into());
        let mut term = draw(&s, 116, 15);
        let action = |term: &Terminal<TestBackend>, s: &super::Screen, label: &str| {
            let lines = frame_rows(term);
            let (y, x) = lines
                .iter()
                .enumerate()
                .find_map(|(y, line)| {
                    let x = line.find(label)?;
                    Some((y, line[..x].width()))
                })
                .unwrap_or_else(|| panic!("missing {label:?} in {lines:#?}"));
            s.composer_hits
                .borrow()
                .at(Position::new(x as u16, y as u16))
        };
        assert_eq!(s.body_area.get().y, 1);
        assert_eq!(s.body_area.get().height, 11);
        let text = frame_rows(&term).join("\n");
        assert_eq!(text.matches("16 / 20").count(), 1, "{text}");
        assert_eq!(text.matches("2 paused").count(), 1, "{text}");
        assert_eq!(action(&term, &s, "step 16"), Some(Action::Command("plan")));
        assert_eq!(
            action(&term, &s, "first follow-up"),
            Some(Action::Command("queue"))
        );
        assert_eq!(action(&term, &s, "Jobs"), Some(Action::Command("jobs")));
        assert_eq!(
            action(&term, &s, "Changes"),
            Some(Action::ToggleSidebarSection(SidebarSection::Changes))
        );
        s.sidebar_folds.toggle(SidebarSection::Plan);
        s.sidebar_folds.toggle(SidebarSection::Queue);
        term.draw(|frame| s.draw(frame)).unwrap();
        let folded = frame_rows(&term).join("\n");
        assert!(
            !folded.contains("step 16") && !folded.contains("first follow-up"),
            "{folded}"
        );
        assert!(
            folded.contains("2 paused") && folded.contains("1 running"),
            "{folded}"
        );
        assert_eq!(action(&term, &s, "Queue"), Some(Action::Command("queue")));
        assert_eq!(action(&term, &s, "Plan"), Some(Action::Command("plan")));
        s.sidebar_folds.toggle(SidebarSection::Queue);
        term.draw(|frame| s.draw(frame)).unwrap();
        let reopened = frame_rows(&term).join("\n");
        assert!(reopened.contains("first follow-up") && !reopened.contains("step 16"));
    }

    #[test]
    fn sidebar_restores_plan_and_queue_rails_when_hidden_or_resized() {
        let mut s = test_screen();
        s.sidebar = true;
        s.todos.push(("next action".into(), "pending".into()));
        let wide = draw(&s, 120, 24);
        assert!(frame_rows(&wide).join("\n").contains("Workspace"));
        s.queued.push_back("review me".into());
        for (sidebar, width, height) in [(true, 80, 24), (true, 120, 14), (false, 120, 24)] {
            s.sidebar = sidebar;
            let term = draw(&s, width, height);
            let rows = frame_rows(&term);
            assert!(!rows.join("\n").contains("Workspace"));
            assert!(rows[usize::from(s.body_area.get().y - 1)].contains("next action"));
            assert!(rows[usize::from(s.body_area.get().bottom())].contains("review me"));
            assert_eq!(rows.join("\n").matches("1 waiting").count(), 1);
        }
        s.sidebar = true;
        s.todos.clear();
        let wide = draw(&s, 120, 24);
        let text = frame_rows(&wide).join("\n");
        assert!(
            text.contains("Workspace") && text.contains("review me"),
            "{text}"
        );
        assert_eq!(text.matches("1 waiting").count(), 1, "{text}");
    }

    #[test]
    fn the_sidebar_yields_to_narrow_or_short_terminals() {
        let mut screen = test_screen();
        screen.sidebar = true;
        screen.transcript.push_user("patch it");
        screen
            .transcript
            .start_tool("t1", "apply_patch", "src/context.rs");
        screen.transcript.finish_tool(
            "t1",
            "apply_patch",
            false,
            "ok",
            Some("@@ -1 +1 @@\n-old\n+new".into()),
            1,
        );

        let wide = draw(&screen, 120, 24);
        assert!(frame_rows(&wide).join("\n").contains("Workspace"));
        for (width, height) in [(80u16, 24u16), (120, 14), (160, 13)] {
            let term = draw(&screen, width, height);
            assert!(
                !frame_rows(&term).join("\n").contains("Workspace"),
                "{width}x{height} must stay single-column"
            );
        }
        let tall = draw(&screen, 120, 30);
        assert!(frame_rows(&tall).join("\n").contains("Workspace"));

        assert_eq!(sidebar_width(120), 30);
        assert_eq!(sidebar_width(160), 36, "wide terminals cap the sidebar");
        assert_eq!(sidebar_width(116), 30);
    }
}
