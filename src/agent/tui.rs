//! Full-screen TUI for `kazi chat` (the only chat mode), built on ratatui +
//! crossterm.
//!
//! The workspace contains the plan, conversation and composer. Session controls
//! share the composer's upper border. Modals own input while open.
//!
//! `render` lays out the workspace. `transcript` and `overlay` draw the
//! conversation and modals. `runtime` owns the terminal and dispatches input
//! and agent events, and `commands` handles slash commands.
//!
//! Chat is TUI-only: a terminal that cannot enter the alternate screen fails
//! the invocation — scripts and pipes use `kazi run "<task>"`.

mod approval;
mod clipboard;
mod commands;
mod composer;
mod failure;
mod highlight;
mod input;
mod markdown;
mod model_switch;
mod model_usage;
mod overlay;
mod preferences;
mod receipt;
mod render;
mod runtime;
mod session;
mod settings;
mod state;
mod theme;
mod transcript;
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
use transcript::{Level, SearchHit, TaskCheck, TaskReceipt, TaskStatus, Transcript};

pub use approval::{
    next_ask_id, next_task_id, ApprovalAsk, AskOrigin, ChangesetAsk, SessionAllows, TuiApprover,
    TuiReviewer,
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

/// A scrolled reader's place: an entry and the row within its block. Absolute
/// row numbers are deliberately absent — the layout above the viewport may not
/// be measured, and the anchor must survive a resize or a theme change.
#[derive(Clone, Copy)]
struct ReadingPosition {
    entry: usize,
    offset: usize,
    entries: usize,
    appended: usize,
    stream_bytes: usize,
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
    display_cwd: Option<String>,
    max_rounds: u32,
    max_context: u64,
    transcript: Transcript,
    input: Input,
    arguments: Option<ArgumentMenu>,
    feedback: Option<(String, std::time::Instant)>,
    reading: std::cell::Cell<Option<ReadingPosition>>,
    model_visible: std::cell::Cell<bool>,
    feedback_only_when_model_hidden: bool,
    /// Ring the terminal bell when a task ends (`[ui] bell = true`).
    bell: bool,
    /// The model's plan checklist: (content, status) pairs.
    todos: Vec<(String, String)>,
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
    /// Transcript scroll: lines above the bottom (0 = follow the tail).
    scroll: std::cell::Cell<usize>,
    /// New rows that arrived while the reader was scrolled up.
    new_lines: std::cell::Cell<usize>,
    /// Entry the transcript search jumped to; highlighted until the next key.
    highlight: std::cell::Cell<Option<usize>>,
    /// When browsing, the keyboard moves through tool cards and task receipts.
    /// The composer keeps the draft and caret until focus returns.
    browse: std::cell::Cell<bool>,
    focus: std::cell::Cell<Option<usize>>,
    /// Hits of the last transcript search, so `F3` repeats it.
    search_hits: std::cell::RefCell<Vec<SearchHit>>,
    search_pos: std::cell::Cell<usize>,
    /// Rows of the last frame's conversation area, for click hit-testing.
    body_area: std::cell::Cell<Rect>,
    /// Composer geometry of the last frame, for click-to-caret.
    input_hit: std::cell::Cell<Option<InputHit>>,
    composer_hits: std::cell::RefCell<ComposerHits>,
    command_hit: std::cell::Cell<Option<CommandHit>>,
    body_width: std::cell::Cell<u16>,
    hit_owner: std::cell::RefCell<Vec<usize>>,
    started: std::cell::Cell<Option<std::time::Instant>>,
    /// Duration of the last completed task (reported by `/status`).
    last_elapsed: std::cell::Cell<Option<std::time::Duration>>,
    /// Esc was pressed and the task is still winding down.
    cancelling: bool,
    spinner: std::cell::Cell<usize>,
    busy: bool,
    /// Follow-ups typed while a task runs; started automatically when it ends.
    queued: VecDeque<state::FollowUp>,
    queue_paused: bool,
    parked: BTreeMap<String, (VecDeque<state::FollowUp>, Input)>,
    state: state::State,
    audit: transcript::TaskAudit,
    save_failed: bool,
    compaction: Option<runtime::Compaction>,
    mcp_status: BTreeMap<String, runtime::McpStatus>,
    /// The last submitted task (`/retry`).
    last_task: Option<String>,
    task_check: Option<(String, bool)>,
    /// Approval prompts waiting for a keystroke, oldest first. A single slot
    /// used to be enough only because two sources never asked at once; a
    /// provider rebuild or a `delegate` sub-task made that false, and the
    /// overwritten request was denied silently with nothing on screen.
    approvals: VecDeque<PendingApproval>,
    approval_draft_focus: bool,
    approval_viewport: std::cell::Cell<overlay::ApprovalViewport>,
    /// Task the newest `launch_task` started (labels prompts `task #N`).
    current_task: u64,
    /// Cached prompt tokens of the current task's last round.
    cache_read: u64,
    /// Total prompt size of the current task's last round (hit-rate base).
    prompt_total: u64,
    /// LLM wall time of the current task's rounds so far (speed display).
    llm_ms: u64,
    /// Active effort preset (reported by `/status`).
    preset: String,
    reasoning_effort: Option<String>,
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
    /// Overlays covered by a picker, diff, or staged review.
    overlay_parents: Vec<Overlay>,
    model_provider: Option<String>,
    recent_models: Vec<String>,
    recent_file: Option<std::path::PathBuf>,
    model_states: BTreeMap<String, ModelState>,
    model_stats: BTreeMap<String, model_usage::ModelStats>,
    sub_usage: crate::llm::Usage,
    sub_cost: Option<f64>,
    task_progress: bool,
    retry_wait: Option<tokio::sync::watch::Receiver<Option<crate::llm::retry::RetryWait>>>,
    active_tools: BTreeMap<String, String>,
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
    /// Whether the adaptive right-hand workspace sidebar is enabled on wide screens.
    sidebar: bool,
    mode: PermissionMode,
    theme: Theme,
    quit: bool,
}

impl Screen {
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
        let input = Input::with_history(super::console::load_input_history());
        let transcript = Transcript::new();
        transcript.set_details(details);
        let (provider_model, provider_endpoint) = split_provider_desc(provider_desc);
        let display_cwd = dirs::home_dir().and_then(|home| {
            let relative = std::path::Path::new(cwd).strip_prefix(home).ok()?;
            Some(
                std::path::Path::new("~")
                    .join(relative)
                    .display()
                    .to_string(),
            )
        });
        Self {
            provider_desc: provider_desc.to_string(),
            provider_model,
            provider_endpoint,
            session_name: session_name.to_string(),
            cwd: cwd.to_string(),
            display_cwd,
            max_rounds,
            max_context,
            transcript,
            input,
            arguments: None,
            feedback: None,
            reading: Default::default(),
            model_visible: Default::default(),
            feedback_only_when_model_hidden: false,
            bell: false,
            todos: Vec::new(),
            rounds: 0,
            tokens_in: 0,
            tokens_out: 0,
            total_in: 0,
            total_out: 0,
            total_cache: 0,
            total_prompt: 0,
            tasks_done: 0,
            est_tokens: 0,
            scroll: std::cell::Cell::new(0),
            new_lines: std::cell::Cell::new(0),
            highlight: std::cell::Cell::new(None),
            browse: std::cell::Cell::new(false),
            focus: std::cell::Cell::new(None),
            search_hits: std::cell::RefCell::new(Vec::new()),
            search_pos: std::cell::Cell::new(0),
            body_area: std::cell::Cell::new(Rect::new(0, 0, 0, 0)),
            input_hit: std::cell::Cell::new(None),
            composer_hits: std::cell::RefCell::default(),
            command_hit: std::cell::Cell::new(None),
            body_width: std::cell::Cell::new(80),
            hit_owner: std::cell::RefCell::new(Vec::new()),
            started: std::cell::Cell::new(None),
            last_elapsed: std::cell::Cell::new(None),
            cancelling: false,
            spinner: std::cell::Cell::new(0),
            busy: false,
            queued: VecDeque::new(),
            queue_paused: false,
            parked: BTreeMap::new(),
            state: state::State::default(),
            audit: transcript::TaskAudit::default(),
            save_failed: false,
            compaction: None,
            mcp_status: BTreeMap::new(),
            last_task: None,
            task_check: None,
            approvals: VecDeque::new(),
            approval_draft_focus: false,
            approval_viewport: std::cell::Cell::default(),
            current_task: 0,
            cache_read: 0,
            prompt_total: 0,
            llm_ms: 0,
            preset: "balanced".to_string(),
            reasoning_effort: None,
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
            overlay_parents: Vec::new(),
            model_provider: None,
            recent_models: Vec::new(),
            recent_file: None,
            model_states: BTreeMap::new(),
            model_stats: BTreeMap::new(),
            sub_usage: crate::llm::Usage::default(),
            sub_cost: None,
            task_progress: false,
            retry_wait: None,
            active_tools: BTreeMap::new(),
            auto_compacting: false,
            first_token_ms: None,
            model_event_id: 0,
            previous_model: None,
            overlay_hit: std::cell::Cell::new(None),
            overlay_body: std::cell::Cell::new(20),
            cmd_sel: std::cell::Cell::new(0),
            sidebar: true,
            mode: PermissionMode::Edit,
            theme,
            quit: false,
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
            AgentEvent::SubAgentStarted { .. } => {}
            AgentEvent::SubAgentDone {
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
                if !success {
                    self.push_notice(Level::Warn, format!("Delegate failed · {model}"));
                }
            }
            AgentEvent::TextDelta { text } => {
                self.task_progress |= !text.is_empty();
                self.transcript.append_delta(&text);
            }
            AgentEvent::ChangesetPending { .. } => {
                self.flush_streaming();
            }
            AgentEvent::ToolStart { id, name, summary } => {
                self.task_progress = true;
                self.active_tools.insert(id.clone(), name.clone());
                self.flush_streaming();
                self.transcript.start_tool(id, name, summary);
            }
            AgentEvent::ToolEnd {
                id,
                name,
                is_error,
                output,
                diff,
                elapsed_ms,
                ..
            } => {
                self.active_tools.remove(&id);
                if crate::tools::is_edit_tool(&name) {
                    let result = if is_error { "failed" } else { "completed" };
                    self.audit
                        .notes
                        .push(format!("{name} {result} · {}", first_lines(&output, 2)));
                }
                self.transcript
                    .finish_tool(&id, &name, is_error, output, diff, elapsed_ms);
            }
            AgentEvent::TodosUpdated { items } => self.todos = items,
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
                if note.contains("dropped") {
                    self.push_notice(Level::Warn, note);
                } else {
                    self.flash("Older turns summarized");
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
        self.feedback_only_when_model_hidden = false;
        self.feedback = Some((
            message.into(),
            std::time::Instant::now() + std::time::Duration::from_secs(3),
        ));
    }

    fn feedback_text(&self) -> Option<&str> {
        if self.feedback_only_when_model_hidden && self.model_visible.get() {
            return None;
        }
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
        self.flush_streaming();
        self.transcript.push_user(task);
        self.last_task = Some(task.to_string());
        self.audit = transcript::TaskAudit {
            queued: self.state.inflight.is_some(),
            ..Default::default()
        };
        let target = self.target();
        self.audit.notes.push(format!(
            "{} · {} · {} · {}",
            target.model, target.preset, target.permission, target.cwd
        ));
        self.task_progress = false;
        self.auto_compacting = false;
        self.active_tools.clear();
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
        self.state.dirty = true;
        self.transcript.push_task_receipt(TaskReceipt {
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
        });
    }

    fn open_settings(&mut self, sess: &SessionState) {
        self.overlay = Some(Overlay::Settings(settings::SettingsPanel::new(
            sess.config_file.is_some(),
            sess.cfg.preset_names(),
        )));
    }

    fn push_overlay(&mut self, overlay: Overlay) {
        if let Some(parent) = self.overlay.replace(overlay) {
            self.overlay_parents.push(parent);
        }
    }

    fn close_overlay(&mut self) {
        self.overlay = self.overlay_parents.pop();
    }

    fn open_tool_output(&mut self, title: String, output: String) {
        self.overlay = Some(Overlay::Output(overlay::OutputView::new(title, output)));
    }

    fn report(&mut self, title: &str, text: String) {
        self.overlay = Some(Overlay::Output(overlay::OutputView::report(title, text)));
    }

    fn open_transcript_entry(&mut self, index: usize) {
        if let Some(receipt) = self.transcript.task_receipt_at(index) {
            self.open_task_receipt(Some(receipt.id));
        } else if let Some(card) = self.transcript.tool_at(index) {
            let label = transcript::tool_label(&card.name);
            let title = format!("{label} {}", card.summary);
            if let Some(diff) = &card.diff {
                self.overlay = Some(Overlay::Diff(overlay::DiffView::new(title, diff.clone())));
            } else {
                self.open_tool_output(title, card.output.clone());
            }
        }
    }

    fn open_task_diff(&mut self, epoch: Option<u64>) {
        let Some(receipt) = self.transcript.task_receipt_for_epoch(epoch) else {
            self.push_notice(Level::Info, "No recorded task changes to review here");
            return;
        };
        let changes = receipt
            .changes
            .as_ref()
            .expect("receipt has recorded changes");
        let mut diff = String::new();
        for file in &changes.files {
            let shown = file.path.strip_prefix(&self.cwd).unwrap_or(&file.path);
            diff.push_str(&format!("  {}\n", shown.display()));
        }
        for file in &changes.files {
            diff.push('\n');
            diff.push_str(&file.unified_diff());
            if !diff.ends_with('\n') {
                diff.push('\n');
            }
        }
        let allow_undo = !self.busy && self.transcript.can_undo_task_result(changes.epoch);
        self.overlay = Some(Overlay::Diff(overlay::DiffView::for_task(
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

    fn reading_position(&self, entry: usize, offset: usize) -> ReadingPosition {
        ReadingPosition {
            entry,
            offset,
            entries: self.transcript.entries_len(),
            appended: self.transcript.appended(),
            stream_bytes: self.transcript.streaming().len(),
        }
    }

    /// Scroll up `n` rows. The anchor moves with the content, so only entries
    /// that are scrolled through are ever measured or rendered.
    fn scroll_up(&self, n: usize) {
        if n == 0 {
            return;
        }
        self.new_lines.set(0);
        let width = self.body_width.get().max(20);
        let height = self.body_area.get().height as usize;
        if height == 0 {
            self.scroll.set(self.scroll.get().saturating_add(n));
            return;
        }
        let anchor = match self.reading.get() {
            Some(pos) => self.transcript.shift_anchor(
                self.theme,
                width,
                (pos.entry, pos.offset),
                -(n as isize),
            ),
            None if self.scroll.get() == 0 => Some(self.transcript.anchor_from_bottom(
                self.theme,
                width,
                height.saturating_add(n),
            )),
            None => Some(self.transcript.anchor_from_bottom(
                self.theme,
                width,
                self.scroll.get().saturating_add(height + n),
            )),
        };
        if let Some((entry, offset)) = anchor {
            let rows = self.transcript.entry_rows(self.theme, width, entry).max(1);
            self.reading
                .set(Some(self.reading_position(entry, offset.min(rows - 1))));
            self.scroll.set(self.scroll.get().saturating_add(n));
        }
    }

    fn scroll_down(&self, n: usize) {
        if n == 0 {
            return;
        }
        let width = self.body_width.get().max(20);
        let height = self.body_area.get().height as usize;
        if height == 0 {
            self.scroll.set(self.scroll.get().saturating_sub(n));
            return;
        }
        let anchor = match self.reading.get() {
            Some(pos) => Some((pos.entry, pos.offset)),
            None if self.scroll.get() > 0 => Some(self.transcript.anchor_from_bottom(
                self.theme,
                width,
                self.scroll.get().saturating_add(height),
            )),
            None => None,
        };
        let Some((entry, offset)) = anchor else {
            return;
        };
        match self
            .transcript
            .shift_anchor(self.theme, width, (entry, offset), n as isize)
        {
            Some((entry, offset)) => {
                let rows = self.transcript.entry_rows(self.theme, width, entry).max(1);
                self.reading
                    .set(Some(self.reading_position(entry, offset.min(rows - 1))));
                self.scroll.set(self.scroll.get().saturating_sub(n));
            }
            None => self.scroll_to_bottom(),
        }
    }

    fn scroll_to_bottom(&self) {
        self.scroll.set(0);
        self.new_lines.set(0);
        self.reading.set(None);
    }

    fn scroll_to_top(&self) {
        self.scroll.set(usize::MAX);
        self.reading
            .set((self.transcript.entries_len() > 0).then(|| self.reading_position(0, 0)));
    }

    /// Remember a completed search so `F3` / `Shift+F3` can walk it again.
    fn remember_search(&self, hits: Vec<SearchHit>, pos: usize) {
        self.search_pos.set(pos);
        *self.search_hits.borrow_mut() = hits;
    }

    /// Entry of the next (`delta > 0`) or previous hit, wrapping around.
    fn step_search(&self, delta: isize) -> Option<usize> {
        let hits = self.search_hits.borrow();
        if hits.is_empty() {
            return None;
        }
        let len = hits.len() as isize;
        let cur = (self.search_pos.get().min(hits.len() - 1)) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        self.search_pos.set(next);
        Some(hits[next].entry)
    }

    /// Put the viewport at the top of one transcript entry (search jump).
    fn scroll_to_entry(&self, entry: usize) {
        let entries = self.transcript.entries_len();
        if entries == 0 {
            return;
        }
        let entry = entry.min(entries - 1);
        let width = self.body_width.get().max(20);
        self.reading.set(Some(self.reading_position(entry, 0)));
        self.scroll.set(
            self.transcript
                .rows_above_estimate(self.theme, width, entry)
                .max(1),
        );
    }

    /// Completion rows for the inline `/` dropdown.
    fn command_hints(&self) -> Vec<(String, String)> {
        if let Some(menu) = self.argument_menu() {
            return menu
                .choices
                .iter()
                .map(|value| (value.clone(), String::new()))
                .collect();
        }
        match super::console::pending_command(&self.input.text) {
            Some(token) => super::console::command_rows_with(token, &self.customs),
            None => Vec::new(),
        }
    }

    fn click_command_hint(&mut self, position: Position) -> bool {
        let Some(hit) = self
            .command_hit
            .get()
            .filter(|hit| hit.area.contains(position))
        else {
            return false;
        };
        if hit.list.contains(position) {
            let index = hit.first + usize::from(position.y - hit.list.y);
            let hints = self.command_hints();
            if let Some((row, _)) = hints.get(index) {
                self.fill_command(row);
            }
        }
        true
    }

    fn fill_command(&mut self, row: &str) {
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

    /// TAB in command position: complete a unique prefix, extend a shared
    /// prefix, or move through the ambiguous candidates.
    fn complete_command_input(&mut self) -> bool {
        if super::console::pending_command(&self.input.text).is_none() {
            return false;
        }
        let hints = self.command_hints();
        if hints.len() == 1 {
            self.fill_command(&hints[0].0);
        } else if let Some(done) =
            super::console::command_completion_with(&self.input.text, &self.customs)
        {
            self.input.set_text(done);
        } else if hints.len() > 1 {
            self.move_command_sel(1);
        }
        true
    }

    fn selected_suggestion(&self) -> Option<String> {
        if let Some(menu) = self.argument_menu() {
            return menu.choices.get(self.cmd_sel.get()).cloned();
        }
        let token = super::console::pending_command(&self.input.text)?;
        let rows = self.command_hints();
        let index = self.cmd_sel.get().min(rows.len().saturating_sub(1));
        let row = &rows.get(index)?.0;
        (row.split_whitespace().next()? != token).then(|| row.clone())
    }

    fn accept_suggestion(&mut self) -> bool {
        let Some(row) = self.selected_suggestion() else {
            return false;
        };
        self.fill_command(&row);
        true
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
        let comp = super::console::arg_completions(cfg, &line, provider, model)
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
        let offset = (position.y - hit.area.y) as usize;
        if offset >= hit.shown {
            return false;
        }
        let idx = hit.start + offset;
        match ov {
            Overlay::Palette(p) => p.cursor = idx,
            Overlay::Picker(p) => p.click(idx),
            Overlay::Sessions(s) => s.select(idx),
            Overlay::Queue(panel) => panel.select(idx),
            Overlay::Search(s) => s.cursor = idx,
            Overlay::Changeset(c) => {
                c.cursor = idx;
                c.scroll = 0;
            }
            Overlay::Settings(panel) => panel.select(idx),
            Overlay::Receipt(panel) => panel.cursor = idx,
            Overlay::Help(_) | Overlay::Diff(_) | Overlay::Output(_) => return false,
        }
        true
    }

    /// Mouse wheel while a modal is open: lists move their cursor, the long
    /// viewers scroll. The transcript behind the overlay stays put.
    fn overlay_scroll(&mut self, delta: isize, body_height: u16, position: Position) {
        let Some(ov) = self.overlay.as_mut() else {
            return;
        };
        match ov {
            Overlay::Palette(p) => p.move_cursor(delta),
            Overlay::Queue(panel) => panel.step(delta, self.queued.len()),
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
                c.move_cursor(delta);
            }
            Overlay::Help(help) => help.scroll_by(delta * 3),
            Overlay::Diff(d) => d.scroll_by(delta * 3, body_height as usize),
            Overlay::Output(view) => view.scroll_rows(delta * 3),
            Overlay::Settings(panel) => panel.move_cursor(delta),
            Overlay::Receipt(panel) => {
                if let Some(receipt) = self.transcript.task_receipt(panel.id) {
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

/// Clip to `n` characters (not columns) with an ellipsis.
fn clip(text: &str, n: usize) -> String {
    let n = n.max(4);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > n.saturating_sub(1) {
            out.push('…');
            return out;
        }
        out.push(ch);
        used += w;
    }
    out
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
