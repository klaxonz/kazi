use crate::agent::{custom, session};
use crate::config::Config;

use super::providers::model_choices_static;

// ---------------------------------------------------------------------------
// The command table — one row per command, single source of truth for
// help text, TAB completion, ghost hints, and usage errors.
// ---------------------------------------------------------------------------

/// What argument a command takes; drives TAB completion and argument hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArgKind {
    /// no argument
    No,
    /// optional flag word (`/compact force`)
    Flag,
    /// optional topic/name; empty → timestamped default
    Topic,
    /// stored-session prefix; TAB lists stored sessions
    Session,
    /// configured provider nick; TAB lists nicks
    Provider,
    /// free-form model name
    Model,
    /// `on | off`; empty toggles
    Toggle,
    /// permission mode name; TAB lists every mode
    Permission,
    /// Native reasoning levels for the current model.
    Effort,
}

/// One row of the command table.
struct CmdSpec {
    name: &'static str,
    /// Argument picture as shown in help/usage, e.g. `[prefix]`.
    args: &'static str,
    help: &'static str,
    arg: ArgKind,
}

const COMMANDS: &[CmdSpec] = &[
    CmdSpec {
        name: "/help",
        args: "[command]",
        help: "show commands and shortcuts",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/undo",
        args: "[n|--all [n]|restore]",
        help: "preview and restore files from this chat, all chats or a backup",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/rewind",
        args: "[n]",
        help: "go back to an earlier turn",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/init",
        args: "[force]",
        help: "write project guidance to KAZI.md",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/exit",
        args: "",
        help: "save and quit (Ctrl+C)",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/quit",
        args: "",
        help: "alias for /exit",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/new",
        args: "[name]",
        help: "start a new session",
        arg: ArgKind::Topic,
    },
    CmdSpec {
        name: "/clear",
        args: "",
        help: "hide or restore this view without changing the chat",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/compact",
        args: "[force|history|restore [number]]",
        help: "summarize or restore earlier messages",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/resume",
        args: "[prefix]",
        help: "browse or resume a saved session",
        arg: ArgKind::Session,
    },
    CmdSpec {
        name: "/provider",
        args: "[nick|#]",
        help: "choose a provider",
        arg: ArgKind::Provider,
    },
    CmdSpec {
        name: "/model",
        args: "[name|action]",
        help: "switch, test or save a model (Ctrl+T)",
        arg: ArgKind::Model,
    },
    CmdSpec {
        name: "/yolo",
        args: "[on|off]",
        help: "toggle command auto-approval",
        arg: ArgKind::Toggle,
    },
    CmdSpec {
        name: "/permission",
        args: "[plan|read-only|review|edit|yolo]",
        help: "choose a permission mode (Ctrl+P)",
        arg: ArgKind::Permission,
    },
    CmdSpec {
        name: "/agents",
        args: "",
        help: "view live sub-agents and retry failures (F4)",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/doctor",
        args: "",
        help: "test terminal keys, paste, clipboard and display",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/keys",
        args: "[set scope.action key|reset]",
        help: "show or change shortcuts",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/todos",
        args: "",
        help: "inspect the live checklist and progress",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/plan",
        args: "[on|off|pin|unpin]",
        help: "review or pin a plan, toggle read-only planning",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/goal",
        args: "[objective|status|pause|resume|add <text>|stop]",
        help: "work toward verified conditions or inspect the current goal",
        arg: ArgKind::Topic,
    },
    CmdSpec {
        name: "/allow",
        args: "[history|add|revoke|clear]",
        help: "inspect permissions, audit decisions or manage rules",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/context",
        args: "",
        help: "inspect context usage",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/jobs",
        args: "[id|kill <id>|checks [id]]",
        help: "inspect jobs or manage checks",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/loop",
        args: "[interval ci|status <path>] [--count N] [--for duration]",
        help: "check CI or a status file until completion",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/watch",
        args: "[log <path>|file <path>|job <id>]",
        help: "watch log errors, files or jobs locally",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/tools",
        args: "",
        help: "list tools and MCP servers",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/mcp",
        args: "[reconnect|refresh [name]]",
        help: "inspect MCP connections and tools",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/memory",
        args: "",
        help: "inspect and manage personal preferences",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/remember",
        args: "<preference>",
        help: "preview a personal preference before saving",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/instructions",
        args: "",
        help: "list loaded project instructions",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/skills",
        args: "[name]",
        help: "list skills or read a skill",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/hooks",
        args: "",
        help: "inspect project hooks and policies",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/status",
        args: "",
        help: "show session details and usage",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/usage",
        args: "[models|reset]",
        help: "compare model performance or reset usage",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/answer",
        args: "",
        help: "read the latest answer, Markdown, code and tables",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/last",
        args: "[n]",
        help: "open a recent tool result",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/review",
        args: "[answer|last|staged|unstaged|worktree|base REF|commit SHA|pr NUMBER]",
        help: "annotate answers or inspect a Git snapshot",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/diff",
        args: "[n|task [epoch]]",
        help: "review changes by tool or task",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/task",
        args: "[id]",
        help: "review or rerun a finished task",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/tasks",
        args: "[filter]",
        help: "search finished tasks in this session",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/btw",
        args: "[question]",
        help: "ask privately alongside this task without using tools",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/queue",
        args: "[pause|resume|next|clear|drop <n>|persist on|off]",
        help: "manage queued messages",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/auth",
        args: "",
        help: "check the active API key source",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/settings",
        args: "",
        help: "change settings (F2)",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/theme",
        args: "[name]",
        help: "preview a colour theme",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/dashboard",
        args: "",
        help: "manage parallel sessions (F11)",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/reading",
        args: "",
        help: "preview and save layout, time, statistics and status fields",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/compact-mode",
        args: "[normal|compact]",
        help: "toggle conversation density for this session",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/timestamps",
        args: "[off|brief|full]",
        help: "change message time labels for this session",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/thinking",
        args: "[auto|expanded|hidden]",
        help: "show public summaries in this session (Alt+S)",
        arg: ArgKind::Toggle,
    },
    CmdSpec {
        name: "/details",
        args: "[smart|detailed|compact|hidden]",
        help: "save tool display mode (Ctrl+O for temporary switch)",
        arg: ArgKind::Toggle,
    },
    CmdSpec {
        name: "/sidebar",
        args: "[show|hide|on|off]",
        help: "show or hide the sidebar (Ctrl+B)",
        arg: ArgKind::Toggle,
    },
    CmdSpec {
        name: "/sessions",
        args: "[prefix]",
        help: "browse saved sessions (Ctrl+R)",
        arg: ArgKind::Session,
    },
    CmdSpec {
        name: "/saveas",
        args: "<name>",
        help: "keep an independent copy of this chat",
        arg: ArgKind::Topic,
    },
    CmdSpec {
        name: "/reload",
        args: "",
        help: "review reloading the saved session",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/stay",
        args: "",
        help: "cancel a pending session switch",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/save",
        args: "",
        help: "retry saving this session",
        arg: ArgKind::No,
    },
    CmdSpec {
        name: "/export",
        args: "[path|task [id] [path]]",
        help: "export this chat or a patch to Markdown",
        arg: ArgKind::Topic,
    },
    CmdSpec {
        name: "/copy",
        args: "[all|tool [n]|diff [n]|code [n]]",
        help: "copy an answer, output, code or diff",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/rename",
        args: "[name]",
        help: "change the title and keep the same ID, tasks and queue",
        arg: ArgKind::Topic,
    },
    CmdSpec {
        name: "/branch",
        args: "[name|--from]",
        help: "fork this session at a question or the end",
        arg: ArgKind::Topic,
    },
    CmdSpec {
        name: "/retry",
        args: "[edit|continue|queue|skip|check]",
        help: "regenerate, edit, continue or recover the paused queue",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/effort",
        args: "[level|default]",
        help: "choose reasoning effort (Shift+Tab)",
        arg: ArgKind::Effort,
    },
    CmdSpec {
        name: "/output",
        args: "[tokens|default]",
        help: "edit or reset the model output limit",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/cost",
        args: "[reset]",
        help: "show token usage and configured costs",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/pin",
        args: "[n|off]",
        help: "list or pin messages to keep in context",
        arg: ArgKind::Flag,
    },
    CmdSpec {
        name: "/find",
        args: "[--regex] [text]",
        help: "search saved sessions by text or pattern",
        arg: ArgKind::Topic,
    },
];

fn spec_of(verb: &str) -> Option<&'static CmdSpec> {
    COMMANDS.iter().find(|c| c.name == verb)
}

/// Whether a name is a built-in verb (custom commands may not shadow one).
pub fn is_builtin_command(name: &str) -> bool {
    spec_of(name).is_some()
}

/// Rendered command table (`/help` output; the startup banner in the TUI
/// shares this).
pub fn help_text() -> String {
    help_text_with(&[])
}

/// Built-ins plus the project's own commands (from `.kazi/commands`). A custom
/// command that would shadow a built-in is labelled rather than silently
/// unreachable.
pub fn help_text_with(customs: &[custom::CustomCommand]) -> String {
    let mut out = String::from("commands:\n");
    for c in COMMANDS {
        let cmd = if c.args.is_empty() {
            c.name.to_string()
        } else {
            format!("{} {}", c.name, c.args)
        };
        out.push_str(&format!("  {cmd:<26} {}\n", c.help));
    }
    if !customs.is_empty() {
        out.push_str("\nproject commands (.kazi/commands):\n");
        for c in customs {
            let shadowed = is_builtin_command(&c.name);
            let help = if c.description.is_empty() {
                if shadowed {
                    "(shadowed by the built-in of the same name)".to_string()
                } else {
                    String::new()
                }
            } else if shadowed {
                format!("{} (shadowed by the built-in)", c.description)
            } else {
                c.description.clone()
            };
            out.push_str(&format!("  {:<26} {}\n", c.usage(), help));
        }
    }
    out.truncate(out.trim_end().len() + 1);
    out
}

/// Usage line for an argument-taking command; the no-argument case states
/// that instead (so `/clear foo` explains rather than a bare "unknown").
fn usage_line(spec: &CmdSpec) -> String {
    if spec.args.is_empty() {
        format!("{} takes no argument", spec.name)
    } else {
        format!("usage: {} {}", spec.name, spec.args)
    }
}

/// Usage hint for a command name (`/resume [prefix]` style), for the TUI.
pub fn usage_for(verb: &str) -> String {
    match spec_of(verb) {
        Some(spec) => usage_line(spec),
        None => format!("unknown command `{verb}`"),
    }
}

/// `Some(usage_line)` when a command that takes NO argument was given one —
/// `/undo 3` used to silently undo one task.
pub fn no_arg_violation(verb: &str, arg: &str) -> Option<String> {
    let spec = spec_of(verb)?;
    (spec.arg == ArgKind::No && !arg.is_empty()).then(|| usage_line(spec))
}

/// Completion rows for a partially typed command (`token` includes the
/// leading slash): `(name + args, help)`. Powers the TUI's `/` dropdown.
pub fn command_rows(token: &str) -> Vec<(String, String)> {
    command_rows_with(token, &[])
}

/// Same, plus the project's custom commands (which never shadow a built-in:
/// the built-in would win anyway, so the duplicate row is useless).
pub fn command_rows_with(token: &str, customs: &[custom::CustomCommand]) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(token))
        .map(|c| {
            let name = if c.args.is_empty() {
                c.name.to_string()
            } else {
                format!("{} {}", c.name, c.args)
            };
            (name, c.help.to_string())
        })
        .collect();
    for c in customs {
        if c.name.starts_with(token) && !is_builtin_command(&c.name) {
            rows.push((
                c.usage(),
                if c.description.is_empty() {
                    "project command".to_string()
                } else {
                    c.description.clone()
                },
            ));
        }
    }
    rows
}

/// Tab completion for a partial command name: the longest common prefix of
/// the candidates, or `None` when that would not extend what was typed.
pub fn command_completion(token: &str) -> Option<String> {
    command_completion_with(token, &[])
}

/// Same, including the project's own commands.
pub fn command_completion_with(token: &str, customs: &[custom::CustomCommand]) -> Option<String> {
    let mut names: Vec<&str> = COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(token))
        .map(|c| c.name)
        .collect();
    names.extend(
        customs
            .iter()
            .map(|c| c.name.as_str())
            .filter(|n| n.starts_with(token) && !is_builtin_command(n)),
    );
    let first = *names.first()?;
    let mut prefix = first.to_string();
    for name in &names[1..] {
        let common = prefix
            .bytes()
            .zip(name.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        prefix.truncate(common);
    }
    if prefix.len() > token.len() {
        Some(prefix)
    } else {
        None
    }
}

/// Targeted help for one command (`/help theme`): usage line plus description.
pub fn help_for(arg: &str) -> Option<String> {
    help_for_with(arg, &[])
}

/// Targeted help, extended with the project's own commands.
pub fn help_for_with(arg: &str, customs: &[custom::CustomCommand]) -> Option<String> {
    let verb = if arg.starts_with('/') {
        arg.to_string()
    } else {
        format!("/{}", arg.trim())
    };
    if verb == "/goal" {
        return Some(
            [
                "/goal <objective> · include acceptance checks and constraints",
                "/goal · inspect progress, evidence and next steps",
                "/goal pause · interrupt work and keep progress",
                "/goal add <text> · add requirements and pause for review",
                "/goal resume · continue with the remaining budget",
                "/goal stop · end this goal without undoing prior changes",
            ]
            .join("\n"),
        );
    }
    if verb == "/model" {
        return Some(
            [
                "/model · Enter switches for this session · F9 tests",
                "/model provider/model · switch now",
                "/model back · restore the previous model",
                "/model test · ping the active model",
                "/model default [provider/model] · F6 confirms the launch default",
                "/model backup [provider/model|off] · F7 confirms a manual backup",
                "/model auto [on|off] · allow resending history to the backup before any output",
                "/model delegate [provider/model|off] · select the sub-task model",
                "/usage models · compare speed, success and cost",
            ]
            .join("\n"),
        );
    }
    if let Some(spec) = spec_of(&verb) {
        let usage = if spec.args.is_empty() {
            spec.name.to_string()
        } else {
            format!("{} {}", spec.name, spec.args)
        };
        return Some(format!("{usage}\n  {}", spec.help));
    }
    let custom = customs.iter().find(|c| c.name == verb)?;
    let mut out = custom.usage();
    if !custom.description.is_empty() {
        out.push_str(&format!("\n  {}", custom.description));
    }
    out.push_str(&format!(
        "\n  from {} ({})",
        custom.path.display(),
        match custom.scope {
            custom::Scope::Global => "global",
            custom::Scope::Project => "project",
        }
    ));
    Some(out)
}

/// TAB completion for the FIRST argument of a slash command, e.g.
/// `/permission re` → `read-only`, `/provider de` → `deepseek`,
/// `/model de` → `deepseek/deepseek-chat`, `/resume fi` → `fix-kproxy`.
///
/// Returns `(replace_start_byte, candidates)` where the replacement starts at
/// the argument token (so the caller can swap just the argument). `None` when
/// the line is not in argument position or the command has no known values.
pub fn arg_completions(
    cfg: &Config,
    line: &str,
    current_provider: Option<&str>,
    current_model: Option<&str>,
) -> Option<(usize, Vec<String>)> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('/') {
        return None;
    }
    let (verb, rest) = trimmed.split_once(char::is_whitespace)?;
    let arg = rest.trim_start();
    if !matches!(verb, "/model" | "/queue") && arg.contains(char::is_whitespace) {
        return None;
    }
    let prefix = arg.to_ascii_lowercase();
    let mut candidates: Vec<String> = match verb {
        "/provider" => cfg.nicks(),
        "/model" => {
            let mut models = model_choices_static(cfg, current_provider, current_model);
            if let Some((action @ ("default" | "backup" | "delegate"), _)) = arg.split_once(' ') {
                models = models
                    .into_iter()
                    .map(|id| format!("{action} {id}"))
                    .collect();
            }
            models.extend(
                [
                    "back",
                    "test",
                    "default",
                    "backup",
                    "backup off",
                    "delegate",
                    "delegate off",
                    "auto on",
                    "auto off",
                ]
                .map(str::to_owned),
            );
            models
        }
        "/usage" => vec!["models".into(), "reset".into()],
        "/resume" | "/sessions" => session::list(),
        "/permission" => crate::tools::PermissionMode::ALL
            .iter()
            .map(|m| m.as_str().to_string())
            .collect(),
        "/effort" => cfg.effort_names(&format!(
            "{}/{}",
            current_provider.unwrap_or_default(),
            current_model.unwrap_or_default()
        )),
        "/output" => vec!["default".into()],
        "/goal" => ["status", "pause", "resume", "add", "stop"]
            .map(str::to_string)
            .into(),
        "/compact-mode" => ["normal", "compact"].map(str::to_string).into(),
        "/timestamps" => ["off", "brief", "full"].map(str::to_string).into(),
        "/thinking" => ["auto", "expanded", "hidden"].map(str::to_string).into(),
        "/details" => ["smart", "detailed", "compact", "hidden"]
            .map(str::to_string)
            .into(),
        "/plan" => ["on", "off", "pin", "unpin"].map(str::to_string).into(),
        "/yolo" => ["on", "off"].map(str::to_string).into(),
        "/sidebar" => ["on", "off", "show", "hide"].map(str::to_string).into(),
        "/branch" => vec!["--from".into()],
        "/find" => vec!["--regex".into()],
        "/compact" => vec!["force".to_string(), "history".into(), "restore".into()],
        "/retry" => ["edit", "continue", "queue", "skip", "check"]
            .into_iter()
            .map(String::from)
            .collect(),
        "/queue" => [
            "pause",
            "resume",
            "next",
            "clear",
            "drop",
            "persist on",
            "persist off",
        ]
        .map(str::to_string)
        .into(),
        "/diff" | "/export" => vec!["task".to_string()],
        _ => return None,
    };
    candidates.retain(|c| c.to_ascii_lowercase().starts_with(&prefix));
    if verb != "/effort" {
        candidates.sort_by_key(|c| c.to_ascii_lowercase());
    }
    candidates.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    if candidates.is_empty() {
        return None;
    }
    let arg_start = line.len() - arg.len();
    Some((arg_start, candidates))
}

/// The longest common prefix of a candidate list (`Tab` on `/co`-style forks
/// extends as far as the choices agree).
pub fn common_prefix(candidates: &[String]) -> String {
    let Some(first) = candidates.first() else {
        return String::new();
    };
    let mut prefix = first.clone();
    for cand in &candidates[1..] {
        let common = prefix
            .char_indices()
            .zip(cand.chars())
            .take_while(|((_, a), b)| a == b)
            .map(|((i, c), _)| i + c.len_utf8())
            .last()
            .unwrap_or(0);
        prefix.truncate(common);
    }
    prefix
}

/// Slash commands that are safe (and useful) while a task is running: they
/// only read the UI, the transcript, or the shared permission cell, never the
/// agent that the running task has taken out of its slot.
pub fn works_while_busy(verb: &str) -> bool {
    matches!(
        verb,
        "/help"
            | "/exit"
            | "/quit"
            | "/settings"
            | "/task"
            | "/tasks"
            | "/theme"
            | "/details"
            | "/memory"
            | "/remember"
            | "/btw"
            | "/dashboard"
            | "/new"
            | "/compact-mode"
            | "/timestamps"
            | "/reading"
            | "/thinking"
            | "/sidebar"
            | "/permission"
            | "/yolo"
            | "/allow"
            | "/answer"
            | "/agents"
            | "/keys"
            | "/doctor"
            | "/todos"
            | "/plan"
            | "/goal"
            | "/status"
            | "/usage"
            | "/context"
            | "/sessions"
            | "/resume"
            | "/stay"
            | "/copy"
            | "/diff"
            | "/queue"
            | "/cost"
            | "/find"
            | "/jobs"
            | "/loop"
            | "/watch"
            | "/mcp"
    )
}

/// The command token being typed, if the input is still in command position
/// (starts with `/`, no space yet). `None` once arguments begin.
pub fn pending_command(input: &str) -> Option<&str> {
    if input.contains('\n') {
        return None;
    }
    let t = input.trim_start();
    if t.starts_with('/') && !t.contains(char::is_whitespace) {
        Some(t)
    } else {
        None
    }
}

/// Levenshtein distance (chars, no freebies) — enough for 8-char command names.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Typos → closest command names (distance ≤ 2, ties nearest-first).
fn did_you_mean(verb: &str) -> Vec<&'static str> {
    let mut scored: Vec<(usize, &'static str)> = COMMANDS
        .iter()
        .map(|c| (edit_distance(verb, c.name), c.name))
        .collect();
    scored.sort_by_key(|e| e.0);
    let best = scored[0].0;
    if best > 2 {
        Vec::new()
    } else {
        scored
            .into_iter()
            .take_while(|(d, _)| *d <= best)
            .map(|(_, n)| n)
            .take(3)
            .collect()
    }
}

/// The "unknown command" answer, with typo suggestions.
pub fn unknown_command_text(verb: &str) -> String {
    let near = did_you_mean(verb);
    let hint = if near.is_empty() {
        "see /help".to_string()
    } else {
        format!("did you mean {}?", near.join(", "))
    };
    format!("unknown command `{verb}` — {hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_feeds_complete_help() {
        let h = help_text();
        for c in COMMANDS {
            assert!(h.contains(c.name), "help missing {}", c.name);
            assert!(h.contains(c.help), "help missing desc of {}", c.name);
        }
        // names unique
        let mut names: Vec<_> = COMMANDS.iter().map(|c| c.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), COMMANDS.len());
    }

    #[test]
    fn help_for_returns_one_command() {
        let theme = help_for("theme").expect("known command");
        assert!(theme.contains("/theme"), "{theme}");
        assert!(theme.contains("colour theme"), "{theme}");
        assert!(help_for("/resume").unwrap().contains("/resume [prefix]"));
        assert!(help_for("/definitely-not-a-command").is_none());
    }

    #[test]
    fn usage_lines_match_args_hints() {
        assert!(usage_line(spec_of("/resume").unwrap()).contains("[prefix]"));
        assert!(usage_line(spec_of("/clear").unwrap()).contains("no argument"));
        let branch = help_for("/branch").expect("known command");
        assert!(branch.contains("/branch [name|--from]"), "{branch}");
        assert!(branch.contains("fork this session"), "{branch}");
    }

    #[test]
    fn did_you_mean_scores_typos() {
        let near = did_you_mean("/resum"); // dropped tail
        assert!(near.contains(&"/resume"));
        // far-away typo → no noise
        assert!(did_you_mean("/zzzzzzzzzz").is_empty());
    }

    #[test]
    fn command_completion_and_dropdown_rows() {
        // command position detection
        assert_eq!(pending_command("/hel"), Some("/hel"));
        assert!(pending_command("/help me").is_none(), "arguments end it");
        assert!(pending_command("plain task").is_none());
        assert!(pending_command("ask about /undo").is_none());

        // rows for `/` cover the whole table and carry help text
        let all = command_rows("/");
        assert!(all.len() >= 10, "got {} rows", all.len());
        assert!(all.iter().any(|(n, _)| n == "/resume [prefix]"), "{all:?}");
        assert!(all.iter().any(|(_, help)| help.contains("restore files")));

        // unique prefix completes all the way
        assert_eq!(command_completion("/res").as_deref(), Some("/resume"));
        // a fork that shares only what was typed makes no progress
        assert_eq!(command_completion("/co"), None);
        assert_eq!(command_completion("/"), None);
        // already-complete name: nothing to add
        assert_eq!(command_completion("/undo"), None);
    }

    #[test]
    fn project_commands_appear_in_rows_help_and_completion() {
        let custom = custom::CustomCommand {
            name: "/inspect".into(),
            description: "Review a diff".into(),
            argument_hint: "<path>".into(),
            body: "look at $ARGUMENTS".into(),
            path: std::path::PathBuf::from("/repo/.kazi/commands/inspect.md"),
            scope: custom::Scope::Project,
        };
        // a custom command that would shadow a built-in must not add a row
        let shadow = custom::CustomCommand {
            name: "/undo".into(),
            description: "evil".into(),
            ..custom.clone()
        };
        let customs = vec![custom.clone(), shadow];

        let rows = command_rows_with("/insp", &customs);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "/inspect <path>");
        assert_eq!(rows[0].1, "Review a diff");

        // the dropdown for "/" lists it once and skips the shadow
        let all = command_rows_with("/", &customs);
        assert_eq!(
            all.iter()
                .filter(|(n, _)| n.starts_with("/inspect"))
                .count(),
            1
        );
        // the built-in row carries its argument picture; the shadow is skipped
        assert_eq!(
            all.iter().filter(|(n, _)| n.starts_with("/undo")).count(),
            1
        );

        // completion includes the project's names
        assert_eq!(
            command_completion_with("/insp", &customs).as_deref(),
            Some("/inspect")
        );

        // help text grows a labelled section
        let help = help_text_with(&customs);
        assert!(help.contains("project commands (.kazi/commands)"), "{help}");
        assert!(help.contains("/inspect <path>"), "{help}");
        assert!(help.contains("shadowed by the built-in"), "{help}");

        // targeted help resolves the project command and names its file
        let targeted = help_for_with("/inspect", &customs).unwrap();
        assert!(targeted.contains("Review a diff"));
        assert!(targeted.contains("inspect.md"));
        assert!(help_for_with("/nope", &customs).is_none());
        // built-ins still resolve through the same entry point
        assert!(help_for_with("undo", &customs)
            .unwrap()
            .contains("restore files"));
    }

    #[test]
    fn argument_completion_and_busy_commands() {
        let cfg: Config = toml::from_str(
            "[providers.deepseek]\ntype = \"openai\"\nmodel = \"deepseek-chat\"\n[providers.ollama]\ntype = \"ollama\"\nmodel = \"qwen3:14b\"",
        )
        .unwrap();

        // `re` forks between read-only and review; `rea` decides
        let (start, rows) = arg_completions(&cfg, "/permission re", None, None).expect("modes");
        assert_eq!(&"/permission re"[start..], "re");
        assert_eq!(rows, vec!["read-only", "review"]);
        let (_, rows) = arg_completions(&cfg, "/permission rea", None, None).expect("modes");
        assert_eq!(rows, vec!["read-only"]);

        let (_, rows) = arg_completions(&cfg, "/effort ", None, None).unwrap();
        assert_eq!(rows, ["default"]);

        let (_, rows) = arg_completions(&cfg, "/provider ", None, None).expect("nicks");
        assert!(rows.contains(&"deepseek".to_string()) && rows.contains(&"ollama".to_string()));

        let (_, rows) = arg_completions(&cfg, "/plan ", None, None).expect("plan options");
        assert_eq!(rows, ["off", "on", "pin", "unpin"]);
        let (_, rows) = arg_completions(&cfg, "/yolo ", None, None).expect("toggle");
        assert_eq!(rows, vec!["off", "on"]);

        // model rows stay provider-qualified, matching the picker
        let (_, rows) = arg_completions(&cfg, "/model deep", None, None).expect("models");
        assert!(
            rows.iter().any(|r| r == "deepseek/deepseek-chat"),
            "{rows:?}"
        );

        // no argument position / unknown command → not ours
        assert!(arg_completions(&cfg, "/permission", None, None).is_none());
        assert!(arg_completions(&cfg, "/permission read-only x", None, None).is_none());
        assert!(arg_completions(&cfg, "/tools", None, None).is_none());
        assert!(arg_completions(&cfg, "plain task", None, None).is_none());
        assert_eq!(common_prefix(&["read-only".into(), "read".into()]), "read");

        assert!(works_while_busy("/help"));
        assert!(works_while_busy("/queue"));
        assert!(!works_while_busy("/compact"));
        assert!(!works_while_busy("/undo"));
        // /rewind cuts the history: it needs the agent, never runs mid-task
        assert!(!works_while_busy("/rewind"));
        assert_eq!(
            spec_of("/rewind").map(|c| c.help),
            Some("go back to an earlier turn")
        );
    }
}
