use std::time::Duration;

use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    Frame,
};

use super::{active, parse, ui, Hit, Layout, Panel, Snapshot, Source, Spec, View, K};
use crate::agent::tui::{transcript::wrap_plain, Theme};
use crate::tools::shell::approval_text;

fn duration(d: Duration) -> String {
    let s = d.as_secs();
    if s % 3600 == 0 {
        format!("{}h", s / 3600)
    } else if s % 60 == 0 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

fn source(s: &Source) -> String {
    let name = match s {
        Source::Ci => "CI · current branch".into(),
        Source::Status(p) => format!("Status · {}", p.display()),
        Source::Log(p, _) => format!("Log · {}", p.display()),
        Source::File(p) => format!("File · {}", p.display()),
        Source::Job(id) => format!("Job #{id}"),
    };
    approval_text(&name, false)
}

struct Page {
    rows: Vec<Line<'static>>,
    width: usize,
    t: Theme,
}

impl Page {
    fn text(&mut self, text: &str, style: Style) {
        self.rows
            .extend(wrap_plain(text, style, self.width, vec![], vec![]));
    }

    fn field(&mut self, name: &str, value: &str) {
        let label = Span::styled(format!("{name:<9}"), self.t.body().fg(self.t.dim));
        self.rows.extend(wrap_plain(
            &approval_text(value, false),
            self.t.body(),
            self.width,
            vec![label],
            vec![Span::raw("         ")],
        ));
    }

    fn owner(&mut self, panel: &Panel) {
        self.field("Project", &panel.cwd);
        self.field("Session", &panel.session);
    }

    fn policy(&mut self, spec: &Spec) {
        self.field("Every", &duration(spec.interval));
        let unit = if spec.limit == 1 { "check" } else { "checks" };
        self.field(
            "Limits",
            &format!("{} {unit} or {}", spec.limit, duration(spec.lifetime)),
        );
    }

    fn confirm(&mut self, panel: &Panel, spec: &Spec) {
        let t = self.t;
        self.text(&source(&spec.source), t.key_style());
        self.owner(panel);
        self.policy(spec);
        self.text("", t.body());
        match &spec.source {
            Source::Ci => {
                self.text(
                    "Read-only network access · GitHub Actions via gh",
                    t.body().fg(t.warn),
                );
                self.text(
                    "Latest run on current branch · first run ID stays pinned",
                    t.body(),
                );
                self.text("Notify once on success or failure, then stop.", t.body());
                self.text("git branch --show-current", t.key_style());
                let wrap = if self.width < 40 { "\n  " } else { " " };
                self.text(&format!("gh run list --branch <current>{wrap}--limit 1 --json databaseId,status,conclusion"), t.key_style());
                self.text(
                    "gh run view <ID> --json databaseId,status,conclusion",
                    t.key_style(),
                );
            }
            Source::Status(_) => {
                self.text("Read the first word: running, success or failed.", t.body());
                self.text("Notify once on success or failure, then stop.", t.body());
            }
            Source::Log(_, pattern) => {
                self.field("Match", pattern);
                self.text(
                    "New complete lines only · case-insensitive literal match",
                    t.body(),
                );
                self.text("Repeated errors stay quiet until recovery.", t.body());
            }
            Source::File(_) => self.text(
                "Notify on content changes only. No file contents in alerts.",
                t.body(),
            ),
            Source::Job(_) => self.text(
                "Notify on exit, then stop. Cancelling the check leaves the job running.",
                t.body(),
            ),
        }
        self.text("", t.body());
        self.text(
            "No model calls · one check at a time · first limit wins",
            t.body().fg(t.dim),
        );
        self.text(
            "Retry after 1x, then 2x the interval. Stop after 3 failures in a row.",
            t.body().fg(t.dim),
        );
        self.text(
            "Stops on terminal exit · never restarts automatically",
            t.body().fg(t.warn),
        );
    }

    fn details(&mut self, panel: &Panel, row: &Snapshot) {
        let t = self.t;
        if matches!(panel.view, View::Cancel(_)) {
            self.text(&format!("Cancel check #{}?", row.id), t.body().fg(t.warn));
            self.text(
                "Monitoring will stop. History will remain available.",
                t.body(),
            );
            if matches!(row.spec.source, Source::Job(_)) {
                self.text("The job itself will keep running.", t.body());
            }
        }
        self.text(&source(&row.spec.source), t.key_style());
        self.field("Latest", &row.latest);
        self.field("Next", &row.next);
        self.field("Count", &format!("{} / {}", row.count, row.spec.limit));
        if !row.reason.is_empty() {
            self.field("Reason", &row.reason);
        }
        if let Source::Log(_, pattern) = &row.spec.source {
            self.field("Match", pattern);
        }
        self.field(
            "Schedule",
            &format!(
                "Every {} · up to {}",
                duration(row.spec.interval),
                duration(row.spec.lifetime)
            ),
        );
        self.owner(panel);
        if !active(row) {
            let verb = if matches!(row.spec.source, Source::Ci | Source::Status(_)) {
                "/loop"
            } else {
                "/watch"
            };
            self.text(
                &format!("Use {verb} to create a new check."),
                t.body().fg(t.dim),
            );
        }
        self.text("", t.body());
        self.text("History", t.heading_style());
        if row.history.is_empty() {
            self.text("No changes yet", t.body().fg(t.dim));
        }
        for event in row.history.iter().rev() {
            self.text(&approval_text(event, false), t.body());
        }
    }
}

impl Panel {
    fn list(&self, f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout) -> u16 {
        let n = self.rows.len();
        let height = n.min((area.height as usize / 4).clamp(1, 5));
        let current = self.rows.iter().position(|r| Some(r.id) == self.selected);
        let (first, _) = ui::window(current.unwrap_or(0), n, height);
        let width = area.width as usize;
        layout.list = ui::band(area, 0, height as u16);
        for (i, row) in self.rows.iter().skip(first).take(height).enumerate() {
            let name = format!(
                "#{} {}  {}",
                row.id,
                approval_text(&row.state, false),
                source(&row.spec.source)
            );
            let line = ui::list_row(&name, "", width - 4, current == Some(first + i), width, t);
            let rect = ui::row(layout.list, i as u16);
            f.render_widget(line, rect);
            layout.hits.add(rect, Hit::Select(row.id));
        }
        ui::rule(f, ui::row(area, height as u16), t);
        height as u16 + 1
    }

    fn footer(&self, f: &mut Frame, t: Theme, area: Rect, layout: &mut Layout) {
        let mut row = ui::ActionRow::new(f, ui::row(area, 0), t, &mut layout.hits);
        let back = match self.view {
            View::Start(_) => "Cancel",
            View::Cancel(_) => "Back",
            _ => "Close",
        };
        row.shortcut("Esc", back, Hit::Key(K::Esc), true);
        match self.view {
            View::Start(_) => row.shortcut("y", "Start", Hit::Key(K::Char('y')), false),
            View::Cancel(_) => row.shortcut("y", "Confirm", Hit::Key(K::Char('y')), false),
            View::List => {
                if let Some(item) = self.current().filter(|r| active(r)) {
                    if item.state == "Paused" {
                        row.shortcut("r", "Resume", Hit::Key(K::Char('r')), false);
                    } else {
                        row.shortcut("p", "Pause", Hit::Key(K::Char('p')), false);
                    }
                    row.shortcut("c", "Cancel", Hit::Key(K::Char('c')), false);
                }
            }
            View::Invalid => {}
        }
        if area.height > 1 {
            row = ui::ActionRow::new(f, ui::row(area, 1), t, &mut layout.hits);
        }
        row.gap(2);
        if layout.limit > 0 {
            row.shortcut("PgUp", "", Hit::Key(K::PageUp), false);
            row.shortcut("PgDn", "", Hit::Key(K::PageDown), false);
            row.place(
                Line::styled(
                    format!("{}/{}", layout.offset + 1, layout.limit + 1),
                    t.body().fg(t.dim),
                ),
                None,
                false,
            );
        }
        if self.rows.len() > 1 && matches!(self.view, View::List) {
            row.shortcut("Up", "", Hit::Key(K::Up), false);
            row.shortcut("Down", "", Hit::Key(K::Down), false);
        }
    }

    pub(in crate::agent::tui) fn draw(&self, f: &mut Frame, t: Theme) {
        let mut layout = self.layout.borrow_mut();
        layout.hits.clear();
        layout.shown = false;
        layout.list = Rect::default();
        let area = f.area();
        ui::surface(f, area, t, ui::Role::Base);
        let area = ui::inset(ui::measure(area, 112), if area.width >= 60 { 2 } else { 1 });
        if area.width < 30 || area.height < 10 {
            ui::section(f, ui::row(area, 0), t, "Resize", "Esc Close");
            return;
        }
        let mut page = Page {
            rows: Vec::new(),
            width: area.width.into(),
            t,
        };
        if let Some(message) = &self.failure {
            page.text(&approval_text(message, false), t.body().fg(t.err));
        }
        let mut meta = String::new();
        let title = match &self.view {
            View::Start(spec) => {
                page.confirm(self, spec);
                meta = "Read only".into();
                if matches!(spec.source, Source::Ci | Source::Status(_)) {
                    "Start loop?"
                } else {
                    "Start watch?"
                }
            }
            View::List | View::Cancel(_) => {
                if let Some(row) = self.current() {
                    page.details(self, row);
                    meta = format!("{} total", self.rows.len());
                } else {
                    if let Some(id) = self.selected {
                        page.text(
                            &format!("Check #{id} not found in this session"),
                            t.body().fg(t.warn),
                        );
                    } else {
                        page.text("No checks in this session", t.body().fg(t.dim));
                    }
                    page.owner(self);
                    page.text("", t.body());
                    page.text(parse::USAGE, t.body());
                }
                "Checks"
            }
            View::Invalid => {
                page.text("", t.body());
                page.text(parse::USAGE, t.body());
                "Invalid check"
            }
        };
        ui::section(f, ui::row(area, 0), t, title, &meta);
        let footer = ui::bottom(area, if area.width >= 72 { 1 } else { 2 });
        let mut body = ui::band(area, 1, footer.y - area.y - 1);
        if matches!(self.view, View::List) && !self.rows.is_empty() {
            let used = self.list(f, t, body, &mut layout);
            body = ui::band(body, used, body.height);
        } else if body.height >= 12 {
            ui::rule(f, ui::row(body, 0), t);
            body = ui::band(body, 1, body.height);
        }
        layout.page = body.height as usize;
        layout.limit = page.rows.len().saturating_sub(layout.page);
        layout.offset = layout.offset.min(layout.limit);
        for (i, line) in page
            .rows
            .into_iter()
            .skip(layout.offset)
            .take(layout.page)
            .enumerate()
        {
            f.render_widget(line, ui::row(body, i as u16));
        }
        self.footer(f, t, footer, &mut layout);
        layout.shown = true;
    }
}
