//! The workspace is a compact view of live session data. Each visible
//! section keeps an actionable header even when its rows are folded.
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::composer::directory_label;
use super::super::theme::sanitize_terminal;
use super::super::transcript::{ToolState, TouchedFile};
use super::{spans_width, ui, Action, Screen, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::agent::tui) enum SidebarSection {
    Plan,
    Changes,
    Jobs,
    Queue,
}

#[derive(Default)]
pub(in crate::agent::tui) struct SidebarFolds([bool; 4]);

impl SidebarFolds {
    pub(in crate::agent::tui) fn toggle(&mut self, section: SidebarSection) {
        self.0[section as usize] ^= true;
    }

    fn folded(&self, section: SidebarSection) -> bool {
        self.0[section as usize]
    }
}

struct Section {
    kind: SidebarSection,
    limit: usize,
    rows: usize,
}

/// Put the action beside its count even on a very wide terminal.
fn status(
    theme: Theme,
    command: &'static str,
    count: String,
    paused: bool,
    width: usize,
) -> Vec<Span<'static>> {
    let color = if paused { theme.warn } else { theme.dim };
    // In very narrow split panes the count or pause state takes priority.
    if width < 24 && command.width() + count.width() + 2 > width {
        return vec![Span::styled(
            format!(" {count}"),
            Style::default().fg(color),
        )];
    }
    vec![
        Span::styled(command, theme.key_style()),
        Span::styled(format!("  {count}"), Style::default().fg(color)),
    ]
}

pub(super) fn append_preview(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    pending: bool,
    width: usize,
    theme: Theme,
) {
    let divider = if theme.glyphs.prompt == ">" {
        " | "
    } else {
        " · "
    };
    let room = width.saturating_sub(spans_width(spans) + divider.width() + 1);
    if room < 6 || text.trim().is_empty() {
        return;
    }
    let dim = Style::default().fg(theme.dim);
    spans.push(Span::styled(divider, dim));
    let suffix = if pending && room >= 14 { " (next)" } else { "" };
    spans.push(Span::styled(
        summary(text.trim(), room - suffix.len(), theme),
        theme.body(),
    ));
    if !suffix.is_empty() {
        spans.push(Span::styled(suffix, dim));
    }
}

impl Screen {
    pub(super) fn plan_status(&self, width: usize) -> Vec<Span<'static>> {
        let done = self.todos.iter().filter(|(_, s)| s == "completed").count();
        status(
            self.theme,
            "Plan",
            format!(
                "{done}/{} done{}",
                self.todos.len(),
                if self.plan_pinned() { " (pinned)" } else { "" }
            ),
            false,
            width,
        )
    }

    pub(super) fn queue_status(&self, width: usize) -> Vec<Span<'static>> {
        let state = if self.queue_paused
            && width >= 45
            && self
                .queued
                .front()
                .and_then(|q| q.target.as_ref())
                .is_some_and(|target| target != &self.target())
        {
            "paused · target changed"
        } else if self.queue_paused {
            "paused"
        } else {
            "waiting"
        };
        status(
            self.theme,
            "Queue",
            format!("{} {state}", self.queued.len()),
            self.queue_paused,
            width,
        )
    }

    /// One workspace row, then at least a header and first item per section.
    /// Use extra space for separation and distribute the rest round-robin,
    /// so a long file list can't push the plan or paused queue off the screen.
    fn sidebar_sections(&self, files: usize, height: usize) -> (Vec<Section>, usize) {
        use SidebarSection::*;
        let mut sections: Vec<_> = [
            (
                Plan,
                if self.plan_visible() {
                    self.todos.len().min(6)
                } else {
                    0
                },
            ),
            (Changes, files),
            (Jobs, self.jobs_running.min(self.sidebar_jobs.len().min(3))),
            (Queue, self.queued.len().min(1)),
        ]
        .into_iter()
        .filter(|&(kind, limit)| limit > 0 || (kind == Jobs && self.jobs_running > 0))
        .map(|(kind, limit)| Section {
            kind,
            limit,
            rows: usize::from(limit > 0 && !self.sidebar_folds.folded(kind)),
        })
        .collect();
        let used = 1 + sections.iter().map(|s| 1 + s.rows).sum::<usize>();
        let mut free = height.saturating_sub(used);
        let gap = usize::from(free >= sections.len());
        free -= gap * sections.len();
        while free > 0 {
            let before = free;
            for section in &mut sections {
                if free > 0 && section.rows > 0 && section.rows < section.limit {
                    section.rows += 1;
                    free -= 1;
                }
            }
            if free == before {
                break;
            }
        }
        (sections, gap)
    }

    pub(super) fn draw_sidebar(&self, f: &mut Frame, area: Rect, files: &[TouchedFile]) {
        use SidebarSection::*;
        let theme = self.theme;
        ui::surface(f, area, theme, ui::Role::Panel);
        let inner = ui::inset(area, 2);
        let row = |offset: usize| ui::row(inner, offset as u16);
        let width = usize::from(inner.width);
        let mut hits = self.composer_hits.borrow_mut();
        let title = theme.body().add_modifier(Modifier::BOLD);
        let roomy = inner.height >= 20;
        let top = usize::from(roomy);
        f.render_widget(Paragraph::new("Workspace").style(title), row(top));
        let shortcut = self.keymap.label("chat.sidebar");
        let size = shortcut.width() as u16;
        ui::end(f, row(top), shortcut, Style::default().fg(theme.faint));
        let toggle = row(top);
        if toggle.width >= size && toggle.height > 0 {
            hits.add(
                Rect {
                    x: toggle.right() - size,
                    width: size,
                    ..toggle
                },
                self.bound_key("chat.sidebar"),
            );
        }
        if roomy {
            ui::rule(f, row(top + 2), theme);
        }
        if !self.workers.rows.is_empty() || self.workers.preparing > 0 {
            let area = if roomy { row(top + 1) } else { row(top) };
            let link = Rect {
                x: area.x,
                width: area.width.saturating_sub(7),
                ..area
            };
            let n = self.workers.rows.len();
            let label = if self.workers.preparing > 0 {
                "Agents · F4".to_owned()
            } else {
                format!("Agents {n} · F4")
            };
            f.render_widget(
                Paragraph::new(label).style(Style::default().fg(theme.accent)),
                link,
            );
            hits.add(link, Action::Command("agents"));
        }

        let mut offset = if roomy { 4 } else { 1 };
        let meter = self.plan_visible() && !self.sidebar_folds.folded(Plan);
        let available = usize::from(inner.height).saturating_sub(offset - 1 + usize::from(meter));
        let (sections, gap) = self.sidebar_sections(files.len(), available);
        let used: usize = sections.iter().map(|s| 1 + s.rows + gap).sum();
        let mut free = available.saturating_sub(1 + used);
        let spaced = free >= sections.len();
        if spaced {
            free -= sections.len();
        }
        let double_gap = gap == 1 && free >= sections.len().saturating_sub(1);
        for (i, section) in sections.into_iter().enumerate() {
            offset += gap + usize::from(i > 0 && double_gap);
            let heading = row(offset);
            let done = self.todos.iter().filter(|(_, s)| s == "completed").count();
            let (label, value, command) = match section.kind {
                Plan => (
                    "Plan",
                    format!(
                        "{}{done} / {}",
                        if self.plan_pinned() { "pinned " } else { "" },
                        self.todos.len()
                    ),
                    Some("plan"),
                ),
                Changes => (
                    "Changes",
                    format!(
                        "{} file{}",
                        files.len(),
                        if files.len() == 1 { "" } else { "s" }
                    ),
                    None,
                ),
                Jobs => (
                    "Jobs",
                    format!("{} running", self.jobs_running),
                    Some("jobs"),
                ),
                Queue => (
                    "Queue",
                    format!(
                        "{} {}",
                        self.queued.len(),
                        if self.queue_paused {
                            "paused"
                        } else {
                            "waiting"
                        }
                    ),
                    Some("queue"),
                ),
            };
            let folded = section.limit > 0 && section.rows == 0;
            let arrow = if folded {
                theme.glyph("▸", ">")
            } else {
                theme.glyph("▾", "v")
            };
            let mark = if section.limit > 0 {
                format!("  {arrow}")
            } else {
                String::new()
            };
            f.render_widget(
                Line::from(vec![
                    Span::styled(
                        label,
                        Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(mark, Style::default().fg(theme.faint)),
                ]),
                heading,
            );
            let color = if section.kind == Queue && self.queue_paused {
                theme.warn
            } else {
                theme.faint
            };
            ui::end(f, heading, &value, Style::default().fg(color));
            if let Some(cmd) = command {
                let length = if section.limit == 0 {
                    heading.width
                } else {
                    label.len() as u16
                };
                hits.add(
                    Rect {
                        width: length,
                        ..heading
                    },
                    Action::Command(cmd),
                );
            }
            if section.limit > 0 {
                hits.add(heading, Action::ToggleSidebarSection(section.kind));
            }
            offset += 1;
            if section.kind == Plan && meter {
                f.render_widget(
                    ui::progress(
                        theme,
                        inner.width,
                        done as u64,
                        self.todos.len() as u64,
                        theme.accent,
                    ),
                    row(offset),
                );
                hits.add(row(offset), Action::Command("plan"));
                offset += 1;
            }
            if section.rows > 0 && spaced {
                offset += 1;
            }

            let start = if section.kind == Plan {
                self.plan_start(section.rows)
            } else {
                0
            };
            for index in 0..section.rows {
                let (line, action) = match section.kind {
                    Plan => (
                        self.plan_line(start + index, width),
                        Some(Action::Command("plan")),
                    ),
                    Changes => {
                        let Some(file) = files.get(index) else { break };
                        (
                            file_line(file, width, theme),
                            file.result.map(Action::Result),
                        )
                    }
                    Jobs => (self.job_line(index, width), Some(Action::Command("jobs"))),
                    Queue => {
                        let dim = Style::default().fg(theme.dim);
                        let mut spans = vec![Span::styled(format!("{}  ", index + 1), dim)];
                        spans.extend(queue_preview(
                            &self.queued[index],
                            width.saturating_sub(3),
                            theme,
                            if index == 0 { theme.body() } else { dim },
                        ));
                        (
                            Line::from(spans),
                            Some(if index == 0 {
                                Action::Command("queue")
                            } else {
                                Action::QueueItem(index)
                            }),
                        )
                    }
                };
                if let Some(action) = action {
                    hits.add(row(offset), action);
                }
                f.render_widget(line, row(offset));
                offset += 1;
            }
        }
    }

    fn plan_start(&self, rows: usize) -> usize {
        let focus = self
            .todos
            .iter()
            .position(|(_, s)| s == "in_progress")
            .or_else(|| self.todos.iter().position(|(_, s)| s != "completed"))
            .unwrap_or(self.todos.len());
        focus
            .saturating_sub(rows / 2)
            .min(self.todos.len().saturating_sub(rows))
    }

    fn plan_line(&self, index: usize, width: usize) -> Line<'static> {
        let theme = self.theme;
        let (text, status) = &self.todos[index];
        let dim = Style::default().fg(theme.dim);
        let (mark, color, style) = match status.as_str() {
            "completed" => (theme.glyphs.ok, theme.ok, dim),
            "in_progress" => (
                theme.glyphs.open,
                theme.accent,
                theme.key_style().add_modifier(Modifier::BOLD),
            ),
            _ => (theme.glyphs.open_circle, theme.faint, dim),
        };
        Line::from(vec![
            Span::styled(format!("{mark}  "), Style::default().fg(color)),
            Span::styled(summary(text, width.saturating_sub(3), theme), style),
        ])
    }

    fn job_line(&self, index: usize, width: usize) -> Line<'static> {
        let theme = self.theme;
        let job = &self.sidebar_jobs[index];
        let elapsed = format!(" {}s", job.elapsed().as_secs());
        let room = width.saturating_sub(elapsed.width() + 3);
        let command = summary(&job.command, room, theme);
        Line::from(vec![
            Span::raw("   "),
            Span::styled(command, theme.body()),
            Span::styled(elapsed, Style::default().fg(theme.dim)),
        ])
    }
}

/// The dock and sidebar share the same progress labels, including when
/// a task was interrupted and its follow-up requires manual review.
pub(super) fn queue_preview(
    item: &super::super::state::FollowUp,
    available: usize,
    theme: Theme,
    text_style: Style,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut available = available;
    if let Some(status) = item.progress.label().filter(|s| available >= s.width() + 6) {
        let label = format!("{status}  ");
        available -= label.width();
        spans.push(Span::styled(label, Style::default().fg(theme.warn)));
    }
    spans.push(Span::styled(
        summary(item.text.trim(), available, theme),
        text_style,
    ));
    spans
}

pub(super) fn summary(text: &str, width: usize, theme: Theme) -> String {
    let clean = sanitize_terminal(text).replace('\n', " ");
    ui::fit(&clean, width, theme.glyphs.ellipsis)
}

fn file_line(file: &TouchedFile, width: usize, theme: Theme) -> Line<'static> {
    let mut facts = Vec::new();
    match file.state {
        ToolState::Error => facts.push(Span::styled(
            theme.glyphs.err,
            Style::default().fg(theme.err),
        )),
        ToolState::Queued => facts.push(Span::styled(
            theme.glyphs.open_circle,
            Style::default().fg(theme.dim),
        )),
        ToolState::Running => facts.push(Span::styled(
            theme.glyphs.play,
            Style::default().fg(theme.accent),
        )),
        ToolState::Ok => {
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
    let available = width.saturating_sub(spans_width(&facts));
    let path = directory_label(
        &sanitize_terminal(&file.path).replace('\n', " "),
        available.saturating_sub(usize::from(!facts.is_empty())),
        theme.glyphs.prompt == ">",
    );
    let style = match (file.result.is_some(), theme.glyphs.prompt == ">") {
        (false, _) => theme.body(),
        (true, true) => theme.key_style().add_modifier(Modifier::UNDERLINED),
        (true, false) => theme.body(),
    };
    let pad = available.saturating_sub(path.width());
    let mut line = Line::from(vec![Span::styled(path, style), Span::raw(" ".repeat(pad))]);
    line.spans.extend(facts);
    line
}
