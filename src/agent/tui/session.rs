use std::sync::Arc;

use super::commands::BUSY_TEXT;
use super::transcript::Level;
use super::{first_lines, Agent, Screen};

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

/// Best-effort persistence of one `[ui]` setting. Returns "" when there is no
/// config file behind this session (a library embedder), " · saved" on success,
/// or a warning suffix when the file could not be rewritten.
pub(super) fn persist_note(sess: &SessionState, key: &str, value: &str) -> String {
    let Some(path) = sess.config_file.as_ref() else {
        return String::new();
    };
    match crate::config::set_ui_setting(path, key, value) {
        Ok(()) => " · saved".to_string(),
        Err(e) => format!(" · not saved ({e})"),
    }
}

/// Paint a resumed session's conversation into the transcript.
pub(super) fn replay_history(screen: &mut Screen, agent: &Agent) {
    const TAIL: usize = 20;
    let msgs = &agent.history.msgs;
    if msgs.is_empty() {
        return;
    }
    let start = msgs.len().saturating_sub(TAIL);
    screen.transcript.push_rule(format!(
        "replaying the last {} messages",
        msgs.len() - start
    ));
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
) {
    let mut guard = slot.lock().await;
    let Some(a) = guard.as_mut() else {
        drop(guard);
        screen.show_text(BUSY_TEXT);
        return;
    };
    let (name, text) = crate::agent::console::resume_text(a, prefix).await;
    if let Some(name) = name {
        if let Some(cp) = &a.ctx.checkpointing {
            cp.identify(&name);
        }
        sess.session_name = name.clone();
        screen.session_name = name;
    }
    screen.est_tokens = a.history.estimate_tokens();
    screen.transcript.clear();
    replay_history(screen, a);
    drop(guard);
    screen.show_text(text);
    screen.scroll_to_bottom();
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
