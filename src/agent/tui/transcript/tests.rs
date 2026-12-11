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
    assert!(text.contains("read_file src/main.rs"), "got: {text}");
    assert!(text.contains("search_files needle"));
    assert_eq!(text.matches("read_file").count(), 1);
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
    let idx = t.entries.len() - 1;
    t.toggle_entry(idx);
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("+1"), "added count: {text}");
    assert!(text.contains("−1"), "removed count: {text}");
    assert!(text.contains("-new"));
    assert!(text.contains("+new2"));
    assert!(r
        .lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .any(|s| s.style.fg == Some(theme.add)));
}

#[test]
fn cards_expand_and_collapse() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "cargo test");
    let output: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    t.finish_tool("a", "run_command", false, output, None, 1200);
    let collapsed = {
        let r = t.rendered(theme, 80);
        text_of(&r.lines).clone()
    };
    assert!(collapsed.contains("more lines"), "{collapsed}");
    assert!(
        !collapsed.contains("Ctrl+O"),
        "no key hint per row: {collapsed}"
    );
    // the fold marker is the card's affordance, drawn before the tool
    // name (inside the card's corner)
    assert!(collapsed.contains("▸ ✓ run_command"), "{collapsed}");
    assert!(!collapsed.contains("line 30"));
    let idx = t.entries.len() - 1;
    assert_eq!(t.toggle_entry(idx), Some(true));
    let expanded = {
        let r = t.rendered(theme, 80);
        text_of(&r.lines).clone()
    };
    assert!(expanded.contains("line 30"));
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
        "exit code: 1\n--- stdout ---\n\n--- stderr ---\nboom: not found\n--- end (5 ms) ---",
        None,
        5,
    );
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("exit code: 1"), "{text}");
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
fn a_tool_row_uses_tree_connector_and_rail() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "a.txt");
    t.finish_tool("a", "read_file", false, "one\ntwo\nthree", None, 200);
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    // head + three content rows: the third line is shown because a marker
    // would have cost the same row
    assert_eq!(text.lines().count(), 4, "{text}");
    assert!(text.starts_with(" ▸ ✓ read_file a.txt"), "{text}");
    assert!(!text.contains('╭'), "no card frame: {text}");
    assert!(text.contains(theme.glyphs.tree_elbow), "elbow: {text}");
    assert!(text.contains(theme.glyphs.vbar), "guide rail: {text}");
    assert!(!text.contains("more line"), "{text}");

    // a genuinely longer result folds, and the marker counts the rest
    let mut long = Transcript::new();
    long.start_tool("a", "run_command", "x");
    long.finish_tool("a", "run_command", false, "l1\nl2\nl3\nl4\nl5", None, 5);
    let r = long.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("… 3 more lines"), "{text}");
    assert!(
        !text.contains("Ctrl+O"),
        "the key is not repeated per row: {text}"
    );
}

#[test]
fn details_toggle_expands_everything() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "x");
    let output: String = (1..=20).map(|i| format!("row {i}\n")).collect();
    t.finish_tool("a", "run_command", false, output, None, 10);
    t.set_details(true);
    let r = t.rendered(theme, 80);
    assert!(text_of(&r.lines).contains("row 20"));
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
        assert_eq!(text_of(&r.lines).trim(), "hello");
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
fn receipt_review_rows_include_a_failed_check_without_changes() {
    let mut t = Transcript::new();
    t.start_tool("read", "read_file", "src/lib.rs");
    t.push_task_receipt(TaskReceipt {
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
    assert_eq!(rows.len(), 3);
    assert_eq!(&r.owner[span], &[1, 1, 1]);
    assert!(rows.iter().all(|line| line.width() <= usize::from(width)));
    let text = text_of(rows);
    assert!(text.contains("Task complete · 2.4s · Inspect files"));
    assert!(text.contains("Check failed · No recorded file changes"));
    assert!(text.contains("Enter review"));
}

#[test]
fn receipt_id_tracks_the_task_when_older_entries_are_trimmed() {
    let mut t = Transcript::new();
    t.push_user("Earlier task");
    let goal = "First line\nSecond line\n";
    t.push_task_receipt(TaskReceipt {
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
        id: 43,
        goal: "Another task".into(),
        elapsed: Duration::ZERO,
        status: TaskStatus::Failed,
        check: None,
        changes: None,
        undone: false,
    });
    assert!(t.task_receipt(42).is_none());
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
fn long_output_wraps_within_width() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "a.txt");
    t.finish_tool("a", "read_file", false, "x".repeat(200), None, 1);
    let r = t.rendered(theme, 40);
    for line in &r.lines {
        let w: usize = line
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        assert!(w <= 40, "row too wide ({w}): {line:?}");
    }
}

#[test]
fn errors_show_more_rows_while_collapsed() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "false");
    let output: String = (1..=12).map(|i| format!("err {i}\n")).collect();
    t.finish_tool("a", "run_command", true, output, None, 4);
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(text.contains("err 6"), "errors show 6 rows: {text}");
    assert!(!text.contains("err 7"));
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
