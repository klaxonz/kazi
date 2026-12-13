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
//! All blocks use the available transcript width. A table that cannot fit
//! its columns stacks one field per line instead of squeezing them.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::highlight::{self, Lang};
use super::theme::{Theme, ThemeName};

/// Render assistant markdown into terminal lines for a given body width.
pub fn render(text: &str, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let width = width.max(12);
    // never let a stray control byte (ANSI colour from a pasted log, CRLF...)
    // reach the terminal unescaped
    let clean = super::theme::sanitize_terminal(text);
    let src: Vec<&str> = clean.split('\n').collect();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut i = 0usize;
    let mut last_item = None;

    while i < src.len() {
        let previous_item = last_item.take();
        let raw = src[i];
        let trimmed = raw.trim_end();
        let t = trimmed.trim_start();

        // ---- fenced code -------------------------------------------------
        if let Some(fence) = fence_open(t) {
            i += 1;
            let mut code: Vec<&str> = Vec::new();
            while i < src.len() && !is_fence_close(src[i].trim(), fence.char) {
                code.push(src[i].trim_end_matches('\r'));
                i += 1;
            }
            if i < src.len() {
                i += 1; // closing fence
            }
            render_code(&mut out, &code, &fence.lang, theme, width);
            continue;
        }
        if trimmed.is_empty() {
            out.push(Line::default());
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
        // Spacing and decoration carry the level: H1 is underlined and stands
        // alone, H2 steps in once, deeper headings step in twice and (from H4)
        // dim. Majors get air below too, so a heading always starts its own
        // block without depending on what came before.
        if let Some((level, title)) = heading(t) {
            if !out.is_empty() && !last_is_blank(&out) {
                out.push(Line::default());
            }
            let (style, indent) = match level {
                1 => (theme.heading_style().add_modifier(Modifier::UNDERLINED), 0),
                2 => (theme.heading_style(), 1),
                3 => (theme.heading_style(), 2),
                _ => (theme.heading_style().add_modifier(Modifier::DIM), 2),
            };
            let prefix = if indent == 0 {
                Vec::new()
            } else {
                vec![Span::raw(" ".repeat(indent))]
            };
            if !title.is_empty() {
                out.extend(wrap_inline(
                    title,
                    theme,
                    width,
                    style,
                    prefix.clone(),
                    prefix,
                ));
            }
            if level <= 2 {
                out.push(Line::default());
            }
            i += 1;
            continue;
        }
        // ---- table -------------------------------------------------------
        if i + 1 < src.len() && is_table_row(trimmed) && is_table_rule(src[i + 1]) {
            let (rendered, consumed) = render_table(&src[i..], theme, width);
            out.extend(rendered);
            i += consumed;
            continue;
        }
        // ---- blockquote --------------------------------------------------
        if t.starts_with('>') {
            let mut body = String::new();
            while i < src.len() {
                let q = src[i].trim_start();
                let Some(rest) = q.strip_prefix('>') else {
                    break;
                };
                join_prose(&mut body, rest.trim());
                i += 1;
            }
            let prefix = vec![
                Span::styled("  ", Style::default()),
                Span::styled(
                    format!("{} ", theme.glyphs.user_bar),
                    Style::default().fg(theme.accent_alt),
                ),
            ];
            out.extend(wrap_inline(
                &body,
                theme,
                width,
                Style::default()
                    .fg(theme.quote)
                    .add_modifier(Modifier::ITALIC),
                prefix.clone(),
                prefix,
            ));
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
                && fence_open(src[i].trim()).is_none()
                && !is_rule(src[i].trim())
                && !is_table_row(src[i].trim())
            {
                join_prose(&mut body, src[i].trim());
                i += 1;
            }
            let indent = "  ".repeat(depth + 1);
            let bullet = match item.marker {
                Marker::Bullet => Span::styled(
                    format!("{indent}{} ", theme.glyphs.bullet),
                    theme.key_style(),
                ),
                Marker::Number(n) => {
                    Span::styled(format!("{indent}{n}. "), Style::default().fg(theme.accent))
                }
                Marker::Todo(done) => Span::styled(
                    format!("{indent}[{}] ", if done { 'x' } else { ' ' }),
                    if done {
                        Style::default().fg(theme.dim)
                    } else {
                        theme.key_style()
                    },
                ),
            };
            let pad = UnicodeWidthStr::width(bullet.content.as_ref());
            let cont_prefix = vec![Span::raw(" ".repeat(pad))];
            let lines = wrap_inline(&body, theme, width, theme.body(), vec![bullet], cont_prefix);
            let wrapped = lines.len() > 1;
            if previous_item.is_some_and(|(level, long)| level == depth && (long || wrapped)) {
                out.push(Line::default());
            }
            last_item = Some((depth, wrapped));
            out.extend(lines);
            continue;
        }

        // ---- paragraph ---------------------------------------------------
        let mut body = String::new();
        while i < src.len() {
            let line = src[i];
            let t = line.trim();
            if t.is_empty()
                || fence_open(t).is_some()
                || is_rule(t)
                || heading(t).is_some()
                || list_item(t).is_some()
                || t.starts_with('>')
                || is_table_row(t)
            {
                break;
            }
            join_prose(&mut body, t);
            i += 1;
            if line.ends_with("  ") {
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
        ));
    }

    // collapse runs of blank lines to at most one
    let mut compact: Vec<Line<'static>> = Vec::with_capacity(out.len());
    for line in out {
        let blank = line.spans.iter().all(|s| s.content.trim().is_empty());
        let prev_blank = compact
            .last()
            .map(|l: &Line| l.spans.iter().all(|s| s.content.trim().is_empty()))
            .unwrap_or(true);
        if blank && prev_blank {
            continue;
        }
        compact.push(line);
    }
    while compact
        .last()
        .map(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
        .unwrap_or(false)
    {
        compact.pop();
    }
    compact
}

struct Fence {
    char: char,
    lang: String,
}

fn fence_open(t: &str) -> Option<Fence> {
    let (marker, lang) = fence_parts(t)?;
    Some(Fence {
        char: marker,
        lang: lang.to_string(),
    })
}

/// Fence marker and info string of a fence line, borrowing from the source.
fn fence_parts(t: &str) -> Option<(char, &str)> {
    let marker = t.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let run = t.chars().take_while(|ch| *ch == marker).count();
    if run < 3 {
        return None;
    }
    Some((marker, t[run..].trim()))
}

fn is_fence_close(t: &str, fence: char) -> bool {
    let run = t.chars().take_while(|c| *c == fence).count();
    run >= 3 && t.trim().chars().all(|c| c == fence)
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

fn heading(t: &str) -> Option<(usize, &str)> {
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

fn render_code(
    out: &mut Vec<Line<'static>>,
    code: &[&str],
    lang: &str,
    theme: Theme,
    width: usize,
) {
    let tag = lang.split_whitespace().next().unwrap_or("");
    let lang = Lang::parse(tag);
    let border_style = Style::default().fg(theme.border);
    let inner = width.saturating_sub(4).max(4);
    let surface_bg = if theme.name == ThemeName::Mono {
        Style::default()
    } else {
        Style::default().bg(theme.code_bg)
    };

    let mut top_spans = vec![
        Span::raw("  "),
        Span::styled(theme.glyphs.rail_top.to_string(), border_style),
    ];
    let mut top_used = 3usize;
    let name = if lang.is_known() {
        Some(lang_label(lang).to_string())
    } else if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    };
    if let Some(name) = name {
        let name = clip_label(&name, width.saturating_sub(7), theme);
        let head = format!("{} ", theme.glyphs.hbar);
        let label = format!("{name} ");
        top_used += UnicodeWidthStr::width(head.as_str()) + UnicodeWidthStr::width(label.as_str());
        top_spans.push(Span::styled(head, border_style));
        top_spans.push(Span::styled(
            label,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let fill = width.saturating_sub(top_used + 1);
    if fill > 0 {
        top_spans.push(Span::styled(theme.glyphs.hbar.repeat(fill), border_style));
    }
    out.push(Line::from(top_spans));

    if code.is_empty() {
        out.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(theme.glyphs.vbar.to_string(), border_style),
            Span::styled(" ".repeat(inner), surface_bg),
        ]));
    } else {
        let mut hl = highlight::Highlighter::new(lang);
        for line in code {
            let spans = hl.line(line, &theme);
            let chunks = split_spans(spans, inner);
            for chunk in chunks {
                let chunk_w = spans_width(&chunk);
                let mut row = vec![
                    Span::raw("  "),
                    Span::styled(theme.glyphs.vbar.to_string(), border_style),
                    Span::styled(" ", surface_bg),
                ];
                if theme.name == ThemeName::Mono {
                    row.extend(chunk);
                } else {
                    row.extend(
                        chunk
                            .into_iter()
                            .map(|s| Span::styled(s.content, s.style.bg(theme.code_bg))),
                    );
                    let pad = inner.saturating_sub(chunk_w + 1);
                    if pad > 0 {
                        row.push(Span::styled(" ".repeat(pad), surface_bg));
                    }
                }
                out.push(Line::from(row));
            }
        }
    }
    // The block closes. A code fence that never ends reads as an answer
    // that simply stopped mid-stream, and it leaves the eye without an
    // edge to stop on.
    out.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(
            format!(
                "{}{}",
                theme.glyphs.block_end,
                theme.glyphs.hbar.repeat(width.saturating_sub(4))
            ),
            border_style,
        ),
    ]));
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

fn lang_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Rust => "rust",
        Lang::Python => "python",
        Lang::Js => "js",
        Lang::Json => "json",
        Lang::Toml => "toml",
        Lang::Yaml => "yaml",
        Lang::Shell => "sh",
        Lang::CLike => "c",
        Lang::Go => "go",
        Lang::Java => "java",
        Lang::Sql => "sql",
        Lang::Html => "html",
        Lang::Css => "css",
        Lang::Diff => "diff",
        Lang::Plain => "",
    }
}

/// Split styled spans into rows no wider than `width` (code lines wrap rather
/// than being clipped, so nothing silently disappears).
fn split_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Vec<Span<'static>>> {
    let width = width.max(1);
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut w = 0usize;
    let mut buf = String::new();
    let mut buf_style: Option<Style> = None;

    macro_rules! flush {
        () => {
            if !buf.is_empty() {
                row.push(Span::styled(
                    std::mem::take(&mut buf),
                    buf_style.unwrap_or_default(),
                ));
            }
        };
    }
    macro_rules! newline {
        () => {{
            flush!();
            rows.push(std::mem::take(&mut row));
            w = 0;
        }};
    }

    for span in spans {
        for ch in span.content.chars() {
            let cw = ch.width().unwrap_or(0);
            if w + cw > width && w > 0 {
                newline!();
            }
            if buf_style != Some(span.style) {
                flush!();
                buf_style = Some(span.style);
            }
            buf.push(ch);
            w += cw;
        }
    }
    flush!();
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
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
    t.starts_with('|') && t.ends_with('|') && t.matches('|').count() >= 2
}

fn is_table_rule(t: &str) -> bool {
    let t = t.trim();
    if !t.starts_with('|') || !t.ends_with('|') {
        return false;
    }
    t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '+')) && t.contains('-')
}

fn table_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_start_matches('|')
        .trim_end_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

fn table_cell_style(theme: Theme, header: bool) -> Style {
    if header {
        let style = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        if theme.name == ThemeName::Mono {
            style
        } else {
            style.bg(theme.surface(theme.accent, 10))
        }
    } else {
        theme.body()
    }
}

type CellSpans = Vec<Span<'static>>;

/// Render a markdown table; returns the lines and how many source rows were
/// consumed (header + rule + body rows).
///
/// A grid is only drawn when every column fits at its natural width; cells
/// keep their inline styling and are never cut. Otherwise each row becomes a
/// stack of `header: value` fields that wrap like prose, so a narrow terminal
/// loses columns instead of characters.
fn render_table(src: &[&str], theme: Theme, width: usize) -> (Vec<Line<'static>>, usize) {
    let header = table_cells(src[0]);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut i = 2;
    while i < src.len() && is_table_row(src[i].trim()) {
        rows.push(table_cells(src[i]));
        i += 1;
    }
    let cols = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    // Measure the *rendered* cells: inline markers disappear and links grow,
    // so the source text is not a safe width.
    let header_spans: Vec<CellSpans> = (0..cols)
        .map(|c| {
            let cell = header.get(c).map(String::as_str).unwrap_or("");
            inline_spans(cell, table_cell_style(theme, true), &theme)
        })
        .collect();
    let body_spans: Vec<Vec<CellSpans>> = rows
        .iter()
        .map(|row| {
            (0..cols)
                .map(|c| {
                    let cell = row.get(c).map(String::as_str).unwrap_or("");
                    inline_spans(cell, table_cell_style(theme, false), &theme)
                })
                .collect()
        })
        .collect();
    let mut widths = vec![3usize; cols];
    for (c, cell) in header_spans.iter().enumerate() {
        widths[c] = widths[c].max(spans_width(cell));
    }
    for row in &body_spans {
        for (c, cell) in row.iter().enumerate() {
            widths[c] = widths[c].max(spans_width(cell));
        }
    }
    let grid_width = widths.iter().sum::<usize>() + cols.saturating_sub(1) * 3 + 2;
    if grid_width > width {
        return (stacked_table(&header, &rows, theme, width), i);
    }

    let mut out: Vec<Line<'static>> = Vec::new();
    out.push(grid_row(&header_spans, &widths, theme, true));
    let cross = if theme.glyphs.hbar == "-" { "-" } else { "┼" };
    let separator = format!("{}{cross}{}", theme.glyphs.hbar, theme.glyphs.hbar);
    let rule: String = widths
        .iter()
        .map(|w| theme.glyphs.hbar.repeat(*w))
        .collect::<Vec<_>>()
        .join(separator.as_str());
    out.push(Line::styled(
        format!("  {rule}"),
        Style::default().fg(theme.border),
    ));
    for row in &body_spans {
        out.push(grid_row(row, &widths, theme, false));
    }
    (out, i)
}

fn grid_row(cells: &[CellSpans], widths: &[usize], theme: Theme, header: bool) -> Line<'static> {
    let pad_style = table_cell_style(theme, header);
    let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    for (c, col_w) in widths.iter().enumerate() {
        if c > 0 {
            spans.push(Span::styled(
                format!(" {} ", theme.glyphs.vbar),
                Style::default().fg(theme.border),
            ));
        }
        let empty: CellSpans = Vec::new();
        let cell = cells.get(c).unwrap_or(&empty);
        let used = spans_width(cell);
        spans.extend_from_slice(cell);
        if used < *col_w {
            spans.push(Span::styled(" ".repeat(col_w - used), pad_style));
        }
    }
    Line::from(spans)
}

/// One record per source row: `header: value` lines, wrapped with the value
/// hanging under its own column. Missing or empty cells are skipped only when
/// there is no header to label them with.
fn stacked_table(
    header: &[String],
    rows: &[Vec<String>],
    theme: Theme,
    width: usize,
) -> Vec<Line<'static>> {
    let label_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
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
                vec![Span::raw("  ")],
                vec![Span::raw("  ")],
            ));
        }
        return out;
    }

    for (r, row) in rows.iter().enumerate() {
        if r > 0 {
            out.push(Line::default());
        }
        for (c, cell) in row.iter().enumerate() {
            let label = header.get(c).map(|s| s.trim()).unwrap_or("");
            if label.is_empty() && cell.trim().is_empty() {
                continue;
            }
            let label_spans = inline_spans(label, label_style, &theme);
            let lead = 2 + spans_width(&label_spans) + if label.is_empty() { 0 } else { 2 };
            if label.is_empty() {
                out.extend(wrap_inline(
                    cell,
                    theme,
                    width,
                    value_style,
                    vec![Span::raw("  ")],
                    vec![Span::raw("  ")],
                ));
            } else if lead * 2 <= width {
                let mut first = vec![Span::raw("  ")];
                first.extend(label_spans);
                first.push(Span::styled(": ", Style::default().fg(theme.dim)));
                out.extend(wrap_inline(
                    cell,
                    theme,
                    width,
                    value_style,
                    first,
                    vec![Span::raw(" ".repeat(lead))],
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
                    vec![Span::raw("  ")],
                    vec![Span::raw("  ")],
                ));
                out.extend(wrap_inline(
                    cell,
                    theme,
                    width,
                    value_style,
                    vec![Span::raw("    ")],
                    vec![Span::raw("    ")],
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

fn join_prose(body: &mut String, next: &str) {
    if let Some((left, right)) = body.chars().next_back().zip(next.chars().next()) {
        if !east_asian(left) || !east_asian(right) {
            body.push(' ');
        }
    }
    body.push_str(next);
}

fn inline_spans(text: &str, base: Style, theme: &Theme) -> Vec<Span<'static>> {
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
                out.push(Span::styled(code, base.fg(theme.code).bg(theme.code_bg)));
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
                out.push(Span::styled(
                    shown,
                    base.fg(theme.link).add_modifier(Modifier::UNDERLINED),
                ));
                if !bare && !url.is_empty() {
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
                if inside.starts_with("http://") || inside.starts_with("https://") {
                    flush!();
                    out.push(Span::styled(
                        inside,
                        base.fg(theme.link).add_modifier(Modifier::UNDERLINED),
                    ));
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
                    let bold = base.add_modifier(Modifier::BOLD);
                    let mut sub = inline_spans(&inner, bold, theme);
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
/// Parentheses inside the URL are balanced (`…/Foo_(bar)`), so wiki and
/// spec links keep their whole target instead of spilling a stray `)`.
fn parse_link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    let close = (start + 1..chars.len()).find(|i| chars[*i] == ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut end = None;
    for (i, ch) in chars.iter().enumerate().skip(close + 2) {
        match *ch {
            '(' => depth += 1,
            ')' if depth == 0 => {
                end = Some(i);
                break;
            }
            ')' => depth -= 1,
            _ => {}
        }
    }
    let end = end?;
    let label: String = chars[start + 1..close].iter().collect();
    let url: String = chars[close + 2..end].iter().collect();
    Some((label, url, end + 1))
}

/// Return a UTF-8 boundary. Keep Latin words intact and leave room for
/// closing punctuation, even when the preceding word ends a styled span.
fn line_end(text: &str, room: usize) -> usize {
    let mut used = 0;
    let mut boundary = 0;
    let mut prev = ' ';
    for (i, ch) in text.char_indices() {
        let cols = ch.width().unwrap_or(0);
        if prev == ' '
            || ch == ' '
            || ((east_asian(prev) || east_asian(ch))
                && cols != 0
                && !"（【《〈「『〔［“‘([{".contains(prev)
                && !"，。！？、；：）】》〉」』〕］”’…,.!?;:)]}%".contains(ch))
        {
            boundary = i;
        }
        if used + cols > room {
            if boundary != 0 {
                return boundary;
            }
            // An unbroken URL may fill the entire row. Always consume one
            // scalar even in a gutter with only one column remaining.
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
) -> Vec<Line<'static>> {
    let spans = inline_spans(text, base, &theme);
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
    let mut source = spans.iter();
    let mut span = source.next();
    let mut span_start = 0;
    loop {
        let room = width.saturating_sub(spans_width(&row)).max(1);
        let end = start + line_end(&plain[start..], room);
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
    fn link_shows_label_and_url() {
        let theme = Theme::default();
        let out = render("see [docs](https://example.com/x) now", theme, 80);
        let text = all_text(&out);
        assert!(text.contains("docs"));
        assert!(text.contains("https://example.com/x"));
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
    fn wrapped_list_items_have_separation_and_short_siblings_stay_compact() {
        let rows = plain(&render(
            "- 短句\n- 第二句\n- 较长的内容应当换行显示\n- 结尾",
            Theme::default(),
            18,
        ));
        assert_eq!(
            rows,
            [
                "  • 短句",
                "  • 第二句",
                "",
                "  • 较长的内容应当",
                "    换行显示",
                "",
                "  • 结尾"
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
        assert!(text.contains("[ ] alpha"));
        assert!(text.contains("[x] beta"));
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
        let text = all_text(&out);
        assert!(text.contains("name"));
        assert!(text.contains("│"));
        assert!(text.contains("bb"));
        assert!(text.contains("22"));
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
    fn long_blocks_fill_the_available_columns_without_clipping() {
        let text = "中文".repeat(150);
        for width in [60, 100, 120, 139, 140, 141, 160, 180, 270] {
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
        let out = render(md, theme, 30);
        for line in &out {
            assert!(
                line.width() <= 30,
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
        assert_eq!(lines[0], "  • top");
        assert!(lines[1].starts_with("    • nested"), "{lines:?}");
        let text_col = UnicodeWidthStr::width("    • ");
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
        let out = render(&format!("see [the docs]({url}) now"), theme, 40);
        for line in &out {
            assert!(line.width() <= 40, "link line too wide: {line:?}");
        }
        let joined: String = plain(&out).join("");
        assert!(joined.starts_with("see the docs"), "{joined}");
        assert!(joined.contains(&url), "url lost while wrapping: {joined}");
        assert!(joined.ends_with("now"), "{joined}");
        assert_eq!(joined.matches("segment").count(), 12, "{joined}");
        let label: String = out
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| {
                span.style.fg == Some(theme.link)
                    && span.style.add_modifier.contains(Modifier::UNDERLINED)
            })
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(label, "the docs");
    }

    #[test]
    fn link_target_keeps_balanced_parentheses() {
        let theme = Theme::default();
        let out = render(
            "see [wiki](https://en.wikipedia.org/wiki/Foo_(bar)) now",
            theme,
            120,
        );
        assert!(
            all_text(&out).contains("wiki (https://en.wikipedia.org/wiki/Foo_(bar)) now"),
            "{:?}",
            plain(&out)
        );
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
            vec!["One", "", "body", "", "  Three", "body2", "", "  Five", "body3"]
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
        assert!(five.style.add_modifier.contains(Modifier::DIM));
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
        assert!(text.contains(" | "), "{text}");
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
    fn fenced_blocks_take_the_language_token() {
        assert_eq!(
            fenced_blocks("~~~python title=\"x\"\nprint(1)\n~~~"),
            vec![("python", "print(1)")]
        );
    }
}
