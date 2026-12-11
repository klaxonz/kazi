use std::fmt::Write as _;
use std::time::Duration;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tools::checkpoint::TaskChanges;

use super::super::theme::{sanitize_terminal, Theme};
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
    pub(in crate::agent::tui) fn action_label(&self) -> &'static str {
        if self.changes.is_some() {
            "Changes & task actions"
        } else {
            "Task details"
        }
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
        format!("{count} tracked {files} {action}")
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
        let (mark, color) = match self.status {
            TaskStatus::Completed => (theme.glyphs.ok, theme.ok),
            TaskStatus::Cancelled => (theme.glyphs.warn_tri, theme.warn),
            TaskStatus::Failed => (theme.glyphs.err, theme.err),
        };
        let dim = Style::default().fg(theme.dim);
        let mut heading = vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(
                format!("{mark} {}", self.status.label()),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" · {}", self.elapsed_label()), dim),
        ];
        if let Some(goal) = self
            .goal
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
        {
            heading.push(Span::styled(" · ", dim));
            heading.push(Span::styled(
                sanitize_terminal(goal),
                Style::default().fg(theme.text),
            ));
        }

        let padding = " ".repeat(indent + 2);
        let mut facts = vec![Span::raw(padding.clone())];
        if let Some(check) = &self.check {
            let color = if check.passed { theme.ok } else { theme.warn };
            facts.push(Span::styled(check.label(), Style::default().fg(color)));
            facts.push(Span::styled(" · ", dim));
        }
        facts.push(Span::styled(self.changes_label(), dim));
        let action = vec![
            Span::raw(padding),
            Span::styled(
                format!("{} {}", theme.glyphs.open, self.action_label()),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::UNDERLINED),
            ),
        ];
        out.extend(
            [heading, facts, action]
                .into_iter()
                .map(|spans| Line::from(clip_spans(spans, width))),
        );
    }
}
