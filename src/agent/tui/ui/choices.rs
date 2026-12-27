//! Filter fields, aligned choices and model/path elision for every picker.
use super::super::{Theme, ThemeName};
use super::fit;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

pub fn draw_field(
    f: &mut Frame,
    inner: Rect,
    theme: Theme,
    label: &str,
    query: &str,
    placeholder: &str,
) {
    let query = super::super::theme::sanitize_terminal(query).replace('\n', " ");
    let bar_bg = if theme.name == ThemeName::Mono {
        Style::default()
    } else {
        Style::default().bg(theme.header_bg)
    };
    let mut spans = vec![Span::styled(
        format!(" {label} "),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    let caret = if theme.glyphs.prompt == ">" {
        "_"
    } else {
        "▏"
    };
    if query.is_empty() {
        spans.push(Span::styled(caret, Style::default().fg(theme.accent)));
        spans.push(Span::styled(
            format!(" {placeholder}"),
            Style::default().fg(theme.faint),
        ));
    } else {
        let max_q = (inner.width as usize).saturating_sub(UnicodeWidthStr::width(label) + 4);
        let mut used = 0;
        let start = query
            .char_indices()
            .rev()
            .take_while(|(_, ch)| {
                used += unicode_width::UnicodeWidthChar::width(*ch).unwrap_or(0);
                used <= max_q
            })
            .last()
            .map_or(query.len(), |(index, _)| index);
        spans.push(Span::styled(&query[start..], theme.body()));
        spans.push(Span::styled(caret, Style::default().fg(theme.accent)));
    }
    let used: usize = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    if used < inner.width as usize {
        spans.push(Span::raw(" ".repeat(inner.width as usize - used)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)).style(bar_bg), inner);
}

pub fn name_column(rows: &[(String, String)], width: usize) -> usize {
    let max_right = rows
        .iter()
        .map(|(_, r)| UnicodeWidthStr::width(r.as_str()))
        .max()
        .unwrap_or(0);
    let cap = name_cap(width, max_right);
    rows.iter()
        .map(|(l, _)| UnicodeWidthStr::width(l.as_str()).min(cap))
        .max()
        .unwrap_or(cap)
}

/// How wide a name may get: up to 45% (capped at 26) when paired with prose
/// descriptions, or all the horizontal room the right column does not need.
fn name_cap(width: usize, max_right: usize) -> usize {
    let max_fit = width.saturating_sub(4);
    if max_fit == 0 {
        return 0;
    }
    let prose_cap = (max_fit * 45 / 100).clamp(10.min(max_fit), 26.min(max_fit));
    let spare = if max_right == 0 {
        max_fit
    } else {
        // 3 (" ❯ ") + 2 (column gap) + max_right + 1 (right margin)
        width.saturating_sub(max_right + 6)
    };
    prose_cap.max(spare).min(max_fit)
}

pub fn list_row(
    left: &str,
    right: &str,
    name_w: usize,
    selected: bool,
    width: usize,
    theme: Theme,
) -> Line<'static> {
    let marker = if selected { theme.glyphs.prompt } else { " " };
    // Two columns: the name is padded to the list's name column, and the
    // description starts right after it. Slash-separated IDs (`provider/model`)
    // keep both ends when clipped so a shared routing prefix never hides the
    // model suffix; prose descriptions that would be crushed into a "…" stub
    // are dropped cleanly, while short badges (`● current`, `#1`) that fit stay.
    let left = if !left.starts_with('/') && left.contains('/') {
        clip_middle(left, name_w, theme.glyphs.ellipsis)
    } else {
        fit(left, name_w, theme.glyphs.ellipsis)
    };
    let left_w = UnicodeWidthStr::width(left.as_str());
    let room = width.saturating_sub(3 + name_w + 2 + 1);
    let right = if right.is_empty() {
        String::new()
    } else if UnicodeWidthStr::width(right) <= room {
        right.to_string()
    } else if room < 12 {
        String::new()
    } else {
        fit(right, room, theme.glyphs.ellipsis)
    };
    let right_w = UnicodeWidthStr::width(right.as_str());
    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        format!(" {marker} "),
        Style::default()
            .fg(if selected { theme.accent } else { theme.dim })
            .add_modifier(Modifier::BOLD),
    )];
    if !selected && !left.starts_with('/') {
        if let Some((prov, model)) = left.split_once('/') {
            spans.push(Span::styled(
                format!("{prov}/"),
                Style::default().fg(theme.dim),
            ));
            spans.push(Span::styled(
                model.to_string(),
                Style::default().fg(theme.text),
            ));
        } else {
            spans.push(Span::styled(left, Style::default().fg(theme.text)));
        }
    } else {
        spans.push(Span::styled(
            left,
            if selected {
                theme.key_style().add_modifier(Modifier::BOLD)
            } else {
                theme.body()
            },
        ));
    }
    let mut used = 3 + left_w;
    if !right.is_empty() {
        let gap = name_w.saturating_sub(left_w) + 2;
        if used + gap + right_w <= width {
            spans.push(Span::raw(" ".repeat(gap)));
            used += gap;
            let right_style = if selected {
                Style::default()
            } else if right.ends_with("Ready") || right.ends_with("current") {
                Style::default().fg(theme.ok)
            } else if right.ends_with("Unavailable") || right.ends_with("Failed") {
                Style::default().fg(theme.err)
            } else if right.ends_with("Rate limited") {
                Style::default().fg(theme.warn)
            } else if right.ends_with("Testing") {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.dim)
            };
            spans.push(Span::styled(right, right_style));
            used += right_w;
        }
    }
    if used < width {
        spans.push(Span::raw(" ".repeat(width - used)));
    }
    let line = Line::from(spans);
    if selected {
        line.style(theme.selection())
    } else {
        line
    }
}

/// Middle-ellipsis clip for `provider/model` IDs: keeps the leading provider
/// prefix and the distinguishing model/variant suffix when a narrow terminal
/// cannot fit the full string on one row.
pub fn clip_middle(s: &str, n: usize, ellipsis: &str) -> String {
    if UnicodeWidthStr::width(s) <= n {
        return s.to_string();
    }
    let ell_w = UnicodeWidthStr::width(ellipsis);
    if n <= ell_w + 4 {
        return fit(s, n, ellipsis);
    }
    let budget = n - ell_w;
    let prov_prefix = s
        .split_once('/')
        .map(|(p, _)| UnicodeWidthStr::width(p) + 1)
        .unwrap_or(0);
    let head_cap = (budget * 35 / 100).max(prov_prefix.min(budget / 2)).max(1);
    let mut head = String::new();
    let mut head_w = 0usize;
    for ch in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if head_w + w > head_cap {
            break;
        }
        head.push(ch);
        head_w += w;
    }
    let tail_cap = budget.saturating_sub(head_w);
    let mut tail_chars: Vec<char> = Vec::new();
    let mut tail_w = 0usize;
    for ch in s.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if tail_w + w > tail_cap {
            break;
        }
        tail_chars.push(ch);
        tail_w += w;
    }
    tail_chars.reverse();
    let tail: String = tail_chars.into_iter().collect();
    format!("{head}{ellipsis}{tail}")
}
