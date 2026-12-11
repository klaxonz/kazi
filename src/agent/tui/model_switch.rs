use std::sync::Arc;

use super::commands::BUSY_TEXT;
use super::overlay::{Overlay, Picker};
use super::runtime::BackgroundEvent;
use super::transcript::Level;
use super::{Agent, ApprovalAsk, Screen, SessionAllows, SessionState, TuiApprover};
use crate::tools::Approver;

#[derive(Clone, Copy)]
pub(super) enum SwitchKind {
    Rebuild,
    Model { picker_id: Option<u64> },
}

impl SwitchKind {
    fn picker_id(self) -> Option<u64> {
        match self {
            Self::Rebuild => None,
            Self::Model { picker_id } => picker_id,
        }
    }

    fn verifies_model(self) -> bool {
        matches!(self, Self::Model { .. })
    }
}

pub(super) struct PendingSwitch {
    id: u64,
    kind: SwitchKind,
    pub(super) handle: tokio::task::JoinHandle<()>,
}

pub(super) struct SwitchedAgent {
    agent: Box<Agent>,
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct SwitchError {
    pub(super) summary: String,
    pub(super) details: String,
}

impl SwitchError {
    pub(super) fn rejected(previous: &str, error: &crate::agent::AgentError) -> Self {
        use crate::agent::AgentError::Provider;
        use crate::llm::LlmError;

        let details = error.to_string();
        let reason = if details.contains("ENTITLEMENT_ERROR") {
            if details.contains("ClinePass") {
                "ClinePass requires an upstream plan for this model."
            } else {
                "The upstream provider requires a plan that includes this model."
            }
        } else {
            match error {
                Provider(LlmError::Auth(_)) => "The provider denied access to this model.",
                Provider(LlmError::Api { status: 404, .. }) => {
                    "The provider could not find this model."
                }
                Provider(LlmError::RateLimited { .. }) => "The provider is rate-limiting requests.",
                Provider(LlmError::Network(_)) => {
                    "Could not reach the provider to validate this model."
                }
                _ => "The provider could not validate this model.",
            }
        };
        Self {
            summary: format!("{reason} Still using {previous}."),
            details,
        }
    }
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

    pub(super) fn model_picker_mut(&mut self, id: u64) -> Option<&mut Picker> {
        match self.overlay.as_mut() {
            Some(Overlay::Picker(p)) if p.model_id() == Some(id) => Some(p),
            _ => None,
        }
    }

    pub(super) fn abort_switch(&mut self) {
        if let Some(switch) = self.switching.take() {
            switch.handle.abort();
            self.busy = false;
            self.started.set(None);
        }
    }
}

/// Apply a completed picker choice. Model rows are `nick/model`, so one
/// selection can switch provider AND model together.
#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_selection(
    screen: &mut Screen,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &SessionState,
    ask_tx: &tokio::sync::mpsc::UnboundedSender<ApprovalAsk>,
    session_allows: &SessionAllows,
    permission: &crate::tools::Permission,
    bg_tx: &tokio::sync::mpsc::UnboundedSender<BackgroundEvent>,
    picker_id: Option<u64>,
    chosen: String,
) {
    let (provider, model, kind) = if picker_id.is_some() {
        let current = screen
            .model_provider
            .as_deref()
            .or(sess.provider.as_deref());
        let (provider, model) = split_model_choice(&sess.cfg, current, &chosen);
        (provider, Some(model), SwitchKind::Model { picker_id })
    } else {
        screen.close_overlay();
        (Some(chosen), None, SwitchKind::Rebuild)
    };
    start_switch(
        screen,
        slot,
        sess,
        ask_tx,
        session_allows,
        permission,
        provider,
        model,
        kind,
        bg_tx,
    )
    .await;
}

/// Build and validate a candidate in the background while the current agent
/// keeps its slot and conversation. Only the event loop commits the switch.
#[allow(clippy::too_many_arguments)]
pub(super) async fn start_switch(
    screen: &mut Screen,
    slot: &Arc<tokio::sync::Mutex<Option<Agent>>>,
    sess: &SessionState,
    ask_tx: &tokio::sync::mpsc::UnboundedSender<ApprovalAsk>,
    session_allows: &SessionAllows,
    permission: &crate::tools::Permission,
    provider: Option<String>,
    model: Option<String>,
    kind: SwitchKind,
    bg_tx: &tokio::sync::mpsc::UnboundedSender<BackgroundEvent>,
) {
    if screen.busy || slot.lock().await.is_none() {
        screen.show_text(BUSY_TEXT);
        return;
    }
    if let Some(id) = kind.picker_id() {
        let Some(picker) = screen.model_picker_mut(id) else {
            return;
        };
        picker.begin_validation();
    } else {
        let label = match (&provider, &model) {
            (Some(p), Some(m)) => format!("{p} / {m}"),
            (Some(p), None) => p.clone(),
            (None, Some(m)) => m.clone(),
            (None, None) => "the current provider".to_string(),
        };
        screen.push_notice(Level::Info, format!("switching -> {label} …"));
    }
    screen.busy = true;
    screen.started.set(Some(std::time::Instant::now()));
    let id = screen.next_model_event_id();
    let previous = kind.verifies_model().then(|| {
        screen
            .active_model_id()
            .unwrap_or_else(|| screen.provider_model.clone())
    });

    let cfg = sess.cfg.clone();
    let approver: Arc<dyn Approver> = Arc::new(TuiApprover::with_allows(
        ask_tx.clone(),
        session_allows.clone(),
    ));
    let mode = permission.get();
    let tx = bg_tx.clone();
    let slot = slot.clone();
    let handle = tokio::spawn(async move {
        let rebuilt = {
            let slot = slot.lock().await;
            let active = slot
                .as_ref()
                .expect("the active agent stays available during a switch");
            active
                .rebuilt_with(&cfg, provider.as_deref(), model.as_deref(), approver, mode)
                .await
        };
        let result = match rebuilt {
            Ok(mut agent) => {
                agent.set_preset(cfg.active_preset().0);
                let validation = if let Some(previous) = &previous {
                    agent
                        .probe()
                        .await
                        .map_err(|e| SwitchError::rejected(previous, &e))
                } else {
                    Ok(())
                };
                validation.map(|()| SwitchedAgent {
                    agent: Box::new(agent),
                    provider,
                    model,
                })
            }
            Err(e) => Err(SwitchError {
                summary: previous.map_or_else(
                    || "switch failed".into(),
                    |previous| format!("Could not prepare this model. Still using {previous}."),
                ),
                details: e.to_string(),
            }),
        };
        let _ = tx.send(BackgroundEvent::SwitchFinished { id, result });
    });
    screen.switching = Some(PendingSwitch { id, kind, handle });
}

pub(super) async fn finish_switch(
    screen: &mut Screen,
    slot: &tokio::sync::Mutex<Option<Agent>>,
    sess: &mut SessionState,
    id: u64,
    result: Result<SwitchedAgent, SwitchError>,
) -> bool {
    let Some(pending) = screen.switching.as_ref().filter(|pending| pending.id == id) else {
        return false;
    };
    let kind = pending.kind;
    screen.switching = None;
    screen.busy = false;
    screen.started.set(None);
    match result {
        Ok(SwitchedAgent {
            mut agent,
            provider,
            model,
        }) => {
            let desc = agent.provider().describe();
            screen.preset = agent.preset().to_string();
            screen.model_provider = Some(agent.nick().to_string());
            screen.provider_model = agent.provider().model_hint();
            screen.provider_endpoint = split_provider_desc(&desc).1;
            screen.provider_desc = desc.clone();
            let mut slot = slot.lock().await;
            let active = slot
                .take()
                .expect("the active agent stays available during a switch");
            agent.history = active.history;
            agent.ctx.permission = active.ctx.permission.clone();
            *slot = Some(*agent);
            sess.provider = provider;
            sess.model = model;
            if kind.verifies_model() {
                screen.remember_model_success();
            }
            if kind
                .picker_id()
                .is_some_and(|id| screen.model_picker_mut(id).is_some())
            {
                screen.close_overlay();
            }
            screen.push_notice(Level::Success, format!("switched -> {desc}"));
        }
        Err(error) => {
            if let Some(id) = kind.picker_id() {
                if let Some(picker) = screen.model_picker_mut(id) {
                    picker.fail_validation(error);
                }
            } else if kind.verifies_model() {
                screen.push_notice(
                    Level::Error,
                    format!("{}\n{}", error.summary, error.details),
                );
            } else {
                screen.push_notice(Level::Error, format!("switch failed: {}", error.details));
            }
        }
    }
    true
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
        finish_switch, split_model_choice, split_provider_desc, PendingSwitch, SwitchError,
        SwitchKind,
    };
    use crate::agent::tui::overlay::{Overlay, Picker};
    use crate::agent::tui::tests::{frame_rows, screen_text, stub_agent, test_screen};
    use crate::agent::tui::SessionState;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;
    use ratatui::Terminal;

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
    async fn model_picker_keeps_filter_and_agent_after_entitlement_failure() {
        let mut screen = test_screen();
        let active_id = "magpie/auto/deepseek-v4.1-flash";
        let attempted_id = "magpie/remote-magpie/auto/deepseek-v4.1-flash-1017";
        let mut picker = Picker::models(1, vec![attempted_id.into()], Some(active_id), &[]);
        picker.paste_filter("1017");
        picker.begin_validation();
        screen.overlay = Some(Overlay::Picker(picker));
        screen.busy = true;
        screen.switching = Some(PendingSwitch {
            id: 2,
            kind: SwitchKind::Model { picker_id: Some(1) },
            handle: tokio::spawn(async {}),
        });
        let mut active = stub_agent();
        active
            .history
            .push(crate::llm::Message::user("existing conversation"));
        let slot = tokio::sync::Mutex::new(Some(active));
        let mut sess = SessionState {
            cfg: crate::config::Config::default(),
            provider: Some("magpie".into()),
            model: Some("auto/deepseek-v4.1-flash".into()),
            session_name: "sess".into(),
            config_file: None,
            jobs: None,
        };
        let error = crate::llm::LlmError::http(
            403,
            r#"{"error":{"message":"Remote magpie: ClinePass: model plan required (ENTITLEMENT_ERROR)"}}"#,
        );
        let failure = SwitchError::rejected(active_id, &error.into());
        assert!(!finish_switch(&mut screen, &slot, &mut sess, 0, Err(failure.clone())).await);
        assert!(screen.model_picker_mut(1).unwrap().checking());
        assert!(finish_switch(&mut screen, &slot, &mut sess, 2, Err(failure)).await);
        assert_eq!(slot.lock().await.as_ref().unwrap().history.msgs_len(), 1);
        assert_eq!(sess.model.as_deref(), Some("auto/deepseek-v4.1-flash"));
        assert_eq!(
            screen.model_picker_mut(1).unwrap().activate().as_deref(),
            Some(attempted_id)
        );

        let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|f| screen.draw(f)).unwrap();
        let collapsed = frame_rows(&term).join("\n");
        assert!(collapsed.contains("filter: 1017"), "{collapsed}");
        assert!(
            collapsed.contains("ClinePass requires an upstream plan"),
            "{collapsed}"
        );
        assert!(collapsed.contains(active_id), "{collapsed}");
        assert!(!collapsed.contains("ENTITLEMENT_ERROR"), "{collapsed}");
        assert!(!screen_text(&screen).contains("ClinePass"));

        let feedback = screen.overlay_hit.get().unwrap().feedback.unwrap();
        assert!(screen.overlay_click(Position::new(feedback.x, feedback.y)));
        term.draw(|f| screen.draw(f)).unwrap();
        let expanded = frame_rows(&term).join("\n");
        assert!(expanded.contains("ENTITLEMENT_ERROR"), "{expanded}");
    }
}
