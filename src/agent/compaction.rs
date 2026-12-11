use crate::llm::{LlmRequest, Message, Usage};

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

    /// Manual compaction (`/compact`): pull the oldest droppable messages OUT
    /// of the history — only as many as the budget requires; `force` drops
    /// everything droppable — ask the provider to compress them into a short
    /// summary, and splice the summary into the system prompt. When the
    /// summarizer fails the messages are gone anyway, so the note says so.
    pub async fn compact(&mut self, force: bool) -> Result<String, AgentError> {
        let before_tokens = self.history.estimate_tokens();
        let before_msgs = self.history.msgs_len();
        let target = if force { 0 } else { self.max_context_tokens };
        let Some(dropped) = self.history.take_beyond_text(target) else {
            return Ok(if force {
                "nothing to compact — no droppable turns yet".into()
            } else {
                "nothing to compact — context is already under budget (use `/compact force` to drop anyway)"
                    .into()
            });
        };
        let dropped_msgs = before_msgs - self.history.msgs_len();
        match self.summarize_dropped(&dropped).await {
            Ok(summary) if !summary.is_empty() => {
                self.history.insert_summary(summary);
                Ok(format!(
                    "compacted: {dropped_msgs} messages replaced by a summary ({before_tokens} → {} est. tokens)",
                    self.history.estimate_tokens()
                ))
            }
            _ => Ok(format!(
                "compacted: {dropped_msgs} messages DROPPED with no summary (summarizer unavailable) — lossy ({before_tokens} → {} est. tokens)",
                self.history.estimate_tokens()
            )),
        }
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
    /// failure plain `trim_to_tokens` remains the safety net (same as the
    /// manual path).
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
        let note: String = match self.summarize_dropped(&dropped).await {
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

    async fn summarize_dropped(&self, transcript: &str) -> Result<String, AgentError> {
        let req = LlmRequest {
            messages: vec![
                Message::system(Self::SUMMARY_PROMPT),
                Message::user(transcript.to_string()),
            ],
            tools: vec![],
        };
        let resp = self.provider.complete(req).await?;
        Ok(resp.text_or_empty().to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use crate::agent::tests::{agent_with, scratch, test_ctx};
    use crate::llm::mock::MockProvider;
    use crate::llm::{LlmResponse, Message, Provider, ToolCall, Usage};
    use crate::tools::ToolRegistry;

    use super::{Agent, AgentEvent};

    #[tokio::test]
    async fn compact_summarizes_dropped_turns() {
        // two tasks → two turns; the first is dropped and summarized
        let script = vec![
            LlmResponse {
                content: Some("task one finished".into()),
                ..Default::default()
            },
            LlmResponse {
                content: Some("task two finished".into()),
                ..Default::default()
            },
            LlmResponse {
                content: Some("BULLET-1 goal; BULLET-2 pending".into()), // summarizer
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
            120, // small budget: turn 1 must overshoot
            4,
        );
        agent.ctx.cwd = scratch().to_path_buf();
        let pad = " ".repeat(700); // push token estimate over the budget
        agent
            .run_task(&format!("turn one {pad}"), |_| {})
            .await
            .unwrap();
        agent.run_task("turn two", |_| {}).await.unwrap();
        assert!(agent.history.msgs_len() >= 3, "two turns stored");

        let note = agent.compact(false).await.unwrap();
        assert!(note.contains("summary"), "got: {note}");
        let msgs = agent.history.messages();
        assert!(
            msgs.iter()
                .any(|m| m.role == crate::llm::Role::System && m.text().contains("BULLET-1")),
            "summary must ride the system prompt"
        );
        assert!(
            !msgs
                .iter()
                .any(|m| m.role == crate::llm::Role::User && m.text().contains("turn one")),
            "dropped turn's user message must be gone"
        );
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
        assert!(note.starts_with("nothing to compact"), "got: {note}");
        assert_eq!(
            a.history.msgs_len(),
            msgs_before,
            "under budget nothing may be dropped"
        );

        // ... but `force` drops the droppable part on purpose
        let forced = a.compact(true).await.unwrap();
        assert!(
            !forced.starts_with("nothing to compact"),
            "force must act under budget: {forced}"
        );
        assert!(
            a.history.msgs_len() < msgs_before,
            "force dropped the older turn"
        );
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
