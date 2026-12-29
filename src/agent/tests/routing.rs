use super::*;
use crate::llm::{LlmError, LlmRequest, StreamEvent};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Scratch server + the config that points at it. Separate from the agent so
/// a test can build several agents against one endpoint (cooldown is
/// process-wide and keyed by the endpoint description).
async fn fixture_parts(
    responses: Vec<(u16, String)>,
) -> (crate::config::Config, tokio::task::JoinHandle<Vec<Value>>) {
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
        delegate_models = ["gateway/auto/extra"]
        [providers.gateway]
        type = "openai"
        base_url = "http://{address}/v1"
        model = "primary"
        no_auth = true
        [models."gateway/worker"]
        reasoning_effort = "low"
        [models."gateway/auto/extra"]
        reasoning_effort = "max"
        [usage.prices.worker]
        input = 1.0
        output = 2.0
        [models.backup]
        context_tokens = 24000
    "#
    ))
    .unwrap();
    (cfg, server)
}

fn agent_for(cfg: &crate::config::Config) -> Agent {
    let mut agent = Agent::local_cli_with_approver(
        cfg,
        Some("gateway"),
        Some("primary"),
        Arc::new(AutoApprover),
        crate::tools::PermissionMode::ReadOnly,
    )
    .unwrap();
    agent.ctx.checkpointing = None;
    agent
}

async fn fixture(responses: Vec<(u16, String)>) -> (Agent, tokio::task::JoinHandle<Vec<Value>>) {
    let (cfg, server) = fixture_parts(responses).await;
    (agent_for(&cfg), server)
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
async fn no_fallback_or_replay_after_an_earlier_round_produced_a_tool_call() {
    let tool = json!({"tool_calls":[{"index":0,"id":"t1","function":{"name":"missing","arguments":"{}"}}]});

    // (a) round 0 fails before anything ran: one fallback, then the failed
    //     first round is rewound so a manual retry starts clean.
    let (mut agent, server) = fixture(vec![(404, "gone".into()), (503, "down".into())]).await;
    let mut switches = 0;
    let result = agent
        .run_task("try", |event| {
            if matches!(event, AgentEvent::ModelFallback { .. }) {
                switches += 1;
            }
        })
        .await;
    assert!(result.is_err());
    assert_eq!(switches, 1);
    let requests = server.await.unwrap();
    assert_eq!(requests[1]["model"], "auto/backup");
    assert_eq!(
        agent.history_msgs_len(),
        0,
        "a failed first round is rewound, not left half-done"
    );

    // (b) round 0 commits a tool call and its result; round 1 then fails
    //     before producing anything. The task already has output, so the
    //     opt-in fallback is off the table — no switch, and no replay of the
    //     committed tool round either.
    let (mut agent, server) = fixture(vec![stream(tool), (503, "down".into())]).await;
    let mut switches = 0;
    let result = agent
        .run_task("try", |event| {
            if matches!(event, AgentEvent::ModelFallback { .. }) {
                switches += 1;
            }
        })
        .await;
    assert!(result.is_err());
    assert_eq!(
        switches, 0,
        "after any task output a fallback would replay committed work"
    );
    let requests = server.await.unwrap();
    assert_eq!(requests[1]["model"], "primary");
    assert_eq!(
        agent.history_msgs_len(),
        3,
        "the committed tool round survives the switch"
    );
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(
        messages.iter().filter(|m| m["role"] == "tool").count(),
        1,
        "the tool result appears once in the re-issued request"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty()))
            .count(),
        1,
        "the assistant tool call appears once"
    );
}

#[tokio::test]
async fn a_failing_backup_never_switches_a_second_time() {
    // The first round fails on the primary and is re-issued once on the
    // backup. When that also fails the task ends on the backup: never a
    // second switch, and never a second copy of the same request.
    let (mut agent, server) =
        fixture(vec![(503, "down".into()), (503, "backup also down".into())]).await;
    let mut switches = 0;
    let result = agent
        .run_task("try", |event| {
            if matches!(event, AgentEvent::ModelFallback { .. }) {
                switches += 1;
            }
        })
        .await;
    assert!(result.is_err());
    assert_eq!(switches, 1, "one switch per task, never a ping-pong");
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["model"], "primary");
    assert_eq!(
        requests[1]["model"], "auto/backup",
        "the backup is the last endpoint tried; no second switch"
    );
}

#[tokio::test]
async fn fallback_starts_the_backup_with_its_own_calibration_and_budget() {
    let warm = json!({"choices":[{"delta":{"content":"warm"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12000,"completion_tokens":5}});
    let (mut agent, server) = fixture(vec![
        (200, format!("data: {warm}\n\ndata: [DONE]\n\n")),
        (503, "down".into()),
        stream(json!({"content":"ok"})),
    ])
    .await;
    // the calibration floor needs a prompt big enough to be meaningful
    while agent.history.estimate_tokens() < 4_000 {
        agent
            .history
            .push(crate::llm::Message::user("filler ".repeat(50)));
    }
    assert_eq!(agent.run_task("warmup", |_| {}).await.unwrap(), "warm");
    assert!(
        agent.token_calib() > 1.0,
        "the primary's tokenizer was measured"
    );
    assert_eq!(agent.measured_prompt_tokens(), Some(12_000));

    assert_eq!(agent.run_task("second", |_| {}).await.unwrap(), "ok");
    // the ratio described the primary's tokenizer; the backup starts clean
    assert_eq!(agent.token_calib(), 1.0);
    assert_eq!(agent.measured_prompt_tokens(), None);
    assert_eq!(agent.max_context_tokens(), 24_000);
    assert!(
        agent.context_budget_source().contains("\"backup\""),
        "the budget provenance follows the backup model: {}",
        agent.context_budget_source()
    );
    let requests = server.await.unwrap();
    assert_eq!(requests[2]["model"], "auto/backup");
}

#[tokio::test]
async fn repeated_provider_failures_cool_down_and_skip_the_dead_endpoint() {
    let (cfg, server) = fixture_parts(vec![
        (503, "down".into()),
        stream(json!({"content":"one"})),
        (503, "down".into()),
        stream(json!({"content":"two"})),
        stream(json!({"content":"three"})),
    ])
    .await;

    let mut first = agent_for(&cfg);
    assert_eq!(first.run_task("first", |_| {}).await.unwrap(), "one");
    let mut second = agent_for(&cfg);
    assert_eq!(second.run_task("second", |_| {}).await.unwrap(), "two");

    // two exhausted failures on the same endpoint tripped the process-wide
    // circuit: the third agent must not send the request at all
    let mut third = agent_for(&cfg);
    let mut reason = None;
    let answer = third
        .run_task("third", |event| {
            if let AgentEvent::ModelFallback { reason: why, .. } = event {
                reason = Some(why);
            }
        })
        .await
        .unwrap();
    assert_eq!(answer, "three");
    let requests = server.await.unwrap();
    assert_eq!(
        requests.len(),
        5,
        "the third primary call never left the process"
    );
    assert_eq!(requests[3]["model"], "auto/backup");
    assert_eq!(requests[4]["model"], "auto/backup");
    let reason = reason.expect("the fail-fast still reports a switch");
    assert!(
        reason.contains("cooldown"),
        "the reason names the circuit: {reason}"
    );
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
    assert!(events.iter().any(|event| matches!(event, AgentEvent::SubAgentStarted { model, effort, .. } if model == "gateway/worker" && effort.as_deref() == Some("low"))));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::SubAgentDone { success: true, .. }))
            .count(),
        1
    );
    let runner = agent.ctx.subagent.as_ref().unwrap();
    assert!(runner
        .run_selected("x", true, Some("gateway/unapproved"))
        .await
        .is_err());
    assert_eq!(
        runner
            .run_selected("x", true, Some("gateway/auto/extra"))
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
    assert_eq!(requests[3]["reasoning_effort"], "max");
}

#[tokio::test]
async fn deep_requests_and_continuations_do_not_set_any_tuning() {
    let cut = stream(json!({"content":"first "}));
    let (mut agent, server) = fixture(vec![
        (cut.0, cut.1.replace("\"stop\"", "\"length\"")),
        stream(json!({"content":"second"})),
        stream(json!({"content":"normal"})),
    ])
    .await;
    assert_eq!(
        agent.run_task("深度分析所有的", |_| {}).await.unwrap(),
        "first second"
    );
    agent.run_task("hello", |_| {}).await.unwrap();
    let requests = server.await.unwrap();
    for req in &requests {
        for key in ["max_tokens", "temperature", "reasoning_effort"] {
            assert!(req.get(key).is_none(), "{key} unexpectedly sent");
        }
    }
    assert!(requests[1].get("tools").is_none());
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(messages[messages.len() - 2]["content"], "first ");
    assert!(requests[2].get("reasoning_effort").is_none());
    assert_eq!(requests[2]["messages"][2]["content"], "first second");
    assert_eq!(requests[2]["messages"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn output_and_reasoning_are_independent() {
    let (mut cfg, server) = fixture_parts(vec![
        stream(json!({"content":"a"})),
        stream(json!({"content":"b"})),
    ])
    .await;
    cfg.models
        .entry("gateway/primary".into())
        .or_default()
        .max_output_tokens = Some(12288);
    agent_for(&cfg)
        .run_task("deep research", |_| {})
        .await
        .unwrap();
    let row = cfg.models.get_mut("gateway/primary").unwrap();
    row.reasoning_effort = Some("none".into());
    row.max_output_tokens = None;
    agent_for(&cfg).run_task("深度分析", |_| {}).await.unwrap();
    let reqs = server.await.unwrap();
    assert_eq!(reqs[0]["max_tokens"], 12288);
    assert!(reqs[0].get("reasoning_effort").is_none());
    assert!(reqs[1].get("max_tokens").is_none());
    assert_eq!(reqs[1]["reasoning_effort"], "none");
    assert!(reqs.iter().all(|q| q.get("temperature").is_none()));
}
