use std::time::Duration;

use ratatui::text::Line;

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
fn consecutive_tool_rows_stack_and_prose_gets_the_blank() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    for i in 0..3 {
        t.start_tool(format!("t{i}"), "run_command", format!("cmd {i}"));
        t.finish_tool(&format!("t{i}"), "run_command", false, "ok", None, 5);
    }
    let rows = t.rendered(theme, 80).lines.len();
    assert_eq!(rows, 6, "three rows of head+output, no blanks");
    t.push_assistant("done");
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.ends_with("done"), "{text}");
    // the blank belongs to the prose that follows the run, not to each row
    assert_eq!(r.lines.len(), 8, "{text}");
    assert!(r.lines[6].spans.is_empty(), "blank separator: {text}");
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
    let text = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(text.lines().count(), 4, "{text}");
    assert!(text.contains("Read a.txt  · 2 lines"), "{text}");
    assert!(text.contains("Search phrase  · no matches"), "{text}");
    assert!(text.contains("Find files *.rs  · 2 paths"), "{text}");
    assert!(
        text.contains("Write draft.txt  · staged for review"),
        "{text}"
    );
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
fn recorded_file_changes_leave_a_single_row_with_the_count() {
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
    assert_eq!(
        text_of(&t.rendered(Theme::default(), 40).lines).trim(),
        "› 1 file changed"
    );
    assert_eq!(t.last_interactable(), Some(0));
    t.mark_task_undone(epoch);
    assert_eq!(
        text_of(&t.rendered(Theme::default(), 40).lines).trim(),
        "› 1 file reverted"
    );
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
