//! The agent engine: the loop that makes an LLM an agent.
//!
//! Per user task:
//!
//! ```text
//! loop (≤ max_rounds):
//!     response = provider.complete_stream(history + tool_catalog)   // text streams out
//!     no tool calls  → final answer, done
//!     tool calls     → execute each, append results to history, loop
//! ```
//!
//! Every tool result — including failures — goes back as a tool message, so
//! the model can self-correct on its next round instead of the loop dying.
//! Rounds are capped to guarantee termination.

pub mod console;
pub mod context;
pub mod custom;
pub mod hooks;
pub mod instructions;
pub(crate) mod memory;
pub(crate) mod monitor;
pub mod session;
pub mod skills;
pub mod tui;

mod archive;
mod attachments;
mod budget;
mod compaction;
pub use budget::ContextBudget;
pub use compaction::compact_threshold;
pub(crate) mod goal;
pub(crate) mod model_cache;
mod output;
mod setup;
mod steering;
pub(crate) use steering::Steering;
mod task;

pub use attachments::{expand_file_refs, expand_image_refs, file_ref_names, image_media_type};
pub use setup::SubAgentRunnerImpl;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use thiserror::Error;

use crate::llm::{LlmError, Provider, Usage};
use crate::tools::{ToolCtx, ToolRegistry};

pub const DEFAULT_MAX_ROUNDS: u32 = 30;
/// Rough chat-task budget; History trimming estimates 4 chars ≈ 1 token.
pub const DEFAULT_MAX_CONTEXT_TOKENS: u64 = 60_000;
/// Cap on in-one-round concurrent tool executions.
pub const DEFAULT_MAX_PARALLEL: usize = 4;
/// Tool text embedded in `ToolEnd` events. The model still receives the full
/// (output-limit-capped) result; this only bounds what a UI/JSON stream keeps.
pub const MAX_EVENT_OUTPUT: usize = 32_000;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error(transparent)]
    Provider(#[from] LlmError),
    #[error(
        "reached the {0}-round budget without a final answer — narrow the task, or raise agent.max_rounds in config"
    )]
    RoundsExceeded(u32),
    #[error("estimated input of {used} tokens exceeds the {budget} token budget after compaction. Shorten the request or switch models")]
    ContextFull { used: u64, budget: u64 },
    #[error("Compaction paused · use /retry continue to resume without repeating completed tools")]
    CompactionPaused,
    #[error("{0}")]
    Compaction(String),
    #[error("Context overflow · {0}")]
    ContextOverflow(String),
    #[error("incomplete response: {0}")]
    IncompleteOutput(&'static str),
    #[error("delegate retry failed: {0}")]
    DelegateFailed(String),
    #[error("Goal paused · {0}")]
    GoalPaused(String),
    /// Stopped on request (Ctrl+C in the TUI / cancel token). History is kept.
    #[error("task cancelled")]
    Cancelled,
    /// Images were attached but the provider is marked `vision = false`.
    #[error(
        "the provider `{nick}` is configured with vision = false, so {count} image or PDF attachment(s) cannot be sent. Choose a compatible model or start a session without attachments."
    )]
    VisionUnsupported { nick: String, count: usize },
    /// The per-task USD budget was reached between rounds. History is kept,
    /// so raising the budget and asking again resumes where it stopped.
    #[error(
        "task stopped: spent ${spent:.4} of the ${budget:.2} per-task budget (agent.max_usd_per_task)"
    )]
    BudgetExceeded { spent: f64, budget: f64 },
}

/// What the UI wants to know while a task runs.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Wall time for local presentation. Not sent to the model.
    MessageStarted {
        assistant: bool,
        timestamp: u64,
    },
    /// The next provider request has accepted this instruction.
    SteeringDelivered {
        id: u64,
        text: String,
    },
    /// Public presentation data, scoped to the current provider round.
    SummaryStart,
    SummaryDelta {
        text: String,
    },
    SummaryEnd,
    PreparingAgents {
        count: usize,
    },
    SubAgentProgress {
        id: String,
        detail: String,
    },
    SubAgentStarted {
        id: String,
        read_only: bool,
        model: String,
        effort: Option<String>,
    },
    SubAgentDone {
        id: String,
        model: String,
        success: bool,
        usage: Usage,
        cost_usd: Option<f64>,
        latency_ms: u64,
        ttft_ms: Option<u64>,
    },
    ModelFallback {
        from: String,
        to: String,
        reason: String,
        description: String,
        effort: Option<String>,
        context_tokens: u64,
    },
    /// Assistant text fragment, in order.
    TextDelta {
        text: String,
    },
    /// An actual approval prompt, separate from waiting in the dispatch queue.
    ToolApproval {
        id: String,
        waiting: bool,
    },
    /// The scheduler admitted this call after approvals and queuing.
    ToolRunning {
        id: String,
    },
    /// The next request repairs a truncated response without replaying tools.
    RecoveringOutput {
        tools: bool,
        attempt: u32,
    },
    /// Open a queued tool card. `id` matches the wire call id, so parallel
    /// calls never get their cards crossed; `summary` is a one-line digest of
    /// the arguments (path, command, query...).
    ToolStart {
        id: String,
        name: String,
        summary: String,
        /// Untrusted model-supplied purpose for display only.
        #[serde(skip)]
        intent: Option<String>,
        /// For the in-process reader. Do not add raw tool inputs (including
        /// file contents and external service arguments) to JSON event logs.
        #[serde(skip)]
        arguments: serde_json::Value,
    },
    /// The model's plan checklist changed: `(content, status)` pairs, in
    /// order. Emitted after a tool round when `todo_write` ran.
    TodosUpdated {
        items: Vec<(String, String)>,
    },
    /// Tool call finished: error flag, one-line preview, the full (capped)
    /// output for an expanded UI card, an optional unified diff when the tool
    /// rewrote a file, and how long it took.
    ToolEnd {
        id: String,
        name: String,
        is_error: bool,
        /// The in-process UI receives the original streams and local audit.
        /// Keep the existing size-limited JSON event contract unchanged.
        #[serde(skip)]
        command_record: Option<Box<crate::llm::CommandRecord>>,
        preview: String,
        /// Full tool text, capped at [`MAX_EVENT_OUTPUT`] chars.
        output: String,
        /// Unified diff of the file this call rewrote (`write_file`,
        /// `apply_patch`), absent otherwise or when nothing changed.
        diff: Option<String>,
        elapsed_ms: u64,
    },
    /// A project hook ran (post_tool / post_task). Advisory unless it is the
    /// pre_tool gate, which refuses before a call instead.
    Hook {
        event: String,
        command: String,
        ok: bool,
        preview: String,
    },
    /// Auto-compact kicking in between rounds (proactive, at 80% budget).
    AutoCompactStarted,
    /// Post-edit feedback command finished (`agent.feedback_command`).
    Feedback {
        command: String,
        ok: bool,
        preview: String,
    },
    /// Auto-compact finished: `note` describes what happened, `est_tokens`
    /// is the post-compaction context estimate.
    AutoCompactDone {
        note: String,
        est_tokens: u64,
    },
    /// A provider round completed: `round` is 1-based, `usage` is the
    /// running per-task totals. Lets UIs show progress during long runs.
    RoundDone {
        round: u32,
        usage: crate::llm::Usage,
        /// Calibrated whole-prompt estimate: (history + tool catalog) × the
        /// observed estimate/reality ratio.
        est_tokens: u64,
        /// Task cost so far, absent when the model has no price entry.
        #[serde(skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        /// Wall time the round took, retries inside the provider included.
        latency_ms: u64,
        /// Time to the first streamed delta; absent when the round never
        /// produced text (tool-only answer, or a non-streaming path).
        #[serde(skip_serializing_if = "Option::is_none")]
        ttft_ms: Option<u64>,
    },
    /// Review mode: a round staged its writes and the changeset is waiting for
    /// a verdict. `files` are display paths with their `+added/-removed`
    /// counts, so a UI can render the summary without holding the agent.
    ChangesetPending {
        files: Vec<(String, usize, usize)>,
    },
}

/// One plain safety trim, kept so `/context` can answer "what was cut".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct TrimRecord {
    /// Messages dropped by this trim.
    pub dropped_msgs: usize,
    /// User turns among them (a turn is what the model actually forgets).
    pub dropped_turns: usize,
    /// Absolute transcript numbers (1-based over everything ever pushed):
    /// the dropped range and the surviving suffix.
    pub from_msg: usize,
    pub to_msg: usize,
    pub kept_from: usize,
    pub kept_to: usize,
    pub before_tokens: u64,
    pub after_tokens: u64,
}

/// One compaction attempt: what it replaced, which model summarized, whether
/// the summary was structured, and — on failure — what of the original
/// history survived.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct CompactionRecord {
    /// Model that produced (or failed to produce) the summary.
    pub model: String,
    /// Messages that were supposed to be replaced by the summary.
    pub planned_msgs: usize,
    /// Absolute range of those messages.
    pub planned_from: usize,
    pub planned_to: usize,
    /// Whether the summary carried the fixed `FILES:` shape.
    pub structured: bool,
    pub summary_chars: usize,
    /// Surviving absolute range after the attempt and any safety trim.
    pub kept_from: usize,
    pub kept_to: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// Summarizer failure text; `None` on success.
    pub error: Option<String>,
}

/// Session-lifetime context accounting behind `/context`: how often plain
/// trimming or compaction ran, what the last of each did, and how many
/// summarizer failures happened.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct ContextStats {
    pub trims: u32,
    pub dropped_turns: u64,
    pub compactions: u32,
    pub released: u64,
    pub last_method: Option<String>,
    pub last_note: Option<String>,
    pub summarizer_failures: u32,
    pub last_trim: Option<TrimRecord>,
    pub last_compaction: Option<CompactionRecord>,
}

pub struct Agent {
    provider: Arc<dyn Provider>,
    fallback_cfg: Option<Arc<crate::config::Config>>,
    registry: ToolRegistry,
    pub history: context::History,
    pub ctx: ToolCtx,
    max_rounds: u32,
    /// Max read tools dispatched concurrently within one round. Results are
    /// re-ordered back to call order so wire ids stay consistent.
    max_parallel_tools: usize,
    max_parallel_agents: usize,
    /// Token usage of the CURRENT task (reset at run_task start).
    usage: Usage,
    delegated_usage: Usage,
    delegated_cost: Option<f64>,
    /// estimate→reality ratio: measured prompt tokens ÷ history estimate at
    /// the last round that reported them. Survives tasks (it is a property
    /// of the model/tokenizer, not of one conversation).
    token_calib: f64,
    /// The prompt size the last round was actually billed, when it said.
    measured_prompt: Option<u64>,
    /// Set by any UI to interrupt a running task; checked between rounds and
    /// while streaming (the in-flight provider response is dropped, the
    /// agent and its history survive).
    cancel: Arc<AtomicBool>,
    steering: Steering,
    goal: Option<goal::Shared>,
    /// Optional post-edit check (`agent.feedback_command`): run after a round
    /// that changed files, its output is fed back to the model.
    feedback: Option<String>,
    /// Provider nickname this agent resolved to (`[providers.<nick>]`).
    nick: String,
    /// Set when the provider has no usable credential: an actionable line the
    /// UI shows at startup and appends to auth-ish provider errors.
    auth_hint: Option<String>,
    /// USD budget for one task (`agent.max_usd_per_task`); `None` = no guard.
    max_usd_per_task: Option<f64>,
    /// Price entry for the active model (`[usage.prices]`), if configured.
    /// Absent = the UI shows tokens and never invents money.
    price: Option<crate::config::PriceCfg>,
    /// USD spent by the CURRENT task (0 when the model has no price entry).
    cost_usd: f64,
    /// Whether `cost_usd` means anything (a priced round happened).
    priced: bool,
    /// `[providers.<nick>] vision`: `Some(false)` refuses images before the
    /// request; `None` lets the provider decide.
    vision: Option<bool>,
    // Only configured agents opt into the personal store. Never serialize this into history.
    preferences: Option<memory::Turn>,
    /// Project instruction files loaded for this session (`/instructions`).
    instructions: instructions::Instructions,
    /// Skills found on disk (`/skills`, and the `use_skill` tool behind them).
    skills: Arc<Vec<skills::Skill>>,
    /// `[[hooks]]` from config: pre_tool can refuse, the rest are advisory.
    hooks: hooks::Hooks,
    /// Where [`Agent::max_context_tokens`] came from (model entry, `[agent]`,
    /// or the built-in default) — `/context` must not imply one implicit
    /// budget serves every model.
    context_budget: ContextBudget,
    compaction_settings: crate::config::compaction::Settings,
    last_compaction_attempt: Option<u64>,
    prepared_compaction: Option<compaction::PreparedCompaction>,
    archive_id: Option<String>,
    /// Discovery can finish while a tool round owns the agent.
    capability_updates: Option<tokio::sync::watch::Receiver<Arc<crate::config::Config>>>,
    /// Provider switches used by the CURRENT task: fallback happens at most
    /// once per task, so a task cannot ping-pong between endpoints.
    fallback_switches: u32,
    /// Trim/compaction bookkeeping for `/context`.
    context_stats: ContextStats,
}

impl Agent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: Arc<dyn Provider>,
        registry: ToolRegistry,
        ctx: ToolCtx,
        system: Option<String>,
        max_rounds: u32,
        max_context_tokens: u64,
    ) -> Self {
        Self::with_parallel(
            provider,
            registry,
            ctx,
            system,
            max_rounds,
            max_context_tokens,
            4,
        )
    }

    /// Variants that want explicit control over per-round parallelism.
    #[allow(clippy::too_many_arguments)]
    pub fn with_parallel(
        provider: Arc<dyn Provider>,
        registry: ToolRegistry,
        ctx: ToolCtx,
        system: Option<String>,
        max_rounds: u32,
        max_context_tokens: u64,
        max_parallel_tools: usize,
    ) -> Self {
        Self {
            provider,
            fallback_cfg: None,
            registry,
            history: context::History::new(system),
            ctx,
            max_rounds: max_rounds.max(1),
            max_parallel_tools: max_parallel_tools.max(1),
            max_parallel_agents: DEFAULT_MAX_PARALLEL,
            usage: Usage::default(),
            delegated_usage: Usage::default(),
            delegated_cost: None,
            token_calib: 1.0,
            measured_prompt: None,
            cancel: Arc::new(AtomicBool::new(false)),
            steering: Steering::default(),
            goal: None,
            feedback: None,
            nick: String::new(),
            auth_hint: None,
            max_usd_per_task: None,
            price: None,
            cost_usd: 0.0,
            priced: false,
            vision: None,
            preferences: None,
            instructions: instructions::Instructions::default(),
            skills: Arc::new(Vec::new()),
            hooks: hooks::Hooks::default(),
            // direct constructors pass the budget explicitly; the CLI/config
            // paths overwrite this with the real provenance
            context_budget: ContextBudget::fixed(max_context_tokens),
            compaction_settings: Default::default(),
            last_compaction_attempt: None,
            prepared_compaction: None,
            archive_id: None,
            capability_updates: None,
            fallback_switches: 0,
            context_stats: ContextStats::default(),
        }
    }

    /// Provider nickname this agent resolved to.
    pub fn nick(&self) -> &str {
        &self.nick
    }

    /// Actionable key hint when the provider has no usable credential
    /// (env var and local store both empty).
    pub fn auth_hint(&self) -> Option<&str> {
        self.auth_hint.as_deref()
    }

    /// Error text for the UI: provider failures that look like a missing or
    /// rejected key gain the exact command that fixes them.
    pub fn error_text(&self, e: &AgentError) -> String {
        let base = e.to_string();
        let authish = matches!(e, AgentError::Provider(_))
            && ["authentication", "API key", "401", "authorization"]
                .iter()
                .any(|needle| base.contains(needle));
        match (&self.auth_hint, authish) {
            (Some(hint), true) => format!("{base}\n→ {hint}"),
            _ => base,
        }
    }

    pub fn provider(&self) -> &Arc<dyn Provider> {
        &self.provider
    }

    /// Project instruction files that shaped this session's system prompt.
    pub fn instructions(&self) -> &instructions::Instructions {
        &self.instructions
    }

    /// Skills discovered for this session (the catalog behind `use_skill`).
    pub fn skills(&self) -> &[skills::Skill] {
        &self.skills
    }

    /// Configured hooks (`/hooks` shows them).
    pub fn hooks(&self) -> &hooks::Hooks {
        &self.hooks
    }

    pub fn max_rounds(&self) -> u32 {
        self.max_rounds
    }

    /// Provenance of the context budget: `models."<model>".context_tokens`,
    /// `agent.max_context_tokens`, or the built-in default.
    pub fn context_budget_source(&self) -> &str {
        &self.context_budget.source
    }

    pub fn context_budget(&self) -> &ContextBudget {
        &self.context_budget
    }

    pub fn compaction_policy(&self) -> crate::config::compaction::Resolved {
        self.compaction_settings.resolve(
            &format!("{}/{}", self.nick, self.provider_model()),
            self.max_context_tokens(),
        )
    }

    /// Trim/compaction accounting (the ledger `/context` prints).
    pub(crate) fn context_stats(&self) -> &ContextStats {
        &self.context_stats
    }

    /// Forget the trim/compaction ledger. Session restore swaps in a fresh
    /// `History`; the previous conversation's accounting must not carry over
    /// even if the most recent summarizer failed before dropping any messages.
    pub(crate) fn reset_context_ledger(&mut self) {
        self.context_stats = ContextStats::default();
        self.last_compaction_attempt = None;
        self.prepared_compaction = None;
        self.measured_prompt = None;
        self.token_calib = 1.0;
    }

    /// Per-task USD budget, when configured.
    pub fn max_usd_per_task(&self) -> Option<f64> {
        self.max_usd_per_task
    }

    /// Model id the provider was built for (pricing key).
    ///
    /// Asked of the provider rather than recovered from its description:
    /// `"openai-compatible deepseek-chat (...)"` happens to yield the right
    /// word at index 1, but `"ollama model at ..."` yielded `"model"` and
    /// `"mock (scripted, ...)"` yielded `"(scripted,"` — a pricing lookup
    /// that silently misses is worse than one that fails.
    pub fn provider_model(&self) -> String {
        self.provider.model_hint()
    }

    /// USD spent by the current task, when the model has a price entry.
    pub fn cost_usd(&self) -> Option<f64> {
        (self.priced || self.delegated_cost.is_some())
            .then(|| self.cost_usd + self.delegated_cost.unwrap_or_default())
    }

    /// Replace the price entry (a rebuilt agent keeps its own model).
    pub fn set_price(&mut self, price: Option<crate::config::PriceCfg>) {
        self.price = price;
        self.cost_usd = 0.0;
        self.priced = false;
    }

    /// Token usage of the current ([`Agent::run_task`]) task.
    pub fn usage(&self) -> Usage {
        let mut usage = self.usage.clone();
        usage.add(&self.delegated_usage);
        usage
    }

    pub fn registry(&self) -> &ToolRegistry {
        &self.registry
    }

    /// Drop the conversation but keep the system prompt.
    pub fn reset(&mut self) {
        self.history.reset_msgs();
        // the ledger describes the dropped conversation, so it starts over too
        self.reset_context_ledger();
    }
}

#[cfg(test)]
mod tests;
