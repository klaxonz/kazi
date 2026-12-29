//! Resolve one route's request and input budget from the same limits.
use crate::config::Config;

use super::DEFAULT_MAX_CONTEXT_TOKENS;

/// Provider limits, the output tokens actually requested, and the resulting
/// prompt budget. Missing limits remain unknown even with a configured budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextBudget {
    pub window: Option<u64>,
    pub max_input: Option<u64>,
    pub max_output: Option<u32>,
    pub reserve: u64,
    pub effective: u64,
    pub source: String,
    pub warning: Option<String>,
    pub origin: Option<String>,
}

impl ContextBudget {
    /// Embedders can supply a prompt budget without a discovery catalog.
    pub fn fixed(tokens: u64) -> Self {
        Self {
            window: None,
            max_input: None,
            max_output: None,
            reserve: 0,
            effective: tokens,
            source: "explicit budget".into(),
            warning: None,
            origin: None,
        }
    }

    /// No explicit OpenAI-compatible output budget means omit max_tokens.
    pub fn request_max_tokens(&self) -> Option<u32> {
        u32::try_from(self.reserve).ok().filter(|n| *n > 0)
    }

    pub fn resolve(cfg: &Config, nick: &str, model: &str) -> Self {
        let route = format!("{nick}/{model}");
        let info = cfg.capabilities.get(&route);
        let window = info.and_then(|m| m.context_tokens).filter(|n| *n > 0);
        let max_input = info.and_then(|m| m.max_input_tokens).filter(|n| *n > 0);
        let max_output = info.and_then(|m| m.max_output_tokens).filter(|n| *n > 0);
        let cached = cfg.cached_routes.contains(&route);
        let origin = (window.is_some() || max_input.is_some() || max_output.is_some()).then(|| {
            if cached {
                "cache".to_owned()
            } else {
                "live".to_owned()
            }
        });

        // Read the unbounded request here. Config::tuning_for consumes this
        // result, so consulting it here would also lose the original value.
        let requested = cfg
            .models
            .get(&route)
            .and_then(|m| m.max_output_tokens)
            .filter(|n| *n > 0)
            .unwrap_or_else(|| {
                if cfg
                    .providers
                    .get(nick)
                    .is_some_and(|p| p.r#type.trim().eq_ignore_ascii_case("anthropic"))
                {
                    crate::llm::ANTHROPIC_DEFAULT_OUTPUT
                } else {
                    0
                }
            });
        let reserve = u64::from(requested.min(max_output.unwrap_or(u32::MAX)))
            .min(window.map_or(u64::MAX, |tokens| tokens - 1));
        // An input-only limit already excludes output. Deduct the reserve
        // once from a combined window, then respect a lower input ceiling.
        let limit = [
            (window.map(|n| n - reserve), "context_tokens"),
            (max_input, "max_input_tokens"),
        ]
        .into_iter()
        .filter_map(|(n, name)| n.map(|n| (n, name)))
        .min_by_key(|(n, _)| *n);
        let mut warnings = Vec::new();
        if reserve < u64::from(requested) {
            warnings.push(format!("Output reserve {requested} limited to {reserve}"));
        }
        let (effective, source) = if let Some((tokens, source)) = configured(cfg, &route, model) {
            let mut effective = tokens;
            if let Some((cap, field)) = limit.filter(|(cap, _)| *cap < tokens) {
                effective = cap;
                warnings.push(format!(
                    "Configured input {tokens} limited to {cap} by {field}"
                ));
            }
            (effective, source)
        } else if let Some((tokens, field)) = limit {
            let label = if cached { "cached" } else { "discovered" };
            (tokens, format!("{label} {route} · {field}"))
        } else {
            (DEFAULT_MAX_CONTEXT_TOKENS, "built-in default".into())
        };
        Self {
            window,
            max_input,
            max_output,
            reserve,
            effective,
            source,
            origin,
            warning: (!warnings.is_empty()).then(|| warnings.join(" · ")),
        }
    }
}

/// Only user-supplied context settings support historical short-name matches.
/// Provider limits and output requests always use the exact route.
fn configured(cfg: &Config, route: &str, model: &str) -> Option<(u64, String)> {
    for key in [route, model, model.rsplit('/').next().unwrap_or(model)] {
        if let Some(tokens) = cfg
            .models
            .get(key)
            .and_then(|m| m.context_tokens)
            .filter(|n| *n > 0)
        {
            return Some((tokens, format!("models.\"{key}\".context_tokens")));
        }
    }
    cfg.agent
        .max_context_tokens
        .filter(|n| *n > 0)
        .map(|tokens| (tokens, "agent.max_context_tokens".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::ModelInfo;
    use serde_json::json;

    fn config() -> Config {
        let mut cfg: Config = toml::from_str(
            r#"
            [providers.gateway]
            type="openai"
            model="auto/deepseek-v4.1-flash"
            no_auth=true
        "#,
        )
        .unwrap();
        cfg.record_model_info(
            "gateway",
            ModelInfo::parse_list(&json!({"data":[{
                "id": MODEL,
                "context_length":1_000_000,
                "context_window":1_000_000,
                "max_input_tokens":1_000_000,
                "max_output_tokens":384_000
            }]})),
        );
        cfg
    }

    const MODEL: &str = "auto/deepseek-v4.1-flash";
    const ROUTE: &str = "gateway/auto/deepseek-v4.1-flash";

    fn resolve(cfg: &Config) -> ContextBudget {
        let budget = ContextBudget::resolve(cfg, "gateway", MODEL);
        assert_eq!(
            cfg.tuning_for("gateway", MODEL).max_tokens,
            budget.request_max_tokens()
        );
        budget
    }

    #[test]
    fn million_token_window_does_not_reserve_the_output_ceiling() {
        let mut cfg = config();
        let live = resolve(&cfg);
        assert_eq!(live.window, Some(1_000_000));
        assert_eq!(live.max_input, Some(1_000_000));
        assert_eq!(live.max_output, Some(384_000));
        assert_eq!(live.effective, 1_000_000);
        assert_eq!(live.reserve, 0);
        assert_eq!(live.request_max_tokens(), None);
        assert_eq!(live.origin.as_deref(), Some("live"));
        assert!(live.source.contains(ROUTE));
        assert!(live.warning.is_none());

        cfg.cached_routes.insert(ROUTE.into());
        let cached = resolve(&cfg);
        assert_eq!(cached.origin.as_deref(), Some("cache"));
        assert!(cached.source.contains("cached"));
        assert_eq!(cached.effective, live.effective);
        cfg.agent.max_context_tokens = Some(60_000);
        let manual = resolve(&cfg);
        assert_eq!(manual.effective, 60_000);
        assert_eq!(manual.source, "agent.max_context_tokens");
        assert_eq!(manual.origin.as_deref(), Some("cache"));
        assert!(manual.warning.is_none());
    }

    #[test]
    fn clamp_input_and_output_independently_and_leave_user_choices_intact() {
        let mut cfg = config();
        let row = cfg.models.entry(ROUTE.into()).or_default();
        row.max_output_tokens = Some(512_000);
        row.context_tokens = Some(940_000);
        let limited = resolve(&cfg);
        assert_eq!(limited.reserve, 384_000);
        assert_eq!(limited.effective, 616_000);
        assert_eq!(limited.request_max_tokens(), Some(384_000));
        assert_eq!(limited.source, format!("models.\"{ROUTE}\".context_tokens"));
        let warning = limited.warning.unwrap();
        for n in [512_000, 384_000, 940_000, 616_000] {
            assert!(warning.contains(&n.to_string()), "{warning}");
        }
        assert_eq!(cfg.models[ROUTE].max_output_tokens, Some(512_000));
        assert_eq!(cfg.models[ROUTE].context_tokens, Some(940_000));
        cfg.models.get_mut(ROUTE).unwrap().max_output_tokens = Some(8192);
        let safe = resolve(&cfg);
        assert_eq!(safe.effective, 940_000);
        assert!(safe.warning.is_none());
        cfg.capabilities.get_mut(ROUTE).unwrap().max_input_tokens = Some(900_000);
        let input_cap = resolve(&cfg);
        assert_eq!(input_cap.effective, 900_000);
        assert!(input_cap.warning.unwrap().contains("max_input_tokens"));
    }

    #[test]
    fn max_input_is_already_an_input_limit_and_output_alone_is_not_a_window() {
        let mut cfg = config();
        cfg.models
            .entry(ROUTE.into())
            .or_default()
            .max_output_tokens = Some(2000);
        cfg.capabilities.get_mut(ROUTE).unwrap().context_tokens = None;
        let input = resolve(&cfg);
        assert_eq!(input.window, None);
        assert_eq!(input.reserve, 2000);
        assert_eq!(input.effective, 1_000_000);
        assert!(input.source.contains("max_input_tokens"));
        cfg.capabilities.get_mut(ROUTE).unwrap().max_input_tokens = Some(0);
        cfg.agent.max_context_tokens = Some(0);
        cfg.models.get_mut(ROUTE).unwrap().context_tokens = Some(0);
        let output_only = resolve(&cfg);
        assert_eq!(output_only.max_input, None);
        assert_eq!(output_only.effective, DEFAULT_MAX_CONTEXT_TOKENS);
        assert_eq!(output_only.source, "built-in default");
        cfg.capabilities.clear();
        assert_eq!(resolve(&cfg).origin, None);
    }

    #[test]
    fn anthropic_reserves_required_output_and_never_underflows_a_small_window() {
        let mut cfg = config();
        cfg.providers.get_mut("gateway").unwrap().r#type = "anthropic".into();
        let default = resolve(&cfg);
        assert_eq!(default.reserve, 4096);
        assert_eq!(default.effective, 1_000_000 - 4096);
        cfg.capabilities.get_mut(ROUTE).unwrap().max_output_tokens = Some(2048);
        assert_eq!(resolve(&cfg).reserve, 2048);
        cfg.capabilities.get_mut(ROUTE).unwrap().context_tokens = Some(1024);
        let small = resolve(&cfg);
        assert_eq!(small.effective, 1);
        assert_eq!(small.reserve, 1023);
        assert!(small.warning.is_some());
        cfg.models
            .entry(ROUTE.into())
            .or_default()
            .max_output_tokens = Some(256);
        assert_eq!(resolve(&cfg).effective, 768);
    }
}
