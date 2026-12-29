use std::io::{Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context as _;
use futures::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as CtEvent, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::layout::Position;
use ratatui::Terminal;

use super::approval::{handle_approval, PendingApproval};
use super::clipboard::{copy_entry, copy_text};
use super::commands::{run_command, BUSY_TEXT};
use super::composer::ComposerAction;
use super::failure::Failure;
use super::input::accepted_char;
use super::model_switch::{apply_selection, set_effort, EffortChoice, ModelState, SwitchError};
use super::overlay::{self, Overlay, Palette, Sessions};
use super::preferences::Preference;
use super::receipt::{ReceiptAction, ReceiptPanel};
use super::session::{replay_history, resume_session};
use super::settings::{Setting, SettingsAction};
use super::theme;
use super::transcript::{Level, TaskStatus};
use super::{
    Agent, AgentEvent, ApprovalAsk, ChangesetAsk, Screen, SessionAllows, SessionState, TuiApprover,
    TuiReviewer,
};
use crate::tools::checkpoint::TaskChanges;
use crate::tools::{Approver, PermissionMode};

mod background;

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
    DirectoryRead(u64, Vec<String>),
    SessionsReady(u64, Box<Sessions>),
    RecentReady(u64, Vec<super::welcome::Recent>),
    BranchReady(Option<String>),
    ModelCapabilities(u64, String, Option<Vec<crate::llm::ModelInfo>>),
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
    /// Live model candidates for the open picker (rows are `nick/model`).
    Choices {
        picker_id: u64,
        rows: Vec<String>,
    },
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
    owned.fallback_cfg = cfg.agent.auto_fallback.then(|| Arc::new(cfg.clone()));
    screen.current_task = id;
    if screen.state.inflight.is_some() {
        crate::agent::console::remember_input(&task);
    }
    if retry.is_none() {
        screen.record_direct_task(&task);
    }
    screen.begin_task(&task);
    screen.audit.boundary = Some((owned.history.msgs_len(), owned.history.head_dropped));
    // Clear the previous task's flag before exposing this one to Esc.
    owned.clear_cancel();
    let cancel = owned.cancel_token();
    let expanded = crate::agent::expand_file_refs(&task, &owned.ctx.cwd);
    // images go as message parts, not as text; anything that could not be
    // attached is said out loud instead of vanishing
    let (images, image_notes) = crate::agent::expand_image_refs(&task, &owned.ctx.cwd);
    for note in &image_notes {
        screen.push_notice(Level::Warn, note.clone());
    }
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
    chat_loop_with_config(cfg, provider, model, mode, topic, resume, None).await
}

/// Same as [`chat_loop_with`], plus the config file behind `cfg` so `/theme`
/// and `/details` can persist their `[ui]` choice. A library embedder without a
/// file passes `None` and the settings stay session-only.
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
    let session_name = match resume.as_deref() {
        Some(name) => crate::agent::session::resolve(name).unwrap_or_else(|| name.to_string()),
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
    let session_allows = SessionAllows::default();
    let approver: Arc<dyn Approver> =
        Arc::new(TuiApprover::with_allows(ask_tx, session_allows.clone()));
    let mut agent = Agent::local_cli_with_approver(
        &cfg,
        provider.as_deref(),
        model.as_deref(),
        approver,
        mode,
    )?;
    let checkpointing = agent.ctx.checkpointing.clone();
    agent.ctx.reviewer = Some(Arc::new(TuiReviewer::new(review_tx)));
    // stamp this conversation's epochs with its autosave name, so `/rewind`
    // only ever replays tasks whose history lives in this window
    if let Some(cp) = &checkpointing {
        cp.identify(&session_name);
    }

    if let Some(name) = &resume {
        match crate::agent::session::resolve(name) {
            Some(n) => match crate::agent::session::load(&n) {
                Ok(f) => {
                    let sys = f.system.or_else(|| agent.history.system.clone());
                    agent.history = crate::agent::context::History::new(sys);
                    agent.history.msgs = f.messages;
                }
                Err(e) => anyhow::bail!("cannot resume `{n}`: {e}"),
            },
            None => eprintln!(
                "no stored session matches `{name}` — starting a NEW session named `{name}`"
            ),
        }
    }

    let save = |name: &str, agent: &Agent| {
        if agent.history.msgs_len() == 0
            && !crate::agent::session::state_dir(name).is_ok_and(|dir| dir.exists())
        {
            return Ok(());
        }
        super::session::save_history(name, agent)
    };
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
        ask_rx,
        &mut sess,
        session_allows,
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
                        println!("Saved {name} · Open with Ctrl+R in kazi chat");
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
    session_allows: SessionAllows,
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
        approval_rx,
        sess,
        session_allows,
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
    mut approvals: tokio::sync::mpsc::UnboundedReceiver<ApprovalAsk>,
    sess: &mut SessionState,
    session_allows: SessionAllows,
    mut review_rx: tokio::sync::mpsc::UnboundedReceiver<ChangesetAsk>,
) -> anyhow::Result<(u8, Option<Result<(), String>>)> {
    let provider_desc = agent.provider().describe();
    let max_rounds = agent.max_rounds();
    let max_context = agent.max_context_tokens();
    let permission = agent.ctx.permission.clone();
    let cwd = agent.ctx.cwd.display().to_string();
    let theme = theme::theme_from_config(sess.cfg.ui.theme.as_deref());
    let details = sess.cfg.ui.details.unwrap_or(false);
    let (bg_tx, mut background) = tokio::sync::mpsc::unbounded_channel::<BackgroundEvent>();

    enable_raw_mode()?;
    let mut stdout: Stdout = std::io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut screen = Screen::new(
        &provider_desc,
        &session_name,
        max_rounds,
        max_context,
        theme,
        details,
        &cwd,
    );
    screen.mode = permission.get();
    screen.load_recent(sess);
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
    if agent.history.msgs_len() > 0 {
        screen.est_tokens = agent.history.estimate_tokens();
    }
    if local_storage {
        screen.restore_state(&agent);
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

    let res = tui_inner(
        &mut terminal,
        &mut screen,
        agent,
        &on_session_save,
        &mut approvals,
        &permission,
        sess,
        &session_allows,
        &mut background,
        &bg_tx,
        &mut review_rx,
        lifecycle.as_ref(),
        &mut mcp_changes,
    )
    .await;
    if let Some(mcp) = mcp {
        mcp.abort();
    }

    disable_raw_mode()?;
    execute!(
        std::io::stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    std::io::stdout().flush().ok();

    let agent = res?;
    let saved = agent.as_ref().and_then(|agent| {
        let result = screen.save_state().and(if screen.rewind_conflict {
            Err("Chat changed elsewhere. Kazi left the saved version untouched".into())
        } else {
            on_session_save(&sess.session_name, agent)
        });
        (agent.history.msgs_len() > 0 || screen.state.persist_queue || result.is_err())
            .then_some(result)
    });
    Ok((if screen.quit { 0 } else { 1 }, saved))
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

/// Inner loop: agent tasks run in a spawned tokio task and stream their events
/// through an mpsc channel; the UI loop `select!`s between terminal input and
/// incoming events, so the screen keeps redrawing (streaming deltas land live)
/// and Esc stays responsive even while a task runs.
#[allow(clippy::too_many_arguments)]
async fn tui_inner(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    screen: &mut Screen,
    agent: Agent,
    on_session_save: &(impl Fn(&str, &Agent) -> Result<(), String> + ?Sized),
    approvals: &mut tokio::sync::mpsc::UnboundedReceiver<ApprovalAsk>,
    permission: &crate::tools::Permission,
    sess: &mut SessionState,
    session_allows: &SessionAllows,
    background: &mut tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>,
    bg_tx: &tokio::sync::mpsc::UnboundedSender<BackgroundEvent>,
    reviews: &mut tokio::sync::mpsc::UnboundedReceiver<ChangesetAsk>,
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

    // Owned by this alternate-screen session, including early returns.
    let mut pane = background::PaneBackground::detect();
    let mut events = EventStream::new().peekable();
    // Animate only while active. The guarded select below leaves an idle
    // transcript entirely asleep.
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(75));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut jobs_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    jobs_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut next_branch_check = Some(tokio::time::Instant::now());
    let mut queried_route = None;
    let mut query_id = 0;
    let mut was_choosing = false;
    while !screen.quit {
        let route = screen.active_model_id();
        let choosing = matches!(&screen.overlay, Some(Overlay::Settings(p)) if p.choosing_effort());
        let retry = choosing
            && !was_choosing
            && !screen.loading_levels
            && screen.effort_levels(&sess.cfg).len() == 1;
        was_choosing = choosing;
        if route != queried_route || retry {
            queried_route = route;
            query_id += 1;
            let id = query_id;
            screen.loading_levels = screen.model_provider.is_some();
            if let Some(nick) = screen.model_provider.clone() {
                let tx = bg_tx.clone();
                let cfg = sess.cfg.clone();
                tokio::spawn(async move {
                    let rows = super::model_switch::fetch_model_info(&cfg, &nick).await;
                    let _ = tx.send(BackgroundEvent::ModelCapabilities(id, nick, rows));
                });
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
        screen.flush_pending();
        if !screen.busy {
            if let Some(lifecycle) = mcp.filter(|_| std::mem::take(&mut pending_mcp)) {
                let mut slot = shared_agent.lock().await;
                slot.as_mut()
                    .expect("an idle session owns its agent")
                    .install_mcp_tools(lifecycle.tools());
            }
            if let Some(next) = screen.next_queued_task() {
                if let Some((handle, cancel)) =
                    launch_task(screen, &sess.cfg, &shared_agent, &tx, next, None).await
                {
                    runner = Some(handle);
                    current_cancel = Some(cancel);
                } else {
                    screen.finish_queued(&TaskStatus::Cancelled);
                }
            }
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
        screen.mentions.refresh(&screen.input, bg_tx);
        screen.refresh_recent_sessions(bg_tx);
        pane.sync(screen.theme.canvas());
        let _ = terminal.draw(|f| screen.draw(f));

        tokio::select! {
            _ = jobs_tick.tick(), if !screen.busy && screen.jobs_running > 0 => {}
            _ = ticker.tick(), if screen.busy || screen.feedback.is_some() || screen.draft_pending() => {
                screen.feedback.take_if(|(_, until)| *until <= std::time::Instant::now());
                screen.spinner.set(screen.spinner.get().wrapping_add(1));
                if let Some((id, tail, started)) = &live_command {
                    let elapsed = started.elapsed().as_secs();
                    let bytes = tail.borrow();
                    screen.transcript.command_progress(id, elapsed, &String::from_utf8_lossy(&bytes));
                }
            }

            Some(done) = background.recv() => {
                match done {
                    BackgroundEvent::DirectoryRead(id, entries) => screen.mentions.finish(id, entries),
                    BackgroundEvent::BranchReady(branch) => {
                        screen.git_branch = branch;
                        next_branch_check = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(10));
                    }
                    BackgroundEvent::RecentReady(id, rows) => screen.recent_sessions.finish(id, rows),
                    BackgroundEvent::SessionsReady(id, ready) => {
                        let local = screen.memory_sessions();
                        let mut parked: Vec<_> = screen.parked.keys().cloned().collect();
                        if !screen.queued.is_empty() || !screen.input.saved_draft().0.is_empty() {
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
                                screen.est_tokens = agent.calibrated_est_tokens();
                                let saved=screen.save_if_current(|| on_session_save(&sess.session_name, agent));
                                screen.saved(saved);
                                screen.push_notice(Level::Info, note);
                            }
                            Some(Err(error)) => {
                                let failure = Failure::describe(&error);
                                screen.push_notice(Level::Error, format!("Compaction failed · {}. Your conversation was preserved.", failure.title));
                            }
                            None => screen.push_notice(Level::Info, "Compaction cancelled"),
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
                    BackgroundEvent::ModelCapabilities(id, nick, rows) => {
                        if id == query_id && screen.model_provider.as_deref() == Some(nick.as_str()) {
                            screen.loading_levels = false;
                            if let Some(rows) = rows {
                                sess.cfg.record_model_info(&nick, rows);
                            }
                            let maximum = screen.output_maximum(sess);
                            if let Some(Overlay::Edit(panel)) = &mut screen.overlay {
                                panel.maximum = maximum;
                            }
                            let names = screen.effort_levels(&sess.cfg);
                            let selected = screen.effort_label().to_owned();
                            for overlay in screen.overlay.iter_mut().chain(&mut screen.overlay_parents) {
                                if let Overlay::Settings(panel) = overlay {
                                    panel.update_levels(names.clone(), &selected);
                                }
                            }
                        }
                    }
                    BackgroundEvent::Choices { picker_id, rows } => {
                        if let Some(Overlay::Picker(picker)) = screen.overlay.as_mut() {
                            picker.merge_models(picker_id, rows);
                        }
                    }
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
                screen.push_overlay(Overlay::Changeset(panel));
            }

            Some(mut ask) = approvals.recv() => {
                if ask.reply.is_closed() { continue; }
                if runner.is_some() {
                    ask.task = screen.current_task;
                }
                screen.push_approval(PendingApproval {
            selection:None,
                    ask,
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
                    if let AgentEvent::ModelFallback { to, .. } = &ev {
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
                    screen.audit.epoch = epoch;
                    if screen.changeset_reply.take().is_some() && matches!(screen.overlay, Some(Overlay::Changeset(_))) {
                        screen.close_overlay();
                    }
                    if next_branch_check.is_some() {
                        next_branch_check = Some(tokio::time::Instant::now());
                    }
                    screen.show_task_result(status, changes);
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
                        let saved = screen.save_state().and(screen.save_if_current(|| on_session_save(&sess.session_name, agent)));
                        screen.saved(saved);
                    }
                    if screen.bell {
                        let mut out = std::io::stdout();
                        let _ = out.write_all(b"\x07");
                        let _ = out.flush();
                    }
                }
                None => { screen.busy = false; runner = None; current_cancel = None; }
            },

            maybe_ev = events.next() => match maybe_ev.map(|event| event.map(|event| screen.command_click(event))) {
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

                    // A palette choice borrows the composer until submit or Esc.
                    // Fall through to the same Enter handler as a typed command.
                    if let Some(Overlay::Palette(p)) = &screen.overlay {
                        if matches!(key.code, KeyCode::Enter | KeyCode::Tab)
                            && screen.overlay_hit.get().is_some() && key.modifiers.is_empty() && key.kind == KeyEventKind::Press {
                            let Some(cmd) = p.selected_command() else {continue};
                            screen.close_overlay();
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

                    // 2) an open overlay owns the keyboard
                    if let Some(panel) = screen.overlay.as_ref() {
                        if !panel.accepts_key(screen.overlay_hit.get(), key, screen.theme) {continue;}
                        if screen.menu_key(key) {continue;}
                        if screen.reader_key(key) {continue;}
                        if screen.overlay.as_mut().and_then(Overlay::reader_mut).is_some() && key.modifiers == KeyModifiers::CONTROL {
                            let preference = match key.code {
                                KeyCode::Char('t') => Some(Preference::Theme(screen.theme.name.cycle())),
                                KeyCode::Char('o') => Some(Preference::ToolOutput(!screen.transcript.details())),
                                KeyCode::Char('b') => Some(Preference::Sidebar(!screen.sidebar)),
                                _ => None,
                            };
                            if let Some(preference) = preference {
                                if key.kind == KeyEventKind::Press {screen.set_preference(sess, preference);}
                                continue;
                            }
                        }
                        let mut close = false;
                        let mut accept = None;
                        let mut test_model = None;
                        let mut model_setting = None;
                        let mut resume = None;
                        let mut branch_source = None;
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
                                        close = panel.key(key, &mut screen.queued, &mut screen.queue_paused);
                                        if panel.editor.is_none() && (matches!(key.code, KeyCode::Char('p') | KeyCode::Delete | KeyCode::Enter)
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
                                    KeyCode::F(2) => {
                                        p.toggle_details();
                                    }
                                    KeyCode::F(5) if key.kind == KeyEventKind::Press => {
                                        test_model = p.selected_model().map(str::to_owned);
                                    }
                                    KeyCode::F(number @ (6 | 7)) if key.kind == KeyEventKind::Press => {
                                        model_setting = p.selected_model().map(|id| (if number == 6 { "default" } else { "backup" }, id.to_owned()));
                                    }
                                    KeyCode::Char('r') if key.modifiers == KeyModifiers::CONTROL && key.kind == KeyEventKind::Press => {
                                        if let (Some(id), Some(chosen)) = (p.recovery(), p.selected_model()) {
                                            accept = Some((p.model_id(), chosen.to_owned(), Some(id)));
                                        }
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
                            if let Some(agent)=guard.as_mut() { screen.handle_history_action(agent, rewind_action,session_allows,sess); }
                            continue;
                        }
                        if apply_restore {
                            let guard=shared_agent.lock().await;
                            if let Some(agent)=guard.as_ref() { screen.apply_file_restore(agent); }
                            continue;
                        }
                        if let Some(source)=branch_source {
                            screen.choose_branch_point(&source);
                            continue;
                        }
                        if submit_edit {
                            if let Err(error) = screen.submit_edit(&shared_agent, sess, session_allows).await {
                                if let Some(Overlay::Edit(panel)) = &mut screen.overlay {
                                    panel.error = Some(error);
                                }
                            }
                            continue;
                        }
                        if branch_commit {
                            if matches!(&screen.overlay, Some(Overlay::Branch(panel)) if panel.live) {
                                screen.push_overlay(Overlay::Edit(overlay::Editor::new(overlay::Field::Branch)));
                                continue;
                            }
                            if let Err(error)=screen.create_history_branch(&shared_agent,sess,session_allows, None).await {
                                if let Some(Overlay::Branch(panel))=&mut screen.overlay {
                                    panel.error=Some(theme::sanitize_terminal(&error));
                                }
                            }
                            continue;
                        }
                        if let Some(action) = history_action {
                            screen.apply_task_action(action);
                            continue;
                        }
                        if let Some((title, output)) = companion {screen.open_tool_output(title, output);}
                        match setting {
                            SettingsAction::None => {}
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
                                    Setting::ToolOutput => screen.set_preference(sess, Preference::ToolOutput(on)),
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
                                    run_command(command.trim_start_matches('/'), screen, &shared_agent, sess, session_allows, permission, bg_tx).await;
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
                                ReceiptAction::Retry => {
                                    if let Some(task) = screen.retry_task(id, false) {
                                        screen.leave_task_details();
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
                        if let Some(epoch) = undo_epoch {
                            let guard = shared_agent.lock().await;
                            let result = match (guard.as_ref(), screen.transcript.task_result(Some(epoch))) {
                                (Some(agent), Some(changes)) => crate::agent::console::undo_task_changes(agent, changes),
                                _ => Err("This task is unavailable for undo".to_string()),
                            };
                            drop(guard);
                            match result {
                                Ok(outcome) if outcome.failed.is_empty() => {
                                    screen.transcript.mark_task_undone(epoch);
                                    if let Some(Overlay::Receipt(panel)) = screen.overlay_parents.last_mut() {
                                        if let Some(receipt) = screen.transcript.task_receipt(panel.id) {
                                            panel.refresh(receipt);
                                        }
                                    }
                                    screen.state.dirty = true;
                                    if let Err(error) = screen.save_state() { screen.saved(Err(error)); }
                                    let task = screen.transcript.task_receipt_for_epoch(Some(epoch))
                                        .map_or_else(|| format!("Checkpoint {epoch}"), |receipt| format!("Task {}", receipt.id));
                                    screen.push_notice(Level::Success, format!("{task} undone · {} restored · {} removed", outcome.restored.len(), outcome.removed.len()));
                                    close = true;
                                }
                                Ok(outcome) => {
                                    if let Some(Overlay::Diff(d)) = &mut screen.overlay {
                                        d.undo_notice = Some(format!("{} restored · {} removed · {} files could not be undone", outcome.restored.len(), outcome.removed.len(), outcome.failed.len()));
                                    }
                                }
                                Err(error) => {
                                    if let Some(Overlay::Diff(d)) = &mut screen.overlay {
                                        d.undo_notice = Some(error);
                                    }
                                }
                            }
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
                                let note = match review {
                                    ReviewAction::Discard => Some("the user discarded the changeset without writing any files".into()),
                                    ReviewAction::Reread => Some("reread".into()),
                                    _ => None,
                                };
                                let verdicts = paths.into_iter().zip(files).map(|(path, file)| {
                                    let action = match review {
                                        ReviewAction::Reread => "reread requested",
                                        _ if !file.accepted => "rejected",
                                        ReviewAction::Overwrite => "overwrite approved",
                                        _ => "approved pending disk check",
                                    };
                                    screen.audit.notes.push(format!("Review · {action} · {}", file.path));
                                    crate::tools::ReviewedFile { path, accepted: file.accepted }
                                }).collect();
                                let _ = reply.send(crate::tools::ReviewOutcome { files: verdicts, note });
                            }
                        }
                        if let Some((prefix, found)) = resume {
                            let previous = sess.session_name.clone();
                            let result = if screen.busy {
                                Err(BUSY_TEXT.to_string())
                            } else {
                                resume_session(screen, &shared_agent, sess, &prefix).await
                            };
                            match result {
                                Ok(()) => {
                                    if previous != sess.session_name {
                                        session_allows.lock().unwrap_or_else(|e| e.into_inner()).clear();
                                    }
                                    screen.close_overlay();
                                    // A successful switch also dismisses the originating
                                    // in-chat search. Esc goes back to it instead.
                                    if matches!(screen.overlay,Some(Overlay::Search(_))) {
                                        screen.close_overlay();
                                    }
                                    if let Some((turn, term)) = found {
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

                    if key.code == KeyCode::Char('e') && key.modifiers == KeyModifiers::CONTROL
                        || key.code == KeyCode::Enter && key.modifiers.is_empty() && (screen.browse.get() || screen.input.text.is_empty()) {
                        if let Some(index) = screen.selected_hit() {
                            screen.open_transcript_entry(index);
                            continue;
                        }
                    }
                    if !(key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Char('t' | 'o' | 'b' | 'f' | 'r'))) {
                        screen.highlight.set(None);
                    }
                    match (key.code, key.modifiers) {
                        (KeyCode::F(4),KeyModifiers::NONE) => {
                            screen.open_agents();
                            continue;
                        }
                        (KeyCode::F(2), KeyModifiers::NONE) => {
                            screen.open_settings(sess);
                            continue;
                        }
                        (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
                            if key.kind == KeyEventKind::Press {
                                screen.set_permission(permission, permission.get().cycle());
                            }
                            continue;
                        }
                        (KeyCode::BackTab, KeyModifiers::NONE | KeyModifiers::SHIFT)
                        | (KeyCode::Tab | KeyCode::Up | KeyCode::Down, KeyModifiers::SHIFT) => {
                            if key.kind == KeyEventKind::Press && !screen.busy {
                                let step = if key.code == KeyCode::Down { -1 } else { 1 };
                                set_effort(screen, &shared_agent, sess, EffortChoice::Step(step)).await;
                            }
                            continue;
                        }
                        _ => {}
                    }

                    if key.code == KeyCode::Char('r') && key.modifiers == KeyModifiers::CONTROL {
                        screen.open_sessions(bg_tx, "");
                        continue;
                    }
                    // 3) Ctrl+B toggles the workspace sidebar in both browse and editor modes
                    if key.code == KeyCode::Char('b')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if key.kind == KeyEventKind::Press {
                            screen.set_preference(sess, Preference::Sidebar(!screen.sidebar));
                        }
                        continue;
                    }

                    if key.code == KeyCode::Esc && !screen.browse.get() && screen.dismiss_completion() {
                        continue;
                    }
                    if key.code == KeyCode::Esc && screen.busy {
                        handle_work_area_escape(screen, current_cancel.as_deref());
                        continue;
                    }

                    // 4) browse mode owns the keyboard: the transcript is
                    // being read, the composer is not being typed into
                    if screen.browse.get() {
                        handle_browse(screen, &key);
                        continue;
                    }

                    // 4) the editor
                    if !matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                        screen.hints_hidden = false;
                    }
                    if !matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::Enter) {
                        screen.cmd_sel.set(0);
                        screen.arguments = None;
                    }
                    match key.code {
                        KeyCode::F(1) => {
                            screen.overlay = Some(screen.help_overlay(true));
                        }
                        KeyCode::F(3) => screen.repeat_search(key.modifiers.contains(KeyModifiers::SHIFT)),
                        KeyCode::Esc => {
                            handle_work_area_escape(screen, current_cancel.as_deref());
                        }

                        KeyCode::Char('k')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            screen.overlay = Some(Overlay::Palette(Palette::new(&screen.customs)));
                        }
                        KeyCode::Char('f')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            screen.open_search();
                        }
                        KeyCode::Char('t')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            if key.kind == KeyEventKind::Press {
                                screen.set_preference(sess, Preference::Theme(screen.theme.name.cycle()));
                            }
                        }
                        KeyCode::Char('o')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            if key.kind == KeyEventKind::Press {
                                screen.set_preference(sess, Preference::ToolOutput(!screen.transcript.details()));
                            }
                        }
                        KeyCode::Char('e')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            if let Some(idx) = screen.transcript.last_tool() {
                                screen.open_transcript_entry(idx);
                            }
                        }
                        code if super::input::is_newline(code, key.modifiers) =>
                        {
                            screen.input.newline();
                        }
                        KeyCode::Char('l')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            screen.transcript.clear_view();
                            if !screen.busy {
                                screen.last_task = None;
                            }
                            screen.scroll_to_bottom();
                        }
                        KeyCode::Enter if screen.accept_suggestion() => {}
                        KeyCode::Enter if !screen.busy => {
                            if let Some(text) = screen.input.submit() {
                                crate::agent::console::remember_input(&text);
                                if let Some(cmdline) = text.strip_prefix('/') {
                                    let follow = run_command(
                                        cmdline.trim(),
                                        screen,
                                        &shared_agent,
                                        sess,
                                        session_allows,
                                        permission,
                                        bg_tx,
                                    )
                                    .await;
                                    if let Some(task) = follow {
                                        match launch_task(screen, &sess.cfg, &shared_agent, &tx, task, None).await {
                                            Some((handle, cancel)) => {
                                                runner = Some(handle);
                                                current_cancel = Some(cancel);
                                            }
                                            None => screen.busy = false,
                                        }
                                    }
                                } else {
                                    match launch_task(screen, &sess.cfg, &shared_agent, &tx, text, None).await {
                                        Some((handle, cancel)) => {
                                            runner = Some(handle);
                                            current_cancel = Some(cancel);
                                        }
                                        None => screen.busy = false,
                                    }
                                }
                            }
                        }
                        KeyCode::Enter => {
                            if screen.blocked_command().is_some() {
                                continue;
                            }
                            if let Some(text) = screen.input.submit() {
                                if let Some(cmdline) = text.strip_prefix('/') {
                                    crate::agent::console::remember_input(&text);
                                    run_command(cmdline.trim(), screen, &shared_agent, sess, session_allows, permission, bg_tx).await;
                                } else {
                                    screen.enqueue(text);
                                }
                            }
                        }
                        KeyCode::Tab if screen.mentions.choices(&screen.input).is_some() => {
                            screen.accept_suggestion();
                        }
                        KeyCode::Tab if screen.can_choose_prompt() => screen.next_prompt(),
                        KeyCode::Tab => {
                            let token = crate::agent::console::pending_command(&screen.input.text);
                            if token.is_some() {
                                screen.complete_command_input();
                            } else if screen.input.text.trim_start().starts_with('/') {
                                screen.complete_argument(
                                    &sess.cfg,
                                    sess.provider.as_deref(),
                                    sess.model.as_deref(),
                                );
                            } else {
                                let pos = screen.input.byte_of(screen.input.cursor);
                                if let Some(done) =
                                    crate::agent::console::complete_at_path(&screen.input.text, pos)
                                {
                                    let tail = screen.input.chars_len() - screen.input.cursor;
                                    screen.input.set_text(done);
                                    screen.input.cursor = screen.input.chars_len().saturating_sub(tail);
                                }
                            }
                        }
                        KeyCode::Char('z') | KeyCode::Char('Z')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            if key.modifiers.contains(KeyModifiers::SHIFT) {
                                screen.input.redo();
                            } else {
                                screen.input.undo();
                            }
                        }
                        KeyCode::Char('y')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            screen.input.redo();
                        }
                        KeyCode::Left
                            if key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            screen.input.word_left();
                        }
                        KeyCode::Right
                            if key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            screen.input.word_right();
                        }
                        KeyCode::Delete if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            screen.input.delete_word_forward()
                        }
                        KeyCode::Backspace if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            screen.input.delete_word()
                        }
                        KeyCode::Backspace => screen.input.backspace(),
                        KeyCode::Delete => screen.input.delete(),
                        KeyCode::Left => screen.input.left(),
                        KeyCode::Right => screen.input.right(),
                        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            screen.scroll_to_top()
                        }
                        KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            screen.scroll_to_bottom()
                        }
                        KeyCode::Home => {
                            if screen.input.line_count() > 1 {
                                screen.input.home_line()
                            } else {
                                screen.input.home()
                            }
                        }
                        KeyCode::End => {
                            if screen.input.line_count() > 1 {
                                screen.input.end_line()
                            } else {
                                screen.input.end()
                            }
                        }
                        KeyCode::Up if key.modifiers == KeyModifiers::ALT && !screen.queued.is_empty() => {
                            screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
                        }
                        KeyCode::Up => {
                            if !screen.command_hints().is_empty() {
                                screen.move_command_sel(-1);
                            } else if screen.input.line_count() > 1 {
                                screen.input.up();
                            } else {
                                screen.input.history_prev();
                            }
                        }
                        KeyCode::Down => {
                            if !screen.command_hints().is_empty() {
                                screen.move_command_sel(1);
                            } else if screen.input.line_count() > 1 {
                                screen.input.down();
                            } else {
                                screen.input.history_next();
                            }
                        }
                        KeyCode::PageUp => screen.scroll_up(screen.page_rows()),
                        KeyCode::PageDown => screen.scroll_down(screen.page_rows()),
                        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            match c {
                                'a' => screen.input.home(),
                                'e' => screen.input.end(),
                                'u' => screen.input.kill_to_start(),
                                'k' => screen.input.kill_to_end(),
                                'w' => screen.input.delete_word(),
                                _ => {}
                            }
                        }
                        code => {
                            if let Some(ch) = accepted_char(&code, key.modifiers) {
                                screen.input.insert(ch);
                                drain_typed_text(&mut screen.input, &mut events).await;
                            }
                        }
                    }
                }
                Some(Ok(CtEvent::Mouse(me))) => {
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
                            if screen.command_hit.get().is_some_and(|hit| hit.area.contains(position)) || screen.click_input(position) {
                                continue;
                            }
                            let action = screen.composer_hits.borrow().at(position);
                            if let Some(action) = action {
                                match action {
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
                                        screen.overlay = Some(Overlay::Settings(super::settings::SettingsPanel::permissions(screen.mode)));
                                    }
                                    ComposerAction::Follow => screen.scroll_to_bottom(),
                                    ComposerAction::QueueItem(cursor) => {
                                        if cursor < screen.queued.len() {
                                            screen.overlay = Some(Overlay::Queue(overlay::Queue {cursor, ..Default::default()}));
                                        }
                                    }
                                    ComposerAction::Link(url) => {
                                        if me.modifiers.contains(KeyModifiers::CONTROL){screen.click_transcript(position, me.modifiers);} else {copy_text(screen, &url);}
                                    }
                                    ComposerAction::Result(index) => screen.open_transcript_entry(index),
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
                                        if let Some(task) = run_command(command, screen, &shared_agent, sess, session_allows, permission, bg_tx).await {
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
                    if screen.approval_draft_focus {
                        screen.input.insert_str(&text);
                    } else if !screen.has_approval() {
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
                            Some(Overlay::Picker(p)) => p.paste_filter(&text),
                            Some(Overlay::Sessions(browser)) => browser.paste(&text),
                            Some(Overlay::Tasks(panel)) => panel.paste(&text, &screen.transcript),
                            Some(Overlay::Queue(panel)) => {
                                if let Some(editor) = &mut panel.editor {
                                    editor.insert_str(&text);
                                }
                            }
                            None => {
                                screen.focus_input();
                                screen.hints_hidden = false;
                                screen.cmd_sel.set(0);
                                screen.arguments = None;
                                screen.input.insert_str(&text);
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
                    screen.audit.epoch = epoch;
                    let status = match result {
                        Ok(_) => TaskStatus::Completed,
                        Err(crate::agent::AgentError::Cancelled) => TaskStatus::Cancelled,
                        Err(error) => TaskStatus::Failed(Box::new(Failure::describe(&error))),
                    };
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
        if self.group_headers.borrow().contains(&row) {
            self.toggle_tools(index);
        } else if modifiers.contains(KeyModifiers::CONTROL) {
            self.open_transcript_entry(index);
        } else if self.transcript.is_interactable_at(index) {
            self.activate_result(index);
        }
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
                                view.shortcuts(),
                                position,
                            )
                        }
                        Some(Overlay::Diff(d)) if !d.reader.editing() => super::ui::shortcut_event(
                            hit.footer,
                            self.theme,
                            d.shortcuts(),
                            position,
                        ),
                        Some(Overlay::Receipt(panel)) if !panel.reader.editing() => {
                            panel.shortcuts(self).and_then(|keys| {
                                super::ui::shortcut_event(hit.footer, self.theme, keys, position)
                            })
                        }
                        Some(Overlay::Help(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Settings(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Palette(panel)) => panel.shortcut(hit, position, self.theme),
                        Some(Overlay::Search(panel)) => panel.shortcut(hit, position, self),
                        Some(Overlay::Picker(picker)) => picker.shortcut(hit, position, self.theme),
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
                            browser.shortcut(hit, position, self.theme)
                        }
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

pub(super) fn handle_work_area_escape(screen: &mut Screen, cancel: Option<&AtomicBool>) {
    if screen.busy {
        if !screen.cancelling {
            if let Some(compaction) = screen.compaction.as_mut() {
                compaction.cancel();
            } else if let Some(flag) = cancel {
                flag.store(true, Ordering::Relaxed);
            }
            screen.pause_queue_after_failure();
            screen.cancelling = true;
        }
    } else if !screen.transcript.is_empty() {
        screen.browse.set(true);
        let focus = if screen.reading.get().is_some() {
            screen
                .hit_owner
                .borrow()
                .iter()
                .copied()
                .find(|&i| screen.transcript.is_interactable_at(i))
        } else {
            screen.transcript.last_interactable()
        };
        screen.focus.set(focus);
    }
}

/// Browse mode: the transcript owns the keyboard.
pub(super) fn handle_browse(screen: &mut Screen, key: &ratatui::crossterm::event::KeyEvent) {
    use ratatui::crossterm::event::KeyCode as K;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let focus = screen.focus.get();
    match key.code {
        K::Esc | K::Char('q') if !ctrl => {
            screen.focus_input();
        }
        K::Enter if !ctrl => {
            if let Some(index) = focus {
                screen.activate_entry(index);
            }
        }
        K::Char(' ') if !ctrl => {
            if let Some(index) = focus {
                screen.toggle_tools(index);
            }
        }
        K::Char('e') => {
            if let Some(index) = focus {
                screen.open_transcript_entry(index);
            }
        }
        K::Char('f') if ctrl => screen.open_search(),
        K::Char('i') if !ctrl => {
            screen.focus_input();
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
        K::End => screen.scroll_to_bottom(),
        K::F(1) => screen.overlay = Some(screen.help_overlay(true)),
        K::F(3) => screen.repeat_search(key.modifiers.contains(KeyModifiers::SHIFT)),
        K::Char('c') if ctrl => screen.request_exit(),
        _ => {}
    }
}
