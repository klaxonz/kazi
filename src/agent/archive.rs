//! Pre-compaction snapshots are immutable. Restoring one creates a separate
//! chat and never replays a tool, restores files, or replaces a newer save.
use super::{session, Agent, ContextStats};
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct ContextState {
    pub stats: ContextStats,
    dropped: usize,
    pins: BTreeSet<usize>,
    attempted: Option<u64>,
}

fn directory(id: &str) -> Result<PathBuf, String> {
    session::validate_name(id).map_err(|e| e.to_string())?;
    Ok(crate::config::state_dir()
        .ok_or("No state directory")?
        .join("context-archive")
        .join(id))
}

pub(super) fn list(id: &str) -> Result<Vec<String>, String> {
    let dir = directory(id)?;
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut entries = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .into_string()
                .ok()?
                .strip_suffix(".json")
                .map(str::to_owned)
        })
        .filter(|s| s.parse::<u64>().is_ok())
        .collect::<Vec<_>>();
    entries.sort_unstable_by(|a, b| b.cmp(a));
    Ok(entries)
}

pub(super) fn restore(id: &str, stamp: &str, reserved: &[String]) -> Result<String, String> {
    let stamp = if stamp.is_empty() {
        list(id)?.into_iter().next().ok_or("No archived context")?
    } else {
        stamp.to_owned()
    };
    let stamp = stamp
        .parse::<u64>()
        .map_err(|_| "Use /compact restore <snapshot number>")?;
    let path = directory(id)?.join(format!("{stamp}.json"));
    let file = session::decode(&std::fs::read(path).map_err(|e| e.to_string())?)?;
    if file.name != id || file.version != session::SESSION_VERSION {
        return Err("Snapshot does not match this chat".into());
    }
    let project = session::session_cwd(&file).ok_or("Snapshot has no project")?;
    session::copy_chat(
        id,
        None,
        std::path::Path::new(&project),
        file.system.as_deref(),
        &file.messages,
        reserved,
    )
}

// Preserve only the appended summary, never old workspace instructions.
pub(crate) fn carry_summary(system: &mut Option<String>, old: Option<&str>) {
    let Some(old) = old else { return };
    let tag = "[Context summary of dropped conversation turns]\n";
    let at = if old.starts_with(tag) {
        Some(0)
    } else {
        old.find(&format!("\n\n{tag}")).map(|i| i + 2)
    };
    if let Some(at) = at {
        let base = system.get_or_insert_with(String::new);
        if !base.is_empty() {
            base.push_str("\n\n");
        }
        base.push_str(&old[at..]);
    }
}

impl Agent {
    pub(super) fn context_state(&self) -> Option<ContextState> {
        let state = ContextState {
            stats: self.context_stats.clone(),
            dropped: self.history.head_dropped,
            pins: self.history.pinned.clone(),
            attempted: self.last_compaction_attempt,
        };
        (state != ContextState::default()).then_some(state)
    }

    pub(crate) fn resume_context(&mut self, file: &session::SessionFile) {
        self.reset_context_ledger();
        carry_summary(&mut self.history.system, file.system.as_deref());
        if let Some(c) = &file.meta.context {
            self.context_stats = c.stats.clone();
            self.history.head_dropped = c.dropped;
            self.history.pinned = c
                .pins
                .iter()
                .copied()
                .filter(|i| *i < file.messages.len())
                .collect();
            self.last_compaction_attempt = c.attempted;
        }
    }

    pub(super) fn archive_context(&self) -> Result<(), String> {
        // Unsaved/embedded agents do not opt in to local transcript storage.
        let Some(id) = &self.archive_id else {
            return Ok(());
        };
        let dir = directory(id)?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let file = session::SessionFile {
            name: id.clone(),
            version: session::SESSION_VERSION,
            meta: session::Metadata {
                project: Some(self.ctx.cwd.display().to_string()),
                context: self.context_state(),
                ..Default::default()
            },
            saved_at: session::now_secs(),
            system: self.history.system.clone(),
            messages: self.history.msgs.clone(),
        };
        let bytes = session::encode(&file)?;
        let _lock = session::lock().map_err(|e| e.to_string())?;
        let mut stamp = session::activity_time();
        while dir.join(format!("{stamp}.json")).exists() {
            stamp += 1;
        }
        session::replace_file(&dir.join(format!("{stamp}.json")), &bytes)
            .map_err(|e| format!("Could not archive original context: {e}"))
    }
}
