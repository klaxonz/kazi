//! Plan approval is scoped to an immutable proposal, not to a row number in
//! the live progress list. The owner rechecks the version before launching.
use std::cell::{Cell, RefCell};
use std::fmt::Write;

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use serde::{Deserialize, Serialize};

use super::{input::Input, ui};

mod compare;
mod render;
#[cfg(test)]
mod tests;

type Step = (String, String);
type Selection = (usize, usize);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Book {
    versions: Vec<Version>,
    /// Plain task checklists are independent of reviewable proposal versions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<super::planning::Progress>,
    pub active: bool,
    pub approved: Option<u64>,
    pub revising: bool,
    pub authority: String,
    pub requirements: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Version {
    steps: Vec<Step>,
    requirements: Vec<String>,
    notes: Vec<Note>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    /// Inclusive, zero-based indexes in the containing version only.
    selection: Option<Selection>,
    text: String,
}

fn label(version: u64, selection: Option<Selection>) -> String {
    match selection {
        Some((a, b)) if a == b => format!("v{version} step {}", a + 1),
        Some((a, b)) => format!("v{version} steps {}-{}", a + 1, b + 1),
        None => format!("v{version}"),
    }
}

impl Book {
    pub(super) fn latest(&self) -> u64 {
        self.versions.len() as u64
    }
    pub(super) fn steps(&self) -> Vec<Step> {
        self.versions
            .last()
            .map(|v| v.steps.clone())
            .unwrap_or_default()
    }
    fn version(&self, number: u64) -> Option<&Version> {
        self.versions
            .get(usize::try_from(number.checked_sub(1)?).ok()?)
    }
    pub(super) fn matches(&self, version: u64, steps: &[Step]) -> bool {
        !steps.is_empty()
            && self.latest() == version
            && self.versions.last().is_some_and(|v| {
                v.requirements == self.requirements
                    && v.steps.iter().map(|s| &s.0).eq(steps.iter().map(|s| &s.0))
            })
    }
    pub(super) fn record(&mut self, steps: &[Step]) -> u64 {
        if !self.revising && self.matches(self.latest(), steps) {
            if let Some(v) = self.versions.last_mut() {
                v.steps.clone_from_slice(steps);
            }
        } else {
            self.versions.push(Version {
                steps: steps.to_vec(),
                requirements: self.requirements.clone(),
                notes: Vec::new(),
            });
            self.approved = None;
            self.revising = false;
        }
        self.latest()
    }
    fn editable(&self, version: u64) -> bool {
        self.active
            && !self.revising
            && self.approved.is_none()
            && self
                .version(version)
                .is_some_and(|v| self.matches(version, &v.steps))
    }
    fn prompt(&self, version: u64, approve: bool) -> Option<String> {
        if !self.editable(version) {
            return None;
        }
        let v = self.version(version)?;
        let mut text = if approve {
            format!("Approved plan v{version}. Start this version under the current tool permissions. Keep the checklist up to date.")
        } else {
            format!("Revise plan v{version}. Return the complete updated plan via todo_write. Do not implement it. Wait for approval of the new version.")
        };
        if !v.requirements.is_empty() {
            text.push_str("\n\nRequirements\n");
            text.push_str(&v.requirements.join("\n"));
        }
        let _ = write!(text, "\n\nPlan v{version}");
        for (i, (step, _)) in v.steps.iter().enumerate() {
            let _ = write!(text, "\n{}. {step}", i + 1);
        }
        if !v.notes.is_empty() {
            text.push_str("\n\nFeedback");
            for note in &v.notes {
                let _ = write!(text, "\n{} · {}", label(version, note.selection), note.text);
            }
        }
        Some(text)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Close,
    Changed,
    Revise { version: u64, prompt: String },
    Approve { version: u64, prompt: String },
}

#[derive(Clone, Copy)]
enum Hit {
    Step(usize),
    Key(KeyCode),
}

struct Confirmation {
    version: u64,
    approve: bool,
    authority: String,
    prompt: String,
}

pub(super) struct Panel {
    version: u64,
    diff: compare::Comparison,
    cursor: usize,
    anchor: usize,
    editor: Option<(Option<Selection>, Input)>,
    confirmation: Option<Confirmation>,
    hits: RefCell<ui::Targets<Hit>>,
    offset: Cell<usize>,
    page: Cell<usize>,
    limit: Cell<usize>,
    follow: Cell<bool>,
    budget: Cell<usize>,
}

impl Panel {
    pub(super) fn help_keys(&self, book: &Book) -> &'static str {
        if self.editor.is_some() {
            "Enter save note · Esc cancel edit"
        } else if self.confirmation.is_some() {
            "Enter confirm selected action · Esc back to review"
        } else if book.editable(self.version) {
            "Up/Down select step · Shift+arrows extend range · c comment on selection · g global note · r request revision · a review approval · [/] change version · PgUp/PgDn scroll · Esc close"
        } else {
            "Up/Down select step · [/] change version · PgUp/PgDn scroll · Esc close"
        }
    }

    pub(super) fn new(book: &Book) -> Self {
        Self::at(book, book.latest())
    }

    fn at(book: &Book, version: u64) -> Self {
        let diff = book
            .version(version.saturating_sub(1))
            .zip(book.version(version))
            .map(|(old, new)| compare::Comparison::between(&old.steps, &new.steps))
            .unwrap_or_default();
        Self {
            version,
            diff,
            cursor: 0,
            anchor: 0,
            editor: None,
            confirmation: None,
            hits: RefCell::default(),
            offset: Cell::new(0),
            page: Cell::new(1),
            limit: Cell::new(0),
            follow: Cell::new(false),
            budget: Cell::new(76),
        }
    }
    fn selection(&self) -> Selection {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }
    fn select(&mut self, idx: usize, extend: bool) {
        self.cursor = idx;
        if !extend {
            self.anchor = idx;
        }
        self.follow.set(true);
    }
    fn edit(&mut self, book: &Book, selection: Option<Selection>) {
        let mut input = Input::default();
        if let Some(note) = book
            .version(self.version)
            .and_then(|v| v.notes.iter().find(|n| n.selection == selection))
        {
            input.set_text(note.text.clone());
        }
        self.editor = Some((selection, input));
        self.hits.get_mut().clear();
    }
    pub(super) fn paste(&mut self, text: &str) {
        if let Some((_, input)) = &mut self.editor {
            input.insert_str(text);
        }
        self.confirmation = None;
        self.hits.get_mut().clear();
    }
    fn scroll(&self, amount: isize) {
        self.follow.set(false);
        self.offset.set(
            self.offset
                .get()
                .saturating_add_signed(amount)
                .min(self.limit.get()),
        );
    }
    pub(super) fn mouse(&mut self, event: MouseEvent, book: &mut Book) -> Action {
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll(-3),
            MouseEventKind::ScrollDown => self.scroll(3),
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                let hit = self
                    .hits
                    .get_mut()
                    .at(Position::new(event.column, event.row));
                let drag = matches!(event.kind, MouseEventKind::Drag(_));
                match hit {
                    Some(Hit::Step(i)) if self.editor.is_none() && self.confirmation.is_none() => {
                        self.select(i, drag || event.modifiers.contains(KeyModifiers::SHIFT))
                    }
                    Some(Hit::Key(code)) if !drag => {
                        return self.key(KeyEvent::new(code, KeyModifiers::NONE), book)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Action::None
    }

    pub(super) fn key(&mut self, key: KeyEvent, book: &mut Book) -> Action {
        use KeyCode::*;
        let plain = key.modifiers.is_empty() && key.kind == KeyEventKind::Press;
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        if let Some((selection, input)) = &mut self.editor {
            match key.code {
                Esc => self.editor = None,
                Enter if plain => {
                    if !book.editable(self.version) {
                        self.editor = None;
                        return Action::None;
                    }
                    let notes = &mut book.versions.last_mut().unwrap().notes;
                    let pos = notes.iter().position(|n| n.selection == *selection);
                    let value = std::mem::take(&mut input.text);
                    if value.trim().is_empty() {
                        if let Some(i) = pos {
                            notes.remove(i);
                        }
                    } else if let Some(i) = pos {
                        notes[i].text = value;
                    } else {
                        notes.push(Note {
                            selection: *selection,
                            text: value,
                        });
                    }
                    self.editor = None;
                    self.hits.get_mut().clear();
                    return Action::Changed;
                }
                _ => input.edit_key(key, self.budget.get(), false),
            }
            return Action::None;
        }
        if self.confirmation.is_some() {
            match key.code {
                Esc => self.confirmation = None,
                Enter if plain => {
                    let c = self.confirmation.take().unwrap();
                    self.hits.get_mut().clear();
                    if self.version == c.version
                        && c.authority == book.authority
                        && book.prompt(c.version, c.approve).as_ref() == Some(&c.prompt)
                    {
                        return if c.approve {
                            Action::Approve {
                                version: c.version,
                                prompt: c.prompt,
                            }
                        } else {
                            Action::Revise {
                                version: c.version,
                                prompt: c.prompt,
                            }
                        };
                    }
                }
                // Text typed into a newly opened panel must not leave a
                // confirmation armed for the Enter that follows it.
                Char(_) if key.kind == KeyEventKind::Press => self.confirmation = None,
                _ => {}
            }
            return Action::None;
        }
        let last = book
            .version(self.version)
            .map_or(0, |v| v.steps.len().saturating_sub(1));
        let extend = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            Esc => return Action::Close,
            Up => self.select(self.cursor.saturating_sub(1), extend),
            Down => self.select((self.cursor + 1).min(last), extend),
            Home => {
                self.select(0, extend);
                self.scroll(isize::MIN);
            }
            End => self.select(last, extend),
            PageUp => self.scroll(-(self.page.get() as isize)),
            PageDown => self.scroll(self.page.get() as isize),
            Char(n @ '1'..='9') if plain => {
                self.select((n as usize - '1' as usize).min(last), false)
            }
            Char(ch @ ('[' | ']')) if plain => {
                let v = if ch == '[' {
                    self.version.saturating_sub(1)
                } else {
                    self.version + 1
                };
                if book.version(v).is_some() {
                    *self = Self::at(book, v);
                }
            }
            Char(ch @ ('c' | 'g')) if plain && book.editable(self.version) => {
                self.edit(book, (ch == 'c').then(|| self.selection()))
            }
            Char(ch @ ('a' | 'r')) if plain => {
                let approve = ch == 'a';
                if !approve
                    && book
                        .version(self.version)
                        .is_some_and(|v| v.notes.is_empty())
                    && book.editable(self.version)
                {
                    self.edit(book, None);
                } else if let Some(prompt) = book.prompt(self.version, approve) {
                    self.confirmation = Some(Confirmation {
                        version: self.version,
                        approve,
                        authority: book.authority.clone(),
                        prompt,
                    });
                    self.hits.get_mut().clear();
                }
            }
            _ => {}
        }
        Action::None
    }
}
