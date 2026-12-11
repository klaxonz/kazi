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
    cfg.model_cfg_for(model)
        .and_then(|m| m.context_tokens)
        .or(cfg.agent.max_context_tokens)
        .unwrap_or(DEFAULT_MAX_CONTEXT_TOKENS)
}

/// Sub-agent factory backing the `delegate` tool: same provider, a fresh
/// (short) history, and an isolated tool context.
pub struct SubAgentRunnerImpl {
    provider: Arc<dyn Provider>,
    base_ctx: crate::tools::ToolCtx,
    system: String,
    max_rounds: u32,
    max_context_tokens: u64,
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
        }
    }
}

#[async_trait::async_trait]
impl crate::tools::subagent::SubAgentRunner for SubAgentRunnerImpl {
    async fn run_sub(&self, prompt: &str, read_only: bool) -> Result<String, String> {
        const REPORT_CAP: usize = 4_000;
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
        ctx.staged = None; // staging belongs to the main conversation's review
                           // Its prompts are labelled so the human never confuses a nested
                           // approval with their own task.
        ctx.approver = crate::tools::subagent::scope_approver(&ctx.approver);
        let mut sub = Agent::with_parallel(
            self.provider.clone(),
            crate::tools::ToolRegistry::builtin(),
            ctx,
            Some(self.system.clone()),
            self.max_rounds.clamp(1, 12),
            self.max_context_tokens,
            4,
        );
        match sub.run_task(prompt, |_| {}).await {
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
            Err(e) => {
                let env_name = cfg
                    .key_sources(&resolved.nick)
                    .map(|(env, _, _)| env)
                    .unwrap_or_default();
                eprintln!("warning: {e}");
                eprintln!("         fix it with: kazi auth set {}", resolved.nick);
                Some(format!(
                    "no usable key for `{nick}`: run `kazi auth set {nick}`{env} — then reconnect this session with /provider {nick}",
                    nick = resolved.nick,
                    env = if env_name.is_empty() {
                        String::new()
                    } else {
                        format!(" (or export {env_name})")
                    },
                ))
            }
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
        mut ctx: ToolCtx,
        cfg: &crate::config::Config,
        nick: String,
        auth_hint: Option<String>,
    ) -> Self {
        let max_rounds = cfg.agent.max_rounds.unwrap_or(DEFAULT_MAX_ROUNDS);
        let max_context_tokens = context_budget(cfg, &wrapped.model_hint());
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
        let runner = Arc::new(SubAgentRunnerImpl::new(
            wrapped.clone(),
            ctx.clone(),
            system.clone(),
            max_rounds,
            max_context_tokens,
        ));
        ctx.subagent = Some(runner);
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
        agent.vision = cfg.providers.get(&agent.nick).and_then(|e| e.vision);
        agent.instructions = instructions;
        agent.skills = skills;
        agent.hooks = hooks::Hooks::from_cfg(cfg);
        agent.nick = nick;
        agent.auth_hint = auth_hint;
        agent
    }

    /// Rebuild for a provider/model switch: same tool registry, same cwd, no
    /// MCP re-handshake, no config re-read of everything else.
    pub async fn rebuilt_with(
        &self,
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
        given_approver: Arc<dyn crate::tools::Approver>,
        mode: crate::tools::PermissionMode,
    ) -> anyhow::Result<Self> {
        let (settings, nick, hint) = Self::resolved_settings(cfg, provider, model_override)?;
        let wrapped = Self::provider_arc(cfg, settings)?;
        let mut ctx = self.ctx.clone();
        ctx.approver = given_approver;
        ctx.permission = crate::tools::Permission::new(mode);
        Ok(Self::assemble(
            wrapped,
            self.registry.clone(),
            ctx,
            cfg,
            nick,
            hint,
        ))
    }

    /// Like [`Agent::default_cli`], but the caller supplies the approver —
    /// the TUI injects a channel-based one so prompts never touch stdin —
    /// and the startup permission mode.
    pub async fn default_cli_with_approver(
        cfg: &crate::config::Config,
        provider: Option<&str>,
        model_override: Option<&str>,
        given_approver: Arc<dyn crate::tools::Approver>,
        mode: crate::tools::PermissionMode,
    ) -> anyhow::Result<Self> {
        let (settings, nick, auth_hint) = Self::resolved_settings(cfg, provider, model_override)?;
        let wrapped = Self::provider_arc(cfg, settings)?;
        let mut registry = crate::tools::ToolRegistry::builtin();
        for tool in crate::mcp::load_mcp_tools(
            &cfg.mcp,
            std::time::Duration::from_secs(crate::mcp::MCP_CALL_TIMEOUT_SECS),
        )
        .await
        {
            registry = registry.register(tool);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let ctx = crate::tools::tool_ctx(&cfg.tools, &cwd, given_approver, mode);
        Ok(Self::assemble(wrapped, registry, ctx, cfg, nick, auth_hint))
    }

    /// Minimal provider reachability/model-validity probe: one non-streaming
    /// round with a trivial prompt and no tools. Used by `/model` (and any
    /// embedder) to verify a model name BEFORE switching, since an invalid
    /// name otherwise surfaces only on the next real call. Never touches
    /// history or usage.
    pub async fn probe(&mut self) -> Result<(), AgentError> {
        let req = LlmRequest {
            messages: vec![Message::user("ping")],
            tools: vec![],
        };
        self.provider.complete(req).await?;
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
