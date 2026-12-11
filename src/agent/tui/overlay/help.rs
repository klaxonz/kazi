use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::theme::Theme;
use super::{centred, clear_block};
use crate::agent::console;

/// Key bindings shown by the help overlay and the footer hint.
pub const KEY_BINDINGS: &[(&str, &str)] = &[
    ("Enter", "send the task (queues while the agent is busy)"),
    ("Ctrl+J", "insert a newline"),
    ("/", "show slash command suggestions"),
    ("Ctrl+K", "open the command palette"),
    ("Tab", "complete a command, argument, or @path"),
    ("Ctrl+Z / Ctrl+Y", "undo / redo the input"),
    ("Ctrl+← / Ctrl+→", "move by word"),
    (
        "Ctrl+O",
        "switch between compact and detailed tool previews",
    ),
    ("Ctrl+B", "toggle the workspace sidebar on wide terminals"),
    ("Ctrl+F", "search the transcript"),
    ("Ctrl+R", "browse saved sessions"),
    ("Ctrl+T", "cycle the colour theme"),
    ("Ctrl+E", "open the latest tool result"),
    ("F1", "open this help"),
    ("/settings", "open settings"),
    ("F3 / Shift+F3", "next / previous transcript search hit"),
    ("Ctrl+P", "switch to the next permission mode"),
    ("Shift+Tab", "next reasoning preset while idle"),
    ("Shift+↑/↓", "next / previous reasoning preset while idle"),
    ("PgUp/PgDn", "scroll (Ctrl+Home/End jump)"),
    (
        "Mouse",
        "wheel scrolls · click a result to open it · right-click copies",
    ),
    (
        "space / a / n",
        "pending changes: toggle file · accept all · reject all",
    ),
    (
        "Esc",
        "interrupt work, close a panel, or switch between input and browsing",
    ),
    (
        "j / k · g / G",
        "browse: next / previous item · first / newest",
    ),
    ("y / n", "browse: copy the focused item / copy the answer"),
    (
        "Enter / i",
        "browse: open the focused result or task details / type",
    ),
    ("Ctrl+C", "quit and save the session"),
    ("y / a / n", "approval: once / always this command / deny"),
    ("r", "approval: deny and type a reason for the model"),
];

/// Full-screen scrollable help.
#[derive(Debug, Clone, Default)]
pub struct Help {
    pub scroll: usize,
    /// Project-specific commands appended by the caller (they come from disk,
    /// not from the static table this module owns).
    pub extra: Vec<Line<'static>>,
}

pub(super) fn draw_help(f: &mut Frame, screen: Rect, theme: Theme, help: &Help) {
    let rect = centred(screen, 100, screen.height.saturating_sub(4).max(8));
    clear_block(f, rect, theme, "help", Some("PgUp/PgDn scroll · Esc close"));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    let mut body = help_lines(theme);
    body.extend(help.extra.iter().cloned());
    // Wrap here rather than in `Paragraph`: a wrapped description must hang
    // under its own column (a continuation starting at the border reads as a
    // different command), and the scroll bound has to count real rows —
    // otherwise the last screenful is unreachable.
    let body = wrap_help(body, inner.width as usize);
    let max = body.len().saturating_sub(inner.height as usize);
    let off = help.scroll.min(max);
    let visible: Vec<Line<'static>> = body.into_iter().skip(off).collect();
    f.render_widget(Paragraph::new(visible), inner);
}

/// Wrap help rows to `width` columns with a hanging indent, so a long command
/// description continues under the description column instead of under the
/// border (where it reads as a different command). `Paragraph` cannot do this:
/// it wraps at column 0, and its scroll bound counts unwrapped rows, which
/// makes the last screenful of help unreachable.
fn wrap_help(rows: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return rows;
    }
    let mut out: Vec<Line<'static>> = Vec::with_capacity(rows.len());
    for row in rows {
        let total: usize = row
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        if total <= width || row.spans.is_empty() {
            out.push(row);
            continue;
        }
        // The first span is the name column (already padded); the rest is
        // prose. Keep at least a dozen columns for the prose.
        let indent = UnicodeWidthStr::width(row.spans[0].content.as_ref())
            .min(width.saturating_sub(12))
            .max(2);
        let head = row.spans[0].content.trim_end().to_string();
        let mut words: Vec<(String, Style)> = Vec::new();
        let mut word = String::new();
        let mut style = Style::default();
        for span in row.spans.iter().skip(1) {
            for ch in span.content.chars() {
                if ch.is_whitespace() {
                    if !word.is_empty() {
                        words.push((std::mem::take(&mut word), style));
                    }
                } else {
                    if word.is_empty() {
                        style = span.style;
                    }
                    word.push(ch);
                }
            }
        }
        if !word.is_empty() {
            words.push((word, style));
        }
        let mut cur: Vec<Span<'static>> =
            vec![Span::styled(format!("{head:<indent$}"), row.spans[0].style)];
        let mut used = indent;
        for (word, style) in words {
            let w = UnicodeWidthStr::width(word.as_str());
            if used > indent && used + 1 + w > width {
                out.push(Line::from(std::mem::take(&mut cur)));
                cur.push(Span::raw(" ".repeat(indent)));
                used = indent;
            }
            if used > indent {
                cur.push(Span::raw(" "));
                used += 1;
            }
            cur.push(Span::styled(word, style));
            used += w;
        }
        out.push(Line::from(cur));
    }
    out
}

/// Everything the help overlay prints (commands + key bindings + notes).
pub fn help_lines(theme: Theme) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    out.push(Line::styled(
        format!(" {} commands", theme.glyphs.diamond),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    for (cmd, help) in console::command_rows("/") {
        out.push(Line::from(vec![
            Span::styled(format!("  {cmd:<26}"), Style::default().fg(theme.key)),
            Span::styled(format!(" {help}"), Style::default().fg(theme.text)),
        ]));
    }
    out.push(Line::default());
    out.push(Line::styled(
        format!(" {} keys", theme.glyphs.diamond),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    for (key, what) in super::KEY_BINDINGS {
        out.push(Line::from(vec![
            Span::styled(format!("  {key:<14}"), Style::default().fg(theme.key)),
            Span::styled(format!(" {what}"), Style::default().fg(theme.text)),
        ]));
    }
    out.push(Line::default());
    out.push(Line::styled(
        "  @path attaches a file's contents · Ctrl+P or /permission controls what runs unattended",
        Style::default().fg(theme.dim),
    ));
    out.push(Line::styled(
        "  Esc closes this help · PgUp/PgDn scroll",
        Style::default().fg(theme.dim),
    ));
    out
}
