//! Rewind from an actual user message. Task numbers are local to the task
//! log and cannot identify a point in a resumed (or compacted) chat.
use super::overlay::rewind::{Action, Rewind, Scope};
use super::session::replay_history;
use super::{theme, Agent, Level, Overlay, Screen, SessionState};
use crate::agent::session;
use crate::llm::Message;
use crate::tools::checkpoint::UndoPreview;

#[derive(Debug, Clone)]
pub(super) struct HistoryReview {
    pub panel: Rewind,
    name: String,
    messages: Vec<Message>,
    questions: Vec<usize>,
    selection: Option<Selection>,
}

#[derive(Debug, Clone)]
struct Selection {
    index: usize,
    cut: usize,
    epochs: Vec<u64>,
    preview: Option<UndoPreview>,
    draft: Option<String>,
}

pub(super) const CHANGED: &str =
    "Session changed on disk. /saveas NAME keeps local work · /reload discards local changes · Esc cancels.";
const UNMATCHED: &str = "No matching file history for these turns. You can still rewind the chat.";

impl HistoryReview {
    fn check(&self, screen: &mut Screen, agent: &Agent) -> Result<(), String> {
        if screen.busy || screen.session_name != self.name || agent.history.msgs != self.messages {
            return Err("Chat changed. Open /rewind again.".into());
        }
        if !session::load(&self.name)
            .is_ok_and(|file| file.name == self.name && file.messages == self.messages)
        {
            screen.rewind_conflict = true;
            screen.queue_paused |= !screen.queued.is_empty();
            return Err(CHANGED.into());
        }
        screen.rewind_conflict = false;
        Ok(())
    }

    fn preview(&mut self, screen: &Screen, agent: &Agent, index: usize) -> Result<(), String> {
        self.selection = None;
        let cut = *self.questions.get(index).ok_or("Choose a question.")?;
        let mut epochs = Vec::new();
        let mut draft = Some(self.messages[cut].text().to_owned());
        let files = (|| {
            let cp = agent
                .ctx
                .checkpointing
                .as_ref()
                .ok_or("File checkpoints are off.")?;
            let mut receipts = screen
                .transcript
                .task_receipts()
                .filter(|r| !r.audit.rewound && !r.audit.superseded);
            for &position in self.questions[index..].iter().rev() {
                let receipt = receipts.next().ok_or(UNMATCHED)?;
                let epoch = receipt.audit.epoch.ok_or(UNMATCHED)?;
                let meta = cp.epoch_meta(epoch).ok_or(UNMATCHED)?;
                if meta.session.as_deref() != Some(&self.name)
                    || meta.boundary != position
                    || receipt.audit.boundary != Some((position, meta.head_dropped))
                    || meta.task != self.messages[position].text()
                    || receipt.changes.as_ref().is_some_and(|c| c.epoch != epoch)
                {
                    return Err(UNMATCHED.into());
                }
                if position == cut {
                    draft = (!receipt.audit.queued).then(|| receipt.goal.clone());
                }
                epochs.push(epoch);
            }
            cp.preview_history_undo(&epochs).map_err(|e| e.to_string())
        })();
        let mut paths = Vec::new();
        let (preview, disabled) = match files {
            Ok(preview) => {
                for e in &preview.epochs {
                    for (i, path) in e.paths.iter().enumerate() {
                        let label = path.strip_prefix(&agent.ctx.cwd).unwrap_or(path);
                        paths.push((label.display().to_string(), e.removes(i)));
                    }
                }
                (Some(preview), None)
            }
            Err(reason) => (None, Some(reason)),
        };
        self.panel.set_review(paths, None, disabled);
        if let Some(p) = &preview {
            self.panel.set_diffs(
                p.epochs
                    .iter()
                    .flat_map(|e| e.diffs.iter().cloned())
                    .collect(),
            );
        }
        self.selection = Some(Selection {
            index,
            cut,
            epochs,
            preview,
            draft,
        });
        Ok(())
    }
}

impl Screen {
    pub(super) fn open_history_review(&mut self, agent: &Agent) {
        let messages = &agent.history.msgs;
        let questions: Vec<_> = messages
            .iter()
            .enumerate()
            .filter_map(|(idx, m)| m.starts_turn().then_some(idx))
            .collect();
        if questions.is_empty() {
            self.push_notice(
                Level::Info,
                format!(
                    "No questions in this chat · {} open a saved chat",
                    self.keymap.label("chat.sessions")
                ),
            );
            return;
        }
        let prompts = questions
            .iter()
            .map(|&idx| messages[idx].text().to_owned())
            .collect();
        let mut changes = vec![None; questions.len()];
        for r in self
            .transcript
            .task_receipts()
            .filter(|r| !r.audit.rewound && !r.audit.superseded)
        {
            if let (Some((position, _)), Some(files)) = (r.audit.boundary, &r.changes) {
                if let Ok(idx) = questions.binary_search(&position) {
                    if messages[position].text() == r.goal && changes[idx].is_none() {
                        changes[idx] = Some((files.files.len(), r.undone));
                    }
                }
            }
        }
        let name = self.session_name.clone();
        let mut panel = Rewind::new(name.clone(), prompts);
        panel.set_changes(changes);
        self.push_overlay(Overlay::Rewind(Box::new(HistoryReview {
            panel,
            name,
            messages: messages.clone(),
            questions,
            selection: None,
        })));
    }

    pub(super) fn handle_history_action(
        &mut self,
        agent: &mut Agent,
        action: Action,
        sess: &SessionState,
    ) {
        if action == Action::Close {
            self.close_overlay();
            return;
        }
        let Some(Overlay::Rewind(mut review)) = self.overlay.take() else {
            return;
        };
        let result = review.check(self, agent).and_then(|()| match action {
            Action::Review(index) => review.preview(self, agent, index),
            Action::Apply(index, scope) => {
                let selection = review
                    .selection
                    .as_ref()
                    .filter(|s| s.index == index)
                    .ok_or("Review this question first.")?;
                self.apply_selection(agent, selection, scope)?;
                if scope != Scope::Files {
                    agent.ctx.permission.reset_session();
                    self.mode = agent.ctx.permission.get();
                    if let Some(jobs) = &sess.jobs {
                        jobs.stop_all();
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        });
        match result {
            Ok(()) if matches!(action, Action::Apply(..)) => {
                self.close_all_overlays();
                self.focus_input();
                self.scroll_to_bottom();
                return;
            }
            Err(error) => {
                // An external edit during confirmation must survive even a
                // subsequent automatic save on exit.
                let _ = review.check(self, agent);
                review.panel.error = Some(theme::sanitize_terminal(&error));
            }
            _ => {}
        }
        self.overlay = Some(Overlay::Rewind(review));
    }

    fn apply_selection(
        &mut self,
        agent: &mut Agent,
        s: &Selection,
        scope: Scope,
    ) -> Result<(), String> {
        let files = if scope != Scope::Chat {
            let preview = s
                .preview
                .as_ref()
                .filter(|p| p.epochs.iter().any(|e| !e.paths.is_empty()))
                .ok_or(UNMATCHED)?;
            Some((agent.ctx.checkpointing.as_ref().ok_or(UNMATCHED)?, preview))
        } else {
            None
        };
        self.save_state()?;
        let guard = session::lock().map_err(|e| e.to_string())?;
        self.check_current()?;
        // Avoid creating a recovery copy for a preview that is already stale.
        // apply_undo rechecks after the backup is durable, under its write lock.
        if let (Scope::Both, Some((cp, preview))) = (scope, files) {
            if cp
                .preview_history_undo(&s.epochs)
                .map_err(|e| e.to_string())?
                != *preview
            {
                return Err("Files changed. Review the question again.".into());
            }
        }
        let prepared = if scope != Scope::Files {
            let reserved = self.parked.keys().cloned().collect::<Vec<_>>();
            Some(
                session::prepare_rewind(&self.session_name, &agent.history.msgs, s.cut, &reserved)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let mut restored = 0;
        if let Some((cp, preview)) = files {
            let result = cp.apply_undo(preview);
            self.sync_undo(agent);
            if let Err(error) = result {
                return Err(format!("Chat unchanged · {error}"));
            }
            restored = preview.epochs.iter().map(|e| e.paths.len()).sum::<usize>();
        }
        let summary = match restored {
            0 => "Files unchanged".to_owned(),
            1 => "Reverted 1 file".into(),
            n => format!("Reverted {n} files"),
        };
        let note = if let Some(prepared) = prepared {
            let backup = prepared.backup.clone();
            session::commit_rewind(prepared)
                .map_err(|e| format!("{summary} · Chat not rewound · {e}"))?;
            if let Some(cp) = &agent.ctx.checkpointing {
                cp.exclude_from_rewind(&s.epochs);
            }
            self.state.snapshot = session::snapshot(&self.session_name)?;
            agent.history.truncate_to(s.cut);
            agent.reset_context_ledger();
            self.transcript.archive_history_cut(s.cut);
            self.state.dirty = true;
            self.state.step = false;
            self.last_task = None;
            self.last_elapsed.set(None);
            self.todos.clear();
            self.planning = Default::default();
            self.goal = None;
            self.goal_launch = false;
            self.goal_active = false;
            self.transcript.store_plan(None);
            if let Some(plan) = &agent.ctx.todos {
                plan.replace(Vec::new());
            }
            self.change_session(self.session_name.clone());
            self.sync_context(agent);
            replay_history(self, agent);
            if self.input.text.is_empty() && self.input.saved_draft().0.is_empty() {
                if let Some(draft) = &s.draft {
                    self.input.set_text(draft.clone());
                    self.draft_changed();
                }
            }
            format!(
                "Rewound chat · {summary} · {} open {backup}",
                self.keymap.label("chat.sessions")
            )
        } else {
            format!("{summary} · Chat unchanged")
        };
        drop(guard);
        self.push_notice(
            Level::Success,
            if restored > 0 {
                format!("{note} · /undo restore for files")
            } else {
                note
            },
        );
        if let Err(error) = self.save_state() {
            self.saved(Err(error));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{stub_agent, test_screen};
    use super::super::TaskStatus;
    use super::*;
    use crate::tools::checkpoint::Checkpointing;
    use std::{fs, path::PathBuf, sync::Arc};

    struct Case {
        screen: Screen,
        agent: Agent,
        root: PathBuf,
        sess: SessionState,
    }

    impl Case {
        fn restart(label: &str) -> Self {
            let name = format!(
                "rewind-{label}-{}-{}",
                std::process::id(),
                session::now_secs()
            );
            let root = std::env::temp_dir().join(&name);
            fs::create_dir(&root).unwrap();
            let open = || {
                let mut screen = test_screen();
                screen.session_name = name.clone();
                let mut agent = stub_agent();
                let cp = Arc::new(Checkpointing::new(root.join("store")));
                cp.identify(&name);
                agent.ctx.checkpointing = Some(cp.clone());
                if let Ok(file) = session::load(&name) {
                    agent.history.msgs = file.messages;
                }
                screen.restore_state(&agent);
                (screen, agent, cp)
            };
            let (mut old, mut agent, cp) = open();
            let path = root.join("notes");
            fs::write(&path, "initial").unwrap();
            for (id, goal) in [(1, "check"), (2, "write"), (3, "verify")] {
                let pos = agent.history.msgs_len();
                let epoch = cp.open_task_epoch(goal, pos, 0);
                if id == 2 {
                    cp.snapshot(&path);
                    fs::write(&path, "modified").unwrap();
                }
                agent.history.push(Message::user(goal));
                agent.history.push(Message::assistant("done"));
                old.current_task = id;
                old.last_task = Some(goal.to_owned());
                old.audit.epoch = Some(epoch);
                old.audit.boundary = Some((pos, 0));
                old.show_task_result(TaskStatus::Completed, cp.task_changes(epoch).unwrap());
            }
            old.save_now(&agent).unwrap();
            let (mut screen, mut agent, _) = open();
            agent.history.msgs = session::load(&name).unwrap().messages;
            replay_history(&mut screen, &agent);
            let sess = SessionState {
                cfg: Default::default(),
                provider: None,
                model: None,
                session_name: name,
                config_file: None,
                jobs: None,
            };
            Self {
                screen,
                agent,
                root,
                sess,
            }
        }
        fn select(&mut self, idx: usize) {
            self.screen.open_history_review(&self.agent);
            self.act(Action::Review(idx));
        }
        fn act(&mut self, action: Action) {
            self.screen
                .handle_history_action(&mut self.agent, action, &self.sess);
        }
        fn saved_len(&self) -> usize {
            session::load(&self.sess.session_name)
                .unwrap()
                .messages
                .len()
        }
        fn file(&self) -> String {
            fs::read_to_string(self.root.join("notes")).unwrap()
        }
        fn backup(&self) -> String {
            format!("{}-before-rewind", self.sess.session_name)
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            let _ = session::delete_exact(&self.backup());
            let _ = session::delete_exact(&self.sess.session_name);
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn resumed_turn_restores_each_scope_and_preserves_an_independent_backup() {
        for (label, scope) in [
            ("chat", Scope::Chat),
            ("files", Scope::Files),
            ("both", Scope::Both),
        ] {
            let mut case = Case::restart(label);
            case.select(1);
            assert_eq!(case.saved_len(), 6);
            assert_eq!(case.file(), "modified");
            case.act(Action::Apply(1, scope));
            assert!(case.screen.overlay.is_none(), "{:?}", case.screen.overlay);
            assert_eq!(
                case.file(),
                if scope == Scope::Chat {
                    "modified"
                } else {
                    "initial"
                }
            );
            let chat = scope != Scope::Files;
            assert_eq!(case.saved_len(), if chat { 2 } else { 6 });
            assert_eq!(case.agent.history.msgs.len(), case.saved_len());
            assert_eq!(case.screen.input.text, if chat { "write" } else { "" });
            assert!(
                !case
                    .screen
                    .transcript
                    .task_receipt(1)
                    .unwrap()
                    .audit
                    .rewound
            );
            assert_eq!(
                case.screen
                    .transcript
                    .task_receipt(2)
                    .unwrap()
                    .audit
                    .rewound,
                chat
            );
            assert_eq!(
                case.screen
                    .transcript
                    .task_receipt(3)
                    .unwrap()
                    .audit
                    .rewound,
                chat
            );
            let backup = session::load(&case.backup());
            if chat {
                assert_eq!(backup.unwrap().messages.len(), 6);
            } else {
                assert!(backup.is_err());
            }
        }
    }

    #[test]
    fn chat_can_start_empty_without_file_records_or_losing_pending_input() {
        let mut case = Case::restart("no-log");
        case.screen.transcript.clear();
        case.screen.input.set_text("my draft".into());
        case.screen.enqueue("task".into());
        case.select(0);
        assert!(case.screen.next_queued_task().is_none());
        case.act(Action::Apply(0, Scope::Chat));
        assert_eq!(case.saved_len(), 0);
        assert_eq!(case.file(), "modified");
        assert_eq!(case.screen.input.text, "my draft");
        assert!(case.screen.queue_paused);
        assert_eq!(case.screen.queued.len(), 1);
    }

    #[test]
    fn failed_recovery_storage_preserves_both_chat_and_manual_edits() {
        let mut case = Case::restart("backup-error");
        let path = case.root.join("notes");
        fs::write(&path, "later independent edit").unwrap();
        fs::write(case.root.join("store/recovery"), "unavailable").unwrap();
        case.select(1);
        case.act(Action::Apply(1, Scope::Both));
        assert_eq!(case.saved_len(), 6);
        assert_eq!(case.file(), "later independent edit");
        assert!(
            matches!(&case.screen.overlay,Some(Overlay::Rewind(r)) if r.panel.error.as_deref().is_some_and(|s|s.contains("Backup failed")))
        );
        assert_eq!(session::load(&case.backup()).unwrap().messages.len(), 6);
    }

    #[test]
    fn stale_workspace_or_chat_never_trims_the_chat_or_overwrites_external_changes() {
        let mut case = Case::restart("changed-file");
        case.select(1);
        fs::write(case.root.join("notes"), "external").unwrap();
        case.act(Action::Apply(1, Scope::Both));
        assert!(session::load(&case.backup()).is_err());
        assert_eq!(case.file(), "external");
        assert_eq!(case.saved_len(), 6);
        assert_eq!(case.agent.history.msgs.len(), 6);
        assert!(case.screen.overlay.is_some());
        let mut case = Case::restart("changed-chat");
        case.select(1);
        session::save_checked(
            &session::load(&case.sess.session_name).unwrap(),
            None,
            &[Message::user("new")],
        )
        .unwrap();
        case.act(Action::Apply(1, Scope::Files));
        assert_eq!(case.file(), "modified");
        assert!(case.screen.save_now(&case.agent).is_err());
        assert_eq!(case.saved_len(), 1);
    }
}
