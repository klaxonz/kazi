use std::sync::Arc;

use super::commands::BUSY_TEXT;
use super::transcript::Level;
use super::{first_lines, Agent, Screen};

pub(super) fn save_history(name: &str, agent: &Agent) -> Result<(), String> {
    crate::agent::session::save(name, agent.history.system.as_deref(), &agent.history.msgs)
        .map(|_| ())
        .map_err(|error| format!("Could not save {name}. {error}"))
}

fn retry_hint(error: String) -> String {
    format!("{error}. Retry with /save or use /export <path>.")
}

impl Screen {
    pub(super) fn save_now(&mut self, agent: &Agent) -> Result<(), String> {
        let result = save_history(&self.session_name, agent);
        self.save_failed = result.is_err();
        result.map_err(retry_hint)
    }

    pub(super) fn ensure_saved(&mut self, agent: &Agent) -> Result<(), String> {
        if self.save_failed {
            self.save_now(agent)?;
        }
        Ok(())
    }

    pub(super) fn saved(&mut self, result: Result<(), String>) {
        let failed = result.is_err();
        if let Err(error) = result {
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
            if !pending.is_empty() || !draft.text.is_empty() {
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
        }
        self.queue_paused = !self.queued.is_empty();
        self.arguments = None;
        self.feedback = None;
        self.search_hits.borrow_mut().clear();
        self.highlight.set(None);
        self.focus_input();
        self.reading.set(None);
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
    for m in &msgs[start..] {
        match m.role {
            crate::llm::Role::User => screen.transcript.push_user(first_lines(m.text(), 30)),
            crate::llm::Role::Assistant => {
                let text = m.text().trim();
                if !text.is_empty() {
                    screen.transcript.push_assistant(first_lines(text, 60));
                }
                for tc in &m.tool_calls {
                    screen.transcript.push_notice(
                        Level::Info,
                        format!("→ {} {}", tc.name, crate::tools::call_summary(tc)),
                    );
                }
            }
            crate::llm::Role::Tool => screen.transcript.push_notice(
                if m.is_error {
                    Level::Error
                } else {
                    Level::Info
                },
                format!(
                    "{} {}",
                    if m.is_error { "tool failed:" } else { "tool:" },
                    first_lines(m.text(), 6)
                ),
            ),
            crate::llm::Role::System => {}
        }
    }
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
    sess.session_name = name.clone();
    screen.change_session(name);
    screen.est_tokens = a.history.estimate_tokens();
    screen.transcript.clear();
    screen.last_task = None;
    replay_history(screen, a);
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
        screen.scroll.set(9);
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
        assert_eq!(screen.scroll.get(), 9);
        assert_eq!(screen.new_lines.get(), 4);
        assert_eq!(screen.est_tokens, 37);
    }
}
