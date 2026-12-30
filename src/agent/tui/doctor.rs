//! Terminal diagnostics consume decoded events before chat can act on them.
//! Store only categories and known chords, never the typed or pasted payload.
mod render;
#[cfg(test)]
mod tests;

use super::{
    clipboard,
    keymap::Keymap,
    theme::{Theme, ThemeName},
    ui,
};
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
};
use ratatui::layout::Position;
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Eq, PartialEq)]
enum View {
    Overview,
    Input,
    Preview,
}
struct Row {
    title: &'static str,
    status: &'static str,
    detail: String,
}
impl Row {
    fn new(title: &'static str, status: &'static str, detail: impl Into<String>) -> Self {
        Self {
            title,
            status,
            detail: detail.into(),
        }
    }
}
pub(super) struct Panel {
    hits: RefCell<ui::Targets<KeyCode>>,
    offset: Cell<usize>,
    page: Cell<usize>,
    limit: Cell<usize>,
    view: View,
    rows: Vec<Row>,
    events: Vec<String>,
    report: String,
    notice: String,
    seen: std::collections::BTreeSet<&'static str>,
    preview_shown: Cell<bool>,
}
fn host() -> &'static str {
    let present = |key| std::env::var_os(key).is_some();
    if present("SSH_CONNECTION") || present("SSH_TTY") {
        "Remote session"
    } else if std::env::var("TERM_PROGRAM").is_ok_and(|v| v.eq_ignore_ascii_case("vscode")) {
        "Editor terminal (VS Code)"
    } else if present("WT_SESSION") {
        "Windows Terminal"
    } else if cfg!(windows) {
        "Windows console"
    } else {
        "Terminal"
    }
}

impl Panel {
    pub(super) fn new(map: &Keymap, t: Theme) -> Self {
        let clip = clipboard::diagnose();
        let ascii = if t.ascii() { "ASCII" } else { "Unicode" };
        let color = if t.name == ThemeName::Mono {
            "No color"
        } else if ratatui::crossterm::style::Colored::ansi_color_disabled_memoized() {
            "No color (NO_COLOR)"
        } else {
            "Color"
        };
        let (status, detail) = match map.warning() {
            Some(w) => ("Limited", w.to_owned()),
            None => (
                "OK",
                format!(
                    "{} sessions / {} commands / {} find. Use /keys for bindings.",
                    map.label("chat.sessions"),
                    map.label("chat.palette"),
                    map.label("chat.search")
                ),
            ),
        };
        let rows=vec![
            Row::new("Terminal","Unknown",format!("{} · key delivery needs a manual test.",host())),
            Row::new("Keys",status,detail),
            Row::new("Input","Manual","Try Enter, Ctrl+J, Backspace, IME and multiline paste. Missing? Check terminal shortcuts or use /keys."),
            Row::new("Clipboard",clip.status,format!("{} · {}",clip.channel,clip.advice)),
            Row::new("Display","Manual",format!("{} · {color} / {ascii}. Check alignment. Try KAZI_ASCII=1 or /theme mono.",t.name.as_str())),
        ];
        Self {
            hits: Default::default(),
            offset: Cell::new(0),
            page: Cell::new(1),
            limit: Cell::new(0),
            view: View::Overview,
            rows,
            events: Vec::new(),
            report: String::new(),
            notice: String::new(),
            seen: Default::default(),
            preview_shown: Cell::new(false),
        }
    }

    fn keys(&self) -> &'static str {
        match self.view {
            View::Overview => "i Input · r Retest · p Preview · Esc Close",
            View::Input => "Esc Back",
            View::Preview => "c Copy report · Esc Back",
        }
    }

    fn open(&mut self, view: View) {
        self.notice.clear();
        self.hits.borrow_mut().clear();
        self.offset.set(0);
        self.preview_shown.set(false);
        self.view = view;
        if view == View::Preview {
            let mut lines = vec!["Kazi terminal diagnostics".to_owned()];
            for row in &self.rows {
                lines.push(format!("{} [{}] {}", row.title, row.status, row.detail));
            }
            let seen = self.seen.iter().copied().collect::<Vec<_>>().join(", ");
            lines.push(if seen.is_empty() {
                "Events not tested".into()
            } else {
                format!("Received event types · {seen}")
            });
            self.report = lines.join("\n");
        }
    }

    fn record(&mut self, kind: &'static str, description: String) {
        self.seen.insert(kind);
        self.events.push(description);
        if self.events.len() > 18 {
            self.events.remove(0);
        }
        self.offset.set(0);
    }

    fn test_key(&mut self, k: KeyEvent, map: &Keymap) {
        use KeyCode::*;
        let m = k.modifiers;
        let mut chord = String::new();
        for (flag, name) in [
            (M::CONTROL, "Ctrl+"),
            (M::ALT, "Alt+"),
            (M::SHIFT, "Shift+"),
            (M::SUPER, "Super+"),
            (M::HYPER, "Hyper+"),
            (M::META, "Meta+"),
        ] {
            if m.contains(flag) {
                chord.push_str(name);
            }
        }
        let (kind, label, explanation) = match k.code {
            Char(c) if c.is_ascii_alphabetic() && (m == M::CONTROL || m == M::ALT) => {
                let action = match (m, c.to_ascii_lowercase()) {
                    (M::CONTROL, 'j') => "New line",
                    (M::CONTROL, 'c') => "Stop task / exit when idle",
                    (M::CONTROL, 'd') => "Delete / exit on empty draft",
                    (M::CONTROL, 'a') => "Start of draft",
                    (M::CONTROL, 'e') => "End of draft",
                    (M::CONTROL, 'w') => "Delete previous word",
                    (M::CONTROL, 'x') => "Delete to end",
                    (M::CONTROL, 'y') => "Redo",
                    (M::CONTROL, 'z') => "Undo",
                    (M::CONTROL, 'u') => "Delete to start",
                    (M::CONTROL, 'v') => "Terminal paste or key",
                    (M::ALT, 'b') => "Ask aside",
                    (M::ALT, 'm') => "Send mode",
                    _ => "No matching chat shortcut",
                };
                ("Shortcut", c.to_ascii_uppercase().to_string(), action)
            }
            Char(c) => {
                let cjk = matches!(c,'\u{3400}'..='\u{9fff}'|'\u{3000}'..='\u{30ff}'|'\u{20000}'..='\u{323af}');
                if cjk {
                    ("CJK", "Text".into(), "CJK · committed text")
                } else {
                    ("Text", "Text".into(), "Committed text")
                }
            }
            Enter => (
                "Enter",
                "Enter".into(),
                if super::input::is_newline(k.code, m) {
                    "New line"
                } else {
                    "Send · Ctrl+M may look identical"
                },
            ),
            Backspace if m == M::CONTROL => {
                ("Backspace", "Backspace".into(), "Delete previous word")
            }
            Backspace => (
                "Backspace",
                "Backspace".into(),
                "Erase · Ctrl+H may look identical",
            ),
            Tab => ("Tab", "Tab".into(), "Complete · Ctrl+I may look identical"),
            F(n) => ("Function", format!("F{n}"), "Function key"),
            _ => (
                "Other",
                format!("{:?}", k.code),
                "Navigation or special key",
            ),
        };
        chord.push_str(&label);
        let bindings = map.actions_for(k);
        let what = if bindings.is_empty() {
            explanation.to_owned()
        } else {
            bindings.join(" / ")
        };
        self.record(kind, format!("{chord}   {what}"));
    }

    fn scroll(&self, delta: isize) {
        self.offset.set(
            self.offset
                .get()
                .saturating_add_signed(delta)
                .min(self.limit.get()),
        );
    }

    /// Return true only for a deliberate exit from the outermost page.
    pub(super) fn event(&mut self, event: Event, map: &Keymap, t: Theme) -> bool {
        use KeyCode::*;
        let key = match event {
            Event::Paste(s) if self.view == View::Input => {
                let lines = s.replace("\r\n", "\n").matches(['\n', '\r']).count() + 1;
                let note = if s.trim() == "KAZI-CLIP-TEST" {
                    " · marker matched"
                } else {
                    ""
                };
                self.record(
                    if lines > 1 {
                        "Multiline paste"
                    } else {
                        "Paste"
                    },
                    format!(
                        "Paste   {lines} lines · {} characters{note}",
                        s.chars().count()
                    ),
                );
                return false;
            }
            Event::Mouse(m) => {
                match m.kind {
                    MouseEventKind::ScrollUp => self.scroll(-3),
                    MouseEventKind::ScrollDown => self.scroll(3),
                    MouseEventKind::Down(MouseButton::Left) => {
                        let hit = self.hits.borrow().at(Position::new(m.column, m.row));
                        if let Some(code) = hit {
                            return self.action(code, map, t);
                        }
                    }
                    _ => {}
                }
                return false;
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => k,
            _ => return false,
        };
        if self.view == View::Input && (key.code != Esc || !key.modifiers.is_empty()) {
            self.test_key(key, map);
            return false;
        }
        key.kind == KeyEventKind::Press && key.modifiers.is_empty() && self.action(key.code, map, t)
    }
    fn action(&mut self, code: KeyCode, map: &Keymap, t: Theme) -> bool {
        self.apply(code, map, t, clipboard::copy_to_clipboard)
    }

    fn apply(
        &mut self,
        code: KeyCode,
        map: &Keymap,
        t: Theme,
        copy: impl FnOnce(&str) -> Result<String, String>,
    ) -> bool {
        use KeyCode::*;
        match (self.view, code) {
            (View::Overview, Esc) => return true,
            (_, Esc) => self.open(View::Overview),
            (View::Overview, Char('i')) => self.open(View::Input),
            (View::Overview, Char('p')) => self.open(View::Preview),
            (View::Overview, Char('r')) => {
                *self = Self::new(map, t);
                self.notice = "Retested · input log cleared".into();
            }
            (View::Preview, Char('c')) if self.preview_shown.get() => {
                self.offset.set(0);
                self.notice = match copy(&self.report) {
                    Ok(_) => "Report sent · paste to verify".into(),
                    Err(_) => "Copy unavailable · use terminal selection (Shift+drag)".into(),
                };
            }
            (_, Up) => self.scroll(-1),
            (_, Down) => self.scroll(1),
            (_, PageDown) => self.scroll(self.page.get().max(1) as isize),
            (_, PageUp) => self.scroll(-(self.page.get().max(1) as isize)),
            (_, Home) => self.offset.set(0),
            (_, End) => self.offset.set(self.limit.get()),
            _ => {}
        }
        false
    }
}
