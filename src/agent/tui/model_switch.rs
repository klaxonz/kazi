use tokio::sync::{mpsc::UnboundedSender, Mutex};

use super::commands::BUSY_TEXT;
use super::failure::Failure;
use super::overlay::{Overlay, Picker};
use super::runtime::BackgroundEvent;
use super::transcript::Level;
use super::{Agent, Screen, SessionState};
use crate::config::model_settings::{self, Choice};
use crate::config::Config;

const RECENT_LIMIT: usize = 6;

pub(super) async fn fetch_model_info(
    cfg: &Config,
    nick: &str,
) -> Option<Vec<crate::llm::ModelInfo>> {
    let settings = cfg.settings_for_nick(nick).ok()?;
    let provider = crate::llm::build_provider(&settings).ok()?;
    tokio::time::timeout(std::time::Duration::from_secs(3), provider.model_info())
        .await
        .ok()?
        .ok()
}

pub(super) fn valid_id<'a>(cfg: &Config, id: &'a str) -> Option<(&'a str, &'a str)> {
    id.split_once('/').filter(|(nick, model)| {
        cfg.providers.contains_key(*nick)
            && !model.trim().is_empty()
            && !id.contains(char::is_control)
    })
}

fn configured_default(cfg: &Config) -> Option<String> {
    let nick = cfg
        .provider
        .as_ref()
        .or_else(|| cfg.providers.keys().next())?;
    Some(format!(
        "{nick}/{}",
        cfg.providers.get(nick)?.model.as_ref()?
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum ModelState {
    #[default]
    Unchecked,
    Testing(u64),
    Ready,
    Unavailable,
    Limited,
    Failed,
}

impl ModelState {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Unchecked => "Unchecked",
            Self::Testing(_) => "Testing",
            Self::Ready => "Ready",
            Self::Unavailable => "Unavailable",
            Self::Limited => "Rate limited",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct SwitchError {
    pub(super) summary: String,
    pub(super) details: String,
}

/// Split a provider description into the two facts the UI shows separately,
/// the model and the endpoint.
///
/// The contract is `"<wire> <model> (<endpoint>)"`, optionally followed by
/// wrapper suffixes such as `" (retry×3)"`. The wire name is dropped — a
/// status line that says "openai-compatible" before every model is noise,
/// and the directory already says where you are.
pub(super) fn split_provider_desc(desc: &str) -> (String, Option<String>) {
    // endpoint: the rightmost parenthesised group that actually looks like a
    // URL. Scanning right-to-left (not just the last group) keeps a trailing
    // "(retry×3)" from hiding the endpoint that precedes it.
    let mut endpoint = None;
    let mut rest = desc;
    while let Some((head, group)) = rest.rsplit_once('(') {
        // A group must be closed to count; text before it is the next search
        // range. Non-URL groups (a retry suffix) are skipped, not fatal.
        if let Some(inner) = group.strip_suffix(')') {
            if inner.trim().contains("://") {
                endpoint = Some(inner.trim().to_string());
                break;
            }
        } else if let Some(closed) = group.split_once(')').map(|(a, _)| a) {
            if closed.trim().contains("://") {
                endpoint = Some(closed.trim().to_string());
                break;
            }
        }
        rest = head;
    }
    // model: the second word of the prefix before the first "(" — i.e. skip
    // the wire name. Falls back to the whole prefix for one-word wires.
    let head = desc.split('(').next().unwrap_or(desc).trim();
    let model = {
        let mut words = head.split_whitespace();
        let _wire = words.next();
        let rest: Vec<&str> = words.collect();
        // The wire word is dropped only when another word survives to be the
        // model; a provider whose description is all it has keeps all of it.
        if rest.is_empty() || endpoint.is_none() {
            head.to_string()
        } else {
            rest.join(" ")
        }
    };
    (model, endpoint)
}

impl Screen {
    pub(super) fn load_recent(&mut self, sess: &SessionState) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let Some(path) = &sess.config_file else {
            return;
        };
        let mut hash = DefaultHasher::new();
        let path = model_settings::active_path(path);
        path.canonicalize().unwrap_or(path).hash(&mut hash);
        if let Some(dir) = crate::config::state_dir() {
            let file = dir.join(format!("recent-{:016x}.json", hash.finish()));
            self.recent_models = std::fs::read(&file)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
                .unwrap_or_default()
                .into_iter()
                .filter(|id| valid_id(&sess.cfg, id).is_some())
                .take(RECENT_LIMIT)
                .collect();
            self.recent_file = Some(file);
        }
    }

    pub(super) fn model_setting(
        &mut self,
        sess: &mut SessionState,
        action: &str,
        arg: &str,
    ) -> bool {
        let disables_auto = action == "backup" && sess.cfg.agent.auto_fallback;
        match self.save_model_setting(sess, action, arg) {
            Ok(note) => {
                if let Some(Overlay::Picker(picker)) = &mut self.overlay {
                    picker.update_markers(
                        configured_default(&sess.cfg),
                        sess.cfg.agent.fallback.clone(),
                    );
                    if disables_auto {
                        self.flash("Backup changed · automatic fallback off");
                    }
                } else {
                    self.push_notice(Level::Success, note);
                }
                true
            }
            Err(error) => {
                if let Some(Overlay::Picker(picker)) = &mut self.overlay {
                    picker.show_error(SwitchError {
                        summary: "Could not save model settings".into(),
                        details: error.to_string(),
                    });
                } else {
                    self.push_notice(Level::Error, error.to_string());
                }
                false
            }
        }
    }

    fn save_model_setting(
        &self,
        sess: &mut SessionState,
        action: &str,
        arg: &str,
    ) -> anyhow::Result<String> {
        let path = sess
            .config_file
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("No configuration file for this session"))?;
        let path = model_settings::active_path(path);
        let cfg = &mut sess.cfg;
        if action == "delegate" {
            let mut parts = arg.split_whitespace();
            let Some(id) = parts.next() else {
                let target = cfg
                    .agent
                    .delegate_model
                    .as_deref()
                    .filter(|name| !name.is_empty())
                    .unwrap_or("active model");
                return Ok(format!(
                    "Delegate · {target} · /model delegate provider/model or off"
                ));
            };
            anyhow::ensure!(
                parts.next().is_none(),
                "Usage: /model delegate provider/model"
            );
            let target = if id == "off" { "" } else { id };
            if !target.is_empty() {
                anyhow::ensure!(
                    valid_id(cfg, target).is_some(),
                    "Choose a configured provider/model"
                );
                candidate_provider(cfg, target)?;
            }
            model_settings::save(&path, Choice::Delegate(target))?;
            cfg.agent.delegate_model = (!target.is_empty()).then(|| target.to_owned());
            return Ok(if target.is_empty() {
                "Delegates inherit the active model settings".into()
            } else {
                format!("Delegates use {arg} · sub-task prompts and project instructions go to this model")
            });
        }
        if action == "auto" {
            let enabled = match arg {
                "on" => true,
                "off" => false,
                "" => {
                    return Ok(format!(
                        "Automatic fallback {} · backup {} · /model auto on|off",
                        if cfg.agent.auto_fallback { "on" } else { "off" },
                        cfg.agent
                            .fallback
                            .as_deref()
                            .filter(|id| !id.is_empty())
                            .unwrap_or("unset")
                    ))
                }
                _ => anyhow::bail!("Usage: /model auto on|off"),
            };
            if enabled {
                let backup = cfg.agent.fallback.as_deref().unwrap_or_default();
                anyhow::ensure!(
                    valid_id(cfg, backup).is_some(),
                    "Choose a backup with F7 in /model first"
                );
                candidate_provider(cfg, backup)?;
            }
            model_settings::save(&path, Choice::Automatic(enabled))?;
            cfg.agent.auto_fallback = enabled;
            return Ok(if enabled {
                format!("Automatic fallback on · {} may receive the conversation after a failed request", cfg.agent.fallback.as_deref().unwrap_or_default())
            } else {
                "Automatic fallback off".into()
            });
        }
        if action == "backup" && arg == "off" {
            model_settings::save(&path, Choice::Backup(""))?;
            cfg.agent.fallback = None;
            cfg.agent.auto_fallback = false;
            return Ok("Backup cleared · automatic fallback off".into());
        }
        let id = if arg.is_empty() {
            self.active_model_id().unwrap_or_default()
        } else {
            arg.to_owned()
        };
        let (nick, model) = valid_id(cfg, &id)
            .ok_or_else(|| anyhow::anyhow!("Choose a configured provider/model"))?;
        if action == "default" {
            model_settings::save(&path, Choice::Default(nick, Some(model)))?;
            sess.provider = self.model_provider.clone();
            sess.model = Some(self.provider_model.clone());
            cfg.provider = Some(nick.to_owned());
            cfg.providers.get_mut(nick).unwrap().model = Some(model.to_owned());
            Ok(format!("Default saved · {id} · applies on next launch"))
        } else {
            model_settings::save(&path, Choice::Backup(&id))?;
            cfg.agent.fallback = Some(id.clone());
            cfg.agent.auto_fallback = false;
            Ok(format!("Backup saved · {id} · manual retry · /model auto on to share history automatically"))
        }
    }

    pub(super) fn next_model_event_id(&mut self) -> u64 {
        self.model_event_id += 1;
        self.model_event_id
    }

    pub(super) fn active_model_id(&self) -> Option<String> {
        self.model_provider
            .as_ref()
            .map(|nick| format!("{nick}/{}", self.provider_model))
    }

    pub(super) fn model_state(&self, model: &str) -> ModelState {
        self.model_states.get(model).copied().unwrap_or_default()
    }

    pub(super) fn remember_model_success(&mut self) {
        if let Some(model) = self.active_model_id() {
            self.remember_ready(model);
        }
    }

    fn remember_ready(&mut self, id: String) {
        self.model_states.insert(id.clone(), ModelState::Ready);
        self.remember_recent(id);
    }

    fn remember_recent(&mut self, id: String) {
        if self.recent_models.first() != Some(&id) {
            self.recent_models.retain(|recent| recent != &id);
            self.recent_models.insert(0, id);
            self.recent_models.truncate(RECENT_LIMIT);
            if let Some(path) = &self.recent_file {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Ok(data) = serde_json::to_vec(&self.recent_models) {
                    let _ = std::fs::write(path, data);
                }
            }
        }
    }

    pub(super) fn recovery_task(&self) -> Option<u64> {
        let receipt = self.transcript.last_task_receipt()?;
        let failure = receipt.status.failure()?;
        (!self.busy
            && !receipt.audit.rewound
            && receipt.id == self.current_task
            && !receipt.review_before_retry()
            && failure.can_switch())
        .then_some(receipt.id)
    }

    pub(super) fn model_picker(&self, id: u64, cfg: &Config, rows: Vec<String>) -> Picker {
        let current = self.active_model_id();
        let fallback = cfg
            .agent
            .fallback
            .as_deref()
            .filter(|id| valid_id(cfg, id).is_some());
        let mut recent = self.recent_models.clone();
        let default_id = configured_default(cfg);
        if let Some(default) = &default_id {
            if !recent.contains(default) {
                recent.push(default.clone());
            }
        }
        if let Some(fallback) = fallback {
            recent.retain(|model| model != fallback);
            recent.insert(0, fallback.to_owned());
        }
        let mut picker = Picker::models(id, rows, current.as_deref(), &recent);
        let recovery = self.recovery_task();
        let suggestion = recovery.and_then(|_| {
            recent
                .iter()
                .filter(|model| Some(model.as_str()) != current.as_deref())
                .filter_map(|model| match self.model_state(model) {
                    ModelState::Ready => Some((0, model)),
                    ModelState::Unchecked if fallback == Some(model.as_str()) => Some((1, model)),
                    _ => None,
                })
                .min_by_key(|(rank, _)| *rank)
                .map(|(_, model)| model)
        });
        picker.configure_models(fallback, recovery, suggestion.map(String::as_str));
        picker.update_markers(default_id, fallback.map(str::to_owned));
        picker
    }

    pub(super) async fn test_model(
        &mut self,
        model: String,
        slot: &Mutex<Option<Agent>>,
        cfg: &Config,
        tx: &UnboundedSender<BackgroundEvent>,
    ) {
        if self.busy || matches!(self.model_state(&model), ModelState::Testing(_)) {
            return;
        }
        let picker_id = match &mut self.overlay {
            Some(Overlay::Picker(picker)) => {
                picker.clear_error();
                picker.model_id()
            }
            _ => None,
        };
        let test = self.next_model_event_id();
        self.model_states
            .insert(model.clone(), ModelState::Testing(test));
        if picker_id.is_none() {
            self.flash(format!("Testing {model}…"));
        }
        let current = self
            .active_model_id()
            .unwrap_or_else(|| self.provider_model.clone());
        let active = if model == current {
            slot.lock()
                .await
                .as_ref()
                .map(|agent| agent.provider().clone())
        } else {
            None
        };
        let cfg = cfg.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let provider = active.map_or_else(|| candidate_provider(&cfg, &model), Ok);
            let result = match provider {
                Ok(provider) => match tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    Agent::probe_provider(provider),
                )
                .await
                {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => {
                        let failure = Failure::describe(&error);
                        Err((
                            failure.model_state.unwrap_or(ModelState::Failed),
                            SwitchError {
                                summary: failure.test_summary(),
                                details: super::theme::sanitize_terminal(&failure.details),
                            },
                        ))
                    }
                    Err(_) => Err((
                        ModelState::Failed,
                        SwitchError {
                            summary: "No response within 5 seconds".into(),
                            details:
                                "The connection test timed out. Try again or choose another model."
                                    .into(),
                        },
                    )),
                },
                Err(error) => Err((
                    ModelState::Unavailable,
                    SwitchError {
                        summary: "Could not start the test. Check provider settings.".into(),
                        details: error.to_string(),
                    },
                )),
            };
            let _ = tx.send(BackgroundEvent::ModelTested {
                test,
                picker_id,
                model,
                result,
            });
        });
    }

    pub(super) fn finish_model_test(
        &mut self,
        test: u64,
        picker_id: Option<u64>,
        model: String,
        result: Result<(), (ModelState, SwitchError)>,
    ) {
        if self.model_state(&model) != ModelState::Testing(test) {
            return;
        }
        match result {
            Ok(()) => {
                self.remember_ready(model.clone());
                if picker_id.is_none() {
                    self.flash(format!("Ready · {model}"));
                }
            }
            Err((state, error)) => {
                self.model_states.insert(model.clone(), state);
                if picker_id.is_none() {
                    self.feedback = None;
                    self.push_notice(
                        Level::Error,
                        format!("{model} connection test failed: {}", error.summary),
                    );
                } else if let Some(Overlay::Picker(picker)) = self.overlay.as_mut() {
                    if picker.model_id() == picker_id && picker.selected_model() == Some(&model) {
                        picker.show_error(error);
                    }
                }
            }
        }
    }

    pub(super) fn pause_queue_after_failure(&mut self) {
        if !self.queued.is_empty() {
            self.queue_paused = true;
        }
    }
}

fn candidate_provider(
    cfg: &Config,
    id: &str,
) -> anyhow::Result<std::sync::Arc<dyn crate::llm::Provider>> {
    let (nick, model) = id
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("Missing provider"))?;
    let mut settings = cfg.settings_for_nick(nick)?;
    settings.model = model.to_owned();
    settings.tuning = cfg.tuning_for(nick, model);
    Ok(crate::llm::build_provider(&settings)?)
}

/// Pickers and direct commands commit locally through the same path.
pub(super) async fn apply_selection(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    picker_id: Option<u64>,
    chosen: String,
    retry: Option<u64>,
) -> Option<String> {
    if let Some(id) = retry {
        let Some(Overlay::Picker(picker)) = screen.overlay.as_ref() else {
            return None;
        };
        if screen.recovery_task() != Some(id)
            || picker.recovery() != Some(id)
            || picker.model_id() != picker_id
            || picker.selected_model() != Some(&chosen)
        {
            return None;
        }
        screen.transcript.task_receipt(id)?;
    }
    let (provider, model) = if picker_id.is_some() {
        let (provider, model) =
            split_model_choice(&sess.cfg, screen.model_provider.as_deref(), &chosen);
        (provider, Some(model))
    } else {
        (Some(chosen), None)
    };
    match switch_agent(screen, slot, sess, provider, model).await {
        Ok(()) => {
            screen.close_overlay();
            if let Some(id) = retry {
                screen.close_all_overlays();
                screen.focus_input();
                return screen.retry_task(id, true);
            }
            None
        }
        Err(error) => {
            if let Some(Overlay::Picker(picker)) = screen.overlay.as_mut() {
                picker.show_error(SwitchError {
                    summary: "Could not switch. The current model is still active.".into(),
                    details: error.to_string(),
                });
            }
            None
        }
    }
}

pub(super) async fn switch_agent(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    provider: Option<String>,
    model: Option<String>,
) -> anyhow::Result<()> {
    anyhow::ensure!(!screen.busy, "{BUSY_TEXT}");
    let mut slot = slot.lock().await;
    let active = slot.as_mut().expect("an idle session owns its agent");
    let mut agent = active.rebuilt_with(&sess.cfg, provider.as_deref(), model.as_deref())?;
    let desc = agent.provider().describe();
    let model_name = agent.provider().model_hint();
    let model_changed = screen.model_provider.as_deref() != Some(agent.nick())
        || screen.provider_model != model_name;
    if model_changed {
        if let Some(jobs) = &sess.jobs {
            jobs.stop_all();
        }
        screen.previous_model = screen
            .model_provider
            .take()
            .map(|nick| (nick, std::mem::take(&mut screen.provider_model)));
    }
    screen.model_provider = Some(agent.nick().to_string());
    screen.provider_model = model_name;
    screen.provider_endpoint = split_provider_desc(&desc).1;
    screen.provider_desc = desc;
    screen.max_output_tokens = sess
        .cfg
        .tuning_for(agent.nick(), &screen.provider_model)
        .max_tokens;
    screen.reasoning_effort = agent.provider().reasoning_effort().map(str::to_owned);
    std::mem::swap(&mut agent.history, &mut active.history);
    agent.context_stats = std::mem::take(&mut active.context_stats);
    screen.max_rounds = agent.max_rounds();
    screen.max_context = agent.max_context_tokens();
    screen.est_tokens = agent.calibrated_est_tokens();
    if model_changed {
        screen.remember_recent(format!("{}/{}", agent.nick(), screen.provider_model));
        // The status line temporarily replaces the shortened model with its full route.
        screen.flash(format!("{}/{}", agent.nick(), screen.provider_model));
        if let Some(hint) = agent.auth_hint() {
            screen.push_notice(Level::Warn, hint.to_string());
        }
    }
    *active = agent;
    sess.provider = provider;
    sess.model = model;
    Ok(())
}

pub(super) enum EffortChoice<'a> {
    Step(isize),
    Named(&'a str),
}

impl Screen {
    pub(super) fn effort_levels(&self, cfg: &Config) -> Vec<String> {
        cfg.effort_names(&self.active_model_id().unwrap_or_default())
    }

    pub(super) fn effort_label(&self) -> &str {
        self.reasoning_effort.as_deref().unwrap_or("default")
    }

    pub(super) fn open_effort(&mut self, sess: &SessionState) {
        let names = self.effort_levels(&sess.cfg);
        self.overlay = Some(Overlay::Settings(super::settings::SettingsPanel::effort(
            names,
            self.effort_label(),
            sess.config_file.is_some(),
        )));
    }
}

pub(super) async fn set_effort(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    choice: EffortChoice<'_>,
) {
    let names = screen.effort_levels(&sess.cfg);
    let name = match choice {
        EffortChoice::Step(step) => {
            if names.len() == 1 {
                screen.open_effort(sess);
                return;
            }
            let Some(current) = names.iter().position(|v| v == screen.effort_label()) else {
                screen.open_effort(sess);
                return;
            };
            &names[(current as isize + step).rem_euclid(names.len() as isize) as usize]
        }
        EffortChoice::Named(name) if names.iter().any(|level| level == name) => name,
        EffortChoice::Named(_) if screen.loading_levels => {
            screen.open_effort(sess);
            return;
        }
        EffortChoice::Named(_) => {
            screen.push_notice(
                Level::Warn,
                format!("Available reasoning settings · {}", names.join(", ")),
            );
            return;
        }
    };
    set_request_option(screen, slot, sess, RequestOption::Effort(name)).await;
}

impl Screen {
    pub(super) fn output_maximum(&self, sess: &SessionState) -> Option<u32> {
        sess.cfg
            .capabilities
            .get(&self.active_model_id()?)?
            .max_output_tokens
    }
}

pub(super) fn parse_output(arg: &str, limit: Option<u32>) -> Result<u32, String> {
    if arg == "default" {
        return Ok(0);
    }
    let n = arg
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| "Enter a positive token count or use default".to_string())?;
    if let Some(max) = limit.filter(|max| n > *max) {
        return Err(format!("Model output limit is {max} tokens"));
    }
    Ok(n)
}

pub(super) async fn set_output(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    arg: &str,
) {
    let limit = screen.output_maximum(sess);
    if arg.is_empty() {
        let mut panel = super::overlay::Editor::new(super::overlay::Field::Output);
        panel.maximum = limit;
        screen.push_overlay(Overlay::Edit(panel));
        return;
    }
    match parse_output(arg, limit) {
        Ok(n) => apply_output(screen, slot, sess, n).await,
        Err(error) => screen.flash(error),
    }
}

pub(super) async fn apply_output(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    n: u32,
) {
    set_request_option(screen, slot, sess, RequestOption::Output(n)).await;
}

enum RequestOption<'a> {
    Effort(&'a str),
    Output(u32),
}

async fn set_request_option(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    change: RequestOption<'_>,
) {
    if screen.busy {
        screen.flash(BUSY_TEXT);
        return;
    }
    let Some(route) = screen.active_model_id() else {
        return;
    };
    let old = sess.cfg.models.get(&route).cloned();
    let row = sess.cfg.models.entry(route.clone()).or_default();
    let choice = match change {
        RequestOption::Effort(name) => {
            row.reasoning_effort = Some(name.to_owned());
            Choice::Effort(&route, name)
        }
        RequestOption::Output(n) => {
            row.max_output_tokens = Some(n);
            Choice::Output(&route, n)
        }
    };
    let provider = screen.model_provider.clone();
    let model = Some(screen.provider_model.clone());
    if let Err(error) = switch_agent(screen, slot, sess, provider, model).await {
        if let Some(old) = old {
            sess.cfg.models.insert(route, old);
        } else {
            sess.cfg.models.remove(&route);
        }
        screen.push_notice(
            Level::Error,
            format!("Could not change request settings · {error}"),
        );
        return;
    }
    if let Some(path) = &sess.config_file {
        if let Err(error) = model_settings::save(&model_settings::active_path(path), choice) {
            screen.push_notice(
                Level::Warn,
                format!("Applied for this session only · {error}"),
            );
            return;
        }
    }
    screen.flash(format!(
        "Reasoning · {}   Output · {}",
        screen.effort_label(),
        screen.output_label()
    ));
}

/// `/model <nick/model>` picks provider AND model in one step; a bare name (or
/// number) stays on the current provider.
pub(super) fn split_model_choice(
    cfg: &crate::config::Config,
    current: Option<&str>,
    arg: &str,
) -> (Option<String>, String) {
    match arg.split_once('/') {
        Some((nick, model)) if cfg.providers.contains_key(nick) => {
            (Some(nick.to_string()), model.to_string())
        }
        _ => (current.map(str::to_string), arg.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        split_model_choice, split_provider_desc, switch_agent, BackgroundEvent, ModelState,
        SwitchError,
    };
    use crate::agent::tui::tests::{stub_agent, test_screen};
    use crate::agent::tui::SessionState;
    use tokio::sync::Mutex;

    #[tokio::test]
    async fn native_settings_are_independent_persisted_and_scoped_to_the_route() {
        use super::{set_effort, set_output, EffortChoice::Named};
        use crate::agent::tui::tests::frame_rows;
        use ratatui::{backend::TestBackend, Terminal};

        let file = crate::agent::tests::scratch().join("native-options.toml");
        let source = r#"provider = "gateway"
[providers.gateway]
type = "openai"
model = "remote/auto/m" # keep this
no_auth = true
[providers.other]
type = "openai"
model = "remote/auto/m"
no_auth = true
"#;
        std::fs::write(&file, source).unwrap();
        let mut sess = SessionState {
            cfg: toml::from_str(source).unwrap(),
            provider: None,
            model: None,
            session_name: "test".into(),
            config_file: Some(file.clone()),
            jobs: None,
        };
        let slot = Mutex::new(Some(stub_agent()));
        let mut screen = test_screen();
        switch_agent(&mut screen, &slot, &mut sess, None, None)
            .await
            .unwrap();
        set_effort(&mut screen, &slot, &mut sess, Named("high")).await;
        assert_eq!(screen.reasoning_effort, None);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), source);
        sess.cfg.record_model_info("gateway",crate::llm::ModelInfo::parse_list(&serde_json::json!({
            "data":[{"id":"remote/auto/m","reasoning_levels":["none","low","high","max"],"max_output_tokens":16000}]
        })));
        screen.open_effort(&sess);
        let mut term = Terminal::new(TestBackend::new(100, 28)).unwrap();
        term.draw(|f| screen.draw(f)).unwrap();
        let text = frame_rows(&term).join("\n");
        for level in ["Provider default", "none", "low", "high", "max"] {
            assert!(text.contains(level), "{text}");
        }
        screen.close_overlay();
        set_output(&mut screen, &slot, &mut sess, "12000").await;
        assert_eq!(screen.reasoning_effort, None);
        set_effort(&mut screen, &slot, &mut sess, Named("max")).await;
        set_output(&mut screen, &slot, &mut sess, "16001").await;
        set_effort(&mut screen, &slot, &mut sess, Named("deep")).await;
        assert_eq!(screen.max_output_tokens, Some(12000));
        assert_eq!(
            slot.lock()
                .await
                .as_ref()
                .unwrap()
                .provider()
                .reasoning_effort(),
            Some("max")
        );
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("# keep this"));
        sess.cfg = toml::from_str(&saved).unwrap();
        switch_agent(&mut screen, &slot, &mut sess, Some("other".into()), None)
            .await
            .unwrap();
        assert_eq!(screen.reasoning_effort, None);
        assert_eq!(screen.max_output_tokens, None);
        switch_agent(&mut screen, &slot, &mut sess, None, None)
            .await
            .unwrap();
        assert_eq!(screen.effort_label(), "max");
        assert_eq!(screen.max_output_tokens, Some(12000));
        set_output(&mut screen, &slot, &mut sess, "default").await;
        assert_eq!(screen.effort_label(), "max");
        assert_eq!(screen.max_output_tokens, None);
        set_effort(&mut screen, &slot, &mut sess, Named("default")).await;
        assert_eq!(screen.reasoning_effort, None);
        let cfg: crate::config::Config =
            toml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            cfg.tuning_for("gateway", "remote/auto/m"),
            crate::llm::Tuning::default()
        );
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn saving_a_default_and_a_backup_does_not_switch_the_live_model() {
        let root = crate::agent::tests::scratch().join("model-settings");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("config.toml");
        let source = "provider = 'gateway'\n[providers.gateway]\ntype='openai'\nno_auth=true\nmodel='old' # retain this\n";
        std::fs::write(&file, source).unwrap();
        let mut sess = SessionState {
            cfg: toml::from_str(source).unwrap(),
            provider: None,
            model: None,
            session_name: "test".into(),
            config_file: Some(file.clone()),
            jobs: None,
        };
        let mut screen = test_screen();
        screen.model_provider = Some("gateway".into());
        screen.provider_model = "old".into();
        let id = "gateway/remote-magpie/auto/deepseek-v4.1-flash";
        assert!(screen.save_model_setting(&mut sess, "auto", "on").is_err());
        assert!(screen
            .save_model_setting(&mut sess, "default", "missing/x")
            .is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), source);
        screen.save_model_setting(&mut sess, "default", id).unwrap();
        screen
            .save_model_setting(&mut sess, "backup", "gateway/spare")
            .unwrap();
        screen.save_model_setting(&mut sess, "auto", "on").unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        let parsed: crate::config::Config = toml::from_str(&saved).unwrap();
        assert!(saved.contains("# retain this"));
        assert_eq!(super::configured_default(&parsed).as_deref(), Some(id));
        assert_eq!(parsed.agent.fallback.as_deref(), Some("gateway/spare"));
        assert!(parsed.agent.auto_fallback);
        assert_eq!(screen.provider_model, "old");
        assert_eq!(sess.model.as_deref(), Some("old"));
        screen
            .save_model_setting(&mut sess, "delegate", "gateway/auto/worker")
            .unwrap();
        assert_eq!(
            sess.cfg.agent.delegate_model.as_deref(),
            Some("gateway/auto/worker")
        );
        assert!(screen
            .save_model_setting(&mut sess, "delegate", "gateway/other unknown")
            .is_err());
        screen
            .save_model_setting(&mut sess, "delegate", "off")
            .unwrap();
        assert!(sess.cfg.agent.delegate_model.is_none());
        screen
            .save_model_setting(&mut sess, "backup", "off")
            .unwrap();
        assert!(!sess.cfg.agent.auto_fallback);
        assert!(sess.cfg.agent.fallback.is_none());
        screen.load_recent(&sess);
        screen.remember_ready(id.into());
        screen.remember_ready("gateway/spare".into());
        screen.remember_ready(id.into());
        let mut next = test_screen();
        next.load_recent(&sess);
        assert_eq!(next.recent_models, [id, "gateway/spare"]);
        assert_eq!(next.model_state(id), ModelState::Unchecked);
        std::fs::remove_file(next.recent_file.unwrap()).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn candidate_test_sends_only_a_ping_and_keeps_the_active_agent() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut length = 0;
            loop {
                let mut line = String::new();
                if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
            }
            let mut request = vec![0; length];
            socket.read_exact(&mut request).await.unwrap();
            let body = r#"{"choices":[{"message":{"role":"assistant","content":"pong"}}]}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            serde_json::from_slice::<serde_json::Value>(&request).unwrap()
        });
        let cfg = toml::from_str(&format!(
            "[providers.backup]\ntype = 'openai'\nbase_url = 'http://{address}'\nno_auth = true"
        ))
        .unwrap();
        let mut screen = test_screen();
        screen.model_provider = Some("primary".into());
        screen.provider_model = "original".into();
        let mut agent = stub_agent();
        agent
            .history
            .push(crate::llm::Message::user("private conversation"));
        let slot = Mutex::new(Some(agent));
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let candidate = "backup/route/another";
        screen
            .test_model(candidate.into(), &slot, &cfg, &sender)
            .await;
        assert!(matches!(
            screen.model_state(candidate),
            ModelState::Testing(_)
        ));
        screen
            .test_model(candidate.into(), &slot, &cfg, &sender)
            .await;
        let Some(BackgroundEvent::ModelTested {
            test,
            picker_id,
            model,
            result,
        }) = receiver.recv().await
        else {
            panic!("expected a connection test")
        };
        assert!(result.is_ok(), "{result:?}");
        screen.finish_model_test(test, picker_id, model, result);
        let request = server.await.unwrap();
        assert_eq!(request["model"], "route/another");
        assert_eq!(
            request["messages"],
            serde_json::json!([{"role": "user", "content": "ping"}])
        );
        assert!(request.get("tools").is_none());
        assert_eq!(screen.model_state(candidate), ModelState::Ready);
        assert_eq!(screen.recent_models, [candidate]);
        assert_eq!(
            screen.active_model_id().as_deref(),
            Some("primary/original")
        );
        assert_eq!(slot.lock().await.as_ref().unwrap().history.msgs.len(), 1);
        assert_eq!(screen.model_event_id, 1);
    }

    #[test]
    fn older_test_cannot_overwrite_a_real_reply() {
        let mut screen = test_screen();
        screen.model_provider = Some("provider".into());
        let id = screen.active_model_id().unwrap();
        screen
            .model_states
            .insert(id.clone(), ModelState::Testing(2));
        screen.remember_model_success();
        screen.finish_model_test(
            2,
            None,
            id.clone(),
            Err((
                ModelState::Failed,
                SwitchError {
                    summary: "late failure".into(),
                    details: String::new(),
                },
            )),
        );
        assert_eq!(screen.model_state(&id), ModelState::Ready);
        assert!(screen.transcript.is_empty());
    }

    #[test]
    fn provider_desc_splits_into_model_and_endpoint() {
        // the shape every wire now emits
        assert_eq!(
            split_provider_desc("openai-compatible deepseek-chat (https://api.deepseek.com/v1)"),
            (
                "deepseek-chat".into(),
                Some("https://api.deepseek.com/v1".into())
            )
        );
        assert_eq!(
            split_provider_desc("anthropic claude-sonnet-4-5 (https://api.anthropic.com)"),
            (
                "claude-sonnet-4-5".into(),
                Some("https://api.anthropic.com".into())
            )
        );
        // a retry suffix must not be mistaken for the endpoint, and the model
        // must not pick up the " (retry×3)" tail
        assert_eq!(
            split_provider_desc("openai-compatible kimi-k3 (https://example.test/v1) (retry×3)"),
            ("kimi-k3".into(), Some("https://example.test/v1".into()))
        );
        // no endpoint at all: nothing looks like a URL, so the whole
        // description is the only fact there is
        assert_eq!(
            split_provider_desc("mock scripted"),
            ("mock scripted".into(), None)
        );
    }

    #[test]
    fn model_choices_split_provider_and_model() {
        let mut cfg = crate::config::Config::default();
        cfg.providers.insert(
            "deepseek".into(),
            crate::config::ProviderEntry {
                vision: None,
                r#type: "openai".into(),
                model: Some("deepseek-chat".into()),
                base_url: None,
                api_key_env: None,
                models: None,
                no_auth: None,
            },
        );
        assert_eq!(
            split_model_choice(&cfg, Some("other"), "deepseek/deepseek-reasoner"),
            (
                Some("deepseek".to_string()),
                "deepseek-reasoner".to_string()
            )
        );
        assert_eq!(
            split_model_choice(&cfg, Some("deepseek"), "gpt-5"),
            (Some("deepseek".to_string()), "gpt-5".to_string())
        );
    }

    #[tokio::test]
    async fn model_switch_commits_locally_and_retains_the_conversation() {
        let mut screen = test_screen();
        screen.model_provider = Some("gateway".into());
        screen.provider_model = "before".into();
        let mut agent = stub_agent();
        agent.history.push(crate::llm::Message::user("keep this"));
        let slot = Mutex::new(Some(agent));
        let mut sess = SessionState {
            cfg: toml::from_str("[providers.gateway]\ntype = 'openai'\nbase_url = 'http://127.0.0.1:1'\nno_auth = true\nmodel = 'before'\nvision = false").unwrap(),
            provider: Some("gateway".into()),
            model: Some("before".into()),
            session_name: "session".into(),
            config_file: None,
            jobs: None,
        };
        switch_agent(
            &mut screen,
            &slot,
            &mut sess,
            Some("gateway".into()),
            Some("after".into()),
        )
        .await
        .unwrap();
        let agent = slot.lock().await;
        let agent = agent.as_ref().unwrap();
        assert_eq!(agent.provider().model_hint(), "after");
        assert_eq!(agent.vision, Some(false));
        assert_eq!(agent.history.msgs[0].text(), "keep this");
        assert_eq!(screen.previous_model.unwrap().1, "before");
    }
}
