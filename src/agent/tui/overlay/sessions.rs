use std::collections::{BTreeMap, BTreeSet};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::super::theme::{sanitize_terminal, Theme};
use super::list::{
    draw_filter_bar, draw_list, list_row, name_column, window, ListFeedback, ListModal,
};
use super::{centred, clear_block, clip, modal_width, wrap_identifier, Hit};
use crate::agent::session;

/// Saved-session browser (`Ctrl+R`, bare `/resume`).
#[derive(Debug, Clone, Default)]
pub struct Sessions {
    pub rows: Vec<session::SessionSummary>,
    pub filter: String,
    pub cursor: usize,
    confirm_delete: Option<String>,
    pub deleted: Option<String>,
    feedback: Option<String>,
    pub preview: String,
    loading: Option<u64>,
    preview_for: Option<String>,
    turns: BTreeMap<String, Vec<(crate::llm::Role, String)>>,
    previews: BTreeMap<String, String>,
    snippets: BTreeMap<String, String>,
    results: Option<Vec<usize>>,
    pattern_error: Option<String>,
    favorites: BTreeSet<String>,
    branches: BTreeMap<String, session::BranchInfo>,
    favorites_only: bool,
    expanded: bool,
    offset: usize,
    scroll_limit: std::cell::Cell<usize>,
}

impl Sessions {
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

    pub fn finish(&mut self, id: u64, mut ready: Self) {
        if self.loading == Some(id) {
            ready.favorites_only = self.favorites_only;
            if ready.filter != self.filter {
                ready.filter = std::mem::take(&mut self.filter);
                ready.filter_changed();
            } else {
                ready.select(0);
            }
            *self = ready;
        }
    }

    fn footer(&self) -> &'static str {
        if self.confirm_delete.is_some() {
            "Enter delete · Esc cancel"
        } else if self.expanded {
            "↑/↓ scroll · Enter resume · Esc back"
        } else if self.loading.is_some() {
            "Esc close"
        } else if self.favorites_only {
            "Enter resume · F2 unstar · F3 preview · Tab all · Delete remove · Esc"
        } else {
            "Enter resume · F2 star · F3 preview · Tab stars · Delete remove · Esc"
        }
    }

    pub fn shortcut(&self, hit: Hit, position: Position, theme: Theme) -> Option<KeyEvent> {
        if !hit.footer.contains(position) {
            return None;
        }
        let key = super::shortcut_at(hit.footer, theme, self.footer(), position.x)?;
        let code = match key.as_str() {
            "F2" => KeyCode::F(2),
            "F3" => KeyCode::F(3),
            "Tab" => KeyCode::Tab,
            "Enter" => KeyCode::Enter,
            "Esc" => KeyCode::Esc,
            "Delete" => KeyCode::Delete,
            _ => return None,
        };
        Some(KeyEvent::new(code, KeyModifiers::NONE))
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
            Ok(records) => Self::from_records(records, filter, session::favorites()),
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
                            turns
                                .iter()
                                .flat_map(|(_, text)| text.lines())
                                .find_map(|line| matcher.snippet(line, 64))
                        });
                        if let Some(snippet) = snippet {
                            self.snippets
                                .insert(row.name.clone(), sanitize_terminal(&snippet));
                        } else if !matcher.matches(&row.name)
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
            self.results = Some(matches);
        }
        self.preview_for = None;
        self.select(0);
    }

    fn toggle_favorite(&mut self) {
        let Some(name) = self.selected().map(|row| row.name.clone()) else {
            return;
        };
        let enabled = !self.favorites.contains(&name);
        if let Err(error) = session::set_favorite(&name, enabled) {
            self.show_error(format!("Could not save favorite · {error}"));
            return;
        }
        if enabled {
            self.favorites.insert(name);
        } else {
            self.favorites.remove(&name);
        }
        let last = self.matching_rows().count().saturating_sub(1);
        self.select(self.cursor.min(last));
    }

    pub fn handle_browser_key(&mut self, key: KeyEvent) -> bool {
        if self.confirm_delete.is_some() {
            return self.handle_delete_key(key);
        }
        match key.code {
            KeyCode::F(2) if key.kind == KeyEventKind::Press => self.toggle_favorite(),
            KeyCode::F(3) if key.kind == KeyEventKind::Press && !self.preview.is_empty() => {
                self.expanded = !self.expanded;
                self.offset = 0;
            }
            KeyCode::Tab if !self.expanded && key.kind == KeyEventKind::Press => {
                self.favorites_only = !self.favorites_only;
                self.select(0);
            }
            KeyCode::Esc if self.expanded => self.expanded = false,
            KeyCode::Enter => return false,
            code if self.expanded => {
                let last = self.scroll_limit.get();
                self.offset = match code {
                    KeyCode::Up => self.offset.saturating_sub(1),
                    KeyCode::Down => (self.offset + 1).min(last),
                    KeyCode::PageUp => self.offset.saturating_sub(6),
                    KeyCode::PageDown => (self.offset + 6).min(last),
                    KeyCode::Home => 0,
                    KeyCode::End => last,
                    _ => self.offset,
                };
            }
            _ => return self.handle_delete_key(key),
        }
        true
    }

    pub fn paste(&mut self, text: &str) {
        if self.confirm_delete.is_none() && !self.expanded {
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
        if let Some(row) = selected {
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
            preview.insert_str(0, &format!("Match · {found}\n"));
        }
        self.preview_for = name;
        self.preview = sanitize_terminal(&preview);
        self.offset = 0;
        if self.preview.is_empty() {
            self.expanded = false;
        }
    }

    fn matching_rows(&self) -> impl Iterator<Item = &session::SessionSummary> {
        let indices = self.results.as_deref();
        (0..indices.map_or(self.rows.len(), |items| items.len()))
            .map(move |index| &self.rows[indices.map_or(index, |items| items[index])])
            .filter(|row| !self.favorites_only || self.favorites.contains(&row.name))
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.expanded {
            self.offset = self
                .offset
                .saturating_add_signed(delta)
                .min(self.scroll_limit.get());
            return;
        }
        let last = self.matching_rows().count().saturating_sub(1);
        let cursor = (self.cursor.min(last) as isize + delta).clamp(0, last as isize) as usize;
        self.select(cursor);
    }

    pub fn select(&mut self, cursor: usize) {
        if self.confirm_delete.is_none() {
            self.cursor = cursor;
            self.feedback = None;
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
        self.expanded = false;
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
                self.confirm_delete = self.selected().map(|row| row.name.clone());
            }
            KeyCode::Esc => self.confirm_delete = None,
            KeyCode::Enter => {
                if let Some(name) = self.confirm_delete.take() {
                    self.delete(&name);
                }
            }
            _ => {}
        }
        true
    }

    fn delete(&mut self, name: &str) {
        // A session may disappear after the list was opened. Use the exact
        // file name so a unique prefix match cannot delete another session.
        let result = session::delete_exact(name);
        match result {
            Ok(()) => {
                self.deleted = Some(name.to_owned());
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
    let cwd = sanitize_terminal(cwd.unwrap_or("(working directory unknown)"));
    let mut out = format!("{name}\n{}\n{} messages\n", clip(&cwd, 54), count);
    if let Some(branch) = branch {
        out.push_str(&format!(
            "branch of {} · {} message{} at the branch · branched {}\n",
            clip(&sanitize_terminal(&branch.parent), 40),
            branch.parent_messages,
            if branch.parent_messages == 1 { "" } else { "s" },
            age(branch.branched_at)
        ));
    }
    let mut shown = 0usize;
    for (role, text) in turns {
        if shown >= 6 {
            break;
        }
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
        shown += 1;
    }
    if shown == 0 {
        out.push_str("\n(no user/assistant messages yet)");
    }
    out
}

fn age(saved_at: u64) -> String {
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
) -> Option<Hit> {
    if s.expanded {
        let rect = centred(screen, 92, screen.height.saturating_sub(2));
        clear_block(f, rect, theme, "session preview", None);
        let body = Rect::new(
            rect.x + 2,
            rect.y + 1,
            rect.width.saturating_sub(4),
            rect.height.saturating_sub(3),
        );
        let lines: Vec<_> = s
            .preview
            .lines()
            .flat_map(|line| {
                if line.is_empty() {
                    vec![String::new()]
                } else {
                    wrap_identifier(line, usize::from(body.width).max(1), 6)
                }
            })
            .collect();
        s.scroll_limit
            .set(lines.len().saturating_sub(body.height as usize));
        let start = s.offset.min(s.scroll_limit.get());
        let text = lines
            .iter()
            .skip(start)
            .take(body.height as usize)
            .map(|line| Line::raw(line.as_str()))
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(text).style(theme.body()), body);
        let footer = Rect::new(body.x, body.bottom(), body.width, 1);
        super::draw_shortcuts(f, footer, theme, s.footer());
        return Some(Hit {
            area: Rect::default(),
            start: 0,
            shown: 0,
            feedback: None,
            footer,
        });
    }
    let count = s.matching_rows().count();
    let (base, cap) = window(s.cursor, count, usize::from(screen.height).max(1));
    let rows: Vec<(String, String)> = s
        .matching_rows()
        .skip(base)
        .take(cap)
        .map(|entry| {
            let meta = s.snippets.get(&entry.name).cloned().unwrap_or_else(|| {
                let mut meta = format!(
                    "{} msg{} · {}",
                    entry.messages,
                    if entry.messages == 1 { "" } else { "s" },
                    age(entry.saved_at)
                );
                if let Some(branch) = s.branches.get(&entry.name) {
                    meta.push_str(&format!(
                        " · branch of {} · {} msgs at branch · {}",
                        clip(&branch.parent, 24),
                        branch.parent_messages,
                        age(branch.branched_at)
                    ));
                }
                meta.push_str(" · ");
                meta.push_str(entry.topic.as_deref().unwrap_or("(no messages)"));
                meta
            });
            let name = if s.favorites.contains(&entry.name) {
                format!("★ {}", entry.name)
            } else {
                entry.name.clone()
            };
            (
                sanitize_terminal(&name),
                sanitize_terminal(&meta).replace(['\n', '\r'], " "),
            )
        })
        .collect();
    let badge = format!("{} session{}", count, if count == 1 { "" } else { "s" });
    let confirmation = s
        .confirm_delete
        .as_ref()
        .map(|name| format!("Delete session `{}`?", sanitize_terminal(name)));
    let modal = ListModal {
        title: if s.loading.is_some() {
            "loading sessions"
        } else if s.favorites_only {
            "favorites"
        } else {
            "sessions"
        },
        rows: &rows,
        cursor: s.cursor.saturating_sub(base),
        filter_label: Some("filter:"),
        filter_query: &s.filter,
        filter_placeholder: "search messages, name or folder…",
        badge,
        footer: s.footer().into(),
        max_width: 124,
        expand_clipped: false,
        failure: confirmation
            .as_deref()
            .or(s.pattern_error.as_deref())
            .or(s.feedback.as_deref())
            .map(|summary| ListFeedback {
                summary,
                details: None,
            }),
    };
    let mut hit = if screen.width >= 100 && !s.preview.is_empty() {
        draw_sessions_with_preview(f, screen, theme, modal, &s.preview)
    } else {
        draw_list(f, screen, theme, modal)
    }?;
    hit.start += base;
    Some(hit)
}

/// Sessions browser with a preview pane on wide terminals: the list keeps its
/// measured width and the selected session's tail is readable without opening
/// it first.
fn draw_sessions_with_preview(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    modal: ListModal<'_>,
    preview: &str,
) -> Option<Hit> {
    let width = modal_width(screen, modal.max_width).saturating_sub(4) as usize;
    let feedback_lines = modal.failure.as_ref().map_or_else(Vec::new, |failure| {
        failure
            .summary
            .lines()
            .flat_map(|line| wrap_identifier(line, width, 3))
            .take(3)
            .map(|line| Line::raw(format!(" {line}")))
            .collect::<Vec<_>>()
    });
    let height = (modal.rows.len() + 6 + feedback_lines.len())
        .clamp(16, screen.height.saturating_sub(2).max(16) as usize) as u16;
    let rect = centred(screen, modal.max_width, height);
    clear_block(f, rect, theme, modal.title, Some(&modal.badge));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    let show_filter = inner.height >= 6 && modal.filter_label.is_some();
    if show_filter {
        draw_filter_bar(
            f,
            inner,
            theme,
            modal.filter_label.unwrap_or("filter:"),
            modal.filter_query,
            modal.filter_placeholder,
        );
    }
    let filter_h = if show_filter { 2 } else { 0 };
    let feedback_h = (feedback_lines.len() as u16).min(inner.height.saturating_sub(filter_h + 2));
    let body_area = Rect {
        y: inner.y + filter_h,
        height: inner.height.saturating_sub(filter_h + feedback_h + 1),
        ..inner
    };
    let list_w = ((body_area.width as usize * 55) / 100).max(28) as u16;
    let list_w = list_w.min(body_area.width.saturating_sub(12));
    let [list, preview_area] =
        Layout::horizontal([Constraint::Length(list_w), Constraint::Min(10)]).areas(body_area);

    let visible = list.height as usize;
    let (start, shown) = window(modal.cursor, modal.rows.len(), visible);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(shown);
    let name_w = name_column(modal.rows, list.width as usize);
    for (i, (left, right)) in modal.rows.iter().enumerate().skip(start).take(shown) {
        lines.push(list_row(
            left,
            right,
            name_w,
            i == modal.cursor,
            list.width as usize,
            theme,
        ));
    }
    if modal.rows.is_empty() {
        lines.push(Line::styled(
            "  (no matches)",
            Style::default().fg(theme.warn),
        ));
    }
    f.render_widget(Paragraph::new(lines), list);

    // preview pane, separated by a left border
    let divider = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(theme.border));
    let preview_inner = divider.inner(preview_area);
    f.render_widget(divider, preview_area);
    let preview_lines: Vec<Line<'static>> = preview
        .lines()
        .take(preview_inner.height as usize)
        .map(|line| {
            let style = if line.starts_with("you:") {
                Style::default().fg(theme.user)
            } else if line.starts_with("kazi:") {
                Style::default().fg(theme.text)
            } else if line.starts_with(' ') {
                Style::default().fg(theme.dim)
            } else {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            };
            Line::styled(clip(line, preview_inner.width as usize), style)
        })
        .collect();
    f.render_widget(Paragraph::new(preview_lines), preview_inner);

    let feedback =
        (feedback_h > 0).then(|| Rect::new(inner.x, body_area.bottom(), inner.width, feedback_h));
    if let Some(area) = feedback {
        f.render_widget(
            Paragraph::new(feedback_lines).style(Style::default().fg(theme.err)),
            area,
        );
    }

    if inner.height > 0 {
        super::draw_shortcuts(
            f,
            Rect {
                x: inner.x,
                y: inner.bottom().saturating_sub(1),
                width: inner.width,
                height: 1,
            },
            theme,
            &modal.footer,
        );
    }
    Some(Hit {
        area: Rect {
            height: visible as u16,
            ..list
        },
        start,
        shown,
        feedback,
        footer: Rect::new(
            inner.x,
            inner.bottom().saturating_sub(1),
            inner.width,
            inner.height.min(1),
        ),
    })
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
            let _ = draw_sessions(f, area, Theme::default(), s);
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
        assert!(text.contains("Enter delete · Esc cancel"), "{text}");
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
        std::fs::remove_file(stale_path).unwrap();
        s.handle_delete_key(key(KeyCode::Enter));
        let other_survived = other_path.exists();
        let feedback = s.feedback.clone().unwrap_or_default();
        let selection_after_failure = s.selected().map(|row| row.name.clone());

        s.select(1);
        s.handle_delete_key(key(KeyCode::Delete));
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
            assert!(text.contains("filter: d"), "{text}");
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

        let rows = vec![("demo".to_string(), "2 msgs · just now".to_string())];
        let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
        term.draw(|f| {
            let area = f.area();
            let _ = draw_sessions_with_preview(
                f,
                area,
                Theme::default(),
                ListModal {
                    title: "sessions",
                    rows: &rows,
                    cursor: 0,
                    filter_label: Some("filter:"),
                    filter_query: "",
                    filter_placeholder: "type…",
                    badge: "1 session".into(),
                    footer: "↑/↓ · Enter open".into(),
                    max_width: 124,
                    expand_clipped: false,
                    failure: None,
                },
                "demo\nD:/work/demo\nyou: fix the test",
            );
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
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
                .contains(&format!("branch of {source} · 2 messages at the branch")),
            "{}",
            browser.preview
        );
        let text = draw_text(&browser, 120);
        assert!(text.contains(&format!("branch of {source}")), "{text}");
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

        session::delete_exact(&older).unwrap();
        session::delete_exact(&newer).unwrap();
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
