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
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let failed = card.state == ToolState::Error;
    let (mark, color) = match card.state {
        ToolState::Running => (theme.glyphs.play, theme.accent),
        ToolState::Error => (theme.glyphs.err, theme.err),
        ToolState::Ok if card.expanded => (disclosure(false, theme), theme.accent),
        ToolState::Ok if card.has_result() => (theme.glyphs.open, theme.accent),
        ToolState::Ok => (theme.glyphs.ok, theme.dim),
    };
    let dim = Style::default().fg(theme.dim);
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
    if card.elapsed_ms >= 100 {
        facts.push(Span::styled(
            format!("  · {:.1}s", card.elapsed_ms as f64 / 1000.0),
            Style::default().fg(theme.faint),
        ));
    }

    let mut head = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("{mark} "), Style::default().fg(color)),
        Span::styled(
            sanitize_terminal(label(&card.name)),
            Style::default().fg(theme.tool).add_modifier(Modifier::BOLD),
        ),
    ];
    let head_width = spans_width(&head);
    let args_width = width.saturating_sub(head_width + 1);
    let facts_width = spans_width(&facts);
    // Keep an exit code or change count visible beside long commands and paths.
    let keep_facts = facts_width <= args_width.saturating_sub(12);
    if !card.summary.is_empty() {
        let args_width = args_width.saturating_sub(if keep_facts { facts_width } else { 0 });
        head.push(Span::raw(" "));
        head.push(Span::styled(
            excerpt(
                &sanitize_terminal(&card.summary),
                args_width,
                theme.glyphs.ellipsis,
            ),
            Style::default().fg(theme.text),
        ));
    }
    if keep_facts || card.summary.is_empty() {
        head.extend(facts);
    }
    out.push(Line::from(clip_spans(head, width)));

    if card.expanded {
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
            output.lines().next().unwrap_or_default()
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

fn disclosure(folded: bool, theme: Theme) -> &'static str {
    match (folded, theme.glyphs.prompt == ">") {
        (true, false) => "▸",
        (false, false) => "▾",
        (true, true) => ">",
        (false, true) => "v",
    }
}

/// Summary row of a run of consecutive tool calls: fold state, counts, the
/// newest running call, files touched, elapsed time and the keys that act on
/// it. Folded, this is the whole group; opened, it heads the cards.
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
    let fact = |spans: &mut Vec<Span<'static>>, text: String, style: Style| {
        spans.push(Span::styled("  · ", dim));
        spans.push(Span::styled(text, style));
    };
    let mut spans = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("{mark} "), Style::default().fg(theme.accent)),
        Span::styled(
            format!("{} tools", summary.total),
            Style::default().fg(theme.tool).add_modifier(Modifier::BOLD),
        ),
    ];
    // Counts come before the live line so a narrow terminal keeps the task
    // shape even while a call is running; the failure rows name each subtype.
    if summary.done > 0 {
        fact(
            &mut spans,
            format!("{} ok", summary.done),
            Style::default().fg(theme.ok),
        );
    }
    if summary.failed > 0 {
        fact(
            &mut spans,
            format!("{} failed", summary.failed),
            Style::default().fg(theme.err),
        );
    }
    if let Some((name, text)) = summary.current {
        let parallel = if summary.parallel > 0 {
            format!("  +{} parallel", summary.parallel)
        } else {
            String::new()
        };
        let label = sanitize_terminal(label(name));
        let room = width.saturating_sub(spans_width(&spans) + 4 + parallel.width());
        let mut current = format!("running {label}");
        if current.width() + 1 < room {
            current.push(' ');
            current.push_str(&excerpt(
                &sanitize_terminal(text),
                room - current.width(),
                theme.glyphs.ellipsis,
            ));
        }
        fact(
            &mut spans,
            excerpt(&current, room, theme.glyphs.ellipsis),
            Style::default().fg(theme.accent),
        );
        if !parallel.is_empty() {
            spans.push(Span::styled(parallel, dim));
        }
    }
    if summary.files > 0 {
        let noun = if summary.files == 1 { "file" } else { "files" };
        fact(&mut spans, format!("{} {noun}", summary.files), dim);
    }
    if summary.elapsed_ms > 0 {
        fact(
            &mut spans,
            elapsed(summary.elapsed_ms),
            Style::default().fg(theme.faint),
        );
    }
    let hint = if folded {
        "Enter expand"
    } else {
        "Enter preview  ·  e full  ·  Space fold"
    };
    if spans_width(&spans) + 4 + hint.width() <= width {
        fact(&mut spans, hint.into(), Style::default().fg(theme.faint));
    }
    out.push(Line::from(clip_spans(spans, width)));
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
    let color = if outcome == ToolOutcome::Failed {
        theme.err
    } else {
        theme.warn
    };
    let mark = if outcome == ToolOutcome::Denied {
        theme.glyphs.warn_tri
    } else {
        theme.glyphs.err
    };
    let state = outcome.label();
    let name = sanitize_terminal(label(&card.name));
    let summary = sanitize_terminal(&card.summary);
    let tail = format!("  · {state}  {} detail", theme.glyphs.open);
    let lead = indent + 2 + 2;
    let room = width
        .saturating_sub(lead + name.width() + 1 + tail.width())
        .max(4);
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
    if !summary.trim().is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            excerpt(&summary, room, theme.glyphs.ellipsis),
            Style::default().fg(theme.text),
        ));
    }
    spans.push(Span::styled(
        format!("  · {state}"),
        Style::default().fg(color),
    ));
    spans.push(Span::styled(
        format!("  {} detail", theme.glyphs.open),
        Style::default().fg(theme.accent),
    ));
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
