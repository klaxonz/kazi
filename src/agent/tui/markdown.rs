//! Markdown rendering for the transcript.
//!
//! The model writes markdown; the terminal deserves better than raw `**` and
//! backticks. This module turns assistant text into styled, pre-wrapped
//! [`Line`]s: headings, emphasis, inline code, links, bullet/numbered lists,
//! blockquotes, tables, horizontal rules, and fenced code blocks with syntax
//! highlighting.
//!
//! Everything is wrapped here (not by `Paragraph`) so the transcript's scroll
//! arithmetic can count real screen rows. Unknown constructs degrade to plain
//! text — never dropped.
//!
//! Prose has a stable left edge and a reading width. A table that cannot fit
//! its columns stacks one field per line instead of squeezing them.

use std::sync::Arc;

use ratatui::layout::Alignment;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::highlight::{self, Lang};
use super::theme::{Theme, ThemeName};

/// Positions in the wrapped answer, before the transcript adds its gutter.
pub(super) struct CodeHeader {
    pub row: usize,
    pub block: usize,
    pub open: usize,
    pub copy: usize,
}

/// Terminal cells before the transcript adds its gutter. A wrapped title
/// has one hit per visible segment, all sharing the exact destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LinkHit {
    pub row: usize,
    pub col: usize,
    pub width: usize,
    pub url: Arc<str>,
}

#[derive(Default)]
struct LinkTargets(Vec<Arc<str>>);

impl LinkTargets {
    // Span styles survive wrapping and table alignment. Reserve the unused
    // underline color during this render only, then strip it before drawing.
    fn style(&mut self, url: &str, base: Style, theme: &Theme) -> Option<Style> {
        let (scheme, rest) = url.split_once("://")?;
        if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            || rest.is_empty()
            || url.contains(char::is_whitespace)
            || self.0.len() >= 1 << 24
            || !reqwest::Url::parse(url).is_ok_and(|parsed| parsed.has_host())
        {
            return None;
        }
        let [_, r, g, b] = (self.0.len() as u32).to_be_bytes();
        self.0.push(Arc::from(url));
        let style = base.fg(theme.link).underline_color(Color::Rgb(r, g, b));
        Some(if theme.name == ThemeName::Mono {
            style.add_modifier(Modifier::UNDERLINED)
        } else {
            style.remove_modifier(Modifier::UNDERLINED)
        })
    }

    fn finish(self, lines: &mut [Line<'static>]) -> Vec<LinkHit> {
        let mut hits = Vec::new();
        if self.0.is_empty() {
            return hits;
        }
        for (row, line) in lines.iter_mut().enumerate() {
            let mut col = 0;
            for span in &mut line.spans {
                let width = span.width();
                if let Some(Color::Rgb(r, g, b)) = span.style.underline_color {
                    let id = u32::from_be_bytes([0, r, g, b]) as usize;
                    if let Some(url) = self.0.get(id) {
                        span.style.underline_color = None;
                        if width > 0 {
                            hits.push(LinkHit {
                                row,
                                col,
                                width,
                                url: url.clone(),
                            });
                        }
                    }
                }
                col += width;
            }
        }
        hits
    }
}

/// Render assistant markdown into terminal lines for a given body width.
pub(super) fn render(
    text: &str,
    theme: Theme,
    width: usize,
    on_code: impl FnMut(CodeHeader),
) -> (Vec<Line<'static>>, Vec<LinkHit>) {
    render_document(text, theme, width, on_code, None, true)
}

type BlockStarts = Vec<(usize, usize)>;

/// The full reader uses zero-based source and output block starts on resize.
pub(super) fn render_full(
    text: &str,
    theme: Theme,
    width: usize,
) -> (Vec<Line<'static>>, BlockStarts) {
    let mut starts = Vec::new();
    let (lines, _) = render_document(text, theme, width, |_| {}, Some(&mut starts), false);
    (lines, starts)
}

pub(super) fn preview_index(text: &str, theme: Theme, width: usize) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    render_document(text, theme, width, |_| {}, Some(&mut starts), true);
    starts
}

fn render_document(
    text: &str,
    theme: Theme,
    width: usize,
    mut on_code: impl FnMut(CodeHeader),
    mut starts: Option<&mut BlockStarts>,
    preview: bool,
) -> (Vec<Line<'static>>, Vec<LinkHit>) {
    let width = width.max(12);
    let mut links = LinkTargets::default();
    // never let a stray control byte (ANSI colour from a pasted log, CRLF...)
    // reach the terminal unescaped
    let clean = super::theme::sanitize_terminal(text);
    let src: Vec<&str> = clean.split('\n').collect();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut i = 0usize;
    let mut block = 0;
    let mut last_item = false;

    while i < src.len() {
        let previous_item = std::mem::take(&mut last_item);
        let raw = src[i];
        let trimmed = raw.trim_end();
        let t = trimmed.trim_start();
        if !t.is_empty() {
            if let Some(index) = starts.as_mut() {
                index.push((i, out.len()));
            }
        }

        // ---- fenced code -------------------------------------------------
        if let Some((marker, info)) = fence_parts(t) {
            let start = i + 1;
            i = start;
            while i < src.len() && !is_fence_close(src[i].trim(), marker) {
                i += 1;
            }
            let closed = i < src.len();
            let row = out.len();
            if let Some((open, copy)) = render_code(
                &mut out,
                &src[start..i],
                info,
                closed,
                theme,
                width,
                preview,
            ) {
                on_code(CodeHeader {
                    row,
                    block,
                    open,
                    copy,
                });
            }
            block += 1;
            i += usize::from(closed);
            continue;
        }
        if trimmed.is_empty() {
            // Collapse whitespace as we go so recorded header rows never move.
            if !last_is_blank(&out) {
                out.push(Line::default());
            }
            i += 1;
            continue;
        }
        // ---- horizontal rule --------------------------------------------
        if is_rule(t) {
            out.push(Line::styled(
                " ".repeat(2) + &theme.glyphs.hbar.repeat(width.saturating_sub(2).max(1)),
                Style::default().fg(theme.border),
            ));
            i += 1;
            continue;
        }
        // ---- heading -----------------------------------------------------
        if let Some((level, title)) = heading(t) {
            if !last_is_blank(&out) {
                out.push(Line::default());
            }
            // Navigation should land on the heading, not the gap above it.
            if let Some((_, row)) = starts.as_mut().and_then(|index| index.last_mut()) {
                *row = out.len();
            }
            // Reserve the question marker for the user. Subheadings share
            // the prose edge, including continuations and monochrome output.
            let style = match level {
                1 => theme.heading_style().add_modifier(Modifier::UNDERLINED),
                2 | 3 => theme.heading_style(),
                _ => Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
            };
            out.extend(wrap_inline(
                title,
                theme,
                width,
                style,
                vec![],
                vec![],
                &mut links,
            ));
            if level <= 2 {
                out.push(Line::default());
            } else {
                while src.get(i + 1).is_some_and(|line| line.trim().is_empty()) {
                    i += 1;
                }
            }
            i += 1;
            continue;
        }
        // ---- table -------------------------------------------------------
        if starts_table(&src[i..]) {
            if !last_is_blank(&out) {
                out.push(Line::default());
                if let Some((_, row)) = starts.as_mut().and_then(|index| index.last_mut()) {
                    *row = out.len();
                }
            }
            let (rendered, consumed) = render_table(&src[i..], theme, width, &mut links);
            out.extend(rendered);
            out.push(Line::default());
            i += consumed;
            continue;
        }
        // ---- blockquote --------------------------------------------------
        if t.starts_with('>') {
            if previous_item {
                out.push(Line::default());
            }
            i += render_quote(&src[i..], &mut out, theme, width, &mut links);
            continue;
        }
        // ---- list item ---------------------------------------------------
        if let Some(item) = list_item(t) {
            let item_indent = leading_spaces(raw);
            let depth = (item_indent / 2).min(list_depth_cap(width));
            let mut body = item.text;
            i += 1;
            // Indented continuation lines belong to the same item, but never
            // swallow a nested block construct the outer loop should render.
            while i < src.len()
                && !src[i].trim().is_empty()
                && leading_spaces(src[i]) >= item_indent + 2
                && list_item(src[i].trim_start()).is_none()
                && heading(src[i].trim()).is_none()
                && !src[i].trim_start().starts_with('>')
                && fence_parts(src[i].trim()).is_none()
                && !is_rule(src[i].trim())
                && !is_table_row(src[i].trim())
            {
                append_line(&mut body, src[i - 1], src[i].trim());
                i += 1;
            }
            let indent = "  ".repeat(depth);
            let bullet = match item.marker {
                Marker::Bullet => {
                    let mark = if depth == 0 {
                        theme.glyphs.bullet
                    } else {
                        theme.glyphs.open_circle
                    };
                    Span::styled(format!("{indent}{mark} "), theme.markdown_marker())
                }
                Marker::Number(n) => {
                    Span::styled(format!("{indent}{n}. "), theme.markdown_marker())
                }
                Marker::Todo(done) => {
                    let mark = match (theme.glyphs.prompt == ">", done) {
                        (true, true) => "[x]",
                        (true, false) => "[ ]",
                        (false, true) => theme.glyphs.ok,
                        (false, false) => "□",
                    };
                    let color = if done { theme.ok } else { theme.accent };
                    Span::styled(format!("{indent}{mark} "), Style::default().fg(color))
                }
            };
            let pad = UnicodeWidthStr::width(bullet.content.as_ref());
            let cont_prefix = vec![Span::raw(" ".repeat(pad))];
            let style = if item.marker == Marker::Todo(true) {
                Style::default().fg(theme.dim)
            } else {
                theme.body()
            };
            let lines = wrap_inline(
                &body,
                theme,
                width,
                style,
                vec![bullet],
                cont_prefix,
                &mut links,
            );
            last_item = true;
            out.extend(lines);
            continue;
        }

        // ---- paragraph ---------------------------------------------------
        let mut body = String::new();
        while i < src.len() {
            let line = src[i];
            let t = line.trim();
            if t.is_empty()
                || fence_parts(t).is_some()
                || is_rule(t)
                || heading(t).is_some()
                || list_item(t).is_some()
                || t.starts_with('>')
                || is_table_row(t)
            {
                break;
            }
            if !body.is_empty() && (semantic_line(t) || semantic_line(src[i - 1].trim())) {
                break;
            }
            join_prose(&mut body, t);
            i += 1;
            if i < src.len() && hard_break(line) {
                if line.ends_with('\\') {
                    body.pop();
                }
                break;
            }
        }
        if body.is_empty() {
            // nothing consumed: render the raw line so text is never dropped
            body = t.to_string();
            i += 1;
        }
        out.extend(wrap_inline(
            &body,
            theme,
            width,
            theme.body(),
            Vec::new(),
            Vec::new(),
            &mut links,
        ));
    }

    while !out.is_empty() && last_is_blank(&out) {
        out.pop();
    }
    let hits = links.finish(&mut out);
    (out, hits)
}

/// Keep the full marker. A four-backtick example may contain triple fences.
pub(super) fn fence_parts(t: &str) -> Option<(&str, &str)> {
    let marker = t.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let run = t.chars().take_while(|ch| *ch == marker).count();
    if run < 3 {
        return None;
    }
    Some((&t[..run], t[run..].trim()))
}

pub(super) fn is_fence_close(t: &str, fence: &str) -> bool {
    t.starts_with(fence) && t.as_bytes().iter().all(|&b| b == fence.as_bytes()[0])
}

/// Every *closed* fenced code block in `text`, in source order, as
/// `(language, code)` slices borrowed from `text`.
///
/// `language` is the first word of the fence's info string (`""` when the
/// fence has none), not the whole attribute list. `code` is the raw text
/// between the fences with the final line break — the one that starts the
/// closing fence line — removed; no language, line numbers or frame glyphs
/// are included. A fence that is never closed is not reported, matching the
/// renderer: everything after it is code, so no later fence is a block.
pub(super) fn fenced_blocks(text: &str) -> Vec<(&str, &str)> {
    let mut blocks: Vec<(&str, &str)> = Vec::new();
    let mut pos = 0usize;
    while pos < text.len() {
        let line_end = text[pos..].find('\n').map_or(text.len(), |off| pos + off);
        let next = (line_end + 1).min(text.len());
        let Some((marker, info)) = fence_parts(text[pos..line_end].trim()) else {
            pos = next.max(pos + 1);
            continue;
        };
        let lang = info.split_whitespace().next().unwrap_or("");
        let code_start = next;
        let mut close: Option<(usize, usize)> = None;
        let mut scan = code_start;
        while scan <= text.len() {
            let scan_end = text[scan..].find('\n').map_or(text.len(), |off| scan + off);
            if is_fence_close(text[scan..scan_end].trim(), marker) {
                close = Some((scan, scan_end));
                break;
            }
            if scan_end >= text.len() {
                break;
            }
            scan = scan_end + 1;
        }
        let Some((close_start, close_end)) = close else {
            break;
        };
        blocks.push((
            lang,
            &text[code_start..trim_final_break(text, code_start, close_start)],
        ));
        pos = (close_end + 1).min(text.len());
    }
    blocks
}

/// End of a code body: drops the line break that belongs to the closing fence.
fn trim_final_break(text: &str, start: usize, end: usize) -> usize {
    if end <= start {
        return end;
    }
    let mut end = end - 1;
    if end > start && text.as_bytes()[end - 1] == b'\r' {
        end -= 1;
    }
    end
}

fn leading_spaces(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

fn last_is_blank(out: &[Line<'static>]) -> bool {
    out.last()
        .map(|line| line.spans.iter().all(|s| s.content.trim().is_empty()))
        .unwrap_or(true)
}

/// Deepest list indent that still leaves room for text. Indents are two
/// columns per level, capped so a narrow terminal keeps most of its width.
fn list_depth_cap(width: usize) -> usize {
    (((width / 3).saturating_sub(2)) / 2).min(6)
}

fn is_rule(t: &str) -> bool {
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3 && compact.chars().all(|c| c == '-' || c == '*' || c == '_')
}

pub(super) fn heading(t: &str) -> Option<(usize, &str)> {
    let level = t.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = t[level..].strip_prefix(' ')?;
    let trimmed = rest.trim_end();
    // A closing `#` run only counts when a space separates it from the text,
    // so `## C#` keeps its sharp instead of ending as `C`.
    let bare = trimmed.trim_end_matches('#');
    let title = if bare.len() < trimmed.len() && bare.ends_with(' ') {
        bare.trim_end()
    } else {
        trimmed
    };
    Some((level, title))
}

/// A quoted blank line separates paragraphs. A GitHub alert marker is only
/// special on a line of its own at the start of the quote.
fn render_quote(
    src: &[&str],
    out: &mut Vec<Line<'static>>,
    theme: Theme,
    width: usize,
    links: &mut LinkTargets,
) -> usize {
    let first = src[0].trim_start()[1..].trim();
    let alert = match first {
        "[!NOTE]" => Some(("Note", theme.tool)),
        "[!TIP]" => Some(("Tip", theme.accent_alt)),
        "[!IMPORTANT]" => Some(("Important", theme.accent)),
        "[!WARNING]" => Some(("Warning", theme.warn)),
        "[!CAUTION]" => Some(("Caution", theme.err)),
        _ => None,
    };
    let color = alert.map_or(theme.accent_alt, |(_, color)| color);
    let rail = vec![Span::styled(
        format!("{} ", theme.glyphs.user_bar),
        Style::default().fg(color),
    )];
    let mut i = 0;
    let style = if let Some((label, _)) = alert {
        let title = Style::default().fg(color).add_modifier(Modifier::BOLD);
        out.extend(wrap_inline(
            label,
            theme,
            width,
            title,
            rail.clone(),
            rail.clone(),
            links,
        ));
        i += 1;
        theme.body()
    } else {
        Style::default().fg(theme.quote)
    };
    let mut body = String::new();
    let mut gap = false;
    while let Some(rest) = src
        .get(i)
        .and_then(|line| line.trim_start().strip_prefix('>'))
    {
        let text = rest.trim();
        if text.is_empty() {
            if !body.is_empty() {
                out.extend(wrap_inline(
                    &body,
                    theme,
                    width,
                    style,
                    rail.clone(),
                    rail.clone(),
                    links,
                ));
                body.clear();
                gap = true;
            }
        } else {
            if gap {
                out.push(Line::from(rail.clone()));
                gap = false;
            }
            if body.is_empty() {
                body.push_str(text);
            } else {
                append_line(&mut body, src[i - 1].trim_start()[1..].trim_start(), text);
            }
        }
        i += 1;
    }
    if !body.is_empty() {
        out.extend(wrap_inline(
            &body,
            theme,
            width,
            style,
            rail.clone(),
            rail,
            links,
        ));
    }
    i
}

fn render_code(
    out: &mut Vec<Line<'static>>,
    code: &[&str],
    info: &str,
    closed: bool,
    theme: Theme,
    width: usize,
    preview: bool,
) -> Option<(usize, usize)> {
    let tag = info.split_whitespace().next().unwrap_or("text");
    let lang = Lang::parse(tag);
    let bar = Style::default().bg(theme.surface(theme.accent, 12));
    let edge = Style::default().fg(theme.border_active);
    let buttons = closed && width >= 24 && code.iter().any(|line| !line.trim().is_empty());
    let right = if buttons { width - 12 } else { width - 1 };
    let name = clip_label(if info.is_empty() { tag } else { info }, right - 4, theme);
    let mut head = vec![
        Span::styled(
            format!("{}{} ", theme.glyphs.rail_top, theme.glyphs.hbar),
            bar.fg(theme.accent),
        ),
        Span::styled(name, bar.fg(theme.heading).add_modifier(Modifier::BOLD)),
    ];
    let mut used = spans_width(&head);
    if closed && code.len() > 1 {
        let count = format!("  {} lines", code.len());
        if used + count.len() < right {
            used += count.len();
            head.push(Span::styled(count, bar.fg(theme.dim)));
        }
    }
    head.push(Span::styled(" ".repeat(right - used), bar));
    if buttons {
        let action = bar.fg(theme.key).add_modifier(Modifier::UNDERLINED);
        head.extend([
            Span::styled("Open", action),
            Span::styled("  ", bar),
            Span::styled("Copy", action),
            Span::styled(" ", bar),
        ]);
    }
    out.push(Line::from(head));

    let digits = if width >= 36 && code.len() > 1 && lang != Lang::Diff {
        code.len().ilog10() as usize + 1
    } else {
        0
    };
    let gutter = if digits == 0 { 2 } else { digits + 4 };
    let inner = width - gutter - 2;
    let mut hl = highlight::Highlighter::new(lang);
    let collapse = preview && buttons && code.len() > 20;
    for (index, line) in code.iter().enumerate() {
        if collapse && index == 16 {
            let hint = format!(
                "{} {} more lines · Open",
                theme.glyphs.block_end,
                code.len() - 16
            );
            out.push(Line::styled(clip_label(&hint, width, theme), edge));
            break;
        }
        let surface = Style::default().bg(theme.code_bg);
        let style = if lang == Lang::Diff {
            surface.patch(theme.diff_row_style(line))
        } else {
            surface
        };
        let indent = leading_spaces(line).min(inner / 3);
        let chunks = split_spans(hl.line(line, &theme), inner, indent);
        let last = chunks.len() - 1;
        for (part, mut chunk) in chunks.into_iter().enumerate() {
            let end = closed && index + 1 == code.len() && part == last;
            let rail = if end {
                theme.glyphs.block_end
            } else {
                theme.glyphs.vbar
            };
            let mut row = Vec::with_capacity(chunk.len() + 3);
            row.push(Span::styled(rail, edge));
            let prefix = if part > 0 {
                let sign = if lang == Lang::Diff && line.starts_with(['+', '-']) {
                    &line[..1]
                } else {
                    theme.glyph("↪", ">")
                };
                Span::styled(
                    format!("{}{}{}", " ".repeat(gutter - 2), sign, " ".repeat(indent)),
                    style.fg(theme.dim),
                )
            } else if digits > 0 {
                Span::styled(
                    format!(" {:>digits$}  ", index + 1),
                    surface.fg(theme.faint),
                )
            } else {
                Span::styled(" ".repeat(gutter - 1), surface)
            };
            row.push(prefix);
            let pad = (width - 1).saturating_sub(spans_width(&chunk) + spans_width(&row));
            for span in &mut chunk {
                span.style = style.patch(span.style);
            }
            row.extend(chunk);
            if pad > 0 && theme.name != ThemeName::Mono {
                row.push(Span::styled(" ".repeat(pad), style));
            }
            out.push(Line::from(row));
        }
    }
    buttons.then_some((right, right + 6))
}

/// Clip a fence label to `max` display columns, ending in the theme ellipsis.
fn clip_label(name: &str, max: usize, theme: Theme) -> String {
    if UnicodeWidthStr::width(name) <= max {
        return name.to_string();
    }
    let ellipsis = theme.glyphs.ellipsis;
    let budget = max.saturating_sub(UnicodeWidthStr::width(ellipsis));
    let mut out = String::new();
    let mut used = 0usize;
    for ch in name.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push_str(ellipsis);
    out
}

/// Return a byte offset and keep separators on the preceding line. If
/// the following token cannot fit even on a fresh row, hard-wrap it.
pub(super) fn code_break(text: &str, width: usize) -> usize {
    let mut boundary = 0;
    let mut used = 0;
    let mut prev = 'a';
    for (i, ch) in text.char_indices() {
        let size = ch.width().unwrap_or(0);
        if used + size > width {
            if boundary > 0
                && !text[..boundary].trim().is_empty()
                && ((prev.is_ascii_alphanumeric() || prev == '_')
                    && (ch.is_ascii_alphanumeric() || ch == '_')
                    || (ch == '"' || ch == '\'' || ch == ')' || ch == ']')
                        && used.saturating_sub(text[..boundary].width()) <= width / 2)
                && text[boundary..]
                    .bytes()
                    .take(width + 1)
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count()
                    <= width
            {
                return boundary;
            }
            return if i == 0 { ch.len_utf8() } else { i };
        }
        used += size;
        if ch.is_whitespace() || ",;=+-*/|&.([{".contains(ch) {
            boundary = i + ch.len_utf8();
        }
        prev = ch;
    }
    text.len()
}

/// Choose the breaks on plain source, then slice the original highlight
/// spans. Token boundaries and highlighter style changes are independent.
fn split_spans(spans: Vec<Span<'static>>, width: usize, indent: usize) -> Vec<Vec<Span<'static>>> {
    if spans_width(&spans) <= width {
        return vec![spans];
    }
    let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
    let mut rows = Vec::new();
    let (mut pos, mut span_start, mut index) = (0, 0, 0);
    while pos < text.len() {
        let available = if pos == 0 { width } else { width - indent };
        let end = pos + code_break(&text[pos..], available);
        let mut row = Vec::new();
        while let Some(span) = spans.get(index) {
            let span_end = span_start + span.content.len();
            let from = pos.max(span_start);
            let to = end.min(span_end);
            if from < to {
                row.push(Span::styled(text[from..to].to_owned(), span.style));
            }
            if span_end > end {
                break;
            }
            index += 1;
            span_start = span_end;
        }
        rows.push(row);
        pos = end;
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Bullet,
    Number(usize),
    Todo(bool),
}

struct Item {
    marker: Marker,
    text: String,
}

fn list_item(t: &str) -> Option<Item> {
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(m) {
            let rest = rest.trim_start();
            if let Some(box_rest) = rest.strip_prefix("[ ] ") {
                return Some(Item {
                    marker: Marker::Todo(false),
                    text: box_rest.to_string(),
                });
            }
            if let Some(box_rest) = rest
                .strip_prefix("[x] ")
                .or_else(|| rest.strip_prefix("[X] "))
            {
                return Some(Item {
                    marker: Marker::Todo(true),
                    text: box_rest.to_string(),
                });
            }
            return Some(Item {
                marker: Marker::Bullet,
                text: rest.to_string(),
            });
        }
    }
    // numbered: `1. ` / `2) `
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() && digits.len() <= 3 {
        let rest = &t[digits.len()..];
        if let Some(body) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(Item {
                marker: Marker::Number(digits.parse().unwrap_or(1)),
                text: body.trim_start().to_string(),
            });
        }
    }
    None
}

fn is_table_row(t: &str) -> bool {
    t.contains('|') && fence_parts(t.trim()).is_none()
}

fn starts_table(src: &[&str]) -> bool {
    let [head, rule, ..] = src else {
        return false;
    };
    if !is_table_row(head)
        || !rule.contains('|')
        || !rule
            .chars()
            .all(|c| c.is_whitespace() || matches!(c, '|' | ':' | '-'))
    {
        return false;
    }
    let rules = table_cells(rule, 0);
    (rules.len() >= 2 || (rule.trim().starts_with('|') && rule.trim().ends_with('|')))
        && rules.iter().all(|s| {
            let inner = s.strip_prefix(':').unwrap_or(s);
            let inner = inner.strip_suffix(':').unwrap_or(inner);
            !inner.is_empty() && inner.bytes().all(|b| b == b'-')
        })
        && table_cells(head, rules.len()).len() == rules.len()
}

/// Skip pipes inside paired inline code, links and escaped text. Empty edge
/// fields are data when there is no extra pipe for the optional frame.
fn table_cells(line: &str, expected: usize) -> Vec<String> {
    let line = line.trim();
    let chars: Vec<_> = line.chars().collect();
    let mut cuts = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i += 2;
                continue;
            }
            '\x60' => {
                if let Some(end) = find_closing(&chars, i, chars[i]) {
                    i = end + 1;
                    continue;
                }
            }
            '[' => {
                if let Some((_, _, end)) = parse_link(&chars, i) {
                    i = end;
                    continue;
                }
            }
            '|' => cuts.push(i),
            _ => (),
        }
        i += 1;
    }
    let mut start = 0;
    if cuts.first() == Some(&0) && cuts.len() + 1 > expected {
        cuts.remove(0);
        start = 1;
    }
    if cuts.last().is_some_and(|&end| end + 1 == chars.len()) && cuts.len() + 1 > expected {
        cuts.pop();
    } else {
        cuts.push(chars.len());
    }
    let mut result = Vec::new();
    for end in cuts {
        result.push(
            chars[start..end]
                .iter()
                .collect::<String>()
                .trim()
                .replace("\\|", "|"),
        );
        start = end + 1;
    }
    if start < chars.len() {
        result.push(
            chars[start..chars.len() - 1]
                .iter()
                .collect::<String>()
                .trim()
                .replace("\\|", "|"),
        );
    }
    result
}

fn table_len(src: &[&str], cols: usize) -> usize {
    let mut end = 2;
    while end < src.len() && is_table_row(src[end]) && table_cells(src[end], cols).len() == cols {
        end += 1;
    }
    end
}

/// Borrow the exact Markdown including pipe escapes, indentation and CRLF.
pub(super) fn table_blocks(text: &str) -> Vec<&str> {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut blocks = Vec::new();
    let mut fence = None;
    let mut offset = 0;
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        if let Some(marker) = fence {
            if is_fence_close(t, marker) {
                fence = None;
            }
        } else if let Some((marker, _)) = fence_parts(t) {
            fence = Some(marker);
        } else if starts_table(&lines[i..]) {
            let end = i + table_len(&lines[i..], table_cells(lines[i + 1], 0).len());
            let start = offset;
            offset += lines[i..end].iter().map(|line| line.len()).sum::<usize>();
            blocks.push(text[start..offset].trim_end_matches(['\n', '\r']));
            i = end;
            continue;
        }
        offset += lines[i].len();
        i += 1;
    }
    blocks
}

pub(super) fn render_wide_table(text: &str, theme: Theme) -> Vec<Line<'static>> {
    let clean = super::theme::sanitize_terminal(text);
    let src: Vec<_> = clean.lines().collect();
    if !starts_table(&src) {
        return src.iter().map(|line| Line::raw(line.to_string())).collect();
    }
    let mut links = LinkTargets::default();
    let (mut lines, _) = render_table(&src, theme, usize::MAX, &mut links);
    links.finish(&mut lines);
    lines
}

type CellSpans = Vec<Span<'static>>;

/// Common score columns include pairs such as "104 / 47". A column with
/// mixed prose and numbers stays left-aligned unless the author says otherwise.
fn table_number(text: &str) -> bool {
    fn number(s: &str) -> bool {
        let value = s
            .trim()
            .trim_start_matches(['+', '-', '−', '#', '$'])
            .trim_end_matches('%');
        value.bytes().any(|b| b.is_ascii_digit())
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b',' | b'.'))
            && value.matches('.').count() <= 1
    }
    match text.split_once('/') {
        Some((a, b)) => number(a) && number(b),
        None => number(text),
    }
}

/// Leave short fields intact. For a long list, size a prose column for
/// typical rows plus some headroom, so one outlier wraps within its own cell.
fn table_widths(
    header: &[CellSpans],
    body: &[Vec<CellSpans>],
    numeric: &[bool],
    width: usize,
) -> Option<Vec<usize>> {
    // Two padding cells per column and one divider between neighbours.
    let budget = width.checked_sub((3 * header.len()).saturating_sub(1))?;
    let mut widths = Vec::with_capacity(header.len());
    let mut minimums = Vec::with_capacity(header.len());
    for (c, label) in header.iter().enumerate() {
        let mut sizes: Vec<_> = body.iter().map(|row| spans_width(&row[c])).collect();
        let mut natural = sizes.iter().copied().max().unwrap_or(0);
        if width == usize::MAX {
            widths.push(natural.max(spans_width(label)).clamp(1, 4096));
            continue;
        }
        if !numeric[c] && sizes.len() >= 6 {
            let index = (sizes.len() - 1) * 9 / 10;
            let typical = *sizes.select_nth_unstable(index).1;
            natural = natural.min((typical + typical / 2).max(36));
        }
        let preferred = natural.max(spans_width(label)).max(1);
        widths.push(preferred);
        minimums.push(preferred.min(if numeric[c] { 14 } else { 10 }));
    }
    if width == usize::MAX {
        return Some(widths);
    }
    let minimum: usize = minimums.iter().sum();
    let mut spare = budget.checked_sub(minimum)?;
    let mut demand = widths.iter().sum::<usize>() - minimum;
    if demand > spare {
        // Divide remaining space in proportion to the extra text in each
        // column, carrying any rounding remainder to the next column.
        let preferred = widths.clone();
        for (size, &floor) in widths.iter_mut().zip(&minimums) {
            let extra = *size - floor;
            if extra > 0 {
                let share = spare * extra / demand;
                *size = floor + share;
                spare -= share;
                demand -= extra;
            }
        }
        // Try redistributing a few cells between neighbours in budget.
        // An extra column is useful only if it actually removes a wrap.
        if (4..=12).contains(&header.len()) {
            let sample: Vec<Vec<String>> = body
                .iter()
                .take(16)
                .map(|row| {
                    row.iter()
                        .map(|cell| cell.iter().map(|s| s.content.as_ref()).collect())
                        .collect()
                })
                .collect();
            let score = |col: usize, w: usize| {
                sample
                    .iter()
                    .map(|row| wrap_cost(&row[col], w))
                    .sum::<usize>()
            };
            let mut costs: Vec<_> = widths
                .iter()
                .enumerate()
                .map(|(c, &w)| score(c, w))
                .collect();
            for dest in 0..widths.len() {
                if costs[dest] == 0 {
                    continue;
                }
                for delta in 1..=(preferred[dest] - widths[dest]).min(4) {
                    let reduced = score(dest, widths[dest] + delta);
                    if reduced >= costs[dest] {
                        continue;
                    }
                    let donor = (0..widths.len())
                        .filter(|&c| c != dest && widths[c] >= minimums[c] + delta)
                        .map(|c| (c, score(c, widths[c] - delta)))
                        .min_by_key(|&(c, cost)| cost.saturating_sub(costs[c]));
                    if let Some((c, cost)) =
                        donor.filter(|&(c, cost)| cost + reduced < costs[dest] + costs[c])
                    {
                        widths[c] -= delta;
                        widths[dest] += delta;
                        costs[c] = cost;
                        costs[dest] = reduced;
                        break;
                    }
                }
            }
            // Dense tables read better as named fields when most records
            // would otherwise wrap in several columns at once.
            let crowded = sample
                .iter()
                .filter(|row| {
                    row.iter()
                        .zip(&widths)
                        .filter(|(text, w)| wrap_cost(text, **w) > 0)
                        .count()
                        * 2
                        >= header.len()
                })
                .count();
            if crowded * 2 > sample.len() {
                return None;
            }
        }
    }
    Some(widths)
}

fn wrap_cost(mut text: &str, width: usize) -> usize {
    let mut cost = 0;
    while !text.is_empty() && cost < 8 {
        let end = line_end(text, width);
        if end == text.len() {
            if cost > 0 && text.width() <= 2 {
                cost += 3;
            }
            break;
        }
        cost += 1;
        text = text[end..].trim_start();
    }
    cost
}

/// Only stack records when even the minimum useful columns cannot fit.
fn render_table(
    src: &[&str],
    theme: Theme,
    width: usize,
    links: &mut LinkTargets,
) -> (Vec<Line<'static>>, usize) {
    let rules = table_cells(src[1], 0);
    let header = table_cells(src[0], rules.len());
    let i = table_len(src, header.len());
    let rows: Vec<_> = src[2..i]
        .iter()
        .map(|line| table_cells(line, header.len()))
        .collect();
    let cols = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols.saturating_mul(4).saturating_sub(1) > width {
        return (stacked_table(&header, &rows, theme, width, links), i);
    }
    // Measure the displayed title of each link, not its Markdown target.
    let head_style = theme.markdown_header();
    let header_spans: Vec<CellSpans> = (0..cols)
        .map(|c| {
            let cell = header.get(c).map(String::as_str).unwrap_or("");
            inline_spans(cell, head_style, &theme, links)
        })
        .collect();
    let body_spans: Vec<Vec<CellSpans>> = rows
        .iter()
        .map(|row| {
            (0..cols)
                .map(|c| {
                    let cell = row.get(c).map(String::as_str).unwrap_or("");
                    inline_spans(cell, theme.body(), &theme, links)
                })
                .collect()
        })
        .collect();
    let numeric: Vec<_> = (0..cols)
        .map(|c| {
            let mut seen = false;
            for row in &body_spans {
                let joined: String;
                let text = if let [span] = row[c].as_slice() {
                    span.content.as_ref()
                } else {
                    joined = row[c].iter().map(|span| span.content.as_ref()).collect();
                    &joined
                };
                if matches!(text.trim(), "" | "-" | "–" | "—") {
                    continue;
                }
                if !table_number(text) {
                    return false;
                }
                seen = true;
            }
            seen
        })
        .collect();
    let Some(widths) = table_widths(&header_spans, &body_spans, &numeric, width) else {
        return (stacked_table(&header, &rows, theme, width, links), i);
    };

    let alignments: Vec<_> = (0..cols)
        .map(|c| {
            let rule = rules.get(c).map_or("", String::as_str);
            match (rule.starts_with(':'), rule.ends_with(':')) {
                (true, true) => Alignment::Center,
                (true, false) => Alignment::Left,
                (false, true) => Alignment::Right,
                _ if numeric[c] => Alignment::Right,
                _ => Alignment::Left,
            }
        })
        .collect();
    let mut out = grid_row(
        header_spans,
        &header,
        &widths,
        &alignments,
        theme,
        head_style,
        links,
    );
    let rule = |bar: &str, joint: &str, color| {
        let text = widths
            .iter()
            .map(|w| bar.repeat(*w + 2))
            .collect::<Vec<_>>()
            .join(joint);
        Line::styled(text, Style::default().fg(color))
    };
    out.push(rule(
        theme.glyph("═", "="),
        theme.glyph("╪", "+"),
        theme.dim,
    ));
    let divider = rule(theme.glyphs.hbar, theme.glyph("┼", "+"), theme.border);
    for (index, (mut cells, source)) in body_spans.into_iter().zip(&rows).enumerate() {
        if index > 0 {
            out.push(divider.clone());
        }
        // Keep repeated indices and measurements subordinate to the text.
        for (cell, is_number) in cells.iter_mut().zip(&numeric) {
            if *is_number {
                for span in cell.iter_mut().filter(|s| s.style == theme.body()) {
                    span.style = span.style.fg(theme.dim);
                }
            }
        }
        out.extend(grid_row(
            cells,
            source,
            &widths,
            &alignments,
            theme,
            theme.body(),
            links,
        ));
    }
    (out, i)
}

fn grid_row(
    cells: Vec<CellSpans>,
    source: &[String],
    widths: &[usize],
    alignments: &[Alignment],
    theme: Theme,
    base: Style,
    links: &mut LinkTargets,
) -> Vec<Line<'static>> {
    // All continuations carry every column divider, including the columns
    // whose contents ended on a previous visual line.
    let mut height = 1;
    let mut columns = Vec::with_capacity(cells.len());
    for (c, cell) in cells.into_iter().enumerate() {
        let parts = if spans_width(&cell) <= widths[c] {
            vec![Line::from(cell)]
        } else {
            wrap_inline(&source[c], theme, widths[c], base, vec![], vec![], links)
        };
        height = height.max(parts.len());
        columns.push(parts.into_iter());
    }
    let mut lines = Vec::with_capacity(height);
    for _ in 0..height {
        let mut line = Line::default();
        for (c, parts) in columns.iter_mut().enumerate() {
            if c > 0 {
                line.push_span(Span::styled(
                    theme.glyphs.vbar,
                    Style::default().fg(theme.border),
                ));
            }
            let part = parts.next().unwrap_or_default();
            let spare = widths[c].saturating_sub(part.width());
            let inset = match alignments[c] {
                Alignment::Right => spare,
                Alignment::Center => spare / 2,
                Alignment::Left => 0,
            };
            line.push_span(" ".repeat(1 + inset));
            line.spans.extend(part.spans);
            line.push_span(" ".repeat(1 + spare - inset));
        }
        lines.push(line);
    }
    lines
}

/// One record per source row: `header: value` lines, wrapped with the value
/// hanging under its own column. Missing or empty cells are skipped only when
/// there is no header to label them with.
fn stacked_table(
    header: &[String],
    rows: &[Vec<String>],
    theme: Theme,
    width: usize,
    links: &mut LinkTargets,
) -> Vec<Line<'static>> {
    let label_style = theme.markdown_header();
    let value_style = theme.body();
    let mut out: Vec<Line<'static>> = Vec::new();

    if rows.is_empty() {
        for label in header.iter().filter(|label| !label.trim().is_empty()) {
            let label = label.as_str();
            out.extend(wrap_inline(
                label,
                theme,
                width,
                label_style,
                vec![],
                vec![],
                links,
            ));
        }
        return out;
    }

    let labels: Vec<_> = header
        .iter()
        .map(|s| inline_spans(s, label_style, &theme, links))
        .collect();
    let label_width = labels
        .iter()
        .map(|s| spans_width(s))
        .filter(|w| (w + 2) * 2 <= width)
        .max()
        .unwrap_or(0);
    for (r, row) in rows.iter().enumerate() {
        if r > 0 {
            out.push(Line::default());
        }
        for c in 0..row.len().max(header.len()) {
            let cell = row.get(c).map_or("", String::as_str);
            let label = header.get(c).map(|s| s.trim()).unwrap_or("");
            if label.is_empty() && cell.trim().is_empty() {
                continue;
            }
            let lead = 2 + label_width;
            if label.is_empty() {
                out.extend(wrap_inline(
                    cell,
                    theme,
                    width,
                    value_style,
                    vec![],
                    vec![],
                    links,
                ));
            } else if let Some(spans) = labels.get(c).filter(|s| spans_width(s) <= label_width) {
                let mut first = spans.clone();
                let padding = label_width - spans_width(spans) + 1;
                first.push(Span::styled(
                    format!(":{}", " ".repeat(padding)),
                    Style::default().fg(theme.dim),
                ));
                out.extend(wrap_inline(
                    cell,
                    theme,
                    width,
                    value_style,
                    first,
                    vec![Span::raw(" ".repeat(lead))],
                    links,
                ));
            } else {
                // A tag wider than half the column would leave no room for
                // its value on the same line: put the value underneath.
                let tagged = format!("{label}:");
                out.extend(wrap_inline(
                    &tagged,
                    theme,
                    width,
                    label_style,
                    vec![],
                    vec![],
                    links,
                ));
                out.extend(wrap_inline(
                    cell,
                    theme,
                    width,
                    value_style,
                    vec![Span::raw("  ")],
                    vec![Span::raw("  ")],
                    links,
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// inline formatting + wrapping
// ---------------------------------------------------------------------------

fn east_asian(c: char) -> bool {
    matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}'
        | '\u{ff01}'..='\u{ff60}' | '\u{20000}'..='\u{323af}' | '“' | '”' | '‘' | '’' | '…')
}

fn hard_break(line: &str) -> bool {
    line.ends_with("  ") || line.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

/// Wrapped prose may be reflowed. A record, path or instruction needs its
/// own line even when the model omitted Markdown's explicit hard break.
fn semantic_line(text: &str) -> bool {
    if text.contains('|')
        || text.starts_with("$ ")
        || (text.starts_with('\x60') && text.ends_with('\x60'))
    {
        return true;
    }
    if let Some((key, _)) = text.split_once(['：', ':', '=']) {
        if !key.is_empty() && key.width() <= 48 && !key.contains(['。', '，', '！', '？', ','])
        {
            return true;
        }
    }
    let mut parts = text.split_whitespace();
    let first = parts.next().unwrap_or("");
    let next = parts.next();
    first.contains(['/', '\\'])
        || first.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty() && !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric())
        })
        || next.is_some_and(|word| word.starts_with('-') || word.contains(['/', '\\']))
        || matches!(
            first,
            "git"
                | "cargo"
                | "npm"
                | "pnpm"
                | "yarn"
                | "python"
                | "python3"
                | "node"
                | "go"
                | "make"
                | "cmake"
                | "cd"
                | "ls"
                | "cat"
                | "rg"
                | "echo"
                | "curl"
                | "docker"
                | "kubectl"
                | "kazi"
                | "pip"
                | "sh"
                | "bash"
                | "pwsh"
                | "PS"
        )
}

fn append_line(body: &mut String, previous: &str, next: &str) {
    if hard_break(previous) || semantic_line(previous.trim()) || semantic_line(next) {
        if hard_break(previous) && previous.ends_with('\\') {
            body.pop();
        }
        body.push('\n');
        body.push_str(next);
    } else {
        join_prose(body, next);
    }
}

fn join_prose(body: &mut String, next: &str) {
    if let Some((left, right)) = body.chars().next_back().zip(next.chars().next()) {
        if !east_asian(left) || !east_asian(right) {
            body.push(' ');
        }
    }
    body.push_str(next);
}

fn inline_spans(
    text: &str,
    base: Style,
    theme: &Theme,
    links: &mut LinkTargets,
) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut buf = String::new();
    let mut i = 0usize;

    macro_rules! flush {
        () => {
            if !buf.is_empty() {
                out.push(Span::styled(std::mem::take(&mut buf), base));
            }
        };
    }

    while i < chars.len() {
        // inline code
        if chars[i] == '`' {
            if let Some(len) = find_closing(&chars, i, '`') {
                flush!();
                let code: String = chars[i + 1..len].iter().collect();
                let style = if theme.name == ThemeName::Mono {
                    base.add_modifier(Modifier::UNDERLINED)
                } else {
                    base.fg(theme.code).bg(theme.code_bg)
                };
                out.push(Span::styled(code, style));
                i = len + 1;
                continue;
            }
        }
        // link [text](url)
        if chars[i] == '[' {
            if let Some((label, url, end)) = parse_link(&chars, i) {
                flush!();
                // An empty label still shows the target rather than an
                // invisible link followed by a duplicate URL.
                let bare = label.trim().is_empty();
                let shown = if bare { url.clone() } else { label };
                let web = links.style(&url, base, theme);
                out.push(Span::styled(shown, web.unwrap_or(base)));
                if web.is_none() && !bare && !url.is_empty() {
                    out.push(Span::styled(
                        format!(" ({url})"),
                        Style::default().fg(theme.faint),
                    ));
                }
                i = end;
                continue;
            }
        }
        // autolink <https://...>
        if chars[i] == '<' {
            if let Some(close) = chars[i + 1..].iter().position(|c| *c == '>') {
                let inside: String = chars[i + 1..i + 1 + close].iter().collect();
                if let Some(style) = links.style(&inside, base, theme) {
                    flush!();
                    out.push(Span::styled(inside, style));
                    i += close + 2;
                    continue;
                }
            }
        }
        // bold `**` / `__`
        let mut bold_done = false;
        for marker in ["**", "__"] {
            if starts_at(&chars, i, marker) {
                if let Some(end) = find_marker(&chars, i + marker.len(), marker) {
                    flush!();
                    let inner: String = chars[i + marker.len()..end].iter().collect();
                    // Headings and table headers already carry their own ink.
                    let bold = if base.add_modifier.contains(Modifier::BOLD) {
                        base
                    } else {
                        base.patch(theme.markdown_header())
                    };
                    let mut sub = inline_spans(&inner, bold, theme, links);
                    out.append(&mut sub);
                    i = end + marker.len();
                    bold_done = true;
                    break;
                }
            }
        }
        if bold_done {
            continue;
        }
        // strikethrough
        if starts_at(&chars, i, "~~") {
            if let Some(end) = find_marker(&chars, i + 2, "~~") {
                flush!();
                let inner: String = chars[i + 2..end].iter().collect();
                out.push(Span::styled(
                    inner,
                    base.add_modifier(Modifier::CROSSED_OUT),
                ));
                i = end + 2;
                continue;
            }
        }
        // italic `*` / `_`
        if chars[i] == '*' && !starts_at(&chars, i, "**") {
            if let Some(end) = find_marker(&chars, i + 1, "*") {
                flush!();
                let inner: String = chars[i + 1..end].iter().collect();
                out.push(Span::styled(inner, base.add_modifier(Modifier::ITALIC)));
                i = end + 1;
                continue;
            }
        }
        if chars[i] == '_'
            && !starts_at(&chars, i, "__")
            && (i == 0 || !chars[i - 1].is_alphanumeric())
        {
            if let Some(end) = find_marker(&chars, i + 1, "_") {
                if end + 1 >= chars.len() || !chars[end + 1].is_alphanumeric() {
                    flush!();
                    let inner: String = chars[i + 1..end].iter().collect();
                    out.push(Span::styled(inner, base.add_modifier(Modifier::ITALIC)));
                    i = end + 1;
                    continue;
                }
            }
        }
        buf.push(chars[i]);
        i += 1;
    }
    flush!();
    if out.is_empty() {
        out.push(Span::styled(String::new(), base));
    }
    out
}

fn find_closing(chars: &[char], from: usize, marker: char) -> Option<usize> {
    (from + 1..chars.len()).find(|i| chars[*i] == marker)
}

fn starts_at(chars: &[char], at: usize, pat: &str) -> bool {
    pat.chars()
        .enumerate()
        .all(|(k, c)| chars.get(at + k) == Some(&c))
}

fn find_marker(chars: &[char], from: usize, marker: &str) -> Option<usize> {
    let m: Vec<char> = marker.chars().collect();
    let mut i = from;
    while i + m.len() <= chars.len() {
        if chars[i..i + m.len()] == m[..] {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// `[label](url)` at `start`; returns `(label, url, next_index)`.
///
/// Balance both sides, e.g. `[Music [video]](https://example.org/Foo_(bar))`.
fn parse_link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    fn matching(chars: &[char], from: usize, open: char, close: char) -> Option<usize> {
        let mut depth = 0usize;
        let mut escaped = false;
        for (i, &ch) in chars.iter().enumerate().skip(from) {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == open {
                depth += 1;
            } else if ch == close {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
            }
        }
        None
    }
    let close = matching(chars, start + 1, '[', ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = matching(chars, close + 2, '(', ')')?;
    let label: String = chars[start + 1..close].iter().collect();
    let url: String = chars[close + 2..end].iter().collect();
    Some((label, url, end + 1))
}

fn closing(ch: char) -> bool {
    "，。！？、；：）】》〉」』〕］”’…,.!?;:)]}%％".contains(ch)
}

// Widths are terminal cells. These lengths are bytes, so a unit remains
// attached across style changes without altering the text or its spaces.
fn unit_len(rest: &str) -> usize {
    let unit = rest.strip_prefix(' ').unwrap_or(rest);
    let space = rest.len() - unit.len();
    let Some(first) = unit.chars().next() else {
        return 0;
    };
    if first.is_ascii_alphabetic() {
        let len = unit
            .bytes()
            .take(6)
            .take_while(u8::is_ascii_alphabetic)
            .count();
        return match &unit[..len] {
            "B" | "KB" | "kB" | "MB" | "GB" | "TB" | "KiB" | "MiB" | "GiB" | "TiB" | "bit"
            | "bits" | "bps" | "Kbps" | "Mbps" | "Gbps" | "Hz" | "kHz" | "MHz" | "GHz" | "px"
            | "pt" | "ns" | "us" | "ms" | "s" | "min" | "h" | "fps" | "kg" | "g" | "mg" | "m"
            | "km" | "cm" | "mm" | "W" | "kW" | "V" | "A" => space + len,
            _ => 0,
        };
    }
    if let Some(name) = [
        "毫秒", "微秒", "纳秒", "分钟", "小时", "字节", "像素", "公里", "千米", "厘米", "毫米",
        "公斤", "千克", "万元", "亿元", "万次", "万个", "°C", "°F", "µs", "μs",
    ]
    .into_iter()
    .find(|s| unit.starts_with(s))
    {
        return space + name.len();
    }
    if "年个月日天周时分秒位行列项条次页字台元万亿米克度倍％%℃".contains(first)
    {
        return space + first.len_utf8();
    }
    0
}

fn line_end(text: &str, room: usize) -> usize {
    prose_end(text, room, 0, &[])
}

/// Return a UTF-8 boundary, respecting words, short styled phrases and
/// punctuation even when the source spans end at different positions.
fn prose_end(text: &str, room: usize, offset: usize, emphasis: &[std::ops::Range<usize>]) -> usize {
    let mut used = 0;
    let mut boundary = 0;
    let mut prior = 0;
    let mut prev = ' ';
    let mut unit_end = 0;
    let mut runs = emphasis.iter().peekable();
    for (i, ch) in text.char_indices() {
        let cols = ch.width().unwrap_or(0);
        if prev.is_ascii_digit() && (ch == ' ' || east_asian(ch)) {
            unit_end = i + unit_len(&text[i..]);
        }
        while runs.peek().is_some_and(|run| run.end <= offset + i) {
            runs.next();
        }
        if (ch == ' ' || east_asian(prev) || east_asian(ch))
            && cols != 0
            && i >= unit_end
            && !"（【《〈「『〔［“‘([{".contains(prev)
            && !closing(ch)
            && !(ch == ' ' && text[i + 1..].starts_with(closing))
            && !runs.peek().is_some_and(|run| run.start < offset + i)
        {
            prior = boundary;
            boundary = i;
        }
        if used + cols > room {
            if boundary == 0 && closing(ch) {
                // A token as wide as the entire row leaves punctuation alone.
                if let Some((last, _)) = text[..i]
                    .char_indices()
                    .next_back()
                    .filter(|(idx, _)| *idx > 0)
                {
                    return last;
                }
            }
            if boundary != 0 {
                // A tail such as "关。" is still a single character of prose.
                // Keep its neighbour, but don't move a whole long phrase.
                let mut tail = text[boundary..].chars();
                if prior > 0
                    && tail.next().is_some_and(east_asian)
                    && tail.all(closing)
                    && text[prior..boundary].width() <= (room / 4).max(2)
                    && text[prior..].width() <= room
                {
                    return prior;
                }
                return boundary;
            }
            // Unbroken URLs and oversized tokens must still make progress.
            return if i == 0 { ch.len_utf8() } else { i };
        }
        used += cols;
        prev = ch;
    }
    text.len()
}

/// Choose breaks in the displayed text, then restore the original styles.
/// Each output row keeps one span per style run, even for long Chinese text.
fn wrap_inline(
    text: &str,
    theme: Theme,
    width: usize,
    base: Style,
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
    links: &mut LinkTargets,
) -> Vec<Line<'static>> {
    if text.contains('\n') {
        return text
            .split('\n')
            .enumerate()
            .flat_map(|(idx, line)| {
                let prefix = if idx == 0 {
                    first_prefix.clone()
                } else {
                    cont_prefix.clone()
                };
                wrap_inline(line, theme, width, base, prefix, cont_prefix.clone(), links)
            })
            .collect();
    }
    let spans = inline_spans(text, base, &theme, links);
    wrap_spans(spans, width, first_prefix, cont_prefix)
}

/// Share display-column breaks with questions without interpreting a user's
/// Markdown, changing indentation or creating clickable links in their input.
pub(super) fn wrap_spans(
    spans: Vec<Span<'static>>,
    width: usize,
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let first_room = width.saturating_sub(spans_width(&first_prefix));
    if spans_width(&spans) <= first_room {
        let mut line = first_prefix;
        line.extend(spans);
        return vec![Line::from(line)];
    }
    let joined;
    let plain = if let [span] = spans.as_slice() {
        span.content.as_ref()
    } else {
        joined = spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        &joined
    };
    let mut lines = Vec::new();
    let mut row = first_prefix;
    let mut start = 0;
    // A short emphasis may move to the next line, but never reserve
    // more than a quarter of a row for it. Headings and questions can be
    // bold throughout, so a single run never needs special handling.
    let mut emphasis = Vec::new();
    if spans.len() > 1 {
        let max_phrase =
            (first_room.min(width.saturating_sub(spans_width(&cont_prefix))) / 4).min(24);
        let mut pos = 0;
        for run in &spans {
            let end = pos + run.content.len();
            if run
                .style
                .add_modifier
                .intersects(Modifier::BOLD | Modifier::ITALIC)
                && run.width() <= max_phrase
            {
                emphasis.push(pos..end);
            }
            pos = end;
        }
    }
    let mut source = spans.iter();
    let mut span = source.next();
    let mut span_start = 0;
    loop {
        let room = width.saturating_sub(spans_width(&row)).max(1);
        let first = emphasis.partition_point(|run| run.end <= start);
        let end = start + prose_end(&plain[start..], room, start, &emphasis[first..]);
        let visible = start + plain[start..end].trim_end_matches(' ').len();
        while let Some(run) = span {
            let span_end = span_start + run.content.len();
            let from = start.max(span_start);
            let to = visible.min(span_end);
            if from < to {
                row.push(Span::styled(plain[from..to].to_owned(), run.style));
            }
            if span_end > end {
                break;
            }
            span_start = span_end;
            span = source.next();
        }
        lines.push(Line::from(row));
        start = plain.len() - plain[end..].trim_start_matches(' ').len();
        if start == plain.len() {
            break;
        }
        row = cont_prefix.clone();
    }
    lines
}

fn spans_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(text: &str, theme: Theme, width: usize) -> Vec<Line<'static>> {
        super::render(text, theme, width, |_| {}).0
    }

    fn plain(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn all_text(lines: &[Line<'static>]) -> String {
        plain(lines).join("\n")
    }

    #[test]
    fn semantic_lines_survive_reflow_streaming_and_restore() {
        let records="通过：18 项\n失败：2 项\n跳过：3 项\nStatus: OK\nsrc/main.rs:123\nC:\\工作\\kazi.rs:9\ncargo build\ncargo test --locked";
        for width in [60, 80, 120, 160] {
            for (index, _) in records.char_indices() {
                let _ = render(&records[..index], Theme::default(), width);
            }
            let lines = render(records, Theme::default(), width);
            assert_eq!(all_text(&lines), records);
            let (full, anchors) = render_full(records, Theme::default(), width);
            assert_eq!(plain(&full), plain(&lines));
            assert_eq!(anchors, (0..8).map(|i| (i, i)).collect::<Vec<_>>());
            assert_eq!(
                plain(&render(
                    "普通\n段落  \nnew\\\nline\n\n结论",
                    Theme::default(),
                    width
                )),
                ["普通段落", "new", "line", "", "结论"]
            );
        }
    }

    #[test]
    fn optional_table_pipes_preserve_columns_links_and_raw_copy() {
        let theme = Theme::default();
        let rows =
            "名称 | 状态 | 耗时\r\n--- | --- | ---:\r\n核心 | 已通过 | 0.2s\r\n界面 | 失败 | 1.8s";
        let framed = rows
            .lines()
            .map(|row| format!("| {row} |"))
            .collect::<Vec<_>>()
            .join("\n");
        let mixed="ID | Label | Link\n---|---|---\n | \x60a|b\x60 | [x|y](https://example.org/one)\n2 | x\\|y |";
        for width in [60, 80, 120, 160] {
            let table = render(rows, theme, width);
            assert_eq!(plain(&table), plain(&render(&framed, theme, width)));
            assert_eq!(table.len(), 5);
            assert!(table.iter().all(|line| line.width() == table[0].width()));
            let (out, hits) = super::render(mixed, theme, width, |_| {});
            assert_eq!(out.len(), 5);
            assert_eq!(hits.len(), 1);
            assert!(plain(&out)[2].contains("a|b"));
            assert_eq!(all_text(&out).matches("x|y").count(), 2);
        }
        let response = format!("intro\n~~~md\n{rows}\n~~~\n{rows}\r\n\n{mixed}\n");
        assert_eq!(table_blocks(&response), [rows, mixed]);
        assert_eq!(render_wide_table(rows, theme).len(), 5);
        for text in [
            "甲 | 乙\n丙 | 丁",
            "a | b\n--- | something\n1 | 2",
            "未完成 | 名称\n--- |",
        ] {
            assert_eq!(all_text(&render(text, theme, 80)), text);
            assert!(table_blocks(text).is_empty());
        }
    }

    #[test]
    fn code_wrap_preserves_identifiers_and_full_blocks() {
        let text = format!("    {} + Workspace.open(file)", "prefix".repeat(10));
        let source = format!(
            "~~~ts src/example.ts\n{text}\n{}~~~",
            "keep();\n".repeat(25)
        );
        let preview = plain(&render(&source, Theme::default(), 80));
        assert!(preview[0].contains("src/example.ts"));
        assert!(preview[2].contains("Workspace"));
        assert!(preview[2].contains("↪    "));
        assert!(preview.last().unwrap().contains("more lines"));
        let (full, _) = render_full(&source, Theme::default(), 80);
        assert_eq!(all_text(&full).matches("keep();").count(), 25);
        assert_eq!(fenced_blocks(&source)[0].1.matches("keep();").count(), 25);
    }

    #[test]
    fn dense_chinese_tables_and_prose_avoid_orphan_cells() {
        let theme = Theme::default();
        let four="模块 | 接口 | 状态 | 备注\n---|---|---|---\n核心路径选择器全名 | 仅显目录内容说明 | 全部检查通过记录 | 对照复现结果列表\n前端应用程序名称 | 全部请求失败数量 | 重新发送请求统计 | 已保存结果记录数";
        let six="模块 | 内容 | 状态 | 情况 | 备注 | 位置\n---|---|---|---|---|---\n核心路径选择器 | 列出文件夹内容 | 全部检查通过记录 | 重新发送请求统计 | 对照复现结果列表 | 导航菜单缺失详情\n前端应用程序名称 | 全部请求失败数量 | 重新发送请求统计 | 已保存结果记录数 | 侧边菜单缺失 | 导航菜单缺失";
        for (text, width) in [(four, 60), (six, 80)] {
            let lines = render(text, theme, width);
            assert!(lines.iter().all(|l| l.width() <= width));
            let rows = plain(&lines);
            for row in &rows {
                for cell in row.split_whitespace() {
                    assert!(cell.chars().count() != 1, "{rows:?}");
                }
            }
            assert!(all_text(&lines).contains("模块:"));
            assert_eq!(all_text(&lines).matches("模块:").count(), 2);
        }
        for width in 12..=100 {
            let text = format!("{}，{}", "X".repeat(width), "测".repeat(width / 2 + 1));
            let rows = plain(&render(&text, theme, width));
            assert!(rows
                .iter()
                .all(|line| !line.starts_with('，') && line.width() <= width));
            assert_eq!(rows.concat(), text);
            let chinese = plain(&render(&"甲".repeat(width / 2 + 1), theme, width));
            assert!(chinese.iter().all(|line| line.chars().count() > 1));
        }
    }

    #[test]
    fn semantic_ink_and_spacing_agree_in_chat_and_reader() {
        let source = "## **章节**\n\n\n正文 **重点** `变量`\n- 选项\n\n> 普通 *强调*";
        for name in ThemeName::ALL {
            let theme = Theme::for_name(name);
            let chat = render(source, theme, 80);
            let (reader, starts) = render_full(source, theme, 80);
            assert_eq!(chat, reader);
            assert_eq!(starts, preview_index(source, theme, 80));
            assert_eq!(plain(&chat)[..3], ["章节", "", "正文 重点 变量"]);
            let style = |text: &str| {
                chat.iter()
                    .flat_map(|line| &line.spans)
                    .find(|span| span.content.trim() == text)
                    .unwrap()
                    .style
            };
            assert_eq!(style("章节"), theme.heading_style());
            assert_eq!(style("重点"), theme.markdown_header());
            assert_eq!(style(theme.glyphs.bullet), theme.markdown_marker());
            assert_eq!(style("普通").fg, Some(theme.quote));
            assert!(!style("普通").add_modifier.contains(Modifier::ITALIC));
            assert!(style("强调").add_modifier.contains(Modifier::ITALIC));
            if name == ThemeName::Mono {
                assert!(style("变量").add_modifier.contains(Modifier::UNDERLINED));
            } else {
                assert_eq!(style("变量").fg, Some(theme.warn));
                assert_ne!(style("重点").fg, style("正文").fg);
            }
        }
    }

    #[test]
    fn major_headings_leave_one_gap_and_land_on_text() {
        let theme = Theme::default();
        let (rows, starts) = render_full(
            "前言\n## 章节\n# 标题\n\n\n### 细节\n\n内容\n\n## 末章\n",
            theme,
            80,
        );
        assert_eq!(
            plain(&rows),
            ["前言", "", "章节", "", "标题", "", "细节", "内容", "", "末章"]
        );
        for (_, row) in starts {
            assert!(!rows[row].to_string().trim().is_empty());
        }
        assert_eq!(plain(&render("## 极短", theme, 80)), ["极短"]);
    }

    #[test]
    fn heading_is_styled_and_marker_dropped() {
        let theme = Theme::default();
        let out = render("## Hello **world**", theme, 40);
        let text = all_text(&out);
        assert_eq!(text.trim(), "Hello world");
        assert!(out
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.style.fg == Some(theme.heading)));
        assert!(!text.contains("##"));
    }

    #[test]
    fn bold_and_inline_code_keep_text() {
        let theme = Theme::default();
        let out = render("call `foo()` then **stop** now", theme, 60);
        let text = all_text(&out);
        assert_eq!(text.trim(), "call foo() then stop now");
        assert!(out
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.content == "foo()" && s.style.fg == Some(theme.code)));
        assert!(out
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.content == "stop" && s.style.add_modifier.contains(Modifier::BOLD)));
    }

    #[test]
    fn web_links_show_only_the_title_and_preserve_each_destination() {
        for name in ThemeName::ALL {
            let theme = Theme::for_name(name);
            let (out, hits) = super::render(
                "界[文档](https://example.org/a) [文档](http://example.org/b?q=1#top)",
                theme,
                80,
                |_| {},
            );
            assert_eq!(plain(&out), ["界文档 文档"]);
            assert_eq!(hits.len(), 2);
            for (hit, (col, url)) in hits.iter().zip([
                (2, "https://example.org/a"),
                (7, "http://example.org/b?q=1#top"),
            ]) {
                assert_eq!((hit.row, hit.col, hit.width), (0, col, 4));
                assert_eq!(hit.url.as_ref(), url);
            }
            for span in &out[0].spans {
                assert_eq!(span.style.underline_color, None);
                if span.content == "文档" {
                    assert_eq!(span.style.fg, Some(theme.link));
                    assert_eq!(
                        span.style.add_modifier.contains(Modifier::UNDERLINED),
                        name == ThemeName::Mono
                    );
                }
            }
        }
    }

    #[test]
    fn bare_addresses_and_non_web_targets_remain_visible() {
        let (out, hits) = super::render(
            "[](https://example.org/a) <https://example.org/b> https://example.org/c [code](src/lib.rs) [mail](mailto:x@y.org)",
            Theme::default(),
            160,
            |_| {},
        );
        assert_eq!(
            plain(&out).join(" "),
            "https://example.org/a https://example.org/b https://example.org/c code (src/lib.rs) mail (mailto:x@y.org)"
        );
        assert_eq!(hits[0].url.as_ref(), "https://example.org/a");
        assert_eq!(hits[1].url.as_ref(), "https://example.org/b");
        assert!(hits.iter().all(|hit| hit.url.starts_with("https://")));
    }

    #[test]
    fn paragraph_wraps_to_width() {
        let theme = Theme::default();
        let out = render(&"word ".repeat(40), theme, 30);
        assert!(out.len() > 1);
        for line in &out {
            let w: usize = line
                .spans
                .iter()
                .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert!(w <= 30, "line too wide: {w} {line:?}");
        }
        let text = all_text(&out).split_whitespace().count();
        assert_eq!(text, 40, "no words lost while wrapping");
    }

    #[test]
    fn cjk_wraps_by_display_width() {
        let theme = Theme::default();
        let out = render(&"中文字符".repeat(20), theme, 20);
        assert!(out.len() > 1);
        for line in &out {
            let w: usize = line
                .spans
                .iter()
                .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert!(w <= 20, "wide line {w}");
        }
    }

    #[test]
    fn short_emphasis_and_chinese_tails_survive_sidebar_reflow() {
        let paragraph = "ReBIOS、32Silicon、NetBSD、以及 Morris 蠕虫源码找回等内容同时上榜，看似分散，其实都与**旧技术的延续、理解和保存**有关。";
        let plain_text = paragraph.replace("**", "");
        let phrase = "旧技术的延续、理解和保存";
        for name in ThemeName::ALL {
            let theme = Theme::for_name(name);
            for width in [72, 96, 104, 108, 109, 110, 111, 112, 113, 114, 120, 204] {
                let rows = render(paragraph, theme, width);
                assert!(rows.iter().all(|row| row.width() <= width));
                let lines = plain(&rows);
                assert_eq!(lines.concat().replace(' ', ""), plain_text.replace(' ', ""));
                assert!(
                    lines.last().unwrap().ends_with("有关。"),
                    "{width} {lines:?}"
                );
                assert!(
                    rows.iter()
                        .flat_map(|row| &row.spans)
                        .any(|s| s.content == phrase
                            && s.style.add_modifier.contains(Modifier::BOLD)),
                    "{width} {lines:?}"
                );
                assert_eq!(lines, plain(&render_full(paragraph, theme, width).0));
                if width == 112 {
                    assert_eq!(lines[1], "有关。");
                }
            }
        }
    }

    #[test]
    fn quantities_keep_their_units_across_style_and_script_boundaries() {
        let theme = Theme::default();
        for quantity in [
            "254 KB",
            "32 位",
            "2.5 秒",
            "12 毫秒",
            "123公里",
            "4.5 GHz",
            "25 %",
            "64 MiB",
        ] {
            let text = format!("{}{}，再测。", "值".repeat(12), quantity);
            for width in 25..24 + quantity.width() + 2 {
                let rows = plain(&render(&text, theme, width));
                assert!(
                    rows.iter().any(|s| s.contains(quantity)),
                    "{width} {rows:?}"
                );
                assert!(
                    rows.iter()
                        .all(|s| s.width() <= width && !s.starts_with(closing)),
                    "{width} {rows:?}"
                );
            }
        }
        let rows = plain(&render("同一文件占用约 **254** KB，已压缩。", theme, 19));
        assert!(rows.iter().any(|s| s.contains("254 KB")), "{rows:?}");
        assert_eq!(
            plain(&render("There are 12 errors", theme, 12)),
            ["There are 12", "errors"]
        );
    }

    #[test]
    fn emphasis_never_sets_a_fixed_margin_or_overrides_a_hard_break() {
        let theme = Theme::default();
        let long = format!("前文**{}**后文", "中".repeat(250));
        for width in [72, 112, 204] {
            let lines = render(&long, theme, width);
            assert_eq!(lines[0].width(), width);
            assert_eq!(plain(&lines).concat(), long.replace("**", ""));
        }
        let short = format!("{}**重点词组**。  \n接下来", "文".repeat(34));
        let rows = plain(&render(&short, theme, 72));
        assert_eq!(
            rows,
            [
                "文".repeat(34),
                "重点词组。".to_string(),
                "接下来".to_string()
            ]
        );
    }

    #[test]
    fn mixed_prose_fills_the_line_and_keeps_punctuation_with_its_word() {
        let theme = Theme::default();
        let text = "Rust 中文排版示例继续测试";
        let rows = plain(&render(text, theme, 15));
        assert_eq!(rows, ["Rust 中文排版示", "例继续测试"]);
        let mixed = "甲乙丙丁戊**己**，庚辛（注意）这里的 `VecDeque` 和中文。";
        let expected = mixed.replace(['*', '`'], "").replace(' ', "");
        for width in 12..=24 {
            let lines = render(mixed, theme, width);
            for row in plain(&lines) {
                assert!(!row.starts_with(['，', '。', '）']), "{width}: {row}");
                assert!(!row.ends_with('（'), "{width}: {row}");
                assert!(row.width() <= width);
            }
            assert_eq!(plain(&lines).concat().replace(' ', ""), expected);
            assert!(lines
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| span.content == "VecDeque" && span.style.fg == Some(theme.code)));
        }
        assert_eq!(
            plain(&render("中文\n续行  \n下一行", theme, 40)),
            ["中文续行", "下一行"]
        );
    }

    #[test]
    fn wrapped_list_items_use_hanging_indents_and_stay_compact() {
        let rows = plain(&render(
            "- 短句\n- 第二句\n- 较长的内容应当换行显示\n- 结尾",
            Theme::default(),
            18,
        ));
        assert_eq!(
            rows,
            [
                "• 短句",
                "• 第二句",
                "• 较长的内容应当换",
                "  行显示",
                "• 结尾"
            ]
        );
    }

    #[test]
    fn fenced_code_is_highlighted_and_wrapped() {
        let theme = Theme::default();
        let md = "text\n```rust\nfn main() { println!(\"hi\"); }\nlet x = 1;\n```\nafter";
        let out = render(md, theme, 30);
        let text = all_text(&out);
        assert!(text.contains("fn main()"));
        assert!(text.contains("let x = 1;"));
        assert!(text.contains("after"));
        // long code line wraps instead of being cut off
        assert!(text.contains("println!"));
        assert!(text.contains("\"hi\""));
        assert!(text.contains("; }"));
        assert!(out
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.content == "fn" && s.style.fg == Some(theme.keyword)));
    }

    #[test]
    fn unclosed_fence_still_renders() {
        let theme = Theme::default();
        let out = render("```\nlet a = 1;", theme, 40);
        assert!(all_text(&out).contains("let a = 1;"));
    }

    #[test]
    fn bullets_and_numbers_get_prefixes() {
        let theme = Theme::default();
        let out = render("- one\n- two\n\n1. first\n2. second", theme, 40);
        let text = all_text(&out);
        assert!(text.contains("• one"));
        assert!(text.contains("• two"));
        assert!(text.contains("1. first"));
        assert!(text.contains("2. second"));
    }

    #[test]
    fn todo_checkboxes_render() {
        let theme = Theme::default();
        let out = render("- [ ] alpha\n- [x] beta", theme, 40);
        let text = all_text(&out);
        assert!(text.contains("□ alpha"));
        assert!(text.contains("✓ beta"));
        let mono = render(
            "- [ ] alpha\n- [x] beta",
            Theme::for_name(ThemeName::Mono),
            40,
        );
        assert_eq!(plain(&mono), ["[ ] alpha", "[x] beta"]);
    }

    #[test]
    fn blockquote_and_rule() {
        let theme = Theme::default();
        let out = render("> quoted line\n> more\n\n---", theme, 30);
        let text = all_text(&out);
        assert!(text.contains("quoted line more"));
        assert!(text.contains("─"));
    }

    #[test]
    fn table_renders_columns() {
        let theme = Theme::default();
        let md = "| name | value |\n|---|---|\n| a | 1 |\n| bb | 22 |";
        let out = render(md, theme, 40);
        assert_eq!(
            plain(&out),
            [
                " name │ value ",
                "══════╪═══════",
                " a    │     1 ",
                "──────┼───────",
                " bb   │    22 ",
            ]
        );
        assert_eq!(out[0].spans[1].style, theme.markdown_header());
        assert_eq!(out[1].style.fg, Some(theme.dim));
        assert_eq!(out[3].style.fg, Some(theme.border));
        assert!(out
            .iter()
            .flat_map(|row| &row.spans)
            .all(|span| span.style.bg.is_none()));
    }

    #[test]
    fn wrapped_table_keeps_record_boundaries_and_spacing_in_both_views() {
        let description = "内存占用和实际延迟".repeat(9);
        let md = format!(
            "前文\n名称 | 说明 | 耗时\n---|---|---:\n核心 | {description} | 12.5s\n界面 | 成功 | 1s\n后文"
        );
        for name in ThemeName::ALL {
            let theme = Theme::for_name(name);
            let bar = theme.glyphs.vbar;
            for width in [80, 120, 212] {
                let lines = render(&md, theme, width);
                assert_eq!(lines, render_full(&md, theme, width).0);
                let text = plain(&lines);
                assert_eq!(text[0..2], ["前文", ""]);
                assert_eq!(text[text.len() - 2..], ["", "后文"]);
                let grid = &text[2..text.len() - 2];
                assert!(grid
                    .iter()
                    .all(|line| line.width() == grid[0].width() && line.width() <= width));
                let cut = grid.len() - 2;
                let mut joined = String::new();
                for row in &grid[2..cut] {
                    let cells = row.split(bar).collect::<Vec<_>>();
                    assert_eq!(cells.len(), 3);
                    joined.push_str(cells[1].trim());
                }
                assert_eq!(joined, description);
                assert_eq!(grid[cut].matches(theme.glyph("┼", "+")).count(), 2);
                assert!(grid[cut + 1].contains("界面"));
            }
        }
    }

    #[test]
    fn table_scores_align_right_and_markdown_alignment_wins() {
        let md = "| # | Name | Score | Rate |\n|---|:---:|---|:---|\n| **1** | AA | 8 / 2 | 5% |\n| 25 | ABCD | 104 / 47 | 12.5% |";
        let rows = plain(&render(md, Theme::default(), 80));
        assert_eq!(rows.len(), 5);
        let first = rows[2].split('│').collect::<Vec<_>>();
        let last = rows[4].split('│').collect::<Vec<_>>();
        // Numeric rank and score align right. Explicit centre and left win.
        assert_eq!(first, ["  1 ", "  AA  ", "    8 / 2 ", " 5%    "]);
        assert_eq!(last, [" 25 ", " ABCD ", " 104 / 47 ", " 12.5% "]);
    }

    #[test]
    fn one_long_link_in_a_news_table_wraps_without_stretching_the_list() {
        let mut md = String::from("| # | Title | Points / comments |\n|---|---|---|\n");
        let outlier = "x".repeat(148);
        for i in 1..=25 {
            let title = if i == 12 {
                outlier.clone()
            } else {
                format!("Compiler notes {i}")
            };
            md.push_str(&format!(
                "| {i} | [{title}](https://example.org/story/{i}) | 104 / 47 |\n"
            ));
        }
        for width in [54, 76, 204] {
            let (out, links) = super::render(&md, Theme::default(), width, |_| {});
            let text = all_text(&out);
            assert!(!text.contains("https://"), "{text}");
            assert_eq!(text.matches("Title").count(), 1, "{text}");
            assert_eq!(text.matches("104 / 47").count(), 25, "{text}");
            let dividers = text.lines().filter(|line| line.contains('┼')).count();
            assert_eq!(dividers, 24);
            assert!(out.len() - dividers <= 32, "{text}");
            assert!(out.iter().all(|row| row.width() <= width.min(80)));
            let rows = plain(&out);
            let mut wrapped = String::new();
            for hit in &links {
                assert_eq!(hit.col, 6);
                let title: String = rows[hit.row]
                    .chars()
                    .skip(hit.col)
                    .take(hit.width)
                    .collect();
                if hit.url.ends_with("/12") {
                    wrapped.push_str(&title);
                } else {
                    let id = title.strip_prefix("Compiler notes ").unwrap();
                    assert_eq!(&*hit.url, format!("https://example.org/story/{id}"));
                }
            }
            assert_eq!(wrapped, outlier);
            assert_eq!(links.len(), out.len() - 2 - dividers);
        }
    }

    #[test]
    fn blank_runs_collapse_and_trailing_blanks_drop() {
        let theme = Theme::default();
        let out = render("a\n\n\n\nb\n\n\n", theme, 20);
        let text = all_text(&out);
        assert_eq!(text, "a\n\nb");
    }

    #[test]
    fn control_bytes_are_dropped() {
        let theme = Theme::default();
        let out = render("a\u{1b}[31mb\u{1b}[0m\tc", theme, 40);
        let text = all_text(&out);
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains("[31m"), "escape body leaked: {text:?}");
        assert!(text.contains("ab"), "{text:?}");
    }

    #[test]
    fn unknown_syntax_is_kept_verbatim() {
        let theme = Theme::default();
        let out = render("a < b && c > d [not a link", theme, 80);
        let text = all_text(&out);
        assert!(text.contains("a < b && c > d [not a link"));
    }

    #[test]
    fn italic_markers_are_consumed() {
        let theme = Theme::default();
        let out = render("this is *very* important", theme, 80);
        assert_eq!(all_text(&out), "this is very important");
    }

    #[test]
    fn prose_uses_available_columns_including_structural_prefixes() {
        let text = "中文".repeat(150);
        for width in [40, 60, 80, 100, 120, 139, 140, 141, 160, 200, 270] {
            for prefix in ["", "- ", "> ", "## "] {
                let rows = render(&format!("{prefix}{text}"), Theme::default(), width);
                assert!(
                    rows[0].width().abs_diff(width) <= 1,
                    "{prefix:?} at {width}"
                );
                assert!(rows.iter().all(|row| row.width() <= width));
                assert_eq!(all_text(&rows).matches(['中', '文']).count(), 300);
            }
        }
    }

    #[test]
    fn code_and_tables_keep_the_full_width() {
        let theme = Theme::default();
        let code = "x".repeat(140);
        let out = render(&format!("```\n{code}\n```"), theme, 160);
        assert!(plain(&out).iter().any(|line| line.contains(&code)));
        assert!(out.iter().all(|line| line.width() <= 160));

        let cell = "表格内容".repeat(9);
        let md = format!("| left | right |\n|---|---|\n| {cell} | {cell} |");
        let out = render(&md, theme, 160);
        assert_eq!(all_text(&out).matches(&cell).count(), 2);
        assert!(out.iter().all(|line| line.width() <= 160));
        assert_eq!(
            out.len(),
            3,
            "a fitting table stays a grid: {:?}",
            plain(&out)
        );
    }

    #[test]
    fn narrow_tables_stack_without_losing_cells() {
        let theme = Theme::default();
        let md = "| 名称 | 说明 |\n|---|---|\n| alpha | 这是一段很长很长需要折行的说明文字 |\n| beta | 短 |";
        let grid = render(md, theme, 30);
        let rows = plain(&grid);
        assert_eq!(rows.len(), 6, "{rows:?}");
        assert!(grid.iter().all(|line| line.width() <= 30));
        assert!(rows[2].starts_with(" alpha │ "));
        assert!(rows[3].starts_with("       │ "));
        assert!(rows[4].starts_with("───────┼"));
        assert_eq!(
            rows[2..].concat().replace([' ', '│', '─', '┼'], ""),
            "alpha这是一段很长很长需要折行的说明文字beta短"
        );
        let out = render(md, theme, 12);
        for line in &out {
            assert!(
                line.width() <= 12,
                "stacked line is {} wide: {line:?}",
                line.width()
            );
        }
        let text = all_text(&out);
        assert!(
            !text.contains('│'),
            "stacked table must not draw a grid: {text}"
        );
        assert!(text.contains("名称: alpha"), "{text}");
        assert!(text.contains("说明:"), "{text}");
        assert_eq!(
            text.replace([' ', '\n'], ""),
            "名称:alpha说明:这是一段很长很长需要折行的说明文字名称:beta说明:短"
        );
    }

    #[test]
    fn nested_list_continuations_align_under_the_text() {
        let theme = Theme::default();
        let md = "- top\n  - nested item with enough words to wrap around the column limit";
        let out = render(md, theme, 30);
        let lines = plain(&out);
        assert_eq!(lines[0], "• top");
        assert!(lines[1].starts_with("  ○ nested"), "{lines:?}");
        let text_col = UnicodeWidthStr::width("  ○ ");
        assert!(lines.len() > 2, "{lines:?}");
        for line in &lines[2..] {
            assert!(
                line.starts_with(&" ".repeat(text_col)),
                "continuation not aligned under the item text: {line:?}"
            );
        }
        for line in &out {
            assert!(line.width() <= 30, "list line too wide: {line:?}");
        }
    }

    #[test]
    fn long_links_wrap_without_losing_characters() {
        let theme = Theme::default();
        let url = format!("https://example.com/{}", "segment".repeat(12));
        let (out, hits) = super::render(&format!("see [the docs]({url}) now"), theme, 40, |_| {});
        for line in &out {
            assert!(line.width() <= 40, "link line too wide: {line:?}");
        }
        assert_eq!(plain(&out), ["see the docs now"]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url.as_ref(), url);
        assert_eq!((hits[0].col, hits[0].width), (4, 8));

        let (out, hits) = super::render(&format!("<{url}>"), theme, 40, |_| {});
        assert!(out.len() > 1 && out.iter().all(|line| line.width() <= 40));
        assert_eq!(plain(&out).join(""), url);
        assert_eq!(hits.len(), out.len());
        for (row, hit) in hits.iter().enumerate() {
            assert_eq!((hit.row, hit.col, hit.width), (row, 0, out[row].width()));
            assert_eq!(hit.url.as_ref(), url);
        }
    }

    #[test]
    fn wrapped_title_hits_exclude_the_list_marker_and_continuation_indent() {
        let (out, hits) = super::render(
            "- [文档文档文档文档文档文档文](https://example.org/中文)",
            Theme::default(),
            12,
            |_| {},
        );
        assert_eq!(out.len(), 3);
        assert_eq!(hits.len(), 3);
        for (row, hit) in hits.iter().enumerate() {
            assert_eq!((hit.row, hit.col, hit.width), (row, 2, [10, 10, 6][row]));
            assert_eq!(hit.url.as_ref(), "https://example.org/中文");
            assert!(Arc::ptr_eq(&hit.url, &hits[0].url));
        }
    }

    #[test]
    fn link_target_keeps_balanced_parentheses() {
        let theme = Theme::default();
        let (out, hits) = super::render(
            "see [wiki [video]](https://en.wikipedia.org/wiki/Foo_(bar)) now",
            theme,
            120,
            |_| {},
        );
        assert_eq!(plain(&out), ["see wiki [video] now"]);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].url.as_ref(),
            "https://en.wikipedia.org/wiki/Foo_(bar)"
        );
        assert_eq!((hits[0].col, hits[0].width), (4, 12));
    }

    #[test]
    fn heading_spacing_and_hierarchy_follow_level() {
        let theme = Theme::default();
        let out = render(
            "# One\nbody\n\n### Three\nbody2\n\n##### Five\nbody3",
            theme,
            80,
        );
        assert_eq!(
            plain(&out),
            vec!["One", "", "body", "", "Three", "body2", "", "Five", "body3"]
        );
        let one = out
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|s| s.content == "One")
            .unwrap();
        assert!(one.style.add_modifier.contains(Modifier::UNDERLINED));
        let five = out
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|s| s.content == "Five")
            .unwrap();
        assert_eq!(five.style.fg, Some(theme.dim));
    }

    #[test]
    fn subheadings_use_weight_without_question_markers_in_chat_and_reader() {
        let md = "### 5. **验证**恢复后的内容\n正文\n#### 四级\n##### 五级\n###### 六级";
        for name in ThemeName::ALL {
            let mut theme = Theme::for_name(name);
            for ascii in [false, true] {
                if ascii {
                    theme.glyphs = Theme::for_name(ThemeName::Mono).glyphs;
                }
                for width in [12, 80, 120] {
                    let rows = render(md, theme, width);
                    let (full, starts) = render_full(md, theme, width);
                    assert_eq!(rows, full);
                    let text = plain(&rows);
                    assert!(text.iter().all(|line| !line.starts_with(['›', '>', ' '])));
                    assert_eq!(
                        text.concat().replace(' ', ""),
                        "5.验证恢复后的内容正文四级五级六级"
                    );
                    let body = starts[1].1;
                    assert_eq!(text[body], "正文");
                    assert!(!text[body - 1].is_empty());
                    for row in &rows[..body] {
                        assert!(row.spans.iter().all(|s| s.style == theme.heading_style()));
                    }
                    for &(_, row) in &starts[2..] {
                        let style = rows[row].spans[0].style;
                        assert_eq!(style.fg, Some(theme.dim));
                        assert!(style.add_modifier.contains(Modifier::BOLD));
                    }
                }
            }
        }
    }

    #[test]
    fn heading_keeps_a_sharp_without_a_space() {
        let out = render("## C#", Theme::default(), 40);
        assert_eq!(all_text(&out).trim(), "C#");
        let out = render("## Title ##", Theme::default(), 40);
        assert_eq!(all_text(&out).trim(), "Title");
    }

    #[test]
    fn table_cells_render_inline_markup() {
        let theme = Theme::default();
        let out = render(
            "| key | value |\n|---|---|\n| **bold** | `code` |",
            theme,
            60,
        );
        let text = all_text(&out);
        assert!(!text.contains("**"), "{text}");
        assert!(!text.contains('`'), "{text}");
        assert!(text.contains("bold") && text.contains("code"), "{text}");
        assert!(out
            .iter()
            .flat_map(|line| line.spans.iter())
            .any(|s| s.content == "bold" && s.style.add_modifier.contains(Modifier::BOLD)));
    }

    #[test]
    fn mono_theme_uses_ascii_frames_and_columns() {
        let theme = Theme::for_name(ThemeName::Mono);
        let md = "| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```";
        let text = all_text(&render(md, theme, 40));
        assert!(
            !text.contains(['│', '─', '┼']),
            "mono leaked unicode frames: {text}"
        );
        assert!(text.contains(" a | b \n===+===\n 1 | 2 "), "{text}");
        assert!(text.contains("rust"), "{text}");
        assert!(text.contains('+'), "{text}");
    }

    #[test]
    fn every_width_keeps_lines_inside_the_column() {
        let theme = Theme::default();
        let md = "  - deeply indented item that must still fit\n\n| a | b |\n|---|---|\n| 中文 | 内容 |\n\n> quote";
        for width in [12usize, 20, 60, 80, 120, 160] {
            let out = render(md, theme, width);
            for line in &out {
                assert!(
                    line.width() <= width,
                    "width {width}: {} wide {line:?}",
                    line.width()
                );
            }
        }
    }

    #[test]
    fn fenced_blocks_are_closed_and_in_source_order() {
        let md = "```rust\nfn main() {}\n```\n\ntext\n\n```\nraw\nline\n\n```\n```py\nx = 1\n```\n";
        assert_eq!(
            fenced_blocks(md),
            vec![
                ("rust", "fn main() {}"),
                ("", "raw\nline\n"),
                ("py", "x = 1")
            ]
        );
    }

    #[test]
    fn fenced_blocks_skip_unclosed_and_trim_crlf() {
        let md = "```rust\r\nfn x() {}\r\n```\r\n```\nnever closed\n";
        assert_eq!(fenced_blocks(md), vec![("rust", "fn x() {}")]);
        assert!(fenced_blocks("no code here").is_empty());
        assert!(fenced_blocks("```\nunclosed\n").is_empty());
    }

    #[test]
    fn longer_fence_contains_shorter_examples_and_unfinished_blocks_have_no_actions() {
        let md = "\n\n````markdown\n```ts\nlet i = 1;\n```\n````\n\n\n~~~sh\necho pending";
        assert_eq!(fenced_blocks(md), [("markdown", "```ts\nlet i = 1;\n```")]);
        for name in ThemeName::ALL {
            for width in [12, 23, 24, 35, 36, 80] {
                let mut headers = Vec::new();
                let (lines, _) =
                    super::render(md, Theme::for_name(name), width, |h| headers.push(h));
                assert!(lines.iter().all(|line| line.width() <= width));
                let text = all_text(&lines);
                let body = text.replace(['│', '|', '↪', '>', '\n', ' '], "");
                assert!(body.ends_with("echopending"), "{text}");
                assert_eq!(text.matches("Copy").count(), usize::from(width >= 24));
                assert_eq!(headers.len(), usize::from(width >= 24));
                if let Some(header) = headers.first() {
                    assert_eq!(header.row, 0);
                    assert_eq!(header.block, 0);
                }
            }
        }
    }

    #[test]
    fn code_wrap_keeps_line_numbers_and_diff_semantics_on_continuations() {
        let theme = Theme::default();
        let code = format!("```typescript\n{}\nreturn item;\n```", "界".repeat(40));
        let lines = render(&code, theme, 40);
        let rows = plain(&lines);
        assert!(rows[0].contains("typescript") && rows[0].contains("2 lines"));
        assert!(rows[1].starts_with("│ 1  界"));
        assert!(rows[2].starts_with("│   ↪界"));
        assert!(rows.last().unwrap().starts_with("╰ 2  return item;"));
        assert_eq!(rows.concat().matches('界').count(), 40);
        let diff = render(
            &format!("```diff\n+{}\n-old\n```", "界".repeat(40)),
            theme,
            40,
        );
        for line in &diff[1..diff.len() - 1] {
            assert!(line
                .spans
                .iter()
                .any(|s| s.content.contains('界') && s.style.bg == theme.diff_row_style("+").bg));
        }
        assert!(diff
            .last()
            .unwrap()
            .spans
            .iter()
            .any(|s| s.content == "-old" && s.style.bg == theme.diff_row_style("-").bg));
    }

    #[test]
    fn aligned_columns_keep_empty_edges_and_escaped_pipes() {
        let theme = Theme::default();
        let md = "| ID | item | count |\n|---|:---:|---:|\n|| a\\|b | 1 |\n| 2 | 长标签 | 1024 |";
        let lines = render(md, theme, 40);
        let text = plain(&lines);
        assert!(text[2].starts_with("    │  a|b"), "{text:?}");
        assert!(text[2].ends_with("1 ") && text[4].ends_with("1024 "));
        assert_eq!(text[2].width(), text[4].width());
        assert!(lines[4]
            .spans
            .iter()
            .any(|s| s.content == "1024" && s.style.bg.is_none()));
        assert_eq!(plain(&render(md, theme, 21)), text);
        let narrow = plain(&render(md, theme, 14));
        let col = |value: &str| {
            let row = narrow.iter().find(|row| row.contains(value)).unwrap();
            row[..row.find(value).unwrap()].width()
        };
        assert_eq!(col("a|b"), col("1024"));
    }

    #[test]
    fn quoted_paragraphs_preserve_breaks_and_only_known_alerts_get_labels() {
        let theme = Theme::default();
        let lines = render(
            "> [!WARNING]\n> first\n>\n> second\n\n> [!OTHER]\n> keep",
            theme,
            40,
        );
        assert_eq!(
            plain(&lines),
            [
                "▎ Warning",
                "▎ first",
                "▎ ",
                "▎ second",
                "",
                "▎ [!OTHER] keep"
            ]
        );
        assert!(lines[0]
            .spans
            .iter()
            .any(|s| s.content == "Warning" && s.style.fg == Some(theme.warn)));
        let narrow = render("> [!IMPORTANT]\n> 正文", theme, 12);
        assert!(narrow.iter().all(|line| line.width() <= 12));
    }

    #[test]
    fn fenced_blocks_take_the_language_token() {
        assert_eq!(
            fenced_blocks("~~~python title=\"x\"\nprint(1)\n~~~"),
            vec![("python", "print(1)")]
        );
    }
}
