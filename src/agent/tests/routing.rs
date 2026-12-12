use super::*;
use crate::llm::{LlmError, LlmRequest, StreamEvent};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

async fn fixture(responses: Vec<(u16, String)>) -> (Agent, tokio::task::JoinHandle<Vec<Value>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in responses {
            let (socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut socket = BufReader::new(socket);
            let mut size = 0;
            loop {
                let mut line = String::new();
                if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        size = value.trim().parse().unwrap();
                    }
                }
            }
            let mut bytes = vec![0; size];
            socket.read_exact(&mut bytes).await.unwrap();
            requests.push(serde_json::from_slice(&bytes).unwrap());
            let reply = format!("HTTP/1.1 {status} Test\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
        requests
    });
    let cfg = toml::from_str(&format!(
        r#"
        [agent]
        max_retries = 0
        auto_fallback = true
        fallback = "gateway/auto/backup"
        delegate_model = "gateway/worker"
        delegate_preset = "fast"
        delegate_models = ["gateway/auto/extra"]
        [providers.gateway]
        type = "openai"
        base_url = "http://{address}/v1"
        model = "primary"
        no_auth = true
        [usage.prices.worker]
        input = 1.0
        output = 2.0
        [models.backup]
        context_tokens = 24000
    "#
    ))
    .unwrap();
    let mut agent = Agent::local_cli_with_approver(
        &cfg,
        Some("gateway"),
        Some("primary"),
        Arc::new(AutoApprover),
        crate::tools::PermissionMode::ReadOnly,
    )
    .unwrap();
    agent.ctx.checkpointing = None;
    (agent, server)
}

fn stream(delta: Value) -> (u16, String) {
    let data = json!({"choices":[{"delta":delta,"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}});
    (200, format!("data: {data}\n\ndata: [DONE]\n\n"))
}

#[tokio::test]
async fn fallback_reuses_request_once_and_keeps_the_session_and_cancel_token() {
    let (mut agent, server) = fixture(vec![
        (503, "unavailable".into()),
        stream(json!({"content":"ok"})),
    ])
    .await;
    agent
        .history
        .push(crate::llm::Message::user("previous task"));
    let cancel = agent.cancel_token();
    let mut events = Vec::new();
    let answer = agent
        .run_task("try", |event| events.push(event))
        .await
        .unwrap();
    assert_eq!(answer, "ok");
    let requests = server.await.unwrap();
    assert_eq!(requests[0]["model"], "primary");
    assert_eq!(requests[1]["model"], "auto/backup");
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
    assert_eq!(agent.history_msgs_len(), 3);
    assert_eq!(agent.max_context_tokens(), 24000);
    assert!(Arc::ptr_eq(&cancel, &agent.cancel_token()));
    assert!(matches!(&events[0], AgentEvent::ModelFallback { reason, .. } if reason == "HTTP 503"));
}

#[tokio::test]
async fn fallback_never_loops_or_replays_after_a_tool_call() {
    let tool = json!({"tool_calls":[{"index":0,"id":"t1","function":{"name":"missing","arguments":"{}"}}]});
    for (first, expected) in [((404, "gone".into()), 1), (stream(tool), 0)] {
        let (mut agent, server) = fixture(vec![first, (503, "down".into())]).await;
        let mut switches = 0;
        let result = agent
            .run_task("try", |event| {
                if matches!(event, AgentEvent::ModelFallback { .. }) {
                    switches += 1;
                }
            })
            .await;
        assert!(result.is_err());
        assert_eq!(switches, expected);
        let requests = server.await.unwrap();
        assert_eq!(
            requests[1]["model"],
            if expected == 1 {
                "auto/backup"
            } else {
                "primary"
            }
        );
    }
}

#[tokio::test]
async fn partial_text_prevents_replay_even_on_an_eligible_error() {
    struct Partial;
    #[async_trait::async_trait]
    impl Provider for Partial {
        fn describe(&self) -> String {
            "partial".into()
        }
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            unreachable!()
        }
        async fn complete_stream(
            &self,
            _: LlmRequest,
            tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> Result<LlmResponse, LlmError> {
            tx.send(StreamEvent::TextDelta("started".into()))
                .await
                .unwrap();
            Err(LlmError::http(503, "interrupted"))
        }
    }
    let (mut agent, server) = fixture(Vec::new()).await;
    server.await.unwrap();
    agent.provider = Arc::new(Partial);
    let result = agent
        .run_task("try", |event| {
            assert!(!matches!(event, AgentEvent::ModelFallback { .. }))
        })
        .await;
    assert!(matches!(
        result,
        Err(AgentError::Provider(LlmError::Api { status: 503, .. }))
    ));
}

#[tokio::test]
async fn delegate_uses_approved_routes_and_counts_usage_once() {
    let tool = json!({"tool_calls":[{"index":0,"id":"d1","function":{"name":"delegate","arguments":"{\"prompt\":\"only this\"}"}}]});
    let (mut agent, server) = fixture(vec![
        stream(tool),
        stream(json!({"content":"worker result"})),
        stream(json!({"content":"done"})),
        stream(json!({"content":"selected"})),
    ])
    .await;
    let mut events = Vec::new();
    let answer = agent
        .run_task("parent question", |event| events.push(event))
        .await
        .unwrap();
    assert_eq!(answer, "done");
    assert_eq!(agent.usage().input_tokens, Some(30));
    assert_eq!(agent.usage().output_tokens, Some(15));
    assert!((agent.cost_usd().unwrap() - 0.00002).abs() < 1e-9);
    assert!(events.iter().any(|event| matches!(event, AgentEvent::SubAgentStarted { model, preset } if model == "gateway/worker" && preset == "fast")));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::SubAgentDone { success: true, .. }))
            .count(),
        1
    );
    let runner = agent.ctx.subagent.as_ref().unwrap();
    assert!(runner
        .run_selected("x", true, Some("gateway/unapproved"), None)
        .await
        .is_err());
    assert!(runner
        .run_selected("x", true, None, Some("unknown"))
        .await
        .is_err());
    assert_eq!(
        runner
            .run_selected("x", true, Some("gateway/auto/extra"), Some("deep"))
            .await
            .unwrap(),
        "selected"
    );
    let requests = server.await.unwrap();
    assert_eq!(requests[1]["model"], "worker");
    assert_eq!(requests[1]["reasoning_effort"], "low");
    assert!(!requests[1]["messages"]
        .to_string()
        .contains("parent question"));
    assert!(!requests[1]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|spec| spec["function"]["name"] == "delegate"));
    assert_eq!(requests[2]["model"], "primary");
    assert_eq!(requests[3]["model"], "auto/extra");
    assert_eq!(requests[3]["reasoning_effort"], "high");
}
