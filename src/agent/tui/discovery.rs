//! One independent discovery stream per provider. The picker and settings
//! consume the same full snapshot, even if no overlay was open at delivery.
use super::{overlay::Overlay, runtime::BackgroundEvent, Screen, SessionState};
use crate::agent::model_cache as cache;
use crate::{
    config::Config,
    llm::{self, ProviderSettings},
};
use cache::{Cached, Failure};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use tokio::sync::mpsc::UnboundedSender;

pub(super) struct Delivery {
    nick: String,
    key: String,
    started: u64,
    snapshot: Cached,
    unsaved: bool,
}

#[derive(Default)]
struct Source {
    key: String,
    snapshot: Cached,
    pending: Option<u64>,
    live: bool,
    unsaved: bool,
}

impl Source {
    fn label(&self, now: u64) -> &'static str {
        if self.snapshot.stale(now) {
            "Stale"
        } else if self.live {
            "Live"
        } else {
            "Cached"
        }
    }
    fn status(&self, now: u64) -> String {
        let c = &self.snapshot;
        let mut text = match c.saved_at {
            None if self.pending.is_some() => return "Refreshing".into(),
            None => "Failed".into(),
            Some(t) => {
                let age = match now.saturating_sub(t) {
                    0..=59 => "now".to_string(),
                    n @ 60..=3599 => format!("{}m ago", n / 60),
                    n @ 3600..=86399 => format!("{}h ago", n / 3600),
                    n => format!("{}d ago", n / 86400),
                };
                let label = self.label(now);
                match (self.pending, c.failure, c.rows.len()) {
                    (Some(_), _, _) => format!("Refreshing · {label} · {age}"),
                    (_, Some(_), _) => format!("{label} · {age}"),
                    (_, _, 0) => format!("{label} · empty · {age}"),
                    (_, _, n) => format!("{label} · {n} models · {age}"),
                }
            }
        };
        if self.pending.is_none() {
            if let Some(error) = c.failure {
                text.push_str(&format!(" · {error}"));
            }
            if self.unsaved {
                text.push_str(" · cache write failed");
            }
        }
        text
    }
}

#[derive(Default)]
pub(super) struct Discovery {
    sources: BTreeMap<String, Source>,
    picker: Option<u64>,
    route: Option<String>,
    started: bool,
    effort: bool,
    changed: bool,
    force: Option<Option<String>>,
    disk_models: BTreeMap<String, crate::config::ModelCfg>,
}

async fn fetch(settings: ProviderSettings) -> Result<Vec<llm::ModelInfo>, Failure> {
    let provider = llm::build_provider(&settings).map_err(|_| Failure::Settings)?;
    tokio::time::timeout(Duration::from_secs(4), provider.model_info())
        .await
        .map_err(|_| Failure::Timeout)?
        .map_err(Into::into)
}

fn request(
    tx: UnboundedSender<BackgroundEvent>,
    settings: ProviderSettings,
    path: Option<PathBuf>,
    mut result: Delivery,
) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(90)).await;
        let response = fetch(settings).await;
        result.snapshot.finish(result.started, response);
        let _ = tokio::task::spawn_blocking(move || {
            result.unsaved = path.is_none_or(|p| result.snapshot.store(&p).is_err());
            let _ = tx.send(BackgroundEvent::Catalog(result));
        })
        .await;
    });
}

impl Discovery {
    pub(super) fn refresh(&mut self, nick: Option<String>) {
        self.force = Some(nick);
    }

    pub(super) fn accept(&mut self, delivery: Delivery) {
        let Some(source) = self.sources.get_mut(&delivery.nick) else {
            return;
        };
        if source.key != delivery.key || source.pending != Some(delivery.started) {
            return;
        }
        source.pending = None;
        source.live = delivery.snapshot.failure.is_none();
        source.snapshot = delivery.snapshot;
        source.unsaved = delivery.unsaved;
        self.changed = true;
    }

    fn check(&mut self, cfg: &Config, tx: &UnboundedSender<BackgroundEvent>) {
        let force = self.force.take();
        self.sources
            .retain(|nick, _| cfg.providers.contains_key(nick));
        for nick in cfg.nicks() {
            let source = self.sources.entry(nick.clone()).or_default();
            let Ok(settings) = cfg.settings_for_nick(&nick) else {
                *source = Source::default();
                source
                    .snapshot
                    .finish(cache::timestamp(), Err(Failure::Settings));
                continue;
            };
            let key = cache::key(&nick, &settings);
            if source.key != key {
                *source = Source {
                    key: key.clone(),
                    ..Source::default()
                };
            }
            if source.pending.is_some() {
                continue;
            }
            let path = crate::config::state_dir()
                .map(|dir| dir.join("models-v1").join(format!("{key}.json")));
            if let Some(cached) = path
                .as_deref()
                .and_then(Cached::load)
                .filter(|c| c.started > source.snapshot.started)
            {
                source.snapshot = cached;
                source.live = false;
                source.unsaved = false;
            }
            let started = cache::timestamp();
            let needed = match &force {
                Some(Some(target)) => target == &nick,
                Some(None) => true,
                None => source.snapshot.due(started / 1_000_000_000),
            };
            if needed {
                source.pending = Some(started);
                request(
                    tx.clone(),
                    settings,
                    path,
                    Delivery {
                        nick,
                        key,
                        started,
                        snapshot: source.snapshot.clone(),
                        unsaved: false,
                    },
                );
            }
        }
    }

    /// Check on entry only. A completed request updates even a covered picker
    /// without injecting a stale selection into a new panel.
    pub(super) fn sync(
        &mut self,
        screen: &mut Screen,
        sess: &mut SessionState,
        tx: &UnboundedSender<BackgroundEvent>,
    ) -> bool {
        let picker = screen
            .overlay
            .iter()
            .chain(&screen.overlay_parents)
            .find_map(|o| match o {
                Overlay::Picker(p) => p.model_id(),
                _ => None,
            });
        let opening = picker.is_some() && self.picker != picker;
        self.picker = picker;
        let route = screen.active_model_id();
        let choosing = matches!(&screen.overlay,Some(Overlay::Settings(p)) if p.choosing_effort());
        let check = !self.started
            || opening
            || self.force.is_some()
            || route != self.route
            || (choosing && !self.effort);
        self.route = route;
        self.effort = choosing;
        if check {
            if !self.started {
                self.disk_models = sess.cfg.models.clone();
            }
            if opening || self.force.is_some() {
                if let Some(file) = &sess.config_file {
                    match crate::config::load(Some(file)) {
                        Ok((disk, _)) => {
                            sess.cfg.providers = disk.providers;
                            sess.cfg.provider = disk.provider;
                            // A failed settings write leaves a session-only choice.
                            // Retain it until that entry actually changes on disk.
                            for route in self.disk_models.keys().chain(disk.models.keys()) {
                                if disk.models.get(route) != self.disk_models.get(route) {
                                    if let Some(row) = disk.models.get(route) {
                                        sess.cfg.models.insert(route.clone(), row.clone());
                                    } else {
                                        sess.cfg.models.remove(route);
                                    }
                                }
                            }
                            self.disk_models = disk.models;
                        }
                        Err(_) => screen.flash("Check config · using previous settings"),
                    }
                }
            }
            self.started = true;
            self.check(&sess.cfg, tx);
        }
        if !std::mem::take(&mut self.changed) && !check {
            return false;
        }
        sess.cfg.capabilities.clear();
        sess.cfg.cached_routes.clear();
        for (nick, source) in &self.sources {
            sess.cfg
                .record_model_info(nick, source.snapshot.rows.clone());
            if !source.live {
                sess.cfg.cached_routes.extend(
                    source
                        .snapshot
                        .rows
                        .iter()
                        .map(|m| format!("{nick}/{}", m.id)),
                );
            }
        }
        screen.loading_levels = screen
            .model_provider
            .as_ref()
            .and_then(|n| self.sources.get(n))
            .is_some_and(|s| s.pending.is_some() && s.snapshot.saved_at.is_none());
        let maximum = screen.output_maximum(sess);
        let names = screen.effort_levels(&sess.cfg);
        let selected = screen.effort_label().to_owned();
        for overlay in screen.overlay.iter_mut().chain(&mut screen.overlay_parents) {
            match overlay {
                Overlay::Settings(panel) => panel.update_levels(names.clone(), &selected),
                Overlay::Edit(panel) => panel.maximum = maximum,
                Overlay::Picker(panel) if panel.model_id().is_some() => {
                    if opening {
                        panel.update_markers(
                            super::model_switch::configured_default(&sess.cfg),
                            sess.cfg.agent.fallback.clone(),
                        );
                    }
                    self.populate(&sess.cfg, panel);
                }
                _ => {}
            }
        }
        true
    }

    fn populate(&self, cfg: &Config, panel: &mut super::overlay::Picker) {
        let mut rows = Vec::new();
        let mut labels = BTreeMap::new();
        let mut statuses = BTreeMap::new();
        let mut missing = false;
        let now = cache::timestamp() / 1_000_000_000;
        for (nick, source) in &self.sources {
            let mut manual = cfg.configured_models(nick);
            manual.extend(cfg.providers[nick].model.clone());
            if let Some((n, m)) = cfg
                .agent
                .fallback
                .as_deref()
                .and_then(|f| f.split_once('/'))
            {
                if n == nick {
                    manual.push(m.to_owned());
                }
            }
            let active = self
                .route
                .as_deref()
                .and_then(|r| r.split_once('/'))
                .filter(|(n, _)| *n == nick)
                .map(|(_, m)| m);
            let live: Vec<_> = source.snapshot.rows.iter().map(|m| m.id.clone()).collect();
            let kind = cfg
                .kind_of_nick(nick)
                .unwrap_or(llm::ProviderKind::OpenAiCompat);
            for id in llm::merge_catalog(&manual, &live, kind, active) {
                let full = format!("{nick}/{id}");
                let label = if cfg.capabilities.contains_key(&full) {
                    source.label(now)
                } else {
                    let current = Some(id.as_str()) == active;
                    missing |= current && source.snapshot.saved_at.is_some();
                    if manual.contains(&id) {
                        "Config"
                    } else if current {
                        "Current"
                    } else {
                        "Built-in"
                    }
                };
                labels.insert(full.clone(), label.to_owned());
                rows.push(full);
            }
            statuses.insert(nick.clone(), source.status(now));
        }
        panel.update_catalog(
            rows,
            labels,
            statuses,
            self.sources.values().any(|s| s.pending.is_some()),
            missing,
        );
    }
}
