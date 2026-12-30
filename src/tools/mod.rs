//! Tool system: the capability surface the model can act through.
//!
//! A [`Tool`] is a named capability with a JSON-Schema description; the model
//! emits calls by name + arguments, and [`ToolRegistry::execute`] runs the
//! matching implementation. Everything a tool reports — including failures —
//! flows back to the model as text (`is_error` marks failures), so the model
//! can adapt instead of the loop aborting.

pub mod checkpoint;
pub mod fetch;
pub mod file;
pub mod glob;
pub mod jobs;
pub mod patch;
pub mod pdf;
pub(crate) mod question;
pub mod search;
pub mod shell;
pub mod skill;
pub mod subagent;
pub mod todo;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;

use crate::llm::{ToolCall, ToolSpec};

/// Failure value returned by a tool implementation. Errors never abort the
/// agent loop; they become an error tool-result the model can react to.
#[derive(Debug, Error)]
#[error("{0}")]
pub struct ToolError(pub String);

impl ToolError {
    pub fn new(err: impl Into<String>) -> Self {
        Self(err.into())
    }
}

impl From<std::io::Error> for ToolError {
    fn from(e: std::io::Error) -> Self {
        ToolError::new(e.to_string())
    }
}

/// What an executed tool produces: text for the model + the error flag.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    pub text: String,
    pub is_error: bool,
    pub attachments: Vec<crate::llm::ImagePart>,
    pub command_record: Option<Box<crate::llm::CommandRecord>>,
}

impl ToolOutcome {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
            attachments: Vec::new(),
            command_record: None,
        }
    }
    pub fn err(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
            attachments: Vec::new(),
            command_record: None,
        }
    }
    pub fn first_line_preview(&self, cap: usize) -> String {
        let mut s: String = self.text.lines().next().unwrap_or("").to_string();
        if s.chars().count() > cap {
            s = s.chars().take(cap).collect();
            s.push_str("...");
        }
        s
    }
}

/// Execution context handed to every tool run; implemented from config.
#[derive(Clone)]
pub struct ToolCtx {
    /// Working directory the user launched kazi from.
    pub cwd: std::path::PathBuf,
    /// If set, file tools (list/read/write/patch/search) may not touch paths
    /// outside this directory, and `run_command` may not run from a cwd
    /// outside it.
    pub sandbox_root: Option<std::path::PathBuf>,
    pub timeout: Duration,
    /// Max characters of tool output fed back to the model.
    pub output_limit: usize,
    /// `run_command` prefixes auto-approved without prompting.
    pub allow_commands: Vec<String>,
    pub approver: Arc<dyn Approver>,
    /// Write-ahead checkpoints for `/undo` (absent in bare library tests).
    pub checkpointing: Option<Arc<checkpoint::Checkpointing>>,
    /// The model's plan checklist (absent in bare library tests).
    pub todos: Option<Arc<todo::TodoList>>,
    /// How much the agent may do without asking (default: `Edit`).
    pub permission: Permission,
    /// Factory for the `delegate` tool's sub-agents (`None` = tool refuses).
    pub subagent: Option<Arc<dyn subagent::SubAgentRunner>>,
    /// Review mode staging area (`review` permission): write tools park their
    /// planned change here instead of touching the disk, and the UI turns the
    /// batch into a changeset the user accepts file by file. `None` outside
    /// review mode.
    pub staged: Option<Arc<checkpoint::Staging>>,
    /// Who decides on a staged changeset (review mode only).
    pub reviewer: Option<Arc<dyn Reviewer>>,
    /// Background jobs of this session (shared across clones, killed when the
    /// last reference drops). `None` in bare library tests.
    pub jobs: Option<Arc<jobs::JobTable>>,
}

impl ToolCtx {
    /// A child context that may act with a DIFFERENT permission mode without
    /// touching this one. `ToolCtx` is `Clone`, but `permission` is a shared
    /// cell: cloning and calling `set` on the copy used to rewrite the
    /// parent session's mode too (a read-only `delegate` sub-task silently
    /// turned the whole session read-only). Every derived context therefore
    /// gets a fresh cell.
    pub fn derive(&self, mode: PermissionMode) -> ToolCtx {
        let mut ctx = self.clone();
        ctx.permission = Permission::new(mode);
        ctx
    }

    /// Whether writes should be staged for review instead of applied.
    pub fn reviewing(&self) -> bool {
        self.permission.get() == PermissionMode::Review && self.staged.is_some()
    }
}

/// How much the agent may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PermissionMode {
    /// Inspection only: write tools and `run_command` refuse outright.
    ReadOnly,
    /// Writes are staged as a changeset and only land when the user accepts
    /// them (file by file); commands are still approval-gated like `Edit`.
    Review,
    /// Propose, don't edit: write tools and `run_command` refuse with a hint
    /// to plan instead — the model gathers context, builds a `todo_write`
    /// checklist, and the user switches one key back to `Edit` to let the
    /// work land. Read tools and `todo_write` keep working.
    Plan,
    /// Default: writes run, `run_command` is approval-gated.
    Edit,
    /// Everything runs unattended (`--yolo`).
    Yolo,
}

impl PermissionMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read" | "readonly" | "read-only" => Some(Self::ReadOnly),
            "review" | "stage" => Some(Self::Review),
            "plan" => Some(Self::Plan),
            "edit" | "default" => Some(Self::Edit),
            "yolo" | "auto" => Some(Self::Yolo),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Review => "review",
            Self::Plan => "plan",
            Self::Edit => "edit",
            Self::Yolo => "yolo",
        }
    }

    /// Every mode, in cycle order. `Plan` sits immediately before `Edit`.
    pub const ALL: [PermissionMode; 5] = [
        Self::Plan,
        Self::Edit,
        Self::Review,
        Self::ReadOnly,
        Self::Yolo,
    ];

    /// Next mode in the permission cycle.
    pub fn cycle(&self) -> Self {
        match self {
            Self::Plan => Self::Edit,
            Self::Edit => Self::Review,
            Self::Review => Self::ReadOnly,
            Self::ReadOnly => Self::Yolo,
            Self::Yolo => Self::Plan,
        }
    }

    /// Writes are allowed at all (review stages them instead of refusing;
    /// plan refuses and asks for a proposal).
    pub fn writes_allowed(&self) -> bool {
        !matches!(self, Self::ReadOnly | Self::Plan)
    }
}

mod policy;
pub use policy::Permission;

impl ToolCtx {
    /// Refusal text for write tools under a no-write mode, or `None` when the
    /// write may proceed (`Review` passes here — staging parks it instead).
    /// Plan mode tells the model what to do instead of a flat no, so the
    /// refusal becomes guidance rather than a dead end.
    pub fn write_refusal(&self, tool: &str) -> Option<ToolError> {
        match self.permission.get() {
            PermissionMode::Plan => Some(ToolError::new(format!(
                "plan mode is on: {tool} refused — propose, don't edit. Present the change you \
                 would make (paths, approach) and build the plan with todo_write; the user \
                 reviews it and switches to edit mode to let the work land"
            ))),
            PermissionMode::ReadOnly => Some(ToolError::new(format!(
                "{tool} is blocked in read-only permission mode (Ctrl+P or /permission to change)"
            ))),
            _ => None,
        }
    }
}

/// One approval answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Run it this once.
    Allow,
    /// Remember only the exact foreground/background command and directory.
    AllowSession,
    AllowTask,
    Revise(String),
    BlockTask,
    /// Refuse; the model gets an error tool-result. A typed reason travels with
    /// it as a constraint.
    Deny(Option<String>),
}

/// Stable key used for session-scoped approval memory: the WHOLE approval
/// summary (command + cwd). Keep spaces within arguments intact. Keying on the first token
/// made "always" a per-binary yolo — approving `git log` silently cleared
/// `git push --force` for the rest of the session too.
pub fn approval_key(summary: &str) -> String {
    summary.trim().to_owned()
}

/// Interactive gate for potentially-impactful actions (`run_command`).
/// Implementations: terminal prompt (`kazi run`), TUI prompt over a channel,
/// always-allow (`--yolo`), always-deny (library default), tests.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn decide(&self, tool: &str, summary: &str) -> Decision;

    /// A structured preview allows interactive clients to separate arbitrary
    /// command text from trusted scope and directory fields. Legacy approvers
    /// continue to receive the original summary, unchanged.
    async fn decide_command(&self, summary: &str, _command: shell::CommandApproval) -> Decision {
        self.decide("run_command", summary).await
    }

    /// Who is asking. Interactive approvers use this to label a prompt that
    /// came from a nested agent (`delegate` sub-task) instead of the user's
    /// own task, so two prompts are never indistinguishable.
    fn origin(&self) -> Option<String> {
        None
    }

    /// A copy of this approver that reports `label` as its origin. Returns
    /// `None` for approvers that cannot carry a label (they fall back to
    /// sharing themselves). The sub-agent runner uses it; nothing else needs
    /// to implement it.
    fn scoped(&self, _label: &str) -> Option<Arc<dyn Approver>> {
        None
    }
}

/// One file's verdict in a review-mode changeset.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReviewedFile {
    pub path: std::path::PathBuf,
    /// The user accepted this file's staged content.
    pub accepted: bool,
    pub feedback: Option<String>,
    /// Empty means whole-file review.
    pub hunks: Vec<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewIntent {
    #[default]
    Decide,
    Revise,
    Block,
    Reread,
}

/// The whole changeset's verdict. `note` is shown to the model for the files
/// it may not write, so a rejection is guidance rather than a dead end.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReviewOutcome {
    pub intent: ReviewIntent,
    pub files: Vec<ReviewedFile>,
    pub note: Option<String>,
}

impl ReviewOutcome {
    /// Nothing is written (the engine answers the task with a rejection note).
    pub fn reject_all(changes: &[checkpoint::StagedChange], note: impl Into<String>) -> Self {
        Self {
            files: changes
                .iter()
                .map(|c| ReviewedFile {
                    path: c.path.clone(),
                    accepted: false,
                    ..Default::default()
                })
                .collect(),
            note: Some(note.into()),
            ..Default::default()
        }
    }

    pub fn accept_all(changes: &[checkpoint::StagedChange]) -> Self {
        Self {
            files: changes
                .iter()
                .map(|c| ReviewedFile {
                    path: c.path.clone(),
                    accepted: true,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    pub fn blocked(&self) -> bool {
        self.intent == ReviewIntent::Block
    }
    pub fn revising(&self) -> bool {
        self.intent == ReviewIntent::Revise
    }

    pub fn report(
        &self,
        change: &checkpoint::StagedChange,
        cwd: &std::path::Path,
        result: Result<(), String>,
    ) -> String {
        let path = change.display_path(cwd);
        let file = self.files.iter().find(|f| f.path == change.path);
        match result {
            Ok(()) => {
                let verb = match change.tool.as_str() {
                    "move_file" => "moved",
                    "delete_file" => "deleted",
                    _ => "written",
                };
                let mut message = format!("reviewed + {verb}: {path}");
                if let Some(f) = file.filter(|f| f.hunks.contains(&false)) {
                    let count = f.hunks.iter().filter(|&&b| b).count();
                    message.push_str(&format!(" — partially applied, {count} of {} hunks. Keep the rejected hunks unchanged.",f.hunks.len()));
                }
                message
            }
            Err(e) => {
                let why = match self.intent {
                    ReviewIntent::Block => {
                        "User prohibited further changes and commands for this task."
                    }
                    ReviewIntent::Revise => {
                        "User requested a revised proposal. Present it for fresh approval."
                    }
                    _ if !self.is_accepted(&change.path) => {
                        "Do not retry this operation without a new user request."
                    }
                    _ => "Recheck the current file before proposing further changes.",
                };
                let mut text = format!("NOT written: {path} — {e}. {why}");
                for note in [
                    self.note.as_deref(),
                    file.and_then(|f| f.feedback.as_deref()),
                ]
                .into_iter()
                .flatten()
                {
                    text.push_str("\nUser feedback: ");
                    text.push_str(note);
                }
                text
            }
        }
    }

    pub fn is_accepted(&self, path: &std::path::Path) -> bool {
        self.files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.accepted)
            .unwrap_or(false)
    }
}

/// Review-mode gate: turns a staged changeset into a per-file verdict.
/// Implementations: the TUI changeset overlay, always-accept (library default,
/// and `--yolo`), tests.
#[async_trait]
pub trait Reviewer: Send + Sync {
    async fn review(
        &self,
        cwd: &std::path::Path,
        changes: &[checkpoint::StagedChange],
    ) -> ReviewOutcome;

    /// Interactive reviewers can show a changed base and obtain a fresh verdict.
    /// Non-interactive implementations retain the original snapshot.
    async fn review_current(
        &self,
        cwd: &std::path::Path,
        changes: &mut [checkpoint::StagedChange],
    ) -> ReviewOutcome {
        self.review(cwd, changes).await
    }
}

/// Accepts every staged change (library default; review mode is then a no-op
/// staging pass, which keeps embedders working without a prompt).
pub struct AutoReviewer;

#[async_trait]
impl Reviewer for AutoReviewer {
    async fn review(
        &self,
        _cwd: &std::path::Path,
        changes: &[checkpoint::StagedChange],
    ) -> ReviewOutcome {
        ReviewOutcome::accept_all(changes)
    }
}

/// Write a reviewed changeset to disk. `accepted` paths are checkpointed (so
/// `/undo` still covers them) and written; rejected paths never touch the
/// disk. Returns one result per staged change, in order.
pub fn apply_reviewed(
    changes: &[checkpoint::StagedChange],
    outcome: &ReviewOutcome,
    checkpointing: Option<&checkpoint::Checkpointing>,
) -> Vec<Result<(), String>> {
    // Reserve all destinations and move sources before checking any base.
    let reservation = checkpoint::shared::Reservation::take(
        changes
            .iter()
            .filter(|c| outcome.is_accepted(&c.path))
            .flat_map(|c| c.paths()),
    );
    let conflict = reservation.as_ref().err().cloned().or_else(|| {
        changes
            .iter()
            .filter(|c| outcome.is_accepted(&c.path))
            .find_map(|change| change.verify_base().err())
    });
    changes
        .iter()
        .map(|change| {
            if outcome.intent != ReviewIntent::Decide || !outcome.is_accepted(&change.path) {
                return Err("rejected by the user".to_string());
            }
            if let Some(reason) = &conflict {
                return Err(format!("review stopped before writing any files: {reason}"));
            }
            let selection = outcome
                .files
                .iter()
                .find(|f| f.path == change.path)
                .expect("selected file");
            change.apply(checkpointing, &selection.hunks)?;
            if let Some(cp) = checkpointing {
                for path in change.paths() {
                    cp.remember_write(path);
                }
            }
            Ok(())
        })
        .collect()
}

/// Always allows. Only used with the explicit `--yolo` flag.
pub struct AutoApprover;

#[async_trait]
impl Approver for AutoApprover {
    async fn decide(&self, _tool: &str, _summary: &str) -> Decision {
        Decision::Allow
    }
}

/// Always denies (documented safe default for library use).
pub struct DenyApprover;

#[async_trait]
impl Approver for DenyApprover {
    async fn decide(&self, _tool: &str, _summary: &str) -> Decision {
        Decision::Deny(None)
    }
}

/// Standard [`ToolCtx`] derived from the `[tools]` config section, the launch
/// directory, an approver supplied by the caller (CLI injects the terminal
/// prompt or `AutoApprover` with `--yolo`), and the startup permission mode.
pub fn tool_ctx(
    cfg: &crate::config::ToolsCfg,
    cwd: &std::path::Path,
    approver: std::sync::Arc<dyn Approver>,
    mode: PermissionMode,
) -> ToolCtx {
    ToolCtx {
        cwd: cwd.to_path_buf(),
        sandbox_root: cfg.sandbox_root.as_ref().map(|s| {
            let p = std::path::PathBuf::from(s);
            if p.is_absolute() {
                p
            } else {
                cwd.join(p)
            }
        }),
        timeout: Duration::from_secs(cfg.command_timeout_secs.unwrap_or(120)),
        output_limit: cfg.output_limit.unwrap_or(64_000),
        allow_commands: cfg.allow_commands.clone().unwrap_or_default(),
        approver,
        // write-ahead checkpoints live under the platform data dir
        checkpointing: crate::config::state_dir()
            .map(|d| Arc::new(checkpoint::Checkpointing::new(d.join("checkpoints")))),
        todos: Some(Arc::new(todo::TodoList::default())),
        permission: Permission::new(mode),
        subagent: None, // the agent wires its own runner in
        // always present: switching to `review` at runtime (/permission) must
        // start staging without a rebuild. `reviewing()` gates on the mode.
        staged: Some(Arc::new(checkpoint::Staging::new())),
        reviewer: None,
        jobs: Some(jobs::JobTable::new()),
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    /// Exposed tool name (unique per registry). Static for built-ins,
    /// dynamic for MCP-served ones (`mcp_<server>_<name>`).
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// JSON-Schema `{"type":"object","properties":{...},"required":[...]}`.
    /// Kept hand-written (not codegen) so each tool documents its own contract
    /// in one visible place.
    fn parameters(&self) -> Value;
    /// Pre-flight gate: return `Some(summary)` when executing this call needs
    /// explicit approval. The engine asks the [`Approver`] ONCE per call,
    /// serially, before dispatching — so parallel rounds never interleave
    /// prompts, and `run()` can assume it was approved.
    /// `None` = no gate (default).
    fn approval_summary(&self, _args: &Value, _ctx: &ToolCtx) -> Option<String> {
        None
    }
    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError>;
    async fn run_with_attachments(
        &self,
        args: &Value,
        ctx: &ToolCtx,
    ) -> Result<ToolOutcome, ToolError> {
        self.run(args, ctx).await.map(ToolOutcome::ok)
    }
}

/// Fetch a string argument from a tool-call arguments object; models are not
/// always schema-perfect, so callers get a precise error back.
pub fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::new(format!("missing or non-string argument `{key}`")))
}

pub(crate) fn optional_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(crate) fn optional_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(Value::as_u64).map(|v| v as usize)
}

/// Tools whose successful run rewrites a file; the engine snapshots these
/// paths so the UI can show the resulting diff. `todo_write` and friends never
/// touch the filesystem.
pub fn is_edit_tool(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "apply_patch" | "delete_file" | "move_file"
    )
}

/// The path an edit tool is about to write, if it names one.
pub fn edited_path(call: &ToolCall) -> Option<&str> {
    match call.name.as_str() {
        "write_file" | "apply_patch" | "delete_file" => {
            call.arguments.get("path").and_then(Value::as_str)
        }
        // the engine diffs the destination; the source is a second path the
        // checkpoint already covers
        "move_file" => call.arguments.get("to").and_then(Value::as_str),
        _ => None,
    }
}

/// Only Kazi's own tool contracts reserve this display field. In particular,
/// an MCP tool can already have a business argument named "intent".
fn accepts_call_intent(name: &str) -> bool {
    is_edit_tool(name)
        || matches!(
            name,
            "read_file"
                | "list_dir"
                | "glob"
                | "search_files"
                | "run_command"
                | "job_output"
                | "job_kill"
                | "fetch_url"
                | "todo_write"
                | "delegate"
                | "use_skill"
        )
}

/// A short display label, never an executable argument or a status. Reject
/// formatting controls that could reorder or overwrite the actual command.
pub(crate) fn call_intent(call: &ToolCall) -> Option<String> {
    if !accepts_call_intent(&call.name) {
        return None;
    }
    let label = |key| {
        let line = optional_str(&call.arguments, key)?
            .trim()
            .lines()
            .next()?
            .trim();
        if line.is_empty()
            || line.chars().any(|c| {
                c.is_control()
                    || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            return None;
        }
        Some(clip_line(line, 80))
    };
    // Older command calls already name their purpose for approval. Keep that
    // argument untouched, including when both fields are supplied.
    label("intent").or_else(|| {
        if call.name == "run_command" {
            label("purpose")
        } else {
            None
        }
    })
}

pub(crate) fn strip_call_intent(call: &mut ToolCall) {
    if accepts_call_intent(&call.name) {
        if let Some(args) = call.arguments.as_object_mut() {
            args.remove("intent");
        }
    }
}

/// Reconstruct the same inputs as the live tool event from a saved call.
pub(crate) fn call_arguments(call: &ToolCall) -> Value {
    let mut copy = call.clone();
    strip_call_intent(&mut copy);
    copy.arguments
}

/// Compact one-line human summary of a tool call's arguments, shown in the
/// TUI tool card and in `kazi run` streaming output.
pub fn call_summary(call: &ToolCall) -> String {
    let a = &call.arguments;
    let text = |key: &str| a.get(key).and_then(Value::as_str).unwrap_or("");
    match call.name.as_str() {
        "read_file" => {
            let path = text("path");
            match (optional_usize(a, "offset"), optional_usize(a, "limit")) {
                (None, None) => clip_line(path, 80),
                (off, lim) => format!(
                    "{}:{}{}",
                    clip_line(path, 64),
                    off.unwrap_or(1),
                    lim.map(|l| format!("+{l}")).unwrap_or_default()
                ),
            }
        }
        "write_file" => {
            let bytes = text("content").len();
            format!("{} ({bytes}B)", clip_line(text("path"), 64))
        }
        "apply_patch" => {
            let removed = text("find").lines().count();
            let added = text("replace").lines().count();
            format!(
                "{} (−{removed}/+{added} lines)",
                clip_line(text("path"), 64)
            )
        }
        "list_dir" => clip_line(
            if text("path").is_empty() {
                "."
            } else {
                text("path")
            },
            80,
        ),
        "glob" => {
            let path = text("path");
            let pattern = clip_line(text("pattern"), 60);
            if path.is_empty() || path == "." {
                pattern
            } else {
                format!("{pattern} in {}", clip_line(path, 30))
            }
        }
        "search_files" => {
            let pattern = format!("{:?}", clip_line(text("pattern"), 60));
            let root = text("path");
            let glob = text("glob");
            match (root, glob) {
                ("" | ".", "") => pattern,
                ("" | ".", glob) => format!("{pattern} in {}", clip_line(glob, 40)),
                (root, "") => format!("{pattern} in {}", clip_line(root, 40)),
                (root, glob) => format!(
                    "{pattern} in {} ({})",
                    clip_line(root, 30),
                    clip_line(glob, 30)
                ),
            }
        }
        "delete_file" => {
            let dry = a.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            format!(
                "{}{}",
                clip_line(text("path"), 64),
                if dry { " (dry run)" } else { "" }
            )
        }
        "move_file" => format!(
            "{} -> {}",
            clip_line(text("from"), 40),
            clip_line(text("to"), 40)
        ),
        "run_command" => {
            let bg = a
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            format!(
                "{}{}",
                clip_line(&one_line(text("command")), 100),
                if bg { " (background)" } else { "" }
            )
        }
        "job_output" => format!("#{}", a.get("id").and_then(Value::as_u64).unwrap_or(0)),
        "job_kill" => format!("#{}", a.get("id").and_then(Value::as_u64).unwrap_or(0)),
        "fetch_url" => clip_line(text("url"), 100),
        "use_skill" => clip_line(text("name"), 80),
        "goal_check" => {
            if let Some(reason) = a["blocked"].as_str() {
                clip_line(&one_line(reason), 90)
            } else {
                let checks = a["checks"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                match checks {
                    [check] => clip_line(
                        &one_line(check["condition"].as_str().unwrap_or("Verification")),
                        90,
                    ),
                    _ => format!("{} acceptance checks", checks.len()),
                }
            }
        }
        "ask_user" => a["questions"][0]["question"]
            .as_str()
            .map(|question| clip_line(&one_line(question), 100))
            .unwrap_or_else(|| "Clarify requirements".into()),
        "todo_write" => {
            let n = a
                .get("todos")
                .and_then(Value::as_array)
                .map(|v| v.len())
                .unwrap_or(0);
            format!("{n} item(s)")
        }
        "delegate" => {
            let title = text("title").trim();
            clip_line(
                &one_line(if title.is_empty() {
                    text("prompt")
                } else {
                    title
                }),
                80,
            )
        }
        name if name.starts_with("mcp_") => {
            // mcp_<server>_<tool>: the arguments are the server's business
            let args = serde_json::to_string(a).unwrap_or_default();
            clip_line(&args, 80)
        }
        _ => {
            let args = serde_json::to_string(a).unwrap_or_default();
            clip_line(&args, 80)
        }
    }
}

/// First line of a possibly multi-line string, trimmed.
fn one_line(s: &str) -> String {
    s.lines().next().unwrap_or("").trim().to_string()
}

/// Clip to `n` display characters, appending `…` when shortened.
pub(crate) fn clip_line(s: &str, n: usize) -> String {
    let s = s.trim();
    let count = s.chars().count();
    if count <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Registry of built-in tools; names are unique keys into the catalog.
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(mut self, tool: Arc<dyn Tool>) -> Self {
        self.tools.push(tool);
        self
    }

    /// Drop every tool whose name satisfies `stale`, then append `tools`.
    /// A rebuilt catalog (MCP reconnect or refresh) goes through here, so the
    /// same name can never be registered twice.
    pub fn replace_where(
        mut self,
        stale: impl Fn(&str) -> bool,
        tools: Vec<Arc<dyn Tool>>,
    ) -> Self {
        self.tools.retain(|tool| !stale(tool.name()));
        self.tools.extend(tools);
        self
    }

    /// Standard toolset shipped with kazi.
    pub fn builtin() -> Self {
        Self::new()
            .register(Arc::new(todo::TodoWrite))
            .register(Arc::new(subagent::Delegate))
            .register(Arc::new(file::ListDir))
            .register(Arc::new(glob::Glob))
            .register(Arc::new(file::ReadFile))
            .register(Arc::new(search::SearchFiles))
            .register(Arc::new(patch::ApplyPatch))
            .register(Arc::new(file::WriteFile))
            .register(Arc::new(file::DeleteFile))
            .register(Arc::new(file::MoveFile))
            .register(Arc::new(shell::RunCommand))
            .register(Arc::new(fetch::FetchUrl))
            .register(Arc::new(jobs::JobOutput))
            .register(Arc::new(jobs::JobKill))
    }

    /// Built-ins plus `use_skill` for the skills found on disk. Idempotent:
    /// a provider rebuild must not register the tool twice.
    pub fn with_skills(self, skills: std::sync::Arc<Vec<crate::agent::skills::Skill>>) -> Self {
        if skills.is_empty() || self.names().iter().any(|n| n == "use_skill") {
            return self;
        }
        self.register(Arc::new(skill::UseSkill { skills }))
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.iter().map(|t| t.name().to_string()).collect()
    }

    /// Tool catalog as JSON spec list for the current model round.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|t| {
                let mut parameters = t.parameters();
                if accepts_call_intent(t.name()) {
                    if let Some(props) = parameters.get_mut("properties").and_then(Value::as_object_mut) {
                        props.insert("intent".into(), serde_json::json!({
                            "type": "string",
                            "description": "Optional, brief one-line goal for display. No status or results."
                        }));
                    }
                }
                ToolSpec {
                    name: t.name().to_string(),
                    description: t.description().to_string(),
                    parameters,
                }
            })
            .collect()
    }

    /// One-line-per-tool catalog listing (for logs/UI).
    pub fn catalog(&self) -> String {
        self.tools
            .iter()
            .map(|t| format!("{}: {}", t.name(), t.description()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Engine-side pre-flight: `Some(summary)` when this call needs explicit
    /// user approval (see [`Tool::approval_summary`]).
    pub fn approval_summary(&self, call: &ToolCall, ctx: &ToolCtx) -> Option<String> {
        let tool = self.tools.iter().find(|t| t.name() == call.name)?;
        tool.approval_summary(&call.arguments, ctx)
    }

    /// Bind a direct edit to the exact paths and file versions preflighted
    /// for this call. A cancelled future releases its reservation on drop.
    pub(crate) async fn execute_permitted(
        &self,
        call: &ToolCall,
        ctx: &ToolCtx,
        permit: &policy::Permit,
    ) -> ToolOutcome {
        let (Some(edit), Some(cp)) = (&permit.edit, ctx.checkpointing.as_deref()) else {
            return self.execute(call, ctx).await;
        };
        let _reservation = match edit.acquire(cp) {
            Ok(guard) => guard,
            Err(reason) => return ToolOutcome::err(reason),
        };
        let result = self.execute(call, ctx).await;
        if !result.is_error {
            edit.committed(cp);
        }
        result
    }

    /// Execute a model-requested tool call. Infallible at this level — errors
    /// are expressed as error-outcomes so the loop continues.
    pub async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolOutcome {
        let tool = match self.tools.iter().find(|t| t.name() == call.name) {
            Some(t) => t,
            None => {
                return ToolOutcome::err(format!(
                    "unknown tool `{}`; available: {}",
                    call.name,
                    self.names().join(", ")
                ));
            }
        };
        match tool.run_with_attachments(&call.arguments, ctx).await {
            Ok(outcome) => outcome,
            Err(e) => ToolOutcome::err(e.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::ToolCall;
    use serde_json::json;

    #[test]
    fn replacing_a_catalog_never_duplicates_a_name() {
        struct NamedTool(&'static str);

        #[async_trait]
        impl Tool for NamedTool {
            fn name(&self) -> &str {
                self.0
            }
            fn description(&self) -> &str {
                "test tool"
            }
            fn parameters(&self) -> Value {
                json!({"type": "object"})
            }
            async fn run(&self, _args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
                Ok(String::new())
            }
        }

        // the MCP install path: a reconnect hands over the whole catalog again
        let base = ToolRegistry::new()
            .register(Arc::new(NamedTool("read_file")))
            .register(Arc::new(NamedTool("mcp_old_echo")));
        let first = base.replace_where(
            |name| name.starts_with("mcp_"),
            vec![
                Arc::new(NamedTool("mcp_a_echo")),
                Arc::new(NamedTool("mcp_resources")),
            ],
        );
        let second = first.replace_where(
            |name| name.starts_with("mcp_"),
            vec![
                Arc::new(NamedTool("mcp_a_echo")),
                Arc::new(NamedTool("mcp_b_search")),
                Arc::new(NamedTool("mcp_resources")),
            ],
        );
        assert_eq!(
            second.names(),
            vec!["read_file", "mcp_a_echo", "mcp_b_search", "mcp_resources"]
        );
    }

    #[test]
    fn builtin_registry_spec_shapes() {
        let reg = ToolRegistry::builtin();
        let names = reg.names();
        assert_eq!(
            names.iter().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "todo_write",
                "delegate",
                "list_dir",
                "glob",
                "read_file",
                "search_files",
                "apply_patch",
                "write_file",
                "delete_file",
                "move_file",
                "run_command",
                "fetch_url",
                "job_output",
                "job_kill"
            ]
        );
        for spec in reg.specs() {
            assert_eq!(
                spec.parameters["type"], "object",
                "{} must declare object schema",
                spec.name
            );
            assert!(spec.parameters["properties"].is_object());
            assert_eq!(spec.parameters["properties"]["intent"]["type"], "string");
            assert!(!spec.parameters["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|key| key == "intent")));
        }
    }

    #[test]
    fn intent_is_optional_and_does_not_consume_external_arguments() {
        let mut call = ToolCall {
            id: "c".into(),
            name: "read_file".into(),
            arguments: json!({"path":"file", "intent":"  Inspect configuration\nsecond line"}),
        };
        assert_eq!(call_intent(&call).as_deref(), Some("Inspect configuration"));
        assert_eq!(call_summary(&call), "file");
        assert_eq!(call_arguments(&call), json!({"path":"file"}));
        for invalid in [
            json!(null),
            json!(42),
            json!(" "),
            json!("\u{1b}[2K"),
            json!("a\u{202e}b"),
        ] {
            call.arguments["intent"] = invalid;
            assert!(call_intent(&call).is_none());
            assert_eq!(call_arguments(&call), json!({"path":"file"}));
        }
        call.arguments["intent"] = json!("读".repeat(121));
        assert_eq!(call_intent(&call).unwrap().chars().count(), 80);
        call.arguments = json!({"purpose":"legacy purpose"});
        assert!(call_intent(&call).is_none());
        call.name = "run_command".into();
        assert_eq!(call_intent(&call).as_deref(), Some("legacy purpose"));
        assert_eq!(call_arguments(&call), call.arguments);
        call.arguments["intent"] = json!("business field");
        for name in ["mcp_store_buy", "custom_tool"] {
            call.name = name.into();
            assert!(call_intent(&call).is_none());
            let original = call.clone();
            strip_call_intent(&mut call);
            assert_eq!(call, original);
            assert_eq!(call_arguments(&call), original.arguments);
        }
    }

    #[test]
    fn permission_mode_parse_and_cycle() {
        use PermissionMode::*;
        assert_eq!(PermissionMode::parse("read-only"), Some(ReadOnly));
        assert_eq!(PermissionMode::parse(" READ "), Some(ReadOnly));
        assert_eq!(PermissionMode::parse("yolo"), Some(Yolo));
        assert_eq!(PermissionMode::parse("edit"), Some(Edit));
        assert_eq!(PermissionMode::parse("nope"), None);
        assert_eq!(PermissionMode::parse("review"), Some(Review));
        assert_eq!(PermissionMode::parse("plan"), Some(Plan));
        assert_eq!(Plan.as_str(), "plan");
        assert!(!Plan.writes_allowed(), "plan mode refuses writes");
        // Advancing from plan enables edits with one switch.
        assert_eq!(Plan.cycle(), Edit);
        assert_eq!(Edit.cycle(), Review);
        assert_eq!(Review.cycle(), ReadOnly);
        assert_eq!(ReadOnly.cycle(), Yolo);
        assert_eq!(Yolo.cycle(), Plan);
        // every mode is reachable from the cycle: a mode the user cannot get
        // back to is a mode that silently disappears
        let mut seen = std::collections::BTreeSet::new();
        let mut cur = Edit;
        for _ in 0..PermissionMode::ALL.len() {
            seen.insert(cur);
            cur = cur.cycle();
        }
        assert_eq!(cur, Edit, "the cycle must return to where it started");
        assert_eq!(seen.len(), PermissionMode::ALL.len());

        let p = Permission::default();
        assert_eq!(p.get(), Edit);
        let cloned = p.clone();
        p.set(Yolo);
        assert_eq!(cloned.get(), Yolo, "clones share the same cell");
        // the new code must round-trip through the shared cell, or a mode
        // set at startup would silently read back as edit
        let p2 = Permission::new(Plan);
        assert_eq!(p2.get(), Plan);
    }

    /// The refusal is the teaching channel in plan mode: it names the tool
    /// and says what to do instead, so the model plans rather than retries.
    #[test]
    fn write_refusal_names_the_mode_and_the_way_out() {
        let mut ctx = test_ctx();
        ctx.permission = Permission::new(PermissionMode::Plan);
        let err = ctx.write_refusal("write_file").expect("plan refuses");
        assert!(err.0.contains("write_file"), "names the tool: {err}");
        assert!(err.0.contains("todo_write"), "says what to do: {err}");
        ctx.permission = Permission::new(PermissionMode::ReadOnly);
        let err = ctx.write_refusal("write_file").expect("read-only refuses");
        assert!(
            err.0.contains("read-only permission mode"),
            "the old wording is a promise: {err}"
        );
        ctx.permission = Permission::new(PermissionMode::Edit);
        assert!(ctx.write_refusal("write_file").is_none());
        ctx.permission = Permission::new(PermissionMode::Review);
        assert!(
            ctx.write_refusal("write_file").is_none(),
            "review stages instead of refusing"
        );
    }

    #[test]
    fn approval_key_is_the_whole_command() {
        assert_eq!(
            approval_key("$ git status --short\n  cwd: /tmp"),
            "$ git status --short\n  cwd: /tmp"
        );
        assert_eq!(approval_key(" $ cargo test"), "$ cargo test");
        assert_eq!(approval_key(""), "");
        assert_ne!(approval_key("$ echo 'a  b'"), approval_key("$ echo 'a b'"));
        assert_ne!(
            approval_key("$ echo a\necho b"),
            approval_key("$ echo a echo b")
        );
        // one session approval must never cover a different command
        assert_ne!(
            approval_key("$ git log"),
            approval_key("$ git push --force")
        );
        // ... and not the same command in another directory
        assert_ne!(
            approval_key("$ rm -rf build\n  cwd: /a"),
            approval_key("$ rm -rf build\n  cwd: /b")
        );
    }

    #[test]
    fn call_summaries_describe_the_arguments() {
        let call = |name: &str, args: Value| ToolCall {
            id: "c".into(),
            name: name.into(),
            arguments: args,
        };
        assert_eq!(
            call_summary(&call("read_file", json!({"path": "src/main.rs"}))),
            "src/main.rs"
        );
        assert!(call_summary(&call(
            "run_command",
            json!({"command": "cargo test\nsecond line"})
        ))
        .starts_with("cargo test"));
        assert!(call_summary(&call(
            "search_files",
            json!({"pattern": "needle", "glob": "*.rs"})
        ))
        .contains("*.rs"));
        assert!(
            call_summary(&call("glob", json!({"pattern": "**/*.rs", "path": "src"})))
                .contains("src")
        );
        assert_eq!(
            call_summary(&call("todo_write", json!({"todos": [{}, {}]}))),
            "2 item(s)"
        );
        assert_eq!(
            call_summary(&call(
                "search_files",
                json!({"pattern": "test", "path":"src", "glob":"*.rs"})
            )),
            "\"test\" in src (*.rs)"
        );
        assert_eq!(
            call_summary(&call(
                "search_files",
                json!({"pattern": "test", "path":"."})
            )),
            "\"test\""
        );
        // unknown tools still get a readable summary
        assert!(!call_summary(&call("mystery", json!({"a": 1}))).is_empty());
    }

    #[test]
    fn unknown_tool_yields_error_outcome() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let reg = ToolRegistry::new().register(Arc::new(file::ListDir));
            let ctx = test_ctx();
            let out = reg
                .execute(
                    &ToolCall {
                        id: "1".into(),
                        name: "nope".into(),
                        arguments: json!({}),
                    },
                    &ctx,
                )
                .await;
            assert!(out.is_error);
            assert!(out.text.contains("unknown tool"));
        });
    }

    /// Small helper reused by tool-level tests.
    pub(crate) fn test_ctx() -> ToolCtx {
        ToolCtx {
            cwd: std::env::current_dir().unwrap(),
            sandbox_root: None,
            timeout: Duration::from_secs(10),
            output_limit: 4096,
            allow_commands: vec!["echo".into()],
            approver: Arc::new(AutoApprover),
            checkpointing: None,
            todos: None,
            permission: Permission::default(),
            subagent: None,
            staged: None,
            reviewer: None,
            jobs: None,
        }
    }
}
