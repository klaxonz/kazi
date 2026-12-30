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
        "ask_user" => "Question",
        "goal_check" => "Goal",
        "delegate" => "Agent",
        _ => name,
    }
}

pub(super) mod command;
pub(super) mod edit;
pub(super) mod search;

pub(super) fn render(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    mode: crate::config::ToolDisplay,
    branch: Option<bool>,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) {
    let outcome = ToolOutcome::of(card);
    let (summary, preview) = describe_output(card);
    let details = mode == crate::config::ToolDisplay::Detailed;
    let compact = mode == crate::config::ToolDisplay::Compact && !card.expanded;
    if !details
        && !card.expanded
        && branch.is_some()
        && card.name == "read_file"
        && outcome.is_failure()
    {
        render_group_failure(card, theme, width, indent, branch, out);
        return;
    }
    // Reserve diagnostic space before clipping long commands and paths.
    let diagnostic = compact && outcome == ToolOutcome::Failed;
    let heading_width = if diagnostic {
        width.saturating_sub((width / 3).min(40))
    } else {
        width
    };
    out.push(tool_heading(
        card,
        theme,
        (heading_width, indent),
        branch,
        details,
        summary,
    ));
    if compact {
        if diagnostic {
            append_diagnostic(out.last_mut().unwrap(), card, theme, width);
        }
        return;
    }
    if details && !card.arguments.is_null() && card.name != "run_command" {
        let args = card.arguments.to_string();
        let summary = excerpt(
            &args,
            width.saturating_sub(indent + 2),
            theme.glyphs.ellipsis,
        );
        out.push(Line::styled(
            format!("{}{}", " ".repeat(indent + 2), sanitize_terminal(&summary)),
            Style::default().fg(theme.dim),
        ));
    }
    if card.state.pending() || card.expanded {
        return;
    }
    let failed = outcome.is_failure();
    if !details && !failed && (card.change.recorded() || card.diff.is_none()) {
        return;
    }
    if let Some(diff) = &card.diff {
        if details {
            render_rows(diff.lines(), true, theme, (width, indent), 8, out);
        } else {
            let left = indent + 1;
            for mut row in ui::patch::excerpt(diff, theme, width.saturating_sub(left), 4) {
                row.spans.insert(0, Span::raw(" ".repeat(left)));
                out.push(Line::from(clip_spans(row.spans, width)));
            }
        }
    } else if card.name == "run_command" {
        if let Some(message) = command_diagnostic(card.output.trim()) {
            render_rows(message.lines(), false, theme, (width, indent), 3, out);
        }
    } else if !failed && card.name == "glob" {
        render_hits(card, theme, width, indent, if details { 8 } else { 3 }, out);
    } else if details || preview {
        if !details
            && matches!(
                outcome,
                ToolOutcome::Denied | ToolOutcome::Cancelled | ToolOutcome::NotStarted
            )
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
        let limit = if details {
            6
        } else if failed {
            4
        } else {
            3
        };
        render_rows(excerpt.lines(), false, theme, (width, indent), limit, out);
    }
}

/// A purpose may explain the action, but never replaces the actual target.
fn subject(card: &ToolCard, text: &str, room: usize, theme: Theme) -> String {
    let Some(intent) = card
        .intent
        .as_deref()
        .filter(|s| !s.is_empty() && *s != text && room >= 18)
    else {
        return excerpt(text, room, theme.glyphs.ellipsis);
    };
    let intent = sanitize_terminal(intent).replace('\n', " ");
    let purpose = excerpt(&intent, room / 3, theme.glyphs.ellipsis);
    let sep = theme.separator();
    let actual = excerpt(
        text,
        room.saturating_sub(purpose.width() + sep.width()),
        theme.glyphs.ellipsis,
    );
    format!("{purpose}{sep}{actual}")
}

fn append_diagnostic(line: &mut Line<'static>, card: &ToolCard, theme: Theme, width: usize) {
    let message = card
        .command_record
        .as_deref()
        .and_then(super::first_diagnostic)
        .or_else(|| {
            command::command_parts(card).map(|(_, out, err)| if err.is_empty() { out } else { err })
        })
        .unwrap_or(&card.output)
        .lines()
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default();
    let room = width.saturating_sub(line.width() + 2);
    if room >= 4 && !message.is_empty() {
        let text = excerpt(
            &sanitize_terminal(message.trim()),
            room,
            theme.glyphs.ellipsis,
        );
        line.push_span(Span::styled(
            format!("  {text}"),
            Style::default().fg(theme.err),
        ));
    }
}

fn twig(theme: Theme, last: bool) -> &'static str {
    if last {
        theme.glyph("└─ ", "`- ")
    } else {
        theme.glyph("├─ ", "|- ")
    }
}

fn render_hits(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    indent: usize,
    limit: usize,
    out: &mut Vec<Line<'static>>,
) {
    if card.output.starts_with("no files match") {
        return;
    }
    let mut hits = card
        .output
        .lines()
        .filter(|s| !s.is_empty() && !s.starts_with("...["))
        .take(limit)
        .peekable();
    while let Some(raw) = hits.next() {
        let prefix = format!(
            "{}{}",
            " ".repeat(indent + 2),
            twig(theme, hits.peek().is_none())
        );
        let room = width.saturating_sub(prefix.width());
        let mut spans = vec![Span::styled(prefix, Style::default().fg(theme.border))];
        let text = sanitize_terminal(raw);
        spans.push(Span::styled(
            excerpt(&text, room, theme.glyphs.ellipsis),
            Style::default().fg(theme.dim),
        ));
        out.push(Line::from(clip_spans(spans, width)));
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
            let reason = reason.or_else(|| {
                message.strip_prefix("the user declined to run this command. User constraint: ")
            });
            Some(match reason {
                Some(reason) => format!("Reason  {reason}").into(),
                None => message.into(),
            })
        }
    }
}

/// A cached title always has the progress mark in its own span. Animate
/// the viewport copy only; tool output and layout never depend on the tick.
fn progress(theme: Theme) -> Span<'static> {
    Span::styled(
        theme.spinner(0),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )
}

pub(super) fn animate(line: &mut Line<'static>, theme: Theme, tick: usize) {
    if let Some(mark) = line.spans.get_mut(1) {
        if mark.content == theme.spinner(0) && *mark == progress(theme) {
            mark.content = theme.spinner(tick).into();
        }
    }
}

fn tool_heading(
    card: &ToolCard,
    theme: Theme,
    (width, indent): (usize, usize),
    branch: Option<bool>,
    details: bool,
    summary: Option<String>,
) -> Line<'static> {
    let outcome = ToolOutcome::of(card);
    let failed = outcome.is_failure();
    let pending = card.state == ToolState::Queued || card.queued_command();
    let review = card.in_review();
    let active = outcome == ToolOutcome::Running && !pending && !review;
    let dim = Style::default().fg(theme.dim);
    let color = match outcome {
        _ if review || card.change.undone() => theme.warn,
        ToolOutcome::Running if pending => theme.dim,
        ToolOutcome::Running => theme.accent,
        ToolOutcome::Failed => theme.err,
        ToolOutcome::Cancelled | ToolOutcome::Denied => theme.warn,
        ToolOutcome::Done => theme.ok,
        _ => theme.dim,
    };
    let mut prefix = " ".repeat(indent);
    if let Some(last) = branch {
        prefix.push_str(if last {
            theme.glyph("└", "`")
        } else {
            theme.glyph("├", "|")
        });
    }
    let mut head = vec![Span::styled(prefix, Style::default().fg(theme.border))];
    if active {
        head.extend([progress(theme), Span::raw(" ")]);
    } else if failed || branch.is_none() || card.expanded {
        let mark = if pending || review || card.change.undone() {
            theme.glyphs.open_circle
        } else if failed {
            theme.glyphs.err
        } else if card.expanded {
            disclosure(false, theme)
        } else {
            theme.glyphs.ok
        };
        head.push(Span::styled(format!("{mark} "), Style::default().fg(color)));
    } else {
        head.push(Span::styled(
            format!("{} ", theme.glyphs.hbar),
            Style::default().fg(theme.border),
        ));
    }
    if card.state == ToolState::Queued && card.name != "run_command" && !review {
        head.push(Span::styled(
            if card.awaiting_approval {
                "Awaiting approval "
            } else {
                "Queued "
            },
            dim,
        ));
    }
    if branch.is_none() {
        let verb = match card.name.as_str() {
            "write_file" if card.change.created() => "Create",
            "run_command" if pending && card.awaiting_approval => "Awaiting approval",
            "run_command" if pending => "Queued",
            "run_command" => "Command",
            _ => label(&card.name),
        };
        let ink = if active { theme.accent } else { theme.dim };
        head.push(Span::styled(
            sanitize_terminal(verb),
            Style::default().fg(ink).add_modifier(Modifier::BOLD),
        ));
        if !card.summary.is_empty() {
            head.push(Span::raw(" "));
        }
    }
    let mut facts = Vec::new();
    let edit = crate::tools::is_edit_tool(&card.name) || card.diff.is_some();
    if edit {
        facts = edit::facts(card, theme, outcome);
    } else if failed {
        let code = (card.name == "run_command")
            .then(|| command::command_parts(card))
            .flatten()
            .map(|(code, _, _)| code)
            .filter(|code| !code.is_empty() && code != "0");
        let status = code.map_or_else(
            || outcome.label().to_string(),
            |code| format!("exit {}", sanitize_terminal(&code)),
        );
        facts.push(Span::styled(
            format!("  {status}"),
            Style::default().fg(color),
        ));
    } else if let Some(fact) = summary {
        if details
            || !matches!(card.name.as_str(), "read_file" | "fetch_url")
            || fact.starts_with("empty")
            || fact.starts_with("Attachment")
        {
            facts.push(Span::styled(format!("  {}", sanitize_terminal(&fact)), dim));
        }
    }
    let room = width.saturating_sub(spans_width(&head));
    if !edit && !card.summary.is_empty() && spans_width(&facts) + if failed { 1 } else { 10 } > room
    {
        facts.clear();
    }
    if card.elapsed_ms >= 1000
        || ((details || card.command_record.is_some()) && card.elapsed_ms > 0)
    {
        let time = format!("  {}", elapsed(card.elapsed_ms));
        if room >= spans_width(&facts) + time.width() + 10 {
            facts.push(Span::styled(time, Style::default().fg(theme.faint)));
        }
    }
    let content = room.saturating_sub(spans_width(&facts));
    let text = sanitize_terminal(&card.summary).replace('\n', " ");
    let show_preview = branch.is_some()
        && !details
        && !card.expanded
        && !failed
        && card.name == "fetch_url"
        && !card.preview.trim().is_empty();
    let preview = if show_preview {
        sanitize_terminal(card.preview.trim())
    } else {
        String::new()
    };
    let reserved = if show_preview && !text.is_empty() && content >= 22 {
        (preview.width().min(36) + 3).min(content / 2)
    } else {
        0
    };
    if card.name == "read_file" {
        read_target(&mut head, card, &text, content, theme);
        head.extend(facts);
        return Line::from(clip_spans(head, width));
    }
    let subject = if edit && text.width() > content {
        edit::target(&text, content, theme)
    } else if card.name == "search_files" {
        search::target(card, &text, content, theme)
    } else {
        subject(card, &text, content - reserved, theme)
    };
    let left = content.saturating_sub(subject.width());
    if !subject.is_empty() {
        head.push(Span::styled(subject, theme.body()));
    }
    if show_preview && (text.is_empty() || left > 3) {
        let sep = if text.is_empty() {
            ""
        } else {
            theme.separator()
        };
        head.push(Span::styled(sep, dim));
        head.push(Span::styled(
            excerpt(
                &preview,
                left.saturating_sub(sep.width()),
                theme.glyphs.ellipsis,
            ),
            dim,
        ));
    }
    head.extend(facts);
    Line::from(clip_spans(head, width))
}

/// Trim a directory before losing the basename and requested line range.
fn read_target(
    spans: &mut Vec<Span<'static>>,
    card: &ToolCard,
    text: &str,
    mut room: usize,
    theme: Theme,
) {
    let dim = Style::default().fg(theme.dim);
    if let Some(intent) = card
        .intent
        .as_deref()
        .filter(|s| !s.is_empty() && *s != text && room >= 18)
    {
        let purpose = excerpt(
            &sanitize_terminal(intent).replace('\n', " "),
            room / 3,
            theme.glyphs.ellipsis,
        );
        let label = format!("{purpose}{}", theme.separator());
        room = room.saturating_sub(label.width());
        spans.push(Span::styled(label, theme.body()));
    }
    let split = text.rfind(['/', '\\']).map_or(0, |n| n + 1);
    let (directory, file) = text.split_at(split);
    let available = room.saturating_sub(file.width());
    if available > 0 && !directory.is_empty() {
        let path = ui::clip_middle(directory, available, theme.glyphs.ellipsis);
        spans.push(Span::styled(path, dim));
    }
    spans.push(Span::styled(
        ui::clip_middle(file, room, theme.glyphs.ellipsis),
        theme.body().add_modifier(Modifier::BOLD),
    ));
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

/// A tree title owns the disclosure. Every child still owns its own result.
pub(super) fn render_group_head(
    summary: &GroupSummary<'_>,
    theme: Theme,
    width: usize,
    indent: usize,
    folded: bool,
    out: &mut Vec<Line<'static>>,
) {
    let count = summary.total;
    let dim = Style::default().fg(theme.dim);
    let title = if folded && summary.current.is_none() && summary.queued == 0 && summary.done > 0 {
        match summary.name {
            "read_file" => match summary.files_read {
                Some(1) => "Read 1 file".into(),
                Some(files) => format!("Read {files} files"),
                None => format!("{} file reads", summary.done),
            },
            "list_dir" => format!("Listed {} directories", summary.done),
            "fetch_url" => format!("Fetched {} URLs", summary.done),
            _ => format!("{} ({count})", label(summary.name)),
        }
    } else {
        format!("{} ({count})", label(summary.name))
    };
    let mut head = vec![Span::styled(
        format!("{}{} ", " ".repeat(indent), disclosure(folded, theme)),
        dim,
    )];
    if folded && summary.current.is_some() {
        head.extend([progress(theme), Span::raw(" ")]);
    }
    head.push(Span::styled(
        title,
        if folded {
            dim
        } else {
            dim.add_modifier(Modifier::BOLD)
        },
    ));
    let reading = summary.name == "read_file" && (summary.running > 0 || summary.queued > 0);
    if reading {
        let finished = count - summary.running - summary.queued;
        head.push(Span::styled(
            format!(
                "  {finished}/{count} done  {} running  {} queued",
                summary.running, summary.queued
            ),
            dim,
        ));
    }
    if folded {
        if !reading && summary.queued > 0 {
            head.push(Span::styled(format!("  {} queued", summary.queued), dim));
        }
        if summary.failed > 0 {
            head.push(Span::styled(
                format!("  {} failed", summary.failed),
                Style::default().fg(theme.err),
            ));
        }
        if summary.stopped > 0 {
            head.push(Span::styled(
                format!("  {} stopped", summary.stopped),
                Style::default().fg(theme.warn),
            ));
        }
        if summary.name == "read_file" && !reading {
            if summary.done == 0 || summary.files_read.is_some_and(|n| n != summary.done) {
                head.push(Span::styled(format!("  {} ok", summary.done), dim));
            }
            if summary.done != count && summary.done > 0 {
                head.push(Span::styled(format!("  {count} total"), dim));
            }
        }
        if let Some(current) = summary.current {
            let finished = summary.done + summary.failed + summary.stopped;
            if reading {
                head.push(Span::raw("  "));
            } else {
                head.push(Span::styled(format!("  {finished}/{count}  "), dim));
            }
            let left = width.saturating_sub(spans_width(&head));
            head.push(Span::styled(
                excerpt(
                    &sanitize_terminal(&current.summary),
                    left,
                    theme.glyphs.ellipsis,
                ),
                theme.body(),
            ));
        }
    }
    out.push(Line::from(clip_spans(head, width)));
}

pub(super) fn render_group_failure(
    card: &ToolCard,
    theme: Theme,
    width: usize,
    indent: usize,
    branch: Option<bool>,
    out: &mut Vec<Line<'static>>,
) {
    let reason = if card.name == "read_file" && ToolOutcome::of(card) == ToolOutcome::Failed {
        let message = card
            .output
            .lines()
            .find(|s| !s.trim().is_empty())
            .unwrap_or("")
            .trim();
        // The OS string is localized and prefixed by a potentially very long
        // absolute path. Keep the full original error in the output reader.
        if message.ends_with("(os error 2)") || (cfg!(windows) && message.ends_with("(os error 3)"))
        {
            "file not found"
        } else if message.ends_with("(tools.sandbox_root in config)")
            && message.contains("is outside the sandbox root")
        {
            "outside sandbox"
        } else if message.ends_with(if cfg!(windows) {
            "(os error 5)"
        } else {
            "(os error 13)"
        }) {
            "access denied"
        } else if message.contains("looks binary (NUL byte") {
            "binary file"
        } else {
            message
                .rsplit_once("\": ")
                .map_or(message, |(_, cause)| cause)
        }
    } else {
        ""
    };
    let reason = sanitize_terminal(reason);
    let reserved = if reason.is_empty() {
        0
    } else {
        (reason.width() + 2)
            .min(width.saturating_sub(indent + 26))
            .min(width / 2)
    };
    let mut line = tool_heading(card, theme, (width - reserved, indent), branch, false, None);
    if !reason.is_empty() {
        let room = width.saturating_sub(line.width() + 2);
        if room >= 4 {
            line.push_span(Span::styled(
                format!("  {}", excerpt(&reason, room, theme.glyphs.ellipsis)),
                Style::default().fg(theme.err),
            ));
        }
    }
    out.push(line);
}

fn elapsed(ms: u64) -> String {
    if ms >= 1000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

fn describe_output(card: &ToolCard) -> (Option<String>, bool) {
    if card.state == ToolState::Ok {
        if let Some(r) = &card.command_record {
            if r.background {
                return (
                    Some(
                        r.notice
                            .split(':')
                            .next()
                            .unwrap_or("background job")
                            .to_owned(),
                    ),
                    false,
                );
            }
            if let Some(code) = r.code {
                return (Some(format!("exit {code}")), false);
            }
        }
    }
    if card.state != ToolState::Ok || card.output.trim().is_empty() {
        return (None, true);
    }
    if card.name == "run_command" {
        if let Some((code, _, _)) = command::command_parts(card) {
            return (Some(format!("exit {code}")), false);
        }
    }
    let first = card.output.lines().next().unwrap_or_default();
    let (singular, plural) = match card.name.as_str() {
        "read_file" if first == "(empty file)" => return (Some("empty file".into()), false),
        "list_dir" if first.starts_with("(empty directory:") => {
            return (Some("empty directory".into()), false);
        }
        "glob" if first.starts_with("no files match") => return (Some("no files".into()), false),
        "fetch_url" if first.starts_with("Attachment · ") => return (Some(first.into()), false),
        "read_file" | "fetch_url" => ("line", "lines"),
        "list_dir" => ("entry", "entries"),
        "glob" => ("path", "paths"),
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
