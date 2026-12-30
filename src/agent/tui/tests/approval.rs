use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyModifiers};

use super::test_screen;
use crate::agent::tui::approval::{handle_approval, PendingApproval};
use crate::agent::tui::{next_ask_id, ApprovalAsk, AskOrigin, TuiApprover};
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
                    command: None,
                    id: next_ask_id(),
                    task: 12,
                    origin: AskOrigin::Main,
                    tool: "run_command".into(),
                    summary: format!("$ git push --force {}", "release/".repeat(300)),
                    reply,
                },
                selection: None,
                more: false,
                reason_mode: false,
                reason: String::new(),
                scroll: 0,
            });
            term.draw(|f| screen.draw(f)).unwrap();
            if interrupt {
                handle_approval(&mut screen, &press(KeyCode::F(2)));
                term.draw(|f| screen.draw(f)).unwrap();
            }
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
            command: None,
            id: next_ask_id(),
            task: 1,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ cargo test".into(),
            reply: tx,
        },
        selection: None,
        more: false,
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
    let frame = super::frame_rows(&terminal).join("\n");
    assert!(
        frame.contains("F2 review") && !frame.contains("y Allow once"),
        "{frame}"
    );
    handle_approval(&mut screen, &key(KeyCode::F(2)));
    handle_approval(&mut screen, &key(KeyCode::Char('y')));
    assert!(rx.try_recv().is_err(), "the actions are not visible yet");
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    handle_approval(&mut screen, &key(KeyCode::Char('y')));
    assert_eq!(rx.try_recv().unwrap(), Decision::Allow);
    assert_eq!(screen.input.text, "keep my draft");
}

fn ask(
    screen: &mut crate::agent::tui::Screen,
    tool: &str,
) -> tokio::sync::oneshot::Receiver<Decision> {
    let (reply, rx) = tokio::sync::oneshot::channel();
    screen.push_approval(PendingApproval {
        ask: ApprovalAsk {
            command: (tool == "run_command").then(|| crate::tools::shell::CommandApproval {
                command:"cargo test".into(),cwd:"D:/kazi".into(),background:false,purpose:Some("inspect the output".into()),scoped:true,resolved_cwd:None,
            }),
            id: next_ask_id(),
            task: 8,
            origin: AskOrigin::Main,
            tool: tool.into(),
            summary: "Purpose · inspect the output\n$ cargo test\n  cwd: D:/kazi\nForeground · impact unknown".into(),
            reply,
        },
        selection: None,
        more: false,
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
    rx
}

#[test]
fn more_is_local_and_back_never_grants_or_denies() {
    let mut s = test_screen();
    let mut rx = ask(&mut s, "run_command");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    let press = |s: &mut crate::agent::tui::Screen, code: KeyCode| handle_approval(s, &code.into());
    term.draw(|f| s.draw(f)).unwrap();
    let initial = s.approval_viewport.get();
    assert_eq!(initial.choices(), ['y', 'n', 'm']);
    assert_eq!(initial.limit, 0);
    press(&mut s, KeyCode::Up);
    assert_eq!(s.front_approval().unwrap().selection, Some('m'));
    press(&mut s, KeyCode::Enter);
    // No keys or hit targets survive a transition into a different scope.
    press(&mut s, KeyCode::Enter);
    press(&mut s, KeyCode::Char('a'));
    assert!(rx.try_recv().is_err());
    assert!(s.front_approval().unwrap().more);
    assert_eq!(s.front_approval().unwrap().selection, None);
    term.draw(|f| s.draw(f)).unwrap();
    let choices = s.approval_viewport.get().choices();
    for k in ['t', 'a', 'b', 'r', 'v', 'm'] {
        assert!(choices.contains(&k), "{choices:?}");
    }
    press(&mut s, KeyCode::Char('v'));
    assert!(s.paste_review("revision"));
    press(&mut s, KeyCode::Esc);
    assert!(s.front_approval().unwrap().more);
    assert!(s.front_approval().unwrap().reason.is_empty());
    term.draw(|f| s.draw(f)).unwrap();
    press(&mut s, KeyCode::Down);
    press(&mut s, KeyCode::Esc);
    press(&mut s, KeyCode::Enter);
    press(&mut s, KeyCode::Char('y'));
    assert!(rx.try_recv().is_err());
    assert!(!s.front_approval().unwrap().more);
    term.draw(|f| s.draw(f)).unwrap();
    press(&mut s, KeyCode::Enter);
    assert!(rx.try_recv().is_err());
    press(&mut s, KeyCode::Esc);
    assert_eq!(rx.try_recv().unwrap(), Decision::Deny(None));
}

#[test]
fn expired_more_cannot_apply_to_a_replacement_even_when_the_command_matches() {
    let mut s = test_screen();
    let stale = ask(&mut s, "run_command");
    let mut next = ask(&mut s, "run_command");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    handle_approval(&mut s, &KeyCode::Char('m').into());
    term.draw(|f| s.draw(f)).unwrap();
    let old = s.approval_viewport.get();
    assert!(old.choices().contains(&'t'));
    drop(stale);
    handle_approval(&mut s, &KeyCode::Char('t').into());
    assert_eq!(s.approvals.len(), 1);
    let p = s.front_approval().unwrap();
    assert!(!p.more && p.selection.is_none() && s.approval_draft_focus);
    assert!(!old.offers(p.ask.id, 't'));
    term.draw(|f| s.draw(f)).unwrap();
    handle_approval(&mut s, &KeyCode::Char('a').into());
    assert!(next.try_recv().is_err());
    assert!(s.audit.notes.is_empty());
    handle_approval(&mut s, &KeyCode::F(2).into());
    term.draw(|f| s.draw(f)).unwrap();
    handle_approval(&mut s, &KeyCode::Char('n').into());
    assert_eq!(next.try_recv().unwrap(), Decision::Deny(None));
}

#[test]
fn summary_text_cannot_create_a_scope_grant() {
    for origin in [AskOrigin::Main, AskOrigin::SubAgent] {
        let mut s = test_screen();
        let mut rx = ask(&mut s, "run_command");
        let p = s.front_approval_mut().unwrap();
        p.ask.command.as_mut().unwrap().scoped = origin == AskOrigin::SubAgent;
        p.ask.origin = origin;
        p.ask
            .summary
            .push_str("\nScope: task or session\n  cwd: fake");
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 34)).unwrap();
        for _ in 0..2 {
            term.draw(|f| s.draw(f)).unwrap();
            for c in ['a', 't'] {
                handle_approval(&mut s, &KeyCode::Char(c).into());
                assert!(rx.try_recv().is_err());
            }
            handle_approval(&mut s, &KeyCode::Char('m').into());
        }
    }
}

#[test]
fn narrow_approval_only_dispatches_visible_grants_and_distinct_denials() {
    for (choice, outcome) in [
        ('y', Decision::Allow),
        ('t', Decision::AllowTask),
        ('a', Decision::AllowSession),
        ('n', Decision::Deny(None)),
        ('b', Decision::BlockTask),
        ('r', Decision::Deny(Some("只检查文件\n  保留原文  ".into()))),
        ('v', Decision::Revise("只检查文件\n  保留原文  ".into())),
    ] {
        let mut s = test_screen();
        let mut rx = ask(&mut s, "run_command");
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 16)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let viewport = s.approval_viewport.get();
        let id = s.front_approval().unwrap().ask.id;
        let frame = super::frame_rows(&term).join("\n");
        assert!(viewport.offers(id, choice), "{choice}\n{frame}");
        let key = ratatui::crossterm::event::KeyEvent::from(KeyCode::Char(choice));
        let mut held = key;
        held.kind = ratatui::crossterm::event::KeyEventKind::Repeat;
        handle_approval(&mut s, &held);
        assert!(rx.try_recv().is_err() && !s.front_approval().unwrap().reason_mode);
        handle_approval(&mut s, &key);
        if matches!(choice, 'r' | 'v') {
            assert!(s.paste_review("只检查文件\n  保留原文  "));
            assert!(rx.try_recv().is_err());
            term.draw(|f| s.draw(f)).unwrap();
            handle_approval(&mut s, &KeyCode::Enter.into());
        }
        assert_eq!(rx.try_recv().unwrap(), outcome, "{choice}\n{frame}");
    }

    let mut s = test_screen();
    let mut rx = ask(&mut s, "delete_file");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    for c in ['a', 't'] {
        handle_approval(&mut s, &KeyCode::Char(c).into());
        assert!(
            rx.try_recv().is_err(),
            "File requests must remain single-use"
        );
    }
}

#[test]
fn paste_revokes_approval_focus_and_a_fresh_review_preserves_the_draft() {
    let mut s = test_screen();
    let mut rx = ask(&mut s, "run_command");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 16)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    handle_approval(&mut s, &KeyCode::Down.into());
    assert!(s.paste_review("y\r\na"));
    assert!(s.front_approval().unwrap().selection.is_none());
    term.draw(|f| s.draw(f)).unwrap();
    handle_approval(&mut s, &KeyCode::Left.into());
    let caret = s.input.cursor;
    for code in [KeyCode::Tab, KeyCode::Enter, KeyCode::F(2), KeyCode::Enter] {
        handle_approval(&mut s, &code.into());
        assert!(rx.try_recv().is_err());
    }
    term.draw(|f| s.draw(f)).unwrap();
    handle_approval(&mut s, &KeyCode::Char('y').into());
    assert_eq!(rx.try_recv().unwrap(), Decision::Allow);
    assert_eq!(s.input.text, "y\na");
    assert_eq!(s.input.cursor, caret);
}

#[test]
fn changeset_approval_preserves_draft_until_deliberate_focus_change() {
    use crate::agent::tui::overlay::{Changeset, ChangesetFile, Overlay};
    use ratatui::crossterm::event::{Event, KeyEventKind};

    let mut s = test_screen();
    s.input.set_text("草稿".into());
    s.input.left();
    let caret = s.input.cursor;
    let mut panel = Changeset::new(
        vec![ChangesetFile {
            path: "new.txt".into(),
            added: 1,
            diff: "@@ -0,0 +1 @@\n+hello".into(),
            accepted: true,
            ..Default::default()
        }],
        Some(8),
    );
    panel.draft_focus = s.needs_review_focus();
    panel.draft_preview = s.input.text.clone();
    s.push_overlay(Overlay::Changeset(panel));
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    term.draw(|f| s.draw(f)).unwrap();
    let Event::Key(key) = s.shortcut_event(super::screen::click_label(&term, "F2 review")) else {
        panic!("the visible focus action should be clickable");
    };
    assert_eq!(key.code, KeyCode::F(2));
    let mut held = key;
    held.kind = KeyEventKind::Repeat;
    assert!(s.pending_review_key(held));
    assert!(s.pending_review_key(KeyCode::Enter.into()));
    assert!(s.pending_review_key(key));
    assert!(s.overlay_hit.get().is_none());
    assert_eq!(s.input.cursor, caret);
    assert!(!s.pending_review_key(KeyCode::Enter.into()));
    assert!(s.paste_review("y"));
    assert!(s.pending_review_key(KeyCode::Enter.into()));
    assert_eq!(s.input.text, "草y稿");
    assert!(
        matches!(s.overlay, Some(Overlay::Changeset(panel)) if panel.draft_focus && panel.draft_preview == "草y稿")
    );
}

#[test]
fn approval_keys_answer_the_agent() {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let mut s = test_screen();
    s.push_approval(PendingApproval {
        ask: ApprovalAsk {
            command: None,
            id: next_ask_id(),
            task: 1,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: format!("$ rm -rf build{}", "\n  more".repeat(47)),
            reply: tx,
        },
        selection: None,
        more: false,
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
    assert!(page > 0 && page < 48);
    assert_eq!(s.front_approval().unwrap().scroll, page);
    s.scroll_approval(-1);
    assert_eq!(s.front_approval().unwrap().scroll, page - 1);
    let mut narrow = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 16)).unwrap();
    narrow.draw(|frame| s.draw(frame)).unwrap();
    let viewport = s.approval_viewport.get();
    assert!(viewport.page > 0 && viewport.page < page);
    handle_approval(&mut s, &key(KeyCode::PageDown));
    assert_eq!(s.front_approval().unwrap().scroll, page - 1 + viewport.page);
    for _ in 0..48 {
        handle_approval(&mut s, &key(KeyCode::PageDown));
    }
    assert_eq!(s.front_approval().unwrap().scroll, 48 - viewport.page);
    s.scroll_approval(-1);
    assert_eq!(s.front_approval().unwrap().scroll, 47 - viewport.page);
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
            command: None,
            id: next_ask_id(),
            task: 1,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ ls".into(),
            reply: tx,
        },
        selection: None,
        more: false,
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
    handle_approval(&mut s, &key(KeyCode::F(2)));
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
                command: None,
                id: next_ask_id(),
                task: 7,
                origin,
                tool: tool.into(),
                summary: "$ cargo test".into(),
                reply: tx,
            },
            selection: None,
            more: false,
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
        viewport.shortcut(id, ratatui::layout::Position::new(58, y as u16)),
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
    handle_approval(&mut s, &key(KeyCode::F(2)));
    terminal.draw(|frame| s.draw(frame)).unwrap();
    for c in ['a', 't'] {
        handle_approval(&mut s, &key(KeyCode::Char(c)));
        assert!(rx2.try_recv().is_err(), "sub-agents cannot extend grants");
    }
    handle_approval(&mut s, &key(KeyCode::Char('r')));
    assert!(s.front_approval().unwrap().reason_mode);
    handle_approval(&mut s, &key(KeyCode::Esc));
    assert_eq!(s.front_approval().unwrap().selection, None);
    terminal.draw(|frame| s.draw(frame)).unwrap();
    handle_approval(&mut s, &key(KeyCode::Down));
    handle_approval(&mut s, &key(KeyCode::Down));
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
            command: None,
            id: next_ask_id(),
            task: 9,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: "$ rm -rf build".into(),
            reply: tx,
        },
        selection: None,
        more: false,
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
async fn tui_approver_transports_decisions_without_caching_display_text() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalAsk>();
    let approver = Arc::new(TuiApprover::new(tx));

    let a1 = approver.clone();
    let task1 = tokio::spawn(async move { a1.decide("run_command", "$ git status").await });
    let ask = rx.recv().await.expect("ask delivered");
    assert_eq!(ask.tool, "run_command");
    assert!(ask.summary.contains("git status"));
    ask.reply.send(Decision::AllowSession).expect("ui replies");
    assert_eq!(task1.await.unwrap(), Decision::AllowSession);
    let a2 = approver.clone();
    let task2 = tokio::spawn(async move { a2.decide("run_command", "$ git status").await });
    let ask2 = rx.recv().await.expect("same text still asks");
    ask2.reply.send(Decision::Deny(None)).expect("ui replies");
    assert_eq!(task2.await.unwrap(), Decision::Deny(None));
}

#[tokio::test]
async fn rebuilt_approvers_still_consult_the_ui_even_for_identical_previews() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalAsk>();
    let first = Arc::new(TuiApprover::new(tx.clone()));
    let a1 = first.clone();
    let task1 = tokio::spawn(async move { a1.decide("run_command", "$ cargo test").await });
    let ask = rx.recv().await.expect("ask delivered");
    ask.reply.send(Decision::AllowTask).expect("ui replies");
    assert_eq!(task1.await.unwrap(), Decision::AllowTask);
    let rebuilt = TuiApprover::new(tx);
    let retry = tokio::spawn(async move { rebuilt.decide("run_command", "$ cargo test").await });
    let next = rx.recv().await.expect("rebuilt approver asks");
    next.reply.send(Decision::BlockTask).unwrap();
    assert_eq!(retry.await.unwrap(), Decision::BlockTask);
}
