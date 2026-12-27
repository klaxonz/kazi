//! Shared unified-diff coordinates and short previews. Missing, truncated or
//! invalid hunk ranges never invent line numbers.
use std::ops::Range;

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::{theme::sanitize_terminal, Theme};
use super::fit;

pub fn hunk_range(value: &str, sign: char) -> Option<Range<usize>> {
    let value = value.strip_prefix(sign)?;
    let (start, count) = value.split_once(',').unwrap_or((value, "1"));
    let start = start.parse::<usize>().ok()?;
    Some(start..start.checked_add(count.parse().ok()?)?)
}

/// Show the first changed lines in source order. An excerpt is deliberately
/// limited to one hunk so unrelated offsets never appear to be contiguous.
pub fn excerpt(diff: &str, t: Theme, width: usize, limit: usize) -> Vec<Line<'static>> {
    let (mut old, mut new) = (0..0, 0..0);
    let mut rows = Vec::new();
    for line in diff.lines() {
        if let Some(range) = line.strip_prefix("@@ ") {
            if !rows.is_empty() {
                break;
            }
            let mut fields = range.split_ascii_whitespace();
            old = fields
                .next()
                .and_then(|s| hunk_range(s, '-'))
                .unwrap_or_default();
            new = fields
                .next()
                .and_then(|s| hunk_range(s, '+'))
                .unwrap_or_default();
            continue;
        }
        let number = match line.as_bytes().first() {
            Some(b' ') => {
                old.next();
                new.next();
                continue;
            }
            Some(b'-') => old.next(),
            Some(b'+') => new.next(),
            _ => continue,
        };
        let Some(number) = number else { continue };
        let label = format!(" {number:>4}  ");
        let style = t.diff_row_style(line);
        let text = sanitize_terminal(&line[1..]);
        let room = width.saturating_sub(label.width() + 2);
        rows.push(
            Line::from(vec![
                Span::styled(label, Style::default().fg(t.faint)),
                Span::styled(format!("{} ", &line[..1]), style),
                Span::styled(fit(&text, room, t.glyphs.ellipsis), style),
            ])
            .style(style),
        );
        if rows.len() == limit {
            break;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_obeys_hunk_boundaries_and_uses_independent_coordinates() {
        let rows = excerpt(
            "@@ -7,2 +16,3 @@\n a\n--- old\n+++ new\n+next\n@@ -12 +19 @@\n-old\n+new",
            Theme::default(),
            60,
            4,
        );
        let text: Vec<_> = rows
            .iter()
            .map(|line| line.to_string().trim().to_owned())
            .collect();
        assert_eq!(text, ["8  - -- old", "17  + ++ new", "18  + next"]);
        assert!(excerpt(
            "--- a\n+++ b\n@@ -x +y @@\n-invalid",
            Theme::default(),
            40,
            3
        )
        .is_empty());
    }
}
