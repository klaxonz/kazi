use std::sync::Arc;

use super::clipboard::copy_text;
use super::model_switch::{set_effort, split_model_choice, switch_agent, EffortChoice};
use super::overlay::{self, Editor, Field, Overlay, Picker};
use super::preferences::Preference;
use super::runtime::{BackgroundEvent, Compaction};
use super::session::{export_session, export_task, resume_session};
use super::theme::ThemeName;
use super::transcript::Level;
use super::{clip, first_lines, Agent, Screen, SessionState};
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

/// Only commands whose bare form opens a view or reports information may
/// run from a partial match. New and project commands default to insertion.
pub(super) fn runs_on_selection(verb: &str) -> bool {
    matches!(
        verb,
        "/help"
            | "/undo"
            | "/rewind"
            | "/resume"
            | "/provider"
            | "/model"
            | "/permission"
            | "/agents"
            | "/keys"
            | "/doctor"
            | "/reading"
            | "/compact-mode"
            | "/timestamps"
            | "/todos"
            | "/plan"
            | "/goal"
            | "/allow"
            | "/context"
            | "/jobs"
            | "/loop"
            | "/watch"
            | "/tools"
            | "/mcp"
            | "/memory"
            | "/instructions"
            | "/skills"
            | "/hooks"
            | "/status"
            | "/usage"
            | "/last"
            | "/review"
            | "/diff"
            | "/task"
            | "/tasks"
            | "/queue"
            | "/auth"
            | "/settings"
            | "/theme"
            | "/sessions"
            | "/rename"
            | "/branch"
            | "/effort"
            | "/output"
            | "/cost"
            | "/pin"
            | "/find"
    )
}

impl Screen {
    fn review_file_restore(&mut self, agent: &Agent, tasks: usize, scope: &str) {
        let Some(cp) = &agent.ctx.checkpointing else {
            self.push_notice(Level::Info, "No checkpoints · nothing to undo");
            return;
        };
        let result = match scope {
            "--all" => cp.preview_undo(tasks),
            "restore" => cp.preview_recovery(),
            _ => cp.preview_current(tasks),
        };
        match result {
            Err(error) => self.push_notice(
                Level::Error,
                format!("Cannot preview file changes · {error}"),
            ),
            Ok(preview) if preview.epochs.is_empty() => {
                self.push_notice(Level::Info, "No checkpoints · nothing to undo")
            }
            Ok(preview) => self.push_overlay(Overlay::Undo(overlay::UndoReview::new(preview))),
        }
    }

    pub(super) fn apply_file_restore(&mut self, agent: &Agent) {
        let Some(Overlay::Undo(panel)) = &self.overlay else {
            return;
        };
        if self.busy || !panel.can_apply() {
            return;
        }
        let Some(cp) = &agent.ctx.checkpointing else {
            return;
        };
        let preview = panel.preview.clone();
        let result = (|| {
            let _guard = crate::agent::session::lock()?;
            if self.state.enabled {
                self.check_current().map_err(std::io::Error::other)?;
            }
            cp.apply_undo(&preview)
        })();
        self.close_overlay();
        let changes = match result {
            Err(error) => {
                self.push_notice(Level::Error, format!("Undo stopped · {error}"));
                return;
            }
            Ok(changes) => changes,
        };
        let mut summary = Vec::new();
        let mut failures = Vec::new();
        for (_, change) in &changes {
            for (label, files) in [("Restored", &change.restored), ("Removed", &change.removed)] {
                for file in files {
                    summary.push(format!("{label} {}", file.display()));
                }
            }
            failures.extend(
                change
                    .failed
                    .iter()
                    .map(|file| format!("Failed to restore {}", file.display())),
            );
        }
        let level = if failures.is_empty() {
            Level::Success
        } else {
            Level::Warn
        };
        if failures.is_empty() && summary.is_empty() {
            summary.push("Skipped empty checkpoints".into());
        }
        summary.extend(failures);
        summary.push("Chat history unchanged · /undo restore to reverse file changes".into());
        if summary.len() > 5 {
            self.report("Undo file changes", summary.join("\n"));
        } else {
            self.push_notice(level, summary.join(" · "));
        }
        self.sync_undo(agent);
        for panel in self.overlay.iter_mut().chain(&mut self.overlay_parents) {
            if let Overlay::Receipt(panel) = panel {
                if let Some(receipt) = self.transcript.task_receipt(panel.id) {
                    panel.refresh(receipt);
                }
            }
        }
        if let Err(error) = self.save_state() {
            self.saved(Err(error));
        }
    }

    fn available_name(&self, arg: &str) -> Result<String, String> {
        let name = crate::agent::console::slugify(arg);
        if name.is_empty() {
            Err("Use a name with letters or numbers".into())
        } else if name == self.session_name {
            Err("Already using this name · choose another".into())
        } else if self.workspace.contains(&name)
            || self.parked.contains_key(&name)
            || super::session::name_taken(&name)
        {
            Err("Name in use · choose a different name".into())
        } else {
            Ok(name)
        }
    }

    pub(super) fn rename_session(
        &mut self,
        agent: &Agent,
        sess: &mut SessionState,
        name: String,
    ) -> Result<(), String> {
        let old = self.state.title.replace(name.clone());
        if let Err(e) = self.save_now(agent) {
            self.state.title = old;
            return Err(e);
        }
        self.transcript
            .rename_heading(old.as_deref().unwrap_or(&sess.session_name), &name);
        self.flash(format!("Renamed to {name}"));
        Ok(())
    }

    pub(super) async fn submit_edit(
        &mut self,
        slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
        sess: &mut SessionState,
    ) -> Result<(), String> {
        if self.busy {
            return Err(BUSY_TEXT.into());
        }
        let Some(Overlay::Edit(panel)) = &self.overlay else {
            return Ok(());
        };
        let value = panel.input.text.trim();
        if panel.field == Field::Output {
            let n = super::model_switch::parse_output(value, self.output_maximum(sess))?;
            self.close_overlay();
            super::model_switch::apply_output(self, slot, sess, n).await;
            return Ok(());
        }
        let name = self.available_name(value)?;
        if value.replace(' ', "-") != name {
            return Err("Use up to 32 characters without filename punctuation".into());
        }
        if let Some(id) = panel.target.clone().filter(|id| id != &self.session_name) {
            crate::agent::session::update_meta(&id, |meta| meta.title = Some(name.clone()))?;
            self.close_overlay();
            if let Some(Overlay::Sessions(browser)) = &mut self.overlay {
                if let Some(row) = browser.rows.iter_mut().find(|r| r.name == id) {
                    row.meta.title = Some(name);
                }
            }
            return Ok(());
        }
        if panel.field == Field::Branch {
            return self.create_history_branch(slot, sess, Some(&name)).await;
        }
        let guard = slot.lock().await;
        let agent = guard.as_ref().ok_or_else(|| BUSY_TEXT.to_owned())?;
        self.rename_session(agent, sess, name)?;
        self.close_all_overlays();
        Ok(())
    }

    pub(super) fn choose_branch_point(&mut self, source: &str) {
        let snapshot = if self.busy {
            Err(BUSY_TEXT.to_string())
        } else {
            crate::agent::session::load(source)
                .map_err(|error| format!("Cannot open {source} · {error}"))
        };
        match snapshot {
            Ok(file) => {
                let project = crate::agent::session::session_cwd(&file)
                    .unwrap_or_else(|| "Unknown project".into());
                let mut panel = overlay::BranchPoint::new(source.into(), file.messages);
                if !crate::agent::session::same_project(
                    std::path::Path::new(&project),
                    std::path::Path::new(&self.cwd),
                ) {
                    panel.alternative = Some(self.cwd.clone());
                }
                panel.project = project;
                self.push_overlay(Overlay::Branch(panel));
            }
            Err(error) => {
                if let Some(Overlay::Sessions(browser)) = &mut self.overlay {
                    browser.show_error(error);
                } else {
                    self.flash(error);
                }
            }
        }
    }

    pub(super) async fn create_history_branch(
        &mut self,
        slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
        sess: &mut SessionState,
        requested: Option<&str>,
    ) -> Result<(), String> {
        if self.busy {
            return Err(BUSY_TEXT.into());
        }
        {
            let guard = slot.lock().await;
            let agent = guard.as_ref().ok_or_else(|| BUSY_TEXT.to_string())?;
            if requested.is_some() {
                // Only publish the live snapshot after confirming the name.
                let Some(Overlay::Branch(panel)) = self.overlay_parents.last() else {
                    return Ok(());
                };
                if panel.live {
                    if panel.source != self.session_name || agent.history.msgs != panel.messages {
                        return Err("Conversation changed · reopen the branch picker".into());
                    }
                    self.save_now(agent)?;
                }
            }
            self.ensure_saved(agent)?;
        }
        let source = if requested.is_some() {
            self.overlay_parents.last()
        } else {
            self.overlay.as_ref()
        };
        let Some(Overlay::Branch(panel)) = source else {
            return Ok(());
        };
        let mut reserved: Vec<_> = self.parked.keys().cloned().collect();
        reserved.extend(self.workspace.names.clone());
        reserved.push(self.session_name.clone());
        let selection = panel.before();
        let draft = selection.map(|(_, text)| text.to_owned());
        let project = panel.project.clone();
        let root = std::path::Path::new(&project);
        let target = slot
            .lock()
            .await
            .as_ref()
            .ok_or(BUSY_TEXT)?
            .for_project(&sess.cfg, root)
            .map_err(|e| e.to_string())?;
        let branch = crate::agent::session::branch_snapshot(
            &panel.source,
            selection.map(|(index, _)| index),
            requested,
            &reserved,
            &panel.messages,
            Some((root, target.history.system.as_deref())),
        );
        let branch = branch.map_err(|e| format!("Could not branch · {e}"))?;
        super::session::open_target(
            self,
            slot,
            sess,
            &branch.name,
            Some((&project, false)),
            false,
        )
        .await
        .map_err(|e| format!("Saved {} · {e}", branch.name))?;
        self.close_all_overlays();
        if let Some(text) = draft {
            self.input.set_text(text);
            self.draft_changed();
        }
        self.flash(format!("Branched from {}", branch.info.parent));
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_command(
    cmdline: &str,
    screen: &mut Screen,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &mut SessionState,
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
            "model"
                | "provider"
                | "retry"
                | "compact"
                | "output"
                | "rename"
                | "branch"
                | "reload"
                | "saveas"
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
        "agents" => screen.open_agents(),
        "loop" | "watch" => screen.show_checks(&verb_key, arg),
        "jobs" if arg.split_whitespace().next() == Some("checks") => {
            screen.show_checks("jobs", arg)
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
                        Some(job) => screen.open_reader(Overlay::Output(overlay::job_reader(&job))),
                        None => screen.show_text(format!("no job #{id}")),
                    },
                    Err(_) => screen.show_text(console::usage_for("/jobs")),
                },
                _ => {
                    if let Some(panel) = overlay::Work::jobs(&table) {
                        screen.push_overlay(Overlay::Work(panel));
                    } else if screen.active_checks() > 0 {
                        screen.show_checks("jobs", "checks");
                    } else {
                        screen.flash("No background jobs yet · /jobs checks for check history");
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
            if arg.is_empty() {
                screen.open_effort(sess);
            } else {
                set_effort(screen, slot, sess, EffortChoice::Named(arg)).await;
            }
        }
        "output" => {
            super::model_switch::set_output(screen, slot, sess, arg).await;
        }
        "theme" => {
            if arg.is_empty() {
                screen.push_overlay(Overlay::Settings(super::settings::SettingsPanel::themes(
                    screen.theme.name,
                    sess.config_file.is_some(),
                )));
                return None;
            }
            match ThemeName::parse(arg) {
                Some(name) => screen.set_preference(sess, Preference::Theme(name)),
                None => screen.correct_argument(&sess.cfg, "theme", arg),
            }
        }
        "reading" => {
            screen.push_overlay(Overlay::Settings(super::settings::SettingsPanel::reading(
                screen.reading_prefs,
                sess.config_file.is_some(),
            )));
            return None;
        }
        "compact-mode" | "timestamps" => {
            use crate::config::{Density, Timestamps};
            let mut prefs = screen.reading_prefs;
            let value = arg.to_ascii_lowercase();
            let note = if verb_key == "timestamps" {
                prefs.timestamps = if value.is_empty() {
                    prefs.timestamps.next()
                } else if let Some(mode) = Timestamps::parse(&value) {
                    mode
                } else {
                    screen.correct_argument(&sess.cfg, "timestamps", arg);
                    return None;
                };
                format!("Timestamps · {}", prefs.timestamps.as_str())
            } else {
                prefs.density = if value.is_empty() {
                    prefs.density.next()
                } else if let Some(mode) = Density::parse(&value) {
                    mode
                } else {
                    screen.correct_argument(&sess.cfg, "compact-mode", arg);
                    return None;
                };
                format!("Layout · {}", prefs.density.as_str())
            };
            screen.set_reading(prefs);
            screen.flash(note);
            return None;
        }
        "thinking" => {
            use crate::config::SummaryDisplay;
            let mode = match arg.to_ascii_lowercase().as_str() {
                "" => screen.transcript.summary_display().next(),
                "auto" => SummaryDisplay::Auto,
                "expanded" => SummaryDisplay::Expanded,
                "hidden" => SummaryDisplay::Hidden,
                _ => {
                    screen.correct_argument(&sess.cfg, "thinking", arg);
                    return None;
                }
            };
            screen.set_summary_display(mode);
        }
        "details" | "verbose" => {
            use crate::config::ToolDisplay;
            let mode = match arg.to_ascii_lowercase().as_str() {
                "" => screen.transcript.tool_display().next(),
                "on" | "true" | "1" | "detailed" => ToolDisplay::Detailed,
                "off" | "false" | "0" | "compact" => ToolDisplay::Compact,
                "smart" => ToolDisplay::Smart,
                "hidden" => ToolDisplay::Hidden,
                _ => {
                    screen.correct_argument(&sess.cfg, "details", arg);
                    return None;
                }
            };
            screen.save_tool_display(sess, mode);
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
        "exit" | "quit" => screen.request_exit(),
        "clear" => {
            let guard = slot.lock().await;
            let Some(a) = guard.as_ref() else {
                screen.flash(BUSY_TEXT);
                return None;
            };
            screen.transcript.clear_view();
            screen.hidden_chat = !screen.hidden_chat;
            if screen.hidden_chat {
                screen.flash("View cleared · /clear restores chat");
            } else {
                super::session::replay_history(screen, a);
            }
            screen.scroll_to_bottom();
        }
        "stay" => {
            screen.pending_switch = None;
            screen.flash("Switch cancelled");
        }
        "reload" => screen.ask_switch(super::session::Switch::Reload),
        "saveas" => {
            let name = match screen.available_name(arg) {
                Ok(n) => n,
                Err(e) => {
                    screen.flash(e);
                    return None;
                }
            };
            let mut guard = slot.lock().await;
            let Some(a) = guard.as_mut() else {
                screen.flash(BUSY_TEXT);
                return None;
            };
            let next = match a.for_project(&sess.cfg, &a.ctx.cwd) {
                Ok(mut n) => {
                    n.history = a.history.clone();
                    n.context_stats = a.context_stats.clone();
                    n
                }
                Err(e) => {
                    screen.flash(e.to_string());
                    return None;
                }
            };
            let conflict = screen.rewind_conflict;
            if !conflict {
                if let Err(e) = screen.ensure_saved(a) {
                    screen.push_notice(Level::Warn, e);
                    return None;
                }
            }
            let result = crate::agent::session::copy_chat(
                &screen.session_name,
                Some(&name),
                &a.ctx.cwd,
                next.history.system.as_deref(),
                &a.history.msgs,
                &[],
            );
            if let Err(e) = result {
                screen.push_notice(Level::Warn, e);
                return None;
            }
            *a = next;
            sess.session_name = name.clone();
            if conflict {
                screen.session_name = name;
                screen.rewind_conflict = false;
                screen.save_failed = false;
                screen.state.adopt_copy(&screen.session_name);
                screen.queue_paused = true;
                if let Err(e) = screen.save_state() {
                    screen.saved(Err(e));
                }
            } else {
                screen.change_session(name);
                screen.transcript.clear();
                screen.transcript.set_summary_display(sess.cfg.ui.summaries);
                super::session::replay_history(screen, a);
                if screen.state.enabled {
                    screen.restore_state(a);
                }
            }
            screen.enter_project(a, sess);
            screen.flash("Independent copy saved · original kept");
        }
        "btw" => screen.ask_btw(arg),
        "goal" => {
            use super::goal::GoalCommand;
            match screen.goal_command(arg) {
                GoalCommand::Launch(prompt) => return Some(prompt),
                GoalCommand::Changed if !screen.busy && screen.state.enabled => {
                    // Running tasks own their agent and save at the cancellation boundary.
                    let guard = slot.lock().await;
                    let result = guard
                        .as_ref()
                        .ok_or_else(|| BUSY_TEXT.to_string())
                        .and_then(|agent| screen.save_now(agent));
                    if let Err(error) = result {
                        screen.push_notice(Level::Error, format!("Goal not saved · {error}"));
                    }
                }
                _ => {}
            }
            return None;
        }
        "doctor" => {
            screen.doctor = Some(super::doctor::Panel::new(&screen.keymap, screen.theme));
            return None;
        }
        "keys" => screen.keys_command(arg, sess),
        "dashboard" => screen.workspace.dashboard(),
        "new" if screen.busy => screen.workspace.create(arg),
        "new" => {
            let mut guard = slot.lock().await;
            let Some(a) = guard.as_mut() else {
                screen.flash(BUSY_TEXT);
                return None;
            };
            let next = match a.for_project(&sess.cfg, &a.ctx.cwd) {
                Ok(a) => a,
                Err(e) => {
                    screen.flash(e.to_string());
                    return None;
                }
            };
            if let Err(e) = screen.ensure_saved(a) {
                screen.push_notice(Level::Warn, e);
                return None;
            }
            let topic = console::slugify(arg);
            let base = if topic.is_empty() {
                crate::agent::session::default_name()
            } else {
                topic
            };
            let mut name = base.clone();
            let mut suffix = 2;
            while name == screen.session_name
                || screen.workspace.contains(&name)
                || screen.parked.contains_key(&name)
                || super::session::name_taken(&name)
            {
                name = format!("{base}-{suffix}");
                suffix += 1;
            }
            if !arg.is_empty() && screen.state.enabled {
                if let Err(e) =
                    crate::agent::session::save(&name, next.history.system.as_deref(), &[])
                {
                    screen.push_notice(Level::Error, e.to_string());
                    return None;
                }
            }
            *a = next;
            sess.session_name = name.clone();
            screen.change_session(name);
            screen.enter_project(a, sess);
            screen.sync_context(a);
            screen.transcript.clear();
            screen.transcript.set_summary_display(sess.cfg.ui.summaries);
            if screen.state.enabled {
                screen.restore_state(a);
            }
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
                screen.push_overlay(Overlay::Edit(Editor::new(Field::Rename)));
                return None;
            }
            let name = match screen.available_name(arg) {
                Ok(name) => name,
                Err(error) => {
                    if screen.input.text.is_empty() {
                        screen.input.set_text(format!("/rename {arg}"));
                    }
                    screen.flash(error);
                    return None;
                }
            };
            let guard = slot.lock().await;
            let Some(agent) = guard.as_ref() else {
                screen.flash(BUSY_TEXT);
                return None;
            };
            if let Err(error) = screen.rename_session(agent, sess, name) {
                screen.push_notice(Level::Error, error);
            }
            return None;
        }
        "branch" => {
            let guard = slot.lock().await;
            let Some(agent) = guard.as_ref() else {
                screen.flash(BUSY_TEXT);
                return None;
            };
            let mut panel =
                overlay::BranchPoint::new(sess.session_name.clone(), agent.history.msgs.clone());
            panel.live = true;
            panel.project = agent.ctx.cwd.display().to_string();
            screen.push_overlay(Overlay::Branch(panel));
            if !arg.is_empty() && arg != "--from" {
                let mut editor = Editor::new(Field::Branch);
                editor.paste(arg);
                screen.push_overlay(Overlay::Edit(editor));
            }
        }
        "compact" => {
            use crate::agent::archive;
            if arg == "history" {
                match archive::list(&screen.session_name) {
                    Ok(ids) if ids.is_empty() => screen.flash("No archived context"),
                    Ok(ids) => screen.report(
                        "Archived context",
                        format!(
                            "Use /compact restore <number> to open a separate chat.\n\n{}",
                            ids.join("\n")
                        ),
                    ),
                    Err(e) => screen.push_notice(Level::Error, e),
                }
                return None;
            }
            if arg == "restore" || arg.starts_with("restore ") {
                match archive::restore(
                    &screen.session_name,
                    arg["restore".len()..].trim(),
                    &screen.parked.keys().cloned().collect::<Vec<_>>(),
                ) {
                    Ok(name) => {
                        if let Err(e) = resume_session(screen, slot, sess, &name).await {
                            screen.push_notice(Level::Error, e);
                        } else {
                            screen.flash(format!("Restored original context in {name}"));
                        }
                    }
                    Err(e) => screen.push_notice(Level::Error, e),
                }
                return None;
            }
            let force = match arg {
                "" => false,
                "force" | "--force" | "f" => true,
                _ => {
                    screen.show_text(console::usage_for("/compact"));
                    return None;
                }
            };
            let mut agent = slot
                .lock()
                .await
                .take()
                .expect("an idle session owns its agent");
            agent.archive_id = screen.state.enabled.then(|| screen.session_name.clone());
            agent.prepared_compaction = None;
            agent.clear_cancel();
            screen.busy = true;
            screen.started.set(Some(std::time::Instant::now()));
            screen.compaction = Some(Compaction::start(agent, force, slot, bg_tx));
        }
        "resume" | "sessions" => {
            if arg.is_empty() {
                screen.open_sessions(bg_tx, "");
            } else if let Err(error) = resume_session(screen, slot, sess, arg).await {
                if !matches!(screen.overlay, Some(Overlay::Output(_))) {
                    screen.push_notice(Level::Error, error);
                }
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
                "" => !permission.auto(),
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => {
                    screen.correct_argument(&sess.cfg, "yolo", arg);
                    return None;
                }
            };
            permission.set_auto(on);
            screen.mode = permission.get();
        }
        "permission" => {
            if arg.is_empty() {
                screen.open_permissions();
            } else if let Some(mode) = PermissionMode::parse(arg) {
                screen.set_permission(permission, mode);
            } else {
                screen.correct_argument(&sess.cfg, "permission", arg);
            }
        }
        "allow" | "allows" => {
            if let Some(filter) = arg.strip_prefix("history") {
                let filter = filter.trim().to_lowercase();
                let mut rows = Vec::new();
                let mut add = |id: u64, notes: &[String]| {
                    for note in notes.iter().filter(|s| s.starts_with("Permission · ")) {
                        let row = format!("#{id} {}", note.trim_start_matches("Permission · "));
                        if row.to_lowercase().contains(&filter) {
                            rows.push(row);
                        }
                    }
                };
                for receipt in screen.transcript.task_receipts() {
                    add(receipt.id, &receipt.audit.notes);
                }
                if screen.busy {
                    add(
                        screen.current_task,
                        &permission
                            .history()
                            .iter()
                            .map(|n| format!("Permission · {n}"))
                            .collect::<Vec<_>>(),
                    );
                }
                if rows.is_empty() {
                    rows.push("No matching decisions".into());
                }
                screen.report(
                    "Approval history",
                    super::theme::sanitize_terminal(&rows.join("\n")),
                );
            } else {
                let cfg = sess.cfg.tools.allow_commands.as_deref().unwrap_or_default();
                match permission.manage(std::path::Path::new(&screen.cwd), cfg, arg) {
                    Ok(report) if arg.is_empty() => screen.report(
                        "Effective permissions",
                        super::theme::sanitize_terminal(&report),
                    ),
                    Ok(report) => {
                        screen.push_notice(Level::Info, super::theme::sanitize_terminal(&report))
                    }
                    Err(e) => screen.push_notice(Level::Warn, e),
                }
                screen.mode = permission.get();
            }
        }
        "undo" => {
            let (scope, arg) = match arg.split_once(' ').unwrap_or((arg, "")) {
                ("--all", rest) => ("--all", rest),
                ("restore", "") => ("restore", ""),
                _ => ("", arg),
            };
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
            let guard = slot.lock().await;
            if let Some(agent) = guard.as_ref() {
                screen.review_file_restore(agent, tasks, scope);
            } else {
                screen.flash(BUSY_TEXT);
            }
        }
        "rewind" => {
            let tasks = if arg.is_empty() {
                None
            } else {
                match arg.parse::<usize>() {
                    Ok(n) if n > 0 => Some(n),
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
            let count = a.history.msgs.iter().filter(|m| m.starts_turn()).count();
            if tasks.is_some_and(|n| n > count) {
                screen.flash(format!("Only {count} questions in this chat"));
            } else {
                screen.open_history_review(a);
                if let (Some(n), Some(Overlay::Rewind(review))) = (tasks, &mut screen.overlay) {
                    review.panel.select(count - n);
                }
            }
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
            if verb_key == "plan" && !arg.is_empty() {
                match arg {
                    "pin" | "unpin" => {
                        screen.pin_plan(arg == "pin");
                        return None;
                    }
                    "on" if screen.goal_running() => {
                        screen.flash("Pause the current goal first · /goal pause");
                        return None;
                    }
                    "on" => permission.set(PermissionMode::Plan),
                    "off" => {
                        permission.end_plan();
                        if screen.planning.book.active {
                            screen.planning.book.active = false;
                            screen.record_plan_change();
                        }
                    }
                    _ => {
                        screen.show_text(console::usage_for("/plan"));
                        return None;
                    }
                }
                screen.mode = permission.get();
                return None;
            }
            let restricted = permission.get() == PermissionMode::Plan;
            if verb_key == "plan" && screen.show_plan_review(permission) {
                return None;
            }
            if screen.todos.is_empty() {
                screen.flash(if restricted {
                    "No plan yet · describe the task to start planning"
                } else {
                    "No plan yet"
                });
            } else {
                screen.push_overlay(Overlay::Work(overlay::Work::plan(
                    &screen.todos,
                    restricted,
                )));
            }
        }
        "context" => {
            let text = match slot.lock().await.as_ref() {
                Some(a) => console::context_panel(a),
                None => format!(
                    "~{} / {} tokens   {}   ~{} left\n\nThe agent is busy. Details return after this task.",
                    screen.est_tokens,
                    screen.max_context,
                    console::context_percent(screen.est_tokens, screen.max_context),
                    screen.max_context.saturating_sub(screen.est_tokens)
                ),
            };
            screen.open_reader(Overlay::Output(overlay::OutputView::document(
                "Context".into(),
                text,
                overlay::ReaderKind::Context,
            )));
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
            screen.report(
                "Status",
                format!(
                    "Reasoning · {}   Output · {}\n{text}",
                    screen.effort_label(),
                    screen.output_label()
                ),
            );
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
        "answer" => {
            if let Some(index) = screen.transcript.last_assistant_index() {
                screen.open_transcript_entry(index);
            } else {
                screen.flash("No answer yet");
            }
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
                Ok((title, message, call)) => {
                    let legacy = if message.command_record.is_none()
                        && call.is_some_and(|c| c.name == "run_command")
                    {
                        super::transcript::legacy_command(message.text()).map(|mut record| {
                            record.command = call
                                .and_then(|c| c.arguments["command"].as_str())
                                .unwrap_or_default()
                                .to_owned();
                            record
                        })
                    } else {
                        None
                    };
                    if let Some(record) = message.command_record.as_ref().or(legacy.as_ref()) {
                        screen.open_reader(Overlay::Output(overlay::OutputView::command(
                            title, record,
                        )));
                    } else {
                        screen.open_tool_output(title, message.text().to_owned());
                    }
                }
                Err(error) => screen.show_text(error),
            }
        }
        "tasks" => screen.open_tasks(arg),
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
        "project:review" => {
            if let Some(custom) = screen.customs.iter().find(|c| c.name == "/review") {
                return Some(custom.expand(arg));
            }
            screen.flash("No project command named /review")
        }
        "memory" => screen.open_memory(None, false),
        "remember" if arg.is_empty() => screen.flash("Usage: /remember <preference>"),
        "remember" => {
            screen.open_memory(Some(crate::agent::memory::draft(arg, "/remember")), false)
        }
        "review" => screen.begin_review(arg),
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
                    screen.open_reader(Overlay::Diff(overlay::DiffView::new(title, diff)));
                }
                None => screen.flash(if back == 1 {
                    "no file diff yet — write_file/apply_patch calls show one".to_string()
                } else {
                    format!("no diff {back} results back")
                }),
            }
        }
        "queue" => {
            let lower = arg.to_ascii_lowercase();
            if arg.is_empty() {
                if screen.queued.is_empty() {
                    screen.flash("No follow-ups queued");
                } else {
                    screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
                }
            } else if matches!(lower.as_str(), "persist on" | "persist off") {
                let on = lower == "persist on";
                if on && screen.state.enabled && !screen.busy {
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
                        "Draft and queue saved on this device · review before sending"
                    } else {
                        "Queue and draft kept in memory only"
                    }),
                    Err(error) => screen.push_notice(Level::Warn, error),
                }
            } else if matches!(lower.as_str(), "resume" | "pause" | "next") {
                if screen.queued.is_empty() {
                    screen.flash("Queue empty");
                } else if lower == "resume"
                    && screen
                        .queued
                        .front()
                        .is_some_and(|item| item.progress.label().is_some())
                {
                    screen.queue_paused = true;
                    screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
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
                    let skills = crate::agent::skills::discover(&a.ctx.cwd);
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
                        for s in &skills {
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
            let mut text = match slot.lock().await.as_ref() {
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
            let detail = match crate::agent::memory::load(std::path::Path::new(&screen.cwd)) {
                Ok(entries) => {
                    let turn = &screen.preference_turn;
                    let active = entries
                        .iter()
                        .filter(|e| crate::agent::memory::status(&entries, e, turn) == "Active")
                        .count();
                    format!(
                        "{active}/{} active · current request > project preference > global",
                        entries.len()
                    )
                }
                Err(e) => format!("not loaded · {e}"),
            };
            text.push_str(&format!("\n\nPersonal preferences · /memory\n  {detail}"));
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
            use super::recovery::Recovery;
            if arg == "check" {
                if let Some(receipt) = screen.transcript.last_task_receipt() {
                    let text = receipt
                        .audit
                        .notes
                        .iter()
                        .filter(|n| n.starts_with("Check "))
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n");
                    screen.report("Check output", text);
                }
                return None;
            }
            let intent = match arg.to_ascii_lowercase().as_str() {
                "" => Recovery::Retry,
                "edit" => Recovery::Edit,
                "continue" => Recovery::Continue,
                "queue" => Recovery::Queue,
                "skip" => Recovery::Skip,
                _ => {
                    screen.flash(console::usage_for("/retry"));
                    return None;
                }
            };
            let receipt = screen.transcript.last_task_receipt();
            if let Some(task) = receipt {
                return screen.recover(task.id, intent, false);
            }
            if let Some(previous) = screen.last_task.clone() {
                match intent {
                    Recovery::Retry => return Some(previous),
                    Recovery::Edit if screen.input.text.is_empty() => {
                        screen.input.set_text(previous);
                        screen.focus_input();
                        return None;
                    }
                    _ => {}
                }
            }
            screen.flash("No task to retry in this conversation");
            return None;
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
