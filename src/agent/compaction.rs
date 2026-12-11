use crate::llm::{LlmError, LlmRequest, Message, Usage};

use super::{Agent, AgentError, AgentEvent};

impl Agent {
    /// Context budget in estimated tokens (`/context` display).
    pub fn max_context_tokens(&self) -> u64 {
        self.max_context_tokens
    }

    /// Share of the budget at which auto-compaction fires (percent) — reported
    /// by `/context` so the number is not a mystery.
    pub fn compact_threshold_percent() -> u32 {
        (Self::COMPACT_THRESHOLD * 100.0) as u32
    }

    /// Rough token weight of the tool catalog — the same formula `/context`
    /// prints. The wire bills it on every round, so every estimate that is
    /// compared against a real prompt size must include it.
    fn tools_est_tokens(&self) -> u64 {
        self.registry
            .specs()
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
        let raw = self.history.estimate_tokens() + self.tools_est_tokens();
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
    pub(super) fn observe_prompt_tokens(&mut self, usage: &Usage) {
        let Some(measured) = usage.prompt_total_tokens.or(usage.input_tokens) else {
            return;
        };
        if measured < Self::CALIB_FLOOR_TOKENS {
            return;
        }
        let est = self.history.estimate_tokens() + self.tools_est_tokens();
        if est == 0 {
            return;
        }
        self.token_calib = (measured as f64 / est as f64).clamp(Self::CALIB_MIN, Self::CALIB_MAX);
        self.measured_prompt = Some(measured);
    }

    /// Manual compaction replaces older turns once the provider has returned
    /// a nonempty summary. `force` allows compaction even within the budget.
    pub async fn compact(&mut self, force: bool) -> Result<String, AgentError> {
        let before_tokens = self.history.estimate_tokens();
        let target = if force { 0 } else { self.max_context_tokens };
        let Some((cut, transcript)) = self.history.plan_compaction(before_tokens, target) else {
            return Ok(if !force && before_tokens <= target {
                "Nothing to compact. The context is already within budget. Use `/compact force` to summarize older messages anyway.".into()
            } else {
                "Nothing to compact. There are no eligible older messages.".into()
            });
        };
        let summary = self.summarize_dropped(transcript).await?;
        if summary.trim().is_empty() {
            return Err(LlmError::Format("the summarizer returned an empty summary".into()).into());
        }

        self.history.drop_head(cut);
        self.history.insert_summary(summary);
        let messages = if cut == 1 { "message" } else { "messages" };
        Ok(format!(
            "Compacted {cut} {messages} into a summary ({before_tokens} → {} estimated tokens).",
            self.history.estimate_tokens()
        ))
    }

    /// Auto-compact trigger point: at this share of the token budget the next
    /// round preemptively compacts (summary replaces dropped turns) instead of
    /// letting plain trimming silently lose them mid-task.
    const COMPACT_THRESHOLD: f64 = 0.8;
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
        let budget = self.max_context_tokens;
        // calibrated: the same estimate the footer bar shows, so what the
        // user sees and what triggers compaction agree
        if (self.calibrated_est_tokens() as f64) < budget as f64 * Self::COMPACT_THRESHOLD {
            return None;
        }
        // trim targets live in RAW history-estimate space — scale by the
        // calibration, then take the tool catalog off the top (it is billed
        // every round and trimming cannot shrink it)
        // goal: (R' + tools) × calib ≤ budget × target  →  R' ≤ budget×target/calib − tools
        let raw_target = ((budget as f64 * Self::COMPACT_TARGET) / self.token_calib) as u64;
        let raw_target = raw_target.saturating_sub(self.tools_est_tokens());
        let dropped = self.history.take_beyond_text(raw_target)?;
        on_event(AgentEvent::AutoCompactStarted);
        let note: String = match self.summarize_dropped(dropped).await {
            Ok(summary) if !summary.is_empty() => {
                let labelled = if summary.contains("FILES:") {
                    summary
                } else {
                    // a model that ignored the shape still gets a label, so the
                    // UI can say the summary is unstructured
                    format!("[unstructured summary]\n{summary}")
                };
                self.history.insert_summary(labelled);
                "auto-compacted: older turns replaced by a summary".into()
            }
            _ => {
                // summarizer unavailable → fall back to silent trimming so
                // the next round still fits
                self.history.trim_to_tokens(
                    ((budget as f64 / self.token_calib) as u64)
                        .saturating_sub(self.tools_est_tokens()),
                );
                "auto-compacted: older turns dropped (summarizer unavailable)".into()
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
        agent.max_context_tokens = before.estimate_tokens() - 1;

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
        }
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
        assert_eq!(a.measured_prompt_tokens(), None);
    }

    #[tokio::test]
    async fn calibration_scales_the_compact_trigger() {
        // raw estimate is under 80% of the budget, but the model bills
        // twice the estimate → calibrated crosses the threshold and the
        // compaction must fire instead of waiting for the raw guess
        let mut a = agent_with(vec![]); // summarizer unavailable → trim path
        let budget = a.max_context_tokens;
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
