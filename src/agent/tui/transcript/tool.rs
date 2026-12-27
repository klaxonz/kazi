use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::theme::{sanitize_terminal, Theme};
use super::super::ui;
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
    let shell = card.name == "run_command"
        && !card.queued_command()
        && (card.live_tail.is_some() || !compact || details)
        && width >= 30;
    let top = out.len();
    let cap = shell && width >= 72 && !card.expanded;
    if cap {
        out.push(Line::default());
    }
    render_body(
        card,
        theme,
        width,
        details,
        compact,
        if shell { 2 } else { indent },
        out,
    );
    if shell {
        if cap {
            out.push(Line::default());
        }
        let bg = if ToolOutcome::of(card).is_failure() {
            theme.color(ui::Role::WarnBg)
        } else {
            theme.panel_bg
        };
        for line in &mut out[top..] {
            line.style = line.style.bg(bg);
        }
    }
}

fn render_body(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    details: bool,
    compact: bool,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let (summary, preview) = describe_output(card);
    let command = command_output(card);
    out.push(tool_heading(
        card,
        theme,
        width,
        compact && !details,
        indent,
        summary,
        command.map(|(code, _, _)| code),
    ));
    let running = card.state == ToolState::Running;
    let failed = card.state == ToolState::Error;
    if running {
        let mut rows = live_rows(card, details).enumerate().collect::<Vec<_>>();
        if !rows.is_empty() {
            let prefix = " ".repeat(indent + 2);
            let available = width.saturating_sub(prefix.width());
            let rail = Span::styled(prefix, Style::default().fg(theme.border));
            while let Some((age, text)) = rows.pop() {
                let style = if age == 0 {
                    theme.body()
                } else {
                    Style::default().fg(theme.dim)
                };
                out.push(Line::from(vec![
                    rail.clone(),
                    Span::styled(excerpt(&text, available, theme.glyphs.ellipsis), style),
                ]));
            }
        }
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
    } else if failed && card.name == "run_command" {
        if let Some((_, stdout, stderr)) = command {
            render_command_error(stdout, stderr, theme, (width, indent), out);
        } else if let Some(message) = command_diagnostic(card.output.trim()) {
            render_command_error("", &message, theme, (width, indent), out);
        }
    } else if let Some((_, stdout, stderr)) = command {
        render_rows(
            stdout.lines().chain(stderr.lines()),
            false,
            theme,
            (width, indent),
            limit,
            out,
        );
    } else if details || preview {
        if failed
            && !details
            && (ToolOutcome::of(card) == ToolOutcome::Denied
                || matches!(card.output.trim(), "cancelled" | "not started"))
        {
            return;
        }
        let output = card.output.trim_matches('\n');
        let excerpt = if card.name == "fetch_url" && !details && !failed {
            if card.preview.trim().is_empty() {
                output.lines().next().unwrap_or_default()
            } else {
                card.preview.as_str()
            }
        } else {
            output
        };
        render_rows(excerpt.lines(), false, theme, (width, indent), limit, out);
    }
}

/// Keep instructions intended for the model out of the conversation.
fn command_diagnostic(message: &str) -> Option<std::borrow::Cow<'_, str>> {
    match message {
        crate::tools::shell::COMMAND_DENIED
        | "the user declined to run this command"
        | "rejected by the user"
        | "cancelled"
        | "not started"
        | "(interrupted before the tool finished)" => None,
        _ => {
            let reason = message
                .strip_prefix("the user declined to run this command. Their reason: ")
                .and_then(|rest| rest.strip_suffix("\nFix the command along those lines and retry a corrected version if it still serves the task."));
            Some(match reason {
                Some(reason) => format!("Reason  {reason}").into(),
                None => message.into(),
            })
        }
    }
}

/// Test runners often write the actual assertion to stdout and warnings to
/// stderr. Keep both tails visible and use the same row budget for either
/// stream alone. Full output stays intact in the expandable result.
fn render_command_error(
    stdout: &str,
    stderr: &str,
    theme: Theme,
    area: (usize, usize),
    out: &mut Vec<Line<'static>>,
) {
    const LIMIT: usize = 6;
    let errors = stderr.lines().count();
    let logs = stdout.lines().count();
    let count = errors + logs;
    if count <= LIMIT {
        render_rows(
            stderr.lines().chain(stdout.lines()),
            false,
            theme,
            area,
            LIMIT,
            out,
        );
        return;
    }
    let available = LIMIT - 1;
    let error_tail = errors.min(available - logs.min(2));
    let log_tail = available - error_tail;
    let skipped = format!(
        "{} {} lines omitted",
        theme.glyphs.ellipsis,
        count - available
    );
    let rows = std::iter::once(skipped.as_str())
        .chain(stderr.lines().skip(errors - error_tail))
        .chain(stdout.lines().skip(logs - log_tail));
    render_rows(rows, false, theme, area, LIMIT, out);
}

fn command_output(card: &ToolCard) -> Option<(&str, &str, &str)> {
    (card.name == "run_command")
        .then(|| command_parts(&card.output))
        .flatten()
}

/// The row has one affordance. Clicking anywhere on a closed result reveals
/// its output. Outcome and elapsed time follow the subject at any width.
fn tool_heading(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    compact: bool,
    indent: usize,
    summary: Option<String>,
    exit_code: Option<&str>,
) -> Line<'static> {
    let outcome = ToolOutcome::of(card);
    let failed = outcome.is_failure();
    let running = outcome == ToolOutcome::Running;
    let pending = card.queued_command();
    let color = match outcome {
        ToolOutcome::Running if pending => theme.dim,
        ToolOutcome::Running => theme.accent,
        ToolOutcome::Failed => theme.err,
        ToolOutcome::Cancelled | ToolOutcome::Denied => theme.warn,
        ToolOutcome::Done => theme.ok,
        _ => theme.dim,
    };
    let mark = if pending {
        if theme.glyphs.prompt == ">" {
            "-"
        } else {
            "·"
        }
    } else if card.name == "run_command" && !failed && !card.expanded {
        "$"
    } else if running {
        theme.glyphs.play
    } else if card.expanded {
        disclosure(false, theme)
    } else if failed {
        theme.glyphs.err
    } else {
        theme.glyphs.ok
    };
    let dim = Style::default().fg(theme.dim);
    let mut facts = Vec::new();
    if let Some(diff) = card.diff.as_ref().filter(|_| !failed) {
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
    } else if let Some(code) = exit_code.filter(|code| *code != "0") {
        facts.push(Span::styled(
            format!("  exit {}", sanitize_terminal(code)),
            Style::default().fg(theme.err),
        ));
    } else if failed {
        facts.push(Span::styled(
            format!("  {}", outcome.label()),
            Style::default().fg(color),
        ));
    } else if let Some(summary) = summary {
        facts.push(Span::styled(format!("  {summary}"), dim));
    }
    let mut duration = (card.elapsed_ms > 0 && (!running || card.elapsed_ms >= 1000)).then(|| {
        if running {
            let seconds = card.elapsed_ms / 1000;
            if seconds < 60 {
                format!("{seconds}s")
            } else {
                format!("{}m {:02}s", seconds / 60, seconds % 60)
            }
        } else {
            elapsed(card.elapsed_ms)
        }
    });

    let mut head = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("{mark} "), Style::default().fg(color)),
        Span::styled(
            sanitize_terminal(match (card.name.as_str(), outcome) {
                ("run_command", ToolOutcome::Running) if pending => "Queued",
                ("run_command", ToolOutcome::Running) => "Running",
                ("run_command", ToolOutcome::Done) => "Ran",
                ("run_command", _) => "Command",
                _ => label(&card.name),
            }),
            if running && !pending {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                dim.add_modifier(Modifier::BOLD)
            },
        ),
    ];
    if width >= 72 && card.name != "run_command" {
        let padding = 8usize.saturating_sub(head.last().map_or(0, Span::width));
        if padding > 0 {
            head.push(Span::raw(" ".repeat(padding)));
        }
    }
    let head_width = spans_width(&head);
    let args_width = width.saturating_sub(head_width + 1);
    let facts_width = spans_width(&facts);
    // Keep an exit code or change count visible beside long commands and paths.
    let keep_facts = facts_width <= args_width.saturating_sub(if failed { 1 } else { 12 });
    let visible_facts = if keep_facts { facts_width } else { 0 };
    let duration_width = duration.as_ref().map_or(0, |text| text.width() + 2);
    let min_subject = if running { 3 } else { 8 };
    if duration_width > args_width.saturating_sub(visible_facts + min_subject) {
        duration = None;
    }
    let duration_width = duration.as_ref().map_or(0, |text| text.width() + 2);
    let content_width = args_width
        .saturating_sub(visible_facts)
        .saturating_sub(duration_width);
    let scan_preview = compact
        && !card.expanded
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
                head.push(Span::styled(
                    if theme.glyphs.prompt == ">" {
                        " - "
                    } else {
                        " · "
                    },
                    dim,
                ));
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
    if width >= 48 && (duration.is_some() || (keep_facts && !facts.is_empty())) {
        let pad = width.saturating_sub(spans_width(&head) + visible_facts + duration_width + 1);
        if pad > 0 {
            head.push(Span::raw(" ".repeat(pad)));
        }
    }
    if keep_facts || card.summary.is_empty() {
        head.extend(facts);
    }
    if let Some(duration) = duration {
        let ink = if running { theme.accent } else { theme.faint };
        head.push(Span::styled(
            format!("  {duration}"),
            Style::default().fg(ink),
        ));
    }
    Line::from(clip_spans(head, width))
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

/// Carriage returns redraw one line of a progress meter. Count only its
/// latest visible update, even if the process appends a reset sequence.
pub(super) fn live_rows(card: &ToolCard, details: bool) -> impl Iterator<Item = String> + '_ {
    card.live_tail
        .as_deref()
        .unwrap_or_default()
        .lines()
        .rev()
        .filter_map(|line| {
            line.rsplit('\r')
                .map(sanitize_terminal)
                .find(|text| !text.trim().is_empty())
        })
        .take(if details { 8 } else { 3 })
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
    details: bool,
    out: &mut Vec<Line<'static>>,
) -> Option<super::receipt::RowActions> {
    let mark = disclosure(folded, theme);
    let dim = Style::default().fg(theme.dim);
    // Sum-of-call durations overstate elapsed time for parallel operations.
    // Leave timings on the individual calls when the group is opened.
    let active = summary.current.is_some();
    // Prefer an explicit failure or stop count over a longer title.
    let reserve = |n: usize, label: &str| {
        if n == 0 {
            0
        } else {
            n.ilog10() as usize + 4 + label.len()
        }
    };
    let title_width = width.saturating_sub(
        indent + 2 + reserve(summary.failed, "failed") + reserve(summary.stopped, "stopped"),
    );
    let mut activity = completed_exploration(summary);
    let title = if active {
        None
    } else {
        activity.take().filter(|text| text.width() <= title_width)
    };
    let describes_success = active || title.is_some();
    // Completed lookups are context for the answer. Keep stronger contrast
    // for work in progress, failures, edits and the opened group header.
    let lookup = summary.reads + summary.listings + summary.searches + summary.fetches;
    let (arrow, heading) = if folded && summary.done == summary.total && lookup == summary.total {
        (dim, dim)
    } else {
        (theme.key_style(), theme.body().add_modifier(Modifier::BOLD))
    };
    let mut spans = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(format!("{mark} "), arrow),
        Span::styled(
            title.unwrap_or_else(|| group_title(summary, title_width)),
            heading,
        ),
    ];
    // Keep related outcomes together. Avoid restating a success count that
    // the verb and subject already convey, e.g. "Ran 3 commands".
    let mut room = width.saturating_sub(spans_width(&spans));
    let mut reserve = |count: usize, label: &str, style| {
        let text = format!("{count} {label}");
        if count == 0 || text.width() + 2 > room {
            return None;
        }
        room -= text.width() + 2;
        Some(Span::styled(text, style))
    };
    let failed = reserve(summary.failed, "failed", Style::default().fg(theme.err));
    let stopped = reserve(summary.stopped, "stopped", Style::default().fg(theme.warn));
    let done = (!describes_success && summary.done != summary.total)
        .then(|| reserve(summary.done, "succeeded", dim))
        .flatten();
    let queued = summary
        .current
        .filter(|card| !card.queued_command())
        .and_then(|_| reserve(summary.queued_commands, "queued", dim));
    let mut first = true;
    for fact in [done, failed, stopped, queued].into_iter().flatten() {
        spans.push(Span::styled(if first { "  " } else { ", " }, dim));
        spans.push(fact);
        first = false;
    }
    if let Some(text) = activity.filter(|text| text.width() + 2 <= room) {
        spans.push(Span::styled(format!("  {text}"), dim));
        room -= text.width() + 2;
    }
    if summary.files > 0 && !(summary.edits == summary.total && summary.done == summary.total) {
        let noun = if summary.files == 1 { "file" } else { "files" };
        let mut files = format!("{} {noun}", summary.files);
        if files.width() + " changed".len() + 2 <= room {
            files.push_str(" changed");
        }
        if files.width() + 2 <= room {
            spans.push(Span::styled(format!("  {files}"), dim));
        }
    }
    out.push(Line::from(clip_spans(spans, width)));
    // Keep the latest change visible while the next command runs. A compact
    // summary stays on screen for grouped calls, including failed/queued counts.
    let mut action = None;
    if let Some(card) = summary.current.filter(|_| folded) {
        if width >= 72 && card.live_tail.is_some() {
            if let Some((index, edit)) = summary.last_edit {
                for successful in [summary.last_read, summary.last_search, Some(edit)]
                    .into_iter()
                    .flatten()
                {
                    let (facts, _) = describe_output(successful);
                    out.push(tool_heading(
                        successful, theme, width, true, indent, facts, None,
                    ));
                }
                if width >= 88 {
                    let preview = ui::patch::excerpt(
                        edit.diff.as_deref().unwrap_or_default(),
                        theme,
                        width,
                        4,
                    );
                    if !preview.is_empty() {
                        let link = format!("View patch  {}", theme.glyphs.open);
                        let path = sanitize_terminal(&edit.summary).replace('\n', " ");
                        let path = ui::fit(
                            &path,
                            width.saturating_sub(link.width() + 2),
                            theme.glyphs.ellipsis,
                        );
                        let x = width - link.width();
                        action = Some(super::receipt::RowActions {
                            row: out.len() + 1,
                            hits: vec![(
                                x as u16,
                                link.width() as u16,
                                super::super::composer::ComposerAction::Result(index),
                            )],
                        });
                        out.push(Line::default());
                        let pad = " ".repeat(x.saturating_sub(path.width()));
                        out.push(Line::from(vec![
                            Span::styled(path, theme.body()),
                            Span::raw(pad),
                            Span::styled(link, theme.key_style()),
                        ]));
                        out.extend(preview);
                    }
                }
                out.push(Line::default());
            }
        }
        render(card, theme, width, details, true, indent + 2, out);
    }
    action
}

fn is_exploration(summary: &GroupSummary<'_>) -> bool {
    summary.commands + summary.edits + summary.delegates + summary.fetches + summary.other == 0
}

/// A completed read or search can stand on its own while the next call
/// runs below it. Keep the full accounting for mixed groups with errors.
fn completed_exploration(summary: &GroupSummary<'_>) -> Option<String> {
    if summary.done == 0
        || summary.done != summary.reads + summary.listings + summary.searches
        || (!is_exploration(summary)
            && (summary.current.is_none() || summary.failed + summary.stopped > 0))
    {
        return None;
    }
    let count = |number, singular, plural| {
        let noun = if number == 1 { singular } else { plural };
        format!("{number} {noun}")
    };
    let mut title = String::new();
    if summary.reads > 0 {
        title = match summary.files_read {
            Some(n) => format!("Read {}", count(n, "file", "files")),
            None => count(summary.reads, "file read", "file reads"),
        };
    }
    if summary.listings > 0 {
        if !title.is_empty() {
            title.push_str(", ");
        }
        title.push_str(&count(
            summary.listings,
            "directory listing",
            "directory listings",
        ));
    }
    if summary.searches > 0 {
        title.push_str(if title.is_empty() { "Ran " } else { ", ran " });
        title.push_str(&count(summary.searches, "search", "searches"));
    }
    Some(title)
}

fn group_title(summary: &GroupSummary<'_>, width: usize) -> String {
    if summary.current.is_some() || summary.failed + summary.stopped > 0 {
        let subject = if summary.commands == summary.total {
            "commands"
        } else if summary.fetches == summary.total {
            "requests"
        } else if summary.edits == summary.total {
            "edits"
        } else {
            "tool calls"
        };
        let finished = summary.done + summary.failed + summary.stopped;
        if finished > 0 && finished < summary.total {
            let mut title = format!("{finished}/{}", summary.total);
            if title.len() + subject.len() + "  finished".len() <= width {
                title.push(' ');
                title.push_str(subject);
            }
            if title.len() + " finished".len() <= width {
                title.push_str(" finished");
            }
            return title;
        }
        return format!("{} {subject}", summary.total);
    }
    if summary.fetches == summary.total {
        return format!("Fetched {} URLs", summary.total);
    }
    if summary.commands == summary.total {
        return format!("Ran {} commands", summary.total);
    }
    if summary.edits == summary.total {
        if summary.files > 0 {
            let noun = if summary.files == 1 { "file" } else { "files" };
            return format!("Edited {} {noun}", summary.files);
        }
        return format!("{} edits", summary.total);
    }
    format!("{} tool calls", summary.total)
}

/// A folded group keeps one clickable heading for each unsuccessful call.
pub(super) fn render_group_failure(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    out.push(tool_heading(
        card,
        theme,
        width,
        true,
        indent + 2,
        None,
        command_output(card).map(|(code, _, _)| code),
    ));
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
