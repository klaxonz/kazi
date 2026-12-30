//! Configuration layer: one TOML file, many providers, actionable errors.
//!
//! Precedence for provider/model selection (highest first):
//! 1. CLI flags (`--provider`, `--model`)
//! 2. env overrides (`KAZI_PROVIDER`, `KAZI_MODEL`)
//! 3. top-level config keys (`provider = "..."`)
//! 4. the first `[providers.*]` entry in file order
//!
//! API keys never live in the file — entries name an env var
//! (`api_key_env`), and the value must be present in the environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::llm::{ProviderKind, ProviderSettings, Tuning};

pub mod compaction;
pub(crate) mod model_settings;
mod reading;
pub use reading::{Density, Fields, Reading, Stats, Timestamps};

/// Session state can be isolated from the platform profile for a disposable
/// workspace. Config, provider authentication and global instructions stay
/// on their normal paths. Ignore relative overrides so changing directory
/// cannot silently redirect an active conversation.
pub(crate) fn state_dir() -> Option<PathBuf> {
    std::env::var_os("KAZI_STATE_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::data_dir().map(|d| d.join("kazi")))
}

pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("KAZI_CONFIG") {
        return PathBuf::from(p);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kazi")
        .join("config.toml")
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error(
        "no config file at {path}\n  →  create one with: kazi config --init\n  →  or point KAZI_CONFIG at a file"
    )]
    Missing { path: PathBuf },
    #[error("cannot parse config {path}:\n{msg}")]
    Parse { path: PathBuf, msg: String },
    #[error("provider `{nick}`: {msg}")]
    BadProvider { nick: String, msg: String },
    #[error("no [providers.*] entries configured\n  →  create a config with: kazi config --init")]
    NoProviders,
    #[error("unknown provider `{0}` — configured are: {1}")]
    Unknown(String, String),
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Config {
    /// Provider used when neither flags nor env override; absent = first entry.
    pub provider: Option<String>,
    pub agent: AgentCfg,
    pub compaction: compaction::Settings,
    pub tools: ToolsCfg,
    /// Terminal appearance and default tool display.
    pub ui: UiCfg,
    /// MCP stdio servers to bridge as tools (`[mcp.servers.<nick>]`).
    pub mcp: McpCfg,
    /// Token prices (`[usage.prices."<model>"]`) for `/cost`.
    pub usage: UsageCfg,
    /// Per-model overrides (`[models."<model>"]`), keyed like the pricing
    /// table: the bare model id (a gateway id falls back to its last
    /// segment). Holds knobs that only make sense per model.
    pub models: BTreeMap<String, ModelCfg>,
    /// Live provider metadata, indexed by exact provider/model route.
    #[serde(skip)]
    pub capabilities: BTreeMap<String, crate::llm::ModelInfo>,
    #[serde(skip)]
    pub cached_routes: std::collections::BTreeSet<String>,
    /// nickname → entry; BTreeMap keeps stable ordering for errors and `first`.
    pub providers: BTreeMap<String, ProviderEntry>,
    /// `[[hooks]]`: project commands around tool calls and tasks.
    pub hooks: Vec<HookCfg>,
}

/// `[models."<model>"]` — per-model facts kazi cannot guess.
#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct ModelCfg {
    /// The model's real context window in tokens. Without this the global
    /// `agent.max_context_tokens` (default 60k) applies — a 200k-window
    /// model should not have half its memory trimmed by a default.
    pub context_tokens: Option<u64>,
    /// Explicit selections only. Never inherited from a model with the same suffix.
    pub reasoning_effort: Option<String>,
    /// Only for a route whose provider documents this field as a public summary.
    pub reasoning_content_is_summary: bool,
    pub max_output_tokens: Option<u32>,
}

/// One `[[hooks]]` entry.
#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct HookCfg {
    /// `pre_tool` | `post_tool` | `post_task`.
    pub event: String,
    pub command: String,
    pub timeout_secs: Option<u64>,
    /// `deny` (default for pre_tool) or `warn`.
    pub on_failure: Option<String>,
}

/// How tool calls are displayed. The cycle also defines the settings menu order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolDisplay {
    #[default]
    Smart,
    Detailed,
    Compact,
    Hidden,
}

impl ToolDisplay {
    pub const ALL: [Self; 4] = [Self::Smart, Self::Detailed, Self::Compact, Self::Hidden];

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Detailed => "detailed",
            Self::Compact => "compact",
            Self::Hidden => "hidden",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Smart => "Smart",
            Self::Detailed => "Detailed",
            Self::Compact => "Compact",
            Self::Hidden => "Hidden",
        }
    }
}

/// Presentation of public model summaries. This has no effect on requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SummaryDisplay {
    #[default]
    Auto,
    Expanded,
    Hidden,
}

impl SummaryDisplay {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Expanded, Self::Hidden];

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Expanded => "expanded",
            Self::Hidden => "hidden",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Expanded => "Expanded",
            Self::Hidden => "Hidden",
        }
    }
}

/// What Enter does for an ordinary draft while a model turn is running.
/// Destructive interruption always requires an explicit per-message choice.
#[derive(Debug, Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BusyEnter {
    #[default]
    Queue,
    Steer,
}

/// Appearance and default verbosity of the full-screen TUI.
#[derive(Debug, Deserialize, Default, Clone)]
#[serde(from = "UiSettings")]
pub struct UiCfg {
    /// Colour theme: `dark` (default), `light`, `mono`.
    pub theme: Option<String>,
    /// Initial display mode. Ctrl+O only changes the running session.
    pub tools: ToolDisplay,
    /// Initial summary visibility. Alt+S only changes the running session.
    pub summaries: SummaryDisplay,
    pub busy_enter: BusyEnter,
    pub reading: Reading,
    /// User-defined bindings are validated together by the TUI. A bad
    /// binding must not prevent loading the user's other settings.
    pub keys: Option<toml::Value>,
    /// Legacy value, read only when tools is omitted.
    pub details: Option<bool>,
    /// Ring the terminal bell when a task finishes (default false).
    pub bell: Option<bool>,
    /// Show the workspace sidebar on wide terminals (`Ctrl+B` / `/sidebar` toggles, default false).
    pub sidebar: Option<bool>,
}

#[derive(Deserialize)]
struct UiSettings {
    theme: Option<String>,
    tools: Option<ToolDisplay>,
    #[serde(default)]
    summaries: SummaryDisplay,
    #[serde(default)]
    busy_enter: BusyEnter,
    #[serde(default)]
    reading: Reading,
    keys: Option<toml::Value>,
    details: Option<bool>,
    bell: Option<bool>,
    sidebar: Option<bool>,
}

impl From<UiSettings> for UiCfg {
    fn from(raw: UiSettings) -> Self {
        Self {
            tools: raw.tools.unwrap_or(match raw.details {
                Some(true) => ToolDisplay::Detailed,
                Some(false) => ToolDisplay::Compact,
                None => ToolDisplay::Smart,
            }),
            theme: raw.theme,
            summaries: raw.summaries,
            busy_enter: raw.busy_enter,
            reading: raw.reading,
            keys: raw.keys,
            details: raw.details,
            bell: raw.bell,
            sidebar: raw.sidebar,
        }
    }
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
pub struct McpCfg {
    /// nickname → server entry; each spawns a stdio MCP server process.
    pub servers: BTreeMap<String, McpServerEntry>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct McpServerEntry {
    /// stdio transport: executable to spawn (with `args`/`env`)
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// streamable-HTTP transport: MCP endpoint URL
    pub url: Option<String>,
    /// env var holding the bearer token for HTTP servers (`Authorization`)
    pub api_key_env: Option<String>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
pub struct AgentCfg {
    pub max_rounds: Option<u32>,
    pub max_context_tokens: Option<u64>,
    /// Concurrent tool executions within one round (default 4).
    pub max_parallel_tools: Option<usize>,
    /// Independent read-only agent runs (default 4). Writes always serialize.
    pub max_parallel_agents: Option<usize>,
    /// Provider retries for rate limits / 5xx / network errors (default 3).
    pub max_retries: Option<u32>,
    pub fallback: Option<String>,
    pub auto_fallback: bool,
    pub delegate_model: Option<String>,
    pub delegate_models: Vec<String>,
    /// Startup permission mode: "read-only" | "review" | "edit" (default) | "yolo".
    pub permission_mode: Option<String>,
    /// Check to run after a round that changed files (e.g.
    /// "cargo clippy --all-targets"); its output goes back to the model.
    pub feedback_command: Option<String>,
    /// Load `KAZI.md` / `AGENTS.md` project instructions into the system
    /// prompt (default true). `false` opts out entirely.
    pub instructions: Option<bool>,
    /// Stop the task between rounds once its accumulated cost exceeds this
    /// (USD). Requires `[usage.prices]` for the active model; without a price
    /// there is nothing to compare against, so the guard stays inert.
    pub max_usd_per_task: Option<f64>,
}

/// `[usage]`: what a token costs, so `/cost` can print money instead of
/// guesses. Prices are USD per 1M tokens and come from the user — kazi never
/// ships a table that silently goes stale.
#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
pub struct UsageCfg {
    /// model id → price entry.
    pub prices: BTreeMap<String, PriceCfg>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
pub struct PriceCfg {
    /// USD per 1M input tokens.
    pub input: Option<f64>,
    /// USD per 1M output tokens.
    pub output: Option<f64>,
    /// USD per 1M cached input tokens (defaults to `input`).
    pub cache_read: Option<f64>,
    /// USD per 1M cache-write tokens (defaults to `input`).
    pub cache_write: Option<f64>,
}

impl PriceCfg {
    /// Cost of one usage sample in USD, or `None` when the entry has no
    /// numbers at all (an empty table entry must not print $0.000).
    pub fn cost(&self, usage: &crate::llm::Usage) -> Option<f64> {
        let (input, output, cache_read, cache_write) = usage.totals();
        if self.input.is_none() && self.output.is_none() {
            return None;
        }
        let per_million = |tokens: u64, price: f64| tokens as f64 * price / 1_000_000.0;
        let in_price = self.input.unwrap_or(0.0);
        let total = per_million(input, in_price)
            + per_million(output, self.output.unwrap_or(0.0))
            + per_million(cache_read, self.cache_read.unwrap_or(in_price))
            + per_million(cache_write, self.cache_write.unwrap_or(in_price));
        Some(total)
    }
}

/// Per-session cost ledger (`/cost`): what the provider charged, priced with
/// the user's own table. Unknown prices stay `None` and are shown as tokens.
#[derive(Debug, Clone, Default)]
pub struct CostLedger {
    pub usage_total: crate::llm::Usage,
    /// USD accumulated for turns whose model had a price entry.
    pub usd: f64,
    /// True once at least one round was actually priced.
    pub priced: bool,
    /// model id → its accumulated usage and cost.
    pub by_model: BTreeMap<String, (crate::llm::Usage, f64)>,
}

impl Config {
    /// Prices configured for a model id, if any.
    pub fn price_for(&self, model: &str) -> Option<&PriceCfg> {
        self.usage.prices.get(model).or_else(|| {
            // a gateway id like `commandcode/deepseek/deepseek-v4-pro` should
            // match a price keyed on its last segment too
            model
                .rsplit('/')
                .next()
                .and_then(|tail| self.usage.prices.get(tail))
        })
    }

    /// Per-model entry for a model id, keyed like [`Config::price_for`].
    pub fn model_cfg_for(&self, model: &str) -> Option<&ModelCfg> {
        self.models.get(model).or_else(|| {
            // gateway ids match on their last segment, same as prices
            model
                .rsplit('/')
                .next()
                .and_then(|tail| self.models.get(tail))
        })
    }

    pub fn tuning_for(&self, nick: &str, model: &str) -> Tuning {
        let row = self.models.get(&format!("{nick}/{model}"));
        Tuning {
            reasoning_content_is_summary: row.is_some_and(|r| r.reasoning_content_is_summary),
            reasoning_effort: row
                .and_then(|r| r.reasoning_effort.clone())
                .filter(|s| !s.is_empty() && s != "default"),
            max_tokens: crate::agent::ContextBudget::resolve(self, nick, model)
                .request_max_tokens(),
            temperature: None,
        }
    }

    pub(crate) fn record_model_info(&mut self, nick: &str, rows: Vec<crate::llm::ModelInfo>) {
        let prefix = format!("{nick}/");
        self.capabilities.retain(|key, _| !key.starts_with(&prefix));
        self.cached_routes.retain(|key| !key.starts_with(&prefix));
        for row in rows {
            self.capabilities.insert(format!("{prefix}{}", row.id), row);
        }
    }

    /// "default" clears the override. "none" is an actual provider value.
    pub fn effort_names(&self, route: &str) -> Vec<String> {
        let mut names = vec!["default".to_owned()];
        if let Some(info) = self.capabilities.get(route) {
            names.extend(info.levels.iter().filter(|s| *s != "default").cloned());
        }
        names
    }
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
pub struct ToolsCfg {
    /// Sandboxes `list_dir`/`read_file`/`write_file` under this directory.
    pub sandbox_root: Option<String>,
    pub command_timeout_secs: Option<u64>,
    /// Max characters of tool output fed back into the model.
    pub output_limit: Option<usize>,
    /// Trusted prefixes for foreground `run_command` at the project root, main agent only.
    /// A prefix allows arbitrary additional arguments. See `/allow` for effective rules.
    pub allow_commands: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ProviderEntry {
    /// "openai" | "anthropic" | "ollama"
    pub r#type: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
    /// Name of the env var holding the key. Defaults:
    /// openai → OPENAI_API_KEY, anthropic → ANTHROPIC_API_KEY, ollama → none.
    pub api_key_env: Option<String>,
    /// Optional list of model ids this provider offers, shown by the
    /// `/model` picker (merged with whatever the endpoint reports live).
    pub models: Option<Vec<String>>,
    /// The endpoint needs no credential (local gateways such as Ollama,
    /// LM Studio, or Magpie). Skips the key lookup and error.
    pub no_auth: Option<bool>,
    /// Whether this provider's models accept image input. `None` (default)
    /// sends them and lets the provider decide; `false` refuses locally with
    /// an actionable error instead of burning a round on a certain rejection.
    pub vision: Option<bool>,
}

/// (config, its path) so the CLI can tell users where things came from.
pub fn load(explicit: Option<&Path>) -> Result<(Config, PathBuf), ConfigError> {
    // KAZI_PROFILE (set by --profile) turns on the overlay for every caller
    let profile = std::env::var("KAZI_PROFILE").ok();
    load_profiled(explicit, profile.as_deref())
}

/// Like `load`, plus one overlay: `profiles/<name>.toml` next to config.toml.
/// The profile wins key by key, so `--profile work` can change the provider
/// without restating the rest of the file.
pub fn load_profiled(
    explicit: Option<&Path>,
    profile: Option<&str>,
) -> Result<(Config, PathBuf), ConfigError> {
    let (text, path) = load_text(explicit)?;
    let Some(name) = profile else {
        let cfg: Config = toml::from_str(&text).map_err(|e| ConfigError::Parse {
            path: path.clone(),
            msg: e.to_string(),
        })?;
        return Ok((cfg, path));
    };
    let file = model_settings::profile_path(&path, name);
    if !file.exists() {
        return Err(ConfigError::Missing { path: file });
    }
    let over = std::fs::read_to_string(&file).map_err(|e| ConfigError::Parse {
        path: file.clone(),
        msg: e.to_string(),
    })?;
    let mut base: toml::Value = toml::from_str(&text).map_err(|e| ConfigError::Parse {
        path: path.clone(),
        msg: e.to_string(),
    })?;
    let over: toml::Value = toml::from_str(&over).map_err(|e| ConfigError::Parse {
        path: file.clone(),
        msg: e.to_string(),
    })?;
    // Legacy profile overrides still win over the default in a newer base.
    if over
        .get("ui")
        .is_some_and(|ui| ui.get("details").is_some() && ui.get("tools").is_none())
    {
        if let Some(ui) = base.get_mut("ui").and_then(toml::Value::as_table_mut) {
            ui.remove("tools");
        }
    }
    // Bindings form a single validated set. A profile may reset that set
    // with an empty [ui.keys] without accidentally inheriting conflicts.
    if over.get("ui").is_some_and(|ui| ui.get("keys").is_some()) {
        if let Some(ui) = base.get_mut("ui").and_then(toml::Value::as_table_mut) {
            ui.remove("keys");
        }
    }
    let merged = merge_toml(base, over);
    let cfg: Config = merged
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Parse {
            path: file.clone(),
            msg: e.to_string(),
        })?;
    Ok((cfg, path))
}

fn load_text(explicit: Option<&Path>) -> Result<(String, PathBuf), ConfigError> {
    let path = explicit.map(Path::to_path_buf).unwrap_or_else(config_path);
    if !path.exists() {
        return Err(ConfigError::Missing { path });
    }
    let text = std::fs::read_to_string(&path).map_err(|e| ConfigError::Parse {
        path: path.clone(),
        msg: e.to_string(),
    })?;
    Ok((text, path))
}

/// Deep-merge two TOML values: `over` wins, tables merge key by key, arrays and
/// scalars are replaced wholesale.
fn merge_toml(base: toml::Value, over: toml::Value) -> toml::Value {
    match (base, over) {
        (toml::Value::Table(mut b), toml::Value::Table(o)) => {
            for (k, v) in o {
                let merged = match b.remove(&k) {
                    Some(existing) => merge_toml(existing, v),
                    None => v,
                };
                b.insert(k, merged);
            }
            toml::Value::Table(b)
        }
        (_, over) => over,
    }
}

#[derive(Debug)]
pub struct ResolvedProvider {
    /// The `[providers.<nick>]` key, for display.
    pub nick: String,
    pub settings: ProviderSettings,
}

impl Config {
    fn kind_of(nick: &str, entry: &ProviderEntry) -> Result<ProviderKind, ConfigError> {
        match entry.r#type.trim().to_lowercase().as_str() {
            "openai" | "openai_compatible" | "openai-compatible" => Ok(ProviderKind::OpenAiCompat),
            "anthropic" => Ok(ProviderKind::Anthropic),
            "ollama" => Ok(ProviderKind::Ollama),
            other => Err(ConfigError::BadProvider {
                nick: nick.to_string(),
                msg: format!("unknown `type = \"{other}\"` (allowed: openai | anthropic | ollama)"),
            }),
        }
    }

    pub(crate) fn default_key_env(kind: ProviderKind) -> Option<&'static str> {
        match kind {
            ProviderKind::OpenAiCompat => Some("OPENAI_API_KEY"),
            ProviderKind::Anthropic => Some("ANTHROPIC_API_KEY"),
            ProviderKind::Ollama => None,
        }
    }

    /// Local gateways often accept any/no credential. `no_auth = true` on the
    /// provider entry (or the ollama kind) means "do not look for a key".
    pub fn is_keyless(entry: &ProviderEntry) -> bool {
        entry.no_auth.unwrap_or(false) || entry.r#type.trim().eq_ignore_ascii_case("ollama")
    }

    /// Whether this provider needs a credential at all (false for ollama and
    /// entries marked `no_auth = true`).
    pub fn needs_auth(&self, nick: &str) -> bool {
        self.providers
            .get(nick)
            .map(|e| !Self::is_keyless(e))
            .unwrap_or(true)
    }

    /// Resolve the API key for a provider entry. Precedence: environment
    /// variable (`api_key_env` / kind default) first, then the local
    /// credential store (`kazi auth`), then an actionable error. Deliberately
    /// separate from [`Config::resolve`]: embedders plug their own key source;
    /// the CLI uses this for early, actionable failures.
    pub fn api_key_for(&self, nick: &str) -> Result<Option<String>, ConfigError> {
        let entry = self
            .providers
            .get(nick)
            .ok_or_else(|| ConfigError::Unknown(nick.to_string(), self.nicks().join(", ")))?;
        let kind = Self::kind_of(nick, entry)?;
        if kind == ProviderKind::Ollama || Self::is_keyless(entry) {
            return Ok(None);
        }
        let (env_name, configured) = match &entry.api_key_env {
            Some(env) => (env.clone(), true),
            None => (
                Self::default_key_env(kind)
                    .expect("non-ollama kinds have defaults")
                    .to_string(),
                false,
            ),
        };
        if let Ok(v) = std::env::var(&env_name) {
            if !v.trim().is_empty() {
                return Ok(Some(v));
            }
        }
        // env miss → fall back to the local credential store (`kazi auth`)
        if let Ok(store) = crate::auth::load() {
            if let Some(key) = store.keys.get(nick) {
                if !key.trim().is_empty() {
                    return Ok(Some(key.clone()));
                }
            }
        }
        Err(ConfigError::BadProvider {
            nick: nick.to_string(),
            msg: format!(
                "environment variable {env_name} is not set{} and no stored key — export it, or run: kazi auth set {nick}",
                if configured { " (api_key_env in config)" } else { "" }
            ),
        })
    }

    /// Resolve the provider nick + concrete settings for a run.
    pub fn resolve(
        &self,
        provider_arg: Option<&str>,
        model_arg: Option<&str>,
    ) -> Result<ResolvedProvider, ConfigError> {
        let env_nick = std::env::var("KAZI_PROVIDER")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let nick = provider_arg
            .map(|s| s.to_string())
            .or(env_nick)
            .or_else(|| self.provider.clone())
            .or_else(|| self.providers.keys().next().cloned());

        let nick = nick.ok_or(ConfigError::NoProviders)?;
        let entry = self.providers.get(&nick).ok_or_else(|| {
            ConfigError::Unknown(
                nick.clone(),
                self.providers
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        })?;

        let env_model = std::env::var("KAZI_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let model = model_arg
            .map(|s| s.to_string())
            .or(env_model)
            .or_else(|| entry.model.clone())
            .ok_or_else(|| ConfigError::BadProvider {
                nick: nick.clone(),
                msg: "no model: set `model` in config, pass --model, or export KAZI_MODEL".into(),
            })?;

        let kind = Self::kind_of(&nick, entry)?;
        // NOTE: the API key is resolved separately (`api_key_for`), so config
        // selection stays testable and library users can supply their own key.
        let tuning = self.tuning_for(&nick, &model);
        Ok(ResolvedProvider {
            nick,
            settings: ProviderSettings {
                kind,
                model,
                base_url: entry.base_url.clone(),
                api_key: None,
                tuning,
            },
        })
    }

    /// Public kind lookup for a configured nickname (e.g. `kazi auth` uses
    /// it to skip ollama providers, which need no key).
    pub fn kind_of_nick(&self, nick: &str) -> Result<ProviderKind, ConfigError> {
        let entry = self
            .providers
            .get(nick)
            .ok_or_else(|| ConfigError::Unknown(nick.to_string(), self.nicks().join(", ")))?;
        Self::kind_of(nick, entry)
    }

    /// All nicknames, for `/provider` and error messages.
    pub fn nicks(&self) -> Vec<String> {
        self.providers.keys().cloned().collect()
    }

    /// Model ids the user listed for a provider (`models = [...]`), for the
    /// `/model` picker.
    pub fn configured_models(&self, nick: &str) -> Vec<String> {
        self.providers
            .get(nick)
            .and_then(|e| e.models.clone())
            .unwrap_or_default()
    }

    /// Fully-resolved settings (kind + key) for a nick, for out-of-band calls
    /// such as listing models. Unlike [`Config::resolve`], a missing `model`
    /// is fine — it becomes an empty string — since discovery needs no model.
    pub fn settings_for_nick(&self, nick: &str) -> Result<ProviderSettings, ConfigError> {
        let entry = self
            .providers
            .get(nick)
            .ok_or_else(|| ConfigError::Unknown(nick.to_string(), self.nicks().join(", ")))?;
        let kind = Self::kind_of(nick, entry)?;
        let api_key = self.api_key_for(nick)?;
        Ok(ProviderSettings {
            kind,
            model: entry.model.clone().unwrap_or_default(),
            base_url: entry.base_url.clone(),
            api_key,
            tuning: self.tuning_for(nick, entry.model.as_deref().unwrap_or_default()),
        })
    }

    /// Where the key for `nick` comes from right now: `(env_name, env_present,
    /// stored)`. Powers `/auth` and the onboarding decisions.
    pub fn key_sources(&self, nick: &str) -> Result<(String, bool, bool), ConfigError> {
        let entry = self
            .providers
            .get(nick)
            .ok_or_else(|| ConfigError::Unknown(nick.to_string(), self.nicks().join(", ")))?;
        let kind = Self::kind_of(nick, entry)?;
        let env_name = entry
            .api_key_env
            .clone()
            .or_else(|| Self::default_key_env(kind).map(str::to_string))
            .unwrap_or_default();
        let env_ok = std::env::var(&env_name)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let stored = crate::auth::load()
            .map(|s| s.keys.contains_key(nick))
            .unwrap_or(false);
        Ok((env_name, env_ok, stored))
    }

    /// The first configured provider whose key is already usable (env or
    /// stored; ollama/keyless providers count as usable), skipping `exclude`.
    /// Used by first-run onboarding so a launch does not re-ask for a provider
    /// that is already ready.
    pub fn first_provider_with_key(&self, exclude: Option<&str>) -> Option<String> {
        self.nicks()
            .into_iter()
            .filter(|n| exclude != Some(n.as_str()))
            .find(|n| self.api_key_for(n).is_ok())
    }
}

pub fn set_default_provider(path: &Path, nick: &str, model: Option<&str>) -> std::io::Result<()> {
    model_settings::save(path, model_settings::Choice::Default(nick, model))
}

/// Rewrite `<path>` so the `[ui]` key carries `value` (a TOML literal, e.g.
/// `"nord"` or `true`). Line-based like [`set_default_provider`], so the user's
/// comments and ordering survive; a missing `[ui]` table is appended.
pub fn set_ui_setting(path: &Path, key: &str, value: &str) -> std::io::Result<()> {
    set_table_setting(path, "[ui]", key, value)
}

/// Update a scalar while preserving adjacent settings and comments.
pub fn set_table_setting(path: &Path, table: &str, key: &str, value: &str) -> std::io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let ui_start = lines.iter().position(|l| l.trim_end() == table.trim());
    match ui_start {
        Some(start) => {
            let end = lines
                .iter()
                .enumerate()
                .skip(start + 1)
                .find(|(_, l)| l.trim_start().starts_with('['))
                .map(|(i, _)| i)
                .unwrap_or(lines.len());
            let existing = lines
                .iter()
                .enumerate()
                .take(end)
                .skip(start + 1)
                .find(|(_, l)| {
                    let t = l.trim_start();
                    !t.starts_with('#') && t.split('=').next().unwrap_or("").trim() == key
                })
                .map(|(i, _)| i);
            match existing {
                Some(i) => lines[i] = format!("{key} = {value}"),
                None => lines.insert(start + 1, format!("{key} = {value}")),
            }
        }
        None => {
            if lines.last().map(|l| !l.trim().is_empty()).unwrap_or(false) {
                lines.push(String::new());
            }
            lines.push(table.to_string());
            lines.push(format!("{key} = {value}"));
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    std::fs::write(path, out)
}

/// The example config ships inside the binary — `kazi config --init`.
pub const EXAMPLE_TOML: &str = include_str!("../config.example.toml");

/// Write the example to `path`. `Ok(true)` = written, `Ok(false)` = existed.
pub fn write_example(path: &Path) -> Result<bool, std::io::Error> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, EXAMPLE_TOML)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::ProviderKind;

    fn cfg(toml_text: &str) -> Config {
        toml::from_str(toml_text).unwrap()
    }

    const SAMPLE: &str = r#"
provider = "b"

[agent]
max_rounds = 5

[tools]
command_timeout_secs = 10

[providers.a]
type = "openai"
model = "m1"
api_key_env = "TEST_KA"

[providers.b]
type = "anthropic"
model = "m2"
"#;

    #[test]
    fn parses_full_document() {
        let c = cfg(SAMPLE);
        assert_eq!(c.provider.as_deref(), Some("b"));
        assert_eq!(c.agent.max_rounds, Some(5));
        assert_eq!(c.providers.len(), 2);
        assert_eq!(c.providers["a"].r#type, "openai");
        assert_eq!(c.providers["a"].api_key_env.as_deref(), Some("TEST_KA"));
    }

    #[test]
    fn selection_flag_wins_over_config_default() {
        let c = cfg(SAMPLE);
        let resolved = c.resolve(Some("a"), None).unwrap();
        assert_eq!(resolved.nick, "a");
        assert_eq!(resolved.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(resolved.settings.model, "m1");
        // config default applies when no flag
        let resolved_b = c.resolve(None, Some("override-model")).unwrap();
        assert_eq!(resolved_b.nick, "b");
        assert_eq!(resolved_b.settings.model, "override-model");
    }

    #[test]
    fn unknown_nick_error_lists_options() {
        let c = cfg(SAMPLE);
        let err = c.resolve(Some("zzz"), None).unwrap_err();
        match err {
            ConfigError::Unknown(_, list) => assert!(list.contains("a") && list.contains("b")),
            other => panic!("wrong error: {other}"),
        }
    }

    #[test]
    fn missing_model_is_actionable() {
        let c = cfg("[providers.z]\ntype = \"openai\"");
        let err = c.resolve(Some("z"), None).unwrap_err();
        assert!(err.to_string().contains("model"));
    }

    #[test]
    fn key_env_must_be_present() {
        let c = cfg("[providers.z]\ntype = \"openai\"\nmodel = \"m\"\napi_key_env = \"KAZI_NOPE\"");
        std::env::remove_var("KAZI_NOPE");
        let err = c.api_key_for("z").unwrap_err();
        assert!(err.to_string().contains("KAZI_NOPE"));
    }

    #[test]
    fn ollama_needs_no_key() {
        let c = cfg("[providers.z]\ntype = \"ollama\"\nmodel = \"qwen3:14b\"");
        let resolved = c.resolve(Some("z"), None).unwrap();
        assert_eq!(resolved.settings.kind, ProviderKind::Ollama);
        assert!(c.api_key_for("z").unwrap().is_none());
    }

    #[test]
    fn example_toml_itself_parses() {
        let c: Config = toml::from_str(EXAMPLE_TOML).unwrap();
        assert!(c.providers.len() >= 3);
    }

    #[test]
    fn ui_section_parses_and_defaults() {
        let c = cfg("[ui]\ntheme = \"light\"\ndetails = true\nbell = true\n");
        assert_eq!(c.ui.theme.as_deref(), Some("light"));
        assert_eq!(c.ui.details, Some(true));
        assert_eq!(c.ui.bell, Some(true));
        let default: Config = toml::from_str("").unwrap();
        assert!(default.ui.theme.is_none());
        assert!(default.ui.details.is_none());
        assert!(default.ui.bell.is_none(), "no surprise bells by default");
        assert!(EXAMPLE_TOML.contains("[ui]"));
    }

    #[test]
    fn tool_display_defaults_to_smart_and_respects_legacy_config() {
        assert_eq!(cfg("").ui.tools, ToolDisplay::Smart);
        assert_eq!(cfg("[ui]\ndetails = true").ui.tools, ToolDisplay::Detailed);
        assert_eq!(cfg("[ui]\ndetails = false").ui.tools, ToolDisplay::Compact);
        assert!(toml::from_str::<Config>("[ui]\ntools='other'").is_err());
        let mut current = ToolDisplay::default();
        for mode in ToolDisplay::ALL {
            assert_eq!(current, mode);
            assert_eq!(mode.label().to_lowercase(), mode.as_str());
            let text = format!("[ui]\ndetails = true\ntools = '{}'", mode.as_str());
            assert_eq!(cfg(&text).ui.tools, mode);
            assert_eq!(
                toml::Value::try_from(mode).unwrap().as_str(),
                Some(mode.as_str())
            );
            current = current.next();
        }
        assert_eq!(current, ToolDisplay::Smart);
    }

    #[test]
    fn reading_defaults_and_partial_overrides_are_independent() {
        let defaults = cfg("").ui.reading;
        assert_eq!(defaults.density, Density::Normal);
        assert_eq!(defaults.timestamps, Timestamps::Off);
        assert_eq!(defaults.stats, Stats::default());
        assert!(
            defaults.fields.project
                && defaults.fields.branch
                && defaults.fields.model
                && defaults.fields.usage
        );
        let prefs=cfg("[ui]\ntools='compact'\nsummaries='hidden'\n[ui.reading]\ntimestamps='brief'\nfields.branch=false\nstats.output=true\n").ui.reading;
        assert_eq!(
            prefs,
            Reading {
                timestamps: Timestamps::Brief,
                stats: Stats {
                    output: true,
                    ..defaults.stats
                },
                fields: Fields {
                    branch: false,
                    ..defaults.fields
                },
                ..defaults
            }
        );
        for invalid in [
            "timestamps='always'",
            "density='dense'",
            "stats.cache=1",
            "fields.usage='off'",
        ] {
            assert!(toml::from_str::<Config>(&format!("[ui.reading]\n{invalid}")).is_err());
        }
    }

    #[test]
    fn summary_display_is_independent_of_tool_density() {
        assert_eq!(cfg("").ui.summaries, SummaryDisplay::Auto);
        assert_eq!(cfg("[ui]\ndetails=true").ui.summaries, SummaryDisplay::Auto);
        assert!(toml::from_str::<Config>("[ui]\nsummaries='other'").is_err());
        let mut current = SummaryDisplay::default();
        for mode in SummaryDisplay::ALL {
            assert_eq!(current, mode);
            assert_eq!(mode.label().to_lowercase(), mode.as_str());
            let ui = cfg(&format!(
                "[ui]\ntools='compact'\nsummaries='{}'",
                mode.as_str()
            ))
            .ui;
            assert_eq!(ui.summaries, mode);
            assert_eq!(ui.tools, ToolDisplay::Compact);
            assert_eq!(
                toml::Value::try_from(mode).unwrap().as_str(),
                Some(mode.as_str())
            );
            current = current.next();
        }
        assert_eq!(current, SummaryDisplay::Auto);
    }

    #[test]
    fn provider_models_list_is_parsed_and_exposed() {
        let c = cfg("[providers.a]\ntype = \"openai\"\nmodel = \"m1\"\nmodels = [\"m1\", \"m2\"]");
        assert_eq!(
            c.configured_models("a"),
            vec!["m1".to_string(), "m2".to_string()]
        );
        // absent → empty, never an error
        assert!(c.configured_models("missing").is_empty());
    }

    #[test]
    fn settings_for_nick_needs_no_model() {
        std::env::set_var("KAZI_TEST_SETTINGS_KEY", "k");
        let c = cfg("[providers.a]\ntype = \"openai\"\napi_key_env = \"KAZI_TEST_SETTINGS_KEY\"");
        let s = c.settings_for_nick("a").unwrap();
        assert_eq!(s.kind, ProviderKind::OpenAiCompat);
        assert_eq!(s.model, "", "discovery does not require a model");
        assert_eq!(s.api_key.as_deref(), Some("k"));
    }

    #[test]
    fn set_default_provider_edits_in_place_and_keeps_comments() {
        let dir = std::env::temp_dir().join(format!("kazi-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# top comment\nprovider = \"a\"\n\n[providers.a]\ntype = \"openai\"\n# keep me\nmodel = \"m1\"\nmodels = [\"m1\", \"m2\"]\n\n[providers.b]\ntype = \"openai\"\nmodel = \"m2\"\n",
        )
        .unwrap();

        set_default_provider(&path, "b", Some("m3")).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# top comment"), "comments survive:\n{text}");
        assert!(text.contains("# keep me"));
        assert!(text.contains("provider = \"b\""));
        assert!(
            text.contains("models = [\"m1\", \"m2\"]"),
            "the models list is not a `model` key:\n{text}"
        );

        let parsed: Config = toml::from_str(&text)
            .unwrap_or_else(|e| panic!("rewritten config must parse: {e}\n---\n{text}"));
        assert_eq!(parsed.provider.as_deref(), Some("b"));
        assert_eq!(parsed.providers["b"].model.as_deref(), Some("m3"));
        assert_eq!(parsed.providers["a"].model.as_deref(), Some("m1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_default_provider_inserts_the_key_when_absent() {
        let dir = std::env::temp_dir().join(format!("kazi-cfg2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[providers.z]\ntype = \"openai\"\n").unwrap();

        set_default_provider(&path, "z", None).unwrap();
        let parsed: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed.provider.as_deref(), Some("z"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keyless_gateway_needs_no_credential() {
        let c = cfg(
            "[providers.magpie]\ntype = \"openai\"\nbase_url = \"http://127.0.0.1:3425/v1\"\nmodel = \"m\"\nno_auth = true",
        );
        assert!(!c.needs_auth("magpie"));
        assert_eq!(c.api_key_for("magpie").unwrap(), None);
        assert_eq!(c.first_provider_with_key(None).as_deref(), Some("magpie"));
        // the model catalog path uses the same resolution
        assert_eq!(c.settings_for_nick("magpie").unwrap().api_key, None);

        let normal =
            cfg("[providers.p]\ntype = \"openai\"\napi_key_env = \"KAZI_TEST_NO_SUCH_KEY_123\"");
        std::env::remove_var("KAZI_TEST_NO_SUCH_KEY_123");
        assert!(normal.needs_auth("p"));
        assert!(
            normal.api_key_for("p").is_err(),
            "a real key is still required"
        );
    }

    #[test]
    fn set_ui_setting_creates_and_updates_the_table() {
        let dir = std::env::temp_dir().join(format!("kazi-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // 1) no [ui] at all: the table is appended, existing content intact
        std::fs::write(&path, "# hello\nprovider = \"a\"\n").unwrap();
        set_ui_setting(&path, "theme", "\"nord\"").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# hello") && text.contains("[ui]"), "{text}");
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.ui.theme.as_deref(), Some("nord"));

        // 2) an existing key is replaced in place, a new one inserted above
        set_ui_setting(&path, "theme", "\"light\"").unwrap();
        set_ui_setting(&path, "bell", "true").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("theme =").count(), 1, "{text}");
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.ui.theme.as_deref(), Some("light"));
        assert_eq!(parsed.ui.bell, Some(true));

        // 3) a commented-out key is not treated as present
        std::fs::write(&path, "[ui]\n# theme = \"dark\"\ndetails = false\n").unwrap();
        set_ui_setting(&path, "theme", "\"solarized\"").unwrap();
        let parsed: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed.ui.theme.as_deref(), Some("solarized"));
        assert_eq!(parsed.ui.details, Some(false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_presets_do_not_select_native_effort_or_temperature() {
        for old in ["fast", "balanced", "deep", "custom"] {
            let cfg: Config = toml::from_str(&format!(
                "[agent]\npreset='{old}'\nauto_effort=true\n[agent.presets.custom]\ntemperature=0.9\nreasoning_effort='high'\nmax_tokens=1234\n[providers.p]\ntype='openai'\nmodel='m'"
            )).unwrap();
            assert_eq!(
                cfg.resolve(Some("p"), Some("m")).unwrap().settings.tuning,
                Tuning::default()
            );
        }
    }

    #[test]
    fn profiles_layer_over_the_base_config() {
        let dir = std::env::temp_dir().join(format!("kazi-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        let base = dir.join("config.toml");
        std::fs::write(
            &base,
            "provider = \"home\"\n[providers.home]\ntype = \"ollama\"\nmodel = \"llama\"\n[ui]\ntheme = \"dark\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("profiles/work.toml"),
            "provider = \"work\"\n[providers.work]\ntype = \"openai\"\nbase_url = \"https://gw.example/v1\"\nmodel = \"gpt-4o\"\n[ui]\nbell = true\n",
        )
        .unwrap();

        let (cfg, path) = load_profiled(Some(&base), Some("work")).unwrap();
        assert_eq!(path, base);
        assert_eq!(
            cfg.provider.as_deref(),
            Some("work"),
            "the profile switches provider"
        );
        assert!(cfg.providers.contains_key("home"), "base entries stay");
        assert!(cfg.providers.contains_key("work"));
        assert_eq!(cfg.ui.bell, Some(true), "the profile's [ui] key arrives");
        assert_eq!(
            cfg.ui.theme.as_deref(),
            Some("dark"),
            "the base [ui] survives"
        );

        // without a profile the file loads exactly as before
        let (plain, _) = load_profiled(Some(&base), None).unwrap();
        assert_eq!(plain.provider.as_deref(), Some("home"));
        // a missing profile is an error, not a silent no-op
        let err = load_profiled(Some(&base), Some("nope")).unwrap_err();
        assert!(err.to_string().contains("nope"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_price_never_prints_money() {
        let cfg: Config = toml::from_str(
            r#"[usage.prices."m1"]
input = 1.0
output = 2.0
[providers.p]
type = "openai"
model = "m1""#,
        )
        .unwrap();
        let u = crate::llm::Usage {
            input_tokens: Some(1_000_000),
            output_tokens: Some(500_000),
            cache_read_tokens: Some(1_000_000),
            cache_write_tokens: None,
            prompt_total_tokens: None,
        };
        let price = cfg.price_for("m1").expect("configured");
        let cost = price.cost(&u).unwrap();
        // 1M input + 0.5M output + 1M cache-read at the input price
        assert!((cost - (1.0 + 1.0 + 1.0)).abs() < 1e-9, "{cost}");

        // a model with no entry costs nothing, and says so
        assert!(cfg.price_for("m2").is_none());
        // a gateway id falls back to its last segment
        assert!(cfg.price_for("gateway/m1").is_some());
        // an EMPTY entry must not look free
        let empty: Config =
            toml::from_str("[usage.prices.m3]\n[providers.p]\ntype = \"openai\"\nmodel = \"m3\"")
                .unwrap();
        assert!(empty.price_for("m3").unwrap().cost(&u).is_none());
    }

    #[test]
    fn summary_format_is_an_exact_route_declaration() {
        let cfg: Config = toml::from_str(
            r#"[models."gateway/a/demo"]
reasoning_content_is_summary = true
[models."demo"]
reasoning_content_is_summary = true"#,
        )
        .unwrap();
        assert!(
            cfg.tuning_for("gateway", "a/demo")
                .reasoning_content_is_summary
        );
        assert!(
            !cfg.tuning_for("gateway", "demo")
                .reasoning_content_is_summary
        );
        assert!(
            !cfg.tuning_for("other", "a/demo")
                .reasoning_content_is_summary
        );
    }

    #[test]
    fn model_entries_parse_and_gateways_fall_back_to_last_segment() {
        let cfg: Config = toml::from_str(
            r#"[models."deepseek-v4-pro"]
context_tokens = 200_000
[models."commandcode/deepseek-v4-pro"]
context_tokens = 128_000"#,
        )
        .unwrap();
        assert_eq!(
            cfg.model_cfg_for("deepseek-v4-pro").unwrap().context_tokens,
            Some(200_000)
        );
        assert_eq!(
            cfg.model_cfg_for("commandcode/deepseek-v4-pro")
                .unwrap()
                .context_tokens,
            Some(128_000),
            "the longer explicit key wins"
        );
        assert_eq!(
            cfg.model_cfg_for("other/deepseek-v4-pro")
                .unwrap()
                .context_tokens,
            Some(200_000),
            "an unknown gateway id falls back to the last segment"
        );
        assert!(cfg.model_cfg_for("never-heard-of").is_none());
    }
}
