use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::markdown;
use super::super::theme::{Theme, ThemeName};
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
    /// First rendered row of each entry.
    pub starts: Vec<usize>,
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
        for (idx, entry) in self.entries.iter().enumerate() {
            // A run of tool rows stacks like a list; the prose that follows it
            // gets the one blank row that separates the two.
            let after_tools = idx > 0
                && matches!(self.entries.get(idx - 1), Some(Entry::Tool(_)))
                && !matches!(entry, Entry::Tool(_));
            if after_tools {
                out.push(Line::default());
                owner.push(usize::MAX);
            }
            starts.push(out.len());
            let before = out.len();
            render_entry(entry, theme, width, details, &mut out);
            owner.extend(std::iter::repeat_n(idx, out.len() - before));
        }
        Rendered {
            lines: out,
            owner,
            starts,
        }
    }
}

/// Left margin before any transcript content (the rail/corner lives in it).
const GUTTER: usize = 2;
/// Padding between a turn's tint and its text.
const PAD: usize = 2;

/// Paint a turn's tint as whole rows.
///
/// `Paragraph` styles only the cells it writes, so a background set on the
/// text stops mid-row and looks torn. Each row is therefore: the page margin
/// (no tint) → one run that carries the tint from the band's left edge past
/// the text → the turn's own spans on top of it, with their foreground kept.
fn banded(lines: Vec<Line<'static>>, bg: Color, indent: usize, width: usize) -> Vec<Line<'static>> {
    let band_w = width.saturating_sub(indent);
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
            spans.push(Span::styled(String::new(), Style::default().bg(bg)));
            spans.extend(line.spans.into_iter().map(|s| {
                let style = s.style.bg(bg);
                Span::styled(s.content, style)
            }));
            spans.push(Span::styled(
                " ".repeat(band_w.saturating_sub(spans_width(&spans))),
                Style::default().bg(bg),
            ));
            Line::from(spans)
        })
        .collect()
}

fn wrap_budget(indent: usize, width: usize) -> usize {
    width.saturating_sub(indent).max(8)
}

fn render_entry(
    entry: &Entry,
    theme: Theme,
    width: usize,
    details: bool,
    out: &mut Vec<Line<'static>>,
) {
    // Everything hangs off one margin, so a turn's tint, a tool rail and the
    // assistant's prose all start on the same column — the transcript reads
    // as one column of thought, not three competing layouts. The card's
    // `╭` sits ON the margin (not left of it), so a card's head lines up
    // with the prose above it.
    let indent = GUTTER.min(width.saturating_sub(12)).saturating_sub(1);
    render_entry_at(entry, theme, width, details, indent, out);
}

fn render_entry_at(
    entry: &Entry,
    theme: Theme,
    width: usize,
    details: bool,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let inner = width.saturating_sub(indent);
    match entry {
        Entry::User { text } => {
            // A user turn is *input*: it gets a quiet tint, a left accent bar
            // and a prompt corner so it separates cleanly from prose.
            let bg = theme.surface(theme.user, 14);
            let budget = wrap_budget(indent + PAD, width);
            let mut rows: Vec<Line<'static>> = Vec::new();
            let lines: Vec<&str> = text.split('\n').collect();
            let bar = Span::styled(
                theme.glyphs.user_bar.to_string(),
                Style::default().fg(theme.user),
            );
            for (i, src) in lines.iter().enumerate() {
                let lead = if i == 0 {
                    vec![
                        bar.clone(),
                        Span::styled(" ", Style::default()),
                        Span::styled(
                            theme.glyphs.prompt.to_string(),
                            Style::default().fg(theme.user).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" ", Style::default()),
                    ]
                } else {
                    vec![bar.clone(), Span::styled("   ", Style::default())]
                };
                let cont = vec![bar.clone(), Span::styled("   ", Style::default())];
                rows.extend(wrap_plain(
                    src,
                    Style::default().fg(theme.text),
                    budget,
                    lead,
                    cont,
                ));
            }
            out.push(Line::from(Span::styled(
                " ".repeat(indent),
                Style::default(),
            )));
            out.extend(banded(rows, bg, indent, width));
            out.push(Line::from(Span::styled(
                " ".repeat(indent),
                Style::default(),
            )));
        }
        Entry::Assistant { text } => {
            let budget = wrap_budget(indent, width);
            let rendered = markdown::render(text, theme, budget);
            out.extend(rendered.into_iter().map(|line| {
                let mut spans = Vec::with_capacity(line.spans.len() + 1);
                if indent > 0 {
                    spans.push(Span::raw(" ".repeat(indent)));
                }
                spans.extend(line.spans);
                Line::from(spans)
            }));
        }
        Entry::Tool(card) => tool::render(card, theme, width, details, indent, out),
        Entry::TaskReceipt(receipt) => receipt.render(theme, width, indent, out),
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
            out.extend(wrap_plain(
                text,
                style,
                wrap_budget(indent + 2, width),
                prefix,
                cont,
            ));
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
}
