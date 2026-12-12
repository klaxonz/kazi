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
    feedback: Option<String>,
    pub preview: String,
    loading: Option<u64>,
    preview_for: Option<String>,
    text: BTreeMap<String, String>,
    previews: BTreeMap<String, String>,
    snippets: BTreeMap<String, String>,
    favorites: BTreeSet<String>,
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
            browser
                .text
                .insert(name.into(), format!("{topic}\n{reply}"));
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
        let mut text = BTreeMap::new();
        let mut previews = BTreeMap::new();
        let rows = session::summaries_with(|name, file| {
            previews.insert(name.to_owned(), preview_text(name, file));
            let mut body = String::new();
            for message in &file.messages {
                if matches!(
                    message.role,
                    crate::llm::Role::User | crate::llm::Role::Assistant
                ) {
                    body.push_str(message.text());
                    body.push('\n');
                }
            }
            text.insert(name.to_owned(), body);
        });
        let mut browser = Self {
            rows,
            text,
            previews,
            favorites: session::favorites(),
            filter: filter.to_owned(),
            ..Self::default()
        };
        browser.filter_changed();
        browser
    }

    fn filter_changed(&mut self) {
        self.snippets.clear();
        let query = self.filter.trim().to_lowercase();
        if !query.is_empty() {
            for (name, body) in &self.text {
                if let Some(line) = body
                    .lines()
                    .find(|line| line.to_lowercase().contains(&query))
                {
                    let snippet = session::snippet_around(line, &query, 64);
                    self.snippets
                        .insert(name.clone(), sanitize_terminal(&snippet));
                }
            }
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

    /// Load (and cache) the selected session's preview. Called whenever the
    /// selection or the filter changes, so opening the browser never reads the
    /// same file twice per keystroke.
    fn refresh_preview(&mut self) {
        let name = self.selected().map(|s| s.name.as_str());
        if name == self.preview_for.as_deref() {
            return;
        }
        let mut preview = name
            .map(|name| {
                self.previews
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| format!("{name}\n(stored session could not be read)"))
            })
            .unwrap_or_default();
        if let Some(found) = name.and_then(|name| self.snippets.get(name)) {
            preview.insert_str(0, &format!("Match · {found}\n"));
        }
        self.preview_for = name.map(str::to_owned);
        self.preview = sanitize_terminal(&preview);
        self.offset = 0;
        if self.preview.is_empty() {
            self.expanded = false;
        }
    }

    fn matching_rows(&self) -> impl Iterator<Item = &session::SessionSummary> {
        let needle = if self.filter.trim().is_empty() {
            String::new()
        } else {
            self.filter.trim().to_lowercase()
        };
        self.rows.iter().filter(move |s| {
            (!self.favorites_only || self.favorites.contains(&s.name))
                && (needle.is_empty()
                    || s.name.to_lowercase().contains(&needle)
                    || self.snippets.contains_key(&s.name)
                    || s.cwd
                        .as_ref()
                        .is_some_and(|cwd| cwd.to_lowercase().contains(&needle))
                    || s.topic
                        .as_deref()
                        .is_some_and(|topic| topic.to_lowercase().contains(&needle)))
        })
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
                self.rows.retain(|row| row.name != name);
                self.text.remove(name);
                self.previews.remove(name);
                self.favorites.remove(name);
                self.snippets.remove(name);
                let last = self.matching_rows().count().saturating_sub(1);
                self.select(self.cursor.min(last));
            }
            Err(error) => self.show_error(format!("Could not delete `{name}`. {error}")),
        }
    }
}

/// A short, readable digest of a stored session: where it ran, when, and the
/// tail of the conversation. This is what makes the browser useful when five
/// sessions share the same generic `chat-*` name.
fn preview_text(name: &str, file: &session::SessionFile) -> String {
    let cwd = sanitize_terminal(
        &session::session_cwd(file).unwrap_or_else(|| "(working directory unknown)".into()),
    );
    let mut out = format!(
        "{name}\n{}\n{} messages\n",
        clip(&cwd, 54),
        file.messages.len()
    );
    let mut shown = 0usize;
    for m in file.messages.iter().rev() {
        if shown >= 6 {
            break;
        }
        let (label, text) = match m.role {
            crate::llm::Role::User => ("you", m.text()),
            crate::llm::Role::Assistant => ("kazi", m.text()),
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
    let rows: Vec<(String, String)> = s
        .matching_rows()
        .map(|entry| {
            let meta = s.snippets.get(&entry.name).cloned().unwrap_or_else(|| {
                format!(
                    "{} msg{} · {} · {}",
                    entry.messages,
                    if entry.messages == 1 { "" } else { "s" },
                    age(entry.saved_at),
                    entry.topic.as_deref().unwrap_or("(no messages)")
                )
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
    let badge = format!(
        "{} session{}",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    );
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
        cursor: s.cursor,
        filter_label: Some("filter:"),
        filter_query: &s.filter,
        filter_placeholder: "search messages, name or folder…",
        badge,
        footer: s.footer().into(),
        max_width: 124,
        expand_clipped: false,
        failure: confirmation
            .as_deref()
            .or(s.feedback.as_deref())
            .map(|summary| ListFeedback {
                summary,
                details: None,
            }),
    };
    if screen.width >= 100 && !s.preview.is_empty() {
        draw_sessions_with_preview(f, screen, theme, modal, &s.preview)
    } else {
        draw_list(f, screen, theme, modal)
    }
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
}
