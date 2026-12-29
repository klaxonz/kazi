//! Input history contains submitted commands and started tasks only. Querying
//! the list never replaces a draft. Enter is an insertion, even on commands.
use super::super::{
    input::{accepted_char, Input},
    theme::sanitize_terminal,
    ui, wrap_ranges,
};
use super::{Hit, Screen};
use crossterm::event::{KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M};
use ratatui::{
    layout::{Position, Rect},
    style::Style,
    text::Line,
    Frame,
};
use std::cell::Cell;

#[derive(Clone, Copy, Default, Debug)]
enum Scope {
    #[default]
    All,
    Project,
    Session,
}

#[derive(Clone, Debug, Default)]
pub struct Recall {
    query: String,
    scope: Scope,
    commands: Option<bool>,
    project: String,
    session: String,
    // The running task may finish and start a new one. Freeze the upper
    // bound so the current selection cannot move under a pending Enter.
    limit: usize,
    matches: Vec<usize>,
    cursor: usize,
    offset: Cell<usize>,
    last: Cell<usize>,
    page: Cell<usize>,
}

impl Recall {
    pub fn new(screen: &Screen) -> Self {
        let mut panel = Self {
            project: screen.cwd.clone(),
            session: screen.session_name.clone(),
            limit: screen.input.history.len(),
            ..Self::default()
        };
        panel.filter(&screen.input);
        panel
    }

    fn filter(&mut self, input: &Input) {
        let query = self.query.to_lowercase();
        self.matches = input
            .history
            .iter()
            .take(self.limit)
            .enumerate()
            .rev()
            .filter(|(_, entry)| match self.scope {
                Scope::All => true,
                Scope::Project => entry.project == self.project && !entry.project.is_empty(),
                Scope::Session => entry.session == self.session && !entry.session.is_empty(),
            })
            .filter(|(_, entry)| self.commands.is_none_or(|command| command == entry.command))
            .filter(|(_, entry)| query.is_empty() || entry.text.to_lowercase().contains(&query))
            .map(|(i, _)| i)
            .collect();
        self.select(0);
    }

    pub fn select(&mut self, index: usize) {
        self.cursor = index.min(self.matches.len().saturating_sub(1));
        self.offset.set(0);
    }

    pub fn step(&mut self, delta: isize) {
        self.select(self.cursor.saturating_add_signed(delta));
    }

    pub fn scroll(&self, delta: isize) {
        self.offset.set(
            self.offset
                .get()
                .saturating_add_signed(delta)
                .min(self.last.get()),
        );
    }

    pub fn paste(&mut self, text: &str, input: &Input) {
        self.query
            .push_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
        self.filter(input);
    }

    pub fn key(&mut self, key: KeyEvent, input: &mut Input) -> bool {
        match (key.code, key.modifiers) {
            (K::Esc, M::NONE) => return true,
            (K::Enter, M::NONE) if key.kind == KeyEventKind::Press => {
                if let Some(entry) = self
                    .matches
                    .get(self.cursor)
                    .and_then(|&i| input.history.get(i))
                {
                    let text = entry.text.clone();
                    input.cancel_history();
                    input.insert_str(&text);
                    return true;
                }
            }
            (K::Up, M::NONE) => self.step(-1),
            (K::Down, M::NONE) => self.step(1),
            (K::PageUp, M::NONE) => self.scroll(-(self.page.get() as isize)),
            (K::PageDown, M::NONE) => self.scroll(self.page.get() as isize),
            (K::Tab, M::NONE) if key.kind == KeyEventKind::Press => {
                self.scope = match self.scope {
                    Scope::All => Scope::Project,
                    Scope::Project => Scope::Session,
                    Scope::Session => Scope::All,
                };
                self.filter(input);
            }
            (K::F(2), M::NONE) if key.kind == KeyEventKind::Press => {
                self.commands = match self.commands {
                    None => Some(false),
                    Some(false) => Some(true),
                    Some(true) => None,
                };
                self.filter(input);
            }
            (K::Char('u'), M::CONTROL) => {
                self.query.clear();
                self.filter(input);
            }
            (K::Backspace, M::NONE) => {
                self.query.pop();
                self.filter(input);
            }
            (code, mods) => {
                if let Some(ch) = accepted_char(&code, mods) {
                    self.query.push(ch);
                    self.filter(input);
                }
            }
        }
        false
    }

    fn keys(&self, width: u16) -> &'static str {
        match (self.matches.is_empty(), width) {
            (true, _) => "Tab scope · F2 type · Esc back",
            (_, 0..=54) => "Enter insert · Tab scope · F2 type · Esc back",
            (_, 55..=78) => "Enter insert · Tab scope · F2 type · PgDn preview · Esc back",
            _ => "Enter insert · Tab scope · F2 type · PgUp/PgDn preview · Ctrl+U clear · Esc back",
        }
    }

    pub fn shortcut(&self, hit: Hit, position: Position, screen: &Screen) -> Option<KeyEvent> {
        ui::shortcut_event(
            hit.footer,
            screen.theme,
            self.keys(hit.footer.width),
            position,
        )
    }
}

pub(super) fn draw(frame: &mut Frame, area: Rect, screen: &Screen, panel: &Recall) -> Option<Hit> {
    if area.width < 16 || area.height < 6 {
        return None;
    }
    let theme = screen.theme;
    let count = panel.matches.len();
    let scope = match panel.scope {
        Scope::All => "All",
        Scope::Project => "Project",
        Scope::Session => "Session",
    };
    let kind = match panel.commands {
        None => "Any",
        Some(true) => "Commands",
        Some(false) => "Messages",
    };
    let page = ui::Collection::draw(
        frame,
        area,
        theme,
        ui::ListSpec {
            title: "Input history",
            meta: &format!("{scope} / {kind}   {count}"),
            filter: true,
            preview: if count == 0 { 0 } else { 8 },
            footer: 1,
        },
    );
    ui::draw_field(
        frame,
        page.query,
        theme,
        "Find",
        &panel.query,
        "Search messages and commands",
    );
    let choices = ui::Choices::new(page.list, panel.cursor, count, panel.limit);
    if count == 0 {
        frame.render_widget(
            Line::styled(" No matching input", theme.body()),
            ui::row(page.list, 0),
        );
    }
    for (index, &id) in panel
        .matches
        .iter()
        .enumerate()
        .skip(choices.first)
        .take(choices.shown)
    {
        let Some(entry) = screen.input.history.get(id) else {
            continue;
        };
        let label = if entry.command { "Command" } else { "Message" };
        let text = sanitize_terminal(&entry.text).replace('\n', theme.glyph(" ↵ ", " / "));
        let width = usize::from(page.list.width);
        frame.render_widget(
            ui::list_row(
                &text,
                label,
                width.saturating_sub(13),
                index == panel.cursor,
                width,
                theme,
            ),
            choices.row(index),
        );
    }
    if let Some(entry) = panel
        .matches
        .get(panel.cursor)
        .and_then(|&i| screen.input.history.get(i))
        .filter(|_| !page.detail.is_empty())
    {
        let header = u16::from(page.detail.height >= 3);
        let body = ui::band(page.detail, header, page.detail.height);
        let mut lines = Vec::new();
        for line in sanitize_terminal(&entry.text)
            .replace('\t', "    ")
            .split('\n')
        {
            let chars: Vec<_> = line.chars().collect();
            for (a, b) in wrap_ranges(&chars, usize::from(body.width)) {
                lines.push(chars[a..b].iter().collect::<String>());
            }
        }
        let height = usize::from(body.height);
        panel.last.set(lines.len().saturating_sub(height));
        panel.page.set(height.max(1));
        panel.scroll(0);
        let first = panel.offset.get();
        if header != 0 {
            let source = if entry.session.is_empty() {
                "Earlier input".to_owned()
            } else {
                sanitize_terminal(&entry.session)
            };
            let range = if lines.len() > height {
                format!("{}–{} / {}   ", first + 1, first + height, lines.len())
            } else {
                String::new()
            };
            frame.render_widget(
                Line::styled(format!("{range}{source}"), Style::default().fg(theme.dim)),
                ui::row(page.detail, 0),
            );
        }
        for (i, line) in lines.iter().skip(first).take(height).enumerate() {
            frame.render_widget(
                Line::styled(line.as_str(), theme.body()),
                ui::row(body, i as u16),
            );
        }
    }
    super::draw_shortcuts(frame, page.footer, theme, panel.keys(page.footer.width));
    Some(Hit::choices(choices, page.footer, Some(page.detail)))
}

#[test]
fn filters_never_insert_until_enter_or_follow_a_new_task() {
    use crate::agent::{console::HistoryEntry, tui::tests::test_screen};
    let mut s = test_screen();
    s.input = Input::default();
    let entry = HistoryEntry {
        text: "alpha\n中文".into(),
        project: s.cwd.clone(),
        session: s.session_name.clone(),
        command: false,
    };
    s.input.remember("legacy");
    s.input.remember(entry.clone());
    s.input.remember(HistoryEntry {
        text: "other project".into(),
        project: "other".into(),
        session: "other".into(),
        ..entry.clone()
    });
    s.input.remember(HistoryEntry {
        text: "other chat".into(),
        session: "other".into(),
        ..entry.clone()
    });
    s.input.remember(HistoryEntry {
        text: "/exit".into(),
        command: true,
        ..entry
    });
    s.input.insert_str("ab");
    s.input.left();
    let mut p = Recall::new(&s);
    s.input.remember("arrived later");
    assert_eq!(p.matches.len(), 5);
    p.key(K::Tab.into(), &mut s.input);
    assert_eq!(p.matches, [4, 3, 1]);
    p.key(K::Tab.into(), &mut s.input);
    assert_eq!(p.matches, [4, 1]);
    p.key(K::F(2).into(), &mut s.input);
    assert_eq!(p.matches, [1]);
    p.key(K::F(2).into(), &mut s.input);
    assert_eq!(p.matches, [4]);
    assert!(p.key(K::Esc.into(), &mut s.input));
    assert_eq!(s.input.saved_draft(), ("ab", 1));
    let mut p = Recall::new(&s);
    p.paste("ALPHA\r\n中", &s.input);
    assert_eq!(p.matches, [1]);
    assert!(p.key(K::Enter.into(), &mut s.input));
    assert_eq!(s.input.text, "aalpha\n中文b");
    assert!(s.input.undo());
    assert_eq!(s.input.saved_draft(), ("ab", 1));
}
