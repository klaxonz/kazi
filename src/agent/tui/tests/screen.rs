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
use crate::agent::tui::runtime::{handle_browse, handle_work_area_escape, stop_current_task};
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
    assert_eq!(hit.step, 2);
    assert!(
        !s.overlay_click(Position::new(hit.area.x, hit.area.y + 1)),
        "the spacer is not an item"
    );
    assert!(s.overlay_click(Position::new(hit.area.x, hit.area.y + 2 * hit.step)));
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
        intent: None,
        arguments: serde_json::Value::Null,
        id: "t1".into(),
        name: "read_file".into(),
        summary: "src/main.rs".into(),
    });
    s.consume(AgentEvent::ToolEnd {
        command_record: None,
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
            intent: None,
            arguments: serde_json::Value::Null,
            id: id.into(),
            name: "fetch_url".into(),
            summary: format!("https://example.test/{id}"),
        });
        screen.consume(AgentEvent::ToolEnd {
            command_record: None,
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
fn home_and_chat_open_on_the_same_empty_writing_line() {
    let mut s = test_screen();
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    for home in [true, false] {
        if !home {
            s.transcript.push_user("start");
        }
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        assert!(!rows[0].contains("tmp"));
        assert!(rows[18].contains("◎ stub-provider") && rows[18].contains("📁 tmp"));
        assert!(s.input.text.is_empty() && rows[17].trim().is_empty());
        assert_eq!(
            rows[19].split_whitespace().collect::<Vec<_>>(),
            ["╰─", "─╯"]
        );
        let cursor = term.backend_mut().get_cursor_position().unwrap();
        assert_eq!(cursor, Position::new(5, 19));
        assert!(s.composer_hits.borrow().at(cursor).is_none());
    }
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
fn composer_status_prioritizes_directory_permission_and_usage() {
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
        let header = &rows[0];
        let info = rows
            .iter()
            .find(|r| r.contains("Read-only"))
            .expect("permission mode");
        assert!(
            (header.contains("kazi") ^ info.contains("kazi")) && info.contains("6.4%"),
            "{width}: {header} / {info}"
        );
        assert!(
            !info.contains("Context") && !info.contains('●'),
            "{width}: {info}"
        );
        if width == 140 {
            assert!(
                info.contains("📁 kazi") && !info.contains("/workspaces"),
                "{info}"
            );
            assert!(
                info.contains("deepseek-v4.1-flash")
                    && info.contains('◕')
                    && !info.contains("high")
                    && !info.contains("magpie/")
                    && info.contains("1M"),
                "{info}"
            );
        } else {
            assert!(
                !info.contains("64k / 1M") && !info.contains("magpie/"),
                "{width}: {info}"
            );
        }
        if width == 48 {
            assert!(
                info.contains("deepseek") && rows[17].trim().is_empty(),
                "{info}"
            );
        }
    }
}

#[test]
fn composer_uses_the_active_palette_without_masking_warnings() {
    let mut s = test_screen();
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.cwd = "~/Code/kazi".into();
    s.git_branch = Some("main".into());
    s.mode = PermissionMode::Yolo;
    s.max_context = 60_000;
    let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
    for name in ThemeName::ALL {
        let t = Theme::for_name(name);
        s.theme = t;
        for (used, pct, fill) in [
            (14_400, "24%", t.accent),
            (46_260, "77.1%", t.warn),
            (51_000, "85%", t.err),
        ] {
            s.est_tokens = used;
            term.draw(|f| s.draw(f)).unwrap();
            let info = &frame_rows(&term)[18];
            let color = |label| term.backend().buffer()[position_of(&term, label)].fg;
            if t.ascii() {
                assert!(info.contains("default deepseek-v4.1-flash") && info.contains("git main"));
                assert!(info.is_ascii());
            } else {
                assert!(info.contains("📁 kazi  ⑂ main"), "{info}");
                for label in ["╭─", "◎", "deepseek-v4.1-flash", "⑂", "60k", "─╯"] {
                    assert_eq!(color(label), t.accent, "{name:?} {label}");
                }
                assert_eq!(color("━"), fill);
            }
            assert_eq!(color(pct), fill);
            assert_eq!(color("Auto-approve"), t.err);
        }
    }
}

#[test]
fn effort_is_a_stable_and_reversible_control() {
    let mut s = test_screen();
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    for (effort, mark) in [
        (Some("low"), "◔"),
        (None, "◎"),
        (Some("high"), "◕"),
        (Some("xhigh"), "●"),
        (Some("none"), "○"),
        (Some("custom"), "custom"),
    ] {
        s.reasoning_effort = effort.map(str::to_owned);
        for busy in [false, true] {
            s.busy = busy;
            term.draw(|f| s.draw(f)).unwrap();
            let dial = position_of(&term, mark);
            let model = position_of(&term, "stub-provider");
            assert_eq!(dial, Position::new(5, 18));
            assert_eq!(model.x, dial.x + mark.width() as u16 + 1);
            assert_eq!(
                s.composer_hits.borrow().at(dial),
                (!busy).then_some(ComposerAction::Effort)
            );
        }
    }
}

#[test]
fn status_fields_are_independent_and_only_render_once() {
    let mut s = test_screen();
    s.cwd = "/home/dev/work/project".into();
    s.workspace.project = "work/project".into();
    s.git_branch = Some("stable".into());
    s.mode = PermissionMode::Yolo;
    s.est_tokens = 6_000;
    s.transcript.push_user("keep the draft");
    s.input.insert_str("继续");
    for (width, height) in [(80, 24), (120, 34)] {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        for mask in 0..16 {
            let fields = &mut s.reading_prefs.fields;
            fields.project = mask & 1 != 0;
            fields.branch = mask & 2 != 0;
            fields.model = mask & 4 != 0;
            fields.usage = mask & 8 != 0;
            term.draw(|f| s.draw(f)).unwrap();
            let rows = frame_rows(&term);
            let text = format!("{}\n{}", rows[0], rows[height as usize - 2]);
            for (bit, marker) in [
                (1, "work/project"),
                (2, "⑂ stable"),
                (4, "stub-provider"),
                (4, "◎"),
                (8, "~10%"),
                (8, "60k"),
            ] {
                assert_eq!(
                    text.matches(marker).count(),
                    usize::from(mask & bit != 0),
                    "{width} mask={mask} marker={marker}\n{text}"
                );
            }
            assert!(text.contains("Auto-approve"), "{text}");
            assert_eq!(s.cwd, "/home/dev/work/project");
            assert!(rows[height as usize - 1].contains("继续"));
        }
    }
}

#[test]
fn hidden_usage_still_surfaces_context_warnings() {
    let mut s = test_screen();
    s.reading_prefs.fields.usage = false;
    s.mode = PermissionMode::Yolo;
    for width in [30, 80, 120] {
        let mut term = Terminal::new(TestBackend::new(width, 20)).unwrap();
        for (used, warning) in [(48_000, false), (6_000, true)] {
            s.est_tokens = used;
            s.budget_warning = warning;
            term.draw(|f| s.draw(f)).unwrap();
            let info = &frame_rows(&term)[18];
            assert!(info.contains("!~") && !info.contains("60k"), "{info}");
            assert!(
                info.contains(if width == 30 { "YOLO" } else { "Auto-approve" }),
                "{info}"
            );
            let pos = position_of(&term, "!~");
            assert_eq!(
                s.composer_hits.borrow().at(pos),
                Some(ComposerAction::Command("context"))
            );
        }
    }
}

#[test]
fn resizing_moves_the_project_and_its_click_target_together() {
    let mut s = test_screen();
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.cwd = "D:/Code/mine/kazi".into();
    s.git_branch = Some("main".into());
    s.mode = PermissionMode::Yolo;
    s.est_tokens = 46_260;
    s.transcript.push_user("keep the draft");
    s.input.insert_str("继续");
    let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
    for width in [120, 60, 100, 80, 210] {
        term.backend_mut().resize(width, 20);
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        assert_eq!(rows.join("\n").matches("⑂ main").count(), 1);
        let y = if width >= 100 { 18 } else { 0 };
        assert!(rows[y].contains("📁 kazi  ⑂ main"), "{}", rows[y]);
        assert!(!rows[y].contains("D:/Code"));
        assert!(rows[18].contains("◎ deepseek-v4.1-flash") && rows[18].contains("Auto-approve"));
        assert!(rows[18].contains("77.1%") && rows[18].contains("60k"));
        assert!(rows[19].contains("继续"));
        for label in ["📁", "kazi"] {
            assert_eq!(
                s.composer_hits.borrow().at(position_of(&term, label)),
                Some(ComposerAction::Directory)
            );
        }
    }
}

#[test]
fn a_sixty_column_draft_uses_padding_before_clipping_the_model() {
    let mut s = test_screen();
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.mode = PermissionMode::ReadOnly;
    s.input.insert_str("保留草稿\n确认第二行");
    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    for (max, used, pct, limit) in [
        (60_000, 540, "~0.9%", "60k"),
        (128_000, 20, "~<0.1%", "128k"),
    ] {
        s.max_context = max;
        s.est_tokens = used;
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        let row = &rows[17];
        let fields = row.split_whitespace().collect::<Vec<_>>();
        assert_eq!(
            &fields[1..6],
            &["◎", "deepseek-v4.1-flash", "Read-only", pct, limit],
            "{row}"
        );
        for (label, action) in [
            ("deepseek-v4.1-flash", ComposerAction::Command("model")),
            ("◎", ComposerAction::Effort),
            ("Read-only", ComposerAction::Permissions),
            (limit, ComposerAction::Command("context")),
        ] {
            assert_eq!(
                s.composer_hits.borrow().at(position_of(&term, label)),
                Some(action)
            );
        }
        assert!(rows[18].contains("保留草稿") && rows[19].contains("确认第二行"));
    }
}

#[test]
fn context_meter_keeps_the_effective_budget_and_marks_capped_estimates() {
    let mut s = test_screen();
    s.budget_warning = true;
    s.max_context = 60_000;
    s.est_tokens = 48_000;
    s.compaction_policy = crate::config::compaction::Policy::default().resolve(s.max_context);
    for width in [40, 60, 80, 120, 160] {
        let mut term = Terminal::new(TestBackend::new(width, 20)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let frame = frame_rows(&term).join("\n");
        assert!(frame.contains("!~80%") && frame.contains("60k"), "{frame}");
        assert_eq!(
            s.composer_hits.borrow().at(position_of(&term, "!~80%")),
            Some(ComposerAction::Command("context"))
        );
        assert!(
            !frame.contains(" left") && !frame.contains("compact "),
            "{frame}"
        );
        if width >= 60 {
            let marker = position_of(&term, "┃");
            assert_eq!(
                s.composer_hits.borrow().at(marker),
                Some(ComposerAction::Command("context"))
            );
            assert_eq!(term.backend().buffer()[marker].fg, s.theme.err);
        }
    }
}

#[test]
fn context_meter_tracks_resolved_thresholds_without_covering_the_fill() {
    use crate::config::compaction::{Mode, Policy};
    let mut s = test_screen();
    let mut term = Terminal::new(TestBackend::new(160, 20)).unwrap();
    // 24 columns consist of 23 progress cells and an independent tick.
    for (mode, budget, trigger, marker) in [
        (Mode::Percent, 100_000, 50, 12),
        (Mode::Percent, 100_000, 80, 18),
        (Mode::Tokens, 100_000, 70_000, 16),
        (Mode::Tokens, 200_000, 70_000, 8),
        (Mode::Auto, 100_000, 80, 21),
        (Mode::Tokens, 60_000, 70_000, 18),
    ] {
        s.max_context = budget;
        s.compaction_policy = Policy {
            mode,
            trigger,
            target: if mode == Mode::Tokens { 30_000 } else { 30 },
            ..Default::default()
        }
        .resolve(budget);
        let at = s.compaction_policy.trigger;
        for used in [0, 1, at - 1, at, at + 1, budget, budget + 1] {
            s.est_tokens = used;
            term.draw(|f| s.draw(f)).unwrap();
            let row = &frame_rows(&term)[18];
            let scale = row
                .split_whitespace()
                .find(|word| word.contains('┃'))
                .unwrap();
            assert_eq!(scale.chars().count(), 24, "{row}");
            assert_eq!(scale.chars().position(|c| c == '┃'), Some(marker), "{row}");
            let fill = ((used.min(budget) * 23 + budget / 2) / budget).max(u64::from(used > 0));
            assert_eq!(
                scale.replace('┃', ""),
                format!(
                    "{}{}",
                    "━".repeat(fill as usize),
                    "─".repeat(23 - fill as usize)
                ),
                "{row}"
            );
        }
    }
}

#[test]
fn context_meter_counts_successful_summaries_and_hides_disabled_ticks() {
    let mut s = test_screen();
    s.max_context = 100_000;
    s.est_tokens = 90_000;
    s.compaction_policy.policy.enabled = false;
    let mut term = Terminal::new(TestBackend::new(160, 20)).unwrap();
    for theme in [Theme::default(), Theme::for_name(ThemeName::Mono)] {
        s.theme = theme;
        s.compactions = 2;
        term.draw(|f| s.draw(f)).unwrap();
        let row = &frame_rows(&term)[18];
        let count = theme.glyph("×2", "x2");
        assert!(row.contains(&format!("100k {count}")), "{row}");
        let scale = row
            .split_once("~90% ")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        assert_eq!(
            scale,
            format!(
                "{}{}",
                theme.glyph("━", "#").repeat(22),
                theme.glyph("─", "-").repeat(2)
            )
        );
        assert_eq!(
            s.composer_hits.borrow().at(position_of(&term, count)),
            Some(ComposerAction::Command("context"))
        );
        s.compactions = 0;
        term.draw(|f| s.draw(f)).unwrap();
        assert!(!frame_rows(&term)[18].contains(count));
    }
}

#[test]
fn chat_keeps_its_reading_axis_and_only_prompts_for_relevant_actions() {
    let mut s = test_screen();
    s.git_branch = Some("feature/用户界面\nlong-path-with-a-lot-of-detail".into());
    s.model_provider = Some("magpie".into());
    s.provider_model = "auto/deepseek-chat".into();
    s.recent_models = vec!["other/deepseek-chat".into()];
    s.max_context = 128_000;
    s.est_tokens = 20;
    s.transcript.push_user("第一句");
    s.transcript.push_assistant("第一段");
    for (w, h) in [(60, 20), (80, 24), (120, 34), (210, 57)] {
        s.input.clear();
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        let x = position_of(&term, "第一句").x;
        assert_eq!(x, position_of(&term, "第一段").x);
        assert!(rows[usize::from(h) - 3].trim().is_empty(), "{rows:?}");
        let info = &rows[usize::from(h) - 2];
        let location = if w < 100 { &rows[0] } else { info };
        assert!(
            location.contains("⑂ ") && !location.contains('\n'),
            "{location}"
        );
        assert_eq!(rows.join("\n").matches("⑂ ").count(), 1);
        assert!(
            info.contains("<0.1%") && info.contains("128k") && info.contains("Edit"),
            "{info}"
        );
        if w >= 80 {
            assert!(info.contains("magpie/deepseek-chat"), "{info}");
            assert_eq!(
                s.composer_hits.borrow().at(position_of(&term, "F1")),
                Some(ComposerAction::key(KeyCode::F(1)))
            );
        }
        let last = &rows[usize::from(h) - 1];
        for text in ["Follow", "What should", "Commands", "Send", "Tab"] {
            assert!(!last.contains(text), "{last}");
        }
        s.input.insert_str("一行\n下一行");
        term.draw(|f| s.draw(f)).unwrap();
        assert_eq!(position_of(&term, "一行").x, x);
        assert_eq!(position_of(&term, "下一行").x, x);
        let hints = frame_rows(&term);
        assert!(hints[usize::from(h - 4)].trim().is_empty());
        assert!(!hints.join("\n").contains("Enter Send"));
        assert_eq!(
            s.shortcut_event(click_label(&term, "↑")),
            Event::Key(KeyCode::Enter.into())
        );
        assert_eq!(position_of(&term, "第一段").x, x);
    }
}

#[test]
fn hidden_answer_stats_do_not_silence_task_budget_warnings() {
    for (cost, warn) in [(0.79, false), (0.80, true), (1.01, true)] {
        let mut s = test_screen();
        s.begin_task("question");
        s.cost_limit = Some(1.);
        s.task_cost = Some(cost);
        s.transcript.push_assistant("answer");
        s.show_task_result(TaskStatus::Completed, None);
        s.busy = false;
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let text = frame_rows(&term).join("\n");
        assert_eq!(text.contains("task budget"), warn, "{text}");
    }
}

#[test]
fn a_receipt_retains_its_own_exact_usage_after_the_counters_reset() {
    use crate::agent::tui::transcript::{TaskAudit, TaskReceipt};
    let mut s = test_screen();
    s.current_task = 4;
    s.begin_task("What changed?");
    s.transcript.push_assistant("One line.");
    s.tokens_in = 2534;
    s.tokens_out = 123;
    s.cache_read = 841;
    s.task_cost = Some(0.0004);
    s.show_task_result(TaskStatus::Completed, None);
    s.finish_task_usage();
    s.busy = false;
    let receipt = s.transcript.task_receipt(4).unwrap();
    let encoded = serde_json::to_string(receipt).unwrap();
    let decoded: TaskReceipt = serde_json::from_str(&encoded).unwrap();
    let usage = decoded.audit.usage.unwrap();
    assert_eq!(
        usage.details(),
        "2534 in · 123 out · 841 cached · $0.000400"
    );
    let all = crate::config::Stats {
        elapsed: true,
        input: true,
        output: true,
        cache: true,
        cost: true,
    };
    for ascii in [true, false] {
        for width in 0..80 {
            assert!(usage.label(ascii, width, all).width() <= width);
        }
    }
    let old: TaskAudit = serde_json::from_str(r#"{"notes":[],"queued":false}"#).unwrap();
    assert!(old.usage.is_none());
    let mut hidden = Terminal::new(TestBackend::new(120, 34)).unwrap();
    hidden.draw(|f| s.draw(f)).unwrap();
    assert!(!frame_rows(&hidden).join("\n").contains("↑2.5k"));
    s.set_reading(crate::config::Reading {
        stats: all,
        ..Default::default()
    });
    let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(
        s.composer_hits.borrow().at(position_of(&term, "↑2.5k")),
        Some(ComposerAction::TaskDetails(4))
    );
    s.open_task_receipt(Some(4));
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(text.contains(&usage.details()), "{text}");
}

#[test]
fn plan_rail_costs_one_row_and_counts_overflow() {
    let mut s = test_screen();
    s.sidebar = false;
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
        let plan: Vec<&String> = rows.iter().filter(|r| r.contains("0/8 done")).collect();
        assert_eq!(
            plan.len(),
            1,
            "one rail row at {w}x{h}:\n{}",
            rows.join("\n")
        );
        assert!(plan[0].contains("0/8"), "{w}: {}", plan[0]);
        // the rail never pushes the composer off the screen
        assert!(
            rows[usize::from(h - 1)].trim().starts_with("╰─"),
            "{w}x{h} keeps the composer"
        );
    }
}

#[test]
fn composer_status_links_match_their_drawn_fields() {
    let mut s = test_screen();
    let mut term = Terminal::new(TestBackend::new(140, 12)).unwrap();
    let mut action_at = |screen: &crate::agent::tui::Screen, label: &str| {
        term.draw(|f| screen.draw(f)).unwrap();
        let position = position_of(&term, label);
        screen.composer_hits.borrow().at(position)
    };
    assert_eq!(action_at(&s, "tmp"), Some(ComposerAction::Directory));
    assert_eq!(action_at(&s, "Edit"), Some(ComposerAction::Permissions));
    assert_eq!(action_at(&s, "◎"), Some(ComposerAction::Effort));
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
    assert_eq!(action_at(&s, "■"), Some(ComposerAction::Stop));
    assert_eq!(
        action_at(&s, "Queue"),
        Some(ComposerAction::key(KeyCode::Enter))
    );
    let mut busy = Terminal::new(TestBackend::new(140, 12)).unwrap();
    busy.draw(|f| s.draw(f)).unwrap();
    let footer = &frame_rows(&busy)[9];
    assert!(!footer.contains("stub-provider") && !footer.contains('◎'));
    assert!(footer.trim().is_empty());
    assert!(frame_rows(&busy)[11].contains("Queue  ■"));
    // A stop click must reach the mouse handler, even when the editor
    // would consume Escape to dismiss a suggestion or restore a draft.
    let click = click_label(&busy, "■");
    assert_eq!(s.shortcut_event(click.clone()), click);
    assert_eq!(
        s.shortcut_event(click_label(&busy, "Queue")),
        Event::Key(KeyCode::Enter.into())
    );
    s.busy = false;
    s.queue_paused = true;
    s.queued.push_back("follow-up".into());
    busy.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&busy);
    let queue_y = s.body_area.get().bottom();
    assert!(rows[usize::from(queue_y)].contains("1 paused") && !rows[11].contains("1 paused"));
    assert_eq!(
        s.composer_hits
            .borrow()
            .at(Position::new(s.body_area.get().x + 3, queue_y)),
        Some(ComposerAction::Command("queue"))
    );
    s.overlay = Some(Overlay::Help(Help::default()));
    term.draw(|f| s.draw(f)).unwrap();
    assert!((0..140).all(|x| s.composer_hits.borrow().at(Position::new(x, 11)).is_none()));
}

#[test]
fn the_waiting_highlight_moves_at_the_reply_origin_without_moving_stop_or_caret() {
    let mut s = test_screen();
    s.begin_task("check");
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let cursor = term.backend_mut().get_cursor_position().unwrap();
    let stop = position_of(&term, "■");
    assert_eq!(stop.y, cursor.y);
    assert!(rows[21].trim().is_empty());
    assert_eq!(
        rows[23].split_whitespace().collect::<Vec<_>>(),
        ["╰─", "■", "─╯"]
    );
    let wait = position_of(&term, "✳ Thinking");
    let before = term.backend().buffer().clone();
    s.spinner.set(5);
    term.draw(|f| s.draw(f)).unwrap();
    let animated = frame_rows(&term);
    assert_eq!(
        animated[wait.y as usize].replace('✴', "✳"),
        rows[wait.y as usize]
    );
    assert_eq!(position_of(&term, "✴ Thinking"), wait);
    assert_eq!(term.backend_mut().get_cursor_position().unwrap(), cursor);
    assert_ne!(
        before[(wait.x + 5, wait.y)].fg,
        term.backend().buffer()[(wait.x + 5, wait.y)].fg
    );
    for x in 0..100 {
        assert_eq!(before[(x, 23)], term.backend().buffer()[(x, 23)]);
    }
    s.consume(AgentEvent::TextDelta {
        text: "checking".into(),
    });
    for tick in [0, 8, 16, 24] {
        s.spinner.set(tick);
        term.draw(|f| s.draw(f)).unwrap();
        assert_eq!(position_of(&term, "■"), stop);
        assert_eq!(position_of(&term, "checking"), wait);
        assert!(!frame_rows(&term).join("\n").contains("Thinking"));
        assert_eq!(term.backend().buffer()[stop], before[stop]);
        assert!(frame_rows(&term)[21].trim().is_empty());
        assert_eq!(term.backend_mut().get_cursor_position().unwrap(), cursor);
    }
    let flag = std::sync::atomic::AtomicBool::new(false);
    handle_work_area_escape(&mut s);
    handle_work_area_escape(&mut s);
    assert!(!s.cancelling && !flag.load(std::sync::atomic::Ordering::Relaxed));
    stop_current_task(&mut s, Some(&flag));
    term.draw(|f| s.draw(f)).unwrap();
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    assert!(frame_rows(&term)[21].contains("Cancelling"));
    assert!(!frame_rows(&term)[23].contains('■'));
    assert!(s.composer_hits.borrow().at(stop).is_none());
}

#[test]
fn the_stop_target_and_queue_action_never_cover_the_caret_or_a_wide_draft() {
    for theme in ThemeName::ALL {
        let mut s = test_screen();
        s.theme = Theme::for_name(theme);
        s.begin_task("check");
        let mark = s.theme.glyph("■", "[x]");
        for width in [20, 24, 44, 60, 80, 120, 210] {
            let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
            let body =
                super::super::ui::layout::workspace(ratatui::layout::Rect::new(0, 0, width, 24));
            let budget = usize::from(body.width - 7);
            for len in [1, budget.saturating_sub(7), budget, budget + 1, 2 * budget] {
                let text = format!("{}{}", "中".repeat(len / 2), "a".repeat(len % 2));
                s.input.set_text(text.clone());
                term.draw(|f| s.draw(f)).unwrap();
                let cursor = term.backend_mut().get_cursor_position().unwrap();
                let rows = frame_rows(&term);
                let visible = rows.iter().skip(18).cloned().collect::<Vec<_>>().join("");
                assert_eq!(visible.matches('中').count(), len / 2, "{width}: {rows:?}");
                assert!(visible.contains(mark) && visible.contains("Queue"));
                assert_eq!(s.input.text, text);
                assert_eq!(term.backend().buffer()[cursor].symbol(), " ");
                assert!(s.composer_hits.borrow().at(cursor).is_none());
                assert_eq!(
                    s.shortcut_event(click_label(&term, "Queue")),
                    Event::Key(KeyCode::Enter.into())
                );
                assert_eq!(
                    s.composer_hits.borrow().at(position_of(&term, mark)),
                    Some(ComposerAction::Stop)
                );
                let stop = position_of(&term, mark);
                assert_ne!(cursor, stop);
                let gap = Position::new(stop.x - 1, stop.y);
                assert!(s.composer_hits.borrow().at(gap).is_none());
                s.busy = false;
                term.draw(|f| s.draw(f)).unwrap();
                assert_eq!(term.backend_mut().get_cursor_position().unwrap(), cursor);
                assert_ne!(
                    s.composer_hits.borrow().at(stop),
                    Some(ComposerAction::Stop)
                );
                s.busy = true;
            }
        }
    }
}

#[test]
fn queue_stays_with_the_prompt_and_stops_with_the_current_turn() {
    let mut s = test_screen();
    s.sidebar = false;
    s.current_task = 1;
    s.begin_task("Review both handlers");
    s.input.insert_str("unsent draft");
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let before = frame_rows(&term)
        .iter()
        .position(|r| r.contains("unsent draft"))
        .unwrap();
    s.enqueue("Check accounts".into());
    s.enqueue("Check payments".into());
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    // Queuing a task never moves the editing line.
    let dock = before - 3;
    assert!(rows[dock].contains("1. Check accounts") && !rows[dock].contains("Alt+Up"));
    assert!(!rows.iter().any(|line| line.contains("Check payments")));
    assert!(rows[dock].contains("2 waiting"));
    assert!(rows[before].contains("unsent draft"));
    assert_eq!(
        s.composer_hits
            .borrow()
            .at(Position::new(s.body_area.get().x + 4, dock as u16)),
        Some(ComposerAction::Command("queue"))
    );
    stop_current_task(&mut s, None);
    assert!(s.queue_paused && s.cancelling);
    s.show_task_result(TaskStatus::Cancelled, None);
    s.busy = false;
    s.cancelling = false;
    assert!(s.next_queued_task().is_none());
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows.iter().any(|r| r.contains("2 paused")));
    assert!(rows[before].contains("Send now") && !rows[before].contains("Enter"));
    assert!(rows.iter().any(|row| row.contains("Alt+Down queue")));
    assert_eq!(
        s.composer_hits.borrow().at(position_of(&term, "Alt+Down")),
        Some(ComposerAction::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::ALT
        )))
    );
    assert_eq!(
        s.composer_hits.borrow().at(position_of(&term, "Send now")),
        Some(ComposerAction::key(KeyCode::Enter))
    );
    assert!(rows
        .iter()
        .any(|r| r.contains("Task cancelled") && r.contains("/retry edit")));
    assert_eq!(s.input.text, "unsent draft");
}

#[test]
fn undelivered_corrections_keep_session_identity_text_and_the_parked_caret() {
    let mut s = test_screen();
    s.busy = true;
    s.delivery.handle = Some(Default::default());
    s.input.set_text("未发草稿".into());
    s.input.set_cursor(2);
    s.cycle_delivery();
    s.route_draft("先读取\n再评估".into(), None);
    assert!(s.delivery_status().unwrap().contains("Steer pending"));
    assert!(s.queued.is_empty());
    assert!(s.finish_delivery().is_none());
    let id = s.session_name.clone();
    s.session_name = "elsewhere".into();
    assert!(s.delivery_status().is_none());
    s.session_name = id;
    assert!(s.delivery_status().unwrap().contains("Not delivered"));
    s.withdraw_delivery();
    assert_eq!(s.input.text, "先读取\n再评估");
    assert!(s.input.restore_draft());
    assert_eq!((s.input.text.as_str(), s.input.cursor), ("未发草稿", 2));
    assert!(!s.has_unsent_delivery());
}

#[test]
fn replacement_waits_for_confirmed_tool_results_and_never_retries_unknown_writes() {
    for confirmed in [false, true] {
        let mut s = test_screen();
        s.busy = true;
        s.delivery.handle = Some(Default::default());
        s.audit.tool_started(1, "call", "run_command", "compile");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        s.cycle_delivery();
        s.cycle_delivery();
        s.route_draft("check instead".into(), Some(&cancel));
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(s.queued.is_empty());
        if confirmed {
            s.audit.tool_ended("call", "done", false);
        }
        assert_eq!(
            s.finish_delivery().as_deref(),
            confirmed.then_some("check instead")
        );
        assert_eq!(s.has_unsent_delivery(), !confirmed);
        assert!(s.finish_delivery().is_none());
    }
}

#[test]
fn messages_submitted_during_shutdown_wait_for_resume() {
    let mut s = test_screen();
    s.busy = true;
    stop_current_task(&mut s, None);
    s.enqueue("More work".into());
    s.busy = false;
    s.cancelling = false;
    assert!(s.queue_paused && s.next_queued_task().is_none());
    s.queued[0].progress = crate::agent::tui::state::Progress::Interrupted;
    for sidebar in [true, false] {
        s.sidebar = sidebar;
        let mut terminal = Terminal::new(TestBackend::new(210, 57)).unwrap();
        terminal.draw(|frame| s.draw(frame)).unwrap();
        assert!(frame_rows(&terminal)
            .iter()
            .any(|r| r.contains("Interrupted") && r.contains("More work")));
    }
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
        .position(|line| line.contains("1 waiting"))
        .expect("queue dock");
    assert!(
        rows[row].contains("summarize the fetched sources"),
        "{rows:?}"
    );
    assert!(rows[row].contains("Queue"), "{rows:?}");
    assert_eq!(
        s.composer_hits.borrow().at(position_of(&term, "Queue")),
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
    assert!(
        text.contains("📁 kazi") && !text.contains("D:/Code/init"),
        "{text}"
    );
    assert_eq!(
        s.composer_hits.borrow().at(position_of(&term, "kazi")),
        Some(ComposerAction::Directory)
    );
    assert!(text.contains("Explain how this project works"), "{text}");
    // a welcome is not a command catalog, and not a numbered menu
    for noise in ["/model", "/sessions", "/permission", "1  explain"] {
        assert!(!text.contains(noise), "welcome lists {noise}:\n{text}");
    }
}

fn position_of(terminal: &Terminal<TestBackend>, label: &str) -> Position {
    let rows = frame_rows(terminal);
    let (row, line) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| row.contains(label))
        .unwrap_or_else(|| panic!("missing {label:?} in {}", rows.join("\n")));
    Position::new(line.split_once(label).unwrap().0.width() as u16, row as u16)
}

pub(super) fn click_label(terminal: &Terminal<TestBackend>, label: &str) -> Event {
    let pos = position_of(terminal, label);
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: pos.x,
        row: pos.y,
        modifiers: KeyModifiers::NONE,
    })
}

/// Verify the default view, mouse access to F1, and keyboard dismissal.
fn reveal_menu_keys(s: &mut crate::agent::tui::Screen, term: &mut Terminal<TestBackend>) {
    term.draw(|f| s.draw(f)).unwrap();
    let quiet = frame_rows(term);
    let before = s.overlay_hit.get().unwrap();
    assert!(before.footer.is_empty(), "{quiet:?}");
    let Event::Key(toggle) = s.shortcut_event(click_label(term, "F1")) else {
        panic!("menu help should be clickable");
    };
    assert_eq!(toggle.code, KeyCode::F(1));
    assert!(s.menu_key(toggle));
    term.draw(|f| s.draw(f)).unwrap();
    let open = s.overlay_hit.get().unwrap();
    assert!(!open.footer.is_empty() && open.area.height <= before.area.height);
    assert!(s.menu_key(KeyCode::F(1).into()));
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(frame_rows(term), quiet);
    let hidden = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: open.footer.x + 1,
        row: open.footer.y,
        modifiers: KeyModifiers::NONE,
    });
    // A parked draft reclaims the line for returning to the editor.
    // The hidden Enter action must never submit a choice.
    if s.overlay.as_ref().is_some_and(Overlay::is_docked) && !s.input.text.is_empty() {
        assert!(quiet[usize::from(open.footer.y)].contains("Draft"));
        assert_eq!(s.shortcut_event(hidden), Event::Key(KeyCode::Esc.into()));
    } else {
        assert_eq!(s.shortcut_event(hidden.clone()), hidden);
    }
    assert!(s.menu_key(toggle));
    term.draw(|f| s.draw(f)).unwrap();
}

#[test]
fn prompt_reuse_inserts_at_the_caret_without_submitting_or_replacing_a_draft() {
    let mut s = test_screen();
    s.transcript.push_user("refund policy");
    s.transcript.push_assistant("keep the key");
    s.input.insert_str("Check !");
    s.input.left();
    s.open_search();
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    reveal_menu_keys(&mut s, &mut term);
    let Event::Key(key) = s.shortcut_event(click_label(&term, "Tab insert")) else {
        panic!("missing Tab shortcut")
    };
    s.search_key(key);
    assert!(s.overlay.is_none() && !s.busy && s.queued.is_empty());
    assert_eq!(s.input.text, "Check refund policy!");
    s.input.undo();
    assert_eq!(s.input.text, "Check !");
    s.open_search();
    for ch in "key".chars() {
        s.search_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    s.search_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert!(s.overlay.is_some());
    assert_eq!(s.input.text, "Check !");
}

#[test]
fn a_long_picker_reclaims_the_whole_footer_and_keeps_the_last_choice_selected() {
    let mut s = test_screen();
    let names = (0..100).map(|i| format!("choice-{i:02}")).collect();
    s.overlay = Some(Overlay::Picker(Picker::new(
        "Providers",
        names,
        Some("choice-99"),
    )));
    for (w, h, gain) in [(60, 20, 2), (80, 24, 4), (120, 34, 4)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let quiet = s.overlay_hit.get().unwrap();
        let pos = position_of(&term, "❯");
        assert!(frame_rows(&term)[usize::from(pos.y)].contains("choice-99"));
        assert!(quiet.area.contains(pos) && quiet.footer.is_empty());
        assert!(s.menu_key(KeyCode::F(1).into()));
        term.draw(|f| s.draw(f)).unwrap();
        let open = s.overlay_hit.get().unwrap();
        assert_eq!(open.footer.height, 1);
        assert_eq!(quiet.shown, open.shown + gain, "{w}x{h}");
        assert_eq!(quiet.start + quiet.shown, 100);
        assert_eq!(open.start + open.shown, 100);
        assert!(s.menu_key(KeyCode::F(1).into()));
        term.draw(|f| s.draw(f)).unwrap();
        assert_eq!(pos, position_of(&term, "❯"));
        assert!(s.overlay_click(pos));
    }
}

#[test]
fn session_actions_work_with_mouse_at_both_widths() {
    for width in [60, 120] {
        let mut screen = test_screen();
        screen.overlay = Some(Overlay::Sessions(Sessions::sample()));
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        reveal_menu_keys(&mut screen, &mut terminal);
        for (label, code) in [
            ("F2 unstar", KeyCode::F(2)),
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
        reveal_menu_keys(&mut screen, &mut terminal);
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
        let quiet = frame_rows(&terminal).join("\n");
        assert!(
            quiet.contains("F8 retry") && !quiet.contains("F9 test"),
            "{quiet}"
        );
        assert_eq!(
            screen.shortcut_event(click_label(&terminal, "F8 retry")),
            Event::Key(KeyCode::F(8).into())
        );
        assert!(screen.menu_key(KeyCode::F(1).into()));
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        let view = frame_rows(&terminal).join("\n");
        for label in [
            "current · Unavailable",
            "backup · Ready",
            "Failed task #1",
            "Enter switches for this chat only.",
        ] {
            assert!(view.contains(label), "{view}");
        }
        for (label, code, modifiers) in [
            ("F8 retry", KeyCode::F(8), KeyModifiers::NONE),
            ("F9 test", KeyCode::F(9), KeyModifiers::NONE),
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
fn model_decisions_require_a_visible_unmodified_press() {
    use ratatui::crossterm::event::KeyEventKind;
    for number in 6..=8 {
        let mut screen = test_screen();
        super::snapshots::snap_models(&mut screen);
        let mut term = Terminal::new(TestBackend::new(40, 16)).unwrap();
        term.draw(|frame| screen.draw(frame)).unwrap();
        let overlay = screen.overlay.as_mut().unwrap();
        let modified = KeyEvent::new(KeyCode::F(number), KeyModifiers::CONTROL);
        assert!(!overlay.accepts_key(screen.overlay_hit.get(), modified, screen.theme));
        let Overlay::Picker(p) = overlay else {
            panic!()
        };
        p.request(number);
        let yes = KeyEvent::from(KeyCode::Char('y'));
        let mut tiny = Terminal::new(TestBackend::new(18, 6)).unwrap();
        tiny.draw(|frame| screen.draw(frame)).unwrap();
        assert!(screen.overlay_hit.get().is_none());
        let Some(Overlay::Picker(p)) = &mut screen.overlay else {
            panic!()
        };
        assert_eq!(
            p.decision(yes, screen.overlay_hit.get(), screen.theme),
            None
        );
        term.draw(|frame| screen.draw(frame)).unwrap();
        let hit = screen.overlay_hit.get();
        let Some(Overlay::Picker(p)) = &mut screen.overlay else {
            panic!()
        };
        for key in [
            KeyEvent::from(KeyCode::Enter),
            KeyEvent::new(yes.code, KeyModifiers::CONTROL),
            KeyEvent::new_with_kind(yes.code, KeyModifiers::NONE, KeyEventKind::Repeat),
        ] {
            assert_eq!(p.decision(key, hit, screen.theme), None);
            assert!(p.confirming());
        }
        let chosen = p.selected_model().unwrap().to_owned();
        assert_eq!(p.decision(yes, hit, screen.theme).unwrap().1, chosen);
        assert_eq!(p.decision(yes, hit, screen.theme), None);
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
fn text_only_interruptions_offer_continuation_and_regeneration() {
    let mut screen = test_screen();
    screen.queued.push_back("next".into());
    super::snapshots::snap_interrupted(&mut screen);
    assert!(screen.queue_paused);
    assert_eq!(screen.recovery_task(), Some(4));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let rows = frame_rows(&terminal).join("\n");
    assert!(
        rows.contains("Partial answer saved")
            && rows.contains("/retry continue")
            && rows.contains("/retry edit")
            && rows.contains("More"),
        "{rows}"
    );
    screen.open_task_receipt(None);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(!frame_rows(&terminal)
        .join("\n")
        .contains("may repeat earlier actions"));
}

#[test]
fn failed_tool_round_requires_review_even_without_a_checkpoint() {
    let mut screen = test_screen();
    screen.current_task = 7;
    screen.begin_task("test");
    screen.consume(AgentEvent::ToolStart {
        intent: None,
        arguments: serde_json::Value::Null,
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
    assert!(frame_rows(&terminal)[21].trim().is_empty());
    assert!(frame_rows(&terminal)[23].contains("■"));
}

#[test]
fn waiting_is_transient_and_offscreen_activity_does_not_move_the_reader() {
    let mut screen = test_screen();
    screen.begin_task("请检查这个项目");
    let mut terminal = Terminal::new(TestBackend::new(160, 27)).unwrap();
    screen.started.set(Some(
        std::time::Instant::now() - std::time::Duration::from_secs(3),
    ));
    terminal.draw(|f| screen.draw(f)).unwrap();
    let here = position_of(&terminal, "✳ Thinking");
    assert_eq!(here, Position::new(5, 4));
    assert!(frame_rows(&terminal)[4].contains("Thinking…  3s"));
    assert_eq!(screen.transcript.entries_len(), 1);
    assert_eq!(screen.hit_owner.borrow().as_slice(), &[0]);
    assert!(screen.transcript.streaming().is_empty());
    screen.consume(AgentEvent::TextDelta {
        text: "结论".into(),
    });
    terminal.draw(|f| screen.draw(f)).unwrap();
    assert_eq!(position_of(&terminal, "结论"), here);
    for i in 0..50 {
        screen.transcript.push_user(format!("Question {i}"));
    }
    screen.begin_task("next");
    terminal.draw(|f| screen.draw(f)).unwrap();
    screen.scroll_up(12);
    terminal.draw(|f| screen.draw(f)).unwrap();
    let anchor = screen.reading.get().unwrap().entry;
    for tick in [1, 9, 21] {
        screen.spinner.set(tick);
        terminal.draw(|f| screen.draw(f)).unwrap();
        let frame = frame_rows(&terminal).join("\n");
        assert!(
            frame.contains("Running") && frame.contains("■") && !frame.contains("Thinking"),
            "{frame}"
        );
        assert_eq!(screen.reading.get().unwrap().entry, anchor);
        assert_eq!(screen.new_lines.get(), 0);
    }
    screen.scroll_to_bottom();
    terminal.draw(|f| screen.draw(f)).unwrap();
    let rows = frame_rows(&terminal);
    assert!(
        rows[23].contains("Thinking") && !rows[24].contains("Running"),
        "{rows:?}"
    );
    screen.consume(AgentEvent::TextDelta {
        text: "next answer".into(),
    });
    terminal.draw(|f| screen.draw(f)).unwrap();
    assert!(frame_rows(&terminal)[23].contains("next answer"));
}

#[test]
fn summary_preview_takes_over_the_reply_row_and_survives_more_than_a_screen_of_deltas() {
    let mut s = test_screen();
    s.begin_task("查一下 sync.txt，同步超时是多少？");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|frame| s.draw(frame)).unwrap();
    let start = position_of(&term, "✳ Thinking");
    let stop = position_of(&term, "■");
    s.consume(AgentEvent::SummaryStart);
    s.consume(AgentEvent::SummaryDelta {
        text: "**核对同步配置**\n".into(),
    });
    for i in 0..40 {
        s.consume(AgentEvent::SummaryDelta {
            text: format!("正在核对配置文件中新写入的值，第 {i} 行。\n"),
        });
        term.draw(|frame| s.draw(frame)).unwrap();
        let rows = frame_rows(&term);
        let text = rows.join("\n");
        assert_eq!(position_of(&term, "✳"), start);
        assert_eq!(position_of(&term, "■"), stop);
        assert!(rows[start.y as usize].contains("核对同步配置"), "{text}");
        assert!(text.contains(&format!("第 {i} 行。")), "{text}");
        assert!(!text.contains("Thinking") && !text.contains("Running"));
        assert_eq!(s.transcript.entries_len(), 2);
    }
    s.consume(AgentEvent::SummaryEnd);
    term.draw(|frame| s.draw(frame)).unwrap();
    assert!(!frame_rows(&term).join("\n").contains("✳ Thinking"));
    s.consume(AgentEvent::TextDelta {
        text: "同步超时为".into(),
    });
    term.draw(|frame| s.draw(frame)).unwrap();
    let pos = position_of(&term, "Thinking summary");
    s.click_transcript(pos, KeyModifiers::NONE);
    s.consume(AgentEvent::TextDelta {
        text: " 15 秒。".into(),
    });
    term.draw(|frame| s.draw(frame)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(
        text.contains("核对同步配置") && text.contains("第 0 行。"),
        "{text}"
    );
    assert!(!text.contains("✳") && !text.contains("Thinking summary"));
    assert_eq!(s.transcript.streaming(), "同步超时为 15 秒。");
}

#[test]
fn summaries_do_not_drag_the_reader_or_repeat_after_cancellation() {
    let mut s = test_screen();
    for i in 0..24 {
        s.transcript.push_user(format!("Question {i}"));
        s.transcript.push_assistant(format!("answer {i}"));
    }
    s.begin_task("last");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|frame| s.draw(frame)).unwrap();
    s.scroll_up(24);
    term.draw(|frame| s.draw(frame)).unwrap();
    let before = frame_rows(&term);
    let anchor = s.reading.get().unwrap().entry;
    s.consume(AgentEvent::SummaryStart);
    for i in 0..12 {
        s.consume(AgentEvent::SummaryDelta {
            text: format!("progress {i}\n"),
        });
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(s.reading.get().unwrap().entry, anchor);
        assert_eq!(
            frame_rows(&term)[2].chars().take(60).collect::<String>(),
            before[2].chars().take(60).collect::<String>()
        );
    }
    assert!(s.new_lines.get() > 0);
    s.scroll_to_bottom();
    s.consume(AgentEvent::SummaryEnd);
    s.show_task_result(TaskStatus::Cancelled, None);
    s.busy = false;
    term.draw(|frame| s.draw(frame)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(!text.contains("✳") && !text.contains("■"), "{text}");
    assert_eq!(text.matches("Thinking summary").count(), 1, "{text}");
    s.begin_task("again");
    s.consume(AgentEvent::TextDelta {
        text: "plain answer".into(),
    });
    term.draw(|frame| s.draw(frame)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert_eq!(text.matches("Thinking summary").count(), 1);
    assert!(text.contains("plain answer"));
}

#[test]
fn changing_summary_visibility_keeps_the_current_turn_draft_and_scroll_position() {
    use crate::config::SummaryDisplay::*;
    let mut s = test_screen();
    s.input.set_text("draft before mode change".into());
    s.set_summary_display(Expanded);
    for i in 0..30 {
        s.transcript.push_user(format!("Question {i}"));
        s.transcript
            .summary_delta(&format!("Preview {i}\n{}", "public detail\n".repeat(32)));
        s.transcript.finish_summary();
        s.transcript.merge_summaries();
        s.transcript.push_assistant(format!("Answer {i}"));
    }
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|frame| s.draw(frame)).unwrap();
    let summary = 3 * 10 + 1;
    s.browse.set(true);
    s.focus.set(Some(summary));
    s.position_row(summary, 8, 0);
    term.draw(|frame| s.draw(frame)).unwrap();
    assert_eq!(s.reading.get().unwrap().entry, summary);
    s.set_summary_display(Hidden);
    term.draw(|frame| s.draw(frame)).unwrap();
    let rows = frame_rows(&term).join("\n");
    assert!(
        !rows.contains("public detail") && !rows.contains("Answer 29"),
        "{rows}"
    );
    assert_eq!(
        s.transcript.turn_number(s.reading.get().unwrap().entry),
        Some((11, 30))
    );
    assert_eq!(
        s.transcript.turn_number(s.focus.get().unwrap()),
        Some((11, 30))
    );
    s.scroll_to_entry(summary + 1);
    for mode in [Auto, Expanded, Hidden, Auto] {
        s.set_summary_display(mode);
        term.draw(|frame| s.draw(frame)).unwrap();
        assert_eq!(s.reading.get().unwrap().entry, summary + 1);
        assert_eq!(s.new_lines.get(), 0);
        assert_eq!(s.input.text, "draft before mode change");
    }
}

#[test]
fn activity_tracks_parallel_tools_and_the_first_response() {
    let mut screen = test_screen();
    screen.begin_task("read and test");
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let mut check = |state: &super::Screen| {
        terminal.draw(|frame| state.draw(frame)).unwrap();
        let rows = frame_rows(&terminal);
        assert!(rows[21].trim().is_empty());
        assert!(rows[23].contains("■"));
        assert!(!rows.join("\n").contains("Working"));
        let body = rows.join("\n");
        assert!(!body.contains("Receiving response") && !body.contains("Waiting for model"));
        body.matches("Thinking").count()
    };
    assert_eq!(check(&screen), 1);
    screen.consume(AgentEvent::TextDelta {
        text: "Checking".into(),
    });
    assert_eq!(check(&screen), 0);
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
            intent: None,
            arguments: serde_json::Value::Null,
            id: name.into(),
            name: name.into(),
            summary: "testing".into(),
        });
    }
    assert_eq!(check(&screen), 0);
    for (name, next) in [("read_file", 0), ("run_command", 1)] {
        screen.consume(AgentEvent::ToolEnd {
            command_record: None,
            id: name.into(),
            name: name.into(),
            is_error: false,
            preview: String::new(),
            output: String::new(),
            diff: None,
            elapsed_ms: 18,
        });
        assert_eq!(check(&screen), next);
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
    reveal_menu_keys(&mut screen, &mut terminal);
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
    // Keep the new receipt visible even if the turn takes less than a millisecond.
    screen.tokens_out = 1;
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
    let failure = position_of(&terminal, "Model unavailable");
    screen.click_transcript(failure, KeyModifiers::NONE);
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
fn send_button_yields_to_full_width_text_and_never_submits_a_command() {
    let mut s = test_screen();
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    s.input.set_text("短消息".into());
    terminal.draw(|frame| s.draw(frame)).unwrap();
    let button = position_of(&terminal, "↑");
    assert_eq!(button.y, 19);
    assert_eq!(
        s.composer_hits.borrow().at(button),
        Some(ComposerAction::key(KeyCode::Enter))
    );
    for value in ["界".repeat(24), "/c".into(), "/model".into(), "  ".into()] {
        s.input.set_text(value.clone());
        terminal.draw(|frame| s.draw(frame)).unwrap();
        assert!(s.composer_hits.borrow().at(button).is_none());
        assert!(frame_rows(&terminal)[19].contains(&value));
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
    let welcome = frame_rows(&terminal);
    for hint in [
        "Tab Example",
        "/ Commands",
        "@ Files",
        "F2 Settings",
        "Ctrl+R Sessions",
        "F1 Shortcuts",
    ] {
        assert!(!welcome.join("\n").contains(hint));
    }
    assert!(welcome[21].trim().is_empty());
    for (label, code) in [("Settings", KeyCode::F(2)), ("F1", KeyCode::F(1))] {
        let click = click_label(&terminal, label);
        assert_eq!(
            screen.shortcut_event(click),
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
        );
    }
    assert!(screen.can_choose_prompt());
    let first = position_of(&terminal, "Explain how this project works");
    assert_eq!(
        screen.composer_hits.borrow().at(first),
        Some(ComposerAction::Example(0))
    );
    screen.insert_example(0);
    assert!(screen.input.text.starts_with("Explain"));
    screen.next_prompt();
    assert!(screen.input.text.starts_with("Review"));
    assert!(!screen.busy && screen.transcript.is_empty());
    screen.input.undo();
    assert!(screen.input.text.starts_with("Explain"));
    screen.input.insert_str(" for a beginner");
    assert!(!screen.can_choose_prompt());
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(!frame_rows(&terminal).join("\n").contains("Tab Example"));
    assert!(frame_rows(&terminal)[21].trim().is_empty());
    let click = click_label(&terminal, "↑");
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
    assert!(frame_rows(&terminal)[17].trim().is_empty());
    assert!(screen.command_hit.get().is_some());
    assert!(screen.accept_suggestion());
    assert_eq!(screen.input.text, "/clear");
    assert!(
        screen.command_hints().is_empty(),
        "a completed command should not suggest itself"
    );
    assert!(!screen.accept_suggestion());
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    assert!(frame_rows(&terminal)[17].contains("Enter run"));
    screen.busy = true;
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let footer = &frame_rows(&terminal)[17];
    assert!(footer.contains("Wait for the task to finish") && !footer.contains("Enter run"));
    screen.input.set_text("read @src".into());
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let footer = &frame_rows(&terminal)[17];
    assert!(frame_rows(&terminal)[19].contains("Queue  ■") && footer.contains("Tab complete path"));
}

#[test]
fn sidebar_links_open_the_latest_change_and_drop_on_resize() {
    let mut screen = test_screen();
    screen.sidebar = true;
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
fn theme_switch_repaints_canvas_edges_and_editor_together() {
    let mut screen = test_screen();
    for (width, height) in [(270, 72), (80, 24), (32, 8)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        for name in ThemeName::ALL {
            screen.theme = Theme::for_name(name);
            // The backend receives only the first cell of a wide glyph.
            // Inspect the complete frame when checking every column.
            let buffer = terminal.draw(|frame| screen.draw(frame)).unwrap().buffer;
            for y in 0..height {
                for x in [0, width - 1] {
                    assert_eq!(
                        buffer[(x, y)].bg,
                        screen.theme.canvas(),
                        "{name:?} at {x},{y}"
                    );
                }
            }
            for x in 0..width {
                assert_eq!(buffer[(x, 0)].bg, screen.theme.canvas());
                if height > 8 {
                    assert_eq!(buffer[(x, height - 1)].bg, screen.theme.canvas());
                }
            }
            if height >= 9 {
                let corner = position_of(&terminal, screen.theme.glyph("╭─", "+-"));
                let buffer = terminal.backend().buffer();
                assert_eq!(buffer[(corner.x, corner.y)].fg, screen.theme.border_active);
                assert_eq!(buffer[(corner.x, corner.y)].bg, screen.theme.canvas());
            }
            if name == ThemeName::Mono {
                assert!(frame_rows(&terminal).join("\n").is_ascii());
            }
        }
    }
}

#[test]
fn double_width_project_cells_keep_the_canvas_in_both_positions() {
    let mut s = test_screen();
    s.cwd = "~/开发/项目".into();
    s.git_branch = Some("修复".into());
    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    for width in [120, 80, 120] {
        term.backend_mut().resize(width, 24);
        for name in [ThemeName::Dark, ThemeName::Light, ThemeName::Nord] {
            s.theme = Theme::for_name(name);
            let frame = term.draw(|f| s.draw(f)).unwrap();
            let y = if width == 80 { 0 } else { 22 };
            let label = "📁 项目  ⑂ 修复";
            let start = (0..width)
                .find(|&x| frame.buffer[(x, y)].symbol() == "📁")
                .unwrap();
            for x in start..start + label.width() as u16 {
                assert_eq!(
                    frame.buffer[(x, y)].bg,
                    s.theme.canvas(),
                    "{name:?} {x},{y}"
                );
            }
            assert_eq!(position_of(&term, label), Position::new(start, y));
            let mut x = start;
            for ch in label.chars() {
                assert_eq!(term.backend().buffer()[(x, y)].bg, s.theme.canvas());
                x += unicode_width::UnicodeWidthChar::width(ch).unwrap() as u16;
            }
        }
    }
}

#[test]
fn nord_distinguishes_normal_weight_questions_with_the_panel_surface() {
    let mut screen = test_screen();
    screen.theme = Theme::for_name(ThemeName::Nord);
    screen.transcript.push_user("question");
    screen.transcript.push_assistant("reply");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let row = |text| rows.iter().position(|r| r.contains(text)).unwrap() as u16;
    let buffer = term.backend().buffer();
    assert_ne!(screen.theme.panel_bg, screen.theme.canvas());
    let question = &buffer[(5, row("question"))];
    assert_eq!(question.bg, screen.theme.panel_bg);
    assert!(!question.modifier.contains(ratatui::style::Modifier::BOLD));
    assert!(!buffer[(5, row("reply"))]
        .modifier
        .contains(ratatui::style::Modifier::BOLD));
    assert_eq!(buffer[(5, row("reply"))].bg, screen.theme.canvas());
    screen.open_transcript_entry(1);
    term.draw(|f| screen.draw(f)).unwrap();
    assert_eq!(term.backend().buffer()[(1, 1)].bg, screen.theme.canvas());
    assert_eq!(term.backend().buffer()[(79, 22)].bg, screen.theme.canvas());
}

#[test]
fn question_panel_stays_inside_the_viewport_through_reflow_focus_and_clear() {
    use ratatui::style::Modifier;
    let mut s = test_screen();
    let log = format!(
        "{}\n\n> Sync failed\n  retry_count=3\nlast_error=timeout",
        "这段日志是什么意思？".repeat(8)
    );
    s.transcript.push_user(&log);
    s.transcript.push_assistant("### 诊断\n回答");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    for name in ThemeName::ALL {
        s.theme = Theme::for_name(name);
        for (width, sidebar) in [(80, false), (160, true), (120, false)] {
            s.sidebar = sidebar;
            s.jobs_running = usize::from(sidebar);
            term.backend_mut().resize(width, 24);
            // Backend diffs deliberately skip the second cell of wide glyphs.
            // Check both cells in the actual completed frame before diffing.
            let buf = term.draw(|f| s.draw(f)).unwrap().buffer.clone();
            let area = s.body_area.get();
            let y = position_of(&term, "这段日志").y;
            let last = position_of(&term, "last_error").y;
            assert_eq!(position_of(&term, "> Sync failed").x, area.x + 2);
            assert_eq!(position_of(&term, "retry_count").x, area.x + 4);
            assert_eq!(position_of(&term, "回答").x, area.x + 2);
            assert_eq!(buf[(area.x, y)].fg, s.theme.user);
            assert_eq!(buf[(area.x + 2, y)].fg, s.theme.text);
            for row in y..=last {
                for x in area.x..area.right() {
                    let cell = &buf[(x, row)];
                    assert_eq!(cell.bg, s.theme.panel_bg, "{name:?} {x},{row}");
                    assert!(!cell.modifier.contains(Modifier::BOLD));
                }
                assert_eq!(buf[(area.x - 1, row)].bg, s.theme.canvas());
                assert_eq!(buf[(area.right(), row)].bg, s.theme.canvas());
            }
            for row in last + 1..=position_of(&term, "回答").y {
                assert_eq!(buf[(area.x + 2, row)].bg, s.theme.canvas());
            }
            s.browse.set(true);
            s.focus.set(Some(0));
            let frame = term.draw(|f| s.draw(f)).unwrap();
            let cell = &frame.buffer[(area.right() - 1, y)];
            if name == ThemeName::Mono {
                assert!(cell.modifier.contains(Modifier::REVERSED));
            } else {
                assert_eq!(cell.bg, s.theme.sel_bg);
                assert_ne!(cell.bg, s.theme.panel_bg);
            }
            s.focus_input();
            let frame = term.draw(|f| s.draw(f)).unwrap();
            assert_eq!(frame.buffer[(area.right() - 1, y)].bg, s.theme.panel_bg);
            assert_eq!(s.transcript.prompt_at(0), Some(log.as_str()));
        }
    }
}

#[test]
fn input_box_renders_every_line() {
    let mut s = test_screen();
    s.input.insert_str("alpha\nbeta");
    let mut term = Terminal::new(TestBackend::new(60, 14)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows.iter().any(|r| r.contains("│  alpha")), "{rows:#?}");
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
    assert!(!s.click_input(Position::new(0, s.body_area.get().bottom())));
    assert!(s.click_input(Position::new(3, 11)));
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
fn clicking_a_slash_suggestion_selects_and_dispatches_the_row() {
    let mut s = test_screen();
    s.input.insert_str("/c");
    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let y = rows
        .iter()
        .position(|row| row.contains("/context"))
        .unwrap() as u16;
    let panel = s.command_hit.get().unwrap();
    assert!(!s.select_command_hint(Position::new(panel.area.right(), y)));
    assert_eq!(
        s.command_click(click_label(&term, "/context")),
        Event::Key(KeyCode::Enter.into())
    );
    assert!(!s.accept_suggestion());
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
    assert!(rows.contains("/model") && rows.contains("/settings") && rows.contains("/sessions"));
    assert!(!rows.contains("/quit") && !rows.contains("/rewind"));
    let Some(Overlay::Palette(palette)) = &mut s.overlay else {
        unreachable!()
    };
    palette.query = "rewind".into();
    assert_eq!(palette.selected_command().as_deref(), Some("/rewind"));

    s.overlay = Some(Overlay::Help(Help::default()));
    reveal_menu_keys(&mut s, &mut term);
    let rows = frame_rows(&term);
    let text = rows.join("\n");
    assert!(
        text.contains("Commands") && text.matches("Esc close").count() == 1,
        "{text}"
    );
    assert!(text.contains("/compact"), "help lists commands:\n{text}");
    assert!(rows.last().unwrap().contains("Tab shortcuts"));
    assert!(!text.contains("Draft") && !text.contains("Name or description"));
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
    assert!(frame_rows(&terminal).join("\n").contains("1 waiting"));
    screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
    screen.busy = false;
    assert!(screen.next_queued_task().is_none());
    screen.show_task_result(TaskStatus::Cancelled, None);
    reveal_menu_keys(&mut screen, &mut terminal);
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

    handle_work_area_escape(&mut s);
    handle_browse(&mut s, &key(KeyCode::Enter));
    assert!(matches!(&s.overlay, Some(Overlay::Receipt(panel)) if panel.id == 7));
    s.close_overlay();
    handle_browse(&mut s, &key(KeyCode::Esc));
    assert_eq!(s.input.text, "review the fixture next");
    assert_eq!(s.input.cursor, cursor);
    assert!(!s.browse.get());
}

#[test]
fn browse_turn_follows_tools_answers_and_pointer_without_counting_calls() {
    use ratatui::crossterm::event::KeyEvent;
    let mut s = test_screen();
    s.transcript.push_user("first");
    s.transcript.push_assistant("answer-one");
    s.transcript.push_user("second");
    s.transcript.push_assistant("intermediate");
    s.transcript.start_tool("read", "read_file", "src/foo.rs");
    s.transcript
        .finish_tool("read", "read_file", false, "read data", None, 10);
    s.transcript.push_assistant("answer-two");
    s.transcript.push_user("third");
    s.transcript.push_assistant("answer-three");
    let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
    let draw = |s: &mut crate::agent::tui::Screen, t: &mut Terminal<TestBackend>| {
        t.draw(|f| s.draw(f)).unwrap();
        frame_rows(t).join("\n")
    };
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    draw(&mut s, &mut term);
    handle_work_area_escape(&mut s);
    assert!(draw(&mut s, &mut term).contains("Turn 3/3"));
    handle_browse(&mut s, &key('['));
    let text = draw(&mut s, &mut term);
    assert!(
        text.contains("Turn 2/3") && text.contains("fold turn"),
        "{text}"
    );
    assert_eq!(s.focus.get(), Some(2));
    let bg = |text: &str| term.backend().buffer()[position_of(&term, text)].bg;
    assert_eq!(bg("second"), s.theme.sel_bg);
    assert_ne!(bg("answer-two"), s.theme.canvas());
    assert_ne!(bg("answer-two"), s.theme.sel_bg);
    assert_eq!(bg("answer-two"), bg("src/foo.rs"));
    assert_eq!(bg("answer-one"), s.theme.canvas());
    let pos = position_of(&term, "answer-one");
    s.click_transcript(pos, KeyModifiers::NONE);
    assert!(draw(&mut s, &mut term).contains("Turn 1/3"));
    handle_browse(&mut s, &key(']'));
    draw(&mut s, &mut term);
    handle_browse(&mut s, &key('z'));
    let folded = draw(&mut s, &mut term);
    assert!(
        !folded.contains("answer-two") && folded.contains("expand turn"),
        "{folded}"
    );
    handle_browse(&mut s, &key('a'));
    assert!(draw(&mut s, &mut term).contains("answer-two"));
    assert_eq!(s.focus.get(), Some(5));
    handle_browse(&mut s, &key('p'));
    assert_eq!(s.focus.get(), Some(2));
    handle_browse(&mut s, &KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
    assert!(draw(&mut s, &mut term).contains("Turn 3/3"));
    assert!(s.reading.get().is_none());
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
    assert_eq!(s.focus.get(), Some(2), "short groups start open");
    handle_browse(&mut s, &key(KeyCode::Char('g')));
    s.toggle_tools(0);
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
    assert!(
        frame.contains("↓ 7 new") && !frame.contains("Ctrl+End"),
        "{frame}"
    );
    assert!(
        frame.contains("i edit") && frame.contains("Enter"),
        "{frame}"
    );
    let Event::Mouse(click) = click_label(&term, "7 new") else {
        unreachable!()
    };
    assert_eq!(click.row, 21);
    assert_eq!(
        s.composer_hits
            .borrow()
            .at(Position::new(click.column, click.row)),
        Some(ComposerAction::Follow)
    );
    let mut narrow = Terminal::new(TestBackend::new(24, 16)).unwrap();
    narrow.draw(|frame| s.draw(frame)).unwrap();
    assert!(frame_rows(&narrow)[13].contains("i edit"));
    s.focus_input();
    s.busy = true;
    narrow.draw(|frame| s.draw(frame)).unwrap();
    assert!(frame_rows(&narrow)[15].contains('■'));
    assert!(frame_rows(&narrow)[13].contains("↓ 7 new"));
    s.scroll_to_bottom();
    term.draw(|frame| s.draw(frame)).unwrap();
    assert!(!frame_rows(&term).join("\n").contains("↓ 7 new"));
}

#[test]
fn browsing_leaves_the_draft_in_the_composer() {
    let mut s = test_screen();
    s.input.insert_str("unsent draft");
    handle_work_area_escape(&mut s);
    assert!(
        !s.browse.get(),
        "a blank conversation has no history to browse"
    );
    s.transcript.push_assistant("earlier reply");
    handle_work_area_escape(&mut s);
    let mut term = Terminal::new(TestBackend::new(120, 16)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows.iter().any(|r| r.contains("earlier reply")), "{rows:?}");
    assert!(rows[15].contains("╰─ unsent draft"), "{rows:?}");
    assert!(
        rows[13].contains("i edit") && !rows[13].contains("Enter Send"),
        "{rows:?}"
    );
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
        for col in [1, 7, s.body_area.get().x + 7, 195, 268] {
            s.click_transcript(Position::new(col, row), KeyModifiers::NONE);
            assert!(s.overlay.is_none(), "click at {col},{row} took focus");
        }
    }
    s.click_transcript(
        Position::new(s.body_area.get().x + 7, answer),
        KeyModifiers::CONTROL,
    );
    term.draw(|f| s.draw(f)).unwrap();
    let source = frame_rows(&term);
    let heading = position_of(&term, "Answer");
    let content = position_of(&term, "**answer marker**");
    assert!(heading.y < content.y);
    assert!(source[usize::from(content.y)].matches('文').count() >= 60);
    assert_eq!(
        source.join("").matches('文').count(),
        300,
        "reflow never drops a wide cell"
    );
    assert!(!source[71].contains("Esc back"));
    assert!(s.overlay_hit.get().unwrap().footer.is_empty());
    assert!(!source.join("\n").contains("question marker"));
    assert!(!source.join("\n").contains("live marker"));
    assert!(!source.join("\n").contains("unsent draft"));
    s.reader_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    term.draw(|f| s.draw(f)).unwrap();
    let code = frame_rows(&term);
    assert!(code
        .iter()
        .any(|r| r.trim_start().starts_with("Code · rust")));
    assert!(code.iter().any(|r| r.contains("let n = 1;")));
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
    let heading = position_of(&term, "Fetch https://example.test/6.json");
    let body = position_of(&term, "中");
    let tail = position_of(&term, "tail-6");
    assert!(heading.y < body.y && tail.y > body.y);
    assert!(page[usize::from(body.y)].matches('中').count() >= 60);
    assert_eq!(page.join("").matches('中').count(), 180);
    assert!(!page[71].contains("Esc back"));
    assert!(s.overlay_hit.get().unwrap().footer.is_empty());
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
        intent: None,
        arguments: serde_json::Value::Null,
        id: "a".into(),
        name: "run_command".into(),
        summary: "cargo test".into(),
    });
    let output: String = (1..=20).map(|i| format!("row {i}\n")).collect();
    s.consume(AgentEvent::ToolEnd {
        command_record: None,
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
    let card = Position::new(s.body_area.get().x + 4, s.body_area.get().y + row as u16);
    s.click_transcript(card, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    assert!(s.overlay.is_none());
    let expanded = frame_rows(&term);
    let preview = expanded.join("\n");
    assert!(
        preview.contains("row 11") && preview.contains("row 20") && !preview.contains("row 10"),
        "{preview}"
    );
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
    for height in [30, 38] {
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
        s.scroll_to_entry(60);
        s.scroll_up(4);
        let mut term = Terminal::new(TestBackend::new(60, height)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        for name in ["├─ one", "└─ two"] {
            let Event::Mouse(click) = click_label(&term, name) else {
                unreachable!()
            };
            s.click_transcript(Position::new(click.column, click.row), KeyModifiers::NONE);
            term.draw(|f| s.draw(f)).unwrap();
            let rows = frame_rows(&term);
            let body = s.body_area.get();
            if name == "├─ one" || height == 38 {
                assert!(rows[usize::from(body.y)].contains("history 56"), "{rows:?}");
            } else {
                // A second expansion is taller than the narrow viewport. Scroll
                // just enough to reach its last action without losing the first.
                assert!(rows[usize::from(body.bottom() - 1)].contains("Full output"));
            }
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
                    let Some(ComposerAction::Result(index)) = s.composer_hits.borrow().at(pos)
                    else {
                        panic!("wrong link at {pos:?}")
                    };
                    Some(index)
                })
                .collect::<Vec<_>>();
            assert_eq!(links, expected, "height={height}, scroll={scroll}");
        }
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
    for (group, keys) in overlay::KEY_BINDINGS {
        assert!(!group.is_empty() && !keys.is_empty());
        for (key, what) in *keys {
            assert!(!key.is_empty() && !what.is_empty());
        }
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
            intent: None,
            arguments: serde_json::Value::Null,
            id: "z".into(),
            name: "run_command".into(),
            summary: "cargo test".into(),
        });
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        for overlay in [
            Overlay::Palette(Palette::default()),
            Overlay::Edit(overlay::Editor::new(overlay::Field::Rename)),
            Overlay::Edit(overlay::Editor::new(overlay::Field::Output)),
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
                ..Default::default()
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
            selection: None,
            ask: ApprovalAsk {
                command: None,
                id: next_ask_id(),
                task: 1,
                origin: AskOrigin::Main,
                tool: "run_command".into(),
                summary: "$ git push --force\n  cwd: /tmp\nsecond".into(),
                reply: tx,
            },
            more: false,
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
        stop_current_task(&mut screen, Some(&flag));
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
            selection: None,
            ask: ApprovalAsk {
                command: None,
                id: next_ask_id(),
                task: 1,
                origin: AskOrigin::Main,
                tool: "run_command".into(),
                summary: summary.clone(),
                reply: tx,
            },
            more: false,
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
        assert_eq!(
            screen.transcript.len(),
            entries,
            "single-use approvals stay out of the conversation"
        );
        assert!(screen
            .audit
            .notes
            .iter()
            .any(|note| note.contains(&approval_needle)));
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
    let smart = frame_rows(&term).join("\n");
    assert!(
        smart.contains("✓ Command cargo test") && !smart.contains("all green"),
        "{smart}"
    );
    assert_eq!(
        s.transcript
            .entry_rows(s.theme, s.body_width.get(), tool_entry),
        running_rows
    );
    assert!(s.transcript.toggle_output(tool_entry));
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
        running_rows + 2,
        "one preview row and the lower border, measured once"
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
        // Count all leading gaps independently of the windowed renderer.
        for entry in 0..transcript.len() {
            let start = full.starts[entry];
            let separator = full.owner[..start]
                .iter()
                .rev()
                .take_while(|&&owner| owner == usize::MAX)
                .count();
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

#[test]
fn suggestions_own_the_empty_workspace_and_release_their_hits_when_closed() {
    let mut s = test_screen();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let Event::Mouse(click) = click_label(&term, "Settings") else {
        unreachable!()
    };
    let pos = Position::new(click.column, click.row);
    s.input.set_text("/c".into());
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(text.contains("/context") && !text.contains("Try an example"));
    assert!(s.composer_hits.borrow().at(pos).is_none());
    s.input.clear();
    term.draw(|f| s.draw(f)).unwrap();
    assert!(s.command_hit.get().is_none());
    assert!(s.composer_hits.borrow().at(pos).is_some());
}

#[test]
fn model_name_survives_an_oversized_provider_alias() {
    let mut s = test_screen();
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.model_provider = Some("很长的服务商别名".repeat(10));
    let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let pos = position_of(&term, "deepseek-v4.1-flash");
    assert_eq!(
        s.composer_hits.borrow().at(pos),
        Some(ComposerAction::Command("model"))
    );
    assert!(!frame_rows(&term)[usize::from(pos.y)].contains("很长"));
}

#[test]
fn narrow_header_still_links_the_model_when_only_its_name_fits() {
    let mut s = test_screen();
    s.provider_model = "deepseek-chat".into();
    s.model_provider = Some("a-long-provider-name".into());
    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let pos = position_of(&term, "deepseek-chat");
    assert_eq!(
        s.composer_hits.borrow().at(pos),
        Some(ComposerAction::Command("model"))
    );
    assert!(!rows[usize::from(pos.y)].contains("a-long-provider-name"));
}

#[test]
fn escape_dismisses_suggestions_before_a_running_task_and_tab_reopens_them() {
    let mut s = test_screen();
    s.busy = true;
    s.input.set_text("/he".into());
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let before = frame_rows(&term);
    assert!(before[21].trim().is_empty());
    assert!(s.command_hit.get().is_some());
    assert!(s.dismiss_completion());
    term.draw(|f| s.draw(f)).unwrap();
    assert!(s.command_hit.get().is_none());
    assert!(frame_rows(&term)[23].contains("■"));
    assert!(s.busy && !s.cancelling);
    assert_eq!(s.input.text, "/he");
    assert!(s.selected_suggestion().is_none() && s.ghost_completion().is_none());
    assert!(!s.dismiss_completion());
    assert!(s.complete_command_input());
    assert_eq!(s.input.text.trim(), "/help");
}

#[test]
fn palette_command_restores_the_original_edit_on_cancel_and_submit() {
    let mut s = test_screen();
    s.input.insert_str("review 文本");
    s.input.left();
    let cursor = s.input.cursor;
    for submit in [false, true] {
        s.input.stage_command("/status");
        assert_eq!(s.input.saved_draft(), ("review 文本", cursor));
        assert_eq!(s.input.text, "/status ");
        if submit {
            assert_eq!(s.input.submit().as_deref(), Some("/status"));
        } else {
            assert!(s.dismiss_completion());
        }
        assert_eq!(s.input.text, "review 文本");
        assert_eq!(s.input.cursor, cursor);
        assert!(!s.input.has_parked_draft());
    }
    assert!(s.input.undo());
    assert!(s.input.text.is_empty());
}

#[test]
fn docked_search_and_palette_keep_the_draft_and_route_shortcuts_to_the_panel() {
    let mut s = test_screen();
    s.input.set_text("keep this draft".into());
    for i in 0..16 {
        s.transcript.push_user(format!("question {i}"));
    }
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    for search in [true, false] {
        if search {
            s.open_search();
        } else {
            s.overlay = Some(Overlay::Palette(Palette::default()));
        }
        reveal_menu_keys(&mut s, &mut term);
        let hit = s.overlay_hit.get().unwrap();
        let rows = frame_rows(&term);
        assert_eq!(hit.footer.bottom(), 24);
        assert!((2..=6).contains(&hit.shown));
        let draft = position_of(&term, "keep this draft");
        assert!(hit.area.bottom() <= draft.y && draft.y < hit.footer.y);
        assert!(rows[usize::from(draft.y)].contains("Draft"));
        assert_eq!(
            s.shortcut_event(click_label(&term, "keep this draft")),
            Event::Key(KeyCode::Esc.into())
        );
        assert!(position_of(&term, if search { "Find" } else { "Command" }).y < hit.area.y);
        assert!(!rows[23].contains("Enter Send"));
        assert_eq!(
            s.shortcut_event(click_label(&term, "Esc close")),
            Event::Key(KeyCode::Esc.into())
        );
        assert_eq!(
            s.shortcut_event(click_label(
                &term,
                if search { "Enter jump" } else { "Enter run" }
            )),
            Event::Key(KeyCode::Enter.into())
        );
        if search {
            s.search_key(KeyCode::PageDown.into());
            assert!(matches!(&s.overlay,Some(Overlay::Search(p)) if p.cursor == hit.shown));
            s.search_key(KeyCode::End.into());
            assert!(matches!(&s.overlay,Some(Overlay::Search(p)) if p.cursor == 15));
        }
        s.close_overlay();
        assert_eq!(s.input.text, "keep this draft");
    }
}

#[test]
fn news_layout_keeps_titles_metrics_and_link_hits_together_after_resize() {
    let mut s = test_screen();
    s.session_name = "chat-9f1a2bc3".to_owned();
    let url = format!("https://example.org/{}", "long-path/".repeat(15));
    s.transcript.push_user("今天的新闻");
    s.transcript.push_assistant(format!("| # | 标题 | 分数 / 评论 |\n|---|---|---|\n| 1 | [视频 [video]]({url}) | 123 / 24 |\n| 2 | [第二项](https://example.org/other) | 1 / 4 |"));
    for (width, height) in [(210, 57), (160, 44), (108, 34)] {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        assert!(!rows.join("\n").contains("chat-9f1a2bc3"));
        assert!(!rows.join("\n").contains("https://"));
        let event = click_label(&term, "[video]");
        let Event::Mouse(mouse) = event else {
            panic!("expected a click")
        };
        let pos = Position::new(mouse.column, mouse.row);
        let hit = s.composer_hits.borrow().at(pos);
        assert_eq!(hit, Some(ComposerAction::Link(url.as_str().into())));
        s.link_pointer = Some(pos);
        term.draw(|f| s.draw(f)).unwrap();
        assert!(
            frame_rows(&term)[usize::from(s.body_area.get().bottom())].contains("Click to copy")
        );
        assert!(term.backend().buffer()[(pos.x, pos.y)]
            .modifier
            .contains(ratatui::style::Modifier::UNDERLINED));
        s.link_pointer = None;
        let row = &rows[pos.y as usize];
        assert!(row.contains("123 / 24"));
        assert!(s
            .composer_hits
            .borrow()
            .at(Position::new(
                row[..row.find("123 / 24").unwrap()].width() as u16,
                pos.y
            ))
            .is_none());
    }
}

#[test]
fn welcome_centres_the_project_and_keeps_the_editor_at_the_conversation_baseline() {
    for (w, h) in [
        (47, 16),
        (60, 20),
        (80, 24),
        (80, 25),
        (100, 30),
        (120, 34),
        (210, 57),
        (211, 57),
        (270, 72),
    ] {
        let mut s = test_screen();
        s.cwd = "~/demo".into();
        s.recent_sessions.rows = vec![crate::agent::tui::welcome::Recent {
            name: "recent-session".into(),
            topic: "你好啊".into(),
            age: "1m".into(),
            favorite: false,
        }];
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let idle = term.backend_mut().get_cursor_position().unwrap();
        let margin = 2;
        assert_eq!(idle, Position::new(margin + 3, h - 1), "{w}x{h}");
        assert_eq!(
            position_of(&term, "demo").y,
            if w >= 100 { h - 2 } else { 0 }
        );
        let rows = frame_rows(&term);
        if w >= 78 {
            assert!(rows[0].contains("Settings") && rows[0].trim_end().ends_with("F1"));
        }
        let actions = rows[usize::from(h - 3)].trim();
        assert!(actions.is_empty(), "{actions}");
        let recent = position_of(&term, "Recent sessions");
        assert!(recent.x >= margin && recent.y >= 2 && recent.y < h - 3);
        if w >= 100 && h >= 30 {
            assert!(recent.x > w / 3);
        }
        let item = position_of(&term, "recent-session");
        assert!(item.y < idle.y);
        if w >= 100 && h >= 30 {
            let note = position_of(&term, "你好啊");
            assert_eq!(note, Position::new(item.x, item.y + 1));
            assert_eq!(
                s.composer_hits.borrow().at(note),
                s.composer_hits.borrow().at(item)
            );
            assert!(s
                .composer_hits
                .borrow()
                .at(Position::new(item.x, item.y + 2))
                .is_none());
            assert!(rows
                .iter()
                .any(|row| row.chars().any(|c| ('⠁'..='⣿').contains(&c))));
        }
        assert!(matches!(
            s.composer_hits.borrow().at(item),
            Some(ComposerAction::RecentSession(_))
        ));
        for x in [0, w - 1] {
            assert_eq!(term.backend().buffer()[(x, idle.y)].bg, s.theme.canvas());
        }

        s.input.set_text("a\nb\nc\nd\ne\nf\n末行".into());
        term.draw(|f| s.draw(f)).unwrap();
        assert_eq!(term.backend_mut().get_cursor_position().unwrap().y, idle.y);
        assert!(frame_rows(&term)[usize::from(idle.y)].contains("末行"));
        s.input.clear();
        s.transcript.push_user("你好啊");
        term.draw(|f| s.draw(f)).unwrap();
        assert_eq!(term.backend_mut().get_cursor_position().unwrap(), idle);
    }
}

#[test]
fn header_question_and_editor_fill_the_terminal_with_two_cell_margins() {
    let mut s = test_screen();
    s.transcript.push_user("你好啊");
    s.transcript.push_assistant("你好！有什么需要我做的吗？");
    for (w, h) in [
        (210, 57),
        (48, 20),
        (47, 20),
        (80, 24),
        (140, 40),
        (270, 72),
        (211, 57),
    ] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let body = s.body_area.get();
        let gutter = 2;
        assert_eq!((body.x, body.width), (3, w - 6), "{w}x{h}");
        let user = position_of(&term, "你好啊");
        let answer = position_of(&term, "你好！");
        let editor = term.backend_mut().get_cursor_position().unwrap();
        assert_eq!(position_of(&term, "sess").y, 0);
        assert_eq!(editor.x, gutter + 3);
        assert_eq!((user.x, answer.x), (editor.x, editor.x));
        assert_eq!(user.y + 2, answer.y);
        let buf = term.backend().buffer();
        assert_eq!(buf[(gutter, 0)].bg, s.theme.accent);
        for y in [user.y, answer.y, editor.y] {
            for x in [0, w - 1] {
                assert_eq!(buf[(x, y)].bg, s.theme.canvas(), "{w}x{h} at {x},{y}");
            }
        }
    }
}

#[test]
fn maximized_terminal_keeps_the_editor_stable_and_search_above_the_draft() {
    use ratatui::backend::Backend;
    let mut s = test_screen();
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let idle = term.backend_mut().get_cursor_position().unwrap();
    assert_eq!(idle, Position::new(5, 56));
    assert_eq!(
        s.shortcut_event(click_label(&term, "F1")),
        Event::Key(KeyCode::F(1).into())
    );
    s.input.insert('/');
    term.draw(|f| s.draw(f)).unwrap();
    let hit = s.command_hit.get().unwrap();
    let command = term.backend_mut().get_cursor_position().unwrap();
    assert!(hit.list.bottom() <= command.y && hit.list.height == 12);
    assert_eq!(command.y, idle.y);
    assert!(frame_rows(&term)[usize::from(hit.area.y)].contains("1 /"));
    s.input.set_text("/model".into());
    term.draw(|f| s.draw(f)).unwrap();
    assert!(s.command_hit.get().is_none());
    s.input.set_text("/nonesuch".into());
    term.draw(|f| s.draw(f)).unwrap();
    assert!(frame_rows(&term)[54].contains("No matching command"));
    s.input.clear();
    s.transcript.push_user("Check main.py");
    s.transcript.push_assistant("It prints Hello");
    term.draw(|f| s.draw(f)).unwrap();
    let caret = term.backend_mut().get_cursor_position().unwrap();
    assert_eq!(caret, idle);
    assert_eq!((s.body_area.get().x, s.body_area.get().width), (3, 204));
    assert_eq!(caret.y, command.y);
    s.open_search();
    term.draw(|f| s.draw(f)).unwrap();
    let hit = s.overlay_hit.get().unwrap();
    assert_eq!(hit.area.bottom(), caret.y + 1);
    assert!(hit.footer.is_empty());
    assert!(frame_rows(&term)
        .iter()
        .any(|row| row.contains("It prints Hello")));
    s.close_overlay();
    for i in 0..40 {
        s.transcript.push_user(format!("question {i}"));
        s.transcript.push_assistant(format!("answer {i}"));
    }
    term.draw(|f| s.draw(f)).unwrap();
    assert_eq!(term.backend_mut().get_cursor_position().unwrap(), caret);
}

#[test]
fn approval_is_near_the_command_and_waiting_time_is_not_execution_time() {
    let mut s = test_screen();
    s.begin_task("run the test");
    s.started.set(Some(
        std::time::Instant::now() - std::time::Duration::from_secs(55),
    ));
    s.consume(AgentEvent::ToolStart {
        intent: None,
        arguments: serde_json::Value::Null,
        id: "a".into(),
        name: "run_command".into(),
        summary: "python check.py".into(),
    });
    let (tx, _rx) = tokio::sync::oneshot::channel();
    s.push_approval(PendingApproval {
        ask: ApprovalAsk {
            command: None,
            id: next_ask_id(),
            task: 1,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ python check.py".into(),
            reply: tx,
        },
        selection: None,
        more: false,
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let prompt = position_of(&term, "Run this command?");
    let command = position_of(&term, "$ python check.py");
    assert!(
        prompt.y <= s.body_area.get().y + 9 && (1..=3).contains(&(command.y - prompt.y)),
        "{rows:?}"
    );
    assert!(!rows.join("\n").contains("Running"));
    crate::agent::tui::approval::handle_approval(&mut s, &KeyCode::Char('y').into());
    s.activity_since = Some(std::time::Instant::now() - std::time::Duration::from_millis(1100));
    s.transcript.command_progress("a", 1, "Checking main.py");
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(
        text.contains(&format!(
            "{} python check.py",
            s.theme.spinner(s.spinner.get())
        )) && text.contains("Checking main.py")
    );
    assert!(!text.contains("Ctrl+O") && !text.contains("55s"));
    assert_eq!(text.matches("1s").count(), 1, "{text}");
    assert!(!text.contains("Running command (1s)"));
    assert!(!text.contains("approval: allowed"));
}

#[test]
fn ordinary_bad_requests_offer_revision_without_recommending_a_model_switch() {
    let mut screen = test_screen();
    screen.begin_task("check the request");
    let failure = super::super::failure::Failure::describe(
        &crate::llm::LlmError::http(400, "Unknown field name.").into(),
    );
    screen.show_task_result(TaskStatus::Failed(Box::new(failure)), None);
    screen.busy = false;
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(
        text.contains("HTTP 400")
            && text.contains("Unknown field name.")
            && !text.contains("Switch model")
    );
    let Event::Mouse(click) = click_label(&term, "/retry edit") else {
        panic!()
    };
    assert_eq!(
        screen
            .composer_hits
            .borrow()
            .at(Position::new(click.column, click.row)),
        Some(ComposerAction::Command("retry edit"))
    );
}

#[test]
fn history_return_control_owns_its_space_only_while_scrolled() {
    let mut screen = test_screen();
    for i in 0..100 {
        screen.transcript.push_assistant(format!("history {i}"));
    }
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    screen.scroll_up(12);
    term.draw(|f| screen.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let status = &rows[54];
    assert!(
        status.trim() == "↓ Latest" && !status.contains("Ctrl+End"),
        "{status}"
    );
    let Event::Mouse(click) = click_label(&term, "↓ Latest") else {
        unreachable!()
    };
    let position = Position::new(click.column, click.row);
    assert_eq!(
        screen.composer_hits.borrow().at(position),
        Some(ComposerAction::Follow)
    );
    screen.scroll_to_bottom();
    term.draw(|f| screen.draw(f)).unwrap();
    assert!(!frame_rows(&term).join("\n").contains("↓ Latest"));
    assert_ne!(
        screen.composer_hits.borrow().at(position),
        Some(ComposerAction::Follow)
    );
}

#[test]
fn long_conversation_keeps_turn_boundaries_and_jumps_to_the_matched_words() {
    let mut s = test_screen();
    for i in 0..10 {
        s.transcript.push_user(format!("Question {i}"));
        s.transcript.push_assistant(format!("Answer {i}"));
    }
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    // All ten pairs fit in this height without packing consecutive turns.
    let rows = frame_rows(&term);
    let mut previous = None;
    for i in 0..10 {
        let pos = rows
            .iter()
            .position(|line| line.contains(&format!("Question {i}")))
            .unwrap();
        assert!(rows[pos].trim_start().starts_with("› Question"));
        assert!(rows[pos + 1].trim().is_empty());
        assert!(rows[pos + 2].contains(&format!("Answer {i}")));
        if let Some(last) = previous {
            assert_eq!(pos, last + 4);
            assert!(rows[pos - 1].trim().is_empty());
            assert!(rows[pos - 2].contains("Answer"));
        }
        previous = Some(pos);
    }
    s.scroll_to_bottom();
    s.transcript.push_user("Inspect all cases");
    // Leave at least a full viewport below the match. Near the end the
    // scroll clamp intentionally keeps the last page filled.
    let body = (1..=140)
        .map(|i| format!("{i}. Check **item {i:02}** in the response."))
        .collect::<Vec<_>>()
        .join("\n");
    s.transcript.push_assistant(body);
    term.draw(|f| s.draw(f)).unwrap();
    s.open_search();
    for c in "ITEM 62".chars() {
        s.search_key(KeyCode::Char(c).into());
    }
    s.search_key(KeyCode::Enter.into());
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term);
    let y = rows.iter().position(|r| r.contains("item 62")).unwrap();
    let x = rows[y].find("item 62").unwrap();
    assert!(y <= usize::from(s.body_area.get().y) + 3);
    let buf = term.backend().buffer();
    assert_eq!(buf[(x as u16, y as u16)].bg, s.theme.sel_bg);
    assert_ne!(buf[((x - 2) as u16, y as u16)].bg, s.theme.sel_bg);
    assert_ne!(buf[(x as u16, (y - 1) as u16)].bg, s.theme.sel_bg);

    s.open_search();
    s.search_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for c in "item 136".chars() {
        s.search_key(KeyCode::Char(c).into());
    }
    s.search_key(KeyCode::Enter.into());
    term.draw(|f| s.draw(f)).unwrap();
    let tail = frame_rows(&term).join("\n");
    assert!(tail.contains("item 136") && tail.contains("item 140"));
    assert!(s.reading.get().is_none());
}

#[test]
fn a_live_panel_can_be_opened_before_a_copyable_result_exists() {
    let mut s = test_screen();
    s.begin_task("check");
    s.consume(AgentEvent::ToolStart {
        intent: None,
        arguments: serde_json::Value::Null,
        id: "cmd".into(),
        name: "run_command".into(),
        summary: "cargo check".into(),
    });
    let mut term = Terminal::new(TestBackend::new(80, 26)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let pos = position_of(&term, "cargo check");
    s.click_transcript(pos, KeyModifiers::NONE);
    let tail = (1..=12)
        .map(|n| format!("progress {n}\n"))
        .collect::<String>();
    s.transcript.command_progress("cmd", 1, &tail);
    term.draw(|f| s.draw(f)).unwrap();
    assert!(!frame_rows(&term).join("\n").contains("progress 7"));
    let title = position_of(&term, "cargo check");
    s.click_transcript(title, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term).join("\n");
    assert!(
        rows.contains("progress 3") && !rows.contains("progress 2"),
        "{rows}"
    );
    assert!(!rows.contains("Full output") && !rows.contains("lines omitted"));
    assert!(s.transcript.tool_output(1).is_none());
    assert!(s.transcript.search("progress 7").is_empty());
    assert_eq!(position_of(&term, "cargo check"), title);
    s.consume(AgentEvent::ToolEnd {
        command_record: None,
        id: "cmd".into(),
        name: "run_command".into(),
        is_error: false,
        preview: "done".into(),
        output: tail.clone(),
        diff: None,
        elapsed_ms: 1300,
    });
    term.draw(|f| s.draw(f)).unwrap();
    let rows = frame_rows(&term).join("\n");
    assert_eq!(position_of(&term, "cargo check"), title);
    assert!(rows.contains("Full output") && rows.contains("progress 3"));
    assert_eq!(s.transcript.tool_output(1).unwrap(), tail);
    s.click_transcript(title, KeyModifiers::NONE);
    term.draw(|f| s.draw(f)).unwrap();
    assert!(!frame_rows(&term).join("\n").contains("progress 7"));
}

#[test]
fn active_command_progress_remains_accessible_while_reading_history() {
    let mut s = test_screen();
    for i in 0..100 {
        s.transcript.push_assistant(format!("history {i}"));
    }
    s.begin_task("check both packages");
    for id in ["one", "two"] {
        s.consume(AgentEvent::ToolStart {
            intent: None,
            arguments: serde_json::Value::Null,
            id: id.into(),
            name: "run_command".into(),
            summary: format!("python audit.py {id}"),
        });
    }
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    s.transcript.command_progress("one", 0, "first output");
    term.draw(|f| s.draw(f)).unwrap();
    assert!(frame_rows(&term).join("\n").contains("first output"));
    s.transcript.command_progress(
        "one",
        7,
        "first output\nsecond\nthird\nfourth\nfifth\nsixth",
    );
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(!text.contains("first output"));
    assert!(text.contains("sixth") && !text.contains("Ctrl+O"));
    s.transcript.set_details(true);
    term.draw(|f| s.draw(f)).unwrap();
    let text = frame_rows(&term).join("\n");
    assert!(text.contains("first output") && !text.contains("Ctrl+O"));
    s.scroll_up(32);
    term.draw(|f| s.draw(f)).unwrap();
    let status = &frame_rows(&term)[54];
    assert!(
        status.contains("python audit.py one") && status.contains("7s"),
        "{status}"
    );
    assert!(status.contains("↓ Latest") && !status.contains("Esc Stop"));
    assert!(frame_rows(&term)[56].contains("■"));
}

#[test]
fn home_click_selects_the_requested_session_after_loading_without_touching_the_draft() {
    let mut screen = test_screen();
    screen.input.set_text("my draft".into());
    screen.recent_sessions.rows = vec![crate::agent::tui::welcome::Recent {
        name: "review-tests".into(),
        topic: "Review model tests".into(),
        age: "2h".into(),
        favorite: true,
    }];
    let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let pos = position_of(&term, "Review model tests");
    let Some(ComposerAction::RecentSession(name)) = screen.composer_hits.borrow().at(pos) else {
        panic!("recent row missing");
    };
    let mut browser = Sessions::pending(7, "");
    browser.request_selection(name);
    assert!(!browser.finish(6, Sessions::sample()));
    assert!(browser.finish(7, Sessions::sample()));
    browser.include_local("current", vec![], vec![], Some("gateway-retry"));
    assert_eq!(browser.selected().unwrap().name, "review-tests");
    screen.overlay = Some(Overlay::Sessions(browser));
    term.draw(|f| screen.draw(f)).unwrap();
    assert_eq!(screen.composer_hits.borrow().at(pos), None);
    assert_eq!(screen.input.text, "my draft");
}

#[test]
fn page_feedback_keeps_the_list_preview_and_footer_in_place() {
    for (width, height) in [(60, 20), (120, 34), (160, 44)] {
        let mut screen = test_screen();
        screen.overlay = Some(Overlay::Sessions(Sessions::sample()));
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| screen.draw(f)).unwrap();
        let before = frame_rows(&term);
        let hit = screen.overlay_hit.get().unwrap();
        screen.flash("Copied");
        term.draw(|f| screen.draw(f)).unwrap();
        let after = frame_rows(&term);
        assert_eq!(screen.overlay_hit.get().unwrap().area, hit.area);
        assert_eq!(screen.overlay_hit.get().unwrap().footer, hit.footer);
        let changed = after
            .iter()
            .zip(&before)
            .filter(|(a, b)| a != b)
            .collect::<Vec<_>>();
        assert_eq!(changed.len(), 1);
        assert!(changed[0].0.contains("Copied"));
        assert!(after.iter().position(|s| s.contains("Copied")).unwrap() < usize::from(hit.area.y));
    }
}

#[test]
fn agent_cards_distinguish_queued_running_and_finished() {
    let mut screen = test_screen();
    screen.begin_task("Analyze all six topics");
    for id in 0..6 {
        screen.consume(AgentEvent::ToolStart {
            intent: None,
            arguments: serde_json::Value::Null,
            id: id.to_string(),
            name: "delegate".into(),
            summary: format!("Investigate topic {id}"),
        });
    }
    for id in 0..4 {
        screen.consume(AgentEvent::ToolRunning { id: id.to_string() });
    }
    screen.consume(AgentEvent::ToolEnd {
        command_record: None,
        id: "1".into(),
        name: "delegate".into(),
        is_error: false,
        preview: "Done".into(),
        output: "Research complete".into(),
        diff: None,
        elapsed_ms: 1200,
    });
    for width in [80, 120] {
        let mut term = Terminal::new(TestBackend::new(width, 26)).unwrap();
        term.draw(|f| screen.draw(f)).unwrap();
        let frame = frame_rows(&term).join("\n");
        assert!(
            frame.contains("3 running") && frame.contains("2 queued"),
            "{frame}"
        );
        assert_eq!(frame.matches("Queued Agent").count(), 2, "{frame}");
        assert_eq!(
            frame.matches("✓ Agent Investigate topic 1").count(),
            1,
            "{frame}"
        );
        assert!(!frame.contains("Research complete"), "{frame}");
        screen.transcript.set_details(true);
        term.draw(|f| screen.draw(f)).unwrap();
        let detail = frame_rows(&term).join("\n");
        assert_eq!(detail.matches("Research complete").count(), 1, "{detail}");
        assert_eq!(detail.matches("Queued Agent").count(), 2, "{detail}");
        screen.transcript.set_details(false);
    }
}
