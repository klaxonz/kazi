use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyModifiers};

use super::test_screen;
use crate::agent::tui::approval::{handle_approval, PendingApproval};
use crate::agent::tui::{next_ask_id, ApprovalAsk, AskOrigin, SessionAllows, TuiApprover};
use crate::tools::{Approver, Decision};

#[test]
fn approval_shows_and_respects_the_scope_of_escape_and_interrupt() {
    use ratatui::crossterm::event::KeyEvent;
    use std::sync::atomic::{AtomicBool, Ordering};

    for (width, height) in [(40, 16), (60, 20), (100, 30)] {
        let mut term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        let mut screen = test_screen();
        screen.busy = true;
        let cancel = AtomicBool::new(false);
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for interrupt in [false, true] {
            let (reply, mut rx) = tokio::sync::oneshot::channel();
            screen.push_approval(PendingApproval {
                ask: ApprovalAsk {
                    id: next_ask_id(),
                    task: 12,
                    origin: AskOrigin::Main,
                    tool: "run_command".into(),
                    summary: format!("$ git push --force {}", "release/".repeat(300)),
                    reply,
                },
                selection: None,
                reason_mode: false,
                reason: String::new(),
                scroll: 0,
            });
            term.draw(|f| screen.draw(f)).unwrap();
            let rows = super::frame_rows(&term).join("\n");
            for expected in [
                "Esc deny this",
                "task may continue",
                "Ctrl+C stop entire task",
                "PgUp/PgDn",
                "overwrite commits",
                "y Allow once",
            ] {
                assert!(
                    rows.contains(expected),
                    "{width}x{height} · {expected}\n{rows}"
                );
            }
            handle_approval(&mut screen, &press(KeyCode::Char('r')));
            term.draw(|f| screen.draw(f)).unwrap();
            let rows = super::frame_rows(&term).join("\n");
            assert!(
                rows.contains("Esc back to choices") && rows.contains("Ctrl+C stop entire task"),
                "{rows}"
            );
            assert!(!rows.contains("Esc deny this"), "{rows}");
            if interrupt {
                let stop = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
                assert!(screen.handle_exit_key(&stop, Some(&cancel)));
                assert!(screen.cancelling && cancel.load(Ordering::Relaxed));
                assert!(matches!(rx.try_recv(), Ok(Decision::Deny(Some(_)))));
            } else {
                let esc = press(KeyCode::Esc);
                handle_approval(&mut screen, &esc);
                assert!(screen.has_approval() && rx.try_recv().is_err());
                handle_approval(&mut screen, &esc);
                assert_eq!(rx.try_recv().unwrap(), Decision::Deny(None));
                assert!(screen.busy && !screen.cancelling && !cancel.load(Ordering::Relaxed));
            }
            assert!(!screen.has_approval());
        }
    }
}

#[test]
fn approval_cannot_consume_the_rest_of_an_in_progress_draft() {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let mut screen = test_screen();
    screen.input.set_text("keep m".into());
    screen.push_approval(PendingApproval {
        ask: ApprovalAsk {
            id: next_ask_id(),
            task: 1,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ cargo test".into(),
            reply: tx,
        },
        selection: None,
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
    let key = |code| ratatui::crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    handle_approval(&mut screen, &key(KeyCode::Down));
    handle_approval(&mut screen, &key(KeyCode::Enter));
    assert_eq!(screen.front_approval().unwrap().selection, None);
    for ch in "y draft".chars() {
        handle_approval(&mut screen, &key(KeyCode::Char(ch)));
    }
    assert_eq!(screen.input.text, "keep my draft");
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 20)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    handle_approval(&mut screen, &key(KeyCode::Tab));
    handle_approval(&mut screen, &key(KeyCode::Char('y')));
    assert!(rx.try_recv().is_err(), "the actions are not visible yet");
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    handle_approval(&mut screen, &key(KeyCode::Char('y')));
    assert_eq!(rx.try_recv().unwrap(), Decision::Allow);
    assert_eq!(screen.input.text, "keep my draft");
}

#[test]
fn approval_keys_answer_the_agent() {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let mut s = test_screen();
    s.push_approval(PendingApproval {
        ask: ApprovalAsk {
            id: next_ask_id(),
            task: 1,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: format!("$ rm -rf build{}", "\n  more".repeat(17)),
            reply: tx,
        },
        selection: None,
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
    let key = |code| ratatui::crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    // long commands scroll instead of being clipped
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| s.draw(frame)).unwrap();
    handle_approval(&mut s, &key(KeyCode::PageDown));
    let page = s.approval_viewport.get().page;
    assert!(page > 0 && page < 18);
    assert_eq!(s.front_approval().unwrap().scroll, page);
    s.scroll_approval(-1);
    assert_eq!(s.front_approval().unwrap().scroll, page - 1);
    let mut narrow = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 16)).unwrap();
    narrow.draw(|frame| s.draw(frame)).unwrap();
    let viewport = s.approval_viewport.get();
    assert!(viewport.page > 0 && viewport.page < page);
    handle_approval(&mut s, &key(KeyCode::PageDown));
    assert_eq!(s.front_approval().unwrap().scroll, page - 1 + viewport.page);
    for _ in 0..18 {
        handle_approval(&mut s, &key(KeyCode::PageDown));
    }
    assert_eq!(s.front_approval().unwrap().scroll, 18 - viewport.page);
    s.scroll_approval(-1);
    assert_eq!(s.front_approval().unwrap().scroll, 17 - viewport.page);
    assert_eq!(s.front_approval().unwrap().selection, None);
    // `r` opens the reason line; typing + Enter denies with the reason
    handle_approval(&mut s, &key(KeyCode::Char('r')));
    assert!(s.front_approval().unwrap().reason_mode);
    for c in "use --dry-run".chars() {
        handle_approval(&mut s, &key(KeyCode::Char(c)));
    }
    handle_approval(&mut s, &key(KeyCode::Enter));
    assert!(!s.has_approval());
    assert_eq!(
        rx.try_recv().unwrap(),
        Decision::Deny(Some("use --dry-run".into()))
    );

    // plain `y` allows once
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    s.push_approval(PendingApproval {
        ask: ApprovalAsk {
            id: next_ask_id(),
            task: 1,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ ls".into(),
            reply: tx,
        },
        selection: None,
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
    let mut tiny = ratatui::Terminal::new(ratatui::backend::TestBackend::new(12, 4)).unwrap();
    tiny.draw(|frame| s.draw(frame)).unwrap();
    for code in [
        KeyCode::Char('a'),
        KeyCode::Char('y'),
        KeyCode::Down,
        KeyCode::Enter,
    ] {
        handle_approval(&mut s, &key(code));
        assert!(
            rx.try_recv().is_err(),
            "an invisible action must not grant permission"
        );
    }
    terminal.draw(|frame| s.draw(frame)).unwrap();
    handle_approval(&mut s, &key(KeyCode::Char('y')));
    assert_eq!(rx.try_recv().unwrap(), Decision::Allow);
}

#[test]
fn queued_approvals_are_answered_oldest_first() {
    // 0.18 kept ONE slot: a prompt arriving while another was on screen
    // replaced it, and the replaced agent got a silent Deny.
    let mut s = test_screen();
    let (tx1, mut rx1) = tokio::sync::oneshot::channel();
    let (tx2, mut rx2) = tokio::sync::oneshot::channel();
    for (tx, tool, origin) in [
        (tx1, "run_command", AskOrigin::Main),
        (tx2, "run_command", AskOrigin::SubAgent),
    ] {
        s.push_approval(PendingApproval {
            ask: ApprovalAsk {
                id: next_ask_id(),
                task: 7,
                origin,
                tool: tool.into(),
                summary: "$ cargo test".into(),
                reply: tx,
            },
            selection: None,
            reason_mode: false,
            reason: String::new(),
            scroll: 0,
        });
    }
    assert_eq!(s.approvals.len(), 2, "the second ask must not overwrite");

    let key = |code| ratatui::crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 20)).unwrap();
    terminal.draw(|frame| s.draw(frame)).unwrap();
    let id = s.front_approval().unwrap().ask.id;
    let viewport = s.approval_viewport.get();
    let rows = super::frame_rows(&terminal);
    let y = rows
        .iter()
        .position(|row| row.contains("y Allow once"))
        .unwrap();
    let target = ratatui::layout::Position::new(
        rows[y].chars().position(|ch| ch == 'y').unwrap() as u16,
        y as u16,
    );
    assert_eq!(viewport.shortcut(id, target), Some(KeyCode::Char('y')));
    assert_eq!(
        viewport.shortcut(id, ratatui::layout::Position::new(53, y as u16)),
        None
    );
    handle_approval(&mut s, &key(KeyCode::Enter));
    assert!(rx1.try_recv().is_err());
    handle_approval(&mut s, &key(KeyCode::Down));
    assert_eq!(s.front_approval().unwrap().selection, Some('y'));
    terminal.draw(|frame| s.draw(frame)).unwrap();
    assert!(super::frame_rows(&terminal)[y].contains("❯ y Allow once"));
    handle_approval(&mut s, &key(KeyCode::Enter));
    assert_eq!(
        rx1.try_recv().unwrap(),
        Decision::Allow,
        "oldest answered first"
    );
    assert!(rx2.try_recv().is_err(), "the second prompt still waits");
    assert_eq!(s.approvals.len(), 1);

    assert_eq!(
        viewport.shortcut(s.front_approval().unwrap().ask.id, target),
        None
    );
    handle_approval(&mut s, &key(KeyCode::Char('y')));
    assert!(
        rx2.try_recv().is_err(),
        "the next prompt has not been painted"
    );
    terminal.draw(|frame| s.draw(frame)).unwrap();
    let mut held = key(KeyCode::Down);
    held.kind = ratatui::crossterm::event::KeyEventKind::Repeat;
    handle_approval(&mut s, &held);
    handle_approval(&mut s, &key(KeyCode::Enter));
    assert!(rx2.try_recv().is_err());
    handle_approval(&mut s, &key(KeyCode::Up));
    handle_approval(&mut s, &key(KeyCode::Enter));
    assert!(s.front_approval().unwrap().reason_mode);
    handle_approval(&mut s, &key(KeyCode::Esc));
    assert_eq!(s.front_approval().unwrap().selection, None);
    handle_approval(&mut s, &key(KeyCode::Up));
    handle_approval(&mut s, &key(KeyCode::Up));
    handle_approval(&mut s, &key(KeyCode::Enter));
    assert_eq!(rx2.try_recv().unwrap(), Decision::Deny(None));
    assert!(!s.has_approval());
}

#[test]
fn finishing_a_task_answers_its_orphaned_prompts() {
    let mut s = test_screen();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    s.push_approval(PendingApproval {
        ask: ApprovalAsk {
            id: next_ask_id(),
            task: 9,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ rm -rf build".into(),
            reply: tx,
        },
        selection: None,
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
    s.deny_pending_approvals("task already finished");
    assert!(!s.has_approval());
    match rx.try_recv().unwrap() {
        Decision::Deny(Some(reason)) => assert!(reason.contains("already finished")),
        other => panic!("expected a denial with a reason, got {other:?}"),
    }
}

#[tokio::test]
async fn tui_approver_round_trips_and_remembers() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalAsk>();
    let approver = Arc::new(TuiApprover::new(tx));

    let a1 = approver.clone();
    let task1 = tokio::spawn(async move { a1.decide("run_command", "$ git status").await });
    let ask = rx.recv().await.expect("ask delivered");
    assert_eq!(ask.tool, "run_command");
    assert!(ask.summary.contains("git status"));
    ask.reply.send(Decision::AllowSession).expect("ui replies");
    assert_eq!(task1.await.unwrap(), Decision::Allow);
    assert_eq!(
        approver.decide("run_command", "$ git status").await,
        Decision::Allow
    );
    let a2 = approver.clone();
    let task2 = tokio::spawn(async move { a2.decide("run_command", "$ git log --oneline").await });
    let ask2 = rx.recv().await.expect("different command asks");
    ask2.reply.send(Decision::Deny(None)).expect("ui replies");
    assert_eq!(task2.await.unwrap(), Decision::Deny(None));
}

#[tokio::test]
async fn shared_session_allows_survive_agent_rebuilds() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalAsk>();
    let allows = SessionAllows::default();
    let first = Arc::new(TuiApprover::with_allows(tx.clone(), allows.clone()));
    let a1 = first.clone();
    let task1 = tokio::spawn(async move { a1.decide("run_command", "$ cargo test").await });
    let ask = rx.recv().await.expect("ask delivered");
    ask.reply.send(Decision::AllowSession).expect("ui replies");
    assert_eq!(task1.await.unwrap(), Decision::Allow);
    let rebuilt = TuiApprover::with_allows(tx, allows);
    assert_eq!(
        rebuilt.decide("run_command", "$ cargo test").await,
        Decision::Allow
    );
}
