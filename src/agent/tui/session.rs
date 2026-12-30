use std::sync::Arc;

use super::commands::BUSY_TEXT;
use super::transcript::{Level, TaskReceipt};
use super::{overlay::OutputView, Overlay};
use super::{Agent, Screen};
use crate::agent::context::History;
use crate::agent::session as store;
use std::path::Path;

#[derive(Debug, Clone)]
pub(super) enum Switch {
    Busy(String),
    Project(String, String),
    Reload,
}

impl Switch {
    pub(super) fn keys(&self) -> &'static str {
        match self {
            Self::Busy(_) => "w wait · s stop and switch · p preview · Esc cancel",
            Self::Project(..) => "o original · h copy here · p preview · Esc cancel",
            Self::Reload => "y reload · Esc keep local",
        }
    }
}

impl Screen {
    pub(super) fn ask_switch(&mut self, choice: Switch) {
        let text = match &choice {
            Switch::Busy(id) => format!("Task running. Switch to {id}?\n\nw  Wait for completion\ns  Stop this task, then switch\np  Read-only preview\nEsc  Cancel"),
            Switch::Project(id, root) => format!("Open {id}\n\nCurrent project   {}\nSaved project     {root}\n\no  Continue in the saved project\nh  Copy chat into the current project\np  Read-only preview\nEsc  Cancel\n\nNo files or queued tasks are copied. Automatic approval resets.",self.cwd),
            Switch::Reload => "Reload from disk and discard local changes to this chat, draft and queue?\nUse /saveas NAME to keep a separate copy first.".to_string(),
        };
        let mut view = OutputView::report("Switch session", text);
        view.switch = Some(choice);
        self.push_overlay(Overlay::Output(view));
    }
    pub(super) fn preview_chat(&mut self, id: &str) {
        match store::load(id) {
            Ok(file) => self.report("Read-only preview", store::export_markdown(&file)),
            Err(e) => self.flash(e.to_string()),
        }
    }
    pub(super) fn enter_project(&mut self, a: &Agent, sess: &mut SessionState) {
        if let Some(jobs) = &sess.jobs {
            jobs.stop_all();
        }
        sess.jobs = a.ctx.jobs.clone();
        a.ctx.permission.reset_session();
        self.mode = a.ctx.permission.get();
        self.cwd = a.ctx.cwd.display().to_string();
        self.git_branch = None;
        self.customs = crate::agent::custom::discover(&a.ctx.cwd);
        self.skill_menu = Default::default();
        self.skill = None;
        self.mentions = Default::default();
        self.attach = Default::default();
        self.shell = Default::default();
        self.recent_sessions = Default::default();
        self.hidden_chat = false;
        self.pending_switch = None;
        self.todos.clear();
        self.planning = Default::default();
        self.goal = None;
        self.goal_launch = false;
        self.goal_active = false;
        self.preference_turn.clear();
        self.last_task = None;
        if let Some(cp) = &a.ctx.checkpointing {
            cp.identify(&self.session_name);
        }
    }
}

/// Keep unsent content out of both conversation files and the search index.
/// Only a session without a backing file needs its history kept here too.
pub(super) struct ParkedSession {
    queued: std::collections::VecDeque<super::state::FollowUp>,
    input: super::Input,
    history: Option<History>,
    root: String,
}

fn stored(name: &str) -> bool {
    crate::agent::session::validate_name(name).is_ok()
        && crate::agent::session::sessions_dir()
            .is_ok_and(|dir| dir.join(format!("{name}.json")).exists())
}

#[cfg(test)]
use super::transcript::{TaskCheck, TaskStatus};

pub(super) fn name_taken(name: &str) -> bool {
    crate::agent::session::name_exists(name)
}

fn retry_hint(error: String) -> String {
    format!("{error}. Retry with /save or use /export <path>.")
}

impl Screen {
    pub(super) fn save_now(&mut self, agent: &Agent) -> Result<(), String> {
        self.cwd = agent.ctx.cwd.display().to_string();
        let result = self.write_bundle(Some(agent), true);
        self.save_failed = result.is_err();
        if self.rewind_conflict {
            result
        } else {
            result.map_err(retry_hint)
        }
    }

    pub(super) fn autosave(
        &mut self,
        agent: &Agent,
        external: &impl Fn(&str, &Agent) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.state.enabled {
            self.write_bundle(Some(agent), false)
        } else {
            external(&self.session_name, agent)
        }
    }

    pub(super) fn ensure_saved(&mut self, agent: &Agent) -> Result<(), String> {
        if self.save_failed || self.rewind_conflict {
            self.save_now(agent)?;
        }
        self.save_state()?;
        // Both /new and /resume replace the agent history before changing
        // the screen. Capture it only for unsaved sessions with pending work.
        self.state.pending_history = (!self.state.persist_queue
            && (!self.queued.is_empty() || self.input.has_unsent())
            && !stored(&self.session_name))
        .then(|| agent.history.clone());
        Ok(())
    }

    pub(super) fn memory_sessions(&self) -> Vec<String> {
        self.parked
            .iter()
            .filter(|(_, state)| state.history.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub(super) fn saved(&mut self, result: Result<(), String>) {
        let failed = result.is_err();
        if let Err(error) = result {
            self.queue_paused |= !self.queued.is_empty();
            if self.rewind_conflict {
                self.push_notice(Level::Warn, error);
            } else if !self.save_failed {
                self.push_notice(Level::Warn, retry_hint(error));
            }
        } else if self.save_failed {
            self.flash("Session saved");
        }
        self.save_failed = failed;
    }

    pub(super) fn change_session(&mut self, name: String) {
        self.workers = Default::default();
        if self.rewind_conflict {
            self.save_failed = false;
        }
        self.rewind_conflict = false;
        if self.session_name != name {
            self.btw.close();
            self.delivery.choice = None;
            let old = std::mem::replace(&mut self.session_name, name);
            self.remember_reading_position(&old);
            self.previous_session = Some(old.clone());
            let pending = std::mem::take(&mut self.queued);
            let mut draft = std::mem::take(&mut self.input);
            draft.restore_draft();
            draft.cancel_history();
            if !self.state.persist_queue && (!pending.is_empty() || draft.has_unsent()) {
                self.parked.insert(
                    old,
                    ParkedSession {
                        root: self.cwd.clone(),
                        queued: pending,
                        input: draft,
                        history: self.state.pending_history.take(),
                    },
                );
            }
            if let Some(parked) = self.parked.remove(&self.session_name) {
                self.queued = parked.queued;
                self.input = parked.input;
                self.input.history = crate::agent::console::load_entries();
            } else {
                self.input = super::Input::with_history(crate::agent::console::load_entries());
            }
            self.todos.clear();
            self.planning = Default::default();
            self.state.reset_for_switch();
            self.current_task = 0;
        }
        self.queue_paused = !self.queued.is_empty();
        self.arguments = None;
        self.feedback = None;
        self.search = Default::default();
        self.match_query = None;
        self.highlight.set(None);
        self.focus_input();
        self.scroll_to_bottom();
    }
}

/// Mutable session view the in-TUI slash commands act on.
#[derive(Clone)]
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
    // Reuse the transcript's bounded history instead of hiding earlier
    // results from Ctrl+F behind a second, smaller replay limit.
    const TAIL: usize = super::transcript::MAX_ENTRIES - 1;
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
    if start > 0 || !screen.has_generated_name() {
        screen
            .transcript
            .push_rule(format!("{} · {range}", screen.session_name));
    }
    // The replay limit applies to messages. Clipping their text here would
    // make matches past the preview impossible to open in the reader.
    for m in &msgs[start..] {
        match m.role {
            // The check already has its own status in the receipt. Do not
            // manufacture a new question between that receipt and its tools.
            crate::llm::Role::User if m.check_feedback => continue,
            crate::llm::Role::User if m.steering => screen.transcript.push_steering(m.text()),
            crate::llm::Role::User => {
                screen.transcript.merge_summaries();
                screen.transcript.push_user_at(
                    if m.text() == super::recovery::CONTINUE_PROMPT {
                        "Continue"
                    } else {
                        m.text()
                    },
                    m.timestamp,
                )
            }
            crate::llm::Role::Assistant => {
                screen.transcript.start_round();
                for segment in &m.summaries {
                    screen.transcript.summary_delta(segment);
                    screen.transcript.finish_summary();
                }
                if !m.text().trim().is_empty() {
                    screen.transcript.push_assistant_at(m.text(), m.timestamp);
                }
                for call in &m.tool_calls {
                    screen.transcript.start_tool(
                        &call.id,
                        &call.name,
                        crate::tools::call_summary(call),
                    );
                    screen.transcript.describe_call(
                        &call.id,
                        crate::tools::call_intent(call),
                        crate::tools::call_arguments(call),
                    );
                }
            }
            // At the start of a partial replay the invocation can be outside
            // the window. The result is still readable under a generic label.
            crate::llm::Role::Tool => {
                let id = m.tool_call_id.as_deref().unwrap_or_default();
                let record = m
                    .command_record
                    .clone()
                    .or_else(|| screen.transcript.legacy_command_record(id, m.text()));
                if let Some(record) = record {
                    if !record.source.is_empty() {
                        screen.transcript.record_command(&record, None);
                    }
                    screen.transcript.finish_tool_with_preview(
                        id,
                        "run_command",
                        super::transcript::ToolReport {
                            is_error: m.is_error,
                            preview: String::new(),
                            output: String::new(),
                            diff: None,
                            elapsed_ms: record.elapsed_ms,
                            command_record: Some(record),
                        },
                    );
                } else {
                    screen
                        .transcript
                        .finish_tool(id, "tool", m.is_error, m.text(), None, 0);
                }
            }
            crate::llm::Role::System => {}
        }
    }
    screen.transcript.merge_summaries();
    screen
        .transcript
        .abandon_running("No result recorded in this session");
}

/// A viewport index is invalid once tools and receipts are replayed.
/// Save a small marker relative to the conversation instead of copying
/// transcripts. Discard it if another process changed the selected turn.
pub(super) struct ReadingMark {
    from_end: usize,
    fingerprint: u64,
    offset: usize,
    query: Option<String>,
}

fn fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut state = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut state);
    state.finish()
}

impl Screen {
    fn remember_reading_position(&mut self, name: &str) {
        self.reading_marks.remove(name);
        let hit = self.selected_hit();
        let reading = self.reading.get();
        let Some(entry) = hit.or_else(|| reading.map(|r| r.entry)) else {
            return;
        };
        let Some((from_end, (index, _, text))) = self
            .transcript
            .chat_turns()
            .rev()
            .enumerate()
            .take_while(|(_, (i, _, _))| *i >= entry)
            .last()
        else {
            return;
        };
        let offset = reading.filter(|r| r.entry == index).map_or(0, |r| r.offset);
        let query = hit
            .filter(|&h| h == index && !self.search.query.is_empty())
            .map(|_| self.search.query.clone());
        self.reading_marks.insert(
            name.to_string(),
            ReadingMark {
                from_end,
                fingerprint: fingerprint(text),
                offset,
                query,
            },
        );
    }

    fn restore_reading_position(&mut self) {
        self.scroll_to_bottom();
        let Some(mark) = self.reading_marks.remove(&self.session_name) else {
            return;
        };
        let Some((index, _, text)) = self.transcript.chat_turns().rev().nth(mark.from_end) else {
            return;
        };
        if fingerprint(text) != mark.fingerprint {
            return;
        }
        if let Some(term) = mark.query {
            if self.jump_to_session_entry(index, term) {
                return;
            }
        }
        let max = self
            .transcript
            .entry_rows(self.theme, self.body_width.get().max(10), index)
            .saturating_sub(1);
        self.position_row(index, mark.offset.min(max), 0);
    }

    /// A name-only match opens at the old reading position. A text match
    /// takes precedence, even when the selected session is already active.
    pub(super) fn show_session_match(&mut self, agent: &Agent, turn: usize, term: String) {
        use crate::llm::Role;
        let mut turns = agent.history.msgs.iter().filter(|m| {
            matches!(m.role, Role::User | Role::Assistant)
                && m.content.as_ref().is_some_and(|s| !s.is_empty())
        });
        let Some(message) = turns.nth(turn) else {
            self.flash("Session changed · search again");
            return;
        };
        let from_end = turns.count();
        let text = message.text();
        if term.is_empty() || !text.contains(&term) {
            self.flash("Session changed · search again");
            return;
        }
        let target = self
            .transcript
            .chat_turns()
            .rev()
            .nth(from_end)
            .filter(|(_, role, body)| *role == message.role && *body == text)
            .map(|(i, _, _)| i);
        if let Some(index) = target {
            if self.jump_to_session_entry(index, term.clone()) {
                return;
            }
        }
        // The message can predate the bounded transcript. Keep the live
        // history and tail intact and open the exact archived text instead.
        let mut reader = super::overlay::OutputView::report(&self.session_name, text.to_string());
        let _ = reader.search(&term);
        self.push_overlay(super::Overlay::Output(reader));
    }
}

/// Resolve against both catalogs before touching jobs, history, or drafts.
/// A browser selection is always exact, including after a file disappears.
fn resume_target(screen: &Screen, prefix: &str) -> Result<String, String> {
    if matches!(screen.overlay, Some(super::Overlay::Sessions(_)))
        || prefix == screen.session_name
        || screen.parked.contains_key(prefix)
    {
        return Ok(prefix.to_owned());
    }
    store::resolve_with(prefix, screen.memory_sessions())
}

pub(super) async fn resume_session(
    screen: &mut Screen,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &mut SessionState,
    prefix: &str,
) -> Result<(), String> {
    if screen.workspace.contains(prefix) && prefix != screen.session_name {
        screen.workspace.resume(prefix);
        return Ok(());
    }
    let name = resume_target(screen, prefix)?;
    if name == screen.session_name {
        return Ok(());
    }
    if screen.workspace.contains(&name) || (screen.busy && screen.workspace.enabled()) {
        screen.workspace.resume(&name);
        return Ok(());
    }
    if screen.busy {
        screen.ask_switch(Switch::Busy(name));
        return Err("Choose when to switch".into());
    }
    open_target(screen, slot, sess, &name, None, false).await
}

pub(super) async fn open_target(
    screen: &mut Screen,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &mut SessionState,
    id: &str,
    choice: Option<(&str, bool)>,
    reload: bool,
) -> Result<(), String> {
    let mut guard = slot.lock().await;
    let a = guard.as_mut().ok_or_else(|| BUSY_TEXT.to_string())?;
    let parked = screen.parked.get(id).and_then(|s| s.history.as_ref());
    let from_memory = parked.is_some();
    let (messages, project, prior) = if let Some(history) = parked {
        if stored(id) {
            return Err(format!(
                "A saved session now uses {id}. Your local draft is still in memory."
            ));
        }
        (
            history.msgs.clone(),
            Some(screen.parked[id].root.clone()),
            None,
        )
    } else {
        let file = store::load(id).map_err(|e| format!("resume failed: {e}"))?;
        let project = store::session_cwd(&file);
        (Vec::new(), project, Some(file))
    };
    let origin = project.as_deref().unwrap_or("Unknown project");
    let different = project
        .as_deref()
        .is_none_or(|p| !store::same_project(Path::new(p), &a.ctx.cwd));
    if different && choice.is_none() {
        screen.ask_switch(Switch::Project(id.to_owned(), origin.into()));
        return Err("Choose a project".into());
    }
    if choice.is_some_and(|(root, _)| root != origin) {
        return Err("Project changed. Reopen the session.".into());
    }
    let copy = choice.is_some_and(|(_, copy)| copy);
    let root = if copy || !different {
        a.ctx.cwd.as_path()
    } else {
        Path::new(origin)
    };
    let mut next = a.for_project(&sess.cfg, root).map_err(|e| e.to_string())?;
    if let Some(file) = prior {
        next.resume_context(&file);
        next.history.msgs = file.messages;
    } else {
        next.history.msgs = messages;
        if let Some(h) = parked {
            crate::agent::archive::carry_summary(&mut next.history.system, h.system.as_deref());
            next.history.pinned = h.pinned.clone();
            next.history.head_dropped = h.head_dropped;
        }
    }
    if !reload {
        screen.ensure_saved(a)?;
    }
    let name = if copy {
        store::copy_chat(
            id,
            None,
            &next.ctx.cwd,
            next.history.system.as_deref(),
            &next.history.msgs,
            &screen.parked.keys().cloned().collect::<Vec<_>>(),
        )?
    } else {
        id.to_owned()
    };
    // Recheck after building the project context, before dropping the old view.
    let _lock = store::lock().map_err(|e| e.to_string())?;
    if from_memory && !copy {
        if stored(&name) {
            return Err("This ID was just taken. Your draft is still in memory.".into());
        }
    } else {
        let current = store::load(&name).map_err(|e| e.to_string())?;
        if current.messages != next.history.msgs
            || store::session_cwd(&current)
                .is_none_or(|p| !store::same_project(Path::new(&p), &next.ctx.cwd))
        {
            return Err("Session changed. Reopen it to review the latest conversation.".into());
        }
    }
    if reload {
        screen.input = super::Input::with_history(crate::agent::console::load_entries());
        screen.queued.clear();
        screen.state.reset_for_switch();
        screen.save_failed = false;
    }
    *a = next;
    sess.session_name = name.clone();
    screen.change_session(name);
    screen.enter_project(a, sess);
    screen.sync_context(a);
    screen.transcript.clear();
    screen.transcript.set_summary_display(sess.cfg.ui.summaries);
    replay_history(screen, a);
    if screen.state.enabled {
        screen.restore_state_locked(a);
    }
    screen.restore_reading_position();
    Ok(())
}

/// Export the live conversation as markdown (same shape as `kazi export`).
pub(super) fn export_session(agent: &Agent, sess: &SessionState, arg: &str) -> String {
    let file = crate::agent::session::SessionFile {
        meta: Default::default(),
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
    let path = agent.ctx.cwd.join(path);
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
    let path = Path::new(&screen.cwd).join(path);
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
    let commands = receipt.command_summary();
    if !commands.is_empty() {
        let _ = writeln!(out, "## Commands\n\n{commands}\n");
    }
    out.push_str("## Goal\n\n");
    literal(&mut out, "text", &receipt.goal);
    if receipt.audit.rewound {
        out.push_str("This task was removed from the conversation by /rewind.\n\n");
    }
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
        None if receipt.audit.check_configured => {
            out.push_str(&format!("## Check\n\n{}.\n\n", receipt.unrun_check()))
        }
        None => {}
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

    #[tokio::test]
    async fn rewind_rebuilds_the_chat_and_archives_the_task_without_a_retry_target() {
        use crate::agent::tui::commands::run_command;
        use crate::agent::tui::transcript::TaskStatus;
        use crate::llm::Message;
        use crate::tools::checkpoint::Checkpointing;

        let mut screen = test_screen();
        let mut agent = stub_agent();
        let name = format!(
            "tui-rewind-{}-{}",
            std::process::id(),
            crate::agent::session::now_secs()
        );
        let root = std::env::temp_dir().join(&name);
        std::fs::create_dir(&root).unwrap();
        screen.session_name = name.clone();
        let cp = Arc::new(Checkpointing::new(root.join("checkpoints")));
        cp.identify(&name);
        agent.ctx.checkpointing = Some(cp.clone());
        screen.restore_state(&agent);
        for (id, goal) in [(1, "keep me"), (2, "removed prompt")] {
            let epoch = cp.open_task_epoch(goal, agent.history.msgs_len(), 0);
            agent.history.push(Message::user(goal));
            screen.current_task = id;
            screen.last_task = Some(goal.into());
            screen.audit.epoch = Some(epoch);
            screen.audit.boundary = Some((id as usize - 1, 0));
            screen.transcript.push_user(goal);
            screen.show_task_result(TaskStatus::Completed, None);
        }
        screen.input.set_text("unsent".into());
        screen.search.query = "removed".into();
        screen.save_now(&agent).unwrap();
        let mut session = SessionState {
            cfg: Default::default(),
            model: None,
            provider: None,
            session_name: name.clone(),
            config_file: None,
            jobs: None,
        };
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
        run_command(
            "rewind 1",
            &mut screen,
            &slot,
            &mut session,
            &Default::default(),
            &tx,
        )
        .await;
        let mut agent = slot.lock().await.take().unwrap();
        assert_eq!(agent.history.msgs_len(), 2);
        use super::super::overlay::rewind::{Action, Scope};
        screen.handle_history_action(&mut agent, Action::Review(1), &session);
        screen.handle_history_action(&mut agent, Action::Apply(1, Scope::Chat), &session);
        assert_eq!(agent.history.msgs_len(), 1);
        assert!(screen_text(&screen).contains("keep me"));
        assert!(!screen_text(&screen).contains("removed prompt"));
        assert!(screen.last_task.is_none() && screen.search.query.is_empty());
        assert_eq!(screen.input.text, "unsent");
        assert_eq!(screen.est_tokens, agent.calibrated_est_tokens());
        assert_eq!(
            crate::agent::session::load(&name).unwrap().messages,
            agent.history.msgs
        );
        let mut restored = test_screen();
        restored.session_name = name.clone();
        restored.restore_state(&agent);
        assert!(!restored.transcript.task_receipt(1).unwrap().audit.rewound);
        assert!(restored.transcript.task_receipt(2).unwrap().audit.rewound);
        assert!(restored.retry_task(2, true).is_none());
        let slot = Arc::new(tokio::sync::Mutex::new(Some(agent)));
        let mut session = SessionState {
            cfg: Default::default(),
            model: None,
            provider: None,
            session_name: name.clone(),
            config_file: None,
            jobs: None,
        };
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        for command in ["retry", "retry edit"] {
            let retry = run_command(
                command,
                &mut restored,
                &slot,
                &mut session,
                &Default::default(),
                &tx,
            )
            .await;
            assert!(retry.is_none() && restored.input.text.is_empty());
            assert!(restored
                .feedback_text()
                .is_some_and(|text| text.contains("rewound")));
        }
        crate::agent::session::delete_exact(&name).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_or_failed_rewind_keeps_the_conversation_and_draft() {
        let mut screen = test_screen();
        let mut agent = stub_agent();
        agent.history.push(crate::llm::Message::user("original"));
        screen.transcript.push_user("original");
        screen.last_task = Some("original".into());
        screen.input.set_text("my draft".into());
        screen.open_history_review(&agent);
        assert!(matches!(screen.overlay, Some(Overlay::Rewind(_))));
        screen.close_overlay();
        let root = std::env::temp_dir().join(format!(
            "rewind-failure-{}-{}",
            std::process::id(),
            crate::agent::session::now_secs()
        ));
        std::fs::create_dir(&root).unwrap();
        let cp = Arc::new(crate::tools::checkpoint::Checkpointing::new(
            root.join("store"),
        ));
        cp.identify(&screen.session_name);
        cp.open_task_epoch("original", 0, 0);
        let path = root.join("file");
        cp.snapshot(&path);
        // This directory cannot be removed by the checkpoint's file restore.
        std::fs::create_dir(&path).unwrap();
        agent.ctx.checkpointing = Some(cp);
        screen.open_history_review(&agent);
        screen.close_overlay();
        assert!(path.is_dir());
        assert!(screen_text(&screen).contains("original"));
        assert_eq!(agent.history.msgs_len(), 1);
        assert_eq!(screen.input.text, "my draft");
        assert_eq!(screen.last_task.as_deref(), Some("original"));
        std::fs::remove_dir_all(root).unwrap();
    }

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
    fn replay_keeps_early_search_hits_and_only_one_heading() {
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
        assert_eq!(text.matches("sess · 22 messages").count(), 1);
        assert!(text.contains("task 02"));
        assert_eq!(screen.transcript.search("task 01").len(), 1);
        assert!(text.contains("task 03") && text.contains("task 22"));
    }

    #[test]
    fn session_search_lands_on_the_turn_not_an_earlier_tool_or_heading() {
        use crate::llm::Message;
        let mut agent = stub_agent();
        let mut screen = test_screen();
        screen.session_name = "gateway-timeout".into();
        agent.history.push(Message::user("review"));
        agent
            .history
            .push(Message::tool_result("one", "timeout", false));
        agent.history.push(Message::assistant("timeout at gateway"));
        for i in 0..32 {
            agent.history.push(Message::user(format!("later {i}")));
        }
        replay_history(&mut screen, &agent);
        screen.show_session_match(&agent, 1, "timeout".into());
        let target = screen.selected_hit().unwrap();
        assert_eq!(
            screen.transcript.assistant_at(target),
            Some("timeout at gateway")
        );
        assert_eq!(screen.search.query, "timeout");
        screen.change_session("other".into());
        assert!(screen.search.query.is_empty() && screen.selected_hit().is_none());
        screen.transcript.clear();
        screen.change_session("gateway-timeout".into());
        replay_history(&mut screen, &agent);
        screen.restore_reading_position();
        assert_eq!(screen.selected_hit(), Some(target));
        assert_eq!(screen.previous_session.as_deref(), Some("other"));
    }

    #[test]
    fn match_older_than_the_visible_ring_opens_the_archived_message() {
        use crate::llm::Message;
        let mut agent = stub_agent();
        let mut screen = test_screen();
        agent.history.push(Message::assistant("old recovery key"));
        for _ in 0..super::super::transcript::MAX_ENTRIES {
            agent.history.push(Message::user("next"));
        }
        replay_history(&mut screen, &agent);
        assert!(screen.transcript.search("recovery").is_empty());
        screen.show_session_match(&agent, 0, "recovery".into());
        let Some(super::super::Overlay::Output(reader)) = screen.overlay else {
            panic!("missing archived match")
        };
        assert_eq!(reader.query(), "recovery");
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
        assert_eq!(screen.transcript.visible_owner(2), 2);
        assert!(screen.transcript.toggle_group(1));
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
