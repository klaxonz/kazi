//! The workspace is a compact view of live session data. Each visible
//! section keeps an actionable header even when its rows are folded.
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::composer::directory_label;
use super::super::theme::sanitize_terminal;
use super::super::transcript::{ToolState, TouchedFile};
use super::{clip, spans_width, Action, Screen, Theme};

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

impl Screen {
    /// One workspace row, then at least a header and first item per section.
    /// Use extra space for separation and distribute the rest round-robin,
    /// so a long file list can't push the plan or paused queue off the screen.
    fn sidebar_sections(&self, files: usize, height: usize) -> (Vec<Section>, usize) {
        use SidebarSection::*;
        let mut sections: Vec<_> = [
            (Plan, self.todos.len().min(6)),
            (Changes, files),
            (
                Jobs,
                self.jobs_running.min(self.sidebar_jobs.len().clamp(1, 3)),
            ),
            (Queue, self.queued.len().min(3)),
        ]
        .into_iter()
        .filter(|&(_, limit)| limit > 0)
        .map(|(kind, limit)| Section {
            kind,
            limit,
            rows: usize::from(!self.sidebar_folds.folded(kind)),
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
        let ascii = theme.glyphs.prompt == ">";
        let block = Block::default()
            .borders(Borders::LEFT)
            .border_set(theme.border_set())
            .border_style(Style::default().fg(theme.border))
            .style(Style::default().bg(theme.panel_bg));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let row = |offset: usize| Rect::new(inner.x, inner.y + offset as u16, inner.width, 1);
        let width = usize::from(inner.width) - 2;
        let mut hits = self.composer_hits.borrow_mut();
        let title = theme.heading_style().bg(theme.header_bg);
        f.render_widget(Paragraph::new(" workspace").style(title), row(0));
        let collapse = Rect::new(inner.right() - 4, inner.y, 4, 1);
        f.render_widget(
            Paragraph::new(if ascii { " >> " } else { "  » " }).style(title),
            collapse,
        );
        hits.add(collapse, Action::ctrl('b'));

        let (sections, gap) = self.sidebar_sections(files.len(), inner.height.into());
        let mut offset = 1;
        for section in sections {
            offset += gap;
            let heading = row(offset);
            let (label, command) = match section.kind {
                Plan => {
                    let done = self.todos.iter().filter(|(_, s)| s == "completed").count();
                    (format!("plan {done}/{}", self.todos.len()), Some("plan"))
                }
                Changes => (format!("Changes ({})", files.len()), None),
                Jobs => (format!("Jobs ({})", self.jobs_running), Some("jobs")),
                Queue => {
                    let state = if self.queue_paused {
                        "paused"
                    } else {
                        "queued"
                    };
                    (format!("{} {state}", self.queued.len()), Some("queue"))
                }
            };
            let arrow = match (ascii, section.rows == 0) {
                (true, true) => ">",
                (true, false) => "v",
                (false, true) => "▸",
                (false, false) => "▾",
            };
            let color = if section.kind == Queue && self.queue_paused {
                theme.warn
            } else {
                theme.dim
            };
            f.render_widget(
                Line::styled(
                    format!(" {arrow} {label}"),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                heading,
            );
            let mut toggle = heading;
            if let Some(command) = command {
                let size = command.len() as u16 + 2;
                let link = Rect::new(heading.right() - size, heading.y, size, 1);
                f.render_widget(Line::styled(format!("/{command}"), theme.key_style()), link);
                hits.add(link, Action::Command(command));
                toggle.width -= size;
            } else if section.rows > 0 && files.len() > section.rows {
                let extra = format!("+{} more ", files.len() - section.rows);
                if label.width() + 4 + extra.width() <= usize::from(heading.width) {
                    f.render_widget(
                        Line::styled(extra, Style::default().fg(theme.dim)).right_aligned(),
                        heading,
                    );
                }
            }
            hits.add(toggle, Action::ToggleSidebarSection(section.kind));
            offset += 1;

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
                        let file = &files[index];
                        (
                            file_line(file, width, theme),
                            file.result.map(Action::Result),
                        )
                    }
                    Jobs => (self.job_line(index, width), Some(Action::Command("jobs"))),
                    Queue => {
                        let text = summary(&self.queued[index].text, width - 2, theme);
                        (
                            Line::from(vec![
                                Span::styled(
                                    format!(" {} ", theme.glyphs.open),
                                    Style::default().fg(theme.accent),
                                ),
                                Span::styled(
                                    text,
                                    if index == 0 {
                                        theme.body()
                                    } else {
                                        Style::default().fg(theme.dim)
                                    },
                                ),
                            ]),
                            Some(Action::Command("queue")),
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
                theme.glyphs.play,
                theme.accent,
                theme.body().add_modifier(Modifier::BOLD),
            ),
            _ => (theme.glyphs.open_circle, theme.faint, dim),
        };
        Line::from(vec![
            Span::styled(format!(" {mark} "), Style::default().fg(color)),
            Span::styled(summary(text, width - 2, theme), style),
        ])
    }

    fn job_line(&self, index: usize, width: usize) -> Line<'static> {
        let theme = self.theme;
        let mut spans = vec![Span::styled(
            format!(" {} ", theme.glyphs.dot),
            Style::default().fg(theme.accent_alt),
        )];
        if let Some(job) = self.sidebar_jobs.get(index) {
            let elapsed = format!(" {}s", job.elapsed().as_secs());
            let room = width.saturating_sub(elapsed.width() + 2);
            let command = summary(&job.command, room, theme);
            let pad = room.saturating_sub(command.width());
            spans.push(Span::styled(command, theme.body()));
            spans.push(Span::styled(
                format!("{}{elapsed}", " ".repeat(pad)),
                Style::default().fg(theme.dim),
            ));
        } else {
            spans.push(Span::styled(
                format!("{} running", self.jobs_running),
                theme.body(),
            ));
        }
        Line::from(spans)
    }
}

fn summary(text: &str, width: usize, theme: Theme) -> String {
    let clean = sanitize_terminal(text).replace('\n', " ");
    if clean.width() <= width {
        return clean;
    }
    let mut label = clip(
        &clean,
        width.saturating_sub(theme.glyphs.ellipsis.width() - 1),
    );
    if label.ends_with('…') {
        label.pop();
        label.push_str(theme.glyphs.ellipsis);
    }
    label
}

fn file_line(file: &TouchedFile, width: usize, theme: Theme) -> Line<'static> {
    let mut facts = Vec::new();
    match file.state {
        ToolState::Error => facts.push(Span::styled(
            theme.glyphs.err,
            Style::default().fg(theme.err),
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
    let available = width.saturating_sub(spans_width(&facts) + 2);
    let path = directory_label(
        &sanitize_terminal(&file.path).replace('\n', " "),
        available.saturating_sub(1),
        theme.glyphs.prompt == ">",
    );
    let marker = if file.result.is_some() {
        theme.glyphs.open
    } else {
        " "
    };
    let pad = available.saturating_sub(path.width());
    let mut line = Line::from(vec![
        Span::styled(format!(" {marker} "), Style::default().fg(theme.accent)),
        Span::styled(path, theme.body()),
        Span::raw(" ".repeat(pad)),
    ]);
    line.spans.extend(facts);
    line
}
