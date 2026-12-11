use crate::agent::Agent;
use crate::config::Config;

use super::commands::usage_for;

/// `/auth` — where the key for the active provider comes from, and the exact
/// command that fixes a missing one. Read-only: values are never printed.
pub fn auth_report(agent: &Agent, cfg: &Config) -> String {
    let nick = agent.nick();
    let mut out = format!("auth — provider `{nick}`\n");
    if !cfg.needs_auth(nick) {
        out.push_str("  local/keyless endpoint — no API key needed\n");
        if let Some(entry) = cfg.providers.get(nick) {
            if let Some(url) = &entry.base_url {
                out.push_str(&format!("  endpoint: {url}\n"));
            }
        }
        return out;
    }
    match cfg.key_sources(nick) {
        Ok((env_name, env_ok, stored)) => {
            out.push_str(&format!(
                "  env {env_name}: {}\n",
                if env_ok {
                    "set ✓ (wins over a stored key)"
                } else {
                    "not set"
                }
            ));
            out.push_str(&format!(
                "  stored (kazi auth): {}\n",
                if stored { "yes ✓" } else { "no" }
            ));
            if env_ok || stored {
                out.push_str("  nothing to do — a key is available\n");
            } else {
                out.push_str(&format!(
                    "  fix:   kazi auth set {nick}\n  or:    export {env_name}=...\n  then reconnect this session: /provider {nick}\n"
                ));
            }
            if let Ok(path) = crate::auth::auth_path() {
                out.push_str(&format!("  store: {}", path.display()));
            }
        }
        Err(e) => out.push_str(&format!("  {e}\n")),
    }
    out
}

/// Merge candidate rows for every configured provider into `nick/model` rows,
/// current provider first, the current pick hoisted. `live` carries
/// per-provider live model lists (empty slice = static candidates only).
fn merge_choice_rows(
    cfg: &Config,
    current_nick: Option<&str>,
    current_model: Option<&str>,
    live: &[(String, Vec<String>)],
) -> Vec<String> {
    let nicks = cfg.nicks();

    // current provider first, then the rest in config order
    let mut ordered: Vec<String> = Vec::new();
    if let Some(cur) = current_nick.filter(|c| nicks.iter().any(|n| n == c)) {
        ordered.push(cur.to_string());
    }
    ordered.extend(
        nicks
            .iter()
            .filter(|n| Some(n.as_str()) != current_nick)
            .cloned(),
    );

    let mut out: Vec<String> = Vec::new();
    for nick in ordered {
        let kind = cfg
            .kind_of_nick(&nick)
            .unwrap_or(crate::llm::ProviderKind::OpenAiCompat);
        let provider_model = cfg.providers.get(&nick).and_then(|e| e.model.clone());
        let active = if Some(nick.as_str()) == current_nick {
            current_model.map(str::to_string).or(provider_model.clone())
        } else {
            provider_model.clone()
        };
        let live_models = live
            .iter()
            .find(|(n, _)| n == &nick)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        for m in crate::llm::merge_catalog(
            &cfg.configured_models(&nick),
            &live_models,
            kind,
            active.as_deref(),
        ) {
            let row = format!("{nick}/{m}");
            if !out.contains(&row) {
                out.push(row);
            }
        }
    }
    // hoist the exact current pick to the top of the list
    if let (Some(n), Some(m)) = (current_nick, current_model) {
        let cur = format!("{n}/{m}");
        if let Some(i) = out.iter().position(|r| r == &cur) {
            out.remove(i);
            out.insert(0, cur);
        }
    }
    out
}

/// The INSTANT candidate list: config `models` + built-in fallback only, no
/// network. This is what a picker opens with — waiting for `/models` before
/// drawing the list is what made `/model` feel like a hang.
pub fn model_choices_static(
    cfg: &Config,
    current_nick: Option<&str>,
    current_model: Option<&str>,
) -> Vec<String> {
    merge_choice_rows(cfg, current_nick, current_model, &[])
}

/// The same list with live `/models` results merged in: every configured
/// provider is probed in parallel with a short cap, so this costs at most one
/// cap's worth of latency and never blocks on a dead endpoint.
pub async fn all_model_choices(
    cfg: &Config,
    current_nick: Option<&str>,
    current_model: Option<&str>,
) -> Vec<String> {
    const LIVE_CAP_MS: u64 = 1_200;
    let fetches = cfg.nicks().into_iter().map(|nick| {
        let cfg = cfg.clone();
        async move {
            let live = match cfg
                .settings_for_nick(&nick)
                .ok()
                .and_then(|s| crate::llm::build_provider(&s).ok())
            {
                Some(p) => {
                    match tokio::time::timeout(
                        std::time::Duration::from_millis(LIVE_CAP_MS),
                        p.list_models(),
                    )
                    .await
                    {
                        Ok(Ok(m)) => m,
                        _ => Vec::new(),
                    }
                }
                None => Vec::new(),
            };
            (nick, live)
        }
    });
    let live: Vec<(String, Vec<String>)> = futures::future::join_all(fetches).await;
    merge_choice_rows(cfg, current_nick, current_model, &live)
}

/// Full candidate set for the picker: config `models` ∪ a best-effort live
/// `/models` fetch (≤3s) ∪ the built-in fallback, deduped, current first.
/// Never fails — an unreachable endpoint just yields fewer candidates.
pub async fn model_catalog(cfg: &Config, nick: &str, current: Option<&str>) -> Vec<String> {
    let config_models = cfg.configured_models(nick);
    let kind = cfg
        .kind_of_nick(nick)
        .unwrap_or(crate::llm::ProviderKind::OpenAiCompat);
    let live = match cfg
        .settings_for_nick(nick)
        .ok()
        .and_then(|s| crate::llm::build_provider(&s).ok())
    {
        Some(p) => {
            match tokio::time::timeout(std::time::Duration::from_secs(3), p.list_models()).await {
                Ok(Ok(m)) => m,
                _ => Vec::new(),
            }
        }
        None => Vec::new(),
    };
    crate::llm::merge_catalog(&config_models, &live, kind, current)
}

/// `/provider` with no argument: what is configured, as a numbered picker.
pub fn providers_text(cfg: &Config, current: Option<&str>) -> String {
    let nicks = cfg.nicks();
    let mut out = String::from("configured providers:\n");
    for (i, nick) in nicks.iter().enumerate() {
        let model = cfg
            .providers
            .get(nick)
            .and_then(|e| e.model.clone())
            .unwrap_or_else(|| "(no model set)".to_string());
        let mark = if Some(nick.as_str()) == current {
            "  <- current"
        } else {
            ""
        };
        out.push_str(&format!("  {}) {nick:<14} model={model}{mark}\n", i + 1));
    }
    out.push_str(&usage_for("/provider"));
    out
}

/// `/model <name|#>`: a number indexes the candidate list bare `/model` prints;
/// a bare number with no usable list is an error, not a literal model name
/// (which used to be probed as a model actually called "2").
pub fn resolve_model_arg(arg: &str, models: &[String]) -> Result<String, String> {
    match arg.parse::<usize>() {
        Ok(n) => match n.checked_sub(1).and_then(|i| models.get(i)) {
            Some(m) => Ok(m.clone()),
            None => Err(format!(
                "no model #{n} in the list — run /model to see the numbered candidates"
            )),
        },
        Err(_) => Ok(arg.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn all_model_choices_prefix_rows_with_the_provider() {
        // no usable key → no live fetch, so this stays offline and instant
        let cfg: Config = toml::from_str(
            "[providers.a]\ntype = \"openai\"\nmodel = \"m1\"\napi_key_env = \"KAZI_TEST_NOPE_A\"\n[providers.b]\ntype = \"openai\"\nmodel = \"m2\"\napi_key_env = \"KAZI_TEST_NOPE_B\"",
        )
        .unwrap();
        std::env::remove_var("KAZI_TEST_NOPE_A");
        std::env::remove_var("KAZI_TEST_NOPE_B");

        let rows = all_model_choices(&cfg, Some("b"), Some("m2")).await;
        assert!(
            rows.iter()
                .all(|r| r.starts_with("a/") || r.starts_with("b/")),
            "{rows:?}"
        );
        assert_eq!(rows[0], "b/m2", "the current pick is hoisted: {rows:?}");
        assert!(rows.iter().any(|r| r == "a/m1"), "{rows:?}");
        // the instant list (what a picker opens with) is identical when there is
        // no live data to merge — and it needs no network at all
        assert_eq!(model_choices_static(&cfg, Some("b"), Some("m2")), rows);
    }

    #[test]
    fn model_arg_resolves_numbers_or_errors() {
        let models = vec!["a".to_string(), "b".to_string()];
        assert_eq!(resolve_model_arg("2", &models).unwrap(), "b");
        assert_eq!(resolve_model_arg("gpt-4o", &models).unwrap(), "gpt-4o");
        assert!(resolve_model_arg("5", &models).is_err(), "out of range");
        assert!(resolve_model_arg("0", &models).is_err(), "1-based");
        assert!(resolve_model_arg("1", &[]).is_err(), "nothing cached");
    }

    #[test]
    fn providers_text_marks_the_current_one() {
        let cfg: Config = toml::from_str(
            "[providers.a]\ntype = \"openai\"\nmodel = \"m1\"\n[providers.b]\ntype = \"anthropic\"\nmodel = \"m2\"",
        )
        .unwrap();
        let text = providers_text(&cfg, Some("b"));
        assert!(text.contains("2) b"), "{text}");
        assert!(text.contains("<- current"), "{text}");
        assert_eq!(text.matches("<- current").count(), 1, "exactly one: {text}");
    }
}
