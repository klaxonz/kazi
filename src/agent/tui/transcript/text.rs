use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::theme::sanitize_terminal;

/// Wrap plain (non-markdown) text preserving line breaks and indentation.
/// Terminal control characters from command output are stripped so an ANSI
/// escape sequence can never corrupt the screen.
pub fn wrap_plain(
    text: &str,
    style: Style,
    width: usize,
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut first = true;
    for source in text.split('\n') {
        let prefix = if first {
            first_prefix.clone()
        } else {
            cont_prefix.clone()
        };
        first = false;
        let prefix_w = spans_width(&prefix);
        let avail = width.saturating_sub(prefix_w).max(4);
        let source = sanitize_terminal(source);
        for (k, row) in wrap_chars(&source, avail).into_iter().enumerate() {
            let mut spans = if k == 0 {
                prefix.clone()
            } else {
                cont_prefix.clone()
            };
            spans.push(Span::styled(row, style));
            out.push(Line::from(spans));
        }
    }
    if out.is_empty() {
        out.push(Line::from(first_prefix));
    }
    out
}

/// Greedy char wrap that prefers breaking at a space.
fn wrap_chars(line: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let remaining = chars.len() - start;
        if remaining <= width {
            rows.push(chars[start..].iter().collect());
            break;
        }
        let hard = start + width;
        let end = (start..hard)
            .rev()
            .find(|&i| chars[i] == ' ')
            .unwrap_or(hard);
        let end = if end == start { hard } else { end };
        rows.push(chars[start..end].iter().collect());
        start = end;
        while start < chars.len() && chars[start] == ' ' {
            start += 1;
        }
        if start >= chars.len() {
            break;
        }
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

pub(super) fn spans_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

/// Trim a span list to `width` display columns, adding `…` when clipped.
pub(in super::super) fn clip_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut out = Vec::with_capacity(spans.len());
    let mut used = 0usize;
    for span in spans {
        if used >= width {
            break;
        }
        let mut text = String::new();
        let mut clipped = false;
        for ch in span.content.chars() {
            let cw = ch.width().unwrap_or(0);
            if used + cw > width {
                clipped = true;
                break;
            }
            text.push(ch);
            used += cw;
        }
        if clipped {
            if !text.is_empty() {
                if used < width {
                    text.push('…');
                }
                out.push(Span::styled(text, span.style));
            }
            break;
        }
        out.push(Span::styled(text, span.style));
    }
    out
}

pub(super) fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}
