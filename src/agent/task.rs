use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::llm::{LlmRequest, LlmResponse, Message, StreamEvent, ToolCall, Usage};
use crate::tools::ToolOutcome;

use super::{Agent, AgentError, AgentEvent, MAX_EVENT_OUTPUT};

/// Don't try to diff files bigger than this (they are all `output_limit`
/// guarded anyway; this keeps the event loop from reading a huge file).
const MAX_DIFF_BYTES: u64 = 4 * 1024 * 1024;

/// Run the post-edit feedback check (`agent.feedback_command`) and shape its
/// output for the model: `(ok, one-line preview, full message)`.
async fn run_feedback(cmd: &str, ctx: &crate::tools::ToolCtx) -> (bool, String, String) {
    const TAIL_CAP: usize = 4_000;
    let mut c = crate::tools::shell::build_command(cmd, &ctx.cwd);
    c.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null());
    let output = match c.spawn() {
        Ok(child) => match tokio::time::timeout(ctx.timeout, child.wait_with_output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                return (
                    false,
                    format!("failed to run: {e}"),
                    format!("[feedback] `{cmd}` failed to run: {e}"),
                );
            }
            Err(_) => {
                return (
                    false,
                    "timed out".to_string(),
                    format!(
                        "[feedback] `{cmd}` timed out after {}s",
                        ctx.timeout.as_secs()
                    ),
                );
            }
        },
        Err(e) => {
            return (
                false,
                format!("cannot start: {e}"),
                format!("[feedback] `{cmd}` cannot start: {e}"),
            );
        }
    };
    let code = output.status.code().unwrap_or(-1);
    let ok = code == 0;
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    // keep the TAIL — compilers put the actual errors at the end
    let total = text.chars().count();
    let tail: String = if total > TAIL_CAP {
        text.chars().skip(total - TAIL_CAP).collect()
    } else {
        text
    };
    let preview: String = tail
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .chars()
        .take(160)
        .collect();
    let body = format!(
        "[feedback] `{cmd}` exited {code}{}{}\n{tail}",
        if ok {
            ""
        } else {
            " — fix these before finishing"
        },
        if total > TAIL_CAP {
            " (output tail)"
        } else {
            ""
        }
    );
    (ok, preview, body)
}

/// Read a workspace file for diffing: text only, size-capped, silently absent
/// when the file does not exist (a new file diffs against "").
fn read_text_for_diff(cwd: &std::path::Path, rel: &str) -> Option<String> {
    let path = cwd.join(rel);
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > MAX_DIFF_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Unified diff produced by one successful edit call, if the file exists and
/// its content actually changed.
fn diff_for(cwd: &std::path::Path, call: &ToolCall, before: Option<&str>) -> Option<String> {
    let rel = crate::tools::edited_path(call)?;
    let after = read_text_for_diff(cwd, rel)?;
    crate::diff::unified(before.unwrap_or(""), &after, rel, 3).map(|d| d.text)
}

/// Tool text embedded in an event, capped (the model still sees everything).
fn event_output(text: &str) -> String {
    if text.chars().count() <= MAX_EVENT_OUTPUT {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX_EVENT_OUTPUT).collect();
    out.push_str("\n...[event truncated]");
    out
}

impl Agent {
    fn collect_sub_event(&mut self, event: AgentEvent, on_event: &mut impl FnMut(AgentEvent)) {
        if let AgentEvent::SubAgentDone {
            usage, cost_usd, ..
        } = &event
        {
            self.delegated_usage.add(usage);
            if let Some(cost) = cost_usd {
                *self.delegated_cost.get_or_insert(0.0) += cost;
            }
        }
        on_event(event);
    }

    fn fallback_after(&mut self, error: &AgentError, has_images: bool) -> Option<AgentEvent> {
        use crate::llm::LlmError;
        let AgentError::Provider(error) = error else {
            return None;
        };
        let reason = match error {
            LlmError::Network(_) => "Connection failed".to_owned(),
            LlmError::RateLimited { .. } => "Rate limited".to_owned(),
            LlmError::Api {
                status: status @ (404 | 408 | 429 | 500..=599),
                ..
            } => format!("HTTP {status}"),
            _ => return None,
        };
        let cfg = self.fallback_cfg.as_ref()?;
        let to = cfg.agent.fallback.clone()?;
        let from = format!("{}/{}", self.nick, self.provider_model());
        let (nick, model) = to.split_once('/')?;
        if !cfg.agent.auto_fallback || self.cancelled() || from == to || model.trim().is_empty() {
            return None;
        }
        let mut backup = self.rebuilt_with(cfg, Some(nick), Some(model)).ok()?;
        if backup.auth_hint.is_some() || (has_images && backup.vision == Some(false)) {
            return None;
        }
        backup.cancel = self.cancel.clone();
        std::mem::swap(&mut backup.history, &mut self.history);
        *self = backup;
        Some(AgentEvent::ModelFallback {
            from,
            to,
            reason,
            description: self.provider.describe(),
            effort: self.provider.reasoning_effort().map(str::to_owned),
            context_tokens: self.max_context_tokens,
        })
    }

    /// Install the post-edit feedback command (builder-style).
    pub fn with_feedback(mut self, command: Option<String>) -> Self {
        self.feedback = command.filter(|c| !c.trim().is_empty());
        self
    }

    /// Handle for interrupting a running task (Esc in the TUI).
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Clear the flag; call before starting a new task.
    pub fn clear_cancel(&self) {
        self.cancel.store(false, Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Drive one user task to its final assistant answer.
    pub async fn run_task(
        &mut self,
        task: &str,
        on_event: impl FnMut(AgentEvent),
    ) -> Result<String, AgentError> {
        self.run_task_with_images(task, Vec::new(), on_event).await
    }

    /// Same, with images attached to the task's user message.
    ///
    /// A provider explicitly marked `vision = false` is refused BEFORE the
    /// request: a certain provider rejection must not cost a round (or the
    /// attachment's tokens).
    pub async fn run_task_with_images(
        &mut self,
        task: &str,
        images: Vec<crate::llm::ImagePart>,
        mut on_event: impl FnMut(AgentEvent),
    ) -> Result<String, AgentError> {
        let attachment_count = images.len()
            + self
                .history
                .msgs
                .iter()
                .map(|message| message.images.len())
                .sum::<usize>();
        if attachment_count > 0 && self.vision == Some(false) {
            return Err(AgentError::VisionUnsupported {
                nick: self.nick.clone(),
                count: attachment_count,
            });
        }
        // capture where the conversation stands BEFORE the task's own user
        // message lands: `/rewind` cuts the history back to this boundary
        let boundary = self.history.msgs_len();
        let head_dropped = self.history.head_dropped;
        let has_images = attachment_count > 0;
        self.history
            .push(Message::user_with_images(task.to_string(), images));
        self.usage = Usage::default();
        self.delegated_usage = Usage::default();
        self.delegated_cost = None;
        self.cost_usd = 0.0;
        self.priced = false;
        self.clear_cancel();
        // every task run gets a fresh checkpoint epoch: `/undo` restores the
        // files, `/rewind` also cuts the conversation back to `boundary`
        if let Some(cp) = &self.ctx.checkpointing {
            cp.open_task_epoch(&crate::tools::clip_line(task, 120), boundary, head_dropped);
        }
        // plan snapshot across rounds: emit `TodosUpdated` only on change
        let mut last_todos: Option<Vec<(String, String)>> = None;

        for round in 0..self.max_rounds {
            if self.cancelled() {
                return Err(AgentError::Cancelled);
            }
            let mut req = LlmRequest {
                messages: self.history.messages(),
                tools: self.registry.specs(),
            };
            if let Some(runner) = &self.ctx.subagent {
                let options = runner.models();
                if !options.is_empty() {
                    if let Some(tool) = req.tools.iter_mut().find(|tool| tool.name == "delegate") {
                        tool.parameters["properties"]["model"]["enum"] = serde_json::json!(options);
                    }
                }
            } else {
                req.tools.retain(|tool| tool.name != "delegate");
            }
            let mut streamed = false;
            let mut result = self
                .stream_round(&req, &mut |event| {
                    streamed |=
                        matches!(&event, AgentEvent::TextDelta { text } if !text.is_empty());
                    on_event(event);
                })
                .await;
            if round == 0 && !streamed {
                if let Err(error) = &result {
                    if let Some(event) = self.fallback_after(error, has_images) {
                        on_event(event);
                        result = if self.cancelled() {
                            Err(AgentError::Cancelled)
                        } else {
                            self.stream_round(&req, &mut on_event).await
                        };
                    }
                }
            }
            let (resp, timing) = match result {
                Ok(round) => round,
                Err(error) => {
                    if round == 0 {
                        self.history.truncate_to(boundary);
                    }
                    return Err(error);
                }
            };
            self.usage.add(&resp.usage);
            // history still matches what was just sent: calibrate here, not
            // after the answer's own turn is pushed
            self.observe_prompt_tokens(&resp.usage);
            if let Some(price) = &self.price {
                if let Some(cost) = price.cost(&resp.usage) {
                    self.cost_usd += cost;
                    self.priced = true;
                }
            }
            on_event(AgentEvent::RoundDone {
                round: round + 1,
                usage: self.usage.clone(),
                est_tokens: self.calibrated_est_tokens(),
                cost_usd: self.priced.then_some(self.cost_usd),
                latency_ms: timing.latency_ms,
                ttft_ms: timing.ttft_ms,
            });
            // agent.max_usd_per_task: stop between rounds, keeping the history
            // (the work so far is still usable) instead of blowing a budget.
            if let (Some(budget), Some(spent)) = (self.max_usd_per_task, self.cost_usd()) {
                if spent >= budget {
                    return Err(AgentError::BudgetExceeded { spent, budget });
                }
            }

            if !resp.has_tool_calls() {
                let text = resp.text_or_empty().to_string();
                self.history.push(Message::assistant(text.clone()));
                // post_task hooks are advisory: they run, get reported, and
                // never change the answer that already exists
                if !self.hooks.is_empty() {
                    let runs = self
                        .hooks
                        .after(
                            "post_task",
                            &self.ctx.cwd,
                            serde_json::json!({
                                "ok": true,
                                "answer": crate::tools::clip_line(&text, 2000),
                            }),
                        )
                        .await;
                    for run in runs {
                        on_event(AgentEvent::Hook {
                            event: run.event,
                            command: run.command,
                            ok: run.ok,
                            preview: run.output,
                        });
                    }
                }
                return Ok(text);
            }

            // ---- tool round ------------------------------------------
            // 1) Serial pre-flight: only tools that gate on approval get
            //    asked (one at a time, so prompts never interleave).
            // 2) Everything remaining is dispatched concurrently behind a
            //    semaphore; completions stream ToolEnd as they land.
            // 3) History is appended in CALL order — ids must not shuffle.
            let calls = resp.tool_calls.clone();
            self.history.push(Message::assistant_with_calls(
                resp.content.clone(),
                calls.clone(),
            ));

            let mut verdicts: Vec<Option<(ToolOutcome, u64)>> = vec![None; calls.len()];
            // Pre-edit content of every file this round is about to rewrite.
            // Read before dispatch (and before approval) so the UI can show a
            // real diff instead of just "wrote N bytes".
            let before: Vec<Option<String>> = calls
                .iter()
                .map(|c| {
                    crate::tools::edited_path(c)
                        .and_then(|rel| read_text_for_diff(&self.ctx.cwd, rel))
                })
                .collect();
            let mut pending: Vec<(usize, ToolCall)> = Vec::new();
            for (i, call) in calls.iter().enumerate() {
                // project policy first: a pre_tool hook may refuse before the
                // human is even asked (the hook IS the project's own gate)
                if !self.hooks.is_empty() {
                    if let Some(reason) = self
                        .hooks
                        .pre_tool(&self.ctx.cwd, &call.name, &call.arguments)
                        .await
                    {
                        let denied = ToolOutcome::err(reason);
                        on_event(AgentEvent::ToolStart {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            summary: crate::tools::call_summary(call),
                        });
                        on_event(AgentEvent::ToolEnd {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            is_error: true,
                            preview: denied.first_line_preview(160),
                            output: event_output(&denied.text),
                            diff: None,
                            elapsed_ms: 0,
                        });
                        verdicts[i] = Some((denied, 0));
                        continue;
                    }
                }
                if let Some(summary) = self.registry.approval_summary(call, &self.ctx) {
                    on_event(AgentEvent::ToolStart {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        summary: crate::tools::call_summary(call),
                    });
                    match self.ctx.approver.decide(&call.name, &summary).await {
                        crate::tools::Decision::Deny(reason) => {
                            let denied = ToolOutcome::err(crate::tools::shell::command_denied(
                                reason.as_deref(),
                            ));
                            on_event(AgentEvent::ToolEnd {
                                id: call.id.clone(),
                                name: call.name.clone(),
                                is_error: true,
                                preview: denied.first_line_preview(160),
                                output: event_output(&denied.text),
                                diff: None,
                                elapsed_ms: 0,
                            });
                            verdicts[i] = Some((denied, 0));
                        }
                        // Allow / AllowSession (the approver already recorded
                        // session memory) both run the call now.
                        _ => pending.push((i, call.clone())),
                    }
                } else {
                    on_event(AgentEvent::ToolStart {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        summary: crate::tools::call_summary(call),
                    });
                    pending.push((i, call.clone()));
                }
            }

            let registry = self.registry.clone();
            let ctx = self.ctx.clone();
            let sem = Arc::new(tokio::sync::Semaphore::new(self.max_parallel_tools));
            let mut set = tokio::task::JoinSet::new();
            let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
            for (i, call) in pending {
                let permit = sem.clone();
                let registry = registry.clone();
                let ctx = ctx.clone();
                let sub_events = sub_tx.clone();
                set.spawn(async move {
                    let _permit = permit.acquire_owned().await.expect("semaphore open");
                    let started = std::time::Instant::now();
                    let outcome = super::setup::SUB_EVENTS
                        .scope(sub_events, registry.execute(&call, &ctx))
                        .await;
                    (i, outcome, started.elapsed().as_millis() as u64)
                });
            }
            // Esc must bite while a tool runs too: poll the flag and abort the
            // tool tasks (spawned commands are kill_on_drop, so a hung
            // `run_command` dies with its task instead of holding the run).
            let mut remaining = set.len();
            while remaining > 0 {
                tokio::select! {
                    biased;
                    Some(event) = sub_rx.recv() => self.collect_sub_event(event, &mut on_event),
                    joined = set.join_next() => match joined {
                        Some(Ok((i, mut outcome, elapsed_ms))) => {
                            if self.vision == Some(false) && !outcome.attachments.is_empty() {
                                outcome = ToolOutcome::err("Attachments disabled for this provider. Use text mode without attach=true.");
                            }
                            while let Ok(event) = sub_rx.try_recv() {
                                self.collect_sub_event(event, &mut on_event);
                            }
                            let diff = if outcome.is_error {
                                None
                            } else {
                                diff_for(&self.ctx.cwd, &calls[i], before[i].as_deref())
                            };
                            on_event(AgentEvent::ToolEnd {
                                id: calls[i].id.clone(),
                                name: calls[i].name.clone(),
                                is_error: outcome.is_error,
                                preview: outcome.first_line_preview(160),
                                output: event_output(&outcome.text),
                                diff,
                                elapsed_ms,
                            });
                            // advisory hooks see what happened; their output is
                            // reported, never used to undo the call
                            if !self.hooks.is_empty() {
                                let runs = self
                                    .hooks
                                    .after(
                                        "post_tool",
                                        &self.ctx.cwd,
                                        serde_json::json!({
                                            "tool": calls[i].name,
                                            "args": calls[i].arguments,
                                            "is_error": outcome.is_error,
                                            "preview": outcome.first_line_preview(200),
                                        }),
                                    )
                                    .await;
                                for run in runs {
                                    on_event(AgentEvent::Hook {
                                        event: run.event,
                                        command: run.command,
                                        ok: run.ok,
                                        preview: run.output,
                                    });
                                }
                            }
                            verdicts[i] = Some((outcome, elapsed_ms));
                            remaining -= 1;
                        }
                        Some(Err(_)) => remaining -= 1, // panicked tool task
                        None => break,
                    },
                    _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                        if self.cancelled() {
                            set.shutdown().await;
                            return Err(AgentError::Cancelled);
                        }
                    }
                }
            }

            // ---- review mode ------------------------------------------
            // Write tools parked their content instead of touching the disk.
            // Show the changeset, take a per-file verdict, write only what was
            // accepted, then rewrite each staged call's tool result so the
            // model learns which of its writes actually happened.
            if let (Some(staging), Some(reviewer)) =
                (self.ctx.staged.as_ref(), self.ctx.reviewer.as_ref())
            {
                if !staging.is_empty() && self.ctx.reviewing() {
                    let changes = staging.take();
                    let summary: Vec<(String, usize, usize)> = changes
                        .iter()
                        .map(|c| {
                            let (added, removed) = c.counts(&self.ctx.cwd);
                            (c.display_path(&self.ctx.cwd), added, removed)
                        })
                        .collect();
                    on_event(AgentEvent::ChangesetPending { files: summary });
                    let outcome = reviewer.review(&self.ctx.cwd, &changes).await;
                    let results = crate::tools::apply_reviewed(
                        &changes,
                        &outcome,
                        self.ctx.checkpointing.as_ref().map(|c| c.as_ref()),
                    );
                    // The note (if any) rides inside each rejected tool result:
                    // a user message inserted here would sit between the
                    // assistant's tool_calls and their results, which the
                    // Anthropic wire rejects outright.
                    let note_suffix = outcome
                        .note
                        .as_deref()
                        .map(|n| format!(" ({n})"))
                        .unwrap_or_default();
                    // map path -> verdict text, then attach to the calls that
                    // produced each staged change (last write wins per path)
                    for (change, result) in changes.iter().zip(results) {
                        let is_error = result.is_err();
                        let text = match result {
                            Ok(()) => format!(
                                "reviewed + written: {} ({} bytes)",
                                change.display_path(&self.ctx.cwd),
                                change.after.len()
                            ),
                            Err(reason) => format!(
                                "NOT written: {} — {reason}{note_suffix}. Keep the rest of the plan; do not retry this file unless the user asks.",
                                change.display_path(&self.ctx.cwd)
                            ),
                        };
                        let targets: Vec<usize> = calls
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| {
                                crate::tools::edited_path(c)
                                    .map(|p| self.ctx.cwd.join(p) == change.path)
                                    .unwrap_or(false)
                            })
                            .map(|(i, _)| i)
                            .collect();
                        for i in targets {
                            let (outcome_text, _) =
                                std::mem::take(&mut verdicts[i]).expect("outcome exists");
                            let _ = outcome_text;
                            verdicts[i] = Some((
                                crate::tools::ToolOutcome {
                                    text: text.clone(),
                                    is_error,
                                    attachments: Vec::new(),
                                },
                                0,
                            ));
                        }
                    }
                }
            }

            // did this round really change files? Computed AFTER review, so a
            // rejected changeset does not trigger the post-edit feedback run.
            let wrote = calls.iter().enumerate().any(|(i, c)| {
                crate::tools::is_edit_tool(&c.name)
                    && verdicts[i]
                        .as_ref()
                        .map(|(o, _)| !o.is_error)
                        .unwrap_or(false)
            });

            for (i, call) in calls.iter().enumerate() {
                let (outcome, _) =
                    std::mem::take(&mut verdicts[i]).expect("every call gets an outcome");
                let mut message = Message::tool_result(&call.id, outcome.text, outcome.is_error);
                message.images = outcome.attachments;
                self.history.push(message);
            }
            // surface plan changes to the UI
            if let Some(list) = &self.ctx.todos {
                let snap: Vec<(String, String)> = list
                    .snapshot()
                    .into_iter()
                    .map(|t| (t.content, t.status))
                    .collect();
                if last_todos.as_ref() != Some(&snap) {
                    last_todos = Some(snap.clone());
                    on_event(AgentEvent::TodosUpdated { items: snap });
                }
            }
            // post-edit feedback: run the configured check after a round that
            // changed files, and feed its output back to the model. A round
            // that changed files cannot have happened in the no-write modes,
            // but a mid-task mode switch makes the guard necessary anyway.
            if wrote {
                if let Some(cmd) = self.feedback.clone() {
                    let writes = self.ctx.permission.get().writes_allowed();
                    if writes {
                        let (ok, preview, body) = run_feedback(&cmd, &self.ctx).await;
                        on_event(AgentEvent::Feedback {
                            command: cmd,
                            ok,
                            preview,
                        });
                        self.history.push(Message::user(body));
                    }
                }
            }
            self.history.trim_to_tokens(self.max_context_tokens);
            if let (Some(budget), Some(spent)) = (self.max_usd_per_task, self.cost_usd()) {
                if spent >= budget {
                    return Err(AgentError::BudgetExceeded { spent, budget });
                }
            }

            // Proactive compaction AFTER the tool round (before the next
            // provider call): once history sits at ≥80% of the budget, older
            // turns become a summary instead of the next trim silently
            // dropping them. Placed here — not at loop top — so the ordering
            // with the scripted-provider test responses stays intuitive.
            self.maybe_auto_compact(&mut on_event).await;
        }
        Err(AgentError::RoundsExceeded(self.max_rounds))
    }

    /// One provider round, relaying streaming text deltas as they arrive.
    async fn stream_round(
        &self,
        req: &LlmRequest,
        on_event: &mut impl FnMut(AgentEvent),
    ) -> Result<(LlmResponse, RoundTiming), AgentError> {
        let (tx, mut rx) = mpsc::channel(64);
        let started = std::time::Instant::now();
        let mut ttft: Option<std::time::Duration> = None;
        let fut = self.provider.complete_stream(req.clone(), tx);
        tokio::pin!(fut);

        // Relay deltas as they land; the loop resolves when the provider
        // future completes (it owns the sender for its whole lifetime).
        let resp = loop {
            let mut closed = false;
            tokio::select! {
                ev = rx.recv(), if !closed => match ev {
                    Some(StreamEvent::TextDelta(t)) => {
                        if ttft.is_none() {
                            ttft = Some(started.elapsed());
                        }
                        on_event(AgentEvent::TextDelta { text: t })
                    }
                    _ => closed = true,
                },
                r = &mut fut => break r,
                // cancellation: poll the flag twice a second while streaming;
                // dropping `fut` cancels the in-flight HTTP response
                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {
                    if self.cancelled() {
                        return Err(AgentError::Cancelled);
                    }
                }
            }
            if closed {
                // Sender vanished with the future still pending: stop waiting
                // on the channel and let the future drive us to a verdict.
                tokio::select! {
                    r = &mut fut => break r,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                        // retry channel reading — defensive, should not happen
                    }
                }
            }
        };
        // Drain late events so nothing arrives after the final response.
        while let Ok(StreamEvent::TextDelta(t)) = rx.try_recv() {
            if ttft.is_none() {
                ttft = Some(started.elapsed());
            }
            on_event(AgentEvent::TextDelta { text: t });
        }
        Ok((
            resp?,
            RoundTiming {
                latency_ms: started.elapsed().as_millis() as u64,
                ttft_ms: ttft.map(|d| d.as_millis() as u64),
            },
        ))
    }
}

/// What one provider round cost in wall time, measured end-to-end at the
/// agent level (retries inside the provider wrapper included — the user
/// waits through those too).
struct RoundTiming {
    latency_ms: u64,
    ttft_ms: Option<u64>,
}
