//! Keep the conversation, task record and pending queue entry distinct.
//! Only an exact, unchanged last turn can be replaced by a regeneration.
use super::overlay::{OutputView, Overlay};
use super::transcript::{TaskAudit, TaskReceipt, TaskStatus};
use super::{Agent, Level, Screen};
use crate::llm::{Message, Role};
use serde::{Deserialize, Serialize};
use std::hash::{DefaultHasher, Hasher};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Recovery {
    Retry,
    Continue,
    Edit,
    SubmitEdit,
    Queue,
    Skip,
    Head,
}

pub(super) const CONTINUE_PROMPT:&str="Continue from the interruption in the same language. Use the partial answer and confirmed tool results above. Check unknown outcomes before proceeding. Do not repeat completed actions.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ToolEffect {
    id: String,
    name: String,
    description: String,
    result: String,
}

impl ToolEffect {
    pub(super) fn risky(&self) -> bool {
        if self.result == "not started" {
            return false;
        }
        if self.result == "result unknown" {
            return true;
        }
        !matches!(
            self.name.as_str(),
            "read_file"
                | "list_dir"
                | "glob"
                | "search_files"
                | "fetch_url"
                | "job_output"
                | "use_skill"
                | "mcp_resources"
                | "mcp_prompts"
        )
    }

    pub(super) fn label(&self) -> String {
        format!("{} · {} · {}", self.name, self.description, self.result)
    }
}

impl TaskAudit {
    pub(super) fn tool_started(&mut self, id: &str, name: &str, summary: &str) {
        self.tools.push(ToolEffect {
            id: id.into(),
            name: name.into(),
            description: crate::tools::clip_line(&super::theme::sanitize_terminal(summary), 160),
            result: "result unknown".into(),
        });
    }
    pub(super) fn tool_ended(&mut self, id: &str, output: &str, error: bool) {
        if let Some(tool) = self.tools.iter_mut().rev().find(|t| t.id == id) {
            tool.result = match () {
                _ if !error => "completed",
                _ if output.starts_with("not started:") => "not started",
                _ if output.starts_with("cancelled while running:") => "result unknown",
                _ => "failed",
            }
            .into();
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Turn {
    pub start: usize,
    pub end: usize,
    fingerprint: u64,
}

impl Turn {
    pub(super) fn capture(messages: &[Message], start: usize) -> Option<Self> {
        let tail = messages.get(start..)?;
        if tail.first()?.role != Role::User {
            return None;
        }
        let mut hash = DefaultHasher::new();
        hash.write(&serde_json::to_vec(tail).ok()?);
        Some(Self {
            start,
            end: messages.len(),
            fingerprint: hash.finish(),
        })
    }

    pub(super) fn matches(&self, messages: &[Message]) -> bool {
        self.end == messages.len()
            && Self::capture(messages, self.start)
                .is_some_and(|t| self.fingerprint == t.fingerprint)
    }
}

impl TaskReceipt {
    pub(super) fn interrupted(&self) -> bool {
        self.status != TaskStatus::Completed || self.check_failed()
    }

    pub(super) fn stopped_at(&self) -> String {
        if self.check_failed() {
            return self
                .check
                .as_ref()
                .map(|check| super::theme::sanitize_terminal(&check.command))
                .unwrap_or_default();
        }
        if let Some(last) = self.audit.tools.last() {
            return format!("{} · {}", last.name, last.result);
        }
        if self.audit.has_text {
            "Partial answer saved".into()
        } else {
            "Before first answer".into()
        }
    }
}

impl Screen {
    pub(super) fn ask_recovery(&mut self, id: u64, action: Recovery) {
        let mut lines = Vec::new();
        if action == Recovery::Skip {
            let Some(head) = self.queued.front() else {
                return;
            };
            lines.push(format!("Skip #{} · {}", id, head.text));
            lines.push(self.queued.get(1).map_or_else(
                || "No remaining messages".into(),
                |item| format!("Next · {}", item.text),
            ));
        } else {
            lines.push(format!("May repeat work from task #{id}"));
            if let Some(task) = self.transcript.task_receipt(id) {
                lines.push(task.changes_label());
                lines.extend(
                    task.audit
                        .tools
                        .iter()
                        .filter(|t| t.risky())
                        .map(ToolEffect::label),
                );
                lines.extend(
                    task.audit
                        .notes
                        .iter()
                        .filter(|n| n.starts_with("Checkpoint capture failed"))
                        .cloned(),
                );
            } else {
                lines.push("Earlier results unavailable. Review the pending task.".into());
            }
            lines.push("File undo cannot reverse external effects. Check the workspace before repeating commands.".into());
            lines.push(match action {
                Recovery::SubmitEdit => format!("Run edited prompt · {}", self.input.text),
                Recovery::Queue => "Retry the first item, then resume the queue on success.".into(),
                Recovery::Head => format!("Retry only · {}", self.queued[0].text),
                _ => {
                    "Regenerate from the original question. Remaining messages stay paused.".into()
                }
            });
        }
        let mut view = OutputView::report("Confirm recovery", lines.join("\n\n"));
        view.recovery = Some((id, action));
        self.push_overlay(Overlay::Output(view));
    }

    pub(super) fn recover(&mut self, id: u64, action: Recovery, confirmed: bool) -> Option<String> {
        use Recovery::*;
        if self.busy || self.cancelling {
            self.flash("Wait for the task to stop");
            return None;
        }
        if action == Head && confirmed {
            if !self
                .queued
                .front()
                .is_some_and(|i| i.last_attempt.or(i.edited_from) == Some(id))
            {
                return None;
            }
            self.state.confirmed = Some(id);
            self.queue_paused = false;
            return self.next_queued_task();
        }
        let task = self.transcript.task_receipt(id)?;
        if task.audit.rewound || task.audit.superseded {
            self.flash(if task.audit.rewound {
                "This task was rewound · view only"
            } else {
                "Earlier attempt · view only"
            });
            return None;
        }
        let queued = task.pending_followup();
        let risk = task.review_before_retry();
        let position = self.queued_attempt(task);
        if queued && (position.is_none() || (position != Some(0) && action != Edit)) {
            self.flash("Queue changed · review /queue");
            return None;
        }
        if matches!(action, Queue | Skip) && !queued {
            self.flash("Select a failed or interrupted queue head");
            return None;
        }
        if action == Edit {
            if queued {
                self.queue_paused = true;
                let index = position?;
                self.push_overlay(Overlay::Queue(super::overlay::Queue::editing_item(
                    index,
                    &self.queued[index],
                )));
            } else {
                self.input.edit_retry(id, task.goal.clone());
                self.focus_input();
                self.flash("Editing original · Enter submit · Esc restore draft");
            }
            return None;
        }
        if action == Continue
            && (!task.interrupted() || task.audit.turn.is_none() || id != self.current_task)
        {
            self.flash("No active interrupted turn · /retry or /retry edit");
            return None;
        }
        if !confirmed && (action == Skip || (risk && action != Continue)) {
            self.ask_recovery(id, action);
            return None;
        }
        if action == Skip {
            let skipped = self.queued.pop_front()?;
            self.queue_changed();
            if let Err(e) = self.persist_pending() {
                self.queued.push_front(skipped);
                self.queue_paused = true;
                self.push_notice(Level::Warn, e);
            } else {
                self.queue_paused = self
                    .queued
                    .front()
                    .is_some_and(|i| i.progress != super::state::Progress::Pending);
                self.state.step = false;
                self.flash("Skipped queue head");
            }
            return None;
        }
        if action == SubmitEdit {
            if self.input.retry_id != Some(id) {
                return None;
            }
            let text = self.input.submit()?;
            self.state.retry_parent = Some(id);
            return Some(text);
        }
        if queued {
            self.state.confirmed = Some(id);
        }
        let goal = self.retry_task(id, false)?;
        if action == Queue {
            self.state.step = false;
        }
        if action == Continue {
            self.state.continuing = true;
            return Some(CONTINUE_PROMPT.into());
        }
        Some(goal)
    }

    pub(super) fn prepare_attempt(
        &mut self,
        agent: &mut Agent,
        parent: u64,
        continuing: bool,
    ) -> Result<(), String> {
        let Some(task) = self.transcript.task_receipt(parent) else {
            return Ok(());
        };
        if !task.interrupted() || parent != self.current_task {
            return Ok(());
        }
        let Some(turn) = task
            .audit
            .turn
            .as_ref()
            .filter(|m| m.matches(&agent.history.msgs))
        else {
            return Err("The saved turn no longer matches this context. Review /task and start a new prompt.".into());
        };
        if continuing {
            return Ok(());
        }
        let start = turn.start;
        let visible = agent.history.msgs[start..]
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .map(Message::text)
            .collect::<Vec<_>>()
            .join("\n");
        self.transcript.clear_view();
        self.transcript.supersede(parent, visible);
        agent.history.truncate_to(start);
        agent.reset_context_ledger();
        super::session::replay_history(self, agent);
        Ok(())
    }
}
