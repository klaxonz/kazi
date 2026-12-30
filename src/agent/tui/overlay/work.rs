//! Live lists for /plan and /jobs. Only the selected job's output is read.
//! Enter opens a stable, searchable snapshot. Back returns to the live list.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::agents::{Phase, Workers};
use super::super::{theme::sanitize_terminal, ui, Screen, Theme};
use super::{Hit, OutputView, Overlay};
use crate::llm::CommandRecord;
use crate::tools::jobs::{Job, JobStatus, JobTable};

const PLAN_NOTE: &str = "Read-only planning · /plan to review the proposal";

#[derive(Clone, Debug)]
struct JobRow {
    id: u64,
    command: String,
    live: bool,
    status: JobStatus,
    seconds: u64,
    revision: usize,
}

impl JobRow {
    fn from_job(job: &Job) -> Self {
        Self {
            id: job.id,
            command: job.command.clone(),
            live: job.is_live(),
            status: job.status(),
            seconds: job.elapsed().as_secs(),
            revision: job.output_revision(),
        }
    }

    fn label(&self) -> String {
        match self.status {
            JobStatus::Running => format!("Running  {}s", self.seconds),
            JobStatus::Exited(0) => "Passed".into(),
            JobStatus::Exited(n) => format!("Exit {n}"),
            JobStatus::Killed => "Killed".into(),
            JobStatus::Failed(_) if self.live => "Still live".into(),
            JobStatus::Failed(_) => "Failed".into(),
        }
    }
}

fn reader(id: u64, record: &CommandRecord) -> OutputView {
    OutputView::command(format!("Job #{id}"), record).subtitle("output")
}

pub(in crate::agent::tui) fn job_reader(job: &Job) -> OutputView {
    reader(job.id, &job.snapshot(usize::MAX).0)
}

#[derive(Debug, Clone)]
enum Source {
    Agents {
        workers: Workers,
        busy: bool,
    },
    Plan {
        steps: Vec<(String, String)>,
        restricted: bool,
    },
    Jobs {
        list: Vec<JobRow>,
        capacity: usize,
        preview: Option<(u64, Box<CommandRecord>)>,
    },
}

#[derive(Debug, Clone)]
pub struct Work {
    source: Source,
    cursor: usize,
}

impl Work {
    pub(in crate::agent::tui) fn agents(workers: &Workers, busy: bool) -> Self {
        Self {
            cursor: 0,
            source: Source::Agents {
                workers: workers.clone(),
                busy,
            },
        }
    }
    pub(in crate::agent::tui) fn refresh_agents(&mut self, live: &Workers, running: bool) {
        if let Source::Agents { workers, busy } = &mut self.source {
            workers.clone_from(live);
            *busy = running;
            self.cursor = self.cursor.min(workers.rows.len().saturating_sub(1));
        }
    }
    pub(in crate::agent::tui) fn agent_index(&self) -> Option<usize> {
        matches!(self.source, Source::Agents { .. }).then_some(self.cursor)
    }
    pub fn plan(steps: &[(String, String)], restricted: bool) -> Self {
        let cursor = steps
            .iter()
            .position(|(_, state)| state == "in_progress")
            .or_else(|| steps.iter().position(|(_, state)| state != "completed"))
            .unwrap_or(0);
        Self {
            cursor,
            source: Source::Plan {
                steps: steps.to_vec(),
                restricted,
            },
        }
    }

    pub fn jobs(table: &JobTable) -> Option<Self> {
        let mut panel = Self {
            source: Source::Jobs {
                list: Vec::new(),
                capacity: table.capacity(),
                preview: None,
            },
            cursor: 0,
        };
        panel.refresh(&[], Some(table));
        (panel.len() > 0).then_some(panel)
    }

    pub fn refresh(&mut self, todos: &[(String, String)], table: Option<&JobTable>) {
        match &mut self.source {
            Source::Agents { .. } => {}
            Source::Plan { steps, .. } => {
                if steps != todos {
                    let current = steps.get(self.cursor).map(|(title, _)| title);
                    self.cursor = todos
                        .iter()
                        .position(|(title, _)| Some(title) == current)
                        .unwrap_or_else(|| self.cursor.min(todos.len().saturating_sub(1)));
                    *steps = todos.to_vec();
                }
            }
            Source::Jobs { list, preview, .. } => {
                let Some(table) = table else { return };
                let selected = list.get(self.cursor);
                let mut rows: Vec<_> = table
                    .list()
                    .iter()
                    .map(|job| JobRow::from_job(job))
                    .collect();
                rows.sort_by_key(|job| (!job.live, std::cmp::Reverse(job.id)));
                // Finishing a job can reorder the list. Keep the selected ID.
                self.cursor = rows
                    .iter()
                    .position(|job| Some(job.id) == selected.map(|j| j.id))
                    .unwrap_or(0);
                if let Some(job) = rows.get(self.cursor) {
                    if preview.as_ref().map(|(id, _)| *id) != Some(job.id)
                        || selected.is_none_or(|old| {
                            old.revision != job.revision
                                || old.status != job.status
                                || old.live != job.live
                                || (job.live && old.seconds != job.seconds)
                        })
                    {
                        *preview = table
                            .get(job.id)
                            .map(|j| (job.id, Box::new(j.snapshot(usize::MAX).0)));
                    }
                } else {
                    *preview = None;
                }
                *list = rows;
            }
        }
    }

    fn len(&self) -> usize {
        match &self.source {
            Source::Agents { workers, .. } => workers.rows.len(),
            Source::Plan { steps, .. } => steps.len(),
            Source::Jobs { list, .. } => list.len(),
        }
    }

    pub fn select(&mut self, idx: usize) {
        self.cursor = idx.min(self.len().saturating_sub(1));
    }

    pub fn step(&mut self, delta: isize) {
        self.select(self.cursor.saturating_add_signed(delta));
    }

    pub(in crate::agent::tui) fn reader(&self) -> Option<OutputView> {
        match &self.source {
            Source::Agents { workers, .. } => {
                let w = workers.rows.get(self.cursor)?;
                Some(OutputView::report(
                    &format!("Agent #{} · {}", self.cursor + 1, w.title),
                    w.description(),
                ))
            }
            Source::Plan { steps, restricted } => {
                if steps.is_empty() {
                    return None;
                }
                let mut rows: Vec<_> = steps
                    .iter()
                    .map(|(title, state)| {
                        let mark = match state.as_str() {
                            "completed" => "[x]",
                            "in_progress" => "[>]",
                            _ => "[ ]",
                        };
                        format!("{mark} {title}")
                    })
                    .collect();
                if *restricted {
                    rows.push(PLAN_NOTE.to_owned());
                }
                Some(OutputView::report("Plan", rows.join("\n")))
            }
            Source::Jobs { list, preview, .. } => {
                let job = list.get(self.cursor)?;
                let (id, log) = preview.as_ref()?;
                (*id == job.id).then(|| reader(job.id, log))
            }
        }
    }

    pub fn keys(&self) -> &'static str {
        if self.len() == 0 {
            "Esc back"
        } else if let Source::Agents { workers, busy } = &self.source {
            if !busy && workers.rows.get(self.cursor).is_some_and(|w| w.retryable()) {
                "↑↓ switch · Enter details · r retry failed · Esc back"
            } else {
                "↑↓ switch · Enter details · Esc back"
            }
        } else if matches!(self.source, Source::Plan { .. }) {
            "Enter read plan · Ctrl+F find · c copy · ↑↓ move · Esc back"
        } else {
            "Enter output · m checks · Ctrl+F find · c copy · ↑↓ move · Esc back"
        }
    }
}

impl Screen {
    pub(in crate::agent::tui) fn work_key(&mut self, key: KeyEvent, page: isize) {
        let Some(Overlay::Work(panel)) = &mut self.overlay else {
            return;
        };
        if key.code == KeyCode::Char('m')
            && key.modifiers.is_empty()
            && matches!(panel.source, Source::Jobs { .. })
        {
            self.show_checks("jobs", "checks");
            return;
        }
        let find = key.code == KeyCode::Char('f') && key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Esc => self.close_overlay(),
            KeyCode::Up => panel.step(-1),
            KeyCode::Down => panel.step(1),
            KeyCode::PageUp => panel.step(-page),
            KeyCode::PageDown => panel.step(page),
            KeyCode::Home | KeyCode::Char('g') => panel.select(0),
            KeyCode::End | KeyCode::Char('G') => panel.select(usize::MAX),
            KeyCode::Char('c') if key.modifiers.is_empty() => {
                if let Some(mut view) = panel.reader() {
                    self.apply_reader_action(view.key(key));
                }
            }
            code if find || (code == KeyCode::Enter && key.modifiers.is_empty()) => {
                if let Some(view) = panel.reader() {
                    self.open_reader(Overlay::Output(view));
                    if find {
                        self.reader_key(key);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn draw(f: &mut Frame, screen: Rect, t: Theme, panel: &Work, keys: bool) -> Option<Hit> {
    if screen.is_empty() {
        return None;
    }
    let (title, meta) = match &panel.source {
        Source::Agents { workers, .. } => (
            "Agents",
            if workers.preparing > 0 {
                format!("Preparing {}", workers.preparing)
            } else {
                format!("{} total · ↑↓ switch · Esc back", workers.rows.len())
            },
        ),
        Source::Plan { steps, .. } => {
            let done = steps.iter().filter(|(_, s)| s == "completed").count();
            ("Plan", format!("{done} of {} complete", steps.len()))
        }
        Source::Jobs { list, capacity, .. } => {
            let live = list.iter().filter(|j| j.live).count();
            (
                "Background jobs",
                format!(
                    "{live} live of {capacity} allowed{}{} total",
                    t.separator(),
                    list.len()
                ),
            )
        }
    };
    let page = ui::Collection::draw(
        f,
        screen,
        t,
        ui::ListSpec {
            title,
            meta: &meta,
            filter: false,
            preview: 8,
            footer: u16::from(keys),
        },
    );
    let window = ui::Choices::new(page.list, panel.cursor, panel.len(), panel.len());
    for idx in window.first..window.first + window.shown {
        let (name, status, ink) = match &panel.source {
            Source::Agents { workers, .. } => {
                let w = &workers.rows[idx];
                (
                    format!("#{}  {}", idx + 1, w.title),
                    w.label(),
                    match w.phase {
                        Phase::Done => t.ok,
                        Phase::Failed => t.err,
                        Phase::Running => t.accent,
                        _ => t.dim,
                    },
                )
            }
            Source::Plan { steps, .. } => {
                let (text, state) = &steps[idx];
                let (mark, status, color) = match state.as_str() {
                    "completed" => (t.glyphs.ok, "Done", t.ok),
                    "in_progress" => (t.glyphs.play, "Active", t.accent),
                    _ => (t.glyphs.open_circle, "Pending", t.dim),
                };
                (format!("{mark}  {text}"), status.to_string(), color)
            }
            Source::Jobs { list, .. } => {
                let job = &list[idx];
                let ink = match job.status {
                    JobStatus::Running => t.accent,
                    JobStatus::Exited(0) => t.ok,
                    JobStatus::Killed => t.warn,
                    _ => t.err,
                };
                (format!("#{}  {}", job.id, job.command), job.label(), ink)
            }
        };
        let r = window.row(idx);
        let selected = idx == panel.cursor;
        let style = if selected { t.selection() } else { t.body() };
        if selected {
            f.buffer_mut().set_style(r, style);
        }
        let mark = if selected { t.glyphs.prompt } else { " " };
        let name = sanitize_terminal(&name).replace('\n', " ");
        let w = usize::from(r.width);
        let show_status = status.width() + 9 <= w;
        let space = if show_status { status.width() + 2 } else { 0 };
        let name = ui::fit(&name, w.saturating_sub(3 + space), t.glyphs.ellipsis);
        f.render_widget(Line::styled(format!(" {mark} {name}"), style), r);
        if show_status {
            ui::end(
                f,
                r,
                &status,
                if selected {
                    style
                } else {
                    Style::default().fg(ink)
                },
            );
        }
    }
    let dim = Style::default().fg(t.dim);
    let detail = page.detail;
    let mut lines = Vec::new();
    match &panel.source {
        Source::Agents { workers, busy } => {
            if let Some(w) = workers.rows.get(panel.cursor) {
                let fit = |s: &str| {
                    ui::fit(
                        &sanitize_terminal(s).replace('\n', " "),
                        detail.width.into(),
                        t.glyphs.ellipsis,
                    )
                };
                lines.push(Line::styled(
                    fit(&format!(
                        "#{} · {} · attempt {}",
                        panel.cursor + 1,
                        w.label(),
                        w.attempt
                    )),
                    t.heading_style(),
                ));
                lines.push(Line::styled(
                    fit(&format!("{} · {}", w.effort, w.model)),
                    dim,
                ));
                let hint = if w.retryable() {
                    if *busy {
                        "Retry after task finishes"
                    } else {
                        "r retry this agent · Enter details"
                    }
                } else {
                    "Enter details"
                };
                lines.push(Line::styled(fit(hint), Style::default().fg(t.accent)));
                let available = usize::from(detail.height).saturating_sub(lines.len());
                let head = w.report.lines().take(available.min(3)).collect::<Vec<_>>();
                let start = w
                    .events
                    .len()
                    .saturating_sub(available.saturating_sub(head.len()));
                for event in &w.events[start..] {
                    lines.push(Line::styled(fit(event), dim));
                }
                for line in head {
                    lines.push(Line::styled(
                        fit(line),
                        if w.phase == Phase::Failed {
                            Style::default().fg(t.err)
                        } else {
                            t.body()
                        },
                    ));
                }
            }
        }
        Source::Plan { steps, restricted } => {
            if let Some((name, state)) = steps.get(panel.cursor) {
                let status = match state.as_str() {
                    "completed" => "Complete",
                    "in_progress" => "In progress",
                    _ => "Pending",
                };
                lines.push(Line::styled(
                    format!("Step {}{}{status}", panel.cursor + 1, t.separator()),
                    t.heading_style(),
                ));
                lines.push(Line::default());
                lines.push(Line::styled(sanitize_terminal(name), t.body()));
                if *restricted {
                    lines.push(Line::default());
                    lines.push(Line::styled(PLAN_NOTE, dim));
                }
            }
        }
        Source::Jobs { list, preview, .. } => {
            if let Some(job) = list.get(panel.cursor) {
                lines.push(Line::styled(
                    format!(
                        "#{}{}{}",
                        job.id,
                        t.separator(),
                        sanitize_terminal(&job.status.label())
                    ),
                    t.heading_style(),
                ));
                lines.push(Line::styled(
                    format!("$ {}", sanitize_terminal(&job.command)),
                    t.body(),
                ));
                if let Some((_, log)) = preview.as_ref().filter(|(id, _)| *id == job.id) {
                    lines.push(Line::styled(sanitize_terminal(&log.cwd), dim));
                    if job.live {
                        lines.push(Line::styled(
                            format!("/jobs kill {} stops this job", job.id),
                            dim,
                        ));
                    }
                    if detail.height > 7 {
                        lines.push(Line::default());
                    }
                    let remaining = usize::from(detail.height).saturating_sub(lines.len());
                    let out = sanitize_terminal(&log.stdout);
                    let err = sanitize_terminal(&log.stderr);
                    let stdout = out.lines().rev().take(remaining).collect::<Vec<_>>();
                    let stderr = err.lines().rev().take(remaining).collect::<Vec<_>>();
                    let keep = stdout
                        .len()
                        .min(remaining - stderr.len().min(remaining.div_ceil(2)));
                    if stdout.is_empty() && stderr.is_empty() && remaining > 0 {
                        lines.push(Line::styled(
                            if job.live {
                                "(no output yet)"
                            } else {
                                "(no output)"
                            },
                            dim,
                        ));
                    }
                    for (name, tail, count, style) in [
                        ("stdout", stdout, keep, t.body()),
                        ("stderr", stderr, remaining - keep, t.body().fg(t.err)),
                    ] {
                        for line in tail.into_iter().take(count).rev() {
                            lines.push(Line::styled(
                                ui::fit(
                                    &format!("{name}  {line}"),
                                    detail.width.into(),
                                    t.glyphs.ellipsis,
                                ),
                                style,
                            ));
                        }
                    }
                }
            }
        }
    }
    if panel.len() == 0 {
        let empty = match &panel.source {
            Source::Agents { workers, .. } if workers.preparing > 0 => "Preparing agent requests…",
            Source::Agents { .. } => "No agents started yet",
            _ => "No items",
        };
        f.render_widget(Line::styled(empty, dim), ui::row(page.list, 0));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), detail);
    ui::draw_shortcuts(f, page.footer, t, panel.keys());
    Some(Hit::choices(window, page.footer, Some(detail)))
}

#[cfg(test)]
impl Work {
    pub(in crate::agent::tui) fn sample_jobs() -> Self {
        let running = JobRow {
            id: 4,
            command: "cargo test --lib".into(),
            live: true,
            status: JobStatus::Running,
            seconds: 8,
            revision: 4096,
        };
        let complete = JobRow {
            id: 3,
            command: "cargo doc --no-deps".into(),
            live: false,
            status: JobStatus::Exited(0),
            seconds: 4,
            revision: 358,
        };
        let preview = CommandRecord { cwd: "~/Code/kazi".into(), command:running.command.clone(),background:true,
            stdout: "test context::compact ... ok\ntest context::pinned ... ok\ntest context::fixture ... ok".into(),
            ..Default::default()
        };
        Self {
            source: Source::Jobs {
                list: vec![running, complete],
                capacity: 8,
                preview: Some((4, Box::new(preview))),
            },
            cursor: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::{frame_rows, test_screen};
    use ratatui::{backend::TestBackend, Terminal};
    use std::time::Duration;

    #[test]
    fn jobs_preview_separates_the_two_streams_and_copies_the_buffer_without_headers() {
        let mut panel = Work::sample_jobs();
        let Source::Jobs {
            preview: Some((_, record)),
            ..
        } = &mut panel.source
        else {
            panic!()
        };
        record.stdout = format!("first line\n{}OUT-ONE\n", "other line\n".repeat(75));
        record.stderr = "ERR-TWO\n".into();
        let expected = record.output();
        let theme = Theme::default();
        for width in [80, 120] {
            let mut term = Terminal::new(TestBackend::new(width, 30)).unwrap();
            term.draw(|f| {
                let area = f.area();
                draw(f, area, theme, &panel, false);
            })
            .unwrap();
            let rows = frame_rows(&term);
            let style = |needle: &str| {
                let y = rows
                    .iter()
                    .position(|s| s.contains(needle))
                    .unwrap_or_else(|| panic!("missing {needle} in {rows:?}"));
                let x = rows[y].find(needle).unwrap();
                term.backend().buffer()[(x as u16, y as u16)].fg
            };
            assert_ne!(style("stdout  OUT-ONE"), theme.err);
            assert_eq!(style("stderr  ERR-TWO"), theme.err);
        }
        let mut view = panel.reader().unwrap();
        assert_eq!(view.raw(), expected);
        let super::super::output::Action::Copy(copy) = view.key(KeyCode::Char('c').into()) else {
            panic!()
        };
        assert_eq!(copy, expected);
    }

    #[tokio::test]
    async fn live_refresh_preserves_job_identity_and_opens_a_searchable_snapshot() {
        let table = JobTable::new();
        assert!(Work::jobs(&table).is_none());
        let first = table
            .spawn(
                "echo first-job",
                std::path::Path::new("."),
                Duration::from_secs(20),
            )
            .unwrap();
        let mut panel = Work::jobs(&table).unwrap();
        let other = table
            .spawn(
                "echo newest-job",
                std::path::Path::new("."),
                Duration::from_secs(20),
            )
            .unwrap();
        for _ in 0..200 {
            panel.refresh(&[], Some(&table));
            if !first.is_live()
                && !other.is_live()
                && first.output_len() > 0
                && other.output_len() > 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panel.refresh(&[], Some(&table));
        assert_eq!(table.live(), 0);
        assert_eq!(panel.cursor, 1);
        let view = panel.reader().unwrap();
        assert!(view.raw().contains("first-job") && !view.raw().contains("newest-job"));
        assert_eq!(view.raw(), job_reader(&first).raw());
        let mut s = test_screen();
        s.input.set_text("unsent draft".into());
        s.overlay = Some(Overlay::Work(panel));
        let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let hit = s.overlay_hit.get().unwrap();
        assert!(frame_rows(&term).join("\n").contains("2 total"));
        assert!(s.overlay_click(ratatui::layout::Position::new(hit.area.x, hit.area.y)));
        let Some(Overlay::Work(panel)) = &mut s.overlay else {
            panic!()
        };
        panel.refresh(&[], Some(&table));
        s.work_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL), 2);
        let Some(Overlay::Output(view)) = &mut s.overlay else {
            panic!()
        };
        assert!(view.editing());
        assert_eq!(view.raw(), job_reader(&other).raw());
        s.reader_key(KeyCode::Esc.into());
        s.reader_key(KeyCode::Esc.into());
        assert!(matches!(s.overlay, Some(Overlay::Work(_))));
        s.work_key(KeyCode::Esc.into(), 2);
        assert!(s.overlay.is_none());
        assert_eq!(s.input.text, "unsent draft");
        assert!(s.transcript.is_empty());
    }

    #[test]
    fn plan_follows_the_selected_step_when_updates_insert_rows() {
        let mut steps = vec![
            ("test".into(), "in_progress".into()),
            ("review".into(), "pending".into()),
        ];
        let mut panel = Work::plan(&steps, true);
        steps.insert(0, ("setup".into(), "completed".into()));
        panel.refresh(&steps, None);
        assert_eq!(panel.cursor, 1);
        assert_eq!(
            panel.reader().unwrap().raw(),
            format!("[x] setup\n[>] test\n[ ] review\n{PLAN_NOTE}")
        );
        panel.refresh(&[], None);
        assert_eq!(panel.cursor, 0);
        assert_eq!(panel.keys(), "Esc back");
    }
}
