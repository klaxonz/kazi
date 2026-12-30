//! The file stem is the immutable ID. Titles never move checkpoints or queues.
use super::*;
use std::{fs, io, time::SystemTime};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Metadata {
    pub title: Option<String>,
    pub project: Option<String>,
    /// Nanoseconds since the epoch, independent of metadata saves and views.
    pub active: u64,
    pub archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) goal: Option<crate::agent::goal::Goal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) context: Option<crate::agent::archive::ContextState>,
}

pub(crate) fn activity_time() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

impl SessionSummary {
    pub fn title(&self) -> &str {
        self.meta
            .title
            .as_deref()
            .or_else(|| {
                self.name
                    .starts_with("chat-")
                    .then_some(self.topic.as_deref())
                    .flatten()
            })
            .unwrap_or(&self.name)
    }
}

/// One short critical section for the three documents, including deletions.
/// OS ownership makes a crashed window release the lock automatically.
pub(crate) fn lock() -> io::Result<fs::File> {
    let dir = sessions_dir().map_err(io::Error::other)?;
    fs::create_dir_all(&dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".write.lock"))?;
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(file)
}

pub(crate) fn resolve_with(prefix: &str, local: Vec<String>) -> Result<String, String> {
    let mut choices = std::collections::BTreeMap::new();
    for row in list_summaries() {
        choices.insert(row.name, row.meta.title);
    }
    for id in local {
        choices.entry(id).or_default();
    }
    let mut matches = Vec::new();
    for (id, title) in choices {
        let title = title.as_deref().unwrap_or(&id);
        if id == prefix || title == prefix {
            return Ok(id);
        }
        if id.starts_with(prefix) || title.starts_with(prefix) {
            matches.push((id.clone(), title.to_string()));
        }
    }
    match matches.len() {
        1 => Ok(matches.remove(0).0),
        0 => Err(format!(
            "No session matches {prefix}. Use /new or kazi chat to start a new chat."
        )),
        _ => Err(format!(
            "More than one session matches {prefix}: {}. Use the full name.",
            matches
                .into_iter()
                .map(|(id, t)| if id == t { id } else { format!("{t} ({id})") })
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

pub(crate) fn name_exists(id: &str) -> bool {
    sessions_dir().is_ok_and(|dir| occupied(&dir, id).unwrap_or(false))
        || list_summaries()
            .iter()
            .any(|s| s.meta.title.as_deref() == Some(id))
}

pub(crate) fn same_project(a: &Path, b: &Path) -> bool {
    a == b
        || a.canonicalize()
            .is_ok_and(|path| b.canonicalize().is_ok_and(|other| other == path))
}

pub(crate) fn snapshot(id: &str) -> Result<Option<Vec<u8>>, String> {
    validate_name(id).map_err(|e| e.to_string())?;
    let path = sessions_dir()
        .map_err(|e| e.to_string())?
        .join(format!("{id}.json"));
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            parse_session(&path, &bytes).map_err(|e| e.to_string())?;
            Ok(Some(bytes))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(format!("Cannot read {}", path.display())),
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<SessionFile, String> {
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

pub(crate) fn encode(file: &SessionFile) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(file).map_err(|e| e.to_string())
}

/// Caller holds the writer lock. Flush companions before publishing the
/// conversation. On a failed replacement put every prior document back.
pub(crate) fn commit(id: &str, changes: Vec<(PathBuf, Vec<u8>)>) -> Result<(), String> {
    let mut originals = Vec::new();
    for (path, _) in &changes {
        let old = match fs::read(path) {
            Ok(data) => Some(data),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("{} · {e}", path.display())),
        };
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        originals.push((path, old));
    }
    for (index, (path, data)) in changes.iter().enumerate() {
        if let Err(e) = replace_file(path, data) {
            let mut error = format!("{} · {e}", path.display());
            for (previous, old) in originals[..index].iter().rev() {
                if let Err(e) = match old {
                    Some(bytes) => replace_file(previous, bytes),
                    None => fs::remove_file(previous),
                } {
                    error.push_str(&format!(
                        " · rollback failed for {} · {e}",
                        previous.display()
                    ));
                }
            }
            return Err(error);
        }
    }
    if let Ok(dir) = sessions_dir() {
        let _ = catalog::touch(&dir, id);
    }
    Ok(())
}

pub(crate) fn update_meta(id: &str, change: impl FnOnce(&mut Metadata)) -> Result<(), String> {
    let _lock = lock().map_err(|e| e.to_string())?;
    let mut file = load(id).map_err(|e| e.to_string())?;
    if file.name != id {
        return Err("Session ID mismatch".into());
    }
    change(&mut file.meta);
    if let Some(title) = &file.meta.title {
        if list_summaries()
            .iter()
            .any(|s| s.name != id && (s.name == *title || s.meta.title.as_ref() == Some(title)))
        {
            return Err("Name in use".into());
        }
    }
    file.saved_at = now_secs();
    commit(
        id,
        vec![(
            sessions_dir().unwrap().join(format!("{id}.json")),
            encode(&file)?,
        )],
    )
}

pub(crate) fn copy_chat(
    source: &str,
    name: Option<&str>,
    cwd: &Path,
    system: Option<&str>,
    messages: &[Message],
    reserved: &[String],
) -> Result<String, String> {
    let _guard = lock().map_err(|e| e.to_string())?;
    let dir = sessions_dir().map_err(|e| e.to_string())?;
    validate_name(source).map_err(|e| e.to_string())?;
    let id = pick_branch_name(&dir, source, name, reserved, "-copy").map_err(|e| e.to_string())?;
    let file = SessionFile {
        name: source.into(),
        version: SESSION_VERSION,
        system: system.map(String::from),
        messages: messages.to_vec(),
        meta: Metadata {
            project: Some(cwd.display().to_string()),
            ..Default::default()
        },
        saved_at: load(source).map(|f| f.saved_at).unwrap_or_default(),
    };
    publish_branch(&dir, source, id, file)
        .map(|(b, _)| b.name)
        .map_err(|e| e.to_string())
}
