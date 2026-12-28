use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Position;
use ratatui::Terminal;

use super::{frame_rows, snapshots::snap_tasks, test_screen, Screen};
use crate::agent::tui::overlay::Overlay;
use crate::agent::tui::theme::{Theme, ThemeName};
use crate::agent::tui::transcript::TaskStatus;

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
    assert!(s.overlay_click(Position::new(hit.area.x, hit.area.y + hit.step)));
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

async fn retry(screen: &mut Screen, command: &str) -> Option<String> {
    use crate::agent::tui::{commands::run_command, SessionAllows, SessionState};
    let slot = std::sync::Arc::new(tokio::sync::Mutex::new(Some(super::stub_agent())));
    let mut session = SessionState {
        cfg: Default::default(),
        provider: None,
        model: None,
        session_name: screen.session_name.clone(),
        config_file: None,
        jobs: None,
    };
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    run_command(
        command,
        screen,
        &slot,
        &mut session,
        &SessionAllows::default(),
        &crate::tools::Permission::default(),
        &sender,
    )
    .await
}

#[tokio::test]
async fn cancelled_prompts_can_be_edited_from_history_but_retry_still_requires_review() {
    let mut screen = test_screen();
    screen.current_task = 7;
    screen.begin_task("检查配置\nand rerun the tests");
    screen.show_task_result(TaskStatus::Cancelled, None);
    screen.busy = false;
    // Restored sessions have archived receipts and no in-memory last prompt.
    screen.transcript.clear_view();
    screen.last_task = None;
    screen.input.set_text("keep this draft".into());
    assert!(retry(&mut screen, "retry edit").await.is_none());
    assert_eq!(screen.input.text, "keep this draft");
    assert!(screen.overlay.is_none());
    screen.input.set_text(String::new());
    screen.state.persist_queue = true;
    assert!(retry(&mut screen, "retry edit").await.is_none());
    assert_eq!(screen.input.text, "检查配置\nand rerun the tests");
    assert!(screen.overlay.is_none() && screen.draft_pending());
    assert!(retry(&mut screen, "retry").await.is_none());
    assert!(matches!(&screen.overlay, Some(Overlay::Receipt(panel)) if panel.id == 7));
    assert_eq!(screen.input.text, "检查配置\nand rerun the tests");
}

#[tokio::test]
async fn retry_edit_follows_a_moved_queue_item_and_never_submits_its_old_text() {
    let mut screen = test_screen();
    screen.enqueue("review current changes".into());
    screen.enqueue("next step".into());
    let task = screen.next_queued_task().unwrap();
    screen.current_task = 8;
    screen.begin_task(&task);
    screen.show_task_result(TaskStatus::Cancelled, None);
    screen.busy = false;
    screen.queued.swap(0, 1);
    screen.input.set_text("unrelated draft".into());
    assert!(retry(&mut screen, "retry edit").await.is_none());
    let Some(Overlay::Queue(mut panel)) = screen.overlay.take() else {
        panic!("expected the follow-up editor");
    };
    assert_eq!(panel.cursor, 1);
    let editor = panel.editor.as_mut().unwrap();
    assert_eq!(editor.text, task);
    editor.insert_str(" carefully");
    panel.key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut screen.queued,
        &mut screen.queue_paused,
    );
    assert_eq!(screen.queued[0].text, "next step");
    assert_eq!(screen.queued[1].text, "review current changes carefully");
    for command in ["retry", "retry edit"] {
        assert!(retry(&mut screen, command).await.is_none());
        assert!(screen.overlay.is_none());
        assert!(screen.feedback_text().unwrap().contains("/queue"));
        assert_eq!(screen.input.text, "unrelated draft");
        assert!(screen.queue_paused && screen.state.inflight.is_none());
    }
}
