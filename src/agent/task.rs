mod goals;

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::{stream, FutureExt, StreamExt};
use tokio::sync::mpsc;

use crate::llm::{LlmRequest, LlmResponse, Message, StreamEvent, ToolCall, Usage};
use crate::tools::ToolOutcome;

use super::{Agent, AgentError, AgentEvent, Steering, MAX_EVENT_OUTPUT};

/// Don't try to diff files bigger than this (they are all `output_limit`
/// guarded anyway; this keeps the event loop from reading a huge file).
const MAX_DIFF_BYTES: u64 = 4 * 1024 * 1024;

/// Provider switches allowed per task: one. A second switch would mostly
/// ping-pong between two equally broken endpoints, resetting usage/cost and
/// confusing which model actually served the task.
const MAX_FALLBACK_SWITCHES: u32 = 1;

impl AgentError {
    pub(super) fn is_context_overflow(&self) -> bool {
        use crate::llm::LlmError;
        let Self::Provider(LlmError::Api {
            status: 400 | 413 | 422,
            body,
        }) = self
        else {
            return false;
        };
        let body = body.to_ascii_lowercase();
        [
            "context_length_exceeded",
            "context_window_exceeded",
            "maximum context length",
            "context length exceeded",
            "exceeds the context window",
            "too many input tokens",
            "prompt is too long",
            "prompt too long",
            "上下文长度超",
        ]
        .iter()
        .any(|needle| body.contains(needle))
    }
}

/// Run the post-edit feedback check (`agent.feedback_command`) and shape its
/// output for the model: `(ok, one-line preview, full message)`.
async fn run_feedback(cmd: &str, ctx: &crate::tools::ToolCtx) -> (bool, String, String) {
    const TAIL_CAP: usize = 4_000;
    let mut c = crate::tools::shell::build_command(cmd, &ctx.cwd);
    c.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null());
    let child = match c.spawn() {
        Ok(child) => child,
        Err(e) => {
            return (
                false,
                format!("cannot start: {e}"),
                format!("[feedback] `{cmd}` cannot start: {e}"),
            );
        }
    };
    let output = {
        let wait = crate::tools::shell::wait_for_output(child);
        tokio::pin!(wait);
        tokio::select! {
            out = &mut wait => match out {
                Ok(o) => o,
                Err(e) => {
                    return (
                        false,
                        format!("failed to run: {e}"),
                        format!("[feedback] `{cmd}` failed to run: {e}"),
                    );
                }
            },
            _ = tokio::time::sleep(ctx.timeout) => {
                return (
                    false,
                    "timed out".to_string(),
                    format!(
                        "[feedback] `{cmd}` timed out after {}s",
                        ctx.timeout.as_secs()
                    ),
                );
            }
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

    /// Human reason for an *exhausted* round failure, when the class is
    /// transient enough that another provider might succeed. Non-transient
    /// failures (auth, malformed body, mid-stream abort) are not eligible:
    /// another endpoint cannot fix them and retrying would repeat the risk.
    fn fallback_reason(error: &crate::llm::LlmError) -> Option<String> {
        use crate::llm::LlmError;
        match error {
            LlmError::Network(_) => Some("Connection failed".to_owned()),
            LlmError::RateLimited { .. } => Some("Rate limited".to_owned()),
            LlmError::Api { status, body } if body.starts_with(crate::llm::retry::COOLDOWN_TAG) => {
                Some(format!("Provider cooldown (HTTP {status})"))
            }
            LlmError::Api {
                status: status @ (404 | 408 | 429 | 500..=599),
                ..
            } => Some(format!("HTTP {status}")),
            _ => None,
        }
    }

    /// Switch to `agent.fallback` once per task, only while the task has
    /// produced nothing at all (caller-enforced: first round, no stream event,
    /// no committed tool round). Re-issuing that first request against the
    /// backup therefore cannot duplicate work the user or a tool already saw.
    fn fallback_after(&mut self, error: &AgentError, has_images: bool) -> Option<AgentEvent> {
        let AgentError::Provider(error) = error else {
            return None;
        };
        let reason = Self::fallback_reason(error)?;
        if self.fallback_switches >= MAX_FALLBACK_SWITCHES {
            return None;
        }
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
        if self.goal.is_some() && self.max_usd_per_task.is_some() && backup.price.is_none() {
            return None;
        }
        backup.cancel = self.cancel.clone();
        backup.goal = self.goal.clone();
        backup.archive_id = self.archive_id.clone();
        backup.capability_updates = self.capability_updates.take();
        // The running task's accounting survives the rebuild: usage, cost,
        // the conversation's trim/compaction ledger, and the switch count.
        // `token_calib`/`measured_prompt` deliberately do NOT move — they
        // describe the previous model's tokenizer and prompt pricing, and
        // carrying them over would misstate the backup's budget.
        backup.fallback_switches = self.fallback_switches + 1;
        backup.usage = std::mem::take(&mut self.usage);
        backup.delegated_usage = std::mem::take(&mut self.delegated_usage);
        backup.delegated_cost = self.delegated_cost.take();
        backup.cost_usd = self.cost_usd;
        backup.priced = self.priced;
        backup.context_stats = std::mem::take(&mut self.context_stats);
        // a different provider must not inherit background jobs started under
        // the old one (same rule as a manual `/provider` switch)
        self.stop_jobs();
        std::mem::swap(&mut backup.history, &mut self.history);
        *self = backup;
        Some(AgentEvent::ModelFallback {
            from,
            to,
            reason,
            description: self.provider.describe(),
            effort: self.provider.reasoning_effort().map(str::to_owned),
            context_tokens: self.context_budget.effective,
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
        on_event: impl FnMut(AgentEvent),
    ) -> Result<String, AgentError> {
        self.clear_cancel();
        self.run_prepared_task(task, images, on_event).await
    }

    /// The TUI arms cancellation before spawning, so even an immediate
    /// stop received before the first poll belongs to this task.
    pub(super) async fn run_prepared_task(
        &mut self,
        task: &str,
        images: Vec<crate::llm::ImagePart>,
        mut on_event: impl FnMut(AgentEvent),
    ) -> Result<String, AgentError> {
        // The terminal uses run_prepared directly. Keep display metadata
        // out of the public event stream and the CLI's JSON output.
        self.run_prepared(task, images, None, |event| {
            if !matches!(event, AgentEvent::MessageStarted { .. }) {
                on_event(event);
            }
        })
        .await
    }

    /// A user-selected read-only retry enters the normal approval, hook,
    /// cancellation and accounting paths, without re-prompting the parent.
    pub(super) async fn run_prepared(
        &mut self,
        task: &str,
        images: Vec<crate::llm::ImagePart>,
        mut retry: Option<ToolCall>,
        mut on_event: impl FnMut(AgentEvent),
    ) -> Result<String, AgentError> {
        // Never let a late correction escape this launch, including when
        // the provider is replaced by an automatic fallback.
        let steering = std::mem::take(&mut self.steering);
        let (remaining, prior_cost) = self.goal_allowance()?;
        self.ctx.permission.begin();
        let retrying = retry.is_some();
        if let Some(call) = &retry {
            if call.name != "delegate"
                || crate::tools::subagent::read_only(&call.arguments) != Ok(true)
            {
                return Err(AgentError::DelegateFailed(
                    "Only read-only agents can be retried".into(),
                ));
            }
        }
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
        if let Some(preferences) = self.preferences.as_mut() {
            *preferences = super::memory::Turn::start(&self.ctx.cwd, task);
        }
        // capture where the conversation stands BEFORE the task's own user
        // message lands: `/rewind` cuts the history back to this boundary
        let boundary = self.history.msgs_len();
        let head_dropped = self.history.head_dropped;
        let has_images = attachment_count > 0;
        let mut prompt = Message::user_with_images(task.to_string(), images);
        prompt.timestamp = message_started(false, &mut on_event);
        self.history.push(prompt);
        self.usage = Usage::default();
        self.delegated_usage = Usage::default();
        self.delegated_cost = None;
        self.cost_usd = 0.0;
        self.priced = false;
        // the switch budget is per task: a new task may fall back again
        self.fallback_switches = 0;
        // every task run gets a fresh checkpoint epoch: `/undo` restores the
        // files, `/rewind` also cuts the conversation back to `boundary`
        if let Some(cp) = self
            .ctx
            .checkpointing
            .as_ref()
            .filter(|_| !self.ctx.permission.is_child())
        {
            cp.open_task_epoch(&crate::tools::clip_line(task, 120), boundary, head_dropped);
        }
        // plan snapshot across rounds: emit `TodosUpdated` only on change
        let mut last_todos: Option<Vec<(String, String)>> = None;

        let mut output = super::output::Output::default();
        let mut overflow_retried = false;
        let mut pending_plan = None;
        for round in 0..remaining {
            self.check_goal()?;
            if self.cancelled() {
                // a cancelled task leaves no background job behind
                self.stop_jobs();
                return Err(AgentError::Cancelled);
            }
            let (content, mut calls, summaries, timestamp) = if let Some(call) = retry.take() {
                (None, vec![call], Vec::new(), None)
            } else {
                let mut req = self
                    .prepare_request(&output, &steering, &mut on_event, true)
                    .await?;
                // Retain exactly the text delivered to the user if the stream
                // breaks. Tool arguments are private to the provider until a
                // complete response has passed whole-batch validation below.
                let mut visible = RoundOutput::default();
                if let Some(goal) = &self.goal {
                    goal.lock().unwrap().rounds += 1;
                }
                let mut result = self
                    .stream_round(
                        &mut req,
                        &mut output,
                        &steering,
                        &mut on_event,
                        &mut visible,
                    )
                    .await;
                if round == 0 && visible.is_empty() {
                    if let Err(error) = &result {
                        self.receive_capabilities();
                        if let Some(event) = self.fallback_after(error, has_images) {
                            on_event(event);
                            // A smaller backup may need to summarize first.
                            // Rebuild the request from the surviving history.
                            req = self
                                .prepare_request(&output, &steering, &mut on_event, true)
                                .await?;
                            result = if self.cancelled() {
                                Err(AgentError::Cancelled)
                            } else {
                                self.stream_round(
                                    &mut req,
                                    &mut output,
                                    &steering,
                                    &mut on_event,
                                    &mut visible,
                                )
                                .await
                            };
                        }
                    }
                }
                // Only a rejected, unstarted stream can be retried. The retry
                // rebuilds the prompt, never the preceding tool batch.
                if visible.is_empty() && result.as_ref().is_err_and(|e| e.is_context_overflow()) {
                    if overflow_retried || !self.compaction_policy().policy.enabled {
                        return Err(AgentError::ContextOverflow(
                            "Provider rejected the input. No further automatic retries.".into(),
                        ));
                    }
                    overflow_retried = true;
                    let compacted = self
                        .recover_overflow(Self::tool_weight(&req.tools), &mut on_event)
                        .await;
                    if self.cancelled() {
                        self.stop_jobs();
                        return Err(AgentError::Cancelled);
                    }
                    if !compacted {
                        return Err(AgentError::ContextOverflow(
                            "Cannot safely reduce this context. Original messages kept.".into(),
                        ));
                    }
                    if !self.compaction_policy().policy.auto_continue {
                        return Err(AgentError::CompactionPaused);
                    }
                    req = self
                        .prepare_request(&output, &steering, &mut on_event, false)
                        .await?;
                    result = self
                        .stream_round(
                            &mut req,
                            &mut output,
                            &steering,
                            &mut on_event,
                            &mut visible,
                        )
                        .await;
                    if visible.is_empty() && result.as_ref().is_err_and(|e| e.is_context_overflow())
                    {
                        return Err(AgentError::ContextOverflow(
                            "Provider rejected the reduced context. Stopped after one retry."
                                .into(),
                        ));
                    }
                }
                output.timestamp = output.timestamp.or(visible.timestamp);
                let (resp, timing) = match result {
                    Ok(round) => round,
                    Err(error) => {
                        output.retain_partial(&mut self.history, visible.text);
                        if matches!(&error, AgentError::Cancelled) {
                            self.stop_jobs();
                        }
                        return Err(error);
                    }
                };
                self.usage.add(&resp.usage);
                // history still matches what was just sent: calibrate here, not
                // after the answer's own turn is pushed
                self.observe_prompt_tokens(&resp.usage, &req);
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
                if let (Some(budget), Some(spent)) =
                    (self.max_usd_per_task, self.update_goal_cost(prior_cost))
                {
                    if spent >= budget {
                        output.retain_partial(&mut self.history, visible.text);
                        return Err(AgentError::BudgetExceeded { spent, budget });
                    }
                }

                if self.cancelled() {
                    output.retain_partial(&mut self.history, visible.text);
                    self.stop_jobs();
                    return Err(AgentError::Cancelled);
                }
                let recovery = output.recover(&resp, &mut self.history, remaining - round - 1);
                // Text continuations already commit their prefix in recover().
                // A rejected batch or provider stop can carry visible prose too.
                if !matches!(recovery, Ok(None))
                    && (resp.has_tool_calls() || !resp.length_limited())
                {
                    output.retain_partial(&mut self.history, visible.text);
                }
                if let Some(event) = recovery? {
                    on_event(event);
                    continue;
                }
                if !resp.has_tool_calls() {
                    output.append(&mut self.history, &resp)?;
                    let text = self.history.msgs.last().unwrap().text().to_owned();
                    if !self.accept_answer()? {
                        // A declaration is never evidence. Keep the same
                        // task, permission scope, cost and tool budget.
                        self.history.push(Message::user("Verification still pending. Review the recorded checks, verify unmet conditions or report the blocker with goal_check. Never repeat a completed side effect."));
                        output = Default::default();
                        continue;
                    }
                    // post_task hooks are advisory: they run, get reported, and
                    // never change the answer that already exists
                    if !self.hooks.is_empty() {
                        let hooks = self.hooks.after(
                            "post_task",
                            &self.ctx.cwd,
                            serde_json::json!({
                                "ok": true,
                                "answer": crate::tools::clip_line(&text, 2000),
                            }),
                        );
                        let Some(runs) = cancel_aware(&self.cancel, hooks).await else {
                            self.stop_jobs();
                            return Err(AgentError::Cancelled);
                        };
                        for run in runs {
                            on_event(AgentEvent::Hook {
                                event: run.event,
                                command: run.command,
                                ok: run.ok,
                                preview: run.output,
                            });
                        }
                    }
                    if let (Some(plan), Some(items)) = (&self.ctx.todos, pending_plan) {
                        plan.replace(items);
                        on_event(AgentEvent::TodosUpdated {
                            items: plan.statuses(),
                        });
                    }
                    self.finish_context(&mut on_event).await;
                    return Ok(text);
                }

                // ---- tool round ------------------------------------------
                // 1) One `ToolStart` per call, in CALL order, before anything
                //    runs: queued and cancelled calls still get a card that can
                //    close.
                // 2) Serial pre-flight: project hooks and approvals run one at a
                //    time, so prompts never interleave. Cancellation wins over an
                //    abandoned prompt (session/provider switch, Esc).
                // 3) Dispatch is class-scheduled: reads overlap up to
                //    `agent.max_parallel_tools`, writes run one at a time (two
                //    overlapping writes make every `before` snapshot and diff
                //    lie), background-job starts get their own small bound.
                // 4) History is appended in CALL order — ids must not shuffle.
                // 5) Every call ends with exactly one ToolEnd and one tool result,
                //    even when the task is cancelled mid-round.
                let timestamp = output.timestamp;
                output = super::output::Output::default();
                (resp.content, resp.tool_calls, resp.summaries, timestamp)
            };
            let mut assistant = Message::assistant_with_calls(content, calls.clone());
            assistant.summaries = summaries;
            assistant.timestamp = timestamp;
            self.history.push(assistant);

            // History keeps the model's original wire input for replay. Only
            // the execution copy reaches hooks, authorization and the ledger.
            let intents: Vec<_> = calls.iter().map(crate::tools::call_intent).collect();
            for (call, intent) in calls.iter_mut().zip(&intents) {
                crate::tools::strip_call_intent(call);
                on_event(AgentEvent::ToolStart {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    summary: crate::tools::call_summary(call),
                    intent: intent.clone(),
                    arguments: call.arguments.clone(),
                });
            }
            let mut ledger = RoundLedger::new(&calls);

            let blocked = self.guard_batch(&calls);
            let mut permits = Vec::with_capacity(calls.len());
            let mut pending = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
            let clarifying = calls.iter().any(|call| call.name == "ask_user");
            let mut cancelled = false;
            for (i, call) in calls.iter().enumerate() {
                if self.cancelled() {
                    cancelled = true;
                    break;
                }
                permits.push(None);
                if let Some(why) = &blocked {
                    ledger.finish(
                        i,
                        ToolOutcome::err(format!("not started: {why}")),
                        0,
                        &self.ctx.cwd,
                        &mut on_event,
                    );
                    continue;
                }
                // All calls in this batch were generated before the user
                // could answer. Don't even request a permit for a stale plan.
                if clarifying && call.name != "ask_user" && may_write(call) {
                    let outcome = ToolOutcome::err(
                        "not started: wait for ask_user and reassess this step using the user's answer. A cancelled question is not consent.",
                    );
                    ledger.finish(i, outcome, 0, &self.ctx.cwd, &mut on_event);
                    continue;
                }
                if reconsider(call, &steering) {
                    ledger.finish(i, deferred_for_steering(), 0, &self.ctx.cwd, &mut on_event);
                    continue;
                }
                // project policy first: a pre_tool hook may refuse before the
                // human is even asked (the hook IS the project's own gate)
                if !self.hooks.is_empty() {
                    let check = self
                        .hooks
                        .pre_tool(&self.ctx.cwd, &call.name, &call.arguments);
                    let Some(decision) = cancel_aware(&self.cancel, check).await else {
                        cancelled = true;
                        break;
                    };
                    if let Some(reason) = decision {
                        self.ctx
                            .permission
                            .record("Blocked", format!("{} · hook · {reason}", call.name));
                        let denied = ToolOutcome::err(reason);
                        ledger.finish(i, denied, 0, &self.ctx.cwd, &mut on_event);
                        continue;
                    }
                }
                if let Some(goal) = self.goal.as_ref().filter(|_| call.name == "goal_check") {
                    let outcome = goal.lock().unwrap().register(&call.arguments);
                    ledger.finish(i, outcome, 0, &self.ctx.cwd, &mut on_event);
                    continue;
                }
                let authorization = tokio::select! {
                    biased;
                    _ = steering.wait(), if may_write(call) => {
                        on_event(AgentEvent::ToolApproval{id:call.id.clone(),waiting:false});
                        ledger.finish(i, deferred_for_steering(), 0, &self.ctx.cwd, &mut on_event);
                        continue;
                    }
                    result = cancel_aware(
                    &self.cancel,
                    self.ctx.authorize_with_intent(
                        &self.registry,
                        call,
                        intents[i].as_deref(),
                        |waiting| {
                            on_event(AgentEvent::ToolApproval {
                                id: call.id.clone(),
                                waiting,
                            });
                        },
                    ),
                ) => result,
                };
                match authorization {
                    None => {
                        cancelled = true;
                        break;
                    }
                    Some(Err(reason)) => {
                        ledger.finish(i, ToolOutcome::err(reason), 0, &self.ctx.cwd, &mut on_event)
                    }
                    Some(Ok(permit)) => {
                        permits[i] = Some(permit);
                        pending[tool_class(call) as usize].push(i);
                    }
                }
            }
            if cancelled || self.cancelled() {
                return Err(self.finish_cancelled_round(&mut ledger, &mut on_event));
            }

            let registry = self.registry.clone();
            let ctx = self.ctx.clone();
            let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
            let flag = self.cancel.clone();
            let started = ledger.started.clone();
            let started = &started;
            // Each stream admits calls in input order. With one write slot,
            // the next snapshot is taken only after the preceding write ends.
            let execute = |i: usize| {
                let call = &calls[i];
                let permit = permits[i]
                    .as_ref()
                    .expect("only authorized calls are scheduled");
                let registry = &registry;
                let ctx = &ctx;
                let flag = &flag;
                let sub_events = sub_tx.clone();
                let steering = &steering;
                async move {
                    if flag.load(Ordering::Relaxed) {
                        return (i, cancelled_outcome(false), 0, None);
                    }
                    let command = call.name == "run_command";
                    let background = call.arguments["background"].as_bool() == Some(true);
                    if reconsider(call, steering) {
                        return (i, deferred_for_steering(), 0, None);
                    }
                    let scan = if command && !background && ctx.checkpointing.is_some() {
                        let cwd = ctx.cwd.clone();
                        tokio::task::spawn_blocking(move || {
                            crate::tools::checkpoint::shell::Scan::capture(&cwd)
                        })
                        .await
                        .ok()
                        .flatten()
                    } else {
                        None
                    };
                    if flag.load(Ordering::Relaxed) {
                        return (i, cancelled_outcome(false), 0, None);
                    }
                    let auto = match ctx.validate(call, permit) {
                        Ok(source) => source,
                        Err(reason) => return (i, ToolOutcome::err(reason), 0, None),
                    };
                    // Scanning and earlier serial writes may have taken
                    // time. This is the final handoff to the actual tool.
                    if reconsider(call, steering) {
                        return (i, deferred_for_steering(), 0, None);
                    }
                    started[i].store(true, Ordering::Relaxed);
                    let _ = sub_events.send(AgentEvent::ToolRunning {
                        id: call.id.clone(),
                    });
                    let began = std::time::Instant::now();
                    let before = crate::tools::edited_path(call)
                        .and_then(|rel| read_text_for_diff(&ctx.cwd, rel));
                    let run = super::setup::SUB_EVENTS.scope(
                        (call.id.clone(), sub_events),
                        registry.execute_permitted(call, ctx, permit),
                    );
                    let run = async {
                        if call.name == "run_command" {
                            crate::tools::shell::COMMAND_ID
                                .scope(call.id.clone(), run)
                                .await
                        } else {
                            run.await
                        }
                    };
                    let mut outcome = std::panic::AssertUnwindSafe(run)
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| {
                            ToolOutcome::err("the tool panicked before returning a result")
                        });
                    if !outcome.is_error
                        && (command
                            || (crate::tools::is_edit_tool(&call.name)
                                && !ctx.reviewing()
                                && call.arguments["dry_run"].as_bool() != Some(true)))
                    {
                        ctx.permission.record("Executed", &call.name);
                    }
                    if command {
                        let impact = match (scan, ctx.checkpointing.clone()) {
                            (Some(scan), Some(cp)) => {
                                tokio::task::spawn_blocking(move || scan.finish(&cp))
                                    .await
                                    .ok()
                            }
                            _ => None,
                        }
                        .unwrap_or_else(|| {
                            if background {
                                "Background effects untracked · no automatic undo".into()
                            } else {
                                "Shell effects untracked · no automatic undo".into()
                            }
                        });
                        ctx.permission.record("Shell", &impact);
                        outcome.text.push_str(&format!("\nShell · {impact}"));
                        if let Some(record) = outcome.command_record.as_mut() {
                            permit.record_approval(record);
                            record.impact = impact;
                        }
                    }
                    if let Some(source) = auto {
                        outcome
                            .text
                            .push_str(&format!("\nAuto-approved · {source}"));
                    }
                    (i, outcome, began.elapsed().as_millis() as u64, before)
                }
            };
            let limits = [
                self.max_parallel_tools,
                WRITE_CONCURRENCY,
                BACKGROUND_CONCURRENCY,
                self.max_parallel_agents,
            ];
            let streams = pending
                .into_iter()
                .zip(limits)
                .map(|(queue, limit)| stream::iter(queue).map(execute).buffer_unordered(limit));
            let mut running = stream::select_all(streams);
            let mut timer = tokio::time::interval(CANCEL_POLL);
            loop {
                tokio::select! {
                    _ = timer.tick() => if self.cancelled() { break; },
                    Some(event) = sub_rx.recv() => self.collect_sub_event(event, &mut on_event),
                    joined = running.next() => {
                        let Some((i, mut outcome, elapsed_ms, before)) = joined else { break; };
                        ledger.before[i] = before;
                        if self.vision == Some(false) && !outcome.attachments.is_empty() {
                            outcome = ToolOutcome::err("Attachments disabled for this provider. Use text mode without attach=true.");
                        }
                        while let Ok(event) = sub_rx.try_recv() {
                            self.collect_sub_event(event, &mut on_event);
                        }
                        if !outcome.is_error && self.awaits_review(&calls[i]) {
                            ledger.deferred[i] = true;
                            ledger.verdicts[i] = Some((outcome, elapsed_ms));
                        } else {
                            ledger.finish(i, outcome, elapsed_ms, &self.ctx.cwd, &mut on_event);
                            let outcome = &ledger.verdicts[i].as_ref().unwrap().0;
                            self.run_post_tool_hook(&calls[i], outcome, &mut on_event).await;
                        }
                    }
                }
                if self.cancelled() {
                    break;
                }
            }
            drop(running);
            while let Ok(event) = sub_rx.try_recv() {
                self.collect_sub_event(event, &mut on_event);
            }
            if self.cancelled() {
                return Err(self.finish_cancelled_round(&mut ledger, &mut on_event));
            }

            // ---- review mode ------------------------------------------
            // Write tools parked their content instead of touching the disk.
            // Show the changeset, take a per-file verdict, write only what was
            // accepted, then broadcast each staged call's REAL result: exactly
            // one ToolEnd per call, after `apply_reviewed` (which owns the
            // conflict checks) — never a "staged" card that never closes.
            if let Some(error) = self
                .review_staged(&mut ledger, &steering, &mut on_event)
                .await
            {
                return Err(error);
            }
            self.flush_deferred(&mut ledger, &mut on_event).await;

            // did this round really change files? Computed AFTER review, so a
            // rejected changeset does not trigger the post-edit feedback run.
            let wrote = calls.iter().enumerate().any(|(i, c)| {
                crate::tools::is_edit_tool(&c.name)
                    && ledger.verdicts[i]
                        .as_ref()
                        .map(|(o, _)| !o.is_error)
                        .unwrap_or(false)
            });

            let mut plan_changed = false;
            for (i, call) in calls.iter().enumerate() {
                let (outcome, _) = ledger.verdicts[i]
                    .take()
                    .expect("every call gets an outcome");
                if let Some(shared) = self
                    .goal
                    .as_ref()
                    .filter(|_| call.name != "goal_check" && blocked.is_none())
                {
                    let mut g = shared.lock().unwrap();
                    g.observe(call, &outcome);
                }
                plan_changed |= call.name == "todo_write" && !outcome.is_error;
                let mut message = Message::tool_result(&call.id, outcome.text, outcome.is_error);
                message.images = outcome.attachments;
                message.command_record = outcome.command_record;
                self.history.push(message);
            }
            if let Some(shared) = &self.goal {
                self.update_goal_cost(prior_cost);
                self.check_goal()?;
                shared.lock().unwrap().end_round();
                self.check_goal()?;
            }
            if retrying {
                let result = self.history.msgs.last().expect("single retry result");
                if result.is_error {
                    return Err(AgentError::DelegateFailed(crate::tools::clip_line(
                        result.text(),
                        500,
                    )));
                }
                let text = result.text().to_owned();
                let note = "Agent retry completed. The report is in the tool result.";
                let mut message = Message::assistant(note);
                message.timestamp = message_started(true, &mut on_event);
                self.history.push(message);
                on_event(AgentEvent::TextDelta { text: text.clone() });
                self.finish_context(&mut on_event).await;
                return Ok(text);
            }
            // surface plan changes to the UI
            if let Some(list) = &self.ctx.todos {
                if plan_changed {
                    pending_plan = list.defer_completion();
                }
                let snap = list.statuses();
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
                    if writes && !self.ctx.permission.blocked() && !steering.waiting() {
                        // Esc must bite during the check too: dropping the
                        // wait kills the command (kill_on_drop), and a
                        // cancelled check contributes no half-message.
                        let cancel = self.cancel.clone();
                        let run = cancel_aware(&cancel, run_feedback(&cmd, &self.ctx)).await;
                        let Some((ok, preview, body)) = run else {
                            self.stop_jobs();
                            return Err(AgentError::Cancelled);
                        };
                        on_event(AgentEvent::Feedback {
                            command: cmd,
                            ok,
                            preview,
                        });
                        let mut feedback = Message::user(body);
                        feedback.check_feedback = true;
                        self.history.push(feedback);
                    }
                }
            }
            if let (Some(budget), Some(spent)) =
                (self.max_usd_per_task, self.update_goal_cost(prior_cost))
            {
                if spent >= budget {
                    return Err(AgentError::BudgetExceeded { spent, budget });
                }
            }
        }
        Err(AgentError::RoundsExceeded(self.max_rounds))
    }

    /// Estimate the same schema we actually send, including delegate routes.
    pub(super) fn request_tools(&self) -> Vec<crate::llm::ToolSpec> {
        let mut tools = self.registry.specs();
        if self.goal.is_some() {
            tools.push(super::goal::spec());
        }
        if let Some(runner) = &self.ctx.subagent {
            let options = runner.models();
            if !options.is_empty() {
                if let Some(tool) = tools.iter_mut().find(|tool| tool.name == "delegate") {
                    tool.parameters["properties"]["model"]["enum"] = serde_json::json!(options);
                }
            }
        } else {
            tools.retain(|tool| tool.name != "delegate");
        }
        tools
    }

    fn receive_capabilities(&mut self) {
        let updated = self.capability_updates.as_mut().and_then(|rx| {
            rx.has_changed()
                .unwrap_or(false)
                .then(|| rx.borrow_and_update().clone())
        });
        if let Some(cfg) = updated {
            self.refresh_capabilities(&cfg);
        }
    }

    /// Completing a reply never launches a new model turn. Cancellation
    /// here cancels only the summary, retaining the delivered answer.
    async fn finish_context(&mut self, on_event: &mut impl FnMut(AgentEvent)) {
        self.receive_capabilities();
        self.maybe_auto_compact(on_event).await;
    }

    // Reflect the live permission on every decision, including fallbacks
    // and corrections. Never leave a temporary plan restriction in history.
    fn plan_directive(&self) -> &'static str {
        if self.ctx.permission.get() == crate::tools::PermissionMode::Plan {
            "\n\nPlan mode is active. Investigate with read-only tools. Do not run commands or edit files. Resolve material uncertainties first. Preserve the user's choices and conditions in the proposal. When a proposal is ready, publish all its steps with todo_write, then stop for review. A revision must publish a complete replacement. Only the user can end plan mode."
        } else {
            ""
        }
    }

    fn turn_directives(&self) -> String {
        let mut text = self.goal_instruction();
        if let Some(prefs) = self
            .preferences
            .as_ref()
            .map(|p| &p.prompt)
            .filter(|s| !s.is_empty())
        {
            text.push_str("\n\n");
            text.push_str(prefs);
        }
        text
    }

    fn directive_overhead(&self) -> u64 {
        let text = self.turn_directives();
        if text.is_empty() {
            0
        } else {
            super::context::estimate_msg_tokens(&Message::system(text))
        }
    }

    fn request_history(&self) -> Vec<Message> {
        let mut messages = self.history.messages();
        let text = self.turn_directives();
        if !text.is_empty() {
            if let Some(first) = messages
                .first_mut()
                .filter(|m| m.role == crate::llm::Role::System)
            {
                first.content.get_or_insert_default().push_str(&text);
            } else {
                messages.insert(0, Message::system(text));
            }
        }
        messages
    }

    async fn prepare_request(
        &mut self,
        output: &super::output::Output,
        steering: &Steering,
        on_event: &mut impl FnMut(AgentEvent),
        check: bool,
    ) -> Result<LlmRequest, AgentError> {
        self.receive_capabilities();
        // Continuations send a repair instruction and may omit tools.
        // Price that exact suffix before deciding how much history to keep.
        let mut req = LlmRequest {
            messages: vec![],
            tools: self.request_tools(),
        };
        output.prepare(&mut req);
        let overhead = Self::tool_weight(&req.tools)
            + self.directive_overhead()
            + req
                .messages
                .iter()
                .map(super::context::estimate_msg_tokens)
                .sum::<u64>();
        let before = self.context_stats.compactions;
        if check {
            let extra = steering_tokens(&steering.pending());
            self.compact_before_request(overhead.saturating_add(extra), on_event)
                .await;
        }
        if self.cancelled() {
            self.stop_jobs();
            return Err(AgentError::Cancelled);
        }
        if self.context_stats.compactions > before && !self.compaction_policy().policy.auto_continue
        {
            return Err(AgentError::CompactionPaused);
        }
        self.check_input_limit(overhead)?;
        let mut history = self.request_history();
        history.append(&mut req.messages);
        req.messages = history;
        Ok(req)
    }

    fn check_input_limit(&self, overhead: u64) -> Result<(), AgentError> {
        let used = self.estimate_with(overhead);
        let limits = &self.context_budget;
        // A local trim target can be exceeded by a single pinned turn. A
        // known provider cap cannot. Keep the conversation for recovery.
        if used > self.context_budget.effective
            && (limits.max_input.is_some()
                || limits.window.is_some()
                || limits.source != "explicit budget")
        {
            return Err(AgentError::ContextFull {
                used,
                budget: self.context_budget.effective,
            });
        }
        Ok(())
    }

    /// Only streamed output prevents a replay. A preparation count alone
    /// carries no executable arguments and does not commit a call.
    async fn stream_round(
        &mut self,
        req: &mut LlmRequest,
        output: &mut super::output::Output,
        steering: &Steering,
        on_event: &mut impl FnMut(AgentEvent),
        visible: &mut RoundOutput,
    ) -> Result<(LlmResponse, RoundTiming), AgentError> {
        if self.cancelled() {
            return Err(AgentError::Cancelled);
        }
        let batch = steering.commit(|pending| {
            // A correction supersedes synthetic output-repair prompts.
            // Never append continued assistant text to a user instruction.
            req.tools = self.request_tools();
            self.check_input_limit(
                Self::tool_weight(&req.tools)
                    .saturating_add(self.directive_overhead())
                    .saturating_add(steering_tokens(pending)),
            )?;
            if self.cancelled() {
                return Err(AgentError::Cancelled);
            }
            Ok(())
        })?;
        if !batch.is_empty() {
            *output = Default::default();
            for (_, text) in &batch {
                if let Some(prefs) = self.preferences.as_mut() {
                    prefs.amend(text);
                }
                if let Some(goal) = &self.goal {
                    goal.lock().unwrap().amend(text);
                }
                let mut message = Message::user(text);
                message.steering = true;
                self.history.push(message);
            }
            req.messages = self.request_history();
        }

        let (tx, mut rx) = mpsc::channel(64);
        let started = std::time::Instant::now();
        let mut ttft: Option<std::time::Duration> = None;
        let fut = self.provider.complete_stream(req.clone(), tx);
        tokio::pin!(fut);
        // Commit and first provider poll happen without a suspension point.
        // Announce delivery only after the provider accepted the request.
        let first = if batch.is_empty() {
            std::task::Poll::Pending
        } else {
            let first = futures::poll!(&mut fut);
            for (id, text) in batch {
                on_event(AgentEvent::SteeringDelivered { id, text });
            }
            first
        };
        let mut forward = |event| {
            if matches!(&event, StreamEvent::TextDelta(text) if !text.is_empty()) {
                ttft.get_or_insert_with(|| started.elapsed());
            }
            visible.forward(event, on_event);
        };
        // Relay deltas as they land; the loop resolves when the provider
        // future completes (it owns the sender for its whole lifetime).
        let mut closed = false;
        let mut cancellation = tokio::time::interval(CANCEL_POLL);
        let response = if let std::task::Poll::Ready(result) = first {
            result.map_err(AgentError::from)
        } else {
            loop {
                if self.cancelled() {
                    break Err(AgentError::Cancelled);
                }
                tokio::select! {
                    ev = rx.recv(), if !closed => match ev {
                        Some(event) => forward(event),
                        None => closed = true,
                    },
                    r = &mut fut => break r.map_err(AgentError::from),
                    _ = cancellation.tick() => continue,
                }
            }
        };
        // Each request owns its receiver. Discard queued fragments once
        // cancelled and close any published block on every exit path.
        while !self.cancelled() {
            let Ok(event) = rx.try_recv() else { break };
            forward(event);
        }
        visible.finish_summary(on_event);
        if self.cancelled() {
            return Err(AgentError::Cancelled);
        }
        let mut resp = response?;
        // Some adapters deliver only a full response, others return a replay
        // of already published fragments. Never send that replay twice.
        if visible.summaries.is_empty() {
            for summary in resp.summaries.iter().filter(|s| !s.trim().is_empty()) {
                visible.forward(StreamEvent::SummaryDelta(summary.clone()), on_event);
                visible.finish_summary(on_event);
            }
        }
        if visible.timestamp.is_none() && !resp.text_or_empty().trim().is_empty() {
            visible.timestamp = message_started(true, on_event);
        }
        // Store exactly what the view received, even for a stream-only adapter.
        resp.summaries = std::mem::take(&mut visible.summaries);
        Ok((
            resp,
            RoundTiming {
                latency_ms: started.elapsed().as_millis() as u64,
                ttft_ms: ttft.map(|d| d.as_millis() as u64),
            },
        ))
    }
}

/// How a tool call is scheduled inside one round. Reads may overlap; writes
/// are serialized (a second write while the first is landing would make every
/// `before` snapshot and diff lie); background-job starts get their own bound
/// so a burst of servers cannot starve the round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolClass {
    Read = 0,
    Write = 1,
    Background = 2,
    Delegate = 3,
}

/// Writes run one at a time.
const WRITE_CONCURRENCY: usize = 1;
/// Background jobs are starts, not runs: two at a time keeps a fan-out of
/// servers from turning one round into a fork bomb.
const BACKGROUND_CONCURRENCY: usize = 2;
/// Cancellation polling interval while a tool, an approval or a review is in
/// flight. Short enough that Esc feels immediate, long enough not to spin.
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Conservative classification: only the tools we KNOW are pure reads may
/// overlap. Anything else — writes, commands, writable delegates, MCP servers — is
/// serialized, because its side effects are not ours to assume.
fn tool_class(call: &ToolCall) -> ToolClass {
    let background = call
        .arguments
        .get("background")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if call.name == "run_command" && background {
        return ToolClass::Background;
    }
    match call.name.as_str() {
        "delegate" if crate::tools::subagent::read_only(&call.arguments) == Ok(true) => {
            ToolClass::Delegate
        }
        "read_file" | "list_dir" | "glob" | "search_files" | "fetch_url" | "job_output"
        | "use_skill" | "mcp_resources" | "mcp_prompts" => ToolClass::Read,
        _ => ToolClass::Write,
    }
}

fn steering_tokens(pending: &[(u64, String)]) -> u64 {
    pending
        .iter()
        .map(|(_, text)| super::context::estimate_msg_tokens(&Message::user(text)))
        .sum()
}

fn may_write(call: &ToolCall) -> bool {
    matches!(tool_class(call), ToolClass::Write | ToolClass::Background)
}

fn reconsider(call: &ToolCall, steering: &Steering) -> bool {
    may_write(call) && steering.waiting()
}

fn deferred_for_steering() -> ToolOutcome {
    ToolOutcome::err("not started: a new user instruction arrived. Re-evaluate this action before proposing it again.")
}

/// Explicit terminal text for a call the task never let run (or cut short).
fn cancelled_outcome(started: bool) -> ToolOutcome {
    ToolOutcome::err(if started {
        "cancelled while running: result unknown. Files may be partially written and external effects may have occurred. Verify the current state before retrying. Do not repeat a completed action."
    } else {
        "not started: the task was interrupted before this call began, so it had no effect"
    })
}

/// `future`, unless the task is cancelled first (`None`). The two places a
/// round could otherwise hang forever waiting on the UI — an approval prompt
/// and a review prompt — go through this.
async fn cancel_aware<T>(cancel: &Arc<AtomicBool>, future: impl Future<Output = T>) -> Option<T> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    tokio::pin!(future);
    loop {
        tokio::select! {
            biased;
            value = &mut future => return Some(value),
            _ = tokio::time::sleep(CANCEL_POLL) => {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
            }
        }
    }
}

/// One tool round's book-keeping: exactly one terminal result and one
/// `ToolEnd` per call, in call order, whatever happens (success, refusal,
/// cancellation).
struct RoundLedger<'a> {
    calls: &'a [ToolCall],
    /// Pre-edit file content per call (for the diff after a write).
    before: Vec<Option<String>>,
    /// `(outcome, elapsed_ms)` per call once known.
    verdicts: Vec<Option<(ToolOutcome, u64)>>,
    /// Whether the call's `ToolEnd` already went out (exactly once).
    ended: Vec<bool>,
    /// Distinguishes unstarted calls from calls interrupted mid-execution.
    started: Arc<Vec<AtomicBool>>,
    /// Calls whose write was staged: their `ToolEnd` waits for the review
    /// verdict so the UI/JSON shows the final result, not "staged".
    deferred: Vec<bool>,
}

impl<'a> RoundLedger<'a> {
    fn new(calls: &'a [ToolCall]) -> Self {
        let n = calls.len();
        Self {
            calls,
            before: vec![None; n],
            verdicts: vec![None; n],
            ended: vec![false; n],
            started: Arc::new((0..n).map(|_| AtomicBool::new(false)).collect()),
            deferred: vec![false; n],
        }
    }

    fn calls_len(&self) -> usize {
        self.calls.len()
    }

    fn emit_end(
        &mut self,
        i: usize,
        outcome: &ToolOutcome,
        diff: Option<String>,
        elapsed_ms: u64,
        on_event: &mut impl FnMut(AgentEvent),
    ) {
        if self.ended[i] {
            return;
        }
        self.ended[i] = true;
        on_event(AgentEvent::ToolEnd {
            id: self.calls[i].id.clone(),
            name: self.calls[i].name.clone(),
            is_error: outcome.is_error,
            preview: outcome.first_line_preview(160),
            output: event_output(&outcome.text),
            command_record: outcome.command_record.clone(),
            diff,
            elapsed_ms,
        });
    }

    /// Record the outcome and broadcast its terminal event (the diff compares
    /// against the pre-round snapshot for a successful write).
    fn finish(
        &mut self,
        i: usize,
        outcome: ToolOutcome,
        elapsed_ms: u64,
        cwd: &std::path::Path,
        on_event: &mut impl FnMut(AgentEvent),
    ) {
        let diff = if outcome.is_error {
            None
        } else {
            diff_for(cwd, &self.calls[i], self.before[i].as_deref())
        };
        self.emit_end(i, &outcome, diff, elapsed_ms, on_event);
        self.verdicts[i] = Some((outcome, elapsed_ms));
    }

    /// Give every call a terminal result after a cancellation: queued calls
    /// say "not started", running ones say their result is unknown, and a
    /// staged write says it never landed.
    fn cancel_fill(&mut self, on_event: &mut impl FnMut(AgentEvent)) {
        for i in 0..self.calls_len() {
            if self.deferred[i] {
                let path = crate::tools::edited_path(&self.calls[i]).unwrap_or("the file");
                let elapsed = self.verdicts[i].as_ref().map(|(_, ms)| *ms).unwrap_or(0);
                self.verdicts[i] = Some((
                    ToolOutcome::err(format!(
                        "NOT written: {path} — the task was cancelled before the changeset was reviewed; the file is unchanged"
                    )),
                    elapsed,
                ));
                self.deferred[i] = false;
            }
            if self.verdicts[i].is_none() {
                let started = self.started[i].load(Ordering::Relaxed);
                let outcome = if self.calls[i].name == "ask_user" {
                    ToolOutcome::err(
                        "Clarification interrupted. No answer recorded. Do not assume any option.",
                    )
                } else {
                    cancelled_outcome(started)
                };
                self.verdicts[i] = Some((outcome, 0));
            }
            if !self.ended[i] {
                let (outcome, elapsed) = self.verdicts[i]
                    .clone()
                    .expect("every verdict was filled above");
                self.emit_end(i, &outcome, None, elapsed, on_event);
            }
        }
    }
}

impl Agent {
    /// Stop every background job of this session and return how many were
    /// running. The TUI calls this on a `/provider`, `/model` or `/session`
    /// switch, so a switch never leaves orphaned servers behind; a cancelled
    /// task calls it before returning.
    pub fn stop_jobs(&self) -> usize {
        self.ctx
            .jobs
            .as_ref()
            .map(|jobs| jobs.stop_all())
            .unwrap_or(0)
    }

    /// Interrupt the running task AND stop its background jobs (Esc in the
    /// TUI, or the last thing before a session/provider switch).
    pub fn abort_task(&self) -> usize {
        self.cancel.store(true, Ordering::Relaxed);
        self.stop_jobs()
    }

    /// Ask the reviewer about the staged batch, write what was accepted, and
    /// record each staged call's final verdict. Returns the cancellation error
    /// when the review prompt was abandoned — then nothing is written, because
    /// a staged approval must never outlive the task that produced it.
    async fn review_staged(
        &mut self,
        ledger: &mut RoundLedger<'_>,
        steering: &Steering,
        on_event: &mut impl FnMut(AgentEvent),
    ) -> Option<AgentError> {
        if !self.ctx.reviewing() {
            // A mid-round switch out of review must not leave a staged batch
            // behind to be applied later under a different mode; `flush_deferred`
            // turns each staged call into an explicit "not written".
            if let Some(staging) = &self.ctx.staged {
                let _ = staging.take();
            }
            return None;
        }
        let staging = self.ctx.staged.clone()?;
        let mut changes = staging.take();
        if changes.is_empty() {
            return None;
        }
        let summary: Vec<(String, usize, usize)> = changes
            .iter()
            .map(|c| {
                let (added, removed) = c.counts(&self.ctx.cwd);
                (c.display_path(&self.ctx.cwd), added, removed)
            })
            .collect();
        on_event(AgentEvent::ChangesetPending { files: summary });
        // clone the handles the review future borrows: the future's temporaries
        // live through the match arms, and a cancelled review must be able to
        // borrow `self` mutably right there
        let cancel = self.cancel.clone();
        let cwd = self.ctx.cwd.clone();
        let outcome = match self.ctx.reviewer.clone() {
            Some(reviewer) => {
                // An abandoned review prompt must not park the round.
                tokio::select! {
                    biased;
                    _ = steering.wait() => return None,
                    result = cancel_aware(&cancel, reviewer.review_current(&cwd, &mut changes)) => match result {
                        Some(outcome) => outcome,
                        None => return Some(self.finish_cancelled_round(ledger, on_event)),
                    }
                }
            }
            // fail closed: no reviewer, nothing is written
            None => crate::tools::ReviewOutcome::reject_all(
                &changes,
                "review is unavailable in this configuration",
            ),
        };
        if self.cancelled() {
            return Some(self.finish_cancelled_round(ledger, on_event));
        }
        let outcome = if !self.ctx.reviewing() || self.ctx.permission.blocked() {
            crate::tools::ReviewOutcome::reject_all(&changes, "permissions changed during review")
        } else {
            outcome
        };
        if outcome.blocked() || outcome.revising() {
            self.ctx.permission.constrain(outcome.blocked());
        }
        if steering.waiting() {
            // Leave deferred tools to flush_deferred as NOT written.
            return None;
        }
        let results = crate::tools::apply_reviewed(
            &changes,
            &outcome,
            self.ctx.checkpointing.as_ref().map(|c| c.as_ref()),
        );
        for (change, result) in changes.iter().zip(results) {
            let is_error = result.is_err();
            let kind = if !outcome.is_accepted(&change.path) {
                "Denied"
            } else if is_error {
                "Blocked"
            } else {
                "Manual"
            };
            self.ctx.permission.record(
                kind,
                format!("Review · {}", change.display_path(&self.ctx.cwd)),
            );
            let text = outcome.report(change, &self.ctx.cwd, result);
            // one path can be touched by several calls in a round; the last
            // staged content wins, so every call that wrote it shares the
            // verdict
            for i in 0..ledger.calls_len() {
                let targets = crate::tools::edited_path(&ledger.calls[i])
                    .map(|p| self.ctx.cwd.join(p) == change.path)
                    .unwrap_or(false);
                if !ledger.deferred[i] || !targets {
                    continue;
                }
                let elapsed = ledger.verdicts[i].as_ref().map(|(_, ms)| *ms).unwrap_or(0);
                ledger.verdicts[i] = Some((
                    crate::tools::ToolOutcome {
                        text: text.clone(),
                        is_error,
                        attachments: Vec::new(),
                        command_record: None,
                    },
                    elapsed,
                ));
                // the diff the UI shows must describe the write that actually
                // happened; the reviewer may have refreshed the base on a
                // conflict re-read
                if !is_error {
                    ledger.before[i] = change.before.clone();
                }
                ledger.deferred[i] = true;
            }
        }
        None
    }

    /// Would this call's terminal event be a lie right now? True when its
    /// write was parked in the review staging area and is still undecided.
    fn awaits_review(&self, call: &ToolCall) -> bool {
        if !self.ctx.reviewing() {
            return false;
        }
        let (Some(staging), Some(rel)) =
            (self.ctx.staged.as_ref(), crate::tools::edited_path(call))
        else {
            return false;
        };
        !(call.name == "delete_file" && call.arguments["dry_run"].as_bool() == Some(true))
            && staging.contains(&self.ctx.cwd.join(rel))
    }

    /// post_tool hooks are advisory: they run, get reported, and never change
    /// the result the model already has.
    async fn run_post_tool_hook(
        &mut self,
        call: &ToolCall,
        outcome: &ToolOutcome,
        on_event: &mut impl FnMut(AgentEvent),
    ) {
        if self.hooks.is_empty() {
            return;
        }
        let hooks = self.hooks.after(
            "post_tool",
            &self.ctx.cwd,
            serde_json::json!({
                "tool": call.name,
                "args": call.arguments,
                "is_error": outcome.is_error,
                "preview": outcome.first_line_preview(200),
            }),
        );
        let Some(runs) = cancel_aware(&self.cancel, hooks).await else {
            return;
        };
        for run in runs {
            on_event(AgentEvent::Hook {
                event: run.event,
                command: run.command,
                ok: run.ok,
                preview: run.output,
            });
        }
    }

    /// Close every deferred (staged) call after the review: one `ToolEnd`,
    /// now that the disk state is final, plus the post_tool hooks that were
    /// held back. A staged write that never got a verdict means nothing
    /// landed, and the model is told so.
    async fn flush_deferred(
        &mut self,
        ledger: &mut RoundLedger<'_>,
        on_event: &mut impl FnMut(AgentEvent),
    ) {
        let cwd = self.ctx.cwd.clone();
        for i in 0..ledger.calls_len() {
            if !ledger.deferred[i] || ledger.ended[i] {
                continue;
            }
            let Some((outcome, elapsed_ms)) = ledger.verdicts[i].take() else {
                continue;
            };
            let outcome = if outcome.text.starts_with("staged ") {
                let path = crate::tools::edited_path(&ledger.calls[i]).unwrap_or("the file");
                ToolOutcome::err(format!(
                    "NOT written: {path} — the staged change was not applied; the file is unchanged"
                ))
            } else {
                outcome
            };
            let diff = if outcome.is_error {
                None
            } else {
                diff_for(&cwd, &ledger.calls[i], ledger.before[i].as_deref())
            };
            ledger.emit_end(i, &outcome, diff, elapsed_ms, on_event);
            ledger.deferred[i] = false;
            self.run_post_tool_hook(&ledger.calls[i], &outcome, on_event)
                .await;
            ledger.verdicts[i] = Some((outcome, elapsed_ms));
        }
    }

    /// Finalize a round a cancellation cut short: every call gets a terminal
    /// result (queued calls say "not started"), the staged review is discarded
    /// unwritten, background jobs are stopped, and the history stays valid
    /// (one tool result per call, in call order) before the error propagates.
    fn finish_cancelled_round(
        &mut self,
        ledger: &mut RoundLedger<'_>,
        on_event: &mut impl FnMut(AgentEvent),
    ) -> AgentError {
        if let Some(staging) = &self.ctx.staged {
            let _ = staging.take();
        }
        self.stop_jobs();
        ledger.cancel_fill(on_event);
        for i in 0..ledger.calls_len() {
            let (outcome, _) = ledger.verdicts[i]
                .take()
                .expect("every call has a terminal result");
            if let Some(goal) = &self.goal {
                goal.lock().unwrap().observe(&ledger.calls[i], &outcome);
            }
            let mut message =
                Message::tool_result(&ledger.calls[i].id, outcome.text, outcome.is_error);
            message.images = outcome.attachments;
            message.command_record = outcome.command_record;
            self.history.push(message);
        }
        AgentError::Cancelled
    }
}

fn message_started(assistant: bool, emit: &mut impl FnMut(AgentEvent)) -> Option<u64> {
    let timestamp = super::session::now_secs();
    if timestamp == 0 {
        return None;
    }
    emit(AgentEvent::MessageStarted {
        assistant,
        timestamp,
    });
    Some(timestamp)
}

/// Keep display-only progress separate from recoverable assistant text.
#[derive(Default)]
struct RoundOutput {
    text: String,
    timestamp: Option<u64>,
    summarizing: bool,
    summaries: Vec<String>,
}

impl RoundOutput {
    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.summaries.is_empty()
    }

    fn finish_summary(&mut self, emit: &mut impl FnMut(AgentEvent)) {
        if std::mem::take(&mut self.summarizing) {
            emit(AgentEvent::SummaryEnd);
        }
    }

    fn forward(&mut self, event: StreamEvent, emit: &mut impl FnMut(AgentEvent)) {
        match event {
            StreamEvent::SummaryStart | StreamEvent::SummaryEnd => self.finish_summary(emit),
            StreamEvent::SummaryDelta(text) => {
                if text.is_empty() || (!self.summarizing && text.trim().is_empty()) {
                    return;
                }
                if !self.summarizing {
                    self.summaries.push(String::new());
                    self.summarizing = true;
                    emit(AgentEvent::SummaryStart);
                }
                self.summaries.last_mut().unwrap().push_str(&text);
                emit(AgentEvent::SummaryDelta { text });
            }
            StreamEvent::TextDelta(text) if text.is_empty() => {}
            StreamEvent::TextDelta(text) => {
                self.finish_summary(emit);
                if self.timestamp.is_none() && !text.trim().is_empty() {
                    self.timestamp = message_started(true, emit);
                }
                self.text.push_str(&text);
                emit(AgentEvent::TextDelta { text });
            }
            StreamEvent::PreparingAgents(count) => {
                self.finish_summary(emit);
                emit(AgentEvent::PreparingAgents { count });
            }
        }
    }
}

/// What one provider round cost in wall time, measured end-to-end at the
/// agent level (retries inside the provider wrapper included — the user
/// waits through those too).
struct RoundTiming {
    latency_ms: u64,
    ttft_ms: Option<u64>,
}

#[cfg(test)]
mod backpressure_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn answer_time_is_sampled_once_at_the_first_visible_token() {
        let mut output = RoundOutput::default();
        let mut events = Vec::new();
        let mut emit = |event| events.push(event);
        output.forward(StreamEvent::SummaryDelta("Overview".into()), &mut emit);
        output.forward(StreamEvent::TextDelta("  ".into()), &mut emit);
        assert_eq!(output.timestamp, None);
        output.forward(StreamEvent::TextDelta("正文".into()), &mut emit);
        let at = output.timestamp.unwrap();
        output.forward(StreamEvent::TextDelta("继续".into()), &mut emit);
        assert_eq!(output.timestamp, Some(at));
        let stamps: Vec<_> = events
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::MessageStarted {
                    assistant,
                    timestamp,
                } => Some((assistant, timestamp)),
                _ => None,
            })
            .collect();
        assert_eq!(stamps, [(true, at)]);
    }

    fn call(name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "t".into(),
            name: name.into(),
            arguments: args,
        }
    }

    /// The classification is deliberately conservative: only known-pure reads
    /// overlap. An unknown (or MCP) tool is serialized because its side effects
    /// are not ours to assume.
    #[test]
    fn tool_classes_are_conservative() {
        for name in [
            "read_file",
            "list_dir",
            "glob",
            "search_files",
            "fetch_url",
            "job_output",
        ] {
            assert_eq!(
                tool_class(&call(name, json!({}))),
                ToolClass::Read,
                "{name}"
            );
        }
        for name in [
            "todo_write",
            "write_file",
            "apply_patch",
            "delete_file",
            "move_file",
            "run_command",
            "mcp_server_do_thing",
            "unknown_tool",
        ] {
            assert_eq!(
                tool_class(&call(name, json!({"path": "x"}))),
                ToolClass::Write,
                "{name}"
            );
        }
        for args in [json!({}), json!({"read_only":true})] {
            assert_eq!(tool_class(&call("delegate", args)), ToolClass::Delegate);
        }
        for args in [json!({"read_only":false}), json!({"read_only":"false"})] {
            assert_eq!(tool_class(&call("delegate", args)), ToolClass::Write);
        }
        // a background start is its own class, a foreground command is a write
        assert_eq!(
            tool_class(&call(
                "run_command",
                json!({"command": "serve", "background": true})
            )),
            ToolClass::Background
        );
        assert_eq!(
            tool_class(&call("run_command", json!({"command": "serve"}))),
            ToolClass::Write
        );
    }

    /// The two cancellation states are distinguishable and name what happened:
    /// a queued call never ran, a running one may have left a partial write.
    #[test]
    fn cancelled_outcomes_name_the_state() {
        let queued = cancelled_outcome(false);
        assert!(queued.is_error);
        assert!(queued.text.contains("not started"));
        let running = cancelled_outcome(true);
        assert!(running.is_error);
        assert!(running.text.contains("cancelled while running"));
        assert_ne!(queued.text, running.text);
    }

    /// The ledger is the round's single source of terminal results: filling a
    /// cancelled round twice must not emit two ToolEnd events per call.
    #[test]
    fn ledger_emits_one_end_per_call_even_when_filled_twice() {
        let calls = vec![
            call("write_file", json!({"path": "a"})),
            call("other", json!({})),
        ];
        let mut ledger = RoundLedger::new(&calls);
        let mut events = 0;
        ledger.cancel_fill(&mut |_| events += 1);
        ledger.cancel_fill(&mut |_| events += 1);
        assert_eq!(events, 2, "one ToolEnd per call, even on a double fill");
        assert!(ledger.verdicts.iter().all(|v| v.is_some()));
        assert!(ledger.ended.iter().all(|ended| *ended));
    }
}
