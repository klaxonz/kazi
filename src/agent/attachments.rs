//! Parse references once for preview and submission. All offsets refer to the
//! original UTF-8 draft, never to a normalized path or an expanded message.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::llm::ImagePart;

const TEXT_CAP: usize = 64 * 1024;
pub(crate) const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reference {
    pub span: Range<usize>,
    pub path: String,
    pub lines: Option<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub path: PathBuf,
    bytes: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    digest: [u8; 32],
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Loaded {
    pub text: String,
    pub image: Option<ImagePart>,
    pub truncated: bool,
    pub stamp: Stamp,
}

pub(crate) fn separator(c: char) -> bool {
    c.is_whitespace() || "，。；：、！？（）【】［］《》「」『』“”‘’…,;!?".contains(c)
}

pub(crate) fn reference_start(c: char) -> bool {
    separator(c) || "([{<\"'\u{60}:".contains(c)
}

fn token_text(text: &str) -> &str {
    let stop = |s: &str| s.find(separator).unwrap_or(s.len());
    let mut end = stop(text);
    // Keep a full-width colon followed by a range with the reference.
    // Treating it as ordinary punctuation would attach the entire file.
    if let Some(rest) = text[end..].strip_prefix('：') {
        if rest.starts_with(|c: char| c.is_numeric() || c == '-') {
            end += '：'.len_utf8() + stop(rest);
        }
    }
    text[..end].trim_end_matches(trailing)
}

fn trailing(c: char) -> bool {
    matches!(c, '.' | ')' | ']' | '}' | '>' | '\"' | '\'' | '\u{60}')
}

fn range_colon(path: &str) -> Option<usize> {
    let drive = matches!(
        path.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
    );
    let offset = if drive { 2 } else { 0 };
    path[offset..].find([':', '：']).map(|n| n + offset)
}

fn line_range(s: &str) -> Option<(usize, usize)> {
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let parse = |n: &str| {
        n.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| n.parse::<usize>().ok())
            .flatten()
    };
    let (a, b) = (parse(a)?, parse(b)?);
    (a != 0 && a <= b).then_some((a, b))
}

fn suffix(lines: Option<(usize, usize)>) -> String {
    match lines {
        Some((a, b)) if a == b => format!(":{a}"),
        Some((a, b)) => format!(":{a}-{b}"),
        None => String::new(),
    }
}

pub(crate) fn format_reference(path: &str, lines: Option<(usize, usize)>) -> String {
    let quote = path.is_empty()
        || path.contains(separator)
        || path.starts_with('\'')
        || path.contains('"')
        || path.ends_with(trailing)
        || range_colon(path).is_some();
    let tail = suffix(lines);
    if quote {
        format!("@\"{}\"{tail}", path.replace('"', "\"\""))
    } else {
        format!("@{path}{tail}")
    }
}

fn quoted(input: &str, quote: char) -> Result<(String, usize), String> {
    let mut path = String::new();
    let mut chars = input.char_indices().skip(1).peekable();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            if chars.next_if(|(_, next)| *next == quote).is_some() {
                path.push(c);
            } else {
                return Ok((path, i + c.len_utf8()));
            }
        } else if c.is_control() {
            break;
        } else {
            path.push(c);
        }
    }
    Err(format!(
        "Unclosed quote in @{}",
        crate::tools::clip_line(input, 80)
    ))
}

/// Keep duplicates here: each occurrence has a separate cursor/selection span.
/// The sender can deduplicate once it knows the actual target and range.
pub(crate) fn references(task: &str) -> Result<Vec<Reference>, String> {
    let mut refs = Vec::new();
    let mut end = 0;
    for (start, _) in task.match_indices('@') {
        if start < end
            || task[..start]
                .chars()
                .next_back()
                .is_some_and(|c| !reference_start(c))
        {
            continue;
        }
        let input = &task[start + 1..];
        let (path, len, range_start) = match input.chars().next() {
            Some(quote @ ('"' | '\'' | '“' | '‘')) => {
                let closing = match quote {
                    '“' => '”',
                    '‘' => '’',
                    _ => quote,
                };
                let (path, close) = quoted(input, closing)?;
                let rest = token_text(&input[close..]);
                if !rest.is_empty() && !rest.starts_with([':', '：']) {
                    return Err(format!(
                        "Invalid reference @{}",
                        &input[..close + rest.len()]
                    ));
                }
                (
                    path,
                    close + rest.len(),
                    (!rest.is_empty()).then_some(close),
                )
            }
            _ => {
                let raw = token_text(input);
                let colon = range_colon(raw);
                (
                    raw[..colon.unwrap_or(raw.len())].to_owned(),
                    raw.len(),
                    colon,
                )
            }
        };
        end = start + 1 + len;
        if path.trim().is_empty() || path.contains(char::is_control) {
            return Err(format!("Invalid attachment path in {}", &task[start..end]));
        }
        let lines = range_start
            .map(|pos| {
                input[pos..len]
                    .strip_prefix([':', '：'])
                    .and_then(line_range)
                    .ok_or_else(|| format!("{}: invalid line range (use :1-3)", &task[start..end]))
            })
            .transpose()?;
        refs.push(Reference {
            span: start..end,
            path,
            lines,
        });
    }
    Ok(refs)
}

pub fn file_ref_names(task: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    references(task)
        .unwrap_or_default()
        .into_iter()
        .map(|r| format!("{}{}", r.path, suffix(r.lines)))
        .filter(|label| seen.insert(label.clone()))
        .collect()
}

/// Media type for an image path we can attach, or `None` for anything else.
/// Extensions are only a hint: the bytes are what the wire sends, and this
/// list is the set both provider wires accept.
pub fn image_media_type(path: &str) -> Option<&'static str> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

fn read_error(e: std::io::Error) -> &'static str {
    if e.kind() == std::io::ErrorKind::NotFound {
        "does not exist or is not readable"
    } else {
        "not readable"
    }
}

fn project_relative<'a>(
    requested: &'a Path,
    cwd: &Path,
    root: &Path,
) -> Result<&'a Path, &'static str> {
    if !requested.is_absolute() {
        return Ok(requested);
    }
    if let Ok(relative) = requested
        .strip_prefix(cwd)
        .or_else(|_| requested.strip_prefix(root))
    {
        return Ok(relative);
    }
    // Canonical Windows working directories use verbatim prefixes. Accept
    // the same drive or UNC spelling pasted from Explorer. Avoid resolving
    // an untrusted absolute path before checking its components for links.
    #[cfg(windows)]
    if let Some(verbatim) = root.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        let ordinary = match verbatim.strip_prefix(r"UNC\") {
            Some(share) => PathBuf::from(format!(r"\\{share}")),
            None => PathBuf::from(verbatim),
        };
        if let Ok(relative) = requested.strip_prefix(ordinary) {
            return Ok(relative);
        }
    }
    Err("outside project")
}

fn target(cwd: &Path, path: &str) -> Result<PathBuf, &'static str> {
    let root = cwd.canonicalize().map_err(read_error)?;
    #[cfg(not(windows))]
    let normalized = path.replace('\\', "/");
    #[cfg(not(windows))]
    let path = normalized.as_str();
    let relative = project_relative(Path::new(path), cwd, &root)?;
    let mut joined = root.clone();
    for part in relative.components() {
        let name = match part {
            Component::CurDir => continue,
            Component::Normal(s) => s,
            _ => return Err("outside project"),
        };
        if name.eq_ignore_ascii_case(".git") {
            return Err("ignored by project rules");
        }
        #[cfg(windows)]
        if name.to_string_lossy().contains(':') {
            return Err("invalid path");
        }
        joined.push(name);
        let meta = fs::symlink_metadata(&joined).map_err(read_error)?;
        #[cfg(windows)]
        let link = {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let link = meta.is_symlink();
        if link {
            return Err("links are outside project attachment rules");
        }
    }
    let full = joined.canonicalize().map_err(read_error)?;
    if !full.starts_with(&root) {
        return Err("outside project");
    }
    if !full.is_file() {
        return Err("not a regular file");
    }
    // Follow just the target's ancestor chain. Use exactly the same ignore
    // semantics as discovery, including nested exceptions and .ignore.
    let wanted = full.clone();
    let mut walker = ignore::WalkBuilder::new(&root);
    walker
        .hidden(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(move |e| wanted.starts_with(e.path()));
    for entry in walker.build() {
        let entry = entry.map_err(|_| "cannot check project ignore rules")?;
        if entry.path() == full {
            return Ok(full);
        }
    }
    Err("ignored by project rules")
}

type Selected = (String, Option<ImagePart>, bool);

/// Read in bounded chunks. Track the entire file for change detection even
/// when the selected lines or the preview end well before EOF.
fn read_text(
    file: &mut File,
    lines: Option<(usize, usize)>,
    digest: &mut ring::digest::Context,
) -> Result<(String, u64), &'static str> {
    let (first, last) = lines.unwrap_or((1, usize::MAX));
    if first == 0 || first > last {
        return Err("invalid line range");
    }
    let mut text = String::new();
    let mut selected = 0u64;
    let mut line = 1;
    let mut final_line = 0;
    let mut block = [0u8; 16384];
    let mut carry = 0;
    loop {
        let count = file.read(&mut block[carry..]).map_err(read_error)?;
        if count == 0 {
            if carry != 0 {
                return Err("invalid UTF-8");
            }
            break;
        }
        let end = carry + count;
        digest.update(&block[carry..end]);
        if block[carry..end].contains(&0) {
            return Err("binary file");
        }
        let valid = match std::str::from_utf8(&block[..end]) {
            Ok(s) => s,
            Err(e) if e.error_len().is_none() => {
                std::str::from_utf8(&block[..e.valid_up_to()]).unwrap()
            }
            Err(_) => return Err("invalid UTF-8"),
        };
        for part in valid.split_inclusive('\n') {
            final_line = line;
            if (first..=last).contains(&line) {
                if selected < TEXT_CAP as u64 {
                    let mut n = part.len().min(TEXT_CAP - text.len());
                    while !part.is_char_boundary(n) {
                        n -= 1;
                    }
                    text.push_str(&part[..n]);
                }
                selected += part.len() as u64;
            }
            if part.ends_with('\n') {
                line += 1;
            }
        }
        let consumed = valid.len();
        carry = end - consumed;
        block.copy_within(consumed..end, 0);
    }
    if lines.is_some() && last > final_line {
        return Err("line range out of range");
    }
    Ok((text, selected))
}

fn read_selected(
    file: &mut File,
    r: &Reference,
    label: &str,
    digest: &mut ring::digest::Context,
) -> Result<Selected, &'static str> {
    if let Some(media_type) = image_media_type(&r.path) {
        if r.lines.is_some() {
            return Err("images cannot have a line range");
        }
        let mut bytes = Vec::new();
        file.take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(read_error)?;
        if bytes.is_empty() {
            return Err("image is empty");
        }
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err("over the 5 MiB image limit");
        }
        digest.update(&bytes);
        return Ok((
            format!("[image attached {label}: sent as an image part]"),
            Some(ImagePart::new(media_type, &bytes)),
            false,
        ));
    }
    let (body, size) = read_text(file, r.lines, digest)?;
    let truncated = size > TEXT_CAP as u64;
    let note = if truncated { ", truncated" } else { "" };
    Ok((
        format!("[attached {label}: {size} bytes{note}]\n{body}"),
        None,
        truncated,
    ))
}

fn load(cwd: &Path, r: &Reference, label: &str) -> Result<Loaded, &'static str> {
    let path = target(cwd, &r.path)?;
    let mut file = File::open(&path).map_err(read_error)?;
    let meta = file.metadata().map_err(read_error)?;
    if !meta.is_file() {
        return Err("not a regular file");
    }
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let (text, image, truncated) = read_selected(&mut file, r, label, &mut digest)?;
    let after = fs::metadata(&path).map_err(read_error)?;
    if meta.len() != after.len()
        || meta.modified().ok() != after.modified().ok()
        || meta.created().ok() != after.created().ok()
        || path.canonicalize().map_err(read_error)? != path
    {
        return Err("file changed while reading");
    }
    let stamp = Stamp {
        path,
        bytes: meta.len(),
        modified: meta.modified().ok(),
        created: meta.created().ok(),
        digest: digest.finish().as_ref().try_into().unwrap(),
    };
    Ok(Loaded {
        text,
        image,
        truncated,
        stamp,
    })
}

pub(crate) fn load_reference(cwd: &Path, r: &Reference) -> Result<Loaded, String> {
    let label = format_reference(&r.path, r.lines);
    load(cwd, r, &label).map_err(|e| format!("{label}: {e}"))
}

// Legacy callers can only consume a string or a list of notes. Interactive
// submission uses the fallible APIs above and never sends these diagnostics.
fn unique(task: &str, cwd: &Path, images_only: bool) -> Vec<Result<Loaded, String>> {
    let refs = match references(task) {
        Ok(refs) => refs,
        Err(e) => return vec![Err(e)],
    };
    let mut seen = HashSet::new();
    let mut names = HashSet::new();
    refs.into_iter()
        .filter(|r| !images_only || image_media_type(&r.path).is_some())
        .filter(|r| names.insert((r.path.clone(), r.lines)))
        .filter_map(|r| {
            let result = load_reference(cwd, &r);
            if let Ok(item) = &result {
                if !seen.insert((item.stamp.path.clone(), r.lines)) {
                    return None;
                }
            }
            Some(result)
        })
        .collect()
}

pub fn expand_file_refs(task: &str, cwd: &Path) -> String {
    let mut out = task.to_owned();
    for result in unique(task, cwd, false) {
        out.push_str("\n\n");
        match result {
            Ok(item) => out.push_str(&item.text),
            Err(e) => out.push_str(&format!("[cannot attach {e}]")),
        }
    }
    out
}

pub fn expand_image_refs(task: &str, cwd: &Path) -> (Vec<ImagePart>, Vec<String>) {
    let mut images = Vec::new();
    let mut notes = Vec::new();
    for result in unique(task, cwd, true) {
        match result {
            Ok(item) => images.extend(item.image),
            Err(e) => notes.push(format!("{e} — not attached")),
        }
    }
    (images, notes)
}

#[cfg(test)]
mod tests {
    use crate::agent::tests::agent_with;
    use crate::agent::AgentError;
    use crate::llm::LlmResponse;

    use super::*;

    fn project(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kazi-references-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn read(dir: &Path, token: &str) -> Result<Loaded, String> {
        let refs = references(token)?;
        assert_eq!(refs.len(), 1);
        load_reference(dir, &refs[0])
    }

    #[test]
    fn draft_offsets_cover_only_the_reference_and_keep_repeats() {
        let input = r#"说明（@同步.txt:2-3），@"目录 一/同名.rs":8、@同步.txt:2-3。 @C:\项目\src\a.rs:1-5; person@example.com"#;
        let refs = references(input).unwrap();
        assert_eq!(refs.len(), 4);
        for (item, raw) in refs.iter().zip([
            "@同步.txt:2-3",
            r#"@"目录 一/同名.rs":8"#,
            "@同步.txt:2-3",
            r"@C:\项目\src\a.rs:1-5",
        ]) {
            assert_eq!(&input[item.span.clone()], raw);
            assert_eq!(format_reference(&item.path, item.lines), raw);
        }
        assert_eq!(refs[1].lines, Some((8, 8)));
        assert_eq!(refs[3].path, r"C:\项目\src\a.rs");
        let fullwidth = references("（@“目录 一/同名.rs”：3-5）").unwrap();
        assert_eq!(fullwidth[0].path, "目录 一/同名.rs");
        assert_eq!(fullwidth[0].lines, Some((3, 5)));
        assert!(references("@main.rs：0").is_err());
        assert!(references("a@example.com unrelated").unwrap().is_empty());
        for path in [
            r#"a "quote".rs"#,
            r"C:\My Project\notes.md",
            "甲，乙.txt",
            "config/a+b.rs",
            "an @ sign.txt",
        ] {
            let text = format_reference(path, Some((2, 5)));
            let parsed = references(&text).unwrap();
            assert_eq!(parsed[0].path, path);
            assert_eq!(parsed[0].span, 0..text.len());
        }
    }

    #[test]
    fn malformed_selection_never_falls_back_to_the_entire_file() {
        for bad in [
            "@",
            "@x:",
            "@x:0",
            "@x:-1",
            "@x:1-",
            "@x:4-2",
            "@x:2-3-4",
            "@x:1a",
            "@x:1-18446744073709551616",
            "@x:2:3",
            "@x：２-３",
            "@\"file a",
            "@\"\"",
            "@\"f\"other:3",
        ] {
            assert!(references(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ordinary_absolute_paths_work_in_a_canonical_project() {
        let dir = project("absolute");
        let file = dir.join("sample 文件.txt");
        fs::write(&file, "first\nsecond").unwrap();
        let token = format_reference(file.to_str().unwrap(), Some((2, 2)));
        let loaded = read(&dir.canonicalize().unwrap(), &token).unwrap();
        assert_eq!(loaded.stamp.path, file.canonicalize().unwrap());
        assert!(loaded.text.ends_with("\nsecond"));
        let outside = dir.with_extension("sibling").join("leak.txt");
        let token = format_reference(outside.to_str().unwrap(), None);
        assert!(read(&dir, &token).unwrap_err().contains("outside project"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn select_lines_before_applying_a_utf8_safe_byte_cap_and_verify_the_file_stamp() {
        let dir = project("selection");
        let path = dir.join("sync.txt");
        let prefix = "x".repeat(TEXT_CAP - 1);
        let source = format!("{prefix}长行\r\n第二行\r\nthird\r\nNOT_SELECTED\r\n");
        fs::write(&path, &source).unwrap();
        let loaded = read(&dir, "@sync.txt:2-3").unwrap();
        assert_eq!(
            loaded.text,
            "[attached @sync.txt:2-3: 18 bytes]\n第二行\r\nthird\r\n"
        );
        assert!(!loaded.truncated);
        let first = read(&dir, "@sync.txt:1").unwrap();
        assert!(first.truncated && first.text.contains(", truncated]"));
        assert_eq!(first.text.split_once('\n').unwrap().1, prefix);
        assert!(read(&dir, "@sync.txt:4-5")
            .unwrap_err()
            .contains("out of range"));
        fs::write(dir.join("unrelated.txt"), "another file").unwrap();
        assert_eq!(read(&dir, "@sync.txt:2-3").unwrap(), loaded);
        fs::write(&path, source.replace("NOT_SELECTED", "NEW_CONTENT!")).unwrap();
        let changed = read(&dir, "@sync.txt:2-3").unwrap();
        assert_eq!(changed.text, loaded.text);
        assert_ne!(changed.stamp.digest, loaded.stamp.digest);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn distinct_selections_survive_dedup_even_for_matching_basenames() {
        let dir = project("duplicates");
        for name in ["a b", "中文"] {
            fs::create_dir(dir.join(name)).unwrap();
            fs::write(
                dir.join(name).join("same.txt"),
                format!("{name} first\n{name} second"),
            )
            .unwrap();
        }
        let task = r#"@"a b/same.txt":1 @"a b/same.txt":1-1 @"a b\same.txt":1 @"a b/same.txt":2 @中文/same.txt:2"#;
        let out = expand_file_refs(task, &dir);
        assert_eq!(out.matches("[attached @").count(), 3, "{out}");
        assert_eq!(out.matches("a b first").count(), 1);
        assert!(
            out.contains("a b second")
                && out.contains("中文 second")
                && !out.contains("中文 first")
        );
        fs::write(dir.join("sample.png"), b"preview").unwrap();
        assert_eq!(
            expand_image_refs("@sample.png @./sample.png @sample.png", &dir)
                .0
                .len(),
            1
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_rules_and_invalid_sources_stop_strict_loading() {
        let dir = project("rules");
        fs::create_dir(dir.join("src")).unwrap();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::write(dir.join(".gitignore"), "*.key\n").unwrap();
        fs::write(dir.join("src/.gitignore"), "!public.key\n").unwrap();
        fs::write(dir.join(".ignore"), "*.skip\n").unwrap();
        for file in ["src/a.key", "src/public.key", "src/a.skip", ".git/private"] {
            fs::write(dir.join(file), "sample").unwrap();
        }
        assert!(read(&dir, "@src/public.key").is_ok());
        for token in ["@src/a.key", "@src/a.skip", "@.git/private"] {
            assert!(
                read(&dir, token).unwrap_err().contains("ignored"),
                "{token}"
            );
        }
        assert!(read(&dir, "@../sibling")
            .unwrap_err()
            .contains("outside project"));
        assert!(read(&dir, "@src").is_err());
        fs::write(dir.join("raw.bin"), [0u8, 1]).unwrap();
        fs::write(dir.join("broken.txt"), [0xff]).unwrap();
        fs::write(dir.join("empty.png"), []).unwrap();
        let large = File::create(dir.join("too-big.png")).unwrap();
        large.set_len(MAX_IMAGE_BYTES + 1).unwrap();
        drop(large);
        for token in [
            "@raw.bin",
            "@broken.txt",
            "@empty.png",
            "@empty.png:2",
            "@too-big.png",
            "@missing",
        ] {
            assert!(read(&dir, token).unwrap_err().contains(token), "{token}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("src/public.key", dir.join("link")).unwrap();
            assert!(read(&dir, "@link").is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expands_file_refs_and_reports_failures() {
        let d = std::env::temp_dir().join(format!("kazi-refs-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "hello file").unwrap();

        let out = expand_file_refs("summarize @a.txt please", &d);
        assert!(out.contains("[attached @a.txt"), "got: {out}");
        assert!(out.contains("hello file"));

        let miss = expand_file_refs("read @missing.rs", &d);
        assert!(miss.contains("cannot attach @missing.rs"));

        assert_eq!(expand_file_refs("no refs here", &d), "no refs here");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn file_ref_names_lists_dedupes_and_strips_punctuation() {
        assert_eq!(
            file_ref_names("compare @a.txt, @b.rs and @a.txt again"),
            vec!["a.txt".to_string(), "b.rs".to_string()]
        );
        assert_eq!(
            file_ref_names("email me at @home."),
            vec!["home".to_string()]
        );
        assert!(file_ref_names("no refs here").is_empty());
        assert!(file_ref_names("@").is_empty());
    }

    #[tokio::test]
    async fn images_are_attached_or_refused_before_the_request() {
        let dir = std::env::temp_dir().join(format!("kazi-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shot.png"), b"PNGDATA").unwrap();
        std::fs::write(dir.join("note.txt"), "text").unwrap();

        // images and text refs are separated: png -> part, txt -> inline text
        let task = "look at @shot.png and @note.txt";
        let (images, notes) = expand_image_refs(task, &dir);
        assert_eq!(images.len(), 1);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(images[0].media_type, "image/png");
        let expanded = expand_file_refs(task, &dir);
        assert!(expanded.contains("note.txt"), "text ref inlined");
        assert!(expanded.contains("image attached @shot.png"));

        // a missing image is reported, not silently skipped
        let (images, notes) = expand_image_refs("see @nope.png", &dir);
        assert!(images.is_empty());
        assert!(notes[0].contains("does not exist"), "{notes:?}");

        // a provider marked vision = false refuses before any round runs
        let script = vec![LlmResponse {
            content: Some("should not be reached".into()),
            ..Default::default()
        }];
        let mut a = agent_with(script);
        a.vision = Some(false);
        let err = a
            .run_task_with_images("look", images_for(&dir), |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::VisionUnsupported { .. }), "{err}");

        // ... while an unset flag sends them
        let mut b = agent_with(vec![LlmResponse {
            content: Some("seen".into()),
            ..Default::default()
        }]);
        b.vision = None;
        assert!(b
            .run_task_with_images("look", images_for(&dir), |_| {})
            .await
            .is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn images_for(dir: &std::path::Path) -> Vec<crate::llm::ImagePart> {
        let (images, _) = expand_image_refs("@shot.png", dir);
        images
    }

    #[test]
    fn image_media_types_are_a_whitelist() {
        assert_eq!(image_media_type("a.PNG"), Some("image/png"));
        assert_eq!(image_media_type("a.jpeg"), Some("image/jpeg"));
        assert_eq!(image_media_type("a.webp"), Some("image/webp"));
        assert_eq!(image_media_type("a.gif"), Some("image/gif"));
        assert_eq!(image_media_type("a.pdf"), None);
        assert_eq!(image_media_type("noext"), None);
    }
}
