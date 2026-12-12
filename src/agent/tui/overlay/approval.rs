use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::theme::{sanitize_terminal, Theme};
use super::clip;

/// Cheap, honest risk hint for the approval prompt. It never blocks anything
/// (the human is the gate); it just makes the dangerous shapes impossible to
/// miss when skimming a long command.
pub fn risk_note(summary: &str) -> Option<&'static str> {
    let s = summary.to_ascii_lowercase();
    const DESTRUCTIVE: &[&str] = &[
        "rm -rf",
        "rm -fr",
        "rm -r ",
        "del /f",
        "del /s",
        "rmdir /s",
        "rd /s",
        "format ",
        "mkfs",
        "dd if=",
        "git reset --hard",
        "git clean -f",
        "git push --force",
        "git push -f",
        "shutdown",
        "taskkill /f",
        "stop-process",
        "reg delete",
        "drop database",
        "truncate table",
        "chmod -r 777",
        "chown -r",
        "> /dev/sd",
    ];
    if s.contains("| sh")
        || s.contains("| bash")
        || s.contains("| iex")
        || s.contains("| powershell")
    {
        return Some("this pipes remote content straight into a shell");
    }
    if DESTRUCTIVE.iter().any(|p| s.contains(p)) {
        return Some("this looks destructive — read the whole command before allowing it");
    }
    if s.contains("sudo ") || s.contains("runas ") {
        return Some("this asks for elevated privileges");
    }
    None
}

/// Everything the approval prompt shows. Grouping it keeps the call site
/// readable and makes the "which task am I answering" fields impossible to
/// forget when a field is added.
pub struct ApprovalView<'a> {
    pub tool: &'a str,
    pub summary: &'a str,
    /// `task` or `sub-agent`.
    pub origin: &'a str,
    /// 1-based task number.
    pub task: u64,
    /// How many prompts are waiting (1 = this is the only one).
    pub queue: usize,
    pub reason_mode: bool,
    pub reason: &'a str,
    pub scroll: usize,
    pub draft: Option<&'a str>,
}

#[derive(Clone, Copy, Default)]
pub struct ApprovalViewport {
    pub page: usize,
    pub limit: usize,
}

fn command_rows(summary: &str, width: u16) -> impl Iterator<Item = &str> {
    let width = width.max(1) as usize;
    summary.split('\n').flat_map(move |line| {
        let mut remaining = Some(line);
        std::iter::from_fn(move || {
            let line = remaining.take()?;
            let mut used = 0;
            for (i, ch) in line.char_indices() {
                used += UnicodeWidthChar::width(ch).unwrap_or(0);
                if i > 0 && used > width {
                    remaining = Some(&line[i..]);
                    return Some(&line[..i]);
                }
            }
            Some(line)
        })
    })
}

pub fn approval_height(screen: Rect, view: &ApprovalView<'_>) -> u16 {
    let chrome = 3
        + usize::from(risk_note(view.summary).is_some())
        + usize::from(view.reason_mode || view.draft.is_some())
        + usize::from(split_actions(screen.width.saturating_sub(2), view));
    (command_rows(
        &sanitize_terminal(view.summary),
        screen.width.saturating_sub(4),
    )
    .count()
        + chrome)
        .min((screen.height / 2).max(7) as usize)
        .min(screen.height.saturating_sub(1) as usize) as u16
}

fn split_actions(width: u16, view: &ApprovalView<'_>) -> bool {
    width < 56 && view.draft.is_none() && !view.reason_mode
}

/// Render the decision in the composer area with the conversation visible above it.
pub fn draw_approval(
    f: &mut Frame,
    rect: Rect,
    theme: Theme,
    view: ApprovalView<'_>,
) -> ApprovalViewport {
    let risk = risk_note(view.summary);
    let accent = if risk.is_some() {
        theme.err
    } else {
        theme.warn
    };
    let separator = if theme.glyphs.prompt == ">" {
        " | "
    } else {
        " · "
    };
    let mut title = if rect.width >= 40 {
        format!(
            " {} approval required{separator}{} #{}",
            theme.glyphs.dot, view.origin, view.task
        )
    } else {
        format!(" Approve? {} #{}", view.origin, view.task)
    };
    if view.queue > 1 {
        title.push_str(&format!("{separator}{} waiting", view.queue));
    }
    if UnicodeWidthStr::width(title.as_str()) + UnicodeWidthStr::width(view.tool) + 6
        <= rect.width as usize
    {
        title.push_str(&format!("{separator}{}", view.tool));
    }
    title.push(' ');
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(theme.border_set())
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(theme.panel_bg))
        .title(Span::styled(
            title,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    if inner.height == 0 || inner.width == 0 {
        return ApprovalViewport::default();
    }
    let reason_rows = u16::from((view.reason_mode || view.draft.is_some()) && inner.height >= 3);
    let risk_rows = u16::from(risk.is_some() && inner.height > 2 + reason_rows);
    let split = split_actions(inner.width, &view) && inner.height > 2 + risk_rows;
    let action_rows = 1 + u16::from(split);
    let body = Rect {
        height: inner
            .height
            .saturating_sub(action_rows + risk_rows + reason_rows),
        ..inner
    };
    let summary = sanitize_terminal(view.summary);
    let rows: Vec<_> = command_rows(&summary, body.width.saturating_sub(2)).collect();
    let page = usize::from(body.height);
    let limit = rows.len().saturating_sub(page);
    let start = view.scroll.min(limit);
    let command = Paragraph::new(
        rows[start..]
            .iter()
            .take(page)
            .map(|row| Line::raw(format!(" {row}")))
            .collect::<Vec<_>>(),
    )
    .style(Style::default().fg(theme.text).bg(theme.code_bg));
    f.render_widget(command, body);
    if page > 0 && limit > 0 {
        let end = start + page;
        let range = format!("{}-{end}/{}", start + 1, rows.len());
        let hint = if inner.width >= 34 {
            " PgUp/PgDn scroll "
        } else {
            " "
        };
        let text = format!("{hint}{range} ");
        let area = Rect::new(
            inner.x + 1,
            inner.bottom(),
            inner.width.saturating_sub(2),
            1,
        );
        f.render_widget(
            Line::styled(text, theme.key_style().bg(theme.panel_bg)),
            area,
        );
    }

    if let Some(note) = risk.filter(|_| risk_rows > 0) {
        let short = if note.contains("destructive") {
            "Potentially destructive. Review the full command."
        } else {
            note
        };
        let warning = clip(
            &format!(" {} {short}", theme.glyphs.warn_tri),
            inner.width as usize,
        );
        let style = Style::default()
            .fg(theme.err)
            .bg(theme.surface(theme.err, 16))
            .add_modifier(Modifier::BOLD);
        f.render_widget(
            Paragraph::new(warning).style(style),
            Rect {
                y: body.bottom(),
                height: 1,
                ..inner
            },
        );
    }

    if reason_rows > 0 {
        let (label, value) = match view.draft {
            Some(draft) => (" Draft  ", draft.lines().next_back().unwrap_or_default()),
            None => (" Reason  ", view.reason),
        };
        let available = inner.width.saturating_sub(label.len() as u16 + 1) as usize;
        let mut used = 0;
        let suffix = value
            .char_indices()
            .rev()
            .take_while(|(_, ch)| {
                used += UnicodeWidthChar::width(*ch).unwrap_or(0);
                used <= available
            })
            .last()
            .map_or("", |(start, _)| &value[start..]);
        let reason = Line::from(vec![
            Span::styled(label, Style::default().fg(theme.dim)),
            Span::styled(suffix, Style::default().fg(theme.text)),
            Span::styled(
                if !view.reason_mode {
                    ""
                } else if theme.glyphs.prompt == ">" {
                    "_"
                } else {
                    "█"
                },
                Style::default().fg(theme.accent),
            ),
        ]);
        f.render_widget(
            Paragraph::new(reason),
            Rect {
                y: inner.bottom() - 2,
                height: 1,
                ..inner
            },
        );
    }

    let actions: &[(&str, &str)] = if view.draft.is_some() {
        &[("Tab", "review"), ("Esc", "deny")]
    } else if view.reason_mode {
        &[("Enter", "deny with reason"), ("Esc", "back")]
    } else if inner.width < 26 {
        &[("y", "once"), ("n", "no"), ("a", "session"), ("r", "why")]
    } else if inner.width < 56 {
        &[
            ("y", "once"),
            ("a", "session"),
            ("n", "deny"),
            ("r", "reason"),
        ]
    } else if inner.width < 74 {
        &[
            ("y", "once"),
            ("a", "same cmd/session"),
            ("n", "deny"),
            ("r", "reason"),
        ]
    } else {
        &[
            ("y", "allow once"),
            ("a", "allow this command for session"),
            ("n", "deny"),
            ("r", "reason"),
        ]
    };
    let footer = actions
        .chunks(if split { 2 } else { 4 })
        .map(|group| {
            let mut spans = Vec::new();
            for (index, (key, label)) in group.iter().enumerate() {
                let gap = if index == 0 { " " } else { "  " };
                spans.push(Span::styled(
                    format!("{gap}[{key}]"),
                    theme.key_style().add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(format!(" {label}"), theme.body()));
            }
            Line::from(spans)
        })
        .collect::<Vec<_>>();
    let keys = Rect {
        y: inner.bottom() - action_rows,
        height: action_rows,
        ..inner
    };
    f.render_widget(
        Paragraph::new(footer).style(Style::default().bg(theme.header_bg)),
        keys,
    );
    ApprovalViewport { page, limit }
}
