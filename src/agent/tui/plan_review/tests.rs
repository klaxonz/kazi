use super::compare::Change;
use super::*;
use crate::agent::tui::{tests::frame_rows, Theme};
use ratatui::{backend::TestBackend, Terminal};
use unicode_width::UnicodeWidthStr;

fn steps(list: &[&str]) -> Vec<Step> {
    list.iter()
        .map(|s| (s.to_string(), "pending".to_string()))
        .collect()
}
fn proposal() -> Book {
    let mut book = Book {
        active: true,
        authority: "review".into(),
        requirements: vec!["提示用户手动重试".into(), "只在有网络时显示重试按钮".into()],
        ..Book::default()
    };
    book.record(&steps(&["检查配置", "修改超时和重试次数", "运行测试"]));
    book
}
fn revised(book: &mut Book) {
    book.revising = true;
    book.record(&steps(&[
        "检查配置",
        "核对网络状态",
        "修改超时，重试次数不变",
    ]));
}

fn press(panel: &mut Panel, book: &mut Book, key: KeyCode) -> Action {
    panel.key(KeyEvent::new(key, KeyModifiers::NONE), book)
}

fn screen(panel: &Panel, book: &Book, size: (u16, u16)) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
    terminal
        .draw(|f| panel.draw(f, f.area(), Theme::default(), book))
        .unwrap();
    frame_rows(&terminal)
}

#[test]
fn edit_insert_and_remove_are_independent_and_old_notes_remain_at_their_source() {
    let mut book = proposal();
    let mut panel = Panel::new(&book);
    press(&mut panel, &mut book, KeyCode::Down);
    press(&mut panel, &mut book, KeyCode::Char('c'));
    panel.paste("只改超时，重试次数保持不变");
    assert_eq!(
        press(&mut panel, &mut book, KeyCode::Enter),
        Action::Changed
    );
    press(&mut panel, &mut book, KeyCode::Char('g'));
    panel.paste("保留已有测试");
    press(&mut panel, &mut book, KeyCode::Enter);
    assert_eq!(
        press(&mut panel, &mut book, KeyCode::Char('r')),
        Action::None
    );
    let Action::Revise { version, prompt } = press(&mut panel, &mut book, KeyCode::Enter) else {
        panic!()
    };
    assert_eq!(version, 1);
    for phrase in [
        "Revise plan v1",
        "修改超时和重试次数",
        "v1 step 2 · 只改超时",
        "保留已有测试",
        "提示用户手动重试",
        "只在有网络时显示重试按钮",
    ] {
        assert!(prompt.contains(phrase), "{prompt}");
    }
    revised(&mut book);
    let mut book: Book = serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
    assert_eq!(book.latest(), 2);
    assert!(book.version(2).unwrap().notes.is_empty());
    assert_eq!(book.version(1).unwrap().notes[0].selection, Some((1, 1)));
    let mut panel = Panel::new(&book);
    assert_eq!(
        panel.diff.changes,
        [Change::Same, Change::Added, Change::Changed(1)]
    );
    assert_eq!(panel.diff.removed, [2]);
    for size in [(80, 24), (120, 34)] {
        let text = screen(&panel, &book, size).join("\n");
        for label in [
            "Plan review · v2",
            "Added  核对网络状态",
            "Changed  修改超时，重试次数不变",
            "Removed  v1 step 3 · 运行测试",
            "v1 step 2 · 修改超时和重试次数",
            "v1 step 2 · 只改超时",
            "Previous feedback",
            "只在有网络时显示重试按钮",
        ] {
            assert!(text.contains(label), "{label}:\n{text}");
        }
    }
    press(&mut panel, &mut book, KeyCode::Char('['));
    assert!(screen(&panel, &book, (80, 24))
        .join("\n")
        .contains("Historical version"));
    press(&mut panel, &mut book, KeyCode::Char('a'));
    assert_eq!(press(&mut panel, &mut book, KeyCode::Enter), Action::None);
    press(&mut panel, &mut book, KeyCode::Char(']'));
    press(&mut panel, &mut book, KeyCode::Char('a'));
    let Action::Approve { version, prompt } = press(&mut panel, &mut book, KeyCode::Enter) else {
        panic!()
    };
    assert_eq!(version, 2);
    assert!(prompt.starts_with("Approved plan v2"));
    assert!(prompt.contains("只在有网络时显示重试按钮"));
    assert!(!prompt.contains("v1 step 2"));
    assert!(!prompt.contains("修改超时和重试次数"));
    assert_eq!(press(&mut panel, &mut book, KeyCode::Enter), Action::None);
}

#[test]
fn complete_replacement_between_unchanged_steps_is_a_change() {
    let mut book = proposal();
    book.record(&steps(&["检查配置", "调整策略", "运行测试"]));
    let panel = Panel::new(&book);
    assert_eq!(
        panel.diff.changes,
        [Change::Same, Change::Changed(1), Change::Same]
    );
    assert!(panel.diff.removed.is_empty());
}

#[test]
fn progress_does_not_invalidate_approval_but_changed_requirements_or_revision_do() {
    let mut book = proposal();
    book.approved = Some(1);
    let mut tasks = book.steps();
    tasks[1].1 = "completed".into();
    assert!(book.matches(1, &tasks));
    assert_eq!(book.record(&tasks), 1);
    assert_eq!(book.approved, Some(1));
    assert_eq!(book.steps(), tasks);
    book.requirements.push("新增要求".into());
    assert!(!book.matches(1, &tasks));
    assert_eq!(book.record(&tasks), 2);
    assert_eq!(book.approved, None);
    assert!(!book.matches(1, &tasks));
    book.revising = true;
    assert_eq!(book.record(&tasks), 3);
    assert!(!book.matches(2, &tasks));
}

#[test]
fn pending_confirmation_can_never_be_replayed_on_another_version_or_authority() {
    for change in 0..7 {
        let mut book = proposal();
        let mut panel = Panel::new(&book);
        press(&mut panel, &mut book, KeyCode::Char('a'));
        match change {
            0 => revised(&mut book),
            1 => book.authority = "auto".into(),
            2 => book.active = false,
            3 => book.requirements.clear(),
            4 => panel.paste("confirm"),
            5 => {
                press(&mut panel, &mut book, KeyCode::Char('x'));
            }
            _ => {
                press(&mut panel, &mut book, KeyCode::Esc);
            }
        }
        assert_eq!(press(&mut panel, &mut book, KeyCode::Enter), Action::None);
        assert_eq!(book.approved, None);
    }
}

#[test]
fn range_comments_persist_and_only_edit_the_exact_range() {
    let mut book = proposal();
    let mut panel = Panel::new(&book);
    press(&mut panel, &mut book, KeyCode::Char('3'));
    panel.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT), &mut book);
    press(&mut panel, &mut book, KeyCode::Char('c'));
    panel.paste("range\nnote");
    assert_eq!(
        press(&mut panel, &mut book, KeyCode::Enter),
        Action::Changed
    );
    assert!(book
        .prompt(1, false)
        .unwrap()
        .contains("v1 steps 2-3 · range\nnote"));
    press(&mut panel, &mut book, KeyCode::Char('c'));
    panel.paste("discard this");
    press(&mut panel, &mut book, KeyCode::Esc);
    assert_eq!(book.version(1).unwrap().notes[0].text, "range\nnote");
    assert_eq!(press(&mut panel, &mut book, KeyCode::Esc), Action::Close);
    assert_eq!(book.approved, None);
}

#[test]
fn visible_mouse_buttons_select_save_compare_and_request_confirmation() {
    for size in [(80, 24), (120, 34)] {
        let mut book = proposal();
        let mut panel = Panel::new(&book);
        let click = |panel: &mut Panel, book: &mut Book, label: &str| {
            let lines = screen(panel, book, size);
            let (i, row) = lines
                .iter()
                .enumerate()
                .find(|(_, s)| s.contains(label))
                .unwrap();
            let col = row[..row.find(label).unwrap()].width() as u16;
            panel.mouse(
                MouseEvent {
                    column: col,
                    row: i as u16,
                    modifiers: KeyModifiers::NONE,
                    kind: MouseEventKind::Down(MouseButton::Left),
                },
                book,
            )
        };
        click(&mut panel, &mut book, "修改超时");
        click(&mut panel, &mut book, "Comment");
        panel.paste("只改超时");
        assert_eq!(click(&mut panel, &mut book, "Save"), Action::Changed);
        assert_eq!(book.version(1).unwrap().notes[0].selection, Some((1, 1)));
        click(&mut panel, &mut book, "Revise");
        assert!(matches!(
            click(&mut panel, &mut book, "Confirm"),
            Action::Revise { version: 1, .. }
        ));
        revised(&mut book);
        let mut panel = Panel::new(&book);
        click(&mut panel, &mut book, "[ Previous");
        assert_eq!(panel.version, 1);
        click(&mut panel, &mut book, "] Next");
        assert_eq!(panel.version, 2);
        assert_eq!(
            click(&mut panel, &mut book, "Approve & start"),
            Action::None
        );
        assert!(matches!(
            click(&mut panel, &mut book, "Confirm"),
            Action::Approve { version: 2, .. }
        ));
    }
}

#[test]
fn long_steps_requirements_and_pasted_notes_remain_readable_after_resize() {
    let mut book = proposal();
    book.record(&steps(&[&"配置说明".repeat(480), "last step"]));
    let mut panel = Panel::new(&book);
    screen(&panel, &book, (120, 34));
    press(&mut panel, &mut book, KeyCode::End);
    assert!(screen(&panel, &book, (80, 24))
        .join("\n")
        .contains("last step"));
    press(&mut panel, &mut book, KeyCode::Char('c'));
    panel.paste(&format!("{}end of note", "多行说明\n".repeat(100)));
    assert!(screen(&panel, &book, (80, 24))
        .join("\n")
        .contains("end of note"));
    press(&mut panel, &mut book, KeyCode::Enter);
    screen(&panel, &book, (80, 24));
    panel.scroll(isize::MAX);
    assert!(screen(&panel, &book, (80, 24))
        .join("\n")
        .contains("只在有网络时显示重试按钮"));
}
