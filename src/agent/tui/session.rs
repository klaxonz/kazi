use std::sync::Arc;

use super::commands::BUSY_TEXT;
use super::transcript::{Level, TaskReceipt};
use super::{Agent, Screen};

#[cfg(test)]
use super::transcript::{TaskCheck, TaskStatus};

pub(super) fn save_history(name: &str, agent: &Agent) -> Result<(), String> {
    crate::agent::session::save(name, agent.history.system.as_deref(), &agent.history.msgs)
        .map(|_| ())
        .map_err(|error| format!("Could not save {name}. {error}"))
}

pub(super) fn name_taken(name: &str) -> bool {
    crate::agent::session::sessions_dir().is_ok_and(|dir| {
        ["json", "branch", "state"]
            .iter()
            .any(|ext| dir.join(format!("{name}.{ext}")).exists())
    })
}

fn retry_hint(error: String) -> String {
    format!("{error}. Retry with /save or use /export <path>.")
}

impl Screen {
    pub(super) fn save_now(&mut self, agent: &Agent) -> Result<(), String> {
        let result = save_history(&self.session_name, agent).and(self.save_state());
        self.save_failed = result.is_err();
        result.map_err(retry_hint)
    }

    pub(super) fn ensure_saved(&mut self, agent: &Agent) -> Result<(), String> {
        if self.save_failed {
            self.save_now(agent)?;
        }
        self.save_state()
    }

    pub(super) fn saved(&mut self, result: Result<(), String>) {
        let failed = result.is_err();
        if let Err(error) = result {
            self.queue_paused |= !self.queued.is_empty();
            if !self.save_failed {
                self.push_notice(Level::Warn, retry_hint(error));
            }
        } else if self.save_failed {
            self.flash("Session saved");
        }
        self.save_failed = failed;
    }

    pub(super) fn change_session(&mut self, name: String) {
        if self.session_name != name {
            let old = std::mem::replace(&mut self.session_name, name);
            let pending = std::mem::take(&mut self.queued);
            let draft = std::mem::take(&mut self.input);
            if !self.state.persist_queue && (!pending.is_empty() || !draft.text.is_empty()) {
                self.parked.insert(old, (pending, draft));
            }
            if let Some((pending, draft)) = self.parked.remove(&self.session_name) {
                self.queued = pending;
                self.input = draft;
            } else {
                self.input =
                    super::Input::with_history(crate::agent::console::load_input_history());
            }
            self.todos.clear();
            self.state.inflight = None;
            self.state.step = false;
            self.current_task = 0;
        }
        self.queue_paused = !self.queued.is_empty();
        self.arguments = None;
        self.feedback = None;
        self.search = Default::default();
        self.highlight.set(None);
        self.focus_input();
        self.scroll_to_bottom();
    }
}

/// Mutable session view the in-TUI slash commands act on.
pub struct SessionState {
    pub cfg: crate::config::Config,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub session_name: String,
    /// Where `cfg` came from, so `/theme` and `/details` can be remembered.
    pub config_file: Option<std::path::PathBuf>,
    /// The session's background jobs. A clone of the agent's table, kept here
    /// so `/jobs` works while a task holds the agent (and so a provider
    /// rebuild, which clones the context, keeps the same table).
    pub jobs: Option<Arc<crate::tools::jobs::JobTable>>,
}

/// Paint a resumed session's conversation into the transcript.
pub(super) fn replay_history(screen: &mut Screen, agent: &Agent) {
    const TAIL: usize = 20;
    let msgs = &agent.history.msgs;
    if msgs.is_empty() {
        return;
    }
    let start = msgs.len().saturating_sub(TAIL);
    let range = if start == 0 {
        format!("{} messages", msgs.len())
    } else {
        format!("last {TAIL} of {} messages", msgs.len())
    };
    screen
        .transcript
        .push_rule(format!("{} · {range}", screen.session_name));
    // The replay limit applies to messages. Clipping their text here would
    // make matches past the preview impossible to open in the reader.
    for m in &msgs[start..] {
        match m.role {
            crate::llm::Role::User => screen.transcript.push_user(m.text()),
            crate::llm::Role::Assistant => {
                if !m.text().trim().is_empty() {
                    screen.transcript.push_assistant(m.text());
                }
                for call in &m.tool_calls {
                    screen.transcript.start_tool(
                        &call.id,
                        &call.name,
                        crate::tools::call_summary(call),
                    );
                }
            }
            // At the start of a partial replay the invocation can be outside
            // the window. The result is still readable under a generic label.
            crate::llm::Role::Tool => screen.transcript.finish_tool(
                m.tool_call_id.as_deref().unwrap_or_default(),
                "tool",
                m.is_error,
                m.text(),
                None,
                0,
            ),
            crate::llm::Role::System => {}
        }
    }
    screen
        .transcript
        .abandon_running("No result recorded in this session");
}

pub(super) async fn resume_session(
    screen: &mut Screen,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &mut SessionState,
    prefix: &str,
) -> Result<(), String> {
    let mut guard = slot.lock().await;
    let a = guard.as_mut().ok_or_else(|| BUSY_TEXT.to_string())?;
    screen.ensure_saved(a)?;
    let (name, text) = if matches!(screen.overlay, Some(super::Overlay::Sessions(_))) {
        crate::agent::console::resume_exact(a, prefix)
    } else {
        crate::agent::console::resume_text(a, prefix).await
    };
    let Some(name) = name else {
        return Err(text);
    };
    if let Some(cp) = &a.ctx.checkpointing {
        cp.identify(&name);
    }
    a.reset_context_ledger();
    if let Some(jobs) = &sess.jobs {
        jobs.stop_all();
    }
    sess.session_name = name.clone();
    screen.change_session(name);
    screen.est_tokens = a.history.estimate_tokens();
    screen.transcript.clear();
    screen.last_task = None;
    replay_history(screen, a);
    if screen.state.enabled {
        screen.restore_state(a);
    }
    drop(guard);
    screen.scroll_to_bottom();
    Ok(())
}

/// Export the live conversation as markdown (same shape as `kazi export`).
pub(super) fn export_session(agent: &Agent, sess: &SessionState, arg: &str) -> String {
    let file = crate::agent::session::SessionFile {
        version: 1,
        name: sess.session_name.clone(),
        system: agent.history.system.clone(),
        messages: agent.history.msgs.clone(),
        saved_at: crate::agent::session::now_secs(),
    };
    let md = crate::agent::session::export_markdown(&file);
    let path = if arg.is_empty() {
        std::path::PathBuf::from(format!("{}.md", sess.session_name))
    } else {
        std::path::PathBuf::from(arg)
    };
    match std::fs::write(&path, md) {
        Ok(()) => format!("exported session to {}", path.display()),
        Err(e) => format!("export failed: {e}"),
    }
}

/// Export one in-memory task receipt as a reviewable Markdown change set.
/// `arg` includes the `task` keyword. An omitted id selects the newest task,
/// a numeric id selects that receipt, and a non-numeric remainder is a path
/// for the newest receipt.
pub(super) fn export_task(screen: &Screen, arg: &str) -> String {
    let rest = arg.strip_prefix("task").unwrap_or("").trim_start();
    let first_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let first = &rest[..first_end];
    let tail = rest[first_end..].trim();
    let (id, path) = match first.parse::<u64>() {
        Ok(id) => (Some(id), tail),
        Err(_) if !first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()) => {
            return "invalid task number".into()
        }
        Err(_) => (None, rest),
    };
    let receipt = match id {
        Some(id) => screen.transcript.task_receipt(id),
        None => screen.transcript.last_task_receipt(),
    };
    let Some(receipt) = receipt else {
        return id.map_or_else(
            || "no task receipt in this conversation view".to_string(),
            |id| format!("no task receipt #{id} in this conversation view"),
        );
    };
    let path = if path.is_empty() {
        std::path::PathBuf::from(format!("task-{}.md", receipt.id))
    } else {
        std::path::PathBuf::from(path)
    };
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut file| file.write_all(task_markdown(receipt).as_bytes()))
    {
        Ok(()) => format!("exported task {} to {}", receipt.id, path.display()),
        Err(error) => format!("export failed for {}: {error}", path.display()),
    }
}

fn literal(out: &mut String, language: &str, value: &str) {
    use std::fmt::Write as _;
    let mut fence = 3;
    for line in value.lines() {
        fence = fence.max(1 + line.trim_start().bytes().take_while(|b| *b == b'`').count());
    }
    let marker = "`".repeat(fence);
    let _ = writeln!(
        out,
        "{marker}{language}\n{}\n{marker}\n",
        value.trim_end_matches('\n')
    );
}

pub(super) fn task_markdown(receipt: &TaskReceipt) -> String {
    use std::fmt::Write as _;

    let mut out = format!(
        "# kazi task {}\n\n## Outcome\n{}\n\n",
        receipt.id,
        receipt.outcome()
    );
    out.push_str("## Goal\n\n");
    literal(&mut out, "text", &receipt.goal);
    if receipt.audit.queued {
        out.push_str("Started from the queue.\n\n");
    }
    if let Some(epoch) = receipt.audit.epoch {
        let _ = writeln!(out, "Checkpoint epoch {epoch}.\n");
    }
    if let Some((boundary, dropped)) = receipt.audit.boundary {
        let _ = writeln!(out, "History before submission held {boundary} messages, with {dropped} earlier messages trimmed.\n");
    }
    if !receipt.audit.notes.is_empty() {
        out.push_str("## Activity and approvals\n\n");
        for note in &receipt.audit.notes {
            literal(&mut out, "text", note);
        }
    }
    let _ = writeln!(out, "## Elapsed\n\n{:.1}s\n", receipt.elapsed.as_secs_f64());
    match &receipt.check {
        Some(check) => {
            let result = if check.passed { "passed" } else { "failed" };
            let _ = writeln!(out, "## Check\n\nCheck {result}.\n");
            literal(&mut out, "sh", &check.command);
        }
        None => out.push_str("## Check\n\nNo configured check ran.\n\n"),
    }
    if let Some(failure) = receipt.status.failure() {
        out.push_str("## Failure\n\n");
        literal(&mut out, "text", &failure.reason);
        let _ = writeln!(out, "{}\n", failure.hint);
    }
    let Some(changes) = &receipt.changes else {
        out.push_str("## Changes\n\nNo recorded file changes.\n");
        return out;
    };
    let state = if receipt.undone {
        "reverted"
    } else {
        "captured at task completion"
    };
    let _ = writeln!(
        out,
        "## Changes\n\nCheckpoint {} · {state} · {} file(s)\n",
        changes.epoch,
        changes.files.len()
    );
    if changes.historical() {
        out.push_str("Archived checkpoint. Task undo is available only in the original session and launch.\n\n");
    }
    for file in &changes.files {
        literal(&mut out, "diff", &file.unified_diff());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::{screen_text, stub_agent, test_screen};
    use super::*;

    #[test]
    fn failed_saves_are_visible_until_a_successful_retry() {
        for saved_before in [false, true] {
            let mut screen = test_screen();
            if saved_before {
                screen.saved(Ok(()));
            }
            assert!(!screen.save_failed);
            screen.saved(Err("Disk full".into()));
            screen.saved(Err("Disk full".into()));
            assert!(screen.save_failed);
            assert_eq!(screen_text(&screen).matches("Disk full").count(), 1);
            assert!(screen_text(&screen).contains("/export"));
            screen.saved(Ok(()));
            assert_eq!(screen.feedback_text(), Some("Session saved"));
            assert!(!screen.save_failed);
            screen.saved(Err("New failure".into()));
            assert!(screen_text(&screen).contains("New failure"));
        }
    }

    #[test]
    fn retry_saves_the_current_history_after_an_io_error() {
        let mut screen = test_screen();
        let mut agent = stub_agent();
        agent.history.push(crate::llm::Message::user("one"));
        let name = format!("save-retry-{}", std::process::id());
        screen.session_name = name.clone();
        screen.save_now(&agent).unwrap();
        let path = crate::agent::session::sessions_dir()
            .unwrap()
            .join(format!("{name}.json"));
        agent.history.push(crate::llm::Message::assistant("two"));
        screen.session_name = format!("{name}.json/unwritable");
        assert!(screen.save_now(&agent).unwrap_err().contains("/save"));
        assert!(screen.save_failed);
        assert_eq!(
            crate::agent::session::load(&name).unwrap().messages.len(),
            1
        );
        screen.session_name = name.clone();
        screen.ensure_saved(&agent).unwrap();
        assert!(!screen.save_failed);
        assert_eq!(
            crate::agent::session::load(&name).unwrap().messages,
            agent.history.msgs
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn replay_shows_one_heading_and_the_actual_tail() {
        let mut agent = stub_agent();
        let mut screen = test_screen();
        replay_history(&mut screen, &agent);
        assert!(screen.transcript.is_empty());
        for index in 1..=22 {
            agent
                .history
                .push(crate::llm::Message::user(format!("task {index:02}")));
        }
        replay_history(&mut screen, &agent);
        let text = screen_text(&screen);
        assert_eq!(text.matches("sess · last 20 of 22 messages").count(), 1);
        assert!(!text.contains("task 02"));
        assert!(text.contains("task 03") && text.contains("task 22"));
    }

    #[test]
    fn replay_keeps_searchable_output_beyond_previews_and_call_order() {
        use crate::llm::{Message, ToolCall};
        let mut agent = stub_agent();
        let mut screen = test_screen();
        let calls = ["a", "b"]
            .into_iter()
            .map(|id| ToolCall {
                id: id.into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": id}),
            })
            .collect();
        agent
            .history
            .push(Message::assistant_with_calls(None, calls));
        agent.history.push(Message::tool_result(
            "b",
            format!("{}output end", "content\n".repeat(100)),
            false,
        ));
        agent
            .history
            .push(Message::tool_result("a", "first result", false));
        agent.history.push(Message::assistant(format!(
            "{}answer end",
            "row\n".repeat(80)
        )));
        replay_history(&mut screen, &agent);
        assert_eq!(screen.transcript.tool_at(1).unwrap().output, "first result");
        assert_eq!(screen.transcript.visible_owner(2), 1);
        assert_eq!(screen.transcript.search("output end")[0].entry, 2);
        assert_eq!(screen.transcript.search("answer end")[0].entry, 3);
    }

    #[test]
    fn switching_sessions_restores_only_its_own_draft_and_pauses_pending_tasks() {
        let mut screen = test_screen();
        screen.queued.push_back("review".into());
        screen.input.set_text("原来的草稿".into());
        screen.input.left();
        let cursor = screen.input.cursor;
        screen.change_session("another".into());
        assert!(screen.queued.is_empty() && screen.input.text.is_empty());
        screen.input.set_text("second draft".into());
        screen.change_session("sess".into());
        assert_eq!(screen.input.text, "原来的草稿");
        assert_eq!(screen.input.cursor, cursor);
        assert!(screen.queue_paused);
        assert_eq!(screen.next_queued_task(), None);
        screen.queue_paused = false;
        assert_eq!(screen.next_queued_task().as_deref(), Some("review"));
        screen.change_session("another".into());
        assert_eq!(screen.input.text, "second draft");
        assert!(screen.queued.is_empty());
    }

    #[test]
    fn task_export_writes_goal_result_and_check_to_markdown() {
        let mut screen = test_screen();
        screen.transcript.push_task_receipt(TaskReceipt {
            audit: Default::default(),
            id: 7,
            goal: "fix the flaky test".into(),
            elapsed: std::time::Duration::from_secs(2),
            status: TaskStatus::Completed,
            check: Some(TaskCheck {
                command: "cargo test flaky".into(),
                passed: true,
            }),
            changes: None,
            undone: false,
        });
        let path = std::env::temp_dir().join(format!("kazi-task-export-{}.md", std::process::id()));
        let message = export_task(&screen, &format!("task 7 {}", path.display()));
        assert!(message.contains("exported task 7"), "{message}");
        let markdown = std::fs::read_to_string(&path).unwrap();
        assert!(markdown.contains("# kazi task 7"));
        assert!(markdown.contains("fix the flaky test"));
        assert!(markdown.contains("Check passed."));
        assert!(markdown.contains("```sh\ncargo test flaky\n```"));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn malformed_resume_preserves_the_active_session_and_view() {
        let name = format!("malformed-tui-resume-test-{}", std::process::id());
        let path = crate::agent::session::save(&name, None, &[]).unwrap();
        std::fs::write(&path, "malformed session").unwrap();

        let mut agent = stub_agent();
        agent
            .history
            .msgs
            .push(crate::llm::Message::user("my active conversation"));
        let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
        let mut screen = test_screen();
        screen.transcript.push_user("my active conversation");
        screen.scroll_to_entry(0);
        screen.new_lines.set(4);
        screen.est_tokens = 37;
        let transcript = screen_text(&screen);
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: None,
            model: None,
            session_name: screen.session_name.clone(),
            config_file: None,
            jobs: None,
        };

        let result = resume_session(&mut screen, &slot, &mut sess, &name).await;
        std::fs::remove_file(path).unwrap();

        assert!(result.unwrap_err().contains("malformed"));
        let guard = slot.lock().await;
        let history = &guard.as_ref().unwrap().history;
        assert_eq!(history.msgs.len(), 1);
        assert_eq!(history.msgs[0].text(), "my active conversation");
        assert_eq!(sess.session_name, "sess");
        assert_eq!(screen.session_name, "sess");
        assert_eq!(screen_text(&screen), transcript);
        assert_eq!(screen.reading.get().unwrap().entry, 0);
        assert_eq!(screen.new_lines.get(), 4);
        assert_eq!(screen.est_tokens, 37);
    }
}
