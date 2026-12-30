use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::keymap::Keymap;
use super::super::theme::{sanitize_terminal, Theme};
use super::super::ui;
use super::{clip, Hit, OutputView, ReaderKind};
use crate::agent::session;

mod layout;

#[derive(Debug, Clone)]
struct Excerpt {
    turn: usize,
    text: String,
    matched: std::ops::Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeleteTarget {
    name: String,
    memory_only: bool,
    unsent: bool,
}

impl DeleteTarget {
    fn actions(&self) -> &'static str {
        if self.memory_only {
            "Enter discard · Esc cancel"
        } else {
            "Enter delete · Esc cancel"
        }
    }
}

/// Saved-session browser (`Ctrl+R`, bare `/resume`).
#[derive(Debug, Clone, Default)]
pub struct Sessions {
    pub rows: Vec<session::SessionSummary>,
    pub filter: String,
    pub cursor: usize,
    confirm_delete: Option<DeleteTarget>,
    confirmation_clipped: Cell<bool>,
    pub deleted: Option<String>,
    pub(in crate::agent::tui) branch_request: Option<String>,
    feedback: Option<String>,
    notice: Option<String>,
    all_focus: Option<String>,
    pub preview: String,
    loading: Option<u64>,
    initial_selection: Option<String>,
    preview_for: Option<String>,
    turns: BTreeMap<String, Vec<(crate::llm::Role, String)>>,
    previews: BTreeMap<String, String>,
    snippets: BTreeMap<String, Excerpt>,
    current: String,
    memory_only: BTreeSet<String>,
    parked: BTreeSet<String>,
    pub(in crate::agent::tui) open_sessions: BTreeSet<String>,
    pending: BTreeMap<String, &'static str>,
    results: Option<Vec<usize>>,
    pattern_error: Option<String>,
    favorites: BTreeSet<String>,
    branches: BTreeMap<String, session::BranchInfo>,
    favorites_only: bool,
    project: Option<String>,
    scope: Scope,
    pub(in crate::agent::tui) running: bool,
    pub(in crate::agent::tui) rename: Option<String>,
    pub(in crate::agent::tui) parent_jump: Option<(String, Option<(usize, String)>)>,
    marked: BTreeSet<String>,
    viewed: BTreeMap<String, u64>,
    pub(in crate::agent::tui) expanded: Option<Box<OutputView>>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum Scope {
    Project,
    #[default]
    All,
    Branches,
    Archived,
    Children(String),
}

impl Sessions {
    pub(in crate::agent::tui) fn in_project(&mut self, cwd: &str, busy: bool) {
        self.running = busy;
        self.project = Some(cwd.into());
        self.rows.sort_by_key(|row| row.cwd.as_deref() != Some(cwd));
        self.filter_changed();
    }

    fn group_label(&self) -> &str {
        if self.running {
            return "Task running · preview or choose when to switch";
        }
        if self.favorites_only {
            return "Starred sessions";
        }
        match &self.scope {
            Scope::Project => "Current project",
            Scope::All => "Sessions",
            Scope::Branches => "Branches",
            Scope::Archived => "Archived sessions",
            Scope::Children(_) => "Child branches",
        }
    }

    fn manage(&mut self, key: u8) {
        let Some(row) = self.selected() else { return };
        let id = row.name.clone();
        let archive = !row.meta.archived;
        let Some(cwd) = self.project.clone() else {
            return;
        };
        if key == 12 {
            self.expanded=Some(Box::new(OutputView::report("Manage sessions",format!(
                "F5   Cycle project, branches, archive and all projects\nTab  Starred sessions\nF2   Star or unstar\nF3   Read-only preview\nF4   Branch from a question\nF6   Rename\nF7   Archive or restore\nF8   Export Markdown to {cwd}\nF9   Return to parent at branch point\nF10  List child branches\nInsert   Mark for batch archive or export\nDelete   Review deletion of selected session\nEsc  Back"
            ))));
            return;
        }
        if key == 10 {
            self.scope = Scope::Children(id);
            self.filter.clear();
            self.favorites_only = false;
            self.filter_changed();
            return;
        }
        if key == 9 {
            let Some(info) = self.branches.get(&id) else {
                self.show_error("This chat has no parent".into());
                return;
            };
            let turn = session::load(&info.parent).ok().and_then(|source| {
                let message = source.messages.get(info.parent_messages)?;
                if !message.starts_turn() {
                    return None;
                }
                let index = source.messages[..info.parent_messages]
                    .iter()
                    .filter(|m| {
                        matches!(m.role, crate::llm::Role::User | crate::llm::Role::Assistant)
                            && !m.text().is_empty()
                    })
                    .count();
                Some((index, message.text().to_string()))
            });
            self.parent_jump = Some((info.parent.clone(), turn));
            return;
        }
        if !self.turns.contains_key(&id) {
            self.show_error("Select a readable saved session".into());
            return;
        }
        if key == 6 {
            self.rename = Some(id);
            return;
        }
        if key == 0 {
            if !self.marked.remove(&id) {
                self.marked.insert(id);
            }
            self.notice = Some(format!(
                "{} marked · F7 archive/restore · F8 export",
                self.marked.len()
            ));
            return;
        }
        let ids = if self.marked.is_empty() {
            BTreeSet::from([id])
        } else {
            self.marked.clone()
        };
        let mut done = 0;
        for target in ids {
            let result = if key == 7 {
                if target == self.current {
                    Err("Switch away before archiving the active session".into())
                } else {
                    session::update_meta(&target, |m| m.archived = archive).map(|()| {
                        if let Some(r) = self.rows.iter_mut().find(|r| r.name == target) {
                            r.meta.archived = archive;
                        }
                    })
                }
            } else {
                session::export_new(&target, std::path::Path::new(&cwd))
            };
            if let Err(e) = result {
                self.show_error(format!("{done} completed · {target} · {e}"));
                return;
            }
            done += 1;
            self.marked.remove(&target);
        }
        let action = if key == 8 {
            "Exported"
        } else if archive {
            "Archived"
        } else {
            "Restored"
        };
        self.select(
            self.cursor
                .min(self.matching_rows().count().saturating_sub(1)),
        );
        self.notice = Some(format!("{action} {done}"));
    }

    #[cfg(test)]
    pub fn sample() -> Self {
        let mut browser = Self::default();
        for (name, topic, reply) in [
            (
                "gateway-retry",
                "Check the gateway timeout",
                "The backup model answered after 320 ms.",
            ),
            (
                "review-tests",
                "Review model tests",
                "The timeout test passes with the local server.",
            ),
            (
                "provider-setup",
                "Add a local model",
                "Choose a default in the model picker.",
            ),
        ] {
            let file = session::SessionFile {
                meta: Default::default(),
                version: 1,
                name: name.into(),
                system: Some("Working directory: D:/Code/kazi.".into()),
                messages: vec![
                    crate::llm::Message::user(topic),
                    crate::llm::Message::assistant(reply),
                ],
                saved_at: 0,
            };
            browser.rows.push(session::SessionSummary {
                meta: Default::default(),
                name: name.into(),
                messages: 2,
                topic: Some(topic.into()),
                cwd: session::session_cwd(&file),
                saved_at: 0,
            });
            browser.turns.insert(
                name.into(),
                vec![
                    (crate::llm::Role::User, topic.into()),
                    (crate::llm::Role::Assistant, reply.into()),
                ],
            );
            browser
                .previews
                .insert(name.into(), preview_text(name, &file));
        }
        browser.favorites.insert("gateway-retry".into());
        browser.paste("timeout");
        browser
    }

    pub fn pending(id: u64, filter: &str) -> Self {
        Self {
            loading: Some(id),
            filter: filter.to_owned(),
            ..Self::default()
        }
    }

    pub(in crate::agent::tui) fn request_selection(&mut self, name: String) {
        self.initial_selection = Some(name);
    }

    pub fn finish(&mut self, id: u64, mut ready: Self) -> bool {
        if self.loading == Some(id) {
            let feedback = ready.feedback.take();
            ready.initial_selection = self.initial_selection.take();
            ready.favorites_only = self.favorites_only;
            if ready.filter != self.filter {
                ready.filter = std::mem::take(&mut self.filter);
                ready.filter_changed();
            } else {
                ready.select(0);
            }
            ready.feedback = feedback;
            *self = ready;
            true
        } else {
            false
        }
    }

    pub(in crate::agent::tui) fn include_local(
        &mut self,
        current: &str,
        memory_only: Vec<String>,
        parked: Vec<String>,
        previous: Option<&str>,
    ) {
        self.current = current.to_owned();
        self.pending.remove(current);
        self.parked = parked.into_iter().collect();
        let changed = !memory_only.is_empty() || !self.memory_only.is_empty();
        self.rows
            .retain(|row| !self.memory_only.contains(&row.name));
        self.memory_only = memory_only.into_iter().collect();
        for row in &self.rows {
            self.memory_only.remove(&row.name);
        }
        if !self.memory_only.is_empty() {
            self.rows
                .extend(self.memory_only.iter().map(|name| session::SessionSummary {
                    meta: Default::default(),
                    name: name.clone(),
                    messages: 0,
                    topic: None,
                    cwd: None,
                    saved_at: 0,
                }));
        }
        let feedback = self.feedback.take();
        if changed {
            self.filter_changed();
        }
        if self.filter.trim().is_empty() {
            let requested = self.initial_selection.take();
            let last = requested
                .as_deref()
                .or(previous)
                .filter(|&name| name != current)
                .and_then(|name| self.matching_rows().position(|row| row.name == name))
                .or_else(|| self.matching_rows().position(|row| row.name != current))
                .unwrap_or(0);
            self.select(last);
        }
        self.feedback = feedback;
    }

    pub(in crate::agent::tui) fn selected_match(&self) -> Option<(usize, String)> {
        let found = self.snippets.get(&self.selected()?.name)?;
        Some((found.turn, found.text[found.matched.clone()].to_owned()))
    }

    fn is_memory_only(&self, name: &str) -> bool {
        self.memory_only.contains(name)
    }

    fn can_branch(&self, name: &str) -> bool {
        !self.is_memory_only(name) && self.turns.contains_key(name)
    }

    fn deletion_target(&self) -> Option<DeleteTarget> {
        let name = &self.selected()?.name;
        (name != &self.current).then(|| DeleteTarget {
            name: name.clone(),
            memory_only: self.is_memory_only(name),
            unsent: self.parked.contains(name) || self.pending.contains_key(name),
        })
    }

    pub(super) fn confirming_delete(&self) -> bool {
        self.confirm_delete.is_some()
    }

    fn footer(&self, width: u16, multiline: bool) -> String {
        if let Some(target) = &self.confirm_delete {
            return if self.confirmation_clipped.get() {
                "Esc cancel"
            } else {
                target.actions()
            }
            .into();
        }
        if let Some(reader) = &self.expanded {
            return reader.shortcuts().into();
        }
        if self.loading.is_some() {
            return "Esc close".into();
        }
        let mut first = Vec::new();
        let mut second = Vec::new();
        let selected = self.selected();
        if let Some(row) = selected {
            first.push(if self.running {
                "Enter options"
            } else if self.snippets.contains_key(&row.name) {
                "Enter jump"
            } else if row.name == self.current {
                "Enter return"
            } else {
                "Enter resume"
            });
            if !self.is_memory_only(&row.name) {
                if !self.preview.is_empty() {
                    first.push("F3 preview");
                }
                second.push(if self.favorites.contains(&row.name) {
                    "F2 unstar"
                } else {
                    "F2 star"
                });
                if self.can_branch(&row.name) {
                    second.push("F4 branch");
                }
            }
        }
        if !self.filter.is_empty() {
            first.push("Ctrl+U clear");
        }
        if self.favorites_only || self.rows.len() > self.memory_only.len() {
            second.push(if self.favorites_only {
                "Tab all"
            } else {
                "Tab stars"
            });
        }
        if let Some(row) = selected.filter(|row| row.name != self.current) {
            second.push(if self.is_memory_only(&row.name) {
                "Delete discard"
            } else {
                "Delete remove"
            });
        }
        if self.project.is_some() {
            first.push("F12 manage");
            first.push("F5 filter");
        }
        first.push("Esc close");
        let primary = first.join(" · ");
        let secondary = second.join(" · ");
        if multiline
            && !secondary.is_empty()
            && primary.width() + secondary.width() + 4 > usize::from(width)
        {
            return format!("{primary}\n{secondary}");
        }
        first.pop();
        first.extend(second);
        first.push("Esc close");
        first.join(" · ")
    }

    pub(in crate::agent::tui) fn shortcut(
        &self,
        hit: Hit,
        position: Position,
        theme: Theme,
        keymap: &Keymap,
    ) -> Option<KeyEvent> {
        if !hit.footer.contains(position)
            || self
                .expanded
                .as_ref()
                .is_some_and(|reader| reader.editing())
        {
            return None;
        }
        let mut footer = self.footer(hit.footer.width, hit.footer.height > 1);
        if self.expanded.is_some() {
            footer = keymap.remap("reader", &footer);
        }
        ui::shortcut_event(hit.footer, theme, &footer, position)
    }

    pub fn search(filter: &str) -> Self {
        let dir = match session::sessions_dir() {
            Ok(dir) => dir,
            Err(error) => {
                let mut browser = Self::default();
                browser.show_error(error.to_string());
                return browser;
            }
        };
        let records = if dir.exists() {
            session::catalog::records(&dir, false)
        } else {
            Ok(Vec::new())
        };
        match records {
            Ok(records) => {
                let mut browser = Self::from_records(records, filter, session::favorites());
                for row in &browser.rows {
                    if let Some(label) = super::super::state::pending_label(&row.name) {
                        browser.pending.insert(row.name.clone(), label);
                    }
                }
                if let Ok(dir) = session::sessions_dir() {
                    for row in &browser.rows {
                        if let Some(time) =
                            std::fs::read_to_string(dir.join(format!("{}.viewed", row.name)))
                                .ok()
                                .and_then(|s| s.parse().ok())
                        {
                            browser.viewed.insert(row.name.clone(), time);
                        }
                    }
                }
                browser
            }
            Err(error) => {
                let mut browser = Self::default();
                browser.show_error(error.to_string());
                browser
            }
        }
    }

    fn from_records(
        records: Vec<session::catalog::Record>,
        filter: &str,
        favorites: BTreeSet<String>,
    ) -> Self {
        let mut turns = BTreeMap::new();
        let mut branches = BTreeMap::new();
        let mut rows = Vec::with_capacity(records.len());
        for record in records {
            let name = record.summary.name.clone();
            // Preserve roles for lazy previews without reopening session files.
            if let Some(branch) = record.branch {
                branches.insert(name.clone(), branch);
            }
            if !record.unreadable {
                turns.insert(name, record.turns);
            }
            rows.push(record.summary);
        }
        let mut browser = Self {
            rows,
            turns,
            branches,
            favorites,
            filter: filter.to_owned(),
            ..Self::default()
        };
        browser.filter_changed();
        browser
    }

    fn filter_changed(&mut self) {
        self.snippets.clear();
        self.pattern_error = None;
        let raw = self.filter.trim_start();
        let pattern = raw.strip_prefix("--regex ");
        let query = pattern.unwrap_or(raw).trim();
        self.results = None;
        if !query.is_empty() {
            let mut matches = Vec::new();
            match session::catalog::Query::new(query, pattern.is_some()) {
                Ok(matcher) => {
                    for (index, row) in self.rows.iter().enumerate() {
                        let snippet = self.turns.get(&row.name).and_then(|turns| {
                            turns.iter().enumerate().find_map(|(turn, (_, text))| {
                                text.lines().find_map(|line| {
                                    let hit = matcher.ranges(line).next()?;
                                    let start = line[..hit.start]
                                        .char_indices()
                                        .rev()
                                        .nth(128)
                                        .map_or(0, |(i, _)| i);
                                    let end = line[hit.end..]
                                        .char_indices()
                                        .nth(128)
                                        .map_or(line.len(), |(i, _)| hit.end + i);
                                    let mut prefix = sanitize_terminal(&line[start..hit.start]);
                                    if start > 0 {
                                        prefix.insert(0, '…');
                                    }
                                    let matched = sanitize_terminal(&line[hit.clone()]);
                                    let mut suffix = sanitize_terminal(&line[hit.end..end]);
                                    if end < line.len() {
                                        suffix.push('…');
                                    }
                                    Some(Excerpt {
                                        turn,
                                        matched: prefix.len()..prefix.len() + matched.len(),
                                        text: format!("{prefix}{matched}{suffix}"),
                                    })
                                })
                            })
                        });
                        if let Some(snippet) = snippet {
                            self.snippets.insert(row.name.clone(), snippet);
                        } else if !matcher.matches(&row.name)
                            && !matcher.matches(row.title())
                            && !row
                                .cwd
                                .as_deref()
                                .is_some_and(|value| matcher.matches(value))
                            && !row
                                .topic
                                .as_deref()
                                .is_some_and(|value| matcher.matches(value))
                            && !self
                                .branches
                                .get(&row.name)
                                .is_some_and(|branch| matcher.matches(&branch.parent))
                        {
                            continue;
                        }
                        matches.push(index);
                    }
                }
                Err(error) => self.pattern_error = Some(sanitize_terminal(&error)),
            }
            if pattern.is_none() {
                if let Some(exact) = matches.iter().position(|&i| self.rows[i].name == query) {
                    matches[..=exact].rotate_right(1);
                }
            }
            self.results = Some(matches);
        }
        self.preview_for = None;
        self.select(0);
    }

    fn toggle_favorite(&mut self) {
        let Some(name) = self.selected().map(|row| row.name.clone()) else {
            return;
        };
        if self.is_memory_only(&name) {
            return;
        }
        let enabled = !self.favorites.contains(&name);
        if let Err(error) = session::set_favorite(&name, enabled) {
            self.show_error(format!("Could not save favorite · {error}"));
            return;
        }
        if enabled {
            self.favorites.insert(name.clone());
        } else {
            self.favorites.remove(&name);
            if self.favorites_only {
                self.all_focus = Some(name.clone());
            }
        }
        let last = self.matching_rows().count().saturating_sub(1);
        self.select(self.cursor.min(last));
        let status = if enabled { "Starred" } else { "Unstarred" };
        self.notice = Some(format!("{status} {}", sanitize_terminal(&name)));
    }

    fn restore_selection(&mut self, name: Option<&str>) {
        let index = name
            .and_then(|name| self.matching_rows().position(|row| row.name == name))
            .unwrap_or(0);
        self.select(index);
    }

    fn toggle_starred(&mut self) {
        let mut active = self.selected().map(|row| row.name.clone());
        if self.favorites_only {
            active = active.or_else(|| self.all_focus.take());
        } else {
            self.all_focus = active.clone();
        }
        self.favorites_only = !self.favorites_only;
        self.restore_selection(active.as_deref());
    }

    pub fn handle_browser_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release
            || (key.code == KeyCode::Enter && key.kind != KeyEventKind::Press)
        {
            return true;
        }
        if self.confirm_delete.is_some() {
            return self.handle_delete_key(key);
        }
        if self.expanded.is_some() {
            if key.code == KeyCode::Esc {
                self.expanded = None;
            }
            return key.code != KeyCode::Enter;
        }
        match key.code {
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                let active = self.selected().map(|row| row.name.clone());
                self.filter.clear();
                self.filter_changed();
                self.restore_selection(active.as_deref());
            }
            KeyCode::F(5) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                self.scope = match self.scope {
                    Scope::All => Scope::Project,
                    Scope::Project => Scope::Branches,
                    Scope::Branches => Scope::Archived,
                    _ => Scope::All,
                };
                self.favorites_only = false;
                self.select(0);
            }
            KeyCode::Insert if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                self.manage(0)
            }
            KeyCode::F(n @ (12 | 6..=10))
                if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
            {
                self.manage(n)
            }
            KeyCode::Home => self.select(0),
            KeyCode::End => {
                let last = self.matching_rows().count().saturating_sub(1);
                self.select(last);
            }
            KeyCode::F(2) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                self.toggle_favorite()
            }
            KeyCode::F(4) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                self.branch_request = self
                    .selected()
                    .filter(|row| self.can_branch(&row.name))
                    .map(|row| row.name.clone());
            }
            KeyCode::F(3)
                if key.kind == KeyEventKind::Press
                    && key.modifiers.is_empty()
                    && !self.preview.is_empty() =>
            {
                let Some(row) = self.selected() else {
                    return true;
                };
                // The side pane is intentionally a short digest. The full reader
                // must include matches outside that tail, without its clipping.
                let mut text = String::new();
                if let Some(turns) = self.turns.get(&row.name) {
                    for (role, content) in turns {
                        let label = match role {
                            crate::llm::Role::User => "you",
                            crate::llm::Role::Assistant => "kazi",
                            _ => continue,
                        };
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(label);
                        text.push('\n');
                        text.push_str(content);
                    }
                }
                if text.is_empty() {
                    text.clone_from(&self.preview);
                }
                let mut reader =
                    OutputView::document("session preview".into(), text, ReaderKind::Session)
                        .subtitle(&row.name);
                let _ = reader.search(&self.filter);
                self.expanded = Some(Box::new(reader));
            }
            KeyCode::Tab if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                self.toggle_starred()
            }
            _ => return self.handle_delete_key(key),
        }
        true
    }

    pub fn paste(&mut self, text: &str) {
        if self.confirm_delete.is_none() && self.expanded.is_none() {
            self.filter
                .push_str(&sanitize_terminal(text).replace(['\n', '\r'], " "));
            self.filter_changed();
        }
    }

    /// Format the selected preview on demand from the search snapshot.
    fn refresh_preview(&mut self) {
        let selected = self.selected();
        if selected.map(|row| row.name.as_str()) == self.preview_for.as_deref()
            && selected.is_some()
        {
            return;
        }
        let name = selected.map(|row| row.name.clone());
        let mut preview = String::new();
        if let Some(row) = selected.filter(|row| !self.is_memory_only(&row.name)) {
            if let Some(cached) = self.previews.get(&row.name) {
                preview = cached.clone();
            } else {
                let branch = self.branches.get(&row.name);
                preview = match self.turns.get(&row.name) {
                    Some(turns) => preview_turns(
                        &row.name,
                        row.cwd.as_deref(),
                        row.messages,
                        branch,
                        turns
                            .iter()
                            .rev()
                            .map(|(role, text)| (*role, text.as_str())),
                    ),
                    None => format!(
                        "{}\n(stored session could not be read)\n{} messages",
                        row.name, row.messages
                    ),
                };
                let key = row.name.clone();
                self.previews.insert(key, preview.clone());
            }
        }
        if let Some(found) = name.as_deref().and_then(|name| self.snippets.get(name)) {
            if !preview.contains(&found.text) {
                preview.insert_str(0, &format!("Match · {}\n", found.text));
            }
        }
        self.preview_for = name;
        self.preview = sanitize_terminal(&preview);
        self.expanded = None;
    }

    fn matching_rows(&self) -> impl Iterator<Item = &session::SessionSummary> {
        let indices = self.results.as_deref();
        (0..indices.map_or(self.rows.len(), |items| items.len()))
            .map(move |index| &self.rows[indices.map_or(index, |items| items[index])])
            .filter(|row| {
                if self.favorites_only {
                    return self.favorites.contains(&row.name) && !self.is_memory_only(&row.name);
                }
                match &self.scope {
                    Scope::Project => {
                        !row.meta.archived
                            && (self.is_memory_only(&row.name) || row.cwd == self.project)
                    }
                    Scope::All => !row.meta.archived,
                    Scope::Archived => row.meta.archived,
                    Scope::Branches => self.branches.contains_key(&row.name),
                    Scope::Children(parent) => self
                        .branches
                        .get(&row.name)
                        .is_some_and(|info| &info.parent == parent),
                }
            })
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if let Some(reader) = &mut self.expanded {
            reader.scroll_rows(delta * 3);
            return;
        }
        let last = self.matching_rows().count().saturating_sub(1);
        let cursor = self.cursor.saturating_add_signed(delta).min(last);
        let stopped = cursor == self.cursor && delta != 0;
        self.select(cursor);
        if stopped && self.confirm_delete.is_none() {
            self.notice = Some(
                if delta > 0 {
                    "Last session"
                } else {
                    "First session"
                }
                .into(),
            );
        }
    }

    pub fn select(&mut self, cursor: usize) {
        if self.confirm_delete.is_none() {
            self.cursor = cursor;
            self.feedback = None;
            self.notice = None;
            self.refresh_preview();
        }
    }

    pub fn selected(&self) -> Option<&session::SessionSummary> {
        self.matching_rows().nth(self.cursor)
    }

    pub fn push(&mut self, c: char) {
        self.filter.push(c);
        self.filter_changed();
    }

    pub fn pop(&mut self) {
        self.filter.pop();
        self.filter_changed();
    }

    pub fn show_error(&mut self, error: String) {
        self.expanded = None;
        self.notice = None;
        self.feedback = Some(sanitize_terminal(&error));
    }

    /// Consume Delete and all input while a named deletion is pending.
    pub fn handle_delete_key(&mut self, key: KeyEvent) -> bool {
        if self.confirm_delete.is_none() && key.code != KeyCode::Delete {
            return false;
        }
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return true;
        }
        match key.code {
            KeyCode::Delete if self.confirm_delete.is_none() => {
                if self.selected().is_some_and(|row| {
                    row.name != self.current && self.open_sessions.contains(&row.name)
                }) {
                    self.show_error(
                        "Close this session in the dashboard before deleting it.".into(),
                    );
                    return true;
                }
                self.confirm_delete = self.deletion_target();
                // A second event can arrive before the confirmation is drawn.
                self.confirmation_clipped.set(true);
                self.notice = None;
                self.feedback = None;
                if self.confirm_delete.is_none() && self.selected().is_some() {
                    self.show_error("Switch sessions before deleting the current one.".into());
                }
            }
            KeyCode::Esc => self.confirm_delete = None,
            KeyCode::Enter if !self.confirmation_clipped.get() => {
                if let Some(target) = self.confirm_delete.take() {
                    if self.deletion_target().as_ref() == Some(&target) {
                        self.delete(&target.name);
                    } else {
                        self.show_error("The selection changed. Nothing was deleted.".into());
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn delete(&mut self, name: &str) {
        // A session may disappear after the list was opened. Use the exact
        // file name so a unique prefix match cannot delete another session.
        if name == self.current || self.open_sessions.contains(name) {
            return;
        }
        let memory_only = self.is_memory_only(name);
        let result = if memory_only {
            Ok(())
        } else {
            session::delete_exact(name)
        };
        match result {
            Ok(()) => {
                self.deleted = Some(name.to_owned());
                if self.all_focus.as_deref() == Some(name) {
                    self.all_focus = None;
                }
                self.memory_only.remove(name);
                self.parked.remove(name);
                self.pending.remove(name);
                let cursor = self.cursor;
                self.rows.retain(|row| row.name != name);
                self.turns.remove(name);
                self.previews.remove(name);
                self.branches.remove(name);
                self.favorites.remove(name);
                self.snippets.remove(name);
                self.filter_changed();
                let last = self.matching_rows().count().saturating_sub(1);
                self.select(cursor.min(last));
                let action = if memory_only { "Discarded" } else { "Deleted" };
                self.notice = Some(format!("{action} {}", sanitize_terminal(name)));
            }
            Err(error) => self.show_error(format!("Could not delete `{name}`. {error}")),
        }
    }
}

/// A short, readable digest of a stored session: where it ran, when, and the
/// tail of the conversation. This is what makes the browser useful when five
/// sessions share the same generic `chat-*` name.
#[cfg(test)]
fn preview_text(name: &str, file: &session::SessionFile) -> String {
    preview_turns(
        name,
        session::session_cwd(file).as_deref(),
        file.messages.len(),
        None,
        file.messages
            .iter()
            .rev()
            .map(|message| (message.role, message.text())),
    )
}

fn preview_turns<'a>(
    name: &str,
    cwd: Option<&str>,
    count: usize,
    branch: Option<&session::BranchInfo>,
    turns: impl Iterator<Item = (crate::llm::Role, &'a str)>,
) -> String {
    let cwd = sanitize_terminal(cwd.unwrap_or("Folder unknown"));
    let mut out = format!(
        "{name}\n{cwd}\n{count} message{}\n",
        if count == 1 { "" } else { "s" }
    );
    if let Some(branch) = branch {
        out.push_str(&format!(
            "From {} · {} message{} copied · {}\n",
            clip(&sanitize_terminal(&branch.parent), 40),
            branch.parent_messages,
            if branch.parent_messages == 1 { "" } else { "s" },
            age(branch.branched_at)
        ));
    }
    let recent: Vec<_> = turns
        .filter(|(role, text)| {
            matches!(role, crate::llm::Role::User | crate::llm::Role::Assistant)
                && !text.trim().is_empty()
        })
        .take(6)
        .collect();
    for &(role, text) in recent.iter().rev() {
        let label = match role {
            crate::llm::Role::User => "you",
            crate::llm::Role::Assistant => "kazi",
            _ => continue,
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        out.push('\n');
        out.push_str(label);
        out.push_str(": ");
        let clean = sanitize_terminal(text);
        for (i, line) in clean
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(3)
            .enumerate()
        {
            if i > 0 {
                out.push_str("\n  ");
            }
            out.push_str(&clip(line.trim(), 56));
        }
    }
    if recent.is_empty() {
        out.push_str("\nNo messages yet");
    }
    out
}

pub(in crate::agent::tui) fn age(saved_at: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let secs = now.saturating_sub(saved_at);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3_599 => format!("{}m ago", secs / 60),
        3_600..=86_399 => format!("{}h ago", secs / 3_600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

pub(super) fn draw_sessions(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    s: &Sessions,
    keys: bool,
    keymap: &Keymap,
) -> Option<Hit> {
    if let Some(reader) = &s.expanded {
        let hints = keymap.remap("reader", reader.shortcuts());
        let (_, footer) = reader.draw(f, screen, theme, 0, if keys { &hints } else { "" }, None);
        return Some(Hit {
            step: 1,
            area: Rect::default(),
            start: 0,
            shown: 0,
            feedback: None,
            footer,
        });
    }
    layout::draw(f, screen, theme, s, keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyModifiers;
    use ratatui::Terminal;

    use super::super::super::tests::frame_rows;

    fn summary(name: &str) -> session::SessionSummary {
        session::SessionSummary {
            meta: Default::default(),
            name: name.into(),
            messages: 0,
            saved_at: 0,
            topic: None,
            cwd: None,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn branch_uses_the_visible_row_and_the_same_footer_click_at_each_width() {
        for width in [60, 80, 120, 210] {
            let mut browser = Sessions::sample();
            browser.move_cursor(1);
            let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
            let mut hit = None;
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    hit = draw_sessions(
                        frame,
                        area,
                        Theme::default(),
                        &browser,
                        true,
                        &Keymap::default(),
                    );
                })
                .unwrap();
            let rows = frame_rows(&terminal);
            let (row, col) = rows
                .iter()
                .enumerate()
                .find_map(|(y, text)| {
                    let start = text.find("F4 branch")?;
                    Some((y as u16, text[..start].width() as u16 + 8))
                })
                .unwrap();
            let branch = browser
                .shortcut(
                    hit.unwrap(),
                    Position::new(col, row),
                    Theme::default(),
                    &Keymap::default(),
                )
                .unwrap();
            assert_eq!(branch, key(KeyCode::F(4)));
            assert!(browser.handle_browser_key(branch));
            assert_eq!(
                browser.branch_request.take().as_deref(),
                Some("review-tests")
            );
            browser.handle_browser_key(KeyEvent::new_with_kind(
                KeyCode::F(4),
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            ));
            browser.handle_browser_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::ALT));
            assert!(browser.branch_request.is_none());
            browser.handle_browser_key(key(KeyCode::Delete));
            browser.handle_browser_key(branch);
            assert!(browser.branch_request.is_none());
            assert!(!draw_text(&browser, width).contains("F4 branch"));
        }
    }

    #[test]
    fn filtering_and_starred_view_follow_the_selected_name() {
        let mut browser = Sessions::sample();
        browser.favorites.insert("review-tests".into());
        browser.select(1);
        browser.handle_browser_key(key(KeyCode::Tab));
        assert_eq!(browser.selected().unwrap().name, "review-tests");
        let view = draw_text(&browser, 60);
        assert!(
            view.contains("Starred sessions") && view.contains("2 of 2 matches"),
            "{view}"
        );
        browser.handle_browser_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        browser.handle_browser_key(key(KeyCode::Tab));
        assert_eq!(browser.selected().unwrap().name, "review-tests");
        assert!(browser.filter.is_empty());
        assert!(draw_text(&browser, 60).contains("F2 unstar"));
    }

    #[test]
    fn discard_requires_a_visible_and_unchanged_target_then_selects_its_neighbor() {
        let mut browser = Sessions::default();
        let prefix = "review-".repeat(15);
        let names: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|id| format!("{prefix}{id}"))
            .collect();
        browser.include_local("active", names.clone(), names.clone(), Some(&names[1]));
        browser.handle_browser_key(key(KeyCode::Delete));
        browser.handle_browser_key(key(KeyCode::Enter));
        assert!(browser.deleted.is_none(), "cannot confirm before rendering");
        let mut tiny = Terminal::new(TestBackend::new(30, 8)).unwrap();
        tiny.draw(|frame| {
            let area = frame.area();
            draw_sessions(
                frame,
                area,
                Theme::default(),
                &browser,
                true,
                &Keymap::default(),
            );
        })
        .unwrap();
        browser.handle_browser_key(key(KeyCode::Enter));
        assert!(browser.deleted.is_none());
        let text = draw_text(&browser, 60);
        assert!(
            text.contains("Enter discard") && text.contains("draft and queued messages"),
            "{text}"
        );
        browser.rows.swap(0, 1);
        browser.handle_browser_key(key(KeyCode::Enter));
        assert!(browser.deleted.is_none());
        assert!(draw_text(&browser, 60).contains("Nothing was deleted"));
        browser.rows.swap(0, 1);
        browser.handle_browser_key(key(KeyCode::Delete));
        assert!(draw_text(&browser, 60).contains("Enter discard"));
        browser.handle_browser_key(key(KeyCode::Enter));
        assert_eq!(browser.deleted.as_deref(), Some(names[1].as_str()));
        assert_eq!(browser.selected().unwrap().name, names[2]);
        assert!(draw_text(&browser, 60).contains("Discarded"));
        assert!(browser.rows.iter().any(|row| row.name == names[0]));
    }

    #[test]
    fn saved_session_confirmation_discloses_parked_work_and_blocks_a_retarget() {
        let mut browser = Sessions::sample();
        browser.include_local("other", vec![], vec!["gateway-retry".into()], None);
        browser.handle_browser_key(key(KeyCode::Delete));
        let view = draw_text(&browser, 60);
        assert!(
            view.contains("gateway-retry") && view.contains("tasks, draft and queue"),
            "{view}"
        );
        browser.current = "gateway-retry".into();
        browser.handle_browser_key(key(KeyCode::Enter));
        assert!(browser.deleted.is_none() && browser.confirm_delete.is_none());
        assert!(draw_text(&browser, 60).contains("Nothing was deleted"));
    }

    #[test]
    fn local_drafts_are_name_only_and_delete_never_targets_the_current_session() {
        let mut browser = Sessions::pending(42, "");
        let ready = Sessions {
            rows: vec![summary("active"), summary("other")],
            ..Sessions::default()
        };
        assert!(!browser.finish(41, Sessions::default()));
        assert!(browser.finish(42, ready));
        browser.include_local(
            "active",
            vec!["draft".into(), "other".into()],
            vec!["draft".into(), "other".into()],
            Some("draft"),
        );
        assert_eq!(browser.selected().unwrap().name, "draft");
        assert_eq!(browser.rows.len(), 3);
        assert!(!browser.is_memory_only("other"));
        assert!(browser.preview.is_empty());
        for width in [60, 210] {
            let view = draw_text(&browser, width);
            assert!(
                view.contains("Current") && view.contains("Unsent"),
                "{view}"
            );
            assert!(!view.contains("F2 ") && !view.contains("F3 "), "{view}");
        }
        browser.handle_browser_key(key(KeyCode::F(3)));
        assert!(browser.expanded.is_none());
        browser.handle_browser_key(key(KeyCode::Delete));
        assert!(draw_text(&browser, 60).contains("Discard unsent work"));
        browser.handle_browser_key(key(KeyCode::Esc));
        assert!(browser.deleted.is_none());
        browser.handle_browser_key(key(KeyCode::Delete));
        assert!(draw_text(&browser, 60).contains("Enter discard"));
        browser.handle_browser_key(key(KeyCode::Enter));
        assert_eq!(browser.deleted.as_deref(), Some("draft"));
        assert_eq!(browser.rows.len(), 2);
        browser.handle_browser_key(key(KeyCode::Home));
        browser.handle_browser_key(key(KeyCode::Delete));
        assert!(browser.confirm_delete.is_none());
        assert!(!draw_text(&browser, 60).contains("Delete remove"));
        browser.include_local("active", vec![], vec![], Some("missing"));
        assert_eq!(browser.selected().unwrap().name, "other");
    }

    #[test]
    fn search_exposes_the_literal_body_match_and_its_surrounding_turns() {
        use crate::llm::Role;
        let mut browser = Sessions::default();
        browser.rows.push(summary("retry"));
        browser.turns.insert(
            "retry".into(),
            vec![
                (Role::User, "previous question".into()),
                (
                    Role::Assistant,
                    format!(
                        "{}\n{}Error-428 near end",
                        "old".repeat(100),
                        "汉".repeat(90)
                    ),
                ),
                (Role::User, "following question".into()),
            ],
        );
        browser.paste("--regex error-[0-9]+");
        assert_eq!(browser.selected_match(), Some((1, "Error-428".into())));
        let wide = draw_text(&browser, 210);
        assert!(wide.find("previous question").unwrap() < wide.find("following question").unwrap());
        assert_eq!(wide.matches("Error-428").count(), 2, "{wide}");
        assert!(draw_text(&browser, 60).contains("Error-428"));
        browser.paste("not-here");
        let empty = draw_text(&browser, 60);
        assert!(
            empty.contains("No sessions match") && empty.contains("Ctrl+U clear"),
            "{empty}"
        );
        assert!(!empty.contains("Enter resume") && !empty.contains("F3 preview"));
        browser.handle_browser_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(browser.filter.is_empty() && browser.selected_match().is_none());
    }

    #[test]
    fn distinguish_similar_names_and_prioritize_an_exact_lookup() {
        let name = |id| format!("project-migration-run-{id}-same-long-shared-name-suffix");
        let mut browser = Sessions {
            rows: vec![
                summary(&name("alpha")),
                summary(&name("bravo")),
                summary("project"),
            ],
            ..Sessions::default()
        };
        browser.paste("project");
        assert_eq!(browser.selected().unwrap().name, "project");
        for width in [60, 210] {
            let view = draw_text(&browser, width);
            assert!(view.contains("alpha") && view.contains("bravo"), "{view}");
        }
        browser.handle_browser_key(key(KeyCode::End));
        assert_eq!(browser.cursor, 2);
        browser.move_cursor(1);
        assert!(draw_text(&browser, 60).contains("Last session"));
        browser.handle_browser_key(key(KeyCode::Home));
        assert_eq!(browser.cursor, 0);
    }

    #[test]
    fn regex_search_is_explicit_and_invalid_queries_can_be_corrected() {
        let mut browser = Sessions::sample();
        browser.filter = "gate.*time".into();
        browser.filter_changed();
        assert!(browser.selected().is_none());
        browser.filter = "--regex (?i)gate.*time".into();
        browser.filter_changed();
        assert_eq!(browser.selected().unwrap().name, "gateway-retry");
        browser.push('[');
        assert!(browser.selected().is_none());
        assert!(draw_text(&browser, 80).contains("Invalid pattern"));
        browser.pop();
        assert!(browser.preview.contains("gateway timeout"));
    }

    #[test]
    #[ignore]
    fn benchmark_session_browser() {
        use std::time::{Duration, Instant};
        fn median(samples: &mut [Duration]) -> Duration {
            samples.sort_unstable();
            samples[samples.len() / 2]
        }

        let count = std::env::var("KAZI_BENCH_SESSIONS")
            .unwrap_or_else(|_| "100".into())
            .parse::<usize>()
            .unwrap();
        assert!(matches!(count, 100 | 1000 | 10000));
        let dir = std::env::temp_dir().join(format!("kazi-bench-{}-{count}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let mut file = session::SessionFile {
            meta: Default::default(),
            version: 1,
            name: String::new(),
            system: Some("Working directory: D:/work/kazi.".into()),
            messages: vec![
                crate::llm::Message::user("Review a change"),
                crate::llm::Message::tool_result("id", "output ".repeat(512), false),
                crate::llm::Message::assistant("The tests passed. ".repeat(20)),
            ],
            saved_at: 0,
        };
        for index in 0..count {
            file.name = format!("sample-{index}");
            if index % 10 == 0 {
                file.messages[0] = crate::llm::Message::user(format!("timeout {index}"));
            } else {
                file.messages[0] = crate::llm::Message::user("Review a change");
            }
            std::fs::write(
                dir.join(format!("{}.json", file.name)),
                serde_json::to_vec(&file).unwrap(),
            )
            .unwrap();
        }
        let index_path = dir.join(session::catalog::INDEX);
        let _ = std::fs::remove_file(&index_path);

        // cold open: no index, every JSON is parsed once
        let started = Instant::now();
        let mut cold = Sessions::from_records(
            session::catalog::records(&dir, false).unwrap(),
            "",
            BTreeSet::new(),
        );
        std::hint::black_box(draw_text(&cold, 120));
        assert!(
            !cold.preview.contains("could not be read"),
            "previews must come from the fixture directory"
        );
        let open_cold = started.elapsed();

        // warm open: the versioned index supplies summaries and turns
        session::catalog::records(&dir, true).unwrap();
        let started = Instant::now();
        let mut warm = Sessions::from_records(
            session::catalog::records(&dir, false).unwrap(),
            "",
            BTreeSet::new(),
        );
        std::hint::black_box(draw_text(&warm, 120));
        let open_warm = started.elapsed();

        // filtering uses the same summaries/turns as the open path
        let mut cold_filter = Vec::new();
        let mut warm_filter = Vec::new();
        for (browser, samples) in [(&mut cold, &mut cold_filter), (&mut warm, &mut warm_filter)] {
            for letter in "timeout".chars() {
                let started = Instant::now();
                browser.push(letter);
                std::hint::black_box(draw_text(browser, 120));
                samples.push(started.elapsed());
            }
            assert_eq!(browser.matching_rows().count(), count / 10);
        }

        // Time first formatting and repeated selection of the same indexed rows.
        let picks: Vec<usize> = (0..(count / 10).min(20)).collect();
        let mut preview_cold = Vec::new();
        for &pick in &picks {
            warm.previews.clear();
            warm.preview_for = None;
            let started = Instant::now();
            warm.select(pick);
            std::hint::black_box(&warm.preview);
            preview_cold.push(started.elapsed());
        }
        for &pick in &picks {
            warm.select(pick);
        }
        let mut preview_warm = Vec::new();
        for &pick in &picks {
            let started = Instant::now();
            warm.select(pick);
            std::hint::black_box(&warm.preview);
            preview_warm.push(started.elapsed());
        }

        println!(
            "{count} open_cold={open_cold:?} open_warm={open_warm:?} \
             filter_cold={:?}/{:?} filter_warm={:?}/{:?} \
             preview_cold={:?} preview_warm={:?}",
            median(&mut cold_filter),
            cold_filter.iter().max().unwrap(),
            median(&mut warm_filter),
            warm_filter.iter().max().unwrap(),
            median(&mut preview_cold),
            median(&mut preview_warm),
        );
        for entry in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }

    fn draw_text(s: &Sessions, width: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
        term.draw(|f| {
            let area = f.area();
            let _ = draw_sessions(f, area, Theme::default(), s, true, &Keymap::default());
        })
        .unwrap();
        frame_rows(&term).join("\n")
    }

    #[test]
    fn find_previews_and_stars_a_message_outside_the_recent_tail() {
        let name = format!("kazi-star-{}", std::process::id());
        let needle = format!("历史记录-{}", std::process::id());
        let mut messages = vec![
            crate::llm::Message::user("initial topic"),
            crate::llm::Message::assistant(format!("İ earlier {needle}")),
        ];
        messages.extend((0..8).map(|index| crate::llm::Message::user(format!("newer {index}"))));
        let path = session::save(&name, None, &messages).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut browser = Sessions::search(&needle);
        assert_eq!(browser.selected().unwrap().name, name);
        assert!(browser.preview.contains(&needle));
        assert!(browser.handle_browser_key(key(KeyCode::F(2))));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut reopened = Sessions::pending(2, "");
        reopened.paste(&needle);
        reopened.finish(1, Sessions::default());
        assert_eq!(reopened.loading, Some(2));
        reopened.finish(2, Sessions::search(""));
        reopened.handle_browser_key(key(KeyCode::Tab));
        assert_eq!(reopened.selected().unwrap().name, name);
        for width in [60, 120] {
            let view = draw_text(&reopened, width);
            assert!(view.contains("★"), "{view}");
            reopened.handle_browser_key(key(KeyCode::F(3)));
            let preview = draw_text(&reopened, width);
            assert!(preview.contains(&needle), "{preview}");
            assert!(!reopened.handle_browser_key(key(KeyCode::Enter)));
            reopened.handle_browser_key(key(KeyCode::Esc));
        }
        reopened.handle_browser_key(key(KeyCode::F(2)));
        assert!(reopened.selected().is_none());
        reopened.handle_browser_key(key(KeyCode::Tab));
        assert_eq!(reopened.selected().unwrap().name, name);
        reopened.handle_browser_key(key(KeyCode::F(2)));
        session::delete_exact(&name).unwrap();
        assert!(!session::favorites().contains(&name));
    }

    #[test]
    fn deletion_requires_a_fresh_enter_and_escape_keeps_the_filter() {
        let name = format!("demo-confirm-test-{}", std::process::id());
        let other = format!("draft-confirm-test-{}", std::process::id());
        let mut s = Sessions {
            rows: vec![summary(&name), summary(&other)],
            ..Sessions::default()
        };
        assert!(!s.handle_delete_key(key(KeyCode::Char('d'))));
        s.push('d');

        let repeat = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert!(s.handle_delete_key(repeat(KeyCode::Delete)));
        assert!(!s.handle_delete_key(key(KeyCode::Enter)));
        assert!(s.handle_delete_key(key(KeyCode::Delete)));
        assert!(s.handle_delete_key(key(KeyCode::Delete)));
        assert!(s.handle_delete_key(repeat(KeyCode::Enter)));
        assert!(s.handle_delete_key(repeat(KeyCode::Esc)));
        s.move_cursor(1);
        s.select(1);
        let text = draw_text(&s, 60);
        assert!(
            text.contains(&format!("Delete session `{name}`?")),
            "{text}"
        );
        assert!(
            text.lines()
                .any(|line| line.contains("Enter delete ")
                    && line.trim_end().ends_with("Esc cancel")),
            "{text}"
        );
        assert_eq!(s.selected().unwrap().name, name);

        assert!(s.handle_delete_key(key(KeyCode::Esc)));
        assert!(!s.handle_delete_key(key(KeyCode::Enter)));
        assert_eq!(s.filter, "d");
        assert_eq!(s.selected().unwrap().name, name);
    }

    #[test]
    fn deleting_a_stale_row_cannot_delete_a_session_with_the_same_prefix() {
        let name = format!("delete-stale-test-{}", std::process::id());
        let other = format!("{name}-other");
        let stale_path = session::save(&name, None, &[]).unwrap();
        let other_path = session::save(&other, None, &[]).unwrap();
        let mut s = Sessions {
            rows: vec![summary(&name), summary(&other), summary("unrelated")],
            filter: name.clone(),
            ..Sessions::default()
        };
        s.filter_changed();

        s.handle_delete_key(key(KeyCode::Delete));
        assert!(draw_text(&s, 60).contains("Enter delete"));
        std::fs::remove_file(stale_path).unwrap();
        s.handle_delete_key(key(KeyCode::Enter));
        let other_survived = other_path.exists();
        let feedback = s.feedback.clone().unwrap_or_default();
        let selection_after_failure = s.selected().map(|row| row.name.clone());

        s.select(1);
        s.handle_delete_key(key(KeyCode::Delete));
        assert!(draw_text(&s, 60).contains("Enter delete"));
        s.handle_delete_key(key(KeyCode::Enter));
        let other_deleted = !other_path.exists();
        let _ = std::fs::remove_file(other_path);

        assert!(other_survived);
        assert!(
            feedback.contains(&format!("Could not delete `{name}`")),
            "{feedback}"
        );
        assert_eq!(selection_after_failure.as_deref(), Some(name.as_str()));
        assert!(other_deleted);
        assert_eq!(s.filter, name);
        assert_eq!(s.selected().unwrap().name, name);
        assert!(s.rows.iter().any(|row| row.name == "unrelated"));
    }

    #[test]
    fn resume_failure_stays_in_the_browser_at_both_widths() {
        let mut s = Sessions {
            rows: vec![summary("demo"), summary("draft")],
            filter: "d".into(),
            cursor: 1,
            preview: "you: active preview".into(),
            ..Sessions::default()
        };
        s.show_error("Could not read this session".into());

        for width in [60, 120] {
            let text = draw_text(&s, width);
            assert!(text.contains("Could not read this session"), "{text}");
            assert!(text.contains("Search d"), "{text}");
            if width == 120 {
                assert!(text.contains("active preview"), "{text}");
            }
        }
        assert_eq!(s.selected().unwrap().name, "draft");
    }

    #[test]
    fn sessions_preview_pane_shows_the_selected_tail() {
        let name = format!("preview-test-{}", std::process::id());
        session::save(
            &name,
            Some("Working directory: D:/work/demo."),
            &[
                crate::llm::Message::user("fix the flaky test"),
                crate::llm::Message::assistant("found the race in the fixture"),
            ],
        )
        .unwrap();
        let preview = preview_text(&name, &session::load(&name).unwrap());
        assert!(preview.contains(&name), "{preview}");
        assert!(preview.contains("D:/work/demo"), "{preview}");
        assert!(preview.contains("fix the flaky test"), "{preview}");
        assert!(preview.contains("found the race"), "{preview}");
        let _ = session::delete(&name);

        let browser = Sessions {
            rows: vec![summary("demo")],
            preview: "demo\nD:/work/demo\nyou: fix the test".into(),
            ..Sessions::default()
        };
        let text = draw_text(&browser, 120);
        assert!(text.contains("D:/work/demo"), "{text}");
        assert!(text.contains("fix the test"), "{text}");
    }

    #[test]
    fn branch_provenance_is_visible_and_reopenable() {
        let source = format!(
            "browser-branch-{}-{}",
            std::process::id(),
            session::now_secs()
        );
        session::save(
            &source,
            None,
            &[
                crate::llm::Message::user("shared history"),
                crate::llm::Message::assistant("copied reply"),
            ],
        )
        .unwrap();
        let branched = session::branch(&source, None).unwrap();

        let mut browser = Sessions::search(&source);
        let provenance = browser
            .branches
            .get(&branched.name)
            .expect("records must carry the branch sidecar");
        assert_eq!(provenance.parent_messages, 2);
        let cursor = browser
            .matching_rows()
            .position(|row| row.name == branched.name)
            .expect("branch row");
        browser.select(cursor);
        assert!(
            browser
                .preview
                .contains(&format!("From {source} · 2 messages copied")),
            "{}",
            browser.preview
        );
        let text = draw_text(&browser, 120);
        assert!(text.contains(&format!("From {source}")), "{text}");
        assert!(text.contains("shared history"), "{text}");

        session::delete_exact(&source).unwrap();
        session::delete_exact(&branched.name).unwrap();
    }

    #[test]
    fn opening_the_browser_reads_only_the_selected_preview() {
        let base = format!(
            "lazy-preview-{}-{}",
            std::process::id(),
            session::now_secs()
        );
        let newer = format!("{base}-b");
        let older = format!("{base}-a");
        session::save(&older, None, &[crate::llm::Message::user("older")]).unwrap();
        session::save(&newer, None, &[crate::llm::Message::user("newer")]).unwrap();
        let dir = session::sessions_dir().unwrap();
        let records = session::catalog::records(&dir, false).unwrap();

        let mut browser = Sessions::from_records(records, &base, BTreeSet::new());
        assert_eq!(browser.matching_rows().count(), 2);
        assert_eq!(browser.previews.len(), 1, "only the selected row is read");
        // Both the filter and a never-selected preview must use the snapshot.
        let second = browser.matching_rows().nth(1).unwrap().name.clone();
        let expected = if second == older { "older" } else { "newer" };
        std::fs::write(dir.join(format!("{second}.json")), b"unreadable now").unwrap();
        browser.select(1);
        assert_eq!(browser.previews.len(), 2);
        assert!(
            browser.preview.contains(&format!("you: {expected}")),
            "{}",
            browser.preview
        );
        browser.select(0);
        assert_eq!(browser.previews.len(), 2, "revisits use the cache");
        browser.filter = format!("--regex ^{expected}$");
        browser.filter_changed();
        assert_eq!(browser.selected().unwrap().name, second);
        assert!(browser.preview.contains(&format!("you: {expected}")));

        assert!(session::delete_exact(&second).is_err());
        assert_eq!(
            std::fs::read(dir.join(format!("{second}.json"))).unwrap(),
            b"unreadable now"
        );
        std::fs::remove_file(dir.join(format!("{second}.json"))).unwrap();
        session::delete_exact(if second == older { &newer } else { &older }).unwrap();
    }

    #[test]
    fn a_corrupt_session_preview_falls_back_to_the_index_summary() {
        let name = format!(
            "corrupt-preview-{}-{}",
            std::process::id(),
            session::now_secs()
        );
        let path = session::save(&name, None, &[crate::llm::Message::user("gone")]).unwrap();
        std::fs::write(&path, b"not json").unwrap();

        let browser = Sessions::search(&name);
        assert_eq!(browser.selected().unwrap().name, name);
        assert!(
            browser.preview.contains("could not be read"),
            "{}",
            browser.preview
        );
        assert!(browser.preview.contains(&name), "{}", browser.preview);

        std::fs::remove_file(path).unwrap();
        let _ = std::fs::remove_file(
            session::sessions_dir()
                .unwrap()
                .join(format!("{name}.branch")),
        );
    }
}
