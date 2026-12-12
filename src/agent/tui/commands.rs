use std::sync::Arc;

use super::clipboard::copy_text;
use super::model_switch::{set_effort, split_model_choice, switch_agent, EffortChoice};
use super::overlay::{self, Overlay, Picker};
use super::preferences::Preference;
use super::runtime::{BackgroundEvent, Compaction};
use super::session::{export_session, export_task, resume_session};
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

/// `/mcp`: every configured server with its transport, health, catalog sizes
/// and last error. Health comes from the lifecycle's snapshots, never from a
/// second copy of the connection state.
fn mcp_report(screen: &Screen, sess: &SessionState) -> String {
    use super::runtime::McpStatus;
    if sess.cfg.mcp.servers.is_empty() {
        return "no MCP servers configured — add [mcp.servers.<nick>] to config.toml".to_string();
    }
    let mut out = format!(
        "MCP servers ({}) · /mcp reconnect [name] · /mcp refresh [name]\n",
        sess.cfg.mcp.servers.len()
    );
    for (nick, entry) in &sess.cfg.mcp.servers {
        let status = screen.mcp_status.get(nick);
        let transport = match status {
            Some(McpStatus::Known(state)) => state.transport.clone(),
            _ => crate::mcp::lifecycle::describe_transport(entry),
        };
        let detail = match status {
            Some(McpStatus::Connecting) => "connecting…".to_string(),
            Some(McpStatus::Known(state)) => {
                let mut line = format!(
                    "{} · {} tool(s)",
                    state.health.label(),
                    state.tool_names.len()
                );
                if !state.tool_names.is_empty() {
                    line.push_str(&format!(" ({})", state.tool_names.join(", ")));
                }
                if state.resources > 0 || state.prompts > 0 {
                    line.push_str(&format!(
                        " · {} resource(s), {} prompt(s)",
                        state.resources, state.prompts
                    ));
                }
                if let Some(error) = &state.last_error {
                    line.push_str(&format!("\n    last error: {error}"));
                }
                line
            }
            None => "not started".to_string(),
        };
        out.push_str(&format!("  {nick}\n    {transport}\n    {detail}\n"));
    }
    out.trim_end().to_string()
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
    let before = screen.transcript.appended();

    if screen.busy
        && matches!(
            verb_key.as_str(),
            "model" | "provider" | "retry" | "compact"
        )
    {
        screen.push_notice(Level::Warn, BUSY_TEXT);
        return None;
    }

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
                screen.overlay = Some(screen.help_overlay(false));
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
                            if job.is_live() {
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
                            "background jobs ({} live of {} allowed, {} total)\n",
                            table.live(),
                            table.capacity(),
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
            if arg.is_empty() || arg == "--regex" {
                screen.open_sessions(bg_tx, if arg.is_empty() { "" } else { "--regex " });
                return None;
            }
            screen.open_sessions(bg_tx, arg);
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
                screen.reset_usage();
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
            screen.report("Cost", text);
        }
        "effort" => {
            if screen.busy {
                screen.show_text(BUSY_TEXT);
                return None;
            }
            let choice = if arg.is_empty() {
                EffortChoice::Step(1)
            } else {
                EffortChoice::Named(arg)
            };
            set_effort(screen, slot, sess, choice).await;
        }
        "theme" => {
            let next = if arg.is_empty() {
                let name = screen.theme.name.cycle();
                Some(name)
            } else {
                ThemeName::parse(arg)
            };
            match next {
                Some(name) => screen.set_preference(sess, Preference::Theme(name)),
                None => screen.correct_argument(&sess.cfg, "theme", arg),
            }
        }
        "details" | "verbose" => {
            let next = match arg.to_ascii_lowercase().as_str() {
                "" => !screen.transcript.details(),
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => {
                    screen.correct_argument(&sess.cfg, "details", arg);
                    return None;
                }
            };
            screen.set_preference(sess, Preference::ToolOutput(next));
        }
        "sidebar" => {
            let next = match arg.to_ascii_lowercase().as_str() {
                "" => !screen.sidebar,
                "on" | "true" | "1" | "show" => true,
                "off" | "false" | "0" | "hide" => false,
                _ => {
                    screen.correct_argument(&sess.cfg, "sidebar", arg);
                    return None;
                }
            };
            screen.set_preference(sess, Preference::Sidebar(next));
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
            if let Err(error) = screen.ensure_saved(a) {
                screen.push_notice(Level::Warn, error);
                return None;
            }
            if let Some(jobs) = &sess.jobs {
                jobs.stop_all();
            }
            let (base, _) = console::start_new_session(a, topic);
            let mut name = base.clone();
            let mut suffix = 2;
            while name == screen.session_name
                || screen.parked.contains_key(&name)
                || super::session::name_taken(&name)
            {
                name = format!("{base}-{suffix}");
                suffix += 1;
            }
            if let Some(cp) = &a.ctx.checkpointing {
                cp.identify(&name);
            }
            screen.est_tokens = a.history.estimate_tokens();
            sess.session_name = name.clone();
            screen.change_session(name);
            screen.transcript.clear();
            session_allows
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            if screen.state.enabled {
                screen.restore_state(a);
            }
            drop(guard);
            screen.last_task = None;
            screen.scroll_to_bottom();
        }
        "save" => {
            let guard = slot.lock().await;
            if let Some(agent) = guard.as_ref() {
                if agent.history.msgs_len() == 0
                    && !screen.save_failed
                    && !screen.state.persist_queue
                    && !screen.state.dirty
                {
                    screen.flash("Nothing to save yet");
                    return None;
                }
                match screen.save_now(agent) {
                    Ok(()) => screen.flash("Session saved"),
                    Err(error) => screen.push_notice(Level::Warn, error),
                }
            } else {
                screen.flash("Available when idle");
            }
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
                screen.flash(format!("Already saving as {name}"));
                return None;
            }
            if screen.parked.contains_key(&name) {
                screen.push_notice(Level::Warn, format!("`{name}` has a draft or queued tasks. Choose another name or /resume {name}."));
                return None;
            }
            let guard = slot.lock().await;
            if let Err(error) = screen.save_state() {
                screen.push_notice(Level::Error, error);
                return None;
            }
            if super::session::name_taken(&name) {
                screen.push_notice(
                    Level::Error,
                    "That name is already in use. Choose a new name.",
                );
                return None;
            }
            let saved = guard.as_ref().and_then(|a| {
                (a.history.msgs_len() > 0
                    || screen.state.persist_queue
                    || screen.transcript.last_task_receipt().is_some())
                .then(|| {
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
            screen.state.dirty = true;
            screen.queue_changed();
            screen.save_failed = matches!(saved, Some(Err(_)));
            if let Err(error) = screen.save_state() {
                screen.saved(Err(error));
            }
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
        "branch" => {
            let requested = if arg.is_empty() {
                None
            } else {
                let name = console::slugify(arg);
                if name.is_empty() {
                    screen.show_text("that name has no usable characters — try letters or digits");
                    return None;
                }
                Some(name)
            };
            let source = {
                let mut guard = slot.lock().await;
                let Some(a) = guard.as_mut() else {
                    drop(guard);
                    screen.show_text(BUSY_TEXT);
                    return None;
                };
                // The branch must copy exactly what is on screen, so force a
                // snapshot even when autosave has not run since the last turn.
                if let Err(error) = screen.save_now(a) {
                    drop(guard);
                    screen.push_notice(Level::Warn, error);
                    return None;
                }
                sess.session_name.clone()
            };
            let reserved: Vec<String> = screen.parked.keys().cloned().collect();
            let info = match crate::agent::session::branch_avoiding(
                &source,
                requested.as_deref(),
                &reserved,
            ) {
                Ok(info) => info,
                Err(error) => {
                    screen
                        .push_notice(Level::Warn, format!("Could not branch `{source}`. {error}"));
                    return None;
                }
            };
            let name = info.name.clone();
            match resume_session(screen, slot, sess, &name).await {
                Ok(()) => {
                    // a branch is a different conversation: approvals granted
                    // in the source must not carry over
                    session_allows
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clear();
                    screen.push_notice(
                        Level::Success,
                        format!(
                            "branched `{source}` → `{name}` (parent and branch time are recorded)"
                        ),
                    )
                }
                Err(error) => {
                    screen.push_notice(Level::Error, error);
                    screen.push_notice(
                        Level::Info,
                        format!("branch `{name}` is saved; /resume {name} opens it"),
                    );
                }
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
                screen.open_sessions(bg_tx, "");
            } else if let Err(error) = resume_session(screen, slot, sess, arg).await {
                screen.push_notice(Level::Error, error);
            } else {
                session_allows
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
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
            let (action, value) = arg.split_once(' ').unwrap_or((arg, ""));
            if matches!(action, "default" | "backup" | "auto" | "delegate") {
                if screen.model_setting(sess, action, value.trim())
                    && action == "delegate"
                    && !value.is_empty()
                {
                    if let Some(agent) = slot.lock().await.as_mut() {
                        agent.configure_routing(&sess.cfg);
                    }
                }
                return None;
            }
            if arg.is_empty() {
                let picker_id = screen.next_model_event_id();
                let current_nick = screen.model_provider.clone();
                let current_model = screen.provider_model.clone();
                let rows = console::model_choices_static(
                    &sess.cfg,
                    current_nick.as_deref(),
                    Some(&current_model),
                );
                screen.overlay = Some(Overlay::Picker(
                    screen.model_picker(picker_id, &sess.cfg, rows),
                ));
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
                let model = screen
                    .active_model_id()
                    .unwrap_or_else(|| screen.provider_model.clone());
                screen.test_model(model, slot, &sess.cfg, bg_tx).await;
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
                    screen.correct_argument(&sess.cfg, "yolo", arg);
                    return None;
                }
            };
            let next = if on {
                PermissionMode::Yolo
            } else {
                PermissionMode::Edit
            };
            screen.set_permission(permission, next);
        }
        "permission" => {
            let next = if arg.is_empty() {
                Some(permission.get().cycle())
            } else {
                PermissionMode::parse(arg)
            };
            if let Some(mode) = next {
                screen.set_permission(permission, mode);
            } else {
                screen.correct_argument(&sess.cfg, "permission", arg);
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
                Some(a) => {
                    let report = console::undo_text(a, tasks);
                    screen.sync_undo(a);
                    if let Err(error) = screen.save_state() {
                        screen.saved(Err(error));
                    }
                    report
                }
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
            screen.sync_undo(a);
            // the stored session must agree with the cut history, even if
            // the user quits before another task autosaves
            if let Err(error) = screen.save_now(a) {
                screen.push_notice(Level::Warn, error);
            }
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
            let mut rows = Vec::new();
            for (content, status) in &screen.todos {
                let mark = match status.as_str() {
                    "completed" => "[x]",
                    "in_progress" => "[>]",
                    _ => "[ ]",
                };
                rows.push(format!("{mark} {content}"));
            }
            if rows.is_empty() {
                rows.push("No plan yet".into());
            }
            if permission.get() == PermissionMode::Plan {
                rows.push("Press Ctrl+P or run /permission edit to enable edits".into());
            }
            screen.report("Plan", rows.join("\n"));
        }
        "context" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => console::context_report(a),
                None => format!(
                    "context estimate: ≈ {} / {} tokens ({}%, ~{} left)\n  the agent is busy — the full breakdown returns when the task ends",
                    screen.est_tokens,
                    screen.max_context,
                    screen
                        .est_tokens
                        .saturating_mul(100)
                        .checked_div(screen.max_context)
                        .unwrap_or(0),
                    screen.max_context.saturating_sub(screen.est_tokens)
                ),
            };
            screen.report("Context", text);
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
            screen.report("Status", text);
        }
        "usage" => {
            if arg.eq_ignore_ascii_case("reset") {
                let (t, t_in, t_out) = (screen.tasks_done, screen.total_in, screen.total_out);
                screen.reset_usage();
                screen.push_notice(
                    Level::Info,
                    format!("session usage reset (cleared {t} task(s), {t_in} in / {t_out} out)"),
                );
            } else if arg == "models" {
                screen.report("Model usage", screen.model_report());
            } else if arg.is_empty() {
                screen.report("Usage", screen.usage_report());
            } else {
                screen.correct_argument(&sess.cfg, "usage", arg);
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
                screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
            } else if matches!(lower.as_str(), "persist on" | "persist off") {
                let on = lower == "persist on";
                if on
                    && screen.state.enabled
                    && screen.busy
                    && !crate::agent::session::sessions_dir()
                        .is_ok_and(|dir| dir.join(format!("{}.json", screen.session_name)).exists())
                {
                    if let Err(error) = crate::agent::session::save(&screen.session_name, None, &[])
                    {
                        screen.push_notice(
                            Level::Warn,
                            format!("Could not create a session for the queue. {error}"),
                        );
                        return None;
                    }
                } else if on && screen.state.enabled && !screen.busy {
                    let guard = slot.lock().await;
                    if let Some(agent) = guard.as_ref() {
                        if let Err(error) = screen.save_now(agent) {
                            screen.push_notice(Level::Warn, error);
                            return None;
                        }
                    }
                }
                match screen.set_persistence(on) {
                    Ok(()) => screen.flash(if on {
                        "Queue and draft saved locally · restore paused"
                    } else {
                        "Queue and draft kept in memory only"
                    }),
                    Err(error) => screen.push_notice(Level::Warn, error),
                }
            } else if matches!(lower.as_str(), "resume" | "pause" | "next") {
                if screen.queued.is_empty() {
                    screen.flash("Queue empty");
                } else if screen.busy && lower == "next" {
                    screen.flash("Use /queue next when idle");
                } else {
                    screen.queue_paused = lower == "pause";
                    screen.state.step = lower == "next";
                }
            } else if lower == "clear" || lower == "drop all" {
                let n = screen.queued.len();
                screen.queue_paused = false;
                screen.queued.clear();
                screen.queue_changed();
                screen.flash(format!("Removed {n} follow-ups"));
            } else if let Some(idx) = lower.strip_prefix("drop ") {
                match idx.trim().parse::<usize>() {
                    Ok(n) if n >= 1 && n <= screen.queued.len() => {
                        if screen.queued.remove(n - 1).is_some() {
                            screen.queue_changed();
                            if screen.queued.is_empty() {
                                screen.queue_paused = false;
                            }
                            screen.flash(format!("Removed follow-up {n}"));
                        }
                    }
                    _ => screen.flash("Use /queue drop <task number>"),
                }
            } else {
                screen.correct_argument(&sess.cfg, "queue", arg);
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
            let mut parts = arg.split_whitespace();
            let action = parts.next().unwrap_or("").to_ascii_lowercase();
            let target = parts.next().map(str::to_string);
            let configured: Vec<&String> = sess.cfg.mcp.servers.keys().collect();
            let known = target
                .as_deref()
                .map(|nick| sess.cfg.mcp.servers.contains_key(nick))
                .unwrap_or(true);
            match action.as_str() {
                "" | "list" | "status" | "health" => {
                    let report = mcp_report(screen, sess);
                    screen.show_text(report);
                }
                "reconnect" | "refresh" if !known => {
                    screen.show_text(format!(
                        "no MCP server named {:?}; configured: {}",
                        target.unwrap_or_default(),
                        configured
                            .iter()
                            .map(|nick| nick.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                "reconnect" | "refresh" => {
                    if configured.is_empty() {
                        screen.show_text(
                            "no MCP servers configured — add [mcp.servers.<nick>] to config.toml",
                        );
                    } else {
                        let verb = if action == "reconnect" {
                            "Reconnecting"
                        } else {
                            "Refreshing"
                        };
                        let scope = target.clone().unwrap_or_else(|| "all servers".to_string());
                        let event = if action == "reconnect" {
                            BackgroundEvent::McpReconnect(target)
                        } else {
                            BackgroundEvent::McpRefresh(target)
                        };
                        let _ = bg_tx.send(event);
                        screen.show_text(format!(
                            "{verb} {scope}…\n  the current tools stay installed until the new catalog lands"
                        ));
                    }
                }
                other => {
                    screen.show_text(format!(
                        "unknown /mcp action `{other}` — try /mcp, /mcp reconnect [name], /mcp refresh [name]"
                    ));
                }
            }
        }
        "export" => {
            let text = if arg.split_whitespace().next() == Some("task") {
                export_task(screen, arg)
            } else {
                match slot.lock().await.as_ref() {
                    Some(a) => export_session(a, sess, arg),
                    None => BUSY_TEXT.to_string(),
                }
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
                screen.flash("Nothing to copy yet");
            } else {
                copy_text(screen, &text);
            }
        }
        "retry" => {
            if screen
                .transcript
                .last_task_receipt()
                .is_some_and(|receipt| receipt.review_before_retry())
            {
                screen.open_task_receipt(None);
                return None;
            }
            if let Some(receipt) = screen
                .transcript
                .last_task_receipt()
                .filter(|r| r.audit.queued)
            {
                return screen.retry_task(receipt.id, false);
            }
            if screen.last_task.is_none() {
                screen.push_notice(Level::Info, "No task to retry in this conversation");
            }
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
    if screen.transcript.appended() != before {
        screen.scroll_to_bottom();
    }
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
                "nothing pinned. /pin <n> keeps the turn containing message n (current history, starting at 0)."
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
