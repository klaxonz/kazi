use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::tools::checkpoint::TaskChanges;

use super::super::composer::{compact_count, directory_label, ComposerAction};
use super::super::failure::Failure;
use super::super::overlay::wrap_identifier;
use super::super::theme::{sanitize_terminal, Theme};
use super::clip_spans;

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::agent::tui) enum TaskStatus {
    Completed,
    Cancelled,
    Failed(Box<Failure>),
}

impl TaskStatus {
    pub(in crate::agent::tui) fn label(&self) -> &str {
        match self {
            Self::Completed => "Task complete",
            Self::Cancelled => "Task cancelled",
            Self::Failed(failure) => &failure.title,
        }
    }

    pub(in crate::agent::tui) fn failure(&self) -> Option<&Failure> {
        if let Self::Failed(failure) = self {
            Some(failure)
        } else {
            None
        }
    }
}

pub(in crate::agent::tui) struct RowActions {
    pub row: usize,
    pub hits: Vec<(u16, u16, ComposerAction)>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::agent::tui) struct TaskCheck {
    pub command: String,
    pub passed: bool,
}

impl TaskCheck {
    fn label(&self) -> &'static str {
        if self.passed {
            "Check passed"
        } else {
            "Check failed"
        }
    }
}

/// Per-turn counters are captured before the screen resets for another task.
/// Old task records do not have them. Never infer their cost from this run.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(in crate::agent::tui) struct TurnUsage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub usd: Option<f64>,
}

impl TurnUsage {
    pub(in crate::agent::tui) fn details(&self) -> String {
        let mut fields = Vec::new();
        if self.input > 0 {
            fields.push(format!("{} in", self.input));
        }
        if self.output > 0 {
            fields.push(format!("{} out", self.output));
        }
        if self.cached > 0 {
            fields.push(format!("{} cached", self.cached));
        }
        if let Some(usd) = self.usd {
            fields.push(if usd > 0.0 && usd < 0.000001 {
                "<$0.000001".to_string()
            } else {
                format!("${usd:.6}")
            });
        }
        fields.join(" · ")
    }

    fn selected(&self, stats: crate::config::Stats) -> bool {
        (stats.input && self.input > 0)
            || (stats.output && self.output > 0)
            || (stats.cache && self.cached > 0)
            || (stats.cost && self.usd.is_some())
    }

    pub(in crate::agent::tui) fn label(
        &self,
        ascii: bool,
        width: usize,
        stats: crate::config::Stats,
    ) -> String {
        let mut parts = Vec::new();
        let cost = self.usd.filter(|_| stats.cost).map(|n| {
            if n > 0. && n < 0.0001 {
                "<$0.0001".into()
            } else if n < 0.01 {
                format!("${n:.4}")
            } else {
                format!("${n:.2}")
            }
        });
        let budget = width.saturating_sub(cost.as_ref().map_or(0, |s| s.len() + 2));
        let (up, down) = if ascii {
            ("in ", "out ")
        } else {
            ("↑", "↓")
        };
        let mut used = 0;
        for (enabled, value, prefix) in [
            (stats.input, self.input, up),
            (stats.output, self.output, down),
            (stats.cache, self.cached, "cache "),
        ] {
            if !enabled || value == 0 {
                continue;
            }
            let part = format!("{prefix}{}", compact_count(value));
            let end = used + if parts.is_empty() { 0 } else { 2 } + part.width();
            if end <= budget {
                used = end;
                parts.push(part);
            }
        }
        if let Some(cost) = cost.filter(|s| s.len() <= width) {
            parts.push(cost);
        }
        parts.join("  ")
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(in crate::agent::tui) struct TaskAudit {
    /// A workspace can contain several different working directories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Box<super::super::plan_review::Book>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
    /// Kept for inspection after /rewind, never an implicit retry target.
    #[serde(default)]
    pub rewound: bool,
    #[serde(default)]
    pub goal_mode: bool,
    pub notes: Vec<String>,
    #[serde(default)]
    pub check_configured: bool,
    pub boundary: Option<(usize, usize)>,
    pub epoch: Option<u64>,
    pub queued: bool,
    #[serde(default)]
    pub waiting: usize,
    #[serde(default)]
    pub has_text: bool,
    #[serde(default)]
    pub tools: Vec<super::super::recovery::ToolEffect>,
    #[serde(default)]
    pub turn: Option<super::super::recovery::Turn>,
    #[serde(default)]
    pub retry_of: Option<u64>,
    #[serde(default)]
    pub superseded: bool,
    #[serde(default)]
    pub continued: bool,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::agent::tui) struct TaskReceipt {
    pub audit: TaskAudit,
    /// Session-local task ID, assigned independently of the checkpoint epoch.
    pub id: u64,
    /// Original submission text, kept intact for retry.
    pub goal: String,
    pub elapsed: Duration,
    pub status: TaskStatus,
    pub check: Option<TaskCheck>,
    pub changes: Option<TaskChanges>,
    pub undone: bool,
}

// Shorten only the preview. A checkpoint can refer to a deleted file, so
// compare path components without looking up the target on disk.
fn preview_path<'a>(path: &'a Path, cwd: Option<&Path>) -> &'a Path {
    cwd.and_then(|root| path.strip_prefix(root).ok())
        .filter(|relative| {
            !relative.as_os_str().is_empty()
                && !relative
                    .components()
                    .any(|part| part == Component::ParentDir)
        })
        .unwrap_or(path)
}

impl TaskReceipt {
    pub(in crate::agent::tui) fn pending_followup(&self) -> bool {
        self.audit.queued && (self.status != TaskStatus::Completed || self.check_failed())
    }

    pub(in crate::agent::tui) fn review_before_retry(&self) -> bool {
        self.audit.tools.iter().any(|tool| tool.risky())
            || (self.changes.is_some() && !self.undone)
            || self.audit.notes.iter().any(|n| {
                n.starts_with("Checkpoint capture failed") || n.starts_with("Retained from #")
            })
    }

    fn restricted(&self) -> usize {
        self.audit
            .notes
            .iter()
            .filter(|n| {
                n.starts_with("Permission · Denied ·") || n.starts_with("Permission · Blocked ·")
            })
            .count()
    }

    pub(in crate::agent::tui) fn outcome(&self) -> &str {
        if self.status == TaskStatus::Completed && self.check_failed() {
            "Finished with a failed check"
        } else if self.status == TaskStatus::Completed && self.restricted() > 0 {
            if self.changes.is_some()
                || self
                    .audit
                    .notes
                    .iter()
                    .any(|n| n.starts_with("Permission · Executed ·"))
            {
                "Partially completed"
            } else {
                "Restricted"
            }
        } else if self.status == TaskStatus::Completed && self.command_warning() {
            "Task finished"
        } else {
            self.status.label()
        }
    }

    /// Only a successful result can take the place of individual tool rows.
    pub(in crate::agent::tui) fn condensed(&self) -> bool {
        !self.interrupted() && !self.command_warning() && self.restricted() == 0
    }

    /// Keep ordinary usage with the current answer. Older counters stay in
    /// /tasks. Changes, failed checks and interrupted work remain actionable.
    pub(super) fn show_inline(&self, latest: bool, stats: crate::config::Stats) -> bool {
        self.status != TaskStatus::Completed
            || self.changes.is_some()
            || self.restricted() > 0
            || self.check_failed()
            || self.command_warning()
            || self
                .command_log_target()
                .is_some_and(|(task, _, _)| task == self.id)
            || (self.audit.check_configured && (latest || self.check.is_none()))
            || (latest
                && ((stats.elapsed && !self.elapsed.is_zero())
                    || self.audit.usage.as_ref().is_some_and(|u| u.selected(stats))))
    }

    pub(in crate::agent::tui) fn unrun_check(&self) -> &'static str {
        if self.audit.check_configured {
            "Check configured but not run"
        } else {
            "No check configured"
        }
    }

    pub(in crate::agent::tui) fn check_failed(&self) -> bool {
        self.check.as_ref().is_some_and(|check| !check.passed)
    }

    fn elapsed_label(&self) -> String {
        format!("{:.1}s", self.elapsed.as_secs_f64())
    }

    pub(in crate::agent::tui) fn changes_label(&self) -> String {
        let Some(changes) = &self.changes else {
            return "No recorded file changes".into();
        };
        let count = changes.files.len();
        let files = if count == 1 { "file" } else { "files" };
        let action = if self.undone { "reverted" } else { "changed" };
        format!("{count} {files} {action}")
    }

    /// A partial count would understate changes in metadata-only files.
    pub(in crate::agent::tui) fn line_counts(&self) -> Option<(usize, usize)> {
        self.changes
            .as_ref()?
            .files
            .iter()
            .try_fold((0, 0), |(added, removed), file| {
                let (a, d) = file.line_counts()?;
                Some((added + a, removed + d))
            })
    }

    pub(super) fn plain(&self) -> String {
        if !self.show_inline(false, Default::default()) {
            let mut line = self.elapsed_label();
            if let Some(usage) = self
                .audit
                .usage
                .as_ref()
                .map(TurnUsage::details)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(line, " · {usage}");
            }
            return line;
        }
        let mut text = format!(
            "{} · {}\n{}\n{}",
            self.outcome(),
            self.elapsed_label(),
            self.goal,
            self.changes_label(),
        );
        if let Some(usage) = self
            .audit
            .usage
            .as_ref()
            .map(TurnUsage::details)
            .filter(|s| !s.is_empty())
        {
            let _ = write!(text, "\nUsage    {usage}");
        }
        if let Some(check) = &self.check {
            let _ = write!(text, "\n{} · {}", check.label(), check.command);
        } else if self.audit.check_configured {
            let _ = write!(text, "\n{}", self.unrun_check());
        }
        let commands = self.command_summary();
        if !commands.is_empty() {
            let _ = write!(text, "\n{commands}");
        }
        if let Some(changes) = &self.changes {
            let _ = write!(text, "\n/diff task {}", changes.epoch);
        }
        if let Some(failure) = self.status.failure() {
            let _ = write!(
                text,
                "\n{}\n{}\n{}",
                failure.reason,
                failure.hint,
                failure.diagnostic()
            );
        }
        text
    }

    pub(super) fn render(
        &self,
        theme: Theme,
        width: usize,
        indent: usize,
        out: &mut Vec<Line<'static>>,
        latest: bool,
        stats: crate::config::Stats,
    ) -> Vec<RowActions> {
        if self.condensed() {
            return self.render_result(theme, width, indent, out, stats);
        }
        let mut actions = Vec::new();
        let dim = Style::default().fg(theme.dim);
        let separator = if theme.glyphs.prompt == ">" {
            " | "
        } else {
            " · "
        };
        let failure = self.status.failure();
        let warning = self.command_warning();
        let commands = self.command_summary();
        let expanded = latest && failure.is_some();
        let panel = latest
            && (failure.is_some()
                || self.changes.is_some()
                || self.status == TaskStatus::Cancelled
                || warning
                || self.check_failed());
        let top = out.len();
        let cap = width >= 72 && panel;
        if cap {
            out.push(Line::default());
        }
        let indent = if panel { indent + 2 } else { indent };
        let changed = self.changes.as_ref().filter(|_| latest && !self.undone);
        let status = match &self.status {
            TaskStatus::Completed if self.restricted() > 0 => Some(Span::styled(
                format!("{} · {} denied/blocked", self.outcome(), self.restricted()),
                Style::default().fg(theme.warn),
            )),
            TaskStatus::Completed
                if changed.is_some()
                    || !commands.is_empty()
                    || (latest && self.audit.check_configured) =>
            {
                Some(Span::styled(
                    format!("Task #{}", self.id),
                    theme.body().add_modifier(Modifier::BOLD),
                ))
            }
            TaskStatus::Completed => None,
            TaskStatus::Cancelled => Some(Span::styled(
                self.status.label().to_owned(),
                Style::default().fg(theme.warn),
            )),
            TaskStatus::Failed(_) => Some(Span::styled(
                self.status.label().to_owned(),
                if expanded {
                    Style::default().fg(theme.err).add_modifier(Modifier::BOLD)
                } else {
                    dim
                },
            )),
        };
        let http = failure
            .and_then(|failure| failure.status)
            .map(|status| Span::styled(format!("HTTP {status}"), dim));
        let check = (self.check_failed() && changed.is_none())
            .then(|| Span::styled("Check failed", Style::default().fg(theme.err)));
        let changes = self
            .changes
            .as_ref()
            .map(|_| Span::styled(self.changes_label(), dim));
        let (mark, color) = if expanded {
            (theme.glyphs.err, theme.err)
        } else if warning || self.restricted() > 0 {
            ("!", theme.warn)
        } else {
            (theme.glyphs.open, theme.accent)
        };
        let mut spans = vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(format!("{mark} "), Style::default().fg(color)),
        ];
        let elapsed = (stats.elapsed
            && !self.elapsed.is_zero()
            && (changed.is_some() || !commands.is_empty() || self.audit.check_configured))
            .then(|| Span::styled(self.elapsed_label(), dim));
        for (index, fact) in [status, http, check, changes, elapsed]
            .into_iter()
            .flatten()
            .enumerate()
        {
            if index > 0 {
                spans.push(Span::styled(separator, dim));
            }
            spans.push(fact);
        }
        if changed.is_some() || !commands.is_empty() || self.audit.check_configured {
            if let Some(usage) = &self.audit.usage {
                let remaining =
                    width.saturating_sub(super::text::spans_width(&spans) + separator.width());
                let label = usage.label(theme.ascii(), remaining, stats);
                if !label.is_empty() {
                    spans.push(Span::styled(separator, dim));
                    spans.push(Span::styled(label, dim));
                }
            }
        }
        if let Some(previous) = failure.filter(|_| !latest) {
            let available =
                width.saturating_sub(super::text::spans_width(&spans) + separator.width());
            if available >= 14 {
                spans.push(Span::styled(separator, dim));
                spans.push(Span::styled(
                    super::super::clip(&previous.reason, available),
                    dim,
                ));
            }
        }
        if latest
            && self.status == TaskStatus::Cancelled
            && !self.audit.queued
            && !self.audit.goal_mode
        {
            let label = "/retry edit";
            let start = super::text::spans_width(&spans) + separator.width();
            if start + label.len() <= width {
                actions.push(RowActions {
                    row: out.len(),
                    hits: vec![(
                        start as u16,
                        label.len() as u16,
                        ComposerAction::Command("retry edit"),
                    )],
                });
                spans.push(Span::styled(separator, dim));
                spans.push(Span::styled(label, theme.key_style()));
            }
        }
        out.push(Line::from(clip_spans(spans, width)));
        if let Some((task, back, diagnostic)) = self.command_log_target() {
            let pad = " ".repeat(indent + 2);
            let mut row = Line::raw(pad.clone());
            let mut hits = Vec::new();
            let link = "View output";
            let room = width.saturating_sub(pad.len() + link.len() + 3);
            if room > 0 {
                let ink = if warning {
                    Style::default().fg(theme.warn)
                } else {
                    dim
                };
                row.push_span(Span::styled(theme.clip(&commands, room), ink));
            }
            if row.width() + 3 + link.len() <= width {
                row.push_span("   ");
                hits.push((
                    row.width() as u16,
                    link.len() as u16,
                    ComposerAction::CommandLog(task, back),
                ));
                row.push_span(Span::styled(link, theme.key_style()));
            }
            if changed.is_none() && row.width() + 10 <= width {
                row.push_span("   ");
                hits.push((row.width() as u16, 7, ComposerAction::TaskDetails(self.id)));
                row.push_span(Span::styled("Details", theme.key_style()));
            }
            if !hits.is_empty() {
                actions.push(RowActions {
                    row: out.len(),
                    hits,
                });
            }
            out.push(row);
            if let Some(message) = diagnostic.filter(|_| latest && warning) {
                let message = theme.clip(message, width.saturating_sub(pad.len()));
                actions.push(RowActions {
                    row: out.len(),
                    hits: vec![(
                        pad.len() as u16,
                        message.width() as u16,
                        ComposerAction::CommandLog(task, back),
                    )],
                });
                out.push(Line::styled(format!("{pad}{message}"), theme.body()));
            }
        }
        if let Some(failure) = failure.filter(|_| latest) {
            let pad = " ".repeat(indent + 2);
            let available = width.saturating_sub(pad.len()).min(78);
            for (text, style) in [(&*failure.reason, theme.body()), (&*failure.hint, dim)] {
                if text.is_empty() {
                    continue;
                }
                for row in wrap_identifier(text, available, 2) {
                    out.push(Line::from(vec![
                        Span::raw(pad.clone()),
                        Span::styled(row, style),
                    ]));
                }
            }
        }
        if let Some(changes) = changed {
            self.render_files(changes, theme, width, indent, out);
        }
        if (latest || (self.audit.check_configured && self.check.is_none()))
            && (changed.is_some() || !self.check_failed())
            && (self.check.is_some() || self.audit.check_configured)
        {
            self.render_check(theme, width, indent, out);
        }
        if let Some(changes) = changed {
            if let Some(row) = self.change_actions(changes, theme, width, indent, out) {
                actions.push(row);
            }
        }
        if latest && self.interrupted() {
            let pad = " ".repeat(indent + 2);
            let budget = width.saturating_sub(pad.len());
            let mut info = self.stopped_at();
            if self.audit.has_text && !self.audit.tools.is_empty() && !self.check_failed() {
                info.push_str(" · Partial answer saved");
            }
            if self.review_before_retry() {
                info.push_str(" · May repeat actions");
            }
            for line in wrap_identifier(&info, budget, 2) {
                out.push(Line::styled(format!("{pad}{line}"), dim));
            }
            if self.audit.waiting > 0 {
                let affected = if self.audit.queued {
                    "head"
                } else {
                    "current task"
                };
                let text = format!(
                    "Queue paused · {affected} #{} · {} waiting",
                    self.id, self.audit.waiting
                );
                for line in wrap_identifier(&text, budget, 2) {
                    out.push(Line::styled(
                        format!("{pad}{line}"),
                        Style::default().fg(theme.warn),
                    ));
                }
            }
            self.recovery_actions(theme, width, &pad, out, &mut actions);
        }
        if panel {
            if cap {
                out.push(Line::default());
            }
            let bg = if expanded {
                theme.color(super::super::ui::Role::DelBg)
            } else if self.status == TaskStatus::Cancelled || self.check_failed() || warning {
                theme.color(super::super::ui::Role::WarnBg)
            } else {
                theme.panel_bg
            };
            for row in &mut out[top..] {
                row.style = row.style.bg(bg);
            }
        }
        actions
    }

    /// A successful turn ends with the facts the user can act on. The
    /// checkpoint contains the net delta, even after several edits per file.
    fn render_result(
        &self,
        theme: Theme,
        width: usize,
        indent: usize,
        out: &mut Vec<Line<'static>>,
        stats: crate::config::Stats,
    ) -> Vec<RowActions> {
        use ComposerAction as Action;
        let mut actions = Vec::new();
        let top = out.len();
        let id = self.id;
        let dim = Style::default().fg(theme.dim);
        let mark = theme.glyphs.open;
        let left = (indent + mark.width() + 1).min(width);
        let room = width - left;
        let label_room = |links: &[(&str, Action)], fixed: usize| {
            let budget = room.saturating_sub(fixed);
            let controls = links.iter().map(|(key, _)| key.width() + 3).sum::<usize>();
            // Preserve a legible name before moving links to a second line.
            if budget >= controls + 16 {
                budget - controls
            } else {
                budget
            }
        };
        let mut result = |facts: Vec<Span<'static>>, links: Vec<(&str, Action)>| {
            let mut line = Line::from(vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(format!("{mark} "), Style::default().fg(theme.accent)),
            ]);
            line.spans.extend(facts);
            let mut hits = Vec::new();
            for (label, action) in links.into_iter().filter(|(key, _)| key.width() <= width) {
                if line.width() + 3 + label.width() > width {
                    if !hits.is_empty() {
                        actions.push(RowActions {
                            row: out.len(),
                            hits: std::mem::take(&mut hits),
                        });
                    }
                    out.push(Line::from(clip_spans(line.spans, width)));
                    line = Line::raw(" ".repeat(left.min(width.saturating_sub(label.width()))));
                } else {
                    line.push_span("   ");
                }
                hits.push((line.width() as u16, label.width() as u16, action));
                line.push_span(Span::styled(label.to_owned(), theme.key_style()));
            }
            if !hits.is_empty() {
                actions.push(RowActions {
                    row: out.len(),
                    hits,
                });
            }
            out.push(Line::from(clip_spans(line.spans, width)));
        };

        if let Some(changes) = &self.changes {
            let mut facts = Vec::new();
            let mut links = vec![
                ("View diff", Action::TaskPatch { id, undo: false }),
                ("Details", Action::TaskDetails(id)),
            ];
            if !self.undone && !changes.historical() && !self.audit.rewound {
                links.push(("Undo", Action::TaskPatch { id, undo: true }));
            }
            let counts = (!self.undone).then(|| self.line_counts()).flatten();
            if let Some((added, removed)) = counts {
                for (n, sign, ink) in [(added, "+", theme.add), (removed, "-", theme.del)] {
                    if n > 0 {
                        facts.push(Span::styled(
                            format!(" {sign}{n}"),
                            Style::default().fg(ink),
                        ));
                    }
                }
            }
            let note = if self.undone {
                ""
            } else if self.audit.rewound || changes.historical() {
                "  View only"
            } else if counts.is_none() {
                "  Partial diff"
            } else {
                ""
            };
            let path_room = label_room(&links, super::text::spans_width(&facts) + 1 + note.width());
            let name = match changes.files.as_slice() {
                [file] if !self.undone => {
                    let path = preview_path(&file.path, self.audit.project.as_deref());
                    let path = sanitize_terminal(&path.to_string_lossy()).replace('\n', " ");
                    directory_label(&path, path_room, theme.ascii())
                }
                _ => self.changes_label(),
            };
            if !facts.is_empty() {
                facts.insert(0, Span::raw(" "));
            }
            facts.insert(0, Span::styled(name, theme.body()));
            if !note.is_empty() {
                facts.push(Span::styled(note, dim));
            }
            result(facts, links);
        }
        if let Some((task, back, _)) = self.command_log_target() {
            let mut links = vec![("View output", Action::CommandLog(task, back))];
            if self.changes.is_none() {
                links.push(("Details", Action::TaskDetails(id)));
            }
            if let Some(command) = self.single_success_command() {
                let command = sanitize_terminal(command).replace('\n', " ");
                let exit = format!("{}exit 0", theme.separator());
                let available = label_room(&links, exit.width());
                let name = super::super::ui::clip_middle(
                    &command,
                    available.min(52),
                    theme.glyphs.ellipsis,
                );
                result(
                    vec![Span::styled(name, theme.body()), Span::styled(exit, dim)],
                    links,
                );
            } else {
                let summary = self.command_summary();
                // The previous task already has its own completed command.
                if task == id || !summary.ends_with(" · exit 0") {
                    result(vec![Span::styled(summary, dim)], links);
                }
            }
        }
        if self.audit.check_configured || (self.changes.is_some() && self.check.is_some()) {
            self.render_check(theme, width, indent, out);
        }
        let mut label = if stats.elapsed && !self.elapsed.is_zero() {
            self.elapsed_label()
        } else {
            String::new()
        };
        if let Some(usage) = &self.audit.usage {
            let separator = if label.is_empty() {
                ""
            } else {
                theme.separator()
            };
            let metrics = usage.label(
                theme.ascii(),
                width.saturating_sub(indent + label.width() + separator.width()),
                stats,
            );
            if !metrics.is_empty() {
                label.push_str(separator);
                label.push_str(&metrics);
            }
        }
        if !label.is_empty() {
            let text = theme.clip(&label, width.saturating_sub(indent));
            let ink = Style::default().fg(theme.faint);
            if let Some(row) = out[top..]
                .last_mut()
                .filter(|l| l.width() + 3 + text.width() <= width)
            {
                row.push_span(Span::styled(format!("   {text}"), ink));
            } else {
                actions.push(RowActions {
                    row: out.len(),
                    hits: vec![(indent as u16, text.width() as u16, Action::TaskDetails(id))],
                });
                out.push(Line::styled(format!("{}{text}", " ".repeat(indent)), ink));
            }
        }
        actions
    }

    fn render_files(
        &self,
        changes: &TaskChanges,
        theme: Theme,
        width: usize,
        indent: usize,
        out: &mut Vec<Line<'static>>,
    ) {
        const PREVIEW: usize = 3;
        let dim = Style::default().fg(theme.dim);
        let ascii = theme.glyphs.prompt == ">";
        let pad = " ".repeat(indent);
        let rail = Span::raw(format!("{pad}  "));
        // Limit the distance between a short filename and its counts on wide screens.
        let budget = width.saturating_sub(rail.width() + 2);
        let cwd = self.audit.project.as_deref();
        for file in changes.files.iter().take(PREVIEW) {
            let mut stats = Vec::new();
            if let Some((added, removed)) = file.line_counts() {
                if added > 0 {
                    stats.push(Span::styled(
                        format!(" +{added}"),
                        Style::default().fg(theme.add),
                    ));
                }
                if removed > 0 {
                    stats.push(Span::styled(
                        format!(" -{removed}"),
                        Style::default().fg(theme.del),
                    ));
                }
            }
            let room = budget.saturating_sub(super::text::spans_width(&stats));
            let path = preview_path(&file.path, cwd);
            let path = sanitize_terminal(&path.to_string_lossy()).replace('\n', " ");
            let path = directory_label(&path, room, ascii);
            let gap = room.saturating_sub(path.width());
            let mut row = vec![rail.clone(), Span::styled(path, theme.body())];
            if !stats.is_empty() {
                row.push(Span::raw(" ".repeat(gap)));
                row.extend(stats);
            }
            out.push(Line::from(clip_spans(row, width)));
        }
        if changes.files.len() > PREVIEW {
            let more = changes.files.len() - PREVIEW;
            let label = format!("{} {more} more", theme.glyphs.ellipsis);
            out.push(Line::from(clip_spans(
                vec![rail, Span::styled(label, dim)],
                width,
            )));
        }
    }

    fn render_check(
        &self,
        theme: Theme,
        width: usize,
        indent: usize,
        out: &mut Vec<Line<'static>>,
    ) {
        let dim = Style::default().fg(theme.dim);
        let mut row = vec![Span::raw(" ".repeat(indent + 2))];
        if let Some(check) = &self.check {
            let (mark, color) = if check.passed {
                (theme.glyphs.ok, theme.ok)
            } else {
                (theme.glyphs.err, theme.err)
            };
            row.push(Span::styled(
                format!("{mark} {}", check.label()),
                Style::default().fg(color),
            ));
            let command = sanitize_terminal(&check.command).replace('\n', " ");
            row.push(Span::styled(format!("  {command}"), dim));
        } else {
            row.push(Span::styled(
                self.unrun_check(),
                Style::default().fg(theme.warn),
            ));
        }
        out.push(Line::from(clip_spans(row, width)));
    }

    fn change_actions(
        &self,
        changes: &TaskChanges,
        theme: Theme,
        width: usize,
        indent: usize,
        out: &mut Vec<Line<'static>>,
    ) -> Option<RowActions> {
        let id = self.id;
        let mut row = Line::raw(" ".repeat(indent + 2));
        let mut hits = Vec::new();
        for (label, action) in [
            ("View diff", ComposerAction::TaskPatch { id, undo: false }),
            ("Details", ComposerAction::TaskDetails(id)),
            ("Undo", ComposerAction::TaskPatch { id, undo: true }),
        ] {
            match action {
                ComposerAction::TaskPatch { undo: true, .. }
                    if changes.historical() || self.audit.rewound =>
                {
                    continue
                }
                // The recovery row already links to the task and its error details.
                ComposerAction::TaskDetails(_) if self.status.failure().is_some() => continue,
                _ => {}
            }
            let item = format!("{} {label}", theme.glyphs.open);
            let gap = if hits.is_empty() { "" } else { "   " };
            if row.width() + gap.len() + item.width() > width {
                break;
            }
            row.spans.push(Span::raw(gap));
            hits.push((row.width() as u16, item.width() as u16, action));
            row.spans.push(Span::styled(item, theme.key_style()));
        }
        if hits.is_empty() {
            return None;
        }
        let actions = RowActions {
            row: out.len(),
            hits,
        };
        out.push(row);
        Some(actions)
    }

    fn recovery_actions(
        &self,
        theme: Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
        actions: &mut Vec<RowActions>,
    ) {
        let mut items = Vec::new();
        let failure = self.status.failure();
        let retry = if self.audit.goal_mode {
            ("/goal", ComposerAction::Command("goal"))
        } else {
            ("/retry", ComposerAction::Command("retry"))
        };
        if self.audit.goal_mode {
            items.push(retry.clone());
        } else {
            if self.check_failed() {
                items.push(("Continue fix", ComposerAction::Command("retry continue")));
                items.push(("Check output", ComposerAction::Command("retry check")));
            } else if self.audit.has_text || !self.audit.tools.is_empty() {
                items.push(("/retry continue", ComposerAction::Command("retry continue")));
            }
            if let Some((key, label)) = failure.and_then(Failure::recovery_command) {
                if key != "retry edit" {
                    items.push((label, ComposerAction::Command(key)));
                }
                if key == "compact" {
                    items.push(("New chat", ComposerAction::Command("new")));
                }
            }
            if self.pending_followup() {
                items.push(("/retry only", ComposerAction::Command("retry")));
                items.push(("/retry queue", ComposerAction::Command("retry queue")));
                items.push(("/retry skip", ComposerAction::Command("retry skip")));
            } else {
                items.push(("/retry", ComposerAction::Command("retry")));
            }
            if self.audit.queued || self.status != TaskStatus::Cancelled || width < 54 {
                items.push(("/retry edit", ComposerAction::Command("retry edit")));
            }
        }
        if self.audit.waiting > 0 {
            items.push(("/queue", ComposerAction::Command("queue")));
        }
        // At minimum widths keep short hit targets, even when no labels fit.
        if width < pad.len() + 16 {
            for (label, action) in [
                retry,
                (
                    "Details",
                    failure.map_or(ComposerAction::TaskDetails(self.id), |_| {
                        ComposerAction::FailureDetails(self.id)
                    }),
                ),
                ("More", ComposerAction::TaskDetails(self.id)),
            ] {
                if label.len() > width {
                    continue;
                }
                let left = pad.len().min(width - label.len());
                actions.push(RowActions {
                    row: out.len(),
                    hits: vec![(left as u16, label.len() as u16, action)],
                });
                out.push(Line::styled(
                    format!("{}{label}", " ".repeat(left)),
                    theme.key_style(),
                ));
            }
            return;
        }
        if failure.is_some() {
            let index = if width < 54 {
                1.min(items.len())
            } else {
                items.len()
            };
            items.insert(index, ("Details", ComposerAction::FailureDetails(self.id)));
        }
        let mut line = Line::raw(pad.to_owned());
        let mut hits = Vec::new();
        let mut rows = 0;
        let max_rows = if width < 54 { 2 } else { 3 };
        for (label, action) in items {
            if line.width() + label.width() + 6 > width && !hits.is_empty() {
                if rows + 1 >= max_rows {
                    break;
                }
                actions.push(RowActions {
                    row: out.len(),
                    hits: std::mem::take(&mut hits),
                });
                out.push(line);
                rows += 1;
                line = Line::raw(pad.to_owned());
            }
            if line.width() + label.width() + 6 > width {
                continue;
            }
            hits.push((line.width() as u16, label.width() as u16, action));
            line.spans.push(Span::styled(label, theme.key_style()));
            line.spans.push(Span::raw("  "));
        }
        hits.push((line.width() as u16, 4, ComposerAction::TaskDetails(self.id)));
        line.spans.push(Span::styled("More", theme.key_style()));
        actions.push(RowActions {
            row: out.len(),
            hits,
        });
        out.push(line);
    }
}

#[test]
fn receipt_preview_only_shortens_files_inside_the_working_directory() {
    let base = std::env::temp_dir();
    let cwd = base.join("project");
    let relative = Path::new("src/greeting.py");
    let file = cwd.join(relative);
    assert_eq!(preview_path(&file, Some(&cwd)), relative);
    assert_eq!(preview_path(relative, Some(&cwd)), relative);
    for outside in [
        base.join("project-old/greeting.py"),
        cwd.join("../greeting.py"),
    ] {
        assert_eq!(preview_path(&outside, Some(&cwd)), outside);
    }
}

#[cfg(test)]
mod results {
    use super::*;
    use crate::config::Stats;

    fn completed() -> TaskReceipt {
        TaskReceipt {
            audit: TaskAudit::default(),
            id: 7,
            goal: "Check".into(),
            elapsed: Duration::from_secs(2),
            status: TaskStatus::Completed,
            check: None,
            changes: None,
            undone: false,
        }
    }

    fn draw(
        receipt: &TaskReceipt,
        latest: bool,
        width: usize,
        stats: Stats,
    ) -> (String, Vec<ComposerAction>) {
        let mut lines = Vec::new();
        let rows = receipt.render(Theme::default(), width, 2, &mut lines, latest, stats);
        let mut links = Vec::new();
        for row in rows {
            for (x, n, action) in row.hits {
                assert!(n > 0 && usize::from(x + n) <= lines[row.row].width());
                links.push(action);
            }
        }
        assert!(lines.iter().all(|line| line.width() <= width));
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        (text, links)
    }

    #[test]
    fn net_file_counts_and_actions_survive_reflow_and_history() {
        let root = std::env::temp_dir().join(format!("kazi-net-result-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let cp = crate::tools::checkpoint::Checkpointing::new(root.join("store"));
        let epoch = cp.open_task_epoch("edit", 0, 0);
        let path = root.join("同步.txt");
        std::fs::write(&path, "15\n").unwrap();
        for value in ["20\nunused\n", "30\n"] {
            cp.snapshot(&path);
            std::fs::write(&path, value).unwrap();
        }
        let mut receipt = completed();
        receipt.audit.project = Some(root.clone());
        receipt.changes = cp.task_changes(epoch).unwrap();
        let other = root.join("extra.txt");
        cp.snapshot(&other);
        std::fs::write(&other, "added\n").unwrap();
        let multi = cp.task_changes(epoch).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        for width in [26, 40, 80, 120] {
            for latest in [true, false] {
                assert!(receipt.show_inline(latest, Stats::default()));
                let (text, links) = draw(&receipt, latest, width, Stats::default());
                assert!(
                    text.contains("同步.txt  +1 -1") && !text.contains("Task #"),
                    "{text}"
                );
                assert_eq!(
                    links,
                    [
                        ComposerAction::TaskPatch { id: 7, undo: false },
                        ComposerAction::TaskDetails(7),
                        ComposerAction::TaskPatch { id: 7, undo: true },
                    ]
                );
                if width >= 80 {
                    assert_eq!(text.lines().count(), 1);
                }
            }
        }
        receipt.changes = multi;
        let (text, _) = draw(&receipt, true, 80, Stats::default());
        assert!(text.contains("2 files changed  +2 -1"), "{text}");
        assert!(!text.contains("同步.txt") && !text.contains("extra.txt"));
        let replay: TaskReceipt =
            serde_json::from_slice(&serde_json::to_vec(&receipt).unwrap()).unwrap();
        let (text, links) = draw(&replay, false, 80, Stats::default());
        assert!(
            text.contains("View only") && !text.contains("Undo"),
            "{text}"
        );
        assert_eq!(links.len(), 2);
        receipt.undone = true;
        let (text, links) = draw(&receipt, false, 80, Stats::default());
        assert!(
            text.contains("2 files reverted") && !text.contains("+2"),
            "{text}"
        );
        assert_eq!(links.len(), 2);
    }

    #[test]
    fn command_result_keeps_the_log_and_does_not_claim_verification() {
        let mut receipt = completed();
        let command = "python -u verify.py";
        receipt.audit.tool_started(7, "run", "run_command", command);
        receipt.audit.tool_ended("run", "done", false);
        receipt.audit.record_command(
            "run",
            &crate::llm::CommandRecord {
                command: command.into(),
                code: Some(0),
                ..Default::default()
            },
        );
        receipt.audit.usage = Some(TurnUsage {
            usd: Some(0.02),
            ..Default::default()
        });
        assert!(receipt.condensed());
        assert_eq!(receipt.single_success_command(), Some(command));
        for latest in [true, false] {
            assert!(receipt.show_inline(latest, Stats::default()));
            let (text, links) = draw(&receipt, latest, 80, Stats::default());
            assert_eq!(text.lines().count(), 1);
            assert!(text.contains("python -u verify.py · exit 0"), "{text}");
            assert!(
                !text.contains("Check passed")
                    && !text.contains("Task #")
                    && !text.contains("$0.02")
            );
            assert_eq!(
                links,
                [
                    ComposerAction::CommandLog(7, 1),
                    ComposerAction::TaskDetails(7)
                ]
            );
        }
        receipt.id = 8;
        assert_eq!(receipt.single_success_command(), None);
        assert!(!receipt.show_inline(false, Stats::default()));
        assert!(draw(&receipt, true, 80, Stats::default()).0.is_empty());
        receipt.id = 7;
        receipt.audit.check_configured = true;
        let (text, _) = draw(
            &receipt,
            false,
            80,
            Stats {
                cost: true,
                ..Default::default()
            },
        );
        assert!(
            text.contains("Check configured but not run") && text.contains("$0.02"),
            "{text}"
        );
        receipt
            .audit
            .notes
            .push("Permission · Blocked · write".into());
        assert!(!receipt.condensed());
        let (text, _) = draw(&receipt, true, 80, Stats::default());
        assert!(
            text.contains("denied/blocked") && text.contains("Check configured but not run"),
            "{text}"
        );
    }

    #[test]
    fn multiple_commands_and_background_work_keep_individual_rows() {
        for (code, background, condensed) in [
            (Some(0), false, true),
            (None, true, true),
            (Some(2), false, false),
        ] {
            let mut receipt = completed();
            for command in ["first", "second"] {
                receipt
                    .audit
                    .tool_started(7, command, "run_command", command);
                receipt.audit.tool_ended(command, "", false);
                receipt.audit.record_command(
                    command,
                    &crate::llm::CommandRecord {
                        command: command.into(),
                        code,
                        background,
                        ..Default::default()
                    },
                );
                if command == "second" || code != Some(0) {
                    assert!(receipt.single_success_command().is_none());
                }
                assert_eq!(receipt.condensed(), condensed);
            }
            let (text, links) = draw(&receipt, true, 80, Stats::default());
            assert!(!text.contains("exit 0"), "{text}");
            assert!(text.contains("2 commands"), "{text}");
            assert!(links.contains(&ComposerAction::TaskDetails(7)));
        }
    }
}

#[test]
fn optional_receipt_fields_are_independent_and_missing_counts_are_not_zeroes() {
    use crate::config::Stats;
    let usage = TurnUsage {
        input: 3100,
        output: 36,
        cached: 2300,
        usd: Some(0.032),
    };
    for bits in 0..16 {
        let prefs = Stats {
            input: bits & 1 != 0,
            output: bits & 2 != 0,
            cache: bits & 4 != 0,
            cost: bits & 8 != 0,
            ..Default::default()
        };
        let line = usage.label(false, 80, prefs);
        assert_eq!(line.contains("↑3.1k"), prefs.input);
        assert_eq!(line.contains("↓36"), prefs.output);
        assert_eq!(line.contains("cache 2.3k"), prefs.cache);
        assert_eq!(line.contains("$0.03"), prefs.cost);
        assert_eq!(!line.is_empty(), usage.selected(prefs));
    }
    let sparse = TurnUsage {
        input: 42,
        ..Default::default()
    };
    assert_eq!(sparse.details(), "42 in");
    let both = Stats {
        input: true,
        output: true,
        ..Default::default()
    };
    assert_eq!(sparse.label(false, 80, both), "↑42");
    assert!(TurnUsage::default().label(false, 80, both).is_empty());
}
