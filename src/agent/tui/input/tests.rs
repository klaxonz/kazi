use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use unicode_width::UnicodeWidthStr;

use super::{accepted_char, Input};

#[test]
fn only_direct_requests_offer_to_remember() {
    for (text, expected) in [
        ("请记住：使用配色", Some("使用配色")),
        ("Please remember concise answers", Some("concise answers")),
        ("记住了吗？", None),
        ("记住 @notes.md", None),
        ("如何记住这个规则", None),
        ("Remember ", None),
        ("remember abc\nnext", None),
    ] {
        let mut input = Input::default();
        text.chars().for_each(|c| input.insert(c));
        assert_eq!(input.remember_request(), expected);
        input.clear();
        input.paste(text);
        assert_eq!(input.remember_request(), None);
        input.set_text(text.to_string());
        assert_eq!(input.remember_request(), None);
    }
}

#[test]
fn draft_wraps_only_when_it_exceeds_available_columns() {
    let mut input = Input::default();
    input.insert_str("检查 the tests");
    let (rows, caret_row, caret_column) = input.visual_rows(14);
    assert_eq!(rows, ["检查 the tests"]);
    assert_eq!((caret_row, caret_column), (0, 14));

    input.insert_str(" now");
    let (rows, caret_row, caret_column) = input.visual_rows(14);
    assert_eq!(rows, ["检查 the tests", "now"]);
    assert_eq!((caret_row, caret_column), (1, 3));
}

#[test]
fn input_editing_moves_the_caret() {
    let mut i = Input::default();
    i.insert_str("hello world");
    assert_eq!(i.cursor, 11);
    i.left();
    i.left();
    i.backspace();
    assert_eq!(i.text, "hello wold");
    i.home();
    i.delete();
    assert_eq!(i.text, "ello wold");
    i.end();
    i.kill_to_start();
    assert_eq!(i.text, "");
    assert_eq!(i.cursor, 0);
}

#[test]
fn input_history_roundtrip_keeps_the_draft() {
    let mut i = Input::default();
    i.insert_str("first");
    assert_eq!(i.submit().as_deref(), Some("first"));
    i.remember("first");
    i.insert_str("draft");
    i.history_prev();
    assert_eq!(i.text, "first");
    i.history_prev(); // already at the oldest
    assert_eq!(i.text, "first");
    i.history_next();
    assert_eq!(i.text, "draft");
}

#[test]
fn multiline_input_navigates_and_counts_lines() {
    let mut i = Input::default();
    i.insert_str("one\ntwo\nthree");
    assert_eq!(i.line_count(), 3);
    let (rows, caret_row, caret_col) = i.visual_rows(40);
    assert_eq!(rows, vec!["one", "two", "three"]);
    assert_eq!((caret_row, caret_col), (2, 5));
    i.vertical(true, 40, true);
    let (_, caret_row, caret_col) = i.visual_rows(40);
    assert_eq!((caret_row, caret_col), (1, 3));
    i.home_line();
    let (_, _, caret_col) = i.visual_rows(40);
    assert_eq!(caret_col, 0);
    i.end_line();
    let (_, _, caret_col) = i.visual_rows(40);
    assert_eq!(caret_col, 3);
    i.submit();
    assert_eq!(i.line_count(), 1);
}

#[test]
fn long_input_soft_wraps_and_keeps_the_caret_visible() {
    let mut i = Input::default();
    i.insert_str(&"word ".repeat(30));
    let (rows, caret_row, caret_col) = i.visual_rows(20);
    assert!(rows.len() > 5, "rows: {rows:?}");
    for row in &rows {
        assert!(UnicodeWidthStr::width(row.as_str()) <= 20, "{row:?}");
    }
    assert_eq!(caret_row, rows.len() - 1);
    assert!(caret_col <= 20);

    // CJK counts by display width, not char count
    let mut cjk = Input::default();
    cjk.insert_str(&"中文字符".repeat(20));
    let (rows, caret_row, _) = cjk.visual_rows(20);
    assert!(rows.len() > 1);
    for row in &rows {
        assert!(UnicodeWidthStr::width(row.as_str()) <= 20, "{row:?}");
    }
    assert_eq!(caret_row, rows.len() - 1);
}

#[test]
fn modifier_combos_are_not_text() {
    assert_eq!(
        accepted_char(&KeyCode::Char('a'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(
        accepted_char(
            &KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        ),
        Some('@'),
        "AltGr must keep typing"
    );
    assert_eq!(accepted_char(&KeyCode::Enter, KeyModifiers::NONE), None);
}

#[test]
fn paste_keeps_line_breaks() {
    let mut i = Input::default();
    i.insert_str("a\r\nb\rc");
    assert_eq!(i.text, "a\nb\nc");
}

#[test]
fn input_undo_redo_and_word_motion() {
    let mut i = Input::default();
    i.insert_str("one two three");
    i.break_group();
    i.insert('!');
    assert_eq!(i.text, "one two three!");
    assert!(i.undo());
    assert_eq!(i.text, "one two three");
    assert!(i.undo());
    assert_eq!(i.text, "");
    assert!(!i.undo());
    assert!(i.redo());
    assert_eq!(i.text, "one two three");
    assert!(i.redo());
    assert_eq!(i.text, "one two three!");

    // word-wise motions land on word starts, not whitespace
    i.end();
    i.word_left();
    assert_eq!(i.cursor, 8, "start of `three`");
    i.word_left();
    assert_eq!(i.cursor, 4, "start of `two`");
    i.word_right();
    assert_eq!(i.cursor, 8, "start of the next word (`three`)");
    i.word_right();
    assert_eq!(i.cursor, 14, "end of the buffer");

    // forward word deletion keeps the word before the caret
    i.end();
    i.word_left();
    i.delete_word_forward();
    assert_eq!(i.text, "one two !");
    i.home();
    i.delete_word_forward();
    assert_eq!(i.text, " two !");
}

#[test]
fn click_position_maps_back_to_a_char_index() {
    let mut i = Input::default();
    i.insert_str("hello world");
    assert_eq!(i.caret_at_visual(0, 0, 5), Some(0));
    assert_eq!(i.caret_at_visual(0, 3, 5), Some(3));
    assert_eq!(i.caret_at_visual(0, 99, 5), Some(5), "past the row end");
    assert_eq!(
        i.caret_at_visual(1, 0, 5),
        Some(6),
        "second row starts at `world`"
    );
    assert_eq!(i.caret_at_visual(1, 2, 5), Some(8));
    assert_eq!(i.caret_at_visual(9, 0, 5), None);

    // multi-line: row indices continue across the newline
    let mut m = Input::default();
    m.insert_str("ab\ncd");
    assert_eq!(m.caret_at_visual(1, 0, 10), Some(3));
    assert_eq!(m.caret_at_visual(1, 2, 10), Some(5));
}

#[test]
fn history_preview_is_reversible_with_exact_cursor_and_undo() {
    let mut i = Input::with_history(vec!["first".into(), "one\ntwo".into()]);
    i.insert_str("原稿");
    i.left();
    i.insert('X');
    i.vertical(true, 20, true);
    assert_eq!(i.text, "one\ntwo");
    assert_eq!(i.saved_draft(), ("原X稿", 2));
    i.vertical(true, 20, true);
    assert_eq!(i.cursor, 3);
    i.vertical(true, 20, true);
    assert_eq!(i.text, "first");
    i.vertical(false, 20, true);
    i.vertical(false, 20, true);
    assert_eq!((i.text.as_str(), i.cursor), ("原X稿", 2));
    i.history_prev();
    i.left();
    assert!(i.cancel_history());
    assert_eq!(i.cursor, 2);
    assert!(i.undo());
    assert_eq!(i.text, "原稿");
    i.history_prev();
    i.insert('!');
    assert_eq!(i.saved_draft(), ("one\ntwo!", 8));
    assert!(i.undo() && i.undo());
    assert_eq!(i.saved_draft(), ("原稿", 1));
}

#[test]
fn vertical_motion_uses_rendered_cells_preserves_goal_and_reflows() {
    let mut i = Input::with_history(vec!["older".into()]);
    i.insert_str("中文12345678");
    i.vertical(true, 6, true);
    assert_eq!(i.visual_rows(6).1, 0);
    assert_eq!(i.cursor, 3); // last available caret before the hard wrap
    i.vertical(false, 6, true);
    assert_eq!(i.cursor, 10);
    i.vertical(true, 8, true);
    assert_eq!(i.cursor, 2);
    i.set_text("abcdef\n短\n中文ab".into());
    i.vertical(true, 20, true);
    assert_eq!(i.cursor, 8);
    i.vertical(true, 20, true);
    assert_eq!(i.cursor, 6);
    i.vertical(true, 20, false);
    assert!(!i.previewing());
    i.vertical(false, 20, true);
    i.vertical(false, 20, true);
    assert_eq!(i.cursor, i.chars_len());
}

#[test]
fn paste_is_a_single_edit_and_submission_preserves_the_payload() {
    for sep in ["\n", "\r\n", "\r"] {
        for tail in ["", sep] {
            let mut i = Input::default();
            i.insert('a');
            i.insert('b');
            i.left();
            i.insert_str(&format!("\t中{sep}{sep}  xyz{tail}"));
            let text = format!("a\t中\n\n  xyz{}b", if tail.is_empty() { "" } else { "\n" });
            assert_eq!(i.text, text);
            assert_eq!(i.cursor, i.chars_len() - 1);
            assert_eq!(i.visual_rows(40).0[0], "a    中");
            assert_eq!(i.caret_at_visual(0, 5, 40), Some(2));
            assert!(i.undo());
            assert_eq!(i.saved_draft(), ("ab", 1));
            assert!(i.redo());
            assert_eq!(i.submit().unwrap(), text);
            i.insert('!');
            i.insert_str("\t  ");
            i.insert('?');
            assert!(i.undo() && i.undo());
            assert_eq!(i.text, "!");
        }
    }
    for text in ["/tmp/example.txt\n\t code  \n", "/exit\n", "  message  "] {
        let mut i = Input::default();
        i.insert_str(text);
        assert!(!i.is_command());
        assert_eq!(i.submit().as_deref(), Some(text));
        i.history_prev();
        assert!(i.text.is_empty(), "submission alone is not execution");
    }
}

#[test]
fn logical_line_edges_and_buffer_kill_break_edit_groups() {
    let mut i = Input::default();
    i.insert_str("a\nb");
    i.insert('c');
    i.home_line();
    i.insert('X');
    assert!(i.undo());
    assert_eq!(i.saved_draft(), ("a\nbc", 2));
    i.end_line();
    i.kill_to_start();
    assert_eq!(i.text, "");
    assert!(i.undo());
    i.vertical(true, 20, true);
    i.insert('!');
    i.vertical(false, 20, true);
    i.insert('?');
    assert!(i.undo());
    assert_eq!(i.text, "a!\nbc");
}

#[test]
fn folded_paste_is_only_a_view_and_deletes_in_one_undo_step() {
    let block = "第一行\n\t中\n\nthree\nfour\nfive\nsix";
    let mut input = Input::default();
    input.insert_str("ab");
    input.left();
    input.paste(block);
    let raw = format!("a{block}b");
    assert_eq!(input.saved_draft(), (raw.as_str(), raw.chars().count() - 1));
    let (rows, _, _) = input.visual_rows(60);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].starts_with("a[Paste") && rows[0].ends_with("chars]b"));
    input.insert('!');
    input.backspace();
    input.backspace();
    assert_eq!(input.text, "ab");
    assert!(input.undo());
    assert_eq!(input.text, raw);
    assert_eq!(input.folded(), Some(true));
    input.toggle_expanded();
    assert_eq!(input.visual_rows(40).0.len(), 7);
    assert!(input.toggle_fold());
    input.home();
    input.insert('字');
    input.right();
    input.delete();
    assert_eq!(input.text, "字ab");
    assert!(input.undo());
    input.left();
    input.right();
    input.right();
    assert_eq!(input.folded(), Some(false));
    input.insert('X');
    assert_eq!(input.folded(), None);
    assert_eq!(
        input.submit().unwrap(),
        format!("字a第X{}b", &block["第".len()..])
    );
}

#[test]
fn a_stash_keeps_both_edit_stacks_and_one_shared_history() {
    let mut i = Input::default();
    i.insert_str("first");
    i.left();
    i.insert('1');
    i.swap_draft().unwrap();
    assert_eq!(i.stashed_draft(), Some(("firs1t", 5)));
    i.insert_str("second");
    i.swap_draft().unwrap();
    assert_eq!(i.cursor, 5);
    assert!(i.undo());
    assert_eq!(i.text, "first");
    i.swap_draft().unwrap();
    assert_eq!(i.submit().as_deref(), Some("second"));
    i.remember("second");
    i.history_prev();
    assert_eq!(i.stashed_draft(), Some(("first", 4)));
    assert!(i.swap_draft().is_err());
    i.insert('!');
    assert_eq!(i.stashed_draft(), Some(("first", 4)));
    assert_eq!(i.submit().as_deref(), Some("second!"));
    i.swap_draft().unwrap();
    assert_eq!(i.saved_draft(), ("first", 4));
    assert!(i.redo());
    assert_eq!(i.text, "firs1t");
    i.history_prev();
    assert_eq!(i.text, "second");
}
