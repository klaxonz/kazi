use tokio::sync::Mutex;

use super::commands::BUSY_TEXT;
use super::overlay::Overlay;
use super::transcript::Level;
use super::{Agent, Screen, SessionState};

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

    pub(super) fn remember_model_success(&mut self) {
        const RECENT_LIMIT: usize = 6;
        if let Some(id) = self.active_model_id() {
            if self.recent_models.first() != Some(&id) {
                self.recent_models.retain(|recent| recent != &id);
                self.recent_models.insert(0, id);
                self.recent_models.truncate(RECENT_LIMIT);
            }
        }
    }

    pub(super) fn pause_queue_after_model_failure(&mut self) {
        let model = self
            .active_model_id()
            .unwrap_or_else(|| self.provider_model.clone());
        let back = if self.previous_model.is_some() {
            " · /model back to switch back"
        } else {
            ""
        };
        self.push_notice(
            Level::Warn,
            format!("First request on {model} failed · /retry resends the prompt{back}"),
        );
        if !self.queued.is_empty() {
            self.queue_paused = true;
            self.push_notice(
                Level::Info,
                "Follow-ups paused · /queue resume sends them on the active model",
            );
        }
    }
}

/// Pickers and direct commands commit locally through the same path.
pub(super) async fn apply_selection(
    screen: &mut Screen,
    slot: &Mutex<Option<Agent>>,
    sess: &mut SessionState,
    picker_id: Option<u64>,
    chosen: String,
) {
    let (provider, model) = if picker_id.is_some() {
        let (provider, model) =
            split_model_choice(&sess.cfg, screen.model_provider.as_deref(), &chosen);
        (provider, Some(model))
    } else {
        (Some(chosen), None)
    };
    match switch_agent(screen, slot, sess, provider, model).await {
        Ok(()) => screen.close_overlay(),
        Err(error) => {
            if let Some(Overlay::Picker(picker)) = screen.overlay.as_mut() {
                picker.show_error(SwitchError {
                    summary: "Could not switch. The current model is still active.".into(),
                    details: error.to_string(),
                });
            }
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
        screen.model_trial = true;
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
            format!("Model → {}/{}", agent.nick(), screen.provider_model),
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
    use super::{split_model_choice, split_provider_desc, switch_agent};
    use crate::agent::tui::tests::{stub_agent, test_screen};
    use crate::agent::tui::SessionState;
    use tokio::sync::Mutex;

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
            cfg: toml::from_str("[providers.gateway]\ntype = 'openai'\nbase_url = 'http://127.0.0.1:1'\nno_auth = true\nmodel = 'before'").unwrap(),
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
        assert_eq!(agent.history.msgs[0].text(), "keep this");
        assert_eq!(screen.previous_model.unwrap().1, "before");
    }
}
