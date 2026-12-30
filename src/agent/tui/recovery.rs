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
    #[serde(default)]
    task: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<CommandFact>,
}

/// A small receipt survives even if the original tool card scrolls out of
/// history. Never match retries on a clipped display name or model intent.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CommandFact {
    command: String,
    cwd: String,
    code: Option<i32>,
    background: bool,
    diagnostic: Option<String>,
    failed: bool,
    recovered: bool,
}

impl CommandFact {
    fn unresolved(&self) -> bool {
        !self.recovered && (self.failed || self.code.is_some_and(|n| n != 0))
    }
}

impl ToolEffect {
    pub(super) fn unknown_effect(&self) -> bool {
        self.result == "result unknown"
    }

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
                | "goal_check"
                | "ask_user"
        )
    }

    pub(super) fn label(&self) -> String {
        let mut label = format!("{} · {} · {}", self.name, self.description, self.result);
        if let Some(fact) = &self.command {
            if fact.recovered {
                label.push_str(" · recovered on retry");
            }
            if let Some(diagnostic) = &fact.diagnostic {
                label.push_str("\n  ");
                label.push_str(diagnostic);
            }
        }
        label
    }
}

impl TaskAudit {
    pub(super) fn tool_started(&mut self, task: u64, id: &str, name: &str, summary: &str) {
        self.tools.push(ToolEffect {
            id: id.into(),
            name: name.into(),
            description: crate::tools::clip_line(&super::theme::sanitize_terminal(summary), 160),
            result: "result unknown".into(),
            task,
            command: None,
        });
    }
    pub(super) fn tool_ended(&mut self, id: &str, output: &str, error: bool) {
        if let Some(tool) = self.tools.iter_mut().rev().find(|t| t.id == id) {
            tool.result = match () {
                _ if !error => "completed",
                _ if output.starts_with("not started:") => "not started",
                _ if output.starts_with("cancelled while running:") => "result unknown",
                _ if output.starts_with("the user declined")
                    || output.starts_with("User denied ")
                    || output.starts_with("User requests a revised plan")
                    || output.starts_with(&format!("{} blocked by user", tool.name)) =>
                {
                    "denied"
                }
                _ => "failed",
            }
            .into();
        }
    }

    pub(super) fn record_command(&mut self, id: &str, record: &crate::llm::CommandRecord) {
        let Some(index) = self
            .tools
            .iter()
            .rposition(|tool| tool.name == "run_command" && tool.id == id)
        else {
            return;
        };
        let (previous, current) = self.tools.split_at_mut(index);
        let tool = &mut current[0];
        if record.code == Some(0)
            && !record.background
            && !record.command.is_empty()
            && !record.cwd.is_empty()
        {
            for prior in previous.iter_mut().filter_map(|tool| tool.command.as_mut()) {
                // A probe returning a nonzero status is not necessarily a
                // failed validation. A later successful probe cannot prove
                // that an earlier issue was fixed.
                if prior.failed
                    && prior.code.is_some_and(|code| code != 0)
                    && !prior.background
                    && prior.command == record.command
                    && prior.cwd == record.cwd
                {
                    prior.recovered = true;
                }
            }
        }
        let diagnostic = super::transcript::first_diagnostic(record);
        let failed = diagnostic.is_some_and(super::transcript::is_error_diagnostic)
            || (record.code.is_none() && tool.result == "failed");
        let diagnostic = diagnostic
            .or_else(|| (failed && !record.notice.is_empty()).then_some(record.notice.as_str()))
            .map(|line| {
                crate::tools::clip_line(
                    &super::theme::sanitize_terminal(line).replace('\n', " "),
                    240,
                )
            });
        tool.result = match record.code {
            Some(0) => "completed · exit 0".into(),
            Some(code) if failed => format!("failed · exit {code}"),
            Some(code) => format!("exit {code}"),
            None if record.background && !failed => "started in background".into(),
            None => "failed to complete".into(),
        };
        tool.command = Some(CommandFact {
            command: record.command.clone(),
            cwd: record.cwd.clone(),
            code: record.code,
            background: record.background,
            diagnostic,
            failed,
            recovered: false,
        });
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
        if !tail.first()?.starts_turn() {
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
    /// A collapsed turn should not describe a probe's nonzero exit as a
    /// failure or count an error already resolved by a successful retry.
    pub(super) fn turn_command_outcomes(&self) -> Option<(usize, Option<i32>)> {
        let mut commands = self
            .audit
            .tools
            .iter()
            .filter_map(|t| t.command.as_ref())
            .peekable();
        commands.peek()?;
        let mut failed = 0;
        let mut exit = None;
        for fact in commands.filter(|fact| fact.unresolved()) {
            if fact.failed {
                failed += 1;
            } else {
                exit = exit.or(fact.code);
            }
        }
        Some((failed, exit))
    }

    /// Only an unambiguous foreground success may replace its original
    /// tool row. A continuation can inherit commands from another task.
    pub(super) fn single_success_command(&self) -> Option<&str> {
        let mut calls = self
            .audit
            .tools
            .iter()
            .filter(|effect| effect.command.is_some());
        let effect = calls.next()?;
        let fact = effect.command.as_ref()?;
        (calls.next().is_none()
            && effect.task == self.id
            && !fact.background
            && !fact.failed
            && fact.code == Some(0))
        .then_some(fact.command.as_str())
    }

    pub(super) fn command_warning(&self) -> bool {
        self.audit
            .tools
            .iter()
            .filter_map(|tool| tool.command.as_ref())
            .any(CommandFact::unresolved)
    }

    /// Count actual executions only. An approval refusal, cancellation or
    /// background launch has no exit status to infer from text.
    pub(super) fn command_summary(&self) -> String {
        let mut failed = 0;
        let mut other = 0;
        let mut recovered = 0;
        let mut success = 0;
        let mut background = 0;
        let mut code = None;
        for fact in self.audit.tools.iter().filter_map(|t| t.command.as_ref()) {
            if fact.recovered {
                recovered += 1;
            } else if fact.failed {
                failed += 1;
            } else if fact.code == Some(0) {
                success += 1;
            } else if let Some(exit) = fact.code {
                other += 1;
                code.get_or_insert(exit);
            } else if fact.background {
                background += 1;
            }
        }
        let mut summary = Vec::new();
        let count = |n| {
            if n == 1 {
                "1 command".to_string()
            } else {
                format!("{n} commands")
            }
        };
        if failed > 0 {
            summary.push(format!("{} failed", count(failed)));
        }
        if let Some(exit) = code {
            summary.push(if other == 1 {
                format!("1 command · exit {exit}")
            } else {
                format!("{} · nonzero exits", count(other))
            });
        }
        if recovered > 0 {
            summary.push(format!("{} recovered", count(recovered)));
        }
        if success > 0 && summary.is_empty() {
            summary.push(if success == 1 {
                format!("{} · exit 0", count(success))
            } else {
                count(success)
            });
        }
        if background > 0 {
            summary.push(format!("{} started in background", count(background)));
        }
        summary.join(" · ")
    }

    /// Resolve the original call by reverse position within its own task.
    /// Call IDs may repeat across rounds, and /retry continue inherits effects.
    pub(super) fn command_log_target(&self) -> Option<(u64, usize, Option<&str>)> {
        let (i, tool) = self
            .audit
            .tools
            .iter()
            .enumerate()
            .filter(|(_, tool)| tool.command.is_some())
            .min_by_key(|(_, tool)| {
                let fact = tool.command.as_ref().unwrap();
                (!fact.unresolved(), !fact.failed, !fact.recovered)
            })?;
        let back = self.audit.tools[i..]
            .iter()
            .filter(|t| t.task == tool.task && t.name == "run_command")
            .count();
        Some((
            tool.task,
            back,
            tool.command.as_ref()?.diagnostic.as_deref(),
        ))
    }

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
        if task.audit.goal_mode {
            self.flash("Goal attempt · review /goal or use /goal resume");
            return None;
        }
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
