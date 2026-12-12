use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use regex_automata::meta::Regex;
use serde::{Deserialize, Serialize};

use super::{session_cwd, SessionError, SessionFile, SessionSummary};
use crate::llm::Role;

pub(super) const INDEX: &str = "search-v1.index";

#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    pub summary: SessionSummary,
    pub turns: Vec<(Role, String)>,
    modified: SystemTime,
    size: u64,
}

impl Record {
    fn read(path: &Path, name: String, modified: SystemTime, size: u64) -> Self {
        let file = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<SessionFile>(&bytes).ok());
        let mut turns = Vec::new();
        let mut summary = SessionSummary {
            name,
            messages: 0,
            saved_at: modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            cwd: None,
            topic: None,
        };
        if let Some(file) = file {
            summary.cwd = session_cwd(&file);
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
            modified,
            size,
        }
    }
}

pub(crate) fn records(dir: &Path, rebuild: bool) -> Result<Vec<Record>, SessionError> {
    let path = dir.join(INDEX);
    let mut cached = BTreeMap::new();
    if !rebuild {
        if let Some((1, rows)) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<(u32, Vec<Record>)>(&bytes).ok())
        {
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
    rows.sort_unstable_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.summary.name.cmp(&right.summary.name))
    });
    if rebuild {
        let bytes = serde_json::to_vec(&(1, &rows)).map_err(std::io::Error::other)?;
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

    pub(crate) fn snippet(&self, line: &str, width: usize) -> Option<String> {
        let found = self.0.find(line)?;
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
}
