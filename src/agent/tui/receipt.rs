use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::overlay::{centred, clear_block, wrap_identifier, Hit};
use super::transcript::{Level, TaskReceipt, TaskStatus};
use super::{first_lines, Screen};

#[derive(Clone, Copy, Debug)]
pub(super) struct ReceiptPanel {
    pub(super) id: u64,
    pub(super) cursor: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReceiptAction {
    Details,
    FixCheck,
    Changes,
    Audit,
    Undo,
    Retry,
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
            Self::Continue => "Back to conversation",
        }
    }

    pub(super) fn unavailable(
        self,
        receipt: &TaskReceipt,
        screen: &Screen,
    ) -> Option<&'static str> {
        match self {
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
            _ => None,
        }
    }
}

impl ReceiptPanel {
    pub(super) fn actions(receipt: &TaskReceipt) -> &'static [ReceiptAction] {
        use ReceiptAction::{Audit, Changes, Continue, Details, FixCheck, Retry, Undo};
        match (
            receipt.status.failure().is_some(),
            receipt.changes.is_some(),
        ) {
            (true, true) => &[Details, Changes, Audit, Undo, Retry, Continue],
            (true, false) => &[Details, Audit, Retry, Continue],
            (false, true) if receipt.status == TaskStatus::Completed && receipt.check_failed() => {
                &[Changes, FixCheck, Audit, Undo, Retry, Continue]
            }
            (false, false) if receipt.status == TaskStatus::Completed && receipt.check_failed() => {
                &[FixCheck, Audit, Retry, Continue]
            }
            (false, true) => &[Changes, Audit, Undo, Retry, Continue],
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

pub(super) fn draw(f: &mut Frame, area: Rect, screen: &Screen, panel: ReceiptPanel) -> Option<Hit> {
    let receipt = screen.transcript.task_receipt(panel.id)?;
    let theme = screen.theme;
    let actions = ReceiptPanel::actions(receipt);
    let width = super::overlay::modal_width(area, 78).saturating_sub(2);
    let muted = Style::default().fg(theme.dim);
    let text = Style::default().fg(theme.text);
    let goal = first_lines(&receipt.goal, 1);
    let changes = receipt.changes_label();
    let (check, check_style) = match &receipt.check {
        Some(check) => {
            let command = first_lines(&check.command, 1);
            if check.passed {
                (format!("Passed · {command}"), Style::default().fg(theme.ok))
            } else {
                (
                    format!("Failed · {command}"),
                    Style::default().fg(theme.err),
                )
            }
        }
        None => ("No configured check ran".to_string(), muted),
    };
    let status_style = Style::default().fg(match receipt.status {
        TaskStatus::Completed if receipt.check_failed() => theme.warn,
        TaskStatus::Completed => theme.ok,
        TaskStatus::Cancelled => theme.warn,
        TaskStatus::Failed(_) => theme.err,
    });
    let label_width = 9;
    let failure = receipt.status.failure();
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!(" {}", receipt.outcome()),
            status_style.add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            failure
                .and_then(|failure| failure.status)
                .map_or_else(String::new, |code| format!("  HTTP {code}")),
            muted,
        ),
    ])];
    let reason = failure.map(|failure| ("Reason", failure.reason.clone(), text));
    for (label, value, style) in reason.into_iter().chain([
        ("Goal", goal, text),
        ("Changes", changes, text),
        ("Check", check, check_style),
    ]) {
        let wrapped = wrap_identifier(&value, (width as usize).saturating_sub(label_width), 2);
        for (i, line) in wrapped.into_iter().enumerate() {
            let label = if i == 0 { label } else { "" };
            lines.push(Line::from(vec![
                Span::styled(format!(" {label:<width$}", width = label_width - 1), muted),
                Span::styled(line, style),
            ]));
        }
    }
    if receipt.review_before_retry() {
        lines.push(Line::styled(
            " Running again may repeat earlier actions.",
            Style::default().fg(theme.warn),
        ));
    } else {
        lines.push(Line::default());
    }
    let rect = centred(area, 78, (lines.len() + actions.len() + 3) as u16);
    let title = format!("Task {} details", receipt.id);
    let elapsed = format!("{:.1}s", receipt.elapsed.as_secs_f64());
    clear_block(
        f,
        rect,
        theme,
        &title,
        (rect.width >= 30).then_some(elapsed.as_str()),
    );
    let inner = Rect::new(rect.x + 1, rect.y + 1, width, rect.height.saturating_sub(2));
    if inner.height < 2 || inner.width < 4 {
        return None;
    }
    let action_height = (actions.len() as u16).min(inner.height - 1);
    let facts_height = inner.height - action_height - 1;
    f.render_widget(
        Paragraph::new(lines),
        Rect {
            height: facts_height,
            ..inner
        },
    );

    let selected = panel.cursor.min(actions.len() - 1);
    let start = (selected + 1).saturating_sub(action_height as usize);
    let list = Rect {
        y: inner.y + facts_height,
        height: action_height,
        ..inner
    };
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
    let keys = if actions[selected].unavailable(receipt, screen).is_some() {
        " ↑↓ move · Esc back"
    } else if inner.width >= 37 {
        " ↑↓ move · Enter select · Esc back"
    } else {
        " ↑↓ · Enter · Esc"
    };
    super::overlay::draw_shortcuts(
        f,
        Rect {
            y: inner.bottom() - 1,
            height: 1,
            ..inner
        },
        theme,
        keys,
    );
    Some(Hit {
        area: list,
        start,
        shown: action_height as usize,
        feedback: None,
        footer: Rect::default(),
    })
}

impl Screen {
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
        self.close_overlay();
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
        let title = format!("Task {id} · Error details");
        let diagnostic = failure.diagnostic();
        let raw = if failure.details.is_empty() {
            diagnostic.clone()
        } else {
            failure.details.clone()
        };
        let view = super::overlay::OutputView::diagnostic(title, raw, diagnostic);
        self.push_overlay(super::overlay::Overlay::Output(view));
    }

    pub(super) fn open_task_receipt(&mut self, id: Option<u64>) {
        let receipt = match id {
            Some(id) => self.transcript.task_receipt(id),
            None => self.transcript.last_task_receipt(),
        };
        if let Some(receipt) = receipt {
            self.overlay = Some(super::overlay::Overlay::Receipt(ReceiptPanel {
                id: receipt.id,
                cursor: 0,
            }));
        } else {
            self.push_notice(Level::Info, "No task receipt in this conversation view");
        }
    }
}
