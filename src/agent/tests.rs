use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::json;

use crate::llm::mock::MockProvider;
use crate::llm::{LlmResponse, Provider, ToolCall, Usage};
use crate::tools::{AutoApprover, ToolCtx, ToolRegistry};

use super::{Agent, AgentError, AgentEvent, SubAgentRunnerImpl};

mod routing;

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
    assert_eq!(agent.history_msgs_len(), 0);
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
            AgentEvent::ToolStart { id, name, summary }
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
    assert_eq!(denied.text(), crate::tools::shell::COMMAND_DENIED);
    assert_eq!(ran.tool_call_id.as_deref(), Some("c-b"));
    assert!(!ran.is_error, "read_file must still have run");
    assert!(ran.text().contains("first line"));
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
                files: changes
                    .iter()
                    .map(|c| ReviewedFile {
                        path: c.path.clone(),
                        accepted: c.path != self.reject,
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
