use std::cell::Cell;

use crate::agent::session::catalog::Query;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::wrap_ranges;
use super::super::{theme::Theme, ui};
use super::wrap_identifier;
pub(super) use ui::clip_middle;
use ui::draw_field;
pub(in super::super) use ui::{list_row, name_column, window};

/// A list overlay's clickable content area: the first visible row and how many
/// rows it shows. The event loop turns a click into a cursor index.
#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub step: u16,
    pub area: Rect,
    pub start: usize,
    pub shown: usize,
    pub(in super::super) feedback: Option<Rect>,
    pub(in super::super) footer: Rect,
}

impl Hit {
    pub(super) fn footer(footer: Rect) -> Self {
        Self {
            area: Rect::default(),
            step: 1,
            start: 0,
            shown: 0,
            feedback: None,
            footer,
        }
    }

    pub(in super::super) fn choices(
        window: ui::Choices,
        footer: Rect,
        feedback: Option<Rect>,
    ) -> Self {
        Self {
            area: window.area,
            start: window.first,
            shown: window.shown,
            step: window.step,
            footer,
            feedback,
        }
    }
}

pub(super) struct ListModal<'a> {
    pub(super) title: &'a str,
    pub(super) rows: &'a [(String, String)],
    pub(super) cursor: usize,
    pub(super) filter_label: Option<&'a str>,
    pub(super) filter_query: &'a str,
    pub(super) filter_placeholder: &'a str,
    pub(super) badge: String,
    pub(super) footer: String,
    pub(super) description: Option<&'a str>,
    pub(super) catalog: Option<CatalogDetails>,
    pub(super) first: Option<&'a Cell<usize>>,
    /// Reserve a stable starting row while a picker is filtered.
    pub(super) unfiltered_rows: usize,
    pub(super) failure: Option<ListFeedback<'a>>,
}

pub(super) struct CatalogDetails {
    pub(super) warning: Option<String>,
    /// Selected provider first, even when it has no matching models.
    pub(super) statuses: Vec<String>,
}

pub(super) struct ListFeedback<'a> {
    pub(super) summary: &'a str,
    pub(super) details: Option<(&'a str, &'a Cell<usize>)>,
}

fn feedback_lines(text: &str, inner_width: usize) -> Vec<Line<'static>> {
    let width = inner_width.saturating_sub(2).max(1);
    let mut rows = Vec::new();
    for line in text.lines() {
        if UnicodeWidthStr::width(line) <= width {
            rows.push(Line::raw(format!(" {line}")));
        } else {
            let chars: Vec<_> = line.chars().collect();
            for (start, end) in wrap_ranges(&chars, width) {
                let mut row = String::from(" ");
                row.extend(chars[start..end].iter());
                rows.push(Line::raw(row));
            }
        }
    }
    rows
}

pub(super) fn draw_list(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    modal: ListModal<'_>,
) -> Option<Hit> {
    let feedback = modal.failure.is_some();
    let name = modal.rows.iter().map(|(s, _)| s.width()).max().unwrap_or(0);
    let status = modal.rows.iter().map(|(_, s)| s.width()).max().unwrap_or(0);
    let requested = (name + status.min(24) + 6).min(77) as u16;
    let page = ui::Collection::with_list_width(
        f,
        screen,
        theme,
        ui::ListSpec {
            title: modal.title,
            meta: &modal.badge,
            filter: modal.filter_label.is_some(),
            preview: if feedback || modal.catalog.is_some() {
                8
            } else {
                5
            },
            footer: modal.footer.lines().count() as u16,
        },
        requested,
    );
    if let Some(warning) = modal
        .catalog
        .as_ref()
        .and_then(|catalog| catalog.warning.as_ref())
        .filter(|_| screen.height >= 7)
    {
        let warning = theme.clip(warning, screen.width as usize);
        f.render_widget(
            Line::styled(warning, theme.key_style().fg(theme.warn)),
            ui::row(screen, 1),
        );
    }
    if let Some(label) = modal.filter_label {
        draw_field(
            f,
            page.query,
            theme,
            label,
            modal.filter_query,
            modal.filter_placeholder,
        );
    }
    let mut list = page.list;
    let mut detail = page.detail;
    if detail.is_empty() && feedback && list.height >= 2 {
        (list, detail) = ui::layout::split(list, 1);
    }
    let mut choices = ui::Choices::new(list, modal.cursor, modal.rows.len(), modal.unfiltered_rows);
    if let Some(first) = modal.first.filter(|_| choices.shown > 0) {
        let last = modal.rows.len() - choices.shown;
        choices.first = first.get().min(modal.cursor).max(choices.first).min(last);
        first.set(choices.first);
    }
    let width = usize::from(list.width);
    let name_w = name_column(modal.rows, width);
    for (i, (name, status)) in modal
        .rows
        .iter()
        .enumerate()
        .skip(choices.first)
        .take(choices.shown)
    {
        f.render_widget(
            list_row(name, status, name_w, i == modal.cursor, width, theme),
            choices.row(i),
        );
    }
    if modal.rows.is_empty() {
        let message = if modal.filter_query.is_empty() {
            " No options available."
        } else {
            " No matches. Try a shorter search."
        };
        f.render_widget(
            Line::styled(message, Style::default().fg(theme.dim)),
            ui::row(list, 0),
        );
    }
    if let Some(failure) = modal.failure {
        let width = usize::from(detail.width);
        let summary = feedback_lines(failure.summary, width);
        let reserve = u16::from(failure.details.is_some() && detail.height > 1);
        let h = (summary.len() as u16).min(detail.height.saturating_sub(reserve));
        let (top, rest) = ui::layout::split(detail, h);
        f.render_widget(
            Paragraph::new(summary).style(Style::default().fg(theme.err)),
            top,
        );
        if let Some((details, scroll)) = failure.details {
            let lines = feedback_lines(details, width);
            let offset = scroll
                .get()
                .min(lines.len().saturating_sub(usize::from(rest.height)));
            scroll.set(offset);
            f.render_widget(
                Paragraph::new(lines.into_iter().skip(offset).collect::<Vec<_>>())
                    .style(Style::default().fg(theme.dim)),
                rest,
            );
        }
    } else if let Some(catalog) = &modal.catalog {
        let width = usize::from(detail.width);
        let height = usize::from(detail.height);
        let mut lines = Vec::new();
        let dim = Style::default().fg(theme.dim);
        let selected = modal.rows.get(modal.cursor);
        let status_lines = |text: &str| {
            let style = if text.contains("Failed") || text.contains("Stale") {
                Style::default().fg(theme.warn)
            } else {
                theme.body()
            };
            wrap_identifier(text, width, 3)
                .into_iter()
                .map(|s| Line::styled(s, style))
                .collect::<Vec<_>>()
        };
        let primary = catalog
            .statuses
            .first()
            .map(|s| status_lines(s))
            .unwrap_or_default();
        if let Some((name, status)) = selected {
            let room = height.saturating_sub(primary.len());
            if room > 0 {
                let limit = room.saturating_sub(1).clamp(1, 4);
                for part in wrap_identifier(name, width, limit) {
                    lines.push(Line::styled(part, theme.heading_style()));
                }
                if !status.is_empty() && lines.len() < room {
                    lines.push(Line::styled(status.as_str(), dim));
                }
            }
        }
        if page.split && !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.extend(primary);
        for status in catalog.statuses.iter().skip(1) {
            let other = status_lines(status);
            if lines.len() + other.len() > height {
                break;
            }
            lines.extend(other);
        }
        if let Some(description) = modal.description.filter(|_| lines.len() < height) {
            lines.push(Line::styled(description, dim));
        }
        if lines.len() < height && modal.footer.is_empty() {
            let hint = format!("F5 refresh{}Shift+F5 all", theme.separator());
            lines.push(Line::styled(hint, theme.key_style()));
        }
        f.render_widget(Paragraph::new(lines), detail);
    } else if let Some((name, status)) = modal.rows.get(modal.cursor) {
        let mut lines = Vec::new();
        let width = usize::from(detail.width);
        for part in wrap_identifier(name, width, usize::from(detail.height).max(1)) {
            lines.push(Line::styled(part, theme.heading_style()));
        }
        if page.split {
            lines.push(Line::default());
        }
        if !status.is_empty() {
            lines.push(Line::styled(
                status.as_str(),
                Style::default().fg(theme.dim),
            ));
        }
        if let Some(note) = modal.description {
            for line in wrap_identifier(note, width, 6) {
                lines.push(Line::styled(line, Style::default().fg(theme.dim)));
            }
        }
        f.render_widget(Paragraph::new(lines), detail);
    }
    for (i, line) in modal.footer.lines().enumerate() {
        super::draw_shortcuts(f, ui::row(page.footer, i as u16), theme, line);
    }
    Some(Hit::choices(
        choices,
        page.footer,
        feedback.then_some(detail),
    ))
}

pub(super) struct Dock<'a> {
    pub(super) transcript: bool,
    pub(super) query: &'a str,
    pub(super) rows: &'a [(String, String)],
    pub(super) cursor: usize,
    pub(super) footer: &'a str,
}

/// Anchor the filter above its choices. The editor below keeps the draft.
pub(super) fn draw_dock(f: &mut Frame, screen: Rect, theme: Theme, dock: Dock<'_>) -> Option<Hit> {
    if screen.is_empty() {
        return None;
    }
    let count = dock.rows.len();
    let height = u16::from(!dock.footer.is_empty());
    let footer = ui::bottom(f.area(), height);
    let footer = Rect {
        x: screen.x,
        width: screen.width,
        ..footer
    };
    let bounds = ui::band(screen, 0, footer.y.saturating_sub(screen.y));
    let menu = ui::Menu::new(bounds, None);
    menu.paint(f, theme);
    let field_y = menu.query.y;
    let area = menu.choices;
    let height = area.height;

    let outline = dock.query.trim().is_empty();
    let (label, placeholder, badge) = if dock.transcript {
        (
            "Find",
            "Messages and tool output",
            if outline {
                "Recent prompts".to_string()
            } else {
                format!("{} of {count}", (dock.cursor + 1).min(count))
            },
        )
    } else {
        (
            "Command",
            "Name or description",
            format!("{} of {count}", (dock.cursor + 1).min(count)),
        )
    };
    let badge_w = (badge.width() + 2) as u16;
    let show_badge =
        (count > 1 || (dock.transcript && outline && count == 1)) && screen.width >= badge_w + 18;
    let field_w = screen.width - if show_badge { badge_w } else { 0 };
    draw_field(
        f,
        Rect::new(screen.x, field_y, field_w, 1),
        theme,
        label,
        dock.query,
        placeholder,
    );
    if show_badge {
        f.render_widget(
            Paragraph::new(format!(" {badge} "))
                .style(Style::default().fg(theme.dim).bg(theme.header_bg)),
            Rect::new(screen.x + field_w, field_y, badge_w, 1),
        );
    }
    let (start, shown) = window(dock.cursor, count, height as usize);
    let width = usize::from(screen.width);
    let name_w = name_column(dock.rows, width);
    let query = if dock.transcript && !outline {
        Query::new(dock.query.trim(), false).ok()
    } else {
        None
    };
    let mut lines = Vec::with_capacity(height as usize);
    for (i, (left, right)) in dock.rows.iter().enumerate().skip(start).take(shown) {
        let selected = i == dock.cursor;
        lines.push(if dock.transcript {
            search_row(left, right, selected, width, theme, query.as_ref())
        } else {
            list_row(left, right, name_w, selected, width, theme)
        });
    }
    if count == 0 {
        let message = if outline && dock.transcript {
            "   No prompts yet."
        } else if dock.transcript {
            "   No matches in this chat"
        } else {
            "   No matches"
        };
        lines.push(Line::styled(message, Style::default().fg(theme.dim)));
    }
    f.render_widget(Paragraph::new(lines), area);
    super::draw_shortcuts(f, footer, theme, dock.footer);
    Some(Hit {
        step: 1,
        area,
        start,
        shown,
        feedback: None,
        footer,
    })
}

/// Put the first match in view even when a long path or CJK prefix
/// fills the original snippet. All offsets into strings are byte offsets.
fn search_row(
    role: &str,
    text: &str,
    selected: bool,
    width: usize,
    theme: Theme,
    query: Option<&Query>,
) -> Line<'static> {
    let show_role = query.is_some() && width >= 28;
    let marker = if selected { theme.glyphs.prompt } else { " " };
    let mut row = Line::from(Span::styled(format!(" {marker} "), theme.key_style()));
    if show_role {
        row.push_span(Span::styled(
            format!("{role:<7}  "),
            Style::default().fg(theme.dim),
        ));
    }
    let room = width.saturating_sub(row.width() + 1);
    let hit = query.and_then(|q| q.ranges(text).next());
    let mut start = 0;
    let dots = theme.glyphs.ellipsis;
    if let Some(hit) = hit.filter(|hit| text[..hit.end].width() >= room) {
        let budget =
            (room.saturating_sub(text[hit.clone()].width() + dots.width() + 1)).min(room / 3);
        start = hit.start;
        let mut used = 0;
        for (offset, ch) in text[..hit.start].char_indices().rev() {
            used += ch.width().unwrap_or(0);
            if used > budget {
                break;
            }
            start = offset;
        }
    }
    if start > 0 {
        row.push_span(dots);
    }
    let preview = theme.clip(&text[start..], width.saturating_sub(row.width() + 1));
    let mut cursor = 0;
    if let Some(query) = query {
        for hit in query.ranges(&preview) {
            row.push_span(preview[cursor..hit.start].to_owned());
            row.push_span(Span::styled(
                preview[hit.clone()].to_owned(),
                Style::default().add_modifier(Modifier::UNDERLINED | Modifier::BOLD),
            ));
            cursor = hit.end;
        }
    }
    row.push_span(preview[cursor..].to_owned());
    row.push_span(" ".repeat(width.saturating_sub(row.width())));
    row.style(if selected {
        theme.selection()
    } else {
        theme.body()
    })
}
