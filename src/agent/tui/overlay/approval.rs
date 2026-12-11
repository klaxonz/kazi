use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::theme::Theme;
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
        + usize::from(view.reason_mode || view.draft.is_some());
    (command_rows(view.summary, screen.width.saturating_sub(2)).count() + chrome)
        .min((screen.height / 2).max(6) as usize)
        .min(screen.height.saturating_sub(1) as usize) as u16
}

/// Render the decision in the composer area with the conversation visible above it.
pub fn draw_approval(f: &mut Frame, rect: Rect, theme: Theme, view: ApprovalView<'_>) {
    let risk = risk_note(view.summary);
    let accent = if risk.is_some() {
        theme.err
    } else {
        theme.warn
    };
    let mut title = format!(
        " {} approval required · {} #{}",
        theme.glyphs.dot, view.origin, view.task
    );
    if view.queue > 1 {
        title.push_str(&format!(" · {} waiting", view.queue));
    }
    if UnicodeWidthStr::width(title.as_str()) + UnicodeWidthStr::width(view.tool) + 6
        <= rect.width as usize
    {
        title.push_str(&format!(" · {}", view.tool));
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
        return;
    }
    let reason_rows = u16::from((view.reason_mode || view.draft.is_some()) && inner.height >= 3);
    let risk_rows = u16::from(risk.is_some() && inner.height > 2 + reason_rows);
    let body = Rect {
        height: inner.height.saturating_sub(1 + risk_rows + reason_rows),
        ..inner
    };
    let rows: Vec<_> = command_rows(view.summary, body.width).collect();
    let start = view
        .scroll
        .min(rows.len().saturating_sub(body.height as usize));
    let command = Paragraph::new(
        rows[start..]
            .iter()
            .take(body.height as usize)
            .map(|row| Line::raw(*row))
            .collect::<Vec<_>>(),
    )
    .style(Style::default().fg(theme.text).bg(theme.code_bg));
    f.render_widget(command, body);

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
            Some(draft) => (" Draft: ", draft.lines().next_back().unwrap_or_default()),
            None => (" Reason: ", view.reason),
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
                if view.reason_mode { "█" } else { "" },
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
    } else if inner.width < 38 {
        &[("y", "once"), ("a", "session"), ("n", "deny"), ("r", "why")]
    } else if inner.width < 57 {
        &[
            ("y", "once"),
            ("a", "session"),
            ("n", "deny"),
            ("r", "reason"),
        ]
    } else if inner.width < 73 {
        &[
            ("y", "once"),
            ("a", "same command/session"),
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
    let mut footer = Vec::new();
    for (i, (key, label)) in actions.iter().enumerate() {
        let gap = if i == 0 { " " } else { "  " };
        footer.push(Span::styled(format!("{gap}[{key}]"), theme.key_style()));
        footer.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.dim),
        ));
    }
    let keys = Rect {
        y: inner.bottom() - 1,
        height: 1,
        ..inner
    };
    f.render_widget(Paragraph::new(Line::from(footer)), keys);
}
