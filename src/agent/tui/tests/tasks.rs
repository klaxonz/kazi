use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Position;
use ratatui::Terminal;

use super::{frame_rows, snapshots::snap_tasks, test_screen, Screen};
use crate::agent::tui::overlay::Overlay;
use crate::agent::tui::theme::{Theme, ThemeName};

fn key(s: &mut Screen, code: KeyCode) {
    let Some(Overlay::Tasks(panel)) = &mut s.overlay else {
        panic!("expected the task list")
    };
    if let Some(action) = panel.key(KeyEvent::new(code, KeyModifiers::NONE), 3, &s.transcript) {
        s.apply_task_action(action);
    }
}

fn draw(s: &Screen, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    frame_rows(&term).join("\n")
}

#[test]
fn history_finds_archived_goals_and_returns_to_the_same_selection() {
    let mut s = test_screen();
    snap_tasks(&mut s);
    s.close_overlay();
    s.transcript.clear_view();
    s.input.set_text("keep this draft".into());
    s.open_tasks("CONTEXT");
    let text = draw(&s, 80, 24);
    assert!(
        text.contains("#12") && text.contains("#9") && !text.contains("#11"),
        "{text}"
    );
    let hit = s.overlay_hit.get().unwrap();
    assert!(s.overlay_click(Position::new(hit.area.x, hit.area.y + 1)));
    key(&mut s, KeyCode::Enter);
    assert!(matches!(&s.overlay, Some(Overlay::Receipt(panel)) if panel.id == 9));
    assert!(s.reader_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    let text = draw(&s, 60, 20);
    assert!(text.contains("2 / 2") && text.contains("CONTEXT"), "{text}");
    key(&mut s, KeyCode::Char('e'));
    assert_eq!(s.input.text, "keep this draft");
    key(&mut s, KeyCode::Esc);
    assert!(s.overlay.is_none());
}

#[test]
fn task_history_search_and_shortcuts_are_distinct() {
    let mut s = test_screen();
    snap_tasks(&mut s);
    key(&mut s, KeyCode::Char('/'));
    for ch in "测试".chars() {
        key(&mut s, KeyCode::Char(ch));
    }
    let text = draw(&s, 60, 20);
    assert!(
        text.contains("#10") && text.contains("Check failed"),
        "{text}"
    );
    key(&mut s, KeyCode::Char('d'));
    assert!(draw(&s, 80, 24).contains("No matching tasks"));
    key(&mut s, KeyCode::Backspace);
    key(&mut s, KeyCode::Esc);
    key(&mut s, KeyCode::Char('d'));
    key(&mut s, KeyCode::Char('e'));
    assert_eq!(s.input.text, "/export task 10 ");
    assert!(s.overlay.is_none());
}

#[test]
fn task_patch_uses_checkpoint_id_and_undo_requires_confirmation() {
    let mut s = test_screen();
    snap_tasks(&mut s);
    key(&mut s, KeyCode::Char('d'));
    assert!(
        matches!(&s.overlay, Some(Overlay::Diff(d)) if d.undo_epoch == Some(7) && !d.confirm_undo)
    );
    s.close_overlay();
    s.close_overlay();
    s.busy = true;
    s.open_task_patch(12, true);
    assert!(s.overlay.is_none());
    s.busy = false;
    s.open_task_patch(12, true);
    assert!(
        matches!(&s.overlay, Some(Overlay::Diff(d)) if d.confirm_undo && d.undo_epoch == Some(7))
    );
    assert!(!s.transcript.task_receipt(12).unwrap().undone);
}

#[test]
fn history_handles_small_screens_and_all_palettes() {
    let mut s = test_screen();
    s.open_tasks("");
    assert!(draw(&s, 60, 20).contains("No finished tasks"));
    s.close_overlay();
    snap_tasks(&mut s);
    for name in ThemeName::ALL {
        s.theme = Theme::for_name(name);
        for (w, h) in [
            (1, 1),
            (8, 3),
            (24, 6),
            (60, 20),
            (80, 24),
            (120, 34),
            (160, 44),
        ] {
            let text = draw(&s, w, h);
            if w >= 60 {
                assert!(
                    text.contains("#12") && text.contains("+8 -0") && text.contains("Check passed"),
                    "{text}"
                );
            }
        }
    }
}
