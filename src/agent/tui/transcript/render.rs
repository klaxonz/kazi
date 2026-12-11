use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::markdown;
use super::super::theme::{sanitize_terminal, Theme, ThemeName};
use super::text::{clip, spans_width};
use super::{clip_spans, wrap_plain, Entry, Level, ToolCard, ToolState, Transcript};

/// Rows an expanded tool card may print.
const CARD_ROWS_EXPANDED: usize = 240;
/// Rows a collapsed tool card prints.
const CARD_ROWS_COLLAPSED: usize = 2;
/// Rows an *erroring* tool card prints while collapsed.
const CARD_ROWS_ERROR: usize = 6;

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
        Entry::Tool(card) => render_tool(card, theme, width, details, indent, out),
        Entry::Notice { level, text } | Entry::TaskResult { level, text, .. } => {
            let (mark, style) = match level {
                Level::Info => ("·", Style::default().fg(theme.dim)),
                Level::Success => (theme.glyphs.ok, Style::default().fg(theme.ok)),
                Level::Warn => ("!", Style::default().fg(theme.warn)),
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
            if let Entry::TaskResult {
                changes, undone, ..
            } = entry
            {
                let action = if *undone {
                    "View reverted changes"
                } else {
                    "Review changes"
                };
                out.extend(wrap_plain(
                    &format!("{action} · /diff task {}", changes.epoch),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::UNDERLINED),
                    wrap_budget(indent + 2, width),
                    vec![Span::raw(" ".repeat(indent + 2))],
                    vec![Span::raw(" ".repeat(indent + 2))],
                ));
            }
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

fn render_tool(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    details: bool,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let (glyph, gstyle) = match card.state {
        ToolState::Running => (theme.spinner(0), Style::default().fg(theme.accent)),
        ToolState::Ok => (theme.glyphs.ok, Style::default().fg(theme.ok)),
        ToolState::Error => (theme.glyphs.err, Style::default().fg(theme.err)),
    };
    let expandable =
        card.state != ToolState::Running && (card.diff.is_some() || !card.output.is_empty());
    let expanded = details || card.expanded;
    // The head is ONE row of facts: fold marker, state, tool, what it acted
    // on, its effect. This is a tool call, not a document — the rows below it
    // are the excerpt, and they hang off the same margin as the prose.
    let mut head: Vec<Span<'static>> = vec![Span::raw(" ".repeat(indent))];
    if expandable {
        head.push(Span::styled(
            format!(
                "{} ",
                if card.expanded || details {
                    theme.glyphs.fold_open
                } else {
                    theme.glyphs.fold_closed
                }
            ),
            Style::default().fg(theme.border),
        ));
    } else {
        // keep the state glyph in one column whether or not there is a fold
        head.push(Span::raw("  "));
    }
    head.push(Span::styled(format!("{glyph} "), gstyle));
    head.push(Span::styled(
        card.name.clone(),
        Style::default().fg(theme.tool).add_modifier(Modifier::BOLD),
    ));
    if !card.summary.is_empty() {
        head.push(Span::styled(
            format!(" {}", card.summary),
            Style::default().fg(theme.text),
        ));
    }
    if let Some(diff) = &card.diff {
        let (add, del) = crate::diff::UnifiedDiff::counts(diff);
        if add > 0 {
            head.push(Span::styled(
                format!(" +{add}"),
                Style::default().fg(theme.add).add_modifier(Modifier::BOLD),
            ));
        }
        if del > 0 {
            head.push(Span::styled(
                format!(" −{del}"),
                Style::default().fg(theme.del).add_modifier(Modifier::BOLD),
            ));
        }
    }
    // Sub-100ms tools (most reads) would otherwise stamp "· 0.0s" on every
    // row: a duration that measures nothing is noise.
    if card.state != ToolState::Running && card.elapsed_ms >= 100 {
        head.push(Span::styled(
            format!(" · {:.1}s", card.elapsed_ms as f64 / 1000.0),
            Style::default().fg(theme.faint),
        ));
    }
    out.push(Line::from(clip_spans(head, width)));

    let limit = if expanded {
        CARD_ROWS_EXPANDED
    } else if card.state == ToolState::Error {
        CARD_ROWS_ERROR
    } else {
        CARD_ROWS_COLLAPSED
    };
    let rail_style = if theme.name == ThemeName::Mono {
        Style::default().add_modifier(Modifier::DIM)
    } else if card.state == ToolState::Error {
        Style::default().fg(theme.surface(theme.err, 65))
    } else {
        Style::default().fg(theme.border)
    };
    let rail_first = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("  {} ", theme.glyphs.tree_elbow), rail_style),
    ];
    let rail_cont = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("  {} ", theme.glyphs.vbar), rail_style),
    ];
    let body_indent = indent + 4;

    if let Some(diff) = &card.diff {
        let rows: Vec<&str> = diff.lines().collect();
        let mut shown = rows.len().min(limit);
        if rows.len() == shown + 1 {
            shown += 1;
        }
        for (i, line) in rows.iter().take(shown).enumerate() {
            let prefix = if i == 0 {
                rail_first.clone()
            } else {
                rail_cont.clone()
            };
            let style = theme.diff_row_style(line);
            out.push(diff_row(line, style, width, indent, body_indent, prefix));
        }
        if rows.len() > shown {
            out.push(more_rows(
                rows.len() - shown,
                theme,
                width,
                indent,
                rail_style,
            ));
        }
    } else if !card.output.trim().is_empty() {
        // Folded: the content. Expanded (`Ctrl+O`): the raw result, envelope
        // and all — that view is the receipt, not the summary.
        let rows: Vec<String> = if expanded {
            card.output.lines().map(str::to_string).collect()
        } else {
            output_preview(&card.output, card.state)
        };
        let base = if card.state == ToolState::Error {
            Style::default().fg(theme.err)
        } else {
            Style::default().fg(theme.dim)
        };
        let mut shown = rows.len().min(limit);
        // The overflow marker costs a row of its own, so when exactly one line
        // is hidden, showing it is free — and the row stops ending in "… 1 more".
        if rows.len() == shown + 1 {
            shown += 1;
        }
        for (i, line) in rows.iter().take(shown).enumerate() {
            let prefix = if i == 0 {
                rail_first.clone()
            } else {
                rail_cont.clone()
            };
            let mut wrapped = wrap_plain(
                line,
                base,
                width.saturating_sub(indent),
                prefix,
                rail_cont.clone(),
            );
            out.append(&mut wrapped);
        }
        if rows.len() > shown {
            out.push(more_rows(
                rows.len() - shown,
                theme,
                width,
                indent,
                rail_style,
            ));
        }
    } else if card.state == ToolState::Running {
        out.push(Line::from(vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(format!("  {} ", theme.glyphs.tree_elbow), rail_style),
            Span::styled(
                theme.glyphs.ellipsis.to_string(),
                Style::default().fg(theme.faint),
            ),
        ]));
    }
}

/// What a *folded* tool row is worth showing: the content, not the envelope.
///
/// `run_command` answers in a fixed shape — `exit code: N`, `--- stdout ---`,
/// the output, `--- stderr ---`, the errors, `--- end (ms) ---` — because the
/// model needs the sections labelled. A human reading two folded rows does not:
/// an empty section, its header, a zero exit code and the duration are noise,
/// and together they ate the whole preview (every folded `date /t` showed
/// "exit code: 0 / --- stdout --- / … 6 more lines" and never the date).
/// Anything that is not that envelope is passed through untouched.
fn output_preview(output: &str, state: ToolState) -> Vec<String> {
    let lines: Vec<&str> = output.lines().collect();
    let sectioned = lines.iter().any(|l| {
        let t = l.trim_end();
        t == "--- stdout ---" || t == "--- stderr ---"
    });
    if !sectioned {
        return lines.iter().map(|l| l.to_string()).collect();
    }
    let mut exit = None::<String>;
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;
    for line in lines {
        let t = line.trim_end();
        if let Some(rest) = t.strip_prefix("exit code: ") {
            exit = Some(rest.trim().to_string());
            continue;
        }
        if let Some(name) = t.strip_prefix("--- ").and_then(|r| r.strip_suffix(" ---")) {
            if let Some(open) = current.take() {
                sections.push(open);
            }
            if name.starts_with("end") {
                continue;
            }
            current = Some((name.to_string(), Vec::new()));
            continue;
        }
        match current.as_mut() {
            Some((_, body)) => body.push(line.to_string()),
            None => current = Some((String::new(), vec![line.to_string()])),
        }
    }
    if let Some(open) = current.take() {
        sections.push(open);
    }
    let mut rows: Vec<String> = Vec::new();
    if let Some(code) = exit.filter(|c| c != "0") {
        rows.push(format!("exit code: {code}"));
    }
    for (_, mut body) in sections {
        while body.first().is_some_and(|l| l.trim().is_empty()) {
            body.remove(0);
        }
        while body.last().is_some_and(|l| l.trim().is_empty()) {
            body.pop();
        }
        rows.extend(body);
    }
    if rows.is_empty() && state == ToolState::Error {
        rows.push("(no output)".to_string());
    }
    rows
}

fn more_rows(
    rest: usize,
    theme: Theme,
    width: usize,
    indent: usize,
    rail_style: Style,
) -> Line<'static> {
    // No key hint: it was repeated on every folded row, and the fold marker
    // already says there is more. `F1` and browse mode own the key list.
    let text = format!(
        "{} {} more line{}",
        theme.glyphs.ellipsis,
        rest,
        if rest == 1 { "" } else { "s" }
    );
    let spans = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("  {} ", theme.glyphs.block_end), rail_style),
        Span::styled(text, Style::default().fg(theme.faint)),
    ];
    Line::from(clip_spans(spans, width))
}

fn diff_row(
    line: &str,
    style: Style,
    width: usize,
    indent: usize,
    body_indent: usize,
    prefix: Vec<Span<'static>>,
) -> Line<'static> {
    let line = sanitize_terminal(line);
    let inner = width.saturating_sub(body_indent + indent).max(4);
    let shown = if UnicodeWidthStr::width(line.as_str()) > inner {
        clip(&line, inner)
    } else {
        line
    };
    let mut spans = prefix;
    spans.push(Span::styled(shown, style));
    if style.bg.is_some() {
        let target = width.saturating_sub(indent);
        let used = spans_width(&spans);
        if used < target {
            spans.push(Span::styled(" ".repeat(target - used), style));
        }
    }
    Line::from(clip_spans(spans, width))
}
