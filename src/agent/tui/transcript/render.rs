use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::markdown;
use super::super::theme::{Theme, ThemeName};
use super::receipt::FailureActions;
use super::text::spans_width;
use super::{clip_spans, tool, wrap_plain, Entry, Level, Transcript};

pub(super) struct CacheKey {
    rev: u64,
    width: u16,
    theme: ThemeName,
    ascii: bool,
    details: bool,
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.rev == other.rev
            && self.width == other.width
            && self.theme == other.theme
            && self.ascii == other.ascii
            && self.details == other.details
    }
}

/// Rendered rows for the frozen part of the transcript.
pub(crate) struct Rendered {
    pub lines: Vec<Line<'static>>,
    /// Entry index for each row (`usize::MAX` = none).
    pub owner: Vec<usize>,
    /// Row offset of each entry, including receipts with no visible rows.
    pub starts: Vec<usize>,
    pub(in crate::agent::tui) failure_actions: Option<FailureActions>,
}

impl Transcript {
    /// Render (with caching) the frozen transcript.
    pub(crate) fn rendered(&self, theme: Theme, width: u16) -> std::cell::Ref<'_, Rendered> {
        let key = CacheKey {
            rev: self.rev.get(),
            width,
            theme: theme.name,
            ascii: theme.glyphs.prompt == ">",
            details: self.details.get(),
        };
        let stale = self
            .cache
            .borrow()
            .as_ref()
            .map(|(k, _)| k != &key)
            .unwrap_or(true);
        if stale {
            let rendered = self.render_all(theme, width as usize);
            *self.cache.borrow_mut() = Some((key, rendered));
        }
        std::cell::Ref::map(self.cache.borrow(), |c| {
            &c.as_ref().expect("cache just filled").1
        })
    }

    fn render_all(&self, theme: Theme, width: usize) -> Rendered {
        let mut out: Vec<Line<'static>> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        let mut starts: Vec<usize> = Vec::with_capacity(self.entries.len());
        let details = self.details.get();
        let mut after_tool = false;
        let mut failure_actions = None;
        let latest = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::TaskReceipt(_) | Entry::User { .. }));
        for (idx, entry) in self.entries.iter().enumerate() {
            if !entry.is_visible() {
                starts.push(out.len());
                continue;
            }
            let is_tool = matches!(entry, Entry::Tool(_));
            if after_tool && !is_tool && !matches!(entry, Entry::User { .. }) {
                out.push(Line::default());
                owner.push(usize::MAX);
            }
            after_tool = is_tool;
            starts.push(out.len());
            let before = out.len();
            if let Some(actions) =
                render_entry(entry, theme, width, details, &mut out, latest == Some(idx))
            {
                failure_actions = Some(actions);
            }
            owner.extend(std::iter::repeat_n(idx, out.len() - before));
        }
        Rendered {
            lines: out,
            owner,
            starts,
            failure_actions,
        }
    }
}

fn margin(width: usize) -> usize {
    usize::from(width >= 15)
}

pub(in super::super) fn answer_lines(text: &str, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let indent = margin(width);
    let gutter = if width >= 15 { indent + 2 } else { 0 };
    let mut rows = markdown::render(text, theme, width.saturating_sub(gutter));
    if gutter > 0 {
        let mut first = true;
        for row in &mut rows {
            if row.width() == 0 {
                continue;
            }
            let prefix = if first {
                first = false;
                Span::styled(
                    format!(" {} ", theme.glyphs.diamond),
                    Style::default().fg(theme.accent_alt),
                )
            } else {
                Span::raw(" ".repeat(gutter))
            };
            row.spans.insert(0, prefix);
        }
    }
    rows
}

/// Paint a turn's tint as whole rows.
///
/// `Paragraph` styles only the cells it writes, so a background set on the
/// text stops mid-row and looks torn. Each row is therefore: the page margin
/// (no tint) → one run that carries the tint from the band's left edge past
/// the text → the turn's own spans on top of it, with their foreground kept.
fn banded(lines: Vec<Line<'static>>, bg: Color, indent: usize, width: usize) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            // layout: page margin → full-width tint run → the row's own spans.
            // The tint run is exactly the row's width, so the bare row is a
            // clean bar and text sits on it from the left edge.
            let mut spans = Vec::with_capacity(line.spans.len() + 2);
            if indent > 0 {
                spans.push(Span::raw(" ".repeat(indent)));
            }
            spans.extend(line.spans.into_iter().map(|s| {
                let style = s.style.bg(bg);
                Span::styled(s.content, style)
            }));
            spans.push(Span::styled(
                " ".repeat(width.saturating_sub(spans_width(&spans))),
                Style::default().bg(bg),
            ));
            Line::from(spans)
        })
        .collect()
}

fn render_entry(
    entry: &Entry,
    theme: Theme,
    width: usize,
    details: bool,
    out: &mut Vec<Line<'static>>,
    latest: bool,
) -> Option<FailureActions> {
    let indent = margin(width);
    let inner = width.saturating_sub(indent);
    match entry {
        Entry::User { text } => {
            let bg = theme.surface(theme.user, 14);
            let prompt = Style::default().fg(theme.user).add_modifier(Modifier::BOLD);
            let rows = wrap_plain(
                text,
                theme.body(),
                inner.saturating_sub(1),
                vec![Span::styled(format!("{} ", theme.glyphs.prompt), prompt)],
                vec![Span::styled(format!("{} ", theme.glyphs.user_bar), prompt)],
            );
            out.push(Line::default());
            out.extend(banded(rows, bg, indent, width));
            out.push(Line::default());
        }
        Entry::Assistant { text } => out.extend(answer_lines(text, theme, width)),
        Entry::Tool(card) => tool::render(card, theme, width, details, indent, out),
        Entry::TaskReceipt(receipt) => return receipt.render(theme, width, indent, out, latest),
        Entry::Notice { level, text } => {
            let (mark, style) = match level {
                Level::Info => ("·", Style::default().fg(theme.dim)),
                Level::Success => (theme.glyphs.ok, Style::default().fg(theme.ok)),
                Level::Warn => (theme.glyphs.warn_tri, Style::default().fg(theme.warn)),
                Level::Error => (theme.glyphs.err, Style::default().fg(theme.err)),
            };
            let prefix = vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(format!("{mark} "), style.add_modifier(Modifier::BOLD)),
            ];
            let cont = vec![Span::raw(" ".repeat(indent + 2))];
            let body = if *level == Level::Error {
                theme.body()
            } else {
                style
            };
            out.extend(wrap_plain(text, body, width, prefix, cont));
        }
        Entry::Rule { label } => {
            // measure the label in columns, not bytes: a rule whose label has
            // a `·` or an em dash used to overflow the row and wrap
            let label_text = format!(" {} {label} ", theme.glyphs.diamond);
            let room = inner.saturating_sub(UnicodeWidthStr::width(label_text.as_str()));
            let side = room / 2;
            let bar_style = Style::default().fg(theme.border);
            out.push(Line::from(clip_spans(
                vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(theme.glyphs.hbar.repeat(side), bar_style),
                    Span::styled(
                        format!(" {} ", theme.glyphs.diamond),
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(format!("{label} "), Style::default().fg(theme.dim)),
                    Span::styled(theme.glyphs.hbar.repeat(room - side), bar_style),
                ],
                width,
            )));
        }
    }
    None
}
