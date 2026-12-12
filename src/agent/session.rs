//! Session persistence: conversations survive process restarts.
//!
//! Files live under the platform data dir (`dirs::data_dir()/kazi/sessions`,
//! e.g. `%LOCALAPPDATA%\kazi\sessions` on Windows, `~/.local/share/kazi/
//! sessions` on Linux) as one JSON per session. Saving is best-effort from
//! the CLI; the library functions return `Result` for embedders.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::llm::Message;
pub(crate) mod catalog;

/// On-disk session format version understood by this build. Unknown versions
/// are listed (read-only) but never loaded or overwritten.
pub(crate) const SESSION_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionFile {
    pub version: u32,
    pub name: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    /// Unix seconds at save time.
    pub saved_at: u64,
}

/// Version of the sidecar provenance file (`<name>.branch`). It is separate
/// from the session file version so older writers never have to understand it.
pub const BRANCH_VERSION: u32 = 1;
const MAX_NAME_BYTES: usize = 128;

/// Where a branched session came from. Stored beside the session file instead
/// of inside [`SessionFile`], so autosave (which rewrites the session) cannot
/// drop it and older kazi versions still open the branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    pub version: u32,
    /// Session name the history was copied from.
    pub parent: String,
    /// Parent's save timestamp at branch time (0 when unknown).
    pub parent_saved_at: u64,
    /// Messages the parent held at branch time.
    #[serde(default)]
    pub parent_messages: usize,
    pub branched_at: u64,
}

/// Result of [`branch`]: the new session plus its provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub info: BranchInfo,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("data directory unavailable for session storage")]
    NoDataDir,
    #[error("session io failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("session file {0:?} is malformed: {1}")]
    Malformed(PathBuf, String),
}

pub fn sessions_dir() -> Result<PathBuf, SessionError> {
    dirs::data_dir()
        .map(|d| d.join("kazi").join("sessions"))
        .ok_or(SessionError::NoDataDir)
}

pub fn save(
    name: &str,
    system: Option<&str>,
    messages: &[Message],
) -> Result<PathBuf, SessionError> {
    validate_name(name)?;
    let dir = sessions_dir()?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.json"));
    // Never replace a file this build cannot read (future/corrupt format):
    // the browser keeps listing it, but resume/save leave it untouched.
    ensure_overwritable(&path)?;
    let file = SessionFile {
        version: SESSION_VERSION,
        name: name.to_string(),
        system: system.map(str::to_string),
        messages: messages.to_vec(),
        saved_at: now_secs(),
    };
    let json = serde_json::to_vec_pretty(&file)
        .map_err(|e| SessionError::Malformed(path.clone(), e.to_string()))?;
    replace_file(&path, &json)?;
    // Opt-in index: when the user has built one, keep the row for this
    // session current without reparsing any other session file. A missing,
    // corrupt or unknown-version index is left untouched (read-only fallback).
    let _ = catalog::touch(&dir, name);
    Ok(path)
}

pub(crate) fn replace_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.write(true).create_new(true).open(&temp)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    result
        .and_then(|_| std::fs::rename(&temp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })
}

/// A save may only replace a readable, current-version session. Missing files
/// are fine; unknown versions and unparseable bytes are left for the user.
fn ensure_overwritable(path: &Path) -> Result<(), SessionError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let probe: SessionFile = serde_json::from_slice(&bytes).map_err(|error| {
        SessionError::Malformed(
            path.to_path_buf(),
            format!("existing session is unreadable ({error}); refusing to overwrite"),
        )
    })?;
    if probe.version == SESSION_VERSION {
        Ok(())
    } else {
        Err(SessionError::Malformed(
            path.to_path_buf(),
            format!(
                "unknown session version {}; refusing to overwrite it",
                probe.version
            ),
        ))
    }
}

/// Create a file that must not exist yet. Unlike [`replace_file`], this can
/// never clobber an existing session (branch targets and their sidecar).
fn create_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// One path-safe session name. Names come from [`default_name`] / slugified
/// user input; reject separators, traversal and control characters so a
/// session or its state directory can never escape the sessions directory.
pub(crate) fn validate_name(name: &str) -> Result<(), SessionError> {
    let invalid = name.is_empty()
        || name.len() > MAX_NAME_BYTES
        || name.trim() != name
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| c.is_control() || r#"/\<>:"|?*"#.contains(c));
    if invalid {
        return Err(SessionError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid session name `{name}`"),
        )));
    }
    Ok(())
}

/// Directory for optional per-session sidecars (queue/task persistence).
/// Validation happens before the join; callers create it themselves when
/// they have something to write.
pub(crate) fn state_dir(name: &str) -> Result<PathBuf, SessionError> {
    validate_name(name)?;
    Ok(sessions_dir()?.join(format!("{name}.state")))
}

fn branch_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.branch"))
}

/// Read a branch provenance file. Unknown versions and malformed files are
/// treated as "no provenance", never rewritten.
pub(crate) fn read_branch_file(path: &Path) -> Option<BranchInfo> {
    let bytes = std::fs::read(path).ok()?;
    let info: BranchInfo = serde_json::from_slice(&bytes).ok()?;
    (info.version == BRANCH_VERSION).then_some(info)
}

/// Provenance for a stored session, if it was created by [`branch`].
pub fn branch_info(name: &str) -> Option<BranchInfo> {
    validate_name(name).ok()?;
    let dir = sessions_dir().ok()?;
    read_branch_file(&branch_path(&dir, name))
}

/// Copy a stored session's history into a new session. The source file and
/// its sidecars are left untouched; the new session carries a versioned
/// `<name>.branch` sidecar with its parent and branch time.
///
/// `requested` is an explicit new name: an existing session is an error (no
/// clobber). Without it the name is `<source>-branch`, then `-2`, `-3`, …
pub fn branch(source: &str, requested: Option<&str>) -> Result<Branch, SessionError> {
    branch_in(&sessions_dir()?, source, requested, &[])
}

/// Like [`branch`], but also skips names held by in-memory parked sessions
/// (draft/queue only) that have no state file yet.
pub(crate) fn branch_avoiding(
    source: &str,
    requested: Option<&str>,
    reserved: &[String],
) -> Result<Branch, SessionError> {
    branch_in(&sessions_dir()?, source, requested, reserved)
}

fn branch_in(
    dir: &Path,
    source: &str,
    requested: Option<&str>,
    reserved: &[String],
) -> Result<Branch, SessionError> {
    validate_name(source)?;
    let source_path = dir.join(format!("{source}.json"));
    let bytes = std::fs::read(&source_path)?;
    let file: SessionFile = serde_json::from_slice(&bytes)
        .map_err(|error| SessionError::Malformed(source_path.clone(), error.to_string()))?;
    if file.version != SESSION_VERSION {
        return Err(SessionError::Malformed(
            source_path,
            format!(
                "unknown session version {}; refusing to branch it",
                file.version
            ),
        ));
    }
    let name = pick_branch_name(dir, source, requested, reserved)?;
    let branched_at = now_secs();
    let parent_saved_at = file.saved_at;
    let parent_messages = file.messages.len();
    let copy = SessionFile {
        version: SESSION_VERSION,
        name: name.clone(),
        system: file.system,
        messages: file.messages,
        saved_at: branched_at,
    };
    let info = BranchInfo {
        version: BRANCH_VERSION,
        parent: source.to_string(),
        parent_saved_at,
        parent_messages,
        branched_at,
    };
    let path = dir.join(format!("{name}.json"));
    let json = serde_json::to_vec_pretty(&copy)
        .map_err(|error| SessionError::Malformed(path.clone(), error.to_string()))?;
    create_new_file(&path, &json)?;
    let sidecar_path = branch_path(dir, &name);
    let sidecar = serde_json::to_vec_pretty(&info)
        .map_err(|error| SessionError::Malformed(sidecar_path.clone(), error.to_string()))?;
    if let Err(error) = create_new_file(&sidecar_path, &sidecar) {
        let _ = std::fs::remove_file(&path);
        return Err(error.into());
    }
    // Index rows are derived: a failure here must not fail the branch.
    let _ = catalog::touch(dir, &name);
    Ok(Branch { name, info })
}

fn pick_branch_name(
    dir: &Path,
    source: &str,
    requested: Option<&str>,
    reserved: &[String],
) -> Result<String, SessionError> {
    let occupied = |name: &str| {
        dir.join(format!("{name}.json")).exists()
            || dir.join(format!("{name}.branch")).exists()
            // a queue-only/parked session has state but no history file yet
            || dir.join(format!("{name}.state")).exists()
            || reserved.iter().any(|held| held == name)
    };
    match requested {
        Some(name) => {
            validate_name(name)?;
            if name == source {
                return Err(SessionError::Io(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("`{source}` is the source session; choose a new branch name"),
                )));
            }
            if occupied(name) {
                return Err(SessionError::Io(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("session `{name}` already exists; choose another branch name"),
                )));
            }
            Ok(name.to_string())
        }
        None => {
            let mut suffix = "-branch".to_owned();
            let mut n = 2u32;
            loop {
                let mut end = source.len().min(MAX_NAME_BYTES - suffix.len());
                while !source.is_char_boundary(end) {
                    end -= 1;
                }
                let name = format!("{}{suffix}", &source[..end]);
                if !occupied(&name) {
                    return Ok(name);
                }
                suffix = format!("-branch-{n}");
                n += 1;
            }
        }
    }
}

pub fn load(name: &str) -> Result<SessionFile, SessionError> {
    let dir = sessions_dir()?;
    validate_name(name)?;
    let path = dir.join(format!("{name}.json"));
    let bytes = std::fs::read(&path)?;
    let file: SessionFile = serde_json::from_slice(&bytes)
        .map_err(|error| SessionError::Malformed(path.clone(), error.to_string()))?;
    if file.version != SESSION_VERSION {
        return Err(SessionError::Malformed(
            path,
            format!(
                "unknown session version {}; refusing to load it",
                file.version
            ),
        ));
    }
    Ok(file)
}

/// One match from a cross-session search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHit {
    pub session: String,
    pub saved_at: u64,
    pub role: &'static str,
    /// 1-based line inside that message.
    pub line: usize,
    pub snippet: String,
}

/// Search every stored session's user/assistant text (tool output is
/// deliberately excluded: it is noise for "where did we discuss X"). Newest
/// sessions first; at most `per_session` hits each, `max_hits` overall.
pub fn search(query: &str, per_session: usize, max_hits: usize) -> Vec<SessionHit> {
    search_with(query, false, per_session, max_hits).unwrap_or_default()
}

pub fn search_with(
    query: &str,
    regex: bool,
    per_session: usize,
    max_hits: usize,
) -> Result<Vec<SessionHit>, String> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let matcher = catalog::Query::new(query.trim(), regex)?;
    let mut hits: Vec<SessionHit> = Vec::new();
    let dir = sessions_dir().map_err(|error| error.to_string())?;
    if !dir.exists() {
        return Ok(hits);
    }
    for record in catalog::records(&dir, false).map_err(|error| error.to_string())? {
        if hits.len() >= max_hits {
            break;
        }
        let summary = record.summary;
        let mut found = 0usize;
        for (role, text) in record.turns {
            if found >= per_session || hits.len() >= max_hits {
                break;
            }
            let role = match role {
                crate::llm::Role::User => "you",
                crate::llm::Role::Assistant => "kazi",
                _ => continue,
            };
            for (i, line) in text.lines().enumerate() {
                if found >= per_session || hits.len() >= max_hits {
                    break;
                }
                if let Some(snippet) = matcher.snippet(line, 80) {
                    hits.push(SessionHit {
                        session: summary.name.clone(),
                        saved_at: summary.saved_at,
                        role,
                        line: i + 1,
                        snippet,
                    });
                    found += 1;
                }
            }
        }
    }
    Ok(hits)
}

pub fn reindex() -> Result<usize, SessionError> {
    let dir = sessions_dir()?;
    std::fs::create_dir_all(&dir)?;
    Ok(catalog::records(&dir, true)?.len())
}

/// Names of all stored sessions, sorted newest first.
pub fn list() -> Vec<String> {
    list_summaries().into_iter().map(|s| s.name).collect()
}

/// One row of `kazi sessions`. `topic` = first user message (a quick scan hint).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub name: String,
    pub messages: usize,
    pub saved_at: u64,
    pub topic: Option<String>,
    /// Working directory recorded in the session's system prompt.
    pub cwd: Option<String>,
}

/// The working directory recorded in a session's system prompt, if present.
/// Sessions are per-directory, so this is how a user tells two `chat-*`
/// sessions apart.
pub fn session_cwd(f: &SessionFile) -> Option<String> {
    let sys = f.system.as_deref()?;
    let line = sys.lines().find(|l| l.starts_with("Working directory:"))?;
    let dir = line.trim_start_matches("Working directory:").trim();
    let dir = dir.trim_end_matches('.');
    if dir.is_empty() {
        None
    } else {
        Some(dir.to_string())
    }
}

/// Stored sessions newest-first, with message counts and save times.
pub fn list_summaries() -> Vec<SessionSummary> {
    sessions_dir()
        .and_then(|dir| catalog::records(&dir, false))
        .unwrap_or_default()
        .into_iter()
        .map(|row| row.summary)
        .collect()
}

/// Resolve a (possibly partial) session name: exact wins, then a unique
/// prefix among stored sessions. `None` = not found / ambiguous.
pub fn resolve(name: &str) -> Option<String> {
    if sessions_dir()
        .map(|d| d.join(format!("{name}.json")).exists())
        .unwrap_or(false)
    {
        return Some(name.to_string());
    }
    let matches: Vec<String> = list().into_iter().filter(|n| n.starts_with(name)).collect();
    if matches.len() == 1 {
        matches.into_iter().next()
    } else {
        None
    }
}

/// Delete a stored session file. Resolves prefixes like [`resolve`].
/// `Ok(Some(dirty))` = deleted, `Ok(None)`: ambiguous, `Err`: not found.
pub fn delete(name: &str) -> Result<Option<String>, SessionError> {
    let resolved = resolve(name).ok_or_else(|| {
        SessionError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no session matches `{name}` (or the prefix is ambiguous)"),
        ))
    })?;
    delete_exact(&resolved)?;
    Ok(Some(resolved))
}

pub(crate) fn delete_exact(name: &str) -> Result<(), SessionError> {
    validate_name(name)?;
    let dir = sessions_dir()?;
    std::fs::remove_file(dir.join(format!("{name}.json")))?;
    // Only this row: deleting one session must not force a full reindex.
    let _ = catalog::forget(&dir, name);
    let _ = std::fs::remove_file(dir.join(format!("{name}.favorite")));
    let _ = std::fs::remove_file(branch_path(&dir, name));
    // Known per-session sidecars only; unknown files keep the directory.
    if let Ok(state) = state_dir(name) {
        let _ = std::fs::remove_file(state.join("tasks.json"));
        let _ = std::fs::remove_file(state.join("queue.json"));
        let _ = std::fs::remove_dir(&state);
    }
    Ok(())
}

pub(crate) fn favorites() -> std::collections::BTreeSet<String> {
    sessions_dir()
        .ok()
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_suffix(".favorite")
                .map(str::to_owned)
        })
        .collect()
}

pub(crate) fn set_favorite(name: &str, enabled: bool) -> Result<(), SessionError> {
    let dir = sessions_dir()?;
    let marker = dir.join(format!("{name}.favorite"));
    if enabled {
        std::fs::metadata(dir.join(format!("{name}.json")))?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(marker)?;
    } else if let Err(error) = std::fs::remove_file(marker) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error.into());
        }
    }
    Ok(())
}

/// Render a saved session as readable markdown:
/// `## user` / `## assistant` (with tool calls as a bullet list) / blockquote
/// tool results, tied to the *tool name* via the assistant call above them.
pub fn export_markdown(f: &SessionFile) -> String {
    let mut md = format!("# kazi session `{}`\n\n", f.name);
    if let Some(sys) = &f.system {
        md.push_str(&format!("> system: {sys}\n\n"));
    }
    let mut tool_names: std::collections::BTreeMap<String, String> = Default::default();
    for m in &f.messages {
        for tc in &m.tool_calls {
            tool_names.insert(tc.id.clone(), tc.name.clone());
        }
    }
    for m in &f.messages {
        match m.role {
            crate::llm::Role::User => md.push_str(&format!("## user\n\n{}\n\n", m.text())),
            crate::llm::Role::Assistant => {
                md.push_str("## assistant\n\n");
                if !m.text().is_empty() {
                    md.push_str(&format!("{}\n\n", m.text()));
                }
                for tc in &m.tool_calls {
                    md.push_str(&format!("- calls `{}` {}\n", tc.name, tc.arguments));
                }
                if !m.tool_calls.is_empty() {
                    md.push('\n');
                }
            }
            crate::llm::Role::Tool => {
                let which = m
                    .tool_call_id
                    .as_ref()
                    .and_then(|id| tool_names.get(id))
                    .cloned()
                    .unwrap_or_else(|| "unknown tool".into());
                md.push_str(&format!(
                    "> tool `{}`{}: {}\n\n",
                    which,
                    if m.is_error { " (ERROR)" } else { "" },
                    first_lines(m.text(), 12)
                ));
            }
            crate::llm::Role::System => md.push_str(&format!("> system: {}\n\n", m.text())),
        }
    }
    md
}

fn first_lines(text: &str, max: usize) -> String {
    let mut out: String = text.lines().take(max).collect::<Vec<_>>().join(" | ");
    if text.lines().count() > max {
        out.push_str(" | ...");
    }
    out
}

/// Name identifier: simple + sorted by age naturally.
pub fn default_name() -> String {
    format!("chat-{:x}", now_secs())
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Never crash the CLI on transient fs problems: saving is best-effort.
pub fn save_quiet(name: &str, system: Option<&str>, messages: &[Message]) -> Option<PathBuf> {
    save(name, system, messages)
        .inspect_err(|e| eprintln!("(session save skipped: {e})"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{Message, Role};

    #[test]
    fn save_load_roundtrip() {
        let name = format!("test-{}", std::process::id());
        let msgs = vec![
            Message::user("q"),
            Message::assistant("a"),
            Message::tool_result("t", "r", true),
        ];
        let path = save(&name, Some("sys"), &msgs).unwrap();
        assert!(path.exists());
        let back = load(&name).unwrap();
        assert_eq!(back.messages.len(), 3);
        assert_eq!(back.messages[0].role, Role::User);
        assert!(back.messages[2].is_error);
        assert_eq!(back.system.as_deref(), Some("sys"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn search_finds_text_across_sessions_and_reports_where() {
        let base = format!("find-test-{}", std::process::id());
        let a = format!("{base}-a");
        let b = format!("{base}-b");
        // a unique needle: earlier failed runs leave sessions behind, and a
        // global word like "kproxy" would count those too
        let needle = format!("kproxy{}", std::process::id());
        let msgs_a = vec![
            crate::llm::Message::user(format!("we discussed the {needle} delay problem")),
            crate::llm::Message::assistant(format!("the {needle} fix was to retry the socket")),
            crate::llm::Message::tool_result(
                "t1",
                format!("{needle} delay appears in tool output"),
                false,
            ),
        ];
        let msgs_b = vec![crate::llm::Message::assistant("no such topic here")];
        save(&a, None, &msgs_a).unwrap();
        save(&b, None, &msgs_b).unwrap();

        let hits = search(&needle, 3, 10);
        assert_eq!(hits.len(), 2, "tool output is not searched: {hits:?}");
        assert!(hits.iter().all(|h| h.session == a));
        assert!(hits
            .iter()
            .any(|h| h.role == "you" && h.snippet.contains("kproxy")));
        assert!(hits.iter().any(|h| h.role == "kazi"));
        let pattern = format!(r"(?i){needle}\s+(delay|fix)");
        assert_eq!(search_with(&pattern, true, 3, 10).unwrap(), hits);
        assert!(search_with("[", true, 3, 10).is_err());
        assert!(search_with(&"x".repeat(4097), true, 3, 10).is_err());

        // newest-first ordering is stable enough to assert the first session
        assert_eq!(hits[0].session, a);
        // an empty query matches nothing rather than everything
        assert!(search("   ", 3, 10).is_empty());
        // a miss is a miss
        assert!(search("definitely-not-present-xyz", 3, 10).is_empty());

        std::fs::remove_file(sessions_dir().unwrap().join(format!("{a}.json"))).unwrap();
        std::fs::remove_file(sessions_dir().unwrap().join(format!("{b}.json"))).unwrap();
    }

    #[test]
    fn summaries_and_resolve_prefix() {
        let base = format!("prefix-test-{}", std::process::id());
        let a = format!("{base}-a");
        let b = format!("{base}-b");
        save(&a, None, &[]).unwrap();
        save(&b, None, &[]).unwrap();

        // exact wins; unique prefix resolves; ambiguous prefix is None
        assert_eq!(resolve(&a).as_deref(), Some(a.as_str()));
        assert!(
            resolve(&format!("{base}-")).is_none(),
            "two matches → ambiguous"
        );
        assert_eq!(resolve(&format!("{base}-b")).as_deref(), Some(b.as_str()));

        let summaries = list_summaries();
        assert!(summaries.iter().any(|s| s.name == a));

        // delete: ambiguous prefix errors, then unique prefix deletes
        assert!(delete(&format!("{base}-")).is_err(), "ambiguous prefix");
        let deleted = delete(&format!("{base}-b")).unwrap().unwrap();
        assert_eq!(deleted, b);
        assert!(load(&b).is_err(), "file must be gone");
        assert!(delete(&b).is_err(), "already deleted → missing name");

        std::fs::remove_file(sessions_dir().unwrap().join(format!("{a}.json"))).unwrap();
    }

    #[test]
    fn session_cwd_reads_the_system_prompt() {
        let f = SessionFile {
            version: 1,
            name: "cwd-test".into(),
            system: Some("You are kazi.\nWorking directory: D:/Code/init/kazi.\n".into()),
            messages: vec![],
            saved_at: 0,
        };
        assert_eq!(session_cwd(&f).as_deref(), Some("D:/Code/init/kazi"));
        let none = SessionFile { system: None, ..f };
        assert_eq!(session_cwd(&none), None);
    }

    #[test]
    fn export_markdown_shape() {
        let msgs = vec![
            Message::user("count files"),
            Message::assistant_with_calls(
                Some("checking".into()),
                vec![crate::llm::ToolCall {
                    id: "t1".into(),
                    name: "list_dir".into(),
                    arguments: serde_json::json!({"path": "."}),
                }],
            ),
            Message::tool_result("t1", "file.rs\nfile2.rs", false),
        ];
        let f = SessionFile {
            version: 1,
            name: "export-test".into(),
            system: Some("sys".into()),
            messages: msgs,
            saved_at: 0,
        };
        let md = export_markdown(&f);
        assert!(md.contains("# kazi session `export-test`"));
        assert!(md.contains("> system: sys"));
        assert!(md.contains("## user"));
        assert!(md.contains("## assistant"));
        assert!(md.contains("- calls `list_dir`"));
        assert!(md.contains("> tool `list_dir`:"));
        assert!(md.contains("file.rs | file2.rs"));
    }

    fn cleanup(names: &[&str]) {
        let dir = sessions_dir().unwrap();
        for name in names {
            let _ = std::fs::remove_file(dir.join(format!("{name}.json")));
            let _ = std::fs::remove_file(dir.join(format!("{name}.branch")));
            let _ = std::fs::remove_file(dir.join(format!("{name}.favorite")));
            let _ = std::fs::remove_dir_all(dir.join(format!("{name}.state")));
        }
    }

    #[test]
    fn branches_copy_history_and_keep_provenance_across_autosave() {
        let source = format!("branch-src-{}-{}", std::process::id(), now_secs());
        let source_path = save(
            &source,
            Some("sys"),
            &[Message::user("first"), Message::assistant("second")],
        )
        .unwrap();
        let source_bytes = std::fs::read(&source_path).unwrap();
        let branched = branch(&source, None).unwrap();

        assert_eq!(branched.name, format!("{source}-branch"));
        assert_eq!(branched.info.version, BRANCH_VERSION);
        assert_eq!(branched.info.parent, source);
        assert_eq!(branched.info.parent_messages, 2);
        assert_eq!(
            branched.info.parent_saved_at,
            load(&source).unwrap().saved_at
        );
        assert!(branched.info.branched_at >= branched.info.parent_saved_at);
        let copy = load(&branched.name).unwrap();
        assert_eq!(copy.messages.len(), 2);
        assert_eq!(copy.system.as_deref(), Some("sys"));
        assert_eq!(
            std::fs::read(&source_path).unwrap(),
            source_bytes,
            "the source session must not change"
        );
        assert_eq!(branch_info(&branched.name).unwrap().parent, source);
        assert!(branch_info(&source).is_none());

        // autosave rewrites the session JSON; the sidecar provenance stays
        save(&branched.name, Some("sys"), &[Message::user("later")]).unwrap();
        let after = branch_info(&branched.name).unwrap();
        assert_eq!(after.parent, source);
        assert_eq!(after.branched_at, branched.info.branched_at);
        assert_eq!(load(&branched.name).unwrap().messages.len(), 1);
        assert_eq!(std::fs::read(&source_path).unwrap(), source_bytes);

        cleanup(&[&source, &branched.name]);
    }

    #[test]
    fn branch_names_never_clobber_an_existing_session() {
        let source = format!("branch-collide-{}-{}", std::process::id(), now_secs());
        save(&source, None, &[Message::user("source")]).unwrap();
        let taken = format!("{source}-branch");
        let taken_path = save(&taken, None, &[Message::user("keep me")]).unwrap();
        let taken_bytes = std::fs::read(&taken_path).unwrap();
        // a parked queue-only session has state but no history file yet
        let parked = format!("{source}-branch-2");
        let parked_state = sessions_dir().unwrap().join(format!("{parked}.state"));
        std::fs::create_dir_all(&parked_state).unwrap();

        let auto = branch(&source, None).unwrap();
        assert_eq!(auto.name, format!("{source}-branch-3"));
        assert_eq!(std::fs::read(&taken_path).unwrap(), taken_bytes);
        assert!(
            branch(&source, Some(&parked)).is_err(),
            "a queue-only session must occupy its name"
        );
        let reserved = vec![format!("{source}-branch-4")];
        let avoiding = branch_avoiding(&source, None, &reserved).unwrap();
        assert_eq!(avoiding.name, format!("{source}-branch-5"));

        let error = branch(&source, Some(&taken)).unwrap_err();
        assert!(
            matches!(&error, SessionError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists),
            "{error:?}"
        );
        assert_eq!(std::fs::read(&taken_path).unwrap(), taken_bytes);
        assert!(load(&taken).unwrap().messages[0].text().contains("keep me"));

        let named = format!("{source}-named");
        let explicit = branch(&source, Some(&named)).unwrap();
        assert_eq!(explicit.name, named);
        assert_eq!(explicit.info.parent, source);

        let long = "测".repeat(42);
        let dir = std::env::temp_dir().join(&source);
        let first = pick_branch_name(&dir, &long, None, &[]).unwrap();
        let second = pick_branch_name(&dir, &long, None, &[first]).unwrap();
        validate_name(&second).unwrap();
        assert_eq!(second, format!("{}-branch-2", "测".repeat(39)));

        cleanup(&[&source, &taken, &auto.name, &named, &parked, &avoiding.name]);
    }

    #[test]
    fn unknown_session_versions_are_listed_but_never_loaded_or_overwritten() {
        let name = format!("version-guard-{}-{}", std::process::id(), now_secs());
        let path = save(&name, None, &[Message::user("current")]).unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["version"] = serde_json::json!(2);
        let future = serde_json::to_vec_pretty(&value).unwrap();
        std::fs::write(&path, &future).unwrap();

        let error = load(&name).unwrap_err();
        assert!(error.to_string().contains("unknown session version 2"));
        assert!(save(&name, None, &[Message::user("clobber")]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), future, "save is read-only");
        assert!(branch(&name, None).is_err());
        let dir = sessions_dir().unwrap();
        assert!(!dir.join(format!("{name}-branch.json")).exists());
        assert!(!dir.join(format!("{name}-branch.branch")).exists());

        let truncated = br#"{"version":1,"name":"incomplete"}"#;
        std::fs::write(&path, truncated).unwrap();
        assert!(save(&name, None, &[]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), truncated);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn state_dir_is_safe_and_delete_removes_only_known_sidecars() {
        assert!(state_dir("../escape").is_err());
        assert!(state_dir("a/b").is_err());
        assert!(state_dir("").is_err());
        assert!(state_dir(".").is_err());
        assert!(branch_info("../escape").is_none());
        assert!(load("../escape").is_err());
        assert!(save("../escape", None, &[]).is_err());

        let name = format!("state-delete-{}-{}", std::process::id(), now_secs());
        save(&name, None, &[Message::user("hello")]).unwrap();
        let state = state_dir(&name).unwrap();
        assert_eq!(state, sessions_dir().unwrap().join(format!("{name}.state")));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("tasks.json"), "[]").unwrap();
        std::fs::write(state.join("queue.json"), "[]").unwrap();
        std::fs::write(state.join("notes.txt"), "mine").unwrap();

        delete_exact(&name).unwrap();
        assert!(!state.join("tasks.json").exists());
        assert!(!state.join("queue.json").exists());
        assert!(state.join("notes.txt").exists(), "unknown files survive");
        assert!(state.exists(), "the directory stays when it is not empty");

        std::fs::remove_file(state.join("notes.txt")).unwrap();
        std::fs::remove_dir(&state).unwrap();
    }

    #[test]
    fn unknown_or_corrupt_branch_metadata_is_ignored_not_rewritten() {
        let name = format!("branch-compat-{}-{}", std::process::id(), now_secs());
        let path = save(&name, None, &[Message::user("old session")]).unwrap();
        let sidecar = sessions_dir().unwrap().join(format!("{name}.branch"));
        let unknown = br#"{"version":99,"parent":"x","parent_saved_at":1,"branched_at":2}"#;
        std::fs::write(&sidecar, unknown).unwrap();
        assert!(branch_info(&name).is_none(), "unknown version falls back");
        assert!(load(&name).unwrap().messages[0]
            .text()
            .contains("old session"));
        assert_eq!(std::fs::read(&sidecar).unwrap(), unknown.to_vec());

        std::fs::write(&sidecar, b"not json").unwrap();
        assert!(branch_info(&name).is_none());
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"not json".to_vec());

        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(sidecar).unwrap();
    }
}
