use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::{frame_rows, test_screen};
use crate::agent::tui::approval::PendingApproval;
use crate::agent::tui::overlay::{self, Help, Overlay, Palette};
use crate::agent::tui::settings::SettingsPanel;
use crate::agent::tui::transcript::{TaskCheck, TaskReceipt, TaskStatus};
use crate::agent::tui::{next_ask_id, split_provider_desc, ApprovalAsk, AskOrigin, Screen};
use crate::tools::PermissionMode;

/// One scenario paints a transcript into a fresh screen.
type Snapshot = fn(&mut Screen);

/// Render the real workspace at a batch of terminal sizes and dump it, so
/// a layout review can look at the UI instead of guessing from the code.
/// Writes `docs/tui/<scenario>-<w>x<h>.txt`. Opt-in:
///   KAZI_TUI_SNAPSHOT=1 cargo test tui_snapshots -- --nocapture
#[test]
fn tui_snapshots() {
    if std::env::var("KAZI_TUI_SNAPSHOT").ok().as_deref() != Some("1") {
        return;
    }
    let dir = std::path::Path::new("docs/tui");
    std::fs::create_dir_all(dir).unwrap();
    // (name, paint function, one-line description for the index)
    let scenarios: Vec<(&str, Snapshot, &str)> = vec![
        (
            "idle",
            snap_idle,
            "welcome, editable starter prompts and session shortcuts",
        ),
        (
            "commands",
            snap_commands,
            "inline command selection and the action on Enter",
        ),
        (
            "arguments",
            snap_arguments,
            "parameter choices before filling a command",
        ),
        (
            "queue",
            snap_queue,
            "paused follow-ups and their target model",
        ),
        (
            "copied",
            snap_copied,
            "temporary confirmation beside the draft",
        ),
        (
            "failure",
            snap_failure,
            "a provider error with recovery actions",
        ),
        (
            "models",
            snap_models,
            "model availability and a selected backup after a failure",
        ),
        (
            "sessions",
            snap_sessions,
            "full-text results, favorites and a conversation preview",
        ),
        (
            "performance",
            snap_performance,
            "model timings, success rate and cost after a fallback",
        ),
        (
            "interrupted",
            snap_interrupted,
            "review before repeating a task that made progress",
        ),
        (
            "retrying",
            snap_retrying,
            "a rate limit and countdown before the next attempt",
        ),
        (
            "diagnostic",
            snap_diagnostic,
            "the original response in the error reader",
        ),
        (
            "recovered",
            snap_recovered,
            "a previous error after a successful reply",
        ),
        (
            "working",
            snap_working,
            "plan compass, compact tool rows and live activity on the composer border",
        ),
        ("long", snap_long, "a scrolled transcript, full width"),
        (
            "shell",
            snap_shell,
            "a run of shell calls: the content, not the envelope",
        ),
        ("help", snap_help, "the help overlay, hanging-indented wrap"),
        (
            "approval",
            snap_approval,
            "the approval prompt with its risk note",
        ),
        ("palette", snap_palette, "the Ctrl+K command palette"),
        (
            "diff",
            snap_diff,
            "a multi-file patch with wrapped lines and hunk headers",
        ),
        (
            "reading",
            snap_reading,
            "Chinese prose, nested lists, links and a responsive table",
        ),
        (
            "reader",
            snap_reader,
            "a matching line in a fenced code block",
        ),
        (
            "groups",
            snap_groups,
            "eight calls with failure, cancellation, denial and skipped work",
        ),
        (
            "expanded",
            snap_expanded,
            "individual calls with one result expanded in place",
        ),
        ("parallel", snap_parallel, "concurrent calls still running"),
        (
            "progress",
            snap_progress,
            "live command output and a queued follow-up during a plan",
        ),
        (
            "preview",
            snap_preview,
            "a saved session opened at a search result",
        ),
        (
            "conflict",
            snap_conflict,
            "reviewing external edits before an explicit overwrite",
        ),
        (
            "settings",
            snap_settings,
            "aligned settings and their scope",
        ),
        ("receipt", snap_receipt, "task details after a failed check"),
        (
            "tasks",
            snap_tasks,
            "searchable history with a selected task and its check result",
        ),
        (
            "completed",
            snap_completed,
            "a completed task with file counts, a passing check and review actions",
        ),
        (
            "browse",
            snap_browse,
            "a focused tool row and new output in the composer footer",
        ),
    ];
    let sizes = [
        (60u16, 20u16),
        (80, 24),
        (100, 30),
        (120, 34),
        (140, 40),
        (160, 44),
    ];
    let mut index = String::from(
        "# kazi TUI snapshots\n\n\
         Real frames from `Screen::draw`, captured at six terminal sizes \
         (60x20 up to 160x44). Separate 270x72 tests cover wide transcripts, \
         mouse input and full-screen source reading.\n\n\
         The visual language and the rules behind it: \
         [DESIGN.md](DESIGN.md).\n\n\
         Regenerate with:\n\n\
         ```sh\n\
         KAZI_TUI_SNAPSHOT=1 cargo test tui_snapshots\n\
         ```\n\n\
         The test is opt-in so a normal `cargo test` never writes files. \
         Compare a change by regenerating before and after and diffing the \
         frames: a layout regression shows up as a changed line.\n\n\
         | scenario | what it shows |\n|---|---|\n",
    );
    // table first, links after: interleaving them breaks the markdown table
    for (name, _, what) in &scenarios {
        index.push_str(&format!("| `{name}` | {what} |\n"));
    }
    index.push('\n');
    for (name, setup, _) in scenarios {
        for (w, h) in sizes {
            let mut s = test_screen();
            s.session_name = "fix-flaky-test".into();
            s.provider_desc =
                "openai-compatible deepseek-chat (https://api.deepseek.com/v1)".into();
            let (m, e) = split_provider_desc(&s.provider_desc.clone());
            s.provider_model = m;
            s.model_provider = Some("deepseek".into());
            s.provider_endpoint = e;
            setup(&mut s);
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| s.draw(f)).unwrap();
            let text = frame_rows(&term).join("\n");
            std::fs::write(dir.join(format!("{name}-{w}x{h}.txt")), format!("{text}\n")).unwrap();
        }
        index.push_str(&format!(
            "\n`{name}`: {}",
            sizes
                .iter()
                .map(|(w, h)| format!("[{w}x{h}]({name}-{w}x{h}.txt)"))
                .collect::<Vec<_>>()
                .join(" · ")
        ));
        index.push('\n');
    }
    std::fs::write(dir.join("README.md"), index).unwrap();
}

/// Browse mode: the keyboard is in the transcript, a card is focused, and
/// rows have arrived below the fold.
fn snap_browse(s: &mut Screen) {
    snap_long(s);
    s.browse.set(true);
    let previous = s.transcript.step_focus(s.transcript.last_tool(), -1);
    s.focus.set(s.transcript.step_focus(previous, -1));
    s.new_lines.set(42);
}

/// The command palette (Ctrl+K) open over a live transcript.
fn snap_palette(s: &mut Screen) {
    snap_working(s);
    s.overlay = Some(Overlay::Palette(Palette::default()));
}

/// The full-screen diff reader (/diff).
fn snap_diff(s: &mut Screen) {
    snap_working(s);
    s.overlay = Some(Overlay::Diff(overlay::DiffView::new(
        "apply_patch src/agent/context.rs",
        "--- a/context.rs\n+++ b/context.rs\n@@ -40,7 +40,7 @@\n-    let n = compact(&mut msgs);\n+    compact(&mut msgs);\n+    let n = msgs.len();\n--- a/tests.rs\n+++ b/tests.rs\n@@ -52,3 +52,2 @@\n-    // stale\n+    assert_eq!(messages.last().unwrap().text(), \"保留最后一条消息，避免在调整窗口宽度时跳到别处\");",
    )));
}

fn snap_reading(s: &mut Screen) {
    s.transcript
        .push_user("切换主题后，怎么回到刚才读到的地方？");
    s.transcript.push_assistant("# 阅读长回答\n切换主题时，kazi 会保留正在阅读的消息。正文会随窗口宽度重新换行。\n## 验证步骤\n- 查看 [测试报告](https://example.org/reports/terminal/reading/2026/long-answer)\n  - 逐个检查混合中文与 English 的长行，确认续行和列表正文对齐。\n- [x] 切换主题，检查阅读位置\n- [ ] 缩小窗口，核对换行\n\n> [!TIP]\n> 折叠工具后仍可搜索输出。\n\n| 场景 | 位置 | 预期结果 |\n|---|---|---|\n| 切换主题 | src/agent/tui/transcript/render.rs | 仍显示同一条消息及其附近的正文 |\n| 返回 | 代码块 | 保留原始草稿 |\n\n```rust\nif let Some(answer) = conversation.last() {\n    show(answer);\n}\n```");
}

fn snap_reader(s: &mut Screen) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    s.transcript.push_assistant("### Reading position\n```rust\nfn current_row(rows: &[Row], offset: usize) -> usize {\n    rows.partition_point(|row| row.start <= offset).saturating_sub(1)\n}\n```");
    s.search.query = "offset".into();
    s.open_transcript_entry(0);
    s.reader_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    s.reader_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
}

fn snap_progress(s: &mut Screen) {
    s.transcript
        .push_user("Fix the flaky test and run the suite");
    s.transcript
        .push_assistant("I found a shared test directory. Each test now gets its own fixture.");
    for (id, path) in [
        ("a", "src/agent/context.rs"),
        ("b", "src/agent/context/tests.rs"),
    ] {
        s.transcript.start_tool(id, "read_file", path);
        s.transcript
            .finish_tool(id, "read_file", false, "fn fixture() {}", None, 90);
    }
    s.transcript
        .start_tool("c", "apply_patch", "src/agent/context/tests.rs");
    s.transcript.finish_tool(
        "c",
        "apply_patch",
        false,
        "patched",
        Some("@@ -12 +12 @@\n-let dir = shared();\n+let dir = tempdir();".into()),
        42,
    );
    s.consume(super::super::AgentEvent::ToolStart {
        id: "d".into(),
        name: "run_command".into(),
        summary: "cargo test --lib".into(),
    });
    s.started.set(Some(
        std::time::Instant::now() - std::time::Duration::from_secs(8),
    ));
    s.transcript.command_progress("d", 8, "running 62 tests\ntest context::compact ... ok\ntest context::pinned ... ok\ntest context::fixture ... ok\n");
    s.todos = vec![
        ("Reproduce failure".into(), "completed".into()),
        ("Isolate fixtures".into(), "completed".into()),
        ("Run test suite".into(), "in_progress".into()),
        ("Review the diff".into(), "pending".into()),
    ];
    s.queued.push_back("Update test notes".into());
    s.queued.push_back("Run clippy".into());
    s.busy = true;
}

fn snap_parallel(s: &mut Screen) {
    s.transcript
        .push_user("Check the failing build and review the patch");
    for (i, (name, summary)) in [
        ("read_file", "src/lib.rs"),
        ("read_file", "src/main.rs"),
        ("run_command", "cargo check"),
        ("edit_file", "src/lib.rs"),
        ("run_command", "cargo test"),
        ("run_command", "cargo fmt"),
        ("read_file", "build.log"),
        ("run_command", "cargo doc"),
    ]
    .iter()
    .enumerate()
    {
        s.consume(super::super::AgentEvent::ToolStart {
            id: i.to_string(),
            name: name.to_string(),
            summary: summary.to_string(),
        });
    }
    s.busy = true;
}

fn snap_groups(s: &mut Screen) {
    snap_parallel(s);
    for (i, result) in [
        "pub fn build() {}",
        "fn main() {}",
        "error: missing target",
        "updated",
        "ok",
        "the user declined to run this command",
        "cancelled",
        "not started",
    ]
    .iter()
    .enumerate()
    .rev()
    {
        let id = i.to_string();
        let name = s.active_tools.remove(&id).unwrap();
        s.transcript.finish_tool(
            &id,
            &name,
            matches!(i, 2 | 5..=7),
            *result,
            (i == 3).then(|| "@@ -1 +1 @@\n-old\n+new".into()),
            42,
        );
    }
    s.busy = false;
}

fn snap_expanded(s: &mut Screen) {
    snap_groups(s);
    s.toggle_tools(1);
    s.transcript.toggle_output(1);
}

fn snap_preview(s: &mut Screen) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut browser = overlay::Sessions::sample();
    browser.handle_browser_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
    s.overlay = Some(Overlay::Sessions(browser));
}

/// The help overlay ("/" and F1): the densest text screen in the app.
fn snap_help(s: &mut Screen) {
    snap_working(s);
    s.overlay = Some(Overlay::Help(Help::default()));
}

/// The approval prompt: the one modal that blocks the agent.
fn snap_approval(s: &mut Screen) {
    snap_working(s);
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::mem::forget(rx);
    s.push_approval(PendingApproval {
        ask: ApprovalAsk {
            id: next_ask_id(),
            task: 3,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ git push --force origin main\n  cwd: D:/Code/init/kazi".into(),
            reply: tx,
        },
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
}

fn snap_settings(s: &mut Screen) {
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.model_provider = Some("magpie".into());
    s.overlay = Some(Overlay::Settings(SettingsPanel::new(
        true,
        vec!["balanced".into()],
    )));
}

pub(super) fn snap_completed(s: &mut Screen) {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let goal = "Keep pinned messages when compacting context";
    let root = std::env::temp_dir().join(format!(
        "kazi-tui-completed-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&root).unwrap();
    let checkpoints = crate::tools::checkpoint::Checkpointing::new(root.join("store"));
    let epoch = checkpoints.open_task_epoch(goal, 0, 0);
    for (name, before, after) in [
        (
            "context.rs",
            "messages.truncate(limit);\n",
            "let pinned = take_pinned(messages);\nmessages.truncate(limit);\nmessages.extend(pinned);\n",
        ),
        (
            "tests.rs",
            "",
            "#[test]\nfn compact_keeps_pinned() {\n    let mut msgs = pinned_fixture();\n    compact(&mut msgs);\n    assert!(msgs.iter().any(is_pinned));\n}\n",
        ),
    ] {
        let path = root.join(name);
        if !before.is_empty() {
            std::fs::write(&path, before).unwrap();
        }
        checkpoints.snapshot(&path);
        std::fs::write(&path, after).unwrap();
    }
    let mut changes = checkpoints.task_changes(epoch).unwrap().unwrap();
    std::fs::remove_dir_all(root).unwrap();
    // Render stable project paths, independent of the machine's temp directory.
    changes.epoch = 7;
    changes.files[0].path = "src/agent/context.rs".into();
    changes.files[1].path = "src/agent/context/tests.rs".into();
    s.transcript.push_user(goal);
    s.transcript.push_assistant(
        "Pinned messages now survive compaction. I added a regression test for a tight context budget.",
    );
    s.transcript.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 12,
        goal: goal.into(),
        elapsed: std::time::Duration::from_millis(12_400),
        status: TaskStatus::Completed,
        check: Some(TaskCheck {
            command: "cargo test --lib".into(),
            passed: true,
        }),
        changes: Some(changes),
        undone: false,
    });
}

pub(super) fn snap_tasks(s: &mut Screen) {
    for (id, goal, status, passed) in [
        (8, "Refactor the provider", TaskStatus::Cancelled, None),
        (
            9,
            "Explain how context trimming works",
            TaskStatus::Completed,
            None,
        ),
        (10, "运行回归测试", TaskStatus::Completed, Some(false)),
        (
            11,
            "Isolate the failing test",
            TaskStatus::Completed,
            Some(true),
        ),
    ] {
        s.transcript.push_task_receipt(TaskReceipt {
            audit: Default::default(),
            id,
            goal: goal.into(),
            elapsed: std::time::Duration::from_secs(id),
            status,
            check: passed.map(|passed| TaskCheck {
                command: "cargo test --lib".into(),
                passed,
            }),
            changes: None,
            undone: false,
        });
    }
    snap_completed(s);
    s.open_tasks("");
}

pub(super) fn snap_receipt(s: &mut Screen) {
    s.transcript
        .push_user("Explain why the test sometimes fails");
    s.transcript
        .push_assistant("The fixture shares a mutable directory between tests.");
    s.transcript.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 3,
        goal: "Explain why the test sometimes fails".into(),
        elapsed: std::time::Duration::from_millis(2400),
        status: TaskStatus::Completed,
        check: Some(TaskCheck {
            command: "cargo test --lib".into(),
            passed: false,
        }),
        changes: None,
        undone: false,
    });
    s.open_task_receipt(Some(3));
}

/// A brand-new session: nothing has been asked yet.
fn snap_idle(s: &mut Screen) {
    s.max_context = 1_000_000;
    s.est_tokens = 64_000;
    s.cwd = "/Users/dev/Code/kazi".into();
    s.display_cwd = Some("~/Code/kazi".into());
    s.model_provider = Some("magpie".into());
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.reasoning_effort = Some("high".into());
}

fn snap_commands(screen: &mut Screen) {
    snap_idle(screen);
    screen.input.insert_str("/c");
    screen.move_command_sel(2);
}

fn snap_arguments(screen: &mut Screen) {
    snap_idle(screen);
    screen.input.insert_str("/permission re");
    screen.complete_argument(&crate::config::Config::default(), None, None);
}

fn snap_conflict(screen: &mut Screen) {
    let mut panel = overlay::Changeset::new(vec![overlay::ChangesetFile {
        path: "src/config.rs".into(), added: 1, removed: 1, accepted: true,
        diff: "--- src/config.rs\n+++ src/config.rs\n@@ -1 +1 @@\n-const LIMIT: usize = 8;\n+const LIMIT: usize = 12;".into(),
    }], Some(7));
    panel.conflict = true;
    screen.overlay = Some(Overlay::Changeset(panel));
}

fn snap_queue(screen: &mut Screen) {
    snap_idle(screen);
    screen.queue_paused = true;
    screen.provider_model = "remote-magpie/auto/deepseek-v4.1-flash".into();
    screen.state.persist_queue = true;
    screen.enqueue("Check the parser on Windows.".into());
    screen.enqueue("Summarize changes for the release notes.".into());
    screen.queued[0].progress = super::super::state::Progress::Interrupted;
    screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
}

fn snap_copied(screen: &mut Screen) {
    snap_idle(screen);
    screen
        .transcript
        .push_user("Which command checks the library?");
    screen
        .transcript
        .push_assistant("Run `cargo test --lib` from the project directory.");
    screen.input.insert_str("Check the CLI too");
    screen.flash("Copied");
}

pub(super) fn snap_failure(screen: &mut Screen) {
    snap_idle(screen);
    screen.cwd = "D:/Code/kazi".into();
    screen.display_cwd = Some("~/kazi".into());
    screen.provider_model = "clinepass/cline-pass/deepseek-v4.1-flash".into();
    screen.current_task = 1;
    screen.begin_task("你好");
    let body = r#"{"error":{"code":null,"message":"ClinePass is switched off in Magpie, so \"clinepass/cline-pass/deepseek-v4.1-flash\" is not served. Switch it on again in Magpie's Providers to use it.","param":null,"type":"not_found_error"}}"#;
    let error = crate::llm::LlmError::http(404, body).into();
    let failure = super::super::failure::Failure::describe(&error);
    screen.show_task_result(TaskStatus::Failed(Box::new(failure)), None);
    screen.busy = false;
    screen.started.set(None);
}

fn snap_diagnostic(screen: &mut Screen) {
    snap_failure(screen);
    screen.open_failure_details(1);
}

pub(super) fn snap_models(screen: &mut Screen) {
    use super::super::model_switch::ModelState;
    snap_failure(screen);
    let cfg = toml::from_str(
        "[agent]\nfallback = 'magpie/auto/deepseek-v4.1-flash'\n[providers.magpie]\ntype = 'openai'",
    ).unwrap();
    screen.recent_models = vec![
        "magpie/auto/deepseek-v4.1-flash".into(),
        "local/qwen3".into(),
    ];
    for model in &screen.recent_models {
        screen.model_states.insert(model.clone(), ModelState::Ready);
    }
    let mut picker = screen.model_picker(1, &cfg, vec!["magpie/auto/other".into()]);
    picker.merge_models(1, vec![]);
    screen.overlay = Some(Overlay::Picker(picker));
}

fn snap_sessions(screen: &mut Screen) {
    snap_idle(screen);
    screen.overlay = Some(Overlay::Sessions(overlay::Sessions::sample()));
}

fn snap_performance(screen: &mut Screen) {
    snap_idle(screen);
    screen
        .model_stats
        .entry("magpie/primary".into())
        .or_default()
        .fail();
    screen
        .model_stats
        .entry("magpie/auto/deepseek-v4.1-flash".into())
        .or_default()
        .record(
            true,
            &crate::llm::Usage {
                input_tokens: Some(980),
                output_tokens: Some(105),
                ..Default::default()
            },
            Some(0.0012),
            1500,
            Some(320),
        );
    screen.report("Model usage", screen.model_report());
}

pub(super) fn snap_interrupted(screen: &mut Screen) {
    snap_idle(screen);
    screen.current_task = 4;
    screen.begin_task("Check the test results");
    screen.consume(crate::agent::AgentEvent::TextDelta {
        text: "The test runner reported two failures in".into(),
    });
    screen.flush_streaming();
    let error = crate::llm::LlmError::Stream("connection closed".into()).into();
    let failure = super::super::failure::Failure::describe(&error);
    screen.show_task_result(TaskStatus::Failed(Box::new(failure)), None);
    screen.busy = false;
    screen.started.set(None);
}

fn snap_retrying(screen: &mut Screen) {
    snap_idle(screen);
    screen.begin_task("Explain the failing test");
    let wait = crate::llm::retry::RetryWait {
        attempt: 2,
        limit: 3,
        until: tokio::time::Instant::now() + std::time::Duration::from_secs(8),
        rate_limited: true,
    };
    let (_, receiver) = tokio::sync::watch::channel(Some(wait));
    screen.retry_wait = Some(receiver);
}

fn snap_recovered(screen: &mut Screen) {
    snap_failure(screen);
    screen.provider_model = "remote-magpie/auto/deepseek-v4.1-flash".into();
    screen.current_task = 2;
    screen.begin_task("你好啊");
    screen
        .transcript
        .push_assistant("你好，我在。有什么可以帮你的？");
    screen.show_task_result(TaskStatus::Completed, None);
    screen.busy = false;
    screen.started.set(None);
}

fn snap_working(s: &mut Screen) {
    s.transcript
        .push_user("fix the flaky test in src/agent/context.rs and show me the diff");
    s.transcript.push_assistant(
        "I will look at the test first, then run it to see the failure.\n\n- read the failing test\n- reproduce it\n- patch the assertion",
    );
    s.transcript
        .start_tool("t1", "read_file", "src/agent/context.rs");
    s.transcript.finish_tool(
        "t1",
        "read_file",
        false,
        "fn compact(msgs: &mut Vec<Message>) {\n    // keep the pinned tail\n}",
        None,
        120,
    );
    s.transcript
        .start_tool("t2", "run_command", "cargo test --lib");
    s.transcript.finish_tool(
        "t2",
        "run_command",
        true,
        "error[E0308]: mismatched types\n  --> src/agent/context.rs:42:9\n   |\n42 |     let n = compact(&mut msgs);\n   |             ^^^^^^^ expected `usize`, found `()`",
        None,
        830,
    );
    s.transcript
        .start_tool("t3", "apply_patch", "src/agent/context.rs");
    s.transcript.finish_tool(
        "t3",
        "apply_patch",
        false,
        "patched",
        Some("@@ -40,7 +40,7 @@\n-    let n = compact(&mut msgs);\n+    compact(&mut msgs);\n+    let n = msgs.len();".to_string()),
        40,
    );
    s.transcript
        .append_delta("The failure was a stale `let n =` binding — ");
    s.todos = vec![
        ("read the failing test".into(), "completed".into()),
        ("reproduce it".into(), "completed".into()),
        ("patch the assertion".into(), "in_progress".into()),
        ("run the suite again".into(), "pending".into()),
    ];
    s.busy = true;
    s.started.set(Some(std::time::Instant::now()));
    s.rounds = 3;
    s.tokens_in = 18_400;
    s.tokens_out = 1_200;
    s.est_tokens = 44_000;
    s.preset = "deep".into();
    s.reasoning_effort = Some("high".into());
    s.task_cost = Some(0.013);
    s.jobs_running = 1;
}

/// A run of shell calls — the shape that made folded rows useless: every
/// result arrives wrapped in `exit code` / `--- stdout ---` / `--- end ---`,
/// so the two preview rows used to be the envelope and the output itself was
/// always behind "… N more lines".
fn snap_shell(s: &mut Screen) {
    s.model_provider = Some("clinepass".into());
    s.session_name = "chat-6ad9c9ce".into();
    s.provider_model = "clinepass/cline-pass/deepseek-v4.1-flash".into();
    s.mode = PermissionMode::Yolo;
    s.transcript
        .push_rule("kazi · sess · clinepass/deepseek-v4.1-flash");
    s.transcript.push_user("今天是什么日志");
    let calls: [(&str, bool, &str, u64); 5] = [
        (
            "date /t & time /t",
            false,
            "exit code: 0\n--- stdout ---\n2026/10/22 星期四\n16:12:03.44\n--- stderr ---\n\n--- end (46 ms) ---",
            60,
        ),
        (
            "powershell -NoProfile -Command \"Get-Date -Format 'yyyy-MM-dd dddd HH:mm'\"",
            false,
            "exit code: 0\n--- stdout ---\n2026-10-22 星期四 16:12\n--- stderr ---\n\n--- end (210 ms) ---",
            210,
        ),
        (
            "wmic os get localdatetime",
            true,
            "exit code: 1\n--- stdout ---\n\n--- stderr ---\n'wmic' is not recognized as an internal or external command\n--- end (12 ms) ---",
            12,
        ),
        (
            "chcp 65001 >nul & powershell -NoProfile -Command \"$d=Get-Date; $d.ToString('yyyy-MM-dd')\"",
            false,
            "exit code: 0\n--- stdout ---\nActive code page: 65001\n2026-10-22\n--- stderr ---\n\n--- end (246 ms) ---",
            246,
        ),
        (
            "git status --short",
            false,
            "exit code: 0\n--- stdout ---\n M src/agent/tui.rs\n M src/agent/tui/transcript.rs\n?? docs/tui/DESIGN.md\n--- stderr ---\n\n--- end (88 ms) ---",
            88,
        ),
    ];
    for (i, (cmd, err, out, ms)) in calls.iter().enumerate() {
        s.transcript
            .start_tool(format!("t{i}"), "run_command", *cmd);
        s.transcript
            .finish_tool(&format!("t{i}"), "run_command", *err, *out, None, *ms);
    }
    s.transcript
        .append_delta("今天是 **2026年10月22日，星期四**（当前时间约 16:12）。");
    s.busy = true;
    s.started.set(Some(std::time::Instant::now()));
    s.est_tokens = 12_400;
}

fn snap_long(s: &mut Screen) {
    s.transcript
        .push_rule("kazi · sess · deepseek/deepseek-chat");
    for i in 0..10 {
        s.transcript
            .push_user(format!("question {i}: why does the test fail?"));
        s.transcript.push_assistant(format!(
            "Answer {i}.\n\nThe compact() helper drops the pinned tail when the budget is tight, so the model loses the instructions it got at the start.\n\n```rust\nlet n = compact(&mut msgs);\n```"
        ));
        s.transcript.start_tool(
            format!("t{i}"),
            "run_command",
            format!("cargo test --lib test_{i}"),
        );
        s.transcript.finish_tool(
            &format!("t{i}"),
            "run_command",
            false,
            "test result: ok. 12 passed; 0 failed",
            None,
            300,
        );
    }
    s.est_tokens = 58_000;
    s.scroll_up(20);
}
