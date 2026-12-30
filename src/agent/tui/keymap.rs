//! One effective keymap for physical events, pointer actions and labels.
//! Validate the complete set before writing anything or changing dispatch.
use std::collections::BTreeMap;
use std::fmt::Write;

use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};

use super::{
    shortcuts::{Action, CHAT},
    Level, Screen, SessionState,
};
use crate::config::{model_settings, Config};

type Chord = (K, M);
type Overrides = BTreeMap<String, String>;

const READER: &[(&str, &str)] = &[
    ("reader.search", "Ctrl+F"),
    ("reader.next_hit", "F3"),
    ("reader.previous_hit", "Shift+F3"),
];

fn fixed(id: &str) -> bool {
    matches!(id, "chat.help" | "chat.dashboard" | "chat.queue")
}

fn parse(text: &str) -> Result<Chord, &'static str> {
    let text = text.trim().to_ascii_lowercase();
    let (mods, key) = match text.split_once('+') {
        Some(("ctrl" | "control", k)) => (M::CONTROL, k),
        Some(("alt", k)) => (M::ALT, k),
        Some(("shift", k)) => (M::SHIFT, k),
        Some(_) => return Err("Invalid modifier"),
        None => (M::NONE, text.as_str()),
    };
    if key.contains('+') {
        return Err("Invalid combination · terminal may not distinguish it");
    }
    if matches!(
        key,
        "enter"
            | "return"
            | "esc"
            | "escape"
            | "tab"
            | "backtab"
            | "space"
            | "backspace"
            | "delete"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "["
    ) {
        return Err("Reserved navigation or input key");
    }
    if let Some(num) = key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        if num == 1 || num == 11 {
            return Err("Reserved global key");
        }
        if (2..=12).contains(&num) && (mods == M::NONE || mods == M::SHIFT) {
            return Ok((K::F(num), mods));
        }
        return Err("Invalid function key");
    }
    if key.len() != 1
        || !key.as_bytes()[0].is_ascii_alphabetic()
        || !(mods == M::CONTROL || mods == M::ALT)
    {
        return Err("Invalid key · use Alt+letter, Ctrl+letter, F2-F10, F12 or Shift+Fn");
    }
    let ch = key.as_bytes()[0] as char;
    if mods == M::CONTROL && matches!(ch, 'h' | 'i' | 'm') {
        return Err("Reserved · terminal cannot distinguish Backspace, Tab or Enter");
    }
    // Draft navigation, stop/exit, paste, undo, delivery and BTW controls
    // have dedicated owners outside the rebindable action tables.
    if (mods == M::CONTROL && "acdejluvwxyz".contains(ch))
        || (mods == M::ALT && "abcmpux".contains(ch))
    {
        return Err("Reserved editing or workspace key");
    }
    Ok((K::Char(ch), mods))
}

fn label((code, mods): Chord) -> String {
    let prefix = if mods == M::CONTROL {
        "Ctrl+"
    } else if mods == M::ALT {
        "Alt+"
    } else if mods == M::SHIFT {
        "Shift+"
    } else {
        ""
    };
    match code {
        K::Char(ch) => format!("{prefix}{}", ch.to_ascii_uppercase()),
        K::F(n) => format!("{prefix}F{n}"),
        K::Up => "Alt+Up".into(),
        _ => unreachable!(),
    }
}

#[derive(Clone, Debug)]
struct Binding {
    id: &'static str,
    original: &'static str,
    default: Chord,
    chord: Chord,
    name: String,
    action: Option<Action>,
}
impl Binding {
    fn new(id: &'static str, original: &'static str, action: Option<Action>) -> Self {
        let chord = match original {
            "F1" => (K::F(1), M::NONE),
            "F11" => (K::F(11), M::NONE),
            "Alt+Up" => (K::Up, M::ALT),
            _ => parse(original).expect("built-in shortcut"),
        };
        Self {
            id,
            original,
            default: chord,
            chord,
            name: original.into(),
            action,
        }
    }
    fn scope(&self) -> &str {
        if self.action.is_some() {
            "chat"
        } else {
            "reader"
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Keymap {
    entries: Vec<Binding>,
    warning: Option<String>,
}

impl Default for Keymap {
    fn default() -> Self {
        let entries = CHAT
            .iter()
            .map(|&(id, name, action)| Binding::new(id, name, Some(action)))
            .chain(
                READER
                    .iter()
                    .map(|&(id, name)| Binding::new(id, name, None)),
            )
            .collect();
        Self {
            entries,
            warning: None,
        }
    }
}

fn overrides(cfg: &Config) -> Result<Overrides, String> {
    let mut out = Overrides::new();
    let Some(raw) = &cfg.ui.keys else {
        return Ok(out);
    };
    let table = raw.as_table().ok_or("Invalid key table")?;
    let mut add = |id: String, v: &toml::Value| -> Result<(), String> {
        let value = v.as_str().ok_or("Invalid key · expected a string")?;
        if out.insert(id, value.into()).is_some() {
            return Err("Conflict · duplicate action".into());
        }
        Ok(())
    };
    for (name, v) in table {
        if let Some(group) = v.as_table() {
            for (action, value) in group {
                add(format!("{name}.{action}"), value)?;
            }
        } else {
            add(name.clone(), v)?;
        }
    }
    Ok(out)
}

impl Keymap {
    fn resolve(values: &Overrides) -> Result<Self, String> {
        let mut map = Self::default();
        for (id, name) in values {
            let b = map
                .entries
                .iter_mut()
                .find(|b| b.id == id)
                .ok_or("Invalid action · see /keys")?;
            if fixed(id) {
                return Err(format!("Reserved · {id} is fixed"));
            }
            b.chord = parse(name).map_err(|why| format!("{why} · {id}"))?;
            b.name = label(b.chord);
        }
        for (i, b) in map.entries.iter().enumerate() {
            if let Some(other) = map.entries[..i]
                .iter()
                .find(|other| other.scope() == b.scope() && other.chord == b.chord)
            {
                return Err(format!("Conflict · {} · {} and {}", b.name, other.id, b.id));
            }
        }
        Ok(map)
    }

    pub(super) fn from_config(cfg: &Config) -> Self {
        overrides(cfg)
            .and_then(|values| Self::resolve(&values))
            .unwrap_or_else(|why| Self {
                warning: Some(format!(
                    "Invalid [ui.keys] · {why} · Defaults active · /keys reset"
                )),
                ..Self::default()
            })
    }
    pub(super) fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub(super) fn chat(&self, key: KeyEvent) -> Option<Action> {
        self.entries
            .iter()
            .find(|b| b.action.is_some() && b.chord == (key.code, key.modifiers))
            .and_then(|b| b.action)
    }

    /// The reader still owns its local navigation and text editor. Translate
    /// only a matched physical binding, masking displaced defaults.
    pub(super) fn reader(&self, mut key: KeyEvent) -> Option<KeyEvent> {
        let chord = (key.code, key.modifiers);
        let mut displaced = key.code == K::F(3);
        for b in self.entries.iter().filter(|b| b.action.is_none()) {
            if b.chord == chord {
                (key.code, key.modifiers) = b.default;
                return Some(key);
            }
            displaced |= b.default == chord;
        }
        (!displaced).then_some(key)
    }

    pub(super) fn actions_for(&self, key: KeyEvent) -> Vec<&'static str> {
        self.entries
            .iter()
            .filter(|b| b.chord == (key.code, key.modifiers))
            .map(|b| b.id)
            .collect()
    }

    pub(super) fn key_for(&self, id: &str) -> Option<KeyEvent> {
        self.entries
            .iter()
            .find(|b| b.id == id)
            .map(|b| KeyEvent::new(b.chord.0, b.chord.1))
    }
    pub(super) fn label(&self, id: &str) -> &str {
        self.entries
            .iter()
            .find(|b| b.id == id)
            .map_or("", |b| b.name.as_str())
    }
    pub(super) fn command(&self, name: &str) -> Option<&str> {
        let id = match name.trim_start_matches('/') {
            "help" => "chat.help",
            "settings" => "chat.settings",
            "agents" => "chat.agents",
            "tasks" => "chat.tasks",
            "permission" => "chat.permissions",
            "model" => "chat.models",
            "new" => "chat.new_chat",
            "sessions" | "resume" => "chat.sessions",
            "find" => "chat.search",
            "sidebar" => "chat.sidebar",
            "details" | "verbose" => "chat.details",
            "thinking" => "chat.summaries",
            "dashboard" => "chat.dashboard",
            "last" => "chat.result",
            "queue" => "chat.queue",
            _ => return None,
        };
        Some(self.label(id))
    }

    /// Tokenize once: remapping F2 must not rewrite F20 or turn a swap
    /// into two copies of the same label.
    pub(super) fn remap(&self, scope: &str, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (i, c) in text
            .char_indices()
            .chain(std::iter::once((text.len(), '\0')))
        {
            if c.is_ascii_alphanumeric() || c == '+' {
                continue;
            }
            let part = &text[at..i];
            let replacement = self
                .entries
                .iter()
                .find(|b| b.scope() == scope && b.original == part);
            out.push_str(replacement.map_or(part, |b| b.name.as_str()));
            if i < text.len() {
                out.push(c);
            }
            at = i + c.len_utf8();
        }
        out
    }

    fn report(&self) -> String {
        let mut text=String::from("/keys set chat.sessions Alt+R\n/keys reset [scope.action]    /keys reload\n\nUse F1 or a slash command if the terminal intercepts a key.\n");
        if let Some(w) = self.warning() {
            let _ = writeln!(text, "\n{w}");
        }
        for scope in ["chat", "reader"] {
            let _ = writeln!(text, "\n{scope} · action          active      default");
            for b in self.entries.iter().filter(|b| b.scope() == scope) {
                let fixed = if fixed(b.id) { "  fixed" } else { "" };
                let _ = writeln!(text, "{:<23} {:<11} {}{fixed}", b.id, b.name, b.original);
            }
        }
        text
    }
}

impl Screen {
    pub(super) fn reload_keymap(&mut self, sess: &mut SessionState) {
        if let Some(path) = &sess.config_file {
            match crate::config::load(Some(path)) {
                Ok((cfg, _)) => sess.cfg.ui.keys = cfg.ui.keys,
                Err(_) => {
                    self.push_notice(
                        Level::Warn,
                        "Could not read configuration · shortcuts unchanged",
                    );
                    return;
                }
            }
        }
        self.keymap = Keymap::from_config(&sess.cfg);
        if let Some(w) = self.keymap.warning().map(str::to_owned) {
            self.push_notice(Level::Warn, w);
        }
    }

    pub(super) fn keys_command(&mut self, args: &str, sess: &mut SessionState) {
        let words: Vec<_> = args.split_whitespace().collect();
        match words.as_slice() {
            [] | ["list"] => self.report("Keyboard shortcuts", self.keymap.report()),
            ["reload"] => self.reload_keymap(sess),
            ["reset"] | ["reset", _] | ["set", _, _] => {
                if let Err(why) = self.change_keys(&words, sess) {
                    self.push_notice(Level::Warn, format!("{why} · /keys reset"));
                }
            }
            _ => self.push_notice(
                Level::Warn,
                "Invalid · /keys set chat.sessions Alt+R · /keys reset [scope.action]",
            ),
        }
    }

    fn change_keys(&mut self, words: &[&str], sess: &mut SessionState) -> Result<(), String> {
        let disk = if let Some(path) = &sess.config_file {
            Some(
                crate::config::load(Some(path))
                    .map_err(|_| "Could not read configuration · shortcuts unchanged")?
                    .0,
            )
        } else {
            None
        };
        let mut values = if words.len() == 1 {
            Overrides::new()
        } else {
            overrides(disk.as_ref().unwrap_or(&sess.cfg))?
        };
        if let Some(&id) = words.get(1) {
            if !self.keymap.entries.iter().any(|b| b.id == id) {
                return Err("Invalid action · see /keys".into());
            }
            if let Some(&name) = words.get(2) {
                values.insert(id.into(), name.into());
            } else {
                values.remove(id);
            }
        }
        let next = Keymap::resolve(&values)?;
        let changes: Overrides = next
            .entries
            .iter()
            .filter(|b| b.chord != b.default)
            .map(|b| (b.id.into(), b.name.clone()))
            .collect();
        if let Some(path) = &sess.config_file {
            model_settings::save(
                &model_settings::active_path(path),
                model_settings::Choice::Keys(&changes),
            )
            .map_err(|_| "Could not save shortcuts · settings unchanged")?;
        }
        sess.cfg.ui.keys = Some(toml::Value::Table(
            changes
                .into_iter()
                .map(|(k, v)| (k, toml::Value::String(v)))
                .collect(),
        ));
        self.keymap = next;
        let mut note = if words.len() == 3 {
            let status = if sess.config_file.is_some() {
                "Key saved"
            } else {
                "Key changed"
            };
            format!("{status} · {} · {}", words[1], self.keymap.label(words[1]))
        } else {
            "Keys reset".to_owned()
        };
        if sess.config_file.is_none() {
            note.push_str(" · session only");
        }
        self.push_notice(Level::Info, note);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
