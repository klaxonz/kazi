use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use unicode_width::UnicodeWidthStr;

use super::{accepted_char, Input};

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
    i.up();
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
