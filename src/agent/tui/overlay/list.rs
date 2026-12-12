use std::cell::Cell;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::theme::{Theme, ThemeName};
use super::super::wrap_ranges;
use super::{centred, clear_block, clip, modal_width, wrap_identifier};

/// A list overlay's clickable content area: the first visible row and how many
/// rows it shows. The event loop turns a click into a cursor index.
#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub area: Rect,
    pub start: usize,
    pub shown: usize,
    pub(in super::super) feedback: Option<Rect>,
    pub(in super::super) footer: Rect,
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
    pub(super) max_width: u16,
    /// Show the selected row's full left column wrapped above the footer when
    /// a narrow terminal still had to clip it in the list.
    pub(super) expand_clipped: bool,
    pub(super) failure: Option<ListFeedback<'a>>,
}

pub(super) struct ListFeedback<'a> {
    pub(super) summary: &'a str,
    pub(super) details: Option<(&'a str, &'a Cell<usize>)>,
}

pub(super) fn draw_filter_bar(
    f: &mut Frame,
    inner: Rect,
    theme: Theme,
    label: &str,
    query: &str,
    placeholder: &str,
) {
    if inner.width == 0 || inner.height < 2 {
        return;
    }
    let bar_bg = if theme.name == ThemeName::Mono {
        Style::default()
    } else {
        Style::default().bg(theme.header_bg)
    };
    let bar_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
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
        "█"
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
    f.render_widget(Paragraph::new(Line::from(spans)).style(bar_bg), bar_area);
    f.render_widget(
        Paragraph::new(Line::styled(
            theme.glyphs.hbar.repeat(inner.width as usize),
            Style::default().fg(theme.border),
        )),
        Rect {
            x: inner.x,
            y: inner.y + 1,
            width: inner.width,
            height: 1,
        },
    );
}

fn feedback_lines(text: &str, inner_width: usize) -> Vec<Line<'static>> {
    let width = inner_width.saturating_sub(2);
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
    let extra_footer = u16::from(modal.footer.contains('\n') && screen.height >= 12);
    let chrome = if modal.filter_label.is_some() {
        6u16
    } else {
        4u16
    } + extra_footer;
    let inner_w = modal_width(screen, modal.max_width).saturating_sub(2) as usize;
    let name_w = name_column(modal.rows, inner_w);
    let detail_lines: Vec<String> = if modal.expand_clipped && inner_w >= 10 {
        modal
            .rows
            .get(modal.cursor)
            .map(|(left, _)| left.as_str())
            .filter(|left| UnicodeWidthStr::width(*left) > name_w)
            .map(|left| wrap_identifier(left, inner_w.saturating_sub(2), 3))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let want_detail = if detail_lines.is_empty() {
        0u16
    } else {
        1 + detail_lines.len() as u16
    };
    let mut summary = Vec::new();
    let mut technical = Vec::new();
    let mut technical_scroll = None;
    if let Some(failure) = modal.failure {
        summary = feedback_lines(failure.summary, inner_w);
        if let Some((details, scroll)) = failure.details {
            technical = feedback_lines(details, inner_w);
            technical_scroll = Some(scroll);
        }
    }
    let height =
        (modal.rows.len() + usize::from(chrome + want_detail) + summary.len() + technical.len())
            .clamp(6, usize::from(screen.height.saturating_sub(2).max(6))) as u16;
    let rect = centred(screen, modal.max_width, height);
    clear_block(f, rect, theme, modal.title, Some(&modal.badge));

    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    let show_filter = inner.height >= 4 && modal.filter_label.is_some();
    if show_filter {
        draw_filter_bar(
            f,
            inner,
            theme,
            modal.filter_label.unwrap_or(theme.glyphs.prompt),
            modal.filter_query,
            modal.filter_placeholder,
        );
    }
    let top_used = if show_filter { 2u16 } else { 0u16 };
    let avail_above_footer = inner.height.saturating_sub(top_used + 1 + extra_footer);
    let summary_h = summary
        .len()
        .min(avail_above_footer.saturating_sub(1) as usize) as u16;
    let technical_h = technical
        .len()
        .min(avail_above_footer.saturating_sub(summary_h + 1) as usize / 2)
        as u16;
    let feedback_h = summary_h + technical_h;
    let avail_above_footer = avail_above_footer.saturating_sub(feedback_h);
    let detail_h = if want_detail > 0 && avail_above_footer >= want_detail + 2 {
        want_detail
    } else {
        0
    };
    let list_area = Rect {
        x: inner.x,
        y: inner.y + top_used,
        width: inner.width,
        height: avail_above_footer.saturating_sub(detail_h),
    };
    let visible = list_area.height as usize;
    let (start, shown) = window(modal.cursor, modal.rows.len(), visible);
    // one name column for the whole list: every description starts in
    // the same place
    let name_w = name_column(modal.rows, list_area.width as usize);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(shown);
    for (i, (left, right)) in modal.rows.iter().enumerate().skip(start).take(shown) {
        let selected = i == modal.cursor;
        lines.push(list_row(
            left,
            right,
            name_w,
            selected,
            list_area.width as usize,
            theme,
        ));
    }
    if modal.rows.is_empty() {
        let message = match (modal.title, modal.filter_query.is_empty()) {
            ("loading sessions", _) => "  Reading saved conversations…",
            ("favorites", true) => "  Press Tab for all sessions. F2 adds a favorite.",
            ("search", true) => "  Type a word or phrase to find messages.",
            ("sessions", true) => "  No saved sessions yet.",
            (_, true) => "  No options available.",
            _ => "  No matches. Try a shorter search.",
        };
        lines.push(Line::styled(message, Style::default().fg(theme.dim)));
    }
    f.render_widget(Paragraph::new(lines), list_area);

    if detail_h > 0 {
        let div_y = list_area.bottom();
        f.render_widget(
            Paragraph::new(Line::styled(
                theme.glyphs.hbar.repeat(inner.width as usize),
                Style::default().fg(theme.border),
            )),
            Rect {
                x: inner.x,
                y: div_y,
                width: inner.width,
                height: 1,
            },
        );
        let bold_text = Style::default().fg(theme.text).add_modifier(Modifier::BOLD);
        let detail_rendered: Vec<Line<'static>> = detail_lines
            .iter()
            .take((detail_h - 1) as usize)
            .enumerate()
            .map(|(idx, seg)| {
                if idx == 0 && !seg.starts_with('/') {
                    if let Some((prov, rest)) = seg.split_once('/') {
                        return Line::from(vec![
                            Span::styled(format!(" {prov}/"), Style::default().fg(theme.dim)),
                            Span::styled(rest.to_string(), bold_text),
                        ]);
                    }
                }
                Line::styled(format!(" {seg}"), bold_text)
            })
            .collect();
        f.render_widget(
            Paragraph::new(detail_rendered),
            Rect {
                x: inner.x,
                y: div_y + 1,
                width: inner.width,
                height: detail_h - 1,
            },
        );
    }

    let feedback = (feedback_h != 0).then(|| {
        Rect::new(
            inner.x,
            list_area.bottom() + detail_h,
            inner.width,
            feedback_h,
        )
    });
    if let Some(area) = feedback {
        f.render_widget(
            Paragraph::new(summary).style(Style::default().fg(theme.err)),
            Rect {
                height: summary_h,
                ..area
            },
        );
        if let Some(scroll) = technical_scroll.filter(|_| technical_h > 0) {
            let offset = scroll.get().min(technical.len() - technical_h as usize);
            scroll.set(offset);
            let lines: Vec<_> = technical
                .into_iter()
                .skip(offset)
                .take(technical_h as usize)
                .collect();
            f.render_widget(
                Paragraph::new(lines).style(Style::default().fg(theme.dim)),
                Rect {
                    y: area.y + summary_h,
                    height: technical_h,
                    ..area
                },
            );
        }
    }

    let footer_text = if show_filter || modal.filter_query.is_empty() {
        modal.footer
    } else {
        format!(
            "{} {}_ · {}",
            modal.filter_label.unwrap_or("filter:"),
            modal.filter_query,
            modal.footer
        )
    };
    let footer = Rect::new(
        inner.x,
        inner.bottom().saturating_sub(1 + extra_footer),
        inner.width,
        inner.height.min(1 + extra_footer),
    );
    for (row, line) in footer_text.lines().take(footer.height as usize).enumerate() {
        let area = Rect::new(footer.x, footer.y + row as u16, footer.width, 1);
        super::draw_shortcuts(f, area, theme, line);
    }
    Some(Hit {
        area: Rect {
            height: visible as u16,
            ..list_area
        },
        start,
        shown,
        feedback,
        footer: if show_filter || modal.filter_query.is_empty() {
            footer
        } else {
            Rect::default()
        },
    })
}

/// The width of the name column of a list.
///
/// Every description starts on the SAME column, so the list reads as a
/// table. The old renderer padded each row's description out to the right
/// edge instead, which turned the palette into a staircase: no two
/// descriptions began in the same place, and the eye had to re-anchor on
/// every row.
pub(in super::super) fn name_column(rows: &[(String, String)], width: usize) -> usize {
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

pub(in super::super) fn list_row(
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
        clip(left, name_w)
    };
    let left_w = UnicodeWidthStr::width(left.as_str());
    let room = width.saturating_sub(3 + name_w + 2);
    let right = if right.is_empty() {
        String::new()
    } else if UnicodeWidthStr::width(right) <= room {
        right.to_string()
    } else if room < 12 {
        String::new()
    } else {
        clip(right, room)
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
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.key)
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

/// `(start, shown)` for a list window that keeps `cursor` visible.
pub(in super::super) fn window(cursor: usize, len: usize, cap: usize) -> (usize, usize) {
    if cap == 0 || len == 0 {
        return (0, 0);
    }
    let shown = len.min(cap);
    let start = if cursor >= shown {
        (cursor + 1 - shown).min(len - shown)
    } else {
        0
    };
    (start, shown)
}

/// Middle-ellipsis clip for `provider/model` IDs: keeps the leading provider
/// prefix and the distinguishing model/variant suffix when a narrow terminal
/// cannot fit the full string on one row.
fn clip_middle(s: &str, n: usize, ellipsis: &str) -> String {
    let n = n.max(4);
    if UnicodeWidthStr::width(s) <= n {
        return s.to_string();
    }
    let ell_w = UnicodeWidthStr::width(ellipsis);
    if n <= ell_w + 4 {
        return clip(s, n);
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
