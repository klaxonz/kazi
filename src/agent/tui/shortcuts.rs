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

const CHAT: &[(K, M, Action)] = &[
    (K::F(1), M::NONE, Help),
    (K::F(2), M::NONE, Settings),
    (K::F(3), M::NONE, NextHit),
    (K::F(3), M::SHIFT, PreviousHit),
    (K::F(4), M::NONE, Agents),
    (K::F(5), M::NONE, Tasks),
    (K::F(6), M::NONE, Recall),
    (K::F(7), M::NONE, Expand),
    (K::F(8), M::NONE, Fold),
    (K::F(9), M::NONE, Stash),
    (K::F(10), M::NONE, Prepend),
    (K::F(11), M::NONE, Dashboard),
    (K::Char('p'), M::CONTROL, Permissions),
    (K::Char('t'), M::CONTROL, Models),
    (K::Char('n'), M::CONTROL, NewChat),
    (K::Char('r'), M::CONTROL, Sessions),
    (K::Char('f'), M::CONTROL, Search),
    (K::Char('k'), M::CONTROL, Palette),
    (K::Char('b'), M::CONTROL, Sidebar),
    (K::Char('o'), M::CONTROL, Details),
    (K::Char('s'), M::ALT, Summaries),
    (K::Char('g'), M::CONTROL, Result),
    (K::Up, M::ALT, Queue),
];

pub(super) fn chat(key: KeyEvent) -> Option<Action> {
    CHAT.iter()
        .find(|&&(code, mods, _)| (key.code, key.modifiers) == (code, mods))
        .map(|&(_, _, action)| action)
}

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
        for &(code, mods, action) in CHAT {
            let label = match (code, mods) {
                (K::Char(c), M::CONTROL) => format!("Ctrl+{}", c.to_ascii_uppercase()),
                (K::F(n), M::NONE) => format!("F{n}"),
                (K::F(n), M::SHIFT) => format!("Shift+F{n}"),
                (K::Char(c), M::ALT) => format!("Alt+{}", c.to_ascii_uppercase()),
                (K::Up, M::ALT) => "Alt+Up".into(),
                _ => panic!("missing shortcut label for {action:?}"),
            };
            assert!(
                help.split([' ', '/']).any(|key| key == label),
                "missing {label} in F1"
            );
            assert!(seen.insert((code, mods)));
            assert_eq!(chat(KeyEvent::new(code, mods)), Some(action));
            assert_eq!(chat(KeyEvent::new(code, mods | M::CONTROL | M::ALT)), None);
        }
        for c in ['a', 'e', 'l', 'u', 'w', 'x'] {
            assert_eq!(chat(KeyEvent::new(K::Char(c), M::CONTROL)), None);
        }
    }
}
