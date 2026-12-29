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
    assert_eq!(s.input.text, "/help ", "ready for a command name");

    s.input.set_text("/pro".into());
    assert!(s.complete_command_input());
    assert_eq!(s.input.text, "/provider ", "argument commands get a space");

    s.input.set_text("/co".into());
    assert!(s.complete_command_input());
    assert_eq!(s.input.text, "/compact ", "Tab inserts the highlighted row");

    s.input.set_text("plain task".into());
    assert!(!s.complete_command_input());
}

#[test]
fn command_selection_only_submits_views() {
    let mut s = test_screen();
    s.input.set_text("/save".into());
    assert!(!s.accept_suggestion());
    assert_eq!(s.input.submit().as_deref(), Some("/save"));
    for (prefix, verb) in [
        ("/res", "/resume"),
        ("/mo", "/model"),
        ("/sta", "/status"),
        ("/per", "/permission"),
        ("/br", "/branch"),
        ("/out", "/output"),
        ("/th", "/theme"),
        ("/ren", "/rename"),
    ] {
        s.input.set_text(prefix.into());
        assert!(!s.accept_suggestion(), "{prefix}");
        assert_eq!(s.input.submit().as_deref(), Some(verb));
    }
    for prefix in [
        "/cl", "/exi", "/qu", "/ret", "/yo", "/ne", "/ini", "/com", "/cop", "/exp", "/sa", "/det",
        "/si",
    ] {
        s.input.set_text(prefix.into());
        assert!(s.accept_suggestion(), "{prefix} must only insert");
        assert!(
            !s.accept_suggestion(),
            "a second Enter submits the full verb"
        );
    }
    assert!(!crate::agent::tui::commands::runs_on_selection(
        "/project-action"
    ));
    s.input.set_text("/re".into());
    s.move_command_sel(1);
    assert!(s.complete_command_input());
    assert_eq!(s.input.text, "/resume ");
}

#[test]
fn command_argument_tab_completion() {
    let cfg: crate::config::Config =
        toml::from_str("[providers.deepseek]\ntype = \"openai\"\nmodel = \"deepseek-chat\"")
            .unwrap();
    let mut s = test_screen();
    // `re` is ambiguous now (read-only | review): Tab offers the choices
    s.input.set_text("/permission re".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.argument_menu().unwrap().choices, ["read-only", "review"]);
    assert_eq!(s.input.text, "/permission re");
    s.complete_argument(&cfg, None, None);
    assert!(s.accept_suggestion());
    assert_eq!(s.input.text, "/permission review ");
    assert!(s.transcript.is_empty());
    // one more letter decides
    s.input.set_text("/permission rea".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.input.text, "/permission read-only ");

    let mut cfg = cfg;
    cfg.record_model_info(
        "deepseek",
        vec![crate::llm::ModelInfo {
            id: "deepseek-chat".into(),
            levels: vec!["none".into(), "max".into()],
            max_output_tokens: None,
        }],
    );
    s.model_provider = Some("deepseek".into());
    s.provider_model = "deepseek-chat".into();
    s.input.set_text("/effort ma".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.input.text, "/effort max ");

    s.input.set_text("/theme so".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.input.text, "/theme solarized ");

    s.input.set_text("/provider de".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.input.text, "/provider deepseek ");
    s.input
        .set_text("/model delegate deepseek/deepseek-chat fa".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.input.text, "/model delegate deepseek/deepseek-chat fa");

    // no shared extension beyond `o`: the next Tab lists the candidates
    s.input.set_text("/yolo ".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.input.text, "/yolo o");
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.argument_menu().unwrap().choices.len(), 2);

    // unknown argument stays untouched
    s.input.set_text("/permission bogus".into());
    s.complete_argument(&cfg, None, None);
    assert_eq!(s.input.text, "/permission bogus");
    s.input.clear();
    s.correct_argument(&cfg, "sidebar", "hidde");
    assert_eq!(s.input.text, "/sidebar hidde");
    assert_eq!(
        s.argument_menu().unwrap().choices,
        ["hide", "off", "on", "show"]
    );
    assert!(s.accept_suggestion());
    assert_eq!(s.input.text, "/sidebar hide ");
    assert!(s.transcript.is_empty());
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
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        let text = frame_rows(&terminal).join("\n");
        assert!(text.contains("1. first task"), "{text}");
        assert!(text.contains("2. second task"), "{text}");
        assert!(
            text.lines()
                .any(|line| line.contains("Queue (2)") && line.contains("Paused")),
            "{text}"
        );
        screen.close_overlay();
        assert!(screen.transcript.is_empty());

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
        assert_eq!(screen.queued[0].text, "second task");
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
        assert_eq!(screen.queued[0].text, "second task");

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
            if cmd == "plan" {
                assert!(matches!(screen.overlay, Some(Overlay::Work(_))));
                screen.work_key(ratatui::crossterm::event::KeyCode::Enter.into(), 1);
            }
            let Some(Overlay::Output(view)) = screen.overlay.take() else {
                panic!("{cmd}")
            };
            let text = view.raw();
            assert!(text.contains(needle), "{cmd}: {text}");
            if cmd == "plan" {
                assert!(text.contains("[x] write the test"));
                screen.close_overlay();
                assert!(matches!(screen.overlay, Some(Overlay::Work(_))));
                screen.close_overlay();
            }
        }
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
async fn reading_reports_and_retrying_an_empty_save_preserve_the_editor() {
    let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
    let mut screen = test_screen();
    screen.session_name = format!("empty-retry-{}", std::process::id());
    let mut sess = SessionState {
        cfg: Default::default(),
        provider: None,
        model: None,
        session_name: screen.session_name.clone(),
        config_file: None,
        jobs: None,
    };
    let perm = crate::tools::Permission::default();
    let allows = SessionAllows::default();
    let (sender, _) = tokio::sync::mpsc::unbounded_channel();
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    screen
        .todos
        .push(("Inspect test failures".into(), "in_progress".into()));
    screen.input.set_text("a draft 文本".into());
    screen.input.left();
    let cursor = screen.input.cursor;
    for index in 0..50 {
        screen.transcript.push_assistant(format!("answer {index}"));
    }
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    screen.scroll_up(15);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let original = screen_text(&screen);
    let anchor = screen.reading.get().unwrap();
    assert_eq!(
        anchor.entry,
        (99 - 15 - usize::from(screen.body_area.get().height)).div_ceil(2)
    );
    for command in ["status", "context", "plan", "usage", "usage models", "cost"] {
        run_command(
            command,
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &sender,
        )
        .await;
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        if command == "plan" {
            assert!(matches!(screen.overlay, Some(Overlay::Work(_))));
            screen.work_key(ratatui::crossterm::event::KeyCode::Enter.into(), 1);
        }
        let Some(Overlay::Output(view)) = &mut screen.overlay else {
            panic!("{command}");
        };
        view.scroll_page(1);
        assert!(!view.raw().is_empty());
        screen.close_overlay();
        if command == "plan" {
            assert!(matches!(screen.overlay, Some(Overlay::Work(_))));
            screen.close_overlay();
        }
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        assert_eq!(screen.input.text, "a draft 文本");
        assert_eq!(screen.input.cursor, cursor);
        let restored = screen.reading.get().unwrap();
        assert_eq!(
            (restored.entry, restored.offset),
            (anchor.entry, anchor.offset)
        );
        assert_eq!(screen_text(&screen), original);
    }
    run_command(
        "save",
        &mut screen,
        &slot,
        &mut sess,
        &allows,
        &perm,
        &sender,
    )
    .await;
    assert_eq!(screen.feedback_text(), Some("Nothing to save yet"));
    assert!(crate::agent::session::load(&screen.session_name).is_err());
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
        "tasks context",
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
        if cmd == "resume" {
            // The list loads independently of the later compaction task.
            assert!(matches!(
                bg_rx.recv().await,
                Some(BackgroundEvent::SessionsReady(..))
            ));
        }
        if cmd == "tasks context" {
            assert!(matches!(screen.overlay.take(), Some(Overlay::Tasks(_))));
            assert_eq!(screen_text(&screen), before);
        }
        if matches!(cmd, "queue" | "plan") {
            assert_eq!(
                screen.feedback_text(),
                Some(if cmd == "queue" {
                    "No follow-ups queued"
                } else {
                    "No plan yet"
                })
            );
            assert_eq!(screen_text(&screen), before);
        }
        if matches!(cmd, "status" | "context" | "usage") {
            if cmd == "plan" {
                assert!(matches!(screen.overlay, Some(Overlay::Work(_))));
                screen.work_key(ratatui::crossterm::event::KeyCode::Enter.into(), 1);
            }
            let Some(Overlay::Output(view)) = screen.overlay.take() else {
                panic!("{cmd}")
            };
            assert!(!view.raw().is_empty());
            assert_eq!(screen_text(&screen), before);
        }
        let mode = match cmd {
            "permission" => {
                assert!(matches!(screen.overlay.take(), Some(Overlay::Settings(_))));
                assert_eq!(perm.get(), PermissionMode::Edit);
                None
            }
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
    assert!(text.contains("no tool output"), "last:\n{text}");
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
    assert!(matches!(&screen.overlay, Some(Overlay::Receipt(panel)) if panel.id == 32));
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
    assert!(screen.transcript.is_empty());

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
fn branch_command_switches_to_a_copy_and_clears_session_approvals() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
        let source = format!("branch-cmd-{}", std::process::id());
        if let Some(agent) = slot.lock().await.as_mut() {
            agent
                .history
                .push(crate::llm::Message::user("branch this history"));
        }
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: source.clone(),
            config_file: None,
            jobs: None,
        };
        let mut screen = test_screen();
        screen.session_name = source.clone();
        let perm = crate::tools::Permission::default();
        let allows = SessionAllows::default();
        allows.lock().unwrap().push("cargo test".into());
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

        run_command(
            "branch",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(matches!(screen.overlay, Some(Overlay::Branch(_))));
        assert_eq!(sess.session_name, source);
        assert!(!allows.lock().unwrap().is_empty());
        let mut editor =
            crate::agent::tui::overlay::Editor::new(crate::agent::tui::overlay::Field::Branch);
        editor.paste(&format!("{source}-copy"));
        screen.push_overlay(Overlay::Edit(editor));
        screen.submit_edit(&slot, &mut sess, &allows).await.unwrap();
        assert_ne!(sess.session_name, source);
        assert_eq!(screen.session_name, sess.session_name);
        assert!(
            allows.lock().unwrap().is_empty(),
            "a new branch starts with no session approvals"
        );
        let copy = crate::agent::session::load(&sess.session_name).unwrap();
        assert!(copy.messages[0].text().contains("branch this history"));
        let info = crate::agent::session::branch_info(&sess.session_name).unwrap();
        assert_eq!(info.parent, source);
        assert_eq!(info.parent_messages, 1);
        let original = crate::agent::session::load(&source).unwrap();
        assert_eq!(original.messages.len(), 1, "source history is untouched");

        let _ = crate::agent::session::delete(&source);
        let _ = crate::agent::session::delete(&sess.session_name);
    });
}

#[test]
fn history_branch_moves_first_question_to_draft_and_keeps_source() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let slot = Arc::new(tokio::sync::Mutex::new(Some(stub_agent())));
        let source = format!("branch-point-{}", std::process::id());
        if let Some(agent) = slot.lock().await.as_mut() {
            agent
                .history
                .push(crate::llm::Message::user("branch this history"));
        }
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: source.clone(),
            config_file: None,
            jobs: None,
        };
        let mut screen = test_screen();
        screen.session_name = source.clone();
        let allows = SessionAllows::default();
        allows.lock().unwrap().push("cargo test".into());
        screen
            .save_now(slot.lock().await.as_ref().unwrap())
            .unwrap();
        screen.choose_branch_point(&source);
        let Some(Overlay::Branch(panel)) = &mut screen.overlay else {
            panic!("missing branch selector")
        };
        assert_eq!(panel.before(), None);
        panel.step(-1);
        screen
            .create_history_branch(&slot, &mut sess, &allows, None)
            .await
            .unwrap();
        assert!(screen.overlay.is_none());
        assert_eq!(screen.input.text, "branch this history");
        assert_eq!(slot.lock().await.as_ref().unwrap().history.msgs_len(), 0);
        assert_ne!(sess.session_name, source);
        assert_eq!(screen.session_name, sess.session_name);
        assert!(
            allows.lock().unwrap().is_empty(),
            "a new branch starts with no session approvals"
        );
        let copy = crate::agent::session::load(&sess.session_name).unwrap();
        assert!(copy.messages.is_empty());
        let info = crate::agent::session::branch_info(&sess.session_name).unwrap();
        assert_eq!(info.parent, source);
        assert_eq!(info.parent_messages, 0);
        let original = crate::agent::session::load(&source).unwrap();
        assert_eq!(original.messages.len(), 1, "source history is untouched");

        let _ = crate::agent::session::delete(&source);
        let _ = crate::agent::session::delete(&sess.session_name);
    });
}

#[test]
fn rename_preserves_identity_and_has_only_one_file() {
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
        sess.session_name = format!("immutable-{}", std::process::id());
        screen.session_name = sess.session_name.clone();
        let id = sess.session_name.clone();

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
        assert_eq!(sess.session_name, id);
        assert_eq!(screen.session_name, id);
        assert_eq!(
            screen.feedback_text(),
            Some(format!("Renamed to {new_name}").as_str())
        );
        assert!(!screen_text(&screen).contains(".json"));
        assert!(
            crate::agent::session::load(&id).unwrap().meta.title == Some(new_name.clone())
                && crate::agent::session::load(&new_name).is_err(),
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
        assert!(matches!(screen.overlay, Some(Overlay::Edit(_))));
        assert!(screen.input.text.is_empty());
        assert_eq!(screen.session_name, id);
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
        assert!(screen.transcript.is_empty());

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
        assert!(screen.transcript.is_empty());
        sess.config_file = Some(dir.clone());
        run_command(
            "sidebar hide",
            &mut screen,
            &slot,
            &mut sess,
            &allows,
            &perm,
            &bg_tx,
        )
        .await;
        assert!(!screen.sidebar);
        assert!(screen_text(&screen).contains("Could not save sidebar"));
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

        // New sessions stay in one column, even if a task touched files.
        assert!(!s.sidebar);
        let mut initial = Terminal::new(TestBackend::new(140, 34)).unwrap();
        initial.draw(|f| test_screen().draw(f)).unwrap();
        assert!(!frame_rows(&initial).join("\n").contains("Workspace"));
        initial.draw(|f| s.draw(f)).unwrap();
        assert!(!frame_rows(&initial).join("\n").contains("Workspace"));
        s.sidebar = true;
        initial.draw(|f| s.draw(f)).unwrap();
        assert!(frame_rows(&initial).join("\n").contains("Workspace"));
        // Narrow screen (80 cols): sidebar collapses automatically
        let mut narrow = Terminal::new(TestBackend::new(80, 24)).unwrap();
        narrow.draw(|f| s.draw(f)).unwrap();
        let narrow_text = frame_rows(&narrow).join("\n");
        assert!(!narrow_text.contains("Workspace"), "{narrow_text}");

        // A populated sidebar shows file edits on a wide screen.
        let mut wide = Terminal::new(TestBackend::new(140, 34)).unwrap();
        wide.draw(|f| s.draw(f)).unwrap();
        let wide_text = frame_rows(&wide).join("\n");
        assert!(wide_text.contains("Workspace"), "{wide_text}");
        assert_eq!(wide_text.matches("1 / 2").count(), 1, "{wide_text}");
        assert!(
            wide_text.contains("Changes") && wide_text.contains("1 file"),
            "{wide_text}"
        );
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
        assert!(!hidden_text.contains("Workspace"), "{hidden_text}");

        let saved = std::fs::read_to_string(&path).unwrap();
        let parsed: crate::config::Config = toml::from_str(&saved).unwrap();
        assert_eq!(parsed.ui.sidebar, Some(false));
        for command in ["sidebar show", "sidebar hide", "sidebar"] {
            run_command(command, &mut s, &slot, &mut sess, &allows, &perm, &bg_tx).await;
        }
        assert!(s.sidebar);
        assert_eq!(s.transcript.len(), 1);
        assert!(s.transcript.search("sidebar").is_empty());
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
        for (cmd, expected) in [
            ("retry bad-option", ""),
            ("retry edit", "fix the test"),
            ("retry edit", "new draft"),
        ] {
            let follow =
                run_command(cmd, &mut screen, &slot, &mut sess, &allows, &perm, &bg_tx).await;
            assert!(follow.is_none());
            assert_eq!(screen.input.text, expected);
            if !expected.is_empty() {
                screen.input.set_text("new draft".to_string());
            }
        }
    });
}

#[tokio::test]
async fn retry_text_directly_or_edit_without_losing_a_draft() {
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
    for cmd in ["retry", "retry edit"] {
        let follow = run_command(
            cmd,
            &mut screen,
            &slot,
            &mut session,
            &SessionAllows::default(),
            &crate::tools::Permission::default(),
            &sender,
        )
        .await;
        assert!(screen.overlay.is_none());
        if cmd == "retry" {
            assert_eq!(follow.as_deref(), Some("Check the test results"));
        } else {
            assert!(follow.is_none());
            assert_eq!(screen.input.text, "Check the test results");
            assert!(screen.input.restore_draft());
        }
        assert_eq!(screen.input.text, "my draft");
    }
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
    assert_eq!(screen.queued[0].text, "follow-up");
}

#[tokio::test]
async fn cross_launch_undo_requires_visible_preview_and_rechecks_file() {
    use crate::tools::checkpoint::Checkpointing;
    let dir = std::env::temp_dir().join(format!("kazi-undo-review-{}", std::process::id()));
    let path = dir.join("release.txt");
    std::fs::create_dir_all(&dir).unwrap();
    let store = dir.join("checkpoints");
    let first = Checkpointing::new(store.clone());
    first.identify("release");
    first.open_task_epoch("prepare notes", 0, 0);
    first.snapshot(&path);
    std::fs::write(&path, "draft").unwrap();
    let mut agent = stub_agent();
    let second = Arc::new(Checkpointing::new(store));
    second.identify("billing");
    agent.ctx.checkpointing = Some(second);
    let mut screen = test_screen();
    screen.session_name = "billing".into();
    let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
    let mut sess = SessionState {
        cfg: Default::default(),
        provider: None,
        model: None,
        session_name: screen.session_name.clone(),
        config_file: None,
        jobs: None,
    };
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    run_command(
        "undo",
        &mut screen,
        &slot,
        &mut sess,
        &Default::default(),
        &Default::default(),
        &tx,
    )
    .await;
    assert!(screen.overlay.is_none());
    for i in 0..2 {
        run_command(
            "undo --all",
            &mut screen,
            &slot,
            &mut sess,
            &SessionAllows::default(),
            &crate::tools::Permission::default(),
            &tx,
        )
        .await;
        let guard = slot.lock().await;
        let agent = guard.as_ref().unwrap();
        screen.apply_file_restore(agent);
        assert!(path.exists());
        term.draw(|f| screen.draw(f)).unwrap();
        let page = frame_rows(&term).join("\n");
        assert!(
            page.contains("Other chat")
                && page.contains("Previous run")
                && page.contains("release.txt"),
            "{page}"
        );
        if i == 0 {
            std::fs::write(&path, "edited").unwrap();
        }
        screen.apply_file_restore(agent);
        if i == 0 {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited");
        }
    }
    assert!(!path.exists());
    assert_eq!(screen.session_name, "billing");
    std::fs::remove_dir_all(dir).unwrap();
}
