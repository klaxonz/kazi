//! Shared chat front-end support: the slash-command table, the plain-stdout
//! event renderer (`kazi run`'s progress output), the terminal stdin approver,
//! persisted input history, `@path` completion, and provider/model catalogs.
//!
//! Slash commands are TABLE-DRIVEN: the single `COMMANDS` list feeds the help
//! text, TAB completion, ghost-text hints, and usage errors alike. Adding a
//! command = one table row + the one TUI match arm that acts on it; nothing
//! else to keep in sync.
//!
//! Design invariants:
//! - writing is ALWAYS autosave (`/new`, `/clear`, `/resume` only choose *where*);
//!   there is no manual `/save`, so a rename can never silently fork autosave
//! - `/clear` repoints autosave at a fresh timestamped file — it can never
//!   overwrite the session file the history came from
//!
//! Printing is ASCII (+ VT colors where harmless) so output stays readable
//! even on legacy Windows codepages (GBK/CMD).

mod commands;
mod input;
mod providers;
mod reports;
mod sessions;

use std::io::Write;

use async_trait::async_trait;

use crate::agent::AgentEvent;
use crate::tools::{Approver, Decision};

pub use commands::{
    arg_completions, command_completion, command_completion_with, command_rows, command_rows_with,
    common_prefix, help_for, help_for_with, help_text, help_text_with, is_builtin_command,
    no_arg_violation, pending_command, unknown_command_text, usage_for, works_while_busy,
};
pub use input::{at_path_completions, complete_at_path, load_input_history, remember_input};
pub(super) use input::{load_entries, remember_entry, HistoryEntry};
pub use providers::{
    all_model_choices, auth_report, model_catalog, model_choices_static, providers_text,
    resolve_model_arg,
};
pub(super) use reports::{context_panel, context_percent, last_tool_result};
pub use reports::{
    context_report, cost_report, last_tool_text, money, parse_back, status_text,
    status_text_with_cost, CostContext,
};

pub use sessions::{
    resume_text, rewind_text, sessions_text, slugify, start_new_session, task_changes,
    undo_task_changes, undo_tasks, undo_text,
};

const CYAN: &str = "\x1b[36m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const RESET: &str = "\x1b[0m";

/// CLI prompts collect a decision. The engine owns the grants.
#[derive(Default)]
pub struct StdinApprover {}

/// Pure answer mapping so the prompt logic is testable.
fn decision_from_input(input: &str) -> Decision {
    match input.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Decision::Allow,
        "a" | "always" => Decision::AllowSession,
        "" | "n" | "no" => Decision::Deny(None),
        // anything else is a reason to hand to the model
        _ => Decision::Deny(Some(input.trim().to_string())),
    }
}

#[async_trait]
impl Approver for StdinApprover {
    async fn decide(&self, tool: &str, summary: &str) -> Decision {
        let remember = if tool == "run_command" {
            "[a] exact command (session)"
        } else {
            ""
        };
        print!(
            "\n{YELLOW}[{tool}] requests approval{RESET}\n{summary}\napprove? [y] once  {remember}  [n] no  — or type a reason to decline with it: "
        );
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        decision_from_input(&line)
    }
}

/// Render one agent event to plain stdout — `kazi run`'s streaming output
/// (headless progress; the TUI renders its own events).
pub fn render_event(ev: &AgentEvent) {
    match ev {
        AgentEvent::SteeringDelivered { .. }
        | AgentEvent::SummaryStart
        | AgentEvent::SummaryDelta { .. }
        | AgentEvent::SummaryEnd => {}
        AgentEvent::PreparingAgents { count } => eprintln!("{DIM}[sub] preparing {count}{RESET}"),
        AgentEvent::SubAgentProgress { .. } => {}
        AgentEvent::SubAgentStarted { model, effort, .. } => {
            let effort = effort.as_deref().unwrap_or("default");
            eprintln!("{DIM}[sub] {model} · {effort} · started{RESET}");
        }
        AgentEvent::SubAgentDone { model, success, .. } => {
            let result = if *success { "finished" } else { "failed" };
            eprintln!("{DIM}[sub] {model} · {result}{RESET}");
        }
        AgentEvent::ModelFallback {
            from, to, reason, ..
        } => {
            eprintln!("{YELLOW}{from} · {reason} · retrying on {to}{RESET}");
        }
        AgentEvent::TextDelta { text } => {
            print!("{text}");
            let _ = std::io::stdout().flush();
        }
        AgentEvent::ToolRunning { .. } | AgentEvent::ToolApproval { .. } => {}
        AgentEvent::RecoveringOutput { tools, attempt } => {
            let action = if *tools {
                "rebuilding incomplete tool batch"
            } else {
                "continuing answer"
            };
            eprintln!("{DIM}[task] {action} ({attempt}){RESET}");
        }
        AgentEvent::ToolStart { name, summary, .. } => {
            println!();
            if summary.is_empty() {
                print!("{CYAN}>> {name}{RESET}");
            } else {
                print!("{CYAN}>> {name}{RESET} {DIM}{summary}{RESET}");
            }
            let _ = std::io::stdout().flush();
        }
        AgentEvent::ChangesetPending { files } => {
            println!();
            println!(
                "{YELLOW}>> changeset: {} file(s) staged (no interactive file review available){RESET}",
                files.len()
            );
        }
        AgentEvent::ToolEnd {
            is_error,
            preview,
            diff,
            ..
        } => {
            let (sym, col) = if *is_error { ("x", RED) } else { ("ok", GREEN) };
            println!(" {col}[{sym}]{RESET} {DIM}{preview}{RESET}");
            if let Some(d) = diff {
                // headless runs stay terse: one coloured line per changed row
                for line in d.lines().take(40) {
                    let colour = if line.starts_with('+') {
                        GREEN
                    } else if line.starts_with('-') {
                        RED
                    } else {
                        DIM
                    };
                    println!("{colour}{line}{RESET}");
                }
            }
        }
        AgentEvent::AutoCompactStarted => {
            println!();
            print!("{YELLOW}>> auto-compact{RESET}");
            let _ = std::io::stdout().flush();
        }
        AgentEvent::AutoCompactDone { note, est_tokens } => {
            println!(" {DIM}{note} (est. {est_tokens} tokens){RESET}");
        }
        AgentEvent::TodosUpdated { items } => {
            println!();
            for (content, status) in items.iter() {
                let marker = match status.as_str() {
                    "completed" => "[x]",
                    "in_progress" => "[>]",
                    _ => "[ ]",
                };
                println!("{DIM}  {marker} {content}{RESET}");
            }
        }
        AgentEvent::Feedback {
            command,
            ok,
            preview,
        } => {
            let (sym, col) = if *ok { ("ok", GREEN) } else { ("x", RED) };
            println!("\n{col}>> feedback {sym}{RESET} {DIM}`{command}` {preview}{RESET}");
        }
        AgentEvent::Hook {
            event,
            command,
            ok,
            preview,
        } => {
            let (sym, col) = if *ok { ("ok", GREEN) } else { ("x", YELLOW) };
            println!("\n{col}~ {event} {sym}{RESET} {DIM}{command} {preview}{RESET}");
        }
        AgentEvent::MessageStarted { .. } | AgentEvent::RoundDone { .. } => {} // run stays quiet on round progress
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_answers_map_to_decisions() {
        assert_eq!(decision_from_input("y\n"), Decision::Allow);
        assert_eq!(decision_from_input("Yes"), Decision::Allow);
        assert_eq!(decision_from_input(" a "), Decision::AllowSession);
        assert_eq!(decision_from_input("always\n"), Decision::AllowSession);
        assert_eq!(decision_from_input("n\n"), Decision::Deny(None));
        assert_eq!(decision_from_input(""), Decision::Deny(None));
        // a free-text answer becomes a reason the model can act on
        assert_eq!(
            decision_from_input("use --verbose instead\n"),
            Decision::Deny(Some("use --verbose instead".into()))
        );
    }
}
