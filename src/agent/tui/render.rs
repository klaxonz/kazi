use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::composer::ComposerAction as Action;
use super::overlay;
use super::theme::{Theme, ThemeName};
use super::transcript::{clip_spans, Anchor};
use super::{clip, CommandHit, ReadingPosition, Screen};

mod sidebar;
pub(super) use sidebar::{SidebarFolds, SidebarSection};

pub(super) const QUEUE_DOCK_MIN_HEIGHT: u16 = 9;

/// The sidebar needs a terminal wide enough to keep a readable conversation
/// column beside it (design doc: >= 116 columns) and a workspace tall enough
/// that the conversation is not a two-row slit. Height loses the sidebar first;
/// width and height are checked separately so a short-but-wide terminal and a
/// narrow-but-tall one both stay single-column.
const SIDEBAR_MIN_WIDTH: u16 = 116;
const SIDEBAR_MIN_AREA_HEIGHT: u16 = 15;
const SIDEBAR_MIN_MAIN_HEIGHT: u16 = 10;
const SIDEBAR_MIN_COLUMNS: u16 = 28;
const SIDEBAR_MAX_COLUMNS: u16 = 36;
/// Conversation columns always kept when the sidebar appears.
const BODY_MIN_COLUMNS: u16 = 76;

/// Sidebar columns for a terminal width. Wide terminals converge on 36 so the
/// conversation keeps growing instead of the sidebar eating every new column.
fn sidebar_width(terminal_width: u16) -> u16 {
    (terminal_width / 4).clamp(SIDEBAR_MIN_COLUMNS, SIDEBAR_MAX_COLUMNS)
}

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
        // Source replaces the conversation until Esc. Skip the hidden
        // transcript entirely, including its click targets and scroll state.
        if let Some(overlay::Overlay::Output(view)) = &self.overlay {
            if view.is_page() && !self.has_approval() {
                view.draw(
                    f,
                    area,
                    self.theme,
                    0,
                    view.shortcuts(),
                    self.feedback_text(),
                );
                return;
            }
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
        let bordered_input = area.height >= 9 && area.width >= 20;
        let min_input_rows = 2 + u16::from(bordered_input);
        let (mut input_rows, draft) = if let Some(view) = &approval {
            (overlay::approval_height(area, view), None)
        } else {
            let draft = self.draft(area.width, bordered_input);
            (draft.height(), Some(draft))
        };
        // The sidebar replaces both single-column rails. Measure against the
        // resulting layout so a queue at the height threshold cannot make it
        // oscillate or force another row off the transcript.
        let sidebar_room = self.sidebar
            && area.width >= SIDEBAR_MIN_WIDTH
            && area.height >= SIDEBAR_MIN_AREA_HEIGHT
            && area.height.saturating_sub(input_rows) >= SIDEBAR_MIN_MAIN_HEIGHT
            && area.width.saturating_sub(sidebar_width(area.width)) >= BODY_MIN_COLUMNS;
        let files = if sidebar_room {
            self.transcript.touched_files()
        } else {
            Vec::new()
        };
        let show_sidebar = sidebar_room
            && (!self.todos.is_empty()
                || !files.is_empty()
                || self.jobs_running > 0
                || !self.queued.is_empty());
        let plan_rows = u16::from(!show_sidebar && !self.todos.is_empty());
        let queue_rows = u16::from(
            !show_sidebar && !self.queued.is_empty() && area.height >= QUEUE_DOCK_MIN_HEIGHT,
        );
        input_rows = input_rows.min(
            area.height
                .saturating_sub(plan_rows + queue_rows + 1)
                .max(min_input_rows),
        );
        let [main_area, queue, input] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(queue_rows),
            Constraint::Length(input_rows),
        ])
        .areas(area);
        let (workspace, sidebar_area) = if show_sidebar {
            let [ws, sb] = Layout::horizontal([
                Constraint::Min(BODY_MIN_COLUMNS),
                Constraint::Length(sidebar_width(area.width)),
            ])
            .areas(main_area);
            (ws, Some(sb))
        } else {
            (main_area, None)
        };
        let [plan, body] =
            Layout::vertical([Constraint::Length(plan_rows), Constraint::Min(1)]).areas(workspace);

        self.draw_plan(f, plan);
        self.draw_body(f, body);
        self.draw_queue_dock(f, queue);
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

    /// Keep queued follow-ups visible at the boundary between the transcript
    /// and composer. The full queue remains in `/queue`, while this one-line
    /// dock answers what will run next.
    fn draw_queue_dock(&self, f: &mut Frame, area: Rect) {
        if area.height == 0 || self.queued.is_empty() {
            return;
        }
        let theme = self.theme;
        let width = usize::from(area.width);
        let ascii = theme.glyphs.prompt == ">";
        let marker = if ascii { "->" } else { "↳" };
        let state = if self.queue_paused {
            "paused"
        } else {
            "queued"
        };
        let count = format!("{} {state}", self.queued.len());
        let right = "/queue";
        let mut spans = vec![
            Span::styled(
                format!(" {marker} "),
                Style::default().fg(if self.queue_paused {
                    theme.warn
                } else {
                    theme.accent
                }),
            ),
            Span::styled(count, Style::default().fg(theme.dim)),
        ];
        if let Some(item) = self.queued.front() {
            let clean = super::theme::sanitize_terminal(&item.text).replace('\n', " ");
            let used = spans_width(&spans);
            let room = width.saturating_sub(used + right.width() + 5);
            if room >= 4 {
                spans.push(Span::styled("  · ", Style::default().fg(theme.border)));
                spans.push(Span::styled(clip(&clean, room), theme.body()));
            }
        }
        let used = spans_width(&spans);
        if used + right.width() + 2 <= width {
            spans.push(Span::raw(" ".repeat(width - used - right.width() - 1)));
            spans.push(Span::styled(
                right,
                theme.key_style().add_modifier(Modifier::UNDERLINED),
            ));
        }
        self.composer_hits
            .borrow_mut()
            .add(area, Action::Command("queue"));
        f.render_widget(
            Paragraph::new(Line::from(clip_spans(spans, width)))
                .style(Style::default().bg(theme.header_bg)),
            area,
        );
    }

    fn draw_body(&self, f: &mut Frame, area: Rect) {
        let theme = self.theme;
        let [main, bar] =
            Layout::horizontal([Constraint::Min(10), Constraint::Length(1)]).areas(area);
        let width = main.width.max(10);
        self.body_width.set(width);
        if self.transcript.is_empty() && !self.busy {
            self.body_area.set(area);
            self.hit_owner.borrow_mut().clear();
            self.group_headers.borrow_mut().clear();
            self.scroll_to_bottom();
            self.draw_welcome(f, area);
            return;
        }
        let height = usize::from(main.height);
        if height == 0 {
            return;
        }
        let live = self.transcript.live_rows(theme, width);
        let stream = &live.rows;
        let entries = self.transcript.entries_len();
        let tail = if stream.len() >= height {
            (entries, stream.len() - height)
        } else {
            self.transcript
                .anchor_from_bottom(theme, width, height - stream.len())
        };
        let prior = self.reading.get();
        let anchor = prior.map_or(tail, |pos| self.restore_position(pos, width, stream.len()));
        let delta = self.pending_scroll.replace(0);
        // Clamp both before and after movement. A shorter block (e.g. a
        // finished tool or a folded run) must not leave a partially empty page.
        let top = self
            .transcript
            .shift_anchor(theme, width, anchor.min(tail), delta)
            .min(tail);
        let mut window = self.transcript.viewport(theme, width, top, height);
        *self.group_headers.borrow_mut() = std::mem::take(&mut window.group_headers);
        let (above, range) = self.transcript.scroll_coordinates(theme, width, top, tail);
        let paused = top < tail;
        let pinned = prior.filter(|p| {
            self.busy
                && paused
                && p.width == width
                && p.height == height
                && p.details == self.transcript.details()
        });
        let thumb = draw_scrollbar(f, bar, theme, above, range, pinned.map_or(0, |p| p.thumb));
        if paused {
            self.reading.set(Some(ReadingPosition {
                entry: top.0,
                offset: top.1,
                rows: self.block_rows(width, top.0, stream.len()),
                width,
                ascii: theme.glyphs.prompt == ">",
                details: self.transcript.details(),
                streaming: top.0 == entries,
                stream_rows: stream.len(),
                stream_bytes: self.transcript.streaming().len(),
                entries,
                appended: self.transcript.appended(),
                height,
                thumb,
            }));
        } else {
            self.scroll_to_bottom();
        }
        let frozen = window.lines.len();
        let start = if top.0 == entries { top.1 } else { 0 };
        let fixed_hits = window.actions.iter().map(|a| (a.row, &a.hits));
        let live_hits = live.actions.iter().filter_map(|a| {
            let row = frozen + a.row.checked_sub(start)?;
            (row < height).then_some((row, &a.hits))
        });
        for (row, actions) in fixed_hits.chain(live_hits) {
            let mut hits = self.composer_hits.borrow_mut();
            for &(offset, width, action) in actions {
                if !self.busy
                    || matches!(
                        action,
                        Action::FailureDetails(_) | Action::Result(_) | Action::Code { .. }
                    )
                {
                    hits.add(
                        Rect::new(main.x + offset, main.y + row as u16, width, 1),
                        action,
                    );
                }
            }
        }

        let highlight = self.highlight.get();
        let focus = if self.browse.get() {
            self.focus.get()
        } else {
            None
        };
        for (line, &owner) in window.lines.iter_mut().zip(&window.owner) {
            if highlight.is_some() && highlight == Some(owner) {
                line.style = line.style.patch(theme.selection());
            }
            if focus.is_some() && focus == Some(owner) {
                line.style = line.style.patch(focus_style(theme));
                if let Some(first) = line.spans.first_mut().filter(|span| span.content == " ") {
                    *first = Span::styled(theme.glyphs.user_bar, Style::default().fg(theme.accent));
                }
            }
        }
        f.render_widget(Paragraph::new(window.lines), main);
        for (i, line) in stream.iter().skip(start).take(height - frozen).enumerate() {
            let y = main.y + (frozen + i) as u16;
            let row = Rect {
                y,
                height: 1,
                ..main
            };
            f.render_widget(line, row);
            if highlight == Some(entries) {
                f.buffer_mut().set_style(row, theme.selection());
            }
            window.owner.push(entries);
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
            || pos.details != t.details();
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
        let entry = t.visible_owner(id.saturating_sub(base).min(entries));
        let rows = self.block_rows(width, entry, live);
        let offset = if id < base {
            0
        } else if changed && pos.rows != rows {
            pos.offset.saturating_mul(rows) / pos.rows
        } else {
            pos.offset
        };
        (entry, offset.min(rows - 1))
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

/// Round the thumb length once, then slide that fixed interval. Rounding
/// both endpoints independently makes it pulse by a cell on each scroll.
fn draw_scrollbar(
    f: &mut Frame,
    bar: Rect,
    theme: Theme,
    above: usize,
    range: usize,
    pinned: usize,
) -> usize {
    let height = usize::from(bar.height);
    if range == 0 || height < 2 || bar.width == 0 {
        return 0;
    }
    let total = range + height;
    let thumb = if pinned > 0 {
        pinned
    } else {
        ((height * height + total / 2) / total)
            .max(2)
            .min(height - 1)
    };
    let start = ((height - thumb) * above.min(range) + range / 2) / range;
    let handle = if theme.glyphs.prompt == ">" {
        "#"
    } else {
        "▐"
    };
    for (i, y) in (bar.y..bar.bottom()).enumerate() {
        let (symbol, color) = if (start..start + thumb).contains(&i) {
            (handle, theme.accent)
        } else {
            (theme.glyphs.vbar, theme.border)
        };
        f.buffer_mut()[(bar.x, y)].set_symbol(symbol).set_fg(color);
    }
    thumb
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
    use super::sidebar_width;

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

    fn thumb(term: &Terminal<TestBackend>, x: u16, height: u16) -> Vec<u16> {
        (0..height)
            .filter(|&y| matches!(term.backend().buffer()[(x, y)].symbol(), "▐" | "#"))
            .collect()
    }

    #[test]
    fn scrolling_cannot_change_the_document_length_or_overshoot_either_end() {
        let mut s = test_screen();
        for i in 0..38 {
            s.transcript.push_assistant(format!("row-{i:02}"));
        }
        s.busy = true;
        let mut term = draw(&s, 80, 24);
        let h = s.body_area.get().height;
        let initial = thumb(&term, 79, h);
        assert_eq!(initial.last(), Some(&(h - 1)));
        assert!(initial.len() > 2);
        for step in 1..=80 {
            s.scroll_up(1);
            term.draw(|frame| s.draw(frame)).unwrap();
            assert_eq!(thumb(&term, 79, h).len(), initial.len());
            let first = 38usize.saturating_sub(h as usize + step);
            assert!(frame_rows(&term)[0].contains(&format!("row-{first:02}")));
        }
        assert_eq!(thumb(&term, 79, h).first(), Some(&0));
        s.scroll_down(1);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(frame_rows(&term)[0].contains("row-01"));
        s.scroll_to_top();
        term.draw(|frame| s.draw(frame)).unwrap();
        for i in 38..90 {
            s.transcript.append_delta(&format!("row-{i:02}  \n"));
        }
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(thumb(&term, 79, h).len(), initial.len());
        assert!(frame_rows(&term)[0].contains("row-00"));
        assert_eq!(s.new_lines.get(), 52);
        s.scroll_to_top();
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(thumb(&term, 79, h).len(), initial.len());
        for page in 1..=5 {
            s.scroll_down(s.page_rows());
            term.draw(|frame| s.draw(frame)).unwrap();
            let first = (page * s.page_rows()).min(90 - h as usize);
            for (i, row) in frame_rows(&term).iter().take(h as usize).enumerate() {
                assert!(
                    row.contains(&format!("row-{:02}", first + i)),
                    "{page}/{i}: {row}"
                );
            }
        }
        assert!(s.reading.get().is_none());
        assert_eq!(s.new_lines.get(), 0);
        assert_eq!(thumb(&term, 79, h).last(), Some(&(h - 1)));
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
        let before = frame_rows(&term);
        assert!(before[height - 1].contains("live-42"));
        s.transcript.append_delta("live-50  \n");
        s.flush_streaming();
        s.transcript.append_delta("new reply");
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(&frame_rows(&term)[..height], &before[..height]);
        assert_eq!(s.new_lines.get(), 2);
        s.scroll_to_entry(0);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(frame_rows(&term)[0].contains("live-00"));
        s.scroll_down(usize::MAX);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(frame_rows(&term)[height - 1].contains("new reply"));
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
        assert!(frame_rows(&term)[1].starts_with("   "));
        s.toggle_tools(24);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert!(s.reading.get().is_none());
        assert!(frame_rows(&term)[height - 1].contains("last line"));
        s.scroll_to_top();
        term.draw(|frame| s.draw(frame)).unwrap();
        s.scroll_to_entry(44);
        term.draw(|frame| s.draw(frame)).unwrap();
        let tail = frame_rows(&term);
        assert!(tail[0].contains("history"));
        assert!(tail[height - 1].contains("last line"));
        assert!(tail[height - 3].contains("file9.rs"));
        assert!(!tail.join("\n").contains("Ctrl+End"));
    }

    #[test]
    fn ultrawide_transcript_and_input_use_both_edges_and_yield_only_to_the_sidebar() {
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
        assert_eq!((area.x, area.right()), (0, 269));
        let rows = frame_rows(&term);
        let height = usize::from(area.height);
        assert!(rows[height - 4].starts_with(" ◆ 界"));
        assert_eq!(rows[height - 4].matches('界').count(), 133);
        assert_eq!(rows[height - 8].matches('界').count(), 133);
        assert_eq!(
            thumb(&term, area.right(), area.height).last(),
            Some(&(area.height - 1))
        );
        assert!(s.click_input(Position::new(1, 70)));
        assert_eq!(s.input.cursor, 0);
        assert!(s.click_input(Position::new(268, 70)));
        assert_eq!(s.input.cursor, 5);
        s.sidebar = true;
        s.jobs_running = 1;
        term.draw(|frame| s.draw(frame)).unwrap();
        let body = s.body_area.get();
        assert_eq!((body.x, body.right()), (0, 270 - sidebar_width(270) - 1));
        assert!(frame_rows(&term).join("\n").contains("workspace"));
        assert!(s.click_input(Position::new(268, 70)));
        assert_eq!(
            s.composer_hits.borrow().at(Position::new(268, 0)),
            Some(super::Action::ctrl('b'))
        );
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
        assert!(frame_rows(&term).join("\n").contains("workspace"));
        screen.scroll_up(20);
        term.draw(|frame| screen.draw(frame)).unwrap();
        let anchor = screen.reading.get().expect("scrolled").entry;

        screen.sidebar = false;
        term.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.reading.get().unwrap().entry, anchor);
        assert_eq!(screen.new_lines.get(), 0);
        assert!(!frame_rows(&term).join("\n").contains("workspace"));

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
        assert_eq!(s.body_area.get().y, 0);
        assert_eq!(s.body_area.get().height, 12);
        let text = frame_rows(&term).join("\n");
        assert_eq!(text.matches("plan 16/20").count(), 1, "{text}");
        assert_eq!(text.matches("2 paused").count(), 1, "{text}");
        assert_eq!(action(&term, &s, "step 16"), Some(Action::Command("plan")));
        assert_eq!(
            action(&term, &s, "first follow-up"),
            Some(Action::Command("queue"))
        );
        assert_eq!(action(&term, &s, "/jobs"), Some(Action::Command("jobs")));
        assert_eq!(
            action(&term, &s, "Changes (20)"),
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
        assert_eq!(action(&term, &s, "/queue"), Some(Action::Command("queue")));
        assert_eq!(action(&term, &s, "/plan"), Some(Action::Command("plan")));
        s.sidebar_folds.toggle(SidebarSection::Queue);
        term.draw(|frame| s.draw(frame)).unwrap();
        let reopened = frame_rows(&term).join("\n");
        assert!(reopened.contains("first follow-up") && !reopened.contains("step 16"));
    }

    #[test]
    fn sidebar_restores_plan_and_queue_rails_when_hidden_or_resized() {
        let mut s = test_screen();
        s.todos.push(("next action".into(), "pending".into()));
        let wide = draw(&s, 120, 24);
        assert!(frame_rows(&wide).join("\n").contains("workspace"));
        s.queued.push_back("review me".into());
        for (sidebar, width, height) in [(true, 80, 24), (true, 120, 14), (false, 120, 24)] {
            s.sidebar = sidebar;
            let term = draw(&s, width, height);
            let rows = frame_rows(&term);
            assert!(!rows.join("\n").contains("workspace"));
            assert!(rows[0].contains("next action"));
            assert!(rows[usize::from(height - 4)].contains("review me"));
            assert_eq!(rows.join("\n").matches("1 queued").count(), 1);
        }
        s.sidebar = true;
        s.todos.clear();
        let wide = draw(&s, 120, 24);
        let text = frame_rows(&wide).join("\n");
        assert!(
            text.contains("workspace") && text.contains("review me"),
            "{text}"
        );
        assert_eq!(text.matches("1 queued").count(), 1, "{text}");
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
        assert!(frame_rows(&wide).join("\n").contains("workspace"));
        for (width, height) in [(80u16, 24u16), (120, 14), (160, 13)] {
            let term = draw(&screen, width, height);
            assert!(
                !frame_rows(&term).join("\n").contains("workspace"),
                "{width}x{height} must stay single-column"
            );
        }
        let tall = draw(&screen, 120, 30);
        assert!(frame_rows(&tall).join("\n").contains("workspace"));

        assert_eq!(sidebar_width(120), 30);
        assert_eq!(sidebar_width(160), 36, "wide terminals cap the sidebar");
        assert_eq!(sidebar_width(116), 29);
    }
}
