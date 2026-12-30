use std::fmt::Write as _;
use std::path::{Component, Path};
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

    /// Keep ordinary usage with the current answer. Older counters stay in
    /// /tasks. Changes, failed checks and interrupted work remain actionable.
    pub(super) fn show_inline(&self, latest: bool, stats: crate::config::Stats) -> bool {
        self.status != TaskStatus::Completed
            || self.changes.is_some()
            || self.restricted() > 0
            || self.check_failed()
            || self.command_warning()
            || (latest && (self.audit.check_configured || self.command_log_target().is_some()))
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
        let simple = self.status == TaskStatus::Completed
            && self.changes.is_none()
            && commands.is_empty()
            && !self.audit.check_configured
            && !self.check_failed()
            && self.restricted() == 0;
        if simple {
            let mut label = if stats.elapsed && !self.elapsed.is_zero() {
                self.elapsed_label()
            } else {
                String::new()
            };
            if let Some(usage) = &self.audit.usage {
                let metrics = usage.label(
                    theme.ascii(),
                    width.saturating_sub(
                        indent
                            + label.len()
                            + if label.is_empty() {
                                0
                            } else {
                                separator.width()
                            },
                    ),
                    stats,
                );
                if !metrics.is_empty() {
                    if !label.is_empty() {
                        label.push_str(separator);
                    }
                    label.push_str(&metrics);
                }
            }
            if label.is_empty() {
                return actions;
            }
            let text = theme.clip(&label, width.saturating_sub(indent));
            actions.push(RowActions {
                row: top,
                hits: vec![(
                    indent as u16,
                    text.width() as u16,
                    ComposerAction::TaskDetails(self.id),
                )],
            });
            out.push(Line::styled(
                format!("{}{text}", " ".repeat(indent)),
                Style::default().fg(theme.faint),
            ));
            return actions;
        }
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
                let label = if self.check_failed() || warning {
                    format!("Task #{}", self.id)
                } else {
                    format!("Task #{} completed", self.id)
                };
                Some(Span::styled(
                    label,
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
        } else if changed.is_some() && self.status == TaskStatus::Completed && !self.check_failed()
        {
            (theme.glyphs.ok, theme.ok)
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
        if latest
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
        let cwd = std::env::current_dir().ok();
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
            let path = preview_path(&file.path, cwd.as_deref());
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
            row.push(Span::styled(self.unrun_check(), dim));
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
                ComposerAction::TaskPatch { undo: true, .. } if changes.historical() => continue,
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
