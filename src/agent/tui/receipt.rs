use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::overlay::{Hit, OutputView, ReaderKind};
use super::transcript::{TaskReceipt, TaskStatus};
use super::Screen;

#[derive(Clone, Debug)]
pub(super) struct ReceiptPanel {
    pub(super) id: u64,
    pub(super) cursor: usize,
    pub(super) reader: OutputView,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReceiptAction {
    Details,
    FixCheck,
    Changes,
    Audit,
    Undo,
    Retry,
    Edit,
    Resume,
    RetryQueue,
    Skip,
    Continue,
}

impl ReceiptAction {
    fn label(self) -> &'static str {
        match self {
            Self::Details => "View error details",
            Self::FixCheck => "Draft a fix for the failed check",
            Self::Changes => "View changes",
            Self::Audit => "View task record and patch",
            Self::Undo => "Undo task changes…",
            Self::Retry => "Run this task again",
            Self::Edit => "Edit original prompt",
            Self::Resume => "Continue with saved results",
            Self::RetryQueue => "Retry first, then continue queue",
            Self::Skip => "Skip first and continue…",
            Self::Continue => "Back to conversation",
        }
    }

    pub(super) fn unavailable(
        self,
        receipt: &TaskReceipt,
        screen: &Screen,
    ) -> Option<&'static str> {
        match self {
            Self::Retry | Self::Edit | Self::Resume | Self::RetryQueue | Self::Skip
                if receipt.audit.superseded =>
            {
                Some("Earlier attempt")
            }
            Self::Resume if receipt.id != screen.current_task || receipt.audit.turn.is_none() => {
                Some("Context unavailable")
            }
            Self::Edit | Self::Resume | Self::RetryQueue | Self::Skip if screen.busy => {
                Some("Task running")
            }
            Self::Retry | Self::FixCheck | Self::Undo if receipt.audit.rewound => {
                Some("Rewound · view only")
            }
            Self::Undo if receipt.undone => Some("Already undone"),
            Self::Undo
                if receipt
                    .changes
                    .as_ref()
                    .is_some_and(|changes| changes.historical()) =>
            {
                Some("Archived · view only")
            }
            Self::FixCheck if !screen.input.text.is_empty() => Some("Draft in use"),
            Self::FixCheck if receipt.undone => Some("Changes undone"),
            Self::Undo | Self::Retry | Self::FixCheck if screen.busy => {
                Some("Available when work finishes")
            }
            Self::Edit | Self::Resume | Self::Retry | Self::RetryQueue | Self::Skip
                if receipt.pending_followup() =>
            {
                match screen.queued_attempt(receipt) {
                    Some(0) => None,
                    Some(_) if self == Self::Edit => None,
                    Some(_) => Some("Review order in /queue"),
                    None => Some("No longer in /queue"),
                }
            }
            _ => None,
        }
    }
}

impl ReceiptPanel {
    pub(super) fn shortcuts(&self, screen: &Screen) -> Option<&'static str> {
        let receipt = screen.transcript.task_receipt(self.id)?;
        let actions = Self::actions(receipt);
        let action = actions.get(self.cursor.min(actions.len().saturating_sub(1)))?;
        Some(if action.unavailable(receipt, screen).is_some() {
            "↑↓ move · Ctrl+F find · c copy · PgUp/PgDn · Esc back"
        } else {
            "↑↓ move · Enter select · Ctrl+F find · c copy · Esc back"
        })
    }

    fn new(receipt: &TaskReceipt) -> Self {
        use std::fmt::Write;
        let id = receipt.id;
        let mut text = format!(
            "{} · {:.1}s",
            receipt.outcome(),
            receipt.elapsed.as_secs_f64()
        );
        if let Some(failure) = receipt.status.failure() {
            if let Some(code) = failure.status {
                let _ = write!(text, "  HTTP {code}");
            }
            let _ = write!(text, "\nReason   {}\n{}", failure.reason, failure.hint);
        }
        let _ = write!(
            text,
            "\nGoal     {}\nChanges  {}",
            receipt.goal,
            receipt.changes_label()
        );
        if let Some(changes) = &receipt.changes {
            let _ = write!(text, " · /diff task {}", changes.epoch);
        }
        if let Some(usage) = receipt
            .audit
            .usage
            .as_ref()
            .map(|v| v.details())
            .filter(|s| !s.is_empty())
        {
            let _ = write!(text, "\nUsage    {usage}");
        }
        let commands = receipt.command_summary();
        if !commands.is_empty() {
            let _ = write!(text, "\nCommands {commands}");
        }
        if let Some(check) = &receipt.check {
            let status = if check.passed { "passed" } else { "failed" };
            let _ = write!(text, "\nCheck {status} · {}", check.command);
        } else if receipt.audit.check_configured {
            text.push('\n');
            text.push_str(receipt.unrun_check());
        }
        if let Some(parent) = receipt.audit.retry_of {
            let _ = write!(text, "\nPrevious attempt · /task {parent}");
        }
        for tool in &receipt.audit.tools {
            let _ = write!(text, "\n{}", tool.label());
        }
        for note in &receipt.audit.notes {
            if note.starts_with("Command ") || note.starts_with("Checklist\n") {
                let _ = write!(text, "\n\n{}", super::theme::sanitize_terminal(note));
            }
        }
        if receipt.audit.rewound {
            text.push_str("\nRewound · original task record");
        } else if receipt.review_before_retry() {
            text.push_str("\nRunning again may repeat earlier actions.");
        }
        Self {
            id,
            cursor: 0,
            reader: OutputView::document(format!("Task {id} details"), text, ReaderKind::Task),
        }
    }

    pub(super) fn refresh(&mut self, receipt: &TaskReceipt) {
        self.reader = Self::new(receipt).reader;
    }

    pub(super) fn actions(receipt: &TaskReceipt) -> &'static [ReceiptAction] {
        use ReceiptAction::{
            Audit, Changes, Continue, Details, Edit, FixCheck, Resume, Retry, RetryQueue, Skip,
            Undo,
        };
        if receipt.audit.rewound {
            return match (
                receipt.status.failure().is_some(),
                receipt.changes.is_some(),
            ) {
                (true, true) => &[Details, Changes, Audit, Continue],
                (true, false) => &[Details, Audit, Continue],
                (false, true) => &[Changes, Audit, Continue],
                (false, false) => &[Audit, Continue],
            };
        }
        if receipt.pending_followup() {
            return if receipt.changes.is_some() {
                &[
                    Retry, RetryQueue, Edit, Skip, Resume, Changes, Undo, Audit, Continue,
                ]
            } else {
                &[Retry, RetryQueue, Edit, Skip, Resume, Audit, Continue]
            };
        }
        match (
            receipt.status.failure().is_some(),
            receipt.changes.is_some(),
        ) {
            (true, true) => &[Changes, Resume, Edit, Undo, Details, Audit, Retry, Continue],
            (true, false) => &[Details, Edit, Resume, Audit, Retry, Continue],
            (false, true) if receipt.status == TaskStatus::Completed && receipt.check_failed() => {
                &[
                    Changes, FixCheck, Edit, Resume, Audit, Undo, Retry, Continue,
                ]
            }
            (false, false) if receipt.status == TaskStatus::Completed && receipt.check_failed() => {
                &[FixCheck, Edit, Resume, Audit, Retry, Continue]
            }
            (false, true) if receipt.interrupted() => {
                &[Changes, Resume, Edit, Undo, Retry, Audit, Continue]
            }
            (false, false) if receipt.interrupted() => &[Resume, Retry, Edit, Audit, Continue],
            (false, true) => &[Changes, Audit, Undo, Retry, Edit, Continue],
            (false, false) if receipt.review_before_retry() => &[Continue, Audit, Retry],
            (false, false) => &[Audit, Retry, Continue],
        }
    }

    pub(super) fn move_cursor(&mut self, delta: isize, count: usize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
    }
}

pub(super) fn draw(
    f: &mut Frame,
    area: Rect,
    screen: &Screen,
    panel: &ReceiptPanel,
) -> Option<Hit> {
    let receipt = screen.transcript.task_receipt(panel.id)?;
    let theme = screen.theme;
    let actions = ReceiptPanel::actions(receipt);
    let selected = panel.cursor.min(actions.len() - 1);
    let keys = if screen.menu_keys {
        screen.keymap.remap("reader", panel.shortcuts(screen)?)
    } else {
        String::new()
    };
    let (list, footer) = panel
        .reader
        .draw(f, area, theme, actions.len() as u16, &keys, None);
    let action_height = list.height;
    let start = (selected + 1).saturating_sub(action_height as usize);
    let muted = Style::default().fg(theme.dim);
    let text = theme.body();
    for (offset, action) in actions
        .iter()
        .enumerate()
        .skip(start)
        .take(action_height as usize)
    {
        let focused = offset == selected;
        let marker = if focused { theme.glyphs.prompt } else { " " };
        let unavailable = action.unavailable(receipt, screen);
        let style = if focused {
            theme.selection()
        } else if unavailable.is_some() {
            muted
        } else {
            text
        };
        let label = if let Some(reason) = unavailable {
            format!(" {marker} {} · {reason}", action.label())
        } else {
            format!(" {marker} {}", action.label())
        };
        f.render_widget(
            Paragraph::new(label).style(style),
            Rect {
                y: list.y + (offset - start) as u16,
                height: 1,
                ..list
            },
        );
    }
    Some(Hit {
        step: 1,
        area: list,
        start,
        shown: action_height as usize,
        feedback: None,
        footer,
    })
}

impl Screen {
    pub(super) fn leave_task_details(&mut self) {
        self.close_overlay();
        if matches!(self.overlay, Some(super::overlay::Overlay::Tasks(_))) {
            self.close_overlay();
        }
    }

    pub(super) fn open_task_patch(&mut self, id: u64, undo: bool) {
        let Some(receipt) = self.transcript.task_receipt(id) else {
            return;
        };
        let Some(changes) = &receipt.changes else {
            return;
        };
        if undo {
            if let Some(reason) = ReceiptAction::Undo.unavailable(receipt, self) {
                self.flash(reason);
                return;
            }
        }
        self.open_task_diff(Some(changes.epoch));
        if let Some(super::overlay::Overlay::Diff(diff)) = &mut self.overlay {
            diff.confirm_undo = undo && diff.undo_epoch.is_some();
        }
    }

    pub(super) fn draft_check_fix(&mut self, id: u64) {
        let Some(receipt) = self.transcript.task_receipt(id) else {
            return;
        };
        if ReceiptAction::FixCheck.unavailable(receipt, self).is_some() {
            return;
        }
        let Some(check) = receipt.check.as_ref().filter(|check| !check.passed) else {
            return;
        };
        let command = super::theme::sanitize_terminal(&check.command);
        self.input.set_text(format!(
            "Investigate why `{command}` failed, fix the cause, then rerun the check and report the result."
        ));
        self.leave_task_details();
        self.focus_input();
    }

    pub(super) fn open_failure_details(&mut self, id: u64) {
        let Some(failure) = self
            .transcript
            .task_receipt(id)
            .and_then(|receipt| receipt.status.failure())
        else {
            return;
        };
        let title = format!("Task {id}");
        let diagnostic = failure.diagnostic();
        let raw = if failure.details.is_empty() {
            diagnostic.clone()
        } else {
            failure.details.clone()
        };
        let view = super::overlay::OutputView::diagnostic(title, raw, diagnostic)
            .subtitle("Error details");
        self.open_reader(super::overlay::Overlay::Output(view));
    }

    pub(super) fn open_task_receipt(&mut self, id: Option<u64>) {
        let receipt = match id {
            Some(id) => self.transcript.task_receipt(id),
            None => self.transcript.last_task_receipt(),
        };
        if let Some(receipt) = receipt {
            let panel = ReceiptPanel::new(receipt);
            self.open_reader(super::overlay::Overlay::Receipt(panel));
        } else {
            self.flash("No task receipt in this conversation view");
        }
    }
}
