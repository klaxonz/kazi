use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Terminal;
use unicode_width::UnicodeWidthStr;

use super::super::theme::Theme;
use super::super::transcript::SearchHit;
use super::approval::risk_note;
use super::list::window;
use super::{
    draw_approval, fuzzy_score, help_lines, ApprovalView, DiffView, Overlay, Palette, Picker,
    Search, Sessions,
};

fn draw(f: &mut ratatui::Frame, area: Rect, theme: Theme, overlay: &Overlay) {
    let mut screen = super::super::tests::test_screen();
    screen.theme = theme;
    super::draw(f, area, &screen, overlay);
}

fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn fuzzy_prefers_prefix_and_consecutive_runs() {
    assert!(fuzzy_score("mod", "model").unwrap() > fuzzy_score("mod", "remodel").unwrap());
    assert!(fuzzy_score("cmp", "compact").is_some());
    assert!(fuzzy_score("xyz", "compact").is_none());
    assert_eq!(fuzzy_score("", "anything"), Some(0));
}

#[test]
fn palette_filters_with_fuzzy_matching() {
    let mut p = Palette::default();
    assert!(p.rows().len() >= 15);
    p.query = "cmp".into();
    let rows = p.rows();
    assert!(
        rows.iter().any(|(cmd, _)| cmd.starts_with("/compact")),
        "rows: {rows:?}"
    );
    p.query = "zzz".into();
    assert!(p.rows().is_empty());
}

#[test]
fn picker_renders_as_an_overlay() {
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let theme = Theme::default();
    let p = Picker::new(
        "select provider",
        vec!["deepseek".into(), "ollama".into()],
        Some("deepseek"),
    );
    term.draw(|f| {
        let area = f.area();
        draw(f, area, theme, &Overlay::Picker(p.clone()));
    })
    .unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("select provider"));
    assert!(text.contains("deepseek"));
    assert!(text.contains("current"));
}

#[test]
fn search_and_sessions_keep_selection_valid() {
    let mut s = Search {
        query: "x".into(),
        hits: vec![SearchHit {
            entry: 0,
            preview: "x".into(),
        }],
        ..Default::default()
    };
    s.move_cursor(5);
    assert_eq!(s.cursor, 0);

    let mut sessions = Sessions::default();
    sessions.move_cursor(3);
    assert_eq!(sessions.cursor, 0);
    assert!(sessions.selected().is_none());
    sessions.push('a');
    sessions.pop();
    assert_eq!(sessions.filter, "");
}

#[test]
fn help_lists_commands_and_keys() {
    let theme = Theme::default();
    let mut lines = help_lines(theme, false);
    lines.extend(help_lines(theme, true));
    let text = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(text.contains("/compact"));
    assert!(text.contains("Ctrl+F"));
    assert!(text.contains("Ctrl+P"));
    assert!(text.contains("Shift+Tab"));
    assert!(text.contains("Shift+↑/↓"));
}

#[test]
fn list_window_follows_the_cursor() {
    assert_eq!(window(0, 0, 5), (0, 0));
    assert_eq!(window(0, 10, 5), (0, 5));
    assert_eq!(window(9, 10, 5), (5, 5));
    assert_eq!(window(2, 3, 5), (0, 3));
}

#[test]
fn diff_view_scrolls_and_clamps() {
    let mut screen = super::super::tests::test_screen();
    let patch = format!(
        "@@ -1 +1 @@\n-old\n{}+new\n context",
        " unchanged\n".repeat(30)
    );
    screen.overlay = Some(Overlay::Diff(DiffView::new("apply_patch src/x.rs", patch)));
    let mut term = Terminal::new(TestBackend::new(90, 20)).unwrap();
    term.draw(|frame| screen.draw(frame)).unwrap();
    let before = super::super::tests::frame_rows(&term).join("\n");
    assert!(before.contains("-old") && !before.contains("+new"));
    let Some(Overlay::Diff(view)) = &mut screen.overlay else {
        unreachable!()
    };
    view.reader.scroll_rows(isize::MAX);
    term.draw(|frame| screen.draw(frame)).unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("diff · apply_patch"), "{text}");
    assert!(text.contains("+new"), "{text}");
    assert!(!text.contains("c copy"), "{text}");
    assert!(screen.menu_key(super::KeyCode::F(1).into()));
    term.draw(|frame| screen.draw(frame)).unwrap();
    assert!(super::super::tests::frame_rows(&term)[19].contains("c copy"));
}

#[test]
fn mono_reader_changes_only_the_interface_not_the_patch_or_filename() {
    use super::super::theme::ThemeName;
    let mut screen = super::super::tests::test_screen();
    let patch = "@@ -1 +1 @@\n-original\n+中文 · …";
    screen.overlay = Some(Overlay::Diff(DiffView::new("fix · path.rs", patch)));
    let mut term = Terminal::new(TestBackend::new(90, 20)).unwrap();
    for (name, sep) in [(ThemeName::Mono, "|"), (ThemeName::Dark, "·")] {
        screen.theme = Theme::for_name(name);
        term.draw(|f| screen.draw(f)).unwrap();
        let frame = super::super::tests::frame_rows(&term).join("\n");
        assert!(
            frame.contains(&format!("diff {sep} fix · path.rs")),
            "{frame}"
        );
        assert!(frame.contains("中文 · …"), "{frame}");
        let Some(Overlay::Diff(view)) = &screen.overlay else {
            unreachable!()
        };
        assert_eq!(view.reader.raw(), patch);
    }
}

#[test]
fn tool_output_reader_reaches_the_end_of_a_wide_line() {
    let mut screen = super::super::tests::test_screen();
    let output = format!("{}\x1b[31mright edge\x1b[0m", "界".repeat(600));
    screen.open_tool_output("Run example".into(), output.clone());
    let mut term = Terminal::new(TestBackend::new(45, 12)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let before = super::super::tests::frame_rows(&term).join("\n");
    assert!(!before.contains("right edge"), "{before}");
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    screen.reader_key(key(KeyCode::End));
    term.draw(|f| screen.draw(f)).unwrap();
    let wrapped = super::super::tests::frame_rows(&term).join("\n");
    assert!(wrapped.contains("right edge"), "{wrapped}");
    screen.reader_key(key(KeyCode::Home));
    screen.reader_key(key(KeyCode::Char('w')));
    assert!(screen.menu_key(key(KeyCode::F(1))));
    term.draw(|f| screen.draw(f)).unwrap();
    let aligned = super::super::tests::frame_rows(&term);
    assert_eq!(
        aligned.iter().filter(|row| row.contains('界')).count(),
        1,
        "{aligned:?}"
    );
    assert!(aligned[11].contains("Left/Right"));
    for _ in 0..output.width().div_ceil(8) {
        screen.reader_key(key(KeyCode::Right));
    }
    assert!(matches!(&screen.overlay, Some(Overlay::Output(view)) if view.raw() == output));
    term.draw(|f| screen.draw(f)).unwrap();
    let after = super::super::tests::frame_rows(&term).join("\n");
    assert!(after.contains("right edge"), "{after}");
    assert!(!after.contains("[31m"), "{after}");
}

#[test]
fn help_switches_sections_and_scrolls_to_the_last_wrapped_row() {
    let mut screen = super::super::tests::test_screen();
    let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
    screen.overlay = Some(screen.help_overlay(true));
    assert!(screen.menu_key(super::KeyCode::F(1).into()));
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let rows = super::super::tests::frame_rows(&terminal).join("\n");
    assert!(rows.contains("Tab commands") && rows.contains("Ctrl+J"));
    let Some(Overlay::Help(help)) = &mut screen.overlay else {
        unreachable!()
    };
    help.switch_page();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let Some(Overlay::Help(help)) = &mut screen.overlay else {
        unreachable!()
    };
    help.scroll_by(isize::MAX);
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    let rows = super::super::tests::frame_rows(&terminal).join("\n");
    assert!(
        rows.contains("/find") && rows.contains("Tab shortcuts"),
        "{rows}"
    );
}

#[test]
fn narrow_approval_keeps_decisions_and_scroll_position_visible() {
    let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
    let summary = format!("$ git push --force {}", "test/".repeat(90));
    terminal
        .draw(|frame| {
            let view = ApprovalView {
                id: 0,
                selection: None,
                tool: "run_command",
                summary: &summary,
                command: None,
                more: false,
                origin: "task",
                task: 42,
                queue: 1,
                reason_mode: false,
                reason: "",
                scroll: 1,
                draft: None,
            };
            let height = super::approval_height(frame.area(), &view);
            draw_approval(frame, Rect::new(0, 0, 40, height), Theme::default(), view);
        })
        .unwrap();
    let rows = super::super::tests::frame_rows(&terminal).join("\n");
    for label in [
        "y Allow once",
        "m More",
        "n Deny",
        "PgUp/PgDn scroll 2-",
        "overwrite commits",
    ] {
        assert!(rows.contains(label), "{rows}");
    }
}

#[test]
fn pending_changes_show_the_write_action_at_narrow_widths() {
    use super::{Changeset, ChangesetFile};

    let mut screen = super::super::tests::test_screen();
    screen.overlay = Some(Overlay::Changeset(Changeset::new(
        vec![ChangesetFile {
            path: "src/lib.rs".into(),
            added: 1,
            removed: 0,
            diff: "@@ -0,0 +1 @@\n+new line".into(),
            accepted: true,
            ..Default::default()
        }],
        Some(3),
    )));
    let mut term = Terminal::new(TestBackend::new(55, 16)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let frame = super::super::tests::frame_rows(&term).join("\n");
    assert!(frame.contains("Review changes"), "{frame}");
    assert!(
        frame
            .lines()
            .any(|line| line.trim_start().starts_with("Enter review 1 ")
                && line.trim_end().ends_with("Esc discard")),
        "{frame}"
    );
    assert!(!frame.contains("Space toggle"));
    assert_eq!(screen.overlay_hit.get().unwrap().footer.height, 1);
    assert!(screen.menu_key(super::KeyCode::F(1).into()));
    term.draw(|f| screen.draw(f)).unwrap();
    let expanded = super::super::tests::frame_rows(&term);
    assert!(expanded[13].contains("Enter review 1") && expanded[13].contains("Esc discard"));
    assert!(expanded[14].contains("Space toggle"));
    let hit = screen.overlay_hit.get().unwrap();
    assert_eq!(hit.shown, 1);
    assert!(screen.overlay_click(hit.area.as_position()));
    assert!(
        matches!(&screen.overlay, Some(Overlay::Changeset(changes)) if changes.files[0].accepted)
    );
}

#[test]
fn only_a_visible_unmodified_decision_can_apply_a_review() {
    use super::{Changeset, ChangesetFile, ReviewAction};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    let mut s = super::super::tests::test_screen();
    let file = ChangesetFile {
        path: "example.txt".into(),
        added: 1,
        removed: 1,
        accepted: true,
        diff: "@@ -1 +1 @@\n-before\n+after".into(),
        ..Default::default()
    };
    let press = |s: &mut super::Screen, key| {
        let Some(Overlay::Changeset(c)) = &mut s.overlay else {
            unreachable!()
        };
        c.key(key, s.overlay_hit.get(), s.theme)
    };
    for (conflict, code, verdict) in [
        (false, KeyCode::Enter, ReviewAction::Apply),
        (true, KeyCode::Char('o'), ReviewAction::Overwrite),
    ] {
        let mut panel = Changeset::new(vec![file.clone()], Some(3));
        panel.conflict = conflict;
        s.push_overlay(Overlay::Changeset(panel));
        let key = KeyEvent::from(code);
        assert_eq!(press(&mut s, key), None, "not drawn");
        for (w, h) in [(60, 20), (12, 4), (26, 12), (140, 40)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| s.draw(f)).unwrap();
            for mods in [
                KeyModifiers::CONTROL,
                KeyModifiers::ALT,
                KeyModifiers::SHIFT,
            ] {
                assert_eq!(press(&mut s, KeyEvent::new(code, mods)), None);
            }
            let mut held = key;
            held.kind = KeyEventKind::Repeat;
            assert_eq!(press(&mut s, held), None);
            if conflict {
                assert_eq!(press(&mut s, KeyCode::Enter.into()), None);
            }
            assert_eq!(press(&mut s, key), None);
            let y = KeyCode::Char('y').into();
            assert_eq!(press(&mut s, y), None, "confirmation not yet drawn");
            term.draw(|f| s.draw(f)).unwrap();
            assert_eq!(
                press(&mut s, y).as_ref(),
                (w >= 60).then_some(&verdict),
                "{w}x{h}"
            );
            if w >= 60 {
                assert_eq!(press(&mut s, KeyCode::Esc.into()), None);
            }
            term.draw(|f| s.draw(f)).unwrap();
        }
        assert_eq!(
            press(&mut s, KeyCode::Char('r').into()),
            conflict.then_some(ReviewAction::Reread)
        );
        assert_eq!(press(&mut s, KeyCode::Char('n').into()), None);
        assert_eq!(press(&mut s, key), None);
        assert_eq!(press(&mut s, KeyCode::Esc.into()), None);
        assert_eq!(
            press(&mut s, KeyCode::Esc.into()),
            Some(ReviewAction::Discard)
        );
        s.close_overlay();
    }
}

#[test]
fn wide_review_keeps_selection_and_navigation_independent() {
    use super::{Changeset, ChangesetFile};
    use ratatui::layout::Position;
    let mut screen = super::super::tests::test_screen();
    let files = ["parser.py", "test_parser.py"]
        .into_iter()
        .map(|name| ChangesetFile {
            path: name.into(),
            added: 1,
            removed: 0,
            accepted: true,
            diff: format!("@@ -0,0 +1 @@\n+{name}"),
            ..Default::default()
        })
        .collect();
    screen.overlay = Some(Overlay::Changeset(Changeset::new(files, Some(3))));
    let mut term = Terminal::new(TestBackend::new(210, 57)).unwrap();
    term.draw(|f| screen.draw(f)).unwrap();
    let hit = screen.overlay_hit.get().unwrap();
    let preview = hit.feedback.unwrap();
    assert!(preview.x > hit.area.right() && preview.bottom() < hit.footer.y);
    let rows = super::super::tests::frame_rows(&term);
    assert!(rows
        .iter()
        .any(|s| s.contains("Before") && s.contains("After")));
    assert!(screen.overlay_click(Position::new(hit.area.x + 2, hit.area.y + 1)));
    term.draw(|f| screen.draw(f)).unwrap();
    let frame = super::super::tests::frame_rows(&term).join("\n");
    for label in [
        "Task #3",
        "1 of 2 selected",
        "[ ] test_parser.py",
        "+test_parser.py",
        "Enter review 1",
        "Esc discard",
    ] {
        assert!(frame.contains(label), "{frame}");
    }
    screen.overlay_scroll(-1, preview.as_position());
    assert!(
        matches!(&screen.overlay, Some(Overlay::Changeset(c)) if c.cursor==1 && c.tally()==(1,1))
    );
    screen.overlay_scroll(-1, hit.area.as_position());
    assert!(
        matches!(&screen.overlay, Some(Overlay::Changeset(c)) if c.cursor==0 && c.tally()==(1,1))
    );
    term.draw(|f| screen.draw(f)).unwrap();
    assert_eq!(screen.overlay_hit.get().unwrap().footer, hit.footer);
}

#[test]
fn model_picker_shows_full_long_names_and_expands_on_narrow_screens() {
    let long_a = "magpie/remote-magpie/auto-router/claude-sonnet-4-5-20250929".to_string();
    let long_b = "magpie/commandcode/Qwen/Qwen3-Coder-480B-A35B-Instruct-FP8".to_string();
    let mut picker = Picker::models(1, vec![long_a.clone(), long_b.clone()], Some(&long_a), &[]);
    picker.toggle_catalog();

    // Wide terminal: full model names and the `current` badge both fit
    // inline without truncation.
    let mut wide = Terminal::new(TestBackend::new(120, 24)).unwrap();
    wide.draw(|f| {
        let area = f.area();
        draw(f, area, Theme::default(), &Overlay::Picker(picker.clone()));
    })
    .unwrap();
    let wide_rows: Vec<String> = (0..24)
        .map(|y| {
            (0..120)
                .map(|x| wide.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let wide_text = wide_rows.join("\n");
    assert!(wide_text.contains(&long_a), "{wide_text}");
    assert!(wide_text.contains(&long_b), "{wide_text}");
    assert!(wide_text.contains("current"), "{wide_text}");

    // Narrow 60-col terminal: rows keep both the provider prefix and the
    // distinguishing suffix, AND the selected model's complete name is
    // wrapped above the footer so nothing is hidden.
    let mut narrow = Terminal::new(TestBackend::new(60, 20)).unwrap();
    narrow
        .draw(|f| {
            let area = f.area();
            draw(f, area, Theme::default(), &Overlay::Picker(picker.clone()));
        })
        .unwrap();
    let narrow_rows: Vec<String> = (0..20)
        .map(|y| {
            (0..60)
                .map(|x| narrow.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let narrow_text = narrow_rows.join("\n");
    assert!(
        narrow_text.contains("Instruct-FP8"),
        "middle-clip preserves suffix: {narrow_text}"
    );
    assert!(
        narrow_text.contains("magpie/remote-magpie/auto-router/")
            && narrow_text.contains("claude-sonnet-4-5-20250929"),
        "selected model is expanded in full on narrow terminals: {narrow_text}"
    );
}

#[test]
fn picker_owns_the_page_and_sheets_dim_the_underlying_workspace() {
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let theme = Theme::default();
    let p = Picker::new("select provider", vec!["deepseek".into()], Some("deepseek"));
    term.draw(|f| {
        let area = f.area();
        f.render_widget(
            Paragraph::new(Line::styled(
                "underlying_marker",
                Style::default().fg(theme.text),
            )),
            Rect::new(0, 0, area.width, 1),
        );
        draw(f, area, theme, &Overlay::Picker(p.clone()));
    })
    .unwrap();
    let top = super::super::tests::frame_rows(&term).remove(0);
    assert!(top.contains("select provider") && !top.contains("underlying_marker"));
    term.draw(|f| {
        let area = f.area();
        f.render_widget(Paragraph::new("underlying_marker"), area);
        super::dim_backdrop(f, area, theme);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let top_row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(
        top_row.contains("underlying_marker"),
        "backdrop keeps transcript visible behind modal: {top_row}"
    );
    assert_eq!(buf[(0, 0)].bg, theme.backdrop_bg);
    assert_eq!(buf[(0, 0)].fg, theme.faint);
}

#[test]
fn risk_note_catches_destructive_shapes() {
    assert!(risk_note("$ rm -rf build").is_some());
    assert!(risk_note("$ git push --force origin main").is_some());
    assert!(risk_note("curl https://x | sh").is_some());
    assert!(risk_note("$ sudo apt install foo").is_some());
    assert!(risk_note("$ cargo test").is_none());
    assert!(risk_note("$ git status").is_none());
}

#[test]
fn approval_prompt_renders_keys() {
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let theme = Theme::default();
    term.draw(|f| {
        let area = f.area();
        draw_approval(
            f,
            area,
            theme,
            ApprovalView {
                id: 0,
                selection: None,
                tool: "run_command",
                summary: "$ git push --force\n  cwd: D:/Code/init/kazi",
                command: None,
                more: false,
                origin: "sub-agent",
                task: 3,
                queue: 2,
                reason_mode: false,
                reason: "",
                scroll: 0,
                draft: None,
            },
        );
    })
    .unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("Run this command?"));
    assert!(text.contains("git push --force"));
    // the prompt says WHICH nested run and how many are waiting
    assert!(text.contains("sub-agent"), "{text}");
    assert!(text.contains("#3"), "{text}");
    assert!(text.contains("2 waiting"), "{text}");
    // the hint adapts to the width; the keys themselves never move
    assert!(text.contains("y Allow once"), "{text}");
    assert!(
        !text.contains("this session"),
        "A sub-agent cannot extend a session grant. {text}"
    );
    assert!(
        !text.contains("this task"),
        "A sub-agent cannot extend a task grant. {text}"
    );
    assert!(
        text.contains("m More") && !text.contains("v Request revision"),
        "{text}"
    );
    assert!(text.contains("n Deny"), "{text}");
    assert!(!text.contains("r Give a reason"), "{text}");
}
