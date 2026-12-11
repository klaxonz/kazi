use std::sync::Arc;

use super::clipboard::copy_to_clipboard;
use super::model_switch::{split_model_choice, start_switch, SwitchKind};
use super::overlay::{self, Overlay, Picker, Sessions};
use super::runtime::BackgroundEvent;
use super::session::{export_session, persist_note, resume_session};
use super::theme::ThemeName;
use super::transcript::Level;
use super::{
    clip, first_lines, theme_named, Agent, ApprovalAsk, Screen, SessionAllows, SessionState,
};
use crate::tools::PermissionMode;

/// What `/init` sends to the model. It is a task, not a built-in writer: the
/// agent reads the repo with its own tools and the same permission checks as
/// any other change, so review mode can inspect KAZI.md before it lands.
const INIT_PROMPT: &str = r#"Initialize this project for kazi by writing KAZI.md at the repository root.

Steps:
1. Read the repository: manifests (Cargo.toml, package.json, pyproject.toml, go.mod), README, CI config, directory layout, and the test setup.
2. Write KAZI.md with these sections, short bullets only, no marketing prose:
   - Build & test: the exact commands to build, test, lint, and run a single test.
   - Layout: the files and directories a newcomer must know, one line each.
   - Conventions: style, error handling, and naming rules the code actually follows.
   - Do not touch: paths an agent must not edit.
   - Workflow: hooks, codegen, migrations, or environment setup.
3. State only facts you verified by reading the repo; write "unknown" rather than guessing. Do not modify any other file.
4. Keep it under 60 lines. When done, tell the user to restart kazi so KAZI.md is loaded."#;

pub(super) const BUSY_TEXT: &str = "the agent is busy — try again when the task finishes";

pub(super) fn mode_note(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "inspect only",
        PermissionMode::Review => "writes staged for your review",
        PermissionMode::Plan => "propose, don't edit — Shift+Tab starts the work",
        PermissionMode::Edit => "writes allowed, commands gated",
        PermissionMode::Yolo => "no prompts",
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_command(
    cmdline: &str,
    screen: &mut Screen,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &mut SessionState,
    ask_tx: &tokio::sync::mpsc::UnboundedSender<ApprovalAsk>,
    session_allows: &SessionAllows,
    permission: &crate::tools::Permission,
    bg_tx: &tokio::sync::mpsc::UnboundedSender<BackgroundEvent>,
) -> Option<String> {
    use crate::agent::console;
    let verb = cmdline.split_once(' ').map(|(a, _)| a).unwrap_or(cmdline);
    let arg = cmdline.split_once(' ').map(|(_, b)| b.trim()).unwrap_or("");
    let verb_key = verb.to_ascii_lowercase();

    if let Some(usage) = console::no_arg_violation(&verb_key, arg) {
        screen.show_text(usage);
        return None;
    }

    match verb_key.as_str() {
        "" => {}
        "help" => {
            if arg.is_empty() {
                screen.overlay = Some(screen.help_overlay());
            } else {
                match console::help_for_with(arg, &screen.customs) {
                    Some(text) => screen.show_text(text),
                    None => {
                        let verb = if arg.starts_with('/') {
                            arg.to_string()
                        } else {
                            format!("/{arg}")
                        };
                        screen.show_text(console::unknown_command_text(&verb));
                    }
                }
            }
        }
        "jobs" => {
            let Some(table) = sess.jobs.clone() else {
                screen.show_text("background jobs are not available in this session");
                return None;
            };
            let mut parts = arg.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some("kill"), Some(id)) => match id.parse::<u64>() {
                    Ok(id) if table.kill(id) => {
                        screen.push_notice(Level::Warn, format!("job #{id} killed"))
                    }
                    Ok(id) => screen.show_text(format!(
                        "job #{id} is not running (see /jobs for the current state)"
                    )),
                    Err(_) => screen.show_text(console::usage_for("/jobs")),
                },
                (Some(id), None) => match id.parse::<u64>() {
                    Ok(id) => match table.get(id) {
                        Some(job) => {
                            let (tail, truncated) = job.tail(60);
                            let mut out = format!(
                                "#{} {}\ncommand: {}\ncwd: {}\noutput ({} bytes{}):\n{}",
                                job.id,
                                job.status().label(),
                                job.command,
                                job.cwd.display(),
                                job.output_len(),
                                if truncated { ", last 60 lines" } else { "" },
                                if tail.trim().is_empty() {
                                    "(no output yet)"
                                } else {
                                    &tail
                                }
                            );
                            if job.status().is_running() {
                                out.push_str("\n  (/jobs kill <id> stops it)");
                            }
                            screen.show_text(out);
                        }
                        None => screen.show_text(format!("no job #{id}")),
                    },
                    Err(_) => screen.show_text(console::usage_for("/jobs")),
                },
                _ => {
                    let jobs = table.list();
                    if jobs.is_empty() {
                        screen.show_text(
                            "no background jobs yet — the model starts them with run_command background=true",
                        );
                    } else {
                        let mut out = format!(
                            "background jobs ({} running of {}):\n",
                            table.running(),
                            jobs.len()
                        );
                        for job in &jobs {
                            out.push_str(&format!("  {}\n", crate::tools::jobs::describe(job)));
                        }
                        out.push_str("  (/jobs <id> shows output · /jobs kill <id> stops one)");
                        screen.show_text(out);
                    }
                }
            }
        }
        "find" => {
            if arg.is_empty() {
                screen.show_text(console::usage_for("/find"));
                return None;
            }
            let hits = crate::agent::session::search(arg, 3, 20);
            if hits.is_empty() {
                screen.show_text(format!(
                    "no stored session mentions {arg:?} (user/assistant text only)"
                ));
            } else {
                let mut out = format!("{} hit(s) for {arg:?}:", hits.len());
                for h in &hits {
                    out.push_str(&format!(
                        "\n  {}  ·  {} line {}  ·  {}",
                        h.session, h.role, h.line, h.snippet
                    ));
                }
                out.push_str("\n  (/resume <session> opens one)");
                screen.show_text(out);
            }
        }
        "pin" => {
            let mut guard = slot.lock().await;
            let Some(a) = guard.as_mut() else {
                drop(guard);
                screen.show_text(BUSY_TEXT);
                return None;
            };
            let (text, pins) = pin_report(a, arg);
            drop(guard);
            screen.show_text(text);
            if let Some(pins) = pins {
                screen.pin_count = pins;
            }
        }
        "cost" => {
            if arg.eq_ignore_ascii_case("reset") {
                screen.session_cost = 0.0;
                screen.cost_known = false;
                screen.total_in = 0;
                screen.total_out = 0;
                screen.tasks_done = 0;
                screen.push_notice(Level::Info, "cost/usage totals reset for this run");
                return None;
            }
            let ctx = screen.cost_context();
            let text = match slot.lock().await.as_ref() {
                Some(a) => console::cost_report(a, ctx),
                None => {
                    // a running task holds the agent: report from the screen
                    let mut out = String::from("cost (a task is running)\n");
                    match ctx.task_usd {
                        Some(cost) => out.push_str(&format!(
                            "  this task   {} so far\n",
                            console::money(cost)
                        )),
                        None => out.push_str(
                            "  this task   unpriced so far (no price entry, or no finished round)\n",
                        ),
                    }
                    if ctx.session_priced {
                        out.push_str(&format!(
                            "  this run    {} before this task\n",
                            console::money(ctx.session_usd)
                        ));
                    }
                    out.trim_end().to_string()
                }
            };
            screen.show_text(text);
        }
        "effort" => {
            let (current, _) = sess.cfg.active_preset();
            let name = if arg.is_empty() {
                // bare /effort cycles, so one keystroke is enough during a task
                let names = sess.cfg.preset_names();
                let pos = names.iter().position(|n| n == &current).unwrap_or(0);
                names[(pos + 1) % names.len().max(1)].clone()
            } else {
                arg.to_string()
            };
            if !sess.cfg.preset_names().iter().any(|n| n == &name) {
                screen.show_text(format!(
                    "usage: /effort [{}]",
                    sess.cfg.preset_names().join("|")
                ));
                return None;
            }
            // persist first, then rebuild the provider so the wire carries it
            sess.cfg.agent.preset = Some(name.clone());
            let note = match sess.config_file.as_ref() {
                Some(path) => match crate::config::set_table_setting(
                    path,
                    "[agent]",
                    "preset",
                    &format!("\"{name}\""),
                ) {
                    Ok(()) => " · saved",
                    Err(_) => " · not saved",
                },
                None => "",
            };
            start_switch(
                screen,
                slot,
                sess,
                ask_tx,
                session_allows,
                permission,
                sess.provider.clone(),
                sess.model.clone(),
                SwitchKind::Rebuild,
                bg_tx,
            )
            .await;
            screen.push_notice(
                Level::Info,
                format!("effort -> {name}{note} (request settings applied on the switch)"),
            );
        }
        "theme" => {
            let next = if arg.is_empty() {
                let name = screen.theme.name.cycle();
                Some(name)
            } else {
                ThemeName::parse(arg)
            };
            match next {
                Some(name) => {
                    screen.theme = theme_named(name);
                    let note = persist_note(sess, "theme", &format!("\"{}\"", name.as_str()));
                    screen.push_notice(
                        Level::Info,
                        format!("theme -> {}{note}", screen.theme.name.as_str()),
                    );
                }
                None => {
                    screen.show_text(format!("usage: /theme [{}]", ThemeName::names().join("|")))
                }
            }
        }
        "details" | "verbose" => {
            let next = match arg.to_ascii_lowercase().as_str() {
                "" => !screen.transcript.details(),
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => {
                    screen.show_text("usage: /details [on|off]");
                    return None;
                }
            };
            screen.transcript.set_details(next);
            let note = persist_note(sess, "details", if next { "true" } else { "false" });
            screen.push_notice(
                Level::Info,
                format!(
                    "tool detail -> {}{note}",
                    if next { "full" } else { "collapsed" }
                ),
            );
        }
        "sidebar" => {
            let next = match arg.to_ascii_lowercase().as_str() {
                "" => !screen.sidebar,
                "on" | "true" | "1" | "show" => true,
                "off" | "false" | "0" | "hide" => false,
                _ => {
                    screen.show_text("usage: /sidebar [on|off]");
                    return None;
                }
            };
            screen.sidebar = next;
            let note = persist_note(sess, "sidebar", if next { "true" } else { "false" });
            screen.push_notice(
                Level::Info,
                format!("sidebar -> {}{note}", if next { "shown" } else { "hidden" }),
            );
        }
        "exit" | "quit" => screen.quit = true,
        "new" | "clear" => {
            let topic = if verb_key == "new" && !arg.is_empty() {
                Some(arg)
            } else {
                None
            };
            let mut guard = slot.lock().await;
            let Some(a) = guard.as_mut() else {
                drop(guard);
                screen.show_text(BUSY_TEXT);
                return None;
            };
            let (name, note) = console::start_new_session(a, topic);
            if let Some(cp) = &a.ctx.checkpointing {
                cp.identify(&name);
            }
            screen.est_tokens = a.history.estimate_tokens();
            sess.session_name = name.clone();
            screen.session_name = name;
            drop(guard);
            screen.transcript.clear();
            screen.transcript.push_rule(format!("session {note}"));
            screen.scroll_to_bottom();
        }
        "rename" => {
            if arg.is_empty() {
                screen.show_text(format!(
                    "current session: {}\n{}",
                    sess.session_name,
                    console::usage_for("/rename")
                ));
                return None;
            }
            let name = console::slugify(arg);
            if name.is_empty() {
                screen.show_text("that name has no usable characters — try letters or digits");
                return None;
            }
            if name == sess.session_name {
                screen.push_notice(Level::Info, format!("already saving as `{name}`"));
                return None;
            }
            let guard = slot.lock().await;
            let saved = guard.as_ref().and_then(|a| {
                (a.history.msgs_len() > 0).then(|| {
                    crate::agent::session::save(&name, a.history.system.as_deref(), &a.history.msgs)
                })
            });
            // the autosave key changed: future epochs (and `/rewind`) follow
            if let Some(cp) = guard.as_ref().and_then(|a| a.ctx.checkpointing.clone()) {
                cp.identify(&name);
            }
            drop(guard);
            let old = std::mem::replace(&mut sess.session_name, name.clone());
            screen.session_name = name.clone();
            match saved {
                Some(Ok(path)) => screen.push_notice(
                    Level::Success,
                    format!(
                        "auto-save now targets `{name}` (wrote {}) — the old `{old}` file is kept",
                        path.display()
                    ),
                ),
                Some(Err(e)) => screen.push_notice(
                    Level::Warn,
                    format!("auto-save now targets `{name}`, but the snapshot failed: {e}"),
                ),
                None => screen.push_notice(
                    Level::Info,
                    format!("auto-save now targets `{name}` (nothing to save yet)"),
                ),
            }
        }
        "compact" => {
            let force = match arg {
                "" => false,
                "force" | "--force" | "f" => true,
                _ => {
                    screen.show_text(console::usage_for("/compact"));
                    return None;
                }
            };
            let Some(agent) = slot.lock().await.take() else {
                screen.show_text(BUSY_TEXT);
                return None;
            };
            screen.busy = true;
            screen.started.set(Some(std::time::Instant::now()));
            screen.push_notice(
                Level::Info,
                format!("compacting{} …", if force { " (force)" } else { "" }),
            );
            let tx = bg_tx.clone();
            tokio::spawn(async move {
                let mut agent = agent;
                let note = console::compact_text(&mut agent, force).await;
                let _ = tx.send(BackgroundEvent::Compacted {
                    agent: Box::new(agent),
                    note,
                });
            });
        }
        "resume" | "sessions" => {
            if arg.is_empty() {
                screen.overlay = Some(Overlay::Sessions(Sessions::load()));
            } else {
                resume_session(screen, slot, sess, arg).await;
            }
        }
        "provider" => {
            if arg.is_empty() {
                let nicks = sess.cfg.nicks();
                if nicks.is_empty() {
                    screen.show_text(console::providers_text(&sess.cfg, None));
                } else {
                    let current = sess
                        .provider
                        .clone()
                        .or_else(|| sess.cfg.resolve(None, None).ok().map(|r| r.nick));
                    screen.overlay = Some(Overlay::Picker(Picker::new(
                        "select provider",
                        nicks,
                        current.as_deref(),
                    )));
                }
            } else {
                start_switch(
                    screen,
                    slot,
                    sess,
                    ask_tx,
                    session_allows,
                    permission,
                    Some(arg.to_string()),
                    None,
                    SwitchKind::Rebuild,
                    bg_tx,
                )
                .await;
            }
        }
        "model" => {
            if arg.is_empty() {
                let picker_id = screen.next_model_event_id();
                let current_nick = screen.model_provider.clone();
                let current_model = screen.provider_model.clone();
                let rows = console::model_choices_static(
                    &sess.cfg,
                    current_nick.as_deref(),
                    Some(&current_model),
                );
                let current = screen.active_model_id();
                screen.overlay = Some(Overlay::Picker(Picker::models(
                    picker_id,
                    rows,
                    current.as_deref(),
                    &screen.recent_models,
                )));
                let cfg = sess.cfg.clone();
                let tx = bg_tx.clone();
                tokio::spawn(async move {
                    let rows = console::all_model_choices(
                        &cfg,
                        current_nick.as_deref(),
                        Some(&current_model),
                    )
                    .await;
                    let _ = tx.send(BackgroundEvent::Choices { picker_id, rows });
                });
            } else {
                let current = screen
                    .model_provider
                    .as_deref()
                    .or(sess.provider.as_deref());
                let (provider, model) = split_model_choice(&sess.cfg, current, arg);
                start_switch(
                    screen,
                    slot,
                    sess,
                    ask_tx,
                    session_allows,
                    permission,
                    provider,
                    Some(model),
                    SwitchKind::Model { picker_id: None },
                    bg_tx,
                )
                .await;
            }
        }
        "yolo" => {
            let on = match arg.to_ascii_lowercase().as_str() {
                "" => permission.get() != PermissionMode::Yolo,
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => {
                    screen.show_text("usage: /yolo [on|off]");
                    return None;
                }
            };
            let next = if on {
                PermissionMode::Yolo
            } else {
                PermissionMode::Edit
            };
            permission.set(next);
            screen.mode = next;
            screen.push_notice(
                Level::Warn,
                format!("permission mode -> {} ({})", next.as_str(), mode_note(next)),
            );
        }
        "permission" => {
            if arg.is_empty() {
                screen.push_notice(
                    Level::Info,
                    format!(
                        "permission mode: {} ({}) · Shift+Tab cycles",
                        permission.get().as_str(),
                        mode_note(permission.get())
                    ),
                );
            } else if let Some(mode) = PermissionMode::parse(arg) {
                permission.set(mode);
                screen.mode = mode;
                screen.push_notice(
                    Level::Warn,
                    format!("permission mode -> {} ({})", mode.as_str(), mode_note(mode)),
                );
            } else {
                screen.show_text(
                    "usage: /permission [plan|read-only|review|edit|yolo] — or Shift+Tab to cycle",
                );
            }
        }
        "allow" | "allows" => {
            let mut allows = session_allows.lock().unwrap_or_else(|e| e.into_inner());
            match arg.to_ascii_lowercase().as_str() {
                "" => {
                    if allows.is_empty() {
                        screen.push_notice(
                            Level::Info,
                            "no commands approved for this session (answer `a` at a prompt to add one)",
                        );
                    } else {
                        screen.push_notice(
                            Level::Info,
                            format!("{} session approval(s):", allows.len()),
                        );
                        let rows: Vec<String> =
                            allows.iter().map(|cmd| first_lines(cmd, 1)).collect();
                        for (i, cmd) in rows.iter().enumerate() {
                            screen.push_notice(Level::Info, format!("  {}. {cmd}", i + 1));
                        }
                        screen.show_text("usage: /allow clear");
                    }
                }
                "clear" | "reset" => {
                    let n = allows.len();
                    allows.clear();
                    drop(allows);
                    screen.push_notice(
                        Level::Info,
                        format!("cleared {n} session approval(s) — commands prompt again"),
                    );
                }
                _ => {
                    drop(allows);
                    screen.show_text(console::usage_for("/allow"));
                }
            }
        }
        "undo" => {
            let tasks = if arg.is_empty() {
                1
            } else {
                match arg.parse::<usize>() {
                    Ok(n) if n > 0 => n,
                    _ => {
                        screen.show_text(console::usage_for("/undo"));
                        return None;
                    }
                }
            };
            let text = match slot.lock().await.as_ref() {
                Some(a) => console::undo_text(a, tasks),
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "rewind" => {
            let tasks = if arg.is_empty() {
                1
            } else {
                match arg.parse::<usize>() {
                    Ok(n) if n > 0 => n,
                    _ => {
                        screen.show_text(console::usage_for("/rewind"));
                        return None;
                    }
                }
            };
            let mut guard = slot.lock().await;
            let Some(a) = guard.as_mut() else {
                drop(guard);
                screen.show_text(BUSY_TEXT);
                return None;
            };
            let text = console::rewind_text(a, tasks);
            // the stored session must agree with the cut history, even if
            // the user quits before another task autosaves
            let _ = crate::agent::session::save_quiet(
                &sess.session_name,
                a.history.system.as_deref(),
                &a.history.msgs,
            );
            let est = a.history.estimate_tokens();
            drop(guard);
            screen.show_text(text);
            screen.est_tokens = est;
        }
        "init" => {
            let force = match arg {
                "" => false,
                "force" | "--force" | "f" => true,
                _ => {
                    screen.show_text(console::usage_for("/init"));
                    return None;
                }
            };
            let root = std::path::Path::new(&screen.cwd);
            let existing = ["KAZI.md", "AGENTS.md"]
                .iter()
                .map(|n| root.join(n))
                .find(|p| p.exists());
            if let Some(path) = existing.filter(|_| !force) {
                screen.show_text(format!(
                    "{} already exists — edit it directly, or /init force to regenerate KAZI.md",
                    path.display()
                ));
                return None;
            }
            screen.push_notice(
                Level::Info,
                "scanning the project → KAZI.md (restart kazi afterwards to load it)",
            );
            return Some(INIT_PROMPT.to_string());
        }
        "plan" | "todos" => {
            if screen.todos.is_empty() {
                screen.push_notice(
                    Level::Info,
                    "no plan yet — the model writes one with todo_write when a task needs steps",
                );
            } else {
                let done = screen
                    .todos
                    .iter()
                    .filter(|(_, s)| s == "completed")
                    .count();
                screen.push_notice(
                    Level::Info,
                    format!("plan — {done}/{} done", screen.todos.len()),
                );
                let rows: Vec<String> = screen
                    .todos
                    .iter()
                    .map(|(content, status)| {
                        let mark = match status.as_str() {
                            "completed" => "[x]",
                            "in_progress" => "[>]",
                            _ => "[ ]",
                        };
                        format!("  {mark} {content}")
                    })
                    .collect();
                for row in rows {
                    screen.push_notice(Level::Info, row);
                }
            }
            if permission.get() == PermissionMode::Plan {
                screen.push_notice(
                    Level::Warn,
                    "plan mode — review the steps, then Shift+Tab (or /permission edit) switches to edit so the work can land",
                );
            }
        }
        "context" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => console::context_report(a),
                None => format!(
                    "context estimate: ≈ {} / {} tokens ({}%)\n  the agent is busy — the full breakdown returns when the task ends",
                    screen.est_tokens,
                    screen.max_context,
                    screen
                        .est_tokens
                        .saturating_mul(100)
                        .checked_div(screen.max_context)
                        .unwrap_or(0)
                ),
            };
            screen.show_text(text);
        }
        "status" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => format!(
                    "{}\n{}\nrounds: {} · ctx ≈ {} tokens · budget {}\n{}",
                    console::status_text_with_cost(a),
                    console::context_report(a),
                    screen.rounds,
                    screen.est_tokens,
                    screen.max_context,
                    screen.usage_report()
                ),
                None => format!(
                    "provider/model: {}\nround budget:   {}\nrounds so far:  {} · ctx ≈ {} / {} tokens\n{}\n(task usage lands when the running round completes)",
                    screen.provider_desc,
                    screen.max_rounds,
                    screen.rounds,
                    screen.est_tokens,
                    screen.max_context,
                    screen.usage_report()
                ),
            };
            screen.show_text(text);
        }
        "usage" => {
            if arg.eq_ignore_ascii_case("reset") {
                let (t, t_in, t_out) = (screen.tasks_done, screen.total_in, screen.total_out);
                screen.total_in = 0;
                screen.total_out = 0;
                screen.total_cache = 0;
                screen.total_prompt = 0;
                screen.tasks_done = 0;
                screen.push_notice(
                    Level::Info,
                    format!("session usage reset (cleared {t} task(s), {t_in} in / {t_out} out)"),
                );
            } else if arg.is_empty() {
                screen.show_text(screen.usage_report());
            } else {
                screen.show_text(console::usage_for("/usage"));
            }
        }
        "auth" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => console::auth_report(a, &sess.cfg),
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "last" => {
            let Some(back) = console::parse_back(arg) else {
                screen.show_text(console::usage_for("/last"));
                return None;
            };
            let text = match slot.lock().await.as_ref() {
                Some(a) => console::last_tool_text(a, back),
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "diff" => {
            let mut words = arg.split_whitespace();
            if words.next() == Some("task") {
                match (words.next(), words.next()) {
                    (None, _) => screen.open_task_diff(None),
                    (Some(epoch), None) => match epoch.parse::<u64>() {
                        Ok(epoch) => screen.open_task_diff(Some(epoch)),
                        Err(_) => screen.show_text(console::usage_for("/diff")),
                    },
                    _ => screen.show_text(console::usage_for("/diff")),
                }
                return None;
            }
            let back = if arg.trim().is_empty() {
                1
            } else {
                match console::parse_back(arg) {
                    Some(n) => n,
                    None => {
                        screen.show_text(console::usage_for("/diff"));
                        return None;
                    }
                }
            };
            match screen.transcript.diff_card(back) {
                Some((name, summary, diff)) => {
                    let title = if summary.trim().is_empty() {
                        name
                    } else {
                        format!("{name} {summary}")
                    };
                    screen.overlay = Some(Overlay::Diff(overlay::DiffView::new(title, diff)));
                }
                None => screen.push_notice(
                    Level::Info,
                    if back == 1 {
                        "no file diff yet — write_file/apply_patch calls show one".to_string()
                    } else {
                        format!("no diff {back} results back")
                    },
                ),
            }
        }
        "queue" => {
            let lower = arg.to_ascii_lowercase();
            if arg.is_empty() {
                if screen.queued.is_empty() {
                    screen.push_notice(Level::Info, "the follow-up queue is empty");
                } else {
                    screen.push_notice(
                        Level::Info,
                        format!("{} queued follow-up(s):", screen.queued.len()),
                    );
                    let pending: Vec<String> = screen
                        .queued
                        .iter()
                        .map(|task| first_lines(task, 2).replace('\n', " ⏎ "))
                        .collect();
                    for (i, first) in pending.iter().enumerate() {
                        screen.push_notice(Level::Info, format!("  {}. {first}", i + 1));
                    }
                    screen.show_text("usage: /queue clear · /queue drop <n>");
                }
            } else if lower == "clear" || lower == "drop all" {
                let n = screen.queued.len();
                screen.queued.clear();
                screen.push_notice(Level::Info, format!("cleared {n} queued follow-up(s)"));
            } else if let Some(idx) = lower.strip_prefix("drop ") {
                match idx.trim().parse::<usize>() {
                    Ok(n) if n >= 1 && n <= screen.queued.len() => {
                        if let Some(task) = screen.queued.remove(n - 1) {
                            screen.push_notice(
                                Level::Warn,
                                format!("dropped queued task {n}: {}", first_lines(&task, 1)),
                            );
                        }
                    }
                    _ => screen.show_text(console::usage_for("/queue")),
                }
            } else {
                screen.show_text(console::usage_for("/queue"));
            }
        }
        "tools" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => a.registry().catalog(),
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "hooks" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => {
                    let hooks = a.hooks();
                    if hooks.is_empty() {
                        "no hooks configured — [[hooks]] in config.toml can gate pre_tool, observe post_tool / post_task"
                            .to_string()
                    } else {
                        let mut out = format!("hooks ({})\n", hooks.len());
                        for h in &hooks.list {
                            let expiry = format!(" · {}s", h.timeout.as_secs());
                            out.push_str(&format!(
                                "  {:<10} {}{}\n    {}\n",
                                h.event,
                                if h.deny_on_failure { "deny" } else { "warn" },
                                expiry,
                                h.command
                            ));
                        }
                        out.push_str(
                            "  (pre_tool: non-zero exit refuses the call; the others only report)",
                        );
                        out
                    }
                }
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "skills" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => {
                    let skills = a.skills();
                    if let Some(want) = arg.split_whitespace().next() {
                        match skills.iter().find(|s| s.name == want.to_ascii_lowercase()) {
                            Some(s) => format!(
                                "# skill: {}\n{}\nsource: {}{}\n\n{}",
                                s.name,
                                if s.description.is_empty() {
                                    String::new()
                                } else {
                                    format!("{}\n", s.description)
                                },
                                s.path.display(),
                                if s.truncated { " (truncated)" } else { "" },
                                s.body
                            ),
                            None => format!(
                                "no skill named {want:?}; available: {}",
                                if skills.is_empty() {
                                    "none".to_string()
                                } else {
                                    skills
                                        .iter()
                                        .map(|s| s.name.clone())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                }
                            ),
                        }
                    } else if skills.is_empty() {
                        "no skills — add .kazi/skills/<name>/SKILL.md (name and description go in the system prompt; the model loads the body with use_skill)"
                            .to_string()
                    } else {
                        let mut out = format!("skills ({}):\n", skills.len());
                        for s in skills {
                            out.push_str(&format!(
                                "  {:<16} {}{}\n    {}\n",
                                s.name,
                                match s.scope {
                                    crate::agent::skills::Scope::Global => "(global) ",
                                    crate::agent::skills::Scope::Project => "",
                                },
                                s.description,
                                s.path.display()
                            ));
                        }
                        out.push_str("  (/skills <name> prints one's procedure)");
                        out
                    }
                }
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "instructions" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => {
                    let ins = a.instructions();
                    if ins.is_empty() {
                        "no project instructions loaded — add KAZI.md (or AGENTS.md) to the repository"
                            .to_string()
                    } else {
                        let mut out = format!("project instructions ({}):\n", ins.files.len());
                        for f in &ins.files {
                            out.push_str(&format!(
                                "  {}{}  ·  {} chars{}\n",
                                f.path.display(),
                                if f.global { " (global)" } else { "" },
                                f.chars,
                                if f.truncated { " (truncated)" } else { "" }
                            ));
                        }
                        for note in &ins.notes {
                            out.push_str(&format!("  note: {note}\n"));
                        }
                        out.push_str("  (the nearest file wins on conflicts; [agent] instructions = false disables)");
                        out
                    }
                }
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "mcp" => {
            let names = match slot.lock().await.as_ref() {
                Some(a) => a.registry().names(),
                None => {
                    screen.show_text(BUSY_TEXT);
                    return None;
                }
            };
            let mut out = String::new();
            if sess.cfg.mcp.servers.is_empty() {
                out.push_str("no MCP servers configured — add [mcp.servers.<nick>] to config.toml");
            } else {
                out.push_str(&format!("MCP servers ({})\n", sess.cfg.mcp.servers.len()));
                for (nick, entry) in &sess.cfg.mcp.servers {
                    let transport = match (&entry.url, &entry.command) {
                        (Some(url), _) => format!("http {url}"),
                        (None, Some(cmd)) => {
                            let args = if entry.args.is_empty() {
                                String::new()
                            } else {
                                format!(" {}", entry.args.join(" "))
                            };
                            format!("stdio {cmd}{args}")
                        }
                        (None, None) => "misconfigured (no url, no command)".to_string(),
                    };
                    let bridged: Vec<&String> = names
                        .iter()
                        .filter(|n| n.starts_with(&format!("mcp_{nick}_")))
                        .collect();
                    out.push_str(&format!(
                        "  {nick}\n    {transport}\n    {} tool(s){}\n",
                        bridged.len(),
                        if bridged.is_empty() {
                            String::new()
                        } else {
                            format!(
                                ": {}",
                                bridged
                                    .iter()
                                    .filter_map(|n| n.rsplit_once('_').map(|(_, last)| last))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        }
                    ));
                }
                if names.iter().any(|n| n == "mcp_resources") {
                    out.push_str(
                        "  resources/prompts: the model can call mcp_resources / mcp_prompts\n",
                    );
                }
            }
            screen.show_text(out.trim_end());
        }
        "export" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => export_session(a, sess, arg),
                None => BUSY_TEXT.to_string(),
            };
            screen.show_text(text);
        }
        "copy" => {
            let mut parts = arg.split_whitespace();
            let target = parts.next().unwrap_or("").to_ascii_lowercase();
            let back = parts
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| *n >= 1)
                .unwrap_or(1);
            let text = match target.as_str() {
                "" | "answer" | "last" => {
                    screen.transcript.last_assistant().unwrap_or("").to_string()
                }
                "all" => screen.transcript.plain_text(),
                "tool" | "output" => screen.transcript.tool_output(back).unwrap_or_default(),
                "diff" => screen
                    .transcript
                    .diff_card(back)
                    .map(|(_, _, d)| d)
                    .unwrap_or_default(),
                "code" | "block" => screen.transcript.code_block(back).unwrap_or_default(),
                other => {
                    screen.show_text(format!(
                        "unknown copy target `{other}`\n{}",
                        console::usage_for("/copy")
                    ));
                    return None;
                }
            };
            if text.trim().is_empty() {
                screen.push_notice(Level::Warn, "nothing to copy yet");
            } else {
                match copy_to_clipboard(&text) {
                    Ok(how) => screen.push_notice(
                        Level::Success,
                        format!("copied {} chars ({how})", text.chars().count()),
                    ),
                    Err(e) => screen.push_notice(Level::Error, format!("copy failed: {e}")),
                }
            }
        }
        "retry" => {
            return screen.last_task.clone();
        }
        other => {
            // project commands are prompts, not actions: expanding one yields
            // a task, exactly like typing the text yourself
            let verb = format!("/{other}");
            if let Some(custom) = screen.customs.iter().find(|c| c.name == verb) {
                if console::is_builtin_command(&verb) {
                    // unreachable in practice (built-ins match above), but a
                    // name collision must never run the WRONG prompt
                    screen.show_text(console::unknown_command_text(other));
                    return None;
                }
                let expanded = custom.expand(arg);
                screen.push_notice(
                    Level::Info,
                    format!("{} → {}", custom.name, clip(&custom.description, 60)),
                );
                return Some(expanded);
            }
            screen.show_text(console::unknown_command_text(other));
        }
    }
    // a command's output is what the user asked for: show it
    screen.scroll_to_bottom();
    None
}

/// `/pin` argument handling: `[n]` pins, `off` clears, bare lists.
/// Returns the report text plus the new pin count so the screen can show the
/// state without holding the agent lock again.
fn pin_report(agent: &mut Agent, arg: &str) -> (String, Option<usize>) {
    let arg = arg.trim();
    if arg.eq_ignore_ascii_case("off") || arg.eq_ignore_ascii_case("clear") {
        agent.history.clear_pins();
        return (
            "pins cleared — trimming may drop any turn again".to_string(),
            Some(0),
        );
    }
    if arg.is_empty() {
        let pins = agent.history.pins_list();
        if pins.is_empty() {
            return (
                "nothing pinned. /pin <n> keeps the turn around message n through trimming                  (n = the number shown by /last, /plan or an error)"
                    .to_string(),
                Some(0),
            );
        }
        let body = pins
            .iter()
            .map(|(i, text)| format!("  #{i}  {}", first_lines(text, 2).replace('\n', " / ")))
            .collect::<Vec<_>>()
            .join("\n");
        return (
            format!("pinned turns (kept through trimming):\n{body}"),
            Some(pins.len()),
        );
    }
    match arg.parse::<usize>() {
        Ok(n) if n < agent.history.msgs_len() => {
            agent.history.pin(n);
            (
                format!(
                    "pinned message #{n} — its whole turn now survives trimming (/pin off clears)"
                ),
                Some(agent.history.pins_len()),
            )
        }
        _ => (
            format!(
                "no message {arg} in this session ({} messages); /pin <n> with 0..{}",
                agent.history.msgs_len(),
                agent.history.msgs_len().saturating_sub(1)
            ),
            None,
        ),
    }
}
