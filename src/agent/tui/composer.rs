use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::render::short_model;
use super::ui;
use super::Screen;
use crate::tools::PermissionMode;

/// Keep the stop target still while the answer or tool animates.
fn stop_mark(theme: super::Theme) -> Line<'static> {
    Line::styled(theme.glyph("■", "[x]"), theme.key_style())
}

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
    OriginalQuestion(usize),
    Stop,
    Result(usize),
    SearchFile(usize, usize),
    CommandLog(u64, usize),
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

    #[cfg(test)]
    pub(super) fn ctrl(letter: char) -> Self {
        Self::Key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL))
    }
}

pub(super) type ComposerHits = ui::Targets<ComposerAction>;

/// A dial marks the selected native reasoning level.
/// Unknown custom values keep their name instead of guessing a level.
pub(super) fn effort_dial(value: &str) -> Option<&'static str> {
    match value {
        "default" => Some("◎"),
        "off" | "none" => Some("○"),
        "minimal" => Some("◌"),
        "low" => Some("◔"),
        "medium" => Some("◐"),
        "high" => Some("◕"),
        "xhigh" | "max" => Some("●"),
        _ => None,
    }
}

struct Location {
    directory: Line<'static>,
    branch: Option<Line<'static>>,
}

impl Location {
    fn width(&self) -> usize {
        self.directory.width() + self.branch.as_ref().map_or(0, |b| b.width() + 2)
    }

    fn draw(self, bar: &mut ui::ActionRow<'_, '_, ComposerAction>, right: bool, active: bool) {
        let area = bar.area;
        let bg = bar.frame.buffer_mut()[(area.x, area.y)].bg;
        let action = active.then_some(ComposerAction::Directory);
        if right {
            if let Some(branch) = self.branch {
                bar.place(branch, None, true);
            }
            bar.place(self.directory, action, true);
        } else {
            bar.place(self.directory, action, false);
            if let Some(branch) = self.branch {
                bar.gap(2);
                bar.place(branch, None, false);
            }
        }
        // Ratatui resets the continuation cells of the folder glyph and
        // wide path characters. Keep the original surface across both cells.
        let x = if right { bar.area.right() } else { area.x };
        let drawn = Rect::new(x, area.y, area.width - bar.area.width, 1);
        bar.frame
            .buffer_mut()
            .set_style(drawn, Style::default().bg(bg));
    }
}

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
    below: usize,
    text_offset: usize,
    /// End of the visible draft, including completion text and caret room.
    free: Rect,
}

pub(super) struct Draft {
    rows: Vec<String>,
    caret_row: usize,
    caret_col: usize,
    budget: usize,
    with_status: bool,
    expanded: bool,
}

impl Draft {
    pub(super) fn height(&self) -> u16 {
        let limit = if self.expanded {
            usize::from(u16::MAX - 1)
        } else {
            6
        };
        self.rows.len().min(limit) as u16 + u16::from(self.with_status)
    }
}

impl Screen {
    pub(super) fn bound_key(&self, id: &str) -> ComposerAction {
        ComposerAction::Key(self.keymap.key_for(id).expect("registered chat shortcut"))
    }

    pub(super) fn draft(&self, width: u16, with_status: bool) -> Draft {
        // Reserve a caret cell even at the end of a full-width CJK row.
        let padding = if with_status { 6 } else { 0 };
        let budget = usize::from(width).saturating_sub(padding + 1).max(1);
        let (rows, caret_row, caret_col) = self.input.visual_rows(budget);
        Draft {
            rows,
            caret_row,
            caret_col,
            budget,
            with_status,
            expanded: self.input.expanded,
        }
    }

    pub(super) fn input_budget(&self) -> usize {
        self.input_hit.get().map_or(usize::MAX, |hit| hit.budget)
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

    /// Tell the header whether the editor already shows the project.
    pub(super) fn draw_input(&self, f: &mut Frame, area: Rect, draft: Draft, pinned: bool) -> bool {
        if area.is_empty() {
            return false;
        }
        let theme = self.theme;
        if self.overlay.as_ref().is_some_and(super::Overlay::is_docked) {
            // Use the original draft, never the query, while the menu has focus.
            ui::surface(f, area, theme, ui::Role::Field);
            let content = ui::inset(area, 2);
            if self.input.text.is_empty() {
                return false;
            }
            let raw = super::theme::sanitize_terminal(&self.input.text)
                .replace('\n', theme.glyph(" ↵ ", " / "));
            let preview = ui::fit(
                &raw,
                usize::from(content.width.saturating_sub(7)),
                theme.glyphs.ellipsis,
            );
            let line = Line::from(vec![
                Span::styled("Draft  ", Style::default().fg(theme.faint)),
                Span::styled(preview, Style::default().fg(theme.dim)),
            ]);
            let row = ui::row(content, 0);
            f.render_widget(line, row);
            self.composer_hits
                .borrow_mut()
                .add(row, ComposerAction::key(KeyCode::Esc));
            return false;
        }
        let browse = self.browse.get() || self.overlay.is_some();
        let status = draft.with_status && area.height >= 2;
        let (edge, body) = ui::layout::split(area, u16::from(status));
        let inset = if draft.with_status { 3 } else { 0 };
        let mut shows_location = false;
        if status {
            // Keep only the two ends of the frame. The intervening space
            // belongs to the settings, the meter and the draft itself.
            let ink = Style::default().fg(if browse {
                theme.border
            } else {
                theme.border_active
            });
            let last = area.height - 1;
            for (i, left, right) in [
                (0, theme.glyph("╭─", "+-"), theme.glyph("─╮", "-+")),
                (last, theme.glyph("╰─", "+-"), theme.glyph("─╯", "-+")),
            ] {
                f.render_widget(Line::styled(left, ink), ui::row(area, i));
                f.render_widget(Line::styled(right, ink).right_aligned(), ui::row(area, i));
            }
            if last > 1 {
                for i in 1..last {
                    let side = theme.glyph("│", "|");
                    f.render_widget(Line::styled(side, ink), ui::row(area, i));
                    f.render_widget(Line::styled(side, ink).right_aligned(), ui::row(area, i));
                }
            }
            shows_location = self.draw_metadata(f, ui::inset(edge, inset), pinned);
        }
        let text_offset = usize::from(inset);
        let first = draft
            .caret_row
            .saturating_sub(usize::from(body.height.saturating_sub(1)));
        let mut lines = Vec::with_capacity(usize::from(body.height));
        let mut ghost = (!browse).then(|| self.ghost_completion()).flatten();
        for (index, text) in draft
            .rows
            .iter()
            .enumerate()
            .skip(first)
            .take(usize::from(body.height))
        {
            let mut line = Line::from(text.as_str());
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
        let lines_end = lines.last().map_or(0, Line::width);
        f.render_widget(
            Paragraph::new(lines).style(Style::default().fg(if self.overlay.is_some() {
                theme.dim
            } else {
                theme.text
            })),
            ui::inset(body, inset),
        );
        // Leave a caret cell and two clear columns before any action. The
        // draft always wraps at the same width, including when a task ends.
        let free = if status && !browse {
            let end = body.right() - inset;
            let room = draft.budget.saturating_sub(lines_end + 2) as u16;
            Rect::new(end - room, body.bottom() - 1, room, 1)
        } else {
            Rect::default()
        };
        self.input_hit.set(Some(InputHit {
            area: body,
            budget: draft.budget,
            first,
            below: draft
                .rows
                .len()
                .saturating_sub(first + usize::from(body.height)),
            text_offset,
            free,
        }));
        if !browse && !self.btw.editing() {
            f.set_cursor_position(Position::new(
                (body.x + (text_offset + draft.caret_col) as u16).min(body.right() - 1),
                body.y + (draft.caret_row - first) as u16,
            ));
        }
        shows_location
    }

    pub(super) fn blocked_command(&self) -> Option<&str> {
        let verb = self.input.text.split_whitespace().next()?;
        (self.busy && self.input.is_command() && !crate::agent::console::works_while_busy(verb))
            .then_some(verb)
    }

    pub(super) fn has_generated_name(&self) -> bool {
        self.session_name
            .strip_prefix("chat-")
            .is_some_and(|id| id.len() == 8 && id.bytes().all(|c| c.is_ascii_hexdigit()))
    }

    /// The header carries persistent location and navigation. The editor
    /// status line is reserved for the current operation and model.
    pub(super) fn draw_session_heading(
        &self,
        f: &mut Frame,
        area: Rect,
        home: bool,
        location_in_editor: bool,
    ) {
        use ComposerAction as Action;
        if area.is_empty() {
            return;
        }
        let t = self.theme;
        let mut hits = self.composer_hits.borrow_mut();
        let mut bar = ui::ActionRow::new(f, area, t, &mut hits);
        let page = self.overlay.is_some();
        if !self.has_approval()
            && area.width >= 32
            && self
                .overlay
                .as_ref()
                .is_none_or(super::Overlay::can_toggle_keys)
        {
            let ink = if page && self.menu_keys {
                t.key_style()
            } else {
                Style::default().fg(t.dim)
            };
            bar.place(
                Line::styled("F1", ink),
                Some(Action::key(KeyCode::F(1))),
                true,
            );
            if home && area.width >= 60 {
                bar.place(
                    Line::styled("Settings", Style::default().fg(t.dim)),
                    Some(self.bound_key("chat.settings")),
                    true,
                );
            }
        }
        bar.gap(2);
        let clean = |s: &str| super::theme::sanitize_terminal(s).replace('\n', " ");
        let title = if let Some(name) = &self.state.title {
            clean(name)
        } else if self.has_generated_name() || self.session_name.is_empty() {
            if home {
                "New session".into()
            } else {
                "Session".into()
            }
        } else {
            clean(&self.session_name)
        };
        let tag = (!home || self.workspace.multiple()) && area.width >= 40;
        let dashboard = Action::key(KeyCode::F(11));
        if tag {
            bar.place(
                Line::from(ui::tag(t, "K", t.accent)),
                Some(dashboard.clone()),
                false,
            );
        }
        if self.workspace.multiple() {
            let label = self.workspace.counts(area.width);
            bar.place(
                Line::styled(label, Style::default().fg(t.dim)),
                Some(dashboard),
                false,
            );
        }
        if !page && !self.has_approval() {
            if let Some(progress) = self.goal_heading(bar.room(true)) {
                bar.place(progress, Some(Action::Command("goal")), true);
            }
        }
        let fields = &self.reading_prefs.fields;
        let show_location = (fields.project && !self.cwd.is_empty())
            || (fields.branch && self.git_branch.is_some());
        let title_width = if location_in_editor || !show_location {
            bar.room(false)
        } else {
            bar.room(false) / 2
        };
        bar.place(
            Line::styled(
                ui::fit(&title, title_width, t.glyphs.ellipsis),
                t.body().add_modifier(Modifier::BOLD),
            ),
            (!page).then(|| self.bound_key("chat.sessions")),
            false,
        );
        if !location_in_editor {
            if let Some(place) = self.location(bar.room(!home), false) {
                place.draw(&mut bar, !home, !page);
            }
        }
    }

    /// Keep the folder and branch together. If the editor would hide the
    /// project name, the header can give the pair its own width instead.
    fn location(&self, room: usize, inline: bool) -> Option<Location> {
        let t = self.theme;
        let clean = |s: &str| super::theme::sanitize_terminal(s).replace('\n', " ");
        let fields = &self.reading_prefs.fields;
        let path = if !fields.project {
            String::new()
        } else if self.workspace.project.is_empty() {
            clean(super::project_label::leaf(&self.cwd))
        } else {
            clean(&self.workspace.project)
        };
        if room == 0 {
            return None;
        }
        let accent = Style::default().fg(t.accent);
        let dim = Style::default().fg(t.dim);
        let folder = if inline || room >= 12 {
            t.glyph("📁 ", "")
        } else {
            ""
        };
        let mark = t.glyph("⑂ ", "git ");
        let branch = self
            .git_branch
            .as_deref()
            .filter(|_| fields.branch)
            .map(clean)
            .filter(|b| !b.is_empty());
        if path.is_empty() {
            let branch = branch?;
            let available = room.saturating_sub(mark.width());
            if available == 0 || inline && available < branch.width().min(10) {
                return None;
            }
            return Some(Location {
                directory: Line::from(vec![
                    Span::styled(mark, accent),
                    Span::styled(
                        ui::clip_middle(&branch, available.min(30), t.glyphs.ellipsis),
                        dim,
                    ),
                ]),
                branch: None,
            });
        }
        let min_path = path.width().min(24);
        let min_branch = branch
            .as_ref()
            .map_or(0, |b| 2 + mark.width() + b.width().min(10));
        if inline && room < folder.width() + min_path + min_branch {
            return None;
        }
        let branch = branch
            .filter(|_| inline || room >= folder.width() + min_path.min(8) + min_branch)
            .map(|b| {
                let budget = room.saturating_sub(folder.width() + 2 + mark.width());
                let available = if inline {
                    budget.saturating_sub(min_path)
                } else {
                    (budget / 2).max(budget.saturating_sub(min_path))
                };
                Line::from(vec![
                    Span::styled(mark, accent),
                    Span::styled(
                        ui::clip_middle(&b, available.min(30), t.glyphs.ellipsis),
                        dim,
                    ),
                ])
            });
        let reserve = branch.as_ref().map_or(0, |b| b.width() + 2);
        let budget = room.saturating_sub(folder.width() + reserve).min(60);
        let path = ui::clip_middle(&path, budget, t.glyphs.ellipsis);
        let start = path.rfind(std::path::is_separator).map_or(0, |i| i + 1);
        let mut directory = Line::from(Span::styled(folder, accent));
        if start > 0 {
            directory.push_span(Span::styled(
                path[..start].to_owned(),
                Style::default().fg(t.faint),
            ));
        }
        if start < path.len() {
            directory.push_span(Span::styled(path[start..].to_owned(), accent));
        }
        Some(Location { directory, branch })
    }

    /// Only add a route when the user has worked with multiple providers
    /// offering the same model. The picker always shows the full identifier.
    fn model_label(&self) -> String {
        let name = short_model(&self.provider_model);
        if let Some(provider) = self.model_provider.as_deref() {
            if self
                .recent_models
                .iter()
                .filter_map(|id| id.split_once('/'))
                .any(|(p, m)| p != provider && short_model(m) == name)
            {
                return format!("{provider}/{name}");
            }
        }
        name
    }

    /// Budget for the model, permissions and context before offering spare
    /// width to the working directory. Never duplicate it in the header.
    fn draw_metadata(&self, f: &mut Frame, area: Rect, pinned: bool) -> bool {
        use ComposerAction as Action;
        let t = self.theme;
        let mut hits = self.composer_hits.borrow_mut();
        let mut bar = ui::ActionRow::new(f, area, t, &mut hits);
        let (mode, ink) = match self.mode {
            PermissionMode::ReadOnly => ("Read-only", t.warn),
            PermissionMode::Review => ("Review", t.accent),
            PermissionMode::Plan => ("Plan", t.accent_alt),
            PermissionMode::Edit => ("Edit", t.accent),
            PermissionMode::Yolo if area.width >= 38 => ("Auto-approve", t.err),
            PermissionMode::Yolo => ("YOLO", t.err),
        };
        let width = usize::from(area.width);
        let fields = &self.reading_prefs.fields;
        let clean = |s: &str| super::theme::sanitize_terminal(s).replace('\n', " ");
        let model = if fields.model {
            clean(&self.model_label())
        } else {
            String::new()
        };
        let value = self.effort_label();
        let dial = effort_dial(value).filter(|_| !t.ascii());
        let effort = if fields.model {
            clean(dial.unwrap_or(value))
        } else {
            String::new()
        };
        let gap = match width {
            0..44 => 1,
            44..100 => 2,
            _ => 3,
        };
        let model_gap = if fields.model { gap } else { 0 };
        let min_left = mode.width() + model_gap + model.width().min(if width < 30 { 3 } else { 6 });
        let full_left =
            model.width() + usize::from(fields.model) + effort.width() + model_gap + mode.width();
        // Keep the project in place as the percentage gains a digit. Even
        // with a long path, leave a visible break before the context meter.
        let limit = compact_count(self.max_context);
        let policy = &self.compaction_policy;
        let trigger = if policy.policy.enabled {
            policy.trigger
        } else {
            self.max_context
        };
        let warning =
            self.budget_warning || (trigger > 0 && self.est_tokens >= trigger - trigger / 20);
        let meter_min = if self.max_context > 0 && fields.usage {
            // With a question pinned, the editor is the only place left for
            // the project. Reserve the numeric context labels before the bar.
            5 + 2 + limit.width() + if pinned { 0 } else { 8 }
        } else if warning {
            6
        } else {
            0
        };
        let location = (width >= 78 || pinned)
            .then(|| self.location(width.saturating_sub(full_left + gap + 6 + meter_min), true))
            .flatten();
        let project_width = location.as_ref().map_or(0, |p| p.width() + gap);
        if self.max_context > 0 && fields.usage {
            let room = width.saturating_sub(min_left + 2);
            let reserve = full_left + project_width + if location.is_some() { 6 } else { 4 };
            let preferred = width.saturating_sub(reserve);
            let meter = self.context_meter(&limit, room, preferred, (width / 5).clamp(6, 24));
            if meter.width() <= room {
                bar.place(meter, Some(Action::Command("context")), true);
            }
        } else if warning {
            let pct = crate::agent::console::context_percent(self.est_tokens, self.max_context);
            let ink = if trigger > 0 && self.est_tokens >= trigger {
                t.err
            } else {
                t.warn
            };
            let label = if self.max_context > 0 && width >= min_left + 4 + pct.width() {
                format!("!~{pct}")
            } else {
                "!".into()
            };
            bar.place(
                Line::styled(label, Style::default().fg(ink).add_modifier(Modifier::BOLD)),
                Some(Action::Command("context")),
                true,
            );
        }
        let rest = bar
            .room(false)
            .saturating_sub(mode.width() + gap + project_width);
        let show_effort = !effort.is_empty() && rest >= effort.width() + 1 + model.width().min(6);
        let budget = rest.saturating_sub(if show_effort { effort.width() + 1 } else { 0 });
        let accent = Style::default().fg(t.accent);
        if show_effort {
            bar.place(
                Line::styled(effort, accent),
                (!self.busy).then_some(Action::Effort),
                false,
            );
            bar.gap(1);
        }
        if fields.model && budget >= 3 {
            let name = if model.contains('/') {
                ui::clip_middle(&model, budget, t.glyphs.ellipsis)
            } else {
                ui::fit(&model, budget, t.glyphs.ellipsis)
            };
            bar.place(
                Line::styled(name, accent.add_modifier(Modifier::BOLD)),
                (!self.busy).then_some(Action::Command("model")),
                false,
            );
        }
        let shows_location = location.is_some();
        if let Some(place) = location {
            bar.gap(gap as u16);
            place.draw(&mut bar, false, true);
        }
        bar.gap(gap as u16);
        bar.place(
            Line::styled(mode, Style::default().fg(ink).add_modifier(Modifier::BOLD)),
            Some(Action::Permissions),
            false,
        );
        shows_location
    }

    /// Keep the percentage clickable even when a long route leaves no
    /// space for a scale. Fold the count before shortening the model.
    fn context_meter(
        &self,
        limit: &str,
        room: usize,
        preferred: usize,
        max_bar: usize,
    ) -> Line<'static> {
        let t = self.theme;
        let used = self.est_tokens;
        let budget = self.max_context;
        let policy = &self.compaction_policy;
        let trigger = policy.policy.enabled.then_some(policy.trigger);
        let color = t.usage_color(used, trigger.unwrap_or(budget));
        let pct = crate::agent::console::context_percent(used, budget);
        let mut meter = Line::default();
        if self.budget_warning && pct.width() + 2 <= room {
            meter.push_span(Span::styled(
                "!",
                Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
            ));
        }
        meter.push_span(Span::styled(format!("~{pct}"), Style::default().fg(color)));
        let labels = meter.width() + 1 + limit.width();
        if labels > room {
            return meter;
        }
        let spare = preferred.saturating_sub(labels + 1);
        let count = if self.compactions > 0 && spare >= 9 {
            format!(" {}{}", t.glyph("×", "x"), self.compactions)
        } else {
            String::new()
        };
        let count = if spare >= count.width() + 6 {
            count.as_str()
        } else {
            ""
        };
        let length = max_bar.min(spare - count.width());
        if length >= 6 {
            meter.push_span(" ");
            meter
                .spans
                .extend(context_scale(t, length, used, budget, trigger, color).spans);
        }
        meter.push_span(" ");
        meter.push_span(Span::styled(
            limit.to_owned(),
            Style::default().fg(t.accent),
        ));
        if !count.is_empty() {
            meter.push_span(Span::styled(count.to_owned(), Style::default().fg(t.dim)));
        }
        meter
    }

    /// Keep ordinary controls on the writing line. A full-width draft
    /// takes precedence; only a live action needs the spare row above it.
    fn draw_input_actions(
        &self,
        bar: &mut ui::ActionRow<'_, '_, ComposerAction>,
        completing: bool,
    ) {
        use ComposerAction as Action;
        let Some(hit) = self.input_hit.get() else {
            return;
        };
        let text = self.input.text.trim();
        let ready = !text.is_empty() && !self.input.is_command();
        let stop = (self.busy && !self.cancelling).then(|| stop_mark(self.theme));
        let editing = !self.browse.get() && !completing;
        if !editing && stop.is_none() {
            return;
        }
        let long =
            hit.first + hit.below > 0 || self.input.expanded || self.input.folded().is_some();
        let send = if !editing || !ready {
            None
        } else if self.busy || self.delivery.choice.is_some() {
            Some(self.send_mode().label())
        } else if self.queue_paused && !self.queued.is_empty() {
            Some(if long { "Enter send now" } else { "Send now" })
        } else if long {
            Some("Enter send")
        } else {
            Some(self.theme.glyph("↑", ">"))
        };
        let mode_switch = editing
            && self.busy
            && !self.cancelling
            && !self.input.is_command()
            && (ready || self.delivery.choice.is_some())
            && bar.area.width >= 26;
        let width = usize::from(mode_switch) * 7
            + stop.as_ref().map_or(0, Line::width)
            + send.map_or(0, UnicodeWidthStr::width)
            + if stop.is_some() && send.is_some() {
                2
            } else {
                0
            };
        let place = |row: &mut ui::ActionRow<'_, '_, Action>| {
            if let Some(mark) = stop {
                row.place(mark, Some(Action::Stop), true);
            }
            if let Some(label) = send {
                row.place(
                    Line::styled(label, self.theme.key_style()),
                    Some(Action::key(KeyCode::Enter)),
                    true,
                );
            }
            if mode_switch {
                row.place(
                    Line::styled("Alt+M", Style::default().fg(self.theme.dim)),
                    Some(Action::Key(KeyEvent::new(
                        KeyCode::Char('m'),
                        KeyModifiers::ALT,
                    ))),
                    true,
                );
            }
        };
        if width <= usize::from(hit.free.width) {
            let mut inline = ui::ActionRow::new(bar.frame, hit.free, self.theme, bar.hits);
            inline.gap(2);
            place(&mut inline);
        } else if long || self.busy || (self.queue_paused && !self.queued.is_empty()) {
            place(bar);
        }
    }

    pub(super) fn draw_status(
        &self,
        frame: &mut Frame,
        area: Rect,
        show_sidebar: bool,
        completing: bool,
    ) {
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
        let browsing = self.browse.get();

        self.draw_input_actions(&mut bar, completing);
        if !browsing
            && !completing
            && self.queue_paused
            && !self.busy
            && !self.queued.is_empty()
            && !self.input.is_command()
            && !self.input.text.trim().is_empty()
        {
            bar.shortcut(
                "Alt+Down",
                "queue",
                Action::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)),
                true,
            );
        }
        if !browsing && self.input.previewing() {
            bar.shortcut("Esc", "restore draft", Action::key(KeyCode::Esc), true);
        }
        if browsing {
            if let Some(label) = self
                .browse_index()
                .and_then(|index| self.transcript.turn_label(index))
            {
                bar.place(Line::styled(label, dim), None, false);
            }
            bar.shortcut("i", "edit", key('i'), false);
        } else if !completing && self.input.has_parked_draft() {
            bar.place(
                Line::styled(
                    if self.input.saved_draft().0.is_empty() {
                        "Cancel"
                    } else {
                        "Restore draft"
                    },
                    theme.key_style(),
                ),
                Some(Action::key(KeyCode::Esc)),
                true,
            );
        }
        if !browsing && !completing && !self.input.has_parked_draft() {
            if let Some(hit) = self.input_hit.get() {
                if hit.first + hit.below > 0 || self.input.expanded {
                    let toggle = if self.input.expanded {
                        "shrink"
                    } else {
                        "expand"
                    };
                    let counts = if hit.first + hit.below > 0 {
                        format!(
                            "{}{} {}{} ",
                            theme.glyph("↑", "^"),
                            hit.first,
                            theme.glyph("↓", "v"),
                            hit.below
                        )
                    } else {
                        String::new()
                    };
                    let key = self.keymap.label("chat.expand");
                    let label =
                        if key.width() + 1 + counts.width() + toggle.len() <= bar.room(false) {
                            format!("{counts}{toggle}")
                        } else {
                            counts.trim().to_owned()
                        };
                    bar.shortcut(key, &label, self.bound_key("chat.expand"), false);
                }
            }
            if let Some(folded) = self.input.folded() {
                bar.shortcut(
                    self.keymap.label("chat.fold"),
                    if folded { "show paste" } else { "fold paste" },
                    self.bound_key("chat.fold"),
                    false,
                );
            }
            if self.input.stashed_draft().is_some() {
                bar.shortcut(
                    self.keymap.label("chat.stash"),
                    if self.input.text.is_empty() {
                        "restore draft"
                    } else {
                        "swap drafts"
                    },
                    self.bound_key("chat.stash"),
                    false,
                );
            }
            if self.can_queue_first() {
                bar.shortcut(
                    self.keymap.label("chat.prepend"),
                    "queue first",
                    self.bound_key("chat.prepend"),
                    true,
                );
            }
        }
        if self.reading.get().is_some() {
            let n = self.new_lines.get();
            let arrow = theme.glyph("↓", "v");
            let room = bar.room(true);
            let mut label = if n == 0 {
                format!("{arrow} Latest")
            } else {
                format!("{arrow} {n} new")
            };
            if n > 0 && label.width() > room {
                label = format!("{arrow} {n}");
            }
            if label.width() > room {
                label = format!(" {arrow} ");
            }
            bar.place(
                Line::styled(
                    label,
                    Style::default().fg(if n > 0 { theme.accent } else { theme.faint }),
                ),
                Some(Action::Follow),
                true,
            );
        }
        if self.save_failed {
            bar.place(
                Line::styled(
                    if self.rewind_conflict {
                        "Conflict · /saveas NAME · /reload".to_owned()
                    } else {
                        format!("Unsaved{}/save", theme.separator())
                    },
                    Style::default().fg(theme.warn),
                ),
                Some(Action::Command(if self.rewind_conflict {
                    "saveas"
                } else {
                    "save"
                })),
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
            if let Some(index) = self.browse_index() {
                let collapsed = self.transcript.turn_folded(index);
                if self.transcript.can_fold_turn(index) {
                    bar.shortcut(
                        "z",
                        if collapsed {
                            "expand turn"
                        } else {
                            "fold turn"
                        },
                        key('z'),
                        false,
                    );
                }
                let live = self.transcript.live_at(index);
                let question = self.transcript.question_fold(index);
                let label = if collapsed {
                    "expand"
                } else if let Some(summary) = self.transcript.summary_at(index) {
                    if summary.expanded {
                        "collapse"
                    } else {
                        "expand"
                    }
                } else if let Some((folded, _)) = question {
                    if folded {
                        "expand"
                    } else {
                        "collapse"
                    }
                } else if matches!(
                    self.transcript.tool_view(index),
                    super::transcript::ToolView::GroupHead { folded: true }
                ) {
                    "expand"
                } else if live
                    || self
                        .transcript
                        .tool_at(index)
                        .is_some_and(|card| card.diff.is_none())
                {
                    "preview"
                } else {
                    "open"
                };
                bar.shortcut("Enter", label, enter, false);
                if question.is_some() {
                    bar.shortcut("e", "full", key('e'), false);
                } else if self.transcript.tool_at(index).is_some_and(|card| {
                    card.name == "search_files" && card.state == super::transcript::ToolState::Ok
                }) {
                    bar.shortcut(
                        theme.glyph("←", "Left"),
                        "prev file",
                        Action::key(KeyCode::Left),
                        false,
                    );
                    bar.shortcut(
                        theme.glyph("→", "Right"),
                        "next file",
                        Action::key(KeyCode::Right),
                        false,
                    );
                    bar.shortcut("e", "full", key('e'), false);
                }
                if !live && self.transcript.summary_at(index).is_none() {
                    bar.shortcut("y", "copy", key('y'), false);
                }
            } else {
                bar.shortcut("PgUp", "scroll", Action::key(KeyCode::PageUp), false);
            }
            bar.shortcut("a", "answer", key('a'), false);
            bar.shortcut("[", "prev", key('['), false);
            bar.shortcut("]", "next", key(']'), false);
            return;
        }
        if self.selected_suggestion().is_some() {
            return;
        }
        if self.input.is_command() {
            if let Some(token) =
                crate::agent::console::pending_command(&self.input.text).filter(|token| {
                    !crate::agent::console::is_builtin_command(token)
                        && !token.starts_with("/skill:")
                        && !self.customs.iter().any(|c| c.name == *token)
                })
            {
                if self.hints_hidden && !self.matching_commands(token).is_empty() {
                    bar.shortcut("Tab", "complete", tab, false);
                } else {
                    bar.place(Line::styled("No matching command", dim), None, false);
                    bar.shortcut(
                        self.keymap.label("chat.palette"),
                        "commands",
                        self.bound_key("chat.palette"),
                        false,
                    );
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
                if cmd.starts_with("/skill:") {
                    bar.shortcut("Enter", "preview skill", enter, false);
                    return;
                }
                if cmd == "/undo" || cmd.starts_with("/undo ") {
                    bar.shortcut("Enter", "review files", enter, false);
                    bar.place(
                        Line::styled(
                            format!(
                                "{}{}keeps chat history",
                                if cmd.starts_with("/undo --all") {
                                    "All sessions"
                                } else if cmd == "/undo restore" {
                                    "Reverse last file restore"
                                } else {
                                    "Current chat only"
                                },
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
                        "Preselect the last question for review".into()
                    } else if arg.parse::<usize>().is_ok_and(|n| n > 1) {
                        format!("Preselect {arg} questions back for review")
                    } else {
                        "Use /rewind or /rewind <positive count>".into()
                    };
                    bar.shortcut(
                        "Enter",
                        if arg.is_empty() { "choose" } else { "review" },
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
                        format!("Session ID{}{}", theme.separator(), self.session_name)
                    } else {
                        let name = crate::agent::console::slugify(arg);
                        format!(
                            "Rename to {name}{}same ID {}",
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
                        if matches!(cmd.trim(), "/branch" | "/branch --from") {
                            "choose start"
                        } else {
                            "branch"
                        },
                        enter,
                        false,
                    );
                    if !matches!(cmd.trim(), "/branch" | "/branch --from") {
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
                            | "/output"
                            | "/resume"
                            | "/sessions"
                            | "/permission"
                            | "/effort"
                            | "/yolo"
                            | "/theme"
                            | "/details"
                            | "/dashboard"
                            | "/new"
                            | "/thinking"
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
        if self.input.text[..self.input.byte_of(self.input.cursor)]
            .rsplit(char::is_whitespace)
            .next()
            .is_some_and(|token| token.starts_with('@'))
        {
            bar.shortcut("Tab", "complete path", tab, false);
        }
        if self.busy {
            let available = usize::from(bar.area.width.saturating_sub(7));
            let command = (!self.cancelling
                && self.transcript.tool_display() != crate::config::ToolDisplay::Hidden
                && self.active_tools.values().any(|name| name == "run_command"))
            .then(|| self.transcript.live_command())
            .flatten();
            // Keep ongoing work in view when the user scrolls up. At the
            // live edge the command already owns its title, timer and motion.
            let waiting = self
                .retry_wait
                .as_ref()
                .is_some_and(|state| state.borrow().is_some());
            if let Some(command) = command.filter(|_| {
                self.reading.get().is_some()
                    || !self
                        .hit_owner
                        .borrow()
                        .iter()
                        .any(|&index| self.transcript.live_at(index))
            }) {
                let seconds = command.elapsed_ms / 1000;
                let suffix = if seconds > 0 {
                    format!("  {seconds}s")
                } else {
                    String::new()
                };
                let title = super::theme::sanitize_terminal(&command.summary).replace('\n', " ");
                let label = theme.clip(&title, available.saturating_sub(suffix.width()));
                bar.place(
                    Line::styled(
                        format!("{} {label}{suffix}", theme.spinner(self.spinner.get())),
                        Style::default().fg(theme.accent),
                    ),
                    None,
                    false,
                );
            } else if self.cancelling
                || self.workers.preparing > 0
                || self.reading.get().is_some()
                || waiting
                || self.compaction.is_some()
                || self.auto_compacting
                || self.active_tools.values().any(|name| name == "delegate")
            {
                let label = format!(
                    "{} {}",
                    theme.spinner(self.spinner.get()),
                    self.activity_label(available)
                );
                let color = if self.cancelling || waiting {
                    theme.warn
                } else {
                    theme.accent
                };
                let agents = self.workers.preparing > 0
                    || self.active_tools.values().any(|name| name == "delegate");
                let shortcut = self.keymap.label("chat.agents");
                let label = if agents && label.width() + 3 + shortcut.width() <= available {
                    format!("{label} · {shortcut}")
                } else {
                    label
                };
                bar.place(
                    Line::styled(label, Style::default().fg(color)),
                    agents.then_some(Action::Command("agents")),
                    false,
                );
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
        } else if self.workers.preparing > 0 {
            return format!("Preparing agents · {} · {secs}s", self.workers.preparing);
        } else if self.active_tools.len() > 1
            || self.active_tools.values().any(|name| name == "delegate")
        {
            let queued = self.transcript.queued_count();
            let running = self.active_tools.len().saturating_sub(queued);
            let kind = if self.active_tools.values().all(|name| name == "delegate") {
                "Agents"
            } else {
                "Tools"
            };
            let full = format!(
                "{kind}  {running} running{}{} queued",
                self.theme.separator(),
                queued
            );
            return if full.width() <= width {
                full
            } else {
                format!("{running} running / {queued} queued")
            };
        } else if let Some(name) = self.active_tools.values().next() {
            match name.as_str() {
                "read_file" | "list_dir" => "Reading",
                "search_files" | "glob" => "Searching",
                "run_command" => return "Command queued".into(),
                "write_file" | "apply_patch" | "delete_file" | "move_file" => "Editing",
                "fetch_url" => "Fetching",
                _ => "Running tool",
            }
        } else if self.busy {
            "Running"
        } else {
            return String::new();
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

/// Insert the threshold between progress cells so it never erases a
/// unit of usage, including when the fill crosses the threshold.
fn context_scale(
    theme: super::Theme,
    length: usize,
    used: u64,
    budget: u64,
    trigger: Option<u64>,
    color: Color,
) -> Line<'static> {
    let cells = length - usize::from(trigger.is_some());
    let at = |tokens: u64| {
        ((u128::from(tokens.min(budget)) * cells as u128 + u128::from(budget / 2))
            / u128::from(budget.max(1))) as usize
    };
    let filled = at(used).max(usize::from(used > 0));
    let mut line = Line::default();
    let segment = |line: &mut Line<'static>, from: usize, to: usize| {
        let done = filled.clamp(from, to);
        if done > from {
            line.push_span(Span::styled(
                theme.glyph("━", "#").repeat(done - from),
                Style::default().fg(color),
            ));
        }
        if done < to {
            line.push_span(Span::styled(
                theme.glyph("─", "-").repeat(to - done),
                Style::default().fg(theme.border),
            ));
        }
    };
    let mut start = 0;
    if let Some(trigger) = trigger {
        start = at(trigger);
        segment(&mut line, 0, start);
        let ink = if used >= trigger {
            theme.err
        } else {
            theme.warn
        };
        line.push_span(Span::styled(
            theme.glyph("┃", "|"),
            Style::default().fg(ink).add_modifier(Modifier::BOLD),
        ));
    }
    segment(&mut line, start, cells);
    line
}

/// Decimal token units match the context limits advertised by providers.
pub(super) fn compact_count(n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    let (unit, suffix) = if n >= 1_000_000 {
        (1_000_000, "M")
    } else {
        (1_000, "k")
    };
    let tenth = u128::from(n) * 10 / unit;
    if tenth % 10 == 0 {
        format!("{}{suffix}", tenth / 10)
    } else {
        format!("{}.{}{suffix}", tenth / 10, tenth % 10)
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
