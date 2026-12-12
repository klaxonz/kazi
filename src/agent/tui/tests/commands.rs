use std::sync::Arc;

use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::{frame_rows, screen_text, stub_agent, test_screen};
use crate::agent::tui::commands::run_command;
use crate::agent::tui::overlay::Overlay;
use crate::agent::tui::runtime::BackgroundEvent;
use crate::agent::tui::{SessionAllows, SessionState};
use crate::tools::PermissionMode;

#[test]
fn command_tab_completes_unique_prefix_to_the_real_name() {
    let mut s = test_screen();
    s.input.set_text("/he".into());
    assert!(s.complete_command_input());
    assert_eq!(s.input.text, "/help", "must not leave a half command");

    s.input.set_text("/pro".into());
    assert!(s.complete_command_input());
    assert_eq!(s.input.text, "/provider ", "argument commands get a space");

    s.input.set_text("/co".into());
    assert!(s.complete_command_input());
    assert_eq!(s.input.text, "/co", "ambiguous prefix stays put");
    assert!(s.cmd_sel.get() > 0, "Tab cycles the candidate list");

    s.input.set_text("plain task".into());
    assert!(!s.complete_command_input());
}

#[test]
fn command_argument_tab_completion() {
    let cfg: crate::config::Config =
        toml::from_str("[providers.deepseek]\ntype = \"openai\"\nmodel = \"deepseek-chat\"")
            .unwrap();
    let mut s = test_screen();
    // `re` is ambiguous now (read-only | review): Tab offers the choices
    s.input.set_text("/permission re".into());
    let note = s
        .complete_argument(&cfg, None, None)
        .expect("two modes share the prefix");
    assert!(
        note.contains("read-only") && note.contains("review"),
        "{note}"
    );
    assert_eq!(s.input.text, "/permission re");
    // one more letter decides
    s.input.set_text("/permission rea".into());
    assert!(s.complete_argument(&cfg, None, None).is_none());
    assert_eq!(s.input.text, "/permission read-only ");

    s.input.set_text("/effort de".into());
    assert!(s.complete_argument(&cfg, None, None).is_none());
    assert_eq!(s.input.text, "/effort deep ");

    s.input.set_text("/theme so".into());
    assert!(s.complete_argument(&cfg, None, None).is_none());
    assert_eq!(s.input.text, "/theme solarized ");

    s.input.set_text("/provider de".into());
    assert!(s.complete_argument(&cfg, None, None).is_none());
    assert_eq!(s.input.text, "/provider deepseek ");
    s.input
        .set_text("/model delegate deepseek/deepseek-chat fa".into());
    assert!(s.complete_argument(&cfg, None, None).is_none());
    assert_eq!(s.input.text, "/model delegate deepseek/deepseek-chat fast ");

    // no shared extension beyond `o`: the next Tab lists the candidates
    s.input.set_text("/yolo ".into());
    assert!(s.complete_argument(&cfg, None, None).is_none());
    assert_eq!(s.input.text, "/yolo o");
    let note = s.complete_argument(&cfg, None, None).expect("two choices");
    assert!(note.contains("on") && note.contains("off"), "{note}");

    // unknown argument stays untouched
    s.input.set_text("/permission bogus".into());
    assert!(s.complete_argument(&cfg, None, None).is_none());
    assert_eq!(s.input.text, "/permission bogus");
}

#[test]
fn queue_report_lists_and_drops_follow_ups() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: "sess".to_string(),
            config_file: None,
            jobs: None,
        };
        let mut screen = test_screen();
        let perm = crate::tools::Permission::default();
        let allows = SessionAllows::default();
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();
        screen.queued.push_back("first task".into());
        screen.queued.push_back("second task".into());
        screen.pause_queue_after_failure();

        run_command(
            "queue",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        let text = screen_text(&screen);
        assert!(text.contains("1. first task"), "{text}");
        assert!(text.contains("2. second task"), "{text}");
        assert!(text.contains("2 paused follow-up(s)"), "{text}");

        run_command(
            "queue drop 1",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert_eq!(screen.queued.len(), 1);
        assert_eq!(screen.queued[0], "second task");
        assert!(screen.queue_paused);
        run_command(
            "queue resume",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(!screen.queue_paused);
        assert_eq!(screen.queued[0], "second task");

        run_command(
            "queue clear",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(screen.queued.is_empty());

        allows.lock().unwrap().push("$ cargo test".to_string());
        run_command(
            "allow",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(screen_text(&screen).contains("cargo test"));
        run_command(
            "allow clear",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(allows.lock().unwrap().is_empty());

        // while a task runs the agent slot is empty; status/context/plan
        // still answer from the screen instead of saying "busy"
        let busy_slot = Arc::new(tokio::sync::Mutex::new(None));
        screen.todos = vec![
            ("write the test".into(), "completed".into()),
            ("fix the bug".into(), "in_progress".into()),
        ];
        for (cmd, needle) in [
            ("status", "rounds so far"),
            ("context", "agent is busy"),
            ("plan", "fix the bug"),
        ] {
            run_command(
                cmd,
                &mut screen,
                &busy_slot,
                &mut sess,
                &allows,
                &perm,
                &bg_tx,
            )
            .await;
            let text = screen_text(&screen);
            assert!(text.contains(needle), "{cmd}: {text}");
        }
        assert!(screen_text(&screen).contains("[x] write the test"));
    });
}

#[tokio::test]
async fn a_project_command_expands_into_the_task() {
    let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
    let mut sess = SessionState {
        cfg: crate::config::Config::default(),
        provider: None,
        model: None,
        session_name: "sess".to_string(),
        config_file: None,
        jobs: None,
    };
    let mut screen = test_screen();
    screen.customs = vec![crate::agent::custom::CustomCommand {
        name: "/review".into(),
        description: "Review a file".into(),
        argument_hint: "<path>".into(),
        body: "review this carefully: $ARGUMENTS".into(),
        path: std::path::PathBuf::from("/repo/.kazi/commands/review.md"),
        scope: crate::agent::custom::Scope::Project,
    }];
    let perm = crate::tools::Permission::default();
    let allows = SessionAllows::default();
    let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

    let follow = run_command(
        "review src/main.rs",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await
    .expect("a project command yields a task");
    assert_eq!(follow, "review this carefully: src/main.rs");
    // the dropdown and help know about it too
    screen.input.set_text("/rev".to_string());
    let rows = screen.command_hints();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "/review <path>");
    assert!(!screen.help_extra().is_empty());
    let mut palette = crate::agent::tui::overlay::Palette::new(&screen.customs);
    palette.query = "review".into();
    assert_eq!(palette.selected_command().as_deref(), Some("/review"));
}

#[tokio::test]
async fn tui_commands_cover_the_shared_command_set() {
    let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
    let mut sess = SessionState {
        cfg: crate::config::Config::default(),
        provider: None,
        model: None,
        session_name: "sess".to_string(),
        config_file: None,
        jobs: None,
    };
    let mut screen = test_screen();
    let perm = crate::tools::Permission::default();
    let allows = SessionAllows::default();
    let (bg_tx, mut bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

    for cmd in [
        "help",
        "help theme",
        "status",
        "auth",
        "last",
        "diff",
        "queue",
        "plan",
        "usage",
        "context",
        "tools",
        "undo",
        "permission",
        "permission read-only",
        "yolo",
        "resume",
        "details",
        "sidebar",
        "theme",
        "definitely-not-a-command",
        "retry",
    ] {
        let before = screen_text(&screen);
        let follow = run_command(cmd, &mut screen, &slot, &mut sess, &allows, &perm, &bg_tx).await;
        let mode = match cmd {
            "permission" => Some(PermissionMode::Review),
            "permission read-only" => Some(PermissionMode::ReadOnly),
            "yolo" => Some(PermissionMode::Yolo),
            _ => None,
        };
        if let Some(mode) = mode {
            assert_eq!(perm.get(), mode);
            assert_eq!(screen.mode, mode);
            assert_eq!(screen_text(&screen), before);
        }
        if cmd == "retry" {
            assert!(follow.is_none(), "no previous task to retry");
        }
    }

    let text = screen_text(&screen);
    assert!(text.contains("provider/model:"), "status:\n{text}");
    assert!(text.contains("no tool output"), "last:\n{text}");
    assert!(text.contains("context estimate"), "context:\n{text}");
    assert!(text.contains("unknown command"), "unknown:\n{text}");

    // `/help` opens the overlay rather than dumping text
    run_command(
        "help",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert!(matches!(screen.overlay, Some(Overlay::Help(_))));
    screen.overlay = None;

    run_command(
        "settings",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert!(matches!(screen.overlay, Some(Overlay::Settings(_))));
    screen.close_overlay();

    let output = "start\n".to_owned() + &"long output\n".repeat(300) + "final line";
    screen
        .transcript
        .start_tool("first", "run_command", "print report");
    screen
        .transcript
        .finish_tool("first", "run_command", false, output.clone(), None, 1);
    screen.transcript.start_tool("second", "read_file", "x.txt");
    screen
        .transcript
        .finish_tool("second", "read_file", false, "1: contents", None, 1);
    {
        let mut guard = slot.lock().await;
        let history = &mut guard.as_mut().unwrap().history;
        history.push(crate::llm::Message::tool_result(
            "first",
            output.clone(),
            false,
        ));
        history.push(crate::llm::Message::tool_result(
            "second",
            "1: contents",
            false,
        ));
    }
    run_command(
        "last 2",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert!(matches!(&screen.overlay, Some(Overlay::Output(view)) if view.raw() == output));
    screen.close_overlay();
    let mut term = Terminal::new(TestBackend::new(70, 20)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let frame = frame_rows(&term).join("\n");
    assert!(!frame.contains("final line"), "{frame}");

    screen.current_task = 32;
    screen.last_task = Some("inspect a config".into());
    screen.show_task_result(crate::agent::tui::transcript::TaskStatus::Completed, None);
    run_command(
        "task 32",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert!(matches!(screen.overlay, Some(Overlay::Receipt(panel)) if panel.id == 32));
    screen.close_overlay();

    // `/new` clears the transcript and repoints autosave
    run_command(
        "new demo",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert_eq!(
        sess.session_name, "demo",
        "session switched for later saves"
    );
    assert!(screen.last_task.is_none());
    let text = screen_text(&screen);
    assert!(text.contains("new session -> demo"), "new view:\n{text}");

    // compact takes the agent out and finishes in the background
    run_command(
        "compact",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert!(screen.busy);
    let Some(BackgroundEvent::Compacted(Some(Ok(note)))) = bg_rx.recv().await else {
        panic!("the compact command did not finish successfully");
    };
    assert!(note.contains("already within budget"), "{note}");
    assert!(
        slot.lock().await.is_some(),
        "the next task can use the agent"
    );
}

#[test]
fn rename_repoints_autosave_and_keeps_the_old_file() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
        if let Some(a) = slot.lock().await.as_mut() {
            a.history.push(crate::llm::Message::user("hello"));
        }
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: "old-name".to_string(),
            config_file: None,
            jobs: None,
        };
        let mut screen = test_screen();
        let perm = crate::tools::Permission::default();
        let allows = SessionAllows::default();
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();
        let new_name = format!("rename-test-{}", std::process::id());

        run_command(
            &format!("rename {new_name}"),
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert_eq!(sess.session_name, new_name);
        assert_eq!(screen.session_name, new_name);
        let text = screen_text(&screen);
        assert!(text.contains("auto-save now targets"), "{text}");
        assert!(
            crate::agent::session::load(&new_name).is_ok(),
            "conversation snapshot written"
        );
        let _ = crate::agent::session::delete(&new_name);

        run_command(
            "rename ",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(
            screen_text(&screen).contains("current session:"),
            "bare /rename explains the current name"
        );
    });
}

#[test]
fn ui_choices_are_persisted_to_the_config_file() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let dir = std::env::temp_dir().join(format!("kazi-tui-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# keep\n[providers.a]\ntype = \"openai\"\nmodel = \"m\"\n",
        )
        .unwrap();

        let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: "sess".to_string(),
            config_file: Some(path.clone()),
            jobs: None,
        };
        let mut screen = test_screen();
        let perm = crate::tools::Permission::default();
        let allows = SessionAllows::default();
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

        for cmd in ["theme nord", "details on"] {
            run_command(cmd, &mut screen, &slot, &mut sess, &allows, &perm, &bg_tx).await;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep"), "comments survive:\n{text}");
        assert!(text.contains("theme = \"nord\""), "{text}");
        assert!(text.contains("details = true"), "{text}");
        let parsed: crate::config::Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.ui.theme.as_deref(), Some("nord"));
        assert_eq!(parsed.ui.details, Some(true));
        assert!(
            screen_text(&screen).contains(" · saved"),
            "the notice tells the user it stuck: {}",
            screen_text(&screen)
        );

        // a session with no config file never claims to have saved
        sess.config_file = None;
        run_command(
            "theme light",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(!screen_text(&screen).contains("theme -> light · saved"));
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn sidebar_shows_on_wide_screens_and_toggles_cleanly() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let dir = std::env::temp_dir().join(format!("kazi-tui-sb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[providers.a]\ntype = \"openai\"\nmodel = \"m\"\n").unwrap();

        let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: "sess".to_string(),
            config_file: Some(path.clone()),
            jobs: None,
        };
        let perm = crate::tools::Permission::default();
        let allows = SessionAllows::default();
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

        let mut s = test_screen();
        s.todos = vec![
            ("inspect repo".into(), "completed".into()),
            ("redesign ui".into(), "in_progress".into()),
        ];
        s.transcript
            .start_tool("w1", "apply_patch", "src/agent/tui.rs");
        s.transcript.finish_tool(
            "w1",
            "apply_patch",
            false,
            "patched",
            Some("@@ -1 +1 @@\n-old\n+new".into()),
            20,
        );

        // Narrow screen (80 cols): sidebar collapses automatically
        let mut narrow = Terminal::new(TestBackend::new(80, 24)).unwrap();
        narrow.draw(|f| s.draw(f)).unwrap();
        let narrow_text = frame_rows(&narrow).join("\n");
        assert!(!narrow_text.contains("workspace"), "{narrow_text}");

        // A populated sidebar shows file edits on a wide screen.
        let mut wide = Terminal::new(TestBackend::new(140, 34)).unwrap();
        wide.draw(|f| s.draw(f)).unwrap();
        let wide_text = frame_rows(&wide).join("\n");
        assert!(wide_text.contains("workspace"), "{wide_text}");
        assert_eq!(wide_text.matches("plan 1/2").count(), 1, "{wide_text}");
        assert!(wide_text.contains("Changes (1)"), "{wide_text}");
        assert!(wide_text.contains("src/agent/tui.rs"), "{wide_text}");

        // `/sidebar off` hides it and persists `[ui] sidebar = false`
        run_command(
            "sidebar off",
            &mut s,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(!s.sidebar);
        wide.draw(|f| s.draw(f)).unwrap();
        let hidden_text = frame_rows(&wide).join("\n");
        assert!(!hidden_text.contains("workspace"), "{hidden_text}");

        let saved = std::fs::read_to_string(&path).unwrap();
        let parsed: crate::config::Config = toml::from_str(&saved).unwrap();
        assert_eq!(parsed.ui.sidebar, Some(false));
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[tokio::test]
async fn init_runs_as_a_task_and_respects_existing_conventions() {
    let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
    let mut sess = SessionState {
        cfg: crate::config::Config::default(),
        provider: None,
        model: None,
        session_name: "sess".to_string(),
        config_file: None,
        jobs: None,
    };
    let perm = crate::tools::Permission::default();
    let allows = SessionAllows::default();
    let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

    let dir = std::env::temp_dir().join(format!(
        "kazi-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut screen = test_screen();
    screen.cwd = dir.display().to_string();

    let follow = run_command(
        "init",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await
    .expect("/init yields a task");
    assert!(follow.contains("KAZI.md"), "{follow}");

    std::fs::write(dir.join("KAZI.md"), "# conventions").unwrap();
    let blocked = run_command(
        "init",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert!(blocked.is_none(), "existing KAZI.md must not be replaced");
    assert!(screen_text(&screen).contains("already exists"));

    let forced = run_command(
        "init force",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &bg_tx,
    )
    .await;
    assert!(forced.is_some(), "force regenerates");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn undo_counts_tasks_and_rejects_junk() {
    let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
    let mut sess = SessionState {
        cfg: crate::config::Config::default(),
        provider: None,
        model: None,
        session_name: "sess".to_string(),
        config_file: None,
        jobs: None,
    };
    let mut screen = test_screen();
    let perm = crate::tools::Permission::default();
    let allows = SessionAllows::default();
    let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();
    for cmd in ["undo 2", "undo"] {
        run_command(cmd, &mut screen, &slot, &mut sess, &allows, &perm, &bg_tx).await;
        assert!(screen_text(&screen).contains("nothing to undo"), "{cmd}");
    }
    for cmd in ["undo 0", "undo x", "undo -1"] {
        run_command(cmd, &mut screen, &slot, &mut sess, &allows, &perm, &bg_tx).await;
        assert!(
            screen_text(&screen).contains("usage: /undo"),
            "{cmd} must show usage"
        );
    }
}

#[test]
fn retry_returns_the_last_task() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: "sess".to_string(),
            config_file: None,
            jobs: None,
        };
        let mut screen = test_screen();
        screen.last_task = Some("fix the test".into());
        let perm = crate::tools::Permission::default();
        let allows = SessionAllows::default();
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();
        let follow = run_command(
            "retry",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert_eq!(follow.as_deref(), Some("fix the test"));
    });
}

#[tokio::test]
async fn retry_reviews_partial_work_and_keeps_the_draft() {
    let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
    let mut screen = test_screen();
    super::snapshots::snap_interrupted(&mut screen);
    screen.input.set_text("my draft".into());
    let mut session = SessionState {
        cfg: Default::default(),
        provider: None,
        model: None,
        session_name: "retry".into(),
        config_file: None,
        jobs: None,
    };
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let follow = run_command(
        "retry",
        &mut screen,
        &slot,
        &mut session,
        &SessionAllows::default(),
        &crate::tools::Permission::default(),
        &sender,
    )
    .await;
    assert!(follow.is_none());
    assert!(matches!(screen.overlay, Some(Overlay::Receipt(panel)) if panel.id == 4));
    assert_eq!(screen.input.text, "my draft");
}

#[tokio::test]
async fn switch_and_retry_uses_the_failed_goal_only_after_a_successful_switch() {
    use super::super::model_switch::apply_selection;
    let slot = tokio::sync::Mutex::new(Some(stub_agent()));
    let mut screen = test_screen();
    super::snapshots::snap_models(&mut screen);
    screen.input.set_text("draft".into());
    screen.queued.push_back("follow-up".into());
    screen.queue_paused = true;
    let previous = screen.provider_model.clone();
    let mut session = SessionState {
        cfg: toml::from_str(
            "[providers.magpie]\ntype = 'openai'\nbase_url = 'http://127.0.0.1:1'\nno_auth = true",
        )
        .unwrap(),
        provider: Some("magpie".into()),
        model: Some(previous.clone()),
        session_name: "retry".into(),
        config_file: None,
        jobs: None,
    };
    let chosen = "magpie/auto/deepseek-v4.1-flash";
    let stale = apply_selection(
        &mut screen,
        &slot,
        &mut session,
        Some(1),
        chosen.into(),
        Some(2),
    )
    .await;
    assert!(stale.is_none());
    assert_eq!(screen.provider_model, previous);
    let cfg = std::mem::take(&mut session.cfg);
    let failed = apply_selection(
        &mut screen,
        &slot,
        &mut session,
        Some(1),
        chosen.into(),
        Some(1),
    )
    .await;
    assert!(failed.is_none());
    assert!(matches!(screen.overlay, Some(Overlay::Picker(_))));
    assert_eq!(screen.provider_model, previous);
    session.cfg = cfg;
    let task = apply_selection(
        &mut screen,
        &slot,
        &mut session,
        Some(1),
        chosen.into(),
        Some(1),
    )
    .await;
    assert_eq!(task.as_deref(), Some("你好"));
    assert_eq!(screen.active_model_id().as_deref(), Some(chosen));
    assert!(screen.overlay.is_none());
    assert_eq!(screen.input.text, "draft");
    assert!(screen.queue_paused);
    assert_eq!(screen.queued[0], "follow-up");
}
