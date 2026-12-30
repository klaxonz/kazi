use std::sync::Arc;

use super::*;
use crate::agent::tui::failure::Failure;
use crate::agent::tui::session::{export_task, resume_session, SessionState};
use crate::agent::tui::tests::{screen_text, stub_agent, test_screen};
use crate::agent::tui::TuiReviewer;
use crate::tools::checkpoint::{Checkpointing, StagedChange};
use crate::tools::{apply_reviewed, ReviewOutcome, ReviewedFile, Reviewer};

fn named(label: &str) -> Screen {
    let mut screen = test_screen();
    screen.session_name = format!("kazi-{label}-{}", std::process::id());
    screen
}

fn session_view(screen: &Screen) -> SessionState {
    SessionState {
        cfg: Default::default(),
        provider: None,
        model: None,
        session_name: screen.session_name.clone(),
        config_file: None,
        jobs: None,
    }
}

#[tokio::test]
async fn unsent_sessions_round_trip_without_creating_files_or_auto_running() {
    let mut screen = named("local-only");
    let original = screen.session_name.clone();
    let first_queue = screen.state_path("queue.json").unwrap();
    let mut agent = stub_agent();
    screen.restore_state(&agent);
    screen.input.set_text("draft 草稿".into());
    screen.input.left();
    let cursor = screen.input.cursor;
    screen.enqueue("unsent first".into());
    screen.input.stage_command("/resume");
    screen.ensure_saved(&agent).unwrap();
    let second = format!("{original}-second");
    screen.change_session(second.clone());
    screen.restore_state(&agent);
    assert!(screen.input.text.is_empty() && screen.queued.is_empty());
    assert_eq!(screen.memory_sessions(), std::slice::from_ref(&original));
    screen.input.set_text("second draft".into());
    agent
        .history
        .push(crate::llm::Message::user("second history"));
    let mut sess = session_view(&screen);
    let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
    resume_session(&mut screen, &slot, &mut sess, &original)
        .await
        .unwrap();
    assert_eq!(screen.input.text, "draft 草稿");
    assert_eq!(screen.input.cursor, cursor);
    assert_eq!(screen.queued[0].text, "unsent first");
    assert!(screen.queue_paused && screen.next_queued_task().is_none());
    assert!(slot.lock().await.as_ref().unwrap().history.msgs.is_empty());
    assert_eq!(screen.memory_sessions(), std::slice::from_ref(&second));
    resume_session(&mut screen, &slot, &mut sess, &second)
        .await
        .unwrap();
    assert_eq!(screen.input.text, "second draft");
    assert!(screen.queued.is_empty());
    assert_eq!(
        slot.lock().await.as_ref().unwrap().history.msgs[0].text(),
        "second history"
    );
    assert!(!first_queue.exists() && !screen.state_path("queue.json").unwrap().exists());
    assert!(!super::super::session::name_taken(&original));
    assert!(!super::super::session::name_taken(&second));
    screen.parked.remove(&original);
    assert!(screen.memory_sessions().is_empty());
}

#[tokio::test]
async fn reopening_the_current_session_keeps_the_live_view_and_queue() {
    let mut screen = named("same-session");
    let mut agent = stub_agent();
    screen.restore_state(&agent);
    screen.save_now(&agent).unwrap();
    agent
        .history
        .push(crate::llm::Message::user("newer than file"));
    screen.transcript.push_user("newer than file");
    screen.input.set_text("not saved".into());
    screen.input.left();
    screen.enqueue("still waiting".into());
    screen.state.step = true;
    let mut sess = session_view(&screen);
    let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
    let name = screen.session_name.clone();
    resume_session(&mut screen, &slot, &mut sess, &name)
        .await
        .unwrap();
    assert_eq!(screen.input.saved_draft(), ("not saved", 8));
    assert!(screen.state.step && !screen.queue_paused);
    assert_eq!(screen.queued[0].text, "still waiting");
    assert!(!screen.transcript.is_empty());
    assert_eq!(slot.lock().await.as_ref().unwrap().history.msgs.len(), 1);
    session::delete_exact(&name).unwrap();
}

#[tokio::test]
async fn disk_sessions_keep_private_drafts_separate_from_saved_queues_and_deletion() {
    let mut screen = named("private-return");
    let original = screen.session_name.clone();
    let saved = format!("{original}-saved");
    let agent = stub_agent();
    screen.restore_state(&agent);
    screen.save_now(&agent).unwrap();
    screen.input.set_text("only in memory".into());
    let mut sess = session_view(&screen);
    let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
    session::save(
        &saved,
        Some(&format!("Working directory: {}.", screen.cwd)),
        &[],
    )
    .unwrap();
    resume_session(&mut screen, &slot, &mut sess, &saved)
        .await
        .unwrap();
    assert!(screen.parked.contains_key(&original) && screen.memory_sessions().is_empty());
    screen.input.set_text("saved separately".into());
    screen.enqueue("on disk".into());
    screen.set_persistence(true).unwrap();
    resume_session(&mut screen, &slot, &mut sess, &original)
        .await
        .unwrap();
    assert_eq!(screen.input.text, "only in memory");
    assert!(screen.queued.is_empty() && !screen.state.persist_queue);
    assert!(!screen.parked.contains_key(&saved));
    assert!(!screen.state_path("queue.json").unwrap().exists());
    resume_session(&mut screen, &slot, &mut sess, &saved)
        .await
        .unwrap();
    assert_eq!(screen.input.text, "saved separately");
    assert!(screen.state.persist_queue && screen.queue_paused);
    assert_eq!(screen.queued[0].text, "on disk");
    session::delete_exact(&original).unwrap();
    // A vanished disk row cannot become a local session or resolve to its sibling.
    assert!(resume_session(&mut screen, &slot, &mut sess, &original)
        .await
        .is_err());
    assert_eq!(screen.session_name, saved);
    assert_eq!(screen.input.text, "saved separately");
    assert_eq!(screen.queued[0].text, "on disk");
    assert!(screen.memory_sessions().is_empty());
    session::delete_exact(&saved).unwrap();
}

#[test]
fn an_external_queue_neither_replaces_nor_persists_a_parked_private_draft() {
    let mut local = named("private-collision");
    let agent = stub_agent();
    local.restore_state(&agent);
    let name = local.session_name.clone();
    local.input.set_text("unsaved text".into());
    local.enqueue("private follow-up".into());
    local.ensure_saved(&agent).unwrap();
    local.change_session(format!("{name}-other"));

    let mut external = named("private-collision");
    external.restore_state(&agent);
    external.enqueue("saved follow-up".into());
    external.set_persistence(true).unwrap();
    let path = external.state_path("queue.json").unwrap();
    let saved = std::fs::read(&path).unwrap();

    local.change_session(name);
    local.restore_state(&agent);
    assert_eq!(local.input.text, "unsaved text");
    assert_eq!(local.queued[0].text, "private follow-up");
    assert!(local.queue_paused && !local.state.persist_queue);
    local.enqueue("keep this private too".into());
    local.save_state().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    external.set_persistence(false).unwrap();
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn restored_draft_keeps_the_caret_and_is_not_an_undo_step() {
    let agent = stub_agent();
    let mut screen = named("draft-caret");
    screen.restore_state(&agent);
    screen.input.set_text("未发\n草稿".into());
    screen.input.left();
    screen.input.stage_command("/queue");
    screen.set_persistence(true).unwrap();
    let mut opened = named("draft-caret");
    opened.restore_state(&agent);
    assert_eq!(opened.input.saved_draft(), ("未发\n草稿", 4));
    opened.input.undo();
    assert_eq!(opened.input.saved_draft(), ("未发\n草稿", 4));
    opened.input.insert('新');
    assert_eq!(opened.input.text, "未发\n草新稿");
    opened.flash("temporary");
    assert!(screen_text(&opened).contains("Draft restored"));
    assert!(!screen_text(&opened).contains("未发"));
    assert!(!opened.queue_paused && opened.next_queued_task().is_none());
    let path = opened.state_path("queue.json").unwrap();
    opened.set_persistence(false).unwrap();
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn a_retry_in_the_middle_pauses_before_and_after_the_attempt() {
    let mut screen = test_screen();
    screen.enqueue("pending".into());
    screen.enqueue("interrupted".into());
    screen.enqueue("later".into());
    screen.queued[1].progress = Progress::Interrupted;
    assert_eq!(screen.next_queued_task().as_deref(), Some("pending"));
    screen.finish_queued(&TaskStatus::Completed);
    assert!(screen.queue_paused && screen.next_queued_task().is_none());
    screen.queue_paused = false;
    assert_eq!(screen.next_queued_task().as_deref(), Some("interrupted"));
    screen.finish_queued(&TaskStatus::Completed);
    assert!(screen.queue_paused && screen.next_queued_task().is_none());
    assert_eq!(screen.queued[0].text, "later");
}

#[tokio::test]
async fn saved_queue_restores_paused_with_draft_and_retries_failed_head() {
    let mut screen = named("saved-pending");
    let mut agent = stub_agent();
    screen.restore_state(&agent);
    agent.history.push(crate::llm::Message::user("before"));
    screen.input.set_text("draft 草稿".into());
    screen.input.left();
    let cursor = screen.input.cursor;
    screen.enqueue("first".into());
    screen.enqueue("later".into());
    screen.save_now(&agent).unwrap();
    let path = screen.state_path("queue.json").unwrap();
    assert!(!path.exists());
    screen.set_persistence(true).unwrap();
    assert_eq!(screen.next_queued_task().as_deref(), Some("first"));
    let mut recovered = test_screen();
    recovered.state.enabled = true;
    let mut sess = session_view(&recovered);
    let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
    resume_session(&mut recovered, &slot, &mut sess, &screen.session_name)
        .await
        .unwrap();
    assert_eq!(recovered.input.text, "draft 草稿");
    assert_eq!(recovered.input.cursor, cursor);
    assert!(recovered.next_queued_task().is_none());
    assert_eq!(recovered.queued[0].progress, Progress::Interrupted);
    let notice = screen_text(&recovered);
    assert!(notice.contains("Draft restored") && notice.contains("Queue paused"));
    assert!(notice.contains("Interrupted") && notice.contains("/queue"));
    assert!(!notice.contains("draft 草稿") && !notice.contains("later"));
    recovered.queue_paused = false;
    recovered.reasoning_effort = Some("different".into());
    assert!(recovered.next_queued_task().is_none());
    assert!(recovered.queue_paused);
    recovered.reasoning_effort = screen.reasoning_effort.clone();
    recovered.queue_paused = false;
    assert_eq!(recovered.next_queued_task().as_deref(), Some("first"));
    recovered.current_task = 1;
    recovered.begin_task("first");
    recovered.show_task_result(
        TaskStatus::Failed(Box::new(Failure::describe(
            &crate::agent::AgentError::RoundsExceeded(1),
        ))),
        None,
    );
    recovered.busy = false;
    recovered.save_state().unwrap();
    let mut retry = named("saved-pending");
    let agent = slot.lock().await.take().unwrap();
    retry.restore_state(&agent);
    assert_eq!(retry.queued[0].progress, Progress::Failed);
    assert_eq!(retry.queued[1].text, "later");
    assert!(retry.next_queued_task().is_none());
    assert_eq!(retry.retry_task(1, false).as_deref(), Some("first"));
    retry.finish_queued(&TaskStatus::Completed);
    retry.save_state().unwrap();
    assert!(retry.next_queued_task().is_none());
    let mut after = named("saved-pending");
    after.restore_state(&agent);
    assert_eq!(after.queued.len(), 1);
    assert_eq!(after.queued[0].text, "later");
    after.set_persistence(false).unwrap();
    assert!(!path.exists());
    session::delete_exact(&screen.session_name).unwrap();
}

#[test]
fn completed_follow_up_can_still_be_explicitly_repeated() {
    let mut screen = test_screen();
    screen.enqueue("summarize".into());
    let task = screen.next_queued_task().unwrap();
    screen.current_task = 1;
    screen.begin_task(&task);
    screen.show_task_result(TaskStatus::Completed, None);
    screen.busy = false;
    assert!(screen.queued.is_empty());
    assert_eq!(screen.retry_task(1, false).as_deref(), Some("summarize"));
}

#[test]
fn removing_a_failed_follow_up_disables_receipt_and_model_retries() {
    use crate::agent::tui::receipt::ReceiptAction;
    let mut screen = test_screen();
    screen.enqueue("original".into());
    screen.enqueue("later".into());
    let task = screen.next_queued_task().unwrap();
    screen.current_task = 1;
    screen.begin_task(&task);
    screen.show_task_result(TaskStatus::Cancelled, None);
    screen.busy = false;
    screen.queued.pop_front();
    let receipt = screen.transcript.task_receipt(1).unwrap();
    assert!(ReceiptAction::Retry.unavailable(receipt, &screen).is_some());
    assert!(screen.retry_task(1, false).is_none());
    assert!(screen.retry_task(1, true).is_none());
    assert_eq!(screen.queued.len(), 1);
    assert_eq!(screen.queued[0].text, "later");
    assert!(screen.queue_paused && screen.state.inflight.is_none());
}

#[test]
fn failed_check_pauses_queue_without_retargeting_the_open_editor() {
    use crate::agent::tui::overlay::Queue;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut screen = test_screen();
    screen.enqueue("checked".into());
    screen.enqueue("next".into());
    let goal = screen.next_queued_task().unwrap();
    screen.current_task = 1;
    screen.begin_task(&goal);
    let mut panel = Queue::default();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    panel.key(enter, &mut screen.queued, &mut screen.queue_paused);
    panel.editor.as_mut().unwrap().insert_str(" edited");
    screen.overlay = Some(Overlay::Queue(panel));
    screen.task_check = Some(("cargo check".into(), false));
    screen.show_task_result(TaskStatus::Completed, None);
    screen.busy = false;
    let Some(Overlay::Queue(mut queue)) = screen.overlay.take() else {
        panic!("queue closed during edit")
    };
    queue.key(enter, &mut screen.queued, &mut screen.queue_paused);
    assert_eq!(screen.queued[0].text, "checked");
    assert_eq!(screen.queued[0].progress, Progress::Failed);
    assert_eq!(screen.queued[1].text, "next edited");
    assert!(screen.next_queued_task().is_none());
}

#[tokio::test]
async fn discarded_conflict_keeps_external_edits_and_creates_no_checkpoint() {
    let root = std::env::temp_dir().join(format!("kazi-discard-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("file");
    std::fs::write(&file, "external").unwrap();
    let cp = Arc::new(Checkpointing::new(root.join("checkpoints")));
    let epoch = cp.open_task_epoch("discard", 0, 0);
    let mut changes = [StagedChange {
        tool: "write_file".into(),
        path: file.clone(),
        before: Some("old".into()),
        after: "proposed".into(),
        ..Default::default()
    }];
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let reviewer = TuiReviewer::new(tx);
    let user = async {
        let initial = rx.recv().await.unwrap();
        initial
            .reply
            .send(ReviewOutcome {
                intent: Default::default(),
                files: vec![ReviewedFile {
                    path: file.clone(),
                    accepted: true,
                    ..Default::default()
                }],
                note: None,
            })
            .unwrap();
        let conflict = rx.recv().await.unwrap();
        assert!(conflict.conflict && conflict.files[0].diff.contains("-external"));
        conflict
            .reply
            .send(ReviewOutcome {
                intent: Default::default(),
                files: vec![ReviewedFile {
                    path: file.clone(),
                    accepted: false,
                    ..Default::default()
                }],
                note: Some("discard".into()),
            })
            .unwrap();
    };
    let (decision, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(reviewer.review_current(&root, &mut changes), user)
    })
    .await
    .unwrap();
    assert!(apply_reviewed(&changes, &decision, Some(&cp))[0].is_err());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "external");
    assert!(cp.task_changes(epoch).unwrap().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn malformed_and_unknown_state_survives_saves_without_execution() {
    let mut screen = named("bad-archive");
    let tasks = screen.state_path("tasks.json").unwrap();
    let queue = screen.state_path("queue.json").unwrap();
    let dir = tasks.parent().unwrap();
    std::fs::create_dir_all(dir).unwrap();
    let unknown = br#"{"version":2,"data":{"draft":"x","items":[],"cursor":0,"running":null}}"#;
    std::fs::write(&queue, unknown).unwrap();
    std::fs::write(&tasks, b"bad").unwrap();
    screen.restore_state(&stub_agent());
    assert!(screen.set_persistence(true).is_err());
    assert!(screen.next_queued_task().is_none());
    screen.begin_task("local");
    screen.show_task_result(TaskStatus::Completed, None);
    screen.save_state().unwrap();
    assert_eq!(std::fs::read(&tasks).unwrap(), b"bad");
    assert_eq!(std::fs::read(&queue).unwrap(), unknown);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn external_changes_after_open_are_preserved_even_when_disabling_persistence() {
    let mut screen = named("changed-state");
    screen.restore_state(&stub_agent());
    screen.set_persistence(true).unwrap();
    let path = screen.state_path("queue.json").unwrap();
    let tasks = screen.state_path("tasks.json").unwrap();
    let future = br#"{"version":9000,"data":{}}"#;
    std::fs::write(&path, future).unwrap();
    std::fs::write(&tasks, b"malformed").unwrap();
    screen.enqueue("unsent".into());
    assert!(screen.next_queued_task().is_none());
    assert!(screen.queue_paused);
    assert!(screen.set_persistence(false).is_err());
    screen.current_task = 1;
    screen.begin_task("local");
    screen.show_task_result(TaskStatus::Completed, None);
    assert!(screen.save_state().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), future);
    assert_eq!(std::fs::read(&tasks).unwrap(), b"malformed");
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn queue_save_failure_leaves_first_item_paused_before_execution() {
    let mut screen = named("unwritable-queue");
    screen.restore_state(&stub_agent());
    screen.set_persistence(true).unwrap();
    let path = screen.state_path("queue.json").unwrap();
    let original = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    screen.enqueue("must not run".into());
    assert!(screen.next_queued_task().is_none());
    assert!(screen.queue_paused && screen.state.inflight.is_none());
    assert_eq!(screen.queued.front().unwrap().text, "must not run");
    assert_eq!(screen.queued[0].progress, Progress::Pending);
    std::fs::remove_dir(&path).unwrap();
    assert!(
        screen.save_state().is_err(),
        "a deleted queue must not be silently recreated"
    );
    std::fs::write(&path, original).unwrap();
    screen.save_state().unwrap();
    let mut after = named("unwritable-queue");
    after.restore_state(&stub_agent());
    assert_eq!(after.queued.front().unwrap().text, "must not run");
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn review_refreshes_external_edits_and_archives_the_approved_diff() {
    let mut screen = named("task-archive");
    let mut agent = stub_agent();
    let root = std::env::temp_dir().join(&screen.session_name);
    std::fs::create_dir_all(&root).unwrap();
    let cp = Arc::new(Checkpointing::new(root.join("checkpoints")));
    cp.identify(&screen.session_name);
    agent.ctx.checkpointing = Some(cp.clone());
    screen.restore_state(&agent);
    let file = root.join("source.rs");
    std::fs::write(&file, "base\n").unwrap();
    let epoch = cp.open_task_epoch("edit", 3, 1);
    let mut batch = vec![StagedChange {
        path: file.clone(),
        tool: "write_file".into(),
        before: Some("base\n".into()),
        after: "edited\n".into(),
        ..Default::default()
    }];
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let reviewer = TuiReviewer::new(tx);
    let review = reviewer.review_current(&root, &mut batch);
    let user = async {
        for round in 0..3 {
            let ask = rx.recv().await.unwrap();
            assert_eq!(ask.conflict, round > 0);
            if round == 0 {
                std::fs::write(&file, "hand edit\n").unwrap();
            } else {
                assert!(ask.files[0].diff.contains("-hand edit"));
            }
            ask.reply
                .send(ReviewOutcome {
                    intent: if round == 1 {
                        crate::tools::ReviewIntent::Reread
                    } else {
                        Default::default()
                    },
                    files: vec![ReviewedFile {
                        path: file.clone(),
                        accepted: true,
                        ..Default::default()
                    }],
                    note: None,
                })
                .unwrap();
        }
    };
    let (outcome, ()) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(review, user) })
            .await
            .unwrap();
    assert!(apply_reviewed(&batch, &outcome, Some(&cp))[0].is_ok());
    screen.current_task = 7;
    screen.begin_task("edit\n```\n# literal text");
    screen.audit.boundary = Some((3, 1));
    screen.audit.notes.push("overwrite approved".into());
    screen.consume(crate::agent::AgentEvent::Feedback {
        command: "cargo check".into(),
        ok: true,
        preview: "ok".into(),
    });
    screen.show_task_result(TaskStatus::Completed, cp.task_changes(epoch).unwrap());
    screen.save_state().unwrap();
    std::fs::write(&file, "later\n").unwrap();
    let mut after = named("task-archive");
    after.restore_state(&agent);
    assert_eq!(after.current_task, 7);
    after.open_task_receipt(Some(7));
    assert!(matches!(after.overlay, Some(Overlay::Receipt(_))));
    after.open_task_diff(Some(epoch));
    assert!(
        matches!(&after.overlay, Some(Overlay::Diff(d)) if d.undo_epoch.is_none() && d.reader.raw().contains("-hand edit"))
    );
    let export = root.join("review file.md");
    assert!(export_task(&after, &format!("task 999 {}", export.display())).contains("#999"));
    assert!(!export.exists());
    assert!(export_task(&after, &format!("task {}", export.display())).contains("exported task 7"));
    let text = std::fs::read_to_string(&export).unwrap();
    for expected in [
        "-hand edit",
        "+edited",
        "3 messages",
        "overwrite approved",
        "cargo check",
        "````text",
        "Archived checkpoint",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("+later"));
    assert!(export_task(&after, &format!("task 7 {}", file.display())).contains("failed"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "later\n");
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(session::state_dir(&screen.session_name).unwrap()).unwrap();
}

#[test]
fn review_conflicts_stop_the_whole_selection_and_preserve_external_files() {
    let root = std::env::temp_dir().join(format!("kazi-conflict-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let first = root.join("first");
    let second = root.join("second");
    let mut changes: Vec<_> = [&first, &second]
        .into_iter()
        .map(|path| StagedChange {
            path: path.clone(),
            before: None,
            tool: "write_file".into(),
            after: "planned".into(),
            ..Default::default()
        })
        .collect();
    let mut accepted = ReviewOutcome::accept_all(&changes);
    std::fs::write(&second, b"").unwrap();
    for base in [None, Some("old".into())] {
        changes[1].before = base;
        let results = apply_reviewed(&changes, &accepted, None);
        assert!(results.iter().all(Result::is_err));
        assert!(!first.exists());
        assert_eq!(std::fs::read(&second).unwrap(), b"");
    }
    accepted.files[1].accepted = false;
    let results = apply_reviewed(&changes, &accepted, None);
    assert!(results[0].is_ok() && results[1].is_err());
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "planned");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn goals_are_local_to_one_chat_and_never_restart_on_open() {
    use crate::agent::goal::{Goal, State};
    let agent = stub_agent();
    let mut s = named("goal-roundtrip");
    s.restore_state(&agent);
    let mut g = Goal::new("fix sync");
    g.amend("keep public API");
    g.rounds = 2;
    g.spent = 0.4;
    s.goal = Some(Arc::new(std::sync::Mutex::new(g)));
    s.save_now(&agent).unwrap();
    let mut other = named("goal-roundtrip");
    other.restore_state(&agent);
    assert!(!other.goal_launch && !other.busy && other.queued.is_empty());
    let shared = other.goal.clone().unwrap();
    {
        let mut g = shared.lock().unwrap();
        assert_eq!(g.state, State::Paused);
        assert_eq!((g.rounds, g.spent), (2, 0.4));
        assert!(g.report().contains("keep public API"));
        g.stop();
    }
    other.save_now(&agent).unwrap();
    s.restore_state(&agent);
    assert_eq!(
        s.goal.as_ref().unwrap().lock().unwrap().state,
        State::Stopped
    );
    assert!(!s.goal_launch && s.next_queued_task().is_none());
    let original = s.session_name.clone();
    s.change_session(format!("{original}-empty"));
    s.restore_state(&agent);
    assert!(s.goal.is_none());
    session::delete_exact(&original).unwrap();
}

#[test]
fn interrupted_direct_task_recovers_only_with_persistence_and_never_runs_on_its_own() {
    let agent = stub_agent();
    let mut live = named("interrupted-direct");
    live.restore_state(&agent);
    live.record_direct_task("unrecorded");
    let path = live.state_path("queue.json").unwrap();
    assert!(!path.exists());
    live.finish_queued(&TaskStatus::Completed);
    live.set_persistence(true).unwrap();
    live.record_direct_task("check release");
    assert!(live.state.inflight.is_none());
    live.input.set_text("unsent text".into());
    live.enqueue("send later".into());
    live.save_state().unwrap();
    assert_eq!(pending_label(&live.session_name), Some("Interrupted"));
    let mut after = named("interrupted-direct");
    after.restore_state(&agent);
    assert_eq!(after.queued[0].text, "check release");
    assert_eq!(after.queued[0].progress, Progress::Interrupted);
    assert_eq!(after.queued[1].text, "send later");
    assert_eq!(after.input.text, "unsent text");
    assert!(after.queue_paused && after.next_queued_task().is_none());
    live.finish_queued(&TaskStatus::Completed);
    live.save_state().unwrap();
    assert_eq!(pending_label(&live.session_name), Some("Paused"));
    live.set_persistence(false).unwrap();
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn active_exit_offer_saves_draft_and_cursor_to_discoverable_session() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let agent = stub_agent();
    let mut current = named("exit-draft");
    current.restore_state(&agent);
    current.input.set_text("draft only".into());
    current.input.left();
    current.request_exit();
    let save = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(!current.save_exit_key(&save));
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(210, 57)).unwrap();
    term.draw(|f| current.draw(f)).unwrap();
    assert!(current.save_exit_key(&save));
    current.save_and_exit(&agent);
    assert!(current.quit);
    assert!(session::load(&current.session_name)
        .unwrap()
        .messages
        .is_empty());
    assert_eq!(pending_label(&current.session_name), Some("Draft"));
    let mut reopened = named("exit-draft");
    reopened.restore_state(&agent);
    assert_eq!(reopened.input.saved_draft(), ("draft only", 9));
    session::delete_exact(&current.session_name).unwrap();
}

#[test]
fn preview_cannot_replace_a_memory_or_persisted_draft() {
    let agent = stub_agent();
    for persist in [false, true] {
        let mut screen = named("preview");
        screen.restore_state(&agent);
        let name = screen.session_name.clone();
        let path = screen.state_path("queue.json").unwrap();
        screen.input.insert_str("新草稿");
        screen.input.left();
        if persist {
            screen.set_persistence(true).unwrap();
        }
        screen.input.remember("old\nmessage");
        screen.input.history_prev();
        screen.draft_changed();
        screen.persist_pending().unwrap();
        assert_eq!(path.exists(), persist);
        screen.change_session(format!("{name}-other"));
        screen.change_session(name);
        screen.restore_state(&agent);
        assert_eq!(screen.input.saved_draft(), ("新草稿", 2));
        assert!(!screen.input.previewing());
        if persist {
            screen.set_persistence(false).unwrap();
            std::fs::remove_dir(path.parent().unwrap()).unwrap();
        } else {
            assert!(screen.input.undo());
            assert!(screen.input.text.is_empty());
        }
    }
}

#[test]
fn stash_is_scoped_to_its_chat_and_follows_the_existing_persistence_choice() {
    let agent = stub_agent();
    let mut screen = named("stash");
    let name = screen.session_name.clone();
    screen.restore_state(&agent);
    let path = screen.state_path("queue.json").unwrap();
    screen.input.insert_str("隐藏稿");
    screen.input.left();
    screen.input.swap_draft().unwrap();
    screen.change_session(format!("{name}-other"));
    assert!(!path.exists());
    assert!(!screen.input.has_unsent());
    screen.change_session(name);
    screen.restore_state(&agent);
    assert_eq!(screen.input.stashed_draft(), Some(("隐藏稿", 2)));
    screen.set_persistence(true).unwrap();
    assert_eq!(pending_label(&screen.session_name), Some("Draft"));
    let mut reopened = named("stash");
    reopened.restore_state(&agent);
    assert!(reopened.input.text.is_empty());
    reopened.input.swap_draft().unwrap();
    assert_eq!(reopened.input.saved_draft(), ("隐藏稿", 2));
    reopened.set_persistence(false).unwrap();
    assert!(!path.exists());
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn prepend_preserves_pause_and_cannot_skip_a_required_review() {
    let mut s = test_screen();
    s.enqueue("waiting".into());
    s.queue_paused = true;
    s.input.set_text("urgent".into());
    s.queued[0].progress = Progress::Interrupted;
    s.queue_first();
    assert_eq!(s.queued.len(), 1);
    s.queued[0].progress = Progress::Pending;
    s.queued[0].target.as_mut().unwrap().permission = "different".into();
    s.queue_first();
    assert_eq!(s.input.text, "urgent");
    s.queued[0].target = Some(s.target());
    s.queue_first();
    assert_eq!(s.queued[0].text, "urgent");
    assert_eq!(s.queued[1].text, "waiting");
    assert!(s.input.text.is_empty() && s.queue_paused && s.next_queued_task().is_none());
}

#[test]
fn stale_bundle_cannot_publish_receipts_or_queue_before_conflict_detection() {
    use crate::llm::Message;
    let mut first = named("writers");
    let mut a = stub_agent();
    first.restore_state(&a);
    a.history.push(Message::user("first"));
    first.save_now(&a).unwrap();
    first.set_persistence(true).unwrap();
    let mut old = named("writers");
    let mut b = stub_agent();
    b.history.msgs = a.history.msgs.clone();
    old.restore_state(&b);
    a.history.push(Message::user("winner"));
    first.current_task = 1;
    first.last_task = Some("winner".into());
    first.show_task_result(TaskStatus::Completed, None);
    first.input.set_text("winner draft".into());
    first.enqueue("winner queued".into());
    first.save_now(&a).unwrap();
    let files = [
        first.state_path("tasks.json").unwrap(),
        first.state_path("queue.json").unwrap(),
        session::sessions_dir()
            .unwrap()
            .join(format!("{}.json", first.session_name)),
    ];
    let snapshot = || files.each_ref().map(|path| std::fs::read(path).unwrap());
    let expected = snapshot();
    old.autosave(&b, &|_, _| unreachable!()).unwrap();
    assert_eq!(expected, snapshot());
    b.history.push(Message::user("local"));
    old.current_task = 1;
    old.last_task = Some("local".into());
    old.show_task_result(TaskStatus::Completed, None);
    old.input.set_text("local draft".into());
    old.enqueue("local queued".into());
    assert!(old.autosave(&b, &|_, _| unreachable!()).is_err());
    assert!(old.save_now(&b).is_err());
    assert_eq!(expected, snapshot());
    assert!(old.queue_paused);
    assert_eq!(old.input.text, "local draft");
    assert_eq!(old.queued[0].text, "local queued");
    let mut reopened = named("writers");
    reopened.restore_state(&a);
    assert_eq!(reopened.input.text, "winner draft");
    assert_eq!(reopened.queued[0].text, "winner queued");
    assert_eq!(
        reopened.transcript.last_task_receipt().unwrap().goal,
        "winner"
    );
    assert!(reopened.next_queued_task().is_none());
    session::delete_exact(&first.session_name).unwrap();
}
