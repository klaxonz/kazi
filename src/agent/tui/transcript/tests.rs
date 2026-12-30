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
fn delivered_steering_is_searchable_and_stays_in_the_original_turn() {
    let mut t = Transcript::new();
    t.push_user("check timeout");
    let correction = "only inspect\n不要修改重试次数";
    t.push_steering(correction);
    t.push_assistant("15 seconds");
    t.push_user("next task");
    assert_eq!(t.turn_bounds(1), Some((0, 3)));
    assert_eq!(t.prompt_at(1), None);
    assert_eq!(t.entry_text(1).as_deref(), Some(correction));
    assert_eq!(t.chat_turns().count(), 4);
    let hits = t.search("重试");
    assert_eq!(hits.len(), 1);
    assert_eq!(t.hit_label(&hits[0]), "Steer");
    let view = t.viewport(Theme::default(), 80, (0, 0), 24);
    let rendered = text_of(&view.lines);
    assert!(rendered.contains("Steer delivered"));
    assert!(rendered.contains("only inspect"));
    assert!(rendered.contains("不要修改重试次数"));
}

#[test]
fn summary_preview_updates_one_row_owner_and_stays_out_of_answers_and_search() {
    use super::SummaryState::*;
    let mut t = Transcript::new();
    t.push_user("question");
    t.summary_delta("");
    t.summary_delta(" \n ");
    assert!(!t.summary_active());
    assert_eq!(t.len(), 1);

    t.summary_delta("核对");
    assert!(t.summary_active());
    assert_eq!(t.summary_at(1).unwrap().state, Live);
    let theme = Theme::default();
    let _ = t.viewport(theme, 80, (0, 0), 24);
    t.reset_entry_renders();
    t.summary_delta("配置");
    let preview = t.viewport(theme, 80, (0, 0), 24);
    assert!(text_of(&preview.lines).contains("核对配置"));
    assert_eq!(t.entry_renders(), 1);
    assert_eq!(t.len(), 2);
    t.start_tool("one", "read_file", "sync.txt");
    t.finish_tool("one", "read_file", false, "timeout = 15", None, 3);
    assert!(!t.summary_active());
    assert_eq!(t.summary_at(1).unwrap().state, Folded);
    t.summary_delta("确认超时");
    t.merge_summaries();
    t.push_assistant("15 seconds");
    assert_eq!(t.summary_at(1).unwrap().state, Merged(2));
    assert_eq!(t.summary_at(3).unwrap().state, Hidden);
    assert_eq!(t.visible_owner(3), 1);
    assert!(t.is_interactable_at(1));
    assert!(!t.is_interactable_at(3));
    assert_eq!(t.entry_rows(theme, 80, 3), 0);
    assert_eq!(t.step_focus(Some(1), 1), Some(2));
    assert_eq!(t.step_focus(Some(2), 1), None);
    assert_eq!(t.turn_target(1, 0), Some(4));
    assert!(!t.toggle_summaries(2));
    assert!(!t.toggle_summaries(3));
    assert!(t.toggle_summaries(1));
    assert_eq!(t.summary_at(1).unwrap().state, Expanded);
    assert_eq!(t.summary_at(3).unwrap().state, Expanded);
    assert_eq!(t.visible_owner(3), 3);
    assert_eq!(t.step_focus(Some(2), 1), Some(3));
    assert_eq!(t.entry_text(1), None);
    assert_eq!(t.last_assistant(), Some("15 seconds"));
    assert_eq!(
        t.chat_turns().map(|(_, _, text)| text).collect::<Vec<_>>(),
        ["question", "15 seconds"]
    );
    assert!(t.search("核对").is_empty());
    assert!(t.search("超时").is_empty());
    assert_eq!(
        t.plain_text(),
        "question\nread_file sync.txt timeout = 15\n15 seconds"
    );
    assert!(t.toggle_summaries(3));
    assert_eq!(t.visible_owner(3), 1);
}

#[test]
fn summary_choice_survives_later_tools_but_never_changes_another_turn() {
    use super::SummaryState::*;
    let mut t = Transcript::new();
    t.push_user("first");
    t.summary_delta("phase one");
    assert!(t.toggle_summaries(1));
    assert!(t.summary_at(1).unwrap().expanded);
    t.finish_summary();
    t.summary_delta("phase ");
    t.push_notice(Level::Warn, "note");
    t.summary_delta("two");
    assert_eq!(t.summary_at(2).unwrap().text, "phase two");
    assert_eq!(t.summary_at(2).unwrap().state, Live);
    t.merge_summaries();
    for i in 1..=2 {
        assert_eq!(t.summary_at(i).unwrap().state, Expanded);
    }
    t.push_user("second");
    t.summary_delta("new");
    assert!(!t.summary_at(5).unwrap().expanded);
    assert!(t.fold_turn(1));
    assert_eq!(t.visible_owner(2), 0);
    assert!(!t.toggle_summaries(2));
    assert!(t.reveal_turn(1));
    assert!(t.toggle_summaries(2));
    assert_eq!(t.summary_at(1).unwrap().state, Merged(2));
    assert_eq!(t.summary_at(5).unwrap().state, Live);
    t.abandon_running("stopped");
    assert!(!t.summary_active());
    assert_eq!(t.summary_at(5).unwrap().state, Folded);
    t.summary_delta("retry");
    t.clear_view();
    assert!(!t.summary_active());
    assert!(t.is_empty());
}

#[test]
fn hidden_segments_join_reads_without_inflating_counts_or_losing_failures() {
    let mut t = Transcript::new();
    t.push_user("inspect");
    for n in 0..6 {
        t.summary_delta(&format!("part {n}"));
        t.finish_summary();
        t.start_round();
        let path = format!("{n}.txt");
        t.start_tool(&path, "read_file", &path);
        t.finish_tool(&path, "read_file", n == 3, "result", None, 1);
    }
    assert!(!t.is_group_header(2));
    t.merge_summaries();
    let group = t.group_summary(10).unwrap();
    assert_eq!((group.total, group.done, group.failed), (6, 5, 1));
    assert!(t.is_group_header(2));
    assert_eq!(t.visible_owner(12), 2);
    assert_eq!(t.visible_owner(8), 8);
    assert_eq!(t.visible_owner(7), 1);
    assert!(t.toggle_group(2));
    assert!(t.entry_visible(12));
    assert!(t.toggle_summaries(1));
    assert!(!t.is_group_header(2));
    assert!(t.entry_visible(7));
    assert!(t.toggle_summaries(7));
    assert!(t.entry_visible(12));
    assert!(t.toggle_group(12));
    assert_eq!(t.visible_owner(12), 2);
}

#[test]
fn summary_owner_eviction_promotes_the_remaining_segment() {
    let mut t = Transcript::new();
    t.push_user("question");
    t.summary_delta("first");
    t.finish_summary();
    t.summary_delta("second");
    t.merge_summaries();
    for _ in 0..MAX_ENTRIES - 1 {
        t.push_user("later");
    }
    assert_eq!(
        t.summary_at(0).unwrap().state,
        super::SummaryState::Merged(1)
    );
    assert!(t.toggle_summaries(0));
    assert_eq!(t.summary_at(0).unwrap().text, "second");
}

#[test]
fn live_summary_keeps_receiving_while_hidden_and_uses_the_selected_display() {
    use super::{SummaryDisplay as Mode, SummaryState as State};

    let mut t = Transcript::new();
    assert_eq!(t.summary_display(), Mode::Auto);
    t.push_user("inspect");
    t.summary_delta("progress");
    let theme = Theme::default();
    assert!(t.entry_rows(theme, 80, 1) > 0);

    t.set_summary_display(Mode::Hidden);
    t.summary_delta(" while hidden");
    assert!(t.summary_active());
    assert_eq!(t.summary_at(1).unwrap().state, State::Hidden);
    assert_eq!(t.entry_rows(theme, 80, 1), 0);
    assert_eq!(t.visible_owner(1), 0);
    assert!(!t.toggle_summaries(1));

    t.set_summary_display(Mode::Expanded);
    assert_eq!(t.summary_at(1).unwrap().state, State::Live);
    assert!(t.summary_at(1).unwrap().expanded);
    assert!(text_of(&t.viewport(theme, 80, (0, 0), 24).lines).contains("progress while hidden"));
    t.finish_summary();
    assert_eq!(t.summary_at(1).unwrap().state, State::Expanded);
    t.summary_delta("new detail");
    assert!(t.summary_at(2).unwrap().expanded);
    t.set_summary_display(Mode::Auto);
    assert_eq!(t.summary_at(1).unwrap().state, State::Folded);
    assert_eq!(t.summary_at(2).unwrap().state, State::Live);
    assert!(!t.summary_at(2).unwrap().expanded);
    t.set_summary_display(Mode::Hidden);
    t.merge_summaries();
    t.push_assistant("actual answer");
    assert!(!t.summary_active());
    assert_eq!(t.visible_owner(2), 3);
    t.set_summary_display(Mode::Auto);
    assert_eq!(t.summary_at(1).unwrap().state, State::Merged(2));
    assert_eq!(t.visible_owner(2), 1);

    for mode in Mode::ALL {
        t.set_summary_display(mode);
        assert_eq!(t.plain_text(), "inspect\nactual answer");
        assert_eq!(t.last_assistant(), Some("actual answer"));
        assert_eq!(t.entry_text(3).as_deref(), Some("actual answer"));
        assert!(t.search("progress").is_empty());
    }
    t.clear();
    assert_eq!(t.summary_display(), Mode::Hidden);
    t.push_user("another question");
    t.summary_delta("another segment");
    assert!(!t.entry_visible(1));
    t.clear_view();
    assert_eq!(t.summary_display(), Mode::Hidden);
    assert!(!t.summary_active());
}

#[test]
fn auto_restores_per_turn_choices_across_global_modes_and_history_folds() {
    use super::{SummaryDisplay as Mode, SummaryState as State};
    let mut t = Transcript::new();
    for n in 0..2 {
        t.push_user(format!("question {n}"));
        t.summary_delta("one");
        t.finish_summary();
        t.summary_delta("two");
        t.merge_summaries();
        t.push_assistant(format!("answer {n}"));
    }
    t.push_user("no summary");
    t.push_assistant("third answer");
    assert!(t.toggle_summaries(1));
    assert!(t.fold_turn(4));
    t.set_summary_display(Mode::Expanded);
    assert!(t.turn_folded(5));
    assert_eq!(t.visible_owner(5), 4);
    assert!(t.reveal_turn(4));
    assert_eq!(t.summary_at(6).unwrap().state, State::Expanded);
    assert!(t.toggle_summaries(6));
    assert_eq!(t.summary_at(5).unwrap().state, State::Merged(2));
    assert_eq!(t.summary_at(1).unwrap().state, State::Expanded);

    t.set_summary_display(Mode::Hidden);
    assert_eq!(t.visible_owner(5), 4);
    assert_eq!(t.visible_owner(6), 7);
    t.set_summary_display(Mode::Auto);
    assert_eq!(t.summary_at(2).unwrap().state, State::Expanded);
    assert_eq!(t.summary_at(5).unwrap().state, State::Merged(2));
    assert_eq!(t.visible_owner(6), 5);
    assert_eq!(t.entries_len(), 10);
    assert_eq!(t.turn_target(9, 0), Some(9));
    assert_eq!(t.chat_turns().count(), 6);
}

#[test]
fn hidden_summary_reroutes_anchors_and_refreshes_adjacent_tool_groups() {
    use super::SummaryDisplay as Mode;
    let mut t = Transcript::new();
    t.set_summary_display(Mode::Hidden);
    t.push_user("inspect");
    t.start_tool("a", "read_file", "a.txt");
    t.finish_tool("a", "read_file", false, "alpha", None, 1);
    let theme = Theme::default();
    let _ = t.viewport(theme, 80, (0, 0), 24);
    t.summary_delta("details");
    t.finish_summary();
    t.start_round();
    t.start_tool("b", "read_file", "b.txt");
    assert_eq!(t.group_summary(1).unwrap().total, 2);
    assert_eq!(t.visible_owner(2), 1);
    assert!(!t.viewport(theme, 80, (0, 0), 24).group_headers.is_empty());
    t.finish_tool("b", "read_file", false, "beta", None, 1);
    assert!(t.toggle_group(1));
    t.summary_delta("part two");
    t.merge_summaries();
    t.push_assistant("done");
    assert_eq!(t.visible_owner(4), 5);
    assert_eq!(t.visible_owner(3), 1);
    t.set_summary_display(Mode::Expanded);
    assert!(!t.is_group_header(1));
    assert!(t.entry_visible(3));
    t.set_summary_display(Mode::Hidden);
    assert_eq!(t.visible_owner(3), 1);
    assert_eq!(t.group_summary(1).unwrap().done, 2);
    t.set_tool_display(crate::config::ToolDisplay::Hidden);
    assert_eq!(t.visible_owner(2), 0);
    assert_eq!(t.visible_owner(4), 5);
    t.set_summary_display(Mode::Auto);
    assert_eq!(t.tool_display(), crate::config::ToolDisplay::Hidden);
    assert_eq!(t.visible_owner(4), 2);
}

/// Right-aligned facts and padded verbs may move as the column budget changes.
/// Keep each assertion on a single physical row.
fn cells(text: &str) -> String {
    text.split('\n')
        .map(|row| row.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn folding_history_keeps_independent_tools_questions_and_failure_evidence() {
    use super::super::theme::ThemeName;
    let mut t = Transcript::new();
    let prompt = "diagnose cache\n\n> log\nrow3\nrow4\nrow5\nrow6";
    t.push_user(prompt);
    for i in 1..=6 {
        let id = i.to_string();
        t.start_tool(&id, "read_file", format!("source{i}"));
        t.finish_tool(&id, "read_file", i == 5, format!("output{i}"), None, 3);
    }
    t.push_assistant("answer one");
    t.push_user("cancelled turn");
    t.push_task_receipt(TaskReceipt {
        audit: Default::default(),
        id: 2,
        goal: "cancelled turn".into(),
        elapsed: Duration::from_secs(1),
        status: TaskStatus::Cancelled,
        check: None,
        changes: None,
        undone: false,
    });
    t.push_user("active");
    t.append_delta("live delta");
    assert_eq!(t.turn_bounds(4), Some((0, 8)));
    assert_eq!(t.turn_bounds(t.entries_len()), Some((10, 11)));
    assert!(!t.fold_turn(10));
    assert!(t.toggle_question(0));
    assert!(t.toggle_group(1));
    assert!(t.toggle_output(3));
    let theme = Theme::default();
    let before = text_of(&t.rendered(theme, 80).lines);
    assert!(
        before.contains("output3") && before.contains("> log"),
        "{before}"
    );
    assert!(t.fold_turn(4));
    assert!(t.fold_turn(9));
    assert_eq!(t.step_focus(Some(0), 1), Some(8));
    assert_eq!(t.entry_text(0).as_deref(), Some(prompt));
    assert_eq!(t.search("output3")[0].entry, 3);
    assert_eq!(t.streaming(), "live delta");
    for i in 1..8 {
        assert_eq!(t.visible_owner(i), 0);
        assert!(!t.is_interactable_at(i));
        assert_eq!(t.entry_rows(theme, 80, i), 0);
    }
    for width in [80, 120, 40] {
        for theme in [theme, Theme::for_name(ThemeName::Mono)] {
            let view = t.viewport(theme, width, (0, 0), 20);
            assert_eq!(view.owner.iter().filter(|&&i| i == 0).count(), 1);
            assert!(view
                .lines
                .iter()
                .all(|row| row.width() <= usize::from(width)));
            let text = text_of(&view.lines);
            assert_eq!(text.matches("Expand").count(), 2, "{text}");
            assert!(
                text.contains("1 failed") && text.contains("incomplete"),
                "{text}"
            );
            assert!(!text.contains("source") && !text.contains("answer one"));
            assert!(text.contains("active"));
        }
    }
    assert!(t.reveal_turn(3));
    assert!(t.turn_folded(8));
    assert_eq!(t.question_fold(0), Some((false, 7)));
    assert!(t.reveal_turn(8));
    assert_eq!(before, text_of(&t.rendered(theme, 80).lines));
}

#[test]
fn folded_turn_keeps_a_probe_exit_distinct_from_a_failure_or_refusal() {
    let record = crate::llm::CommandRecord {
        command: "probe".into(),
        code: Some(1),
        ..Default::default()
    };
    for with_receipt in [true, false] {
        let mut t = Transcript::new();
        t.push_user("check availability");
        t.start_tool("probe", "run_command", "probe");
        t.finish_tool_with_preview(
            "probe",
            "run_command",
            super::ToolReport {
                command_record: Some(Box::new(record.clone())),
                is_error: true,
                output: String::new(),
                preview: String::new(),
                elapsed_ms: 1,
                diff: None,
            },
        );
        t.start_tool("denied", "run_command", "declined");
        t.finish_tool(
            "denied",
            "run_command",
            true,
            "User denied run_command",
            None,
            1,
        );
        t.push_assistant("probe complete");
        if with_receipt {
            let mut audit = super::TaskAudit::default();
            audit.tool_started(1, "probe", "run_command", "probe");
            audit.tool_ended("probe", "", true);
            audit.record_command("probe", &record);
            t.push_task_receipt(TaskReceipt {
                audit,
                id: 1,
                goal: "check availability".into(),
                elapsed: Duration::from_secs(1),
                status: TaskStatus::Completed,
                check: None,
                changes: None,
                undone: false,
            });
        }
        t.push_user("later");
        assert!(t.fold_turn(0));
        let text = text_of(&t.rendered(Theme::default(), 80).lines);
        assert!(
            text.contains("exit 1") && text.contains("incomplete"),
            "{text}"
        );
        assert!(!text.contains("failed"), "{text}");
    }
}

#[test]
fn turn_fold_moves_with_eviction_and_ends_when_its_question_is_evicted() {
    let mut t = Transcript::new();
    t.push_notice(Level::Info, "preface");
    t.push_user("question");
    t.push_assistant("answer");
    t.push_user("new turn");
    assert!(t.fold_turn(2));
    for _ in 4..=MAX_ENTRIES {
        t.push_assistant("more");
    }
    assert_eq!(t.prompt_at(0), Some("question"));
    assert_eq!(t.visible_owner(1), 0);
    assert!(!t.entry_visible(1));
    t.push_assistant("latest");
    assert_eq!(t.assistant_at(0), Some("answer"));
    assert!(!t.turn_folded(0));
    assert!(t.entry_visible(0));
    assert!(t.entry_visible(1));
}

#[test]
fn outstanding_approval_or_running_tool_prevents_turn_folding() {
    let mut t = Transcript::new();
    t.push_user("pending");
    t.start_tool("work", "run_command", "echo test");
    t.mark_approval("work", true);
    t.push_user("later");
    assert!(!t.can_fold_turn(0));
    assert!(!t.fold_turn(1));
    t.mark_approval("work", false);
    assert!(!t.fold_turn(0));
    assert!(t.entry_visible(1));
    t.abandon_running("interrupted");
    assert!(t.fold_turn(0));
    t.clear_view();
    t.push_user("after clear");
    t.push_assistant("still visible");
    assert!(!t.turn_folded(0));
    assert!(t.entry_visible(1));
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
fn questions_and_notices_use_the_full_area() {
    let mut t = Transcript::new();
    let text = "文".repeat(120);
    t.push_user(&text);
    t.push_notice(Level::Warn, &text);
    let rendered = t.rendered(Theme::default(), 269);
    let visible = text_of(&rendered.lines);
    assert_eq!(visible.matches('文').count(), 240);
    assert_eq!(
        rendered
            .lines
            .iter()
            .map(|row| row.to_string().matches('文').count())
            .collect::<Vec<_>>(),
        [120, 0, 120]
    );
    assert!(rendered.lines.iter().all(|line| line.width() <= 269));
}

#[test]
fn question_wraps_before_chinese_punctuation_and_preserves_literal_markup() {
    let mut t = Transcript::new();
    t.push_user(format!("{}。后文\n  **原文**", "问".repeat(56)));
    let rendered = t.rendered(Theme::default(), 114);
    assert_eq!(rendered.lines.len(), 3);
    assert_eq!(
        rendered.lines[0].to_string(),
        format!("› {}", "问".repeat(55))
    );
    assert_eq!(rendered.lines[1].to_string(), "  问。后文");
    assert_eq!(rendered.lines[2].to_string(), "    **原文**");
}

#[test]
fn user_turn_marks_only_the_first_line_and_aligns_wrapped_text() {
    let mut t = Transcript::new();
    t.push_user("你好\n今天的新闻");
    let r = t.rendered(Theme::default(), 210);
    assert_eq!(r.lines.len(), 2);
    assert_eq!(r.lines[0].to_string(), "› 你好");
    assert_eq!(r.lines[1].to_string(), "  今天的新闻");
    for row in &r.lines {
        assert!(row.width() <= 2 + "今天的新闻".width());
        assert_eq!(row.style.bg, Some(Theme::default().panel_bg));
        assert_eq!(row.spans.last().unwrap().style, Theme::default().body());
        assert!(row.spans.iter().all(|s| !s
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD)));
    }
}

#[test]
fn cached_tree_reflows_only_where_the_shape_changes() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    for i in 0..8 {
        let id = i.to_string();
        t.start_tool(&id, "read_file", format!("src/{id}.rs"));
        let view = t.viewport(theme, 80, (0, 0), 40);
        let text = text_of(&view.lines);
        assert_eq!(text, text_of(&t.rendered(theme, 80).lines));
        if i == 0 {
            assert!(view.group_headers.is_empty());
        } else if i < 5 {
            assert_eq!(view.group_headers, [0]);
            assert_eq!(text.matches("├─ ").count(), i);
            assert!(text.contains(&format!("└⠋ src/{i}.rs")));
        } else {
            assert_eq!(view.lines.len(), 1);
            assert!(text.contains(&format!(
                "{i}/{} done  1 running  0 queued  src/{i}.rs",
                i + 1
            )));
        }
        t.finish_tool(&id, "read_file", false, "body", None, 1);
        let done = t.viewport(theme, 80, (0, 0), 40);
        assert_eq!(text_of(&done.lines), text_of(&t.rendered(theme, 80).lines));
        if (1..5).contains(&i) {
            let x = |s: &str| {
                s.lines()
                    .last()
                    .unwrap()
                    .split_once("src/")
                    .unwrap()
                    .0
                    .width()
            };
            assert_eq!(x(&text), x(&text_of(&done.lines)));
        }
    }
    assert!(t.toggle_group(0));
    assert!(t.toggle_output(3));
    t.start_tool("new", "read_file", "src/next.rs");
    let opened = t.viewport(theme, 80, (0, 0), 40);
    assert_eq!(text_of(&opened.lines).matches("body").count(), 1);
    assert_eq!(opened.owner.last(), Some(&8));
}

#[test]
fn tool_animation_only_changes_visible_progress_marks_and_ends_with_the_call() {
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "python run.py");
    t.start_tool("b", "run_command", "next");
    t.command_progress("a", 2, "⠋\n-");
    for theme in [
        Theme::default(),
        Theme::for_name(super::super::theme::ThemeName::Mono),
    ] {
        let cached = t.viewport(theme, 60, (0, 0), 10);
        for tick in 0..20 {
            let mut frame = t.viewport(theme, 60, (0, 0), 10);
            for (line, &owner) in frame.lines.iter_mut().zip(&frame.owner) {
                t.animate_tool(owner, line, theme, tick);
            }
            assert_eq!(frame.owner, cached.owner);
            assert_eq!(frame.lines[0].width(), cached.lines[0].width());
            assert_eq!(frame.lines[0].spans[1].content, theme.spinner(tick));
            assert_eq!(frame.lines[1..], cached.lines[1..]);
        }
        assert_eq!(cached.lines, t.viewport(theme, 60, (0, 0), 10).lines);
    }
    t.abandon_running("cancelled");
    let theme = Theme::default();
    let after = t.viewport(theme, 60, (0, 0), 10);
    assert!(!text_of(&after.lines).contains('⠋'));
    assert!(t.live_command().is_none());
}

#[test]
fn search_previews_are_bounded_and_preserve_drive_letters_and_source_colons() {
    let mut t = Transcript::new();
    t.start_tool("a", "search_files", "\"foo\" in src");
    let raw = "C:\\项目\\first.rs:12:   foo: bar\nb:3: 二\nc:2: 3\nd:4: last\ne:5: 5\nf:6: 6\ng:7: 7\nh:8: 8\ni:9: omitted\n...[stopped at 9 hits; narrow the pattern or use glob]";
    t.finish_tool("a", "search_files", false, raw, None, 8);
    let theme = Theme::default();
    let text = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(text.lines().count(), 5);
    assert!(
        text.contains("9+ matches in 9+ files") && text.contains("truncated"),
        "{text}"
    );
    assert!(text.contains("C:\\项目\\first.rs:12  foo: bar"), "{text}");
    assert!(text.contains("6 more matches") && !text.contains("last") && !text.contains("stopped"));
    t.set_details(true);
    let text = text_of(&t.rendered(theme, 80).lines);
    assert!(
        text.contains("C:\\项目\\first.rs:12  foo: bar") && cells(&text).contains("c: 2 3"),
        "{text}"
    );
    assert!(
        cells(&text).contains("d: 4 last") && cells(&text).contains("▸ h: 8 8"),
        "{text}"
    );
    assert!(!text.contains("i:") && !text.contains("stopped"), "{text}");
    assert_eq!(t.tool_output(1).as_deref(), Some(raw));
}

#[test]
fn short_actions_keep_facts_close_and_reserve_milliseconds_for_details() {
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "a.rs");
    t.start_tool("b", "search_files", "needle");
    t.finish_tool("a", "read_file", false, "1: fn foo()", None, 12);
    t.finish_tool("b", "search_files", false, "a.rs:1: bar", None, 25);
    let theme = Theme::default();
    let compact = text_of(&t.rendered(theme, 210).lines);
    assert_eq!(
        compact.trim(),
        "✓ Read a.rs\n\n  ✓ Search needle  1 match in 1 file\n    ▸ a.rs:1  bar\n    Full output  Left/Right file"
    );
    t.set_details(true);
    let view = t.rendered(theme, 210);
    assert!(view.lines[0].to_string().ends_with("1 line  12ms"));
    assert!(view.lines[3]
        .to_string()
        .ends_with("1 match in 1 file  25ms"));
    assert!(text_of(&view.lines).contains("▸ a.rs:1  bar"));
    assert_eq!(
        view.lines[3].width(),
        "  ✓ Search needle  1 match in 1 file  25ms".width()
    );
    assert!(view
        .lines
        .iter()
        .enumerate()
        .all(|(i, line)| i == 3 || line.width() < 40));
}

#[test]
fn tool_card_matches_start_and_end_by_id() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "src/main.rs");
    t.start_tool("b", "search_files", "needle");
    t.finish_tool("a", "read_file", false, "1: fn main() {}", None, 12);
    t.finish_tool("b", "search_files", true, "no matches", None, 3);
    assert!(!t.toggle_group(0));
    assert_eq!(t.tool_at(0).unwrap().state, ToolState::Ok);
    assert_eq!(t.tool_at(1).unwrap().state, ToolState::Error);
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    assert!(cells(&text).contains("Read src/main.rs"), "got: {text}");
    assert!(cells(&text).contains("Search needle"));
    assert_eq!(cells(&text).matches("Read src/main.rs").count(), 1);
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
        cells(&compact).contains("Write src/x.rs (10B) +1 -1"),
        "{compact}"
    );
    assert!(cells(&compact).contains("2 - new\n2 + new2"), "{compact}");
    assert!(!compact.contains("@@") && !compact.contains("wrote"));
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
fn successful_command_previews_keep_the_live_tail_on_completion() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "cargo test");
    let output: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    t.finish_tool("a", "run_command", false, output, None, 1200);
    let compact = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(compact.trim(), "✓ Command cargo test  1.2s");
    assert!(t.toggle_output(0));
    let expanded = text_of(&t.rendered(theme, 80).lines);
    assert!(
        expanded.contains("✓ cargo test") && expanded.contains("1.2s"),
        "{expanded}"
    );
    assert!(
        expanded.contains("20 lines omitted") && expanded.contains("line 30"),
        "{expanded}"
    );
    assert!(!expanded.contains("line 20") && expanded.contains("line 21"));
    assert!(t.toggle_output(0));
    assert_eq!(text_of(&t.rendered(theme, 80).lines), compact);
    t.set_details(true);
    let detailed = text_of(&t.rendered(theme, 80).lines);
    assert!(
        detailed.contains("line 23") && detailed.contains("line 30"),
        "{detailed}"
    );
    assert!(!detailed.contains("line 22") && detailed.contains("22 lines omitted"));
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
            super::ToolReport {
                command_record: None,
                is_error: false,
                preview: format!("Title for {id}"),
                output: body.to_owned(),
                diff: None,
                elapsed_ms: 10,
            },
        );
    }
    let folded = {
        let rows = t.rendered(theme, 100);
        let title = rows.lines[0]
            .spans
            .iter()
            .find(|s| s.content.contains("Fetched"))
            .unwrap();
        assert_eq!(title.style.fg, Some(theme.dim));
        assert!(!title
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD));
        text_of(&rows.lines)
    };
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
    for (width, more) in [
        (26, false),
        (25, true),
        (24, true),
        (23, true),
        (160, false),
    ] {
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
fn expanded_rows_show_content_not_the_envelope() {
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
    let folded = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(folded.lines().count(), 1);
    assert!(folded.contains("date /t") && !folded.contains("2026/10/22"));
    assert!(t.toggle_output(0));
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
fn consecutive_commands_keep_their_own_panels_and_results() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    for i in 0..3 {
        t.start_tool(format!("t{i}"), "run_command", format!("cmd {i}"));
        t.finish_tool(
            &format!("t{i}"),
            "run_command",
            false,
            format!("output {i}"),
            None,
            5,
        );
    }
    assert!(!t.toggle_group(0));
    t.push_assistant("done");
    let smart = t.rendered(theme, 80);
    let folded = text_of(&smart.lines);
    assert_eq!(smart.lines.len(), 5, "{folded}");
    for i in 0..3 {
        assert!(smart.lines[i]
            .to_string()
            .contains(&format!("✓ Command cmd {i}")));
        assert_eq!(smart.owner[i], i);
        assert_eq!(t.tool_at(i).unwrap().output, format!("output {i}"));
    }
    assert!(smart.lines[3].spans.is_empty());
    assert_eq!(smart.lines[4].to_string(), "  done");
    drop(smart);
    t.set_details(true);
    let r = t.rendered(theme, 80);
    let text = text_of(&r.lines);
    for i in 0..3 {
        assert_eq!(text.matches(&format!("✓ cmd {i}")).count(), 1);
        assert_eq!(text.matches(&format!("output {i}")).count(), 1);
        assert_eq!(r.owner[i * 4 + 1], i);
        assert!(r.lines[i * 4 + 3].spans.is_empty());
    }
    assert_eq!(r.lines.len(), 13, "{text}");
    assert_eq!(r.lines[12].to_string(), "  done");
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
    assert!(text.contains("Read a.txt") && !text.contains("1: one"));
    assert!(!text.contains("one.rs") && !text.contains("two.rs"));
    assert!(!text.contains("nothing written yet") && !text.contains("under ."));
    assert!(cells(&text).contains("Search phrase no matches"), "{text}");
    assert!(cells(&text).contains("Find files *.rs 2 paths"), "{text}");
    assert!(
        cells(&text).contains("Write draft.txt staged for review"),
        "{text}"
    );
    t.set_details(true);
    let detail = text_of(&t.rendered(theme, 80).lines);
    assert!(
        detail.contains("├─ one.rs") && detail.contains("└─ two.rs"),
        "{detail}"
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
fn dragging_uses_the_same_scale_as_paint_across_folded_files_and_the_live_tail() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.push_user("帮我看一下".to_string());
    for i in 0..6 {
        t.start_tool(format!("r{i}"), "read_file", format!("src/f{i}.rs"));
        t.finish_tool(&format!("r{i}"), "read_file", false, "1: text", None, 120);
    }
    t.push_assistant("验证中  \n".repeat(12));
    t.append_delta(&"more text  \n".repeat(30));
    assert_eq!(t.visible_owner(4), 1);
    for width in [36, 80] {
        let tail = (t.entries_len(), 9);
        let (_, range) = t.scroll_coordinates(theme, width, (0, 0), tail);
        let mut previous = (0, 0);
        for offset in 0..=range {
            let anchor = t.scroll_anchor(theme, width, offset);
            assert!(anchor >= previous && anchor <= tail);
            assert_eq!(t.visible_owner(anchor.0), anchor.0);
            let (position, size) = t.scroll_coordinates(theme, width, anchor, tail);
            assert_eq!(size, range);
            assert!(
                position.abs_diff(offset) <= 1,
                "{offset} {anchor:?} {position}"
            );
            previous = anchor;
        }
        assert_eq!(previous, tail);
    }
}

#[test]
fn streaming_flushes_into_an_assistant_entry() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.append_delta("hel");
    t.append_delta("lo");
    assert_eq!(t.streaming(), "hello");
    let live = text_of(&t.live_rows(theme, 40).rows);
    assert_eq!(live, "  hello");
    assert!(t.flush_streaming());
    assert!(t.streaming().is_empty());
    {
        let r = t.rendered(theme, 40);
        assert_eq!(text_of(&r.lines), live);
        assert_eq!(t.last_assistant(), Some("hello"));
    }
    assert!(!t.flush_streaming());
}

#[test]
fn tools_share_the_reply_column_and_keep_distinct_answers_separate() {
    let mut t = Transcript::new();
    t.push_user("News?");
    for id in ["a", "b", "c"] {
        t.start_tool(id, "fetch_url", "https://example.test");
        t.finish_tool(id, "fetch_url", false, "ok", None, 1);
    }
    t.append_delta("Top stories");
    let theme = Theme::default();
    let live = text_of(&t.live_rows(theme, 80).rows);
    assert_eq!(live, "\n  Top stories");
    t.flush_streaming();
    t.push_assistant("Details");
    {
        let r = t.rendered(theme, 80);
        assert_eq!(r.owner, [0, usize::MAX, 1, usize::MAX, 4, usize::MAX, 5]);
        assert_eq!(r.lines[2].to_string(), "  ▸ Fetched 3 URLs");
        assert_eq!(text_of(&r.lines[3..5]), live);
        assert_eq!(r.lines[6].to_string(), "  Details");
    }
    let mono = Theme::for_name(super::super::theme::ThemeName::Mono);
    let ascii = text_of(&t.rendered(mono, 80).lines);
    assert!(
        ascii.contains("> News?") && ascii.contains("  Top stories\n\n  Details"),
        "{ascii}"
    );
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
    assert_eq!(r.owner[1], usize::MAX, "blank rows have no hit region");
    assert!(r.owner.contains(&1));
    assert_eq!(r.starts.len(), 2);
}

#[test]
fn restored_receipts_keep_commands_in_their_own_turns() {
    use crate::agent::tui::recovery::Turn;
    use crate::llm::{CommandRecord, Message};
    let mut t = Transcript::new();
    let mut history = vec![];
    let mut receipts = std::collections::VecDeque::new();
    for id in 1..=3 {
        let question = format!("question {id}");
        let command = format!("verify-{id}");
        t.push_user(&question);
        let start = history.len();
        history.push(Message::user(question.clone()));
        let mut audit = super::TaskAudit::default();
        if id < 3 {
            let record = CommandRecord {
                command: command.clone(),
                code: Some(0),
                stdout: format!("raw{id}"),
                ..Default::default()
            };
            t.start_tool("same", "run_command", command.clone());
            audit.tool_started(id, "same", "run_command", &command);
            audit.tool_ended("same", "ok", false);
            audit.record_command("same", &record);
            t.finish_tool_with_preview(
                "same",
                "run_command",
                super::ToolReport {
                    is_error: false,
                    preview: String::new(),
                    output: record.stdout.clone(),
                    diff: None,
                    elapsed_ms: 2,
                    command_record: Some(Box::new(record)),
                },
            );
        }
        t.push_assistant("answer");
        history.push(Message::assistant("answer"));
        audit.turn = Turn::capture(&history, start);
        receipts.push_back(TaskReceipt {
            audit,
            id,
            goal: question,
            elapsed: Duration::from_secs(1),
            status: TaskStatus::Completed,
            check: None,
            changes: None,
            undone: false,
        });
    }
    t.restore_tasks(receipts);
    t.restore_turn_receipts(&history, std::path::Path::new("."));
    let text = text_of(&t.rendered(Theme::default(), 80).lines);
    assert_eq!(text.matches("exit 0").count(), 2, "{text}");
    assert!(text.find("verify-1").unwrap() < text.find("question 2").unwrap());
    assert!(text.find("verify-2").unwrap() < text.find("question 3").unwrap());
    assert_eq!(
        t.task_receipts().map(|r| r.id).collect::<Vec<_>>(),
        [3, 2, 1]
    );
    for id in 1..=2 {
        let i = t.command_log(id, 1).unwrap();
        assert_eq!(
            t.tool_at(i)
                .unwrap()
                .command_record
                .as_ref()
                .unwrap()
                .stdout,
            format!("raw{id}")
        );
        assert!(!t.entry_visible(i));
        assert_eq!(t.task_receipt_at(t.visible_owner(i)).unwrap().id, id);
        t.reveal_operation(i);
        assert!(t.entry_visible(i));
    }
}

#[test]
fn checklist_updates_stay_available_without_repeating_successes() {
    use crate::config::ToolDisplay;
    let mut t = Transcript::new();
    t.push_user("check");
    for (id, failed) in [("first", false), ("second", false), ("third", true)] {
        t.start_tool(id, "todo_write", "2 item(s)");
        t.finish_tool(
            id,
            "todo_write",
            failed,
            if failed {
                "not permitted"
            } else {
                "steps saved"
            },
            None,
            1,
        );
    }
    for display in [
        ToolDisplay::Smart,
        ToolDisplay::Compact,
        ToolDisplay::Hidden,
    ] {
        t.set_tool_display(display);
        assert!(!t.entry_visible(1) && !t.entry_visible(2));
        assert!(t.entry_visible(3));
        assert_eq!(t.search("steps saved").len(), 2);
        assert_eq!(t.tool_output(2).as_deref(), Some("steps saved"));
    }
    t.set_tool_display(ToolDisplay::Detailed);
    assert!((1..=3).all(|i| t.entry_visible(i)));
}

#[test]
fn command_receipts_keep_exact_retry_evidence_and_the_original_log_target() {
    use super::super::composer::ComposerAction;
    let mut receipt = TaskReceipt {
        audit: Default::default(),
        id: 7,
        goal: "verify".into(),
        elapsed: Duration::from_secs(3),
        status: TaskStatus::Completed,
        check: None,
        changes: None,
        undone: false,
    };
    let fault = "FAILED api.py:2 expected 30, got 15";
    let run = |receipt: &mut TaskReceipt, command: &str, cwd: &str, code: i32, output: &str| {
        // The provider can reuse a call ID or identical clipped labels.
        receipt
            .audit
            .tool_started(receipt.id, "same", "run_command", "verify");
        receipt
            .audit
            .tool_ended("same", "opaque model output", code != 0);
        receipt.audit.record_command(
            "same",
            &crate::llm::CommandRecord {
                code: Some(code),
                stdout: output.into(),
                command: command.into(),
                cwd: cwd.into(),
                ..Default::default()
            },
        );
    };
    run(&mut receipt, "verify", "root", 1, fault);
    run(&mut receipt, "verify", "other", 0, "passed");
    run(&mut receipt, "verify --version", "root", 0, "v1");
    receipt
        .audit
        .tool_started(7, "skip", "run_command", "skipped");
    receipt
        .audit
        .tool_ended("skip", "not started: cancelled", true);
    assert!(receipt.command_warning());
    assert_eq!(receipt.command_summary(), "1 command failed");
    assert_eq!(receipt.command_log_target(), Some((7, 4, Some(fault))));
    assert!(!receipt.interrupted());
    assert_eq!(receipt.status, TaskStatus::Completed);
    for width in [80, 120] {
        let mut lines = Vec::new();
        let actions = receipt.render(
            Theme::default(),
            width,
            2,
            &mut lines,
            true,
            Default::default(),
        );
        let text = text_of(&lines);
        assert!(
            text.contains("1 command failed")
                && text.contains("View output")
                && text.contains(fault),
            "{text}"
        );
        assert!(
            !text.contains("✓ Task") && !text.contains("No check configured"),
            "{text}"
        );
        assert!(lines.iter().all(|line| line.width() <= width));
        assert!(actions.iter().any(|row| row
            .hits
            .iter()
            .any(|hit| hit.2 == ComposerAction::CommandLog(7, 4))));
    }
    let saved = serde_json::to_vec(&receipt).unwrap();
    let mut receipt: TaskReceipt = serde_json::from_slice(&saved).unwrap();
    assert_eq!(receipt.command_log_target(), Some((7, 4, Some(fault))));
    receipt.id = 8;
    run(&mut receipt, "verify", "root", 0, "passed");
    assert!(!receipt.command_warning());
    assert_eq!(receipt.command_summary(), "1 command recovered");
    assert_eq!(receipt.command_log_target(), Some((7, 4, Some(fault))));
    let detail = receipt.audit.tools[0].label();
    assert!(
        detail.contains(fault) && detail.contains("exit 1") && detail.contains("recovered"),
        "{detail}"
    );
}

#[test]
fn probe_exit_status_is_independent_of_check_configuration() {
    let mut receipt = TaskReceipt {
        audit: super::TaskAudit {
            check_configured: true,
            ..Default::default()
        },
        id: 9,
        goal: "probe".into(),
        elapsed: Duration::from_secs(1),
        status: TaskStatus::Completed,
        check: None,
        changes: None,
        undone: false,
    };
    receipt.audit.tool_started(9, "p", "run_command", "probe");
    receipt.audit.tool_ended("p", "exit code: 1", true);
    receipt.audit.record_command(
        "p",
        &crate::llm::CommandRecord {
            code: Some(1),
            stdout: "no matches".into(),
            command: "probe".into(),
            cwd: "root".into(),
            ..Default::default()
        },
    );
    for (passed, expected) in [
        (None, "Check configured but not run"),
        (Some(true), "Check passed"),
        (Some(false), "Check failed"),
    ] {
        receipt.check = passed.map(|passed| TaskCheck {
            command: "independent".into(),
            passed,
        });
        let mut lines = Vec::new();
        receipt.render(
            Theme::default(),
            80,
            2,
            &mut lines,
            true,
            Default::default(),
        );
        let text = text_of(&lines);
        assert!(
            text.contains("1 command · exit 1") && text.contains(expected),
            "{text}"
        );
        assert!(
            !text.contains("command failed") && !text.contains("✓ Task"),
            "{text}"
        );
        assert_eq!(receipt.interrupted(), passed == Some(false));
    }
    receipt.audit.tool_started(9, "p2", "run_command", "probe");
    receipt.audit.tool_ended("p2", "exit code: 0", false);
    receipt.audit.record_command(
        "p2",
        &crate::llm::CommandRecord {
            code: Some(0),
            command: "probe".into(),
            cwd: "root".into(),
            ..Default::default()
        },
    );
    assert!(!receipt.command_summary().contains("recovered"));
    assert_eq!(receipt.command_log_target(), Some((9, 2, None)));
}

#[test]
fn a_failed_check_offers_recovery_and_output_without_changes() {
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
    assert!((2..=4).contains(&rows.len()));
    assert!(r.owner[span].iter().all(|&id| id == 1));
    assert!(rows.iter().all(|line| line.width() <= usize::from(width)));
    let text = text_of(rows);
    for expected in [
        "Check failed",
        "cargo fmt --check",
        "Continue fix",
        "Check output",
        "More",
    ] {
        assert!(text.contains(expected), "{text}");
    }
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
            "The two tests share a directory."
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
    let actions = receipt.render(
        Theme::default(),
        60,
        1,
        &mut lines,
        true,
        crate::config::Stats {
            elapsed: true,
            ..Default::default()
        },
    );
    let text = text_of(&lines);
    assert!(text.contains("1.0s") && !text.contains("Task #"), "{text}");
    assert!(text.contains("edited.txt") && text.contains("+1"), "{text}");
    assert!(!text.contains("No check configured"), "{text}");
    let targets: Vec<_> = actions
        .iter()
        .flat_map(|row| &row.hits)
        .map(|hit| hit.2.clone())
        .collect();
    assert!(
        targets.starts_with(&[
            ComposerAction::TaskPatch { id: 1, undo: false },
            ComposerAction::TaskDetails(1),
            ComposerAction::TaskPatch { id: 1, undo: true },
        ]),
        "{targets:?}"
    );
    let json = serde_json::to_string(receipt).unwrap();
    assert!(!json.contains("\"counts\""));
    let archived: TaskReceipt = serde_json::from_str(&json).unwrap();
    assert_eq!(archived.line_counts(), Some((1, 0)));
    let mut lines = Vec::new();
    let actions = archived.render(
        Theme::default(),
        80,
        1,
        &mut lines,
        true,
        Default::default(),
    );
    assert_eq!(actions[0].hits.len(), 2);
    let text = text_of(&lines);
    assert!(
        text.contains("View diff") && !text.contains("Undo"),
        "{text}"
    );
    let mut lines = Vec::new();
    let actions = receipt.render(
        Theme::default(),
        80,
        1,
        &mut lines,
        false,
        Default::default(),
    );
    let text = text_of(&lines);
    assert!(
        text.contains("edited.txt") && text.contains("View diff"),
        "{text}"
    );
    assert!(actions
        .iter()
        .flat_map(|row| &row.hits)
        .any(|hit| hit.2 == ComposerAction::TaskDetails(1)));
    assert_eq!(t.last_interactable(), Some(0));
    t.mark_task_undone(epoch);
    let reverted = text_of(&t.rendered(Theme::default(), 40).lines);
    assert!(
        reverted.contains("1 file reverted") && !reverted.contains("Undo"),
        "{reverted}"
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
    t.set_details(true);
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
    assert_eq!(t.rendered(theme, 38).lines.len(), 1);
    for detailed in [false, true] {
        t.set_details(detailed);
        if !detailed {
            assert!(t.toggle_output(0));
        }
        let r = t.rendered(theme, 38);
        assert_eq!(r.lines.len(), 4, "{}", text_of(&r.lines));
        assert!(r.lines.iter().all(|line| line.width() <= 38));
        let text = text_of(&r.lines);
        assert!(
            r.lines[1].to_string().contains("…") && r.lines[1].to_string().ends_with("│"),
            "{text}"
        );
        assert!(text.contains("visible next line"), "{text}");
        drop(r);
        if !detailed {
            assert!(t.toggle_output(0));
        }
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
    assert_eq!(r.lines.len(), 7);
    assert!(r.lines[0].to_string().contains("╭─ ✗") && r.lines[6].to_string().ends_with("╯"));
    assert!(text.contains("7 lines omitted"), "{text}");
    assert!(!text.contains("err 7"), "{text}");
    assert!(text.contains("err 8") && text.contains("err 12"), "{text}");
}

#[test]
fn short_command_failures_show_the_entire_assertion() {
    let mut t = Transcript::new();
    t.start_tool("a", "run_command", "python check.py");
    let raw = "exit code: 1\n--- stdout ---\nChecking main.py\nFAIL test_greeting\nExpected Hello, world\nReceived Hello\n--- stderr ---\nstartup warning\n--- end (30 ms) ---";
    t.finish_tool("a", "run_command", true, raw, None, 30);
    for details in [false, true] {
        t.set_details(details);
        let rows = t.rendered(Theme::default(), 60);
        let text = text_of(&rows.lines);
        assert_eq!(rows.lines.len(), 7, "{text}");
        for line in [
            "startup warning",
            "Checking main.py",
            "FAIL test_greeting",
            "Expected Hello, world",
            "Received Hello",
        ] {
            assert!(text.contains(line), "{text}");
        }
        assert!(!text.contains("---") && !text.contains("omitted"));
    }
}

#[test]
fn a_wrapped_last_diagnostic_stays_within_the_preview_budget() {
    let mut t = Transcript::new();
    t.start_tool("cmd", "run_command", "test");
    let body = "exit code: 1\n--- stdout ---\nfirst\nsecond\nthird\nfourth\n--- stderr ---\nFAILED test\nFileNotFoundError: fixture not found in shared_dir";
    t.finish_tool("cmd", "run_command", true, body, None, 3800);
    let r = t.rendered(Theme::default(), 54);
    let text = text_of(&r.lines);
    assert_eq!(r.lines.len(), 7);
    for phrase in [
        "exit 1",
        "third",
        "fourth",
        "FAILED test",
        "FileNotFoundError:",
        "shared_dir",
        "2 lines omitted",
    ] {
        assert!(text.contains(phrase), "{text}");
    }
    assert_eq!(t.tool_output(1).as_deref(), Some(body));
}

#[test]
fn failed_commands_keep_both_diagnostic_tails_in_a_bounded_preview() {
    for (stdout, stderr) in [(12, 0), (0, 12), (4, 8), (11, 1), (1, 11)] {
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "python check.py");
        let logs = if stdout == 0 {
            String::new()
        } else {
            format!("{}Received Hello", "progress\n".repeat(stdout - 1))
        };
        let errors = if stderr == 0 {
            String::new()
        } else {
            format!(
                "{}\x1b[31mAssertionError\x1b[0m {}",
                "trace\n".repeat(stderr - 1),
                "界".repeat(80)
            )
        };
        let raw = format!(
            "exit code: 1\n--- stdout ---\n{logs}\n--- stderr ---\n{errors}\n--- end (30 ms) ---"
        );
        t.finish_tool("a", "run_command", true, raw.clone(), None, 30);
        let rows = t.rendered(Theme::default(), 40);
        let text = text_of(&rows.lines);
        assert_eq!(rows.lines.len(), 7, "{text}");
        assert!(rows.lines.iter().all(|row| row.width() <= 40));
        assert!(text.contains("7 lines omitted"), "{text}");
        assert_eq!(text.contains("Received Hello"), stdout > 0);
        assert_eq!(text.contains("AssertionError"), stderr > 0);
        assert!(!text.contains('\x1b') && !text.contains("[31m"));
        drop(rows);
        assert!(t.toggle_output(0));
        assert!(text_of(&t.rendered(Theme::default(), 40).lines).contains("Full output"));
        assert_eq!(t.tool_output(1).as_deref(), Some(raw.as_str()));
    }
}

#[test]
fn denied_commands_show_a_reason_without_instructions_for_the_model() {
    for reason in [None, Some("Skip this test.")] {
        let mut t = Transcript::new();
        t.start_tool("a", "run_command", "python check.py");
        let raw = crate::tools::shell::command_denied(reason);
        t.finish_tool("a", "run_command", true, raw.clone(), None, 0);
        for details in [false, true] {
            t.set_details(details);
            let rows = t.rendered(Theme::default(), 80);
            let text = text_of(&rows.lines);
            assert!(
                cells(&text).contains("Command python check.py denied"),
                "{text}"
            );
            assert_eq!(rows.lines.len(), 1 + usize::from(reason.is_some()));
            assert!(!text.contains("╭") && !text.contains("╯"));
            assert_eq!(text.contains("Reason  Skip this test."), reason.is_some());
            assert!(
                !text.contains("retry") && !text.contains("declined"),
                "{text}"
            );
        }
        assert!(t.toggle_output(0));
        let expanded = text_of(&t.rendered(Theme::default(), 80).lines);
        assert_eq!(expanded.contains("retry"), reason.is_none(), "{expanded}");
        if let Some(reason) = reason {
            assert!(expanded.contains(reason), "{expanded}");
            assert!(raw.ends_with(reason));
            assert!(!raw.contains("retry"));
        }
        assert_eq!(t.tool_output(1).as_deref(), Some(raw.as_str()));
    }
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
        let mut blocks = widths.split(|&used| used == 0).filter(|b| !b.is_empty());
        for role in ["user", "notice"] {
            let rows = blocks.next().unwrap();
            assert!(rows.len() >= 2, "{role}: {rows:?}");
            assert!(
                rows[..rows.len() - 1].iter().all(|&used| used >= limit - 7),
                "{role} at {limit}: {rows:?}"
            );
        }
        let visible = text_of(&r.lines);
        assert_eq!(visible.matches("long").count(), 80);
        assert_eq!(visible.matches("words").count(), 80);
    }
}

#[test]
fn a_long_read_group_keeps_the_patch_and_failure_separate() {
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
    assert_eq!(text.matches("▸ Read 6 files").count(), 1, "{text}");
    assert_eq!(t.group_summary(1).unwrap().done, 6);
    assert!(text.contains("Write src/x.rs") && text.contains("+ new"));
    assert!(!text.contains("705ms") && !text.contains("tool calls"));
    assert!(text.contains("✗ cargo test") && text.contains("exit 1") && text.contains("boom"));
    assert_eq!(t.visible_owner(7), 7);
    assert_eq!(t.visible_owner(8), 8);

    // The hidden reads still have their original search and copy targets.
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
fn read_groups_count_successful_files_and_keep_the_missing_path_clickable() {
    let mut t = Transcript::new();
    for i in 0..6 {
        t.start_tool(format!("r{i}"), "read_file", format!("src/f{i}.rs"));
    }
    for i in (0..6).rev() {
        t.finish_tool(&format!("r{i}"), "read_file", false, "1: text", None, 230);
    }
    let theme = Theme::default();
    let success = text_of(&t.rendered(theme, 60).lines);
    assert_eq!(success.trim(), "▸ Read 6 files");
    t.start_tool("missing", "read_file", "missing.py");
    t.finish_tool("missing", "read_file", true, "file missing", None, 1);
    for width in [40, 60, 80, 210] {
        let text = text_of(&t.rendered(theme, width).lines);
        let mut rows = text.lines();
        assert_eq!(
            rows.next().unwrap().trim(),
            "▸ Read 6 files  1 failed  7 total"
        );
        assert!(
            cells(rows.next().unwrap()).contains(if width >= 60 {
                "Read missing.py failed file missing"
            } else {
                "Read missing.py failed"
            }),
            "{text}"
        );
        assert!(rows.next().is_none());
    }
    assert_eq!(t.visible_owner(6), 6);
    assert!(t.is_interactable_at(6));
    assert!(t.toggle_group(0));
    let expanded = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(expanded.matches("src/f").count(), 6);
    assert!(!expanded.contains("230ms"));
    t.set_details(true);
    assert_eq!(
        text_of(&t.rendered(theme, 80).lines)
            .matches("230ms")
            .count(),
        6
    );
    assert!(!expanded.contains("1.4s"));
}

#[test]
fn six_reads_track_concurrent_states_and_keep_full_paths_in_order() {
    let mut t = Transcript::new();
    let theme = Theme::default();
    let folder = "相同目录/".repeat(20);
    for i in 0..6 {
        let id = i.to_string();
        t.queue_tool(id.clone(), "read_file".into(), "clipped…".into());
        t.describe_call(
            &id,
            None,
            serde_json::json!({"path": format!("{folder}{i}/test.rs"), "offset":10, "limit":3}),
        );
    }
    for id in ["2", "0", "3", "4"] {
        t.mark_running(id);
    }
    t.finish_tool("3", "read_file", false, "10: first", None, 1);
    let live = text_of(&t.rendered(theme, 80).lines);
    assert!(
        live.contains("Read (6)  1/6 done  3 running  2 queued"),
        "{live}"
    );
    for (id, message) in [
        ("2", "cancelled"),
        (
            "0",
            r#"cannot read "C:\\project\\file": error (os error 2)"#,
        ),
        ("1", "User denied read_file"),
        ("5", "not started"),
    ] {
        t.finish_tool(id, "read_file", true, message, None, 1);
    }
    t.finish_tool("4", "read_file", false, "10: second", None, 1);
    let folded = text_of(&t.rendered(theme, 80).lines);
    for part in [
        "Read 2 files  1 failed  3 stopped  6 total",
        "file not found",
        "denied",
        "cancelled",
        "not started",
    ] {
        assert!(folded.contains(part), "{part}: {folded}");
    }
    assert_eq!(t.search("4/test.rs")[0].entry, 4);
    assert!(t.toggle_group(0));
    let opened = text_of(&t.rendered(theme, 80).lines);
    let mut offset = 0;
    for i in 0..6 {
        let file = format!("/{i}/test.rs:10+3");
        assert_eq!(opened.matches(&file).count(), 1, "{opened}");
        offset += opened[offset..].find(&file).unwrap() + file.len();
    }
}

#[test]
fn read_counts_distinguish_pages_directories_and_clipped_paths() {
    let mut t = Transcript::new();
    for (id, path) in [
        ("first", "C:/project/item:1+10"),
        ("second", "C:/project/item:11"),
        ("all", "C:/project/item"),
    ] {
        t.start_tool(id, "read_file", path);
        t.finish_tool(id, "read_file", false, "1: text", None, 1);
    }
    let theme = Theme::default();
    let open = text_of(&t.rendered(theme, 80).lines);
    assert!(open.contains("▾ Read (3)") && open.contains("item:11"));
    assert!(t.toggle_group(0));
    assert_eq!(
        text_of(&t.rendered(theme, 80).lines).trim(),
        "▸ Read 1 file  3 ok"
    );
    t.start_tool("dir", "list_dir", "C:/project");
    t.finish_tool("dir", "list_dir", false, "item", None, 3);
    t.start_tool("clip", "read_file", "C:/project/long…:5+10");
    t.finish_tool("clip", "read_file", false, "1: text", None, 3);
    t.start_tool("more", "read_file", "next.txt");
    t.finish_tool("more", "read_file", false, "1: text", None, 2);
    t.start_tool("missing", "read_file", "missing.rs");
    t.finish_tool("missing", "read_file", true, "no file", None, 3);
    assert!(t.toggle_group(4));
    let narrow = text_of(&t.rendered(theme, 40).lines);
    assert!(narrow.contains("Read 1 file") && narrow.contains("List C:/project"));
    assert!(
        narrow.contains("2 file reads  1 failed") && narrow.contains("missing.rs"),
        "{narrow}"
    );
    assert!(t.group_summary(4).unwrap().files_read.is_none());
}

#[test]
fn active_edits_follow_completed_reads_and_keep_the_error_in_place() {
    let mut t = Transcript::new();
    for id in ["a", "b"] {
        t.start_tool(id, "read_file", id);
        t.finish_tool(id, "read_file", false, "1: text", None, 100);
    }
    t.start_tool("w", "apply_patch", "a");
    let theme = Theme::default();
    let current = text_of(&t.rendered(theme, 60).lines);
    assert_eq!(current.lines().next().unwrap().trim(), "▾ Read (2)");
    assert!(current.contains("Patch a"));
    t.finish_tool("w", "apply_patch", true, "no match", None, 4);
    let failed = text_of(&t.rendered(theme, 60).lines);
    assert_eq!(
        current.lines().take(4).collect::<Vec<_>>(),
        failed.lines().take(4).collect::<Vec<_>>()
    );
    assert!(failed.contains("no match"), "{failed}");
    assert!(cells(&failed).contains("Patch a failed"));
    assert!(!failed.contains("changed"));
}

#[test]
fn parallel_tools_keep_launch_order_and_individual_indices() {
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

    for index in 0..=2 {
        assert_eq!(t.visible_owner(index), index);
    }
    assert_eq!(t.tool_at(2).map(|card| card.id.as_str()), Some("c"));
    assert_eq!(t.search("needle")[0].entry, 1);
    assert!(!t.toggle_group(0));
    let smart = cells(&text_of(&t.rendered(theme, 80).lines));
    assert!(
        smart.contains("Find files *.rs 1 path") && smart.contains("no matches"),
        "{smart}"
    );
    assert!(!smart.contains("one.rs"));
    t.set_details(true);
    let expanded = cells(&text_of(&t.rendered(theme, 80).lines));
    let a = expanded.find("Read a.txt").unwrap();
    let b = expanded.find("Search needle").unwrap();
    let c = expanded.find("Find files *.rs").unwrap();
    assert!(a < b && b < c, "{expanded}");
    assert!(expanded.contains("one.rs") && expanded.contains("no matches"));
}

#[test]
fn each_call_keeps_failed_denied_cancelled_and_not_started_explicit() {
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
    for state in ["denied", "cancelled", "not started", "exit 101", "boom"] {
        assert!(text.contains(state), "missing {state}: {text}");
    }
    assert!(!text.contains("retry") && !text.contains("had no effect"));
    assert!(text.contains("Command rm -rf build"), "{text}");
    assert!(cells(&text).contains("Patch src/x.rs"), "{text}");
    assert!(cells(&text).contains("Write src/y.rs"), "{text}");
    assert!(text.contains("✗ cargo build"), "{text}");
    assert_eq!(text.matches("✗ ").count(), 4, "{text}");
    assert!(r.lines[1..].iter().all(|line| line.width() < 90));
    assert!(!text.contains("Details"));

    // Every terminal state has its own clickable row.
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
    assert!(cells(&text).contains("Read src/main.rs"), "{text}");
    assert!(!text.contains("Expand"));
    assert!(!t.toggle_group(0));
    assert_eq!(t.visible_owner(0), 0);
}

#[test]
fn pending_commands_show_the_latest_five_lines_and_expire_on_finish() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("cmd", "run_command", "cargo test");
    t.command_progress(
        "cmd",
        4,
        "early\r\nfirst\r\n\x1b[31msecond\x1b[0m\nthird\nfourth\nlast\n",
    );
    let text = text_of(&t.rendered(theme, 60).lines);
    assert!(text.contains("╭─ ⠋ cargo test"), "{text}");
    assert!(text.contains("4s"), "{text}");
    assert!(!text.contains("early") && !text.contains('\x1b'), "{text}");
    assert_eq!(text.lines().count(), 7, "{text}");
    for line in ["first", "second", "third", "fourth", "last"] {
        assert!(text.contains(line), "{text}");
    }
    assert!(t.search("second").is_empty());
    assert!(t.tool_at(0).is_none());
    t.finish_tool("cmd", "run_command", false, "finished", None, 4312);
    t.command_progress("cmd", 6, "stale");
    let finished = text_of(&t.rendered(theme, 60).lines);
    assert_eq!(finished.trim(), "✓ Command cargo test  4.3s");
    assert!(!finished.contains("second") && !finished.contains("stale"));
    assert!(t.toggle_output(0));
    let expanded = text_of(&t.rendered(theme, 60).lines);
    assert!(
        expanded.contains("finished") && expanded.contains("4.3s"),
        "{expanded}"
    );
    assert!(!expanded.contains("second") && !expanded.contains("stale"));
    assert_eq!(t.tool_output(1).as_deref(), Some("finished"));
}

#[test]
fn live_process_keeps_completed_work_and_queued_calls_visible() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("r", "read_file", "a.txt");
    t.finish_tool("r", "read_file", false, "1: text", None, 20);
    t.start_tool("s", "search_files", "needle");
    t.finish_tool("s", "search_files", false, "file:1: text", None, 20);
    t.start_tool("cmd", "run_command", "cargo test");
    t.start_tool("queued", "run_command", "cargo check");
    t.command_progress("cmd", 3, "test live ... ok");
    let open = text_of(&t.rendered(theme, 80).lines);
    for fact in [
        "Read a.txt",
        "Search needle  1 match",
        "⠋ cargo test",
        "3s",
        "test live ... ok",
        "Queued cargo check",
    ] {
        assert_eq!(open.matches(fact).count(), 1, "missing {fact}: {open}");
    }
    assert!(!open.contains("40ms"));
    assert_eq!(open.matches("file:1  text").count(), 1);
    t.set_details(true);
    let detailed = text_of(&t.rendered(theme, 80).lines);
    for fact in ["file:1  text", "test live ... ok", "Queued cargo check"] {
        assert_eq!(detailed.matches(fact).count(), 1, "{detailed}");
    }
    t.set_details(false);
    let clipped = t.viewport(theme, 80, (2, 1), 2);
    assert!(clipped.group_headers.is_empty());
    assert_eq!(clipped.owner, [2, 2]);
    assert!(!t.toggle_group(0));
    t.abandon_running("interrupted");
    assert!(!text_of(&t.rendered(theme, 80).lines).contains("test live ... ok"));
}

#[test]
fn queued_commands_do_not_count_as_running_or_inherit_prior_progress() {
    let mut t = Transcript::new();
    let theme = Theme::default();
    t.start_tool("a", "run_command", "cargo fmt");
    t.start_tool("b", "run_command", "cargo test");
    assert!(t.live_command().is_none());
    let waiting = text_of(&t.rendered(theme, 80).lines);
    assert!(
        waiting.contains("Queued cargo test") && waiting.contains("Queued cargo fmt"),
        "{waiting}"
    );
    assert!(!waiting.to_lowercase().contains("running"), "{waiting}");
    t.command_progress("a", 2, "formatting");
    assert_eq!(t.live_command().unwrap().summary, "cargo fmt");
    let first = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(first.matches("Queued").count(), 1);
    assert!(
        first.contains("⠋ cargo fmt") && first.contains("2s") && first.contains("formatting"),
        "{first}"
    );

    t.finish_tool("a", "run_command", false, "ok", None, 2211);
    assert!(t.live_command().is_none());
    let next = text_of(&t.rendered(theme, 80).lines);
    assert!(
        next.contains("✓ Command cargo fmt") && next.contains("Queued cargo test"),
        "{next}"
    );
    assert!(
        !next.contains("formatting") && !next.to_lowercase().contains("running"),
        "{next}"
    );
    t.command_progress("b", 3, "testing");
    assert_eq!(t.live_command().unwrap().elapsed_ms, 3000);
    let second = text_of(&t.rendered(theme, 80).lines);
    assert!(
        second.contains("✓ Command cargo fmt")
            && second.contains("⠋ cargo test")
            && second.contains("3s"),
        "{second}"
    );
    assert!(
        !second.contains("queued") && !second.contains("succeeded"),
        "{second}"
    );
    t.finish_tool("b", "run_command", false, "passed", None, 3100);
    assert!(t.live_command().is_none());
    let done = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(done.matches("✓ Command cargo").count(), 2);
    assert_eq!(done.lines().count(), 2, "{done}");
    assert!(!done.contains("passed") && !done.contains("testing"));
    t.set_details(true);
    let detailed = text_of(&t.rendered(theme, 80).lines);
    assert_eq!(detailed.matches("✓ cargo").count(), 2);
    assert!(detailed.contains("passed") && !detailed.contains("testing"));
}

#[test]
fn live_redraws_reuse_the_same_row_and_preserve_the_latest_elapsed_time() {
    let mut t = Transcript::new();
    let theme = Theme::default();
    t.start_tool("a", "run_command", "cargo test --all-targets");
    t.start_tool("b", "run_command", "cargo fmt");
    t.command_progress("a", 127, "first\r\nsecond\n15%\r40%\r\x1b[32m90%\r\x1b[0m");
    t.command_progress("a", 126, "stale");
    for width in [24, 40, 59, 80] {
        let text = text_of(&t.rendered(theme, width).lines);
        assert_eq!(
            text.lines().filter(|row| !row.is_empty()).count(),
            6,
            "{text}"
        );
        assert_eq!(text.split('\n').count(), 6, "{text}");
        assert_eq!(text.matches("Queued cargo fmt").count(), 1, "{text}");
        assert!(
            text.lines().all(|line| line.width() <= width as usize),
            "{text}"
        );
        assert!(
            text.contains("first") && text.contains("second") && text.contains("90%"),
            "{text}"
        );
        assert!(
            !text.contains("40%") && !text.contains('\x1b') && !text.contains("stale"),
            "{text}"
        );
        if width >= 40 {
            assert!(text.contains("2m 07s"), "{text}");
        }
    }
    t.command_progress("a", 127, "same second, new output");
    let text = text_of(&t.rendered(theme, 40).lines);
    assert!(
        text.contains("same second, new output") && !text.contains("90%"),
        "{text}"
    );
}

#[test]
fn a_leading_failure_is_separate_from_the_disclosure_and_next_command() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("r", "read_file", "missing.txt");
    t.finish_tool("r", "read_file", true, "file missing", None, 20);
    t.start_tool("s", "read_file", "other.rs");
    assert!(t.toggle_group(0));
    t.start_tool("cmd", "run_command", "cargo test");
    t.command_progress("cmd", 3, "first\nsecond");
    let view = t.viewport(theme, 80, (0, 0), 10);
    assert_eq!(view.group_headers, vec![0]);
    assert!(view.lines[0].to_string().contains("1 failed"));
    assert!(view.lines[1].to_string().contains("missing.txt"));
    assert_eq!(view.owner[1], 0);
    assert_eq!(view.owner[3], 2);
    assert!(t.toggle_output(0));
    let view = t.viewport(theme, 80, (0, 1), 10);
    assert!(view.group_headers.is_empty());
    assert!(text_of(&view.lines).contains("file missing"));
    assert!(text_of(&view.lines).contains("⠋ cargo test"));
}

#[test]
fn mixed_batches_keep_queued_and_live_commands_distinct() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    t.start_tool("a", "read_file", "a.rs");
    t.start_tool("b", "search_files", "needle");
    t.start_tool("c", "run_command", "cargo test");
    let queued = text_of(&t.rendered(theme, 100).lines);
    assert!(
        cells(&queued).contains("Read a.rs")
            && queued.contains("Queued cargo test")
            && !queued.contains("⠋ cargo test"),
        "{queued}"
    );
    t.command_progress("c", 0, "");
    let text = text_of(&t.rendered(theme, 100).lines);
    assert_eq!(text.matches("⠋").count(), 3, "{text}");
    assert!(text.contains("⠋ cargo test"), "{text}");
    assert!(
        !text.contains(" running") && !text.contains("queued"),
        "{text}"
    );
    assert!(!text.contains("Queued"), "{text}");
    assert!(!text.contains(" ok"), "no call finished yet: {text}");
    t.start_tool("c", "run_command", "long command ".repeat(40));
    t.command_progress("c", 0, "");
    let narrow = text_of(&t.rendered(theme, 59).lines);
    assert!(
        narrow.contains("⠋ long command") && narrow.contains("…") && !narrow.contains(" running"),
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
    assert_eq!(text.matches("Read (2)").count(), 2, "{text}");
    assert!(t.toggle_group(0));
    let text = text_of(&t.rendered(theme, 90).lines);
    assert_eq!(text.matches("Read 2 files").count(), 1, "{text}");
    assert!(!text.contains("a0.rs") && text.contains("b0.rs"));
    assert!(text.contains("first round done") && text.contains("▾ Read (2)"));
}

#[test]
fn a_sixty_column_group_keeps_outcomes_and_changes_without_summing_durations() {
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
    let text = text_of(&r.lines);
    assert!(!text.contains("705ms"));
    for fact in [
        "Read 6 files",
        "Write src/x.rs",
        "+1",
        "-1",
        "✗ cargo test",
        "failed",
        "boom",
    ] {
        assert!(text.contains(fact), "missing {fact}: {text}");
    }
    assert!(r.lines.iter().all(|row| row.width() <= 60));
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

#[test]
fn review_distinguishes_unselected_files_from_disk_failures() {
    let mut t = Transcript::new();
    for (index, (reason, expected)) in [
        ("rejected by the user", super::ToolOutcome::Denied),
        (
            "rejected by the user (the user discarded the changeset without writing any files)",
            super::ToolOutcome::Denied,
        ),
        (
            "rejected by the user (review is unavailable in this configuration)",
            super::ToolOutcome::Failed,
        ),
        (
            "review stopped before writing any files: disk changed",
            super::ToolOutcome::Failed,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = index.to_string();
        t.start_tool(id.clone(), "apply_patch", "test.py");
        let message=format!("NOT written: test.py — {reason}. Keep the rest of the plan; do not retry this file unless the user asks.");
        t.finish_tool(&id, "apply_patch", true, message, None, 2);
        assert_eq!(super::ToolOutcome::of(t.tool_at(index).unwrap()), expected);
    }
}

#[test]
fn a_new_model_round_separates_reads_even_without_assistant_prose() {
    let mut t = Transcript::new();
    t.push_user("inspect");
    for round in 0..2 {
        t.start_round();
        for i in 0..8 {
            let id = format!("{round}-{i}");
            t.start_tool(&id, "read_file", format!("{i}.rs"));
        }
        for i in (0..8).rev() {
            let id = format!("{round}-{i}");
            t.finish_tool(&id, "read_file", i == 5, format!("response {id}"), None, 4);
        }
    }
    for head in [1, 9] {
        let summary = t.group_summary(head).unwrap();
        assert_eq!((summary.done, summary.failed), (7, 1));
        assert!(!t.entry_visible(head + 1));
        assert!(t.entry_visible(head + 5));
        assert!(t.toggle_group(head));
        assert!(t.entry_visible(head + 1));
        for i in 0..8 {
            assert_eq!(t.tool_at(head + i).unwrap().summary, format!("{i}.rs"));
        }
    }
    t.push_assistant("one");
    t.push_user("next");
    t.push_assistant("part 1");
    t.push_assistant("part 2");
    assert_eq!(t.turn_target(20, -1), Some(0));
    assert_eq!(t.turn_target(0, 1), Some(18));
    assert_eq!(t.turn_target(18, 0), Some(20));
    assert_eq!(t.turn_label(20).as_deref(), Some("Turn 2/2"));
}

#[test]
fn a_completed_edit_has_one_net_count_and_the_original_patch_is_reachable() {
    let root = std::env::temp_dir().join(format!(
        "kazi-summary-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("edit-14.txt");
    let store = crate::tools::checkpoint::Checkpointing::new(root.join("backup"));
    let epoch = store.open_task_epoch("edit", 0, 0);
    store.snapshot(&path);
    std::fs::write(&path, "hello\n").unwrap();
    let changes = store.task_changes(epoch).unwrap().unwrap();
    std::fs::remove_dir_all(root).unwrap();
    let mut t = Transcript::new();
    t.push_user("Please edit");
    t.start_tool("id", "write_file", path.display().to_string());
    let patch = "--- a/edit-14.txt\n+++ b/edit-14.txt\n@@ -0,0 +1 @@\n+hello\n";
    t.finish_tool("id", "write_file", false, "changed", Some(patch.into()), 1);
    assert!(text_of(&t.rendered(Theme::default(), 80).lines).contains("hello"));
    t.push_assistant("Your file is ready.");
    t.push_task_receipt(TaskReceipt {
        id: 1,
        goal: "Please edit".into(),
        audit: super::TaskAudit {
            check_configured: true,
            ..Default::default()
        },
        elapsed: Duration::from_secs(1),
        status: TaskStatus::Completed,
        check: None,
        changes: Some(changes),
        undone: false,
    });
    let lines = text_of(&t.rendered(Theme::default(), 80).lines);
    assert_eq!(lines.matches("+1").count(), 1, "{lines}");
    assert!(!lines.contains("Create "));
    assert!(
        lines
            .lines()
            .any(|line| line.contains("edit-14.txt") && line.contains("+1")),
        "{lines}"
    );
    assert!(!lines.contains("hello"));
    assert!(lines.contains("Check configured but not run"));
    assert_eq!(t.diff_card(1).unwrap().2, patch);
    t.set_details(true);
    assert!(text_of(&t.rendered(Theme::default(), 80).lines).contains("hello"));
}

#[test]
fn command_audit_never_consumes_log_lines_or_repeats_across_a_batch() {
    let mut t = Transcript::new();
    let theme = Theme::default();
    let stdout = (1..=14).map(|i| format!("line-{i}\n")).collect::<String>()
        + "Shell · literal\nAuto-approved · literal\n--- stderr ---\n--- end (3 ms) ---\n";
    let report = crate::llm::CommandRecord {
        stdout,
        stderr: "final diagnostic\n".into(),
        code: Some(7),
        elapsed_ms: 1234,
        automatic: true,
        source: "allow_commands".into(),
        command: "verify".into(),
        impact: "limited scan".into(),
        ..Default::default()
    };
    t.push_user("verify");
    for n in 0..3 {
        let id = format!("c{n}");
        t.start_tool(&id, "run_command", "verify");
        t.record_command(&report, Some(1));
        t.finish_tool_with_preview(
            &id,
            "run_command",
            super::ToolReport {
                preview: String::new(),
                output: "internal envelope".into(),
                diff: None,
                is_error: true,
                elapsed_ms: 9876,
                command_record: Some(Box::new(report.clone())),
            },
        );
        let _ = t.rendered(theme, 80);
    }
    for width in [80, 120] {
        let text = text_of(&t.rendered(theme, width).lines);
        for literal in [
            "Shell · literal",
            "Auto-approved · literal",
            "--- stderr ---",
            "--- end (3 ms) ---",
            "final diagnostic",
            "14 lines omitted",
            "exit 7",
            "1.2s",
        ] {
            assert_eq!(text.matches(literal).count(), 3, "{text}");
        }
        assert_eq!(
            text.matches("Auto ×3 · Limited undo · /task 1").count(),
            1,
            "{text}"
        );
        assert!(!text.contains("internal envelope"));
    }
    assert_eq!(t.tool_output(2), Some(report.output()));
    t.push_user("again");
    t.record_command(&report, Some(2));
    assert!(text_of(&t.rendered(theme, 80).lines).contains("Auto · Limited undo · /task 2"));
    let old = super::legacy_command("exit code: 7\n--- stdout ---\nShell · literal\n--- stderr ---\nerror\n--- end (9 ms) ---\nShell · limited\nAuto-approved · prefix").unwrap();
    assert_eq!(old.output(), "Shell · literal\nerror");
    assert_eq!(old.elapsed_ms, 9);
}
