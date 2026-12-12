use std::fmt::Write as _;
use std::time::Duration;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::tools::checkpoint::TaskChanges;

use super::super::composer::ComposerAction;
use super::super::failure::Failure;
use super::super::overlay::wrap_identifier;
use super::super::theme::Theme;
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

pub(in crate::agent::tui) struct FailureActions {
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

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(in crate::agent::tui) struct TaskAudit {
    pub notes: Vec<String>,
    pub boundary: Option<(usize, usize)>,
    pub epoch: Option<u64>,
    pub queued: bool,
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

impl TaskReceipt {
    pub(in crate::agent::tui) fn review_before_retry(&self) -> bool {
        self.status == TaskStatus::Cancelled
            || self.status.failure().is_some_and(|failure| failure.partial)
            || (self.changes.is_some() && !self.undone)
    }

    pub(in crate::agent::tui) fn outcome(&self) -> &str {
        if self.status == TaskStatus::Completed && self.check_failed() {
            "Finished with a failed check"
        } else {
            self.status.label()
        }
    }

    pub(super) fn show_inline(&self) -> bool {
        self.status != TaskStatus::Completed || self.changes.is_some() || self.check_failed()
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

    pub(super) fn plain(&self) -> String {
        let mut text = format!(
            "{} · {}\n{}\n{}",
            self.outcome(),
            self.elapsed_label(),
            self.goal,
            self.changes_label(),
        );
        if let Some(check) = &self.check {
            let _ = write!(text, "\n{} · {}", check.label(), check.command);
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
    ) -> Option<FailureActions> {
        let dim = Style::default().fg(theme.dim);
        let separator = if theme.glyphs.prompt == ">" {
            " | "
        } else {
            " · "
        };
        let failure = self.status.failure();
        let expanded = latest && failure.is_some();
        let status = match &self.status {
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
        let check = self
            .check_failed()
            .then(|| Span::styled("Check failed", Style::default().fg(theme.err)));
        let changes = self
            .changes
            .as_ref()
            .map(|_| Span::styled(self.changes_label(), dim));
        let (mark, color) = if expanded {
            (theme.glyphs.err, theme.err)
        } else {
            (theme.glyphs.open, theme.accent)
        };
        let mut spans = vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(format!("{mark} "), Style::default().fg(color)),
        ];
        for (index, fact) in [status, http, check, changes]
            .into_iter()
            .flatten()
            .enumerate()
        {
            if index > 0 {
                spans.push(Span::styled(separator, dim));
            }
            spans.push(fact);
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
        out.push(Line::from(clip_spans(spans, width)));
        let failure = failure.filter(|_| latest)?;
        let pad = " ".repeat(indent + 2);
        let available = width.saturating_sub(pad.len()).min(78);
        for (text, style) in [(&*failure.reason, theme.body()), (&*failure.hint, dim)] {
            for row in wrap_identifier(text, available, 2) {
                out.push(Line::from(vec![
                    Span::raw(pad.clone()),
                    Span::styled(row, style),
                ]));
            }
        }
        Some(self.render_actions(failure, theme, available, pad, out))
    }

    fn render_actions(
        &self,
        failure: &Failure,
        theme: Theme,
        available: usize,
        pad: String,
        out: &mut Vec<Line<'static>>,
    ) -> FailureActions {
        let mut actions = FailureActions {
            row: out.len(),
            hits: Vec::new(),
        };
        let mut line = Line::raw(pad);
        let details = format!("{} Details", theme.glyphs.open);
        let retry = if self.review_before_retry() {
            ("task", "Review work")
        } else {
            ("retry", "Resend")
        };
        let commands = [failure.command, Some(retry)];
        let full_width = commands
            .iter()
            .flatten()
            .map(|(key, label)| key.len() + label.len() + 5)
            .sum::<usize>()
            + details.width();
        let show_labels = full_width <= available;
        let gap = if show_labels { "   " } else { "  " };
        let mut remaining = available.saturating_sub(details.width());
        for (key, label) in commands.into_iter().flatten() {
            let length = key.len() + 1 + if show_labels { label.len() + 1 } else { 0 };
            if length + gap.len() > remaining {
                continue;
            }
            actions.hits.push((
                line.width() as u16,
                length as u16,
                ComposerAction::Command(key),
            ));
            line.spans.push(Span::styled(
                format!("/{key}"),
                theme.key_style().add_modifier(Modifier::BOLD),
            ));
            if show_labels {
                line.spans.push(Span::styled(
                    format!(" {label}"),
                    Style::default().fg(theme.dim),
                ));
            }
            line.spans.push(Span::raw(gap));
            remaining -= length + gap.len();
        }
        let details = if details.width() <= available {
            details.as_str()
        } else {
            "Details"
        };
        actions.hits.push((
            line.width() as u16,
            details.width() as u16,
            ComposerAction::FailureDetails(self.id),
        ));
        line.spans
            .push(Span::styled(details.to_owned(), theme.key_style()));
        out.push(line);
        actions
    }
}
