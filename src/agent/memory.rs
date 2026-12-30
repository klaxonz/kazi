//! Personal preferences exist only after a confirmed save. The same resolver
//! drives both the management screen and the transient request context.
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

mod storage;

#[derive(Default)]
pub(super) struct Turn {
    entries: Vec<Entry>,
    request: String,
    pub(super) prompt: String,
}

impl Turn {
    pub(super) fn start(cwd: &Path, task: &str) -> Self {
        let mut prefs = Self {
            entries: load(cwd).unwrap_or_default(),
            ..Self::default()
        };
        // Attachments and explicit local command output are data.
        let request = task
            .split("\n\n[attached @")
            .next()
            .unwrap_or_default()
            .split("\n\n[User shell ·")
            .next()
            .unwrap_or_default();
        prefs.amend(request);
        prefs
    }

    pub(super) fn amend(&mut self, text: &str) {
        if !self.entries.is_empty() {
            self.request.push('\n');
            self.request.push_str(text);
            self.prompt = prompt(&self.entries, &self.request);
        }
    }
}

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Project,
    Global,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub id: u64,
    pub text: String,
    pub topic: String,
    pub scope: Scope,
    pub enabled: bool,
    pub expires: Option<String>,
    pub source: String,
}

pub(crate) fn load(cwd: &Path) -> Result<Vec<Entry>, String> {
    storage::Store::new(cwd)?.load()
}

pub(crate) fn save(cwd: &Path, previous: Option<&Entry>, entry: Entry) -> Result<(), String> {
    storage::Store::new(cwd)?.change(previous, Some(entry))
}

pub(crate) fn remove(cwd: &Path, entry: &Entry) -> Result<(), String> {
    storage::Store::new(cwd)?.change(Some(entry), None)
}

/// No repository lookup, write or inference from the conversation here. Only
/// the text being previewed is considered, and the topic remains editable.
pub(crate) fn draft(text: &str, source: &str) -> Entry {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 8];
    let id = if SystemRandom::new().fill(&mut bytes).is_ok() {
        u64::from_le_bytes(bytes)
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64
    };
    let text = text.trim();
    let topic = assignment(text).unwrap_or_else(|| inferred(text).unwrap_or_default());
    Entry {
        id: id.max(1),
        text: text.into(),
        topic: topic.into(),
        scope: Scope::Project,
        enabled: true,
        expires: None,
        source: source.trim().into(),
    }
}

fn normalized(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn assignment(text: &str) -> Option<&str> {
    let (left, right) = text.split_once('=')?;
    let key = left.trim();
    let value = right.trim();
    (!key.is_empty()
        && key.chars().count() <= 100
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || ".-_ ".contains(c))
        && !value.is_empty()
        && !value.starts_with(['=', '>']))
    .then_some(key)
}

fn inferred(text: &str) -> Option<&'static str> {
    let text = normalized(text);
    let any = |parts: &[&str]| parts.iter().any(|s| text.contains(s));
    let palette = any(&[
        "配色",
        "调色板",
        "主题色",
        "ui 颜色",
        "ui颜色",
        "界面颜色",
        "palette",
        "color scheme",
        "colour scheme",
        "theme colors",
        "theme colours",
        "ui colors",
    ]);
    let language = any(&[
        "中文回答",
        "中文回复",
        "用中文",
        "英文回答",
        "英文回复",
        "用英文",
        "用英语",
        "response language",
    ]) || (any(&["reply in ", "respond in ", "answer in "])
        && any(&[
            "english",
            "chinese",
            "french",
            "german",
            "japanese",
            "korean",
            "spanish",
            "portuguese",
            "russian",
            "italian",
            "mandarin",
            "cantonese",
        ]));
    let length = any(&[
        "简洁回答",
        "简短回答",
        "回答简短",
        "回复简洁",
        "简洁回复",
        "详细回答",
        "详细回复",
        "concise answers",
        "brief replies",
        "detailed answers",
    ]);
    // Leave a multi-topic preference independent. Users can give it a key.
    match (palette, language, length) {
        (true, false, false) => Some("ui.palette"),
        (false, true, false) => Some("language"),
        (false, false, true) => Some("style.length"),
        _ => None,
    }
}

fn key(topic: &str) -> String {
    let key = normalized(topic);
    match key.as_str() {
        "palette" | "ui palette" | "配色" | "ui配色" | "ui 配色" | "主题配色" => {
            "ui.palette".into()
        }
        "回答语言" | "回复语言" | "response language" => "language".into(),
        _ => key,
    }
}

pub(crate) fn overlaps(a: &Entry, b: &Entry) -> bool {
    (!a.topic.trim().is_empty() && key(&a.topic) == key(&b.topic))
        || normalized(&a.text) == normalized(&b.text)
}

pub(crate) fn duplicate<'a>(entries: &'a [Entry], candidate: &Entry) -> Option<&'a Entry> {
    entries
        .iter()
        .find(|e| e.id != candidate.id && e.scope == candidate.scope && overlaps(e, candidate))
}

// An expiry date is the first UTC day on which the preference is inactive.
fn expiry(s: &str) -> Option<i64> {
    if s.len() != 10
        || !s.is_ascii()
        || !s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let year: i64 = s[..4].parse().ok()?;
    let month: usize = s[5..7].parse().ok()?;
    let day: i64 = s[8..].parse().ok()?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if year == 0 || month == 0 || month > 12 || !(1..=lengths[month - 1]).contains(&day) {
        return None;
    }
    let days = |y: i64| y * 365 + y / 4 - y / 100 + y / 400;
    Some(days(year - 1) - days(1969) + lengths[..month - 1].iter().sum::<i64>() + day - 1)
}

pub(crate) fn validate(entry: &Entry) -> Result<(), String> {
    if entry.id == 0 {
        return Err("Invalid preference ID.".into());
    }
    if entry.text.trim().is_empty()
        || entry.text.chars().count() > 4096
        || entry
            .text
            .chars()
            .any(|c| c.is_control() && c != '\t' && c != '\n')
    {
        return Err("Enter a preference of 1–4096 characters without control codes.".into());
    }
    if entry.topic.chars().count() > 100 || entry.topic.contains(char::is_control) {
        return Err("Topic must be a single line of at most 100 characters.".into());
    }
    if entry.source.trim().is_empty()
        || entry.source.chars().count() > 180
        || entry.source.contains(char::is_control)
    {
        return Err("Invalid preference source.".into());
    }
    if entry
        .expires
        .as_deref()
        .is_some_and(|d| expiry(d).is_none())
    {
        return Err("Invalid expiry. Use a real date in YYYY-MM-DD format.".into());
    }
    Ok(())
}

fn expired(entry: &Entry) -> bool {
    let Some(date) = &entry.expires else {
        return false;
    };
    let today = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400;
    expiry(date).is_none_or(|d| d <= today as i64)
}

// Do not treat a short key such as "ui" as a mention inside "build".
fn mentions(text: &str, topic: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    text.match_indices(topic).any(|(i, _)| {
        (!topic.starts_with(part) || !text[..i].ends_with(part))
            && (!topic.ends_with(part) || !text[i + topic.len()..].starts_with(part))
    })
}

fn overridden(entry: &Entry, turn: &str) -> bool {
    const TEMPORARY: &[&str] = &[
        "本次",
        "这次",
        "本轮",
        "这一轮",
        "this time",
        "this turn",
        "just for now",
    ];
    if turn.trim().is_empty() {
        return false;
    }
    let topic = key(&entry.topic);
    let text = normalized(turn);
    let temporary = TEMPORARY.iter().any(|marker| mentions(&text, marker));
    if temporary
        && ["忽略所有偏好", "忽略全部偏好", "ignore all preferences"]
            .iter()
            .any(|marker| text.contains(marker))
    {
        return true;
    }
    if topic.is_empty() {
        return false;
    }
    turn.split(['\n', ';', '；', '，', ',', '。'])
        .any(|clause| {
            let clause = normalized(clause);
            let local = clause.trim_start_matches([':', '：']);
            let local = TEMPORARY
                .iter()
                .find_map(|prefix| local.strip_prefix(prefix))
                .unwrap_or(local)
                .trim_start_matches([' ', ':', '：']);
            assignment(local).is_some_and(|k| key(k) == topic)
                || (temporary
                    && (inferred(local) == Some(topic.as_str())
                        || mentions(local, &topic)
                        || mentions(local, &normalized(&entry.topic))))
        })
}

pub(crate) fn status(entries: &[Entry], entry: &Entry, turn: &str) -> &'static str {
    if !entry.enabled {
        "Disabled"
    } else if expired(entry) {
        "Expired"
    } else if overridden(entry, turn) {
        "This turn"
    } else if entry.scope == Scope::Global
        && entries
            .iter()
            .any(|p| p.scope == Scope::Project && p.enabled && !expired(p) && overlaps(p, entry))
    {
        "Project wins"
    } else {
        "Active"
    }
}

pub(crate) fn prompt(entries: &[Entry], turn: &str) -> String {
    let mut text = String::new();
    let mut added = Vec::<&Entry>::new();
    for entry in entries {
        if status(entries, entry, turn) != "Active" || added.iter().any(|e| overlaps(e, entry)) {
            continue;
        }
        if text.is_empty() {
            text.push_str("Personal preferences explicitly saved by the user. The user's explicit requirements for this turn take priority. Follow applicable project instructions and permissions.");
        }
        let scope = match entry.scope {
            Scope::Project => "Project",
            Scope::Global => "Global",
        };
        text.push_str(&format!(
            "\n- [{scope}] {}",
            entry.text.trim().replace('\n', "\n  ")
        ));
        added.push(entry);
    }
    text
}
