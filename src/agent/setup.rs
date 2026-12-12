use std::sync::Arc;

use crate::llm::{LlmRequest, Message, Provider};
use crate::tools::{ToolCtx, ToolRegistry};

use super::{
    console, hooks, instructions, skills, Agent, AgentError, DEFAULT_MAX_CONTEXT_TOKENS,
    DEFAULT_MAX_PARALLEL, DEFAULT_MAX_ROUNDS,
};

/// Approver selection: terminal prompt by default, blanket yes with `--yolo`.
fn approver(yolo: bool) -> Arc<dyn crate::tools::Approver> {
    if yolo {
        Arc::new(crate::tools::AutoApprover)
    } else {
        Arc::new(console::StdinApprover::default())
    }
}

/// Context budget precedence: the model's own window
/// (`[models."<model>"] context_tokens`), then the global
/// `agent.max_context_tokens`, then the built-in default. A 200k-window
/// model must not have its memory trimmed by the 60k global default.
fn context_budget(cfg: &crate::config::Config, model: &str) -> u64 {
    context_budget_source(cfg, model).0
}

/// Same precedence, plus where the number came from: `/context` prints the
/// source so two models never look like they share one implicit budget.
pub(super) fn context_budget_source(cfg: &crate::config::Config, model: &str) -> (u64, String) {
    if let Some(tokens) = cfg.model_cfg_for(model).and_then(|m| m.context_tokens) {
        // gateway ids match on their last segment (see `model_cfg_for`)
        let key = model.rsplit('/').next().unwrap_or(model);
        return (tokens, format!("models.\"{key}\".context_tokens"));
    }
    match cfg.agent.max_context_tokens {
        Some(tokens) => (tokens, "agent.max_context_tokens".to_string()),
        None => (DEFAULT_MAX_CONTEXT_TOKENS, "built-in default".to_string()),
    }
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
    pub(super) static SUB_EVENTS: tokio::sync::mpsc::UnboundedSender<super::AgentEvent>;
}

fn report_sub(event: super::AgentEvent) {
    let _ = SUB_EVENTS.try_with(|events| {
        let _ = events.send(event);
    });
}

#[async_trait::async_trait]
impl crate::tools::subagent::SubAgentRunner for SubAgentRunnerImpl {
    async fn run_sub(&self, prompt: &str, read_only: bool) -> Result<String, String> {
        self.run_selected(prompt, read_only, None, None).await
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
        preset: Option<&str>,
    ) -> Result<String, String> {
        const REPORT_CAP: usize = 4_000;
        let mut provider = self.provider.clone();
        let mut window = self.max_context_tokens;
        let mut id = provider.model_hint();
        let mut effort = "inherited".to_owned();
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
            let mut settings = cfg.as_ref().clone();
            if let Some(preset) = preset.or(cfg
                .agent
                .delegate_preset
                .as_deref()
                .filter(|name| !name.is_empty()))
            {
                if !cfg.preset_names().iter().any(|name| name == preset) {
                    return Err(format!("Unknown delegate preset `{preset}`"));
                }
                settings.agent.preset = Some(preset.to_owned());
            }
            effort = settings.active_preset().0;
            if target != current || effort != cfg.active_preset().0 {
                let mut selected = settings
                    .settings_for_nick(target_nick)
                    .map_err(|error| error.to_string())?;
                selected.model = target_model.to_owned();
                provider =
                    Agent::provider_arc(&settings, selected).map_err(|error| error.to_string())?;
            }
            window = context_budget(cfg, target_model);
            id = target.to_owned();
            price = cfg.price_for(target_model).cloned();
            budget = cfg.agent.max_usd_per_task;
        } else if model.is_some() || preset.is_some() {
            return Err("No model configuration for this delegate".into());
        }
        // `derive` gives the sub-agent its OWN permission cell: a read-only
        // sub-task must not rewrite the parent session's mode (it used to).
        let mode = if read_only {
            crate::tools::PermissionMode::ReadOnly
        } else {
            self.base_ctx.permission.get()
        };
        let mut ctx = self.base_ctx.derive(mode);
        ctx.subagent = None; // delegation cannot nest
        ctx.checkpointing = None; // sub-agent edits are not a /undo epoch
        ctx.todos = None; // its plan is its own
        ctx.reviewer = None;
        ctx.approver = crate::tools::subagent::scope_approver(&ctx.approver);
        let mut sub = Agent::with_parallel(
            provider,
            crate::tools::ToolRegistry::builtin(),
            ctx,
            Some(self.system.clone()),
            self.max_rounds.clamp(1, 12),
            window,
            4,
        );
        sub.set_price(price);
        sub.max_usd_per_task = budget;
        report_sub(super::AgentEvent::SubAgentStarted {
            model: id.clone(),
            preset: effort,
        });
        let mut latency = 0;
        let mut first = None;
        let result = sub
            .run_task(prompt, |event| {
                if let super::AgentEvent::RoundDone {
                    round,
                    latency_ms,
                    ttft_ms,
                    ..
                } = event
                {
                    latency += latency_ms;
                    if round == 1 {
                        first = ttft_ms;
                    }
                }
            })
            .await;
        report_sub(super::AgentEvent::SubAgentDone {
            model: id,
            success: result.is_ok(),
            usage: sub.usage(),
            cost_usd: sub.cost_usd(),
            latency_ms: latency,
            ttft_ms: first,
        });
        match result {
            Ok(text) => {
                let total = text.chars().count();
                Ok(if total > REPORT_CAP {
                    text.chars().take(REPORT_CAP).collect::<String>()
                        + "\n[…sub-agent report truncated]"
                } else {
                    text
                })
            }
            Err(e) => Err(format!("sub-agent failed: {e}")),
        }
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
         - Independent tool calls belong in the SAME round (they run in parallel);\n\
         only sequence a call when it really needs an earlier result.\n\
         - Read files before modifying them. Prefer the file tools over running\n\
           commands for pure inspection.\n\
         - If a tool fails, adjust its inputs or take another approach — never\n\
           repeat a failing call unchanged.\n\
         - Answer in the user's language. Keep replies tight; no filler.",
        cwd.display()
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
        Self::default_cli_with_approver(cfg, provider, model_override, approver(yolo), mode).await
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
        let a = approver(mode == crate::tools::PermissionMode::Yolo);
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
        let (max_context_tokens, budget_source) = context_budget_source(cfg, &wrapped.model_hint());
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
            max_context_tokens,
            cfg.agent.max_parallel_tools.unwrap_or(DEFAULT_MAX_PARALLEL),
        )
        .with_feedback(cfg.agent.feedback_command.clone());
        agent.preset = cfg.active_preset().0;
        agent.max_usd_per_task = cfg.agent.max_usd_per_task;
        agent.price = cfg.price_for(&agent.provider_model()).cloned();
        agent.vision = cfg.providers.get(&nick).and_then(|e| e.vision);
        agent.instructions = instructions;
        agent.skills = skills;
        agent.hooks = hooks::Hooks::from_cfg(cfg);
        agent.nick = nick;
        agent.auth_hint = auth_hint;
        agent.budget_source = budget_source;
        agent.configure_routing(cfg);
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
        let (tokens, source) = context_budget_source(cfg, model);
        Some((format!("{nick}/{model}"), tokens, source))
    }

    pub(super) fn configure_routing(&mut self, cfg: &crate::config::Config) {
        let config = Arc::new(cfg.clone());
        self.ctx.subagent = None;
        let mut runner = SubAgentRunnerImpl::new(
            self.provider.clone(),
            self.ctx.clone(),
            self.history.system.clone().unwrap_or_default(),
            self.max_rounds,
            self.max_context_tokens,
        );
        runner.config = Some((config.clone(), self.nick.clone()));
        self.ctx.subagent = Some(Arc::new(runner));
        self.fallback_cfg = cfg.agent.auto_fallback.then_some(config);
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
    use super::{context_budget, DEFAULT_MAX_CONTEXT_TOKENS};

    #[test]
    fn context_budget_model_beats_agent_beats_default() {
        let cfg: crate::config::Config = toml::from_str(
            r#"[models."m1"]
context_tokens = 200_000
[agent]
max_context_tokens = 32_000"#,
        )
        .unwrap();
        assert_eq!(context_budget(&cfg, "m1"), 200_000);
        assert_eq!(
            context_budget(&cfg, "gateway/m1"),
            200_000,
            "a gateway id matches on its last segment"
        );
        assert_eq!(context_budget(&cfg, "other"), 32_000);
        let bare: crate::config::Config = toml::from_str("").unwrap();
        assert_eq!(context_budget(&bare, "m1"), DEFAULT_MAX_CONTEXT_TOKENS);
    }
}
