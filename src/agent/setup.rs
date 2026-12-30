use std::sync::Arc;

use crate::llm::{LlmRequest, Message, Provider};
use crate::tools::{ToolCtx, ToolRegistry};

use super::{
    console, hooks, instructions, skills, Agent, AgentError, ContextBudget,
    DEFAULT_MAX_CONTEXT_TOKENS, DEFAULT_MAX_PARALLEL, DEFAULT_MAX_ROUNDS,
};

/// Automatic execution is checked by the policy, never inherited by a delegate.
fn approver() -> Arc<dyn crate::tools::Approver> {
    Arc::new(console::StdinApprover::default())
}

fn model_vision(cfg: &crate::config::Config, nick: &str, model: &str) -> Option<bool> {
    cfg.providers
        .get(nick)
        .and_then(|entry| entry.vision)
        .or_else(|| cfg.capabilities.get(&format!("{nick}/{model}"))?.vision)
}

pub struct SubAgentRunnerImpl {
    provider: Arc<dyn Provider>,
    base_ctx: crate::tools::ToolCtx,
    system: String,
    max_rounds: u32,
    max_context_tokens: u64,
    config: Option<(Arc<crate::config::Config>, String)>,
}

impl SubAgentRunnerImpl {
    pub fn new(
        provider: Arc<dyn Provider>,
        base_ctx: crate::tools::ToolCtx,
        system: String,
        max_rounds: u32,
        max_context_tokens: u64,
    ) -> Self {
        Self {
            provider,
            base_ctx,
            system,
            max_rounds,
            max_context_tokens,
            config: None,
        }
    }
}

tokio::task_local! {
    pub(super) static SUB_EVENTS: (String,tokio::sync::mpsc::UnboundedSender<super::AgentEvent>);
}

fn report_sub(event: super::AgentEvent) {
    let _ = SUB_EVENTS.try_with(|(_, events)| {
        let _ = events.send(event);
    });
}

#[async_trait::async_trait]
impl crate::tools::subagent::SubAgentRunner for SubAgentRunnerImpl {
    async fn run_sub(&self, prompt: &str, read_only: bool) -> Result<String, String> {
        self.run_selected(prompt, read_only, None).await
    }

    fn models(&self) -> Vec<String> {
        let Some((cfg, nick)) = &self.config else {
            return Vec::new();
        };
        let mut models = cfg.agent.delegate_models.clone();
        models.extend(
            cfg.agent
                .delegate_model
                .iter()
                .filter(|id| !id.is_empty())
                .cloned(),
        );
        models.push(format!("{nick}/{}", self.provider.model_hint()));
        models.sort();
        models.dedup();
        models
    }

    async fn run_selected(
        &self,
        prompt: &str,
        read_only: bool,
        model: Option<&str>,
    ) -> Result<String, String> {
        let mut provider = self.provider.clone();
        let mut context_budget = ContextBudget::fixed(self.max_context_tokens);
        let mut vision = None;
        let mut id = provider.model_hint();
        let mut price = None;
        let mut budget = None;
        if let Some((cfg, nick)) = &self.config {
            let current = format!("{nick}/{id}");
            let target = model
                .or(cfg
                    .agent
                    .delegate_model
                    .as_deref()
                    .filter(|id| !id.is_empty()))
                .unwrap_or(&current);
            if !self.models().iter().any(|allowed| allowed == target) {
                return Err(format!("Unapproved delegate model `{target}`. Use a configured delegate or omit model."));
            }
            let (target_nick, target_model) = target
                .split_once('/')
                .filter(|(_, name)| !name.trim().is_empty())
                .ok_or_else(|| "Expected a delegate provider/model".to_string())?;
            if target != current {
                let mut selected = cfg
                    .settings_for_nick(target_nick)
                    .map_err(|error| error.to_string())?;
                selected.model = target_model.to_owned();
                selected.tuning = cfg.tuning_for(target_nick, target_model);
                provider = Agent::provider_arc(cfg, selected).map_err(|error| error.to_string())?;
            }
            context_budget = ContextBudget::resolve(cfg, target_nick, target_model);
            vision = model_vision(cfg, target_nick, target_model);
            id = target.to_owned();
            price = cfg.price_for(target_model).cloned();
            budget = cfg.agent.max_usd_per_task;
        } else if model.is_some() {
            return Err("No model configuration for this delegate".into());
        }
        // A writer reviews its own changes in isolation, using the parent's
        // reviewer and checkpoint epoch. It never inherits automatic grants.
        let mut ctx = self.base_ctx.clone();
        ctx.permission = ctx.permission.child(read_only);
        ctx.subagent = None;
        ctx.staged = Some(Arc::new(crate::tools::checkpoint::Staging::new()));
        ctx.todos = None; // its plan is its own
        if read_only {
            ctx.jobs = None; // never let a reader stop the parent's background jobs
        }
        ctx.approver = crate::tools::subagent::scope_approver(&ctx.approver);
        let mut sub = Agent::with_parallel(
            provider,
            crate::tools::ToolRegistry::builtin(),
            ctx,
            Some(self.system.clone()),
            self.max_rounds.clamp(1, 12),
            context_budget.effective,
            self.config
                .as_ref()
                .and_then(|(cfg, _)| cfg.agent.max_parallel_tools)
                .unwrap_or(DEFAULT_MAX_PARALLEL),
        );
        sub.context_budget = context_budget;
        if let Some((cfg, _)) = &self.config {
            sub.compaction_settings = cfg.compaction.clone();
            if let Some((nick, _)) = id.split_once('/') {
                sub.nick = nick.to_string();
            }
        }
        sub.vision = vision;
        sub.set_price(price);
        sub.max_usd_per_task = budget;
        let call_id = SUB_EVENTS
            .try_with(|(call_id, _)| call_id.clone())
            .unwrap_or_default();
        report_sub(super::AgentEvent::SubAgentStarted {
            id: call_id.clone(),
            read_only,
            model: id.clone(),
            effort: sub.provider().reasoning_effort().map(str::to_owned),
        });
        let mut latency = 0;
        let mut first = None;
        let progress = |detail| {
            report_sub(super::AgentEvent::SubAgentProgress {
                id: call_id.clone(),
                detail,
            })
        };
        let mut writing = false;
        let result = {
            let (retry_tx, mut waits) = tokio::sync::watch::channel(None);
            let run = sub.run_task(prompt, |event| {
                use super::AgentEvent::*;
                match event {
                    RoundDone {
                        round,
                        latency_ms,
                        ttft_ms,
                        ..
                    } => {
                        latency += latency_ms;
                        if round == 1 {
                            first = ttft_ms;
                        }
                        writing = false;
                        progress(format!("Round {round} complete"));
                    }
                    ToolStart { name, summary, .. } => progress(format!("{name} · {summary}")),
                    ToolEnd { name, is_error, .. } => progress(format!(
                        "{name} · {}",
                        if is_error { "failed" } else { "done" }
                    )),
                    TextDelta { .. } if !writing => {
                        writing = true;
                        progress("Writing response".into());
                    }
                    RecoveringOutput { tools, attempt } => progress(format!(
                        "{} · {attempt}",
                        if tools {
                            "Rebuilding tool calls"
                        } else {
                            "Continuing response"
                        }
                    )),
                    _ => {}
                }
            });
            // Each concurrent agent owns its countdown. Do not overwrite a
            // sibling's wait state or the main model's status line.
            let run = crate::llm::retry::RETRY_STATUS.scope(retry_tx, run);
            tokio::pin!(run);
            loop {
                tokio::select! {
                    result=&mut run=>break result,
                    Ok(())=waits.changed()=>{
                        let wait=*waits.borrow_and_update();
                        if let Some(wait)=wait {
                            let reason=if wait.rate_limited {"Rate limited"}else{"Request failed"};
                            progress(format!("{reason} · retry {}/{}",wait.attempt,wait.limit));
                        } else {
                            progress("Retrying request".into());
                        }
                    }
                }
            }
        };
        report_sub(super::AgentEvent::SubAgentDone {
            id: call_id,
            model: id,
            success: result.is_ok(),
            usage: sub.usage(),
            cost_usd: sub.cost_usd(),
            latency_ms: latency,
            ttft_ms: first,
        });
        result.map_err(|e| format!("sub-agent failed: {e}"))
    }
}

/// The default system prompt. Terse on purpose: the tools carry their own
/// contracts, the loop carries the mechanics; a wall of instructions here
/// would burn context. Mentioned behaviors: read before write, adapt on
/// failure, concrete reporting.
/// Base prompt plus, when present, the rendered project instructions.
fn system_prompt_with(cwd: &std::path::Path, instructions: Option<&str>) -> String {
    let mut out = format!(
        "You are kazi, a focused assistant operating in the user's terminal.\n\
         Working directory: {}.\n\n\
         Ground rules:\n\
         - Be concrete: real paths, counts, exit codes. Never invent facts.\n\
         - Batch independent reads and read-only delegates in the SAME round.\n\
         For broad research, divide independent topics among readers, each with a short distinct title.\n\
         Use concise standalone prompts and split large batches. Verify coverage before finishing.\n\
         - Read files before modifying them. Prefer the file tools over running\n\
           commands for pure inspection.\n\
         - If a tool fails, adjust its inputs or take another approach — never\n\
           repeat a failing call unchanged.\n\
         {}",
        cwd.display(),
        include_str!("communication.md").trim()
    );
    if let Some(block) = instructions {
        out.push_str(block);
    }
    out
}

impl Agent {
    /// All-inclusive constructor for the CLI (and embedders happy with the
    /// same wire-up): resolve provider from config, fetch key from env, build
    /// the standard tool registry + ToolCtx, load MCP servers (failures skip
    /// with a warning), prepend the default system prompt.
    /// `provider` follows resolve()'s precedence (flag > env > config > first).
    pub async fn default_cli(
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
        yolo: bool,
    ) -> anyhow::Result<Self> {
        let mode = Self::initial_mode(cfg, yolo);
        Self::default_cli_with_approver(cfg, provider, model_override, approver(), mode).await
    }

    /// Startup permission mode: `--yolo` wins, then `agent.permission_mode`,
    /// then the `Edit` default.
    pub fn initial_mode(cfg: &crate::config::Config, yolo: bool) -> crate::tools::PermissionMode {
        if yolo {
            return crate::tools::PermissionMode::Yolo;
        }
        cfg.agent
            .permission_mode
            .as_deref()
            .and_then(crate::tools::PermissionMode::parse)
            .unwrap_or(crate::tools::PermissionMode::Edit)
    }

    /// Mode-aware constructor for the CLI: `Yolo` implies the permissive
    /// approver, everything else keeps the interactive gate.
    pub async fn default_cli_mode(
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
        mode: crate::tools::PermissionMode,
    ) -> anyhow::Result<Self> {
        let a = approver();
        Self::default_cli_with_approver(cfg, provider, model_override, a, mode).await
    }

    /// Resolve provider settings (key included) + the actionable hint when no
    /// credential is available. Shared by every constructor.
    fn resolved_settings(
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
    ) -> anyhow::Result<(crate::llm::ProviderSettings, String, Option<String>)> {
        let resolved = cfg.resolve(provider, model_override)?;
        let mut settings = resolved.settings;
        let hint = match cfg.api_key_for(&resolved.nick) {
            Ok(key) => {
                settings.api_key = key;
                None
            }
            Err(error) => Some(error.to_string()),
        };
        Ok((settings, resolved.nick, hint))
    }

    /// Wrap the wire provider with the retry policy from config.
    fn provider_arc(
        cfg: &crate::config::Config,
        settings: crate::llm::ProviderSettings,
    ) -> anyhow::Result<Arc<dyn Provider>> {
        let inner = crate::llm::build_provider(&settings)?;
        Ok(Arc::new(crate::llm::RetryProvider::new(
            inner,
            cfg.agent.max_retries.unwrap_or(3),
        )))
    }

    /// Assemble an agent around an already-built provider + tool registry.
    /// Shared by the constructors so a provider/model switch can reuse the live
    /// registry — MCP servers are provider-agnostic and must not be
    /// re-handshaked (that was the multi-second stall on every switch).
    fn assemble(
        wrapped: Arc<dyn Provider>,
        registry: ToolRegistry,
        ctx: ToolCtx,
        cfg: &crate::config::Config,
        nick: String,
        auth_hint: Option<String>,
    ) -> Self {
        let max_rounds = cfg.agent.max_rounds.unwrap_or(DEFAULT_MAX_ROUNDS);
        // Project instructions ride in the system prompt (and therefore reach
        // sub-agents too). `[agent] instructions = false` opts out.
        let instructions = if cfg.agent.instructions.unwrap_or(true) {
            instructions::discover(&ctx.cwd)
        } else {
            instructions::Instructions::default()
        };
        let skills = Arc::new(skills::discover(&ctx.cwd));
        let registry = registry.with_skills(skills.clone());
        // instructions first, then the skill catalog: both are system context,
        // but only the catalog's bodies are lazy
        let mut extra = instructions.render().unwrap_or_default();
        if let Some(cat) = skills::catalog(&skills) {
            extra.push_str(&cat);
        }
        let system = system_prompt_with(&ctx.cwd, (!extra.is_empty()).then_some(extra.as_str()));
        let mut agent = Self::with_parallel(
            wrapped,
            registry,
            ctx,
            Some(system),
            max_rounds,
            DEFAULT_MAX_CONTEXT_TOKENS,
            cfg.agent.max_parallel_tools.unwrap_or(DEFAULT_MAX_PARALLEL),
        )
        .with_feedback(cfg.agent.feedback_command.clone());
        agent.max_parallel_agents = cfg
            .agent
            .max_parallel_agents
            .unwrap_or(DEFAULT_MAX_PARALLEL)
            .max(1);
        agent.max_usd_per_task = cfg.agent.max_usd_per_task;
        agent.price = cfg.price_for(&agent.provider_model()).cloned();
        agent.instructions = instructions;
        agent.preferences = Some(Default::default());
        agent.skills = skills;
        agent.hooks = hooks::Hooks::from_cfg(cfg);
        agent.nick = nick;
        agent.auth_hint = auth_hint;
        agent.refresh_capabilities(cfg);
        agent
    }

    /// Budget the configured fallback model would get, with its provenance
    /// (`/context` must not imply the current model's window applies after a
    /// switch). `None` when auto-fallback is off or no fallback is configured.
    pub fn fallback_budget(&self) -> Option<(String, u64, String)> {
        let cfg = self.fallback_cfg.as_ref()?;
        let to = cfg.agent.fallback.as_deref()?;
        let (nick, model) = to
            .split_once('/')
            .filter(|(_, model)| !model.trim().is_empty())?;
        let budget = ContextBudget::resolve(cfg, nick, model);
        Some((format!("{nick}/{model}"), budget.effective, budget.source))
    }

    /// Refresh all model-dependent routing snapshots between tasks without
    /// rebuilding the transport, transcript, MCP registry or approval state.
    pub(super) fn refresh_capabilities(&mut self, cfg: &crate::config::Config) {
        let model = self.provider_model();
        self.compaction_settings = cfg.compaction.clone();
        self.context_budget = ContextBudget::resolve(cfg, &self.nick, &model);
        self.provider
            .set_max_tokens(self.context_budget.request_max_tokens());
        self.vision = model_vision(cfg, &self.nick, &model);
        self.configure_routing(cfg);
    }

    pub(super) fn configure_routing(&mut self, cfg: &crate::config::Config) {
        let config = Arc::new(cfg.clone());
        self.ctx.subagent = None;
        let mut runner = SubAgentRunnerImpl::new(
            self.provider.clone(),
            self.ctx.clone(),
            self.history.system.clone().unwrap_or_default(),
            self.max_rounds,
            self.context_budget.effective,
        );
        runner.config = Some((config.clone(), self.nick.clone()));
        self.ctx.subagent = Some(Arc::new(runner));
        self.fallback_cfg = cfg.agent.auto_fallback.then_some(config);
    }

    /// Re-discover instructions and skills and rebuild the sub-agent with the
    /// same tool root. The UI owns the shared permission cell and reviewer.
    pub(crate) fn for_project(
        &self,
        cfg: &crate::config::Config,
        cwd: &std::path::Path,
    ) -> anyhow::Result<Self> {
        if !cwd.is_absolute() || !cwd.is_dir() {
            anyhow::bail!("Project unavailable · {}", cwd.display());
        }
        std::fs::read_dir(cwd)?;
        let mut ctx = crate::tools::tool_ctx(
            &cfg.tools,
            cwd,
            self.ctx.approver.clone(),
            self.ctx.permission.get(),
        );
        // An explicitly selected project confines file tools and command
        // working directories. Never widen a narrower configured sandbox.
        let project = cwd.canonicalize()?;
        ctx.sandbox_root = Some(match ctx.sandbox_root {
            Some(root)
                if cfg
                    .tools
                    .sandbox_root
                    .as_deref()
                    .is_some_and(|p| std::path::Path::new(p).is_relative())
                    && root.canonicalize()?.starts_with(&project) =>
            {
                root
            }
            Some(root) if !project.starts_with(root.canonicalize()?) => {
                anyhow::bail!(
                    "Project outside configured file access root · {}",
                    root.display()
                );
            }
            _ => cwd.to_owned(),
        });
        ctx.permission = self.ctx.permission.clone();
        ctx.reviewer = self.ctx.reviewer.clone();
        ctx.checkpointing = self.ctx.checkpointing.clone();
        let registry = self
            .registry
            .clone()
            .replace_where(|name| name == "use_skill", Vec::new());
        Ok(Self::assemble(
            self.provider.clone(),
            registry,
            ctx,
            cfg,
            self.nick.clone(),
            self.auth_hint.clone(),
        ))
    }

    /// Rebuild the provider locally, reusing the registered tools and session tool context.
    pub fn rebuilt_with(
        &self,
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
    ) -> anyhow::Result<Self> {
        let (settings, nick, hint) = Self::resolved_settings(cfg, provider, model_override)?;
        let wrapped = Self::provider_arc(cfg, settings)?;
        Ok(Self::assemble(
            wrapped,
            self.registry.clone(),
            self.ctx.clone(),
            cfg,
            nick,
            hint,
        ))
    }

    /// Like [`Agent::default_cli`], but the caller supplies the approver and permission mode.
    pub async fn default_cli_with_approver(
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
        given_approver: Arc<dyn crate::tools::Approver>,
        mode: crate::tools::PermissionMode,
    ) -> anyhow::Result<Self> {
        let mut agent =
            Self::local_cli_with_approver(cfg, provider, model_override, given_approver, mode)?;
        if let Some(hint) = agent.auth_hint() {
            eprintln!("warning: {hint}");
        }
        let tools = crate::mcp::load_mcp_tools(
            &cfg.mcp,
            std::time::Duration::from_secs(crate::mcp::MCP_CALL_TIMEOUT_SECS),
        )
        .await;
        agent.install_mcp_tools(tools);
        Ok(agent)
    }

    /// Prepare a CLI agent with built-in tools and project skills.
    pub(crate) fn local_cli_with_approver(
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
        given_approver: Arc<dyn crate::tools::Approver>,
        mode: crate::tools::PermissionMode,
    ) -> anyhow::Result<Self> {
        let (settings, nick, auth_hint) = Self::resolved_settings(cfg, provider, model_override)?;
        let wrapped = Self::provider_arc(cfg, settings)?;
        let registry = ToolRegistry::builtin();
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let ctx = crate::tools::tool_ctx(&cfg.tools, &cwd, given_approver, mode);
        Ok(Self::assemble(wrapped, registry, ctx, cfg, nick, auth_hint))
    }

    /// Install (or replace) the tools discovered for this session. A reconnect
    /// or a `list_changed` refresh hands over the whole catalog, so the
    /// previous MCP tools — and the two resource/prompt readers — are dropped
    /// first; otherwise a second install would register the same name twice.
    pub(crate) fn install_mcp_tools(&mut self, tools: Vec<Arc<dyn crate::tools::Tool>>) {
        self.registry = std::mem::take(&mut self.registry)
            .replace_where(|name| name.starts_with("mcp_"), tools);
    }

    /// Diagnose provider reachability and model validity by sending a non-streaming
    /// request with no tools. Leaves history and usage untouched.
    pub async fn probe(&mut self) -> Result<(), AgentError> {
        Self::probe_provider(self.provider.clone()).await
    }

    pub(super) async fn probe_provider(provider: Arc<dyn Provider>) -> Result<(), AgentError> {
        let req = LlmRequest {
            messages: vec![Message::user("ping")],
            tools: vec![],
        };
        provider.complete(req).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Agent, ContextBudget, DEFAULT_MAX_CONTEXT_TOKENS};

    #[test]
    fn communication_replay_only_changes_the_reporting_rules() {
        let before = include_str!("../../tests/communication/before.txt");
        let unchanged = before
            .trim_end()
            .strip_suffix("- Answer in the user's language. Keep replies tight; no filler.")
            .unwrap();
        let rules = include_str!("communication.md").trim();
        let expected = format!("{unchanged}{rules}");
        let cwd = std::path::Path::new("/work/sync");
        assert_eq!(super::system_prompt_with(cwd, None), expected);
        let project = "\n\n# Project instructions\n请提供详细操作步骤与原始输出。";
        assert_eq!(
            super::system_prompt_with(cwd, Some(project)),
            format!("{expected}{project}")
        );
    }

    #[tokio::test]
    async fn project_selection_reloads_instructions_and_never_broadens_file_access() {
        use crate::tools::{file::ReadFile, PermissionMode, Tool};
        let mut cfg: crate::config::Config = toml::from_str(
            r#"
[providers.fixture]
type="openai"
model="test"
no_auth=true
"#,
        )
        .unwrap();
        let root = std::env::temp_dir().join(format!(
            "kazi-project-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = root.join("project");
        std::fs::create_dir_all(project.join("narrow")).unwrap();
        std::fs::write(project.join("AGENTS.md"), "selected project marker").unwrap();
        std::fs::write(project.join("same.txt"), "selected contents").unwrap();
        std::fs::write(root.join("same.txt"), "outside").unwrap();
        let agent = Agent::local_cli_with_approver(
            &cfg,
            Some("fixture"),
            None,
            super::approver(),
            PermissionMode::Edit,
        )
        .unwrap();
        let selected = agent.for_project(&cfg, &project).unwrap();
        let prompt = selected.history.system.as_deref().unwrap();
        assert!(prompt.contains("selected project marker"));
        assert!(prompt.contains(&project.display().to_string()));
        assert_eq!(
            ReadFile
                .run(&serde_json::json!({"path":"same.txt"}), &selected.ctx)
                .await
                .unwrap(),
            "1: selected contents\n"
        );
        assert!(ReadFile
            .run(&serde_json::json!({"path":"../same.txt"}), &selected.ctx)
            .await
            .is_err());
        cfg.tools.sandbox_root = Some("narrow".into());
        let narrow = agent.for_project(&cfg, &project).unwrap();
        assert_eq!(narrow.ctx.sandbox_root, Some(project.join("narrow")));
        cfg.tools.sandbox_root = Some(project.display().to_string());
        assert!(agent.for_project(&cfg, &root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn discovered_limits_use_only_the_full_route_and_respect_manual_overrides() {
        let mut cfg: crate::config::Config = toml::from_str(
            r#"
[models."a/vendor/model"]
context_tokens=16000
[models."vendor/model"]
context_tokens=32000
[models."model"]
context_tokens=48000
[agent]
max_context_tokens=64000
"#,
        )
        .unwrap();
        let info = crate::llm::ModelInfo {
            id: "vendor/model".into(),
            context_tokens: Some(128000),
            max_input_tokens: Some(100000),
            ..Default::default()
        };
        cfg.capabilities.insert("a/vendor/model".into(), info);
        assert_eq!(
            ContextBudget::resolve(&cfg, "a", "vendor/model").effective,
            16000
        );
        assert_eq!(
            ContextBudget::resolve(&cfg, "b", "vendor/model").effective,
            32000
        );
        assert_eq!(
            ContextBudget::resolve(&cfg, "a", "other/model").effective,
            48000
        );
        cfg.models.clear();
        assert_eq!(
            ContextBudget::resolve(&cfg, "a", "vendor/model").effective,
            64000
        );
        cfg.agent.max_context_tokens = None;
        let budget = ContextBudget::resolve(&cfg, "a", "vendor/model");
        assert_eq!(budget.effective, 100000);
        assert!(
            budget.source.contains("a/vendor/model") && budget.source.contains("max_input_tokens")
        );
        for (nick, model) in [("b", "vendor/model"), ("a", "model"), ("a", "other/model")] {
            assert_eq!(
                ContextBudget::resolve(&cfg, nick, model).effective,
                DEFAULT_MAX_CONTEXT_TOKENS
            );
        }
    }

    #[test]
    fn refreshed_catalog_updates_current_and_backup_without_changing_provider() {
        let mut cfg: crate::config::Config = toml::from_str(
            r#"
[agent]
instructions=false
auto_fallback=true
fallback="backup/b/m"
[providers.main]
type="openai"
model="a/m"
no_auth=true
[providers.backup]
type="openai"
model="b/m"
no_auth=true
vision=true
"#,
        )
        .unwrap();
        let row = |id: &str, tokens: u64| crate::llm::ModelInfo {
            id: id.into(),
            context_tokens: Some(tokens),
            vision: Some(false),
            ..Default::default()
        };
        cfg.capabilities
            .insert("main/a/m".into(), row("a/m", 128000));
        cfg.capabilities
            .insert("backup/b/m".into(), row("b/m", 64000));
        let mut agent = Agent::local_cli_with_approver(
            &cfg,
            Some("main"),
            Some("a/m"),
            super::approver(),
            crate::tools::PermissionMode::ReadOnly,
        )
        .unwrap();
        let original = agent.provider.clone();
        assert_eq!(agent.max_context_tokens(), 128000);
        assert_eq!(agent.vision, Some(false));
        assert_eq!(agent.fallback_budget().unwrap().1, 64000);
        cfg.capabilities.insert(
            "main/a/m".into(),
            crate::llm::ModelInfo {
                id: "a/m".into(),
                max_input_tokens: Some(81920),
                vision: Some(true),
                ..Default::default()
            },
        );
        cfg.capabilities
            .insert("backup/b/m".into(), row("b/m", 96000));
        agent.refresh_capabilities(&cfg);
        assert!(std::sync::Arc::ptr_eq(&agent.provider, &original));
        assert_eq!(agent.max_context_tokens(), 81920);
        assert_eq!(agent.vision, Some(true));
        assert_eq!(agent.fallback_budget().unwrap().1, 96000);
        let backup = agent
            .rebuilt_with(&cfg, Some("backup"), Some("b/m"))
            .unwrap();
        assert_eq!(backup.max_context_tokens(), 96000);
        assert_eq!(backup.vision, Some(true));
        cfg.capabilities.clear();
        agent.refresh_capabilities(&cfg);
        assert_eq!(agent.provider_model(), "a/m");
        assert_eq!(agent.max_context_tokens(), DEFAULT_MAX_CONTEXT_TOKENS);
        assert_eq!(agent.vision, None);
    }

    #[test]
    fn context_budget_model_beats_agent_beats_default() {
        let cfg: crate::config::Config = toml::from_str(
            r#"[models."m1"]
context_tokens = 200_000
[agent]
max_context_tokens = 32_000"#,
        )
        .unwrap();
        assert_eq!(
            ContextBudget::resolve(&cfg, "nick", "m1").effective,
            200_000
        );
        assert_eq!(
            ContextBudget::resolve(&cfg, "nick", "gateway/m1").effective,
            200_000,
            "a gateway id matches on its last segment"
        );
        assert_eq!(
            ContextBudget::resolve(&cfg, "nick", "other").effective,
            32_000
        );
        let bare: crate::config::Config = toml::from_str("").unwrap();
        assert_eq!(
            ContextBudget::resolve(&bare, "nick", "m1").effective,
            DEFAULT_MAX_CONTEXT_TOKENS
        );
    }
}
