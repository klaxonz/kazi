use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::super::ui;
use super::super::list::clip_middle;
use super::super::{draw_shortcuts, wrap_identifier, Hit};
use super::{age, sanitize_terminal, Excerpt, Sessions, Theme};

/// The differing part of a generated name may be in its middle. Only compare
/// the visible rows, and retain the familiar head and tail when they suffice.
fn labels(names: &[String], width: usize, dots: &str) -> Vec<String> {
    let short: Vec<_> = names
        .iter()
        .map(|name| clip_middle(name, width, dots))
        .collect();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let shared = names
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i && short[*j] == short[i])
                .map(|(_, other)| {
                    name.chars()
                        .zip(other.chars())
                        .take_while(|(a, b)| a == b)
                        .count()
                })
                .max()
                .unwrap_or_default();
            if shared == 0 {
                return short[i].clone();
            }
            let offset = name
                .char_indices()
                .nth(shared.saturating_sub(2))
                .map_or(0, |(idx, _)| idx);
            format!(
                "{dots}{}",
                ui::fit(&name[offset..], width.saturating_sub(dots.width()), dots)
            )
        })
        .collect()
}

fn excerpt(hit: &Excerpt, room: usize, theme: Theme) -> Line<'static> {
    let text = &hit.text;
    let mut start = 0;
    let mut line = Line::default();
    let dots = theme.glyphs.ellipsis;
    let matched = &text[hit.matched.clone()];
    if text.width() > room {
        let mut before = (room / 3).min(room.saturating_sub(matched.width() + dots.width() + 1));
        start = hit.matched.start;
        for (offset, ch) in text[..start].char_indices().rev() {
            let Some(left) = before.checked_sub(ch.width().unwrap_or_default()) else {
                break;
            };
            before = left;
            start = offset;
        }
        if start > 0 {
            if let Some((i, ch)) = text[start..hit.matched.start]
                .char_indices()
                .find(|(_, c)| c.is_whitespace())
            {
                start += i + ch.len_utf8();
            }
            line.push_span(dots);
        }
    }
    line.push_span(text[start..hit.matched.start].to_owned());
    line.push_span(Span::styled(
        theme.clip(matched, room.saturating_sub(line.width())),
        Style::default().add_modifier(Modifier::UNDERLINED | Modifier::BOLD),
    ));
    line.push_span(theme.clip(&text[hit.matched.end..], room.saturating_sub(line.width())));
    line
}

fn preview(s: &Sessions, width: usize, height: usize, theme: Theme) -> Vec<Line<'static>> {
    let Some(row) = s.selected() else {
        return Vec::new();
    };
    let dim = Style::default().fg(theme.dim);
    let mut lines: Vec<_> = wrap_identifier(&sanitize_terminal(&row.name), width, 2)
        .into_iter()
        .map(|name| Line::styled(name, theme.heading_style()))
        .collect();
    if s.project.is_some() && !s.is_memory_only(&row.name) {
        let active = if row.meta.active > 0 {
            row.meta.active / 1_000_000_000
        } else {
            row.saved_at
        };
        let viewed = s
            .viewed
            .get(&row.name)
            .map(|t| age(*t))
            .unwrap_or_else(|| "never".into());
        lines.push(Line::styled(
            theme.clip(
                &format!(
                    "Active {} · viewed {viewed} · saved {}",
                    age(active),
                    age(row.saved_at)
                ),
                width,
            ),
            dim,
        ));
    }
    if s.is_memory_only(&row.name) {
        lines.push(Line::default());
        for line in wrap_identifier("Unsent work is kept in this window only.", width, 2) {
            lines.push(Line::styled(line, dim));
        }
        return lines;
    }
    let mut digest = s
        .preview
        .lines()
        .filter(|line| !line.starts_with("Match · "))
        .peekable();
    if digest.peek().copied() == Some(row.name.as_str()) {
        digest.next();
        if let Some(folder) = digest.next() {
            lines.push(Line::styled(
                super::super::super::composer::directory_label(
                    folder,
                    width,
                    theme.glyphs.prompt == ">",
                ),
                dim,
            ));
        }
        if let Some(count) = digest.next() {
            let when = if row.saved_at > 0 {
                format!("{}{}", theme.separator(), age(row.saved_at))
            } else {
                String::new()
            };
            lines.push(Line::styled(
                theme.clip(&format!("{count}{when}"), width),
                dim,
            ));
        }
        if let Some(branch) = digest.next_if(|line| line.starts_with("From ")) {
            lines.push(Line::styled(theme.clip(branch, width), dim));
        }
    }
    lines.push(Line::default());
    if let Some((hit, turns)) = s.snippets.get(&row.name).zip(s.turns.get(&row.name)) {
        let first = hit.turn.saturating_sub(1);
        for (index, (role, text)) in turns
            .iter()
            .enumerate()
            .skip(first)
            .take(hit.turn + 2 - first)
        {
            let user = *role == crate::llm::Role::User;
            let mut line = Line::from(Span::styled(
                if user {
                    theme.glyph("› ", "> ")
                } else {
                    "  "
                },
                if user {
                    Style::default().fg(theme.user)
                } else {
                    dim
                },
            ));
            let room = width.saturating_sub(2);
            if index == hit.turn {
                line.spans.extend(excerpt(hit, room, theme).spans);
            } else {
                let text = text.trim().lines().next().unwrap_or_default();
                line.push_span(theme.clip(&sanitize_terminal(text), room));
            }
            lines.push(line);
        }
    } else {
        let recent: Vec<_> = digest.filter(|line| !line.is_empty()).collect();
        let first = recent
            .len()
            .saturating_sub(height.saturating_sub(lines.len()));
        for line in recent.into_iter().skip(first) {
            let (label, body, style) = if let Some(body) = line.strip_prefix("you: ") {
                (
                    theme.glyph("› ", "> "),
                    body,
                    Style::default().fg(theme.user),
                )
            } else if let Some(body) = line.strip_prefix("kazi: ") {
                ("  ", body, dim)
            } else {
                ("", line, dim)
            };
            lines.push(Line::from(vec![
                Span::styled(label, style),
                Span::raw(theme.clip(body, width.saturating_sub(label.width()))),
            ]));
        }
    }
    lines
}

fn empty_message(s: &Sessions, theme: Theme) -> &'static str {
    if s.loading.is_some() {
        theme.glyph("Reading saved sessions…", "Reading saved sessions...")
    } else if s.pattern_error.is_some() {
        "Check the regular expression."
    } else if s.favorites_only && s.filter.is_empty() {
        "No starred sessions yet. Use F2 in the full list."
    } else if s.favorites_only {
        "No starred sessions match this search."
    } else if !s.filter.is_empty() {
        "No sessions match this search."
    } else {
        "No saved sessions yet."
    }
}

fn confirmation(target: &super::DeleteTarget, width: usize) -> Vec<String> {
    let name = sanitize_terminal(&target.name);
    let question = if target.memory_only {
        format!("Discard unsent work in `{name}`?")
    } else {
        format!("Delete session `{name}`?")
    };
    // Never turn two similarly named sessions into the same truncated question.
    let mut lines: Vec<_> = super::super::super::source_rows(&question, width)
        .map(str::to_owned)
        .collect();
    let scope = if target.memory_only {
        "This removes its draft and queued messages."
    } else if target.unsent {
        "This removes its history, tasks, draft and queue."
    } else {
        "This removes its history, saved tasks and queue."
    };
    lines.extend(wrap_identifier(scope, width, scope.len()));
    lines
}

pub(super) fn draw(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    s: &Sessions,
    show_keys: bool,
) -> Option<Hit> {
    let count = s.matching_rows().count();
    let width = screen.width;
    s.confirmation_clipped.set(s.confirm_delete.is_some());
    if width < 8 || screen.height < 4 {
        return None;
    }
    if let Some(target) = &s.confirm_delete {
        // An irreversible action is enabled only if the entire name and scope
        // are visible together. Never permit Enter on a shortened target.
        let area = ui::measure(screen, 92);
        let body = ui::inset(area, 2);
        let lines = confirmation(target, usize::from(body.width));
        let clipped = lines.len() + 4 > usize::from(area.height)
            || !ui::shows_shortcut(
                body,
                theme,
                target.actions(),
                ratatui::crossterm::event::KeyCode::Enter,
            );
        s.confirmation_clipped.set(clipped);
        let lines = if clipped {
            vec!["Enlarge the window to review the full name.".to_owned()]
        } else {
            lines
        };
        let h = (lines.len() as u16 + 4).min(area.height);
        let panel = ui::band(area, (area.height - h) / 2, h);
        ui::surface(f, panel, theme, ui::Role::WarnBg);
        ui::rail(f, panel, theme, theme.err);
        let inner = ui::inset(panel, 2);
        let heading = if target.memory_only {
            "Discard work"
        } else {
            "Delete session"
        };
        f.render_widget(
            Line::styled(
                heading,
                Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
            ),
            ui::row(inner, 0),
        );
        let feedback = ui::band(inner, 2, h.saturating_sub(3));
        f.render_widget(Paragraph::new(lines.join("\n")), feedback);
        let footer = ui::bottom(inner, 1);
        draw_shortcuts(f, footer, theme, &s.footer(footer.width, false));
        return Some(Hit {
            area: Rect::default(),
            step: 1,
            start: 0,
            shown: 0,
            feedback: Some(feedback),
            footer,
        });
    }
    let keys = if show_keys {
        s.footer(width, screen.height >= 9)
    } else {
        String::new()
    };
    let feedback = s.pattern_error.as_deref().or(s.feedback.as_deref());
    let badge = s
        .notice
        .as_deref()
        .map(|text| {
            clip_middle(
                text,
                usize::from(width.saturating_sub(18)),
                theme.glyphs.ellipsis,
            )
        })
        .or_else(|| {
            (count > 0).then(|| {
                let suffix = match (s.filter.trim().is_empty(), count) {
                    (true, _) => "",
                    (_, 1) => return "1 match".to_owned(),
                    _ => " matches",
                };
                format!("{} of {count}{suffix}", s.cursor + 1)
            })
        });
    let title = s.group_label();
    let page = ui::Collection::draw(
        f,
        screen,
        theme,
        ui::ListSpec {
            title,
            meta: badge.as_deref().unwrap_or_default(),
            filter: true,
            preview: if count > 0 || feedback.is_some() {
                6
            } else {
                0
            },
            footer: keys.lines().count() as u16,
        },
    );
    ui::draw_field(
        f,
        page.query,
        theme,
        "Search",
        &s.filter,
        "Messages, session names or folders",
    );
    let footer = page.footer;
    for (i, text) in keys.lines().enumerate() {
        draw_shortcuts(f, ui::row(footer, i as u16), theme, text);
    }
    let mut list = page.list;
    let pane = page.detail;
    let feedback_area = if let Some(message) = feedback {
        let lines = wrap_identifier(message, usize::from(list.width), 3);
        let (error, rest) = ui::layout::split(
            list,
            (lines.len() as u16).min(list.height.saturating_sub(1)),
        );
        f.render_widget(
            Paragraph::new(lines.join("\n")).style(Style::default().fg(theme.err)),
            error,
        );
        list = rest;
        Some(error)
    } else {
        None
    };
    if !pane.is_empty() {
        let mut lines = preview(s, pane.width as usize, pane.height as usize, theme);
        if !page.split && lines.len() > usize::from(pane.height) {
            if let Some(i) = lines.iter().position(|line| line.width() == 0) {
                lines.drain(1..=i.max(1));
            }
        }
        f.render_widget(Paragraph::new(lines), pane);
    }
    let window = ui::Choices::new(list, s.cursor, count, s.rows.len());
    let (start, shown) = (window.first, window.shown);
    let rows: Vec<_> = s.matching_rows().skip(start).take(shown).collect();
    let names: Vec<_> = rows
        .iter()
        .map(|row| sanitize_terminal(row.title()).replace(['\n', '\r'], " "))
        .collect();
    let name_w = names
        .iter()
        .map(|n| n.width())
        .max()
        .unwrap_or(0)
        .min(usize::from(list.width) * 2 / 5);
    let ascii = theme.glyphs.prompt == ">";
    let mut lines = Vec::new();
    let labels = labels(&names, name_w, theme.glyphs.ellipsis);
    for (i, (row, short)) in rows.iter().zip(labels).enumerate() {
        let selected = start + i == s.cursor;
        let marker = if s.marked.contains(&row.name) {
            "+"
        } else if selected {
            theme.glyphs.prompt
        } else {
            " "
        };
        let star = if s.favorites.contains(&row.name) && !s.is_memory_only(&row.name) {
            if ascii {
                "*"
            } else {
                "★"
            }
        } else {
            " "
        };
        let mut line = Line::from(format!(" {marker} {star} "));
        let pad = name_w.saturating_sub(short.width()) + 2;
        line.push_span(Span::styled(
            short,
            Style::default().add_modifier(Modifier::BOLD),
        ));
        line.push_span(" ".repeat(pad));
        let unsent = s.parked.contains(&row.name) || s.is_memory_only(&row.name);
        if row.name == s.current {
            line.push_span(if s.running { "Running  " } else { "Current  " });
        }
        if let Some(&label) = s
            .pending
            .get(&row.name)
            .filter(|label| line.width() + label.len() + 2 < usize::from(list.width))
        {
            let color = if label == "Draft" {
                theme.accent
            } else {
                theme.warn
            };
            line.push_span(Span::styled(
                format!("{label}  "),
                Style::default().fg(color),
            ));
        } else if unsent && line.width() + 6 < usize::from(list.width) {
            line.push_span("Unsent  ");
        }
        if row.meta.archived {
            line.push_span("Archived  ");
        }
        if let Some(branch) = s.branches.get(&row.name) {
            line.push_span(format!(
                "From {}  ",
                theme.clip(&sanitize_terminal(&branch.parent), 12)
            ));
        }
        let room = usize::from(list.width).saturating_sub(line.width() + 1);
        if let Some(hit) = s.snippets.get(&row.name) {
            line.spans.extend(excerpt(hit, room, theme).spans);
        } else if !s.is_memory_only(&row.name) {
            let desc = row
                .topic
                .as_deref()
                .or(row.cwd.as_deref())
                .unwrap_or("No messages");
            let style = if selected {
                Style::default()
            } else {
                Style::default().fg(theme.dim)
            };
            line.push_span(Span::styled(
                theme.clip(&sanitize_terminal(desc).replace('\n', " "), room),
                style,
            ));
        }
        line.push_span(" ".repeat(usize::from(list.width).saturating_sub(line.width())));
        lines.push(line.style(if selected {
            theme.selection()
        } else {
            theme.body()
        }));
    }
    if rows.is_empty() {
        lines.push(Line::styled(
            format!(" {}", empty_message(s, theme)),
            Style::default().fg(theme.dim),
        ));
    }
    for (i, line) in lines.into_iter().enumerate() {
        let row = if count == 0 {
            ui::row(list, 0)
        } else {
            window.row(start + i)
        };
        f.render_widget(line, row);
    }
    Some(Hit::choices(window, footer, feedback_area))
}
