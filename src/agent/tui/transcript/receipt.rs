use std::fmt::Write as _;
use std::time::Duration;

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::tools::checkpoint::TaskChanges;

use super::super::theme::Theme;
use super::clip_spans;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent::tui) enum TaskStatus {
    Completed,
    Cancelled,
    Failed,
}

impl TaskStatus {
    pub(in crate::agent::tui) fn label(self) -> &'static str {
        match self {
            Self::Completed => "Task complete",
            Self::Cancelled => "Task cancelled",
            Self::Failed => "Task failed",
        }
    }
}

#[derive(Debug)]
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

#[derive(Debug)]
pub(in crate::agent::tui) struct TaskReceipt {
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
    pub(super) fn show_inline(&self) -> bool {
        self.status != TaskStatus::Completed || self.changes.is_some() || self.check_failed()
    }

    fn check_failed(&self) -> bool {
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
            self.status.label(),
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
        text
    }

    pub(super) fn render(
        &self,
        theme: Theme,
        width: usize,
        indent: usize,
        out: &mut Vec<Line<'static>>,
    ) {
        let status = match self.status {
            TaskStatus::Completed => None,
            TaskStatus::Cancelled => Some(Span::styled(
                self.status.label(),
                Style::default().fg(theme.warn),
            )),
            TaskStatus::Failed => Some(Span::styled(
                self.status.label(),
                Style::default().fg(theme.err),
            )),
        };
        let check = self
            .check_failed()
            .then(|| Span::styled("Check failed", Style::default().fg(theme.err)));
        let dim = Style::default().fg(theme.dim);
        let changes = self
            .changes
            .as_ref()
            .map(|_| Span::styled(self.changes_label(), dim));
        let mut spans = vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(
                format!("{} ", theme.glyphs.open),
                Style::default().fg(theme.accent),
            ),
        ];
        for (index, fact) in [status, check, changes].into_iter().flatten().enumerate() {
            if index > 0 {
                spans.push(Span::styled(" · ", dim));
            }
            spans.push(fact);
        }
        out.push(Line::from(clip_spans(spans, width)));
    }
}
