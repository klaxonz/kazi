/// Path of the persisted input-history file.
fn history_path() -> Option<std::path::PathBuf> {
    crate::config::state_dir().map(|d| d.join("history.txt"))
}

// Legacy entries replaced every newline with a literal backslash-n. No
// reliable inverse exists for old paths. Keep their original interpretation,
// but tag new JSON strings so even a quoted legacy prompt stays readable.
const HISTORY_V2: &str = "kazi:v2\t";

fn encode_history_entry(line: &str) -> String {
    format!(
        "{HISTORY_V2}{}",
        serde_json::to_string(line).expect("string is JSON")
    )
}

fn decode_history_entry(line: &str) -> String {
    line.strip_prefix(HISTORY_V2)
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_else(|| line.replace("\\n", "\n"))
}

const HISTORY_V3: &str = "kazi:v3\t";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct HistoryEntry {
    pub text: String,
    pub command: bool,
    pub project: String,
    pub session: String,
}

impl From<&str> for HistoryEntry {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            command: !text.contains('\n') && text.trim_start().starts_with('/'),
            project: String::new(),
            session: String::new(),
        }
    }
}

fn parse_entry(line: &str) -> HistoryEntry {
    line.strip_prefix(HISTORY_V3)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| HistoryEntry::from(decode_history_entry(line).as_str()))
}

/// Persisted input history, oldest first, capped to the newest entries.
pub fn load_input_history() -> Vec<String> {
    load_entries().into_iter().map(|e| e.text).collect()
}

pub(crate) fn load_entries() -> Vec<HistoryEntry> {
    const LIMIT: usize = 500;
    let Some(path) = history_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut lines: Vec<HistoryEntry> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(parse_entry)
        .collect();
    if lines.len() > LIMIT {
        lines.drain(0..lines.len() - LIMIT);
    }
    lines
}

/// Append one submitted task to the shared history file (best-effort, no
/// consecutive duplicates, file stays bounded).
pub fn remember_input(line: &str) {
    if !line.trim().is_empty() {
        append_history(encode_history_entry(line));
    }
}

pub(crate) fn remember_entry(entry: &HistoryEntry) {
    if !entry.text.trim().is_empty() {
        if let Ok(json) = serde_json::to_string(entry) {
            append_history(format!("{HISTORY_V3}{json}"));
        }
    }
}

fn append_history(entry: String) {
    const LIMIT: usize = 500;
    let Some(path) = history_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.lines().next_back() == Some(entry.as_str()) {
        return;
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&entry);
    text.push('\n');
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > LIMIT * 2 {
        text = format!("{}\n", lines[lines.len() - LIMIT..].join("\n"));
    }
    let _ = std::fs::write(&path, text);
}

/// Filesystem completion for an unfinished `@path` token: `(token_start_byte,
/// replacements)`. Directories gain a trailing `/` so completion can continue;
/// dotfiles only show up when the user typed a leading dot.
pub fn at_path_completions(line: &str, pos: usize) -> Option<(usize, Vec<String>)> {
    let head = line.get(..pos.min(line.len()))?;
    let token_start = head.trim_end_matches(|ch: char| !ch.is_whitespace()).len();
    let partial = head[token_start..].strip_prefix('@')?;
    if partial.contains(char::is_whitespace) {
        return None;
    }
    let (dir_part, name_part) = match partial.rfind(['/', '\\']) {
        Some(i) => (&partial[..=i], &partial[i + 1..]),
        None => ("", partial),
    };
    let base = if dir_part.is_empty() {
        std::path::PathBuf::from(".")
    } else {
        std::path::PathBuf::from(dir_part)
    };
    let mut out: Vec<String> = Vec::new();
    for e in std::fs::read_dir(&base).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with(name_part) {
            continue;
        }
        if name.starts_with('.') && !name_part.starts_with('.') {
            continue;
        }
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        // platform separator: a Windows path completed with `/` reads wrong
        let suffix = if is_dir {
            std::path::MAIN_SEPARATOR.to_string()
        } else {
            String::new()
        };
        out.push(format!("@{dir_part}{name}{suffix}"));
    }
    out.sort();
    out.truncate(50);
    if out.is_empty() {
        None
    } else {
        Some((token_start, out))
    }
}

/// Apply `@path` completion to a line: a single match is inserted whole, several
/// matches extend to their longest common prefix. `None` = nothing to add.
pub fn complete_at_path(line: &str, pos: usize) -> Option<String> {
    let (start, cands) = at_path_completions(line, pos)?;
    let current = &line[start..pos.min(line.len())];
    let replacement = if cands.len() == 1 {
        cands.into_iter().next()?
    } else {
        let mut prefix = cands[0].clone();
        for c in &cands[1..] {
            let n = prefix
                .chars()
                .zip(c.chars())
                .take_while(|(a, b)| a == b)
                .count();
            prefix = prefix.chars().take(n).collect();
        }
        prefix
    };
    if replacement == current {
        return None;
    }
    Some(format!(
        "{}{}{}",
        &line[..start],
        replacement,
        &line[pos.min(line.len())..]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_entries_roundtrip_multiline_tasks() {
        for task in [
            r"check C:\new\notes.txt",
            r#"print("\n\\")"#,
            "  \t代码\\n\nnext\n",
            "kazi:v2\t\"x\"",
        ] {
            let encoded = encode_history_entry(task);
            assert_eq!(encoded.lines().count(), 1);
            assert_eq!(decode_history_entry(&encoded), task);
        }
        assert_eq!(
            decode_history_entry(r"line one\nline two"),
            "line one\nline two"
        );
        assert_eq!(decode_history_entry(r#""quoted""#), r#""quoted""#);
    }

    #[test]
    fn at_path_completions_offer_attachment_paths() {
        let dir = std::env::temp_dir().join(format!("kazi-at-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for f in ["alpha.txt", "alpine.txt", "beta.txt"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let base = dir.display().to_string();
        let sep = std::path::MAIN_SEPARATOR;

        let line = format!("look at @{base}{sep}al");
        let (start, cands) = at_path_completions(&line, line.len()).expect("in scope");
        assert_eq!(start, 8, "token starts after the space");
        assert!(cands.iter().any(|c| c.ends_with("alpha.txt")), "{cands:?}");
        assert!(cands.iter().any(|c| c.ends_with("alpine.txt")), "{cands:?}");
        assert!(!cands.iter().any(|c| c.ends_with("beta.txt")), "{cands:?}");

        // a unique match completes whole, several extend to the common prefix
        let line = format!("read @{base}{sep}beta");
        assert_eq!(
            complete_at_path(&line, line.len()),
            Some(format!("read @{base}{sep}beta.txt"))
        );
        let line = format!("read @{base}{sep}al");
        assert_eq!(
            complete_at_path(&line, line.len()),
            Some(format!("read @{base}{sep}alp"))
        );

        let mid = format!("检查　@{base}{sep}bet now");
        assert_eq!(
            complete_at_path(&mid, mid.len() - 4),
            Some(format!("检查　@{base}{sep}beta.txt now"))
        );

        // directories keep the separator so completion can continue
        let line = format!("look @{base}{sep}su");
        let done = complete_at_path(&line, line.len()).expect("dir match");
        assert!(done.ends_with(&format!("sub{sep}")), "{done}");

        // no @ token → not our business
        assert!(complete_at_path("no refs here", 12).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
