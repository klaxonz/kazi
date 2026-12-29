use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use regex_automata::meta::Regex;
use serde::{Deserialize, Serialize};

use super::{
    read_branch_file, session_cwd, BranchInfo, SessionError, SessionFile, SessionSummary,
    SESSION_VERSION,
};
use crate::llm::Role;

pub(crate) const INDEX: &str = "search-v1.index";
const INDEX_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub summary: SessionSummary,
    pub turns: Vec<(Role, String)>,
    /// Provenance from `<name>.branch`; defaults keep pre-branch index files
    /// readable without a version bump.
    #[serde(default)]
    pub branch: Option<BranchInfo>,
    #[serde(default)]
    pub unreadable: bool,
    modified: SystemTime,
    size: u64,
}

impl Record {
    fn activity(&self) -> u128 {
        if self.summary.meta.active > 0 {
            self.summary.meta.active as u128
        } else {
            self.modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        }
    }
    fn read(path: &Path, name: String, modified: SystemTime, size: u64) -> Self {
        let file = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<SessionFile>(&bytes).ok())
            // Unknown future formats stay visible as read-only rows; their
            // messages are not indexed, previewed or branched.
            .filter(|file| file.version == SESSION_VERSION);
        let unreadable = file.is_none();
        let mut turns = Vec::new();
        let mut summary = SessionSummary {
            meta: Default::default(),
            name,
            messages: 0,
            saved_at: modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            cwd: None,
            topic: None,
        };
        let branch = read_branch_file(&path.with_extension("branch"));
        if let Some(file) = file {
            summary.cwd = session_cwd(&file);
            summary.meta = file.meta.clone();
            summary.saved_at = file.saved_at;
            summary.messages = file.messages.len();
            for message in file.messages {
                if matches!(message.role, Role::User | Role::Assistant) {
                    let text = message.content.unwrap_or_default();
                    if message.role == Role::User && summary.topic.is_none() {
                        summary.topic = Some(text.chars().take(40).collect());
                    }
                    if !text.is_empty() {
                        turns.push((message.role, text));
                    }
                }
            }
        }
        Self {
            summary,
            turns,
            branch,
            unreadable,
            modified,
            size,
        }
    }
}

/// Update only the index row for one saved session. A missing index, an
/// unknown version or a malformed one is left exactly as it is: the catalog
/// stays opt-in, and callers fall back to the read-only directory scan.
pub(crate) fn touch(dir: &Path, name: &str) -> Result<(), SessionError> {
    mutate(dir, |rows| {
        rows.retain(|row| row.summary.name != name);
        let path = dir.join(format!("{name}.json"));
        let Ok(metadata) = std::fs::metadata(&path) else {
            return;
        };
        if !metadata.is_file() {
            return;
        }
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        rows.push(Record::read(
            &path,
            name.to_string(),
            modified,
            metadata.len(),
        ));
    })
}

/// Drop one session's index row (incremental delete).
pub(crate) fn forget(dir: &Path, name: &str) -> Result<(), SessionError> {
    mutate(dir, |rows| rows.retain(|row| row.summary.name != name))
}

fn mutate(dir: &Path, edit: impl FnOnce(&mut Vec<Record>)) -> Result<(), SessionError> {
    let path = dir.join(INDEX);
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(());
    };
    let Some((version, mut rows)) = serde_json::from_slice::<(u32, Vec<Record>)>(&bytes).ok()
    else {
        return Ok(());
    };
    if version != INDEX_VERSION {
        return Ok(());
    }
    edit(&mut rows);
    sort_rows(&mut rows);
    let bytes = serde_json::to_vec(&(INDEX_VERSION, &rows)).map_err(std::io::Error::other)?;
    super::replace_file(&path, &bytes)?;
    Ok(())
}

fn sort_rows(rows: &mut [Record]) {
    rows.sort_unstable_by(|left, right| {
        right
            .activity()
            .cmp(&left.activity())
            .then_with(|| left.summary.name.cmp(&right.summary.name))
    });
}

pub(crate) fn records(dir: &Path, rebuild: bool) -> Result<Vec<Record>, SessionError> {
    let path = dir.join(INDEX);
    let mut cached = BTreeMap::new();
    if rebuild {
        // An explicit reindex may replace a *current* index, but never
        // destroys a malformed, future or unreadable one: the user moves it
        // aside explicitly.
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<(u32, Vec<Record>)>(&bytes) {
                Ok((version, _)) if version == INDEX_VERSION => {}
                Ok((version, _)) => {
                    return Err(SessionError::Malformed(
                        path,
                        format!(
                            "index version {version} is unsupported; move it aside and reindex"
                        ),
                    ));
                }
                Err(error) => {
                    return Err(SessionError::Malformed(
                        path,
                        format!("index is malformed ({error}); move it aside and reindex"),
                    ));
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    } else if let Some((version, rows)) = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<(u32, Vec<Record>)>(&bytes).ok())
    {
        if version == INDEX_VERSION {
            for row in rows {
                cached.insert(row.summary.name.clone(), row);
            }
        }
    }
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let size = metadata.len();
        let row = cached
            .remove(stem)
            .filter(|row| row.modified == modified && row.size == size)
            .unwrap_or_else(|| Record::read(&entry.path(), stem.into(), modified, size));
        rows.push(row);
    }
    sort_rows(&mut rows);
    if rebuild {
        let bytes = serde_json::to_vec(&(INDEX_VERSION, &rows)).map_err(std::io::Error::other)?;
        super::replace_file(&path, &bytes)?;
    }
    Ok(rows)
}

pub(crate) struct Query(Regex);

impl Query {
    pub(crate) fn new(pattern: &str, regex: bool) -> Result<Self, String> {
        if pattern.len() > 4096 {
            return Err("Search is limited to 4096 bytes".into());
        }
        let literal;
        let pattern = if regex {
            pattern
        } else {
            literal = regex_syntax::escape(pattern);
            &literal
        };
        Regex::builder()
            .syntax(regex_automata::util::syntax::Config::new().case_insensitive(true))
            .configure(Regex::config().nfa_size_limit(Some(2 * 1024 * 1024)))
            .build(pattern)
            .map(Self)
            .map_err(|error| {
                format!(
                    "Invalid pattern · {}",
                    std::error::Error::source(&error)
                        .map_or_else(|| error.to_string(), |source| source.to_string())
                )
            })
    }

    pub(crate) fn matches(&self, text: &str) -> bool {
        self.0.is_match(text)
    }

    pub(crate) fn ranges<'a>(
        &'a self,
        text: &'a str,
    ) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
        self.0
            .find_iter(text)
            .map(|hit| hit.range())
            .filter(|range| !range.is_empty())
    }

    pub(crate) fn snippet(&self, line: &str, width: usize) -> Option<String> {
        let found = self.0.find(line)?;
        if line.chars().take(width + 1).count() <= width {
            return Some(line.to_owned());
        }
        let start = line[..found.start()]
            .char_indices()
            .rev()
            .nth(width / 3)
            .map_or(0, |(offset, ch)| offset + ch.len_utf8());
        let end = line[start..]
            .char_indices()
            .nth(width)
            .map_or(line.len(), |(offset, _)| start + offset);
        let prefix = if start > 0 { "…" } else { "" };
        let suffix = if end < line.len() { "…" } else { "" };
        Some(format!("{prefix}{}{suffix}", &line[start..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_tracks_changes_deletion_and_invalid_cache() {
        let dir = std::env::temp_dir().join(format!("kazi-catalog-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("test.json");
        let mut file = SessionFile {
            meta: Default::default(),
            version: 1,
            name: "test".into(),
            saved_at: 0,
            system: None,
            messages: vec![
                crate::llm::Message::user("Hello"),
                crate::llm::Message::tool_result("tool", "excluded", false),
            ],
        };
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(records(&dir, true).unwrap().len(), 1);
        assert!(!std::fs::read_to_string(dir.join(INDEX))
            .unwrap()
            .contains("excluded"));
        assert_eq!(records(&dir, false).unwrap()[0].turns[0].1, "Hello");
        file.messages.push(crate::llm::Message::assistant("latest"));
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(records(&dir, false).unwrap()[0].turns.len(), 2);
        std::fs::write(dir.join(INDEX), "broken").unwrap();
        assert_eq!(records(&dir, false).unwrap()[0].turns.len(), 2);
        std::fs::remove_file(path).unwrap();
        assert!(records(&dir, false).unwrap().is_empty());
        std::fs::remove_file(dir.join(INDEX)).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    fn session(dir: &Path, name: &str, user: &str) {
        let file = SessionFile {
            meta: Default::default(),
            version: 1,
            name: name.into(),
            saved_at: 0,
            system: None,
            messages: vec![crate::llm::Message::user(user)],
        };
        std::fs::write(
            dir.join(format!("{name}.json")),
            serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();
    }

    fn index_rows(dir: &Path) -> (u32, Vec<Record>) {
        serde_json::from_slice(&std::fs::read(dir.join(INDEX)).unwrap()).unwrap()
    }

    #[test]
    fn incremental_touch_and_forget_update_only_the_named_row() {
        let dir = std::env::temp_dir().join(format!("kazi-catalog-touch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        session(&dir, "alpha", "one");
        session(&dir, "beta", "two");
        assert_eq!(records(&dir, true).unwrap().len(), 2);

        // a branch sidecar is captured by the incremental row, not by a rebuild
        std::fs::write(
            dir.join("alpha.branch"),
            serde_json::to_vec(&BranchInfo {
                version: 1,
                parent: "parent".into(),
                parent_saved_at: 7,
                parent_messages: 2,
                branched_at: 8,
            })
            .unwrap(),
        )
        .unwrap();
        touch(&dir, "alpha").unwrap();
        let (version, rows) = index_rows(&dir);
        assert_eq!(version, 1);
        assert_eq!(rows.len(), 2);
        let alpha = rows.iter().find(|row| row.summary.name == "alpha").unwrap();
        assert_eq!(alpha.branch.as_ref().unwrap().parent, "parent");
        assert!(rows.iter().any(|row| row.summary.name == "beta"));

        // only alpha is recomputed: a removed beta file leaves beta's cached
        // row untouched until a full scan happens
        std::fs::remove_file(dir.join("beta.json")).unwrap();
        touch(&dir, "alpha").unwrap();
        let (_, rows) = index_rows(&dir);
        assert!(rows.iter().any(|row| row.summary.name == "beta"));
        assert_eq!(records(&dir, false).unwrap().len(), 1);

        forget(&dir, "alpha").unwrap();
        let (_, rows) = index_rows(&dir);
        assert!(rows.iter().all(|row| row.summary.name != "alpha"));
        assert!(rows.iter().any(|row| row.summary.name == "beta"));

        // an explicit reindex of a current index is allowed and refreshes
        let rebuilt = records(&dir, true).unwrap();
        assert_eq!(rebuilt.len(), 1);
        assert!(rebuilt[0].branch.is_some());

        std::fs::remove_file(dir.join(INDEX)).unwrap();
        std::fs::remove_file(dir.join("alpha.branch")).unwrap();
        std::fs::remove_file(dir.join("alpha.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn unknown_versions_and_corrupt_caches_are_read_only_fallbacks() {
        let dir =
            std::env::temp_dir().join(format!("kazi-catalog-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        session(&dir, "alpha", "hello");
        session(&dir, "beta", "world");
        let built = records(&dir, true).unwrap();
        assert_eq!(built.len(), 2);

        // an index row written before `branch` existed still deserializes
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join(INDEX)).unwrap()).unwrap();
        let rows = value
            .as_array_mut()
            .unwrap()
            .get_mut(1)
            .unwrap()
            .as_array_mut()
            .unwrap();
        for row in rows {
            let _ = row.as_object_mut().unwrap().remove("branch");
        }
        let legacy = serde_json::to_vec(&value).unwrap();
        std::fs::write(dir.join(INDEX), &legacy).unwrap();
        let rows = records(&dir, false).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.branch.is_none()));
        assert_eq!(std::fs::read(dir.join(INDEX)).unwrap(), legacy);

        // unknown index version: scan the directory, never rewrite
        let unknown = serde_json::to_vec(&(2u32, Vec::<Record>::new())).unwrap();
        std::fs::write(dir.join(INDEX), &unknown).unwrap();
        assert_eq!(records(&dir, false).unwrap().len(), 2);
        let error = records(&dir, true).unwrap_err();
        assert!(error.to_string().contains("unsupported"), "{error}");
        assert_eq!(std::fs::read(dir.join(INDEX)).unwrap(), unknown);
        touch(&dir, "alpha").unwrap();
        forget(&dir, "beta").unwrap();
        assert_eq!(std::fs::read(dir.join(INDEX)).unwrap(), unknown);

        // corrupt index and corrupt session: both degrade to a read-only scan
        std::fs::write(dir.join(INDEX), b"broken").unwrap();
        let error = records(&dir, true).unwrap_err();
        assert!(error.to_string().contains("malformed"), "{error}");
        assert_eq!(std::fs::read(dir.join(INDEX)).unwrap(), b"broken".to_vec());
        std::fs::write(dir.join("alpha.json"), b"not json").unwrap();
        let rows = records(&dir, false).unwrap();
        assert_eq!(rows.len(), 2);
        let alpha = rows.iter().find(|row| row.summary.name == "alpha").unwrap();
        assert_eq!(alpha.summary.messages, 0);
        assert_eq!(std::fs::read(dir.join(INDEX)).unwrap(), b"broken".to_vec());
        assert_eq!(
            std::fs::read(dir.join("alpha.json")).unwrap(),
            b"not json".to_vec()
        );

        // a parseable but unknown future format is listed without indexing
        // its messages (resume/save/branch refuse it elsewhere)
        let future_file = SessionFile {
            meta: Default::default(),
            version: 1,
            name: "alpha".into(),
            saved_at: 0,
            system: None,
            messages: vec![crate::llm::Message::user("future")],
        };
        let mut future = serde_json::to_value(&future_file).unwrap();
        future["version"] = serde_json::json!(2);
        let future = serde_json::to_vec(&future).unwrap();
        std::fs::write(dir.join("alpha.json"), &future).unwrap();
        let rows = records(&dir, false).unwrap();
        let alpha = rows.iter().find(|row| row.summary.name == "alpha").unwrap();
        assert_eq!(alpha.summary.messages, 0);
        assert!(alpha.turns.is_empty());
        assert_eq!(std::fs::read(dir.join("alpha.json")).unwrap(), future);

        for entry in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
