use std::io::{Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context as _;
use futures::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::layout::Position;
use ratatui::Terminal;

#[cfg(windows)]
mod windows_input;

use super::approval::{handle_approval, PendingApproval};
use super::clipboard::{copy_entry, copy_text};
use super::commands::{run_command, BUSY_TEXT};
use super::composer::ComposerAction;
use super::failure::Failure;
use super::input::accepted_char;
use super::model_switch::{apply_selection, set_effort, EffortChoice, ModelState, SwitchError};
use super::overlay::{self, Overlay, Sessions};
use super::preferences::Preference;
use super::receipt::{ReceiptAction, ReceiptPanel};
use super::session::{replay_history, resume_session};
use super::settings::{Setting, SettingsAction};
use super::shortcuts::{self, Action};
use super::theme;
use super::transcript::{Level, TaskStatus};
use super::{
    Agent, AgentEvent, ApprovalAsk, ChangesetAsk, Screen, SessionState, TuiApprover, TuiReviewer,
};
use crate::tools::checkpoint::TaskChanges;
use crate::tools::{Approver, PermissionMode};

mod background;
pub(super) mod workspace;

/// Read only the symbolic reference. This works for worktrees and unborn
/// branches without touching the index, scanning files or invoking a shell.
async fn workspace_branch(cwd: &str) -> Option<String> {
    let mut git = tokio::process::Command::new("git");
    crate::tools::shell::no_console_window(&mut git);
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        git.args([
            "--no-optional-locks",
            "symbolic-ref",
            "--quiet",
            "--short",
            "HEAD",
        ])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output(),
    )
    .await
    .ok()?
    .ok()?;
    if output.status.code() == Some(1) {
        return Some("detached".into());
    }
    let name = String::from_utf8_lossy(&output.stdout);
    (output.status.success() && !name.trim().is_empty()).then(|| name.trim().to_string())
}

/// Work that finishes in the background and reports back to the event loop, so
/// the UI keeps drawing (spinner + elapsed) instead of freezing on MCP/HTTP
/// work.
pub(super) enum BackgroundEvent {
    AttachmentReady,
    DirectoryRead(u64, Vec<String>),
    SessionsReady(u64, Box<Sessions>),
    RecentReady(u64, Vec<super::welcome::Recent>),
    BranchReady(Option<String>),
    Catalog(super::discovery::Delivery),
    ModelTested {
        test: u64,
        picker_id: Option<u64>,
        model: String,
        result: Result<(), (ModelState, SwitchError)>,
    },
    Compacted(Option<Result<String, crate::agent::AgentError>>),
    /// One server's health/catalog, sent as each discovery step finishes.
    McpServer(crate::mcp::ServerSnapshot),
    /// `/mcp reconnect [name]`: re-establish one server, or all of them.
    McpReconnect(Option<String>),
    /// `/mcp refresh [name]`: re-list catalogs on the live sessions.
    McpRefresh(Option<String>),
    /// One transcript line after an explicit `/mcp` action finished.
    McpReport(String),
}

pub(super) enum McpStatus {
    Connecting,
    /// Last known state; `state.health` says whether it is still usable.
    Known(crate::mcp::ServerSnapshot),
}

impl McpStatus {
    fn from_state(state: crate::mcp::ServerSnapshot) -> Self {
        match state.health {
            crate::mcp::Health::Connecting => Self::Connecting,
            _ => Self::Known(state),
        }
    }
}

/// Wait for a `list_changed` announcement and everything already queued behind
/// it, one entry per server: a burst costs one refresh. With no MCP servers
/// configured the branch parks forever, so it costs nothing in the select loop.
async fn next_capability_changes(
    changes: &mut Option<crate::mcp::CapabilityReceiver>,
) -> Vec<crate::mcp::CapabilityChange> {
    match changes {
        Some(rx) => {
            let Some(first) = rx.recv().await else {
                return Vec::new();
            };
            let mut out = vec![first];
            while let Ok(more) = rx.try_recv() {
                if !out.iter().any(|change| change.server == more.server) {
                    out.push(more);
                }
            }
            out
        }
        None => std::future::pending().await,
    }
}

pub(super) struct Compaction {
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Compaction {
    pub(super) fn start(
        mut agent: Agent,
        force: bool,
        slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
        tx: &tokio::sync::mpsc::UnboundedSender<BackgroundEvent>,
    ) -> Self {
        let (cancel, stopped) = tokio::sync::oneshot::channel();
        let slot = slot.clone();
        let tx = tx.clone();
        let handle = tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = stopped => None,
                result = agent.compact(force) => Some(result),
            };
            slot.lock().await.replace(agent);
            let _ = tx.send(BackgroundEvent::Compacted(result));
        });
        Self {
            cancel: Some(cancel),
            handle,
        }
    }

    fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

enum Pump {
    Ev(AgentEvent),
    Command(String, crate::tools::shell::CommandTail, std::time::Instant),
    Done {
        result: Result<String, crate::agent::AgentError>,
        changes: std::io::Result<Option<TaskChanges>>,
        epoch: Option<u64>,
    },
}

/// Queue starts and dashboard replies have no implied scroll gesture.
async fn launch_in_place(
    screen: &mut Screen,
    cfg: &crate::config::Config,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    tx: &tokio::sync::mpsc::UnboundedSender<Pump>,
    text: String,
) -> Option<(tokio::task::JoinHandle<()>, Arc<AtomicBool>)> {
    let reading = screen.reading.get();
    let unread = screen.new_lines.get();
    let hit = screen.highlight.get();
    let result = launch_task(screen, cfg, slot, tx, text, None).await;
    if reading.is_some() {
        screen.reading.set(reading);
        screen.new_lines.set(unread);
        screen.highlight.set(hit);
    }
    result
}

/// Take the agent out of the slot and run one task, streaming events to `tx`.
/// The agent is parked back before `Done` is sent.
async fn launch_task(
    screen: &mut Screen,
    cfg: &crate::config::Config,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    tx: &tokio::sync::mpsc::UnboundedSender<Pump>,
    task: String,
    retry: Option<usize>,
) -> Option<(tokio::task::JoinHandle<()>, Arc<AtomicBool>)> {
    let goal_launch = std::mem::take(&mut screen.goal_launch);
    let backup = (screen.attach.outgoing.len() > 0).then(|| {
        (
            task.clone(),
            screen.attach.outgoing.clone(),
            screen.attach.cursor,
        )
    });
    let launched = spawn_task(screen, cfg, slot, tx, task, retry, goal_launch).await;
    screen.attach.outgoing = Default::default();
    screen.shell.send_next = false;
    if launched.is_none() {
        if let Some((text, review, cursor)) = backup {
            if screen.input.text.is_empty() || screen.input.text == text {
                screen.input.set_text(text);
                screen.input.attachments = review;
                screen.input.set_cursor(cursor);
                screen.draft_changed();
            }
        }
    }
    if goal_launch && launched.is_none() {
        if let Some(shared) = &screen.goal {
            shared
                .lock()
                .unwrap()
                .pause("Could not start · review the session and resume manually");
        }
    }
    launched
}

async fn spawn_task(
    screen: &mut Screen,
    cfg: &crate::config::Config,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    tx: &tokio::sync::mpsc::UnboundedSender<Pump>,
    task: String,
    retry: Option<usize>,
    goal_launch: bool,
) -> Option<(tokio::task::JoinHandle<()>, Arc<AtomicBool>)> {
    let parent = screen.state.retry_parent.take();
    let continuing = std::mem::take(&mut screen.state.continuing);
    if parent
        .and_then(|id| screen.transcript.task_receipt(id))
        .is_some_and(|r| r.audit.goal_mode)
    {
        screen.push_notice(
            Level::Warn,
            "Review /goal · use /goal resume for paused work",
        );
        return None;
    }
    if screen.rewind_conflict {
        if screen.state.inflight.is_none() && screen.input.text.is_empty() {
            screen.input.set_text(task);
            screen.draft_changed();
        }
        screen.push_notice(Level::Warn, super::rewind::CHANGED);
        return None;
    }
    let Some(id) = screen
        .current_task
        .checked_add(1)
        .filter(|&id| id < u64::MAX)
    else {
        screen.finish_queued(&TaskStatus::Cancelled);
        screen.push_notice(
            Level::Warn,
            "Task number limit reached. Start a new session.",
        );
        return None;
    };
    let Some(mut owned) = slot.lock().await.take() else {
        screen.push_notice(Level::Warn, BUSY_TEXT);
        return None;
    };
    // Generated content must never be interpreted as permission to read a file.
    screen.attach.direct_images = screen.attach.outgoing.shots.len();
    let (mut expanded, images) = if (goal_launch
        && task.starts_with("Continue this goal from the recorded progress."))
        || screen.planning.generated
        || task.starts_with("BTW question:\n")
    {
        (task.clone(), Vec::new())
    } else {
        match screen.package_draft(&task, owned.vision).await {
            Ok(request) => request,
            Err(e) => {
                slot.lock().await.replace(owned);
                if screen.state.inflight.is_none() && screen.input.text.is_empty() {
                    screen.input.set_text(task);
                    screen.draft_changed();
                } else if let Some(mut item) = screen.state.inflight.take() {
                    // No request started. Do not associate a previous receipt with this draft.
                    item.progress = super::state::Progress::Pending;
                    screen.queued.push_front(item);
                    screen.queue_paused = true;
                    screen.state.step = false;
                    screen.queue_changed();
                }
                if let Some(panel) = screen.skill.as_mut() {
                    panel.fail(format!("Not sent · {e}"));
                }
                screen.push_notice(Level::Warn, format!("Not sent · {e}"));
                return None;
            }
        }
    };
    // Package references from user-authored arguments only. Example paths
    // and slash commands inside the selected procedure remain literal data.
    if let Some(panel) = &screen.skill {
        let args = expanded
            .strip_prefix(&panel.candidate().command)
            .unwrap_or_default();
        expanded = panel
            .candidate()
            .task(args.strip_prefix(' ').unwrap_or(args));
    }
    owned.archive_id = screen.state.enabled.then(|| screen.session_name.clone());
    owned.capability_updates = screen.capability_updates.as_ref().map(|tx| tx.subscribe());
    // Reserve the ID before the first task, including when persistence is
    // enabled from the queue while the task owns the agent.
    if screen.state.enabled && (screen.state.snapshot.is_none() || goal_launch) {
        if let Err(e) = screen.save_now(&owned) {
            slot.lock().await.replace(owned);
            if screen.state.inflight.is_none() {
                screen.input.set_text(task);
            }
            screen.push_notice(Level::Error, e);
            return None;
        }
    }
    let retry_call = if let Some(index) = retry {
        match screen.workers.retry(index, &owned, id) {
            Ok(call) => Some(call),
            Err(reason) => {
                slot.lock().await.replace(owned);
                screen.flash(reason);
                return None;
            }
        }
    } else {
        None
    };
    if let Some(previous) = parent {
        if let Err(message) = screen.prepare_attempt(&mut owned, previous, continuing) {
            slot.lock().await.replace(owned);
            screen.push_notice(Level::Warn, message);
            screen.finish_queued(&TaskStatus::Cancelled);
            return None;
        }
    }
    screen.shell.add_to_message(&mut expanded);
    screen.goal_active = goal_launch;
    screen.goal_interrupt = false;
    if goal_launch {
        owned.goal = screen.goal.clone();
    }
    owned.fallback_cfg = cfg.agent.auto_fallback.then(|| Arc::new(cfg.clone()));
    screen.current_task = id;
    screen.cost_limit = cfg.agent.max_usd_per_task;
    let previous = parent
        .filter(|_| continuing)
        .and_then(|id| screen.transcript.task_receipt(id));
    let goal = previous
        .map(|r| r.goal.clone())
        .unwrap_or_else(|| task.clone());
    let effects = previous.map(|r| r.audit.tools.clone()).unwrap_or_default();
    let previous_changes = previous
        .filter(|r| r.changes.is_some() && !r.undone)
        .map(|r| format!("Retained from #{} · {}", r.id, r.changes_label()));
    if retry.is_none() && !goal_launch {
        if !continuing {
            screen.record_input(&task, false);
        }
        screen.record_direct_task(&goal);
    }
    screen.begin_task(if continuing { "Continue" } else { &task });
    screen.audit.goal_mode = goal_launch;
    screen.audit.check_configured = cfg.agent.feedback_command.is_some();
    screen.last_task = Some(goal);
    screen.audit.retry_of = parent;
    if continuing {
        screen.audit.tools = effects;
        screen
            .audit
            .notes
            .push("Continued with saved context".into());
        screen.audit.continued = true;
        if let Some(note) = previous_changes {
            screen.audit.notes.push(note);
        }
    }
    screen.audit.boundary = Some((owned.history.msgs_len(), owned.history.head_dropped));
    // Clear the previous task's flag before exposing this one to Esc.
    let steering = crate::agent::Steering::default();
    owned.set_steering(steering.clone());
    screen.delivery.handle = Some(steering);
    owned.clear_cancel();
    let cancel = owned.cancel_token();
    if !images.is_empty() {
        screen.flash(format!("{} image attachment(s)", images.len()));
    }
    let slot2 = slot.clone();
    let tx2 = tx.clone();
    let (retry_tx, retry_rx) = tokio::sync::watch::channel(None);
    screen.retry_wait = Some(retry_rx);
    let handle = tokio::spawn(async move {
        let mut owned = owned;
        let checkpoint = owned.ctx.checkpointing.clone();
        let before = checkpoint.as_ref().and_then(|cp| cp.current_epoch());
        let command_tx = tx2.clone();
        let task = owned.run_prepared(&expanded, images, retry_call, |ev| {
            let _ = tx2.send(Pump::Ev(ev));
        });
        let task = crate::tools::shell::OBSERVE_COMMANDS.scope(
            Arc::new(move |id, tail| {
                let _ = command_tx.send(Pump::Command(id, tail, std::time::Instant::now()));
            }),
            task,
        );
        let out = crate::llm::retry::RETRY_STATUS.scope(retry_tx, task).await;
        // Release the goal before returning this agent to ordinary chat.
        if let Some(shared) = owned.goal.take() {
            let mut goal = shared.lock().unwrap();
            if goal.state == crate::agent::goal::State::Running {
                let reason = match &out {
                    Err(crate::agent::AgentError::Cancelled) => {
                        "Interrupted · verify any unfinished effects before resuming".into()
                    }
                    Err(crate::agent::AgentError::RoundsExceeded(n)) => {
                        format!("Round budget exhausted · {n} rounds")
                    }
                    Err(crate::agent::AgentError::BudgetExceeded { spent, budget }) => {
                        format!("Cost budget exhausted · ${spent:.4} of ${budget:.4}")
                    }
                    Err(e) => crate::tools::clip_line(&e.to_string(), 240),
                    Ok(_) => "Review pending checks".into(),
                };
                goal.pause(&reason);
            }
        }
        let epoch = checkpoint
            .and_then(|cp| cp.current_epoch())
            .filter(|epoch| Some(*epoch) != before);
        let changes = match epoch {
            Some(epoch) => crate::agent::console::task_changes(&owned, epoch),
            None => Ok(None),
        };
        slot2.lock().await.replace(owned);
        let _ = tx2.send(Pump::Done {
            result: out,
            changes,
            epoch,
        });
    });
    Some((handle, cancel))
}

/// Entry used by the CLI: builds the agent (session naming and `--resume`
/// semantics like `kazi run`), runs the TUI, and saves at the end.
/// Terminal failures (no tty, alternate-screen refused) surface as an error —
/// chat is TUI-only; scripts use `kazi run "<task>"`.
pub async fn chat_loop_with(
    cfg: crate::config::Config,
    provider: Option<String>,
    model: Option<String>,
    mode: PermissionMode,
    topic: Option<String>,
    resume: Option<String>,
) -> anyhow::Result<u8> {
    let resume = resume
        .as_deref()
        .map(|raw| crate::agent::session::resolve_with(raw, Vec::new()))
        .transpose()
        .map_err(anyhow::Error::msg)?;
    chat_loop_with_config(cfg, provider, model, mode, topic, resume, None).await
}

/// Same as [`chat_loop_with`], plus the config file behind `cfg` so `/theme`
/// and `/details` can persist their `[ui]` choice. A library embedder without a
/// file passes `None` and the settings stay session-only. Pass the exact
/// resolved ID so a deleted selection can never fall back to a prefix.
#[allow(clippy::too_many_arguments)]
pub async fn chat_loop_with_config(
    cfg: crate::config::Config,
    provider: Option<String>,
    model: Option<String>,
    mode: PermissionMode,
    topic: Option<String>,
    resume: Option<String>,
    config_file: Option<std::path::PathBuf>,
) -> anyhow::Result<u8> {
    let mut session_name = match resume.as_deref() {
        Some(name) => name.to_owned(),
        None => {
            let base = match topic
                .as_deref()
                .map(crate::agent::console::slugify)
                .filter(|s| !s.is_empty())
            {
                Some(n) => n,
                None => crate::agent::session::default_name(),
            };
            let mut name = base.clone();
            let mut n = 2;
            while super::session::name_taken(&name) {
                name = format!("{base}-{n}");
                n += 1;
            }
            name
        }
    };
    let (ask_tx, ask_rx) = tokio::sync::mpsc::unbounded_channel::<ApprovalAsk>();
    let (review_tx, review_rx) = tokio::sync::mpsc::unbounded_channel::<ChangesetAsk>();
    let approver: Arc<dyn Approver> = Arc::new(TuiApprover::new(ask_tx));
    let mut agent = Agent::local_cli_with_approver(
        &cfg,
        provider.as_deref(),
        model.as_deref(),
        approver,
        mode,
    )?;
    if mode == crate::tools::PermissionMode::Yolo {
        let prior = Agent::initial_mode(&cfg, false);
        if prior != mode {
            agent.ctx.permission.set(prior);
            agent.ctx.permission.set(mode);
        }
    }
    let checkpointing = agent.ctx.checkpointing.clone();
    agent.ctx.reviewer = Some(Arc::new(TuiReviewer::new(review_tx)));
    agent.configure_routing(&cfg);
    use crate::agent::session as store;
    let mut initial = None;
    if resume.is_some() {
        let file = store::load(&session_name)?;
        if store::session_cwd(&file)
            .is_some_and(|p| store::same_project(std::path::Path::new(&p), &agent.ctx.cwd))
        {
            agent.resume_context(&file);
            agent.history.msgs = file.messages;
        } else {
            initial = Some(super::session::Switch::Project(
                session_name,
                store::session_cwd(&file).unwrap_or_else(|| "Unknown project".into()),
            ));
            session_name = store::default_name();
            while store::name_exists(&session_name) {
                session_name.push('x');
            }
        }
    }
    if let Some(cp) = &checkpointing {
        cp.identify(&session_name);
    }
    if resume.is_none() && topic.is_some() {
        store::save(&session_name, agent.history.system.as_deref(), &[])?;
    }

    let save = |_: &str, _: &Agent| Ok(());
    let mut sess = SessionState {
        cfg: cfg.clone(),
        provider: provider.clone(),
        model: model.clone(),
        session_name: session_name.clone(),
        config_file,
        jobs: agent.ctx.jobs.clone(),
    };

    match run_tui(
        agent,
        session_name,
        save,
        true,
        initial,
        ask_rx,
        &mut sess,
        review_rx,
    )
    .await
    {
        Ok((code, saved)) => {
            match saved {
                Some(Ok(())) => {
                    let name = &sess.session_name;
                    if name.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.')) {
                        println!("Resume this chat with\n  kazi chat --resume={name}");
                    } else {
                        println!("Saved {name} · Open with {} in kazi chat", super::keymap::Keymap::from_config(&sess.cfg).label("chat.sessions"));
                    }
                },
                Some(Err(error)) => anyhow::bail!("{}. The latest conversation changes were not saved.",error.trim_end_matches('.')),
                None => {}
            }
            Ok(code)
        }
        Err(e) => Err(e).context(
            "the full-screen TUI could not start — `kazi chat` needs a real terminal; non-interactive invocations use `kazi run \"<task>\"`",
        ),
    }
}

/// Run the TUI with a locally assembled agent. Configured MCP servers connect
/// in the background while the terminal is available.
#[allow(clippy::too_many_arguments)]
pub async fn chat_loop_tui(
    agent: Agent,
    session_name: String,
    on_session_save: impl Fn(&str, &Agent),
    approval_rx: tokio::sync::mpsc::UnboundedReceiver<ApprovalAsk>,
    sess: &mut SessionState,
    review_rx: tokio::sync::mpsc::UnboundedReceiver<ChangesetAsk>,
) -> anyhow::Result<u8> {
    run_tui(
        agent,
        session_name,
        |name, agent| {
            on_session_save(name, agent);
            Ok(())
        },
        false,
        None,
        approval_rx,
        sess,
        review_rx,
    )
    .await
    .map(|(code, _)| code)
}

#[allow(clippy::too_many_arguments)]
async fn run_tui(
    agent: Agent,
    session_name: String,
    on_session_save: impl Fn(&str, &Agent) -> Result<(), String>,
    local_storage: bool,
    initial: Option<super::session::Switch>,
    approvals: tokio::sync::mpsc::UnboundedReceiver<ApprovalAsk>,
    sess: &mut SessionState,
    review_rx: tokio::sync::mpsc::UnboundedReceiver<ChangesetAsk>,
) -> anyhow::Result<(u8, Option<Result<(), String>>)> {
    enable_raw_mode()?;
    let mut stdout: Stdout = std::io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let terminal = Terminal::new(backend)?;

    let first = workspace::Start {
        agent,
        sess: sess.clone(),
        local_storage,
        initial,
        approvals,
        review_rx,
        prompt: String::new(),
    };
    debug_assert_eq!(session_name, first.sess.session_name);
    let result = workspace::run(terminal, first, &on_session_save).await;
    disable_raw_mode()?;
    execute!(
        std::io::stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    std::io::stdout().flush().ok();

    let (code, saved, last) = result?;
    *sess = last;
    Ok((code, saved))
}

async fn run_session(
    start: workspace::Start,
    mut port: workspace::Port,
    on_session_save: &impl Fn(&str, &Agent) -> Result<(), String>,
) -> anyhow::Result<workspace::Finished> {
    let workspace::Start {
        agent,
        mut sess,
        local_storage,
        initial,
        mut approvals,
        mut review_rx,
        prompt,
    } = start;
    let id = port.id;
    let session_name = sess.session_name.clone();
    let mut agent = agent;
    let questions = super::question::install(&mut agent);
    let provider_desc = agent.provider().describe();
    let max_rounds = agent.max_rounds();
    let max_context = agent.max_context_tokens();
    let permission = agent.ctx.permission.clone();
    let cwd = agent.ctx.cwd.display().to_string();
    let theme = theme::theme_from_config(sess.cfg.ui.theme.as_deref());
    let details = sess.cfg.ui.tools == crate::config::ToolDisplay::Detailed;
    let (bg_tx, mut background) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

    let mut screen = Screen::new(
        &provider_desc,
        &session_name,
        max_rounds,
        max_context,
        theme,
        details,
        &cwd,
    );
    screen.keymap = super::keymap::Keymap::from_config(&sess.cfg);
    if let Some(warning) = screen.keymap.warning().map(str::to_string) {
        screen.push_notice(Level::Warn, warning);
    }
    screen.transcript.set_tool_display(sess.cfg.ui.tools);
    screen.transcript.set_summary_display(sess.cfg.ui.summaries);
    screen.set_reading(sess.cfg.ui.reading);
    screen.mode = permission.get();
    screen.load_recent(&sess);
    screen.max_output_tokens = sess
        .cfg
        .tuning_for(agent.nick(), &agent.provider_model())
        .max_tokens;
    screen.reasoning_effort = agent.provider().reasoning_effort().map(str::to_owned);
    screen.provider_model = agent.provider().model_hint();
    screen.model_provider = if agent.nick().is_empty() {
        sess.provider.clone().or_else(|| {
            sess.cfg
                .resolve(None, sess.model.as_deref())
                .ok()
                .map(|r| r.nick)
        })
    } else {
        Some(agent.nick().to_string())
    };
    // project commands are discovered once at startup: editing one mid-session
    // is a restart, which keeps the dropdown and the help text consistent
    screen.customs = crate::agent::custom::discover(std::path::Path::new(&screen.cwd));
    screen.bell = sess.cfg.ui.bell.unwrap_or(false);
    screen.delivery.default = sess.cfg.ui.busy_enter;
    if let Some(enabled) = sess.cfg.ui.sidebar {
        screen.sidebar = enabled;
    }
    // A brand-new session gets the welcome panel (drawn by the TUI whenever
    // the transcript is empty). Seeding notices here would hide it behind
    // three lines that say the same thing, so they are only written when
    // there IS a conversation or something to warn about.
    if let Some(hint) = agent.auth_hint() {
        screen.push_notice(Level::Warn, hint.to_string());
    }
    replay_history(&mut screen, &agent);
    screen.sync_context(&agent);
    if local_storage {
        screen.restore_state(&agent);
    }
    if let Some(choice) = initial {
        screen.ask_switch(choice);
    }

    screen.mcp_status.extend(
        sess.cfg
            .mcp
            .servers
            .keys()
            .cloned()
            .map(|nick| (nick, McpStatus::Connecting)),
    );
    // One lifecycle for the whole session: discovery, `list_changed` refreshes
    // and `/mcp reconnect` all go through it, so health and catalogs never come
    // from two places.
    let lifecycle = (!screen.mcp_status.is_empty()).then(|| {
        crate::mcp::McpLifecycle::new(
            sess.cfg.mcp.clone(),
            std::time::Duration::from_secs(crate::mcp::MCP_CALL_TIMEOUT_SECS),
        )
    });
    let mut mcp_changes = lifecycle
        .as_ref()
        .and_then(|lifecycle| lifecycle.take_changes());
    let mcp = lifecycle.as_ref().map(|lifecycle| {
        let lifecycle = lifecycle.clone();
        let tx = bg_tx.clone();
        tokio::spawn(async move {
            lifecycle
                .update_servers(lifecycle.nicks(), true, |state| {
                    let _ = tx.send(BackgroundEvent::McpServer(state));
                })
                .await;
        })
    });

    if !prompt.trim().is_empty() {
        port.submit(prompt);
    }
    let res = tui_inner(
        &mut port,
        &mut screen,
        agent,
        &on_session_save,
        &mut approvals,
        &permission,
        &mut sess,
        &mut background,
        &bg_tx,
        &mut review_rx,
        questions,
        lifecycle.as_ref(),
        &mut mcp_changes,
    )
    .await;
    screen.checks.shutdown().await;
    if let Some(mcp) = mcp {
        mcp.abort();
    }

    let agent = res?;
    let saved = agent.as_ref().and_then(|agent| {
        let result = screen.autosave(agent, &on_session_save);
        (agent.history.msgs_len() > 0 || screen.state.persist_queue || result.is_err())
            .then_some(result)
    });
    Ok(workspace::Finished {
        id,
        code: if screen.quit { 0 } else { 1 },
        saved,
        sess,
    })
}

/// Opt-in key-event tracing to diagnose terminal quirks: set
/// `KAZI_TUI_DEBUG=1` and every key event lands in
/// `<temp>/kazi-tui-keys.log`. Zero cost when the env var is absent.
fn log_key_event(key: &ratatui::crossterm::event::KeyEvent) {
    if std::env::var_os("KAZI_TUI_DEBUG").is_none() {
        return;
    }
    let path = std::env::temp_dir().join("kazi-tui-keys.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{:?} {:?}", key.code, key.modifiers);
    }
}

async fn handle_switch_key(
    screen: &mut Screen,
    key: KeyEvent,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &mut SessionState,
    cancel: Option<&AtomicBool>,
) -> bool {
    use super::session::{open_target, Switch};
    let Some(Overlay::Output(view)) = &mut screen.overlay else {
        return false;
    };
    let Some(choice) = view.switch.clone() else {
        return false;
    };
    if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
        return true;
    }
    if key.code == KeyCode::Esc {
        screen.close_overlay();
        return true;
    }
    if screen.overlay_hit.get().is_none() {
        return true;
    }
    let result = match (choice, key.code) {
        (Switch::Project(id, _) | Switch::Busy(id), KeyCode::Char('p')) => {
            screen.preview_chat(&id);
            return true;
        }
        (Switch::Busy(id), KeyCode::Char(ch @ ('w' | 's'))) => {
            screen.pending_switch = Some(id);
            screen.queue_paused = true;
            screen.close_all_overlays();
            if ch == 's' && screen.busy {
                stop_current_task(screen, cancel);
            }
            screen.flash("Switch after task · /stay cancels");
            return true;
        }
        (Switch::Project(id, root), KeyCode::Char(ch @ ('o' | 'h'))) => {
            open_target(screen, slot, sess, &id, Some((&root, ch == 'h')), false).await
        }
        (Switch::Reload, KeyCode::Char('y')) => {
            let id = screen.session_name.clone();
            open_target(screen, slot, sess, &id, None, true).await
        }
        (_, KeyCode::PageDown | KeyCode::PageUp) => {
            view.scroll_page(if key.code == KeyCode::PageDown { 1 } else { -1 });
            return true;
        }
        _ => return true,
    };
    match result {
        Ok(()) => {
            screen.close_all_overlays();
        }
        Err(e) => screen.report("Could not switch", e),
    }
    true
}

impl Screen {
    fn record_permissions(&mut self, rows: Vec<String>) {
        self.audit
            .notes
            .extend(rows.into_iter().map(|row| format!("Permission · {row}")));
    }

    pub(super) fn sync_context(&mut self, agent: &Agent) {
        self.btw.bind(agent);
        self.attach.vision = agent.vision;
        self.max_context = agent.max_context_tokens();
        self.est_tokens = agent.calibrated_est_tokens();
        self.compactions = agent.context_stats().compactions;
        self.compaction_policy = agent.compaction_policy();
        self.budget_warning =
            agent.context_budget().warning.is_some() || self.compaction_policy.warning.is_some();
        for overlay in self.overlay.iter_mut().chain(&mut self.overlay_parents) {
            if let Overlay::Output(view) = overlay {
                view.refresh_context(agent);
            }
        }
    }
}

/// Inner loop: agent tasks run in a spawned tokio task and stream their events
/// through an mpsc channel; the UI loop `select!`s between terminal input and
/// incoming events, so the screen keeps redrawing (streaming deltas land live)
/// and Esc stays responsive even while a task runs.
#[allow(clippy::too_many_arguments)]
async fn tui_inner(
    port: &mut workspace::Port,
    screen: &mut Screen,
    agent: Agent,
    on_session_save: &impl Fn(&str, &Agent) -> Result<(), String>,
    approvals: &mut tokio::sync::mpsc::UnboundedReceiver<ApprovalAsk>,
    permission: &crate::tools::Permission,
    sess: &mut SessionState,
    background: &mut tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>,
    bg_tx: &tokio::sync::mpsc::UnboundedSender<BackgroundEvent>,
    reviews: &mut tokio::sync::mpsc::UnboundedReceiver<ChangesetAsk>,
    mut questions: tokio::sync::mpsc::UnboundedReceiver<super::question::Request>,
    mcp: Option<&Arc<crate::mcp::McpLifecycle>>,
    mcp_changes: &mut Option<crate::mcp::CapabilityReceiver>,
) -> anyhow::Result<Option<Agent>> {
    let shared_agent: Arc<tokio::sync::Mutex<Option<Agent>>> =
        Arc::new(tokio::sync::Mutex::new(Some(agent)));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Pump>();
    // Foreground shell calls share the serial write lane.
    let mut live_command: Option<(String, crate::tools::shell::CommandTail, std::time::Instant)> =
        None;
    let mut runner: Option<tokio::task::JoinHandle<()>> = None;
    let mut current_cancel: Option<Arc<AtomicBool>> = None;
    let mut pending_mcp = false;

    let mut events = port.take_events().peekable();
    // Animate only while active. The guarded select below leaves an idle
    // transcript entirely asleep.
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(75));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut jobs_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    jobs_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut next_branch_check = Some(tokio::time::Instant::now());
    let mut discovery = super::discovery::Discovery::default();
    let mut maintenance = super::maintenance::Maintenance::default();
    let mut refresh_agent = false;
    while !screen.quit {
        screen.poll_checks();
        screen.shell.poll();
        if screen.review.waiting() {
            let slot = shared_agent.lock().await;
            screen.review.poll(slot.as_ref());
        }
        if discovery.sync(screen, sess, bg_tx) {
            refresh_agent = true;
            let updated = Arc::new(sess.cfg.clone());
            if let Some(tx) = &screen.capability_updates {
                tx.send_replace(updated);
            } else {
                screen.capability_updates = Some(tokio::sync::watch::channel(updated).0);
            }
        }
        if refresh_agent && !screen.busy {
            if let Some(agent) = shared_agent.lock().await.as_mut() {
                agent.refresh_capabilities(&sess.cfg);
                let limit = agent.context_budget().request_max_tokens();
                if screen.max_output_tokens != limit && agent.context_budget().warning.is_some() {
                    if let Some(n) = limit {
                        screen.flash(format!("Output · {n} · capped by model"));
                    }
                }
                screen.max_output_tokens = limit;
                screen.sync_context(agent);
                refresh_agent = false;
            }
        }
        // A slow repository must never stall typing or force a redraw on
        // every timer tick. At most one query per open workspace is in flight.
        if next_branch_check.is_some_and(|at| tokio::time::Instant::now() >= at) {
            next_branch_check = None;
            let (cwd, tx) = (screen.cwd.clone(), bg_tx.clone());
            tokio::spawn(async move {
                let _ = tx.send(BackgroundEvent::BranchReady(workspace_branch(&cwd).await));
            });
        }
        if std::mem::take(&mut screen.goal_interrupt) && screen.goal_active {
            stop_current_task(screen, current_cancel.as_deref());
        }
        screen.flush_pending();
        screen.question.take_if(|p| p.closed());
        if screen.planning.opening
            && screen.overlay.is_none()
            && !screen.exit_pending()
            && !screen.btw.editing()
            && !screen.busy
        {
            screen.show_plan_review(permission);
        }
        if !screen.busy
            && !screen.shell.modal()
            && screen.checks.panel.is_none()
            && screen.skill.is_none()
            && screen.memory.is_none()
            && !screen.review.open()
            && screen.planning.review.is_none()
            && screen.doctor.is_none()
        {
            if let Some(lifecycle) = mcp.filter(|_| std::mem::take(&mut pending_mcp)) {
                let mut slot = shared_agent.lock().await;
                slot.as_mut()
                    .expect("an idle session owns its agent")
                    .install_mcp_tools(lifecycle.tools());
                if let Some(agent) = slot.as_ref() {
                    screen.sync_context(agent);
                }
            }
            if let Some(name) = screen.pending_switch.take() {
                match super::session::open_target(screen, &shared_agent, sess, &name, None, false)
                    .await
                {
                    Ok(()) => {
                        screen.close_all_overlays();
                    }
                    Err(e) => screen.push_notice(Level::Warn, e),
                }
            }
            if let Some(next) = screen.next_queued_task() {
                if let Some((handle, cancel)) =
                    launch_in_place(screen, &sess.cfg, &shared_agent, &tx, next).await
                {
                    runner = Some(handle);
                    current_cancel = Some(cancel);
                } else {
                    screen.finish_queued(&TaskStatus::Cancelled);
                }
            }
        }
        if let Some(Overlay::Sessions(browser)) = &mut screen.overlay {
            browser.running = screen.busy;
        }
        screen.jobs_running = sess.jobs.as_ref().map(|t| t.live()).unwrap_or(0);
        screen.sidebar_jobs.clear();
        if screen.sidebar && screen.jobs_running > 0 {
            screen.sidebar_jobs.extend(
                sess.jobs
                    .iter()
                    .flat_map(|t| t.list())
                    .filter(|j| j.is_live()),
            );
        }
        if let Some(Overlay::Work(panel)) = &mut screen.overlay {
            panel.refresh_agents(&screen.workers, screen.busy);
            panel.refresh(&screen.todos, sess.jobs.as_deref());
        }
        screen.refresh_skill_menu();
        screen.refresh_mentions(bg_tx);
        screen.refresh_attachments(bg_tx);
        screen.refresh_recent_sessions(bg_tx);
        screen.btw.poll();
        if !screen.has_contextual_keys() {
            screen.contextual_keys = false;
        }
        if screen.has_approval() {
            screen.prune_approvals();
        }
        if screen
            .changeset_reply
            .as_ref()
            .is_some_and(|(_, tx)| tx.is_closed())
        {
            screen.changeset_reply = None;
            if matches!(screen.overlay, Some(Overlay::Changeset(_))) {
                screen.close_overlay();
            }
        }
        maintenance.sync(screen);
        port.paint(screen, sess)?;

        tokio::select! {
            Some(control) = port.controls.recv() => {
                use workspace::Control;
                match control {
                    Control::Focus => screen.reload_keymap(sess),
                    Control::Refresh => {}
                    Control::Notice(note) => screen.flash(note),
                    Control::Close => {screen.quit=true;}
                    Control::Stop if screen.shell.running()=>screen.shell.stop(),
                    Control::Stop if screen.busy => {
                        stop_current_task(screen, current_cancel.as_deref());
                    }
                    Control::Stop => {}
                    Control::Approve(id,decision) => {
                        if !screen.cancelling && screen.front_approval().is_some_and(|p| p.ask.id == id && !p.ask.reply.is_closed()) {
                            super::approval::resolve(screen, decision);
                        } else {port.feedback("Approval expired");}
                    }
                    Control::Rename(title) => {
                        let result = if let Some(agent) = shared_agent.lock().await.as_ref() {
                            screen.rename_session(agent,sess,title)
                        } else {
                            screen.state.title=Some(title);
                            screen.state.dirty=true;
                            Ok(())
                        };
                        if let Err(e)=result { port.feedback(e); }
                    }
                    Control::Reply(text) => {
                        if screen.checks.panel.is_some() || screen.skill.is_some() || screen.memory.is_some() || screen.review.open() || screen.shell.modal() || screen.planning.review.is_some() || screen.planning.opening {
                            screen.queue_paused=true;
                            screen.enqueue(text);
                        } else if screen.busy || !screen.queued.is_empty() {
                            screen.enqueue(text);
                        } else if let Some((handle,cancel))=launch_in_place(screen,&sess.cfg,&shared_agent,&tx,text).await {
                            runner=Some(handle); current_cancel=Some(cancel);
                        } else { port.feedback("Could not start task. Open the chat for details."); }
                    }
                    Control::Retry => {
                        if !screen.busy && !screen.shell.modal() && screen.checks.panel.is_none() && screen.skill.is_none() && screen.memory.is_none() && !screen.review.open() && screen.planning.review.is_none() && screen.doctor.is_none() {
                            let id=screen.transcript.last_task_receipt().map(|t|t.id);
                            if let Some(text)=id.and_then(|id|screen.retry_task(id,false)) {
                                if let Some((handle,cancel))=launch_in_place(screen,&sess.cfg,&shared_agent,&tx,text).await {
                                    runner=Some(handle);current_cancel=Some(cancel);
                                }
                            } else {port.feedback("Open the chat to review this task before retrying");}
                        }
                    }
                    Control::Match(turn,term) => {
                        if let Some(agent)=shared_agent.lock().await.as_ref() {
                            screen.show_session_match(agent,turn,term);
                        } else {screen.search.query=term; screen.repeat_search(true);}
                    }
                }
            }
            ready = maintenance.wakeup() => {
                // A queued input event takes priority over an idle commit.
                use futures::FutureExt;
                if std::pin::Pin::new(&mut events).peek().now_or_never().is_some(){
                    maintenance.interrupt(false);
                    continue;
                }
                let mut guard=shared_agent.lock().await;
                let Some(agent)=guard.as_mut() else{continue};
                if let Some(prepared)=ready {
                    if maintenance.preparing(){
                        if let Some(note)=prepared.failure_note(){
                            screen.push_notice(Level::Warn,note);
                        }else{
                            screen.flash("Summary ready · waiting for trigger");
                        }
                        agent.prepared_compaction=Some(prepared);
                    }else{
                        agent.archive_id=screen.state.enabled.then(||screen.session_name.clone());
                        match agent.commit_compaction(prepared,agent.tools_est_tokens()){
                            Ok(Some(note))=>{
                                screen.sync_context(agent);
                                let saved=screen.autosave(agent,&on_session_save);
                                screen.saved(saved);
                                screen.flash(note);
                            }
                            Err(error)=>{
                                screen.push_notice(Level::Warn,agent.context_stats.last_note.clone().unwrap_or_else(||error.to_string()));
                            }
                            Ok(None)=>{}
                        }
                    }
                }else if maintenance.start(agent){
                    screen.flash(if maintenance.preparing(){"Preparing summary · Esc cancel"}else{"Idle compaction · Esc cancel"});
                }
            }
            _ = jobs_tick.tick(), if screen.checks.ticking() || (!screen.busy && screen.jobs_running > 0) => {}
            _ = ticker.tick(), if screen.busy || screen.review.waiting() || screen.shell.running() || screen.btw.pending() || screen.feedback.is_some() || screen.draft_pending() || screen.planning.deadline.is_some() => {
                screen.planning.expire(std::time::Instant::now());
                screen.feedback.take_if(|(_, until)| *until <= std::time::Instant::now());
                screen.spinner.set(screen.spinner.get().wrapping_add(1));
                if let Some((id, tail, started)) = &live_command {
                    let elapsed = started.elapsed().as_secs();
                    let bytes = tail.borrow();
                    screen.update_command_output(id, elapsed, &String::from_utf8_lossy(&bytes.stdout), &String::from_utf8_lossy(&bytes.stderr));
                }
            }

            Some(done) = background.recv() => {
                match done {
                    BackgroundEvent::AttachmentReady=>{},
                    BackgroundEvent::DirectoryRead(id, entries) => screen.finish_mentions(id, entries),
                    BackgroundEvent::BranchReady(branch) => {
                        screen.git_branch = branch;
                        next_branch_check = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(10));
                    }
                    BackgroundEvent::RecentReady(id, rows) => screen.recent_sessions.finish(id, rows),
                    BackgroundEvent::SessionsReady(id, ready) => {
                        let mut local = screen.memory_sessions();
                        local.extend(screen.workspace.names.iter().filter(|n| **n!=screen.session_name).cloned());
                        let mut parked: Vec<_> = screen.parked.keys().cloned().collect();
                        if !screen.queued.is_empty() || screen.input.has_unsent() {
                            parked.push(screen.session_name.clone());
                        }
                        let browser = match &mut screen.overlay {
                            Some(Overlay::Sessions(browser)) => Some(browser),
                            _ => match screen.overlay_parents.last_mut() {
                                Some(Overlay::Sessions(browser)) => Some(browser),
                                _ => None,
                            }
                        };
                        if let Some(browser) = browser {
                            if browser.finish(id, *ready) {
                                browser.in_project(&screen.cwd,screen.busy);
                                browser.open_sessions=screen.workspace.names.iter().cloned().collect();
                                browser.include_local(&screen.session_name, local, parked, screen.previous_session.as_deref());
                            }
                        }
                    }
                    BackgroundEvent::ModelTested { test, picker_id, model, result } => {
                        screen.finish_model_test(test, picker_id, model, result);
                    }
                    BackgroundEvent::Compacted(result) => {
                        screen.compaction = None;
                        screen.busy = false;
                        screen.cancelling = false;
                        screen.started.set(None);
                        match result {
                            Some(Ok(note)) => {
                                let slot = shared_agent.lock().await;
                                let agent = slot.as_ref().expect("the compaction returned its agent");
                                screen.sync_context(agent);
                                let saved=screen.autosave(agent,&on_session_save);
                                screen.saved(saved);
                                screen.push_notice(Level::Info, note);
                            }
                            Some(Err(error)) => {
                                let mut guard=shared_agent.lock().await;
                                let agent=guard.as_mut().expect("compaction returned its agent");
                                let note=agent.context_stats.last_note.clone().unwrap_or_else(||format!("Compaction failed · {error}. Original history kept."));
                                screen.push_notice(Level::Error, note);
                            }
                            None => {
                                if let Some(agent)=shared_agent.lock().await.as_mut(){
                                    agent.context_stats.last_note=Some("Compaction cancelled · original history kept".into());
                                }
                                screen.push_notice(Level::Info, "Compaction cancelled");
                            }
                        }
                    }
                    BackgroundEvent::McpServer(state) => {
                        if matches!(screen.mcp_status.get(&state.nick), Some(McpStatus::Known(old)) if old.revision >= state.revision) { continue; }
                        pending_mcp = true;
                        if let Some(error) = &state.last_error {
                            screen.push_notice(
                                Level::Warn,
                                format!("MCP {} · {}: {error}", state.nick, state.health.label()),
                            );
                        }
                        let nick = state.nick.clone();
                        screen.mcp_status.insert(nick, McpStatus::from_state(state));
                    }
                    action @ (BackgroundEvent::McpReconnect(_) | BackgroundEvent::McpRefresh(_)) => {
                        if let Some(lifecycle) = mcp.cloned() {
                            let (target, reconnect) = match action {
                                BackgroundEvent::McpReconnect(nick) => (nick, true),
                                BackgroundEvent::McpRefresh(nick) => (nick, false),
                                _ => unreachable!(),
                            };
                            let tx = bg_tx.clone();
                            tokio::spawn(async move {
                                let nicks = target.map_or_else(|| lifecycle.nicks(), |name| vec![name]);
                                lifecycle.update_servers(nicks, reconnect, |state| {
                                    let verb = if reconnect { "reconnect" } else { "refresh" };
                                    let report = format!("MCP {verb} · {} · {}", state.nick, state.health.label());
                                    let _ = tx.send(BackgroundEvent::McpServer(state));
                                    let _ = tx.send(BackgroundEvent::McpReport(report));
                                }).await;
                            });
                        }
                    }
                    BackgroundEvent::McpReport(text) => screen.flash(text),
                    BackgroundEvent::Catalog(result) => discovery.accept(result),
                }
            }

            Some(ask) = reviews.recv() => {
                if ask.reply.is_closed() { continue; }
                if ask.conflict {
                    screen.audit.notes.push("Review · refreshed disk diff requires explicit overwrite".into());
                }
                screen.changeset_reply = Some((ask.paths, ask.reply));
                let mut panel = overlay::Changeset::new(ask.files, (screen.current_task != 0).then_some(screen.current_task));
                panel.conflict = ask.conflict;
                panel.draft_focus = screen.needs_review_focus();
                if panel.draft_focus {
                    panel.draft_preview = screen.input.text.clone();
                }
                screen.push_overlay(Overlay::Changeset(panel));
            }

            Some(request) = questions.recv(), if screen.question.is_none() => {
                if !request.closed() && runner.is_some() && !screen.cancelling {
                    screen.question=Some(super::question::Panel::new(request));
                }
            }
            Some(mut ask) = approvals.recv() => {
                if ask.reply.is_closed() { continue; }
                if runner.is_some() {
                    ask.task = screen.current_task;
                }
                screen.push_approval(PendingApproval {
            selection:None,
                    ask,
                    more: false,
                    reason_mode: false,
                    reason: String::new(),
                    scroll: 0,
                });
            }

            changes = next_capability_changes(mcp_changes) => {
                let Some(lifecycle) = mcp.cloned() else { continue };
                if changes.is_empty() {
                    continue;
                }
                for change in &changes {
                    screen.push_notice(
                        Level::Info,
                        format!(
                            "MCP {} · {} changed — refreshing",
                            change.server,
                            change.kind.label()
                        ),
                    );
                }
                let nicks: Vec<String> = changes.into_iter().map(|change| change.server).collect();
                let tx = bg_tx.clone();
                tokio::spawn(async move {
                    lifecycle.update_servers(nicks, false, |state| {
                        let _ = tx.send(BackgroundEvent::McpServer(state));
                    }).await;
                });
            }

            maybe = rx.recv(), if runner.is_some() => match maybe {
                Some(Pump::Command(id, tail, started)) => {
                    screen.activity_since = Some(started);
                    screen.transcript.command_progress(&id,0,"");
                    live_command = Some((id, tail, started));
                },
                Some(Pump::Ev(ev)) => {
                    if let AgentEvent::ToolEnd { id, .. } = &ev {
                        live_command.take_if(|(current, _, _)| current == id);
                    }
                    if let AgentEvent::ModelFallback { to,context_tokens, .. } = &ev {
                        screen.compaction_policy=sess.cfg.compaction.resolve(to,*context_tokens);
                        screen.budget_warning=screen.compaction_policy.warning.is_some();
                        if let Some((provider, model)) = to.split_once('/') {
                            sess.provider = Some(provider.to_owned());
                            sess.model = Some(model.to_owned());
                            screen.max_output_tokens = sess.cfg.tuning_for(provider,model).max_tokens;
                        }
                    }
                    screen.consume(ev);
                },
                Some(Pump::Done { result: res, changes, epoch }) => {
                    live_command = None;
                    screen.flush_streaming();
                    if res.is_err() {
                        screen
                            .transcript
                            .abandon_running("(interrupted before the tool finished)");
                    }
                    let status = match res {
                        Ok(_) => TaskStatus::Completed,
                        Err(crate::agent::AgentError::Cancelled) => TaskStatus::Cancelled,
                        Err(error) => {
                            let mut failure = Failure::describe(&error);
                            if matches!(error, crate::agent::AgentError::Provider(crate::llm::LlmError::Auth(_))) {
                                if let Some(agent) = shared_agent.lock().await.as_ref() {
                                    failure.details = agent.error_text(&error);
                                }
                            }
                            TaskStatus::Failed(Box::new(failure))
                        }
                    };
                    let changes = match changes {
                        Ok(changes) => changes,
                        Err(error) => {
                            screen.audit.notes.push(format!("Checkpoint capture failed · {error}"));
                            screen.push_notice(Level::Warn, format!("Could not read task changes: {error}"));
                            None
                        }
                    };
                    screen.record_permissions(permission.finish());
                    screen.mode=permission.get();
                    screen.audit.epoch = epoch;
                    if screen.changeset_reply.take().is_some() && matches!(screen.overlay, Some(Overlay::Changeset(_))) {
                        screen.close_overlay();
                    }
                    if next_branch_check.is_some() {
                        next_branch_check = Some(tokio::time::Instant::now());
                    }
                    if let Some(agent) = shared_agent.lock().await.as_ref() {
                        if let Some((pos, dropped))=screen.audit.boundary {
                            let first=screen.audit.retry_of.filter(|_|screen.audit.continued)
                                .and_then(|id|screen.transcript.task_receipt(id))
                                .and_then(|r|r.audit.turn.as_ref()).map_or(pos,|t|t.start);
                            if let Some(start)=first.checked_sub(agent.history.head_dropped.saturating_sub(dropped)) {
                                screen.audit.turn=super::recovery::Turn::capture(&agent.history.msgs,start);
                            }
                        }
                    }
                    screen.auto_compacting=false;
                    screen.plan_result(matches!(status,TaskStatus::Completed),permission);
                    let replacement = screen.finish_delivery();
                    let progress=screen.finish_goal();
                    screen.show_task_result(status, changes);
                    if let Some((level,note))=progress {screen.push_notice(level,note);}
                    screen.retry_wait = None;
                    screen.finish_task_usage();
                    screen.busy = false;
                    screen.started.set(None);
                    screen.cancelling = false;
                    runner = None;
                    current_cancel = None;
                    // A prompt left behind by this task can never be acted on
                    // any more: answer it explicitly instead of leaving an
                    // agent waiting on a oneshot and a modal on screen.
                    screen.deny_pending_approvals("task already finished");
                    if let Some(agent) = shared_agent.lock().await.as_ref() {
                        screen.sync_context(agent);
                        let saved = screen.autosave(agent,&on_session_save);
                        screen.saved(saved);
                    }
                    if let Some(text)=replacement {
                        if let Some((handle,cancel))=launch_in_place(screen,&sess.cfg,&shared_agent,&tx,text).await {
                            runner=Some(handle);
                            current_cancel=Some(cancel);
                        }
                    }
                    if screen.bell {
                        let mut out = std::io::stdout();
                        let _ = out.write_all(b"\x07");
                        let _ = out.flush();
                    }
                }
                None => {
                    screen.transcript.finish_summary();
                    screen.busy = false;
                    runner = None;
                    current_cancel = None;
                }
            },

            maybe_ev = events.next() => match maybe_ev.map(|event| event.map(|event| {
                // Diagnostics owns the original decoded event, including
                // paste, repeated keys and interrupts. Never feed these
                // events to the editor, command dispatch or key tracing.
                if let Some(panel)=screen.doctor.as_mut() {
                    if panel.event(event,&screen.keymap,screen.theme) { screen.doctor=None; }
                    return CtEvent::FocusGained;
                }
                if let Some((panel,from_editor))=screen.memory.as_mut() {
                    let close=panel.event(&event);
                    if *from_editor && panel.saved() {
                        *from_editor=false;
                        screen.input.clear();
                        screen.draft_changed();
                    }
                    if close {screen.memory=None;}
                    return CtEvent::FocusGained;
                }
                if screen.checks.panel.is_some() || screen.skill.is_some() || screen.review.open(){return event}
                if !screen.shell.modal() && !screen.attach.open && !screen.exit_pending() && screen.question.is_none() && screen.planning.review.is_none()
                    && matches!(&screen.overlay,None|Some(Overlay::Output(_))) && !screen.has_approval() && !screen.btw.open()
                    && matches!(&event,CtEvent::Key(k) if k.kind==KeyEventKind::Press && k.code==KeyCode::Char('n') && k.modifiers==KeyModifiers::ALT){
                    screen.begin_review("answer");
                    return CtEvent::FocusGained
                }
                if matches!(&event,CtEvent::Key(_)|CtEvent::Mouse(_)|CtEvent::Paste(_)) {
                    let slot=shared_agent.try_lock().ok();
                    if screen.shell_event(&event,slot.as_deref().and_then(Option::as_ref).map(|a|&a.ctx)){return CtEvent::FocusGained;}
                }
                if screen.attachment_event(&event,bg_tx){return CtEvent::FocusGained;}
                let escape=matches!(&event,CtEvent::Key(k) if k.code==KeyCode::Esc && k.kind==KeyEventKind::Press);
                let input = matches!(&event, CtEvent::Key(k) if k.kind != KeyEventKind::Release)
                    || matches!(event, CtEvent::Paste(_) | CtEvent::Mouse(_));
                if input && maintenance.interrupt(escape) {
                    screen.flash("Compaction cancelled");
                }
                if screen.context_key(&event) {
                    CtEvent::FocusGained
                } else if !screen.exit_pending() && (screen.question.is_some() || screen.planning.review.is_some()) {
                    event
                } else { screen.command_click(event) }
            })) {
                Some(Err(error)) => return Err(error.into()),
                None => break,
                Some(Ok(event)) if screen.checks.panel.is_some()=>{
                    let slot=shared_agent.try_lock().ok();
                    screen.check_event(&event,slot.as_deref().and_then(Option::as_ref));
                }
                Some(Ok(event)) if screen.skill.is_some()=>{
                    if let Some(task)=screen.handle_skill(&event) {
                        let draft=screen.input.clone();
                        if let Some((handle,cancel))=launch_task(screen,&sess.cfg,&shared_agent,&tx,task,None).await {
                            screen.skill=None;
                            screen.skill_menu.checked=None;
                            if !screen.skill_menu.from_palette {
                                screen.input.submit();
                                screen.draft_changed();
                            }
                            runner=Some(handle);
                            current_cancel=Some(cancel);
                        } else {
                            screen.input=draft;
                            if let Some(panel)=screen.skill.as_mut().filter(|p|!p.failed()) {
                                panel.fail("Not sent · check the task or file references".into());
                            }
                        }
                    }
                }
                Some(Ok(event)) if screen.review.open()=>{
                    let sent={
                        let slot=shared_agent.lock().await;
                        screen.review_event(&event,slot.as_ref())
                    };
                    if let Some(task)=sent{
                        let result=launch_task(screen,&sess.cfg,&shared_agent,&tx,task,None).await;
                        screen.review.finish_send(result.is_some());
                        if let Some((handle,cancel))=result{
                            screen.close_all_overlays();
                            runner=Some(handle);current_cancel=Some(cancel)
                        }
                    }
                }
                Some(Ok(event)) if !screen.exit_pending() && (screen.question.is_some() || screen.planning.review.is_some()) => {
                    if let CtEvent::Key(key) = &event {
                        if key.code==KeyCode::Char('c') && key.modifiers==KeyModifiers::CONTROL {
                            screen.handle_exit_key(key,current_cancel.as_deref());
                            continue;
                        }
                    }
                    if let Some(panel)=screen.question.as_mut() {
                        if panel.event(event) {
                            if let Some(answer)=panel.requirements() {
                                screen.planning.book.requirements.push(answer.to_owned());
                            }
                            screen.question=None;
                        }
                    } else if let Some(prompt)=screen.plan_event(event,permission) {
                        if let Some((handle,cancel))=launch_in_place(screen,&sess.cfg,&shared_agent,&tx,prompt).await {
                            runner=Some(handle);
                            current_cancel=Some(cancel);
                        }
                        screen.planning.generated=false;
                    }
                }
                Some(Ok(CtEvent::Key(key))) if key.kind != KeyEventKind::Release => {
                    screen.link_pointer=None;
                    screen.scrollbar.set(None);
                    log_key_event(&key);
                    screen.draft_changed();
                    if key.kind == KeyEventKind::Repeat && matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                        continue;
                    }

                    if screen.save_exit_key(&key) {
                        if let Some(agent)=shared_agent.lock().await.as_ref(){screen.save_and_exit(agent);}
                        continue;
                    }
                    if screen.handle_exit_key(&key, current_cancel.as_deref()) { continue; }

                    if screen.busy && screen.overlay.is_none() && key.kind == KeyEventKind::Press
                        && matches!(screen.keymap.chat(key), Some(Action::NewChat)) {
                        screen.workspace.create("");
                        continue;
                    }
                    if screen.overlay.is_none() && !screen.has_approval() {
                        if let Some(action) = screen.btw.key(key) {
                            if let Some(text) = screen.handle_btw(action) { port.submit(text); }
                            continue;
                        }
                        if key.modifiers==KeyModifiers::ALT && key.code==KeyCode::Char('b') {
                            if key.kind==KeyEventKind::Press {screen.ask_btw("");}
                            continue;
                        }
                    }
                    if screen.overlay.is_none() && !screen.front_approval().is_some_and(|p| p.reason_mode)
                        && key.modifiers==KeyModifiers::ALT && matches!(key.code,KeyCode::Char('m' | 'u')) {
                        if key.kind==KeyEventKind::Press {
                            if key.code==KeyCode::Char('m') {screen.cycle_delivery();}
                            else {screen.withdraw_delivery();}
                        }
                        continue;
                    }
                    if screen.has_approval() && screen.approval_draft_focus && screen.delivery.choice.is_some()
                        && key.code==KeyCode::Enter && key.modifiers.is_empty() && key.kind==KeyEventKind::Press {
                        if let Some(text)=screen.submit_draft() {screen.route_draft(text,current_cancel.as_deref());}
                        continue;
                    }

                    // 1) the approval prompt is modal
                    if screen.has_approval() {
                        if key.kind == KeyEventKind::Repeat
                            && !screen.approval_draft_focus
                            && screen.front_approval().is_some_and(|approval| !approval.reason_mode)
                            && matches!(key.code, KeyCode::Char(_))
                        {
                            continue;
                        }
                        handle_approval(screen, &key);
                        continue;
                    }
                    if screen.pending_review_key(key) { continue; }

                    if let Some(Overlay::Output(view))=&mut screen.overlay {
                        if let Some((id,action))=view.recovery {
                            if key.kind==KeyEventKind::Press && key.modifiers.is_empty() {
                                match key.code {
                                    KeyCode::Esc | KeyCode::Char('n') => screen.close_overlay(),
                                    KeyCode::PageDown => view.scroll_page(1),
                                    KeyCode::PageUp => view.scroll_page(-1),
                                    KeyCode::Char('y') if screen.overlay_hit.get().is_some() => {
                                        screen.close_overlay();
                                        if let Some(task)=screen.recover(id,action,true) {
                                            if let Some((handle,cancel))=launch_task(screen,&sess.cfg,&shared_agent,&tx,task,None).await {
                                                runner=Some(handle);
                                                current_cancel=Some(cancel);
                                            }
                                        }
                                    }
                                    _=>{}
                                }
                            }
                            continue;
                        }
                    }
                    if handle_switch_key(screen, key, &shared_agent, sess, current_cancel.as_deref()).await {
                        continue;
                    }
                    // A palette choice borrows the composer until submit or Esc.
                    // Fall through to the same Enter handler as a typed command.
                    if let Some(Overlay::Palette(p)) = &screen.overlay {
                        if matches!(key.code, KeyCode::Enter | KeyCode::Tab)
                            && screen.overlay_hit.get().is_some() && key.modifiers.is_empty() && key.kind == KeyEventKind::Press {
                            let Some(cmd) = p.selected_command() else {continue};
                            screen.close_overlay();
                            if key.code==KeyCode::Enter && cmd.starts_with("/skill:") {
                                screen.open_skill(&cmd,"",true);
                                continue;
                            }
                            screen.input.stage_command(&cmd);
                            screen.focus_input();
                            screen.hints_hidden = false;
                            screen.arguments = None;
                            screen.cmd_sel.set(0);
                            if key.code == KeyCode::Tab || !super::commands::runs_on_selection(&cmd) {
                                continue;
                            }
                        }
                    }

                    // Map reader keys before validating the target key and only
                    // while the query editor does not own typed characters.
                    let key=if screen.overlay.as_mut().and_then(Overlay::reader_mut).is_some_and(|reader| !reader.editing()){
                        let Some(mapped)=screen.keymap.reader(key) else {continue;};
                        mapped
                    }else{key};
                    if let Some(panel) = screen.overlay.as_ref() {
                        if !panel.accepts_key(screen.overlay_hit.get(), key, screen.theme) {continue;}
                        if screen.menu_key(key) {continue;}
                        if screen.reader_key(key) {continue;}
                        let mut close = false;
                        let mut accept = None;
                        let mut test_model = None;
                        let mut model_setting = None;
                        let mut resume = None;
                        let mut branch_source = None;
                        let mut rename_target=None;
                        let mut branch_commit = false;
                        let mut submit_edit = false;
                        let mut companion = None;
                        let mut undo_epoch = None;
                        let mut apply_restore = false;
                        let mut rewind_action = overlay::rewind::Action::None;
                        let mut setting = SettingsAction::None;
                        let mut receipt_action = None;
                        let mut history_action = None;
                        let mut retry_worker=None;
                        let mut changeset_done = None;
                        let queue_target = matches!(screen.overlay, Some(Overlay::Queue(_))).then(|| screen.target());
                        let body_h = screen.overlay_body.get() as usize;
                        let page = screen.overlay_hit.get().map_or(body_h, |hit| hit.shown).max(1) as isize;
                        {
                            let ov = screen.overlay.as_mut().expect("checked");
                            match ov {
                                Overlay::Recall(panel) => {
                                    close = panel.key(key, &mut screen.input);
                                    if close && key.code == KeyCode::Enter {
                                        screen.focus_input();
                                        screen.cmd_sel.set(0);
                                        screen.hints_hidden = true;
                                        screen.arguments = None;
                                    }
                                }
                                Overlay::Settings(panel) => setting = panel.key(key),
                                Overlay::Work(panel) if key.code==KeyCode::Char('r') && key.modifiers.is_empty() && key.kind==KeyEventKind::Press => retry_worker=panel.agent_index(),
                                Overlay::Work(_) => screen.work_key(key, page),
                                Overlay::Queue(panel) => {
                                    let shortcut = panel.editor.is_none() && key.modifiers.is_empty()
                                        && key.kind == KeyEventKind::Press;
                                    let changed = |item: &super::state::FollowUp| item.target.as_ref().is_some_and(|t| Some(t) != queue_target.as_ref());
                                    if shortcut && key.code == KeyCode::Char('t') {
                                        if let Some(item) = screen.queued.get_mut(panel.cursor).filter(|item| changed(item)) {
                                            item.target = queue_target;
                                            screen.queue_paused = true;
                                            screen.queue_changed();
                                        }
                                    } else if shortcut && key.code == KeyCode::Char('p') && screen.queue_paused
                                        && screen.queued.front().is_some_and(changed) {
                                        panel.cursor = 0;
                                    } else {
                                        if panel.editor.is_some() && key.code == KeyCode::Esc {
                                            // Surface the explicit resume/review action after cancelling.
                                            screen.menu_keys = true;
                                        }
                                        if key.code==KeyCode::Enter && key.modifiers.is_empty() && !panel.choosing_file(){
                                            if let Some(input)=panel.editor.as_ref(){
                                                if let Err(error)=input.attachments.check(screen.attach.vision){screen.flash(error);continue}
                                            }
                                        }
                                        close = panel.key(key, &mut screen.queued, &mut screen.queue_paused);
                                        if panel.editor.is_none() && (matches!(key.code, KeyCode::Char('p') | KeyCode::Delete | KeyCode::Enter)
                                            || (key.code == KeyCode::Char('z') && key.modifiers == KeyModifiers::CONTROL)
                                            || (matches!(key.code, KeyCode::Up | KeyCode::Down) && key.modifiers.contains(KeyModifiers::SHIFT))) {
                                            if close || screen.queued.is_empty() { screen.state.step = false; }
                                            screen.queue_changed();
                                        }
                                    }
                                }
                                Overlay::Tasks(panel) => {
                                    let rows = screen.overlay_hit.get().map_or(1, |hit| hit.shown.max(1));
                                    history_action = panel.key(key, rows, &screen.transcript);
                                }
                                Overlay::Receipt(panel) => {
                                    if let Some(receipt) = screen.transcript.task_receipt(panel.id) {
                                        let actions = ReceiptPanel::actions(receipt);
                                        match key.code {
                                            KeyCode::Up => panel.move_cursor(-1, actions.len()),
                                            KeyCode::Down => panel.move_cursor(1, actions.len()),
                                            KeyCode::Home => panel.cursor = 0,
                                            KeyCode::End => panel.cursor = actions.len() - 1,
                                            KeyCode::Enter => {
                                                let action = actions[panel.cursor.min(actions.len() - 1)];
                                                receipt_action = Some((panel.id, action));
                                            }
                                            _ => {}
                                        }
                                    } else {
                                        close = true;
                                    }
                                }
                                Overlay::Palette(p) => match key.code {
                                    KeyCode::Up => p.move_cursor(-1),
                                    KeyCode::Down => p.move_cursor(1),
                                    KeyCode::PageUp => p.move_cursor(-page),
                                    KeyCode::PageDown => p.move_cursor(page),
                                    KeyCode::Home => p.cursor = 0,
                                    KeyCode::End => p.move_cursor(10_000),
                                    KeyCode::Esc => close = true,
                                    KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                                        p.query.clear();
                                        p.cursor = 0;
                                    }
                                    KeyCode::Backspace => p.pop(),
                                    code => {
                                        if let Some(ch) = accepted_char(&code, key.modifiers) {
                                            p.push(ch);
                                        }
                                    }
                                },
                                Overlay::Picker(p) if p.confirming() => {
                                    use overlay::ModelAction;
                                    if let Some((action, model)) = p.decision(key, screen.overlay_hit.get(), screen.theme) {
                                        match action {
                                            ModelAction::Default => model_setting = Some(("default", model)),
                                            ModelAction::Backup => model_setting = Some(("backup", model)),
                                            ModelAction::Retry(id) => accept = Some((p.model_id(), model, Some(id))),
                                        }
                                    }
                                    screen.overlay_hit.set(None);
                                }
                                Overlay::Picker(_) if key.code == KeyCode::Char('r') && key.modifiers == KeyModifiers::CONTROL => {
                                    screen.open_sessions(bg_tx, "");
                                }
                                Overlay::Picker(p) => match key.code {
                                    KeyCode::Up => p.move_cursor(-1),
                                    KeyCode::Down => p.move_cursor(1),
                                    KeyCode::PageUp if p.scroll_details(-1) => {}
                                    KeyCode::PageDown if p.scroll_details(1) => {}
                                    KeyCode::PageUp => p.move_cursor(-page),
                                    KeyCode::PageDown => p.move_cursor(page),
                                    KeyCode::Home => p.move_cursor(isize::MIN),
                                    KeyCode::End => p.move_cursor(isize::MAX),
                                    KeyCode::Tab => p.toggle_catalog(),
                                    KeyCode::F(5) if key.kind==KeyEventKind::Press && p.model_id().is_some() => {
                                        if key.modifiers==KeyModifiers::SHIFT {
                                            discovery.refresh(None);
                                        } else if key.modifiers.is_empty() {
                                            if let Some(nick)=p.refresh_provider(){discovery.refresh(Some(nick));}
                                        }
                                    }
                                    KeyCode::F(2) => {
                                        p.toggle_details();
                                    }
                                    KeyCode::F(9) if key.kind == KeyEventKind::Press && !p.scroll_details(0) => {
                                        test_model = p.selected_model().map(str::to_owned);
                                    }
                                    KeyCode::F(number @ 6..=8) if key.kind == KeyEventKind::Press && !p.scroll_details(0) => {
                                        p.request(number);
                                        screen.overlay_hit.set(None);
                                    }
                                    KeyCode::Esc if p.scroll_details(0) => {
                                        p.toggle_details();
                                    }
                                    KeyCode::Esc => close = true,
                                    KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => p.clear_filter(),
                                    KeyCode::Backspace => p.pop_filter(),
                                    KeyCode::Enter => {
                                        accept = p.activate().map(|chosen| (p.model_id(), chosen, None));
                                    }
                                    code => {
                                        if let Some(ch) = accepted_char(&code, key.modifiers) {
                                            p.push_filter(ch);
                                        }
                                    }
                                },
                                Overlay::Help(h) => match key.code {
                                    KeyCode::Esc | KeyCode::Char('q') => close = true,
                                    KeyCode::Tab => h.switch_page(),
                                    KeyCode::Up => h.scroll_by(-1),
                                    KeyCode::Down => h.scroll_by(1),
                                    KeyCode::PageUp => h.scroll_by(-page),
                                    KeyCode::PageDown => h.scroll_by(page),
                                    KeyCode::Home => h.scroll = 0,
                                    KeyCode::End => h.scroll_by(isize::MAX),
                                    _ => {}
                                },
                                Overlay::Diff(_) if !(key.modifiers - KeyModifiers::SHIFT).is_empty() => {}
                                Overlay::Diff(d) => match key.code {
                                    KeyCode::Char('u' | 'U') if d.undo_epoch.is_some() && !screen.busy => {
                                        screen.overlay_hit.set(None);
                                        d.confirm_undo = true;
                                        d.undo_notice = None;
                                    }
                                    KeyCode::Char('y' | 'Y') if d.confirm_undo && !screen.busy => {
                                        undo_epoch = d.undo_epoch;
                                        d.confirm_undo = false;
                                    }
                                    KeyCode::Esc | KeyCode::Char('n' | 'N') if d.confirm_undo => {
                                        d.confirm_undo = false;
                                    }
                                    KeyCode::Char('o') if !d.confirm_undo => companion = d.output.clone(),
                                    _ => {}
                                },
                                Overlay::Output(_) => {}
                                Overlay::Rewind(review) => rewind_action=review.panel.key(key),
                                Overlay::Undo(panel) => match key.code {
                                    KeyCode::Esc | KeyCode::Char('n' | 'N') => close = true,
                                    KeyCode::Up => panel.step(-1),
                                    KeyCode::Down => panel.step(1),
                                    KeyCode::PageUp => panel.step(-page),
                                    KeyCode::PageDown => panel.step(page),
                                    KeyCode::Home => panel.step(isize::MIN),
                                    KeyCode::End => panel.step(isize::MAX),
                                    KeyCode::Char('y') if key.kind==KeyEventKind::Press && key.modifiers.is_empty() && panel.can_apply() => apply_restore = true,
                                    _ => {}
                                },
                                Overlay::Edit(panel) => match key.code {
                                    KeyCode::Esc => close = true,
                                    KeyCode::Enter if key.modifiers.is_empty() && key.kind == KeyEventKind::Press => submit_edit = true,
                                    _ => panel.edit(key),
                                },
                                Overlay::Branch(panel) => match key.code {
                                    KeyCode::Tab if key.kind==KeyEventKind::Press && key.modifiers.is_empty()=> {
                                        if let Some(other)=&mut panel.alternative {std::mem::swap(&mut panel.project,other);}
                                    }
                                    KeyCode::Esc => close = true,
                                    KeyCode::Up => panel.step(-1),
                                    KeyCode::Down => panel.step(1),
                                    KeyCode::PageUp => panel.step(-page),
                                    KeyCode::PageDown => panel.step(page),
                                    KeyCode::Home => panel.select(0),
                                    KeyCode::End => panel.select(usize::MAX),
                                    KeyCode::Enter if key.modifiers.is_empty() && key.kind==KeyEventKind::Press => branch_commit=true,
                                    _ => {}
                                },
                                Overlay::Sessions(s) => {
                                    if !s.handle_browser_key(key) {
                                        match key.code {
                                            KeyCode::Up => s.move_cursor(-1),
                                            KeyCode::Down => s.move_cursor(1),
                                            KeyCode::PageUp => s.move_cursor(-page),
                                            KeyCode::PageDown => s.move_cursor(page),
                                            KeyCode::Esc => close = true,
                                            KeyCode::Backspace => s.pop(),
                                            KeyCode::Enter => resume = s.selected().map(|entry| (entry.name.clone(), s.selected_match())),
                                            code => {
                                                if let Some(ch) = accepted_char(&code, key.modifiers) {
                                                    s.push(ch);
                                                }
                                            }
                                        }
                                    }
                                    branch_source=s.branch_request.take();
                                    rename_target=s.rename.take();
                                    if let Some(jump)=s.parent_jump.take(){resume=Some(jump);}
                                    if let Some(name) = s.deleted.take() {
                                        screen.parked.remove(&name);
                                        screen.reading_marks.remove(&name);
                                        if screen.previous_session.as_ref()==Some(&name) {screen.previous_session=None;}
                                    }
                                }
                                Overlay::Changeset(c) => {
                                    if let Some(action) = c.key(key, screen.overlay_hit.get(), screen.theme) {
                                        changeset_done = Some((std::mem::take(&mut c.files), action));
                                        close = true;
                                    }
                                }
                                Overlay::Search(search) if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('r') => {
                                    let query = search.query.clone();
                                    screen.open_sessions(bg_tx, &query);
                                }
                                Overlay::Search(_) => screen.search_key(key),
                            }
                        }
                        if let Some(index)=retry_worker {
                            if screen.busy {screen.flash("Wait for the current task to finish");}
                            else if let Some((handle,cancel))=launch_task(screen,&sess.cfg,&shared_agent,&tx,format!("Retry agent #{}",index+1),Some(index)).await{
                                runner=Some(handle);
                                current_cancel=Some(cancel);
                                screen.close_overlay();
                            }
                            continue;
                        }
                        if rewind_action != overlay::rewind::Action::None {
                            let mut guard=shared_agent.lock().await;
                            if let Some(agent)=guard.as_mut() { screen.handle_history_action(agent, rewind_action,sess); }
                            continue;
                        }
                        if apply_restore {
                            let guard=shared_agent.lock().await;
                            if let Some(agent)=guard.as_ref() { screen.apply_file_restore(agent); }
                            continue;
                        }
                        if let Some(target)=rename_target {
                            if screen.busy {screen.flash(BUSY_TEXT);continue;}
                            let mut editor=overlay::Editor::new(overlay::Field::Rename);
                            editor.target=Some(target);
                            screen.push_overlay(Overlay::Edit(editor));continue;
                        }
                        if let Some(source)=branch_source {
                            screen.choose_branch_point(&source);
                            continue;
                        }
                        if submit_edit {
                            if let Err(error) = screen.submit_edit(&shared_agent, sess).await {
                                if let Some(Overlay::Edit(panel)) = &mut screen.overlay {
                                    panel.error = Some(error);
                                }
                            }
                            continue;
                        }
                        if branch_commit {
                            screen.push_overlay(Overlay::Edit(overlay::Editor::new(overlay::Field::Branch)));
                            continue;
                        }
                        if let Some(action) = history_action {
                            screen.apply_task_action(action);
                            continue;
                        }
                        if let Some((title, output)) = companion {screen.open_tool_output(title, output);}
                        match setting {
                            SettingsAction::None => {}
                            SettingsAction::Reading(prefs)=>screen.save_reading(sess,prefs),
                            SettingsAction::SetSummaryDisplay(mode) => screen.save_summary_display(sess,mode),
                            SettingsAction::SetToolDisplay(mode) => screen.save_tool_display(sess,mode),
                            SettingsAction::EditContext => screen.edit_context(sess),
                            SettingsAction::SaveContext => {
                                if screen.save_context(sess) {
                                    refresh_agent=true;
                                    if let Some(tx)=&screen.capability_updates {tx.send_replace(Arc::new(sess.cfg.clone()));}
                                }
                            }
                            SettingsAction::Close => close = true,
                            SettingsAction::ApplyEffort(value)=>{
                                if !screen.busy {set_effort(screen,&shared_agent,sess,EffortChoice::Named(&value)).await;}
                                close=true;
                            }
                            SettingsAction::ApplyTheme(name) => {
                                screen.set_preference(sess, Preference::Theme(name));
                                close = true;
                            }
                            SettingsAction::ApplyPermission(mode) => {
                                screen.set_permission(permission, mode);
                                close = true;
                            }
                            SettingsAction::Set(setting, value) => {
                                let on = value == "on";
                                match setting {
                                    Setting::Approvals => {
                                        if let Some(mode) = PermissionMode::parse(&value) {
                                            screen.set_permission(permission, mode);
                                        }
                                    }
                                    Setting::Theme => {
                                        if let Some(name) = theme::ThemeName::parse(&value) {
                                            screen.set_preference(sess, Preference::Theme(name));
                                        }
                                    }

                                    Setting::Sidebar => screen.set_preference(sess, Preference::Sidebar(on)),
                                    Setting::Bell => screen.set_preference(sess, Preference::Bell(on)),
                                }
                            }
                            SettingsAction::Command(command) => {
                                if screen.busy {
                                    if let Some(Overlay::Settings(panel)) = &mut screen.overlay {
                                        panel.set_feedback("Available when the task finishes".to_string());
                                    }
                                } else {
                                    let parent = screen.overlay.take();
                                    screen.menu_keys = false;
                                    run_command(command.trim_start_matches('/'), screen, &shared_agent, sess, permission, bg_tx).await;
                                    if screen.overlay.is_some() {
                                        screen.overlay_parents.extend(parent);
                                    } else {
                                        screen.overlay = parent;
                                    }
                                }
                            }
                        }
                        if let Some((id, action)) = receipt_action.filter(|(id, action)| {
                            screen.transcript.task_receipt(*id).is_some_and(|receipt| action.unavailable(receipt, screen).is_none())
                        }) {
                            match action {
                                ReceiptAction::Details => screen.open_failure_details(id),
                                ReceiptAction::Audit => {
                                    if let Some(receipt) = screen.transcript.task_receipt(id) {
                                        let text = super::session::task_markdown(receipt);
                                        screen.report(&format!("Task {id} · /export task {id} [path]"), text);
                                    }
                                }
                                ReceiptAction::FixCheck => screen.draft_check_fix(id),
                                ReceiptAction::Changes | ReceiptAction::Undo => {
                                    screen.open_task_patch(id, action == ReceiptAction::Undo);
                                }
                                ReceiptAction::Retry | ReceiptAction::Edit | ReceiptAction::Resume | ReceiptAction::RetryQueue | ReceiptAction::Skip => {
                                    use super::recovery::Recovery;
                                    let intent=match action {
                                        ReceiptAction::Edit=>Recovery::Edit,
                                        ReceiptAction::Resume=>Recovery::Continue,
                                        ReceiptAction::RetryQueue=>Recovery::Queue,
                                        ReceiptAction::Skip=>Recovery::Skip,
                                        _=>Recovery::Retry,
                                    };
                                    screen.leave_task_details();
                                    if let Some(task) = screen.recover(id, intent,false) {
                                        screen.browse.set(false);
                                        screen.focus.set(None);
                                        if let Some((handle, cancel)) = launch_task(screen, &sess.cfg, &shared_agent, &tx, task, None).await {
                                            runner = Some(handle);
                                            current_cancel = Some(cancel);
                                        } else {
                                            screen.finish_queued(&TaskStatus::Cancelled);
                                        }
                                    }
                                }
                                ReceiptAction::Continue => {
                                    screen.leave_task_details();
                                    screen.browse.set(false);
                                    screen.focus.set(None);
                                }
                            }
                        }
                        if let Some(epoch)=undo_epoch {
                            let guard=shared_agent.lock().await;
                            let preview=guard.as_ref().and_then(|a|a.ctx.checkpointing.as_ref())
                                .ok_or_else(||"No checkpoint available".to_string())
                                .and_then(|cp|cp.preview_history_undo(&[epoch]).map_err(|e|e.to_string()));
                            match preview {
                                Ok(p)=>screen.push_overlay(Overlay::Undo(overlay::UndoReview::new(p))),
                                Err(error)=>if let Some(Overlay::Diff(d))=&mut screen.overlay { d.undo_notice=Some(error); }
                            }
                            continue;
                        }
                        if close {
                            screen.close_overlay();
                        }
                        if let Some(model) = test_model {
                            screen.test_model(model, &shared_agent, &sess.cfg, bg_tx).await;
                        }
                        if let Some((setting, id)) = model_setting {
                            screen.model_setting(sess, setting, &id);
                        }
                        if let Some((picker_id, chosen, retry)) = accept {
                            if let Some(task) = apply_selection(screen, &shared_agent, sess, picker_id, chosen, retry).await {
                                if let Some((handle, cancel)) = launch_task(screen, &sess.cfg, &shared_agent, &tx, task, None).await {
                                    runner = Some(handle);
                                    current_cancel = Some(cancel);
                                }
                            }
                        }
                        if let Some((files, review)) = changeset_done {
                            use overlay::ReviewAction;
                            // hand the per-file verdict back to the agent task
                            if let Some((paths, reply)) = screen.changeset_reply.take() {
                                // Approval is provisional until the reviewer rechecks the disk.
                                // ToolEnd reports the actual result once per call.
                                use crate::tools::ReviewIntent;
                                let intent = match &review {
                                    ReviewAction::Reread => ReviewIntent::Reread,
                                    ReviewAction::Block => ReviewIntent::Block,
                                    ReviewAction::Revise(_) => ReviewIntent::Revise,
                                    _ => ReviewIntent::Decide,
                                };
                                let verdicts = paths.into_iter().zip(files).map(|(path, file)| {
                                    let action = match &review {
                                        ReviewAction::Reread => "reread requested",
                                        ReviewAction::Block => "blocked for task",
                                        ReviewAction::Revise(_) => "revision requested",
                                        _ if !file.accepted => "rejected",
                                        _ if file.hunks.contains(&false) => "partial selection",
                                        ReviewAction::Overwrite => "overwrite approved",
                                        _ => "approved pending disk check",
                                    };
                                    screen.audit.notes.push(format!("Review · {action} · {} {}", file.kind,file.path));
                                    crate::tools::ReviewedFile { path, accepted: file.accepted, feedback:file.feedback, hunks:file.hunks }
                                }).collect();
                                let note=if let ReviewAction::Revise(reason)=review {Some(reason)}else{None};
                                let _ = reply.send(crate::tools::ReviewOutcome { files: verdicts, note, intent });
                            }
                        }
                        if let Some((prefix, found)) = resume {
                            let result=resume_session(screen,&shared_agent,sess,&prefix).await;
                            match result {
                                Ok(()) => {
                                    // A successful switch also dismisses any search or
                                    // model picker belonging to the previous conversation.
                                    screen.close_all_overlays();
                                    if screen.workspace.opening() {
                                        screen.workspace.search = found;
                                    } else if let Some((turn, term)) = found {
                                        if let Some(agent) = shared_agent.lock().await.as_ref() {
                                            screen.show_session_match(agent, turn, term);
                                        }
                                    }
                                }
                                Err(error) => {
                                    if let Some(Overlay::Sessions(browser)) = &mut screen.overlay {
                                        browser.show_error(error);
                                    }
                                }
                            }
                        }
                        continue;
                    }

                    // Ctrl+L used to evict searchable history. Keep it inert
                    // without disturbing the current selection or draft.
                    if key.code == KeyCode::Char('l') && key.modifiers == KeyModifiers::CONTROL {continue;}
                    // The active completion gets first refusal, even during a task.
                    if screen.completion_key(key) { continue; }
                    if let Some(action) = screen.keymap.chat(key) {
                        if key.kind != KeyEventKind::Press { continue; }
                        match action {
                            Action::Help => screen.push_overlay(screen.help_overlay(true)),
                            Action::Settings => screen.open_settings(sess),
                            Action::NextHit | Action::PreviousHit => screen.repeat_search(action == Action::PreviousHit),
                            Action::Agents => screen.open_agents(),
                            Action::Tasks => screen.open_tasks(""),
                            Action::Permissions => screen.open_permissions(),
                            Action::Sessions => screen.open_sessions(bg_tx, ""),
                            Action::Search => screen.open_search(),
                            Action::Palette => screen.open_palette(),
                            Action::Dashboard => screen.workspace.dashboard(),
                            Action::NewChat if screen.busy => screen.workspace.create(""),
                            Action::Models if screen.busy => screen.flash(BUSY_TEXT),
                            Action::NewChat => {
                                screen.input.stage_command("/new");
                                screen.focus_input();
                                screen.arguments = None;
                                screen.cmd_sel.set(0);
                            }
                            Action::Models => {
                                run_command("model", screen, &shared_agent, sess, permission, bg_tx).await;
                            }
                            Action::Sidebar => screen.set_preference(sess, Preference::Sidebar(!screen.sidebar)),
                            Action::Summaries => {
                                screen.set_summary_display(screen.transcript.summary_display().next());
                            }
                            Action::Details => {
                                let next = screen.transcript.tool_display().next();
                                screen.transcript.set_tool_display(next);
                                screen.flash(format!("Tools{}{}", screen.theme.separator(), next.label()));
                            }
                            Action::Result => {
                                if let Some(idx) = screen.transcript.last_tool() {
                                    screen.open_transcript_entry(idx);
                                } else { screen.flash("No tool results yet"); }
                            }
                            Action::Recall if screen.input.has_parked_draft() => screen.flash("Finish the command first"),
                            Action::Recall => screen.push_overlay(Overlay::Recall(overlay::Recall::new(screen))),
                            Action::Expand | Action::Fold | Action::Stash | Action::Prepend if screen.browse.get() => {},
                            Action::Expand => screen.input.toggle_expanded(),
                            Action::Fold => if !screen.input.toggle_fold() { screen.flash("No large paste to fold"); },
                            Action::Stash => {
                                if let Err(message) = screen.input.swap_draft() { screen.flash(message); }
                                screen.arguments = None;
                                screen.cmd_sel.set(0);
                            }
                            Action::Prepend => screen.queue_first(),
                            Action::Queue if screen.queued.is_empty() => screen.flash("Queue is empty"),
                            Action::Queue => screen.push_overlay(Overlay::Queue(overlay::Queue::default())),
                        }
                        continue;
                    }
                    if key.code == KeyCode::Enter && key.modifiers.is_empty() && (screen.browse.get() || screen.input.text.is_empty()) {
                        if let Some(index) = screen.selected_hit() {
                            screen.open_transcript_entry(index);
                            continue;
                        }
                    }
                    if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::ALT {
                        if let Some(index) = screen.pinned_question() {
                            screen.back_to_question(index);
                            continue;
                        }
                    }
                    if screen.browse.get() {
                        handle_browse(screen, &key);
                        continue;
                    }
                    if shortcuts::backtab(key) {
                        if key.kind == KeyEventKind::Press && !screen.busy {
                            set_effort(screen, &shared_agent, sess, EffortChoice::Step(1)).await;
                        }
                        continue;
                    }
                    if key.code != KeyCode::Esc {
                        screen.highlight.set(None);
                    }
                    if !matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                        screen.hints_hidden = false;
                    }
                    if !matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::Enter) {
                        screen.cmd_sel.set(0);
                        screen.arguments = None;
                    }
                    match key.code {
                        KeyCode::Esc if key.modifiers.is_empty() => handle_work_area_escape(screen),
                        code if super::input::is_newline(code, key.modifiers) => screen.input.newline(),
                        KeyCode::Enter | KeyCode::Tab if !key.modifiers.is_empty() => {}
                        KeyCode::Enter if screen.input.retry_id.is_some() => {
                            let id=screen.input.retry_id.unwrap();
                            if !screen.input.text.trim().is_empty() {
                                if let Some(task)=screen.recover(id,super::recovery::Recovery::SubmitEdit,false) {
                                    if let Some((handle,cancel))=launch_task(screen,&sess.cfg,&shared_agent,&tx,task,None).await {
                                        runner=Some(handle);
                                        current_cancel=Some(cancel);
                                    }
                                }
                            }
                        }
                        KeyCode::Enter if screen.preview_skill_input() => {}
                        KeyCode::Enter if screen.accept_suggestion() => {}
                        KeyCode::Down if key.modifiers == KeyModifiers::ALT && screen.queue_paused
                            && !screen.queued.is_empty() && !screen.input.is_command() => {
                            if key.kind == KeyEventKind::Press {
                                if let Some(text) = screen.submit_draft() { screen.enqueue(text); }
                            }
                        }
                        KeyCode::Enter => {
                            if screen.blocked_command().is_some() { continue; }
                            let command = screen.input.is_command();
                            if !command && screen.delivery.choice==Some(super::delivery::Mode::Expired) {
                                screen.delivery.choice=None;
                                screen.flash(if screen.busy {
                                    "Turn ended · not delivered · choose a new action with Alt+M"
                                } else {
                                    "Turn ended · not delivered · Enter sends a new turn"
                                });
                                continue;
                            }
                            if !screen.busy && screen.delivery.choice.is_none() {
                                if let Some(content) = screen.input.remember_request() {
                                    screen.open_memory(Some(crate::agent::memory::draft(content,"Natural request")),true);
                                    continue;
                                }
                            }
                            let Some(text) = screen.submit_draft() else {continue;};
                            let task = if command {
                                if !text.split_whitespace().next().is_some_and(|v|v.eq_ignore_ascii_case("/btw") || v.eq_ignore_ascii_case("/remember")) {
                                    screen.record_input(&text, true);
                                }
                                run_command(text[1..].trim(), screen, &shared_agent, sess,
                                    permission, bg_tx).await
                            } else if screen.busy {
                                screen.route_draft(text,current_cancel.as_deref());
                                None
                            } else if let Some(mode) = screen.delivery.choice.take() {
                                match mode {
                                    super::delivery::Mode::Aside => screen.ask_btw(&text),
                                    super::delivery::Mode::Queue => screen.enqueue(text),
                                    _ => {
                                        screen.input.set_text(text);
                                        screen.flash("Turn ended · not delivered · Enter sends a new turn");
                                    }
                                }
                                None
                            } else {
                                screen.shell.send_next=true;
                                Some(text)
                            };
                            if let Some(task) = task {
                                match launch_task(screen, &sess.cfg, &shared_agent, &tx, task, None).await {
                                    Some((handle, cancel)) => {
                                        runner = Some(handle);
                                        current_cancel = Some(cancel);
                                    }
                                    None => screen.busy = false,
                                }
                            }
                        }
                        KeyCode::Tab if screen.can_choose_prompt() => screen.next_prompt(),
                        KeyCode::Tab => {
                            let token = crate::agent::console::pending_command(&screen.input.text);
                            if token.is_some() {
                                screen.complete_command_input();
                            } else if screen.input.is_command() {
                                screen.complete_argument(
                                    &sess.cfg,
                                    sess.provider.as_deref(),
                                    sess.model.as_deref(),
                                );
                            } else {
                                screen.reopen_mentions();
                            }
                        }
                        KeyCode::Home if key.modifiers == KeyModifiers::CONTROL => {
                            screen.scroll_to_top()
                        }
                        KeyCode::End if key.modifiers == KeyModifiers::CONTROL => {
                            screen.scroll_to_bottom()
                        }
                        KeyCode::PageUp => screen.scroll_up(screen.page_rows()),
                        KeyCode::PageDown => screen.scroll_down(screen.page_rows()),
                        code => {
                            let budget = screen.input_budget();
                            screen.input.edit_key(key, budget, true);
                            if accepted_char(&code, key.modifiers).is_some() {
                                drain_typed_text(&mut screen.input, &mut events).await;
                            }
                        }
                    }
                }
                Some(Ok(CtEvent::Mouse(me))) => {
                    if screen.overlay.is_none() && !screen.has_approval() && me.kind==MouseEventKind::Down(MouseButton::Left) {
                        if let Some(action) = screen.btw.click(Position::new(me.column,me.row)) {
                            if let Some(text) = screen.handle_btw(action) { port.submit(text); }
                            continue;
                        }
                    }
                    screen.link_pointer = if me.kind==MouseEventKind::Moved && screen.overlay.is_none() && !screen.has_approval(){
                        let position=Position::new(me.column,me.row);
                        screen.composer_hits.borrow().link_at(position).map(|_|position)
                    } else {None};
                    if screen.has_approval() {
                        match me.kind {
                            MouseEventKind::ScrollUp => screen.scroll_approval(-1),
                            MouseEventKind::ScrollDown => screen.scroll_approval(1),
                            MouseEventKind::Down(MouseButton::Left) => {
                                let position = Position::new(me.column, me.row);
                                let viewport = screen.approval_viewport.get();
                                if let Some(code) = screen.front_approval().and_then(|p| viewport.shortcut(p.ask.id,position)) {
                                    handle_approval(screen, &code.into());
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    let position = Position::new(me.column, me.row);
                    if matches!(&screen.overlay,Some(Overlay::Changeset(panel)) if panel.draft_focus) {
                        continue;
                    }
                    if screen.overlay.is_some() {
                        match me.kind {
                            MouseEventKind::ScrollUp => screen.overlay_scroll(-1, position),
                            MouseEventKind::ScrollDown => screen.overlay_scroll(1, position),
                            MouseEventKind::Down(MouseButton::Left) => {
                                screen.overlay_click(position);
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if screen.scrollbar_mouse(me) {
                        continue;
                    }
                    match me.kind {
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                            let up = me.kind == MouseEventKind::ScrollUp;
                            if screen.command_hit.get().is_some_and(|hit| hit.area.contains(position)) {
                                screen.move_command_sel(if up { -1 } else { 1 });
                            } else if up {
                                screen.scroll_up(3);
                            } else {
                                screen.scroll_down(3);
                            }
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let action = screen.composer_hits.borrow().at(position);
                            // Stop belongs to the task even when Esc belongs to
                            // a completion list, history preview or parked draft.
                            if action != Some(ComposerAction::Stop)
                                && (screen.command_hit.get().is_some_and(|hit| hit.area.contains(position)) || screen.click_input(position)) {
                                continue;
                            }
                            if let Some(action) = action {
                                match action {
                                    ComposerAction::Stop => stop_current_task(screen, current_cancel.as_deref()),
                                    ComposerAction::Example(index) => screen.insert_example(index),
                                    ComposerAction::RecentSession(name) => {
                                        screen.open_sessions(bg_tx, "");
                                        if let Some(Overlay::Sessions(browser)) = &mut screen.overlay {
                                            browser.request_selection(name);
                                        }
                                    }
                                    ComposerAction::Directory => {
                                        use unicode_width::UnicodeWidthStr;
                                        if !screen.busy && screen.cwd.width() + 10 <= usize::from(screen.body_area.get().width) {
                                            screen.flash(theme::sanitize_terminal(&screen.cwd).replace('\n', " "));
                                        } else {
                                            screen.report("Working directory", screen.cwd.clone());
                                        }
                                    }
                                    ComposerAction::Effort => {
                                        screen.open_effort(sess);
                                    }
                                    ComposerAction::Permissions => {
                                        screen.open_permissions();
                                    }
                                    ComposerAction::Follow => screen.follow_latest(),
                                    ComposerAction::OriginalQuestion(index) => screen.back_to_question(index),
                                    ComposerAction::QueueItem(cursor) => {
                                        if cursor < screen.queued.len() {
                                            screen.overlay = Some(Overlay::Queue(overlay::Queue {cursor, ..Default::default()}));
                                        }
                                    }
                                    ComposerAction::Link(url) => {
                                        if me.modifiers.contains(KeyModifiers::CONTROL){screen.click_transcript(position, me.modifiers);} else {copy_text(screen, &url);}
                                    }
                                    ComposerAction::Result(index) => screen.open_transcript_entry(index),
                                    ComposerAction::SearchFile(index, file) => {
                                        if screen.transcript.toggle_search_file(index,file) {
                                            screen.keep_result_visible(index);
                                        }
                                    }
                                    ComposerAction::CommandLog(id,back) => {
                                        if let Some(index) = screen.transcript.command_log(id,back) {
                                            screen.open_transcript_entry(index);
                                        } else {
                                            screen.open_task_receipt(Some(id));
                                        }
                                    }
                                    ComposerAction::Code { entry, block, copy } => {
                                        let action = screen.code_action(entry, block, copy);
                                        screen.apply_reader_action(action);
                                    }
                                    ComposerAction::FailureDetails(id) => screen.open_failure_details(id),
                                    ComposerAction::TaskDetails(id) => screen.open_task_receipt(Some(id)),
                                    ComposerAction::TaskPatch { id, undo } => screen.open_task_patch(id, undo),
                                    ComposerAction::ToggleSidebarSection(section) => screen.sidebar_folds.toggle(section),
                                    ComposerAction::Key(_) => {}
                                    ComposerAction::Command(command) => {
                                        if let Some(task) = run_command(command, screen, &shared_agent, sess, permission, bg_tx).await {
                                            screen.focus_input();
                                            if let Some((handle, cancel)) = launch_task(screen, &sess.cfg, &shared_agent, &tx, task, None).await {
                                                runner = Some(handle);
                                                current_cancel = Some(cancel);
                                            }
                                        }
                                    }
                                }
                                continue;
                            }
                            screen.click_transcript(position, me.modifiers);
                        }
                        MouseEventKind::Down(MouseButton::Right) => {
                            let area = screen.body_area.get();
                            if area.contains(position) {
                                let row = (me.row - area.y) as usize;
                                let owner = screen.hit_owner.borrow().get(row).copied();
                                if let Some(idx) = owner.filter(|i| *i != usize::MAX) {
                                    copy_entry(screen, idx);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(Ok(CtEvent::Paste(text))) => {
                    screen.draft_changed();
                    if screen.overlay.is_none() && !screen.has_approval() && screen.btw.paste(&text) {continue;}
                    if screen.paste_review(&text) { continue; }
                    if !screen.has_approval() {
                        if let Some(reader) = screen.overlay.as_mut().and_then(Overlay::reader_mut) {
                            reader.paste(&text);
                            continue;
                        }
                        match &mut screen.overlay {
                            Some(Overlay::Search(search)) => {
                                search.query.push_str(&theme::sanitize_terminal(&text).replace('\n', " "));
                                search.cursor = 0;
                                search.refresh(&screen.transcript);
                            }
                            Some(Overlay::Palette(p)) => {
                                p.query.push_str(&theme::sanitize_terminal(&text).replace('\n', " "));
                                p.cursor = 0;
                            }
                            Some(Overlay::Edit(panel)) => panel.paste(&text),
                            Some(Overlay::Picker(p)) if !p.confirming() => p.paste_filter(&text),
                            Some(Overlay::Sessions(browser)) => browser.paste(&text),
                            Some(Overlay::Recall(panel)) => panel.paste(&text, &screen.input),
                            Some(Overlay::Tasks(panel)) => panel.paste(&text, &screen.transcript),
                            Some(Overlay::Queue(panel)) => {
                                if let Some(editor) = &mut panel.editor {
                                    editor.paste(&text);
                                }
                            }
                            None => {
                                screen.focus_input();
                                screen.hints_hidden = false;
                                screen.cmd_sel.set(0);
                                screen.arguments = None;
                                let pasted_skill=screen.input.text.trim().is_empty() && text.trim_start().starts_with("/skill:");
                                screen.input.paste(&text);
                                if pasted_skill {
                                    screen.input.attachments.literal=true;
                                    screen.hints_hidden=true;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
        }
    }

    if let Some(mut compaction) = screen.compaction.take() {
        compaction.cancel();
        let _ = compaction.handle.await;
    }
    if let Some(flag) = &current_cancel {
        flag.store(true, Ordering::Relaxed);
    }
    screen.deny_pending_approvals("session closed");
    screen.changeset_reply.take();
    approvals.close();
    reviews.close();
    if let Some(mut handle) = runner.take() {
        if tokio::time::timeout(std::time::Duration::from_secs(5), &mut handle)
            .await
            .is_err()
        {
            handle.abort();
            let _ = handle.await;
        }
        while let Ok(event) = rx.try_recv() {
            match event {
                Pump::Ev(event) => screen.consume(event),
                Pump::Command(..) => (),
                Pump::Done {
                    result,
                    changes,
                    epoch,
                } => {
                    screen.record_permissions(permission.finish());
                    screen.mode = permission.get();
                    screen.audit.epoch = epoch;
                    let status = match result {
                        Ok(_) => TaskStatus::Completed,
                        Err(crate::agent::AgentError::Cancelled) => TaskStatus::Cancelled,
                        Err(error) => TaskStatus::Failed(Box::new(Failure::describe(&error))),
                    };
                    screen.finish_goal();
                    screen.show_task_result(status, changes.unwrap_or_default());
                }
            }
        }
    }
    if let Some(jobs) = &sess.jobs {
        jobs.stop_all();
    }
    screen.finish_queued(&TaskStatus::Cancelled);
    let returned = shared_agent.lock().await.take();
    if returned.is_none() {
        screen.save_state().map_err(anyhow::Error::msg)?;
    }
    Ok(returned)
}

impl Screen {
    fn finish_goal(&mut self) -> Option<(Level, String)> {
        use crate::agent::goal::State;
        if !std::mem::take(&mut self.goal_active) {
            return None;
        }
        let goal = self.goal.as_ref()?.lock().unwrap();
        let evidence = goal.evidence();
        let level = if goal.state == State::Complete {
            Level::Info
        } else {
            Level::Warn
        };
        let mut lines = vec![goal.summary()];
        if !goal.reason.is_empty() {
            lines.push(goal.reason.clone());
        }
        if !evidence.is_empty() {
            lines.push(evidence);
        }
        let summary = lines.join("\n");
        self.audit.notes.push(summary.clone());
        Some((level, summary))
    }

    pub(super) fn open_sessions(
        &mut self,
        tx: &tokio::sync::mpsc::UnboundedSender<BackgroundEvent>,
        query: &str,
    ) {
        let id = self.next_model_event_id();
        self.push_overlay(Overlay::Sessions(Sessions::pending(id, query)));
        let tx = tx.clone();
        let query = query.to_owned();
        tokio::task::spawn_blocking(move || {
            let browser = Sessions::search(&query);
            let _ = tx.send(BackgroundEvent::SessionsReady(id, Box::new(browser)));
        });
    }

    /// A row owner also covers wrapped text, separators and trailing blanks.
    /// Only actionable cards should take focus on a plain left click.
    pub(super) fn click_transcript(&mut self, position: Position, modifiers: KeyModifiers) {
        let area = self.body_area.get();
        if !area.contains(position) {
            return;
        }
        let row = usize::from(position.y - area.y);
        let owner = self.hit_owner.borrow().get(row).copied();
        let Some(index) = owner.filter(|&i| i != usize::MAX) else {
            return;
        };
        if self.browse.get() && index < self.transcript.entries_len() {
            self.focus.set(Some(index));
            self.highlight.set(None);
        }
        if self.group_headers.borrow().contains(&row) {
            self.toggle_tools(index);
        } else if modifiers.contains(KeyModifiers::CONTROL) {
            let source = self.transcript.assistant_at(index).is_some();
            self.open_transcript_entry(index);
            if source {
                self.reader_key(KeyCode::Char('m').into());
            }
        } else if self.transcript.is_interactable_at(index) {
            self.activate_result(index);
        }
    }

    fn record_input(&mut self, text: &str, command: bool) {
        let entry = crate::agent::console::HistoryEntry {
            text: text.into(),
            command,
            project: self.cwd.clone(),
            session: self.session_name.clone(),
        };
        crate::agent::console::remember_entry(&entry);
        self.input.remember(entry);
    }

    fn has_contextual_keys(&self) -> bool {
        self.question.is_some()
            || self.planning.review.is_some()
            || self.has_approval()
            || matches!(self.overlay, Some(Overlay::Changeset(_)))
            || (self.overlay.is_none() && self.btw.open())
    }

    // A full-screen form does not use the usual overlay stack. Treat its
    // help as a layer of its own so dismissing it cannot submit a choice.
    fn context_key(&mut self, event: &CtEvent) -> bool {
        if self.exit_pending() || !self.has_contextual_keys() {
            return false;
        }
        if let CtEvent::Key(key) = event {
            if key.modifiers.is_empty()
                && (key.code == KeyCode::F(1) || (self.contextual_keys && key.code == KeyCode::Esc))
            {
                if key.kind == KeyEventKind::Press {
                    self.contextual_keys = !self.contextual_keys;
                }
                return true;
            }
        }
        self.contextual_keys
            && matches!(
                event,
                CtEvent::Key(_) | CtEvent::Mouse(_) | CtEvent::Paste(_)
            )
    }

    pub(super) fn menu_key(&mut self, key: KeyEvent) -> bool {
        if key.code != KeyCode::F(1)
            || !key.modifiers.is_empty()
            || !self.overlay.as_ref().is_some_and(Overlay::can_toggle_keys)
        {
            return false;
        }
        if key.kind == KeyEventKind::Press {
            self.menu_keys = !self.menu_keys;
        }
        true
    }

    /// A click on a rendered candidate selects that exact row and produces
    /// one Enter. Never forward it to the panel the command opens.
    pub(super) fn command_click(&mut self, event: CtEvent) -> CtEvent {
        if let CtEvent::Mouse(mouse) = &event {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && !self.has_approval()
                && !self.exit_pending()
            {
                let pos = Position::new(mouse.column, mouse.row);
                if (matches!(self.overlay, Some(Overlay::Palette(_))) && self.overlay_click(pos))
                    || (self.overlay.is_none() && self.select_command_hint(pos))
                {
                    return CtEvent::Key(KeyCode::Enter.into());
                }
            }
        }
        self.shortcut_event(event)
    }

    pub(super) fn shortcut_event(&self, event: CtEvent) -> CtEvent {
        if self.exit_pending() {
            return self.exit_event(event);
        }
        if let CtEvent::Mouse(mouse) = &event {
            let position = Position::new(mouse.column, mouse.row);
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) && !self.has_approval() {
                if self.overlay.is_some() {
                    if let Some(ComposerAction::Key(key)) = self.composer_hits.borrow().at(position)
                    {
                        if matches!(key.code, KeyCode::Esc | KeyCode::F(1)) {
                            return CtEvent::Key(key);
                        }
                    }
                }
                if let Some(hit) = self.overlay_hit.get() {
                    let key = match &self.overlay {
                        Some(Overlay::Changeset(panel)) => {
                            panel.shortcut(hit, position, self.theme)
                        }
                        Some(Overlay::Output(view)) if !view.editing() => {
                            super::ui::shortcut_event(
                                hit.footer,
                                self.theme,
                                &self.keymap.remap("reader", view.shortcuts()),
                                position,
                            )
                        }
                        Some(Overlay::Diff(d)) if !d.reader.editing() => super::ui::shortcut_event(
                            hit.footer,
                            self.theme,
                            &self.keymap.remap("reader", d.shortcuts()),
                            position,
                        ),
                        Some(Overlay::Receipt(panel)) if !panel.reader.editing() => {
                            panel.shortcuts(self).and_then(|keys| {
                                super::ui::shortcut_event(
                                    hit.footer,
                                    self.theme,
                                    &self.keymap.remap("reader", keys),
                                    position,
                                )
                            })
                        }
                        Some(Overlay::Help(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Settings(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Palette(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Search(panel)) => panel.shortcut(hit, position, self),
                        Some(Overlay::Picker(picker)) => picker.shortcut(hit, position, self),
                        Some(Overlay::Tasks(panel)) => panel.shortcut(hit, position, self),
                        Some(Overlay::Work(panel)) => super::ui::shortcut_event(
                            hit.footer,
                            self.theme,
                            panel.keys(),
                            position,
                        ),
                        Some(Overlay::Undo(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Rewind(r)) => r.panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Edit(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Branch(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Sessions(browser)) => {
                            browser.shortcut(hit, position, self.theme, &self.keymap)
                        }
                        Some(Overlay::Recall(panel)) => panel.shortcut(hit, position, self),
                        Some(Overlay::Queue(panel)) => panel.shortcut(hit, position, self),
                        _ => None,
                    };
                    if let Some(key) = key {
                        return CtEvent::Key(key);
                    }
                }
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && self.overlay.is_none()
                && !self.has_approval()
                && !self
                    .command_hit
                    .get()
                    .is_some_and(|hit| hit.area.contains(position))
            {
                if let Some(ComposerAction::Key(key)) = self.composer_hits.borrow().at(position) {
                    return CtEvent::Key(key);
                }
            }
        }
        event
    }
}

/// A Windows console can deliver pasted text as individual keys. Consume
/// only the plain characters already available, without delaying a lone
/// keystroke or taking Enter, stop, or a mouse click out of event order.
async fn drain_typed_text<S>(
    input: &mut super::input::Input,
    events: &mut futures::stream::Peekable<S>,
) where
    S: futures::Stream<Item = std::io::Result<CtEvent>> + Unpin,
{
    for _ in 0..128 {
        // Crossterm keeps the first pending reader's waker. Use the UI
        // task's own context so a later, separate Enter still wakes it up.
        let std::task::Poll::Ready(Some(Ok(CtEvent::Key(key)))) =
            futures::poll!(std::pin::Pin::new(&mut *events).peek())
        else {
            break;
        };
        if key.kind != KeyEventKind::Release {
            if !KeyModifiers::SHIFT.contains(key.modifiers) {
                break;
            }
            let Some(ch) = accepted_char(&key.code, key.modifiers) else {
                break;
            };
            log_key_event(key);
            input.insert(ch);
        }
        // Already buffered by peek.
        let _ = events.next().await;
    }
}

#[tokio::test]
async fn the_next_keystroke_wakes_the_ui_after_a_burst() {
    use std::task::Poll;
    let ui = futures::future::poll_fn(|cx| Poll::Ready(cx.waker().clone())).await;
    let mut events = futures::stream::poll_fn(|cx| {
        assert!(cx.waker().will_wake(&ui));
        Poll::Pending
    })
    .peekable();
    let mut input = super::input::Input::default();
    drain_typed_text(&mut input, &mut events).await;
}

#[tokio::test]
async fn typing_burst_preserves_submission_and_stop_boundaries() {
    let press = |code| CtEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let keys = [
        KeyCode::Char('a'),
        KeyCode::Char('支'),
        KeyCode::Enter,
        KeyCode::Char('b'),
        KeyCode::Esc,
    ];
    let mut events = futures::stream::iter(keys.map(|k| Ok(press(k)))).peekable();
    let mut input = super::input::Input::default();
    drain_typed_text(&mut input, &mut events).await;
    assert_eq!(input.text, "a支");
    assert_eq!(events.next().await.unwrap().unwrap(), press(KeyCode::Enter));
    drain_typed_text(&mut input, &mut events).await;
    assert_eq!(input.text, "a支b");
    assert_eq!(events.next().await.unwrap().unwrap(), press(KeyCode::Esc));
}

/// The only explicit stop path. An event targeting a finished task cannot
/// become a browse action or an exit request.
pub(super) fn stop_current_task(screen: &mut Screen, cancel: Option<&AtomicBool>) {
    if !screen.busy || screen.cancelling {
        return;
    }
    if let Some(compaction) = screen.compaction.as_mut() {
        compaction.cancel();
    } else if let Some(flag) = cancel {
        flag.store(true, Ordering::Relaxed);
    }
    screen.pause_queue_after_failure();
    screen.transcript.finish_summary();
    screen.cancelling = true;
    screen.deny_pending_approvals("task cancelled");
    screen.question = None;
    screen.contextual_keys = false;
    if screen.changeset_reply.take().is_some()
        && matches!(screen.overlay, Some(Overlay::Changeset(_)))
    {
        screen.close_overlay();
    }
}

pub(super) fn handle_work_area_escape(screen: &mut Screen) {
    if screen.btw.open() {
        screen.btw.close();
    } else if screen.delivery.choice.take().is_some() {
        screen.flash("Default send mode restored");
    } else if screen.busy {
        screen.flash(if screen.cancelling {
            "Stopping task"
        } else {
            "Still running · Ctrl+C stop task"
        });
    } else if !screen.transcript.is_empty() {
        screen.browse.set(true);
        let visible = screen.hit_owner.borrow();
        let focus = if let Some(hit) = screen
            .selected_hit()
            .map(|i| screen.transcript.visible_owner(i))
            .filter(|i| visible.contains(i))
        {
            Some(hit)
        } else if screen.reading.get().is_some() {
            visible
                .iter()
                .copied()
                .find(|&i| screen.transcript.is_interactable_at(i))
                .or_else(|| {
                    visible
                        .iter()
                        .copied()
                        .find(|&i| i < screen.transcript.entries_len())
                })
        } else {
            // A previous task's receipt can remain in view while the newest
            // exchange consists only of prose. Start in the newest turn.
            let latest = screen
                .transcript
                .turn_bounds(screen.transcript.entries_len());
            screen
                .transcript
                .last_interactable()
                .filter(|&i| latest.is_some_and(|(start, _)| i >= start))
        };
        screen.focus.set(focus.or_else(|| {
            screen
                .hit_owner
                .borrow()
                .iter()
                .rev()
                .copied()
                .find(|&i| screen.transcript.assistant_at(i).is_some())
        }));
    }
}

impl Screen {
    pub(super) fn update_command_output(
        &mut self,
        id: &str,
        seconds: u64,
        stdout: &str,
        stderr: &str,
    ) {
        let added = self.transcript.command_streams(id, seconds, stdout, stderr);
        if self.reading.get().is_some() {
            self.new_lines
                .set(self.new_lines.get().saturating_add(added));
        }
    }

    /// Fall back to the first real row after paging past the old focus.
    pub(super) fn browse_index(&self) -> Option<usize> {
        let visible = self.hit_owner.borrow();
        self.focus
            .get()
            .filter(|i| visible.is_empty() || visible.contains(i))
            .or_else(|| {
                visible
                    .iter()
                    .copied()
                    .find(|&i| i < self.transcript.entries_len())
            })
    }

    fn follow_latest(&self) {
        self.scroll_to_bottom();
        self.highlight.set(None);
        if self.browse.get() {
            self.focus.set(
                (0..self.transcript.entries_len()).rfind(|&i| self.transcript.entry_visible(i)),
            );
        }
    }
}

/// Browse mode: the transcript owns the keyboard.
pub(super) fn handle_browse(screen: &mut Screen, key: &ratatui::crossterm::event::KeyEvent) {
    use ratatui::crossterm::event::KeyCode as K;
    if key.modifiers == KeyModifiers::CONTROL && key.code == K::End {
        screen.follow_latest();
        return;
    }
    if !key.modifiers.is_empty()
        && !(key.modifiers == KeyModifiers::SHIFT && key.code == K::Char('G'))
    {
        return;
    }
    let focus = screen.focus.get();
    match key.code {
        K::Esc | K::Char('q') => {
            screen.focus_input();
        }
        K::Enter => {
            if let Some(index) = focus {
                screen.activate_entry(index);
            }
        }
        K::Char(' ') => {
            if let Some(index) = focus {
                if screen.transcript.question_fold(index).is_some()
                    || screen.transcript.summary_at(index).is_some()
                {
                    screen.activate_result(index);
                } else {
                    screen.toggle_tools(index);
                }
            }
        }
        K::Char('e') => {
            if let Some(index) = focus {
                screen.open_transcript_entry(index);
            }
        }
        K::Char('i') => {
            screen.focus_input();
        }
        K::Left | K::Right => {
            if let Some(index) = focus {
                if screen
                    .transcript
                    .step_search_file(index, key.code == K::Left)
                {
                    screen.keep_result_visible(index);
                }
            }
        }
        K::Char('z') => {
            if let Some(index) = screen.browse_index() {
                screen.toggle_turn(index);
            }
        }
        K::Char('p') => {
            if let Some(index) = screen.pinned_question().or_else(|| {
                screen
                    .browse_index()
                    .and_then(|i| screen.transcript.turn_bounds(i))
                    .map(|(start, _)| start)
            }) {
                screen.back_to_question(index);
            }
        }
        K::Char(ch @ ('[' | ']' | 'a')) => {
            let current = screen
                .browse_index()
                .unwrap_or_else(|| screen.transcript.entries_len().saturating_sub(1));
            let direction = match ch {
                '[' => -1,
                ']' => 1,
                _ => 0,
            };
            if let Some(index) = screen.transcript.turn_target(current, direction) {
                if direction == 0 {
                    screen.transcript.reveal_turn(index);
                }
                screen.highlight.set(None);
                screen.focus.set(Some(index));
                screen.scroll_to_entry(index);
            } else {
                screen.flash(match direction {
                    -1 => "First turn",
                    1 => "Latest turn",
                    _ => "No answer in this turn",
                });
            }
        }
        K::Char('j') | K::Down => {
            let next = screen.transcript.step_focus(focus, 1);
            if let Some(i) = next {
                screen.focus.set(Some(i));
                screen.scroll_to_entry(i);
            }
        }
        K::Char('k') | K::Up => {
            let next = screen.transcript.step_focus(focus, -1);
            if let Some(i) = next {
                screen.focus.set(Some(i));
                screen.scroll_to_entry(i);
            }
        }
        K::Char('g') => {
            if let Some(i) = screen.transcript.step_focus(None, 1) {
                screen.focus.set(Some(i));
                screen.scroll_to_entry(i);
            }
        }
        K::Char('G') => {
            if let Some(i) = screen.transcript.last_interactable() {
                screen.focus.set(Some(i));
                screen.scroll_to_entry(i);
            }
        }
        K::Char('y') => {
            if let Some(i) = focus {
                copy_entry(screen, i);
            }
        }
        K::Char('n') => {
            // newest assistant answer, as text
            match screen.transcript.last_assistant().map(str::to_string) {
                Some(text) if !text.trim().is_empty() => copy_text(screen, &text),
                _ => screen.flash("No answer to copy yet"),
            }
        }
        K::PageUp => screen.scroll_up(screen.page_rows()),
        K::PageDown => screen.scroll_down(screen.page_rows()),
        K::Home => screen.scroll_to_top(),
        K::End => screen.follow_latest(),
        _ => {}
    }
}
