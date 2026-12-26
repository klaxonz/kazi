use ratatui::backend::{Backend, TestBackend};
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use ratatui::Terminal;
use unicode_width::UnicodeWidthStr;

use super::{frame_rows, screen_text, test_screen};
use crate::agent::tui::approval::PendingApproval;
use crate::agent::tui::composer::ComposerAction;
use crate::agent::tui::overlay::{self, Help, Overlay, Palette, Picker, Search, Sessions};
use crate::agent::tui::render::short_model;
use crate::agent::tui::runtime::{handle_browse, handle_work_area_escape};
use crate::agent::tui::theme::{Theme, ThemeName};
use crate::agent::tui::transcript::{Level, TaskStatus};
use crate::agent::tui::{next_ask_id, AgentEvent, ApprovalAsk, AskOrigin};
use crate::tools::PermissionMode;

#[test]
fn session_usage_totals_accumulate_and_reset() {
    let mut s = test_screen();
    assert!(s.usage_report().contains("0 finished task(s)"));
    s.tokens_in = 100;
    s.tokens_out = 20;
    s.finish_task_usage();
    assert_eq!((s.total_in, s.total_out, s.tasks_done), (100, 20, 1));
    assert_eq!((s.tokens_in, s.tokens_out), (0, 0), "per-task reset");
    s.tokens_in = 5;
    s.tokens_out = 7;
    s.finish_task_usage();
    let report = s.usage_report();
    assert!(
        report.contains("105") && report.contains("27") && report.contains("2 finished"),
        "{report}"
    );
}

#[test]
fn finishing_a_task_freezes_speed_and_cache_rate() {
    let mut s = test_screen();
    // 500 out-tokens over 2.5s of LLM time → 200 tok/s
    s.tokens_in = 1_000;
    s.tokens_out = 500;
    s.cache_read = 900;
    s.prompt_total = 1_000;
    s.llm_ms = 2_500;
    s.finish_task_usage();
    assert_eq!(s.last_toks, Some(200));
    assert_eq!(s.last_cache_pct, Some(90));
    assert_eq!(
        (s.total_cache, s.total_prompt),
        (900, 1_000),
        "session cache totals accumulate"
    );
    let report = s.usage_report();
    assert!(
        report.contains("cache read 900 (90% of prompt)"),
        "{report}"
    );
    assert!(report.contains("≈ 200 tok/s"), "{report}");
    // an uncached task claims no rate at all
    let mut s = test_screen();
    s.tokens_out = 10;
    s.llm_ms = 100;
    s.finish_task_usage();
    assert_eq!(s.last_cache_pct, None);
    assert!(!s.usage_report().contains("缓存"), "no cache, no rate line");
}

#[test]
fn ghost_completion_hints_unique_commands() {
    let mut s = test_screen();
    s.input.set_text("/he".into());
    assert_eq!(s.ghost_completion().as_deref(), Some("lp"));
    s.input.set_text("/co".into());
    assert!(
        s.ghost_completion().is_none(),
        "ambiguous prefix stars no ghost"
    );
    s.input.set_text("plain task".into());
    assert!(s.ghost_completion().is_none());
    s.input.set_text("/help".into());
    assert!(s.ghost_completion().is_none(), "already complete");

    s.input.set_text("/he".into());
    let mut term = Terminal::new(TestBackend::new(60, 10)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(
        text.contains("/help"),
        "ghost completes the name on screen:\n{text}"
    );
}

#[test]
fn f3_walks_the_remembered_search_hits() {
    let mut s = test_screen();
    s.push_notice(Level::Info, "alpha needle");
    s.push_notice(Level::Info, "beta");
    s.push_notice(Level::Info, "needle again");
    let hits = s.transcript.search("needle");
    assert_eq!(hits.len(), 2);
    s.search = Search {
        query: "needle".into(),
        hits,
        cursor: 0,
    };
    assert_eq!(s.step_search(1), Some(2));
    assert_eq!(s.step_search(1), Some(0), "wraps to the first hit");
    assert_eq!(s.step_search(-1), Some(2), "backwards wraps");
    assert!(test_screen().step_search(1).is_none(), "no search yet");
}

#[test]
fn search_highlight_paints_the_jumped_entry() {
    let theme = Theme::default();
    let mut s = test_screen();
    s.push_notice(Level::Info, "needle lives here");
    s.highlight.set(Some(0));
    let mut term = Terminal::new(TestBackend::new(60, 12)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let painted = (0..buf.area.height).any(|y| {
        (0..buf.area.width).any(|x| {
            let cell = &buf[(x, y)];
            cell.bg == theme.sel_bg && cell.fg == theme.sel_fg
        })
    });
    assert!(painted, "the selected entry gets the selection colours");
}

#[test]
fn mouse_click_selects_an_overlay_row() {
    let mut s = test_screen();
    let mut picker = Picker::models(
        1,
        vec!["a/one".into(), "a/two".into(), "a/three".into()],
        Some("a/one"),
        &[],
    );
    picker.toggle_catalog();
    s.overlay = Some(Overlay::Picker(picker));
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let hit = s.overlay_hit.get().expect("list hit map");
    assert!(hit.shown >= 3);
    assert!(s.overlay_click(Position::new(hit.area.x, hit.area.y + 2)));
    match s.overlay.as_ref().unwrap() {
        Overlay::Picker(p) => assert_eq!(p.cursor, 2),
        other => panic!("unexpected overlay: {other:?}"),
    }
    // a click outside the list rows is ignored
    assert!(!s.overlay_click(Position::new(hit.area.x, 0)));
    let mut tiny = Terminal::new(TestBackend::new(10, 3)).unwrap();
    tiny.draw(|frame| s.draw(frame)).unwrap();
    assert!(!s.overlay_click(Position::new(hit.area.x, hit.area.y)));
    assert!(s.body_area.get().is_empty());
}

#[test]
fn diff_card_and_overlay_show_the_patch() {
    let mut s = test_screen();
    s.transcript.start_tool("d1", "apply_patch", "src/x.rs");
    s.transcript.finish_tool(
        "d1",
        "apply_patch",
        false,
        "patched",
        Some("@@ -1 +1 @@\n-old\n+new".into()),
        4,
    );
    let (name, summary, diff) = s.transcript.diff_card(1).expect("diff card");
    assert_eq!(name, "apply_patch");
    assert_eq!(summary, "src/x.rs");
    assert!(diff.contains("+new"));
    assert!(s.transcript.diff_card(2).is_none());

    s.overlay = Some(Overlay::Diff(overlay::DiffView::new(
        "apply_patch src/x.rs",
        diff,
    )));
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(text.contains("diff · apply_patch"), "{text}");
    assert!(text.contains("+new"), "{text}");
}

#[test]
fn events_build_markdown_and_tool_cards() {
    let mut s = test_screen();
    s.consume(AgentEvent::TextDelta {
        text: "looking **now**".into(),
    });
    s.consume(AgentEvent::ToolStart {
        id: "t1".into(),
        name: "read_file".into(),
        summary: "src/main.rs".into(),
    });
    s.consume(AgentEvent::ToolEnd {
        id: "t1".into(),
        name: "read_file".into(),
        is_error: false,
        preview: "1: fn main() {}".into(),
        output: "1: fn main() {}".into(),
        diff: None,
        elapsed_ms: 30,
    });
    s.consume(AgentEvent::TodosUpdated {
        items: vec![("do it".into(), "in_progress".into())],
    });
    let text = screen_text(&s);
    assert!(text.contains("looking **now**"));
    let mut term = Terminal::new(TestBackend::new(70, 20)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let frame = frame_rows(&term).join("\n");
    assert!(frame.contains("Read src/main.rs"), "{frame}");
    assert_eq!(s.todos.len(), 1);
    assert!(!s.busy);
}

#[test]
fn live_fetch_events_render_the_supplied_result_preview() {
    let mut screen = test_screen();
    for (id, title) in [("a", "First page"), ("b", "Second page")] {
        screen.consume(AgentEvent::ToolStart {
            id: id.into(),
            name: "fetch_url".into(),
            summary: format!("https://example.test/{id}"),
        });
        screen.consume(AgentEvent::ToolEnd {
            id: id.into(),
            name: "fetch_url".into(),
            is_error: false,
            preview: title.into(),
            output: format!(r#"{{"title":"{title}","body":"full response"}}"#),
            diff: None,
            elapsed_ms: 120,
        });
    }
    assert!(screen.transcript.toggle_group(0));
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let text = frame_rows(&terminal).join("\n");
    assert!(text.contains("First page"), "{text}");
    assert!(text.contains("Second page"), "{text}");
    assert!(!text.contains("full response"), "{text}");
}

#[test]
fn empty_composer_has_a_placeholder_and_an_empty_editable_draft() {
    let s = test_screen();
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(
        rows[17].starts_with('╭') && rows[17].ends_with('╮'),
        "{rows:?}"
    );
    assert!(rows[18].contains("❯  Ask about this project"));
    assert!(rows[19].contains("/ commands") && rows[19].contains("@ file"));
    assert!(s.input.text.is_empty());
    assert!(
        rows[19].starts_with('╰') && rows[19].ends_with('╯'),
        "{rows:?}"
    );
    assert_eq!(
        term.backend_mut().get_cursor_position().unwrap(),
        Position::new(4, 18)
    );
}

#[test]
fn the_model_is_shown_as_a_human_says_it() {
    assert_eq!(short_model("deepseek-chat"), "deepseek-chat");
    assert_eq!(
        short_model("clinepass/cline-pass/deepseek-v4.1-flash"),
        "deepseek-v4.1-flash"
    );
    assert_eq!(short_model("deepseek/deepseek-chat"), "deepseek-chat");
    // a last segment too short to identify anything keeps its parent
    assert_eq!(short_model("moonshot/v1"), "moonshot/v1");
}

#[test]
fn composer_border_prioritizes_directory_permission_and_usage() {
    let mut s = test_screen();
    s.cwd = "/workspaces/infra/客户端/kazi".into();
    s.model_provider = Some("magpie".into());
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.reasoning_effort = Some("high".into());
    s.mode = PermissionMode::ReadOnly;
    s.max_context = 1_000_000;
    s.est_tokens = 64_000;
    for width in [30, 48, 70, 140] {
        let mut term = Terminal::new(TestBackend::new(width, 20)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        let header = &rows[17];
        assert!(
            header.contains("/kazi") && header.contains("read-only") && header.contains("6.4%"),
            "{width}: {header}"
        );
        assert!(
            !header.contains("Context") && !header.contains('●'),
            "{width}: {header}"
        );
        if width == 140 {
            assert!(header.replace(' ', "").contains(&s.cwd), "{header}");
            assert!(
                header.contains("magpie/deepseek-v4.1-flash · high · 6.4%  64k / 1M"),
                "{header}"
            );
        } else {
            assert!(!header.contains("64k / 1M"), "{width}: {header}");
        }
        if width == 48 {
            assert!(
                header.contains("high") && !header.contains("magpie/"),
                "{header}"
            );
        }
    }
}

#[test]
fn plan_rail_costs_one_row_and_counts_overflow() {
    let mut s = test_screen();
    for i in 0..8 {
        s.todos.push((
            format!("step number {i} with a long description"),
            "pending".into(),
        ));
    }
    for (w, h) in [(60u16, 20u16), (100, 24), (160, 30)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        let plan: Vec<&String> = rows.iter().filter(|r| r.contains("plan 0/8")).collect();
        assert_eq!(
            plan.len(),
            1,
            "one rail row at {w}x{h}:\n{}",
            rows.join("\n")
        );
        assert!(plan[0].contains("0/8"), "{w}: {}", plan[0]);
        // the rail never pushes the composer off the screen
        assert!(
            rows.iter().any(|r| r.contains("❯")),
            "{w}x{h} keeps the composer"
        );
    }
}

#[test]
fn composer_border_links_match_their_drawn_fields() {
    let mut s = test_screen();
    let mut term = Terminal::new(TestBackend::new(140, 12)).unwrap();
    let mut action_at = |screen: &crate::agent::tui::Screen, label: &str| {
        term.draw(|f| screen.draw(f)).unwrap();
        let rows = frame_rows(&term);
        let header = &rows[9];
        let start = header
            .find(label)
            .unwrap_or_else(|| panic!("{label}: {header}"));
        let position = Position::new(header[..start].width() as u16, 9);
        screen.composer_hits.borrow().at(position)
    };
    assert_eq!(action_at(&s, "D:/tmp"), Some(ComposerAction::Directory));
    assert_eq!(
        action_at(&s, "edit"),
        Some(ComposerAction::Command("permission"))
    );
    assert_eq!(
        action_at(&s, "balanced"),
        Some(ComposerAction::Command("effort"))
    );
    assert_eq!(
        action_at(&s, "stub-provider"),
        Some(ComposerAction::Command("model"))
    );
    assert_eq!(
        action_at(&s, "0%"),
        Some(ComposerAction::Command("context"))
    );
    s.input.insert_str("fix the test");
    s.busy = true;
    assert_eq!(action_at(&s, "Waiting for reply"), None);
    assert_eq!(action_at(&s, "stub-provider"), None);
    assert_eq!(action_at(&s, "balanced"), None);
    s.busy = false;
    s.queue_paused = true;
    s.queued.push_back("follow-up".into());
    assert_eq!(
        action_at(&s, "1 paused"),
        Some(ComposerAction::Command("queue"))
    );
    s.overlay = Some(Overlay::Help(Help::default()));
    term.draw(|f| s.draw(f)).unwrap();
    assert!((0..140).all(|x| s.composer_hits.borrow().at(Position::new(x, 9)).is_none()));
}

#[test]
fn busy_status_shows_spinner_and_elapsed() {
    let mut s = test_screen();
    s.busy = true;
    s.started.set(Some(std::time::Instant::now()));
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows[21].contains("Waiting for reply 0s"), "{rows:?}");
    assert!(rows[22].contains("Queue a follow-up"), "{rows:?}");
    assert!(rows[23].contains("Esc stop"), "{rows:?}");
    assert!(rows[23].starts_with('╰'), "{rows:?}");
}

#[test]
fn queued_followups_have_a_visible_next_task_dock() {
    let mut s = test_screen();
    s.busy = true;
    s.started.set(Some(std::time::Instant::now()));
    s.queued.push_back("summarize the fetched sources".into());
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let row = rows
        .iter()
        .position(|line| line.contains("1 queued"))
        .expect("queue dock");
    assert!(
        rows[row].contains("summarize the fetched sources"),
        "{rows:?}"
    );
    assert!(rows[row].contains("/queue"), "{rows:?}");
    assert_eq!(
        s.composer_hits.borrow().at(Position::new(0, row as u16)),
        Some(ComposerAction::Command("queue"))
    );
}

#[test]
fn welcome_offers_examples_and_no_command_catalog() {
    let mut s = test_screen();
    s.cwd = "D:/Code/init/kazi".into();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(text.contains("kazi"), "{text}");
    assert!(text.contains("D:/Code/init/kazi"), "{text}");
    assert!(
        text.contains("Explain the layout of this project"),
        "{text}"
    );
    // a welcome is not a command catalog, and not a numbered menu
    for noise in ["/model", "/sessions", "/permission", "1  explain"] {
        assert!(!text.contains(noise), "welcome lists {noise}:\n{text}");
    }
}

fn click_label(terminal: &Terminal<TestBackend>, label: &str) -> Event {
    let rows = frame_rows(terminal);
    let (row, text) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| row.contains(label))
        .unwrap();
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: text[..text.find(label).unwrap()].width() as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn session_actions_work_with_mouse_at_both_widths() {
    for width in [60, 120] {
        let mut screen = test_screen();
        screen.overlay = Some(Overlay::Sessions(Sessions::sample()));
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        for (label, code) in [
            ("F2 star", KeyCode::F(2)),
            ("F3 preview", KeyCode::F(3)),
            ("Tab stars", KeyCode::Tab),
        ] {
            let event = screen.shortcut_event(click_label(&terminal, label));
            assert_eq!(event, Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        }
    }
}

#[test]
fn model_settings_actions_are_clickable_and_visible_at_sixty_columns() {
    for width in [60, 100] {
        let mut screen = test_screen();
        let cfg = toml::from_str("[providers.local]\ntype='ollama'\nmodel='primary'").unwrap();
        screen.model_provider = Some("local".into());
        screen.provider_model = "primary".into();
        screen.overlay = Some(Overlay::Picker(screen.model_picker(
            1,
            &cfg,
            vec!["local/other".into()],
        )));
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        let view = frame_rows(&terminal).join("\n");
        for (label, code) in [("F6", KeyCode::F(6)), ("F7", KeyCode::F(7))] {
            assert!(view.contains(label), "{view}");
            let event = screen.shortcut_event(click_label(&terminal, label));
            assert_eq!(event, Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        }
    }
}

#[test]
fn recovery_picker_shows_tested_status_and_clickable_actions() {
    for width in [60, 80, 120] {
        let mut screen = test_screen();
        super::snapshots::snap_models(&mut screen);
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        let view = frame_rows(&terminal).join("\n");
        for label in [
            "current · Unavailable",
            "backup · Ready",
            "Retry task #1",
            "switch & retry",
        ] {
            assert!(view.contains(label), "{view}");
        }
        for (label, code, modifiers) in [
            ("switch & retry", KeyCode::Char('r'), KeyModifiers::CONTROL),
            ("F5 test", KeyCode::F(5), KeyModifiers::NONE),
            ("Enter select", KeyCode::Enter, KeyModifiers::NONE),
        ] {
            let event = screen.shortcut_event(click_label(&terminal, label));
            assert_eq!(event, Event::Key(KeyEvent::new(code, modifiers)), "{view}");
        }
        let Some(Overlay::Picker(picker)) = &mut screen.overlay else {
            panic!()
        };
        assert_eq!(
            picker.selected_model(),
            Some("magpie/auto/deepseek-v4.1-flash")
        );
        picker.toggle_catalog();
        picker.paste_filter("other");
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        let filtered = frame_rows(&terminal).join("\n");
        assert!(filtered.contains("Unchecked"), "{filtered}");
    }
}

#[test]
fn check_failure_offers_an_editable_fix_and_preserves_existing_drafts() {
    let mut screen = test_screen();
    super::snapshots::snap_receipt(&mut screen);
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let rows = frame_rows(&terminal).join("\n");
    assert!(!rows.contains("Task complete"), "{rows}");
    assert!(rows.contains("Finished with a failed check"), "{rows}");
    assert!(rows.contains("Draft a fix"), "{rows}");
    screen.input.set_text("keep me".into());
    screen.draft_check_fix(3);
    assert_eq!(screen.input.text, "keep me");
    assert!(screen.overlay.is_some());
    screen.input.clear();
    screen.draft_check_fix(3);
    assert!(screen.input.text.contains("cargo test --lib"));
    assert!(!screen.busy && screen.overlay.is_none());
}

#[test]
fn partial_tasks_offer_review_instead_of_an_immediate_resend() {
    let mut screen = test_screen();
    screen.queued.push_back("next".into());
    super::snapshots::snap_interrupted(&mut screen);
    assert!(screen.queue_paused);
    assert_eq!(screen.recovery_task(), None);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let rows = frame_rows(&terminal).join("\n");
    assert!(
        rows.contains("/task Review work") && !rows.contains("/retry"),
        "{rows}"
    );
    screen.open_task_receipt(None);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)
        .join("\n")
        .contains("may repeat earlier actions"));
}

#[test]
fn failed_tool_round_requires_review_even_without_a_checkpoint() {
    let mut screen = test_screen();
    screen.current_task = 7;
    screen.begin_task("test");
    screen.consume(AgentEvent::ToolStart {
        id: "run".into(),
        name: "run_command".into(),
        summary: "cargo test".into(),
    });
    let error = crate::llm::LlmError::http(503, "temporarily unavailable").into();
    let failure = super::super::failure::Failure::describe(&error);
    screen.show_task_result(TaskStatus::Failed(Box::new(failure)), None);
    screen.busy = false;
    assert!(screen
        .transcript
        .last_task_receipt()
        .unwrap()
        .review_before_retry());
    assert_eq!(screen.recovery_task(), None);
}

#[tokio::test(start_paused = true)]
async fn retry_countdown_tracks_the_wait_and_clears_on_resume() {
    let mut screen = test_screen();
    screen.begin_task("test");
    let wait = crate::llm::retry::RetryWait {
        attempt: 1,
        limit: 3,
        rate_limited: true,
        until: tokio::time::Instant::now() + std::time::Duration::from_millis(2400),
    };
    let (sender, receiver) = tokio::sync::watch::channel(Some(wait));
    screen.retry_wait = Some(receiver);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)[21].contains("Rate limited · Retry 1/3 in 3s"));
    tokio::time::advance(std::time::Duration::from_millis(1700)).await;
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)[21].contains("Retry 1/3 in 1s"));
    sender.send(None).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)[21].contains("Waiting for reply"));
}

#[test]
fn activity_tracks_parallel_tools_and_the_first_response() {
    let mut screen = test_screen();
    screen.begin_task("read and test");
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let mut header = |state: &super::Screen| {
        terminal.draw(|frame| state.draw(frame)).unwrap();
        frame_rows(&terminal)[21].clone()
    };
    assert!(header(&screen).contains("Waiting for reply"));
    screen.consume(AgentEvent::TextDelta {
        text: "Checking".into(),
    });
    assert!(header(&screen).contains("Generating"));
    screen.consume(AgentEvent::RoundDone {
        round: 1,
        usage: Default::default(),
        est_tokens: 45,
        cost_usd: None,
        latency_ms: 808,
        ttft_ms: Some(125),
    });
    assert!(screen.usage_report().contains("first token: 125 ms"));
    for name in ["read_file", "run_command"] {
        screen.consume(AgentEvent::ToolStart {
            id: name.into(),
            name: name.into(),
            summary: "testing".into(),
        });
    }
    assert!(header(&screen).contains("2 tools running"));
    for (name, next) in [
        ("read_file", "Running command"),
        ("run_command", "Waiting for reply"),
    ] {
        screen.consume(AgentEvent::ToolEnd {
            id: name.into(),
            name: name.into(),
            is_error: false,
            preview: String::new(),
            output: String::new(),
            diff: None,
            elapsed_ms: 18,
        });
        assert!(header(&screen).contains(next));
    }
}

#[test]
fn failed_request_shows_one_actionable_message_and_keeps_raw_details() {
    let mut screen = test_screen();
    super::snapshots::snap_failure(&mut screen);
    screen.input.set_text("my draft".into());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let rows = frame_rows(&terminal).join("\n");
    assert_eq!(rows.matches("Model unavailable").count(), 1, "{rows}");
    for expected in ["HTTP 404", "ClinePass is disabled in Magpie.", "Providers"] {
        assert!(rows.contains(expected), "{rows}");
    }
    for noise in [
        "Task failed",
        "provider returned",
        "null",
        "not_found_error",
    ] {
        assert!(!rows.contains(noise), "{rows}");
    }
    for (label, action) in [
        ("Switch model", ComposerAction::Command("model")),
        ("/retry", ComposerAction::Command("retry")),
        ("Details", ComposerAction::FailureDetails(1)),
    ] {
        let Event::Mouse(click) = click_label(&terminal, label) else {
            unreachable!()
        };
        assert_eq!(
            screen
                .composer_hits
                .borrow()
                .at(Position::new(click.column, click.row)),
            Some(action)
        );
    }
    let Event::Mouse(cause) = click_label(&terminal, "ClinePass") else {
        unreachable!()
    };
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(cause.column, cause.row)].fg, screen.theme.text);
    assert_eq!(buffer[(cause.column, cause.row - 1)].fg, screen.theme.err);
    screen.open_failure_details(1);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let details = frame_rows(&terminal).join("\n");
    assert!(
        details.contains("c copy raw") && details.contains("to use it."),
        "{details}"
    );
    let Some(Overlay::Output(view)) = &screen.overlay else {
        panic!("expected error reader")
    };
    let raw: serde_json::Value = serde_json::from_str(view.raw()).unwrap();
    assert_eq!(raw["error"]["type"], "not_found_error");
    screen.close_overlay();
    assert_eq!(screen.input.text, "my draft");
}

#[test]
fn historical_failure_folds_and_remains_accessible_after_switching_model() {
    let mut screen = test_screen();
    super::snapshots::snap_failure(&mut screen);
    screen.provider_model = "replacement".into();
    screen.push_notice(Level::Success, "Switched to replacement");
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal).join("\n").contains("/retry"));
    screen.current_task += 1;
    screen.begin_task("next task");
    screen.transcript.push_assistant("ok");
    screen.show_task_result(TaskStatus::Completed, None);
    screen.busy = false;
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let rows = frame_rows(&terminal);
    let summary = rows
        .iter()
        .find(|row| row.contains("Model unavailable"))
        .unwrap();
    assert!(summary.contains("HTTP 404") && summary.contains("ClinePass"));
    assert!(!rows.join("\n").contains("/retry"));
    let index = screen.transcript.last_interactable().unwrap();
    screen.open_transcript_entry(index);
    assert!(matches!(&screen.overlay, Some(Overlay::Receipt(panel)) if panel.id == 1));
    screen.open_failure_details(1);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)
        .join("\n")
        .contains("magpie/clinepass/"));
    screen.close_overlay();
    assert!(matches!(&screen.overlay, Some(Overlay::Receipt(panel)) if panel.id == 1));
}

#[test]
fn error_actions_fit_narrow_terminals_and_follow_their_row() {
    for width in [12, 20, 30, 40, 60, 80, 120] {
        for name in ThemeName::ALL {
            let mut screen = test_screen();
            super::snapshots::snap_failure(&mut screen);
            screen.theme = Theme::for_name(name);
            let mut terminal = Terminal::new(TestBackend::new(width, 16)).unwrap();
            terminal.draw(|frame| screen.draw(frame)).unwrap();
            let rows = frame_rows(&terminal);
            assert!(rows.iter().all(|row| row.width() == usize::from(width)));
            let Event::Mouse(click) = click_label(&terminal, "Details") else {
                unreachable!()
            };
            let position = Position::new(click.column, click.row);
            assert_eq!(
                screen.composer_hits.borrow().at(position),
                Some(ComposerAction::FailureDetails(1))
            );
            for _ in 0..20 {
                screen.push_notice(Level::Info, "more output");
            }
            terminal.draw(|frame| screen.draw(frame)).unwrap();
            assert_ne!(
                screen.composer_hits.borrow().at(position),
                Some(ComposerAction::FailureDetails(1))
            );
        }
    }
}

#[test]
fn welcome_shortcuts_and_prompts_preserve_the_draft() {
    let mut screen = test_screen();
    let mut narrow = Terminal::new(TestBackend::new(40, 24)).unwrap();
    narrow.draw(|frame| screen.draw(frame)).unwrap();
    assert!(!screen.can_choose_prompt());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    for (label, code) in [
        ("Tab to fill", KeyCode::Tab),
        ("F2 Settings", KeyCode::F(2)),
    ] {
        let click = click_label(&terminal, label);
        assert_eq!(
            screen.shortcut_event(click),
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
        );
    }
    assert!(screen.can_choose_prompt());
    screen.next_prompt();
    assert!(screen.input.text.starts_with("Explain"));
    screen.next_prompt();
    assert!(screen.input.text.starts_with("Review"));
    assert!(!screen.busy && screen.transcript.is_empty());
    screen.input.undo();
    assert!(screen.input.text.starts_with("Explain"));
    screen.input.insert_str(" for a beginner");
    assert!(!screen.can_choose_prompt());
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(!frame_rows(&terminal).join("\n").contains("Try a prompt"));
    let click = click_label(&terminal, "Enter send");
    assert_eq!(
        screen.shortcut_event(click.clone()),
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    );
    screen.overlay = Some(screen.help_overlay(true));
    assert_eq!(screen.shortcut_event(click.clone()), click);
}

#[test]
fn command_prefix_fills_before_execution_and_hint_tracks_the_action() {
    let mut screen = test_screen();
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    screen.input.set_text("/c".into());
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)[19].contains("Enter fill"));
    assert!(screen.accept_suggestion());
    assert_eq!(screen.input.text, "/clear");
    assert!(!screen.accept_suggestion());
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)[19].contains("Enter run"));
    screen.busy = true;
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let footer = &frame_rows(&terminal)[19];
    assert!(footer.contains("Available when idle") && !footer.contains("Enter run"));
    screen.input.set_text("read @src".into());
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let footer = &frame_rows(&terminal)[19];
    assert!(footer.contains("Enter queue") && footer.contains("Tab path"));
}

#[test]
fn sidebar_links_open_the_latest_change_and_drop_on_resize() {
    let mut screen = test_screen();
    let path = "a/very/long/module/path/src/context.rs";
    for id in ["first", "last"] {
        screen.transcript.start_tool(id, "apply_patch", path);
        screen.transcript.finish_tool(
            id,
            "apply_patch",
            false,
            "ok",
            Some(format!("@@ -1 +1 @@\n-old\n+{id}")),
            1,
        );
    }
    let mut wide = Terminal::new(TestBackend::new(120, 24)).unwrap();
    wide.draw(|frame| screen.draw(frame)).unwrap();
    let rows = frame_rows(&wide);
    let index = rows
        .iter()
        .position(|row| row.contains("+2 -2") && row.contains("context.rs"))
        .unwrap();
    let position = Position::new(100, index as u16);
    assert_eq!(
        screen.composer_hits.borrow().at(position),
        Some(ComposerAction::Result(1))
    );
    let mut narrow = Terminal::new(TestBackend::new(80, 24)).unwrap();
    narrow.draw(|frame| screen.draw(frame)).unwrap();
    assert_eq!(screen.composer_hits.borrow().at(position), None);
}

#[test]
fn stream_and_finished_answer_keep_the_same_visual_rows() {
    let mut screen = test_screen();
    screen
        .transcript
        .append_delta("测试一段有 **Markdown** 的文字，确保流式回复换行后不会移位。");
    let mut terminal = Terminal::new(TestBackend::new(34, 12)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let before = frame_rows(&terminal);
    screen.flush_streaming();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert_eq!(before, frame_rows(&terminal));
}

#[test]
fn welcome_and_input_keep_the_terminal_background_on_all_four_edges() {
    use ratatui::style::Color;

    let mut screen = test_screen();
    for (width, height) in [(270, 72), (80, 24), (32, 8)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        // Draw over a light frame too, so switching palettes must clear its fill.
        for name in ThemeName::ALL {
            screen.theme = Theme::for_name(name);
            terminal.draw(|frame| screen.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            if matches!(name, ThemeName::Light | ThemeName::Solarized) {
                assert_ne!(buffer[(0, 0)].bg, Color::Reset);
                assert_eq!(buffer[(2, height - 2)].bg, screen.theme.panel_bg);
                continue;
            }
            let input = screen.body_area.get().bottom();
            for y in 0..height {
                for x in 0..width {
                    if y == 0 || x == 0 || x == width - 1 || y >= input {
                        assert_eq!(buffer[(x, y)].bg, Color::Reset, "{name:?} at {x},{y}");
                    }
                }
            }
            if name == ThemeName::Mono {
                assert!(frame_rows(&terminal).join("\n").is_ascii());
            }
        }
    }
}

#[test]
fn nord_preserves_message_tints_while_reading_on_the_terminal_background() {
    use ratatui::style::Color;

    let mut screen = test_screen();
    screen.theme = Theme::for_name(ThemeName::Nord);
    screen.transcript.push_user("question");
    screen.transcript.push_assistant("reply");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let row = |text| rows.iter().position(|r| r.contains(text)).unwrap() as u16;
    let buffer = term.backend().buffer();
    assert_ne!(buffer[(5, row("question"))].bg, Color::Reset);
    assert_eq!(buffer[(5, row("reply"))].bg, Color::Reset);
    screen.open_transcript_entry(1);
    term.draw(|f| screen.draw(f)).unwrap();
    assert_eq!(term.backend().buffer()[(1, 1)].bg, Color::Reset);
    assert_eq!(term.backend().buffer()[(79, 22)].bg, Color::Reset);
}

#[test]
fn input_box_renders_every_line() {
    let mut s = test_screen();
    s.input.insert_str("alpha\nbeta");
    let mut term = Terminal::new(TestBackend::new(60, 14)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows.iter().any(|r| r.contains("❯ alpha")), "{rows:#?}");
    assert!(rows.iter().any(|r| r.contains(" beta")), "{rows:#?}");
}

#[test]
fn clicking_a_continuation_row_uses_its_text_column() {
    let mut s = test_screen();
    s.input.insert_str("abcdefghijklmnopqrstuvwx\n你末");
    s.browse.set(true);
    let mut term = Terminal::new(TestBackend::new(26, 12)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let wrapped = rows.iter().position(|row| row.contains("uvwx")).unwrap() as u16;
    let wide = rows.iter().position(|row| row.contains('你')).unwrap() as u16;
    assert!(s.click_input(Position::new(6, wrapped)));
    assert!(!s.browse.get());
    assert_eq!(s.input.cursor, 22);
    assert!(s.click_input(Position::new(6, wide)));
    assert_eq!(s.input.cursor, 26);
    s.input.clear();
    s.browse.set(true);
    term.draw(|f| s.draw(f)).unwrap();
    assert!(s.click_input(Position::new(0, 10)));
    assert!(!s.browse.get());
}

#[test]
fn command_dropdown_renders_above_the_input() {
    let mut s = test_screen();
    s.input.insert_str("/c");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows.iter().any(|r| r.contains("/compact")), "{rows:#?}");
    assert!(rows.iter().any(|r| r.contains("/context")), "{rows:#?}");
}

#[test]
fn clicking_a_slash_suggestion_fills_the_draft() {
    let mut s = test_screen();
    s.input.insert_str("/c");
    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let y = rows
        .iter()
        .position(|row| row.contains("/context"))
        .unwrap() as u16;
    assert!(!s.click_command_hint(Position::new(100, y)));
    assert!(s.click_command_hint(Position::new(6, y)));
    assert_eq!(s.input.text, "/context");
    assert!(s.overlay.is_none());
}

#[test]
fn overlays_draw_and_close() {
    let mut s = test_screen();
    s.overlay = Some(Overlay::Palette(Palette::default()));
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term).join("\n");
    assert!(rows.contains("commands"), "palette drawn:\n{rows}");
    assert!(rows.contains("/compact"));

    s.overlay = Some(Overlay::Help(Help::default()));
    term.draw(|f| s.draw(f)).unwrap();
    // the help body scrolls, so assert on the frame's own geometry:
    // the modal is drawn, framed, and lists commands on its first rows
    let rows = frame_rows(&term);
    let text = rows.join("\n");
    assert!(text.contains(" help "), "help has a title bar:\n{text}");
    assert!(text.contains("/compact"), "help lists commands:\n{text}");
    let framed = rows
        .iter()
        .any(|r| r.trim_start().starts_with('╭') || r.contains("╭ help ─"));
    assert!(framed, "help is a bordered modal:\n{text}");
}

#[test]
fn presentation_changes_preserve_the_reading_position_and_only_count_new_content() {
    let mut screen = test_screen();
    screen.jobs_running = 1;
    for index in 0..90 {
        screen
            .transcript
            .push_assistant(format!("Message {index} {}", "wide words ".repeat(18)));
    }
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    screen.scroll_up(70);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let anchor = screen.reading.get().unwrap().entry;
    for width in [60, 80, 120, 160, 120] {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        for sidebar in [true, false] {
            screen.sidebar = sidebar;
            screen.transcript.set_details(sidebar);
            screen
                .input
                .set_text(if sidebar { "two\nlines" } else { "one" }.into());
            screen.flash("Copied");
            terminal.draw(|frame| screen.draw(frame)).unwrap();
            assert_eq!(screen.reading.get().unwrap().entry, anchor);
            assert_eq!(screen.new_lines.get(), 0);
            assert_eq!(screen.transcript.len(), 90);
            assert!(screen.transcript.search("Copied").is_empty());
        }
    }
    screen.sidebar = true;
    screen.transcript.push_assistant("A genuinely new answer");
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(screen.new_lines.get() > 0);
    assert_eq!(screen.reading.get().unwrap().entry, anchor);
}

#[test]
fn feedback_expires_and_successful_checks_stay_out_of_conversation_search() {
    let mut screen = test_screen();
    screen.flash("Copied");
    assert_eq!(screen.feedback_text(), Some("Copied"));
    screen.feedback.as_mut().unwrap().1 = std::time::Instant::now();
    assert_eq!(screen.feedback_text(), None);
    screen.consume(AgentEvent::Hook {
        event: "post_tool".into(),
        command: "quiet".into(),
        ok: true,
        preview: String::new(),
    });
    screen.consume(AgentEvent::Feedback {
        command: "cargo check".into(),
        ok: true,
        preview: "ok".into(),
    });
    assert!(screen.transcript.is_empty());
    assert_eq!(screen.task_check, Some(("cargo check".to_owned(), true)));
    screen.consume(AgentEvent::Feedback {
        command: "cargo check".into(),
        ok: false,
        preview: "missing input".into(),
    });
    assert_eq!(screen.transcript.search("missing input").len(), 1);
}

#[test]
fn queued_work_waits_for_review_and_stays_accessible_on_narrow_screens() {
    let mut screen = test_screen();
    screen.begin_task("first");
    screen.input.set_text("preserve me".into());
    screen.queued.push_back("private follow-up".into());
    assert!(screen.next_queued_task().is_none());
    assert!(!screen_text(&screen).contains("private follow-up"));
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal).join("\n").contains("1 queued"));
    screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
    screen.busy = false;
    assert!(screen.next_queued_task().is_none());
    screen.show_task_result(TaskStatus::Cancelled, None);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let view = frame_rows(&terminal).join("\n");
    for label in [
        "Paused",
        "stub-provider",
        "private follow-up",
        "p resume",
        "Delete remove",
    ] {
        assert!(view.contains(label), "{label}\n{view}");
    }
    assert_eq!(
        screen.shortcut_event(click_label(&terminal, "p resume")),
        Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE))
    );
    screen.close_overlay();
    assert!(screen.next_queued_task().is_none());
    assert_eq!(screen.input.text, "preserve me");
    screen.queue_paused = false;
    assert_eq!(
        screen.next_queued_task().as_deref(),
        Some("private follow-up")
    );
}

#[test]
fn scrolled_view_stays_put_while_output_grows() {
    let mut s = test_screen();
    for i in 0..60 {
        s.push_notice(Level::Info, format!("line {i}"));
    }
    let mut term = Terminal::new(TestBackend::new(60, 12)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let first = |term: &Terminal<TestBackend>| {
        frame_rows(term)
            .into_iter()
            .find(|r| r.contains("line "))
            .unwrap_or_default()
    };
    s.scroll_up(5);
    term.draw(|f| s.draw(f)).unwrap();
    let before = first(&term);
    assert!(!before.is_empty());
    s.push_notice(Level::Info, "line 60");
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(first(&term), before, "the viewport must not slide");
}

#[test]
fn escape_returns_from_receipt_to_draft_without_changing_it() {
    let key = |code| ratatui::crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    let mut s = test_screen();
    s.current_task = 7;
    s.begin_task("explain the flaky tests");
    s.input.set_text("review the fixture next".into());
    s.input.left();
    let cursor = s.input.cursor;
    s.show_task_result(TaskStatus::Cancelled, None);
    s.busy = false;

    handle_work_area_escape(&mut s, None);
    handle_browse(&mut s, &key(KeyCode::Enter));
    assert!(matches!(&s.overlay, Some(Overlay::Receipt(panel)) if panel.id == 7));
    s.close_overlay();
    handle_browse(&mut s, &key(KeyCode::Esc));
    assert_eq!(s.input.text, "review the fixture next");
    assert_eq!(s.input.cursor, cursor);
    assert!(!s.browse.get());
}

#[test]
fn browse_mode_walks_cards_and_returns_to_typing() {
    let mut s = test_screen();
    for i in 0..3 {
        s.transcript
            .start_tool(format!("t{i}"), "read_file", format!("f{i}.rs"));
        s.transcript
            .finish_tool(&format!("t{i}"), "read_file", false, "contents", None, 5);
    }
    s.transcript.push_assistant("the answer");

    let key = |code| ratatui::crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);

    // Esc from an empty composer enters browse mode instead of quitting
    s.browse.set(true);
    s.focus.set(s.transcript.last_interactable());
    assert!(!s.quit, "opening browse never quits");
    assert_eq!(s.focus.get(), Some(0), "the folded run is one stop");
    handle_browse(&mut s, &key(KeyCode::Enter));
    assert!(s.overlay.is_none());
    handle_browse(&mut s, &key(KeyCode::Char('G')));
    assert_eq!(
        s.focus.get(),
        Some(2),
        "expanded tools are individually accessible"
    );

    handle_browse(&mut s, &key(KeyCode::Char('k')));
    assert_eq!(s.focus.get(), Some(1), "k steps back one card");
    handle_browse(&mut s, &key(KeyCode::Char('g')));
    assert_eq!(s.focus.get(), Some(0), "g jumps to the first card");
    handle_browse(&mut s, &key(KeyCode::Char('G')));
    assert_eq!(s.focus.get(), Some(2), "G jumps to the newest card");

    handle_browse(&mut s, &key(KeyCode::Enter));
    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    term.draw(|frame| s.draw(frame)).unwrap();
    assert!(s.overlay.is_none());
    assert_eq!(frame_rows(&term).join("\n").matches("contents").count(), 1);
    handle_browse(&mut s, &key(KeyCode::Char('e')));
    assert!(matches!(&s.overlay, Some(Overlay::Output(view)) if view.raw() == "contents"));
    s.close_overlay();
    assert_eq!(s.focus.get(), Some(2));

    // i returns to the editor; q is the explicit quit
    handle_browse(&mut s, &key(KeyCode::Char('i')));
    assert!(!s.browse.get());
    s.browse.set(true);
    handle_browse(&mut s, &key(KeyCode::Char('q')));
    assert!(!s.browse.get());
    assert!(!s.quit, "q closes browse; a second q from the editor quits");
    handle_browse(&mut s, &key(KeyCode::Esc));
    assert!(!s.browse.get());
    s.browse.set(true);
    handle_browse(&mut s, &key(KeyCode::Char('c')));
    // Ctrl+C is the documented hard exit even while browsing
    assert!(!s.quit, "plain c is not a quit");
}

#[test]
fn new_output_shortcut_is_clickable_without_covering_the_transcript() {
    let mut s = test_screen();
    for i in 0..3 {
        s.transcript
            .start_tool(format!("t{i}"), "run_command", format!("cmd {i}"));
        s.transcript
            .finish_tool(&format!("t{i}"), "run_command", false, "ok", None, 200);
    }
    for i in 0..30 {
        s.transcript
            .push_notice(Level::Info, format!("filler line {i}"));
    }
    s.browse.set(true);
    s.focus.set(Some(1));
    s.scroll_up(9);
    s.new_lines.set(7);
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let frame = frame_rows(&term).join("\n");
    assert!(frame.contains("7 new · Ctrl+End"), "{frame}");
    assert!(frame.contains("Browse"), "{frame}");
    let Event::Mouse(click) = click_label(&term, "7 new") else {
        unreachable!()
    };
    assert_eq!(click.row, 23);
    assert_eq!(
        s.composer_hits
            .borrow()
            .at(Position::new(click.column, click.row)),
        Some(ComposerAction::Follow)
    );
    let mut narrow = Terminal::new(TestBackend::new(24, 16)).unwrap();
    narrow.draw(|frame| s.draw(frame)).unwrap();
    assert!(frame_rows(&narrow)[15].contains("i edit"));
    s.focus_input();
    s.busy = true;
    narrow.draw(|frame| s.draw(frame)).unwrap();
    assert!(frame_rows(&narrow)[15].contains("Esc stop"));
    s.scroll_to_bottom();
    term.draw(|frame| s.draw(frame)).unwrap();
    assert!(!frame_rows(&term).join("\n").contains("Ctrl+End"));
}

#[test]
fn browsing_leaves_the_draft_in_the_composer() {
    let mut s = test_screen();
    s.input.insert_str("unsent draft");
    handle_work_area_escape(&mut s, None);
    let mut term = Terminal::new(TestBackend::new(120, 16)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows[13].contains("Browse"), "{rows:?}");
    assert!(rows[14].contains("❯ unsent draft"), "{rows:?}");
    assert!(rows[15].starts_with('╰'), "{rows:?}");
}

#[test]
fn plain_clicks_keep_reading_and_explicit_source_replaces_the_transcript() {
    let mut s = test_screen();
    s.transcript.push_user("question marker");
    s.transcript.push_assistant(format!(
        "**answer marker** {}\n\n```rust\nlet n = 1;\n```",
        "文".repeat(300)
    ));
    s.transcript.append_delta("live marker");
    s.input.set_text("unsent draft".into());
    let mut term = Terminal::new(TestBackend::new(270, 72)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let before = frame_rows(&term);
    let y = |needle: &str| before.iter().position(|r| r.contains(needle)).unwrap() as u16;
    let answer = y("answer marker");
    for row in [y("question marker"), answer, answer + 1, y("live marker")] {
        for col in [1, 7, 195, 268] {
            s.click_transcript(Position::new(col, row), KeyModifiers::NONE);
            assert!(s.overlay.is_none(), "click at {col},{row} took focus");
        }
    }
    s.click_transcript(Position::new(7, answer), KeyModifiers::CONTROL);
    term.draw(|f| s.draw(f)).unwrap();
    let source = frame_rows(&term);
    assert!(source[0].starts_with(" Answer"));
    assert!(source[1].starts_with(" **answer marker**"));
    assert!(source[1].matches('文').count() > 120);
    assert!(source[71].contains("Esc back"));
    assert!(!source.join("\n").contains("question marker"));
    assert!(!source.join("\n").contains("live marker"));
    assert!(!source.join("\n").contains("unsent draft"));
    s.reader_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    term.draw(|f| s.draw(f)).unwrap();
    let code = frame_rows(&term);
    assert!(code[0].starts_with(" Code · rust"));
    assert!(code[1].contains("let n = 1;"));
    assert!(!code.join("\n").contains("answer marker"));
    for _ in 0..2 {
        s.reader_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    }
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(frame_rows(&term), before);
}

#[test]
fn inline_code_actions_follow_streaming_scrolling_and_resize_without_touching_the_draft() {
    use crate::agent::tui::overlay::ReaderAction;
    use crate::agent::tui::transcript::MAX_ENTRIES;

    let mut s = test_screen();
    s.busy = true;
    s.input.set_text("unfinished draft".into());
    for i in 0..MAX_ENTRIES - 1 {
        s.transcript.push_user(format!("history {i}"));
    }
    s.transcript.start_tool("x", "read_file", "demo.rs");
    s.transcript
        .finish_tool("x", "read_file", false, "text", None, 8);
    s.transcript.append_delta("\n\n```sh\necho first\n```\n\n\n## 示例\n\n~~~rust\n\tlet word = \"中文\";\n\x1b[32msecond();\x1b[0m\n~~~\n\n```py\nincomplete");
    let raw = "\tlet word = \"中文\";\nsecond();";
    let locate = |s: &crate::agent::tui::Screen, rows: &[String], lang: &str, label: &str| {
        let (y, line) = rows
            .iter()
            .enumerate()
            .find(|(_, line)| line.contains(lang) && line.contains(label))
            .unwrap();
        let x = line[..line.find(label).unwrap()].width() as u16;
        let hits = s.composer_hits.borrow();
        assert!(hits.at(Position::new(x - 1, y as u16)).is_none());
        assert!(hits.at(Position::new(x + 4, y as u16)).is_none());
        let Some(ComposerAction::Code { entry, block, copy }) =
            hits.at(Position::new(x + 3, y as u16))
        else {
            panic!("missing {label} on {line:?}");
        };
        (entry, block, copy)
    };
    let mut term = Terminal::new(TestBackend::new(60, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let before = frame_rows(&term);
    assert_eq!(before.join("\n").matches("Copy").count(), 2);
    let (id, block, copy) = locate(&s, &before, "sh", "Copy");
    assert!(
        matches!(s.code_action(id, block, copy), ReaderAction::Copy(text) if text == "echo first")
    );
    let (id, block, copy) = locate(&s, &before, "rust", "Open");
    s.flush_streaming(); // Also evicts the oldest question before the click.
    let action = s.code_action(id, block, copy);
    assert!(s.apply_reader_action(action));
    let Some(Overlay::Output(view)) = &s.overlay else {
        panic!("missing code page");
    };
    assert_eq!(view.raw(), raw);
    s.reader_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    term.draw(|f| s.draw(f)).unwrap();
    let height = usize::from(s.body_area.get().height);
    assert_eq!(before[..height], frame_rows(&term)[..height]);
    for (width, height) in [(32, 16), (120, 24), (60, 14)] {
        s.scroll_to_bottom();
        s.scroll_up(2);
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        let (id, block, copy) = locate(&s, &rows, "rust", "Copy");
        assert!(matches!(s.code_action(id, block, copy), ReaderAction::Copy(text) if text == raw));
        assert_eq!(s.input.text, "unfinished draft");
    }
}

#[test]
fn seven_fetches_expand_one_result_at_a_time_and_return_to_the_draft() {
    let mut s = test_screen();
    s.transcript.push_user("review these results");
    s.input.set_text("unsent draft".into());
    s.input.left();
    let cursor = s.input.cursor;
    for i in 0..7 {
        let id = i.to_string();
        let output = format!(
            r#"{{"id":{i},"title":"{}","end":"tail-{i}"}}"#,
            "中".repeat(180)
        );
        s.transcript
            .start_tool(&id, "fetch_url", format!("https://example.test/{i}.json"));
        s.transcript
            .finish_tool(&id, "fetch_url", false, output, None, 10);
    }
    s.transcript.push_assistant("answer below");
    let mut term = Terminal::new(TestBackend::new(270, 72)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let pos = |term: &Terminal<TestBackend>, label| {
        let Event::Mouse(click) = click_label(term, label) else {
            unreachable!()
        };
        Position::new(click.column, click.row)
    };
    let head = pos(&term, "Fetched 7 URLs");
    s.click_transcript(head, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    let compact = frame_rows(&term);
    assert!(!compact.join("\n").contains("tail-"));
    let card = pos(&term, "6.json");
    s.click_transcript(card, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    let expanded = frame_rows(&term);
    let text = expanded.join("\n");
    assert!(s.overlay.is_none());
    assert!(text.contains("tail-6") && !text.contains("tail-5"));
    assert_eq!(text.matches(r#""id":6"#).count(), 1);
    assert!(text.contains("answer below") && text.contains("unsent draft"));
    assert!(!text.contains("Full output"));
    assert_eq!(pos(&term, "6.json"), card);
    s.click_transcript(card, KeyModifiers::CONTROL);
    term.draw(|f| s.draw(f)).unwrap();
    let page = frame_rows(&term);
    assert!(page[0].starts_with(" Fetch https://example.test/6.json"));
    assert!(page[1].matches('中').count() > 120);
    assert!(page[2].contains("tail-6"));
    assert!(page[71].contains("Esc back"));
    assert!(!page.join("\n").contains("answer below"));
    s.reader_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(frame_rows(&term), expanded);
    assert_eq!(s.input.cursor, cursor);
    s.click_transcript(card, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(frame_rows(&term), compact);
    s.click_transcript(pos(&term, "0.json"), KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    assert!(frame_rows(&term).join("\n").contains("tail-0"));
    s.click_transcript(head, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    assert!(!frame_rows(&term).join("\n").contains(".json"));
}

#[test]
fn a_long_result_reveals_the_full_output_link_without_losing_its_owner() {
    let mut s = test_screen();
    s.consume(AgentEvent::ToolStart {
        id: "a".into(),
        name: "run_command".into(),
        summary: "cargo test".into(),
    });
    let output: String = (1..=20).map(|i| format!("row {i}\n")).collect();
    s.consume(AgentEvent::ToolEnd {
        id: "a".into(),
        name: "run_command".into(),
        is_error: false,
        preview: "row 1".into(),
        output,
        diff: None,
        elapsed_ms: 10,
    });
    let mut term = Terminal::new(TestBackend::new(70, 20)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let owners = s.hit_owner.borrow().clone();
    let row = owners.iter().position(|o| *o == 0).expect("tool card row");
    let before = frame_rows(&term);
    let card = Position::new(4, row as u16);
    s.click_transcript(card, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    assert!(s.overlay.is_none());
    let expanded = frame_rows(&term);
    let preview = expanded.join("\n");
    assert!(preview.contains("row 8") && !preview.contains("row 9"));
    let Event::Mouse(click) = click_label(&term, "Full output") else {
        unreachable!()
    };
    let action = s
        .composer_hits
        .borrow()
        .at(Position::new(click.column, click.row));
    let Some(ComposerAction::Result(index)) = action else {
        panic!("missing result action")
    };
    s.open_transcript_entry(index);
    term.draw(|f| s.draw(f)).unwrap();
    let Some(Overlay::Output(view)) = &mut s.overlay else {
        panic!("expected output")
    };
    view.scroll_rows(isize::MAX);
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(
        text.contains("row 20"),
        "the viewer reaches the last line:\n{text}"
    );
    s.close_overlay();
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(frame_rows(&term), expanded);
    s.click_transcript(card, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(frame_rows(&term), before);
}

#[test]
fn result_links_follow_scrolling_and_a_second_expansion() {
    let mut s = test_screen();
    for i in 0..60 {
        s.transcript
            .push_notice(Level::Info, format!("history {i}"));
    }
    for id in ["one", "two"] {
        s.transcript.start_tool(id, "read_file", id);
        s.transcript
            .finish_tool(id, "read_file", false, "line\n".repeat(20), None, 1);
    }
    for i in 0..40 {
        s.transcript.push_notice(Level::Info, format!("later {i}"));
    }
    s.toggle_tools(60);
    s.scroll_up(4);
    let mut term = Terminal::new(TestBackend::new(60, 30)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    for name in ["Read one", "Read two"] {
        let Event::Mouse(click) = click_label(&term, name) else {
            unreachable!()
        };
        s.click_transcript(Position::new(click.column, click.row), KeyModifiers::NONE);
        term.draw(|f| s.draw(f)).unwrap();
        assert!(frame_rows(&term)[0].contains("history 56"));
    }
    for (scroll, expected) in [(0, vec![60, 61]), (15, vec![61])] {
        s.scroll_down(scroll);
        term.draw(|f| s.draw(f)).unwrap();
        let links = frame_rows(&term)
            .iter()
            .enumerate()
            .filter_map(|(y, text)| {
                let col = text.find("Full output")?;
                let pos = Position::new(text[..col].width() as u16, y as u16);
                let Some(ComposerAction::Result(index)) = s.composer_hits.borrow().at(pos) else {
                    panic!("wrong link at {pos:?}")
                };
                Some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(links, expected);
    }
}

#[test]
fn last_page_expansion_reveals_output_and_collapse_resumes_following() {
    let mut s = test_screen();
    for i in 0..30 {
        s.transcript
            .push_notice(Level::Info, format!("history {i}"));
    }
    s.transcript.start_tool("a", "read_file", "last.txt");
    s.transcript
        .finish_tool("a", "read_file", false, "row\n".repeat(12), None, 1);
    let mut term = Terminal::new(TestBackend::new(60, 18)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let before = frame_rows(&term);
    for expanded in [true, false] {
        let Event::Mouse(click) = click_label(&term, "last.txt") else {
            unreachable!()
        };
        s.click_transcript(Position::new(click.column, click.row), KeyModifiers::NONE);
        term.draw(|f| s.draw(f)).unwrap();
        assert_eq!(
            frame_rows(&term).join("\n").contains("Full output"),
            expanded
        );
        assert!(s.reading.get().is_none());
    }
    assert_eq!(frame_rows(&term), before);
}

#[test]
fn key_help_and_commands_stay_in_sync() {
    // every key binding in the help overlay is non-empty
    for (key, what) in overlay::KEY_BINDINGS {
        assert!(!key.is_empty() && !what.is_empty());
    }
    let mut help = overlay::help_lines(Theme::default(), false);
    help.extend(overlay::help_lines(Theme::default(), true));
    let text = help
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("/model"));
    assert!(text.contains("Ctrl+K"));
}

#[test]
fn draw_never_panics_at_small_or_odd_sizes() {
    for (w, h) in [
        (12u16, 4u16),
        (12, 5),
        (16, 6),
        (20, 6),
        (30, 8),
        (44, 10),
        (80, 24),
        (140, 42),
    ] {
        let mut s = test_screen();
        s.input
            .insert_str("a long first line that overflows\nsecond line");
        s.todos = vec![
            ("one".into(), "completed".into()),
            ("two".into(), "in_progress".into()),
            ("three".into(), "pending".into()),
        ];
        s.busy = true;
        s.started.set(Some(std::time::Instant::now()));
        s.est_tokens = 59_000;
        s.push_notice(Level::Warn, "a warning");
        s.consume(AgentEvent::ToolStart {
            id: "z".into(),
            name: "run_command".into(),
            summary: "cargo test".into(),
        });
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        for overlay in [
            Overlay::Palette(Palette::default()),
            Overlay::Help(Help::default()),
            Overlay::Picker(Picker::models(
                1,
                vec!["a/b".into(), "c/d".into()],
                Some("a/b"),
                &[],
            )),
            Overlay::Sessions(Sessions::default()),
            Overlay::Queue(overlay::Queue::default()),
            Overlay::Queue(overlay::Queue {
                cursor: 0,
                editor: Some(s.input.clone()),
            }),
            Overlay::Search(Search::default()),
            Overlay::Diff(overlay::DiffView::new(
                "apply_patch src/x.rs",
                "@@ -1 +1 @@\n-old\n+new",
            )),
            Overlay::Output(overlay::OutputView::new(
                "Run example".into(),
                "output".into(),
            )),
        ] {
            s.overlay = Some(overlay);
            term.draw(|f| s.draw(f)).unwrap();
        }
        s.overlay = None;
        let (tx, _rx) = tokio::sync::oneshot::channel();
        s.push_approval(PendingApproval {
            ask: ApprovalAsk {
                id: next_ask_id(),
                task: 1,
                origin: AskOrigin::Main,
                tool: "run_command".into(),
                summary: "$ git push --force\n  cwd: /tmp\nsecond".into(),
                reply: tx,
            },
            reason_mode: false,
            reason: String::new(),
            scroll: 0,
        });
        term.draw(|f| s.draw(f)).unwrap();
        s.approvals.clear();
        s.scroll_to_top();
        term.draw(|f| s.draw(f)).unwrap();
    }
}

#[test]
fn transcript_helper_text_and_details() {
    let mut s = test_screen();
    s.push_notice(Level::Info, "hello");
    s.transcript.push_user("world");
    assert!(screen_text(&s).contains("hello"));
    assert!(!s.transcript.details());
    s.transcript.set_details(true);
    assert!(s.transcript.details());
}

const WINDOW_NEEDLE: &str = "NEEDLE-137";

/// A session long enough to matter: two hundred turns, one tool card every
/// fifth turn, and one unique searchable line buried in the middle.
fn seed_long_conversation(screen: &mut crate::agent::tui::Screen, turns: usize) {
    for turn in 0..turns {
        screen
            .transcript
            .push_user(format!("Turn {turn}: trace the retry path"));
        if turn % 5 == 0 {
            let id = format!("tool-{turn}");
            screen.transcript.start_tool(
                id.clone(),
                "read_file",
                format!("src/m_{}.rs", turn % 40),
            );
            let output: String = (1..=6)
                .map(|line| format!("{line}: line {line} of turn {turn}\n"))
                .collect();
            screen
                .transcript
                .finish_tool(&id, "read_file", false, output, None, 12);
        }
        let needle = if turn == 137 {
            format!("\n{WINDOW_NEEDLE} lives here.")
        } else {
            String::new()
        };
        screen.transcript.push_assistant(format!(
            "### Turn {turn}\n\nRetry keeps `attempt` local and resets it on success.{needle}\n\n```rust\nfn turn_{turn}() -> u32 {{ {} }}\n```\n\nA closing sentence for turn {turn}.",
            turn % 7
        ));
    }
}

#[test]
fn two_hundred_turns_stay_scrollable_searchable_and_approvable_at_every_width() {
    use std::time::Instant;

    for width in [60u16, 80, 120, 160] {
        let mut screen = test_screen();
        seed_long_conversation(&mut screen, 200);
        let entries = screen.transcript.len();
        assert_eq!(entries, 440, "200 turns and 40 tool cards");
        screen.scroll_to_bottom();
        screen.highlight.set(None);
        screen.transcript.set_details(false);
        screen.theme = Theme::default();
        screen.sidebar = true;
        let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
        screen.transcript.reset_entry_renders();
        term.draw(|f| screen.draw(f)).unwrap();
        assert!(
            screen.transcript.entry_renders() <= 60,
            "{width}: the first frame rendered {} entries",
            screen.transcript.entry_renders()
        );
        let rows = frame_rows(&term);
        assert!(
            rows.iter().all(|row| row.width() == usize::from(width)),
            "{width}: rows must fit the terminal"
        );
        let tail = rows.join("\n").to_lowercase();
        assert!(tail.contains("turn 199"), "{width}: tail lost\n{tail}");
        assert!(
            screen.transcript.cached_entries() <= 48,
            "{width}: only the viewport may keep styled rows, got {}",
            screen.transcript.cached_entries()
        );

        // search jumps to the middle of the history and lands on its entry
        let hits = screen.transcript.search(WINDOW_NEEDLE);
        assert_eq!(hits.len(), 1, "{width}");
        let hit = hits[0].entry;
        screen.search = Search {
            query: WINDOW_NEEDLE.into(),
            hits,
            cursor: 0,
        };
        assert_eq!(screen.step_search(1), Some(hit));
        screen.scroll_to_entry(hit);
        screen.highlight.set(Some(hit));
        screen.transcript.reset_entry_renders();
        term.draw(|f| screen.draw(f)).unwrap();
        assert!(
            screen.transcript.entry_renders() <= 60,
            "{width}: a search jump rendered {} entries",
            screen.transcript.entry_renders()
        );
        assert_eq!(
            screen.reading.get().expect("scrolled").entry,
            hit,
            "{width}"
        );
        assert!(
            frame_rows(&term).join("\n").contains(WINDOW_NEEDLE),
            "{width}: the searched entry is not on screen"
        );

        // a resize re-anchors on the same entry at every width
        for other in [60u16, 80, 120, 160] {
            let mut resized = Terminal::new(TestBackend::new(other, 24)).unwrap();
            screen.transcript.reset_entry_renders();
            resized.draw(|f| screen.draw(f)).unwrap();
            assert!(
                screen.transcript.entry_renders() <= 60,
                "{width} -> {other}: a resize rendered {} entries",
                screen.transcript.entry_renders()
            );
            assert_eq!(
                screen.reading.get().unwrap().entry,
                hit,
                "{width} -> {other}: reading position moved"
            );
            assert_eq!(screen.transcript.len(), entries);
        }

        // theme, preview density, sidebar and feedback change presentation
        // only: no conversation records, no lost reading position
        for name in ThemeName::ALL {
            screen.theme = Theme::for_name(name);
            screen.transcript.set_details(name == ThemeName::Light);
            screen.flash("Copied");
            screen.transcript.reset_entry_renders();
            term.draw(|f| screen.draw(f)).unwrap();
            assert!(
                screen.transcript.entry_renders() <= 60,
                "{width}/{name:?}: a presentation change rendered {} entries",
                screen.transcript.entry_renders()
            );
            assert_eq!(screen.transcript.len(), entries, "{width}/{name:?}");
            assert_eq!(screen.reading.get().unwrap().entry, hit, "{width}/{name:?}");
        }
        screen.theme = Theme::default();
        screen.transcript.set_details(false);
        screen.sidebar = !screen.sidebar;
        term.draw(|f| screen.draw(f)).unwrap();
        assert_eq!(screen.transcript.len(), entries);
        assert_eq!(screen.reading.get().unwrap().entry, hit);
        assert!(
            screen.transcript.search("Copied").is_empty(),
            "feedback must stay out of the conversation"
        );

        // A nested code reader must not move the 200-turn transcript or
        // invalidate the searched entry when returning through both layers.
        screen.open_transcript_entry(hit);
        term.draw(|f| screen.draw(f)).unwrap();
        assert!(frame_rows(&term).join("\n").contains("match 1/1"));
        screen.reader_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        term.draw(|f| screen.draw(f)).unwrap();
        assert!(frame_rows(&term).join("\n").contains("fn turn_137()"));
        for _ in 0..2 {
            screen.reader_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            term.draw(|f| screen.draw(f)).unwrap();
        }
        assert!(screen.overlay.is_none());
        assert_eq!(screen.reading.get().unwrap().entry, hit);
        assert_eq!(screen.new_lines.get(), 0);

        // typing redraws the same history (no re-render of the tail into it)
        screen.input.insert_str("h");
        term.draw(|f| screen.draw(f)).unwrap();
        assert_eq!(screen.transcript.len(), entries);
        assert_eq!(screen.input.text, "h");
        screen.input.clear();

        // cancelling stays visible with the long history in place
        screen.busy = true;
        screen.started.set(Some(Instant::now()));
        let flag = std::sync::atomic::AtomicBool::new(false);
        handle_work_area_escape(&mut screen, Some(&flag));
        assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
        term.draw(|f| screen.draw(f)).unwrap();
        assert!(
            frame_rows(&term).join("\n").contains("Cancelling"),
            "{width}: cancel state not shown"
        );
        screen.cancelling = false;

        // an approval queued while the transcript is scrolled is drawn and
        // kept, not overwritten by the next frame
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let approval_needle = format!("APPROVAL-{width}");
        let summary = format!("{approval_needle} cargo test");
        screen.push_approval(PendingApproval {
            ask: ApprovalAsk {
                id: next_ask_id(),
                task: 1,
                origin: AskOrigin::Main,
                tool: "run_command".into(),
                summary: summary.clone(),
                reply: tx,
            },
            reason_mode: false,
            reason: String::new(),
            scroll: 0,
        });
        term.draw(|f| screen.draw(f)).unwrap();
        assert_eq!(screen.approvals.len(), 1, "{width}: approval lost");
        assert!(
            frame_rows(&term).join("\n").contains(&approval_needle),
            "{width}: approval not on screen"
        );
        let yes = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        crate::agent::tui::approval::handle_approval(&mut screen, &yes);
        assert!(matches!(rx.try_recv(), Ok(crate::tools::Decision::Allow)));
        assert!(screen.approvals.is_empty());
        term.draw(|f| screen.draw(f)).unwrap();
        assert!(!frame_rows(&term).join("\n").contains(&approval_needle));
        assert_eq!(screen.transcript.len(), entries + 1, "one verdict");
    }
}

#[test]
#[ignore]
fn benchmark_transcript_window() {
    use std::time::{Duration, Instant};

    fn median(mut samples: Vec<Duration>) -> Duration {
        samples.sort_unstable();
        samples[samples.len() / 2]
    }

    let turns = 200;
    for width in [60u16, 80, 120, 160] {
        let mut screen = test_screen();
        seed_long_conversation(&mut screen, turns);
        let entries = screen.transcript.len();
        let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
        screen.scroll_to_bottom();
        screen.transcript.reset_entry_renders();
        let started = Instant::now();
        term.draw(|f| screen.draw(f)).unwrap();
        let first_frame = started.elapsed();
        let first_renders = screen.transcript.entry_renders();

        // every frame moves the viewport, so each draw must render its window
        screen.scroll_up(120);
        term.draw(|f| screen.draw(f)).unwrap();
        let mut samples = Vec::with_capacity(40);
        for _ in 0..40 {
            let started = Instant::now();
            screen.scroll_up(1);
            term.draw(|f| screen.draw(f)).unwrap();
            samples.push(started.elapsed());
        }
        let scroll_median = median(samples.clone());
        let scroll_max = *samples.iter().max().unwrap();

        let started = Instant::now();
        let hits = screen.transcript.search(WINDOW_NEEDLE);
        screen.scroll_to_entry(hits[0].entry);
        term.draw(|f| screen.draw(f)).unwrap();
        let search_jump = started.elapsed();
        screen.search = Search {
            query: WINDOW_NEEDLE.into(),
            cursor: 0,
            hits,
        };
        let started = Instant::now();
        screen.open_transcript_entry(screen.search.hits[0].entry);
        term.draw(|f| screen.draw(f)).unwrap();
        screen.reader_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::SHIFT));
        term.draw(|f| screen.draw(f)).unwrap();
        screen.close_overlay();
        term.draw(|f| screen.draw(f)).unwrap();
        let reader = started.elapsed();

        screen.theme = Theme::for_name(ThemeName::Light);
        screen.transcript.reset_entry_renders();
        let started = Instant::now();
        term.draw(|f| screen.draw(f)).unwrap();
        let theme_switch = started.elapsed();
        let theme_renders = screen.transcript.entry_renders();
        screen.theme = Theme::default();
        // warm the default theme so the append timing measures one new entry,
        // not a width/theme relayout
        term.draw(|f| screen.draw(f)).unwrap();

        screen.scroll_to_bottom();
        let before = screen.transcript.len();
        screen.transcript.push_user("benchmark follow-up");
        screen.transcript.push_assistant("benchmark answer");
        screen.transcript.reset_entry_renders();
        let started = Instant::now();
        term.draw(|f| screen.draw(f)).unwrap();
        let append = started.elapsed();
        let append_renders = screen.transcript.entry_renders();

        let started = Instant::now();
        screen.input.insert_str("x");
        term.draw(|f| screen.draw(f)).unwrap();
        let keystroke = started.elapsed();
        screen.input.clear();

        println!(
            "turns={turns} entries={entries} width={width} first={first_frame:?} \
             first_renders={first_renders} scroll_median={scroll_median:?} \
             scroll_max={scroll_max:?} search={search_jump:?} theme={theme_switch:?} \
             theme_renders={theme_renders} append={append:?} append_renders={append_renders} \
             key={keystroke:?} reader={reader:?}"
        );
        assert_eq!(screen.transcript.len(), before + 2);
    }
}

#[test]
fn finishing_a_tool_card_remeasures_and_shows_its_output() {
    let mut s = test_screen();
    for index in 0..30 {
        s.transcript.push_assistant(format!("filler {index}"));
    }
    s.transcript.start_tool("job", "run_command", "cargo test");
    let tool_entry = s.transcript.len() - 1;
    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let running_rows = s
        .transcript
        .entry_rows(s.theme, s.body_width.get(), tool_entry);
    assert!(
        !frame_rows(&term).join("\n").contains("all green"),
        "a running card has no output yet"
    );

    s.transcript.finish_tool(
        "job",
        "run_command",
        false,
        "exit code: 0\n--- stdout ---\nall green\n--- stderr ---\n\n--- end (5 ms) ---",
        None,
        5,
    );
    term.draw(|f| s.draw(f)).unwrap();
    assert!(
        frame_rows(&term).join("\n").contains("all green"),
        "the finished card's preview must be rendered"
    );
    let finished_rows = s
        .transcript
        .entry_rows(s.theme, s.body_width.get(), tool_entry);
    assert_eq!(
        finished_rows,
        running_rows + 1,
        "one more preview row, measured once"
    );
    assert!(s.transcript.cached_entries() <= 48);
}

#[test]
fn windowed_rows_match_the_full_render_at_any_offset() {
    fn line_text(line: &ratatui::text::Line<'static>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    let mut transcript = crate::agent::tui::transcript::Transcript::new();
    transcript.push_user("first **question** with enough words to wrap a few times");
    transcript.push_assistant("# answer\n\n- one\n- two\n\n```rust\nfn x() {}\n```");
    transcript.start_tool("a", "run_command", "cargo test");
    transcript.finish_tool(
        "a",
        "run_command",
        false,
        "exit code: 0\n--- stdout ---\nok\n--- stderr ---\n\n--- end (2 ms) ---",
        None,
        2,
    );
    transcript.push_rule("turn one");
    for index in 0..12 {
        transcript.push_assistant(format!("para {index} {}", "word ".repeat(9)));
    }
    transcript.start_tool("b", "read_file", "src/lib.rs");
    transcript.finish_tool(
        "b",
        "read_file",
        false,
        "1: fn a() {}\n2: fn b() {}",
        None,
        3,
    );
    transcript.push_user("closing question");

    let theme = Theme::default();
    for width in [17u16, 60, 80, 120] {
        let full = transcript.rendered(theme, width);
        let total = full.lines.len();
        // Tail: a viewport of N rows anchored N rows above the bottom shows
        // exactly the last N rows of the full render.
        for rows in [1usize, 7, total.min(24)] {
            let top = transcript.anchor_from_bottom(theme, width, rows);
            let window = transcript.viewport(theme, width, top, rows);
            let expected: Vec<String> = full
                .lines
                .iter()
                .skip(total - rows)
                .take(rows)
                .map(line_text)
                .collect();
            let got: Vec<String> = window.lines.iter().map(line_text).collect();
            assert_eq!(got, expected, "width {width}, tail rows {rows}");
            let expected_owner: Vec<usize> = full
                .owner
                .iter()
                .skip(total - rows)
                .take(rows)
                .copied()
                .collect();
            assert_eq!(
                window.owner, expected_owner,
                "width {width}, tail rows {rows}: mouse owners"
            );
        }
        // Anchored at every entry, the viewport matches the full render. The
        // block's row 0 is the separator row, which the full render leaves
        // unowned, so the comparison starts one row earlier for prose after a
        // tool.
        for entry in 0..transcript.len() {
            let start = full.starts[entry];
            let separator =
                usize::from(start > 0 && full.owner.get(start - 1).copied() == Some(usize::MAX));
            let rows = 7;
            let window = transcript.viewport(theme, width, (entry, 0), rows);
            let expected: Vec<String> = full
                .lines
                .iter()
                .skip(start - separator)
                .take(rows)
                .map(line_text)
                .collect();
            let got: Vec<String> = window.lines.iter().map(line_text).collect();
            assert_eq!(got, expected, "width {width}, entry {entry}");
            let expected_owner: Vec<usize> = full
                .owner
                .iter()
                .skip(start - separator)
                .take(rows)
                .copied()
                .collect();
            assert_eq!(
                window.owner, expected_owner,
                "width {width}, entry {entry}: mouse owners"
            );
        }
    }
}
