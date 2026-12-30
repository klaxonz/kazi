//! Prepare a whole-file compare-and-swap for the existing permission and
//! file review machinery. This module never opens a file for writing.
use std::fs;
use std::io::Read;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use super::{fresh, git, resolve, view, Snapshot, CHANGED};

const UNSAFE: &str = "Cannot verify a regular project file at this location.";
const MISMATCH: &str = "Working copy changed or does not match this line. Reopen /review.";
const FILE_LIMIT: u64 = 8 * 1024 * 1024;

fn file(root: &Path, relative: &str) -> Result<(PathBuf, String), String> {
    if relative.is_empty() || relative.contains(['\\', ':']) || relative.contains(char::is_control)
    {
        return Err(UNSAFE.into());
    }
    let mut path = root.to_path_buf();
    for part in Path::new(relative).components() {
        let Component::Normal(name) = part else {
            return Err(UNSAFE.into());
        };
        if name.eq_ignore_ascii_case(".git") {
            return Err(UNSAFE.into());
        }
        path.push(name);
        let meta = fs::symlink_metadata(&path).map_err(|_| UNSAFE)?;
        if meta.is_symlink() {
            return Err(UNSAFE.into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(UNSAFE.into());
            }
        }
    }
    if !path.is_file() || path.canonicalize().map_err(|_| UNSAFE)? != path {
        return Err(UNSAFE.into());
    }
    let mut body = String::new();
    fs::File::open(&path)
        .map_err(|_| UNSAFE)?
        .take(FILE_LIMIT + 1)
        .read_to_string(&mut body)
        .map_err(|_| UNSAFE)?;
    if body.len() as u64 > FILE_LIMIT || body.contains('\0') {
        return Err("Cannot fix a binary file or a file larger than 8 MiB.".into());
    }
    Ok((path, body))
}

fn bounds(body: &str, line: usize) -> Result<Range<usize>, String> {
    let mut offset = 0;
    for (index, raw) in body.split_inclusive('\n').enumerate() {
        if index + 1 == line {
            let text = raw
                .strip_suffix("\r\n")
                .or_else(|| raw.strip_suffix('\n'))
                .unwrap_or(raw);
            return Ok(offset..offset + text.len());
        }
        offset += raw.len();
    }
    Err(MISMATCH.into())
}

fn single(value: &str) -> bool {
    !value.contains(['\n', '\r', '\0', '\u{85}', '\u{2028}', '\u{2029}'])
}

pub(in crate::agent::tui::review) fn replacement(
    s: &Snapshot,
    index: usize,
    old: &str,
    new: &str,
) -> Result<(PathBuf, String, String), String> {
    let row = s.lines.get(index).ok_or(CHANGED)?;
    let line = row.number.ok_or("Choose an added line to fix.")?;
    if !single(old) || !single(new) || new == old || row.text.strip_prefix('+') != Some(old) {
        return Err("Fix must match one original added line and replace only that line.".into());
    }
    fresh(s)?;
    if let Some(key) = s.target.strip_prefix("pr ") {
        // The URL can select another repository. Never apply a matching
        // filename from a remote review to an unrelated local checkout.
        let pr = view(&s.root, key.trim())?;
        if pr.comparison() != s.comparison {
            return Err(CHANGED.into());
        }
        let remote = git(&s.root, &["remote", "get-url", "origin"])?;
        let remote = remote.trim().trim_end_matches('/').trim_end_matches(".git");
        let repo = pr.url.split("/pull/").next().unwrap_or("");
        let ssh = repo.replace("https://github.com/", "git@github.com:");
        if !(remote.eq_ignore_ascii_case(repo) || remote.eq_ignore_ascii_case(&ssh))
            || resolve(&s.root, "HEAD")? != pr.head
        {
            return Err("PR fixes require the matching origin and PR head checkout.".into());
        }
    }
    let (path, before) = file(&s.root, &row.path)?;
    let range = bounds(&before, line)?;
    if &before[range.clone()] != old {
        return Err(MISMATCH.into());
    }
    let mut after = before.clone();
    after.replace_range(range, new);
    if after.len() as u64 > FILE_LIMIT || bounds(&after, line).is_err() {
        return Err("Fix would remove a line or exceed the file limit.".into());
    }
    Ok((path, before, after))
}

pub(in crate::agent::tui::review) fn read_current(
    s: &Snapshot,
    index: usize,
    expected: &str,
) -> Result<String, String> {
    let row = s.lines.get(index).ok_or(CHANGED)?;
    let line = row.number.ok_or(CHANGED)?;
    let (_, text) = file(&s.root, &row.path)?;
    if text != expected {
        return Err(MISMATCH.into());
    }
    Ok(text[bounds(&text, line)?].to_owned())
}
