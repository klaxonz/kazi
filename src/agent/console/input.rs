/// Path of the persisted input-history file.
fn history_path() -> Option<std::path::PathBuf> {
    dirs::data_dir().map(|d| d.join("kazi").join("history.txt"))
}

/// One history entry → one file line (multi-line tasks escape their breaks).
fn encode_history_entry(line: &str) -> String {
    line.trim().replace('\n', "\\n")
}

/// One file line → one history entry.
fn decode_history_entry(line: &str) -> String {
    line.replace("\\n", "\n")
}

/// Persisted input history, oldest first, capped to the newest entries.
/// Multi-line entries are stored with `\n` escaped so one task stays one line.
pub fn load_input_history() -> Vec<String> {
    const LIMIT: usize = 500;
    let Some(path) = history_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(decode_history_entry)
        .collect();
    if lines.len() > LIMIT {
        lines.drain(0..lines.len() - LIMIT);
    }
    lines
}

/// Append one submitted task to the shared history file (best-effort, no
/// consecutive duplicates, file stays bounded).
pub fn remember_input(line: &str) {
    const LIMIT: usize = 500;
    let Some(path) = history_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let entry = encode_history_entry(line);
    if entry.is_empty() {
        return;
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.lines().next_back() == Some(entry.as_str()) {
        return;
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
        let task = "line one\nline two";
        let encoded = encode_history_entry(task);
        assert_eq!(encoded, "line one\\nline two");
        assert_eq!(decode_history_entry(&encoded), task);
        // blank submissions never enter the history
        assert_eq!(encode_history_entry("   "), "");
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
