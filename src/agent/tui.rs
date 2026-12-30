//! Full-screen TUI for `kazi chat` (the only chat mode), built on ratatui +
//! crossterm.
//!
//! The workspace contains the plan, conversation and composer. Session controls
//! live in the page header. Overlays own input while open.
//!
//! `render` lays out the workspace. `transcript` and `overlay` draw the
//! conversation and modals. `runtime` owns the terminal and dispatches input
//! and agent events, and `commands` handles slash commands.
//!
//! Chat is TUI-only: a terminal that cannot enter the alternate screen fails
//! the invocation — scripts and pipes use `kazi run "<task>"`.

mod agents;
mod approval;
mod attach;
mod btw;
mod checks;
mod clipboard;
mod commands;
mod composer;
mod dashboard;
mod delivery;
mod discovery;
mod doctor;
mod exit;
mod failure;
mod goal;
mod highlight;
mod input;
mod keymap;
mod maintenance;
mod markdown;
mod memory;
mod mentions;
mod model_switch;
mod model_usage;
mod monitors;
mod overlay;
mod plan_review;
mod planning;
mod preferences;
mod project_label;
mod question;
mod reader;
mod receipt;
mod recovery;
mod render;
mod review;
mod rewind;
mod runtime;
mod scrollbar;
mod session;
mod settings;
mod shortcuts;
mod skill;
mod skill_commands;
mod state;
mod user_shell;
mod worktree;
pub(super) use state::validate_saved_state;
mod theme;
mod transcript;
mod ui;
mod welcome;

use std::collections::{BTreeMap, VecDeque};

use ratatui::layout::{Position, Rect};
use unicode_width::UnicodeWidthChar;

use super::{Agent, AgentEvent};
use crate::tools::checkpoint::TaskChanges;
use crate::tools::PermissionMode;
use approval::PendingApproval;
use composer::{ComposerHits, InputHit};
use input::{wrap_ranges, Input};
use model_switch::{split_provider_desc, ModelState, SwitchError};
use overlay::{Help, Overlay};
use receipt::ReceiptPanel;
use theme::{Theme, ThemeName};
use transcript::{Level, TaskCheck, TaskReceipt, TaskStatus, Transcript};

pub use approval::{
    next_ask_id, next_task_id, ApprovalAsk, AskOrigin, ChangesetAsk, TuiApprover, TuiReviewer,
};
pub use runtime::{chat_loop_tui, chat_loop_with, chat_loop_with_config};
pub use session::SessionState;

#[derive(Clone, Copy)]
struct CommandHit {
    area: Rect,
    list: Rect,
    first: usize,
}

struct ArgumentMenu {
    line: String,
    start: usize,
    choices: Vec<String>,
}

/// Split a source line at display-column boundaries. Both the inline preview
/// and the full reader keep spaces and continuation bytes exactly as written.
fn source_rows(line: &str, width: usize) -> impl Iterator<Item = &str> {
    split_rows(line, width, false)
}

/// Reports can break between words, while logs and code retain fixed cells.
/// Every byte belongs to exactly one slice so copy and search use the original
/// offsets. A word wider than the whole row falls back to a character break.
fn split_rows(line: &str, width: usize, words: bool) -> impl Iterator<Item = &str> {
    let mut rest = Some(line);
    std::iter::from_fn(move || {
        let line = rest.take()?;
        if line.len() > width {
            let mut used = 0;
            for (byte, ch) in line.char_indices() {
                let columns = ch.width().unwrap_or(0);
                if used > 0 && used + columns > width {
                    let mut end = byte;
                    if words && (ch.is_ascii_alphanumeric() || ch == '_') {
                        let prefix = &line[..byte];
                        if let Some(space) = prefix.rfind(' ') {
                            if !prefix[..space].trim().is_empty() && prefix[space + 1..].is_ascii()
                            {
                                end = space + 1;
                            }
                        }
                    }
                    rest = Some(&line[end..]);
                    return Some(&line[..end]);
                }
                used += columns;
            }
        }
        Some(line)
    })
}

/// A paused viewport follows one entry, including its virtual streaming slot.
/// Remember the previous layout to map reflow and avoid recounting a flush.
#[derive(Clone, Copy)]
struct ReadingPosition {
    entry: usize,
    offset: usize,
    rows: usize,
    width: u16,
    ascii: bool,
    details: crate::config::ToolDisplay,
    streaming: bool,
    stream_rows: usize,
    stream_bytes: usize,
    entries: usize,
    appended: usize,
    height: usize,
    thumb: usize,
}

/// Everything needed to render one screenful.
struct Screen {
    provider_desc: String,
    /// The bare model id, separate from the provider's human-readable description.
    provider_model: String,
    /// The endpoint, when the provider has one worth showing.
    provider_endpoint: Option<String>,
    session_name: String,
    cwd: String,
    git_branch: Option<String>,
    max_rounds: u32,
    max_context: u64,
    transcript: Transcript,
    input: Input,
    arguments: Option<ArgumentMenu>,
    feedback: Option<(String, std::time::Instant)>,
    reading: std::cell::Cell<Option<ReadingPosition>>,
    /// Ring the terminal bell when a task ends (`[ui] bell = true`).
    bell: bool,
    /// The model's plan checklist: (content, status) pairs.
    todos: Vec<(String, String)>,
    planning: planning::Planning,
    goal: Option<crate::agent::goal::Shared>,
    goal_launch: bool,
    goal_active: bool,
    goal_interrupt: bool,
    question: Option<question::Panel>,
    rounds: u32,
    tokens_in: u64,
    tokens_out: u64,
    /// Session-wide totals across finished tasks (+, not overwritten per task).
    total_in: u64,
    total_out: u64,
    /// Session-wide cached-prompt and prompt-size totals (hit-rate base).
    total_cache: u64,
    total_prompt: u64,
    tasks_done: u32,
    est_tokens: u64,
    compactions: u32,
    budget_warning: bool,
    reading_prefs: crate::config::Reading,
    cost_limit: Option<f64>,
    compaction_policy: crate::config::compaction::Resolved,
    capability_updates: Option<tokio::sync::watch::Sender<std::sync::Arc<crate::config::Config>>>,
    /// Apply input against the actual layout of the next frame, once.
    pending_scroll: std::cell::Cell<isize>,
    /// New rows that arrived while the reader was scrolled up.
    new_lines: std::cell::Cell<usize>,
    /// Entry the transcript search jumped to; highlighted until the next key.
    highlight: std::cell::Cell<Option<usize>>,
    // Only populated for hits in visible text. Hidden tool results use their
    // group highlight and open in the full reader.
    match_query: Option<crate::agent::session::catalog::Query>,
    /// When browsing, the keyboard moves through tool cards and task receipts.
    /// The composer keeps the draft and caret until focus returns.
    browse: std::cell::Cell<bool>,
    focus: std::cell::Cell<Option<usize>>,
    /// Retained while a nested reader searches its own document.
    search: overlay::Search,
    group_headers: std::cell::RefCell<Vec<usize>>,
    /// Rows of the last frame's conversation area, for click hit-testing.
    body_area: std::cell::Cell<Rect>,
    scrollbar: std::cell::Cell<Option<scrollbar::Scrollbar>>,
    /// Composer geometry of the last frame, for click-to-caret.
    input_hit: std::cell::Cell<Option<InputHit>>,
    composer_hits: std::cell::RefCell<ComposerHits>,
    link_pointer: Option<Position>,
    command_hit: std::cell::Cell<Option<CommandHit>>,
    body_width: std::cell::Cell<u16>,
    hit_owner: std::cell::RefCell<Vec<usize>>,
    started: std::cell::Cell<Option<std::time::Instant>>,
    /// Duration of the last completed task (reported by `/status`).
    last_elapsed: std::cell::Cell<Option<std::time::Duration>>,
    /// Esc was pressed and the task is still winding down.
    cancelling: bool,
    interrupted_at: Option<std::time::Instant>,
    spinner: std::cell::Cell<usize>,
    busy: bool,
    /// Follow-ups typed while a task runs; started automatically when it ends.
    queued: VecDeque<state::FollowUp>,
    queue_paused: bool,
    delivery: delivery::Delivery,
    btw: btw::Btw,
    parked: BTreeMap<String, session::ParkedSession>,
    previous_session: Option<String>,
    pending_switch: Option<String>,
    hidden_chat: bool,
    reading_marks: BTreeMap<String, session::ReadingMark>,
    state: state::State,
    audit: transcript::TaskAudit,
    save_failed: bool,
    rewind_conflict: bool,
    compaction: Option<runtime::Compaction>,
    mcp_status: BTreeMap<String, runtime::McpStatus>,
    /// The last submitted task (`/retry`).
    preference_turn: String,
    last_task: Option<String>,
    task_check: Option<(String, bool)>,
    /// Approval prompts waiting for a keystroke, oldest first. A single slot
    /// used to be enough only because two sources never asked at once; a
    /// provider rebuild or a `delegate` sub-task made that false, and the
    /// overwritten request was denied silently with nothing on screen.
    approvals: VecDeque<PendingApproval>,
    approval_draft_focus: bool,
    review_seen: bool,
    approval_viewport: std::cell::Cell<overlay::ApprovalViewport>,
    /// Task the newest `launch_task` started (labels prompts `task #N`).
    current_task: u64,
    /// Cached prompt tokens of the current task's last round.
    cache_read: u64,
    /// Total prompt size of the current task's last round (hit-rate base).
    prompt_total: u64,
    /// LLM wall time of the current task's rounds so far (speed display).
    llm_ms: u64,
    max_output_tokens: Option<u32>,
    reasoning_effort: Option<String>,
    loading_levels: bool,
    /// The project's own slash commands (`.kazi/commands`), loaded at startup.
    customs: Vec<super::custom::CustomCommand>,
    /// How many turns are pinned (`/pin`); `/status` warns when a long task
    /// can lose its oldest instructions.
    pin_count: usize,
    /// A staged changeset waiting for the user's per-file verdict: the paths
    /// (index-aligned with the overlay's rows) and the reply channel back to
    /// the agent task.
    changeset_reply: Option<(
        Vec<std::path::PathBuf>,
        tokio::sync::oneshot::Sender<crate::tools::ReviewOutcome>,
    )>,
    /// USD so far in the current task (`None` = the model has no price entry).
    task_cost: Option<f64>,
    /// Background jobs still running, refreshed each frame for the status line.
    jobs_running: usize,
    /// Session-wide USD, accumulated as tasks finish.
    session_cost: f64,
    /// Whether any round this session was actually priced.
    cost_known: bool,
    /// Output speed of the last finished task in tok/s (`None` = unknown).
    last_toks: Option<u64>,
    /// Cache hit rate of the last finished task (percent; cached rounds only).
    last_cache_pct: Option<u64>,
    overlay: Option<Overlay>,
    /// F1 exposes the current menu's actions until it is closed or replaced.
    menu_keys: bool,
    contextual_keys: bool,
    doctor: Option<doctor::Panel>,
    keymap: keymap::Keymap,
    /// Overlays covered by a picker, diff, or staged review.
    overlay_parents: Vec<Overlay>,
    model_provider: Option<String>,
    recent_sessions: welcome::RecentSessions,
    recent_models: Vec<String>,
    recent_file: Option<std::path::PathBuf>,
    model_states: BTreeMap<String, ModelState>,
    model_stats: BTreeMap<String, model_usage::ModelStats>,
    sub_usage: crate::llm::Usage,
    sub_cost: Option<f64>,
    task_progress: bool,
    retry_wait: Option<tokio::sync::watch::Receiver<Option<crate::llm::retry::RetryWait>>>,
    workers: agents::Workers,
    active_tools: BTreeMap<String, String>,
    /// Time spent in the current phase, independent of wall-clock task time.
    activity_since: Option<std::time::Instant>,
    auto_compacting: bool,
    first_token_ms: Option<u64>,
    model_event_id: u64,
    previous_model: Option<(String, String)>,
    /// Clickable list area of the open overlay (mouse hit-testing).
    overlay_hit: std::cell::Cell<Option<overlay::Hit>>,
    /// Approximate inner height of the open modal (scroll bounds).
    overlay_body: std::cell::Cell<u16>,
    /// Highlighted row of the inline `/` dropdown.
    cmd_sel: std::cell::Cell<usize>,
    hints_hidden: bool,
    mentions: mentions::Mentions,
    attach: attach::Panel,
    shell: user_shell::Shell,
    checks: checks::Checks,
    skill: Option<skill::Panel>,
    skill_menu: skill_commands::Menu,
    memory: Option<(memory::Panel, bool)>,
    review: review::State,
    /// Whether the adaptive right-hand workspace sidebar is enabled on wide screens.
    sidebar: bool,
    sidebar_folds: render::SidebarFolds,
    sidebar_jobs: Vec<std::sync::Arc<crate::tools::jobs::Job>>,
    mode: PermissionMode,
    theme: Theme,
    quit: bool,
    workspace: runtime::workspace::View,
    exit_prompt: Option<exit::ExitPrompt>,
}

impl Screen {
    fn open_memory(&mut self, draft: Option<super::memory::Entry>, from_editor: bool) {
        let turn = &self.preference_turn;
        self.memory = Some((memory::Panel::open(&self.cwd, turn, draft), from_editor));
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        provider_desc: &str,
        session_name: &str,
        max_rounds: u32,
        max_context: u64,
        theme: Theme,
        details: bool,
        cwd: &str,
    ) -> Self {
        let input = Input::with_history(super::console::load_entries());
        let transcript = Transcript::new();
        transcript.set_details(details);
        let (provider_model, provider_endpoint) = split_provider_desc(provider_desc);
        Self {
            provider_desc: provider_desc.to_string(),
            provider_model,
            provider_endpoint,
            session_name: session_name.to_string(),
            cwd: cwd.to_string(),
            git_branch: None,
            max_rounds,
            max_context,
            transcript,
            input,
            arguments: None,
            feedback: None,
            reading: Default::default(),
            bell: false,
            todos: Vec::new(),
            planning: Default::default(),
            goal: None,
            goal_launch: false,
            goal_active: false,
            goal_interrupt: false,
            question: None,
            rounds: 0,
            tokens_in: 0,
            tokens_out: 0,
            total_in: 0,
            total_out: 0,
            total_cache: 0,
            total_prompt: 0,
            tasks_done: 0,
            est_tokens: 0,
            compactions: 0,
            budget_warning: false,
            reading_prefs: Default::default(),
            cost_limit: None,
            compaction_policy: crate::config::compaction::Policy::default().resolve(max_context),
            capability_updates: None,
            pending_scroll: Default::default(),
            new_lines: std::cell::Cell::new(0),
            highlight: std::cell::Cell::new(None),
            match_query: None,
            browse: std::cell::Cell::new(false),
            focus: std::cell::Cell::new(None),
            search: Default::default(),
            group_headers: Default::default(),
            body_area: std::cell::Cell::new(Rect::new(0, 0, 0, 0)),
            scrollbar: Default::default(),
            input_hit: std::cell::Cell::new(None),
            composer_hits: std::cell::RefCell::default(),
            link_pointer: None,
            command_hit: std::cell::Cell::new(None),
            body_width: std::cell::Cell::new(80),
            hit_owner: std::cell::RefCell::new(Vec::new()),
            started: std::cell::Cell::new(None),
            last_elapsed: std::cell::Cell::new(None),
            cancelling: false,
            interrupted_at: None,
            spinner: std::cell::Cell::new(0),
            busy: false,
            queued: VecDeque::new(),
            queue_paused: false,
            delivery: Default::default(),
            btw: Default::default(),
            parked: BTreeMap::new(),
            previous_session: None,
            pending_switch: None,
            hidden_chat: false,
            reading_marks: BTreeMap::new(),
            state: state::State::default(),
            audit: transcript::TaskAudit::default(),
            save_failed: false,
            rewind_conflict: false,
            compaction: None,
            mcp_status: BTreeMap::new(),
            preference_turn: String::new(),
            last_task: None,
            task_check: None,
            approvals: VecDeque::new(),
            approval_draft_focus: false,
            review_seen: false,
            approval_viewport: std::cell::Cell::default(),
            current_task: 0,
            cache_read: 0,
            prompt_total: 0,
            llm_ms: 0,
            max_output_tokens: None,
            reasoning_effort: None,
            loading_levels: false,
            customs: Vec::new(),
            pin_count: 0,
            jobs_running: 0,
            changeset_reply: None,
            task_cost: None,
            session_cost: 0.0,
            cost_known: false,
            last_toks: None,
            last_cache_pct: None,
            overlay: None,
            menu_keys: false,
            contextual_keys: false,
            doctor: None,
            keymap: Default::default(),
            overlay_parents: Vec::new(),
            model_provider: None,
            recent_sessions: Default::default(),
            recent_models: Vec::new(),
            recent_file: None,
            model_states: BTreeMap::new(),
            model_stats: BTreeMap::new(),
            sub_usage: crate::llm::Usage::default(),
            sub_cost: None,
            task_progress: false,
            retry_wait: None,
            workers: Default::default(),
            active_tools: BTreeMap::new(),
            activity_since: None,
            auto_compacting: false,
            first_token_ms: None,
            model_event_id: 0,
            previous_model: None,
            overlay_hit: std::cell::Cell::new(None),
            overlay_body: std::cell::Cell::new(20),
            cmd_sel: std::cell::Cell::new(0),
            hints_hidden: false,
            mentions: Default::default(),
            attach: Default::default(),
            shell: Default::default(),
            checks: Default::default(),
            skill: None,
            skill_menu: Default::default(),
            memory: None,
            review: Default::default(),
            sidebar: false,
            sidebar_folds: Default::default(),
            sidebar_jobs: Vec::new(),
            mode: PermissionMode::Edit,
            theme,
            quit: false,
            workspace: Default::default(),
            exit_prompt: None,
        }
    }

    /// Snapshot of the cost counters `/cost` reports on (console owns the
    /// formatting, the screen owns the state).
    fn cost_context(&self) -> super::console::CostContext {
        super::console::CostContext {
            session_usd: self.session_cost,
            session_priced: self.cost_known,
            tasks_done: self.tasks_done,
            session_in: self.total_in,
            session_out: self.total_out,
            task_usd: match (self.task_cost, self.sub_cost) {
                (None, None) => None,
                (main, sub) => Some(main.unwrap_or_default() + sub.unwrap_or_default()),
            },
        }
    }

    /// Render one agent event into the screen state.
    fn consume(&mut self, ev: AgentEvent) {
        match ev {
            AgentEvent::ModelFallback {
                from,
                to,
                reason,
                description,
                effort,
                context_tokens,
            } => {
                let state = match reason.as_str() {
                    "Rate limited" | "HTTP 429" => ModelState::Limited,
                    "HTTP 404" => ModelState::Unavailable,
                    _ => ModelState::Failed,
                };
                self.model_states.insert(from.clone(), state);
                self.model_stats.entry(from.clone()).or_default().fail();
                if let Some((nick, model)) = to.split_once('/') {
                    let previous = std::mem::replace(&mut self.provider_model, model.to_owned());
                    self.previous_model = self
                        .model_provider
                        .replace(nick.to_owned())
                        .map(|old| (old, previous));
                }
                self.provider_endpoint = split_provider_desc(&description).1;
                self.provider_desc = description;
                self.reasoning_effort = effort;
                self.max_context = context_tokens;
                self.audit
                    .notes
                    .push(format!("Fallback · {from} → {to} · {reason}"));
                self.push_notice(Level::Warn, format!("{from} · {reason} · retrying on {to}"));
            }
            AgentEvent::SteeringDelivered { text, .. } => {
                self.flush_streaming();
                self.preference_turn.push('\n');
                self.preference_turn.push_str(&text);
                self.transcript.push_steering(&text);
            }
            AgentEvent::SummaryStart => {
                self.flush_streaming();
                self.transcript.finish_summary();
            }
            AgentEvent::SummaryDelta { text } => {
                if !self.cancelling && !text.is_empty() {
                    self.transcript.summary_delta(&text);
                }
            }
            AgentEvent::SummaryEnd => self.transcript.finish_summary(),
            AgentEvent::PreparingAgents { count } => self.workers.prepare(count, self.current_task),
            AgentEvent::SubAgentProgress { id, detail } => self.workers.progress(&id, detail),
            AgentEvent::SubAgentStarted {
                id,
                model,
                effort,
                read_only,
            } => self.workers.started(&id, model, effort, read_only),
            AgentEvent::SubAgentDone {
                id: _,
                model,
                success,
                usage,
                cost_usd,
                latency_ms,
                ttft_ms,
            } => {
                self.model_stats
                    .entry(model.clone())
                    .or_default()
                    .record(success, &usage, cost_usd, latency_ms, ttft_ms);
                self.sub_usage.add(&usage);
                if let Some(cost) = cost_usd {
                    *self.sub_cost.get_or_insert(0.0) += cost;
                }
            }
            AgentEvent::MessageStarted {
                assistant,
                timestamp,
            } => self.transcript.message_started(assistant, timestamp),
            AgentEvent::TextDelta { text } => {
                if self.transcript.streaming().is_empty() && !text.is_empty() {
                    self.transcript.merge_summaries();
                    self.activity_since = Some(std::time::Instant::now());
                }
                self.task_progress |= !text.is_empty();
                self.audit.has_text |= !text.is_empty();
                self.transcript.append_delta(&text);
            }
            AgentEvent::ChangesetPending { files } => {
                self.flush_streaming();
                self.transcript.mark_review_pending(&files);
            }
            AgentEvent::ToolStart {
                id,
                name,
                summary,
                intent,
                arguments,
            } => {
                self.task_progress = true;
                if self.active_tools.is_empty() {
                    self.activity_since = Some(std::time::Instant::now());
                }
                if name == "delegate" {
                    self.workers.queue(&id, &summary, self.current_task);
                }
                self.audit
                    .tool_started(self.current_task, &id, &name, &summary);
                self.active_tools.insert(id.clone(), name.clone());
                self.flush_streaming();
                self.transcript.finish_summary();
                self.transcript.queue_tool(id.clone(), name, summary);
                self.transcript.describe_call(&id, intent, arguments);
            }
            AgentEvent::ToolApproval { id, waiting } => self.transcript.mark_approval(&id, waiting),
            AgentEvent::ToolRunning { id } => {
                self.workers.running(&id);
                self.transcript.mark_running(&id)
            }
            AgentEvent::RecoveringOutput { tools, attempt } => {
                let action = if tools {
                    "Rebuilding incomplete tool batch"
                } else {
                    "Continuing answer"
                };
                let note = format!("{action} ({attempt})");
                self.audit.notes.push(note.clone());
                self.flash(note);
            }
            AgentEvent::ToolEnd {
                command_record,
                id,
                name,
                is_error,
                preview,
                output,
                diff,
                elapsed_ms,
            } => {
                self.planning.updated |= name == "todo_write" && !is_error;
                self.planning.tool_failed |=
                    is_error && (name != "run_command" || command_record.is_none());
                self.audit.tool_ended(&id, &output, is_error);
                if let Some(record) = command_record.as_deref().filter(|r| !r.source.is_empty()) {
                    self.audit.record_command(&id, record);
                    self.audit
                        .notes
                        .push(format!("Command {id} · {}", record.audit()));
                    self.transcript
                        .record_command(record, Some(self.current_task));
                }
                self.active_tools.remove(&id);
                if name == "delegate" {
                    self.workers
                        .finish(&id, is_error, self.cancelling, &output, elapsed_ms);
                    if is_error && !self.cancelling {
                        let note = format!(
                            "Agent failed · {} · F4 details",
                            crate::tools::clip_line(&preview, 88)
                        );
                        self.audit.notes.push(note.clone());
                        self.flash(note);
                    }
                }
                if self.active_tools.is_empty() {
                    self.activity_since = Some(std::time::Instant::now());
                }
                if crate::tools::is_edit_tool(&name) {
                    let result = if is_error { "failed" } else { "completed" };
                    self.audit
                        .notes
                        .push(format!("{name} {result} · {}", first_lines(&output, 2)));
                }
                self.transcript.finish_tool_with_preview(
                    &id,
                    &name,
                    transcript::ToolReport {
                        command_record,
                        is_error,
                        preview,
                        output,
                        diff,
                        elapsed_ms,
                    },
                );
            }
            AgentEvent::TodosUpdated { items } => self.update_progress(items),
            AgentEvent::Feedback {
                command,
                ok,
                preview,
            } => {
                self.flush_streaming();
                self.task_check = Some((command.clone(), ok));
                self.audit.notes.push(format!(
                    "Check {} · {command} · {preview}",
                    if ok { "passed" } else { "failed" }
                ));
                if !ok {
                    self.push_notice(
                        Level::Warn,
                        format!("feedback `{command}` failed — {preview}"),
                    );
                }
            }
            AgentEvent::Hook {
                ok: true, preview, ..
            } if preview.trim().is_empty() => {}
            AgentEvent::Hook {
                event,
                command,
                ok,
                preview,
            } => {
                self.flush_streaming();
                self.push_notice(
                    if ok { Level::Info } else { Level::Warn },
                    format!(
                        "{event} hook {}{}",
                        if ok { "ok" } else { "failed" },
                        if preview.trim().is_empty() {
                            format!(" — {command}")
                        } else {
                            format!(" — {preview}")
                        }
                    ),
                );
            }
            AgentEvent::AutoCompactStarted => {
                self.auto_compacting = true;
            }
            AgentEvent::AutoCompactDone { note, est_tokens } => {
                self.auto_compacting = false;
                self.est_tokens = est_tokens;
                if note.starts_with("Compacted ") {
                    self.compactions = self.compactions.saturating_add(1);
                    self.flash(note);
                } else {
                    self.push_notice(Level::Warn, note);
                }
            }
            AgentEvent::RoundDone {
                round,
                usage,
                est_tokens,
                cost_usd,
                latency_ms,
                ttft_ms,
            } => {
                self.transcript.start_round();
                self.workers.preparing = 0;
                self.task_progress = true;
                if round == 1 {
                    self.first_token_ms = ttft_ms;
                    self.remember_model_success();
                }
                self.rounds = round;
                self.tokens_in = usage.input_tokens.unwrap_or(0);
                self.tokens_out = usage.output_tokens.unwrap_or(0);
                self.cache_read = usage.cache_read_tokens.unwrap_or(0);
                self.prompt_total = usage.prompt_total_tokens.unwrap_or(0);
                self.llm_ms = self.llm_ms.saturating_add(latency_ms);
                self.est_tokens = est_tokens;
                self.task_cost = cost_usd;
            }
        }
    }

    fn flush_streaming(&mut self) {
        self.transcript.flush_streaming();
    }

    fn push_notice(&mut self, level: Level, text: impl Into<String>) {
        self.transcript.push_notice(level, text);
    }

    fn flash(&mut self, message: impl Into<String>) {
        self.feedback = Some((
            message.into(),
            std::time::Instant::now() + std::time::Duration::from_secs(3),
        ));
    }

    fn feedback_text(&self) -> Option<&str> {
        self.feedback
            .as_ref()
            .filter(|(_, until)| *until > std::time::Instant::now())
            .map(|(text, _)| text.as_str())
    }

    /// Multi-line command output into the
    /// transcript without pretending it is the assistant speaking.
    fn show_text(&mut self, text: impl AsRef<str>) {
        for line in text.as_ref().lines() {
            self.transcript.push_notice(Level::Info, line.to_string());
        }
    }

    /// Begin a task: transcript user entry, counters, scroll.
    fn begin_task(&mut self, task: &str) {
        self.begin_plan_turn();
        self.interrupted_at = None;
        self.review_seen = false;
        self.flush_streaming();
        self.transcript.push_user(task);
        self.preference_turn = task.to_owned();
        self.last_task = Some(task.to_string());
        self.audit = transcript::TaskAudit {
            queued: self.state.inflight.is_some(),
            ..Default::default()
        };
        let target = self.target();
        self.audit.notes.push(format!(
            "{} · {} · {} · {}",
            target.model, target.effort, target.permission, target.cwd
        ));
        self.task_progress = false;
        self.auto_compacting = false;
        self.workers.preparing = 0;
        self.active_tools.clear();
        self.activity_since = None;
        self.first_token_ms = None;
        self.task_check = None;
        self.busy = true;
        self.cancelling = false;
        self.highlight.set(None);
        self.started.set(Some(std::time::Instant::now()));
        self.spinner.set(0);
        self.scroll_to_bottom();
    }

    fn show_task_result(&mut self, mut status: TaskStatus, changes: Option<TaskChanges>) {
        self.transcript.finish_summary();
        self.transcript.merge_summaries();
        self.workers.stop_pending();
        if matches!(status, TaskStatus::Cancelled) || matches!(self.task_check, Some((_, false))) {
            self.pause_queue_after_failure();
        }
        if !matches!(status, TaskStatus::Cancelled) {
            self.record_model_run(matches!(status, TaskStatus::Completed));
        }
        if let TaskStatus::Failed(failure) = &mut status {
            failure.model = self
                .active_model_id()
                .unwrap_or_else(|| self.provider_model.clone());
            failure.partial = self.task_progress || changes.is_some() || self.task_check.is_some();
            if let Some(state) = failure.model_state {
                self.model_states.insert(failure.model.clone(), state);
            }
            self.pause_queue_after_failure();
        }
        let elapsed = self
            .started
            .get()
            .map(|start| start.elapsed())
            .unwrap_or_default();
        self.last_elapsed.set(Some(elapsed));
        self.finish_queued(&status);
        self.audit.waiting = self.queued.len();
        self.state.dirty = true;
        let usage = transcript::TurnUsage {
            input: self
                .tokens_in
                .saturating_add(self.sub_usage.input_tokens.unwrap_or_default()),
            output: self
                .tokens_out
                .saturating_add(self.sub_usage.output_tokens.unwrap_or_default()),
            cached: self
                .cache_read
                .saturating_add(self.sub_usage.cache_read_tokens.unwrap_or_default()),
            usd: self.cost_context().task_usd,
        };
        if let (Some(limit), Some(spent)) = (self.cost_limit, usage.usd) {
            if spent > 0. && spent >= limit * 0.8 {
                self.push_notice(
                    Level::Warn,
                    format!("Cost · ${spent:.4} of ${limit:.4} task budget · /cost"),
                );
            }
        }
        if usage.input > 0 || usage.output > 0 || usage.usd.is_some() || elapsed.as_millis() > 0 {
            self.audit.usage = Some(usage);
        }
        self.transcript.push_project_receipt(
            TaskReceipt {
                audit: std::mem::take(&mut self.audit),
                id: self.current_task,
                goal: self.last_task.clone().unwrap_or_default(),
                elapsed,
                status,
                check: self
                    .task_check
                    .take()
                    .map(|(command, passed)| TaskCheck { command, passed }),
                changes,
                undone: false,
            },
            std::path::Path::new(&self.cwd),
        );
        self.finish_progress();
        for overlay in self.overlay.iter_mut().chain(&mut self.overlay_parents) {
            if let Overlay::Tasks(tasks) = overlay {
                tasks.refresh(&self.transcript);
            }
        }
    }

    fn output_label(&self) -> String {
        match self.max_output_tokens {
            Some(n) => n.to_string(),
            None if self.provider_desc.starts_with("anthropic ") => {
                format!("{} (default)", crate::llm::anthropic::MAX_TOKENS)
            }
            None => "default".into(),
        }
    }

    fn set_reading(&mut self, prefs: crate::config::Reading) {
        self.reading_prefs = prefs;
        self.transcript.set_reading_prefs(prefs);
        if let Some(index) = self.focus.get() {
            self.focus.set(Some(self.transcript.visible_owner(index)));
        }
    }

    fn set_summary_display(&mut self, mode: crate::config::SummaryDisplay) {
        self.transcript.set_summary_display(mode);
        // The viewport uses stable entry IDs. Leave its anchor intact and
        // remap a focused summary to a visible neighbour in the same turn.
        if let Some(index) = self.focus.get() {
            self.focus.set(Some(self.transcript.visible_owner(index)));
        }
        self.flash(format!(
            "Thinking{}{}",
            self.theme.separator(),
            mode.label()
        ));
    }

    fn open_settings(&mut self, sess: &SessionState) {
        self.overlay = Some(Overlay::Settings(
            settings::SettingsPanel::new(sess.config_file.is_some(), self.effort_levels(&sess.cfg))
                .with_tool_display(sess.cfg.ui.tools)
                .with_summary_display(sess.cfg.ui.summaries)
                .with_reading(self.reading_prefs),
        ));
    }

    fn push_overlay(&mut self, overlay: Overlay) {
        self.menu_keys = false;
        self.overlay_hit.set(None);
        if let Some(parent) = self.overlay.replace(overlay) {
            self.overlay_parents.push(parent);
        }
    }

    fn close_all_overlays(&mut self) {
        self.overlay_parents.clear();
        self.close_overlay();
    }

    fn close_overlay(&mut self) {
        self.menu_keys = false;
        self.overlay_hit.set(None);
        self.overlay = self.overlay_parents.pop();
    }

    fn open_tool_output(&mut self, title: String, output: String) {
        self.open_reader(Overlay::Output(overlay::OutputView::new(title, output)));
    }

    fn report(&mut self, title: &str, text: String) {
        self.open_reader(Overlay::Output(overlay::OutputView::report(title, text)));
    }

    fn open_task_diff(&mut self, epoch: Option<u64>) {
        let Some(receipt) = self.transcript.task_receipt_for_epoch(epoch) else {
            self.flash("No recorded task changes to review here");
            return;
        };
        let changes = receipt
            .changes
            .as_ref()
            .expect("receipt has recorded changes");
        let mut diff = String::new();
        for file in &changes.files {
            diff.push_str(&file.unified_diff());
            if !diff.ends_with('\n') {
                diff.push('\n');
            }
        }
        let allow_undo = !self.busy && self.transcript.can_undo_task_result(changes.epoch);
        self.open_reader(Overlay::Diff(overlay::DiffView::for_task(
            receipt.id,
            changes.epoch,
            diff,
            allow_undo,
        )));
    }

    /// Fold the finished task's per-round counters into the session totals.
    fn finish_task_usage(&mut self) {
        let sub = std::mem::take(&mut self.sub_usage);
        self.total_in = self.total_in.saturating_add(sub.input_tokens.unwrap_or(0));
        self.total_out = self
            .total_out
            .saturating_add(sub.output_tokens.unwrap_or(0));
        self.total_cache = self
            .total_cache
            .saturating_add(sub.cache_read_tokens.unwrap_or(0));
        self.total_prompt = self
            .total_prompt
            .saturating_add(sub.prompt_total_tokens.unwrap_or(0));
        if let Some(cost) = self.sub_cost.take() {
            self.session_cost += cost;
            self.cost_known = true;
        }
        self.total_in = self.total_in.saturating_add(self.tokens_in);
        self.total_out = self.total_out.saturating_add(self.tokens_out);
        self.total_cache = self.total_cache.saturating_add(self.cache_read);
        self.total_prompt = self.total_prompt.saturating_add(self.prompt_total);
        self.tasks_done = self.tasks_done.saturating_add(1);
        if let Some(cost) = self.task_cost.take() {
            self.session_cost += cost;
            self.cost_known = true;
        }
        // freeze the finished task's speed and cache rate before the reset:
        // the footer keeps showing them until the next task starts
        self.last_toks =
            (self.llm_ms > 0 && self.tokens_out > 0).then(|| self.tokens_out * 1000 / self.llm_ms);
        self.last_cache_pct = self.cache_pct();
        self.tokens_in = 0;
        self.tokens_out = 0;
        self.cache_read = 0;
        self.prompt_total = 0;
        self.llm_ms = 0;
    }

    /// `/usage` report: this run's totals plus the running task when busy.
    fn usage_report(&self) -> String {
        let total = self.total_in.saturating_add(self.total_out);
        let mut out = format!(
            "session usage (this run) — {} finished task(s)\n  tokens: in {} · out {} · total {} · cache read {}",
            self.tasks_done, self.total_in, self.total_out, total, self.total_cache
        );
        if self.total_cache > 0 && self.total_prompt > 0 {
            let pct = (self.total_cache.min(self.total_prompt) * 100) / self.total_prompt;
            out.push_str(&format!(" ({pct}% of prompt)"));
        }
        if let Some(toks) = self.last_toks {
            out.push_str(&format!("\n  speed:    last finished task ≈ {toks} tok/s"));
        }
        if let Some(ms) = self.first_token_ms {
            out.push_str(&format!("\n  first token: {ms} ms (first round)"));
        }
        if !self.model_stats.is_empty() {
            out.push_str("\n  /usage models · success, latency, speed and cost by model");
        }
        if self.busy {
            out.push_str(&format!(
                "\n  running task: in {} · out {} · llm {:.1}s",
                self.tokens_in,
                self.tokens_out,
                self.llm_ms as f64 / 1000.0
            ));
            if let Some(pct) = self.cache_pct() {
                out.push_str(&format!(" · 缓存 {pct}%"));
            }
        }
        out
    }

    /// Cache hit rate of the current counters, when a round reported both
    /// numbers. The zeroed post-task counters answer `None` on their own.
    fn cache_pct(&self) -> Option<u64> {
        if self.cache_read == 0 {
            return None;
        }
        let u = crate::llm::Usage {
            input_tokens: Some(self.tokens_in),
            cache_read_tokens: Some(self.cache_read),
            prompt_total_tokens: (self.prompt_total > 0).then_some(self.prompt_total),
            ..Default::default()
        };
        u.cache_hit_percent()
    }

    fn scroll_up(&self, n: usize) {
        self.pending_scroll.set(
            self.pending_scroll
                .get()
                .saturating_sub(n.min(isize::MAX as usize) as isize),
        );
    }

    fn scroll_down(&self, n: usize) {
        self.pending_scroll.set(
            self.pending_scroll
                .get()
                .saturating_add(n.min(isize::MAX as usize) as isize),
        );
    }

    fn page_rows(&self) -> usize {
        // One line of overlap keeps a sentence legible across a page turn.
        usize::from(self.body_area.get().height.saturating_sub(1).max(1))
    }

    fn scroll_to_bottom(&self) {
        self.pending_scroll.set(0);
        self.new_lines.set(0);
        self.reading.set(None);
    }

    fn scroll_to_top(&self) {
        // The first painted row can be the top of a question panel.
        self.position_row(0, 0, 0);
    }

    fn scroll_to_entry(&self, entry: usize) {
        self.position_entry(entry, 0);
    }

    fn position_entry(&self, entry: usize, screen_row: usize) {
        self.position_row(entry, self.transcript.content_offset(entry), screen_row);
    }

    fn position_row(&self, entry: usize, content: usize, screen_row: usize) {
        let entries = self.transcript.entries_len();
        let width = self.body_width.get().max(10);
        let entry = self.transcript.visible_owner(entry.min(entries));
        // Apply the requested row before the next frame clamps to the last
        // full page. Applying it afterwards would overshoot near the tail.
        let (entry, offset) = self.transcript.shift_anchor(
            self.theme,
            width,
            (entry, content),
            -(screen_row as isize),
        );
        let prior = self
            .reading
            .get()
            .filter(|p| p.width == width && p.details == self.transcript.tool_display());
        self.pending_scroll.set(0);
        self.reading.set(Some(ReadingPosition {
            entry,
            offset,
            rows: if offset == 0 {
                1
            } else {
                self.transcript.entry_rows(self.theme, width, entry).max(1)
            },
            width,
            ascii: self.theme.glyphs.prompt == ">",
            details: self.transcript.tool_display(),
            streaming: entry == entries,
            stream_rows: self.transcript.live_rows(self.theme, width).rows.len(),
            stream_bytes: self.transcript.streaming().len(),
            entries,
            appended: self.transcript.appended(),
            height: prior.map_or(0, |p| p.height),
            thumb: prior.map_or(0, |p| p.thumb),
        }));
    }

    /// Dismiss just the innermost completion or parked input.
    fn dismiss_completion(&mut self) -> bool {
        if self.input.cancel_history() {
            self.cmd_sel.set(0);
            self.arguments = None;
            return true;
        }
        if !self.command_hints().is_empty() {
            self.arguments = None;
            self.cmd_sel.set(0);
            self.hints_hidden = true;
            return true;
        }
        if self.input.restore_draft() {
            self.hints_hidden = false;
            self.cmd_sel.set(0);
            return true;
        }
        false
    }

    fn command_hints(&self) -> Vec<(String, String)> {
        if self.hints_hidden || self.input.previewing() || self.input.attachments.literal {
            return Vec::new();
        }
        if let Some(menu) = self.argument_menu() {
            return menu
                .choices
                .iter()
                .map(|value| (value.clone(), String::new()))
                .collect();
        }
        if let Some(files) = self.mentions.choices(&self.input) {
            return files
                .iter()
                .map(|file| (file.clone(), String::new()))
                .collect();
        }
        match super::console::pending_command(&self.input.text) {
            Some(token) => {
                let rows = self.matching_commands(token);
                if rows
                    .iter()
                    .any(|(row, _)| row.split_whitespace().next() == Some(token))
                {
                    Vec::new()
                } else {
                    rows
                }
            }
            None => Vec::new(),
        }
    }

    fn select_command_hint(&self, position: Position) -> bool {
        let Some(hit) = self
            .command_hit
            .get()
            .filter(|hit| hit.list.contains(position))
        else {
            return false;
        };
        let index = hit.first + usize::from(position.y - hit.list.y);
        if index >= self.command_hints().len() {
            return false;
        }
        self.cmd_sel.set(index);
        true
    }

    fn fill_command(&mut self, row: &str) {
        if self.mentions.choices(&self.input).is_some() {
            self.input.insert_mention(row);
            self.cmd_sel.set(0);
            return;
        }
        if let Some(menu) = self.argument_menu() {
            let next = format!("{}{row} ", &menu.line[..menu.start]);
            self.input.set_text(next);
            self.arguments = None;
            self.cmd_sel.set(0);
            return;
        }
        let (name, argument) = row.split_once(' ').unwrap_or((row, ""));
        let text = if argument.is_empty() {
            name.to_owned()
        } else {
            format!("{name} ")
        };
        self.input.set_text(text);
        self.cmd_sel.set(0);
    }

    fn move_command_sel(&self, delta: isize) {
        let len = self.command_hints().len();
        if len == 0 {
            return;
        }
        let cur = self.cmd_sel.get().min(len - 1) as isize;
        self.cmd_sel
            .set((cur + delta).rem_euclid(len as isize) as usize);
    }

    /// Tab inserts the highlighted command, including a space for arguments.
    fn complete_command_input(&mut self) -> bool {
        self.hints_hidden = false;
        let Some(token) = super::console::pending_command(&self.input.text) else {
            return false;
        };
        let rows = self.matching_commands(token);
        if let Some((row, _)) = rows.get(self.cmd_sel.get().min(rows.len().saturating_sub(1))) {
            self.fill_command(row);
        }
        true
    }

    fn selected_suggestion(&self) -> Option<String> {
        if self.input.previewing() {
            return None;
        }
        if let Some(menu) = self.argument_menu() {
            return menu.choices.get(self.cmd_sel.get()).cloned();
        }
        if !self.hints_hidden {
            if let Some(files) = self.mentions.choices(&self.input) {
                return files
                    .get(self.cmd_sel.get().min(files.len().saturating_sub(1)))
                    .cloned();
            }
        }
        let token = super::console::pending_command(&self.input.text)?;
        let rows = self.command_hints();
        let index = self.cmd_sel.get().min(rows.len().saturating_sub(1));
        let row = &rows.get(index)?.0;
        (row.split_whitespace().next()? != token).then(|| row.clone())
    }

    /// Return true only if insertion consumes Enter. A view command falls
    /// through to the normal submit path with its full name in the editor.
    fn accept_suggestion(&mut self) -> bool {
        let Some(row) = self.selected_suggestion() else {
            return false;
        };
        let run = super::console::pending_command(&self.input.text).is_some()
            && row
                .split_whitespace()
                .next()
                .is_some_and(commands::runs_on_selection);
        self.fill_command(&row);
        !run
    }

    fn argument_menu(&self) -> Option<&ArgumentMenu> {
        self.arguments
            .as_ref()
            .filter(|menu| menu.line == self.input.text)
    }

    fn correct_argument(&mut self, cfg: &crate::config::Config, verb: &str, invalid: &str) {
        let prefix = format!("/{verb} ");
        let Some((start, choices)) = super::console::arg_completions(cfg, &prefix, None, None)
            .or_else(|| theme_arg_completion(&prefix))
        else {
            return;
        };
        if !self.input.text.is_empty() {
            self.flash(format!("{prefix}{}", choices.join("|")));
            return;
        }
        let line = format!("{prefix}{invalid}");
        self.input.set_text(line.clone());
        self.cmd_sel.set(0);
        self.arguments = Some(ArgumentMenu {
            line,
            start,
            choices,
        });
    }

    fn complete_argument(
        &mut self,
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model: Option<&str>,
    ) {
        if self.argument_menu().is_some() {
            self.move_command_sel(1);
            return;
        }
        self.arguments = None;
        self.cmd_sel.set(0);
        let line = self.input.text.clone();
        let comp = super::console::arg_completions(
            cfg,
            &line,
            self.model_provider.as_deref().or(provider),
            self.model_provider
                .as_ref()
                .map(|_| self.provider_model.as_str())
                .or(model),
        )
        .or_else(|| theme_arg_completion(&line));
        let Some((start, candidates)) = comp else {
            return;
        };
        let typed = line.get(start..).unwrap_or("");
        if candidates.len() == 1 {
            let mut next = line[..start].to_string();
            next.push_str(&candidates[0]);
            next.push(' ');
            self.input.set_text(next);
            return;
        }
        let common = super::console::common_prefix(&candidates);
        if common.len() > typed.len() {
            let mut next = line[..start].to_string();
            next.push_str(&common);
            self.input.set_text(next);
            return;
        }
        if !candidates.is_empty() {
            self.arguments = Some(ArgumentMenu {
                line,
                start,
                choices: candidates,
            });
        }
    }

    /// Mouse click inside the open list overlay: move the selection to the
    /// clicked row. Returns `true` when the click was consumed.
    fn overlay_click(&mut self, position: Position) -> bool {
        let Some(hit) = self.overlay_hit.get() else {
            return false;
        };
        let Some(ov) = self.overlay.as_mut() else {
            return false;
        };
        if let Overlay::Picker(p) = ov {
            if hit.feedback.is_some_and(|area| area.contains(position)) {
                return p.toggle_details();
            }
        }
        if !hit.area.contains(position) {
            return false;
        }
        let delta = position.y - hit.area.y;
        if delta % hit.step != 0 {
            return false;
        }
        let offset = usize::from(delta / hit.step);
        if offset >= hit.shown {
            return false;
        }
        let idx = hit.start + offset;
        match ov {
            Overlay::Palette(p) => p.cursor = idx,
            Overlay::Picker(p) => p.click(idx),
            Overlay::Sessions(s) => s.select(idx),
            Overlay::Branch(panel) => panel.select(idx),
            Overlay::Rewind(review) => review.panel.select(idx),
            Overlay::Queue(panel) => {
                if let Some(editor) = &mut panel.editor {
                    if let Some(at) = editor.caret_at_visual(
                        idx,
                        usize::from(position.x - hit.area.x),
                        panel.budget.get(),
                    ) {
                        editor.set_cursor(at);
                    }
                } else {
                    panel.select(idx);
                }
            }
            Overlay::Search(s) => s.cursor = idx,
            Overlay::Changeset(c) => {
                c.cursor = idx;
                if (1..=3).contains(&(position.x - hit.area.x)) {
                    c.toggle();
                }
            }
            Overlay::Settings(panel) => panel.select(idx),
            Overlay::Receipt(panel) => panel.cursor = idx,
            Overlay::Recall(panel) => panel.select(idx),
            Overlay::Tasks(panel) => panel.select(idx),
            Overlay::Work(panel) => panel.select(idx),
            Overlay::Edit(_)
            | Overlay::Help(_)
            | Overlay::Diff(_)
            | Overlay::Output(_)
            | Overlay::Undo(_) => return false,
        }
        true
    }

    /// Mouse wheel while a modal is open: lists move their cursor, the long
    /// viewers scroll. The transcript behind the overlay stays put.
    fn overlay_scroll(&mut self, delta: isize, position: Position) {
        let Some(ov) = self.overlay.as_mut() else {
            return;
        };
        match ov {
            Overlay::Palette(p) => p.move_cursor(delta),
            Overlay::Queue(panel) => panel.step(delta, self.queued.len()),
            Overlay::Recall(panel) => {
                if self
                    .overlay_hit
                    .get()
                    .and_then(|hit| hit.feedback)
                    .is_some_and(|area| area.contains(position))
                {
                    panel.scroll(delta);
                } else {
                    panel.step(delta);
                }
            }
            Overlay::Tasks(panel) => panel.step(delta),
            Overlay::Work(panel) => panel.step(delta),
            Overlay::Branch(panel) => panel.step(delta),
            Overlay::Edit(_) => {}
            Overlay::Undo(panel) => panel.step(delta),
            Overlay::Rewind(review) => review.panel.step(delta),
            Overlay::Picker(p) if p.confirming() => {}
            Overlay::Picker(p) => {
                let over_feedback = self
                    .overlay_hit
                    .get()
                    .and_then(|hit| hit.feedback)
                    .is_some_and(|area| area.contains(position));
                if !over_feedback || !p.scroll_details(delta) {
                    p.move_cursor(delta);
                }
            }
            Overlay::Sessions(s) => {
                s.move_cursor(delta);
            }
            Overlay::Search(s) => s.move_cursor(delta),
            Overlay::Changeset(c) => {
                if self
                    .overlay_hit
                    .get()
                    .and_then(|hit| hit.feedback)
                    .is_some_and(|area| area.contains(position))
                {
                    c.scroll_rows(delta * 3);
                } else {
                    c.move_cursor(delta);
                }
            }
            Overlay::Help(help) => help.scroll_by(delta * 3),
            Overlay::Diff(d) => d.reader.scroll_rows(delta * 3),
            Overlay::Output(view) => view.scroll_rows(delta * 3),
            Overlay::Settings(panel) => panel.move_cursor(delta),
            Overlay::Receipt(panel) => {
                if panel.reader.over_body(position) {
                    panel.reader.scroll_rows(delta * 3);
                } else if let Some(receipt) = self.transcript.task_receipt(panel.id) {
                    panel.move_cursor(delta, ReceiptPanel::actions(receipt).len());
                }
            }
        }
    }

    /// The help overlay, with the project's commands appended (they live on
    /// disk, so the static table in `overlay` cannot know them).
    fn help_overlay(&self, shortcuts: bool) -> Overlay {
        Overlay::Help(Help {
            shortcuts,
            extra: self.help_extra(),
            ..Help::default()
        })
    }

    /// Just the project-command section (empty when there is none).
    fn help_extra(&self) -> Vec<ratatui::text::Line<'static>> {
        let mut lines: Vec<ratatui::text::Line<'static>> = Vec::new();
        if self.customs.is_empty() {
            return lines;
        }
        let dim = ratatui::style::Style::default().fg(self.theme.dim);
        lines.push(ratatui::text::Line::from(""));
        lines.push(ratatui::text::Line::from(ratatui::text::Span::styled(
            "project commands",
            dim,
        )));
        for c in &self.customs {
            lines.push(ratatui::text::Line::from(vec![
                ratatui::text::Span::styled(
                    format!("  {:<23}  ", c.usage()),
                    self.theme.key_style(),
                ),
                ratatui::text::Span::styled(
                    format!(
                        "{}{}",
                        c.description,
                        if super::console::is_builtin_command(&c.name) {
                            " (shadowed by the built-in)"
                        } else {
                            ""
                        }
                    ),
                    self.theme.body(),
                ),
            ]));
        }
        lines
    }
}

/// Clip to terminal columns without consuming a cell on exact fits.
fn clip(text: &str, n: usize) -> String {
    ui::fit(text, n, "…")
}

/// `/theme <name>` completion (the theme list lives in the TUI, not console).
fn theme_arg_completion(line: &str) -> Option<(usize, Vec<String>)> {
    let trimmed = line.trim_start();
    let (verb, rest) = trimmed.split_once(char::is_whitespace)?;
    if verb != "/theme" {
        return None;
    }
    let arg = rest.trim_start();
    if arg.contains(char::is_whitespace) {
        return None;
    }
    let prefix = arg.to_ascii_lowercase();
    let candidates: Vec<String> = ThemeName::names()
        .into_iter()
        .filter(|n| n.starts_with(&prefix))
        .map(|n| n.to_string())
        .collect();
    if candidates.is_empty() {
        return None;
    }
    Some((line.len() - arg.len(), candidates))
}

/// Resolve a theme, honouring the `KAZI_ASCII=1` glyph fallback.
fn theme_named(name: ThemeName) -> Theme {
    let mut theme = Theme::for_name(name);
    if theme::ascii_requested() {
        theme.glyphs = Theme::for_name(ThemeName::Mono).glyphs;
    }
    theme
}

fn first_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(n)
        .collect();
    let mut out = lines.join("\n");
    if text.lines().filter(|l| !l.trim().is_empty()).count() > n {
        out.push_str("\n…");
    }
    out
}

#[cfg(test)]
mod tests;
