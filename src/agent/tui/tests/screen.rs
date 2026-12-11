use ratatui::backend::{Backend, TestBackend};
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Position;
use ratatui::Terminal;
use unicode_width::UnicodeWidthStr;

use super::{frame_rows, screen_text, test_screen};
use crate::agent::tui::approval::PendingApproval;
use crate::agent::tui::composer::ComposerAction;
use crate::agent::tui::overlay::{self, Help, Overlay, Palette, Picker, Search, Sessions};
use crate::agent::tui::render::short_model;
use crate::agent::tui::runtime::{handle_browse, handle_work_area_escape};
use crate::agent::tui::theme::Theme;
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
    s.remember_search(hits, 0);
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
fn empty_composer_has_only_a_prompt_between_its_borders() {
    let s = test_screen();
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(
        rows[17].starts_with('╭') && rows[17].ends_with('╮'),
        "{rows:?}"
    );
    assert_eq!(rows[18].trim_matches('│').trim(), "❯");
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
    assert_eq!(action_at(&s, "Working"), None);
    assert_eq!(action_at(&s, "stub-provider"), None);
    assert_eq!(action_at(&s, "balanced"), None);
    s.busy = false;
    s.queue_paused = true;
    s.queued.push_back("follow-up".into());
    assert_eq!(
        action_at(&s, "Resume queue (1)"),
        Some(ComposerAction::Command("queue resume"))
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
    assert!(rows[21].contains("Working 0s"), "{rows:?}");
    assert_eq!(rows[22].trim_matches('│').trim(), "❯");
    assert!(rows[23].starts_with('╰'), "{rows:?}");
}

#[test]
fn welcome_says_three_things_and_no_catalog() {
    let mut s = test_screen();
    s.cwd = "D:/Code/init/kazi".into();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(text.contains("kazi"), "{text}");
    assert!(text.contains("D:/Code/init/kazi"), "{text}");
    assert!(
        text.contains("explain the layout of this project"),
        "{text}"
    );
    // a welcome is not a command catalog, and not a numbered menu
    for noise in ["/model", "/sessions", "/permission", "1  explain"] {
        assert!(!text.contains(noise), "welcome lists {noise}:\n{text}");
    }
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
    assert!(matches!(s.overlay, Some(Overlay::Receipt(panel)) if panel.id == 7));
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
    s.focus.set(s.transcript.last_tool());
    assert!(!s.quit, "opening browse never quits");
    assert_eq!(s.focus.get(), Some(2), "focus starts on the newest card");

    handle_browse(&mut s, &key(KeyCode::Char('k')));
    assert_eq!(s.focus.get(), Some(1), "k steps back one card");
    handle_browse(&mut s, &key(KeyCode::Char('g')));
    assert_eq!(s.focus.get(), Some(0), "g jumps to the first card");
    handle_browse(&mut s, &key(KeyCode::Char('G')));
    assert_eq!(s.focus.get(), Some(2), "G jumps to the newest card");

    handle_browse(&mut s, &key(KeyCode::Enter));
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
fn pill_reports_new_rows_and_is_clickable() {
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
    s.scroll.set(9);
    s.new_lines.set(7);
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let frame = frame_rows(&term).join("\n");
    assert!(frame.contains("new · Ctrl+End"), "pill drawn:\n{frame}");
    assert!(frame.contains("Browse"), "{frame}");
    // the pill remembers its own hit box so a click can re-follow the tail
    let pill = s.pill_rect.get().expect("pill hit box");
    assert_eq!(pill.height, 1);
    s.scroll_to_bottom();
    assert!(!s.pill_visible(), "following the tail hides the pill");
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
fn clicking_a_tool_card_opens_its_output_without_expanding_the_conversation() {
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
    // simulate the click dispatch exactly like the event loop does
    let idx = owners.get(row).copied().unwrap();
    let before = s.transcript.rendered(s.theme, 69).lines.len();
    s.open_transcript_entry(idx);
    term.draw(|f| s.draw(f)).unwrap();
    let Some(Overlay::Output(view)) = &mut s.overlay else {
        panic!("tool click should open the output viewer");
    };
    view.scroll_rows(isize::MAX);
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(
        text.contains("row 20"),
        "the viewer reaches the last line:\n{text}"
    );
    s.close_overlay();
    assert_eq!(s.transcript.rendered(s.theme, 69).lines.len(), before);
}

#[test]
fn key_help_and_commands_stay_in_sync() {
    // every key binding in the help overlay is non-empty
    for (key, what) in overlay::KEY_BINDINGS {
        assert!(!key.is_empty() && !what.is_empty());
    }
    let help = overlay::help_lines(Theme::default());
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
