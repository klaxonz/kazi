use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::super::theme::{sanitize_terminal, Theme};
use super::list::{draw_filter_bar, draw_list, list_row, name_column, window, ListModal};
use super::{centred, clear_block, clip, Hit};
use crate::agent::session;

/// Saved-session browser (`Ctrl+R`, bare `/resume`).
#[derive(Debug, Clone, Default)]
pub struct Sessions {
    pub rows: Vec<session::SessionSummary>,
    pub filter: String,
    pub cursor: usize,
    /// Set after the first `d`: pressing `d` again deletes the selection.
    pub confirm_delete: Option<usize>,
    /// Rendered details for the selected session (wide terminals show it as a
    /// preview pane; narrow ones simply don't).
    pub preview: String,
    preview_for: Option<String>,
}

impl Sessions {
    pub fn load() -> Self {
        let mut s = Self {
            rows: session::list_summaries(),
            filter: String::new(),
            cursor: 0,
            confirm_delete: None,
            preview: String::new(),
            preview_for: None,
        };
        s.refresh_preview();
        s
    }

    /// Load (and cache) the selected session's preview. Called whenever the
    /// selection or the filter changes, so opening the browser never reads the
    /// same file twice per keystroke.
    pub fn refresh_preview(&mut self) {
        let name = self.selected().map(|s| s.name.clone());
        if name == self.preview_for {
            return;
        }
        self.preview = name.as_deref().map(session_preview).unwrap_or_default();
        self.preview_for = name;
    }

    pub fn filtered(&self) -> Vec<&session::SessionSummary> {
        if self.filter.trim().is_empty() {
            return self.rows.iter().collect();
        }
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .filter(|s| {
                s.name.to_lowercase().contains(&needle)
                    || s.topic
                        .as_deref()
                        .map(|t| t.to_lowercase().contains(&needle))
                        .unwrap_or(false)
            })
            .collect()
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let len = self.filtered().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        let cur = self.cursor.min(len - 1) as isize;
        self.cursor = (cur + delta).clamp(0, len as isize - 1) as usize;
        self.confirm_delete = None;
        self.refresh_preview();
    }

    pub fn selected(&self) -> Option<&session::SessionSummary> {
        self.filtered().get(self.cursor).copied()
    }

    pub fn push(&mut self, c: char) {
        self.filter.push(c);
        self.cursor = 0;
        self.confirm_delete = None;
        self.refresh_preview();
    }

    pub fn pop(&mut self) {
        self.filter.pop();
        self.cursor = 0;
        self.confirm_delete = None;
        self.refresh_preview();
    }
}

/// A short, readable digest of a stored session: where it ran, when, and the
/// tail of the conversation. This is what makes the browser useful when five
/// sessions share the same generic `chat-*` name.
fn session_preview(name: &str) -> String {
    let Ok(file) = session::load(name) else {
        return format!("{name}\n(stored session could not be read)");
    };
    let cwd = sanitize_terminal(
        &session::session_cwd(&file).unwrap_or_else(|| "(working directory unknown)".into()),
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
    let visible = s.filtered();
    let rows: Vec<(String, String)> = visible
        .iter()
        .map(|entry| {
            let meta = format!(
                "{} msg{} · {} · {}",
                entry.messages,
                if entry.messages == 1 { "" } else { "s" },
                age(entry.saved_at),
                entry.topic.as_deref().unwrap_or("(no messages)")
            );
            (entry.name.clone(), meta)
        })
        .collect();
    let badge = format!(
        "{} session{}",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    );
    let footer = if s.confirm_delete.is_some() {
        "press d again to DELETE this session · any other key cancels".to_string()
    } else {
        "↑/↓ move · Enter resume · d delete · Esc cancel".to_string()
    };
    let modal = ListModal {
        title: "sessions",
        rows: &rows,
        cursor: s.cursor,
        filter_label: Some("filter:"),
        filter_query: &s.filter,
        filter_placeholder: "type session name or topic…",
        badge,
        footer,
        max_width: 124,
        expand_clipped: false,
        failure: None,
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
    let height = (modal.rows.len() as u16 + 6).clamp(10, screen.height.saturating_sub(2).max(10));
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
    let body_area = if show_filter {
        Rect {
            x: inner.x,
            y: inner.y + 2,
            width: inner.width,
            height: inner.height.saturating_sub(3),
        }
    } else {
        Rect {
            height: inner.height.saturating_sub(1),
            ..inner
        }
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

    if inner.height > 0 {
        f.render_widget(
            Paragraph::new(Line::styled(
                format!(" {}", clip(&modal.footer, inner.width as usize)),
                Style::default().fg(theme.dim),
            )),
            Rect {
                x: inner.x,
                y: inner.bottom().saturating_sub(1),
                width: inner.width,
                height: 1,
            },
        );
    }
    Some(Hit {
        area: Rect {
            height: visible as u16,
            ..list
        },
        start,
        shown,
        feedback: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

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
        let preview = session_preview(&name);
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
