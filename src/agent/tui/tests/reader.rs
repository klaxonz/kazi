use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use ratatui::Terminal;
use unicode_width::UnicodeWidthStr;

use super::{frame_rows, test_screen};
use crate::agent::tui::overlay::{DiffView, Overlay, ReaderAction, Sessions};
use crate::agent::tui::theme::{clipboard_text, Theme, ThemeName};
use crate::agent::tui::transcript::{TaskStatus, MAX_ENTRIES};
use crate::agent::tui::Screen;

fn key(code: K) -> KeyEvent {
    KeyEvent::new(code, M::NONE)
}
fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(K::Char(ch), M::CONTROL)
}
fn draw(screen: &Screen, width: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, 18)).unwrap();
    term.draw(|frame| screen.draw(frame)).unwrap();
    let rows = frame_rows(&term);
    assert!(rows.iter().all(|row| row.width() == usize::from(width)));
    rows.join("\n")
}

fn find(screen: &mut Screen, query: &str) {
    assert!(screen.reader_key(ctrl('f')));
    screen.reader_key(ctrl('u'));
    screen
        .overlay
        .as_mut()
        .unwrap()
        .reader_mut()
        .unwrap()
        .paste(query);
    screen.reader_key(key(K::Enter));
}

fn copy_payload(screen: &mut Screen) -> String {
    let view = screen.overlay.as_mut().unwrap().reader_mut().unwrap();
    let ReaderAction::Copy(text) = view.key(key(K::Char('c'))) else {
        panic!("copy unavailable")
    };
    clipboard_text(&text).into_owned()
}

#[test]
fn command_reader_follows_active_search_but_preserves_the_paused_chat_and_draft() {
    use crate::agent::tui::transcript::ToolReport;
    use crate::llm::CommandRecord;
    let mut s = test_screen();
    for n in 0..50 {
        s.transcript.push_user(format!("previous question {n}"));
    }
    let record = CommandRecord {
        command: "python verify.py".into(),
        code: Some(1),
        stdout: format!(
            "search-marker\n{}FAILED api.py:2 expected 30, got 15\n{}",
            "starting\n".repeat(30),
            "PASS example\n".repeat(50)
        ),
        ..Default::default()
    };
    let raw = record.output();
    s.transcript
        .start_tool("test", "run_command", "python verify.py");
    s.transcript.finish_tool_with_preview(
        "test",
        "run_command",
        ToolReport {
            command_record: Some(Box::new(record)),
            is_error: true,
            preview: String::new(),
            output: raw.clone(),
            diff: None,
            elapsed_ms: 2,
        },
    );
    s.input.set_text("kept draft".into());
    draw(&s, 80);
    s.scroll_to_entry(15);
    draw(&s, 80);
    s.search.query = "search-marker".into();
    s.open_transcript_entry(50);
    let frame = draw(&s, 80);
    assert!(
        frame.contains("Diagnostic")
            && frame.contains("FAILED api.py:2")
            && !frame.contains("search-marker"),
        "{frame}"
    );
    s.reader_key(key(K::End));
    assert_eq!(copy_payload(&mut s), raw);
    s.reader_key(key(K::Esc));
    draw(&s, 80);
    assert_eq!(s.reading.get().unwrap().entry, 15);
    assert_eq!(s.input.text, "kept draft");
    s.open_search();
    s.search_key(ctrl('e'));
    let frame = draw(&s, 80);
    assert!(
        frame.contains("search-marker") && frame.contains("match 1/1"),
        "{frame}"
    );
    s.reader_key(key(K::Char('d')));
    assert!(draw(&s, 80).contains("FAILED api.py:2"));
    s.reader_key(key(K::Esc));
    assert!(matches!(&s.overlay,Some(Overlay::Search(q)) if q.query=="search-marker"));
}

#[test]
fn answer_copy_excludes_public_summary_events() {
    use crate::agent::AgentEvent::*;
    let mut s = test_screen();
    s.transcript.push_user("超时是多少？");
    s.consume(SummaryStart);
    s.consume(SummaryDelta {
        text: "确认配置".into(),
    });
    s.consume(SummaryEnd);
    let answer = "同步超时为 **15 秒**。";
    s.consume(TextDelta {
        text: answer.into(),
    });
    s.flush_streaming();
    s.open_transcript_entry(s.transcript.entries_len() - 1);
    assert_eq!(copy_payload(&mut s), answer);
}

#[test]
fn answer_reader_switches_source_and_preserves_raw_blocks_and_heading_selection() {
    let mut s = test_screen();
    let raw = format!(
        "# Overview\n\n**原始内容**\n第二行\n\n~~~rust src/lib.rs\n# hidden heading\n~~~\n\n{}\n## Results\n\nlast **marker**\n",
        "段落内容\n\n".repeat(100)
    );
    s.transcript.push_assistant(raw.clone());
    s.open_transcript_entry(0);
    let rendered = draw(&s, 80);
    assert!(
        rendered.contains("原始内容") && !rendered.contains("**原始内容**"),
        "{rendered}"
    );
    s.reader_key(key(K::Char('j')));
    let reader = s.overlay.as_mut().unwrap().reader_mut().unwrap();
    let ReaderAction::Copy(paragraph) = reader.key(key(K::Char('p'))) else {
        panic!()
    };
    assert_eq!(paragraph, "**原始内容**\n第二行");
    assert_eq!(copy_payload(&mut s), raw);
    s.reader_key(key(K::Char('m')));
    assert!(draw(&s, 60).contains("**原始内容**"));
    s.reader_key(key(K::Char('i')));
    let toc = draw(&s, 60);
    assert!(
        toc.contains("2 headings") && !toc.contains("hidden heading"),
        "{toc}"
    );
    s.reader_key(key(K::Down));
    s.reader_key(key(K::Enter));
    assert!(draw(&s, 60).contains("## Results"));
    s.reader_key(key(K::Char('m')));
    for width in [60, 80, 120, 160] {
        let frame = draw(&s, width);
        assert!(
            frame.contains("last marker") && frame.contains("heading 2/2"),
            "{frame}"
        );
    }
    s.reader_key(key(K::Char('{')));
    assert!(draw(&s, 80).contains("Overview"));
    s.reader_key(key(K::Char('b')));
    assert!(draw(&s, 80).contains("src/lib.rs"));
    assert_eq!(copy_payload(&mut s), "# hidden heading");
}

#[test]
fn answer_rendered_matches_follow_the_source_occurrence_and_esc_restores_position() {
    use ratatui::style::Modifier;
    let mut s = test_screen();
    s.transcript.push_assistant(format!(
        "## 开头\n\n**needle** and needle\n\n## 下一节\n\n{}",
        "正文\n\n".repeat(80)
    ));
    s.open_transcript_entry(0);
    find(&mut s, "needle");
    s.reader_key(key(K::F(3)));
    for width in [60, 80, 120, 160] {
        let mut term = Terminal::new(TestBackend::new(width, 20)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let rows = frame_rows(&term);
        let (y, row) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains("needle and needle"))
            .unwrap();
        let x = row[..row.find("needle").unwrap()].width();
        let first = &term.backend().buffer()[(x as u16, y as u16)];
        let second = &term.backend().buffer()[((x + 11) as u16, y as u16)];
        assert!(first.modifier.contains(Modifier::UNDERLINED));
        assert_eq!(second.bg, s.theme.sel_bg);
        let before = draw(&s, width);
        s.reader_key(key(K::Char('i')));
        s.reader_key(key(K::Down));
        s.reader_key(key(K::Esc));
        assert_eq!(draw(&s, width), before);
    }
}

#[test]
fn answer_reader_full_tables_and_code_pan_without_copying_decorations() {
    let table = format!(
        "名称 | 状态 | 耗时\n--- | --- | ---:\n核心 | {} | 0.2s\n界面 | 失败 | 1.8s",
        "详情".repeat(28)
    );
    let code = format!(
        "    let workspace = {} + Workspace_final;",
        "value + ".repeat(20)
    );
    let mut s = test_screen();
    s.transcript
        .push_assistant(format!("{table}\n\n~~~rust example.rs\n{code}\n~~~"));
    s.open_transcript_entry(0);
    draw(&s, 60);
    s.reader_key(key(K::Char('t')));
    let first = draw(&s, 60);
    assert!(
        first.contains("Table") && first.contains("核心") && !first.contains("1.8s"),
        "{first}"
    );
    for _ in 0..14 {
        s.reader_key(key(K::Right));
    }
    let last = draw(&s, 60);
    assert!(last.contains("0.2s") && last.contains("1.8s"), "{last}");
    assert_eq!(copy_payload(&mut s), table);
    s.reader_key(key(K::Esc));
    s.reader_key(key(K::Char('b')));
    let wrapped = draw(&s, 60);
    assert!(
        wrapped.contains("Workspace_final;") && wrapped.contains("↪"),
        "{wrapped}"
    );
    s.reader_key(key(K::Char('w')));
    assert!(!draw(&s, 60).contains("Workspace_final;"));
    for _ in 0..32 {
        s.reader_key(key(K::Right));
    }
    assert!(draw(&s, 60).contains("Workspace_final;"));
    assert_eq!(copy_payload(&mut s), code);
}

#[test]
fn reader_tracks_each_occurrence_and_returns_to_the_original_search_and_draft() {
    let mut s = test_screen();
    for i in 0..50 {
        s.transcript.push_user(format!("question {i}"));
    }
    s.transcript.push_assistant(format!(
        "İ first NEEDLE / needle\n{}last needle 行",
        "内容\n".repeat(120)
    ));
    s.input.set_text("next 草稿".into());
    s.input.left();
    let cursor = s.input.cursor;
    draw(&s, 80);
    s.scroll_to_entry(15);
    draw(&s, 80);
    s.open_search();
    for ch in "needle".chars() {
        s.search_key(key(K::Char(ch)));
    }
    s.search_key(ctrl('e'));
    let first = draw(&s, 80);
    assert!(
        first.contains("match 1/3") && first.contains("first NEEDLE"),
        "{first}"
    );
    s.reader_key(key(K::F(3)));
    assert!(draw(&s, 80).contains("match 2/3"));
    s.reader_key(key(K::F(3)));
    for width in [60, 80, 120, 160] {
        s.theme = Theme::for_name(if width == 80 {
            ThemeName::Mono
        } else {
            ThemeName::Light
        });
        s.transcript.set_details(width == 120);
        let frame = draw(&s, width);
        assert!(
            frame.contains("last needle 行") && frame.contains("match 3/3"),
            "{frame}"
        );
    }
    s.reader_key(KeyEvent::new(K::F(3), M::SHIFT));
    assert!(draw(&s, 80).contains("match 2/3"));
    s.reader_key(key(K::Esc));
    assert!(matches!(&s.overlay, Some(Overlay::Search(q)) if q.query == "needle" && q.cursor == 0));
    s.search_key(key(K::Esc));
    draw(&s, 80);
    assert_eq!(s.reading.get().unwrap().entry, 15);
    assert_eq!(s.input.text, "next 草稿");
    assert_eq!(s.input.cursor, cursor);
    assert_eq!(s.new_lines.get(), 0);
}

#[test]
fn missing_results_flash_once_without_moving_or_adding_history() {
    let mut s = test_screen();
    s.transcript.push_user("original");
    s.scroll_to_entry(0);
    s.report(
        "Report",
        (0..120).map(|i| format!("row-{i:03}\n")).collect(),
    );
    draw(&s, 60);
    s.reader_key(key(K::PageDown));
    let page = draw(&s, 60);
    let first = page
        .lines()
        .find(|line| line.contains("row-"))
        .unwrap()
        .to_owned();
    assert!(!first.contains("row-000"));
    s.reader_key(key(K::F(3)));
    assert!(draw(&s, 60).contains("Find:"));
    s.reader_key(key(K::Esc));
    assert!(s.overlay.is_some());
    find(&mut s, "absent");
    assert_eq!(s.feedback_text(), Some("No matches"));
    s.feedback = None;
    assert!(draw(&s, 60).contains(&first));
    assert!(s.feedback_text().is_none());
    assert!(s.transcript.search("No matches").is_empty());
    assert_eq!(s.new_lines.get(), 0);
    s.reader_key(key(K::Char('G')));
    assert!(draw(&s, 60).contains("row-119"));
    s.reader_key(key(K::Char('g')));
    assert!(draw(&s, 60).contains("row-000"));
}

#[test]
fn edit_hits_open_the_matching_output_or_patch_in_launch_order() {
    let mut s = test_screen();
    for id in ["a", "b", "c"] {
        s.transcript.start_tool(id, "edit_file", format!("{id}.rs"));
    }
    let diff = format!("@@ -1 +1 @@\n{}+unique patch", " context\n".repeat(70));
    s.transcript
        .finish_tool("c", "edit_file", false, "done", Some(diff), 2);
    s.transcript.finish_tool(
        "b",
        "edit_file",
        false,
        format!("{}unique output", "中".repeat(400)),
        Some("+other".into()),
        3,
    );
    s.transcript
        .finish_tool("a", "edit_file", false, "first", None, 10);
    s.open_search();
    for ch in "unique".chars() {
        s.search_key(key(K::Char(ch)));
    }
    s.search_key(key(K::Enter));
    assert_eq!(s.highlight.get(), Some(1));
    assert_eq!(s.selected_hit(), Some(1));
    s.open_transcript_entry(s.selected_hit().unwrap());
    assert!(matches!(s.overlay, Some(Overlay::Output(_))));
    assert!(draw(&s, 60).contains("unique output"));
    s.reader_key(key(K::Esc));
    s.repeat_search(false);
    assert_eq!(s.selected_hit(), Some(2));
    s.open_transcript_entry(s.selected_hit().unwrap());
    assert!(matches!(s.overlay, Some(Overlay::Diff(_))));
    assert!(draw(&s, 60).contains("unique patch"));
    s.reader_key(key(K::Esc));
    assert_eq!(s.search.query, "unique");
    assert_eq!(s.search.cursor, 1);
    // The reader owns the frame until Esc. Recompute the viewport on return.
    draw(&s, 60);
    assert!(
        s.reading.get().is_none(),
        "the three edit results fit without scrolling"
    );
}

#[test]
fn prose_wrap_preserves_every_byte_and_search_position() {
    let raw = "Last prompt   2500 measured · scale ×1.25\n这一行 requires confirmation";
    for width in 1..=60 {
        for line in raw.lines() {
            let parts = super::super::split_rows(line, width, true).collect::<Vec<_>>();
            assert_eq!(parts.concat(), line);
            assert!(parts.iter().all(|p| p.width() <= width.max(2)));
        }
    }
    let mut s = test_screen();
    s.report("Billing", raw.into());
    let view = draw(&s, 24);
    assert!(view.contains("measured"), "{view}");
    find(&mut s, "requires confirmation");
    for width in [60, 24, 120] {
        let frame = draw(&s, width);
        assert!(
            frame.contains("match 1/1") && frame.contains("confirmation"),
            "{frame}"
        );
    }
    assert_eq!(copy_payload(&mut s), raw);
}

#[test]
fn long_tool_matches_survive_reflow_and_unwrapping_without_changing_copy() {
    let mut s = test_screen();
    let raw = format!("first needle\n{}needle\tend", "界".repeat(1200));
    s.open_tool_output("Fetch item".into(), raw.clone());
    draw(&s, 60);
    find(&mut s, "needle");
    s.reader_key(key(K::F(3)));
    for width in [60, 80, 120, 160] {
        for _ in 0..2 {
            let frame = draw(&s, width);
            assert!(
                frame.contains("match 2/2") && frame.contains("needle    end"),
                "{frame}"
            );
            s.reader_key(key(K::Char('w')));
        }
    }
    assert_eq!(copy_payload(&mut s), raw);
}

#[test]
fn transcript_preview_is_the_matching_line_in_a_multiline_tool_log() {
    let mut s = test_screen();
    let log = format!(
        "{}    重试 Needle 搜索命中\r\ntrailing text\nneedle again",
        "unrelated\r\n".repeat(1_000)
    );
    s.transcript.start_tool("read", "read_file", "build.log");
    s.transcript
        .finish_tool("read", "read_file", false, log, None, 5);
    let hits = s.transcript.search("needle");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].preview, "重试 Needle 搜索命中");
}

#[test]
fn enter_on_a_streaming_search_hit_jumps_in_place_and_leaves_source_optional() {
    let mut s = test_screen();
    s.transcript.push_user("question");
    s.transcript.append_delta(&format!(
        "**live target**\n\n{}",
        "more text\n\n".repeat(40)
    ));
    draw(&s, 80);
    s.open_search();
    for ch in "target".chars() {
        s.search_key(key(K::Char(ch)));
    }
    s.search_key(key(K::Enter));
    let page = draw(&s, 80);
    assert!(s.overlay.is_none());
    let first = usize::from(s.body_area.get().y);
    let target = page
        .lines()
        .position(|row| row.contains("live target"))
        .expect("match in viewport");
    assert!((first..=first + 3).contains(&target), "{page}");
    assert!(!page.contains("**live target**"));
    s.open_transcript_entry(s.selected_hit().unwrap());
    let rendered = draw(&s, 80);
    assert!(rendered.contains("live target") && !rendered.contains("**live target**"));
    s.reader_key(key(K::Char('m')));
    assert!(draw(&s, 80).contains("**live target**"));
    s.reader_key(key(K::Esc));
    assert_eq!(draw(&s, 80), page);
}

#[test]
fn streaming_search_identity_survives_flush_and_eviction() {
    let mut s = test_screen();
    for i in 0..MAX_ENTRIES {
        s.transcript.push_user(format!("turn {i}"));
    }
    let old = s.transcript.search("turn 0").remove(0);
    s.transcript.append_delta("live target");
    let hit = s.transcript.search("target").remove(0);
    let index = s.transcript.resolve_hit(&hit).unwrap();
    assert_eq!(
        s.transcript.entry_text(index).as_deref(),
        Some("live target")
    );
    s.open_transcript_entry(index);
    assert_eq!(copy_payload(&mut s), "live target");
    s.reader_key(key(K::Esc));
    s.transcript.append_delta(" added");
    s.flush_streaming();
    assert_eq!(s.transcript.resolve_hit(&old), None);
    let index = s.transcript.resolve_hit(&hit).unwrap();
    assert_eq!(s.transcript.assistant_at(index), Some("live target added"));
}

#[test]
fn code_and_multifile_diff_wrap_without_copying_chrome_or_control_sequences() {
    for width in [60, 80, 120, 160] {
        let mut s = test_screen();
        let code = format!("\tlet word = \"{}\";\nend_of_code", "中文".repeat(65));
        s.transcript
            .push_assistant(format!("```text\nolder\n```\n~~~rust\n{code}\n~~~"));
        s.search.query = "end_of_code".into();
        s.open_transcript_entry(0);
        s.reader_key(key(K::Char('b')));
        let numbered = draw(&s, width);
        assert!(
            numbered.contains("Code · rust") && numbered.contains("end_of_code"),
            "{numbered}"
        );
        assert!(numbered.contains(" 1 │"));
        s.reader_key(key(K::Char('n')));
        assert!(!draw(&s, width).contains(" 1 │"));
        assert_eq!(copy_payload(&mut s), code);
        assert_eq!(s.transcript.code_block(1).as_deref(), Some(code.as_str()));
        s.reader_key(key(K::Esc));
        s.reader_key(key(K::Esc));
        let patch = format!("--- a/one\n+++ b/one\n@@ -1 +1 @@\n{}--- a/two\n+++ b/two\n@@ -4 +4 @@\n-旧\n+{}\n+\x1b[32mend_of_patch\x1b[0m\n{}", " lead\n".repeat(40), "行".repeat(180), " tail\n".repeat(40));
        s.overlay = Some(Overlay::Diff(DiffView::new("two files", patch.clone())));
        assert!(draw(&s, width).contains("│ one"));
        s.reader_key(key(K::Char(']')));
        let second = draw(&s, width);
        assert!(
            second.contains("│ two") && second.contains("@@ -4 +4 @@"),
            "{second}"
        );
        s.reader_key(key(K::Char('}')));
        assert!(draw(&s, width).contains("@@ -4 +4 @@"));
        find(&mut s, "end_of_patch");
        assert!(draw(&s, width).contains("end_of_patch"));
        assert_eq!(
            copy_payload(&mut s),
            patch.replace("\x1b[32m", "").replace("\x1b[0m", "")
        );
        s.reader_key(key(K::Char('[')));
        assert!(draw(&s, width).contains("│ two"));
        s.reader_key(key(K::Char('[')));
        assert!(draw(&s, width).contains("│ one"));
    }
}

#[test]
fn short_diff_jumps_mark_the_target_without_changing_text_or_search_offsets() {
    let mut s = test_screen();
    let patch = "--- a/one\n+++ b/one\n@@ -98,2 +1001,3 @@ title\n-removed\n+added\n+more\n context\n--- a/two\n+++ b/two\n@@ -7 +4 @@\n-old\n+new";
    s.overlay = Some(Overlay::Diff(DiffView::new("two files", patch)));
    let first = draw(&s, 80);
    for row in [
        "      │ one",
        "      │ @@ -98",
        " 98 │ -removed",
        "1001 │ +added",
        "1002 │ +more",
        "1003 │  context",
        " 7 │ -old",
        " 4 │ +new",
    ] {
        assert!(first.contains(row), "{row:?} missing in {first}");
    }
    s.reader_key(key(K::Char(']')));
    let file = draw(&s, 80);
    assert!(
        file.contains("❯     │ two") && file.contains("file 2/2"),
        "{file}"
    );
    s.reader_key(key(K::Char('}')));
    let block = draw(&s, 80);
    assert!(
        block.contains("❯     │ @@ -7") && block.contains("hunk 2/2"),
        "{block}"
    );
    s.reader_key(key(K::Char('n')));
    assert!(draw(&s, 80).contains("❯@@ -7"));
    s.reader_key(key(K::Char('{')));
    assert!(draw(&s, 80).contains("❯@@ -98"));
    find(&mut s, "context");
    let found = draw(&s, 80);
    assert!(found.contains("match 1/1") && !found.contains("❯@@"));
    assert_eq!(copy_payload(&mut s), patch);
}

#[test]
fn task_diff_folds_only_real_headers_and_reveals_original_matches() {
    let mut s = test_screen();
    let patch = "--- /work/app/src/a file.rs\n+++ /work/app/src/a file.rs\n@@ -7 +9 @@\n--- old\n+++ new\n--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+added\n--- a/old.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-removed\n--- a/from.rs\n+++ b/to.rs\n--- /work/app2/external\n+++ /work/app2/external";
    let mut view = DiffView::for_task(1, 2, patch.to_owned(), false);
    view.reader.set_project_root("/work/app");
    s.overlay = Some(Overlay::Diff(view));
    let rendered = draw(&s, 80);
    assert_eq!(rendered.matches("src/a file.rs").count(), 1, "{rendered}");
    assert!(!rendered.contains("/work/app/src"));
    for row in [
        "7 │ --- old",
        "9 │ +++ new",
        "Added  new.rs",
        "Deleted  old.rs",
        "from.rs -> to.rs",
        "/work/app2/external",
    ] {
        assert!(rendered.contains(row), "{row:?} missing in {rendered}");
    }
    find(&mut s, "/work/app/src");
    let matches = draw(&s, 80);
    assert!(matches.contains("match 1/2") && matches.contains("--- /work/app/src/a file.rs"));
    s.reader_key(key(K::F(3)));
    assert!(draw(&s, 80).contains("match 2/2"));
    find(&mut s, "removed");
    assert!(!draw(&s, 80).contains("/work/app/src"));
    assert_eq!(copy_payload(&mut s), patch);
}

#[test]
fn narrow_diff_keeps_distinct_directories_in_the_header_after_scrolling() {
    let mut s = test_screen();
    let file = |dir: &str| {
        let path = format!(
            r"\\?\D:\repo\{}{dir}\{}shared.rs",
            r"packages\".repeat(5),
            r"src\core\".repeat(6)
        );
        format!(
            "--- {path}\n+++ {path}\n@@ -1,30 +1,30 @@\n{}",
            " same\n".repeat(30)
        )
    };
    let patch = file("client") + &file("server");
    let mut view = DiffView::for_task(5, 1, patch.clone(), false);
    view.reader.set_project_root(r"D:\repo");
    s.overlay = Some(Overlay::Diff(view));
    let full = draw(&s, 160);
    assert!(full.contains("│ packages/packages/"), "{full}");
    let first = draw(&s, 60);
    assert!(
        first.contains("client") && first.contains("shared.rs"),
        "{first}"
    );
    s.reader_key(key(K::Char(']')));
    let second = draw(&s, 60);
    assert!(
        second.contains("server") && !second.contains("client"),
        "{second}"
    );
    s.reader_key(key(K::PageDown));
    let scrolled = draw(&s, 60);
    assert!(
        scrolled.lines().any(|line| line.contains("file 2/2")
            && line.contains("server")
            && line.contains("shared.rs")),
        "{scrolled}"
    );
    assert_eq!(copy_payload(&mut s), patch);
}

#[test]
fn diff_continuations_keep_all_characters_and_their_sign_style() {
    use ratatui::style::Modifier;
    let mut s = test_screen();
    let patch = format!("@@ -1 +1 @@\n-{}\n+{}", "甲".repeat(85), "乙".repeat(85));
    s.overlay = Some(Overlay::Diff(DiffView::new("change", patch)));
    let mono = Theme::for_name(ThemeName::Mono);
    for theme in [
        Theme::default(),
        Theme {
            glyphs: mono.glyphs,
            ..Theme::default()
        },
        mono,
    ] {
        s.theme = theme;
        for width in [60, 80, 120, 160] {
            let mut term = Terminal::new(TestBackend::new(width, 18)).unwrap();
            term.draw(|frame| s.draw(frame)).unwrap();
            for (symbol, color, style) in [
                ("甲", theme.del, Modifier::DIM),
                ("乙", theme.add, Modifier::BOLD),
            ] {
                let mut count = 0;
                for cell in term
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .filter(|cell| cell.symbol() == symbol)
                {
                    if theme.name == ThemeName::Mono {
                        assert!(cell.modifier.contains(style));
                    } else {
                        assert_eq!(cell.fg, color);
                    }
                    count += 1;
                }
                assert_eq!(count, 85, "{width}: {symbol}");
            }
        }
    }
}

#[test]
fn transcript_diagnostic_matches_open_the_actual_error_and_return_to_search() {
    let mut s = test_screen();
    super::snapshots::snap_failure(&mut s);
    s.open_search();
    for ch in "not_found_error".chars() {
        s.search_key(key(K::Char(ch)));
    }
    s.search_key(ctrl('e'));
    let frame = draw(&s, 80);
    assert!(
        frame.contains("Error details")
            && frame.contains("not_found_error")
            && frame.contains("match 1/1"),
        "{frame}"
    );
    s.reader_key(key(K::Esc));
    assert!(matches!(&s.overlay, Some(Overlay::Search(q)) if q.query == "not_found_error"));
}

#[test]
fn nested_code_reader_keeps_the_selected_occurrence_and_highlights_it() {
    use ratatui::style::Modifier;
    let mut s = test_screen();
    s.transcript.push_assistant(format!(
        "```rust\nfirst needle\n{}last needle\n```",
        "// row\n".repeat(80)
    ));
    s.open_transcript_entry(0);
    find(&mut s, "needle");
    s.reader_key(key(K::F(3)));
    s.reader_key(key(K::Char('b')));
    for name in ThemeName::ALL {
        s.theme = Theme::for_name(name);
        for width in [60, 80, 120, 160] {
            let mut term = Terminal::new(TestBackend::new(width, 18)).unwrap();
            term.draw(|frame| s.draw(frame)).unwrap();
            let rows = frame_rows(&term);
            let (y, row) = rows
                .iter()
                .enumerate()
                .find(|(_, row)| row.contains("last needle"))
                .unwrap();
            let x = row[..row.find("needle").unwrap()].width();
            let cell = &term.backend().buffer()[(x as u16, y as u16)];
            assert!(cell.modifier.contains(Modifier::BOLD));
            if name == ThemeName::Mono {
                assert!(cell.modifier.contains(Modifier::REVERSED));
            } else {
                assert_eq!(cell.bg, s.theme.sel_bg);
            }
        }
    }
    s.reader_key(key(K::Esc));
    assert!(draw(&s, 60).contains("match 2/2"));
}

#[test]
fn pending_patch_pages_through_a_wide_line_and_switches_files_without_changing_verdicts() {
    use crate::agent::tui::overlay::{Changeset, ChangesetFile};
    let mut s = test_screen();
    let files = [
        format!("+{}\n+last line", "宽".repeat(600)),
        "+next patch".into(),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, diff)| ChangesetFile {
        path: format!("file-{i}"),
        added: 1,
        removed: 0,
        diff,
        accepted: i == 0,
        ..Default::default()
    })
    .collect();
    s.overlay = Some(Overlay::Changeset(Changeset::new(files, Some(3))));
    assert!(!draw(&s, 60).contains("last line"));
    for _ in 0..4 {
        let Some(Overlay::Changeset(panel)) = &mut s.overlay else {
            unreachable!()
        };
        panel.page(1);
        if draw(&s, 60).contains("last line") {
            break;
        }
    }
    assert!(draw(&s, 60).contains("last line"));
    let Some(Overlay::Changeset(panel)) = &mut s.overlay else {
        unreachable!()
    };
    panel.move_cursor(1);
    assert_eq!(panel.tally(), (1, 1));
    assert!(draw(&s, 60).contains("next patch"));
}

#[test]
fn report_pages_keep_the_same_source_text_during_reflow() {
    let mut s = test_screen();
    let text: String = (0..80)
        .map(|i| format!("section {i:02} {}\nmarker {i:02}\n", "界".repeat(300)))
        .collect();
    s.report("Long report", text.clone());
    draw(&s, 60);
    s.reader_key(key(K::PageDown));
    let before = draw(&s, 60);
    let marker = before
        .lines()
        .find_map(|line| line.split_once("marker ").map(|(_, suffix)| &suffix[..2]))
        .unwrap();
    for width in [80, 120, 160, 60] {
        let frame = draw(&s, width);
        assert!(frame.contains(&format!("marker {marker}")), "{frame}");
        assert_eq!(copy_payload(&mut s), text);
    }
    s.reader_key(key(K::PageUp));
    let first = draw(&s, 60);
    assert!(first.contains("section 00"), "{first}");
}

#[test]
fn task_actions_and_session_filter_survive_reader_input() {
    let mut s = test_screen();
    s.begin_task(&format!("{}\nfinal goal line", "task text\n".repeat(80)));
    s.show_task_result(TaskStatus::Cancelled, None);
    s.busy = false;
    s.open_task_receipt(None);
    let before = draw(&s, 60);
    assert!(!before.contains("final goal line"));
    find(&mut s, "final goal");
    let after = draw(&s, 60);
    assert!(
        after.contains("final goal line") && after.contains("Run this task again"),
        "{after}"
    );
    let facts = copy_payload(&mut s);
    assert!(facts.contains("final goal line") && !facts.contains("Run this task again"));
    s.reader_key(key(K::Esc));
    let mut browser = Sessions::sample();
    browser.handle_browser_key(key(K::F(3)));
    s.overlay = Some(Overlay::Sessions(browser));
    assert!(draw(&s, 60).contains("match 1/1"));
    find(&mut s, "backup model");
    assert!(draw(&s, 80).contains("match 1/1"));
    assert!(copy_payload(&mut s).contains("backup model"));
    s.reader_key(key(K::Esc));
    assert!(
        matches!(&s.overlay, Some(Overlay::Sessions(browser)) if browser.expanded.is_none() && browser.filter == "timeout" && browser.cursor == 0)
    );
}

#[test]
fn empty_find_browses_prompts_and_only_enter_moves_the_transcript() {
    let mut s = test_screen();
    s.transcript.push_user("initial question");
    s.transcript.push_assistant("one reply");
    s.transcript.push_user("next question");
    s.transcript.push_assistant("more words\n".repeat(40));
    s.input.set_text("draft 草稿".into());
    draw(&s, 60);
    s.open_search();
    let outline = draw(&s, 60);
    assert!(outline.contains("Recent prompts"));
    let Overlay::Search(q) = s.overlay.as_ref().unwrap() else {
        panic!()
    };
    assert_eq!(q.hits.len(), 2);
    assert_eq!(q.hits[0].preview, "next question");
    let top = s.overlay_hit.get().unwrap().area.y;
    s.search_key(key(K::Char('z')));
    s.search_key(key(K::Enter));
    assert!(draw(&s, 60).contains("No matches"));
    assert_eq!(s.overlay_hit.get().unwrap().area.y, top);
    s.search_key(ctrl('u'));
    s.search_key(key(K::Down));
    s.search_key(ctrl('e'));
    assert!(draw(&s, 60).contains("initial question"));
    s.reader_key(key(K::Esc));
    assert!(matches!(&s.overlay,Some(Overlay::Search(q)) if q.cursor==1));
    assert!(s.reading.get().is_none());
    s.search_key(key(K::Enter));
    assert_eq!(s.selected_hit(), Some(0));
    assert_eq!(s.input.text, "draft 草稿");
    let mut term = Terminal::new(TestBackend::new(60, 18)).unwrap();
    term.draw(|frame| s.draw(frame)).unwrap();
    let y = frame_rows(&term)
        .iter()
        .position(|r| r.contains("initial question"))
        .unwrap() as u16;
    assert_eq!(term.backend().buffer()[(4, y)].bg, s.theme.sel_bg);
}

#[test]
fn folded_turn_expands_only_on_click_enter_or_committed_search() {
    use crate::agent::tui::runtime::handle_browse;
    use ratatui::layout::Position;
    let mut s = test_screen();
    let raw = format!(
        "{}\n\nsearch-token\n\n{}",
        "intro ".repeat(350),
        "end ".repeat(250)
    );
    s.transcript.push_user("first question");
    s.transcript.push_assistant(&raw);
    s.transcript.push_user("second question");
    s.transcript.push_assistant("answer two");
    s.browse.set(true);
    s.focus.set(Some(1));
    s.toggle_turn(1);
    let folded = draw(&s, 80);
    assert_eq!(s.focus.get(), Some(0));
    let y = folded
        .lines()
        .position(|r| r.contains("first question") && r.contains("Expand"))
        .unwrap();
    s.click_transcript(Position::new(s.body_area.get().x + 3, y as u16), M::NONE);
    assert!(draw(&s, 80).contains("intro"));
    s.toggle_turn(0);
    handle_browse(&mut s, &key(K::Enter));
    assert!(draw(&s, 80).contains("intro"));
    s.toggle_turn(0);
    s.open_search();
    for ch in "search-token".chars() {
        s.search_key(key(K::Char(ch)));
    }
    assert!(s.transcript.turn_folded(1));
    s.search_key(ctrl('e'));
    assert_eq!(copy_payload(&mut s), raw);
    s.reader_key(key(K::Esc));
    assert!(s.transcript.turn_folded(1));
    s.search_key(key(K::Enter));
    assert_eq!(s.selected_hit(), Some(1));
    assert_eq!(s.focus.get(), Some(1));
    assert!(!s.transcript.turn_folded(1));
    assert!(draw(&s, 80).contains("search-token"));
    handle_browse(&mut s, &key(K::Char('a')));
    draw(&s, 80);
    handle_browse(&mut s, &key(K::Char('e')));
    let answer = draw(&s, 80);
    assert!(
        answer.contains("intro") && !answer.contains("search-token"),
        "{answer}"
    );
    s.reader_key(key(K::Esc));
    s.repeat_search(false);
    assert!(draw(&s, 80).contains("search-token"));
}

#[test]
fn long_questions_fold_per_entry_without_changing_replay_or_copy() {
    let mut s = test_screen();
    let short = "这段日志是什么意思？\n\n> Sync failed\nretry_count=3\nlast_error=timeout";
    let log = format!("{short}\n    **plain**\n    hidden line");
    let t = &mut s.transcript;
    t.push_user(short);
    t.push_user(&log);
    t.push_assistant("reply");
    t.push_user(&log);
    t.push_user("界".repeat(599));
    t.push_user("界".repeat(600));
    assert_eq!(t.question_fold(0), None);
    assert_eq!(t.question_fold(1), Some((true, 7)));
    assert_eq!(t.question_fold(4), None);
    assert_eq!(t.question_fold(5), Some((true, 1)));
    assert!(!t.toggle_question(0));
    assert!(!t.toggle_question(2));
    assert_eq!(t.step_focus(None, 1), Some(1));
    assert_eq!(t.step_focus(Some(1), 1), Some(3));
    assert_eq!(t.turn_target(1, -1), Some(0));
    assert!(t.toggle_question(1));
    for width in [80, 120, 44, 80] {
        let rows = t.rendered(Theme::default(), width);
        let question = |index: usize| {
            rows.lines
                .iter()
                .zip(&rows.owner)
                .filter(|(_, i)| **i == index)
                .map(|(row, _)| row.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let first = question(1);
        assert!(first.contains("> Sync failed") && first.contains("    **plain**"));
        assert!(first.contains("hidden line") && first.contains("7 lines · Collapse"));
        assert!(question(3).contains("7 lines · Expand"));
        assert!(!question(3).contains("hidden line"));
        assert!(question(5).contains("1 line · Expand"));
    }
    assert_eq!(t.search("hidden line").len(), 2);
    assert_eq!(t.question_fold(3), Some((true, 7)));
    assert_eq!(t.chat_turns().nth(3).unwrap().2, log);
    assert_eq!(t.prompt_at(3), Some(log.as_str()));
    assert_eq!(t.entry_text(3).as_deref(), Some(log.as_str()));
}

#[test]
fn long_question_click_keys_and_search_keep_the_view_on_the_chosen_entry() {
    use crate::agent::tui::runtime::{handle_browse, handle_work_area_escape};
    use ratatui::layout::Position;

    let mut s = test_screen();
    let log = format!(
        "inspect this log\n\n> Sync failed\n{}    LAST_TIMEOUT",
        "    raw event\n".repeat(32)
    );
    s.transcript.push_user("short");
    s.transcript.push_assistant("ok");
    s.transcript.push_user(&log);
    s.transcript.push_assistant("done");
    s.input.set_text("preserve draft".into());
    let preview = draw(&s, 80);
    let top = |text: &str| {
        text.lines()
            .position(|row| row.contains("inspect this log"))
            .unwrap()
    };
    let y = top(&preview);
    let position = Position::new(s.body_area.get().x + 4, y as u16);
    assert!(
        preview.contains("36 lines · Expand") && !preview.contains("Sync failed"),
        "{preview}"
    );
    s.click_transcript(position, M::NONE);
    let open = draw(&s, 80);
    assert!(open.contains("> Sync failed"), "{open}");
    assert_eq!(top(&open), y);
    s.click_transcript(position, M::CONTROL);
    assert!(draw(&s, 80).contains("Question"));
    assert_eq!(copy_payload(&mut s), log);
    s.reader_key(key(K::Esc));
    draw(&s, 80);
    handle_work_area_escape(&mut s, None);
    assert_eq!(s.focus.get(), Some(2));
    handle_browse(&mut s, &key(K::Enter));
    assert!(draw(&s, 80).contains("36 lines · Expand"));
    handle_browse(&mut s, &key(K::Char('e')));
    assert_eq!(copy_payload(&mut s), log);
    s.reader_key(key(K::Esc));
    s.open_search();
    for ch in "LAST_TIMEOUT".chars() {
        s.search_key(key(K::Char(ch)));
    }
    assert_eq!(s.transcript.question_fold(2), Some((true, 36)));
    s.search_key(key(K::Enter));
    assert_eq!(s.transcript.question_fold(2), Some((false, 36)));
    assert!(draw(&s, 80).contains("LAST_TIMEOUT"));
    handle_browse(&mut s, &key(K::Char(' ')));
    assert!(draw(&s, 80).contains("36 lines · Expand"));
    assert_eq!(s.input.text, "preserve draft");
}

#[test]
fn finding_a_folded_read_reveals_the_exact_file_only_after_navigation() {
    let mut s = test_screen();
    for i in 0..6 {
        let id = i.to_string();
        s.transcript
            .start_tool(&id, "read_file", format!("file-{i}.rs"));
        s.transcript
            .finish_tool(&id, "read_file", false, format!("body-{i}"), None, 1);
    }
    for i in [3, 0] {
        s.open_search();
        for ch in format!("file-{i}.rs").chars() {
            s.search_key(key(K::Char(ch)));
        }
        assert_eq!(s.transcript.visible_owner(3), 0);
        s.search_key(key(K::Enter));
        assert_eq!(s.selected_hit(), Some(i));
        assert_eq!(s.transcript.visible_owner(3), 3);
        assert!(draw(&s, 80).contains(&format!("file-{i}.rs")));
        assert!(s.transcript.toggle_group(i));
        s.search = Default::default();
    }
}

#[test]
fn find_keeps_the_match_visible_after_wide_text_and_inside_paths() {
    let mut s = test_screen();
    s.transcript
        .push_assistant(format!("{}src/文件/Needle.rs", "示例/".repeat(100)));
    s.open_search();
    for ch in "needle".chars() {
        s.search_key(key(K::Char(ch)));
    }
    for width in [26, 36, 60, 80] {
        let mut term = Terminal::new(TestBackend::new(width, 18)).unwrap();
        term.draw(|frame| s.draw(frame)).unwrap();
        let y = s.overlay_hit.get().unwrap().area.y;
        let row = &frame_rows(&term)[usize::from(y)];
        let start = row.find("Needle").unwrap_or_else(|| panic!("{row}"));
        let x = row[..start].width() as u16;
        assert!(term.backend().buffer()[(x, y)]
            .modifier
            .contains(ratatui::style::Modifier::UNDERLINED));
    }
}

#[test]
fn clicking_diff_actions_and_switching_layouts_preserves_source_search_and_draft() {
    use ratatui::crossterm::event::Event;
    let mut s = test_screen();
    s.input.insert_str("do not send");
    let patch = format!("--- a/one\n+++ b/one\n@@ -1 +1 @@\n-old code\n+new code\n{}--- a/two\n+++ b/two\n@@ -54 +54 @@\n-{}\n+{}\n+review_target\n{}",
        " earlier\n".repeat(50), "旧".repeat(200), "新".repeat(480), " later\n".repeat(50));
    s.overlay = Some(Overlay::Diff(DiffView::new("pair", patch.clone())));
    assert!(s.menu_key(key(K::F(1))));
    let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
    let mut click = |screen: &mut Screen, label, wanted| {
        term.draw(|f| screen.draw(f)).unwrap();
        let event = screen.shortcut_event(super::screen::click_label(&term, label));
        assert_eq!(event, Event::Key(wanted));
        assert!(screen.reader_key(wanted));
    };
    click(&mut s, "] file", key(K::Char(']')));
    assert!(draw(&s, 140).contains("file 2/2"));
    click(&mut s, "[/] file", key(K::Char('[')));
    assert!(draw(&s, 140).contains("file 1/2"));
    click(&mut s, "n numbers", key(K::Char('n')));
    assert!(!draw(&s, 140).contains(" 1 │"));
    click(&mut s, "Ctrl+F find", ctrl('f'));
    s.overlay
        .as_mut()
        .unwrap()
        .reader_mut()
        .unwrap()
        .paste("review_target");
    s.reader_key(key(K::Enter));
    for w in [140, 139, 60, 210, 80, 140] {
        let text = draw(&s, w);
        assert_eq!(
            text.contains("Before") && text.contains("After"),
            w >= 140,
            "{text}"
        );
        assert!(
            text.contains("review_target") && text.contains("match 1/1"),
            "{text}"
        );
        assert_eq!(copy_payload(&mut s), patch);
    }
    assert_eq!(s.input.text, "do not send");
}
