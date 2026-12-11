use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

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
}

/// Approval prompt. Returns nothing; the caller answers by keystroke.
pub fn draw_approval(f: &mut Frame, screen: Rect, theme: Theme, view: ApprovalView<'_>) {
    let ApprovalView {
        tool,
        summary,
        origin,
        task,
        queue,
        reason_mode,
        reason,
        scroll,
    } = view;
    // The prompt is a panel, not a takeover: the conversation stays visible
    // around it, because "approve this command" only makes sense next to the
    // task it belongs to.
    let cap = screen.width.max(1);
    let width = screen
        .width
        .saturating_sub(4)
        .clamp(1, 110)
        .clamp(16.min(cap), cap);
    let risk = super::risk_note(summary);
    // estimate wrapped body height (the box must fit the key hints)
    let inner_w = width.saturating_sub(4) as usize;
    let body_lines: usize = summary
        .lines()
        .map(|l| UnicodeWidthStr::width(l).max(1).div_ceil(inner_w.max(1)))
        .sum::<usize>()
        .max(1);
    // borders (2) + the command body + the risk note + the key hint: any
    // more is dead space inside a modal that is asking a yes/no question
    let height = (body_lines as u16 + 3 + u16::from(risk.is_some()))
        .min(screen.height.saturating_sub(1).max(3))
        .min(screen.height.max(1));
    let rect = Rect {
        x: (screen.width.saturating_sub(width)) / 2,
        y: (screen.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    let accent = if risk.is_some() {
        theme.err
    } else {
        theme.warn
    };
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme.panel_bg)),
        rect,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(theme.border_set())
        .border_style(Style::default().fg(accent))
        .title(Span::styled(
            format!(
                " {} approval required · {tool} · {origin} #{task}{} ",
                theme.glyphs.dot,
                if queue > 1 {
                    format!("  ({queue} waiting)")
                } else {
                    String::new()
                }
            ),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let body_area = Rect {
        height: inner.height.saturating_sub(1 + u16::from(risk.is_some())),
        ..inner
    };
    let body = Paragraph::new(summary)
        .style(Style::default().fg(theme.text).bg(theme.code_bg))
        .wrap(Wrap { trim: false })
        .scroll((
            scroll
                .min(body_lines.saturating_sub(body_area.height as usize))
                .min(u16::MAX as usize) as u16,
            0,
        ));
    f.render_widget(body, body_area);

    if let Some(note) = risk {
        let risk_text = clip(
            &format!(" {} {note}", theme.glyphs.warn_tri),
            inner.width as usize,
        );
        let pad = (inner.width as usize).saturating_sub(UnicodeWidthStr::width(risk_text.as_str()));
        let risk_style = Style::default()
            .fg(theme.err)
            .bg(theme.surface(theme.err, 16))
            .add_modifier(Modifier::BOLD);
        // A warning wants a shape, not just a colour: the triangle survives
        // a monochrome terminal and a red-only colour scheme.
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(risk_text, risk_style),
                Span::styled(" ".repeat(pad), risk_style),
            ])),
            Rect {
                y: inner.bottom().saturating_sub(2),
                height: 1,
                ..inner
            },
        );
    }

    // keys that fit: the full sentence is cut mid-word on a 60-column
    // terminal, which hides the one key the user is looking for
    // The keys are the whole point of this row, so they carry the weight
    // and the words next to them step back. One bold run for the entire
    // line made the action words shout louder than the keys.
    let mut hint: Vec<Span<'static>> = Vec::new();
    if reason_mode {
        hint.push(Span::styled(
            format!(" reason for the model: {reason}"),
            Style::default().fg(theme.text),
        ));
        hint.push(Span::styled(
            "█",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        hint.push(Span::styled(
            "   · Enter send · Esc cancel",
            Style::default().fg(theme.dim),
        ));
    } else {
        for (i, (key, what)) in [
            ("y", "run"),
            ("a", "always"),
            ("n", "deny"),
            ("r", "reason"),
        ]
        .iter()
        .enumerate()
        {
            if i > 0 {
                hint.push(Span::styled("   ", Style::default()));
            }
            hint.push(Span::styled(
                format!("[{key}]"),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ));
            hint.push(Span::styled(
                format!(" {what}"),
                Style::default().fg(theme.dim),
            ));
        }
        if inner.width >= 78 {
            hint.push(Span::styled(
                "   · PgUp/PgDn scroll",
                Style::default().fg(theme.faint),
            ));
        }
    }
    f.render_widget(
        Paragraph::new(Line::from(hint)),
        Rect {
            y: inner.bottom().saturating_sub(1),
            height: 1,
            ..inner
        },
    );
}
