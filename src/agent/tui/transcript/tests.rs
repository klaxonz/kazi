use std::time::Duration;

use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::super::theme::Theme;
use super::{Level, TaskCheck, TaskReceipt, TaskStatus, ToolState, Transcript, MAX_ENTRIES};

fn text_of(lines: &[Line<'static>]) -> String {
    lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn user_and_assistant_render_markdown() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.push_user("hello **there**");
    t.push_assistant("## Answer\n\n- one\n- two");
    let r = t.rendered(theme, 60);
    let text = text_of(&r.lines);
    assert!(text.contains("hello **there**"), "got: {text}");
    assert!(text.contains("Answer"));
    assert!(text.contains("• one"));
}

#[test]
fn wide_user_text_and_notices_wrap_without_losing_columns() {
    let mut transcript = Transcript::new();
    let text = "在窄屏幕上测试很长的中文提示和文件路径";
    transcript.push_user(text);
    transcript.push_notice(Level::Warn, text);
    let rendered = transcript.rendered(Theme::default(), 17);
    assert!(rendered.lines.iter().all(|line| line.width() <= 17));
    let visible = text_of(&rendered.lines)
        .chars()
        .filter(|ch| text.contains(*ch))
        .collect::<String>();
    assert_eq!(visible, text.repeat(2));
}

#[test]
fn wide_user_messages_and_notices_use_the_remaining_columns() {
    let mut t = Transcript::new();
    let text = "文".repeat(120);
    t.push_user(&text);
    t.push_notice(Level::Warn, &text);
    let rendered = t.rendered(Theme::default(), 269);
    let visible = text_of(&rendered.lines);
    assert_eq!(visible.matches(&text).count(), 2);
    assert!(rendered.lines.iter().all(|line| line.width() <= 269));
}

#[test]
fn user_turn_tint_fills_its_rows() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.push_user("a short question");
    let r = t.rendered(theme, 80);
    let bg = theme.surface(theme.user, 14);
    assert_ne!(bg, ratatui::style::Color::Reset, "dark theme tints");
    // every span of the turn's own row carries the tint, and the row ends
    // with a run that reaches the reading column's edge
    let row = r
        .lines
        .iter()
        .find(|l| {
            l.spans
                .iter()
                .any(|s| s.content.contains("a short question"))
        })
        .expect("the turn's row");
    let last = row.spans.last().expect("a tail run");
    assert!(
        last.content.chars().all(|c| c == ' '),
        "the tint is carried by a blank run: {last:?}"
    );
    assert_eq!(last.style.bg, Some(bg));
    assert!(
        row.spans.iter().any(|s| s.style.bg == Some(bg)),
        "the turn's row is tinted"
    );
}

#[test]
fn tool_card_matches_start_and_end_by_id() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "src/main.rs");
    t.start_tool("b", "search_files", "needle");
    t.finish_tool("a", "read_file", false, "1: fn main() {}", None, 12);
    t.finish_tool("b", "search_files", true, "no matches", None, 3);
    assert!(t.toggle_group(0));
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("Read src/main.rs"), "got: {text}");
    assert!(text.contains("Search needle"));
    assert_eq!(text.matches("Read src/main.rs").count(), 1);
}

#[test]
fn tool_diffs_are_rendered_with_counts() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "write_file", "src/x.rs (10B)");
    t.finish_tool(
        "a",
        "write_file",
        false,
        "wrote 10 bytes",
        Some("@@ -1,2 +1,2 @@\n old\n-new\n+new2".to_string()),
        5,
    );
    let compact = text_of(&t.rendered(theme, 80).lines);
    assert!(
        compact.contains("Write src/x.rs (10B)  +1  -1"),
        "{compact}"
    );
    assert!(!compact.contains("+new2"), "{compact}");
    t.set_details(true);
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("+1"), "added count: {text}");
    assert!(text.contains("-1"), "removed count: {text}");
    assert!(text.contains("-new"));
    assert!(text.contains("+new2"));
    assert!(r
        .lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .any(|s| s.style.fg == Some(theme.add)));
}

#[test]
fn command_previews_never_reach_the_tail_of_large_output() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "cargo test");
    let output: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    t.finish_tool("a", "run_command", false, output, None, 1200);
    let compact = text_of(&t.rendered(theme, 80).lines);
    assert!(compact.contains("› Run cargo test"), "{compact}");
    assert!(compact.contains("28 more lines"), "{compact}");
    assert!(!compact.contains("line 30"), "{compact}");
    t.set_details(true);
    let detailed = text_of(&t.rendered(theme, 80).lines);
    assert!(detailed.contains("line 5"), "{detailed}");
    assert!(!detailed.contains("line 30"), "{detailed}");
}

#[test]
fn fetch_results_preview_inline_after_expansion() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    for (id, body) in [
        ("a", r#"{"id":50864336,"title":"first item"}"#),
        ("b", r#"{"id":50864337,"title":"second item"}"#),
    ] {
        t.start_tool(id, "fetch_url", format!("https://example.test/{id}.json"));
        t.finish_tool_with_preview(
            id,
            "fetch_url",
            false,
            format!("Title for {id}"),
            body,
            None,
            10,
        );
    }
    let folded = text_of(&t.rendered(theme, 100).lines);
    assert!(folded.contains("Fetched 2 URLs"), "{folded}");
    assert!(!folded.contains("50864336"), "{folded}");
    assert!(t.toggle_group(0));
    let expanded = text_of(&t.rendered(theme, 100).lines);
    assert!(expanded.contains("Title for a"), "{expanded}");
    assert!(expanded.contains("Title for b"), "{expanded}");
    assert!(!expanded.contains("50864336"), "{expanded}");
    assert!(!expanded.contains("50864337"), "{expanded}");
    assert!(t.toggle_output(0));
    let preview = text_of(&t.rendered(theme, 100).lines);
    assert!(preview.contains("50864336"), "{preview}");
}

#[test]
fn inline_wrap_respects_display_width_controls_and_the_exact_last_row() {
    let mut t = Transcript::new();
    let raw = format!("\x1b[32m{}\x1b[0m\r\n\tend", "界".repeat(70));
    t.start_tool("a", "fetch_url", "feed");
    t.finish_tool("a", "fetch_url", false, raw.clone(), None, 1);
    assert!(t.toggle_output(0));
    for (width, more) in [(25, false), (24, true), (160, false)] {
        let rows = t.rendered(Theme::default(), width);
        let text = text_of(&rows.lines);
        assert!(rows
            .lines
            .iter()
            .all(|row| row.width() <= usize::from(width)));
        assert_eq!(text.contains("Full output"), more, "{text}");
        assert!(!text.contains("[32m"));
        if !more {
            assert_eq!(text.matches('界').count(), 70);
            assert!(text.contains("    end"));
        }
    }
    assert_eq!(t.tool_output(1).unwrap(), raw);
}

#[test]
fn folded_rows_show_content_not_the_envelope() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "date /t");
    t.finish_tool(
        "a",
        "run_command",
        false,
        "exit code: 0\n--- stdout ---\n2026/10/22 星期四\n--- stderr ---\n\n--- end (120 ms) ---",
        None,
        120,
    );
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("2026/10/22"), "{text}");
    assert!(!text.contains("--- stdout ---"), "{text}");
    assert!(!text.contains("--- stderr ---"), "{text}");
    assert!(
        !text.contains("exit code: 0"),
        "a zero exit code is noise: {text}"
    );
    assert!(!text.contains("--- end"), "{text}");
    assert!(!text.contains("more line"), "the whole result fits: {text}");
}

#[test]
fn a_failed_command_keeps_its_code_and_stderr() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "false");
    t.finish_tool(
        "a",
        "run_command",
        true,
        "exit code: 1\n--- stdout ---\nnoise 1\nnoise 2\nnoise 3\nnoise 4\n--- stderr ---\nboom: not found\n--- end (5 ms) ---",
        None,
        5,
    );
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("exit 1"), "{text}");
    assert!(text.contains("boom: not found"), "{text}");
    assert!(!text.contains("--- stdout ---"), "{text}");
}

#[test]
fn consecutive_tool_rows_fold_and_expand_into_stacked_cards() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    for i in 0..3 {
        t.start_tool(format!("t{i}"), "run_command", format!("cmd {i}"));
        t.finish_tool(&format!("t{i}"), "run_command", false, "ok", None, 5);
    }
    let folded = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(
        folded.lines().count(),
        1,
        "three completed tools are one group row: {folded}"
    );
    assert!(
        folded.contains("Ran 3 commands") && folded.contains("3 ok"),
        "{folded}"
    );
    assert!(!folded.contains("Run cmd 0"), "{folded}");

    assert!(t.toggle_group(0));
    let text = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(
        text.lines().count(),
        4,
        "header plus one dense row per card: {text}"
    );
    for i in 0..3 {
        assert_eq!(text.matches(&format!("Run cmd {i}")).count(), 1, "{text}");
    }

    t.push_assistant("done");
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.ends_with("done"), "{text}");
    // the blank belongs to the prose that follows the run, not to each row
    assert_eq!(r.lines.len(), 6, "{text}");
    assert!(r.lines[4].spans.is_empty(), "blank separator: {text}");
}

#[test]
fn file_and_search_tools_report_the_result_without_dumping_a_listing() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "a.txt");
    t.finish_tool(
        "a",
        "read_file",
        false,
        "1: one\n2: two\n...[showing lines 1..2]",
        None,
        200,
    );
    t.start_tool("b", "search_files", "phrase");
    t.finish_tool(
        "b",
        "search_files",
        false,
        "no matches for `phrase` under .",
        None,
        1,
    );
    t.start_tool("c", "glob", "*.rs");
    t.finish_tool("c", "glob", false, "one.rs\ntwo.rs", None, 1);
    t.start_tool("d", "write_file", "draft.txt");
    t.finish_tool(
        "d",
        "write_file",
        false,
        "staged draft.txt (20 bytes) for review — nothing written yet",
        None,
        1,
    );
    let folded = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(folded.lines().count(), 1, "{folded}");
    assert!(folded.contains("4 tool calls"), "{folded}");
    assert!(t.toggle_group(0));
    let text = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(text.lines().count(), 5, "{text}");
    assert!(text.contains("Read a.txt  · 2 lines"), "{text}");
    assert!(text.contains("Search phrase  · no matches"), "{text}");
    assert!(text.contains("Find files *.rs  · 2 paths"), "{text}");
    assert!(
        text.contains("Write draft.txt  · staged for review"),
        "{text}"
    );
}

#[test]
fn scroll_estimates_use_display_columns_for_cjk_text() {
    let mut t = Transcript::new();
    t.push_assistant("界".repeat(10));
    t.push_assistant("next");
    let (above, range) = t.scroll_coordinates(Theme::default(), 8, (0, 0), (1, 0));
    assert_eq!(above, 0);
    assert_eq!(range, 4, "CJK text should occupy four five-column rows");
}

#[test]
fn streaming_flushes_into_an_assistant_entry() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.append_delta("hel");
    t.append_delta("lo");
    assert_eq!(t.streaming(), "hello");
    assert!(t.flush_streaming());
    assert!(t.streaming().is_empty());
    {
        let r = t.rendered(theme, 40);
        assert_eq!(text_of(&r.lines).trim(), "◆ hello");
    }
    assert!(!t.flush_streaming());
}

#[test]
fn owner_map_points_rows_at_entries() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.push_user("question");
    t.push_assistant("answer");
    let r = t.rendered(theme, 40);
    assert_eq!(r.owner.len(), r.lines.len());
    assert_eq!(r.owner[0], 0);
    assert_eq!(r.owner[1], 0, "blank row belongs to the user entry");
    assert!(r.owner.contains(&1));
    assert_eq!(r.starts.len(), 2);
}

#[test]
fn a_failed_check_leaves_one_actionable_row_without_changes() {
    let mut t = Transcript::new();
    t.start_tool("read", "read_file", "src/lib.rs");
    t.finish_tool("read", "read_file", false, "contents", None, 1);
    t.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 42,
        goal: "Inspect \x1b[31mfiles in the source directory and report back".into(),
        elapsed: Duration::from_millis(2400),
        status: TaskStatus::Completed,
        check: Some(TaskCheck {
            command: "cargo fmt --check".into(),
            passed: false,
        }),
        changes: None,
        undone: false,
    });
    t.push_notice(Level::Info, "A later notice");

    assert!(t.task_result(None).is_none());
    assert_eq!(t.task_result_epoch_at(1), None);
    assert_eq!(t.search("cargo fmt")[0].entry, 1);
    assert_eq!(t.last_interactable(), Some(1));
    assert_eq!(t.last_tool(), Some(0));
    assert_eq!(t.step_focus(Some(0), 1), Some(1));
    assert_eq!(t.step_focus(Some(1), -1), Some(0));

    let width = 48;
    let r = t.rendered(Theme::default(), width);
    let span = r.starts[1]..r.starts[2];
    let rows = &r.lines[span.clone()];
    assert_eq!(rows.len(), 1);
    assert_eq!(&r.owner[span], &[1]);
    assert!(rows[0].width() <= usize::from(width));
    let text = text_of(rows);
    assert_eq!(text.trim(), "› Check failed");
}

#[test]
fn routine_replies_end_at_the_answer_even_after_a_passing_check() {
    for check in [
        None,
        Some(TaskCheck {
            command: "cargo check".into(),
            passed: true,
        }),
    ] {
        let mut t = Transcript::new();
        t.push_user("Why is this flaky?");
        t.push_assistant("The two tests share a directory.");
        t.push_task_receipt(TaskReceipt {
            audit: Default::default(),
            id: 42,
            goal: "Why is this flaky?".into(),
            elapsed: Duration::from_secs(9),
            status: TaskStatus::Completed,
            check,
            changes: None,
            undone: false,
        });

        let r = t.rendered(Theme::default(), 48);
        assert_eq!(
            text_of(&r.lines).lines().last().unwrap().trim(),
            "◆ The two tests share a directory."
        );
        assert!(!r.owner.contains(&2), "the receipt owns no visible rows");
        assert_eq!(t.last_interactable(), None);
        assert!(t.search("Task complete").is_empty());
        assert!(!t.plain_text().contains("Task complete"));
        assert_eq!(t.last_task_receipt().map(|receipt| receipt.id), Some(42));
    }
}

#[test]
fn latest_changes_have_a_frozen_preview_and_undo_only_while_live() {
    use super::super::composer::ComposerAction;

    let root = std::env::temp_dir().join(format!("kazi-tui-result-{}", std::process::id()));
    let checkpoints = crate::tools::checkpoint::Checkpointing::new(root.join("store"));
    let epoch = checkpoints.open_task_epoch("Write a file", 0, 0);
    let file = root.join("edited.txt");
    checkpoints.snapshot(&file);
    std::fs::write(&file, "new contents").unwrap();
    let changes = checkpoints.task_changes(epoch);
    std::fs::remove_dir_all(root).unwrap();
    let changes = changes.unwrap().unwrap();

    let mut t = Transcript::new();
    t.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 1,
        goal: "Write a file".into(),
        elapsed: Duration::from_secs(1),
        status: TaskStatus::Completed,
        check: None,
        changes: Some(changes),
        undone: false,
    });
    let receipt = t.last_task_receipt().unwrap();
    assert_eq!(receipt.line_counts(), Some((1, 0)));
    let mut lines = Vec::new();
    let actions = receipt.render(Theme::default(), 60, 1, &mut lines, true);
    let text = text_of(&lines);
    assert!(
        text.contains("Task #1 completed · 1 file changed · 1.0s"),
        "{text}"
    );
    assert!(text.contains("edited.txt") && text.contains("+1"), "{text}");
    assert!(text.contains("No configured check ran"), "{text}");
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].row, lines.len() - 1);
    assert_eq!(
        actions[0].hits.iter().map(|hit| hit.2).collect::<Vec<_>>(),
        [
            ComposerAction::TaskPatch { id: 1, undo: false },
            ComposerAction::TaskDetails(1),
            ComposerAction::TaskPatch { id: 1, undo: true },
        ]
    );
    let json = serde_json::to_string(receipt).unwrap();
    assert!(!json.contains("\"counts\""));
    let archived: TaskReceipt = serde_json::from_str(&json).unwrap();
    assert_eq!(archived.line_counts(), Some((1, 0)));
    let mut lines = Vec::new();
    let actions = archived.render(Theme::default(), 80, 1, &mut lines, true);
    assert_eq!(actions[0].hits.len(), 2);
    let text = text_of(&lines);
    assert!(
        text.contains("View diff") && !text.contains("Undo"),
        "{text}"
    );
    let mut lines = Vec::new();
    assert!(receipt
        .render(Theme::default(), 40, 1, &mut lines, false)
        .is_empty());
    assert_eq!(text_of(&lines).trim(), "› 1 file changed");
    assert_eq!(t.last_interactable(), Some(0));
    t.mark_task_undone(epoch);
    assert_eq!(
        text_of(&t.rendered(Theme::default(), 40).lines).trim(),
        "› 1 file reverted"
    );
}

#[test]
fn receipt_bounds_files_and_keeps_check_results_visible_at_small_widths() {
    let root = std::env::temp_dir().join(format!("kazi-tui-many-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let checkpoints = crate::tools::checkpoint::Checkpointing::new(root.join("store"));
    let epoch = checkpoints.open_task_epoch("Edit files", 0, 0);
    for i in 0..5 {
        let path = root.join(format!("测试{i}.rs"));
        std::fs::write(&path, "old\n").unwrap();
        checkpoints.snapshot(&path);
        std::fs::write(&path, "new\nlines\n").unwrap();
    }
    let changes = checkpoints.task_changes(epoch).unwrap().unwrap();
    std::fs::remove_dir_all(root).unwrap();
    let mut t = Transcript::new();
    t.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 99,
        goal: "Edit files".into(),
        elapsed: Duration::from_millis(3200),
        status: TaskStatus::Completed,
        check: Some(TaskCheck {
            command: "cargo \x1b[31mtest\n--lib".into(),
            passed: false,
        }),
        changes: Some(changes),
        undone: false,
    });
    assert_eq!(t.last_task_receipt().unwrap().line_counts(), Some((10, 5)));
    for width in [28, 40, 60, 80, 120] {
        let r = t.rendered(Theme::default(), width);
        let text = text_of(&r.lines);
        assert!(
            r.lines.iter().all(|line| line.width() <= width as usize),
            "{text}"
        );
        assert_eq!(text.matches("+2 -1").count(), 3, "{text}");
        assert!(
            text.contains("2 more") && text.contains("Check failed"),
            "{text}"
        );
        assert!(
            !text.contains("completed") && !text.contains('\x1b'),
            "{text}"
        );
        if width >= 40 {
            assert!(text.contains("cargo test --lib"), "{text}");
        }
    }
    t.push_user("Next task");
    let r = t.rendered(Theme::default(), 80);
    assert_eq!(r.owner.iter().filter(|&&owner| owner == 0).count(), 1);
    assert!(text_of(&r.lines).contains("Check failed · 5 files changed"));
}

#[test]
fn receipt_id_tracks_the_task_when_older_entries_are_trimmed() {
    let mut t = Transcript::new();
    t.push_user("Earlier task");
    let goal = "First line\nSecond line\n";
    t.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 42,
        goal: goal.into(),
        elapsed: Duration::ZERO,
        status: TaskStatus::Cancelled,
        check: None,
        changes: None,
        undone: false,
    });
    for _ in 0..MAX_ENTRIES - 1 {
        t.push_notice(Level::Info, "Later notice");
    }

    assert_eq!(t.last_interactable(), Some(0));
    assert_eq!(t.task_receipt_at(0).map(|receipt| receipt.id), Some(42));
    let receipt = t.task_receipt(42).unwrap();
    assert_eq!(receipt.goal, goal);
    assert_eq!(receipt.status, TaskStatus::Cancelled);

    t.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 43,
        goal: "Another task".into(),
        elapsed: Duration::ZERO,
        status: TaskStatus::Failed(Box::new(super::super::failure::Failure::describe(
            &crate::agent::AgentError::RoundsExceeded(5),
        ))),
        check: None,
        changes: None,
        undone: false,
    });
    assert_eq!(t.task_receipt(42).unwrap().goal, goal);
    assert_eq!(t.last_task_receipt().map(|receipt| receipt.id), Some(43));
}

#[test]
fn entries_are_capped() {
    let mut t = Transcript::new();
    for i in 0..(MAX_ENTRIES + 20) {
        t.push_notice(Level::Info, format!("n{i}"));
    }
    assert_eq!(t.len(), MAX_ENTRIES);
}

#[test]
fn search_finds_entries_and_previews() {
    let mut t = Transcript::new();
    t.push_user("find the needle here");
    t.push_assistant("nothing");
    t.start_tool("a", "read_file", "src/needle.rs");
    let hits = t.search("NEEDLE");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].entry, 0);
    assert!(hits[0].preview.to_lowercase().contains("needle"));
    assert!(t.search("  ").is_empty());
}

#[test]
fn abandoned_running_cards_stop_spinning() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "cargo test");
    t.abandon_running("(interrupted)");
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("(interrupted)"), "got: {text}");
}

#[test]
fn control_bytes_are_stripped_from_tool_output() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "printf");
    t.finish_tool(
        "a",
        "run_command",
        false,
        "\u{1b}[31mred\u{1b}[0m\ttext\nnext".to_string(),
        None,
        1,
    );
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(!text.contains('\u{1b}'), "escape leaked: {text:?}");
    assert!(text.contains("red"));
    assert!(text.contains("text"));
}

#[test]
fn code_blocks_are_copied_newest_first() {
    let mut t = Transcript::new();
    t.push_assistant("before\n```rust\nfn a() {}\n```\nmiddle\n```python\nx = 1\n```\nafter");
    assert_eq!(t.code_block(1).as_deref(), Some("x = 1"));
    assert_eq!(t.code_block(2).as_deref(), Some("fn a() {}"));
    assert!(t.code_block(3).is_none());

    t.push_assistant("```\nsecond answer\n```");
    assert_eq!(t.code_block(1).as_deref(), Some("second answer"));
    assert_eq!(t.code_block(2).as_deref(), Some("x = 1"));
    assert!(t.code_block(0).is_none());
}

#[test]
fn entry_text_exposes_one_row_for_copy() {
    let mut t = Transcript::new();
    t.push_user("question");
    t.start_tool("a", "read_file", "src/main.rs");
    t.finish_tool("a", "read_file", false, "file body", None, 1);
    assert_eq!(t.entry_text(0).as_deref(), Some("question"));
    let tool = t.entry_text(1).expect("tool entry");
    assert!(
        tool.contains("read_file") && tool.contains("file body"),
        "{tool}"
    );
    assert!(t.entry_text(99).is_none());
}

#[test]
fn last_assistant_returns_the_latest_answer() {
    let mut t = Transcript::new();
    assert!(t.last_assistant().is_none());
    t.push_assistant("one");
    t.push_assistant("two");
    assert_eq!(t.last_assistant(), Some("two"));
}

#[test]
fn copy_targets_walk_back_through_tool_cards() {
    let mut t = Transcript::new();
    assert!(t.tool_output(1).is_none());
    t.start_tool("a", "run_command", "cargo test");
    t.finish_tool("a", "run_command", false, "ok output", None, 1);
    t.start_tool("b", "write_file", "src/x.rs");
    t.finish_tool(
        "b",
        "write_file",
        false,
        "",
        Some("@@ -1 +1 @@\n-a\n+b".into()),
        1,
    );

    assert_eq!(t.tool_output(1).as_deref(), Some("@@ -1 +1 @@\n-a\n+b"));
    assert_eq!(t.tool_output(2).as_deref(), Some("ok output"));
    assert!(t.tool_output(3).is_none());
    assert!(t.tool_output(0).is_none());
    assert_eq!(
        t.diff_card(1).map(|(n, _, _)| n).as_deref(),
        Some("write_file")
    );
    assert!(t.diff_card(2).is_none());
}

#[test]
fn a_long_cjk_output_line_uses_one_preview_row_even_in_detailed_mode() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    let output = format!("{}\nvisible next line", "宽".repeat(4000));
    t.start_tool("a", "run_command", "print report");
    t.finish_tool("a", "run_command", false, output, None, 1);
    for detailed in [false, true] {
        t.set_details(detailed);
        let r = t.rendered(theme, 38);
        assert_eq!(r.lines.len(), 3, "{}", text_of(&r.lines));
        assert!(r.lines.iter().all(|line| line.width() <= 38));
        let text = text_of(&r.lines);
        assert!(text.contains("…\n"), "{text}");
        assert!(text.contains("visible next line"), "{text}");
    }
}

#[test]
fn errors_have_room_for_diagnostics_but_stay_bounded() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "false");
    let output: String = (1..=12).map(|i| format!("err {i}\n")).collect();
    t.finish_tool("a", "run_command", true, output, None, 4);
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("err 3"), "{text}");
    assert!(text.contains("9 more lines"), "{text}");
    assert!(!text.contains("err 4"), "{text}");
}

#[test]
fn touched_files_aggregates_diffs_from_tool_cards() {
    let mut t = Transcript::new();
    t.start_tool("r1", "read_file", "src/lib.rs");
    t.finish_tool("r1", "read_file", false, "ok", None, 5);
    t.start_tool("w1", "write_file", "src/a.rs (20B)");
    t.finish_tool(
        "w1",
        "write_file",
        false,
        "wrote",
        Some("@@ -1,2 +1,3 @@\n ctx\n-old\n+new1\n+new2".into()),
        10,
    );
    t.start_tool("p1", "apply_patch", "src/a.rs");
    t.finish_tool(
        "p1",
        "apply_patch",
        false,
        "patched",
        Some("@@ -10 +10 @@\n-stale\n+fresh".into()),
        8,
    );
    t.start_tool("e1", "edit_file", "src/b.rs");
    t.finish_tool("e1", "edit_file", true, "conflict", None, 4);

    let files = t.touched_files();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "src/a.rs");
    assert_eq!((files[0].added, files[0].removed), (3, 2));
    assert_eq!(files[0].state, ToolState::Ok);
    assert_eq!(files[1].path, "src/b.rs");
    assert_eq!(files[1].state, ToolState::Error);
}

fn prose_width(line: &Line<'static>) -> usize {
    let mut total = 0;
    let mut used = 0;
    for span in &line.spans {
        total += UnicodeWidthStr::width(span.content.as_ref());
        if !span.content.trim().is_empty() {
            used = total;
        }
    }
    used
}

#[test]
fn user_and_notice_wrap_at_word_boundaries_as_the_terminal_resizes() {
    let mut t = Transcript::new();
    let text = "long words ".repeat(40);
    t.push_user(&text);
    t.push_notice(Level::Info, &text);
    for width in [80, 150, 270, 60] {
        let r = t.rendered(Theme::default(), width);
        let limit = usize::from(width);
        let widths: Vec<_> = r.lines.iter().map(prose_width).collect();
        assert!(widths.iter().all(|&used| used <= limit), "{widths:?}");
        assert!(
            widths.iter().filter(|&&used| used >= limit - 7).count() >= 2,
            "{widths:?}"
        );
        let visible = text_of(&r.lines);
        assert_eq!(visible.matches("long").count(), 80);
        assert_eq!(visible.matches("words").count(), 80);
    }
}

#[test]
fn eight_consecutive_tools_fold_into_one_task_group() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.push_user("inspect the repo");
    for i in 0..6 {
        let id = format!("r{i}");
        t.start_tool(&id, "read_file", format!("src/f{i}.rs"));
        t.finish_tool(&id, "read_file", false, "1: fn f() {}", None, 100);
    }
    t.start_tool("write", "write_file", "src/x.rs (10B)");
    t.finish_tool(
        "write",
        "write_file",
        false,
        "wrote",
        Some("@@ -1 +1 @@\n-old\n+new".into()),
        100,
    );
    t.start_tool("fail", "run_command", "cargo test");
    t.finish_tool(
        "fail",
        "run_command",
        true,
        "exit code: 1\n--- stdout ---\n\n--- stderr ---\nboom\n--- end (5 ms) ---",
        None,
        5,
    );

    let r = t.rendered(theme, 100);
    let text = text_of(&r.lines);
    assert_eq!(text.matches("8 tool calls").count(), 1, "{text}");
    assert!(text.contains("7 ok"), "{text}");
    assert!(text.contains("1 failed"), "{text}");
    assert!(text.contains("1 file"), "{text}");
    assert!(text.contains("705ms"), "{text}");
    assert!(text.contains("Expand"), "{text}");
    assert!(text.contains("Run cargo test"), "{text}");
    assert!(text.contains("Details"), "{text}");
    assert_eq!(
        r.lines.len(),
        5,
        "user block + summary + one failure row: {text}"
    );

    // Seven cards are folded away, yet each keeps its own index, output and
    // search hit; the folded rows all resolve to the group header.
    assert_eq!(
        t.tool_at(4).map(|card| card.summary.as_str()),
        Some("src/f3.rs")
    );
    assert_eq!(t.search("src/f3.rs")[0].entry, 4);
    assert_eq!(t.visible_owner(4), 1);
    assert_eq!(t.tool_output(6).as_deref(), Some("1: fn f() {}"));
    assert_eq!(t.touched_files()[0].path, "src/x.rs");
}

#[test]
fn parallel_tools_keep_launch_order_and_indices_when_folded() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "a.txt");
    t.start_tool("b", "search_files", "needle");
    t.start_tool("c", "glob", "*.rs");
    // finish out of launch order
    t.finish_tool("c", "glob", false, "one.rs", None, 30);
    t.finish_tool("a", "read_file", false, "1: one", None, 10);
    t.finish_tool(
        "b",
        "search_files",
        false,
        "no matches for `needle` under .",
        None,
        20,
    );

    let folded = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(folded.lines().count(), 1, "{folded}");
    assert!(
        folded.contains("Explored") && folded.contains("3 ok"),
        "{folded}"
    );
    assert!(!folded.contains("a.txt"), "{folded}");
    assert_eq!(t.visible_owner(1), 0);
    assert_eq!(t.visible_owner(2), 0);
    assert_eq!(t.tool_at(2).map(|card| card.id.as_str()), Some("c"));
    assert_eq!(t.search("needle")[0].entry, 1);

    assert!(t.toggle_group(0));
    let expanded = text_of(&t.rendered(theme, 80).lines);
    let a = expanded.find("Read a.txt").unwrap();
    let b = expanded.find("Search needle").unwrap();
    let c = expanded.find("Find files *.rs").unwrap();
    assert!(a < b && b < c, "{expanded}");
    assert!(expanded.contains("Collapse"), "{expanded}");
}

#[test]
fn folded_group_keeps_failed_denied_cancelled_and_not_started_explicit() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("ok", "read_file", "keep.rs");
    t.finish_tool("ok", "read_file", false, "1: x", None, 1);
    t.start_tool("denied", "run_command", "rm -rf build");
    t.finish_tool(
        "denied",
        "run_command",
        true,
        "the user declined to run this command. Do not retry it; acknowledge and propose a different approach.",
        None,
        2,
    );
    t.start_tool("cancelled", "apply_patch", "src/x.rs");
    t.finish_tool(
        "cancelled",
        "apply_patch",
        true,
        "cancelled while running: the task was interrupted, so this call has no result",
        None,
        3,
    );
    t.start_tool("skipped", "write_file", "src/y.rs");
    t.finish_tool(
        "skipped",
        "write_file",
        true,
        "not started: the task was interrupted before this call began, so it had no effect",
        None,
        0,
    );
    t.start_tool("failed", "run_command", "cargo build");
    t.finish_tool(
        "failed",
        "run_command",
        true,
        "exit code: 101\n--- stdout ---\n\n--- stderr ---\nboom\n--- end (4 ms) ---",
        None,
        4,
    );

    let r = t.rendered(theme, 90);
    let text = text_of(&r.lines);
    assert_eq!(r.lines.len(), 5, "summary + four failure rows: {text}");
    assert!(text.contains("5 tool calls"), "{text}");
    assert!(text.contains("1 ok"), "{text}");
    for state in ["denied", "cancelled", "not started", "failed"] {
        assert!(text.contains(state), "missing {state}: {text}");
    }
    assert!(text.contains("Run rm -rf build"), "{text}");
    assert!(text.contains("Patch src/x.rs"), "{text}");
    assert!(text.contains("Write src/y.rs"), "{text}");
    assert!(text.contains("Run cargo build"), "{text}");
    assert_eq!(text.matches("Details").count(), 4, "{text}");
    assert!(r.lines[1..].iter().all(|line| line.width() == 90));

    // Every terminal state stays addressable even though the header folds
    // the remaining cards away.
    for index in 1..=4 {
        assert_eq!(t.visible_owner(index), index, "row {index}: {text}");
        assert!(t.tool_at(index).is_some(), "card {index}");
    }
    assert_eq!(t.visible_owner(0), 0);
    assert!(t.search("declined")[0].entry == 1);
}

#[test]
fn a_lone_tool_keeps_its_own_card_and_has_no_group() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "src/main.rs");
    t.finish_tool("a", "read_file", false, "1: fn main() {}", None, 12);
    let text = text_of(&t.rendered(theme, 80).lines);
    assert!(text.contains("Read src/main.rs"), "{text}");
    assert!(!text.contains("Expand"));
    assert!(!t.toggle_group(0));
    assert_eq!(t.visible_owner(0), 0);
}

#[test]
fn pending_commands_show_only_the_latest_three_lines_and_expire_on_finish() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("cmd", "run_command", "cargo test");
    t.command_progress("cmd", 4, "early\r\nfirst\r\n\x1b[31msecond\x1b[0m\nlast\n");
    let text = text_of(&t.rendered(theme, 60).lines);
    assert!(text.contains("▶ Run cargo test"), "{text}");
    assert!(text.contains("4s"), "{text}");
    assert!(!text.contains("early") && !text.contains('\x1b'), "{text}");
    assert_eq!(text.lines().count(), 4, "{text}");
    for line in ["first", "second", "last"] {
        assert!(text.contains(line), "{text}");
    }
    assert!(t.search("second").is_empty());
    assert!(t.tool_at(0).is_none());
    t.finish_tool("cmd", "run_command", false, "finished", None, 4312);
    t.command_progress("cmd", 6, "stale");
    let finished = text_of(&t.rendered(theme, 60).lines);
    assert!(finished.contains("finished") && finished.contains("4.3s"));
    assert!(!finished.contains("second") && !finished.contains("stale"));
    assert_eq!(t.tool_output(1).as_deref(), Some("finished"));
}

#[test]
fn folded_progress_prefers_the_live_process_and_keeps_completed_work_visible() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("r", "read_file", "a.txt");
    t.finish_tool("r", "read_file", false, "1: text", None, 20);
    t.start_tool("s", "search_files", "needle");
    t.finish_tool("s", "search_files", false, "file:1: text", None, 20);
    t.start_tool("cmd", "run_command", "cargo test");
    t.start_tool("queued", "run_command", "cargo check");
    t.command_progress("cmd", 3, "test live ... ok");
    let folded = text_of(&t.rendered(theme, 80).lines);
    for fact in [
        "1 read ",
        "1 search ",
        "▶ Run cargo test",
        "3s",
        "test live ... ok",
    ] {
        assert!(folded.contains(fact), "missing {fact}: {folded}");
    }
    assert!(!folded.contains("cargo check"));
    let clipped = t.viewport(theme, 80, (0, 1), 2);
    assert_eq!(clipped.group_headers, vec![0, 1]);
    assert!(t.toggle_group(0));
    let open = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(open.matches("test live ... ok").count(), 1, "{open}");
    assert!(open.contains("cargo check"), "{open}");
    t.abandon_running("interrupted");
    assert!(!text_of(&t.rendered(theme, 80).lines).contains("test live ... ok"));
}

#[test]
fn a_leading_failed_call_stays_clickable_below_the_live_group_header() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("r", "read_file", "missing.txt");
    t.finish_tool("r", "read_file", true, "file missing", None, 20);
    t.start_tool("cmd", "run_command", "cargo test");
    t.command_progress("cmd", 3, "first\nsecond");
    let view = t.viewport(theme, 80, (0, 0), 10);
    assert_eq!(view.group_headers, vec![0, 1, 2, 3]);
    assert!(text_of(&view.lines[4..]).contains("missing.txt"));
    assert!(t.toggle_output(0));
    let view = t.viewport(theme, 80, (0, 1), 10);
    assert_eq!(view.group_headers, vec![0, 1, 2]);
    assert!(text_of(&view.lines[3..]).contains("file missing"));
}

#[test]
fn a_running_group_names_the_current_tool_and_parallel_count() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "a.rs");
    t.start_tool("b", "search_files", "needle");
    t.start_tool("c", "run_command", "cargo test");
    let text = text_of(&t.rendered(theme, 100).lines);
    assert!(text.contains("3 tool calls"), "{text}");
    assert!(text.contains("▶ Run cargo test"), "{text}");
    assert!(text.contains("+2 parallel"), "{text}");
    assert!(text.contains("Expand"), "{text}");
    assert!(!text.contains(" ok"), "no call finished yet: {text}");
    t.start_tool("c", "run_command", "long command ".repeat(40));
    let narrow = text_of(&t.rendered(theme, 59).lines);
    assert!(
        narrow.contains("▶ Run") && narrow.contains("+2 parallel"),
        "{narrow}"
    );
    t.finish_tool(
        "c",
        "run_command",
        true,
        "exit code: 1\n--- stderr ---\ntest cancelled before it started",
        None,
        18,
    );
    assert!(text_of(&t.rendered(theme, 59).lines).contains("failed"));
}

#[test]
fn prose_splits_tool_runs_into_separate_groups() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    for i in 0..2 {
        let id = format!("a{i}");
        t.start_tool(&id, "read_file", format!("a{i}.rs"));
        t.finish_tool(&id, "read_file", false, "1: x", None, 5);
    }
    t.push_assistant("first round done");
    for i in 0..2 {
        let id = format!("b{i}");
        t.start_tool(&id, "read_file", format!("b{i}.rs"));
        t.finish_tool(&id, "read_file", false, "1: y", None, 5);
    }
    let text = text_of(&t.rendered(theme, 90).lines);
    assert_eq!(text.matches("Explored").count(), 2, "{text}");
    assert!(t.toggle_group(0));
    let text = text_of(&t.rendered(theme, 90).lines);
    assert_eq!(text.matches("Explored").count(), 2, "{text}");
    assert!(text.contains("Read a0.rs"), "{text}");
    assert!(
        !text.contains("Read b0.rs"),
        "the second group stays folded: {text}"
    );
}

#[test]
fn a_sixty_column_group_summary_keeps_count_counts_file_and_duration() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    for i in 0..6 {
        let id = format!("r{i}");
        t.start_tool(&id, "read_file", format!("src/f{i}.rs"));
        t.finish_tool(&id, "read_file", false, "1: fn f() {}", None, 100);
    }
    t.start_tool("write", "write_file", "src/x.rs (10B)");
    t.finish_tool(
        "write",
        "write_file",
        false,
        "wrote",
        Some("@@ -1 +1 @@\n-old\n+new".into()),
        100,
    );
    t.start_tool("fail", "run_command", "cargo test");
    t.finish_tool("fail", "run_command", true, "boom", None, 5);

    let r = t.rendered(theme, 60);
    let head = r
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .find(|line| line.contains("tool calls"))
        .expect("group summary");
    for fact in ["8 tool calls", "7 ok", "1 failed", "1 file", "705ms"] {
        assert!(head.contains(fact), "missing {fact}: {head}");
    }
    assert!(UnicodeWidthStr::width(head.as_str()) <= 60, "{head}");
}

#[test]
fn a_reused_tool_id_does_not_rewrite_a_finished_card_from_an_earlier_task() {
    let mut t = Transcript::new();
    t.push_user("task one");
    t.start_tool("call_1", "read_file", "old.rs");
    t.finish_tool("call_1", "read_file", false, "old body", None, 1);
    t.push_user("task two");
    t.start_tool("call_1", "read_file", "new.rs");
    assert_eq!(
        t.tool_at(1).map(|card| card.summary.as_str()),
        Some("old.rs"),
        "the earlier call is not turned back into a running card"
    );
    t.finish_tool("call_1", "read_file", false, "new body", None, 2);
    assert_eq!(t.tool_output(1).as_deref(), Some("new body"));
    assert_eq!(t.tool_output(2).as_deref(), Some("old body"));
    assert_eq!(t.len(), 4, "two tasks keep two cards");
}

#[test]
fn touched_files_keeps_distinct_paths_with_spaces_and_opens_the_latest_edit() {
    let mut transcript = Transcript::new();
    for (id, tool, summary) in [
        ("first", "write_file", "docs/user guide.md (12B)"),
        ("second", "edit_file", "docs/user notes (draft).md"),
        ("third", "apply_patch", "docs/user guide.md (−1/+1 lines)"),
    ] {
        transcript.start_tool(id, tool, summary);
        transcript.finish_tool(
            id,
            tool,
            false,
            "done",
            Some("@@ -1 +1 @@\n-old\n+new".into()),
            5,
        );
    }
    let files = transcript.touched_files();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "docs/user guide.md");
    assert_eq!((files[0].added, files[0].removed), (2, 2));
    assert_eq!(files[0].result, Some(2));
    assert_eq!(files[1].path, "docs/user notes (draft).md");
    assert_eq!(files[1].result, Some(1));
}
