//! Exercise the Agent/Provider boundary independently of wire-protocol parsing.
use super::*;
use crate::llm::{LlmError, LlmRequest, Message, RetryProvider, StreamEvent};
use std::collections::VecDeque;
use std::sync::Mutex;
use tokio::sync::mpsc;

enum Finish {
    Reply(LlmResponse),
    Fail(LlmError),
    Hold(tokio::sync::oneshot::Sender<mpsc::Sender<StreamEvent>>),
}

type Attempt = (Vec<StreamEvent>, Finish);

struct Script {
    name: &'static str,
    attempts: Mutex<VecDeque<Attempt>>,
    requests: Mutex<Vec<Vec<Message>>>,
}

#[async_trait::async_trait]
impl Provider for Script {
    fn describe(&self) -> String {
        self.name.into()
    }

    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        unreachable!()
    }

    async fn complete_stream(
        &self,
        req: LlmRequest,
        tx: mpsc::Sender<StreamEvent>,
    ) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(req.messages);
        let (events, finish) = self
            .attempts
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected replay");
        for event in events {
            tx.send(event).await.unwrap();
        }
        match finish {
            Finish::Reply(reply) => Ok(reply),
            Finish::Fail(error) => Err(error),
            Finish::Hold(sender) => {
                sender.send(tx).unwrap();
                std::future::pending().await
            }
        }
    }
}

fn scripted(name: &'static str, attempts: Vec<Attempt>) -> (Agent, Arc<Script>) {
    let script = Arc::new(Script {
        name,
        attempts: Mutex::new(attempts.into()),
        requests: Mutex::default(),
    });
    let mut agent = agent_with(vec![]);
    agent.provider = script.clone();
    (agent, script)
}

fn reply(answer: &str, summaries: &[&str]) -> Finish {
    Finish::Reply(LlmResponse {
        content: Some(answer.into()),
        summaries: summaries.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    })
}

fn record(trace: &mut Vec<String>, event: AgentEvent) {
    trace.push(match event {
        AgentEvent::SummaryStart => "start".into(),
        AgentEvent::SummaryDelta { text } => format!("summary:{text}"),
        AgentEvent::SummaryEnd => "end".into(),
        AgentEvent::TextDelta { text } => format!("answer:{text}"),
        AgentEvent::ToolStart { name, id, .. } => format!("tool:{name}:{id}"),
        AgentEvent::ToolEnd { id, is_error, .. } => format!("done:{id}:{is_error}"),
        _ => return,
    });
}

#[tokio::test]
async fn streamed_segments_surround_the_read_without_replaying_the_complete_response() {
    use StreamEvent::*;
    let read = ToolCall {
        name: "read_file".into(),
        id: "r".into(),
        arguments: json!({"path":"sync.txt"}),
    };
    let (mut agent, script) = scripted(
        "summary-read",
        vec![
            (
                vec![
                    SummaryStart,
                    SummaryDelta("核对".into()),
                    SummaryDelta("".into()),
                    SummaryDelta("同步配置".into()),
                    SummaryEnd,
                ],
                Finish::Reply(LlmResponse {
                    summaries: vec!["核对同步配置".into()],
                    tool_calls: vec![read.clone()],
                    ..Default::default()
                }),
            ),
            (
                vec![
                    SummaryStart,
                    SummaryDelta("确认超时值".into()),
                    // Some adapters switch straight to the answer.
                    TextDelta("15 秒".into()),
                ],
                reply("15 秒", &["确认超时值"]),
            ),
            (vec![TextDelta("完成".into())], reply("完成", &[])),
        ],
    );
    agent.ctx.cwd = scratch_named("summary-read");
    std::fs::write(agent.ctx.cwd.join("sync.txt"), "timeout = 15\n").unwrap();
    let mut trace = Vec::new();
    let answer = agent
        .run_task("查一下同步超时", |e| record(&mut trace, e))
        .await
        .unwrap();
    assert_eq!(answer, "15 秒");
    assert_eq!(
        trace,
        [
            "start",
            "summary:核对",
            "summary:同步配置",
            "end",
            "tool:read_file:r",
            "done:r:false",
            "start",
            "summary:确认超时值",
            "end",
            "answer:15 秒",
        ]
    );
    trace.clear();
    agent
        .run_task("继续", |e| record(&mut trace, e))
        .await
        .unwrap();
    assert_eq!(trace, ["answer:完成"]);
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().flatten().all(|m| m.summaries.is_empty()));
    let messages = &requests[2];
    assert_eq!(messages.last().unwrap().text(), "继续");
    assert_eq!(messages[messages.len() - 2].text(), answer);
    assert!(messages.iter().any(|m| m.text().contains("timeout = 15")));
    assert!(messages
        .iter()
        .any(|m| m.tool_calls.as_slice() == std::slice::from_ref(&read)));
    for m in requests.iter().flatten().chain(&agent.history.msgs) {
        assert!(!m.text().contains("核对同步配置") && !m.text().contains("确认超时值"));
    }
}

#[tokio::test]
async fn complete_response_fills_missing_summaries_and_preserves_separate_segments() {
    use StreamEvent::*;
    let (mut agent, _) = scripted(
        "summary-complete",
        vec![
            (
                vec![],
                reply("最终回答", &["", "第一段", " \t", "第二段", ""]),
            ),
            (
                vec![
                    SummaryStart,
                    SummaryDelta(String::new()),
                    SummaryDelta(" \n".into()),
                    SummaryEnd,
                    TextDelta("普通回答".into()),
                ],
                reply("普通回答", &[]),
            ),
        ],
    );
    let mut trace = Vec::new();
    let result = agent
        .run_task("完整", |e| record(&mut trace, e))
        .await
        .unwrap();
    assert_eq!(result, "最终回答");
    assert_eq!(
        trace,
        [
            "start",
            "summary:第一段",
            "end",
            "start",
            "summary:第二段",
            "end"
        ]
    );
    trace.clear();
    agent
        .run_task("仅正文", |e| record(&mut trace, e))
        .await
        .unwrap();
    assert_eq!(trace, ["answer:普通回答"]);
}

#[tokio::test(start_paused = true)]
async fn cancellation_closes_the_segment_and_discards_late_events_before_the_next_turn() {
    use StreamEvent::*;
    let (send, late) = tokio::sync::oneshot::channel();
    let (mut agent, _) = scripted(
        "summary-cancel",
        vec![
            (
                vec![SummaryStart, SummaryDelta("已开始".into())],
                Finish::Hold(send),
            ),
            (vec![TextDelta("新回答".into())], reply("新回答", &[])),
        ],
    );
    let cancel = agent.cancel_token();
    let mut trace = Vec::new();
    let run = agent.run_task("停止", |event| {
        if matches!(event, AgentEvent::SummaryDelta { .. }) {
            cancel.store(true, Ordering::Relaxed);
        }
        record(&mut trace, event);
    });
    let result = tokio::time::timeout(Duration::from_secs(1), run)
        .await
        .unwrap();
    assert!(matches!(result, Err(AgentError::Cancelled)));
    assert_eq!(trace, ["start", "summary:已开始", "end"]);
    super::assert_timed_messages(&agent.history.msgs, &[Message::user("停止")]);
    let sender = late.await.unwrap();
    trace.clear();
    agent
        .run_task("下一轮", |event| {
            if matches!(event, AgentEvent::TextDelta { .. }) {
                assert!(sender.try_send(SummaryDelta("迟到".into())).is_err());
            }
            record(&mut trace, event);
        })
        .await
        .unwrap();
    assert_eq!(trace, ["answer:新回答"]);
}

#[tokio::test]
async fn disconnect_drains_and_closes_an_unfinished_segment_exactly_once() {
    use StreamEvent::*;
    let (mut agent, _) = scripted(
        "summary-disconnect",
        vec![(
            vec![
                SummaryStart,
                SummaryDelta("已有".into()),
                SummaryDelta("内容".into()),
            ],
            Finish::Fail(LlmError::Stream("connection closed".into())),
        )],
    );
    let mut trace = Vec::new();
    let result = agent.run_task("断线", |e| record(&mut trace, e)).await;
    assert!(matches!(
        result,
        Err(AgentError::Provider(LlmError::Stream(_)))
    ));
    assert_eq!(trace, ["start", "summary:已有", "summary:内容", "end"]);
    super::assert_timed_messages(&agent.history.msgs, &[Message::user("断线")]);
}

#[tokio::test(start_paused = true)]
async fn retry_is_allowed_before_but_never_after_a_visible_summary() {
    use StreamEvent::*;
    let limited = || {
        Finish::Fail(LlmError::RateLimited {
            retry_after_ms: Some(1),
        })
    };
    let (mut agent, script) = scripted(
        "summary-retry",
        vec![
            (
                vec![SummaryStart, SummaryDelta(" \t".into()), SummaryEnd],
                limited(),
            ),
            (
                vec![SummaryStart, SummaryDelta("部分进度".into())],
                limited(),
            ),
        ],
    );
    agent.provider = Arc::new(RetryProvider::new(script.clone(), 3));
    let mut trace = Vec::new();
    let result = agent.run_task("重试", |e| record(&mut trace, e)).await;
    assert!(matches!(
        result,
        Err(AgentError::Provider(LlmError::RateLimited { .. }))
    ));
    assert_eq!(trace, ["start", "summary:部分进度", "end"]);
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
    super::assert_timed_messages(&agent.history.msgs, &[Message::user("重试")]);
}
