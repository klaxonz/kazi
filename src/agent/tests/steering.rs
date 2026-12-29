//! Exercise steering through the real request and tool scheduler, including
//! the races where there will never be another model request in this task.
use std::{
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};

use super::{agent_with, scratch_named, AgentError, AgentEvent, MockProvider};
use crate::agent::Steering;
use crate::llm::{LlmError, LlmRequest, LlmResponse, Message, Provider, StreamEvent, ToolCall};
use crate::tools::{
    Approver, Decision, Permission, PermissionMode, ReviewOutcome, Reviewer, Tool, ToolCtx,
    ToolError,
};

struct Recording {
    mock: MockProvider,
    requests: Mutex<Vec<LlmRequest>>,
}

#[async_trait::async_trait]
impl Provider for Recording {
    fn describe(&self) -> String {
        "recording".into()
    }
    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        unreachable!()
    }
    async fn complete_stream(
        &self,
        req: LlmRequest,
        tx: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(req.clone());
        self.mock.complete_stream(req, tx).await
    }
}

fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    }
}
fn write() -> ToolCall {
    call(
        "write",
        "write_file",
        json!({"path":"never.txt","content":"never"}),
    )
}
fn tools(tool_calls: Vec<ToolCall>) -> LlmResponse {
    LlmResponse {
        tool_calls,
        ..Default::default()
    }
}
fn answer() -> LlmResponse {
    LlmResponse {
        content: Some("done".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn pending_corrections_follow_paired_results_exactly_once_before_next_decision() {
    let read = call("read", "read_file", json!({"path":"sync.txt"}));
    let provider = Arc::new(Recording {
        mock: MockProvider::new(vec![tools(vec![read, write()]), answer()]),
        requests: Mutex::default(),
    });
    let mut agent = agent_with(vec![]);
    agent.provider = provider.clone();
    agent.ctx.cwd = scratch_named("steer-read");
    std::fs::write(agent.ctx.cwd.join("sync.txt"), "timeout = 15").unwrap();
    let inbox = Steering::default();
    agent.set_steering(inbox.clone());
    let mut events = Vec::new();
    let correction = "only inspect\n不要修改重试次数";
    agent
        .run_task("check timeout", |event| match event {
            AgentEvent::RoundDone { round: 1, .. } => {
                inbox.push(correction.into());
                let id = inbox.push("withdraw me".into());
                inbox.push("in seconds".into());
                assert_eq!(inbox.withdraw(id).as_deref(), Some("withdraw me"));
            }
            AgentEvent::SteeringDelivered { id, text } => {
                assert_eq!(provider.requests.lock().unwrap().len(), 2);
                assert_eq!(inbox.withdraw(id), None);
                events.push((id, text));
            }
            _ => {}
        })
        .await
        .unwrap();
    assert_eq!(events, [(1, correction.into()), (3, "in seconds".into())]);
    assert!(inbox.pending().is_empty());
    assert!(!agent.ctx.cwd.join("never.txt").exists());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].messages.len(), 2);
    let sent = &requests[1].messages;
    assert_eq!(sent.len(), 7);
    assert_eq!(sent[1], Message::user("check timeout"));
    assert_eq!(sent[3].tool_call_id.as_deref(), Some("read"));
    assert!(sent[3].text().contains("timeout = 15"));
    assert_eq!(sent[4].tool_call_id.as_deref(), Some("write"));
    assert!(sent[4].text().contains("not started"));
    assert_eq!(
        &sent[5..],
        &[Message::user(correction), Message::user("in seconds")]
    );
    agent.history.trim_to_tokens(1);
    assert_eq!(agent.history.msgs.len(), 7);
    assert_eq!(
        agent
            .history
            .msgs
            .iter()
            .filter(|m| m.starts_turn())
            .count(),
        1
    );
    let restored: Vec<Message> =
        serde_json::from_value(serde_json::to_value(&agent.history.msgs).unwrap()).unwrap();
    assert!(restored[4].steering && restored[5].steering);
}

struct Park(Steering);
#[async_trait::async_trait]
impl Approver for Park {
    async fn decide(&self, _: &str, _: &str) -> Decision {
        self.0.push("no command".into());
        std::future::pending().await
    }
}
#[async_trait::async_trait]
impl Reviewer for Park {
    async fn review(
        &self,
        _: &std::path::Path,
        _: &[crate::tools::checkpoint::StagedChange],
    ) -> ReviewOutcome {
        self.0.push("no edits".into());
        std::future::pending().await
    }
}

#[tokio::test]
async fn steering_abandons_pending_command_approval_and_replans() {
    let shell = call(
        "shell",
        "run_command",
        json!({"command":"echo not-approved"}),
    );
    let mut agent = agent_with(vec![tools(vec![shell]), answer()]);
    let inbox = Steering::default();
    agent.set_steering(inbox.clone());
    agent.ctx.approver = Arc::new(Park(inbox));
    let mut waits = vec![];
    let mut ends = vec![];
    let run = agent.run_task("inspect", |event| match event {
        AgentEvent::ToolApproval { waiting, .. } => waits.push(waiting),
        AgentEvent::ToolEnd { output, .. } => ends.push(output),
        AgentEvent::ToolRunning { .. } => panic!("approval still pending"),
        _ => {}
    });
    tokio::time::timeout(Duration::from_secs(3), run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waits, [true, false]);
    assert_eq!(ends.len(), 1);
    assert!(ends[0].contains("not started"));
    assert_eq!(agent.history.msgs[3].text(), "no command");
}

#[tokio::test]
async fn steering_abandons_staged_writes_before_review_can_apply() {
    let mut agent = agent_with(vec![tools(vec![write()]), answer()]);
    let inbox = Steering::default();
    agent.set_steering(inbox.clone());
    agent.ctx.cwd = scratch_named("steer-review");
    agent.ctx.permission = Permission::new(PermissionMode::Review);
    agent.ctx.staged = Some(Arc::new(crate::tools::checkpoint::Staging::new()));
    agent.ctx.reviewer = Some(Arc::new(Park(inbox)));
    let mut ends = vec![];
    let run = agent.run_task("edit", |event| {
        if let AgentEvent::ToolEnd { output, .. } = event {
            ends.push(output);
        }
    });
    tokio::time::timeout(Duration::from_secs(3), run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ends.len(), 1);
    assert!(ends[0].contains("NOT written"));
    assert_eq!(agent.history.msgs[3].text(), "no edits");
    assert!(!agent.ctx.cwd.join("never.txt").exists());
    assert!(agent.ctx.staged.as_ref().unwrap().is_empty());
}

struct AlreadyRunning(Steering);
#[async_trait::async_trait]
impl Tool for AlreadyRunning {
    fn name(&self) -> &str {
        "already_running"
    }
    fn description(&self) -> &str {
        "simulated in-flight tool"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    async fn run(&self, _: &Value, _: &ToolCtx) -> Result<String, ToolError> {
        self.0.push("stop edits".into());
        tokio::task::yield_now().await;
        Ok("actual result".into())
    }
}

#[tokio::test]
async fn steering_during_an_in_flight_write_preserves_result_and_blocks_next_write() {
    let first = call("started", "already_running", json!({}));
    let mut agent = agent_with(vec![tools(vec![first, write()]), answer()]);
    let inbox = Steering::default();
    agent.set_steering(inbox.clone());
    agent.ctx.cwd = scratch_named("steer-in-flight");
    agent.registry = agent.registry.register(Arc::new(AlreadyRunning(inbox)));
    let mut ends = vec![];
    agent
        .run_task("edit", |event| {
            if let AgentEvent::ToolEnd { id, .. } = event {
                ends.push(id);
            }
        })
        .await
        .unwrap();
    assert_eq!(ends, ["started", "write"]);
    assert_eq!(agent.history.msgs[2].text(), "actual result");
    assert!(agent.history.msgs[3].text().contains("not started"));
    assert_eq!(agent.history.msgs[4].text(), "stop edits");
    assert!(!agent.ctx.cwd.join("never.txt").exists());
}

#[tokio::test]
async fn late_steering_stays_retractable_and_does_not_cross_task_boundaries() {
    let mut agent = agent_with(vec![answer(), answer()]);
    let inbox = Steering::default();
    agent.set_steering(inbox.clone());
    agent
        .run_task("first", |event| {
            if let AgentEvent::TextDelta { .. } = event {
                inbox.push("late".into());
            }
        })
        .await
        .unwrap();
    agent.run_task("second", |_| {}).await.unwrap();
    assert_eq!(inbox.take_pending(), [(1, "late".into())]);
    assert!(inbox.pending().is_empty());
    assert!(!agent.history.msgs.iter().any(|m| m.steering));
}

#[tokio::test]
async fn cancellation_or_limit_before_dispatch_does_not_mark_steering_delivered() {
    for cancel in [true, false] {
        let mut agent = agent_with(vec![]);
        let inbox = Steering::default();
        agent.set_steering(inbox.clone());
        if cancel {
            agent.cancel_token().store(true, Ordering::Relaxed);
        } else {
            agent.context_budget.max_input = Some(60_000);
        }
        let text = "x".repeat(300_000);
        let id = inbox.push(text.clone());
        let result = agent
            .run_prepared_task("question", vec![], |event| {
                assert!(!matches!(event, AgentEvent::SteeringDelivered { .. }));
            })
            .await;
        if cancel {
            assert!(matches!(result, Err(AgentError::Cancelled)));
        } else {
            assert!(matches!(result, Err(AgentError::ContextFull { .. })));
        }
        assert_eq!(inbox.withdraw(id), Some(text));
        assert!(!agent.history.msgs.iter().any(|m| m.steering));
    }
}
