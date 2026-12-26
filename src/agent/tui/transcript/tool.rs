use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::theme::{sanitize_terminal, Theme};
use super::text::{clip_spans, spans_width};
use super::{GroupSummary, ToolCard, ToolOutcome, ToolState};

pub(in crate::agent::tui) fn label(name: &str) -> &str {
    match name {
        "read_file" => "Read",
        "list_dir" => "List",
        "glob" => "Find files",
        "search_files" => "Search",
        "write_file" => "Write",
        "edit_file" => "Edit",
        "apply_patch" => "Patch",
        "delete_file" => "Delete",
        "move_file" => "Move",
        "run_command" => "Run",
        "job_output" => "Job output",
        "job_kill" => "Stop job",
        "fetch_url" => "Fetch",
        "todo_write" => "Update plan",
        "delegate" => "Delegate",
        _ => name,
    }
}

pub(super) fn render(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    details: bool,
    compact: bool,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let failed = card.state == ToolState::Error;
    let (mark, color) = match ToolOutcome::of(card) {
        ToolOutcome::Running => (theme.glyphs.play, theme.accent),
        ToolOutcome::Done if card.expanded => (disclosure(false, theme), theme.accent),
        ToolOutcome::Done if card.has_result() => (theme.glyphs.open, theme.accent),
        ToolOutcome::Done => (theme.glyphs.ok, theme.dim),
        outcome => failure_mark(outcome, theme),
    };
    let dim = Style::default().fg(theme.dim);
    let running = card.state == ToolState::Running;
    let command = (card.name == "run_command")
        .then(|| command_parts(&card.output))
        .flatten();
    let (summary, preview) = describe_output(card);
    let mut facts = Vec::new();
    if let Some(diff) = &card.diff {
        let (added, removed) = crate::diff::UnifiedDiff::counts(diff);
        if added > 0 {
            facts.push(Span::styled(
                format!("  +{added}"),
                Style::default().fg(theme.add),
            ));
        }
        if removed > 0 {
            facts.push(Span::styled(
                format!("  -{removed}"),
                Style::default().fg(theme.del),
            ));
        }
    } else if let Some((code, _, _)) = command.filter(|(code, _, _)| *code != "0") {
        facts.push(Span::styled(
            format!("  · exit {code}"),
            Style::default().fg(theme.err),
        ));
    } else if let Some(summary) = summary {
        facts.push(Span::styled(format!("  · {summary}"), dim));
    }
    let mut duration = (card.elapsed_ms >= 100).then(|| {
        if running {
            format!("{}s", card.elapsed_ms / 1000)
        } else {
            elapsed(card.elapsed_ms)
        }
    });

    let mut head = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("{mark} "), Style::default().fg(color)),
        Span::styled(
            sanitize_terminal(label(&card.name)),
            if running {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.tool)
            },
        ),
    ];
    let head_width = spans_width(&head);
    let args_width = width.saturating_sub(head_width + 1);
    let facts_width = spans_width(&facts);
    // Keep an exit code or change count visible beside long commands and paths.
    let keep_facts = facts_width <= args_width.saturating_sub(12);
    let visible_facts = if keep_facts { facts_width } else { 0 };
    let duration_width = duration.as_ref().map_or(0, |text| text.width() + 1);
    if duration_width > args_width.saturating_sub(visible_facts) {
        duration = None;
    }
    let duration_width = duration.as_ref().map_or(0, |text| text.width() + 1);
    let content_width = args_width
        .saturating_sub(visible_facts)
        .saturating_sub(duration_width);
    let scan_preview = compact
        && !card.expanded
        && !details
        && !failed
        && card.name == "fetch_url"
        && !card.preview.trim().is_empty();
    let summary_text = sanitize_terminal(&card.summary);
    let preview_text = sanitize_terminal(&card.preview);
    if !summary_text.is_empty() || scan_preview {
        head.push(Span::raw(" "));
        if scan_preview && !summary_text.is_empty() {
            let separator_width = 3;
            let preview_width = preview_text.width().min(36);
            let summary_width = content_width
                .saturating_sub(separator_width + preview_width)
                .max(1);
            head.push(Span::styled(
                excerpt(&summary_text, summary_width, theme.glyphs.ellipsis),
                Style::default().fg(theme.text),
            ));
            if content_width > separator_width + summary_width {
                head.push(Span::styled(" · ", dim));
                head.push(Span::styled(
                    excerpt(&preview_text, preview_width, theme.glyphs.ellipsis),
                    dim,
                ));
            }
        } else if !summary_text.is_empty() {
            head.push(Span::styled(
                excerpt(&summary_text, content_width, theme.glyphs.ellipsis),
                Style::default().fg(theme.text),
            ));
        } else {
            head.push(Span::styled(
                excerpt(&preview_text, content_width, theme.glyphs.ellipsis),
                dim,
            ));
        }
    }
    if keep_facts || card.summary.is_empty() {
        head.extend(facts);
    }
    if let Some(duration) = duration {
        let gap = width.saturating_sub(spans_width(&head) + duration.width() + 1);
        head.push(Span::raw(" ".repeat(gap.max(1))));
        let ink = if running { theme.accent } else { theme.faint };
        head.push(Span::styled(duration, Style::default().fg(ink)));
    }
    out.push(Line::from(clip_spans(head, width)));

    if running {
        let tail: Vec<_> = live_rows(card).collect();
        render_rows(
            tail.into_iter().rev(),
            false,
            theme,
            (width, indent),
            3,
            out,
        );
        return;
    }
    if card.expanded {
        return;
    }
    // An opened group is a scan view. Keep successful calls to one dense row
    // so seven similar fetches do not become seven blocks of page text. A
    // failed call still exposes its diagnostic preview, and the explicit
    // per-card expansion above remains the path to the full result.
    if compact && !details && !failed {
        return;
    }
    let limit = match (details, failed) {
        (true, _) => 6,
        (false, true) => 4,
        (false, false) => 3,
    };
    if let Some(diff) = &card.diff {
        if details {
            render_rows(diff.lines(), true, theme, (width, indent), limit, out);
        }
    } else if let Some((_, stdout, stderr)) = command {
        let (first, second) = if failed {
            (stderr, stdout)
        } else {
            (stdout, stderr)
        };
        render_rows(
            first.lines().chain(second.lines()),
            false,
            theme,
            (width, indent),
            limit,
            out,
        );
    } else if preview || details {
        let output = card.output.trim_matches('\n');
        let excerpt = if card.name == "fetch_url" && !details && !failed {
            card.preview
                .trim()
                .is_empty()
                .then(|| output.lines().next().unwrap_or_default())
                .unwrap_or(card.preview.as_str())
        } else {
            output
        };
        render_rows(excerpt.lines(), false, theme, (width, indent), limit, out);
    }
}

/// Only lay out the rows that fit. A long single line has the same budget
/// as a multi-line log, and the action is part of the card's cached layout.
pub(super) fn render_expanded(
    card: &ToolCard,
    index: usize,
    theme: Theme,
    width: usize,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) -> Option<super::receipt::RowActions> {
    const LIMIT: usize = 8;
    let prefix = format!("{}  {} ", " ".repeat(indent), theme.glyphs.vbar);
    let left = prefix.width();
    let available = width.saturating_sub(left).max(1);
    let rail = Span::styled(prefix, Style::default().fg(theme.border));
    let start = out.len();
    for source in card.output.lines() {
        let clean;
        let line = if source.chars().any(char::is_control) {
            clean = sanitize_terminal(source);
            &clean
        } else {
            source
        };
        for row in super::super::source_rows(line, available) {
            if out.len() - start == LIMIT {
                let label = excerpt("Full output", available, theme.glyphs.ellipsis);
                let action = super::receipt::RowActions {
                    row: out.len(),
                    hits: vec![(
                        left as u16,
                        label.width() as u16,
                        super::super::composer::ComposerAction::Result(index),
                    )],
                };
                out.push(Line::from(vec![
                    rail,
                    Span::styled(label, theme.key_style().add_modifier(Modifier::UNDERLINED)),
                ]));
                return Some(action);
            }
            out.push(Line::from(vec![
                rail.clone(),
                Span::styled(row.to_owned(), theme.body()),
            ]));
        }
    }
    None
}

pub(super) fn live_rows(card: &ToolCard) -> impl Iterator<Item = &str> {
    card.live_tail
        .rsplit(['\n', '\r'])
        .filter(|line| !line.trim().is_empty())
        .take(3)
}

fn disclosure(folded: bool, theme: Theme) -> &'static str {
    match (folded, theme.glyphs.prompt == ">") {
        (true, false) => "▸",
        (false, false) => "▾",
        (true, true) => ">",
        (false, true) => "v",
    }
}

/// Summary row of a run of consecutive tool calls. The leading phrase names
/// the work when one family dominates, while result facts stay compact enough
/// for the conversation column. Keyboard hints only apply while browsing and
/// live on the composer border.
pub(super) fn render_group_head(
    summary: &GroupSummary<'_>,
    theme: Theme,
    width: usize,
    indent: usize,
    folded: bool,
    out: &mut Vec<Line<'static>>,
) {
    let mark = disclosure(folded, theme);
    let dim = Style::default().fg(theme.dim);
    let separator = if theme.glyphs.prompt == ">" {
        "  | "
    } else {
        "  · "
    };
    let fact = |spans: &mut Vec<Span<'static>>, text: String, style: Style| {
        spans.push(Span::styled(separator, dim));
        spans.push(Span::styled(text, style));
    };
    let mut spans = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("{mark} "), dim),
        Span::styled(group_title(summary), Style::default().fg(theme.tool)),
    ];
    let mut results = Vec::new();
    // Counts come before the live line so a narrow terminal keeps the task
    // shape even while a call is running; the failure rows name each subtype.
    if summary.done > 0 {
        fact(
            &mut results,
            format!("{} ok", summary.done),
            Style::default().fg(theme.ok),
        );
    }
    if summary.failed > 0 {
        fact(
            &mut results,
            format!("{} failed", summary.failed),
            Style::default().fg(theme.err),
        );
    }
    if summary.files > 0 {
        let noun = if summary.files == 1 { "file" } else { "files" };
        fact(&mut results, format!("{} {noun}", summary.files), dim);
    }
    if summary.elapsed_ms > 0 {
        fact(
            &mut results,
            elapsed(summary.elapsed_ms),
            Style::default().fg(theme.faint),
        );
    }
    // Reserve the outcome and duration before fitting optional category
    // counts. A small terminal should never lose a failure to a long list.
    let reserved = spans_width(&results);
    let mut category = |count: usize, one: &str, many: &str| {
        if count == 0 {
            return;
        }
        let noun = if count == 1 { one } else { many };
        let text = format!("{count} {noun}");
        if spans_width(&spans) + separator.width() + text.width() + reserved <= width {
            fact(&mut spans, text, dim);
        }
    };
    category(summary.reads, "read", "reads");
    category(summary.searches, "search", "searches");
    if summary.fetches != summary.total
        && summary.commands != summary.total
        && summary.edits != summary.total
        && summary.running == 0
    {
        category(summary.fetches, "fetch", "fetches");
        category(summary.commands, "command", "commands");
        category(summary.edits, "edit", "edits");
        category(summary.delegates, "delegate", "delegates");
        category(summary.other, "other", "other");
    }
    spans.extend(results);
    let hint = if folded { "Expand" } else { "Collapse" };
    let room = width.saturating_sub(spans_width(&spans));
    if room >= hint.len() + 3 {
        spans.push(Span::raw(" ".repeat(room - hint.len() - 1)));
        spans.push(Span::styled(
            hint,
            theme.key_style().add_modifier(Modifier::UNDERLINED),
        ));
    }
    out.push(Line::from(clip_spans(spans, width)));
    // An opened group already renders each live card in launch order.
    // A folded group gives the active command its own row, including the
    // real process tail even when the command itself is a hidden member.
    if let Some(card) = summary.current.filter(|_| folded) {
        let parallel = if summary.parallel > 0 && width >= indent + 28 {
            format!("  +{} parallel", summary.parallel)
        } else {
            String::new()
        };
        let row = out.len();
        render(
            card,
            theme,
            width.saturating_sub(parallel.width()),
            false,
            true,
            indent + 2,
            out,
        );
        if !parallel.is_empty() {
            out[row].spans.push(Span::styled(parallel, dim));
        }
    }
}

fn group_title(summary: &GroupSummary<'_>) -> String {
    let verb = |active: &'static str, failed: &'static str, complete: &'static str| {
        if summary.running > 0 {
            active
        } else if summary.failed > 0 {
            failed
        } else {
            complete
        }
    };
    if summary.fetches == summary.total {
        return format!(
            "{} {} URLs",
            verb("Fetching", "Fetch", "Fetched"),
            summary.total
        );
    }
    if summary.commands == summary.total {
        return format!(
            "{} {} commands",
            verb("Running", "Run", "Ran"),
            summary.total
        );
    }
    if summary.edits == summary.total {
        if summary.files > 0 {
            let noun = if summary.files == 1 { "file" } else { "files" };
            return format!(
                "{} {} {noun}",
                verb("Editing", "Edit", "Edited"),
                summary.files
            );
        }
        return format!(
            "{} {} edit calls",
            verb("Editing", "Edit", "Edited"),
            summary.total
        );
    }
    if summary.commands + summary.edits + summary.delegates + summary.other == 0 {
        return verb("Exploring", "Explore", "Explored").into();
    }
    format!("{} tool calls", summary.total)
}

fn failure_mark(outcome: ToolOutcome, theme: Theme) -> (&'static str, ratatui::style::Color) {
    match outcome {
        ToolOutcome::Denied => (theme.glyphs.warn_tri, theme.warn),
        ToolOutcome::Cancelled => (theme.glyphs.err, theme.warn),
        ToolOutcome::NotStarted => (theme.glyphs.open_circle, theme.dim),
        _ => (theme.glyphs.err, theme.err),
    }
}

/// One actionable row for a failure inside a folded group: tool, its subject,
/// the terminal state (failed / denied / cancelled / not started) and where the
/// full result opens.
pub(super) fn render_group_failure(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let outcome = ToolOutcome::of(card);
    let (mark, color) = failure_mark(outcome, theme);
    let state = outcome.label();
    let name = sanitize_terminal(label(&card.name));
    let summary = sanitize_terminal(&card.summary);
    let lead = indent + 4 + name.width();
    let detail = if width >= lead + 12 + state.len() + 10 {
        "  Details "
    } else {
        ""
    };
    let room = width.saturating_sub(lead + 3 + state.len() + detail.len());
    let mut spans = vec![
        Span::raw(" ".repeat(indent + 2)),
        Span::styled(
            format!("{mark} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            name,
            Style::default().fg(theme.tool).add_modifier(Modifier::BOLD),
        ),
    ];
    if room > 0 && !summary.trim().is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            excerpt(&summary, room, theme.glyphs.ellipsis),
            theme.body(),
        ));
    }
    let pad = width.saturating_sub(spans_width(&spans) + state.len() + detail.len());
    spans.push(Span::raw(" ".repeat(pad.max(1))));
    spans.push(Span::styled(state, Style::default().fg(color)));
    if !detail.is_empty() {
        spans.push(Span::styled(detail, theme.key_style()));
    }
    out.push(Line::from(clip_spans(spans, width)));
}

fn elapsed(ms: u64) -> String {
    if ms >= 1000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

fn describe_output(card: &ToolCard) -> (Option<String>, bool) {
    if card.state != ToolState::Ok || card.output.trim().is_empty() {
        return (None, true);
    }
    let first = card.output.lines().next().unwrap_or_default();
    let (singular, plural) = match card.name.as_str() {
        "read_file" if first == "(empty file)" => return (Some("empty file".into()), false),
        "list_dir" if first.starts_with("(empty directory:") => {
            return (Some("empty directory".into()), false);
        }
        "glob" if first.starts_with("no files match") => return (Some("no files".into()), false),
        "search_files" if first.starts_with("no matches for") => {
            return (Some("no matches".into()), false);
        }
        "write_file" | "apply_patch" if first.starts_with("staged ") => {
            return (Some("staged for review".into()), false);
        }
        "fetch_url" if first.starts_with("Attachment · ") => return (Some(first.into()), false),
        "read_file" | "fetch_url" => ("line", "lines"),
        "list_dir" => ("entry", "entries"),
        "glob" => ("path", "paths"),
        "search_files" => ("match", "matches"),
        "todo_write" => return (None, false),
        _ => return (None, true),
    };
    let count = card
        .output
        .lines()
        .filter(|line| !line.starts_with("...["))
        .count();
    (
        Some(format!(
            "{count} {}",
            if count == 1 { singular } else { plural }
        )),
        card.name == "fetch_url",
    )
}

fn command_parts(output: &str) -> Option<(&str, &str, &str)> {
    let (code, body) = output
        .strip_prefix("exit code: ")?
        .split_once("\n--- stdout ---\n")?;
    let body = body
        .rsplit_once("\n--- end (")
        .filter(|(_, end)| {
            end.strip_suffix(" ms) ---")
                .is_some_and(|ms| ms.bytes().all(|b| b.is_ascii_digit()))
        })
        .map_or(body, |(body, _)| body);
    let (stdout, stderr) = body.split_once("\n--- stderr ---\n").unwrap_or((body, ""));
    Some((code, stdout.trim_matches('\n'), stderr.trim_matches('\n')))
}

fn render_rows<'a>(
    rows: impl Iterator<Item = &'a str>,
    diff: bool,
    theme: Theme,
    (width, indent): (usize, usize),
    limit: usize,
    out: &mut Vec<Line<'static>>,
) {
    let prefix = format!("{}  {} ", " ".repeat(indent), theme.glyphs.vbar);
    let available = width.saturating_sub(prefix.width());
    let rail = Style::default().fg(theme.border);
    let start = out.len();
    let mut count = 0;
    for line in rows {
        if count < limit {
            let style = if diff {
                theme.diff_row_style(line)
            } else {
                Style::default().fg(theme.dim)
            };
            out.push(Line::from(vec![
                Span::styled(prefix.clone(), rail),
                Span::styled(
                    excerpt(&sanitize_terminal(line), available, theme.glyphs.ellipsis),
                    style,
                ),
            ]));
        }
        count += 1;
    }
    if count > limit {
        out.truncate(start + limit - 1);
        let more = count - limit + 1;
        out.push(Line::from(vec![
            Span::styled(prefix, rail),
            Span::styled(
                excerpt(
                    &format!("{} {more} more lines", theme.glyphs.ellipsis),
                    available,
                    theme.glyphs.ellipsis,
                ),
                Style::default().fg(theme.faint),
            ),
        ]));
    }
}

fn excerpt(text: &str, width: usize, ellipsis: &str) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mark = if width >= ellipsis.width() {
        ellipsis
    } else {
        ""
    };
    let budget = width - mark.width();
    let mut columns = 0;
    let mut text: String = text
        .chars()
        .take_while(|ch| {
            columns += ch.width().unwrap_or(0);
            columns <= budget
        })
        .collect();
    text.push_str(mark);
    text
}
