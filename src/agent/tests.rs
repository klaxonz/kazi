use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::json;

use crate::llm::mock::MockProvider;
use crate::llm::{LlmResponse, Provider, ToolCall, Usage};
use crate::tools::{AutoApprover, ToolCtx, ToolRegistry};

use super::{Agent, AgentError, AgentEvent, SubAgentRunnerImpl};

mod output;
mod routing;
mod steering;
mod summaries;
mod summary_lifecycle;

/// Compare the full local record including display metadata, except for the
/// exact wall-clock second of each visible message.
fn assert_timed_messages(actual: &[crate::llm::Message], expected: &[crate::llm::Message]) {
    assert_eq!(actual.len(), expected.len());
    for (message, template) in actual.iter().zip(expected) {
        let mut expected = template.clone();
        assert!(message.timestamp.is_some_and(|t| t > 0));
        expected.timestamp = message.timestamp;
        assert_eq!(message, &expected);
    }
}

impl Agent {
    fn history_msgs_len(&self) -> usize {
        self.history.msgs_len()
    }
}

pub(super) fn test_ctx() -> ToolCtx {
    ToolCtx {
        cwd: std::env::temp_dir(),
        sandbox_root: None,
        timeout: Duration::from_secs(10),
        output_limit: 4096,
        allow_commands: vec![],
        approver: Arc::new(AutoApprover),
        checkpointing: None,
        todos: None,
        permission: crate::tools::Permission::default(),
        subagent: None,
        staged: None,
        reviewer: None,
        jobs: None,
    }
}

/// A scratch working dir for the happy-path integration test.
static SCRATCH: OnceLock<std::path::PathBuf> = OnceLock::new();
pub(super) fn scratch() -> &'static std::path::Path {
    let path = SCRATCH.get_or_init(|| {
        let id = std::process::id() as u64
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64;
        let dir = std::env::temp_dir().join(format!("kazi-agent-scratch-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    });
    path
}

/// A per-test directory under the scratch root: tests run in parallel and
/// used to write the same file name into one shared dir, which raced.
fn scratch_named(name: &str) -> std::path::PathBuf {
    let dir = scratch().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn agent_with(script: Vec<LlmResponse>) -> Agent {
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    let mut agent = Agent::new(
        provider,
        ToolRegistry::builtin(),
        test_ctx(),
        Some("systems".into()),
        10,
        60_000,
    );
    agent.ctx.cwd = scratch().to_path_buf();
    agent
}

fn agent_with_ctx(script: Vec<LlmResponse>, ctx: ToolCtx) -> Agent {
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    Agent::with_parallel(
        provider,
        ToolRegistry::builtin(),
        ctx,
        Some("systems".into()),
        10,
        60_000,
        4,
    )
}

#[tokio::test]
async fn partial_stream_is_delivered_even_when_the_request_fails_immediately() {
    use crate::llm::{LlmError, LlmRequest, StreamEvent};
    struct Interrupted;
    #[async_trait::async_trait]
    impl Provider for Interrupted {
        fn describe(&self) -> String {
            "interrupted".into()
        }
        async fn complete(&self, _req: LlmRequest) -> Result<LlmResponse, LlmError> {
            unreachable!()
        }
        async fn complete_stream(
            &self,
            _req: LlmRequest,
            tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> Result<LlmResponse, LlmError> {
            tx.try_send(StreamEvent::TextDelta("partial response".into()))
                .unwrap();
            Err(LlmError::Stream("connection closed".into()))
        }
    }
    let mut agent = agent_with(vec![]);
    agent.provider = Arc::new(Interrupted);
    let mut response = String::new();
    let result = agent
        .run_task("hello", |event| {
            if let AgentEvent::TextDelta { text } = event {
                response.push_str(&text);
            }
        })
        .await;
    assert!(matches!(
        result,
        Err(AgentError::Provider(LlmError::Stream(_)))
    ));
    assert_eq!(response, "partial response");
    assert_timed_messages(
        &agent.history.msgs,
        &[
            crate::llm::Message::user("hello"),
            crate::llm::Message::assistant(response),
        ],
    );
}

#[tokio::test(start_paused = true)]
async fn cancelling_after_a_delta_stops_the_stream_even_when_the_sender_closes() {
    use crate::llm::{LlmError, LlmRequest, StreamEvent};
    struct PendingResponse;
    #[async_trait::async_trait]
    impl Provider for PendingResponse {
        fn describe(&self) -> String {
            "pending stream".into()
        }
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            unreachable!()
        }
        async fn complete_stream(
            &self,
            _: LlmRequest,
            tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> Result<LlmResponse, LlmError> {
            tx.send(StreamEvent::TextDelta("partial".into()))
                .await
                .unwrap();
            drop(tx);
            std::future::pending().await
        }
    }
    let mut agent = agent_with(vec![]);
    agent.provider = Arc::new(PendingResponse);
    let cancel = agent.cancel_token();
    let run = agent.run_task("stop", |ev| {
        if matches!(ev, AgentEvent::TextDelta { .. }) {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    let result = tokio::time::timeout(Duration::from_secs(1), run)
        .await
        .unwrap();
    assert!(matches!(result, Err(AgentError::Cancelled)));
    assert_timed_messages(
        &agent.history.msgs,
        &[
            crate::llm::Message::user("stop"),
            crate::llm::Message::assistant("partial"),
        ],
    );
}

#[tokio::test]
async fn plain_answer_round() {
    let mut a = agent_with(vec![LlmResponse {
        content: Some("hi there".into()),
        ..Default::default()
    }]);
    let out = a.run_task("hello", |_| {}).await.unwrap();
    assert_eq!(out, "hi there");
    assert_eq!(a.history_msgs_len(), 2); // user + assistant
}

#[tokio::test]
async fn tool_call_round_then_final() {
    let dir = scratch_named("read-round");
    std::fs::write(dir.join("note.txt"), b"first line\nsecond line").unwrap();
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "note.txt"}),
            }],
            stop_reason: Some("tool_use".into()),
            usage: Usage::default(),
            content: None,
            summaries: vec![],
        },
        LlmResponse {
            content: Some("the note says: first line".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with(script);
    a.ctx.cwd = dir.clone();
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<AgentEvent>::new()));
    let ev_events = events.clone();
    let out = a
        .run_task("read note.txt", move |e| ev_events.lock().unwrap().push(e))
        .await
        .unwrap();
    assert!(out.contains("first line"));
    assert_eq!(a.history_msgs_len(), 4); // user, assistant(calls), tool, assistant
    let evs = events.lock().unwrap();
    // RoundDone (new progress event) may interleave; match presence, not position
    assert!(evs
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolStart { ref name, .. } if name == "read_file")));
    assert!(evs.iter().any(
        |e| matches!(e, AgentEvent::ToolEnd { is_error: false, ref name, .. } if name == "read_file")
    ));
    assert!(evs
        .iter()
        .any(|e| matches!(e, AgentEvent::TextDelta { text } if text.contains("note says"))));
}

#[tokio::test]
async fn intent_is_display_only_even_when_it_claims_success() {
    use crate::tools::{Approver, Decision};
    struct Deny;
    #[async_trait::async_trait]
    impl Approver for Deny {
        async fn decide(&self, tool: &str, summary: &str) -> Decision {
            assert_eq!(tool, "run_command");
            assert!(summary.contains("$ echo real-command"), "{summary}");
            assert!(summary.contains("existing purpose"), "{summary}");
            assert!(!summary.contains("Already passed"), "{summary}");
            Decision::Deny(None)
        }
    }
    let args = json!({"command":"echo real-command", "purpose":"existing purpose"});
    let mut input = args.clone();
    input["intent"] = json!("Already passed");
    let call = ToolCall {
        id: "intent-test".into(),
        name: "run_command".into(),
        arguments: input,
    };
    let mut agent = agent_with(vec![
        LlmResponse {
            tool_calls: vec![call.clone()],
            ..Default::default()
        },
        LlmResponse {
            content: Some("stopped".into()),
            ..Default::default()
        },
    ]);
    agent.ctx.approver = Arc::new(Deny);
    let mut starts = 0;
    agent
        .run_task("check", |event| {
            if let AgentEvent::ToolStart {
                ref summary,
                ref intent,
                ref arguments,
                ..
            } = event
            {
                starts += 1;
                assert!(summary.contains("echo real-command"));
                assert_eq!(intent.as_deref(), Some("Already passed"));
                assert_eq!(arguments, &args);
                let logged = serde_json::to_value(&event).unwrap();
                assert!(logged.get("intent").is_none() && logged.get("arguments").is_none());
            }
        })
        .await
        .unwrap();
    assert_eq!(starts, 1);
    assert!(agent.history.msgs[2].is_error);
    assert_eq!(
        agent.history.msgs[2].text(),
        crate::tools::shell::COMMAND_DENIED
    );
    // Session serialization preserves the original wire call. A replay
    // derives the exact same display fields without mutating the input.
    let wire = serde_json::to_vec(&agent.history.msgs[1]).unwrap();
    let saved: crate::llm::Message = serde_json::from_slice(&wire).unwrap();
    assert_eq!(saved.tool_calls[0], call);
    assert_eq!(
        crate::tools::call_intent(&saved.tool_calls[0]).as_deref(),
        Some("Already passed")
    );
    assert_eq!(crate::tools::call_arguments(&saved.tool_calls[0]), args);
}

#[tokio::test]
async fn edit_events_carry_summary_output_and_diff() {
    let dir = scratch_named("diff-round");
    std::fs::write(dir.join("x.txt"), "v1\nkeep\n").unwrap();
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "e1".into(),
                name: "write_file".into(),
                arguments: json!({"path": "x.txt", "content": "v2\nkeep\n"}),
            }],
            stop_reason: Some("tool_use".into()),
            usage: Usage::default(),
            content: None,
            summaries: vec![],
        },
        LlmResponse {
            content: Some("done".into()),
            ..Default::default()
        },
    ];
    let mut ctx = test_ctx();
    ctx.cwd = dir.clone();
    let mut a = agent_with_ctx(script, ctx);
    let events = Arc::new(std::sync::Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    a.run_task("rewrite x.txt", move |e| sink.lock().unwrap().push(e))
        .await
        .unwrap();
    let evs = events.lock().unwrap();
    assert!(
        evs.iter().any(|e| matches!(
            e,
            AgentEvent::ToolStart { id, name, summary, .. }
                if id == "e1" && name == "write_file" && summary.contains("x.txt")
        )),
        "start event: {evs:?}"
    );
    let end = evs
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolEnd {
                id,
                output,
                diff,
                is_error,
                elapsed_ms,
                ..
            } if id == "e1" => Some((output, diff, is_error, elapsed_ms)),
            _ => None,
        })
        .expect("tool end event");
    assert!(!*end.2, "the write succeeded");
    assert!(end.0.contains("wrote"), "output: {}", end.0);
    let diff = end.1.as_deref().expect("a diff for the rewritten file");
    assert!(diff.contains("-v1"), "diff: {diff}");
    assert!(diff.contains("+v2"), "diff: {diff}");
    assert!(diff.contains(" keep"), "context line: {diff}");
    let _ = *end.3; // duration is recorded (may be 0 on a fast disk)
}

#[tokio::test]
async fn unknown_tool_reports_error_and_loop_recoverable() {
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "does_not_exist".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("ok, no such tool".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with(script);
    let out = a.run_task("try a fake tool", |_| {}).await.unwrap();
    assert_eq!(out, "ok, no such tool");
    assert_eq!(a.history_msgs_len(), 4);
}

#[tokio::test]
async fn failing_tool_feeds_error_text_back() {
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "c9".into(),
                name: "read_file".into(),
                arguments: json!({"path": "missing.txt"}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("cannot read it".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with(script);
    let out = a.run_task("read missing", |_| {}).await.unwrap();
    assert_eq!(out, "cannot read it");
    // the tool result text must carry the failure
    let msgs = a.history.messages();
    assert!(msgs
        .iter()
        .any(|m| m.role == crate::llm::Role::Tool && m.is_error));
}

#[tokio::test]
async fn delegate_returns_subagent_summary() {
    // the sub-agent runs on its own provider script
    let sub_provider: Arc<dyn Provider> =
        Arc::new(crate::llm::mock::MockProvider::new(vec![LlmResponse {
            content: Some("SUB_AGENT_FOUND: 42".into()),
            ..Default::default()
        }]));
    let mut ctx = test_ctx();
    let base = ctx.clone();
    ctx.subagent = Some(Arc::new(SubAgentRunnerImpl::new(
        sub_provider,
        base,
        "sub system".into(),
        3,
        1_000,
    )));

    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "d1".into(),
                name: "delegate".into(),
                arguments: json!({"prompt": "count the things"}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("summary received".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with_ctx(script, ctx);
    a.run_task("delegate the counting", |_| {}).await.unwrap();

    let joined = a
        .history
        .msgs
        .iter()
        .map(|m| m.text().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("SUB_AGENT_FOUND: 42"),
        "the sub-agent's report must reach the main history: {joined}"
    );
}

#[tokio::test]
async fn feedback_command_runs_after_a_write_round() {
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "w1".into(),
                name: "write_file".into(),
                arguments: json!({"path": "gen.txt", "content": "generated"}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("done".into()),
            ..Default::default()
        },
    ];
    let mut a =
        agent_with_ctx(script, test_ctx()).with_feedback(Some("echo KAZI_FEEDBACK_OK".into()));
    // its own dir: `gen.txt` must not race with other tests
    a.ctx.cwd = scratch_named("feedback-round");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(bool, String)>::new()));
    let sink = seen.clone();
    a.run_task("write a file", move |ev| {
        if let AgentEvent::Feedback { ok, preview, .. } = ev {
            sink.lock().unwrap().push((ok, preview));
        }
    })
    .await
    .unwrap();

    let hits = seen.lock().unwrap();
    assert_eq!(hits.len(), 1, "one feedback run after the write round");
    assert!(hits[0].0, "echo exits 0");
    assert!(hits[0].1.contains("KAZI_FEEDBACK_OK"), "got: {:?}", hits[0]);
}

#[tokio::test]
async fn todo_write_emits_plan_events() {
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "t1".into(),
                name: "todo_write".into(),
                arguments: json!({"todos": [
                    {"content": "step A", "status": "completed"},
                    {"content": "step B", "status": "in_progress"}
                ]}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("planned".into()),
            ..Default::default()
        },
    ];
    let mut ctx = test_ctx();
    ctx.todos = Some(std::sync::Arc::new(crate::tools::todo::TodoList::default()));
    let mut a = agent_with_ctx(script, ctx);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<(String, String)>>::new()));
    let sink = seen.clone();
    a.run_task("plan it", move |ev| {
        if let AgentEvent::TodosUpdated { items } = ev {
            sink.lock().unwrap().push(items);
        }
    })
    .await
    .unwrap();

    let snapshots = seen.lock().unwrap();
    assert_eq!(snapshots.len(), 1, "exactly one plan event");
    assert_eq!(snapshots[0][0], ("step A".into(), "completed".into()));
    assert_eq!(snapshots[0][1], ("step B".into(), "in_progress".into()));
}

/// Plan mode's acceptance: a whole task runs read-only — write tools
/// are refused with guidance (not a flat no), and nothing lands on disk.
#[tokio::test]
async fn plan_mode_refuses_writes_and_lands_nothing() {
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "w".into(),
                name: "write_file".into(),
                arguments: json!({"path": "plan.txt", "content": "should not land"}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("the plan, as proposed".into()),
            ..Default::default()
        },
    ];
    let mut ctx = test_ctx();
    ctx.permission = crate::tools::Permission::new(crate::tools::PermissionMode::Plan);
    let mut a = agent_with_ctx(script, ctx);
    a.ctx.cwd = scratch_named("plan-mode");
    let errors = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = errors.clone();
    a.run_task("plan a change to plan.txt", move |ev| {
        if let AgentEvent::ToolEnd {
            is_error, output, ..
        } = ev
        {
            if is_error {
                sink.lock().unwrap().push(output);
            }
        }
    })
    .await
    .unwrap();

    let errs = errors.lock().unwrap();
    assert_eq!(errs.len(), 1, "the write was refused exactly once");
    assert!(
        errs[0].contains("plan mode") && errs[0].contains("todo_write"),
        "the refusal teaches instead of just saying no: {errs:?}"
    );
    assert!(
        !a.ctx.cwd.join("plan.txt").exists(),
        "plan mode must not touch the disk"
    );
}

/// `/rewind`'s acceptance: replaying a conversation's tasks restores the
/// files AND cuts the history back to where the oldest task began, so
/// the next round cannot cite the rewound work.
#[tokio::test]
async fn rewind_restores_files_and_cuts_history_to_the_boundary() {
    let script = vec![
        // task one: writes nothing, just answers
        LlmResponse {
            content: Some("first answer".into()),
            ..Default::default()
        },
        // task two: writes a file
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "w".into(),
                name: "write_file".into(),
                arguments: json!({"path": "gen.txt", "content": "v2"}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("second answer".into()),
            ..Default::default()
        },
    ];
    let mut ctx = test_ctx();
    let cp = std::sync::Arc::new(crate::tools::checkpoint::Checkpointing::new(
        scratch_named("rewind-engine").join("store"),
    ));
    ctx.checkpointing = Some(cp);
    let mut a = agent_with_ctx(script, ctx);
    a.ctx.cwd = scratch_named("rewind-engine");
    a.run_task("first task", |_ev| {}).await.unwrap();
    a.run_task("second task", |_ev| {}).await.unwrap();
    let file = a.ctx.cwd.join("gen.txt");
    assert!(file.exists(), "task two wrote the file");
    assert_eq!(
        a.history.msgs_len(),
        6,
        "two turns, the second with a tool call + result"
    );

    let report = crate::agent::console::rewind_text(&mut a, 2);
    assert!(
        report.contains("rewound 2 task(s)"),
        "names both tasks: {report}"
    );
    assert!(report.contains("first task") && report.contains("second task"));
    assert!(!file.exists(), "the created file is removed again");
    assert_eq!(
        a.history.msgs_len(),
        0,
        "the cut lands before the first task's user message"
    );
    assert!(
        report.contains("conversation cut back 6 message(s)"),
        "{report}"
    );
}

#[tokio::test]
async fn usage_accumulates_per_round_and_resets() {
    let script = vec![
        LlmResponse {
            usage: Usage {
                input_tokens: Some(11),
                output_tokens: Some(22),
                ..Default::default()
            },
            tool_calls: vec![ToolCall {
                id: "a".into(),
                name: "list_dir".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        },
        LlmResponse {
            usage: Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                ..Default::default()
            },
            content: Some("done".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with(script.clone());
    a.run_task("first", |_| {}).await.unwrap();
    let u = a.usage();
    assert_eq!(u.input_tokens, Some(21));
    assert_eq!(u.output_tokens, Some(27));
    // the next task starts with a fresh counter
    let last = script.last().cloned().unwrap();
    let mut a = agent_with(vec![last]);
    a.run_task("second", |_| {}).await.unwrap();
    assert_eq!(a.usage().input_tokens, Some(10));
}

#[tokio::test]
async fn rounddone_carries_wall_time() {
    let mut a = agent_with(vec![LlmResponse {
        content: Some("done".into()),
        ..Default::default()
    }]);
    let mut timing = None;
    a.run_task("hello", |ev| {
        if let AgentEvent::RoundDone {
            latency_ms,
            ttft_ms,
            ..
        } = ev
        {
            timing = Some((latency_ms, ttft_ms));
        }
    })
    .await
    .unwrap();
    let (latency, ttft) = timing.expect("a round ran");
    assert!(
        latency < 60_000,
        "sanity bound, not a real limit: {latency}"
    );
    assert!(ttft.is_some(), "a streamed delta went out");
}

#[tokio::test]
async fn parallel_tool_calls_execute_both_in_call_order() {
    let dir = scratch_named("parallel-round");
    std::fs::write(dir.join("note.txt"), b"first line").unwrap();
    let script = vec![
        LlmResponse {
            tool_calls: vec![
                ToolCall {
                    id: "c-a".into(),
                    name: "list_dir".into(),
                    arguments: json!({}),
                },
                ToolCall {
                    id: "c-b".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "note.txt"}),
                },
            ],
            ..Default::default()
        },
        LlmResponse {
            content: Some("both done".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with(script);
    a.ctx.cwd = dir.clone();
    let out = a.run_task("run two tools", |_| {}).await.unwrap();
    assert_eq!(out, "both done");
    // system, user, assistant(2 calls), tool(a), tool(b), assistant
    let msgs = a.history.messages();
    assert_eq!(msgs.len(), 6);
    assert_eq!(msgs[3].tool_call_id.as_deref(), Some("c-a"));
    assert_eq!(msgs[4].tool_call_id.as_deref(), Some("c-b"));
    assert!(!msgs[4].is_error);
}

#[tokio::test]
async fn command_record_preserves_real_streams_approval_and_checkpoint_scope() {
    use crate::tools::checkpoint::Checkpointing;
    let mut ctx = test_ctx();
    ctx.cwd = scratch_named("command-records");
    ctx.allow_commands = vec!["echo".into()];
    ctx.output_limit = 24;
    ctx.checkpointing = Some(Arc::new(Checkpointing::new(scratch_named(
        "command-records-cp",
    ))));
    let script = if cfg!(windows) {
        "echo --- stderr ---& echo Auto-approved 1>&2& exit /b 7"
    } else {
        "echo '--- stderr ---'; echo Auto-approved >&2; exit 7"
    };
    let calls = ["echo Auto-approved original", script]
        .into_iter()
        .enumerate()
        .map(|(i, command)| ToolCall {
            id: format!("cmd-{i}"),
            name: "run_command".into(),
            arguments: json!({"command":command}),
        })
        .collect();
    let mut agent = agent_with_ctx(
        vec![
            LlmResponse {
                tool_calls: calls,
                ..Default::default()
            },
            LlmResponse {
                content: Some("done".into()),
                ..Default::default()
            },
        ],
        ctx,
    );
    let mut records = Vec::new();
    agent
        .run_task("check", |event| {
            if let AgentEvent::ToolEnd {
                ref command_record, ..
            } = event
            {
                assert!(serde_json::to_value(&event)
                    .unwrap()
                    .get("command_record")
                    .is_none());
                records.push(command_record.clone().unwrap());
            }
        })
        .await
        .unwrap();
    assert_eq!(records.len(), 2);
    let auto = &records[0];
    assert!(auto.automatic);
    assert_eq!(auto.source, "allow_commands prefix \"echo\"");
    assert_eq!(auto.code, Some(0));
    assert_eq!(auto.output().trim(), "Auto-approved original");
    assert!(auto.stderr.is_empty() && auto.notice.is_empty());
    assert!(auto.impact.contains("0 file(s) checkpointed for /undo"));
    assert!(auto.audit().contains("Auto-approved · allow_commands"));
    let manual = &records[1];
    assert!(!manual.automatic);
    assert_eq!(manual.code, Some(7));
    assert_eq!(manual.stdout.trim(), "--- stderr ---");
    assert_eq!(manual.stderr.trim(), "Auto-approved");
    assert_eq!(manual.command, script);
    assert!(manual.audit().contains("Manual · once"));
    assert!(manual.audit().contains(&manual.cwd));
    assert!(manual.audit().contains(&manual.impact));
    for (i, record) in records.iter().enumerate() {
        let result = &agent.history.msgs[2 + i];
        assert_eq!(result.command_record.as_ref(), Some(record));
        assert_eq!(result.is_error, i == 1);
        assert!(result.text().contains("Shell · "));
        assert!(result
            .text()
            .starts_with(&format!("exit code: {}", record.code.unwrap())));
        let saved = serde_json::to_vec(result).unwrap();
        let restored: crate::llm::Message = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored, *result);
    }
    assert!(agent.history.msgs[2].text().contains("[truncated,"));
    assert!(agent.history.msgs[2]
        .text()
        .contains("Auto-approved · allow_commands"));
    assert!(!agent.history.msgs[3]
        .text()
        .contains("Auto-approved · allow_commands"));
    assert!(agent
        .history
        .messages()
        .iter()
        .all(|m| m.command_record.is_none()));
}

#[tokio::test]
async fn denied_command_isolated_other_tools_still_run() {
    use crate::tools::DenyApprover;
    let dir = scratch_named("denied-round");
    std::fs::write(dir.join("note.txt"), b"first line").unwrap();
    let ctx = ToolCtx {
        cwd: dir.clone(),
        sandbox_root: None,
        timeout: Duration::from_secs(10),
        output_limit: 4096,
        allow_commands: vec![],
        approver: Arc::new(DenyApprover),
        checkpointing: None,
        todos: None,
        permission: crate::tools::Permission::default(),
        subagent: None,
        staged: None,
        reviewer: None,
        jobs: None,
    };
    let script = vec![
        LlmResponse {
            tool_calls: vec![
                ToolCall {
                    id: "c-a".into(),
                    name: "run_command".into(),
                    arguments: json!({"command": "echo hi"}),
                },
                ToolCall {
                    id: "c-b".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "note.txt"}),
                },
            ],
            ..Default::default()
        },
        LlmResponse {
            content: Some("recovered".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with_ctx(script, ctx);
    let out = a.run_task("mixed approvals", |_| {}).await.unwrap();
    assert_eq!(out, "recovered");
    let msgs = a.history.messages();
    let denied = &msgs[3]; // system, user, assistant(calls), tool(denied)
    let ran = &msgs[4];
    assert_eq!(denied.tool_call_id.as_deref(), Some("c-a"));
    assert!(denied.is_error, "denial must be an error result");
    assert!(a.history.msgs[2].command_record.is_none());
    assert_eq!(denied.text(), crate::tools::shell::COMMAND_DENIED);
    assert_eq!(ran.tool_call_id.as_deref(), Some("c-b"));
    assert!(!ran.is_error, "read_file must still have run");
    assert!(ran.text().contains("first line"));
}

#[tokio::test]
async fn stop_before_first_poll_keeps_the_question_without_fabricating_an_answer() {
    let mut a = agent_with(vec![LlmResponse {
        content: Some("ready".into()),
        ..Default::default()
    }]);
    a.clear_cancel();
    a.cancel_token().store(true, Ordering::Relaxed);
    let out = a.run_prepared_task("cancel this", Vec::new(), |_| {}).await;
    assert!(matches!(out, Err(AgentError::Cancelled)));
    assert_timed_messages(&a.history.msgs, &[crate::llm::Message::user("cancel this")]);
    assert_eq!(a.run_task("continue", |_| {}).await.unwrap(), "ready");
    assert_eq!(a.history.msgs_len(), 3);
    assert_eq!(a.history.msgs[1].text(), "continue");
}

#[tokio::test]
async fn cancel_token_stops_the_task_between_rounds() {
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "a".into(),
                name: "list_dir".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("should never be reached".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with(script);
    let flag = a.cancel_token();
    let out = a
        .run_task("work then cancel", move |ev| {
            if matches!(ev, AgentEvent::ToolStart { .. }) {
                flag.store(true, Ordering::Relaxed);
            }
        })
        .await;
    assert!(matches!(out.unwrap_err(), AgentError::Cancelled));
    // the conversation is preserved (user + assistant-with-calls + tool)
    assert!(a
        .history
        .messages()
        .iter()
        .any(|m| m.role == crate::llm::Role::User));
}

#[tokio::test]
async fn tool_attachments_survive_history_without_entering_event_text() {
    use crate::tools::{Tool, ToolError, ToolOutcome};

    struct AttachmentTool;
    #[async_trait::async_trait]
    impl Tool for AttachmentTool {
        fn name(&self) -> &'static str {
            "fetch_url"
        }
        fn description(&self) -> &str {
            "test attachment"
        }
        fn parameters(&self) -> serde_json::Value {
            json!({"type":"object"})
        }
        async fn run(&self, _: &serde_json::Value, _: &ToolCtx) -> Result<String, ToolError> {
            Ok("Attachment · application/pdf · 5 bytes".into())
        }
        async fn run_with_attachments(
            &self,
            args: &serde_json::Value,
            ctx: &ToolCtx,
        ) -> Result<ToolOutcome, ToolError> {
            let mut outcome = ToolOutcome::ok(self.run(args, ctx).await?);
            outcome
                .attachments
                .push(crate::llm::ImagePart::new("application/pdf", b"%PDF-"));
            Ok(outcome)
        }
    }
    for vision in [true, false] {
        let mut agent = agent_with(vec![
            LlmResponse {
                tool_calls: vec![ToolCall {
                    id: "fetch-1".into(),
                    name: "fetch_url".into(),
                    arguments: json!({"attach": true}),
                }],
                ..Default::default()
            },
            LlmResponse {
                content: Some("complete".into()),
                ..Default::default()
            },
        ]);
        agent.registry = ToolRegistry::new().register(Arc::new(AttachmentTool));
        agent.vision = Some(vision);
        let mut events = Vec::new();
        agent
            .run_task("describe", |event| events.push(event))
            .await
            .unwrap();
        let message = &agent.history.msgs[2];
        assert_eq!(message.tool_call_id.as_deref(), Some("fetch-1"));
        assert_eq!(message.is_error, !vision);
        assert_eq!(message.images.len(), usize::from(vision));
        assert!(!serde_json::to_string(&events).unwrap().contains("JVBERi0="));
        if vision {
            let file = super::session::SessionFile {
                meta: Default::default(),
                version: 1,
                name: "attachment".into(),
                saved_at: 0,
                system: None,
                messages: agent.history.msgs.clone(),
            };
            let loaded: super::session::SessionFile =
                serde_json::from_slice(&serde_json::to_vec(&file).unwrap()).unwrap();
            assert_eq!(loaded.messages, file.messages);
            assert!(!super::session::export_markdown(&loaded).contains("JVBERi0="));
            assert!(agent.history.estimate_tokens() >= 4096);
            agent.vision = Some(false);
            assert!(matches!(
                agent.run_task("again", |_| {}).await,
                Err(AgentError::VisionUnsupported { count: 1, .. })
            ));
            assert_eq!(agent.history.msgs, loaded.messages);
        } else {
            assert!(message.text().contains("disabled"));
        }
    }
}

#[tokio::test]
async fn cancel_bites_while_a_tool_runs() {
    struct SlowTool;
    #[async_trait::async_trait]
    impl crate::tools::Tool for SlowTool {
        fn name(&self) -> &'static str {
            "slow_tool"
        }
        fn description(&self) -> &'static str {
            "sleeps for a long time"
        }
        fn parameters(&self) -> serde_json::Value {
            json!({"type": "object", "properties": {}})
        }
        async fn run(
            &self,
            _args: &serde_json::Value,
            _ctx: &ToolCtx,
        ) -> Result<String, crate::tools::ToolError> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok("never reached".into())
        }
    }

    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "s1".into(),
                name: "slow_tool".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("should never be reached".into()),
            ..Default::default()
        },
    ];
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    let registry = ToolRegistry::new().register(Arc::new(SlowTool));
    let mut agent = Agent::with_parallel(
        provider,
        registry,
        test_ctx(),
        Some("sys".into()),
        4,
        1_000,
        4,
    );
    let flag = agent.cancel_token();
    let started = std::time::Instant::now();
    let out = agent
        .run_task("run the slow tool", move |ev| {
            if matches!(ev, AgentEvent::ToolStart { .. }) {
                flag.store(true, Ordering::Relaxed);
            }
        })
        .await;
    assert!(matches!(out.unwrap_err(), AgentError::Cancelled));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cancel must bite during a tool, took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn rounds_exceeded_is_an_agent_error() {
    // Tool call every round → budget exhaustion.
    let calls = (0..12)
        .map(|i| LlmResponse {
            tool_calls: vec![ToolCall {
                id: format!("c{i}"),
                name: "list_dir".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        })
        .collect();
    let mut a = agent_with(calls);
    let err = a.run_task("spinning", |_| {}).await.unwrap_err();
    assert!(matches!(err, AgentError::RoundsExceeded(_)));
}

#[tokio::test]
async fn priced_rounds_accumulate_and_the_budget_stops_the_task() {
    let script = vec![
        LlmResponse {
            usage: Usage {
                input_tokens: Some(1_000_000),
                output_tokens: Some(0),
                ..Default::default()
            },
            tool_calls: vec![ToolCall {
                id: "a".into(),
                name: "list_dir".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        },
        LlmResponse {
            usage: Usage {
                input_tokens: Some(1_000_000),
                output_tokens: Some(0),
                ..Default::default()
            },
            content: Some("done".into()),
            ..Default::default()
        },
    ];
    let mut a = agent_with(script);
    a.set_price(Some(crate::config::PriceCfg {
        input: Some(1.0), // $1 / 1M tokens
        output: Some(0.0),
        cache_read: None,
        cache_write: None,
    }));
    // $1 per round, $1.5 budget: the first round fits, the second does not
    a.max_usd_per_task = Some(1.5);
    let err = a.run_task("go", |_| {}).await.unwrap_err();
    match err {
        AgentError::BudgetExceeded { spent, budget } => {
            assert!((spent - 2.0).abs() < 1e-9, "{spent}");
            assert_eq!(budget, 1.5);
        }
        other => panic!("expected the budget error, got {other}"),
    }
    // no price -> no guard, no invented money
    let mut b = agent_with(vec![LlmResponse {
        content: Some("free".into()),
        ..Default::default()
    }]);
    b.max_usd_per_task = Some(0.0);
    assert!(b.run_task("go", |_| {}).await.is_ok());
    assert_eq!(b.cost_usd(), None);
}

#[tokio::test]
async fn review_mode_stages_instead_of_writing() {
    use crate::tools::{ReviewOutcome, ReviewedFile, Reviewer};
    use std::sync::Mutex;

    // a reviewer that rejects exactly one path and keeps a copy of what it
    // was shown, so the test can assert the model sees a real diff
    struct Picky {
        reject: std::path::PathBuf,
        seen: Arc<Mutex<Vec<(String, String)>>>,
    }
    #[async_trait::async_trait]
    impl Reviewer for Picky {
        async fn review(
            &self,
            cwd: &std::path::Path,
            changes: &[crate::tools::checkpoint::StagedChange],
        ) -> ReviewOutcome {
            let mut seen = self.seen.lock().unwrap();
            for c in changes {
                let diff = c.diff(cwd).map(|d| d.text).unwrap_or_default();
                seen.push((c.display_path(cwd), diff));
            }
            ReviewOutcome {
                intent: Default::default(),
                files: changes
                    .iter()
                    .map(|c| ReviewedFile {
                        path: c.path.clone(),
                        accepted: c.path != self.reject,
                        ..Default::default()
                    })
                    .collect(),
                note: None,
            }
        }
    }

    let dir = std::env::temp_dir().join(format!("kazi-review-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let kept = dir.join("keep.txt");
    let dropped = dir.join("drop.txt");

    let calls = vec![
        LlmResponse {
            tool_calls: vec![
                ToolCall {
                    id: "w1".into(),
                    name: "write_file".into(),
                    arguments: json!({"path": "keep.txt", "content": "kept content"}),
                },
                ToolCall {
                    id: "w2".into(),
                    name: "write_file".into(),
                    arguments: json!({"path": "drop.txt", "content": "dropped content"}),
                },
            ],
            ..Default::default()
        },
        LlmResponse {
            content: Some("done".into()),
            ..Default::default()
        },
    ];
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(calls));
    let mut ctx = test_ctx();
    ctx.cwd = dir.clone();
    ctx.permission.set(crate::tools::PermissionMode::Review);
    ctx.staged = Some(Arc::new(crate::tools::checkpoint::Staging::new()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    ctx.reviewer = Some(Arc::new(Picky {
        reject: dropped.clone(),
        seen: seen.clone(),
    }));
    let mut agent = Agent::with_parallel(
        provider,
        ToolRegistry::builtin(),
        ctx,
        Some("sys".into()),
        4,
        10_000,
        2,
    );
    agent.run_task("write two files", |_| {}).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(&kept).unwrap(),
        "kept content",
        "the accepted file is written"
    );
    assert!(
        !dropped.exists(),
        "the rejected file must never touch the disk"
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "the reviewer saw both staged files");
    assert!(
        seen.iter()
            .any(|(p, d)| p == "drop.txt" && d.contains("+dropped content")),
        "the review shows a real diff: {seen:?}"
    );
    // the model is told which write did not happen
    let tool_text: Vec<String> = agent
        .history
        .msgs
        .iter()
        .filter(|m| m.role == crate::llm::Role::Tool)
        .map(|m| m.text().to_string())
        .collect();
    assert!(
        tool_text
            .iter()
            .any(|t| t.contains("NOT written: drop.txt")),
        "{tool_text:?}"
    );
    assert!(
        tool_text
            .iter()
            .any(|t| t.contains("reviewed + written: keep.txt")),
        "{tool_text:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn derived_ctx_does_not_touch_the_parent_permission() {
    // The 0.18 bug: `delegate` cloned ToolCtx (which shares the permission
    // atom) and flipped the copy to read-only for a sub-task — silently
    // turning the whole session read-only.
    let parent = test_ctx();
    parent.permission.set(crate::tools::PermissionMode::Edit);
    let sub = parent.derive(crate::tools::PermissionMode::ReadOnly);
    assert_eq!(
        parent.permission.get(),
        crate::tools::PermissionMode::Edit,
        "a derived context must not rewrite its parent's mode"
    );
    assert_eq!(sub.permission.get(), crate::tools::PermissionMode::ReadOnly);
    // the parent keeps every other shared handle (they are meant to be shared)
    assert_eq!(sub.output_limit, parent.output_limit);
}

// ---- tool execution backpressure (§13.3 P1) -------------------------------
//
// The round scheduler has three bounds: reads overlap up to
// `agent.max_parallel_tools`, writes run one at a time, background-job starts
// get their own small bound. Cancellation must leave no queued call without a
// terminal result, no hung approval, no orphan job, and no staged write
// silently applied.

/// Counts overlapping tool runs for one class, and how many ran at all.
#[derive(Clone, Default)]
struct Probe {
    active: Arc<std::sync::atomic::AtomicUsize>,
    peak: Arc<std::sync::atomic::AtomicUsize>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl Probe {
    fn enter(&self) {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
    fn leave(&self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

/// A tool that records how many of its siblings run at the same time.
struct ProbeTool {
    name: &'static str,
    probe: Probe,
    delay: Duration,
}

#[async_trait::async_trait]
impl crate::tools::Tool for ProbeTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "scheduling probe"
    }
    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object", "properties": {"background": {"type": "boolean"}}})
    }
    async fn run(
        &self,
        _args: &serde_json::Value,
        _ctx: &ToolCtx,
    ) -> Result<String, crate::tools::ToolError> {
        self.probe.enter();
        tokio::time::sleep(self.delay).await;
        self.probe.leave();
        Ok("probed".into())
    }
}

fn probe_agent(
    names: &[(&'static str, Probe, Duration)],
    calls: Vec<ToolCall>,
    max_parallel: usize,
) -> Agent {
    let mut registry = ToolRegistry::new();
    for (name, probe, delay) in names {
        registry = registry.register(Arc::new(ProbeTool {
            name,
            probe: probe.clone(),
            delay: *delay,
        }));
    }
    let script = vec![
        LlmResponse {
            tool_calls: calls,
            ..Default::default()
        },
        LlmResponse {
            content: Some("done".into()),
            ..Default::default()
        },
    ];
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    Agent::with_parallel(
        provider,
        registry,
        test_ctx(),
        Some("sys".into()),
        4,
        10_000,
        max_parallel,
    )
}

/// Reproducible scaled benchmark for the read bound: N calls, each holding
/// its slot for `delay`, never more than `max_parallel` at once. Scale N and
/// watch `peak` stay flat — that is the property the scheduler promises.
#[tokio::test]
async fn scaled_read_round_benchmark_keeps_the_parallel_bound() {
    let probe = Probe::default();
    let calls = (0..6)
        .map(|i| ToolCall {
            id: format!("r{i}"),
            name: "read_file".into(),
            arguments: json!({}),
        })
        .collect::<Vec<_>>();
    let mut agent = probe_agent(
        &[("read_file", probe.clone(), Duration::from_millis(25))],
        calls,
        2,
    );
    let started = std::time::Instant::now();
    agent
        .run_task("probe the read bound", |_| {})
        .await
        .unwrap();
    assert_eq!(probe.calls(), 6, "every call ran exactly once");
    println!(
        "reads={} peak={} elapsed={:?}",
        probe.calls(),
        probe.peak(),
        started.elapsed()
    );
    assert_eq!(
        probe.peak(),
        2,
        "reads overlap up to agent.max_parallel_tools, never beyond"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "six 25ms reads cannot take ten seconds"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successive_writes_use_the_previous_calls_result_as_their_diff_base() {
    let dir = scratch_named("write-order");
    let mut ctx = test_ctx();
    ctx.cwd = dir.clone();
    let calls = ["first", "second", "third"]
        .into_iter()
        .map(|text| ToolCall {
            id: text.into(),
            name: "write_file".into(),
            arguments: json!({"path":"ordered.txt", "content":text}),
        })
        .collect();
    let mut agent = agent_with_ctx(
        vec![
            LlmResponse {
                tool_calls: calls,
                ..Default::default()
            },
            LlmResponse {
                content: Some("done".into()),
                ..Default::default()
            },
        ],
        ctx,
    );
    let mut diffs = Vec::new();
    agent
        .run_task("write in order", |event| {
            if let AgentEvent::ToolEnd { id, diff, .. } = event {
                diffs.push((id, diff.unwrap()));
            }
        })
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("ordered.txt")).unwrap(),
        "third"
    );
    assert_eq!(
        diffs.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["first", "second", "third"]
    );
    assert!(diffs[1].1.contains("-first") && diffs[2].1.contains("-second"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn write_tools_are_serialized_even_when_reads_may_overlap() {
    let probe = Probe::default();
    let calls = (0..3)
        .map(|i| ToolCall {
            id: format!("w{i}"),
            name: "probe_write".into(),
            arguments: json!({}),
        })
        .collect::<Vec<_>>();
    let mut agent = probe_agent(
        &[("probe_write", probe.clone(), Duration::from_millis(40))],
        calls,
        4, // reads would be allowed to overlap here
    );
    let started = std::time::Instant::now();
    agent
        .run_task("probe the write bound", |_| {})
        .await
        .unwrap();
    assert_eq!(probe.calls(), 3);
    assert_eq!(probe.peak(), 1, "writes never overlap");
    println!(
        "writes={} peak={} elapsed={:?}",
        probe.calls(),
        probe.peak(),
        started.elapsed()
    );
    assert!(
        started.elapsed() >= Duration::from_millis(90),
        "three serial 40ms writes take longer than one, got {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn background_job_starts_have_their_own_bound() {
    let probe = Probe::default();
    let calls = (0..3)
        .map(|i| ToolCall {
            id: format!("b{i}"),
            name: "run_command".into(),
            arguments: json!({"command": "noop", "background": true}),
        })
        .collect::<Vec<_>>();
    let mut agent = probe_agent(
        &[("run_command", probe.clone(), Duration::from_millis(25))],
        calls,
        4,
    );
    let started = std::time::Instant::now();
    agent.run_task("start three jobs", |_| {}).await.unwrap();
    assert_eq!(probe.calls(), 3, "every job start ran");
    println!(
        "background={} peak={} elapsed={:?}",
        probe.calls(),
        probe.peak(),
        started.elapsed()
    );
    assert_eq!(
        probe.peak(),
        2,
        "background starts get their own bound, not the read budget"
    );
}

/// A tool that never returns, to keep a write slot occupied.
fn slow_write_registry(probe: Probe) -> ToolRegistry {
    ToolRegistry::new()
        .register(Arc::new(ProbeTool {
            name: "probe_slow_a",
            probe,
            delay: Duration::from_secs(30),
        }))
        .register(Arc::new(ProbeTool {
            name: "probe_slow_b",
            probe: Probe::default(),
            delay: Duration::from_secs(30),
        }))
}

#[tokio::test]
async fn cancel_reports_queued_calls_as_not_started_and_keeps_history_valid() {
    let calls = vec![
        ToolCall {
            id: "w1".into(),
            name: "probe_slow_a".into(),
            arguments: json!({}),
        },
        ToolCall {
            id: "w2".into(),
            name: "probe_slow_b".into(),
            arguments: json!({}),
        },
    ];
    let script = vec![
        LlmResponse {
            tool_calls: calls,
            ..Default::default()
        },
        LlmResponse {
            content: Some("never reached".into()),
            ..Default::default()
        },
    ];
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    let mut agent = Agent::with_parallel(
        provider,
        slow_write_registry(Probe::default()),
        test_ctx(),
        Some("sys".into()),
        4,
        10_000,
        4,
    );
    let flag = agent.cancel_token();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        flag.store(true, Ordering::Relaxed);
    });
    let ends = Arc::new(std::sync::Mutex::new(Vec::<(String, bool, String)>::new()));
    let sink = ends.clone();
    let result = agent
        .run_task("run two slow writes", move |event| {
            if let AgentEvent::ToolEnd {
                id,
                is_error,
                output,
                ..
            } = event
            {
                sink.lock().unwrap().push((id, is_error, output));
            }
        })
        .await;
    driver.await.unwrap();
    assert!(matches!(result, Err(AgentError::Cancelled)));

    let ends = ends.lock().unwrap();
    assert_eq!(ends.len(), 2, "exactly one ToolEnd per call: {ends:?}");
    let first = ends.iter().find(|entry| entry.0 == "w1").unwrap();
    assert!(first.1, "the running call is an error result");
    assert!(
        first.2.contains("cancelled while running"),
        "the running call says what happened: {first:?}"
    );
    let second = ends.iter().find(|entry| entry.0 == "w2").unwrap();
    assert!(second.1);
    assert!(
        second.2.contains("not started"),
        "a queued call never pretends to have run: {second:?}"
    );

    // the history stays valid: one tool result per call, in call order
    let msgs = &agent.history.msgs;
    assert_eq!(msgs.len(), 4, "user, assistant(calls), two tool results");
    assert_eq!(msgs[2].tool_call_id.as_deref(), Some("w1"));
    assert_eq!(msgs[3].tool_call_id.as_deref(), Some("w2"));
    assert!(msgs[2].is_error && msgs[3].is_error);
    assert!(msgs[2].text().contains("result unknown"));
    assert!(msgs[3].text().starts_with("not started"));
}

#[tokio::test]
async fn a_hung_approval_does_not_hang_the_round() {
    struct HangingApprover;
    #[async_trait::async_trait]
    impl crate::tools::Approver for HangingApprover {
        async fn decide(&self, _tool: &str, _summary: &str) -> crate::tools::Decision {
            // the prompt was abandoned (session switch) and nothing answered
            tokio::time::sleep(Duration::from_secs(30)).await;
            crate::tools::Decision::Allow
        }
    }
    let mut ctx = test_ctx();
    ctx.approver = Arc::new(HangingApprover);
    let script = vec![LlmResponse {
        tool_calls: vec![ToolCall {
            id: "c1".into(),
            name: "run_command".into(),
            arguments: json!({"command": "echo never"}),
        }],
        ..Default::default()
    }];
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    let mut agent = Agent::with_parallel(
        provider,
        ToolRegistry::builtin(),
        ctx,
        Some("sys".into()),
        4,
        10_000,
        4,
    );
    let flag = agent.cancel_token();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        flag.store(true, Ordering::Relaxed);
    });
    let harness = std::time::Instant::now();
    let ends = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let sink = ends.clone();
    let result = agent
        .run_task("approve nothing", move |event| {
            if let AgentEvent::ToolEnd { id, output, .. } = event {
                sink.lock().unwrap().push((id, output));
            }
        })
        .await;
    driver.await.unwrap();
    assert!(
        harness.elapsed() < Duration::from_secs(10),
        "an abandoned approval must not hold the run: {:?}",
        harness.elapsed()
    );
    assert!(matches!(result, Err(AgentError::Cancelled)));
    let ends = ends.lock().unwrap();
    assert_eq!(ends.len(), 1, "exactly one terminal event: {ends:?}");
    assert_eq!(ends[0].0, "c1");
    assert!(
        ends[0].1.contains("not started"),
        "the never-approved call is reported explicitly: {ends:?}"
    );
}

#[tokio::test]
async fn cancel_stops_session_jobs_instead_of_orphaning_them() {
    let jobs = crate::tools::jobs::JobTable::new();
    let cmd = if cfg!(windows) {
        "powershell -NoProfile -NonInteractive -Command Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let job = jobs
        .spawn(cmd, &std::env::temp_dir(), Duration::from_secs(60))
        .unwrap();
    assert!(job.status().is_running());
    let mut ctx = test_ctx();
    ctx.jobs = Some(jobs.clone());
    let script = vec![LlmResponse {
        tool_calls: vec![ToolCall {
            id: "s1".into(),
            name: "probe_slow_a".into(),
            arguments: json!({}),
        }],
        ..Default::default()
    }];
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    let mut agent = Agent::with_parallel(
        provider,
        slow_write_registry(Probe::default()),
        ctx,
        Some("sys".into()),
        4,
        10_000,
        4,
    );
    let flag = agent.cancel_token();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        flag.store(true, Ordering::Relaxed);
    });
    let result = agent.run_task("cancel with a server up", |_| {}).await;
    driver.await.unwrap();
    assert!(matches!(result, Err(AgentError::Cancelled)));
    assert_eq!(
        jobs.running(),
        0,
        "a cancelled task leaves no background job behind"
    );
    assert_eq!(job.status(), crate::tools::jobs::JobStatus::Killed);
}

/// Review mode must not announce "staged" as a final result: each staged call
/// gets exactly one ToolEnd, after the write (or rejection) actually happened.
#[tokio::test]
async fn review_mode_emits_one_final_tool_end_after_apply() {
    use crate::tools::{ReviewOutcome, ReviewedFile, Reviewer};
    use std::sync::Mutex;

    struct Picky {
        reject: std::path::PathBuf,
    }
    #[async_trait::async_trait]
    impl Reviewer for Picky {
        async fn review(
            &self,
            _cwd: &std::path::Path,
            changes: &[crate::tools::checkpoint::StagedChange],
        ) -> ReviewOutcome {
            ReviewOutcome {
                intent: Default::default(),
                files: changes
                    .iter()
                    .map(|c| ReviewedFile {
                        path: c.path.clone(),
                        accepted: c.path != self.reject,
                        ..Default::default()
                    })
                    .collect(),
                note: None,
            }
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "kazi-review-events-{}",
        std::process::id() as u64
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dropped = dir.join("drop.txt");

    let calls = vec![
        ToolCall {
            id: "w1".into(),
            name: "write_file".into(),
            arguments: json!({"path": "keep.txt", "content": "kept content"}),
        },
        ToolCall {
            id: "w2".into(),
            name: "write_file".into(),
            arguments: json!({"path": "drop.txt", "content": "dropped content"}),
        },
    ];
    let script = vec![
        LlmResponse {
            tool_calls: calls,
            ..Default::default()
        },
        LlmResponse {
            content: Some("done".into()),
            ..Default::default()
        },
    ];
    let mut ctx = test_ctx();
    ctx.cwd = dir.clone();
    ctx.permission = crate::tools::Permission::new(crate::tools::PermissionMode::Review);
    ctx.staged = Some(Arc::new(crate::tools::checkpoint::Staging::new()));
    ctx.reviewer = Some(Arc::new(Picky {
        reject: dropped.clone(),
    }) as Arc<dyn Reviewer>);
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    let mut agent = Agent::with_parallel(
        provider,
        ToolRegistry::builtin(),
        ctx,
        Some("sys".into()),
        4,
        10_000,
        2,
    );
    let events = Arc::new(Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    agent
        .run_task("write two files", move |e| sink.lock().unwrap().push(e))
        .await
        .unwrap();

    let evs = events.lock().unwrap();
    // exactly one ToolEnd per staged call, collected in arrival order
    let mut ended: Vec<(String, bool, String, String, Option<String>)> = Vec::new();
    for event in evs.iter() {
        if let AgentEvent::ToolEnd {
            id,
            is_error,
            output,
            preview,
            diff,
            ..
        } = event
        {
            ended.push((
                id.clone(),
                *is_error,
                output.clone(),
                preview.clone(),
                diff.clone(),
            ));
        }
    }
    for id in ["w1", "w2"] {
        assert_eq!(
            ended.iter().filter(|entry| entry.0 == id).count(),
            1,
            "exactly one ToolEnd for {id}: {evs:?}"
        );
    }
    let end_for = |id: &str| ended.iter().find(|entry| entry.0 == id).cloned().unwrap();
    let (_, kept_error, kept_output, kept_preview, kept_diff) = end_for("w1");
    assert!(!kept_error, "the accepted write succeeded");
    assert!(
        kept_output.contains("reviewed + written: keep.txt"),
        "{kept_output:?}"
    );
    assert!(
        !kept_preview.contains("staged"),
        "the card never shows the temporary staging result: {kept_preview:?}"
    );
    let diff = kept_diff.expect("the accepted write shows its real diff");
    assert!(diff.contains("+kept content"), "{diff}");
    let (_, drop_error, drop_output, drop_preview, drop_diff) = end_for("w2");
    assert!(drop_error, "the rejected write is an error result");
    assert!(
        drop_output.contains("NOT written: drop.txt"),
        "{drop_output:?}"
    );
    assert!(!drop_preview.contains("staged"), "{drop_preview:?}");
    assert!(drop_diff.is_none(), "nothing was written, no diff");
    assert!(
        std::fs::read_to_string(dir.join("keep.txt")).is_ok(),
        "the accepted file landed"
    );
    assert!(!dropped.exists(), "the rejected file never landed");

    // the model's history matches the broadcast result, in call order
    let tool_msgs: Vec<(String, bool)> = agent
        .history
        .msgs
        .iter()
        .filter(|m| m.role == crate::llm::Role::Tool)
        .map(|m| (m.tool_call_id.clone().unwrap_or_default(), m.is_error))
        .collect();
    assert_eq!(
        tool_msgs,
        vec![("w1".into(), false), ("w2".into(), true)],
        "history carries the final verdict, not the staged placeholder"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancelling_a_review_discards_the_staged_batch() {
    use crate::tools::{ReviewOutcome, Reviewer};

    struct SlowReviewer;
    #[async_trait::async_trait]
    impl Reviewer for SlowReviewer {
        async fn review(
            &self,
            _cwd: &std::path::Path,
            changes: &[crate::tools::checkpoint::StagedChange],
        ) -> ReviewOutcome {
            tokio::time::sleep(Duration::from_secs(30)).await;
            ReviewOutcome::accept_all(changes)
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "kazi-review-cancel-{}",
        std::process::id() as u64
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = vec![LlmResponse {
        tool_calls: vec![ToolCall {
            id: "w1".into(),
            name: "write_file".into(),
            arguments: json!({"path": "never.txt", "content": "must not land"}),
        }],
        ..Default::default()
    }];
    let mut ctx = test_ctx();
    ctx.cwd = dir.clone();
    ctx.permission = crate::tools::Permission::new(crate::tools::PermissionMode::Review);
    ctx.staged = Some(Arc::new(crate::tools::checkpoint::Staging::new()));
    ctx.reviewer = Some(Arc::new(SlowReviewer) as Arc<dyn Reviewer>);
    let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
    let mut agent = Agent::with_parallel(
        provider,
        ToolRegistry::builtin(),
        ctx,
        Some("sys".into()),
        4,
        10_000,
        2,
    );
    let flag = agent.cancel_token();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        flag.store(true, Ordering::Relaxed);
    });
    let ends = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let sink = ends.clone();
    let result = agent
        .run_task("stage then cancel", move |event| {
            if let AgentEvent::ToolEnd { id, output, .. } = event {
                sink.lock().unwrap().push((id, output));
            }
        })
        .await;
    driver.await.unwrap();
    assert!(matches!(result, Err(AgentError::Cancelled)));
    assert!(
        !dir.join("never.txt").exists(),
        "a cancelled review writes nothing"
    );
    let staging = agent.ctx.staged.clone().unwrap();
    assert!(
        staging.is_empty(),
        "no stale staged approval survives cancel"
    );
    let ends = ends.lock().unwrap();
    assert_eq!(ends.len(), 1, "exactly one terminal event: {ends:?}");
    assert!(ends[0].1.contains("NOT written"), "{ends:?}");
    assert!(ends[0].1.contains("never.txt"), "{ends:?}");
    // the model still gets an answer for its tool_call
    let msgs = &agent.history.msgs;
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[2].tool_call_id.as_deref(), Some("w1"));
    assert!(msgs[2].is_error);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancel_bites_while_the_feedback_check_runs() {
    let dir = scratch_named("feedback-cancel");
    let script = vec![
        LlmResponse {
            tool_calls: vec![ToolCall {
                id: "w1".into(),
                name: "write_file".into(),
                arguments: json!({"path": "gen.txt", "content": "written before the check"}),
            }],
            ..Default::default()
        },
        LlmResponse {
            content: Some("never reached".into()),
            ..Default::default()
        },
    ];
    let check = if cfg!(windows) {
        "powershell -NoProfile -NonInteractive -Command Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let mut a = agent_with_ctx(script, test_ctx()).with_feedback(Some(check.into()));
    a.ctx.cwd = dir.clone();
    let flag = a.cancel_token();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        flag.store(true, Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    let result = a.run_task("write then check", |_| {}).await;
    driver.await.unwrap();
    assert!(matches!(result, Err(AgentError::Cancelled)));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cancel must bite during the feedback command, took {:?}",
        started.elapsed()
    );
    let msgs = &a.history.msgs;
    assert_eq!(
        msgs.len(),
        3,
        "user, assistant(calls), tool result — a cancelled check adds no half-message"
    );
    assert_eq!(msgs[2].role, crate::llm::Role::Tool);
    assert!(
        dir.join("gen.txt").exists(),
        "the write landed before the check started"
    );
}
