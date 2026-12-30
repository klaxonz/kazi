//! Parse ordinary two-sided patches. Count hunk lines rather than guessing
//! from prefixes: a deleted source line can itself look like "--- a/file".
use super::{Row, LINE_LIMIT, TOO_LARGE};

const BAD: &str = "Incomplete or unsupported Git diff. Refresh or narrow the review.";

fn decode(raw: &str) -> Option<String> {
    let raw = raw.strip_suffix('\t').unwrap_or(raw);
    if !raw.starts_with('"') {
        return Some(raw.to_string());
    }
    let mut bytes = raw.strip_prefix('"')?.strip_suffix('"')?.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        let b = match bytes.next()? {
            x @ (b'\\' | b'"') => x,
            x @ b'0'..=b'3' => {
                let octal = |d: u8| (b'0'..=b'7').contains(&d).then(|| d - b'0');
                (x - b'0') * 64 + octal(bytes.next()?)? * 8 + octal(bytes.next()?)?
            }
            _ => return None,
        };
        out.push(b);
    }
    String::from_utf8(out).ok()
}

fn path(header: &[&str]) -> Option<String> {
    for (prefix, side) in [
        ("+++ ", "b/"),
        ("--- ", "a/"),
        ("rename to ", ""),
        ("copy to ", ""),
    ] {
        if let Some(raw) = header.iter().find_map(|line| line.strip_prefix(prefix)) {
            if raw != "/dev/null" {
                return Some(decode(raw)?.strip_prefix(side)?.to_owned());
            }
        }
    }
    // A mode-only patch or an empty file has no ---/+++ pair.
    let pair = header.first()?.strip_prefix("diff --git ")?;
    let (left, right) = pair.split_at_checked(pair.len() / 2)?;
    let a = decode(left)?;
    let b = decode(right.strip_prefix(' ')?)?;
    let name = a.strip_prefix("a/")?;
    (name == b.strip_prefix("b/")?).then(|| name.to_owned())
}

fn span(value: &str, prefix: char) -> Option<(usize, usize)> {
    let value = value.strip_prefix(prefix)?;
    let (line, count) = value.split_once(',').unwrap_or((value, "1"));
    let line = line.parse::<usize>().ok()?;
    let count = count.parse::<usize>().ok()?;
    line.checked_add(count)?;
    (line > 0 || count == 0).then_some((line, count))
}

pub(super) fn parse(text: &str, rows: &mut Vec<Row>) -> Result<(usize, usize, usize), String> {
    let mut totals = (0, 0, 0);
    if text.lines().count() + rows.len() > LINE_LIMIT {
        return Err(TOO_LARGE.into());
    }
    let raw: Vec<_> = text.lines().collect();
    let mut rest = &raw[..];
    while !rest.is_empty() {
        if !rest[0].starts_with("diff --git ") {
            return Err(BAD.into());
        }
        let end = rest
            .iter()
            .skip(1)
            .position(|l| l.starts_with("diff --git "))
            .map_or(rest.len(), |n| n + 1);
        let (file, following) = rest.split_at(end);
        rest = following;
        let start = file
            .iter()
            .position(|l| l.starts_with("@@"))
            .unwrap_or(file.len());
        let header = &file[..start];
        if header.len() < 2
            || header[1..].iter().any(|line| {
                ![
                    "index ",
                    "old mode ",
                    "new mode ",
                    "deleted file mode ",
                    "new file mode ",
                    "similarity index ",
                    "dissimilarity index ",
                    "rename from ",
                    "rename to ",
                    "copy from ",
                    "copy to ",
                    "Binary files ",
                    "--- ",
                    "+++ ",
                ]
                .iter()
                .any(|prefix| line.starts_with(prefix))
            })
        {
            return Err(BAD.into());
        }
        if start == file.len() && header.iter().any(|l| l.starts_with("+++ ")) {
            return Err(BAD.into());
        }
        let path = path(header)
            .filter(|p| !p.is_empty() && p.len() <= 4096 && !p.contains(char::is_control))
            .ok_or("Unsupported Git filename in this comparison.")?;
        let mut push = |line: &str, number| {
            rows.push(Row {
                path: path.clone(),
                text: line.to_owned(),
                number,
            });
        };
        totals.0 += 1;
        for line in header {
            push(line, None);
        }
        let (mut old, mut new, mut number) = (0, 0, 0);
        for &line in &file[start..] {
            let mut row = None;
            if let Some(hunk) = line.strip_prefix("@@ ") {
                if old != 0 || new != 0 {
                    return Err(BAD.into());
                }
                let (a, b) = hunk
                    .split_once(" @@")
                    .and_then(|(s, _)| s.split_once(' '))
                    .ok_or(BAD)?;
                old = span(a, '-').ok_or(BAD)?.1;
                (number, new) = span(b, '+').ok_or(BAD)?;
            } else if line.starts_with(' ') && old > 0 && new > 0 {
                row = Some(number);
                number += 1;
                old -= 1;
                new -= 1;
            } else if line.starts_with('+') && new > 0 {
                row = Some(number);
                number += 1;
                new -= 1;
                totals.1 += 1;
            } else if line.starts_with('-') && old > 0 {
                old -= 1;
                totals.2 += 1;
            } else if line != r"\ No newline at end of file" {
                return Err(BAD.into());
            }
            push(line, row);
        }
        if old != 0 || new != 0 {
            return Err(BAD.into());
        }
    }
    Ok(totals)
}
