use super::*;
use crate::llm::{LlmError, LlmRequest, StreamEvent};
use tokio::sync::mpsc;

fn reply(text: &str, reason: &str) -> LlmResponse {
    LlmResponse {
        content: Some(text.into()),
        stop_reason: Some(reason.into()),
        usage: Usage {
            output_tokens: Some(5),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn delegates(n: usize, read_only: bool) -> LlmResponse {
    LlmResponse {
        tool_calls: (0..n)
            .map(|i| ToolCall {
                id: format!("d{i}"),
                name: "delegate".into(),
                arguments: json!({"prompt":format!("worker{i}"), "read_only":read_only}),
            })
            .collect(),
        ..Default::default()
    }
}

struct Workers(Probe);

#[async_trait::async_trait]
impl Provider for Workers {
    fn describe(&self) -> String {
        "workers".into()
    }
    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        unreachable!()
    }
    async fn complete_stream(
        &self,
        req: LlmRequest,
        _: mpsc::Sender<StreamEvent>,
    ) -> Result<LlmResponse, LlmError> {
        assert!(req.tools.iter().all(|t| t.name != "delegate"));
        let prompt = req.messages.last().unwrap().text();
        self.0.enter();
        let slow = prompt == "worker0";
        tokio::time::sleep(Duration::from_millis(if slow { 500 } else { 30 })).await;
        self.0.leave();
        Ok(reply(&format!("{}{prompt}", "长".repeat(5000)), "stop"))
    }
}

fn workers(n: usize, read_only: bool, limit: usize) -> (Agent, Probe) {
    let probe = Probe::default();
    let mut agent = agent_with(vec![delegates(n, read_only), reply("done", "stop")]);
    agent.ctx.subagent = Some(Arc::new(SubAgentRunnerImpl::new(
        Arc::new(Workers(probe.clone())),
        test_ctx(),
        "worker system".into(),
        4,
        60_000,
    )));
    agent.max_parallel_agents = limit;
    (agent, probe)
}

#[tokio::test(start_paused = true)]
async fn parallel_agents_keep_order_full_reports_and_costs() {
    for (ro, limit, expected) in [(true, 4, 4), (true, 2, 2), (true, 1, 1), (false, 4, 1)] {
        let (mut agent, probe) = workers(6, ro, limit);
        let mut ends = Vec::new();
        let mut running = std::collections::HashSet::new();
        let mut progress = std::collections::HashSet::new();
        let mut peak = 0;
        agent
            .run_task("research", |ev| match ev {
                AgentEvent::SubAgentProgress { id, detail } => {
                    assert!(running.contains(&id));
                    assert_eq!(detail, "Round 1 complete");
                    progress.insert(id);
                }
                AgentEvent::ToolRunning { id } => {
                    assert!(running.insert(id));
                    peak = peak.max(running.len());
                }
                AgentEvent::ToolEnd { id, is_error, .. } => {
                    assert!(!is_error);
                    assert!(running.remove(&id));
                    ends.push(id);
                }
                _ => {}
            })
            .await
            .unwrap();
        assert_eq!((probe.calls(), probe.peak(), peak), (6, expected, expected));
        assert_eq!(ends.len(), 6);
        assert_eq!(progress.len(), 6);
        if expected > 1 {
            assert_ne!(ends[0], "d0");
        }
        for i in 0..6 {
            let result = &agent.history.msgs[2 + i];
            assert_eq!(result.tool_call_id.as_ref().unwrap(), &format!("d{i}"));
            assert!(result.text().ends_with(&format!("worker{i}")));
            assert!(result.text().chars().count() > 5000);
        }
        assert_eq!(agent.usage().output_tokens, Some(35));
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_drops_running_delegates_and_skips_the_queue() {
    let (mut agent, probe) = workers(6, true, 2);
    let flag = agent.cancel_token();
    let mut outcomes = vec![];
    let result = agent
        .run_task("cancel", |ev| match ev {
            AgentEvent::ToolRunning { .. } => flag.store(true, Ordering::Relaxed),
            AgentEvent::ToolEnd { output, .. } => outcomes.push(output),
            _ => {}
        })
        .await;
    assert!(matches!(result, Err(AgentError::Cancelled)));
    assert_eq!(outcomes.len(), 6);
    assert_eq!(probe.calls(), 2);
    assert_eq!(
        outcomes
            .iter()
            .filter(|s| s.starts_with("not started"))
            .count(),
        4
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|s| s.starts_with("cancelled while"))
            .count(),
        2
    );
}

fn plan() -> LlmResponse {
    LlmResponse {
        tool_calls: vec![ToolCall {
            id: "p".into(),
            name: "todo_write".into(),
            arguments: json!({"todos":[{"content":"deliver report","status":"completed"}]}),
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn continuation_joins_history_and_only_commits_plan_after_final_text() {
    let mut agent = agent_with(vec![
        plan(),
        reply("甲", "length"),
        reply("乙", "max_tokens"),
        reply("丙", "stop"),
    ]);
    agent.ctx.todos = Some(Arc::default());
    let mut events = Vec::new();
    let result = agent
        .run_task("report", |ev| match ev {
            AgentEvent::TextDelta { text } => events.push(text),
            AgentEvent::TodosUpdated { items } => events.push(items[0].1.clone()),
            _ => {}
        })
        .await
        .unwrap();
    assert_eq!(events, ["in_progress", "甲", "乙", "丙", "completed"]);
    assert_eq!(result, "甲乙丙");
    assert_eq!(agent.history.msgs.len(), 4);
    assert_eq!(agent.history.msgs[3].text(), result);
    assert_eq!(agent.usage().output_tokens, Some(15));
}

#[tokio::test]
async fn exhausted_continuations_preserve_partial_result_and_open_plan() {
    let mut agent = agent_with(vec![
        plan(),
        reply("a", "length"),
        reply("b", "length"),
        reply("c", "length"),
        reply("d", "length"),
        reply("too late", "stop"),
    ]);
    agent.ctx.todos = Some(Arc::default());
    assert!(matches!(
        agent.run_task("report", |_| {}).await,
        Err(AgentError::IncompleteOutput(_))
    ));
    assert_eq!(agent.history.msgs.last().unwrap().text(), "abcd");
    assert_eq!(agent.ctx.todos.unwrap().snapshot()[0].status, "in_progress");
}

#[tokio::test]
async fn malformed_or_truncated_batches_never_partially_execute() {
    for reason in ["length", "tool_calls"] {
        let mut batch = delegates(2, true);
        batch.stop_reason = Some(reason.into());
        batch.tool_calls[0] = ToolCall {
            id: "wrong".into(),
            name: "write_file".into(),
            arguments: json!({"path":"should-not-exist","content":"unsafe"}),
        };
        batch.tool_calls[1].arguments = json!("{\"prompt\":\"partial");
        let mut agent = agent_with(vec![batch, plan(), reply("done", "stop")]);
        agent.ctx.cwd = scratch_named("discard-invalid-batch");
        let mut starts = Vec::new();
        agent
            .run_task("work", |ev| {
                if let AgentEvent::ToolStart { id, .. } = ev {
                    starts.push(id)
                }
            })
            .await
            .unwrap();
        assert_eq!(starts, ["p"]);
        assert!(!agent.ctx.cwd.join("should-not-exist").exists());
        assert_eq!(agent.history.msgs.len(), 4);
    }
}

#[tokio::test(start_paused = true)]
async fn manual_delegate_retry_only_dispatches_one_reader() {
    let (mut agent, probe) = workers(3, true, 2);
    let mut call = delegates(1, true).tool_calls.remove(0);
    let mut events = vec![];
    let report = agent
        .run_prepared("Retry agent #1", vec![], Some(call.clone()), |e| {
            events.push(e)
        })
        .await
        .unwrap();
    assert!(report.ends_with("worker0"));
    assert_eq!(probe.calls(), 1);
    assert!(!events
        .iter()
        .any(|e| matches!(e, AgentEvent::RoundDone { .. })));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::SubAgentDone { success: true, .. }))
            .count(),
        1
    );
    assert_eq!(agent.usage().output_tokens, Some(5));
    assert_eq!(agent.history.msgs[2].text(), report);
    call.arguments["read_only"] = json!(false);
    assert!(agent
        .run_prepared("bad retry", vec![], Some(call), |_| {})
        .await
        .is_err());
    assert_eq!(probe.calls(), 1);
}
