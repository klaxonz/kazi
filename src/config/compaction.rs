//! Compaction percentages are always relative to the effective input budget.
//! A route table is an independent policy. Omitted fields use policy defaults.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Auto,
    Percent,
    Tokens,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Summary,
    Structured,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub enabled: bool,
    pub mode: Mode,
    pub trigger: u64,
    pub target: u64,
    pub keep_recent: u64,
    pub auto_continue: bool,
    pub prepare: bool,
    pub idle: bool,
    pub idle_seconds: u64,
    pub idle_min_tokens: u64,
    pub methods: Vec<Method>,
    pub timeout_seconds: u64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: Mode::Percent,
            trigger: 80,
            target: 60,
            keep_recent: 0,
            auto_continue: true,
            prepare: false,
            idle: false,
            idle_seconds: 300,
            idle_min_tokens: 10_000,
            methods: vec![Method::Summary],
            timeout_seconds: 30,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub policy: Policy,
    pub trigger: u64,
    pub target: u64,
    pub source: String,
    pub warning: Option<String>,
}

fn percent(tokens: u64, n: u64) -> u64 {
    (u128::from(tokens) * u128::from(n)).div_ceil(100) as u64
}

impl Policy {
    pub fn validate(&self) -> Result<(), String> {
        if self.mode == Mode::Percent && !(1..100).contains(&self.trigger) {
            return Err("Trigger must be 1–99%".into());
        }
        let trigger = if self.mode == Mode::Auto {
            80
        } else {
            self.trigger
        };
        if self.target == 0 || self.target >= trigger {
            return Err(format!(
                "Target must be positive and below trigger ({trigger})"
            ));
        }
        if !(1..=86400).contains(&self.idle_seconds) {
            return Err("Idle delay must be 1–86400 seconds".into());
        }
        if !(1..=600).contains(&self.timeout_seconds) {
            return Err("Summary timeout must be 1–600 seconds".into());
        }
        if self.methods.is_empty()
            || self.methods.len() > 2
            || self.methods.first() == self.methods.get(1)
        {
            return Err("Choose one or two distinct summary methods".into());
        }
        if [
            self.trigger,
            self.target,
            self.keep_recent,
            self.idle_min_tokens,
        ]
        .iter()
        .any(|&n| n > i64::MAX as u64)
        {
            return Err("Token count is too large".into());
        }
        Ok(())
    }

    pub fn resolve(&self, budget: u64) -> Resolved {
        let budget = budget.max(1);
        let mut warning = None;
        let (trigger, target) = match self.mode {
            Mode::Auto => {
                // Leave room for one more large tool result. The model output
                // reservation was already deducted by ContextBudget.
                let room = (budget / 10).max(8192).min(budget / 5);
                (budget - room, percent(budget, self.target))
            }
            Mode::Percent => (percent(budget, self.trigger), percent(budget, self.target)),
            Mode::Tokens if self.trigger < budget => (self.trigger, self.target),
            Mode::Tokens => {
                warning = Some(format!(
                    "Fixed trigger {} reaches budget {budget} · using 80% / 60%",
                    self.trigger
                ));
                (percent(budget, 80), percent(budget, 60))
            }
        };
        let trigger = trigger.clamp(1, budget.saturating_sub(1).max(1));
        let target = target.min(trigger - 1);
        Resolved {
            policy: self.clone(),
            trigger,
            target,
            source: "global".into(),
            warning,
        }
    }
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub default: Policy,
    pub routes: BTreeMap<String, Policy>,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut raw = toml::Table::deserialize(d)?;
        let routes: BTreeMap<String, Policy> = raw
            .remove("routes")
            .map(toml::Value::try_into)
            .transpose()
            .map_err(D::Error::custom)?
            .unwrap_or_default();
        let default: Policy = toml::Value::Table(raw)
            .try_into()
            .map_err(D::Error::custom)?;
        default.validate().map_err(D::Error::custom)?;
        for (key, row) in &routes {
            validate_route(key)
                .and_then(|_| row.validate())
                .map_err(|e| D::Error::custom(format!("{key}: {e}")))?;
        }
        Ok(Self { default, routes })
    }
}

fn validate_route(key: &str) -> Result<(), String> {
    let name = key.strip_suffix('*').unwrap_or(key);
    if name.is_empty()
        || name.contains('*')
        || name.contains(char::is_control)
        || !name.contains('/')
        || name.starts_with('/')
        || key.ends_with('/')
    {
        return Err("Use provider/model or a prefix ending in *".into());
    }
    Ok(())
}

impl Settings {
    pub fn resolve(&self, route: &str, budget: u64) -> Resolved {
        let picked = self.routes.get_key_value(route).or_else(|| {
            self.routes
                .iter()
                .filter(|(k, _)| k.strip_suffix('*').is_some_and(|p| route.starts_with(p)))
                .max_by_key(|(k, _)| k.len())
        });
        if let Some((key, policy)) = picked {
            let mut r = policy.resolve(budget);
            r.source = key.clone();
            r
        } else {
            self.default.resolve(budget)
        }
    }
}

/// Preserve unrelated keys, comments and profile boundaries.
pub fn save(path: &Path, route: Option<&str>, policy: Option<&Policy>) -> Result<(), String> {
    use super::model_settings::{active_path, save, Choice};
    if let Some(p) = policy {
        p.validate()?;
    }
    if let Some(route) = route {
        validate_route(route)?;
    }
    save(&active_path(path), Choice::Compaction(route, policy)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_then_longest_prefix_then_global() {
        let cfg: crate::config::Config = toml::from_str(
            r#"
[compaction]
target=55
[compaction.routes."p/*"]
trigger=81
[compaction.routes."p/vendor/*"]
trigger=82
[compaction.routes."p/vendor/exact"]
mode="tokens"
trigger=50000
target=30000
"#,
        )
        .unwrap();
        for (route, trigger) in [
            ("p/vendor/exact", 50000),
            ("p/vendor/x", 82000),
            ("p/x", 81000),
            ("q/vendor/x", 80000),
        ] {
            assert_eq!(cfg.compaction.resolve(route, 100000).trigger, trigger);
        }
        let small = cfg.compaction.resolve("p/vendor/exact", 32000);
        assert_eq!((small.trigger, small.target), (25600, 19200));
        assert!(small.warning.is_some());
        assert_eq!(cfg.compaction.resolve("q/a", 100000).target, 55000);
        assert_eq!(
            cfg.compaction.resolve("p/vendor/exact", 1000000).trigger,
            50000
        );
    }
    #[test]
    fn automatic_and_manually_selected_targets() {
        let mut p = Policy {
            mode: Mode::Auto,
            ..Default::default()
        };
        for (budget, trigger) in [(100000, 90000), (60000, 51808), (10000, 8000)] {
            assert_eq!(p.resolve(budget).trigger, trigger);
        }
        p.target = 50;
        assert_eq!(p.resolve(100000).trigger, 90000);
        assert_eq!(p.resolve(100000).target, 50000);
    }
    #[test]
    fn invalid_combinations_never_load_or_touch_disk() {
        for bad in [
            "target=80",
            "trigger=101",
            "idle_seconds=0",
            "methods=[]",
            "mode='tokens'\ntrigger=10\ntarget=11",
            "methods=['summary','summary']",
            "timeout_seconds=0",
            "[compaction.routes.'a/*']\ntarget=90",
        ] {
            assert!(
                toml::from_str::<crate::config::Config>(&format!("[compaction]\n{bad}")).is_err(),
                "{bad}"
            );
        }
        let p = std::env::temp_dir().join(format!("kazi-policy-{}.toml", std::process::id()));
        let original = "[compaction]\ntrigger=82 # keep\n[ui]\ntheme='dark'\n";
        std::fs::write(&p, original).unwrap();
        let invalid = Policy {
            target: 95,
            ..Default::default()
        };
        assert!(save(&p, None, Some(&invalid)).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), original);
        super::super::model_settings::save(
            &p,
            super::super::model_settings::Choice::Compaction(None, Some(&Policy::default())),
        )
        .unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("# keep") && text.contains("theme='dark'"));
        assert_eq!(
            toml::from_str::<crate::config::Config>(&text)
                .unwrap()
                .compaction,
            Settings::default()
        );
        std::fs::remove_file(p).unwrap();
    }
}
