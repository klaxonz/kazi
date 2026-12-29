use crate::llm::{LlmError, LlmRequest, Message, Role, Usage};

use super::{Agent, AgentError, AgentEvent, CompactionRecord, TrimRecord};

/// First integer count at 80%, including windows above f64 precision.
pub fn compact_threshold(budget: u64) -> u64 {
    budget - budget / 5
}

impl Agent {
    /// Context budget in estimated tokens (`/context` display).
    pub fn max_context_tokens(&self) -> u64 {
        self.context_budget.effective
    }

    /// Share of the budget at which auto-compaction fires (percent) — reported
    /// by `/context` so the number is not a mystery.
    pub fn compact_threshold_percent() -> u32 {
        compact_threshold(100) as u32
    }

    /// Share of the budget auto-compaction compacts down to (percent) — the
    /// second number `/context` prints.
    pub fn compact_target_percent() -> u32 {
        (Self::COMPACT_TARGET * 100.0) as u32
    }

    /// Rough token weight of the tool catalog — the same formula `/context`
    /// prints. The wire bills it on every round, so every estimate that is
    /// compared against a real prompt size must include it.
    fn tools_est_tokens(&self) -> u64 {
        Self::tool_weight(&self.request_tools())
    }

    pub(super) fn tool_weight(tools: &[crate::llm::ToolSpec]) -> u64 {
        tools
            .iter()
            .map(|t| {
                (t.name.len() + t.description.len() + t.parameters.to_string().len()) as u64 / 4
            })
            .sum()
    }

    /// Whole-prompt estimate (history + tool catalog) × the observed
    /// estimate/reality ratio: the number the budget bar and the compaction
    /// trigger actually compare against.
    pub fn calibrated_est_tokens(&self) -> u64 {
        self.estimate_with(self.tools_est_tokens())
    }

    pub(super) fn estimate_with(&self, overhead: u64) -> u64 {
        let raw = self.history.estimate_tokens().saturating_add(overhead);
        (raw as f64 * self.token_calib).round() as u64
    }

    /// The estimate→reality ratio observed so far (1.0 until a round with
    /// usable usage numbers has run).
    pub fn token_calib(&self) -> f64 {
        self.token_calib
    }

    /// The prompt size the last round was actually billed, when it said.
    pub fn measured_prompt_tokens(&self) -> Option<u64> {
        self.measured_prompt
    }

    /// Rounds below this size never update the calibration: tokenizer noise
    /// on a tiny prompt would swing the ratio for no good reason.
    const CALIB_FLOOR_TOKENS: u64 = 2_048;
    /// Calibration bounds: a wrong wire number must not collapse or blow up
    /// the budget machinery.
    const CALIB_MIN: f64 = 0.25;
    const CALIB_MAX: f64 = 4.0;

    /// Compare the prompt tokens the provider just billed against our
    /// character estimate — history AND tool catalog, because that is what
    /// the wire bills — and keep the ratio. Called right after a round
    /// resolves, while the history still matches what was sent.
    pub(super) fn observe_prompt_tokens(&mut self, usage: &Usage, req: &LlmRequest) {
        let Some(measured) = usage.prompt_total_tokens.or(usage.input_tokens) else {
            return;
        };
        self.measured_prompt = Some(measured);
        if measured < Self::CALIB_FLOOR_TOKENS {
            return;
        }
        let count = self.history.msgs_len() + usize::from(self.history.system.is_some());
        let extras = req
            .messages
            .iter()
            .skip(count)
            .map(super::context::estimate_msg_tokens)
            .sum::<u64>();
        let est = self.history.estimate_tokens() + Self::tool_weight(&req.tools) + extras;
        if est == 0 {
            return;
        }
        self.token_calib = (measured as f64 / est as f64).clamp(Self::CALIB_MIN, Self::CALIB_MAX);
    }

    /// Manual compaction replaces older turns once the provider has returned
    /// a nonempty summary. `force` allows compaction even within the budget.
    /// History is only mutated after a usable summary: a failed manual
    /// compaction keeps the whole conversation (and says so in `/context`).
    pub async fn compact(&mut self, force: bool) -> Result<String, AgentError> {
        let before_tokens = self.history.estimate_tokens();
        let head_before = self.history.head_dropped;
        let target = if force {
            0
        } else {
            self.history_target(self.context_budget.effective, self.tools_est_tokens())
        };
        let Some((cut, transcript)) = self.history.plan_compaction(before_tokens, target) else {
            return Ok(if !force && before_tokens <= target {
                "Nothing to compact. The context is already within budget. Use `/compact force` to summarize older messages anyway.".into()
            } else {
                "Nothing to compact. There are no eligible older messages.".into()
            });
        };
        let summary = match self.summarize_dropped(transcript).await {
            Ok(summary) => summary,
            Err(error) => {
                self.record_compaction(CompactionRecord {
                    model: self.provider_model(),
                    planned_msgs: cut,
                    planned_from: head_before + 1,
                    planned_to: head_before + cut,
                    kept_from: head_before + 1,
                    kept_to: head_before + self.history.msgs_len(),
                    tokens_before: before_tokens,
                    tokens_after: before_tokens,
                    error: Some(error.to_string()),
                    ..Default::default()
                });
                return Err(error);
            }
        };
        if summary.trim().is_empty() {
            let error: AgentError =
                LlmError::Format("the summarizer returned an empty summary".into()).into();
            self.record_compaction(CompactionRecord {
                model: self.provider_model(),
                planned_msgs: cut,
                planned_from: head_before + 1,
                planned_to: head_before + cut,
                kept_from: head_before + 1,
                kept_to: head_before + self.history.msgs_len(),
                tokens_before: before_tokens,
                tokens_after: before_tokens,
                error: Some(error.to_string()),
                ..Default::default()
            });
            return Err(error);
        }

        let structured = summary.contains("FILES:");
        let summary_chars = summary.chars().count();
        self.apply_summary(cut, summary);
        let after_tokens = self.history.estimate_tokens();
        self.record_compaction(CompactionRecord {
            model: self.provider_model(),
            planned_msgs: cut,
            planned_from: head_before + 1,
            planned_to: head_before + cut,
            structured,
            summary_chars,
            kept_from: self.history.head_dropped + 1,
            kept_to: self.history.head_dropped + self.history.msgs_len(),
            tokens_before: before_tokens,
            tokens_after: after_tokens,
            error: None,
        });
        let messages = if cut == 1 { "message" } else { "messages" };
        Ok(format!(
            "Compacted {cut} {messages} into a summary ({before_tokens} → {after_tokens} estimated tokens)."
        ))
    }

    fn apply_summary(&mut self, cut: usize, summary: String) {
        self.context_stats.dropped_turns += self.history.msgs[..cut]
            .iter()
            .filter(|m| m.role == Role::User)
            .count() as u64;
        self.history.drop_head(cut);
        self.history.insert_summary(summary);
    }

    /// Keep one compaction attempt for `/context`: successes count as
    /// compactions, failures as summarizer failures (they explain why older
    /// turns were trimmed instead of summarized).
    fn record_compaction(&mut self, record: CompactionRecord) {
        if record.error.is_some() {
            self.context_stats.summarizer_failures += 1;
        } else {
            self.context_stats.compactions += 1;
        }
        self.context_stats.last_compaction = Some(record);
    }

    /// Plain safety trim between rounds, recorded for `/context`: which
    /// messages (and turns) went, which range survived, and how far the
    /// estimate moved. The target excludes tools and calibration.
    fn trim_context(&mut self, target: u64) {
        let len = self.history.msgs_len();
        let head_before = self.history.head_dropped;
        let turns_before = self
            .history
            .msgs
            .iter()
            .filter(|message| message.role == Role::User)
            .count();
        let before_tokens = self.history.estimate_tokens();
        self.history.trim_to_tokens(target);
        let dropped = len - self.history.msgs_len();
        if dropped == 0 {
            return;
        }
        let turns_after = self
            .history
            .msgs
            .iter()
            .filter(|message| message.role == Role::User)
            .count();
        let record = TrimRecord {
            dropped_msgs: dropped,
            dropped_turns: turns_before.saturating_sub(turns_after),
            from_msg: head_before + 1,
            to_msg: head_before + dropped,
            kept_from: self.history.head_dropped + 1,
            kept_to: self.history.head_dropped + self.history.msgs_len(),
            before_tokens,
            after_tokens: self.history.estimate_tokens(),
        };
        self.context_stats.trims += 1;
        self.context_stats.dropped_turns += record.dropped_turns as u64;
        self.context_stats.last_trim = Some(record);
    }

    fn history_target(&self, budget: u64, overhead: u64) -> u64 {
        ((budget as f64 / self.token_calib) as u64).saturating_sub(overhead)
    }

    /// Level auto-compaction compacts down to — headroom for the rounds that
    /// follow, instead of hugging the budget edge.
    const COMPACT_TARGET: f64 = 0.6;

    /// Proactive compaction, called between rounds inside `run_task`. Returns
    /// `Some(note)` when it acted. Compacts whatever overshoots the budget so
    /// the summary has headroom before the next provider call. On summarizer
    /// failure plain `trim_to_tokens` remains the safety net.
    pub async fn maybe_auto_compact(
        &mut self,
        on_event: &mut impl FnMut(AgentEvent),
    ) -> Option<String> {
        self.compact_before_request(self.tools_est_tokens(), on_event)
            .await
    }

    pub(super) async fn compact_before_request(
        &mut self,
        overhead: u64,
        on_event: &mut impl FnMut(AgentEvent),
    ) -> Option<String> {
        let budget = self.context_budget.effective;
        // calibrated: the same estimate the footer bar shows, so what the
        // user sees and what triggers compaction agree
        if self.estimate_with(overhead) < compact_threshold(budget) {
            return None;
        }
        // trim targets live in RAW history-estimate space — scale by the
        // calibration, then take the tool catalog off the top (it is billed
        // every round and trimming cannot shrink it)
        // goal: (R' + tools) × calib ≤ budget × target  →  R' ≤ budget×target/calib − tools
        let raw_target =
            self.history_target((budget as f64 * Self::COMPACT_TARGET) as u64, overhead);
        let before_tokens = self.history.estimate_tokens();
        let head_before = self.history.head_dropped;
        // Plan first, mutate only after a usable summary: a summarizer
        // failure must not silently drop the turns it was meant to preserve.
        let (cut, transcript) = self.history.plan_compaction(before_tokens, raw_target)?;
        on_event(AgentEvent::AutoCompactStarted);
        let model = self.provider_model();
        let note: String = match self.summarize_dropped(transcript).await {
            Ok(summary) if !summary.trim().is_empty() => {
                let structured = summary.contains("FILES:");
                let summary_chars = summary.chars().count();
                let labelled = if structured {
                    summary
                } else {
                    // a model that ignored the shape still gets a label, so the
                    // UI can say the summary is unstructured
                    format!("[unstructured summary]\n{summary}")
                };
                self.apply_summary(cut, labelled);
                self.record_compaction(CompactionRecord {
                    model,
                    planned_msgs: cut,
                    planned_from: head_before + 1,
                    planned_to: head_before + cut,
                    structured,
                    summary_chars,
                    kept_from: self.history.head_dropped + 1,
                    kept_to: self.history.head_dropped + self.history.msgs_len(),
                    tokens_before: before_tokens,
                    tokens_after: self.history.estimate_tokens(),
                    error: None,
                });
                "auto-compacted: older turns replaced by a summary".into()
            }
            result => {
                let error = match result {
                    Ok(_) => "the summarizer returned an empty summary".to_string(),
                    Err(error) => error.to_string(),
                };
                // summarizer unavailable → plain trimming remains the safety
                // net, but only what the calibrated budget really needs goes
                self.trim_context(self.history_target(budget, overhead));
                // the safety trim may have nothing it is allowed to drop
                // (single turn, pinned turn); say which one happened
                let dropped = self.history.head_dropped > head_before;
                self.record_compaction(CompactionRecord {
                    model,
                    planned_msgs: cut,
                    planned_from: head_before + 1,
                    planned_to: head_before + cut,
                    kept_from: self.history.head_dropped + 1,
                    kept_to: self.history.head_dropped + self.history.msgs_len(),
                    tokens_before: before_tokens,
                    tokens_after: self.history.estimate_tokens(),
                    error: Some(error),
                    ..Default::default()
                });
                if dropped {
                    "auto-compacted: older turns dropped (summarizer unavailable)".into()
                } else {
                    "auto-compacted: summarizer unavailable, original history kept intact".into()
                }
            }
        };
        on_event(AgentEvent::AutoCompactDone {
            note: note.clone(),
            est_tokens: self.calibrated_est_tokens(),
        });
        Some(note)
    }

    /// Fixed-shape summarizer prompt: a free-form summary is hard to trust and
    /// impossible to scan; four named sections keep the facts the next round
    /// actually needs (paths, decisions, open work, next step).
    const SUMMARY_PROMPT: &'static str = "Compress the following agent conversation transcript for a compacted context window. Reply in EXACTLY this shape, terse bullets, no prose:\nGOAL: one line\nFILES: every path touched or discussed, with what happened to it\nDECISIONS: choices made and why (one line each)\nOPEN: unfinished work or unanswered questions\nNEXT: the single next step";

    async fn summarize_dropped(&self, transcript: String) -> Result<String, AgentError> {
        let req = LlmRequest {
            messages: vec![
                Message::system(Self::SUMMARY_PROMPT),
                Message::user(transcript),
            ],
            tools: vec![],
        };
        let resp = self.provider.complete(req).await?;
        if resp.length_limited() {
            return Err(AgentError::IncompleteOutput(
                "context summary hit the output limit",
            ));
        }
        Ok(resp.content.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use tokio::sync::{mpsc, oneshot};

    use crate::agent::context::History;
    use crate::agent::tests::{agent_with, scratch, test_ctx};
    use crate::llm::mock::MockProvider;
    use crate::llm::{LlmRequest, LlmResponse, Message, Provider, StreamEvent, ToolCall, Usage};
    use crate::tools::ToolRegistry;

    use super::{Agent, AgentEvent, LlmError};

    struct DeferredSummarizer {
        requests: mpsc::UnboundedSender<(LlmRequest, oneshot::Sender<LlmResponse>)>,
    }

    #[async_trait::async_trait]
    impl Provider for DeferredSummarizer {
        fn describe(&self) -> String {
            "deferred test summarizer".into()
        }

        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let (reply, summary) = oneshot::channel();
            self.requests.send((request, reply)).unwrap();
            Ok(summary.await.unwrap())
        }

        async fn complete_stream(
            &self,
            request: LlmRequest,
            _: mpsc::Sender<StreamEvent>,
        ) -> Result<LlmResponse, LlmError> {
            self.complete(request).await
        }
    }

    #[test]
    fn threshold_rounds_up_and_never_overflows() {
        assert_eq!(super::compact_threshold(1_000_000), 800_000);
        assert_eq!(super::compact_threshold(60_001), 48_001);
        assert_eq!(super::compact_threshold(u64::MAX), u64::MAX / 5 * 4);
    }

    #[tokio::test]
    async fn pinned_input_over_the_known_window_is_kept_for_recovery() {
        let mut agent = agent_with(vec![]);
        agent.context_budget.window = Some(100);
        agent.context_budget.effective = 100;
        let text = "x".repeat(1000);
        let result = agent.run_task(&text, |_| {}).await;
        assert!(matches!(
            result,
            Err(crate::agent::AgentError::ContextFull { budget: 100, .. })
        ));
        assert_eq!(agent.history.msgs.last().unwrap().text(), text);
    }

    fn compactable_history() -> History {
        let mut history = History::new(Some("system instructions".into()));
        history.insert_summary("previous summary".into());
        history.head_dropped = 4;
        history.push(Message::user("first task"));
        history.push(Message::assistant_with_calls(
            None,
            vec![ToolCall {
                id: "read".into(),
                name: "read_file".into(),
                arguments: json!({"path": "earlier.txt"}),
            }],
        ));
        history.push(Message::tool_result("read", "older tool output", false));
        history.push(Message::assistant("first answer"));
        history.push(Message::user("second task"));
        history.push(Message::assistant("second answer"));
        history.push(Message::user("latest task"));
        history.push(Message::assistant("latest answer"));
        history.pin(7);
        history
    }

    fn assert_same_history(actual: &History, expected: &History) {
        assert_eq!(actual.system, expected.system);
        assert_eq!(actual.msgs, expected.msgs);
        assert_eq!(actual.pinned, expected.pinned);
        assert_eq!(actual.head_dropped, expected.head_dropped);
    }

    #[tokio::test]
    async fn compact_summarizes_dropped_turns() {
        let (requests, mut pending) = mpsc::unbounded_channel();
        let mut agent = agent_with(vec![]);
        agent.provider = Arc::new(DeferredSummarizer { requests });
        agent.history = compactable_history();
        let before = agent.history.clone();
        agent.context_budget.effective = agent.calibrated_est_tokens() - 1;

        let note = {
            let mut compact = std::pin::pin!(agent.compact(false));
            assert!(futures::poll!(compact.as_mut()).is_pending());
            let (request, reply) = pending.try_recv().unwrap();
            let transcript = request.messages[1].text();
            for text in [
                "first task",
                "earlier.txt",
                "older tool output",
                "first answer",
            ] {
                assert!(transcript.contains(text), "{transcript}");
            }
            for text in ["second task", "latest task", "previous summary"] {
                assert!(!transcript.contains(text), "{transcript}");
            }
            reply
                .send(LlmResponse {
                    content: Some("GOAL: summarize the first task".into()),
                    ..Default::default()
                })
                .unwrap();
            compact.await.unwrap()
        };

        assert!(note.contains("4 messages"), "{note}");
        assert_eq!(agent.history.msgs.as_slice(), &before.msgs[4..]);
        assert_eq!(agent.history.head_dropped, before.head_dropped + 4);
        assert_eq!(agent.history.pins_list(), vec![(3, "latest answer".into())]);
        let system = agent.history.system.as_deref().unwrap();
        assert!(system.starts_with(before.system.as_deref().unwrap()));
        assert!(system.ends_with("GOAL: summarize the first task"));
    }

    #[tokio::test]
    async fn compact_noop_when_under_budget() {
        // two turns under a generous budget: plain /compact must not touch them
        let script = vec![
            LlmResponse {
                content: Some("first answer".into()),
                ..Default::default()
            },
            LlmResponse {
                content: Some("second answer".into()),
                ..Default::default()
            },
            LlmResponse {
                content: Some("SUMMARY".into()), // summarizer (only `force` gets here)
                ..Default::default()
            },
        ];
        let mut a = agent_with(script);
        a.run_task("tiny one", |_| {}).await.unwrap();
        a.run_task("tiny two", |_| {}).await.unwrap();
        let msgs_before = a.history.msgs_len();

        let note = a.compact(false).await.unwrap();
        assert!(note.contains("already within budget"), "got: {note}");
        assert_eq!(
            a.history.msgs_len(),
            msgs_before,
            "under budget nothing may be dropped"
        );

        // ... but `force` drops the droppable part on purpose
        let forced = a.compact(true).await.unwrap();
        assert!(
            forced.contains("into a summary"),
            "force must act: {forced}"
        );
        assert!(
            a.history.msgs_len() < msgs_before,
            "force dropped the older turn"
        );
    }

    #[tokio::test]
    async fn compact_preserves_history_when_no_summary_arrives() {
        for (script, reason) in [
            (vec![], "mock script exhausted"),
            (vec![LlmResponse::default()], "empty summary"),
            (
                vec![LlmResponse {
                    content: Some(" \n\t".into()),
                    ..Default::default()
                }],
                "empty summary",
            ),
        ] {
            let mut agent = agent_with(script);
            agent.history = compactable_history();
            let before = agent.history.clone();

            let error = agent.compact(true).await.unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
            assert_same_history(&agent.history, &before);
            // `/context` must be able to say which range the failure kept
            let stats = agent.context_stats();
            assert_eq!(stats.summarizer_failures, 1);
            let record = stats.last_compaction.as_ref().expect("failure recorded");
            assert!(record.error.as_deref().is_some_and(|e| e.contains(reason)));
            assert_eq!(record.planned_from, before.head_dropped + 1);
            assert!(record.planned_msgs > 0);
            assert_eq!(record.kept_from, before.head_dropped + 1);
            assert_eq!(record.kept_to, before.head_dropped + before.msgs_len());
        }
    }

    #[tokio::test]
    async fn compact_records_summary_provenance_and_dropped_range() {
        let mut agent = agent_with(vec![LlmResponse {
            content: Some("GOAL: keep going\nFILES: earlier.txt (read)".into()),
            ..Default::default()
        }]);
        agent.history = compactable_history();
        let head = agent.history.head_dropped;
        let before = agent.history.estimate_tokens();
        agent.context_budget.effective = agent.calibrated_est_tokens() - 1;

        let note = agent.compact(false).await.expect("compaction succeeds");
        assert!(note.contains("into a summary"), "{note}");
        let stats = agent.context_stats();
        assert_eq!(stats.compactions, 1);
        assert_eq!(stats.summarizer_failures, 0);
        let record = stats.last_compaction.as_ref().expect("success recorded");
        assert_eq!(record.model, "mock", "the summarizer model is named");
        assert_eq!(record.planned_msgs, 4);
        assert_eq!(record.planned_from, head + 1);
        assert_eq!(record.planned_to, head + 4);
        assert!(record.structured, "a FILES: summary is marked structured");
        assert!(record.summary_chars > 0);
        assert!(record.error.is_none());
        assert_eq!(record.kept_from, agent.history.head_dropped + 1);
        assert_eq!(
            record.kept_to,
            agent.history.head_dropped + agent.history.msgs_len()
        );
        assert_eq!(record.tokens_before, before);
        assert_eq!(record.tokens_after, agent.history.estimate_tokens());
    }

    #[tokio::test]
    async fn failed_auto_compact_keeps_the_planned_range() {
        // No scripted summarizer: the summarizer call fails after the plan.
        let mut agent = agent_with(vec![]);
        agent.history = compactable_history();
        let head = agent.history.head_dropped;
        // Trigger the 80% rule and demand a compaction far below the plan
        // (the tool catalog alone dominates this budget).
        agent.context_budget.effective = agent.tools_est_tokens() + 200;

        let note = agent
            .maybe_auto_compact(&mut |_| {})
            .await
            .expect("over budget: compaction is attempted");
        assert!(note.contains("summarizer unavailable"), "{note}");

        let stats = agent.context_stats();
        assert_eq!(stats.summarizer_failures, 1);
        let record = stats.last_compaction.as_ref().expect("failure recorded");
        assert_eq!(record.planned_from, head + 1);
        assert_eq!(record.planned_to, head + 6);
        assert!(
            record
                .error
                .as_deref()
                .is_some_and(|e| e.contains("mock script exhausted")),
            "{:?}",
            record.error
        );
        // the failed attempt itself dropped nothing; the safety trim owns the
        // final head, and the record states what survived
        let trim = stats.last_trim.as_ref().expect("safety trim recorded");
        assert_eq!(
            record.kept_from,
            agent.history.head_dropped + 1,
            "kept range starts right after everything actually dropped"
        );
        assert_eq!(
            record.kept_to,
            agent.history.head_dropped + agent.history.msgs_len()
        );
        // The summary would have replaced six messages to reach 60%. Only
        // the four-message first turn needs trimming to fit the full budget.
        assert_eq!(trim.dropped_msgs, 4);
        assert_eq!(agent.history.msgs[0].text(), "second task");
        assert_eq!(agent.history.pins_len(), 1, "the pinned turn survived");
    }

    #[tokio::test]
    async fn failed_auto_compact_without_a_droppable_turn_keeps_every_message() {
        // One long task with several tool rounds: the plan can fold completed
        // rounds, but a failed summarizer must not apply that plan. The safety
        // trim only knows whole turns, so it drops nothing → every message is
        // still there, and `/context` says so.
        let mut agent = agent_with(vec![]); // summarizer call fails
        agent.history = History::new(Some("sys".into()));
        agent.history.push(Message::user("one long task"));
        for i in 0..3 {
            agent.history.push(Message::assistant_with_calls(
                None,
                vec![ToolCall {
                    id: format!("c{i}"),
                    name: "list_dir".into(),
                    arguments: json!({"path": "."}),
                }],
            ));
            agent
                .history
                .push(Message::tool_result(format!("c{i}"), "listing", false));
        }
        let before = agent.history.msgs_len();
        // tools alone exceed the trigger, so the plan always has work
        agent.context_budget.effective = agent.tools_est_tokens() + 200;

        let note = agent
            .maybe_auto_compact(&mut |_| {})
            .await
            .expect("an over-budget single task is still planned");
        assert!(note.contains("kept intact"), "{note}");
        assert_eq!(agent.history.msgs_len(), before, "nothing may be lost");
        assert_eq!(agent.history.head_dropped, 0);

        let stats = agent.context_stats();
        assert!(
            stats.last_trim.is_none(),
            "the safety trim had no whole turn to drop"
        );
        let record = stats.last_compaction.as_ref().expect("failure recorded");
        assert_eq!(record.planned_msgs, 3, "the plan covered completed rounds");
        assert_eq!(record.planned_from, 1);
        assert_eq!(record.planned_to, 3);
        assert_eq!(record.kept_from, 1);
        assert_eq!(record.kept_to, before);
        assert!(record.error.is_some());
        let report = crate::agent::console::context_report(&agent);
        assert!(report.contains("original history kept intact"), "{report}");
        assert!(report.contains("planned #1–#3"), "{report}");
    }

    #[tokio::test]
    async fn dropping_compact_while_summarizing_preserves_history() {
        let (requests, mut pending) = mpsc::unbounded_channel();
        let mut agent = agent_with(vec![]);
        agent.provider = Arc::new(DeferredSummarizer { requests });
        agent.history = compactable_history();
        let before = agent.history.clone();

        let (_, reply) = {
            let mut compact = std::pin::pin!(agent.compact(true));
            assert!(futures::poll!(compact.as_mut()).is_pending());
            pending.try_recv().unwrap()
        };

        assert!(reply.is_closed());
        assert_same_history(&agent.history, &before);
    }

    #[tokio::test]
    async fn auto_compact_fires_at_threshold_mid_task() {
        // Direct trigger test: pad history past 80% of a tight budget, then a
        // provider call (the summarizer) must compress older turns in place.
        let pad = " ".repeat(600); // ≈ 180 tokens
        let script = vec![
            LlmResponse {
                content: Some("round one checking".into()),
                tool_calls: vec![ToolCall {
                    id: "t1".into(),
                    name: "list_dir".into(),
                    arguments: json!({"path": "."}),
                }],
                ..Default::default()
            },
            LlmResponse {
                content: Some("round two checking".into()),
                tool_calls: vec![ToolCall {
                    id: "t2".into(),
                    name: "list_dir".into(),
                    arguments: json!({"path": "."}),
                }],
                ..Default::default()
            },
            LlmResponse {
                content: Some("SUMMARY-BULLETS".into()), // summarizer after round 2
                ..Default::default()
            },
            LlmResponse {
                content: Some("done".into()),
                ..Default::default()
            },
        ];
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
        let mut agent = Agent::with_parallel(
            provider,
            ToolRegistry::builtin(),
            test_ctx(),
            Some("sys".into()),
            10,
            400, // 0.8 × 400 = 320 triggers the check
            4,
        );
        agent.ctx.cwd = scratch().to_path_buf();
        let answer = agent
            .run_task(&format!("big task {pad}"), |_| {})
            .await
            .unwrap();
        // Round 3's final answer comes after the between-rounds compaction
        assert_eq!(answer, "done");
        // round-1/2 tool rounds are already summarized; verify splicing here
        assert!(
            agent
                .history
                .messages()
                .iter()
                .any(|m| m.role == crate::llm::Role::System
                    && m.text().contains("SUMMARY-BULLETS")),
            "summary must have been spliced by run_task's auto-compact"
        );
    }

    #[tokio::test]
    async fn auto_compact_runs_between_rounds_of_run_task() {
        // Wires the loop-level trigger through run_task: two tool-bearing
        // rounds push the history across the threshold, the between-rounds
        // check must consume the summarizer response and splice the summary,
        // and the task then finishes with round 3's answer.
        let big = " ".repeat(300); // a few hundred tokens of padding per turn
        let script = vec![
            LlmResponse {
                content: Some(format!("checking {big}")),
                tool_calls: vec![ToolCall {
                    id: "t1".into(),
                    name: "list_dir".into(),
                    arguments: json!({"path": "."}),
                }],
                ..Default::default()
            },
            LlmResponse {
                content: Some(format!("still checking {big}")),
                tool_calls: vec![ToolCall {
                    id: "t2".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "Cargo.toml"}),
                }],
                ..Default::default()
            },
            LlmResponse {
                content: Some("SUMMARY-BULLETS".into()), // summarizer between rounds
                ..Default::default()
            },
            LlmResponse {
                content: Some("done".into()),
                ..Default::default()
            },
        ];
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
        let mut agent = Agent::with_parallel(
            provider,
            ToolRegistry::builtin(),
            test_ctx(),
            Some("sys".into()),
            5,
            600, // trigger at 480; two padded tool rounds blow past it
            4,
        );
        agent.ctx.cwd = scratch().to_path_buf();

        let events: std::sync::Arc<std::sync::Mutex<Vec<AgentEvent>>> = Default::default();
        let sink = events.clone();
        let answer = agent
            .run_task(&format!("huge {big}"), move |ev| {
                sink.lock().unwrap().push(ev);
            })
            .await
            .unwrap();
        assert_eq!(answer, "done", "run must finish after compaction");
        let evs = events.lock().unwrap();
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::AutoCompactStarted)),
            "run_task must trigger auto-compact between rounds, events: {evs:?}"
        );
        assert!(evs
            .iter()
            .any(|e| matches!(e, AgentEvent::AutoCompactDone { .. })));
    }

    #[tokio::test]
    async fn auto_compact_falls_back_to_trim_when_summarizer_fails() {
        // Script exhausted after round 1's tool call → summarizer call errors
        // → fallback path must silently trim, and the task must still finish.
        let pad = " ".repeat(600);
        let script = vec![LlmResponse {
            content: Some("checking".into()),
            tool_calls: vec![ToolCall {
                id: "t1".into(),
                name: "list_dir".into(),
                arguments: json!({"path": "."}),
            }],
            ..Default::default()
        }];
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
        let mut agent = Agent::with_parallel(
            provider,
            ToolRegistry::builtin(),
            test_ctx(),
            Some("sys".into()),
            3,
            400,
            4,
        );
        agent.ctx.cwd = scratch().to_path_buf();

        let result = agent.run_task(&format!("big task {pad}"), |_| {}).await;
        // MockProvider errors when the script runs dry → the run ends with a
        // Provider error, not a context blowup — trim kept the request legal.
        assert!(result.is_err(), "script runs dry: {result:?}");
        let est = agent.history.estimate_tokens();
        assert!(
            est <= 400,
            "fallback trim must bring context under the budget: {est}"
        );
    }

    #[tokio::test]
    async fn auto_compact_silent_when_small() {
        let script = vec![LlmResponse {
            content: Some("tiny answer".into()),
            ..Default::default()
        }];
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
        let mut agent = Agent::with_parallel(
            provider,
            ToolRegistry::builtin(),
            test_ctx(),
            Some("sys".into()),
            5,
            60_000,
            4,
        );
        agent.ctx.cwd = scratch().to_path_buf();
        let events: std::sync::Arc<std::sync::Mutex<Vec<AgentEvent>>> = Default::default();
        let sink = events.clone();
        agent
            .run_task("tiny", move |ev| {
                sink.lock().unwrap().push(ev);
            })
            .await
            .unwrap();
        assert!(
            !events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, AgentEvent::AutoCompactStarted)),
            "small task must never trigger auto-compact"
        );
    }

    #[tokio::test]
    async fn measured_prompt_tokens_calibrate_the_estimate() {
        // the scripted round claims a prompt a few times bigger than our
        // char estimate: the agent keeps that ratio and reports the
        // calibrated number, so the budget bar tracks reality, not the guess.
        // (history grown first so the observed ratio stays inside the clamp)
        let mut a = agent_with(vec![LlmResponse {
            content: Some("done".into()),
            usage: Usage {
                input_tokens: Some(12_000),
                prompt_total_tokens: Some(12_000),
                ..Default::default()
            },
            ..Default::default()
        }]);
        while a.history.estimate_tokens() < 4_000 {
            a.history.push(Message::user(
                "conversation filler to raise the estimate".to_string(),
            ));
        }
        assert_eq!(a.token_calib(), 1.0, "nothing measured yet");
        let mut est_in_event = 0;
        a.run_task("hello", |ev| {
            if let AgentEvent::RoundDone { est_tokens, .. } = ev {
                est_in_event = est_tokens;
            }
        })
        .await
        .unwrap();
        let raw = a.history.estimate_tokens();
        assert!(raw < 12_000, "the char estimate is still the guess: {raw}");
        assert_eq!(a.measured_prompt_tokens(), Some(12_000));
        assert!(
            (1.0..4.0).contains(&a.token_calib()),
            "kept, unclamped, and off unity: {}",
            a.token_calib()
        );
        // RoundDone fires right after the observation, so its calibrated
        // number IS what the round billed — est × ratio == measured
        assert_eq!(
            est_in_event, 12_000,
            "RoundDone reports the calibrated count"
        );
    }

    #[tokio::test]
    async fn tiny_rounds_do_not_swing_the_calibration() {
        // below the floor, tokenizer noise would swing the ratio for no
        // good reason — the estimate stays untouched
        let mut a = agent_with(vec![LlmResponse {
            content: Some("done".into()),
            usage: Usage {
                input_tokens: Some(30),
                prompt_total_tokens: Some(30),
                ..Default::default()
            },
            ..Default::default()
        }]);
        a.run_task("hi", |_| {}).await.unwrap();
        assert_eq!(a.token_calib(), 1.0, "below the 2 048-token floor");
        assert_eq!(a.measured_prompt_tokens(), Some(30));
    }

    #[tokio::test]
    async fn calibration_scales_the_compact_trigger() {
        // raw estimate is under 80% of the budget, but the model bills
        // twice the estimate → calibrated crosses the threshold and the
        // compaction must fire instead of waiting for the raw guess
        let mut a = agent_with(vec![]); // summarizer unavailable → trim path
        let budget = a.context_budget.effective;
        let filler = "some conversation filler to grow the estimate ".repeat(20);
        while a.history.estimate_tokens() < budget / 2 {
            a.history.push(Message::user(filler.clone()));
        }
        let raw = a.history.estimate_tokens();
        assert!(
            raw < budget * 8 / 10,
            "raw is under the raw threshold: {raw}"
        );
        a.token_calib = 2.0;
        let note = a.maybe_auto_compact(&mut |_| {}).await;
        assert!(note.is_some(), "the calibrated estimate tripped it");
        // and the untouched calibration leaves the same history alone
        let mut b = agent_with(vec![]);
        let mut msg = filler.clone();
        while b.history.estimate_tokens() < budget / 2 {
            b.history.push(Message::user(msg.clone()));
            msg.push_str("more ");
        }
        assert!(b.maybe_auto_compact(&mut |_| {}).await.is_none());
    }
}
