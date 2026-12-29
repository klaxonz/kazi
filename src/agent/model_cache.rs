//! An entry is one complete provider response. Never persist a URL, headers,
//! provider settings, or free-form server error text.
use crate::llm::{LlmError, ModelInfo, ProviderSettings};
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const TTL: u64 = 2 * 60 * 60;
const RETRY: u64 = 60;

pub(super) fn key(nick: &str, s: &ProviderSettings) -> String {
    let bytes =
        serde_json::to_vec(&(nick, format!("{:?}", s.kind), &s.base_url, &s.api_key)).unwrap();
    let hash = digest(&SHA256, &bytes);
    hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(super) enum Failure {
    Timeout,
    Auth,
    Rate,
    Http(u16),
    Invalid,
    Incomplete,
    Network,
    Settings,
}
impl From<LlmError> for Failure {
    fn from(err: LlmError) -> Self {
        match err {
            LlmError::Auth(_) => Self::Auth,
            LlmError::RateLimited { .. } => Self::Rate,
            LlmError::Api { status, .. } => Self::Http(status),
            LlmError::Format(s) if s.starts_with("incomplete") => Self::Incomplete,
            LlmError::Format(_) => Self::Invalid,
            LlmError::Network(e) if e.is_timeout() => Self::Timeout,
            _ => Self::Network,
        }
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Timeout => "timeout · retry",
            Self::Auth => "auth · check key",
            Self::Rate => "rate limit · retry later",
            Self::Http(n) => return write!(f, "HTTP {n} · check URL"),
            Self::Invalid => "invalid format · check API",
            Self::Incomplete => "incomplete list · retry",
            Self::Network => "offline · check URL",
            Self::Settings => "check config or key",
        })
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub(super) struct Cached {
    pub(super) started: u64,
    pub(super) saved_at: Option<u64>,
    pub(super) rows: Vec<ModelInfo>,
    failed_at: Option<u64>,
    pub(super) failure: Option<Failure>,
}

impl Cached {
    pub(super) fn due(&self, now: u64) -> bool {
        let (then, interval) = match self.failed_at {
            Some(t) => (t, RETRY),
            None => match self.saved_at {
                Some(t) => (t, TTL),
                None => return true,
            },
        };
        now < then || now - then >= interval
    }

    pub(super) fn stale(&self, now: u64) -> bool {
        self.failure.is_some() || self.due(now)
    }

    pub(super) fn finish(&mut self, started: u64, result: Result<Vec<ModelInfo>, Failure>) {
        self.started = started;
        let now = timestamp() / 1_000_000_000;
        match result {
            Ok(rows) => {
                self.saved_at = Some(now);
                self.rows = rows;
                self.failure = None;
                self.failed_at = None;
            }
            Err(e) => {
                self.failure = Some(e);
                self.failed_at = Some(now);
            }
        }
    }

    pub(super) fn load(path: &Path) -> Option<Self> {
        let entry: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        (entry.failure.is_some() == entry.failed_at.is_some()
            && (entry.saved_at.is_some() || entry.rows.is_empty())
            && entry
                .rows
                .iter()
                .all(|row| !row.id.trim().is_empty() && !row.id.contains(char::is_control)))
        .then_some(entry)
    }

    // A second terminal may have published a newer result in the meantime.
    // Only hold the lock for the compare-and-replace, never for HTTP.
    pub(super) fn store(&mut self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path.parent().unwrap())?;
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        fs2::FileExt::lock_exclusive(&lock)?;
        if let Some(prev) = Self::load(path) {
            if prev.started > self.started {
                *self = prev;
                return Ok(());
            }
            if self.failure.is_some() && prev.saved_at >= self.saved_at {
                self.rows = prev.rows;
                self.saved_at = prev.saved_at;
            }
        }
        crate::agent::session::replace_file(path, &serde_json::to_vec(self)?)
    }
}

/// Headless runs reuse the same verified, fresh route metadata without
/// introducing a blocking catalog request into scripted invocations.
pub(crate) fn hydrate(cfg: &mut crate::config::Config) {
    let Some(dir) = crate::config::state_dir() else {
        return;
    };
    let now = timestamp() / 1_000_000_000;
    for nick in cfg.nicks() {
        let Ok(settings) = cfg.settings_for_nick(&nick) else {
            continue;
        };
        let path = dir
            .join("models-v1")
            .join(format!("{}.json", key(&nick, &settings)));
        if let Some(entry) = Cached::load(&path).filter(|c| !c.stale(now)) {
            cfg.record_model_info(&nick, entry.rows.clone());
            cfg.cached_routes
                .extend(entry.rows.into_iter().map(|m| format!("{nick}/{}", m.id)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn errors_preserve_last_complete_snapshot_and_shorten_retry() {
        let mut c = Cached::default();
        c.finish(
            10,
            Ok(vec![ModelInfo {
                id: "a/b".into(),
                ..Default::default()
            }]),
        );
        let saved = c.saved_at.unwrap();
        assert!(!c.due(saved + 7199));
        assert!(c.due(saved + 7200));
        c.finish(11, Err(Failure::Timeout));
        assert_eq!(c.rows[0].id, "a/b");
        assert_eq!(c.saved_at, Some(saved));
        assert!(c.stale(saved));
        let failed = c.failed_at.unwrap();
        assert!(!c.due(failed + 59));
        assert!(c.due(failed + 60));
        c.finish(12, Ok(vec![]));
        assert!(c.rows.is_empty() && !c.stale(c.saved_at.unwrap()));
    }

    #[test]
    fn older_terminal_cannot_overwrite_later_success() {
        let root = std::env::temp_dir().join(format!("kazi-cache-{}", timestamp()));
        let path = root.join("catalog.json");
        let mut c = Cached::default();
        c.finish(200, Ok(vec![]));
        c.store(&path).unwrap();
        c.finish(100, Err(Failure::Invalid));
        c.store(&path).unwrap();
        assert_eq!(Cached::load(&path).unwrap().started, 200);
        assert!(c.failure.is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
