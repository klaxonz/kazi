//! Optional positional hints and enum suggestions. These never validate,
//! expand or rewrite submitted arguments, which can always be free text.
use super::header::unquote;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Argument {
    name: String,
    choices: Vec<String>,
}

const BAD: &str = "Invalid argument definitions in SKILL.md.";

/// Split a flow list without splitting nested option lists or quoted commas.
fn parts(value: &str) -> Result<Vec<&str>, &'static str> {
    let mut depth = Vec::new();
    let mut quote = None;
    let mut items = Vec::new();
    let mut start = 0;
    for (i, c) in value.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' if value[..i].ends_with([' ', ',', '[', '{', ':']) || i == 0 => {
                quote = Some(c)
            }
            '[' => depth.push(']'),
            '{' => depth.push('}'),
            ']' | '}' if depth.pop() != Some(c) => return Err(BAD),
            ',' if depth.is_empty() => {
                items.push(value[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if !depth.is_empty() || quote.is_some() {
        return Err(BAD);
    }
    items.push(value[start..].trim());
    Ok(items)
}

fn choices(raw: &str) -> Result<Vec<String>, &'static str> {
    let raw = raw.trim();
    let list = if let Some(rest) = raw.strip_prefix('[') {
        rest.strip_suffix(']').ok_or(BAD)?
    } else {
        raw
    };
    let mut items = Vec::new();
    for item in parts(list)? {
        for name in item.split('|').map(unquote).filter(|v| !v.is_empty()) {
            if !items.iter().any(|s| s == name) {
                items.push(name.to_owned());
            }
        }
    }
    Ok(items)
}

fn field(arg: &mut Argument, key: &str, raw: &str) -> Result<(), &'static str> {
    match unquote(key) {
        "name" => arg.name = unquote(raw).to_owned(),
        "choices" | "options" | "enum" | "values" => arg.choices = choices(raw)?,
        _ => {}
    }
    Ok(())
}

fn definition(text: &str) -> Result<Argument, &'static str> {
    let mut arg = Argument::default();
    let raw = text.trim();
    if let Some(rest) = raw.strip_prefix('{') {
        for pair in parts(rest.strip_suffix('}').ok_or(BAD)?)? {
            let (key, value) = pair.split_once(':').ok_or(BAD)?;
            field(&mut arg, key, value)?;
        }
    } else if let Some((name, value)) = raw.split_once(':') {
        let name = unquote(name);
        match name {
            "name" | "choices" | "options" | "enum" | "values" => field(&mut arg, name, value)?,
            _ => {
                if value.trim().starts_with('{') {
                    arg = definition(value)?;
                } else if value.trim().starts_with('[') || value.contains('|') {
                    arg.choices = choices(value)?;
                }
                arg.name = name.into();
            }
        }
    } else {
        arg.name = unquote(raw).to_owned();
    }
    Ok(arg)
}

pub(super) fn definitions(raw: &str, block: &[&str]) -> Result<Vec<Argument>, &'static str> {
    if !raw.is_empty() {
        let raw = unquote(raw);
        if let Some(rest) = raw.strip_prefix('[') {
            return parts(rest.strip_suffix(']').ok_or(BAD)?)?
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(definition)
                .collect();
        }
        if raw.starts_with('{') {
            return Ok(vec![definition(raw)?]);
        }
        return Ok(hints(raw));
    }
    let Some(first) = block.first() else {
        return Ok(Vec::new());
    };
    let level = first.len() - first.trim_start().len();
    let mut args: Vec<Argument> = Vec::new();
    for line in block {
        let text = line.trim();
        if line.len() - line.trim_start().len() == level {
            args.push(definition(text.strip_prefix("- ").unwrap_or(text))?);
        } else {
            let arg = args.last_mut().ok_or(BAD)?;
            if let Some(value) = text.strip_prefix("- ") {
                arg.choices.push(unquote(value).to_string());
            } else if let Some((name, raw)) = text.split_once(':') {
                field(arg, name, raw)?;
            } else {
                return Err(BAD);
            }
        }
    }
    Ok(args)
}

fn hints(hint: &str) -> Vec<Argument> {
    hint.split_whitespace()
        .map(|word| {
            let inner = word.trim_matches(['[', ']', '<', '>', '{', '}', '(', ')']);
            let choices = if inner.contains('|') || inner.starts_with("--") {
                inner
                    .split('|')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            } else {
                Vec::new()
            };
            Argument {
                name: word.to_owned(),
                choices,
            }
        })
        .collect()
}

pub(super) fn finish(hint: &mut String, args: &mut Vec<Argument>) {
    if args.is_empty() {
        *args = hints(hint);
    } else if hint.is_empty() {
        *hint = args
            .iter()
            .map(|a| {
                if a.choices.is_empty() {
                    if a.name.starts_with(['[', '<', '-']) {
                        a.name.clone()
                    } else {
                        format!("<{}>", a.name)
                    }
                } else {
                    format!("[{}]", a.choices.join("|"))
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
}

pub(super) fn suggest(args: &[Argument], input: &str) -> Vec<String> {
    let (mut at, mut start, mut quote) = (0, 0, None);
    for (i, c) in input.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c.is_whitespace() {
            at += usize::from(i != start);
            start = i + c.len_utf8();
        } else if i == start && matches!(c, '"' | '\'') {
            quote = Some(c);
        }
    }
    let Some(arg) = args.get(at) else {
        return Vec::new();
    };
    let prefix = input[start..]
        .trim_start_matches(['"', '\''])
        .to_lowercase();
    arg.choices
        .iter()
        .filter(|s| {
            !s.is_empty() && !s.contains(char::is_control) && s.to_lowercase().starts_with(&prefix)
        })
        .map(|s| {
            if s.contains(char::is_whitespace) || quote.is_some() {
                let q = quote.unwrap_or('"');
                format!("{}{q}{s}{q}", &input[..start])
            } else {
                format!("{}{s}", &input[..start])
            }
        })
        .filter(|s| s != input)
        .collect()
}
