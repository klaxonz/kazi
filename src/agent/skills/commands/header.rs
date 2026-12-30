//! Kazi's small SKILL.md front matter dialect. Unknown fields stay inert.
//! Only top-level switches affect invocation, never examples in the body.
use super::{arguments, Candidate, LARGE, MAX_BODY_CHARS};

fn split(text: &str) -> Result<(&str, &str), &'static str> {
    let text = text.trim_start_matches('\u{feff}');
    if text.lines().next().map(str::trim_end) != Some("---") {
        return Ok(("", text));
    }
    let (_, rest) = text
        .split_once('\n')
        .ok_or("Incomplete front matter in SKILL.md.")?;
    let mut end = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Ok((&rest[..end], &rest[end + line.len()..]));
        }
        end += line.len();
    }
    Err("Incomplete front matter in SKILL.md. Missing closing ---.")
}

pub(super) fn unquote(value: &str) -> &str {
    let value = value.trim();
    for q in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(q).and_then(|v| v.strip_suffix(q)) {
            return inner;
        }
    }
    value
}

fn switch(raw: &str) -> Result<bool, &'static str> {
    let raw = raw.split_once(" #").map_or(raw, |(v, _)| v);
    match unquote(raw).to_ascii_lowercase().as_str() {
        "true" | "yes" => Ok(true),
        "false" | "no" => Ok(false),
        _ => Err("Invalid skill invocation setting. Use true or false."),
    }
}

pub(super) fn parse(text: &str, skill: &mut Candidate) -> Result<(), &'static str> {
    let (header, body) = split(text)?;
    let mut lines = header.lines().peekable();
    let mut fields = std::collections::HashSet::new();
    while let Some(line) = lines.next() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (key, raw) = line
            .split_once(':')
            .ok_or("Invalid SKILL.md front matter. Expected key: value.")?;
        let key = unquote(key).to_ascii_lowercase().replace('_', "-");
        let raw = raw.trim();
        let mut block = Vec::new();
        while let Some(line) = lines
            .next_if(|l| l.is_empty() || l.starts_with(char::is_whitespace) || l.starts_with("- "))
        {
            if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
                block.push(line);
            }
        }
        if !fields.insert(key.clone()) {
            return Err("Duplicate field in SKILL.md front matter.");
        }
        match key.as_str() {
            "user-invocable" => skill.user = switch(raw)?,
            "disable-model-invocation" => skill.model = !switch(raw)?,
            "description" | "argument-hint" => {
                let value = if matches!(raw, "" | "|" | ">" | "|-" | ">-") {
                    block.iter().map(|s| s.trim()).collect::<Vec<_>>().join(" ")
                } else {
                    unquote(raw).to_owned()
                };
                if key == "description" {
                    skill.description = value;
                } else {
                    skill.hint = value;
                }
            }
            "arguments" | "parameters" | "args" => {
                skill.arguments = arguments::definitions(raw, &block)?;
            }
            _ => {}
        }
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err("SKILL.md contains invalid control characters.");
    }
    let body = body.trim_start_matches(['\r', '\n']);
    if body.trim().is_empty() {
        return Err("Empty skill body in SKILL.md.");
    }
    if skill.description.is_empty() {
        skill.description = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| crate::tools::clip_line(line, 160))
            .unwrap_or_default();
    }
    arguments::finish(&mut skill.hint, &mut skill.arguments);
    skill.body = body.chars().take(MAX_BODY_CHARS).collect();
    if skill.body.len() != body.len() {
        skill.truncated = true;
        return Err(LARGE);
    }
    Ok(())
}
