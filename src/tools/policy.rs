//! One policy for tool dispatch, review, delegates and the permissions panel.
//! Summary text is for humans. Grants use the actual invocation.
use super::{Decision, PermissionMode as Mode, ToolCall, ToolCtx, ToolRegistry};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Clone)]
pub struct Permission {
    state: Arc<Mutex<State>>,
    child: Option<bool>,
}

#[derive(PartialEq, Clone, Debug)]
struct Command {
    root: PathBuf,
    cwd: PathBuf,
    command: String,
    background: bool,
}

impl Command {
    fn from(ctx: &ToolCtx, call: &ToolCall) -> Option<Self> {
        if call.name != "run_command" {
            return None;
        }
        let args = &call.arguments;
        let root = ctx.cwd.canonicalize().ok()?;
        let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
            Some(d) => ctx.cwd.join(d).canonicalize().ok()?,
            None => root.clone(),
        };
        Some(Self {
            root,
            cwd,
            command: args["command"].as_str()?.trim().to_owned(),
            background: args["background"].as_bool().unwrap_or(false),
        })
    }
    fn execution(&self) -> &'static str {
        if self.background {
            "background"
        } else {
            "foreground"
        }
    }
}

struct State {
    base: Mode,
    planning: bool,
    auto: bool,
    revision: u64,
    blocked: bool,
    revise: bool,
    transient: Vec<(Command, bool)>,
    disabled: Vec<String>,
    audit: Vec<String>,
}

impl State {
    fn mode(&self, child: Option<bool>) -> Mode {
        if self.planning {
            Mode::Plan
        } else if child == Some(true)
            || ((child.is_some() || self.revise) && self.base == Mode::ReadOnly)
        {
            Mode::ReadOnly
        } else if child.is_some() || self.revise {
            Mode::Review
        } else if self.auto {
            Mode::Yolo
        } else {
            self.base
        }
    }
    fn remember(&mut self, item: Command, session: bool) {
        if !self.transient.contains(&(item.clone(), session)) {
            self.transient.push((item, session));
        }
    }
    fn source(&self, cmd: &Command, cfg: &[String]) -> Option<String> {
        if self.revise || self.blocked {
            return None;
        }
        if self.auto {
            return Some("Auto-approve (session)".into());
        }
        if let Some((_, session)) = self.transient.iter().find(|(k, _)| k == cmd) {
            return Some(format!(
                "{} exact",
                if *session { "session" } else { "task" }
            ));
        }
        if cmd.background || cmd.cwd != cmd.root {
            return None;
        }
        if let Some(prefix) = cfg
            .iter()
            .filter(|p| !self.disabled.contains(p))
            .find(|p| super::shell::is_auto_approved(&cmd.command, std::slice::from_ref(p)))
        {
            return Some(format!("allow_commands prefix {prefix:?}"));
        }
        project(&cmd.root, None)
            .ok()?
            .contains(&cmd.command)
            .then(|| "project exact".into())
    }
}

impl Default for Permission {
    fn default() -> Self {
        Self::new(Mode::Edit)
    }
}

impl Permission {
    pub fn new(mode: Mode) -> Self {
        let this = Self {
            child: None,
            state: Arc::new(Mutex::new(State {
                base: Mode::Edit,
                planning: false,
                auto: false,
                revision: 0,
                blocked: false,
                revise: false,
                transient: vec![],
                disabled: vec![],
                audit: vec![],
            })),
        };
        this.set(mode);
        this
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn get(&self) -> Mode {
        self.lock().mode(self.child)
    }
    pub fn set(&self, mode: Mode) {
        let mut s = self.lock();
        match mode {
            Mode::Plan => s.planning = true,
            Mode::Yolo => {
                s.auto = true;
                s.planning = false;
            }
            other => {
                s.base = other;
                s.auto = false;
                s.planning = false;
            }
        }
        s.revision += 1;
    }
    pub(crate) fn auto(&self) -> bool {
        self.lock().auto
    }
    pub(crate) fn set_auto(&self, on: bool) {
        let mut s = self.lock();
        if s.auto != on {
            s.auto = on;
            s.revision += 1;
        }
    }
    /// Planning is a temporary restriction. Never infer a grant from a saved plan.
    pub(crate) fn after_plan(&self) -> Mode {
        let s = self.lock();
        if self.child.is_some() || s.revise {
            Mode::ReadOnly
        } else if s.auto {
            Mode::Yolo
        } else {
            s.base
        }
    }

    pub(crate) fn end_plan(&self) {
        let mut s = self.lock();
        if s.planning {
            s.planning = false;
            s.revision += 1;
        }
    }
    pub(crate) fn reset_session(&self) {
        let mut s = self.lock();
        s.auto = false;
        s.transient.clear();
        s.disabled.clear();
        s.audit.clear();
        s.blocked = false;
        s.revise = false;
        s.revision += 1;
    }
    pub(crate) fn is_child(&self) -> bool {
        self.child.is_some()
    }
    pub(crate) fn child(&self, read_only: bool) -> Self {
        Self {
            state: self.state.clone(),
            child: Some(read_only),
        }
    }
    pub(crate) fn begin(&self) {
        if self.child.is_some() {
            return;
        }
        let mut s = self.lock();
        s.transient.retain(|(_, session)| *session);
        s.blocked = false;
        s.revise = false;
        s.audit.clear();
        s.revision += 1;
    }
    pub(crate) fn finish(&self) -> Vec<String> {
        let mut s = self.lock();
        s.transient.retain(|(_, session)| *session);
        s.revise = false;
        s.blocked = false;
        s.revision += 1;
        std::mem::take(&mut s.audit)
    }
    pub(crate) fn history(&self) -> Vec<String> {
        self.lock().audit.clone()
    }
    pub(crate) fn constrain(&self, block: bool) {
        let mut s = self.lock();
        s.blocked |= block;
        s.revise |= !block;
        s.revision += 1;
    }
    pub(crate) fn blocked(&self) -> bool {
        self.lock().blocked
    }
    pub(crate) fn record(&self, kind: &str, detail: impl std::fmt::Display) {
        let who = if self.child.is_some() {
            "sub-agent"
        } else {
            "main"
        };
        self.lock().audit.push(format!("{kind} · {who} · {detail}"));
    }
    pub(crate) fn manage(
        &self,
        root: &Path,
        config: &[String],
        arg: &str,
    ) -> Result<String, String> {
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let mut s = self.lock();
        let mut rules = project(&root, None)?;
        let mut clear = false;
        let mut remove = None;
        if let Some(cmd) = arg
            .strip_prefix("add ")
            .map(str::trim)
            .filter(|c| !c.is_empty() && !c.contains(['\n', '\r']))
        {
            rules = project(&root, Some(Change::Add(cmd)))?;
        } else if matches!(
            arg,
            "clear"
                | "reset"
                | "clear all"
                | "clear session"
                | "clear task"
                | "clear config"
                | "clear project"
        ) {
            clear = true;
            if matches!(arg, "clear" | "reset" | "clear all" | "clear session") {
                s.transient.clear();
                s.auto = false;
            }
            if arg == "clear task" {
                s.transient.retain(|(_, session)| *session);
            }
            if matches!(arg, "clear" | "reset" | "clear all" | "clear config") {
                s.disabled = config.to_vec();
            }
            if matches!(arg, "clear project" | "clear all") {
                rules = project(&root, Some(Change::Clear))?;
            }
        } else if let Some(ids) = arg.strip_prefix("revoke ") {
            let mut indexes = ids
                .split_whitespace()
                .map(|n| n.parse::<usize>().map_err(|_| "Expected rule numbers"))
                .collect::<Result<Vec<_>, _>>()?;
            indexes.sort_unstable();
            indexes.dedup();
            if indexes.is_empty()
                || indexes[0] == 0
                || indexes.last().unwrap() > &(1 + s.transient.len() + config.len() + rules.len())
            {
                return Err("Unknown rule number".into());
            }
            for i in indexes.into_iter().rev() {
                if i == 1 {
                    s.auto = false;
                    continue;
                }
                let i = i - 2;
                if i < s.transient.len() {
                    s.transient.remove(i);
                    continue;
                }
                let i = i - s.transient.len();
                if let Some(p) = config.get(i) {
                    s.disabled.push(p.clone());
                } else {
                    remove
                        .get_or_insert_with(Vec::new)
                        .push(rules[i - config.len()].clone());
                }
            }
            if let Some(list) = remove {
                rules = project(&root, Some(Change::Remove(list)))?;
            }
        } else if !arg.is_empty() {
            return Err("Use /allow, /allow history [filter], /allow add COMMAND, /allow revoke N … or /allow clear [task|session|project|config|all]".into());
        }
        if !arg.is_empty() {
            s.revision += 1;
        }
        let mut rows = vec![format!(
            "Main task only · {} · {}\n1  Auto-approve · session {} · base {}",
            root.display(),
            s.mode(None).as_str(),
            if s.auto { "ON" } else { "off" },
            s.base.as_str()
        )];
        if clear {
            rows[0].push_str("\nCleared selected grants. Config changes last until session switch. Project rules persist unless explicitly cleared.");
        }
        if s.blocked || s.revise || !s.mode(None).writes_allowed() {
            rows[0].push_str("\nAutomatic rules paused by current restrictions.");
        }
        for (cmd, session) in &s.transient {
            rows.push(format!(
                "{}  {} exact · {} · {}\n   {:?}",
                rows.len() + 1,
                if *session { "Session" } else { "Task" },
                cmd.execution(),
                cmd.cwd.display(),
                cmd.command
            ));
        }
        for p in config {
            rows.push(format!(
                "{}  allow_commands · config prefix · root foreground · {}  {:?}",
                rows.len() + 1,
                if s.disabled.contains(p) {
                    "disabled this session"
                } else {
                    "enabled"
                },
                p
            ));
        }
        for cmd in rules {
            rows.push(format!(
                "{}  Project exact · persistent · root foreground  {:?}",
                rows.len() + 1,
                cmd
            ));
        }
        rows.push("\n/allow revoke N [N…]   /allow history [filter]\n/allow clear [task|session|config|project|all]\n/allow add COMMAND   Trust this exact command across sessions, including any later effects.".into());
        Ok(rows.join("\n"))
    }
}

enum Change<'a> {
    Add(&'a str),
    Remove(Vec<String>),
    Clear,
}

// Stored outside the checkout so a repository cannot grant itself permission.
fn project(root: &Path, change: Option<Change<'_>>) -> Result<Vec<String>, String> {
    let dir = crate::config::state_dir().ok_or("No local state directory")?;
    let key = root.to_str().ok_or("Unsupported project path")?;
    let path = dir.join("command-rules.json");
    let _lock = if change.is_some() {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("command-rules.lock"))
            .map_err(|e| e.to_string())?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|e| e.to_string())?;
        Some(lock)
    } else {
        None
    };
    let mut all: BTreeMap<String, Vec<String>> = match std::fs::read(path.as_path()) {
        Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut rules = all.remove(key).unwrap_or_default();
    if let Some(change) = change {
        match change {
            Change::Add(cmd) => {
                if !rules.iter().any(|r| r == cmd) {
                    rules.push(cmd.into());
                }
            }
            Change::Remove(list) => rules.retain(|r| !list.contains(r)),
            Change::Clear => rules.clear(),
        }
        if !rules.is_empty() {
            all.insert(key.to_string(), rules.clone());
        }
        crate::agent::session::replace_file(&path, &serde_json::to_vec(&all).unwrap())
            .map_err(|e| e.to_string())?;
    }
    Ok(rules)
}

#[derive(Default)]
pub(crate) struct Permit {
    pub(super) edit: Option<super::checkpoint::shared::EditPlan>,
    revision: u64,
    command: Option<Command>,
    source: Option<String>,
    automatic: bool,
}

impl Permit {
    /// Copy only the already validated approval. The tool cannot supply or
    /// change these fields through its arguments or terminal output.
    pub(crate) fn record_approval(&self, record: &mut crate::llm::CommandRecord) {
        record.automatic = self.automatic;
        record.source = self.source.clone().unwrap_or_default();
    }
}

fn changes_state(call: &ToolCall) -> bool {
    super::is_edit_tool(&call.name)
        || matches!(call.name.as_str(), "run_command" | "job_kill")
        || (call.name == "delegate" && super::subagent::read_only(&call.arguments) == Ok(false))
        || (call.name.starts_with("mcp_")
            && !matches!(call.name.as_str(), "mcp_resources" | "mcp_prompts"))
}

impl ToolCtx {
    fn refusal(&self, call: &ToolCall) -> Option<String> {
        if !changes_state(call) {
            return None;
        }
        if self.permission.blocked() {
            return Some(format!("{} blocked by user for this task. No commands or changes, including via other tools or delegates.",call.name));
        }
        if let Some(e) = self.write_refusal(&call.name) {
            return Some(e.0);
        }
        if self.permission.get() == Mode::Review
            && super::is_edit_tool(&call.name)
            && self.staged.is_none()
        {
            return Some("File review is unavailable. Operation blocked.".into());
        }
        None
    }
    #[cfg(test)]
    async fn authorize(&self, registry: &ToolRegistry, call: &ToolCall) -> Result<Permit, String> {
        self.authorize_with_intent(registry, call, None, |_| {})
            .await
    }

    pub(crate) async fn authorize_with_intent(
        &self,
        registry: &ToolRegistry,
        call: &ToolCall,
        intent: Option<&str>,
        mut approval: impl FnMut(bool),
    ) -> Result<Permit, String> {
        let p = &self.permission;
        let action = || format!("{} · {}", call.name, super::call_summary(call));
        if let Some(err) = self.refusal(call) {
            p.record("Blocked", format!("{} · {err}", action()));
            return Err(err);
        }
        let command = Command::from(self, call);
        let (revision, mode, auto) = {
            let s = p.lock();
            let mode = s.mode(p.child);
            let auto = if mode == Mode::Yolo {
                Some("Auto-approve (session)".into())
            } else if p.child.is_none() {
                command
                    .as_ref()
                    .and_then(|cmd| s.source(cmd, &self.allow_commands))
            } else {
                None
            };
            (s.revision, mode, auto)
        };
        let mut permit = Permit {
            edit: super::checkpoint::shared::EditPlan::prepare(self, call)?,
            revision,
            command,
            ..Permit::default()
        };
        let args = &call.arguments;
        let preview = call.name == "delete_file" && args["dry_run"].as_bool() == Some(true);
        if self.reviewing() && super::is_edit_tool(&call.name) && !preview {
            return Ok(permit);
        }
        let details = match call.name.as_str() {
            "run_command" => {
                let cmd = args["command"].as_str().unwrap_or_default().trim();
                let dir = args
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .map_or_else(|| self.cwd.clone(), |d| self.cwd.join(d));
                let execution = if args["background"].as_bool() == Some(true) {
                    "background (continues after this turn)"
                } else {
                    "foreground"
                };
                let purpose = args["purpose"].as_str().or(intent).unwrap_or("unspecified");
                Some(format!("$ {cmd}\n  cwd: {}\n  {execution}\n  Purpose (model): {purpose}\n  Direct execution can change files outside review. Effects unknown. Undo coverage limited.",dir.display()))
            }
            "delete_file" => Some(format!(
                "{} {}\n  cwd: {} · one use only",
                if preview {
                    "Preview deletion of"
                } else {
                    "Delete"
                },
                args["path"],
                self.cwd.display()
            )),
            "move_file" if args["overwrite"].as_bool() == Some(true) => Some(format!(
                "Move {} → {} · may overwrite target\n  cwd: {} · one use only",
                args["from"],
                args["to"],
                self.cwd.display()
            )),
            other if other.starts_with("mcp_") && changes_state(call) => Some(format!(
                "{other} {args}\nExternal effects unknown · one use only"
            )),
            _ => registry.approval_summary(call, self),
        };
        let warning = permit.edit.as_ref().and_then(|edit| edit.warning.clone());
        let auto = auto.filter(|_| warning.is_none());
        let Some(details) = warning.or(details) else {
            if super::is_edit_tool(&call.name) {
                permit.source = Some(format!("{} mode", mode.as_str()));
                permit.automatic = true;
            }
            return Ok(permit);
        };
        if let Some(rule) = auto {
            permit.source = Some(rule);
            permit.automatic = true;
            return Ok(permit);
        }
        approval(true);
        let decision = if call.name == "run_command" {
            // Only the exact command key used by this preflight can qualify
            // for broader scope. No display string ever becomes a grant.
            let command = super::shell::CommandApproval::new(
                self,
                args,
                intent,
                permit.command.as_ref().map(|key| key.cwd.as_path()),
                p.child.is_none(),
            );
            self.approver.decide_command(&details, command).await
        } else {
            self.approver.decide(&call.name, &details).await
        };
        approval(false);
        let reason = match decision {
            decision @ (Decision::Allow | Decision::AllowSession | Decision::AllowTask) => {
                let mut scope = "once";
                if decision != Decision::Allow && p.child.is_none() {
                    if let Some(key) = permit.command.clone() {
                        let mut s = p.lock();
                        if s.revision == revision {
                            let session = decision == Decision::AllowSession;
                            s.remember(key, session);
                            scope = if session {
                                "session exact"
                            } else {
                                "task exact"
                            };
                        }
                    }
                }
                permit.source = Some(scope.into());
                return Ok(permit);
            }
            Decision::BlockTask => {
                p.constrain(true);
                self.refusal(call)
                    .unwrap_or_else(|| "User blocked this task's changes.".into())
            }
            Decision::Revise(reason) => {
                p.constrain(false);
                format!("User requests a revised plan for {}. Present the new approach for fresh approval. {reason}",call.name)
            }
            Decision::Deny(reason) => {
                if reason.is_some() {
                    p.constrain(false);
                }
                if call.name == "run_command" {
                    super::shell::command_denied(reason.as_deref())
                } else {
                    format!(
                        "User denied {}. Do not repeat it. {}",
                        call.name,
                        reason.unwrap_or_default()
                    )
                }
            }
        };
        p.record("Denied", format!("{} · {reason}", action()));
        Err(reason)
    }
    pub(crate) fn validate(
        &self,
        call: &ToolCall,
        permit: &Permit,
    ) -> Result<Option<String>, String> {
        if !changes_state(call) && permit.source.is_none() {
            return Ok(None);
        }
        let p = &self.permission;
        let command = Command::from(self, call);
        let revision = p.lock().revision;
        let stale = permit.revision != revision
            || command != permit.command
            || (permit.automatic
                && command.is_some()
                && p.lock()
                    .source(command.as_ref().unwrap(), &self.allow_commands)
                    != permit.source);
        if let Some(err) = self.refusal(call).or_else(|| stale.then(|| format!(
            "{} blocked: permissions or working directory changed. Fresh approval required.", call.name
        ))) {
            p.record("Blocked", &err);
            return Err(err);
        }
        if let Some(source) = &permit.source {
            let kind = if permit.automatic { "Auto" } else { "Manual" };
            if let Some(cmd) = command {
                p.record(
                    kind,
                    format!(
                        "{source} · run_command · {} · {} · {:?}",
                        cmd.execution(),
                        cmd.cwd.display(),
                        cmd.command
                    ),
                );
            } else {
                p.record(
                    kind,
                    format!("{source} · {} · {}", call.name, super::call_summary(call)),
                );
            }
            if permit.automatic {
                return Ok(Some(source.clone()));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{tests::test_ctx, Approver};
    use serde_json::json;
    struct Gate(Mutex<Vec<Decision>>);
    #[async_trait::async_trait]
    impl Approver for Gate {
        async fn decide(&self, _tool: &str, _summary: &str) -> Decision {
            self.0.lock().unwrap().remove(0)
        }
    }
    fn context(answers: Vec<Decision>) -> ToolCtx {
        let mut ctx = test_ctx();
        ctx.approver = Arc::new(Gate(Mutex::new(answers)));
        ctx.permission.begin();
        ctx
    }
    fn command(cmd: &str) -> ToolCall {
        ToolCall {
            id: "id".into(),
            name: "run_command".into(),
            arguments: json!({"command":cmd}),
        }
    }
    #[test]
    fn toggles_are_idempotent_and_planning_pauses_without_changing_the_base() {
        for mode in [Mode::Review, Mode::ReadOnly, Mode::Edit] {
            let p = Permission::new(mode);
            p.set_auto(false);
            assert_eq!(p.get(), mode);
            p.set_auto(true);
            p.set_auto(true);
            assert_eq!(p.get(), Mode::Yolo);
            p.set(Mode::Plan);
            assert_eq!(p.get(), Mode::Plan);
            p.end_plan();
            assert_eq!(p.get(), Mode::Yolo);
            p.set_auto(false);
            assert_eq!(p.get(), mode);
            p.set_auto(true);
            p.reset_session();
            assert_eq!(p.get(), mode);
        }
    }
    #[tokio::test]
    async fn blocked_calls_never_prompt_and_invalidate_waiting_permits() {
        let ctx = context(vec![Decision::BlockTask]);
        let reg = ToolRegistry::builtin();
        let auto = command("echo blocked");
        let permit = ctx.authorize(&reg, &auto).await.unwrap();
        assert!(ctx.authorize(&reg, &command("other")).await.is_err());
        assert!(ctx.validate(&auto, &permit).is_err());
        ctx.permission.set_auto(true);
        let mut child = ctx.clone();
        child.permission = ctx.permission.child(false);
        for name in [
            "write_file",
            "move_file",
            "run_command",
            "delete_file",
            "delegate",
            "mcp_execute",
        ] {
            let call = ToolCall {
                id: "id".into(),
                name: name.into(),
                arguments: json!({"read_only":false}),
            };
            assert!(child.authorize(&reg, &call).await.is_err());
        }
        ctx.permission.begin();
        assert!(ctx.authorize(&reg, &auto).await.is_ok());
    }
    #[tokio::test]
    async fn dry_run_cannot_authorize_delete_and_read_only_never_prompts() {
        let ctx = context(vec![Decision::AllowSession, Decision::Deny(None)]);
        let reg = ToolRegistry::builtin();
        let mut call = ToolCall {
            id: "id".into(),
            name: "delete_file".into(),
            arguments: json!({"path":"victim","dry_run":true}),
        };
        ctx.authorize(&reg, &call).await.unwrap();
        call.arguments["dry_run"] = json!(false);
        assert!(ctx
            .authorize(&reg, &call)
            .await
            .err()
            .unwrap()
            .contains("denied delete_file"));
        ctx.permission.set(Mode::ReadOnly);
        assert!(ctx
            .authorize(&reg, &call)
            .await
            .err()
            .unwrap()
            .contains("read-only"));
    }
    #[tokio::test]
    async fn exact_command_grants_expire_and_never_flow_to_delegates() {
        for grant in [Decision::AllowTask, Decision::AllowSession] {
            let ctx = context(vec![
                grant.clone(),
                Decision::Deny(None),
                Decision::Deny(None),
                Decision::Deny(None),
                Decision::Deny(None),
            ]);
            let reg = ToolRegistry::builtin();
            let cmd = command("cargo test");
            ctx.authorize(&reg, &cmd).await.unwrap();
            let mut job = cmd.clone();
            job.arguments["background"] = json!(true);
            assert!(ctx.authorize(&reg, &job).await.is_err());
            let mut sub = ctx.clone();
            sub.permission = ctx.permission.child(false);
            assert!(sub.authorize(&reg, &cmd).await.is_err());
            let permit = ctx.authorize(&reg, &cmd).await.unwrap();
            assert!(ctx
                .validate(&cmd, &permit)
                .unwrap()
                .unwrap()
                .contains("exact"));
            ctx.permission.begin();
            assert!(ctx.validate(&cmd, &permit).is_err());
            assert_eq!(
                ctx.authorize(&reg, &cmd).await.is_ok(),
                grant == Decision::AllowSession
            );
            ctx.permission.reset_session();
            assert!(ctx.authorize(&reg, &cmd).await.is_err());
        }
    }
    #[tokio::test]
    async fn revocation_invalidates_preflight_and_reason_is_a_constraint() {
        let ctx = context(vec![Decision::Deny(Some("  do not execute  ".into()))]);
        let cmd = command("echo test");
        let reg = ToolRegistry::builtin();
        let prior = ctx.authorize(&reg, &cmd).await.unwrap();
        ctx.permission
            .manage(&ctx.cwd, &ctx.allow_commands, "clear config")
            .unwrap();
        assert!(ctx.validate(&cmd, &prior).is_err());
        let result = ctx.authorize(&reg, &cmd).await.err().unwrap();
        assert!(result.ends_with("  do not execute  "));
        assert!(!result.contains("retry"));
    }
}
