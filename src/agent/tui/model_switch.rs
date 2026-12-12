use tokio::sync::{mpsc::UnboundedSender, Mutex};

use super::commands::BUSY_TEXT;
use super::failure::Failure;
use super::overlay::{Overlay, Picker};
use super::runtime::BackgroundEvent;
use super::transcript::Level;
use super::{Agent, Screen, SessionState};
use crate::config::Config;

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
        const RECENT_LIMIT: usize = 6;
        self.model_states.insert(id.clone(), ModelState::Ready);
        if self.recent_models.first() != Some(&id) {
            self.recent_models.retain(|recent| recent != &id);
            self.recent_models.insert(0, id);
            self.recent_models.truncate(RECENT_LIMIT);
        }
    }

    pub(super) fn recovery_task(&self) -> Option<u64> {
        let receipt = self.transcript.last_task_receipt()?;
        let failure = receipt.status.failure()?;
        (!self.busy
            && receipt.id == self.current_task
            && !receipt.review_before_retry()
            && failure.can_switch())
        .then_some(receipt.id)
    }

    pub(super) fn model_picker(&self, id: u64, cfg: &Config, rows: Vec<String>) -> Picker {
        let current = self.active_model_id();
        let fallback = cfg.agent.fallback.as_deref().map(str::trim).filter(|id| {
            id.split_once('/').is_some_and(|(nick, model)| {
                cfg.providers.contains_key(nick) && !model.trim().is_empty()
            })
        });
        let mut recent = self.recent_models.clone();
        if let Some(fallback) = fallback {
            recent.retain(|model| model != fallback);
            recent.insert(0, fallback.to_owned());
        }
        let mut picker = Picker::models(id, rows, current.as_deref(), &recent);
        let recovery = self.recovery_task();
        let suggestion = recovery.and_then(|_| {
            recent.iter().find(|model| {
                Some(model.as_str()) != current.as_deref()
                    && matches!(
                        self.model_state(model),
                        ModelState::Ready | ModelState::Unchecked
                    )
            })
        });
        picker.configure_models(fallback, recovery, suggestion.map(String::as_str));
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
            self.push_notice(Level::Info, format!("Testing {model}…"));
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
                    self.push_notice(
                        Level::Success,
                        format!("{model} responded to the connection test"),
                    );
                }
            }
            Err((state, error)) => {
                self.model_states.insert(model.clone(), state);
                if picker_id.is_none() {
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
            self.push_notice(
                Level::Info,
                "Follow-ups paused · /queue resume sends them on the active model",
            );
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
    let task = if let Some(id) = retry {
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
        Some(screen.transcript.task_receipt(id)?.goal.clone())
    } else {
        None
    };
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
            if task.is_some() {
                screen.overlay = None;
                screen.overlay_parents.clear();
                screen.focus_input();
            }
            task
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
    if provider.as_deref() == Some(active.nick())
        && model.as_deref() == Some(&screen.provider_model)
        && active.preset() == sess.cfg.active_preset().0
    {
        return Ok(());
    }
    let mut agent = active.rebuilt_with(&sess.cfg, provider.as_deref(), model.as_deref())?;
    let desc = agent.provider().describe();
    let model_name = agent.provider().model_hint();
    let model_changed = screen.model_provider.as_deref() != Some(agent.nick())
        || screen.provider_model != model_name;
    if model_changed {
        screen.previous_model = screen
            .model_provider
            .take()
            .map(|nick| (nick, std::mem::take(&mut screen.provider_model)));
    }
    screen.model_provider = Some(agent.nick().to_string());
    screen.provider_model = model_name;
    screen.provider_endpoint = split_provider_desc(&desc).1;
    screen.provider_desc = desc;
    screen.preset = agent.preset().to_string();
    screen.reasoning_effort = agent.provider().reasoning_effort().map(str::to_owned);
    std::mem::swap(&mut agent.history, &mut active.history);
    screen.max_rounds = agent.max_rounds();
    screen.max_context = agent.max_context_tokens();
    screen.est_tokens = agent.calibrated_est_tokens();
    if model_changed {
        screen.push_notice(
            Level::Success,
            format!("Switched to {}/{}", agent.nick(), screen.provider_model),
        );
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

pub(super) async fn set_effort(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    choice: EffortChoice<'_>,
) {
    let names = sess.cfg.preset_names();
    let name: &str = match choice {
        EffortChoice::Step(step) => {
            let current = names
                .iter()
                .position(|name| name == &screen.preset)
                .expect("the active preset is available");
            let next = (current as isize + step).rem_euclid(names.len() as isize);
            &names[next as usize]
        }
        EffortChoice::Named(name) if names.iter().any(|preset| preset == name) => name,
        EffortChoice::Named(_) => {
            screen.show_text(format!("usage: /effort [{}]", names.join("|")));
            return;
        }
    };
    let old = sess.cfg.agent.preset.replace(name.to_owned());
    let provider = sess.provider.clone();
    let model = sess.model.clone();
    if let Err(error) = switch_agent(screen, slot, sess, provider, model).await {
        sess.cfg.agent.preset = old;
        screen.push_notice(Level::Error, format!("Could not set effort: {error}"));
        return;
    }
    if let Some(path) = &sess.config_file {
        if let Err(error) = crate::config::set_table_setting(
            path,
            "[agent]",
            "preset",
            &toml::Value::String(name.to_owned()).to_string(),
        ) {
            screen.push_notice(Level::Warn, format!("Could not save effort: {error}"));
        }
    }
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
