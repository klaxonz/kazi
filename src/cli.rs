//! CLI surface (clap subcommands) and dispatch into the agent engine.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;

use crate::agent::{console, session, tui, Agent, AgentError, AgentEvent};
use crate::config;
use crate::tools::ToolRegistry;

const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

#[derive(Parser, Debug)]
#[command(
    name = "kazi",
    version,
    about = "A tiny, from-scratch AI agent for your terminal",
    after_help = "Providers are configured in config.toml — see `kazi config`.",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    /// Path to the config file (default: platform config dir)
    #[arg(long, global = true, help_heading = "Config")]
    pub config: Option<PathBuf>,
    /// Overlay \`profiles/<name>.toml\` from the config dir (same as KAZI_PROFILE)
    #[arg(long, global = true, help_heading = "Config")]
    pub profile: Option<String>,
    /// Flags for the bare invocation (`kazi` == `kazi chat`), so `kazi --yolo`
    /// works without naming the subcommand.
    #[command(flatten)]
    pub engine: EngineArgs,
    /// Resume the most recently active unarchived chat in this directory
    #[arg(long = "continue", short = 'c', conflicts_with = "resume")]
    pub continue_chat: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Flags shared by `chat` and `run`.
#[derive(Args, Debug, Default)]
pub struct EngineArgs {
    /// Provider nickname from config (deepseek, anthropic, ollama, ...)
    #[arg(long)]
    pub provider: Option<String>,
    /// Model override for the selected provider
    #[arg(long)]
    pub model: Option<String>,
    /// Resume by exact ID, title or unique prefix. Chat asks before changing project
    #[arg(long)]
    pub resume: Option<String>,
    /// Auto-approve run_command without asking (dangerous)
    #[arg(long)]
    pub yolo: bool,
    /// Startup permission mode: read-only | review | edit (default) | yolo
    #[arg(
        long = "permission-mode",
        value_name = "MODE",
        value_parser = parse_permission_mode
    )]
    pub permission_mode: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Interactive chat session (the default when no subcommand is given)
    #[command(name = "chat")]
    Chat {
        /// Topic to name the new session after (slugified; bare = timestamp)
        topic: Option<String>,
        /// Resume the most recently active unarchived chat in this directory
        #[arg(long = "continue", short = 'c', conflicts_with_all = ["topic", "resume"])]
        continue_chat: bool,
        #[command(flatten)]
        args: EngineArgs,
    },
    /// Run one task, stream progress, print the final answer, exit 0/1/2
    #[command(name = "run")]
    Run {
        task: String,
        #[command(flatten)]
        args: EngineArgs,
        /// Structured stdout for scripts/CI (`json`); default: human text
        #[arg(long, value_enum)]
        output: Option<OutputFmt>,
    },
    /// Show the config path; `--init` writes the example config
    #[command(name = "config")]
    Config {
        #[arg(long = "init")]
        init: bool,
    },
    /// List configured providers
    #[command(name = "providers")]
    Providers,
    /// Manage locally stored API keys (`<data-dir>/kazi/auth.json`)
    #[command(name = "auth")]
    Auth {
        #[command(subcommand)]
        cmd: Option<AuthCmd>,
    },
    /// List built-in tools
    #[command(name = "tools")]
    Tools,
    /// List saved sessions (or search their text with --find)
    #[command(name = "sessions")]
    Sessions {
        /// Search user/assistant text across every saved session
        #[arg(long, value_name = "TEXT")]
        find: Option<String>,
        #[arg(long, requires = "find", help = "Treat --find as a regular expression")]
        regex: bool,
        #[arg(
            long,
            conflicts_with = "find",
            help = "Build a local text index of saved conversations"
        )]
        reindex: bool,
    },
    /// Delete a saved session by name (exact or unambiguous prefix)
    #[command(name = "rm")]
    Rm {
        /// Session name (exact or unambiguous prefix)
        session: String,
    },
    /// Export a saved session as markdown
    #[command(name = "export")]
    Export {
        /// Session name (exact or unambiguous prefix)
        session: String,
        /// Output path (default: `<session>.md` in the working directory)
        out: Option<PathBuf>,
        /// Overwrite the target file if it already exists
        #[arg(long)]
        force: bool,
    },
}

/// Manage locally stored API keys (environment variables always win).
#[derive(Subcommand, Debug)]
pub enum AuthCmd {
    /// Store the key for a provider (reads the value from an argument,
    /// stdin, or — interactively — a hidden prompt)
    Set {
        /// Provider nickname from config (see `kazi providers`); omit it on a
        /// terminal to pick one from a list
        provider: Option<String>,
        /// The key itself; omit to paste it (hidden prompt or stdin pipe)
        #[arg(value_name = "KEY")]
        key: Option<String>,
    },
    /// Show which providers have a stored key (values are never printed)
    List,
    /// Remove the stored key for a provider
    Remove {
        /// Provider nickname (exact or unambiguous prefix)
        provider: String,
    },
}

/// Machine-readable output shapes for `kazi run`.
#[derive(ValueEnum, Clone, Debug, Copy, PartialEq)]
pub enum OutputFmt {
    /// Stream progress, print the final answer (default).
    Text,
    /// One JSON object on stdout; events embedded; nothing else printed.
    Json,
}

/// Dispatch; returns the process exit code.
pub async fn execute(cli: Cli) -> anyhow::Result<u8> {
    // one place sets the profile, and `Config::load` reads it: every
    // subcommand (config/providers/auth/...) honours it without threading the
    // flag through seven signatures
    if let Some(profile) = &cli.profile {
        std::env::set_var("KAZI_PROFILE", profile);
    }
    match cli.command {
        None => chat(&cli.engine, None, cli.continue_chat, cli.config.as_deref()).await,
        Some(Command::Chat {
            topic,
            args,
            continue_chat,
        }) => chat(&args, topic, continue_chat, cli.config.as_deref()).await,
        Some(Command::Run { task, args, output }) => {
            let format = output.unwrap_or(OutputFmt::Text);
            match run_once(&task, &args, format, cli.config.as_deref()).await {
                Err(error) if format == OutputFmt::Json => {
                    let report = RunReport::startup_failure(task, args.provider, error.to_string());
                    println!("{}", serde_json::to_string(&report)?);
                    Ok(1)
                }
                result => result,
            }
        }
        Some(Command::Config { init }) => config_cmd(init),
        Some(Command::Providers) => providers_cmd(cli.config.as_deref()),
        Some(Command::Auth { cmd }) => auth_cmd(cmd, cli.config.as_deref()),
        Some(Command::Tools) => tools_cmd(),
        Some(Command::Sessions {
            find,
            regex,
            reindex,
        }) => sessions_cmd(find.as_deref(), regex, reindex),
        Some(Command::Rm { session }) => rm_cmd(&session),
        Some(Command::Export {
            session,
            out,
            force,
        }) => export_cmd(&session, out.as_deref(), force),
    }
}

fn recent_chat(cwd: &Path, rows: &[session::SessionSummary]) -> Option<String> {
    rows.iter()
        .find(|row| {
            !row.meta.archived
                && row
                    .cwd
                    .as_deref()
                    .is_some_and(|saved| Path::new(saved) == cwd)
        })
        .map(|row| row.name.clone())
}

async fn chat(
    args: &EngineArgs,
    topic: Option<String>,
    continue_chat: bool,
    cfg_path: Option<&Path>,
) -> anyhow::Result<u8> {
    // Resolve before onboarding or terminal setup so a typo has no side effects.
    let requested = args
        .resume
        .as_deref()
        .map(|raw| session::resolve_with(raw, Vec::new()))
        .transpose()
        .map_err(anyhow::Error::msg)?;
    // chat is the full-screen TUI and needs a real terminal; pipes and
    // scripts go through `kazi run`, which needs none.
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if !interactive {
        anyhow::bail!(
            "kazi chat needs a real terminal (stdin and stdout) — for scripts, pipes and CI use `kazi run \"<task>\"`"
        );
    }

    let (cfg, cfg_file) = match config::load(cfg_path) {
        Ok(v) => v,
        Err(config::ConfigError::Missing { path }) => {
            // A truly fresh install: offer to create the file right here
            // instead of bouncing the user to another command first.
            if !interactive {
                return Err(config::ConfigError::Missing { path }.into());
            }
            println!("{YELLOW}no config file yet at {}{RESET}", path.display());
            if !ask_yes("create it from the built-in example now?", true)? {
                return Err(config::ConfigError::Missing { path }.into());
            }
            config::write_example(&path)?;
            println!("{DIM}wrote {}{RESET}", path.display());
            config::load(cfg_path)?
        }
        Err(e) => return Err(e.into()),
    };

    // On a real terminal a missing key should not hard-exit: use a provider
    // that is already ready, or offer to store a key (like claude/codex
    // onboarding). Non-interactive paths keep the fail-fast contract.
    let mut provider = args.provider.clone();
    let mut model = args.model.clone();
    match cfg.resolve(provider.as_deref(), model.as_deref()) {
        Ok(r) => {
            if let Err(e) = cfg.api_key_for(&r.nick) {
                if let Some(alt) = cfg.first_provider_with_key(Some(&r.nick)) {
                    // another provider is ready — use it instead of repeating
                    // the onboarding ceremony on every single launch
                    println!(
                        "{DIM}`{}` has no key — using `{alt}` instead (fix it with: kazi auth set {}){RESET}",
                        r.nick, r.nick
                    );
                    provider = Some(alt);
                    model = None;
                } else if !interactive {
                    return Err(e.into());
                } else if let Some((p, m)) = onboarding_pick(&cfg, &r.nick, Some(&e)).await? {
                    persist_choice(&cfg_file, &p, Some(&m));
                    provider = Some(p);
                    model = Some(m);
                }
            }
        }
        Err(e) => {
            // unknown provider / nothing configured: pick interactively rather
            // than dying, when there is a terminal and something to pick.
            if !interactive || cfg.nicks().is_empty() {
                return Err(e.into());
            }
            match onboarding_pick(&cfg, "", None).await? {
                Some((p, m)) => {
                    persist_choice(&cfg_file, &p, Some(&m));
                    provider = Some(p);
                    model = Some(m);
                }
                None => return Err(e.into()),
            }
        }
    }
    let mode = startup_mode(&cfg, args);
    let resume = if continue_chat {
        let cwd = std::env::current_dir()?;
        Some(recent_chat(&cwd, &session::list_summaries()).ok_or_else(|| anyhow::anyhow!(
            "No saved chat in this folder. Use kazi sessions to choose a chat or kazi chat to start one."
        ))?)
    } else {
        requested
    };
    tui::chat_loop_with_config(
        cfg,
        provider,
        model,
        mode,
        topic,
        resume,
        Some(cfg_file.clone()),
    )
    .await
}

/// Remember a first-run choice in the config file, so the next launch does not
/// ask again. Best-effort: a read-only config must never block the session.
fn persist_choice(cfg_file: &Path, nick: &str, model: Option<&str>) {
    let cfg_file = config::model_settings::active_path(cfg_file);
    match config::set_default_provider(&cfg_file, nick, model) {
        Ok(()) => println!(
            "{DIM}saved `{nick}` as the default in {}{RESET}",
            cfg_file.display()
        ),
        Err(e) => println!(
            "{YELLOW}could not save the choice to {}: {e}{RESET}",
            cfg_file.display()
        ),
    }
}

/// `[Y/n]`-style confirmation for onboarding flows; EOF takes the default.
fn ask_yes(prompt: &str, default_yes: bool) -> anyhow::Result<bool> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("{prompt} {hint}: ");
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        return Ok(default_yes);
    }
    match line.trim().to_ascii_lowercase().as_str() {
        "" => Ok(default_yes),
        "y" | "yes" => Ok(true),
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_contract_covers_failures_usage_routing_and_parallel_tools() {
        use serde_json::json;
        let mut report =
            RunReport::startup_failure("test".into(), Some("local".into()), "unavailable".into());
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            json!({
                "ok":false,"provider":"local","task":"test","answer":"","events":[],"tool_calls":[],
                "usage":{"input_tokens":null,"output_tokens":null},"error":"unavailable"
            })
        );
        report.ok = true;
        report.answer = "done".into();
        report.error = None;
        report.cost_usd = Some(0.02);
        report.usage.input_tokens = Some(42);
        report.events = vec![
            AgentEvent::ModelFallback {
                from: "local/a".into(),
                to: "local/b".into(),
                reason: "HTTP 404".into(),
                description: "backup".into(),
                effort: None,
                context_tokens: 60000,
            },
            AgentEvent::ToolStart {
                id: "one".into(),
                name: "delegate".into(),
                summary: "work".into(),
                intent: None,
                arguments: serde_json::Value::Null,
            },
            AgentEvent::ToolStart {
                id: "two".into(),
                name: "read_file".into(),
                summary: "file".into(),
                intent: None,
                arguments: serde_json::Value::Null,
            },
            AgentEvent::ToolEnd {
                command_record: None,
                id: "two".into(),
                name: "read_file".into(),
                is_error: true,
                preview: "missing".into(),
                output: "missing".into(),
                diff: None,
                elapsed_ms: 2,
            },
            AgentEvent::SubAgentDone {
                id: "one".into(),
                model: "worker".into(),
                success: true,
                usage: Default::default(),
                cost_usd: None,
                latency_ms: 10,
                ttft_ms: None,
            },
            AgentEvent::ToolEnd {
                command_record: None,
                id: "one".into(),
                name: "delegate".into(),
                is_error: false,
                preview: "ok".into(),
                output: "ok".into(),
                diff: None,
                elapsed_ms: 11,
            },
        ];
        report.tool_calls = tool_calls(&report.events);
        let value = serde_json::to_value(&report).unwrap();
        assert!(value.get("error").is_none());
        assert_eq!(value["cost_usd"], 0.02);
        assert_eq!(value["usage"]["input_tokens"], 42);
        assert_eq!(value["events"][0]["kind"], "model_fallback");
        assert_eq!(value["events"][4]["kind"], "sub_agent_done");
        assert_eq!(
            value["tool_calls"],
            json!([
                {"id":"one","name":"delegate","is_error":false,"elapsed_ms":11},
                {"id":"two","name":"read_file","is_error":true,"elapsed_ms":2}
            ])
        );
        assert!(tool_calls(&report.events[..3])
            .iter()
            .all(|call| call.is_error.is_none()));
    }

    #[test]
    fn bare_invocation_accepts_engine_flags() {
        // the reported gap: `kazi --yolo` must work without a subcommand
        let cli = Cli::try_parse_from(["kazi", "--yolo"]).expect("--yolo parses bare");
        assert!(cli.command.is_none());
        assert!(cli.engine.yolo);

        let cli = Cli::try_parse_from(["kazi", "--permission-mode", "read-only"]).unwrap();
        assert_eq!(cli.engine.permission_mode.as_deref(), Some("read-only"));

        let cli = Cli::try_parse_from(["kazi", "--model", "x"]).unwrap();
        assert_eq!(cli.engine.model.as_deref(), Some("x"));

        // the subcommand form keeps working
        let cli = Cli::try_parse_from(["kazi", "chat", "--yolo"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Chat { args, .. }) if args.yolo));

        // mixing bare flags WITH a subcommand is an error, never ignored
        assert!(Cli::try_parse_from(["kazi", "--yolo", "chat"]).is_err());
    }

    #[test]
    fn continue_is_scoped_to_the_current_directory() {
        let cli = Cli::try_parse_from(["kazi", "-c"]).unwrap();
        assert!(cli.continue_chat);
        let cli = Cli::try_parse_from(["kazi", "chat", "--continue"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Chat {
                continue_chat: true,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["kazi", "chat", "new", "-c"]).is_err());
        assert!(Cli::try_parse_from(["kazi", "chat", "--resume", "work", "--continue"]).is_err());
        assert!(Cli::try_parse_from(["kazi", "-c", "--resume", "work"]).is_err());
        let rows = ["other", "work", "work"]
            .iter()
            .enumerate()
            .map(|(i, dir)| session::SessionSummary {
                meta: Default::default(),
                name: format!("chat-{i}"),
                cwd: Some(dir.to_string()),
                messages: 0,
                topic: None,
                saved_at: 10 - i as u64,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            recent_chat(Path::new("work"), &rows).as_deref(),
            Some("chat-1")
        );
        assert_eq!(recent_chat(Path::new("empty"), &rows), None);
    }

    #[test]
    fn startup_mode_precedence() {
        use crate::tools::PermissionMode as Mode;
        let cfg = crate::config::Config::default();

        let mut args = EngineArgs::default();
        assert_eq!(startup_mode(&cfg, &args), Mode::Edit, "default");

        args.yolo = true;
        assert_eq!(
            startup_mode(&cfg, &args),
            Mode::Yolo,
            "--yolo wins over config"
        );

        args.permission_mode = Some("read-only".to_string());
        assert_eq!(
            startup_mode(&cfg, &args),
            Mode::ReadOnly,
            "--permission-mode wins over --yolo"
        );
    }

    #[test]
    fn resolve_pick_handles_numbers_defaults_and_values() {
        let items = vec!["deepseek".to_string(), "ollama".to_string()];
        assert_eq!(resolve_pick("2", &items, 0), Some(1));
        assert_eq!(resolve_pick("", &items, 1), Some(1), "blank = default");
        assert_eq!(resolve_pick("ollama", &items, 0), Some(1), "exact value");
        assert_eq!(resolve_pick("3", &items, 0), None, "out of range");
        assert_eq!(resolve_pick("nope", &items, 0), None);
        assert_eq!(resolve_pick("1", &[], 0), None, "nothing to pick");
    }

    // ---- `kazi run --output json` contract snapshots -------------------
    //
    // §13.6 asks for snapshots of the success, failure, cancel, parallel-tool,
    // delegation and fallback paths. They go through `RunReport::from_result`,
    // the same constructor `run_once` prints, so a contract change cannot slip
    // in without touching these tests. Volatile fields (durations, token
    // estimates) are stripped before comparing; everything else is exact.

    use crate::llm::mock::MockProvider;
    use crate::llm::{LlmResponse, Provider, ToolCall};
    use crate::tools::{AutoApprover, ToolCtx, ToolRegistry};
    use serde_json::json;
    use std::sync::Arc;

    fn cli_ctx(dir: &std::path::Path) -> ToolCtx {
        ToolCtx {
            cwd: dir.to_path_buf(),
            sandbox_root: None,
            timeout: std::time::Duration::from_secs(10),
            output_limit: 4096,
            allow_commands: vec![],
            approver: Arc::new(AutoApprover),
            checkpointing: None,
            todos: None,
            permission: crate::tools::Permission::default(),
            subagent: None,
            staged: None,
            reviewer: None,
            jobs: None,
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let id = std::process::id() as u64
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64;
        let dir = std::env::temp_dir().join(format!("kazi-cli-json-{name}-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mock_agent(script: Vec<LlmResponse>, dir: &std::path::Path) -> Agent {
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(script));
        Agent::with_parallel(
            provider,
            ToolRegistry::builtin(),
            cli_ctx(dir),
            Some("sys".into()),
            6,
            20_000,
            2,
        )
    }

    fn contract(
        agent: &Agent,
        task: &str,
        result: &Result<String, AgentError>,
        events: Vec<AgentEvent>,
    ) -> serde_json::Value {
        let mut value = serde_json::to_value(RunReport::from_result(
            agent.provider().describe(),
            task.to_string(),
            result,
            events,
            agent.usage(),
            agent.cost_usd(),
        ))
        .unwrap();
        strip_volatile(&mut value);
        value
    }

    /// Remove the fields that legitimately vary run to run (wall time and the
    /// calibrated estimate) so the snapshot pins the contract, not the clock.
    fn strip_volatile(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for key in ["elapsed_ms", "latency_ms", "ttft_ms", "est_tokens"] {
                    map.remove(key);
                }
                for inner in map.values_mut() {
                    strip_volatile(inner);
                }
            }
            serde_json::Value::Array(items) => {
                for inner in items {
                    strip_volatile(inner);
                }
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn json_contract_success_snapshot() {
        let dir = scratch("success");
        let mut agent = mock_agent(
            vec![LlmResponse {
                content: Some("hello".into()),
                ..Default::default()
            }],
            &dir,
        );
        let mut events = Vec::new();
        let result = agent.run_task("greet", |event| events.push(event)).await;
        let value = contract(&agent, "greet", &result, events);
        assert_eq!(
            value,
            json!({
                "ok": true,
                "provider": "mock scripted (no network)",
                "task": "greet",
                "answer": "hello",
                "events": [
                    {"kind": "text_delta", "text": "hello"},
                    {"kind": "round_done", "round": 1,
                     "usage": {"input_tokens": null, "output_tokens": null}}
                ],
                "tool_calls": [],
                "usage": {"input_tokens": null, "output_tokens": null}
            })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn json_contract_failure_snapshot() {
        let dir = scratch("failure");
        // an exhausted script fails the very first round
        let mut agent = mock_agent(Vec::new(), &dir);
        let result = agent.run_task("boom", |_| {}).await;
        assert!(result.is_err());
        let value = contract(&agent, "boom", &result, Vec::new());
        assert_eq!(
            value,
            json!({
                "ok": false,
                "provider": "mock scripted (no network)",
                "task": "boom",
                "answer": "",
                "events": [],
                "tool_calls": [],
                "usage": {"input_tokens": null, "output_tokens": null},
                "error": "provider response could not be parsed: mock script exhausted"
            })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn json_contract_cancel_snapshot() {
        let dir = scratch("cancel");
        let mut agent = mock_agent(
            vec![LlmResponse {
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "list_dir".into(),
                    arguments: json!({}),
                }],
                ..Default::default()
            }],
            &dir,
        );
        let mut events = Vec::new();
        let result = {
            let sink = &mut events;
            let flag = agent.cancel_token();
            agent
                .run_task("cancel me", move |event| {
                    if matches!(event, AgentEvent::ToolStart { .. }) {
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    sink.push(event);
                })
                .await
        };
        let value = contract(&agent, "cancel me", &result, events);
        assert!(!value["ok"].as_bool().unwrap(), "{value}");
        assert_eq!(value["answer"], "");
        assert_eq!(value["error"], "task cancelled");
        assert_eq!(
            value["events"],
            json!([
                {"kind": "round_done", "round": 1,
                 "usage": {"input_tokens": null, "output_tokens": null}},
                {"kind": "tool_start", "id": "c1", "name": "list_dir", "summary": "."},
                {"kind": "tool_end", "id": "c1", "name": "list_dir", "is_error": true,
                 "preview": "not started: the task was interrupted before this call began, so it had no effect",
                 "output": "not started: the task was interrupted before this call began, so it had no effect",
                 "diff": null},
            ])
        );
        assert_eq!(
            value["tool_calls"],
            json!([{"id": "c1", "name": "list_dir", "is_error": true}])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn json_contract_parallel_tools_snapshot() {
        let dir = scratch("parallel");
        std::fs::write(dir.join("note.txt"), "first line").unwrap();
        let mut agent = mock_agent(
            vec![
                LlmResponse {
                    tool_calls: vec![
                        ToolCall {
                            id: "a".into(),
                            name: "read_file".into(),
                            arguments: json!({"path": "note.txt"}),
                        },
                        ToolCall {
                            id: "b".into(),
                            name: "list_dir".into(),
                            arguments: json!({}),
                        },
                    ],
                    ..Default::default()
                },
                LlmResponse {
                    content: Some("both done".into()),
                    ..Default::default()
                },
            ],
            &dir,
        );
        let mut events = Vec::new();
        let result = agent
            .run_task("two tools", |event| events.push(event))
            .await;
        let value = contract(&agent, "two tools", &result, events);
        assert!(value["ok"].as_bool().unwrap(), "{value}");
        assert_eq!(value["answer"], "both done");
        // call order is stable even though completion order is not
        assert_eq!(
            value["tool_calls"],
            json!([
                {"id": "a", "name": "read_file", "is_error": false},
                {"id": "b", "name": "list_dir", "is_error": false}
            ])
        );
        let kinds: Vec<(String, String)> = value["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event.get("kind").and_then(|kind| kind.as_str()),
                    Some("tool_start" | "tool_end")
                )
            })
            .map(|event| {
                let field = |name: &str| {
                    event
                        .get(name)
                        .and_then(|value| value.as_str())
                        .unwrap()
                        .to_string()
                };
                (field("kind"), field("id"))
            })
            .collect();
        assert_eq!(
            kinds
                .iter()
                .filter(|entry| entry.0 == "tool_start" && (entry.1 == "a" || entry.1 == "b"))
                .count(),
            2,
            "exactly one start per call"
        );
        assert_eq!(
            kinds
                .iter()
                .filter(|entry| entry.0 == "tool_end" && (entry.1 == "a" || entry.1 == "b"))
                .count(),
            2,
            "exactly one end per call"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn json_contract_delegation_snapshot() {
        use crate::agent::SubAgentRunnerImpl;
        let dir = scratch("delegation");
        let mut ctx = cli_ctx(&dir);
        let sub_provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![LlmResponse {
            content: Some("FOUND 42".into()),
            ..Default::default()
        }]));
        ctx.subagent = Some(Arc::new(SubAgentRunnerImpl::new(
            sub_provider,
            ctx.clone(),
            "sub system".into(),
            3,
            1_000,
        )));
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![
            LlmResponse {
                tool_calls: vec![ToolCall {
                    id: "d1".into(),
                    name: "delegate".into(),
                    arguments: json!({"prompt": "find the answer"}),
                }],
                ..Default::default()
            },
            LlmResponse {
                content: Some("done".into()),
                ..Default::default()
            },
        ]));
        let mut agent = Agent::with_parallel(
            provider,
            ToolRegistry::builtin(),
            ctx,
            Some("sys".into()),
            6,
            20_000,
            2,
        );
        let mut events = Vec::new();
        let result = agent
            .run_task("delegate it", |event| events.push(event))
            .await;
        let value = contract(&agent, "delegate it", &result, events);
        assert!(value["ok"].as_bool().unwrap(), "{value}");
        assert_eq!(value["answer"], "done");
        assert_eq!(
            value["tool_calls"],
            json!([{"id": "d1", "name": "delegate", "is_error": false}])
        );
        let kinds: Vec<&str> = value["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event.get("kind").and_then(|kind| kind.as_str()).unwrap())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "round_done",
                "tool_start",
                "tool_running",
                "sub_agent_started",
                "sub_agent_progress",
                "sub_agent_progress",
                "sub_agent_done",
                "tool_end",
                "text_delta",
                "round_done"
            ],
            "the sub-agent lifecycle is visible and the delegate end follows it"
        );
        for i in 3..=6 {
            assert_eq!(value["events"][i]["id"], "d1");
        }
        assert!(
            agent
                .history
                .msgs
                .iter()
                .any(|m| m.text().contains("FOUND 42")),
            "the sub-agent's report reaches the main history"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_contract_fallback_snapshot() {
        let events = vec![
            AgentEvent::ModelFallback {
                from: "local/a".into(),
                to: "local/b".into(),
                reason: "HTTP 404".into(),
                description: "backup".into(),
                effort: None,
                context_tokens: 60_000,
            },
            AgentEvent::ToolStart {
                id: "t1".into(),
                name: "read_file".into(),
                summary: "a.txt".into(),
                intent: None,
                arguments: serde_json::Value::Null,
            },
            AgentEvent::ToolEnd {
                command_record: None,
                id: "t1".into(),
                name: "read_file".into(),
                is_error: false,
                preview: "ok".into(),
                output: "ok".into(),
                diff: None,
                elapsed_ms: 3,
            },
        ];
        let result: Result<String, AgentError> = Ok("done".into());
        let mut value = serde_json::to_value(RunReport::from_result(
            "backup".into(),
            "go".into(),
            &result,
            events,
            Default::default(),
            None,
        ))
        .unwrap();
        strip_volatile(&mut value);
        assert!(value["ok"].as_bool().unwrap(), "{value}");
        assert_eq!(
            value["events"][0],
            json!({
                "kind": "model_fallback",
                "from": "local/a",
                "to": "local/b",
                "reason": "HTTP 404",
                "description": "backup",
                "effort": null,
                "context_tokens": 60000
            })
        );
        assert_eq!(
            value["tool_calls"],
            json!([{"id": "t1", "name": "read_file", "is_error": false}])
        );
    }
}

/// Startup permission mode: `--permission-mode` wins, then `--yolo`, then
/// `agent.permission_mode`, then the `edit` default.
fn startup_mode(cfg: &config::Config, args: &EngineArgs) -> crate::tools::PermissionMode {
    if let Some(m) = args
        .permission_mode
        .as_deref()
        .and_then(crate::tools::PermissionMode::parse)
    {
        return m;
    }
    // a typo in the config used to silently mean "edit"
    if let Some(raw) = cfg.agent.permission_mode.as_deref() {
        if crate::tools::PermissionMode::parse(raw).is_none() {
            eprintln!(
                "{YELLOW}config agent.permission_mode = \"{raw}\" is not a mode (plan | read-only | review | edit | yolo) — using edit{RESET}"
            );
        }
    }
    Agent::initial_mode(cfg, args.yolo)
}

/// clap validator for `--permission-mode`: a typo fails loudly instead of
/// silently starting in `edit`.
fn parse_permission_mode(s: &str) -> Result<String, String> {
    crate::tools::PermissionMode::parse(s)
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| {
            format!(
                "unknown permission mode `{s}` (allowed: plan | read-only | review | edit | yolo)"
            )
        })
}

#[derive(Serialize)]
struct RunTool {
    id: String,
    name: String,
    is_error: Option<bool>,
    elapsed_ms: Option<u64>,
}

fn tool_calls(events: &[AgentEvent]) -> Vec<RunTool> {
    let mut calls = Vec::<RunTool>::new();
    for event in events {
        match event {
            AgentEvent::ToolStart { id, name, .. } => calls.push(RunTool {
                id: id.clone(),
                name: name.clone(),
                is_error: None,
                elapsed_ms: None,
            }),
            AgentEvent::ToolEnd {
                id,
                is_error,
                elapsed_ms,
                ..
            } => {
                if let Some(call) = calls
                    .iter_mut()
                    .rev()
                    .find(|call| call.id == *id && call.is_error.is_none())
                {
                    call.is_error = Some(*is_error);
                    call.elapsed_ms = Some(*elapsed_ms);
                }
            }
            _ => {}
        }
    }
    calls
}

#[derive(Serialize)]
struct RunReport {
    ok: bool,
    provider: String,
    task: String,
    answer: String,
    /// Public summary, answer and tool events in delivery order.
    events: Vec<AgentEvent>,
    tool_calls: Vec<RunTool>,
    /// Provider-reported token usage of this task (null if unknown).
    usage: crate::llm::Usage,
    /// USD for this run, when [usage.prices] covers the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl RunReport {
    /// The one construction path used by `kazi run` for both success and
    /// failure: the JSON contract (and its snapshots) cannot drift from what
    /// the command actually prints.
    fn from_result(
        provider: String,
        task: String,
        result: &Result<String, AgentError>,
        events: Vec<AgentEvent>,
        usage: crate::llm::Usage,
        cost_usd: Option<f64>,
    ) -> Self {
        Self {
            ok: result.is_ok(),
            provider,
            task,
            answer: result.as_ref().cloned().unwrap_or_default(),
            tool_calls: tool_calls(&events),
            events,
            usage,
            cost_usd,
            error: result.as_ref().err().map(|error| error.to_string()),
        }
    }

    fn startup_failure(task: String, provider: Option<String>, error: String) -> Self {
        Self {
            ok: false,
            provider: provider.unwrap_or_default(),
            task,
            answer: String::new(),
            events: vec![],
            tool_calls: vec![],
            usage: Default::default(),
            cost_usd: None,
            error: Some(error),
        }
    }
}

async fn run_once(
    task: &str,
    args: &EngineArgs,
    fmt: OutputFmt,
    cfg_path: Option<&Path>,
) -> anyhow::Result<u8> {
    let (mut cfg, _) = config::load(cfg_path)?;
    crate::agent::model_cache::hydrate(&mut cfg);
    let mode = startup_mode(&cfg, args);
    // `run` is the scripting/CI path: fail fast with an actionable message
    // instead of agent-construction warnings + a mid-stream 401.
    let nick = cfg
        .resolve(args.provider.as_deref(), args.model.as_deref())?
        .nick;
    cfg.api_key_for(&nick)?;
    if mode == crate::tools::PermissionMode::Review && fmt == OutputFmt::Text {
        eprintln!(
            "{DIM}note: review mode has no prompt in 'kazi run' — staged changes are refused (use the TUI for per-file review){RESET}"
        );
    }
    let agent =
        Agent::default_cli_mode(&cfg, args.provider.as_deref(), args.model.as_deref(), mode)
            .await?;
    let mut agent = agent;
    if let Some(raw) = &args.resume {
        let name = session::resolve_with(raw, Vec::new()).map_err(anyhow::Error::msg)?;
        let file = session::load(&name)?;
        let cwd = std::env::current_dir()?;
        if !session::session_cwd(&file)
            .is_some_and(|root| session::same_project(Path::new(&root), &cwd))
        {
            anyhow::bail!("Session {name} belongs to {}. Current project is {}. Choose a project with kazi chat --resume {name}.",session::session_cwd(&file).unwrap_or_else(||"unknown".into()),cwd.display());
        }
        agent.resume_context(&file);
        agent.history.msgs = file.messages;
        if fmt == OutputFmt::Text {
            println!("resumed {name} ({} messages)", agent.history.msgs_len());
        }
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    // `kazi run "/inspect src/main.rs"` uses the project's own command, same
    // expansion as the TUI (built-ins are not shadowed)
    let expanded_task = crate::agent::custom::expand_line(task, &cwd);
    let task = expanded_task.as_deref().unwrap_or(task);
    if expanded_task.is_some() && fmt == OutputFmt::Text {
        eprintln!("{DIM}(project command expanded){RESET}");
    }
    // `@image.png` travels as a message part; text attachments are already
    // expanded into `task` by the caller
    let (images, image_notes) = crate::agent::expand_image_refs(task, &cwd);
    for note in &image_notes {
        eprintln!("{YELLOW}warning:{RESET} {note}");
    }
    if !images.is_empty() && fmt == OutputFmt::Text {
        eprintln!("{DIM}attaching {} image(s){RESET}", images.len());
    }

    let mut events: Vec<AgentEvent> = Vec::new();
    let mut on_event: Box<dyn FnMut(AgentEvent)> = match fmt {
        OutputFmt::Text => Box::new(|e| console::render_event(&e)),
        OutputFmt::Json => Box::new(|e| events.push(e)),
    };

    let started = std::time::Instant::now();
    let result = agent
        .run_task_with_images(task, images, &mut on_event)
        .await;
    let elapsed = started.elapsed();
    // jobs die with this process: say so instead of letting a "started a
    // server" task read as if it were still up after kazi exited
    if let Some(jobs) = &agent.ctx.jobs {
        let running = jobs.running();
        if running > 0 {
            eprintln!(
                "{YELLOW}note:{RESET} {running} background job(s) were still running and are stopped now (headless 'kazi run' does not outlive its jobs)"
            );
        }
    }
    // the event collector holds `events`; release it before assembling output
    drop(on_event);
    let describe = agent.provider().describe();
    let usage = agent.usage();
    let report = RunReport::from_result(
        describe,
        task.to_string(),
        &result,
        events,
        usage.clone(),
        agent.cost_usd(),
    );
    match result {
        Ok(_) => {
            if fmt == OutputFmt::Json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                println!();
                let cost = agent
                    .cost_usd()
                    .map(|c| format!(" · {}", console::money(c)))
                    .unwrap_or_default();
                eprintln!(
                    "{DIM}done in {:.1}s · tokens in {} / out {}{cost}{RESET}",
                    elapsed.as_secs_f64(),
                    usage.input_tokens.unwrap_or(0),
                    usage.output_tokens.unwrap_or(0)
                );
            }
            Ok(0)
        }
        Err(e) => {
            let (code, held) = match &e {
                AgentError::RoundsExceeded(_) => (2u8, "task budget exhausted"),
                _ => (1u8, "agent failed"),
            };
            if fmt == OutputFmt::Json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                eprintln!("\n{YELLOW}{held}{RESET}\n{RED}{e}{RESET}");
                eprintln!(
                    "{DIM}failed after {:.1}s · tokens in {} / out {}{RESET}",
                    elapsed.as_secs_f64(),
                    usage.input_tokens.unwrap_or(0),
                    usage.output_tokens.unwrap_or(0)
                );
            }
            Ok(code)
        }
    }
}

fn config_cmd(init: bool) -> anyhow::Result<u8> {
    let path = config::config_path();
    if init {
        match config::write_example(&path) {
            Ok(true) => println!("wrote example config -> {}", path.display()),
            Ok(false) => println!("config already exists at {}", path.display()),
            Err(e) => {
                println!("{RED}cannot write {path:?}: {e}{RESET}");
                return Ok(1);
            }
        }
        println!("next steps:");
        println!("  1. just run `kazi` — it walks you through provider/model and stores a key");
        println!("  2. or edit the file by hand, then make a key available:");
        println!("       export <PROVIDER>_API_KEY=...   (env vars always win)");
        println!("       kazi auth set <provider>        (stored locally, see `kazi providers`)");
        return Ok(0);
    }
    println!("config path: {}", path.display());
    if path.exists() {
        match std::fs::read_to_string(&path) {
            Ok(t) => println!("\n{DIM}--- contents ---{RESET}\n{t}"),
            Err(e) => println!("{RED}cannot read {path:?}: {e}{RESET}"),
        }
    } else {
        println!("{YELLOW}no file there yet — create it with: kazi config --init{RESET}");
    }
    Ok(0)
}

fn providers_cmd(cfg_path: Option<&Path>) -> anyhow::Result<u8> {
    let (cfg, path) = config::load(cfg_path)?;
    println!("{DIM}config: {}{RESET}", path.display());
    let store = crate::auth::load().ok();
    for (nick, entry) in &cfg.providers {
        let model = entry
            .model
            .as_deref()
            .unwrap_or("(no model set: pass --model)");
        let key = if !cfg.needs_auth(nick) {
            "no key needed".to_string()
        } else {
            match cfg.kind_of_nick(nick) {
                Ok(kind) => {
                    let env_name = entry
                        .api_key_env
                        .clone()
                        .or_else(|| config::Config::default_key_env(kind).map(str::to_string))
                        .unwrap_or_default();
                    let env_ok = std::env::var(&env_name)
                        .map(|v| !v.trim().is_empty())
                        .unwrap_or(false);
                    let stored = store
                        .as_ref()
                        .map(|s| s.keys.contains_key(nick))
                        .unwrap_or(false);
                    if env_ok {
                        format!("{DIM}key: {env_name} ✓{RESET}")
                    } else if stored {
                        format!("{DIM}key: stored (kazi auth){RESET}")
                    } else {
                        format!(
                            "{YELLOW}key: missing — export {env_name} or `kazi auth set {nick}`{RESET}"
                        )
                    }
                }
                Err(_) => String::new(),
            }
        };
        println!(
            "{CYAN}{nick:<14}{RESET} type={} model={model}  {key}",
            entry.r#type
        );
    }
    Ok(0)
}

/// `kazi auth`: manage locally stored API keys. Values are never echoed back.
fn auth_cmd(cmd: Option<AuthCmd>, cfg_path: Option<&Path>) -> anyhow::Result<u8> {
    let cmd = cmd.unwrap_or(AuthCmd::List);
    match cmd {
        AuthCmd::List => {
            let store = crate::auth::load()?;
            let path = crate::auth::auth_path()?;
            if store.keys.is_empty() {
                println!(
                    "no stored keys yet — the store would be {}{DIM}(env vars always win over it){RESET}",
                    path.display()
                );
                // name the providers: "<provider>" is not a usable instruction
                if let Ok((cfg, _)) = config::load(cfg_path) {
                    let need: Vec<String> = cfg
                        .nicks()
                        .into_iter()
                        .filter(|n| cfg.needs_auth(n))
                        .collect();
                    if !need.is_empty() {
                        println!("providers that need one: {}", need.join(", "));
                        println!("store one with: {CYAN}kazi auth set <provider>{RESET}");
                    }
                }
                return Ok(0);
            }
            println!(
                "{DIM}stored keys (env vars still win): {}{RESET}",
                path.display()
            );
            for nick in store.keys.keys() {
                println!("  {CYAN}{nick}{RESET}");
            }
            Ok(0)
        }
        AuthCmd::Set { provider, key } => {
            let (cfg, _) = config::load(cfg_path)?;
            let nick = match provider {
                Some(p) => resolve_provider_nick(&cfg, &p)?,
                None => {
                    // pick interactively from the providers that need a key
                    let candidates: Vec<String> = cfg
                        .nicks()
                        .into_iter()
                        .filter(|n| {
                            cfg.kind_of_nick(n)
                                .map(|k| k != crate::llm::ProviderKind::Ollama)
                                .unwrap_or(true)
                        })
                        .collect();
                    if !std::io::stdin().is_terminal() || candidates.is_empty() {
                        anyhow::bail!(
                            "usage: kazi auth set <provider> [KEY] — run `kazi providers` to list them"
                        );
                    }
                    // default to the provider the config actually selects, not
                    // whatever sorts first alphabetically
                    let default = cfg
                        .resolve(None, None)
                        .ok()
                        .and_then(|r| candidates.iter().position(|c| c == &r.nick))
                        .unwrap_or(0);
                    match pick_one("pick a provider to store a key for", &candidates, default) {
                        Some(i) => candidates[i].clone(),
                        None => return Ok(1),
                    }
                }
            };
            let kind = cfg
                .kind_of_nick(&nick)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if kind == crate::llm::ProviderKind::Ollama {
                println!("`{nick}` is an ollama provider — it needs no API key");
                return Ok(0);
            }
            let value = match key {
                Some(k) => k,
                None => read_secret()?,
            };
            let value = value.trim().to_string();
            if value.is_empty() {
                println!("{RED}empty key — nothing stored{RESET}");
                return Ok(1);
            }
            let path = crate::auth::store(&nick, &value)?;
            println!("stored key for {CYAN}{nick}{RESET} -> {}", path.display());
            println!("{DIM}env vars still take precedence when both are set{RESET}");
            Ok(0)
        }
        AuthCmd::Remove { provider } => {
            let (cfg, _) = config::load(cfg_path)?;
            let nick = resolve_provider_nick(&cfg, &provider)?;
            match crate::auth::remove(&nick) {
                Ok(true) => {
                    println!("removed stored key for {CYAN}{nick}{RESET}");
                    Ok(0)
                }
                Ok(false) => {
                    println!("no stored key for `{nick}`");
                    Ok(1)
                }
                Err(e) => {
                    println!("{RED}cannot remove: {e}{RESET}");
                    Ok(1)
                }
            }
        }
    }
}

/// Providers get prefix resolution like sessions; exact wins.
fn resolve_provider_nick(cfg: &config::Config, name: &str) -> anyhow::Result<String> {
    if cfg.providers.contains_key(name) {
        return Ok(name.to_string());
    }
    let matches: Vec<String> = cfg
        .nicks()
        .into_iter()
        .filter(|n| n.starts_with(name))
        .collect();
    match matches.len() {
        1 => Ok(matches.into_iter().next().expect("len == 1")),
        0 => anyhow::bail!(
            "unknown provider `{name}` — configured are: {}",
            cfg.nicks().join(", ")
        ),
        _ => anyhow::bail!(
            "ambiguous provider prefix `{name}` — matches: {}",
            matches.join(", ")
        ),
    }
}

/// Read a secret without echoing: hidden prompt on a terminal, plain read
/// from piped stdin (scripts), trimmed.
fn read_secret() -> anyhow::Result<String> {
    if std::io::stdin().is_terminal() {
        // hidden prompt without pulling in a password crate:termios on unix,
        // console mode on windows
        print!("paste key (hidden), Enter to confirm: ");
        use std::io::Write;
        std::io::stdout().flush()?;
        let mut buf = String::new();
        read_line_hidden(&mut buf)?;
        println!();
        Ok(buf)
    } else {
        let mut buf = String::new();
        std::io::stdin().read_line(&mut buf)?;
        Ok(buf)
    }
}

/// One line of input with terminal echo disabled, platform-appropriate.
fn read_line_hidden(out: &mut String) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // least-bad portable option: read via console mode toggle
        use windows_hidden::*;
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut mode = 0;
        unsafe { GetConsoleMode(handle, &mut mode) };
        unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) };
        let reader = std::io::stdin();
        reader.read_line(out)?;
        unsafe { SetConsoleMode(handle, mode) };
        Ok(())
    }
    #[cfg(not(windows))]
    {
        // termios echo toggle, no external crate
        use std::os::fd::AsRawFd;
        let fd = std::io::stdin().as_raw_fd();
        let mut t: Termios = unsafe { std::mem::zeroed() };
        unsafe { tcgetattr(fd, &mut t) };
        let saved = t;
        t.c_lflag &= !ECHO;
        unsafe { tcsetattr(fd, TCSANOW, &t) };
        let r = std::io::stdin().read_line(out);
        unsafe { tcsetattr(fd, TCSANOW, &saved) };
        r?;
        Ok(())
    }
}

#[cfg(windows)]
mod windows_hidden {
    // MINIMAL Win32 console API surface (no windows crate dependency)
    pub const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6u32 as i32 as u32;
    pub const ENABLE_ECHO_INPUT: u32 = 0x0004;
    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetStdHandle(n: u32) -> isize;
        pub fn GetConsoleMode(h: isize, mode: *mut u32) -> i32;
        pub fn SetConsoleMode(h: isize, mode: u32) -> i32;
    }
}

#[cfg(not(windows))]
mod libc_termios_shim {
    // termios via libc types re-declared locally to avoid a dependency
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Termios {
        pub c_iflag: u32,
        pub c_oflag: u32,
        pub c_cflag: u32,
        pub c_lflag: u32,
        pub c_line: u8,
        pub c_cc: [u8; 32],
        pub c_ispeed: u32,
        pub c_ospeed: u32,
    }
    extern "C" {
        pub fn tcgetattr(fd: i32, t: *mut Termios) -> i32;
        pub fn tcsetattr(fd: i32, act: i32, t: *const Termios) -> i32;
    }
}
#[cfg(not(windows))]
use libc_termios_shim::*;
#[cfg(not(windows))]
const ECHO: u32 = 0o000010;
#[cfg(not(windows))]
const TCSANOW: i32 = 0;

/// Map a raw picker line to an item index: blank → `default`, a 1-based number
/// or an exact value also work. `None` when nothing matches.
fn resolve_pick(input: &str, items: &[String], default: usize) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let default = default.min(items.len() - 1);
    let t = input.trim();
    if t.is_empty() {
        return Some(default);
    }
    match t.parse::<usize>() {
        Ok(n) if n >= 1 && n <= items.len() => Some(n - 1),
        _ => items.iter().position(|it| it == t), // exact value
    }
}

/// Numbered picker for the onboarding flows (first run, `kazi auth set`):
/// prints the items and reads one line from stdin. Blank takes the default,
/// `q` cancels; `None` on EOF or nothing to choose.
fn pick_one(prompt: &str, items: &[String], default: usize) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let default = default.min(items.len() - 1);
    println!("{CYAN}{prompt}{RESET}");
    for (i, it) in items.iter().enumerate() {
        let mark = if i == default { "  (default)" } else { "" };
        println!("  {}) {it}{mark}", i + 1);
    }
    print!(
        "choose [1-{}, Enter = {}, q = cancel]: ",
        items.len(),
        default + 1
    );
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return None;
    }
    if matches!(line.trim().to_ascii_lowercase().as_str(), "q" | "quit") {
        println!("{DIM}cancelled{RESET}");
        return None;
    }
    resolve_pick(&line, items, default)
}

/// Interactive provider + model chooser for first-run onboarding: picks a
/// provider, a model for it (config + live + defaults), then stores the API
/// key when the provider needs one. Returns the `(provider, model)` to use for
/// this session, or `None` when there is nothing to pick.
async fn onboarding_pick(
    cfg: &config::Config,
    default_nick: &str,
    warn: Option<&config::ConfigError>,
) -> anyhow::Result<Option<(String, String)>> {
    if let Some(e) = warn {
        println!("{YELLOW}warning: {e}{RESET}");
    }
    let nicks = cfg.nicks();
    if nicks.is_empty() {
        println!(
            "{YELLOW}no providers configured — run `kazi config --init`, then edit the file{RESET}"
        );
        return Ok(None);
    }
    let def = nicks.iter().position(|n| n == default_nick).unwrap_or(0);
    let Some(pi) = pick_one("pick a provider", &nicks, def) else {
        return Ok(None);
    };
    let nick = nicks[pi].clone();
    let kind = cfg
        .kind_of_nick(&nick)
        .unwrap_or(crate::llm::ProviderKind::OpenAiCompat);

    let configured = cfg.providers.get(&nick).and_then(|e| e.model.clone());
    let models = crate::agent::console::model_catalog(cfg, &nick, configured.as_deref()).await;
    let model = if models.is_empty() {
        configured.clone().unwrap_or_default()
    } else {
        let mdef = configured
            .as_ref()
            .and_then(|c| models.iter().position(|m| m == c))
            .unwrap_or(0);
        match pick_one("pick a model", &models, mdef) {
            Some(mi) => models[mi].clone(),
            None => configured.clone().unwrap_or_default(),
        }
    };
    if model.is_empty() {
        println!("{YELLOW}no model chosen — set `model` in config or pass --model{RESET}");
        return Ok(None);
    }

    // store a key unless the provider is keyless (ollama) or already has one
    if kind != crate::llm::ProviderKind::Ollama && cfg.api_key_for(&nick).is_err() {
        let value = read_secret()?;
        let value = value.trim();
        if value.is_empty() {
            println!("{DIM}skipped — export the env var before first use{RESET}");
        } else {
            match crate::auth::store(&nick, value) {
                Ok(path) => println!("stored key for {CYAN}{nick}{RESET} -> {}", path.display()),
                Err(e) => println!("{RED}cannot store key: {e}{RESET}"),
            }
        }
    }
    Ok(Some((nick, model)))
}

fn tools_cmd() -> anyhow::Result<u8> {
    // list what the agent would actually have here: skills add `use_skill`
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let skills = std::sync::Arc::new(crate::agent::skills::discover(&cwd));
    let registry = ToolRegistry::builtin().with_skills(skills.clone());
    println!("{}", registry.catalog());
    if !skills.is_empty() {
        println!(
            "\n{} skill(s) available to use_skill: {}",
            skills.len(),
            skills
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(0)
}

fn sessions_cmd(find: Option<&str>, regex: bool, reindex: bool) -> anyhow::Result<u8> {
    if reindex {
        println!("Indexed {} conversations", session::reindex()?);
        return Ok(0);
    }
    if let Some(text) = find {
        let hits = session::search_with(text, regex, 3, 40).map_err(anyhow::Error::msg)?;
        if hits.is_empty() {
            println!("no saved session mentions {text:?} (user/assistant text only)");
            return Ok(0);
        }
        println!("{} hit(s) for {text:?}:", hits.len());
        for h in hits {
            println!(
                "{CYAN}{}{RESET}  {DIM}{} line {}{RESET}  {}",
                h.session, h.role, h.line, h.snippet
            );
        }
        println!("{DIM}resume one with: kazi chat --resume <session>{RESET}");
        return Ok(0);
    }
    let summaries = crate::agent::session::list_summaries();
    if summaries.is_empty() {
        println!("no saved sessions yet — chat sessions save automatically after each task");
        return Ok(0);
    }
    let favorites = session::favorites();
    for s in summaries {
        let marker = if favorites.contains(&s.name) {
            "★ "
        } else {
            ""
        };
        let topic: String = s.topic.as_deref().unwrap_or("-").replace(['\n', '\r'], " ");
        let age = age_label(if s.meta.active > 0 {
            s.meta.active / 1_000_000_000
        } else {
            s.saved_at
        });
        let cwd = s
            .cwd
            .as_deref()
            .map(|c| format!("  {DIM}in {c}{RESET}"))
            .unwrap_or_default();
        println!(
            "{marker}{CYAN}{:<24}{RESET} {:>3} msgs  {DIM}{age:>4}{RESET}  {topic}{cwd}",
            if s.title() == s.name {
                s.name.clone()
            } else {
                format!("{} ({})", s.title(), s.name)
            },
            s.messages
        );
    }
    Ok(0)
}

/// Human age label for a save timestamp (`3m`, `4h`, `2d`).
fn age_label(saved_at: u64) -> String {
    let secs = crate::agent::session::now_secs().saturating_sub(saved_at);
    match secs {
        0..=59 => "now".to_string(),
        60..=3_599 => format!("{}m", secs / 60),
        3_600..=86_399 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// Delete a saved session (`kazi rm <name-prefix>`).
fn rm_cmd(session: &str) -> anyhow::Result<u8> {
    match crate::agent::session::delete(session) {
        Ok(Some(name)) => {
            println!("deleted {name}");
            Ok(0)
        }
        Ok(None) => Ok(0), // unreachable today; keep exhaustive anyway
        Err(e) => {
            println!("{RED}rm failed: {e}{RESET}");
            Ok(1)
        }
    }
}

fn export_cmd(session: &str, out: Option<&Path>, force: bool) -> anyhow::Result<u8> {
    let name = match crate::agent::session::resolve(session) {
        Some(n) => n,
        None => {
            let matches: Vec<String> = crate::agent::session::list()
                .into_iter()
                .filter(|n| n.starts_with(session))
                .collect();
            let why = if matches.len() > 1 {
                format!("`{session}` is ambiguous — matches: {}", matches.join(", "))
            } else {
                format!("no saved session matches `{session}`")
            };
            println!("{RED}{why}{RESET}");
            return Ok(1);
        }
    };
    let f = crate::agent::session::load(&name)?;
    let md = crate::agent::session::export_markdown(&f);
    let target = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(format!("{name}.md")));
    if target.exists() && !force {
        println!(
            "{RED}{} already exists — pass --force to overwrite{RESET}",
            target.display()
        );
        return Ok(1);
    }
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&target, md)?;
    println!("wrote {}", target.display());
    Ok(0)
}
