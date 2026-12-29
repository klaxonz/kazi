//! A foreground command owns one place in the conversation throughout its
//! lifetime. Keep the same title, output order and tail budget on completion.
use super::super::diagnostic;
use std::collections::VecDeque;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{
    clip_spans, elapsed, excerpt, progress, sanitize_terminal, spans_width, Theme, ToolCard,
    ToolOutcome, ToolState,
};
use crate::agent::tui::{composer::ComposerAction, transcript::receipt::RowActions};

pub(in crate::agent::tui::transcript) fn has_panel(card: &ToolCard) -> bool {
    card.name == "run_command"
        && !card.queued_command()
        && !card
            .command_record
            .as_ref()
            .is_some_and(|r| r.background || (r.code.is_some() && card.output.trim().is_empty()))
        && matches!(
            ToolOutcome::of(card),
            ToolOutcome::Running | ToolOutcome::Done | ToolOutcome::Failed
        )
}

pub(super) fn command_parts(card: &ToolCard) -> Option<(String, &str, &str)> {
    if let Some(r) = &card.command_record {
        return Some((r.code?.to_string(), &r.stdout, &r.stderr));
    }
    legacy_parts(&card.output).map(|(code, stdout, stderr)| (code.to_owned(), stdout, stderr))
}

/// Pre-record sessions only. Decode the engine envelope at its boundaries;
/// an arbitrary line in a stream must never be treated as an audit entry.
pub(in crate::agent::tui) fn legacy_parts(output: &str) -> Option<(&str, &str, &str)> {
    let (code, body) = output
        .strip_prefix("exit code: ")?
        .split_once("\n--- stdout ---\n")?;
    let body = body
        .rsplit_once("\n--- end (")
        .filter(|(_, end)| {
            let Some((ms, rest)) = end.split_once(" ms) ---") else {
                return false;
            };
            !ms.is_empty()
                && ms.bytes().all(|b| b.is_ascii_digit())
                && (rest.is_empty()
                    || rest.starts_with("\nShell · ")
                    || rest.starts_with("\nAuto-approved · "))
        })
        .map_or(body, |(body, _)| body);
    let (stdout, stderr) = body.split_once("\n--- stderr ---\n").unwrap_or((body, ""));
    Some((code, stdout, stderr))
}

/// Treat a CR progress meter as one row, including a trailing colour reset.
/// Keep only the tail; never retain another copy of the full command log.
fn tail(text: &str, limit: usize) -> (VecDeque<String>, usize) {
    let mut rows = VecDeque::with_capacity(limit);
    let mut count = 0;
    for line in text.lines() {
        let Some(visible) = line
            .rsplit('\r')
            .map(sanitize_terminal)
            .find(|s| !s.trim().is_empty())
        else {
            continue;
        };
        count += 1;
        if rows.len() == limit {
            rows.pop_front();
        }
        rows.push_back(visible);
    }
    (rows, count)
}

/// Divide a physical row budget between both streams. A short diagnosis can
/// wrap once on a narrow console. Expanded output can use all available rows
/// without letting a single huge line displace the other stream.
fn preview<'a>(
    logs: &'a VecDeque<String>,
    errors: &'a VecDeque<String>,
    card: &ToolCard,
    limit: usize,
    width: usize,
) -> (VecDeque<(&'a str, bool)>, usize) {
    let mut rows = VecDeque::with_capacity(limit);
    let mut shown = 0;
    for (stream, diagnostic) in [(errors, true), (logs, false)] {
        let reserved = if diagnostic { logs.len().min(2) } else { 0 };
        for line in stream.iter().rev() {
            let room = limit - reserved - rows.len();
            if room == 0 {
                break;
            }
            let wrap = if card.expanded {
                room
            } else if card.state == ToolState::Error && rows.is_empty() {
                room.min(2)
            } else {
                1
            };
            shown += 1;
            if wrap > 1 && line.width() > width {
                let parts = crate::agent::tui::split_rows(line, width.max(1), true)
                    .take(wrap + 1)
                    .collect::<Vec<_>>();
                if parts.len() <= wrap {
                    for part in parts.into_iter().rev() {
                        rows.push_front((part, diagnostic));
                    }
                    continue;
                }
            }
            rows.push_front((line.as_str(), diagnostic));
        }
    }
    (rows, shown)
}

fn clock(card: &ToolCard, details: bool) -> String {
    if card.state == ToolState::Running {
        let seconds = card.elapsed_ms / 1000;
        match seconds {
            0 => String::new(),
            1..60 => format!("{seconds}s"),
            _ => format!("{}m {:02}s", seconds / 60, seconds % 60),
        }
    } else if card.elapsed_ms >= 1000
        || ((details || card.state == ToolState::Error) && card.elapsed_ms > 0)
    {
        elapsed(card.elapsed_ms)
    } else {
        String::new()
    }
}

pub(in crate::agent::tui::transcript) fn render(
    card: &ToolCard,
    index: usize,
    theme: Theme,
    width: usize,
    indent: usize,
    details: bool,
    out: &mut Vec<Line<'static>>,
) -> Vec<RowActions> {
    let mut actions = Vec::new();
    let failed = card.state == ToolState::Error;
    let (code, stdout, stderr) = if let Some((out, err)) = &card.live_tail {
        (String::new(), out.as_str(), err.as_str())
    } else {
        command_parts(card).unwrap_or_else(|| (String::new(), &card.output, ""))
    };
    let dim = Style::default().fg(theme.dim);
    let edge = Style::default().fg(theme.border);
    let h = theme.glyphs.hbar;
    let v = theme.glyphs.vbar;
    let left = " ".repeat(indent);
    // Mirror the left inset so the right edge stays clear of the scroll rail.
    let width = width.saturating_sub(indent);
    let panel = width.saturating_sub(indent);
    let title = sanitize_terminal(&card.summary).replace('\n', " ");
    let name = if title.is_empty() {
        "Command"
    } else {
        title.as_str()
    };
    let mark = match card.state {
        ToolState::Queued => Span::styled(theme.glyphs.open_circle, Style::default().fg(theme.dim)),
        ToolState::Running => progress(theme),
        ToolState::Error => Span::styled(theme.glyphs.err, Style::default().fg(theme.err)),
        ToolState::Ok => Span::styled(theme.glyphs.ok, Style::default().fg(theme.ok)),
    };
    let mut head = vec![
        Span::styled(format!("{left}{}{h} ", theme.glyphs.rail_top), edge),
        mark,
        Span::raw(" "),
    ];
    let room = panel.saturating_sub(8);
    let mut facts = Vec::new();
    if !code.is_empty() && code != "0" {
        facts.push(Span::styled(
            format!(" exit {} ", sanitize_terminal(&code)),
            Style::default().fg(theme.err),
        ));
    } else if card.command_record.is_some() && code == "0" {
        facts.push(Span::styled(" exit 0 ", dim));
    } else if failed {
        facts.push(Span::styled(" failed ", Style::default().fg(theme.err)));
    }
    let time = clock(card, details);
    if !time.is_empty() && room >= spans_width(&facts) + time.width() + 10 {
        let sep = if facts.is_empty() {
            " "
        } else {
            theme.glyph("· ", "| ")
        };
        facts.push(Span::styled(format!("{sep}{time} "), dim));
    }
    let visible = super::subject(card, name, room.saturating_sub(spans_width(&facts)), theme);
    head.push(Span::styled(
        visible.clone(),
        theme.body().add_modifier(Modifier::BOLD),
    ));
    head.push(Span::raw(" "));
    let fill = width.saturating_sub(spans_width(&head) + spans_width(&facts) + 2);
    head.push(Span::styled(h.repeat(fill), edge));
    head.extend(facts);
    head.push(Span::styled(format!("{h}{}", theme.glyph("╮", "+")), edge));
    out.push(Line::from(clip_spans(head, width)));

    if details || card.expanded {
        let actual = card
            .arguments
            .get("command")
            .and_then(|s| s.as_str())
            .unwrap_or(name);
        if !visible.contains(actual) {
            let prefix = vec![Span::styled(format!("{left}{v} "), edge)];
            out.extend(crate::agent::tui::transcript::wrap_plain(
                actual,
                theme.body(),
                width.saturating_sub(2),
                prefix.clone(),
                prefix,
            ));
        }
    }
    let limit = if card.expanded {
        10
    } else if details && card.command_record.is_none() {
        8
    } else {
        5
    };
    let inside = panel.saturating_sub(4);
    let (rows, omitted) = if failed && card.command_record.is_some() {
        diagnostic::excerpt(stdout, stderr, limit, inside)
    } else {
        let (logs, n_logs) = tail(stdout, limit);
        let (errors, n_errors) = tail(stderr, limit);
        let (rows, shown) = preview(&logs, &errors, card, limit, inside);
        (
            rows.into_iter()
                .map(|(text, stderr)| diagnostic::Row {
                    text: text.to_owned(),
                    stderr,
                    diagnostic: false,
                })
                .collect(),
            n_logs + n_errors - shown,
        )
    };
    let n_rows = rows.len();
    for (i, row) in rows.into_iter().enumerate() {
        let text = excerpt(&row.text, inside, theme.glyphs.ellipsis);
        let ink = if row.diagnostic {
            actions.push(RowActions {
                row: out.len(),
                hits: vec![(
                    (indent + 2) as u16,
                    text.width() as u16,
                    ComposerAction::Result(index),
                )],
            });
            Style::default()
                .fg(theme.err)
                .add_modifier(Modifier::UNDERLINED)
        } else if row.stderr {
            Style::default().fg(if failed { theme.err } else { theme.warn })
        } else if i + 1 == n_rows || failed || card.expanded {
            theme.body()
        } else {
            dim
        };
        let pad = inside.saturating_sub(text.width());
        out.push(Line::from(clip_spans(
            vec![
                Span::styled(format!("{left}{v} "), edge),
                Span::styled(text, ink),
                Span::styled(format!("{} {v}", " ".repeat(pad)), edge),
            ],
            width,
        )));
    }
    let mut foot = vec![Span::styled(
        format!("{left}{}{h}", theme.glyphs.block_end),
        edge,
    )];
    if (card.expanded || (failed && card.command_record.is_some())) && card.has_result() {
        let label = excerpt(
            "Full output",
            panel.saturating_sub(6),
            theme.glyphs.ellipsis,
        );
        if !label.is_empty() {
            actions.push(RowActions {
                row: out.len(),
                hits: vec![(
                    (indent + 3) as u16,
                    label.width() as u16,
                    ComposerAction::Result(index),
                )],
            });
            foot.push(Span::raw(" "));
            foot.push(Span::styled(
                label,
                theme.key_style().add_modifier(Modifier::UNDERLINED),
            ));
            foot.push(Span::raw(" "));
        }
    }
    if omitted > 0 {
        let suffix = if omitted == 1 { "line" } else { "lines" };
        // The shell observer supplies a rolling byte buffer. It cannot
        // report an exact omitted line count before the process exits.
        let note = if card.state == ToolState::Running {
            format!(" {} ", theme.glyphs.ellipsis)
        } else {
            format!(" {} {omitted} {suffix} omitted ", theme.glyphs.ellipsis)
        };
        if spans_width(&foot) + note.width() + 2 <= width {
            foot.push(Span::styled(note, dim));
        }
    }
    foot.push(Span::styled(
        h.repeat(width.saturating_sub(spans_width(&foot) + 1)),
        edge,
    ));
    foot.push(Span::styled(theme.glyph("╯", "+"), edge));
    out.push(Line::from(clip_spans(foot, width)));
    actions
}
