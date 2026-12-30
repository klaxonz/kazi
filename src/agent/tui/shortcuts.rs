//! Work-area shortcuts. Modals dispatch first. Only bare keys and exact
//! modifiers match here so AltGr text and modified navigation stay local.
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M};

use super::{overlay::Overlay, settings::SettingsPanel, Screen};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
    Help,
    Settings,
    NextHit,
    PreviousHit,
    Agents,
    Tasks,
    Permissions,
    Models,
    NewChat,
    Sessions,
    Search,
    Palette,
    Sidebar,
    Details,
    Dashboard,
    Summaries,
    Result,
    Queue,
    Recall,
    Expand,
    Fold,
    Stash,
    Prepend,
}

use Action::*;

pub(super) const CHAT: &[(&str, &str, Action)] = &[
    ("chat.help", "F1", Help),
    ("chat.settings", "F2", Settings),
    ("chat.next_hit", "F3", NextHit),
    ("chat.previous_hit", "Shift+F3", PreviousHit),
    ("chat.agents", "F4", Agents),
    ("chat.tasks", "F5", Tasks),
    ("chat.recall", "F6", Recall),
    ("chat.expand", "F7", Expand),
    ("chat.fold", "F8", Fold),
    ("chat.stash", "F9", Stash),
    ("chat.prepend", "F10", Prepend),
    ("chat.dashboard", "F11", Dashboard),
    ("chat.permissions", "Ctrl+P", Permissions),
    ("chat.models", "Ctrl+T", Models),
    ("chat.new_chat", "Ctrl+N", NewChat),
    ("chat.sessions", "Ctrl+R", Sessions),
    ("chat.search", "Ctrl+F", Search),
    ("chat.palette", "Ctrl+K", Palette),
    ("chat.sidebar", "Ctrl+B", Sidebar),
    ("chat.details", "Ctrl+O", Details),
    ("chat.summaries", "Alt+S", Summaries),
    ("chat.result", "Ctrl+G", Result),
    ("chat.queue", "Alt+Up", Queue),
];

pub(super) fn backtab(key: KeyEvent) -> bool {
    matches!(
        (key.code, key.modifiers),
        (K::BackTab, M::NONE | M::SHIFT) | (K::Tab, M::SHIFT)
    )
}

impl Screen {
    pub(super) fn open_permissions(&mut self) {
        self.push_overlay(Overlay::Settings(SettingsPanel::permissions(self.mode)));
    }

    /// Keep Tab insertion for a unique completion. With multiple choices
    /// Right inserts at the end of a draft without executing a view command.
    pub(super) fn completion_key(&mut self, key: KeyEvent) -> bool {
        if self.browse.get() {
            return false;
        }
        if key.code == K::Esc && key.modifiers.is_empty() {
            return self.dismiss_completion();
        }
        let delta = match (key.code, key.modifiers) {
            (K::Up, M::NONE) => -1,
            (K::Down | K::Tab, M::NONE) => 1,
            _ if backtab(key) => -1,
            (K::Right, M::NONE) if self.input.cursor == self.input.chars_len() => 0,
            _ => return false,
        };
        let rows = self.command_hints();
        if rows.is_empty() {
            return false;
        }
        if delta == 0 || (rows.len() == 1 && key.code == K::Tab && key.modifiers.is_empty()) {
            if key.kind == KeyEventKind::Press {
                self.fill_command(&rows[self.cmd_sel.get().min(rows.len() - 1)].0);
            }
        } else {
            self.move_command_sel(delta);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_reachable_without_stealing_modified_input() {
        let help = super::super::overlay::KEY_BINDINGS
            .iter()
            .flat_map(|(_, bindings)| bindings.iter().map(|(keys, _)| *keys))
            .collect::<Vec<_>>()
            .join(" ");
        let mut seen = std::collections::HashSet::new();
        let map = super::super::keymap::Keymap::default();
        for &(id, label, action) in CHAT {
            let event = map.key_for(id).unwrap();
            let (code, mods) = (event.code, event.modifiers);
            assert!(
                help.split([' ', '/']).any(|key| key == label),
                "missing {label} in F1"
            );
            assert!(seen.insert((code, mods)));
            assert_eq!(map.chat(KeyEvent::new(code, mods)), Some(action));
            assert_eq!(
                map.chat(KeyEvent::new(code, mods | M::CONTROL | M::ALT)),
                None
            );
        }
        for c in ['a', 'e', 'l', 'u', 'w', 'x'] {
            assert_eq!(map.chat(KeyEvent::new(K::Char(c), M::CONTROL)), None);
        }
    }
}
