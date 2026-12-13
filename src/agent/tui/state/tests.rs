use std::sync::Arc;

use super::*;
use crate::agent::tui::failure::Failure;
use crate::agent::tui::session::{export_task, resume_session, SessionState};
use crate::agent::tui::tests::{stub_agent, test_screen};
use crate::agent::tui::TuiReviewer;
use crate::tools::checkpoint::{Checkpointing, StagedChange};
use crate::tools::{apply_reviewed, ReviewOutcome, ReviewedFile, Reviewer};

fn named(label: &str) -> Screen {
    let mut screen = test_screen();
    screen.session_name = format!("kazi-{label}-{}", std::process::id());
    screen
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
    let mut sess = SessionState {
        cfg: Default::default(),
        provider: None,
        model: None,
        session_name: recovered.session_name.clone(),
        config_file: None,
        jobs: None,
    };
    let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
    resume_session(&mut recovered, &slot, &mut sess, &screen.session_name)
        .await
        .unwrap();
    assert_eq!(recovered.input.text, "draft 草稿");
    assert_eq!(recovered.input.cursor, cursor);
    assert!(recovered.next_queued_task().is_none());
    assert_eq!(recovered.queued[0].progress, Progress::Interrupted);
    recovered.queue_paused = false;
    recovered.preset = "different".into();
    assert!(recovered.next_queued_task().is_none());
    assert!(recovered.queue_paused);
    recovered.preset = screen.preset.clone();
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
    retry.restore_state(&stub_agent());
    assert_eq!(retry.queued[0].progress, Progress::Failed);
    assert_eq!(retry.queued[1].text, "later");
    assert!(retry.next_queued_task().is_none());
    assert_eq!(retry.retry_task(1, false).as_deref(), Some("first"));
    retry.finish_queued(&TaskStatus::Completed);
    retry.save_state().unwrap();
    assert!(retry.next_queued_task().is_none());
    let mut after = named("saved-pending");
    after.restore_state(&stub_agent());
    assert_eq!(after.queued.len(), 1);
    assert_eq!(after.queued[0].text, "later");
    after.set_persistence(false).unwrap();
    assert!(!path.exists());
    session::delete_exact(&screen.session_name).unwrap();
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
    }];
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let reviewer = TuiReviewer::new(tx, Some(cp.clone()));
    let user = async {
        let initial = rx.recv().await.unwrap();
        initial
            .reply
            .send(ReviewOutcome {
                files: vec![ReviewedFile {
                    path: file.clone(),
                    accepted: true,
                }],
                note: None,
            })
            .unwrap();
        let conflict = rx.recv().await.unwrap();
        assert!(conflict.conflict && conflict.files[0].diff.contains("-external"));
        conflict
            .reply
            .send(ReviewOutcome {
                files: vec![ReviewedFile {
                    path: file.clone(),
                    accepted: false,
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
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    screen.enqueue("must not run".into());
    assert!(screen.next_queued_task().is_none());
    assert!(screen.queue_paused && screen.state.inflight.is_none());
    assert_eq!(screen.queued.front().unwrap().text, "must not run");
    std::fs::remove_dir(&path).unwrap();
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
    }];
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let reviewer = TuiReviewer::new(tx, Some(cp.clone()));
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
                    files: vec![ReviewedFile {
                        path: file.clone(),
                        accepted: true,
                    }],
                    note: (round == 1).then(|| "reread".into()),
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
