use std::sync::Arc;

use super::clipboard::copy_to_clipboard;
use super::model_switch::{split_model_choice, switch_agent};
use super::overlay::{self, Overlay, Picker, Sessions};
use super::preferences::Preference;
use super::runtime::{BackgroundEvent, Compaction};
use super::session::{export_session, resume_session};
use super::theme::ThemeName;
use super::transcript::Level;
use super::{clip, first_lines, Agent, Screen, SessionAllows, SessionState};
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
        "settings" => {
            if let Some(usage) = console::no_arg_violation("/settings", arg) {
                screen.show_text(usage);
            } else {
                screen.open_settings(sess);
            }
            return None;
        }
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
            if screen.busy {
                screen.show_text(BUSY_TEXT);
                return None;
            }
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
            let old = sess.cfg.agent.preset.replace(name.clone());
            let provider = sess.provider.clone();
            let model = sess.model.clone();
            if let Err(error) = switch_agent(screen, slot, sess, provider, model).await {
                sess.cfg.agent.preset = old;
                screen.push_notice(Level::Error, format!("Could not set effort: {error}"));
                return None;
            }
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
            screen.push_notice(Level::Info, format!("Effort → {name}{note}"));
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
                    let note = screen.set_preference(sess, Preference::Theme(name));
                    screen.push_notice(Level::Info, note);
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
            let note = screen.set_preference(sess, Preference::ToolOutput(next));
            screen.push_notice(Level::Info, note);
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
            let note = screen.set_preference(sess, Preference::Sidebar(next));
            screen.push_notice(Level::Info, note);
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
            let agent = slot
                .lock()
                .await
                .take()
                .expect("an idle session owns its agent");
            screen.busy = true;
            screen.started.set(Some(std::time::Instant::now()));
            screen.compaction = Some(Compaction::start(agent, force, slot, bg_tx));
        }
        "resume" | "sessions" => {
            if arg.is_empty() {
                screen.overlay = Some(Overlay::Sessions(Sessions::load()));
            } else if let Err(error) = resume_session(screen, slot, sess, arg).await {
                screen.push_notice(Level::Error, error);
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
            } else if let Err(error) =
                switch_agent(screen, slot, sess, Some(arg.to_string()), None).await
            {
                screen.push_notice(Level::Error, format!("Could not switch provider: {error}"));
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
            } else if arg == "test" {
                let probe = slot
                    .lock()
                    .await
                    .as_ref()
                    .expect("an idle session owns its agent")
                    .connection_probe();
                let model = screen
                    .active_model_id()
                    .unwrap_or_else(|| screen.provider_model.clone());
                screen.push_notice(Level::Info, format!("Testing {model}…"));
                let tx = bg_tx.clone();
                tokio::spawn(async move {
                    let result = match tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        probe,
                    )
                    .await
                    {
                        Ok(result) => result.map_err(|error| error.to_string()),
                        Err(_) => Err("No response within 5 seconds".into()),
                    };
                    let _ = tx.send(BackgroundEvent::ModelTested { model, result });
                });
            } else {
                let choice = if arg == "back" {
                    screen
                        .previous_model
                        .clone()
                        .map(|(provider, model)| (Some(provider), model))
                } else {
                    let current = screen
                        .model_provider
                        .as_deref()
                        .or(sess.provider.as_deref());
                    Some(split_model_choice(&sess.cfg, current, arg))
                };
                if let Some((provider, model)) = choice {
                    if let Err(error) =
                        switch_agent(screen, slot, sess, provider, Some(model)).await
                    {
                        screen
                            .push_notice(Level::Error, format!("Could not switch model: {error}"));
                    }
                } else {
                    screen.push_notice(Level::Info, "No previous model in this session");
                }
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
            let note = screen.set_permission(permission, next);
            screen.push_notice(Level::Warn, note);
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
                let note = screen.set_permission(permission, mode);
                screen.push_notice(Level::Warn, note);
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
            let guard = slot.lock().await;
            let result = guard
                .as_ref()
                .ok_or_else(|| BUSY_TEXT.to_string())
                .and_then(|agent| console::last_tool_result(agent, back));
            match result {
                Ok((title, message)) => screen.open_tool_output(title, message.text().to_owned()),
                Err(error) => screen.show_text(error),
            }
        }
        "task" => {
            if arg.is_empty() {
                screen.open_task_receipt(None);
            } else if let Ok(id) = arg.parse::<u64>() {
                screen.open_task_receipt(Some(id));
            } else {
                screen.show_text(console::usage_for("/task"));
            }
            return None;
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
                    let status = if screen.queue_paused {
                        "paused"
                    } else {
                        "queued"
                    };
                    screen.push_notice(
                        Level::Info,
                        format!("{} {status} follow-up(s):", screen.queued.len()),
                    );
                    let pending: Vec<String> = screen
                        .queued
                        .iter()
                        .map(|task| first_lines(task, 2).replace('\n', " ⏎ "))
                        .collect();
                    for (i, first) in pending.iter().enumerate() {
                        screen.push_notice(Level::Info, format!("  {}. {first}", i + 1));
                    }
                    screen.show_text(console::usage_for("/queue"));
                }
            } else if lower == "resume" {
                if screen.queued.is_empty() {
                    screen.push_notice(Level::Info, "The follow-up queue is empty");
                } else {
                    screen.queue_paused = false;
                    screen.push_notice(Level::Info, "Follow-ups will use the active model");
                }
            } else if lower == "clear" || lower == "drop all" {
                let n = screen.queued.len();
                screen.queue_paused = false;
                screen.queued.clear();
                screen.push_notice(Level::Info, format!("cleared {n} queued follow-up(s)"));
            } else if let Some(idx) = lower.strip_prefix("drop ") {
                match idx.trim().parse::<usize>() {
                    Ok(n) if n >= 1 && n <= screen.queued.len() => {
                        if let Some(task) = screen.queued.remove(n - 1) {
                            if screen.queued.is_empty() {
                                screen.queue_paused = false;
                            }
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
            use super::runtime::McpStatus;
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
                    let status = &screen.mcp_status[nick];
                    let detail = match status {
                        McpStatus::Connecting => "Connecting…".into(),
                        McpStatus::Connected(names) if names.is_empty() => {
                            "Connected · no tools".into()
                        }
                        McpStatus::Connected(names) => format!("Connected · {}", names.join(", ")),
                        McpStatus::Failed(error) => format!("Connection failed: {error}"),
                    };
                    out.push_str(&format!("  {nick}\n    {transport}\n    {detail}\n"));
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
