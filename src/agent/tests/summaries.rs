//! Public summaries on the actual OpenAI-compatible wire, across a tool round.

use super::{agent_with, routing::fixture_parts, scratch_named, AgentEvent};
use crate::agent::session::SessionFile;
use crate::llm::{build_provider, LlmRequest, Message, ToolCall};
use serde_json::{json, Value};

const QUESTION: &str = "查一下 sync.txt，同步超时是多少？";
const ANSWER: &str = "同步超时为 15 秒，配置在 sync.txt 中。";
const RESULT: &str = "1: timeout = 15\n";

fn delta(fields: Value) -> Value {
    json!({"choices": [{"index": 0, "delta": fields}]})
}

fn stream(events: &[Value]) -> (u16, String) {
    let mut body: String = events.iter().map(|v| format!("data: {v}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    (200, body)
}

#[tokio::test]
async fn summaries_surround_a_real_file_read_without_entering_history_or_the_next_request() {
    let args = json!({"path": "sync.txt"});
    let read = stream(&[
        delta(json!({"role": "assistant", "reasoning_content": ""})),
        delta(json!({"reasoning_content": "核对同步"})),
        delta(json!({"reasoning_content": ""})),
        delta(json!({"reasoning_content": "配置"})),
        delta(json!({"reasoning_content": "\n读取配置文件。"})),
        delta(
            json!({"tool_calls": [{"index": 0, "id": "read-sync", "type": "function",
            "function": {"name": "read_file", "arguments": "{\"path\":\"sync."}}]}),
        ),
        delta(json!({"tool_calls": [{"index": 0, "function": {"arguments": "txt\"}"}}]})),
        json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
    ]);
    let answer = stream(&[
        delta(json!({"reasoning_content": "确认"})),
        delta(json!({"reasoning_content": "超时值"})),
        delta(json!({"content": "同步超时为 15 秒，"})),
        delta(json!({"content": "配置在 sync.txt 中。"})),
        // Some gateways repeat the assembled message at stream completion.
        json!({"choices": [{"message": {"role": "assistant",
            "reasoning_content": "确认超时值", "content": ANSWER}, "finish_reason": "stop"}]}),
        json!({"choices": [], "usage": {"completion_tokens_details": {"reasoning_tokens": 9}}}),
    ]);

    let (cfg, server) = fixture_parts(vec![read, answer]).await;
    let mut settings = cfg.resolve(Some("gateway"), None).unwrap().settings;
    settings.tuning.reasoning_content_is_summary = true;
    let mut agent = agent_with(vec![]);
    agent.provider = build_provider(&settings).unwrap();
    agent.ctx.cwd = scratch_named("public-summary-read");
    agent.ctx.sandbox_root = Some(agent.ctx.cwd.clone());
    std::fs::write(agent.ctx.cwd.join("sync.txt"), "timeout = 15").unwrap();

    let mut trace = Vec::new();
    let mut plain = String::new();
    let result = agent
        .run_task(QUESTION, |event| match event {
            AgentEvent::SummaryStart => trace.push("start".to_owned()),
            AgentEvent::SummaryDelta { text } => trace.push(format!("summary {text}")),
            AgentEvent::SummaryEnd => trace.push("end".to_owned()),
            AgentEvent::ToolStart {
                id,
                name,
                arguments,
                ..
            } => {
                assert_eq!(id, "read-sync");
                assert_eq!(arguments, args);
                trace.push(name);
            }
            AgentEvent::ToolEnd {
                id,
                output,
                is_error,
                ..
            } => {
                assert_eq!(id, "read-sync");
                assert!(!is_error);
                trace.push(output);
            }
            AgentEvent::TextDelta { text } => {
                plain.push_str(&text);
                trace.push(format!("answer {text}"));
            }
            _ => {}
        })
        .await
        .unwrap();
    assert_eq!(
        trace,
        [
            "start",
            "summary 核对同步",
            "summary 配置",
            "summary \n读取配置文件。",
            "end",
            "read_file",
            RESULT,
            "start",
            "summary 确认",
            "summary 超时值",
            "end",
            "answer 同步超时为 15 秒，",
            "answer 配置在 sync.txt 中。",
        ]
    );
    assert_eq!(result, ANSWER);
    assert_eq!(plain, ANSWER);
    assert_eq!(
        agent
            .history
            .msgs
            .iter()
            .map(Message::for_model)
            .collect::<Vec<_>>(),
        [
            Message::user(QUESTION),
            Message::assistant_with_calls(
                None,
                vec![ToolCall {
                    id: "read-sync".into(),
                    name: "read_file".into(),
                    arguments: args.clone(),
                }]
            ),
            Message::tool_result("read-sync", RESULT, false),
            Message::assistant(ANSWER),
        ]
    );

    assert_eq!(
        agent.history.msgs[1].summaries,
        ["核对同步配置\n读取配置文件。"]
    );
    assert_eq!(agent.history.msgs[3].summaries, ["确认超时值"]);
    let sent = server.await.unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|request| request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .all(|message| message.get("timestamp").is_none())));
    assert!(sent.iter().all(|r| r["stream"] == true));
    let mut expected = sent[0]["messages"].as_array().unwrap().clone();
    assert_eq!(
        expected.last().unwrap(),
        &json!({"role":"user","content":QUESTION})
    );
    expected.push(
        json!({"role": "assistant", "content": null, "tool_calls": [{
            "id": "read-sync", "type": "function",
            "function": {"name": "read_file", "arguments": args.to_string()}
        }]}),
    );
    expected.push(json!({"role": "tool", "tool_call_id": "read-sync", "content": RESULT}));
    assert_eq!(sent[1]["messages"], Value::Array(expected));
    assert!(!sent[1].to_string().contains("核对同步"));
}

#[tokio::test]
async fn unconfigured_reasoning_content_is_private_even_with_old_session_history() {
    let session: SessionFile = serde_json::from_value(json!({
        "version": 1, "name": "old", "system": null, "saved_at": 1,
        "messages": [{"role": "user", "content": "旧问题"}, {"role": "assistant", "content": "旧回答"}]
    })).unwrap();
    let wire = stream(&[
        delta(json!({"reasoning_content": "private", "signature": "opaque"})),
        delta(json!({"content": ANSWER})),
    ]);
    let (cfg, server) = fixture_parts(vec![wire]).await;
    let settings = cfg.resolve(Some("gateway"), None).unwrap().settings;
    let mut agent = agent_with(vec![]);
    agent.provider = build_provider(&settings).unwrap();
    agent.history.msgs = session.messages;
    let result = agent
        .run_task(QUESTION, |event| {
            assert!(!matches!(
                event,
                AgentEvent::SummaryStart | AgentEvent::SummaryDelta { .. } | AgentEvent::SummaryEnd
            ));
        })
        .await
        .unwrap();
    assert_eq!(result, ANSWER);
    super::assert_timed_messages(
        agent.history.msgs.last_chunk::<1>().unwrap(),
        &[Message::assistant(ANSWER)],
    );
    let sent = server.await.unwrap();
    assert_eq!(sent[0]["messages"][1]["content"], "旧问题");
    assert_eq!(sent[0]["messages"][2]["content"], "旧回答");
}

#[tokio::test]
async fn non_streaming_reply_keeps_the_declared_summary_separate() {
    let body = json!({"choices": [{"message": {"role": "assistant",
        "reasoning_content": "确认超时值", "content": ANSWER}, "finish_reason": "stop"}]});
    let (cfg, server) = fixture_parts(vec![(200, body.to_string())]).await;
    let mut settings = cfg.resolve(Some("gateway"), None).unwrap().settings;
    settings.tuning.reasoning_content_is_summary = true;
    let reply = build_provider(&settings)
        .unwrap()
        .complete(LlmRequest {
            messages: vec![Message::user(QUESTION)],
            tools: vec![],
        })
        .await
        .unwrap();
    assert_eq!(reply.summaries, ["确认超时值"]);
    assert_eq!(reply.text_or_empty(), ANSWER);
    assert_eq!(server.await.unwrap()[0]["stream"], false);
}
