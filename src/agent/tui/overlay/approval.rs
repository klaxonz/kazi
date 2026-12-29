use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::theme::{sanitize_terminal, Theme};
use super::super::ui;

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
    if s.contains("git push --force") || s.contains("git push -f") {
        return Some("Force push can overwrite commits.");
    }
    if s.contains("| sh")
        || s.contains("| bash")
        || s.contains("| iex")
        || s.contains("| powershell")
    {
        return Some("This passes input to a shell for execution.");
    }
    if DESTRUCTIVE.iter().any(|p| s.contains(p)) {
        return Some("This command may be destructive.");
    }
    if s.contains("sudo ") || s.contains("runas ") {
        return Some("This requests elevated privileges.");
    }
    None
}

/// Everything the approval prompt shows. Grouping it keeps the call site
/// readable and makes the "which task am I answering" fields impossible to
/// forget when a field is added.
pub struct ApprovalView<'a> {
    pub id: u64,
    pub selection: Option<char>,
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
    pub(in crate::agent::tui) id: u64,
    hits: [Option<(Rect, KeyCode)>; 7],
}

impl ApprovalViewport {
    pub(in crate::agent::tui) fn choices(&self) -> Vec<char> {
        self.hits
            .iter()
            .flatten()
            .filter_map(|(_, code)| match code {
                KeyCode::Char(c) => Some(*c),
                _ => None,
            })
            .collect()
    }

    /// A grant is valid only for a visible choice on this exact request.
    pub(in crate::agent::tui) fn offers(&self, id: u64, key: char) -> bool {
        self.id == id
            && self
                .hits
                .iter()
                .flatten()
                .any(|(_, code)| *code == KeyCode::Char(key))
    }

    pub(in crate::agent::tui) fn shortcut(&self, id: u64, position: Position) -> Option<KeyCode> {
        if id != self.id {
            return None;
        }
        self.hits
            .iter()
            .flatten()
            .find_map(|(area, key)| area.contains(position).then_some(*key))
    }
}

fn command_rows(summary: &str, width: u16) -> impl Iterator<Item = &str> {
    // Keep all whitespace in the actual command, using word boundaries
    // where possible and hard-wrapping only when a token is too wide.
    summary
        .split('\n')
        .flat_map(move |line| super::super::split_rows(line, usize::from(width.max(1)), true))
}

#[test]
fn approval_wraps_the_undo_warning_without_losing_command_bytes() {
    let note = "  Direct execution can change files outside review. Effects unknown. Undo coverage limited.";
    let rows: Vec<_> = command_rows(note, 70).collect();
    assert_eq!(rows.concat(), note);
    assert!(rows.contains(&"Undo coverage limited."), "{rows:?}");
    let command = format!("  python  -u \"{}\"  && echo  a b  ", "程序".repeat(32));
    let rows: Vec<_> = command_rows(&command, 28).collect();
    assert!(rows.iter().all(|r| r.width() <= 28));
    assert_eq!(rows.concat(), command);
    assert_eq!(
        command_rows("a\n\n b", 20).collect::<Vec<_>>(),
        ["a", "", " b"]
    );
}

fn action_rows(view: &ApprovalView<'_>, available: u16) -> u16 {
    if view.reason_mode || view.draft.is_some() {
        return 1;
    }
    let count = if scoped_command(view) { 7u16 } else { 5u16 };
    if available >= count + 2 {
        count
    } else {
        count.div_ceil(2)
    }
}

fn scoped_command(view: &ApprovalView<'_>) -> bool {
    view.tool == "run_command" && view.origin == "task"
}

/// Keep the command and decisions together. Consume extra height for long
/// commands before adding air around the heading, warning and actions.
pub fn approval_height(screen: Rect, view: &ApprovalView<'_>) -> u16 {
    let max = screen.height.saturating_sub(1);
    let limit = if screen.height >= 24 {
        (screen.height - screen.height / 3).max(17)
    } else if screen.height >= 19 {
        max.min(14)
    } else {
        max.min(11)
    };
    let rows = command_rows(
        &sanitize_terminal(view.summary),
        screen.width.saturating_sub(6),
    )
    .take(usize::from(limit))
    .count() as u16;
    let editing = view.reason_mode || view.draft.is_some();
    let actions = if editing { 2 } else { 4 };
    (rows + 3 + actions + if screen.height >= 24 { 8 } else { 4 })
        .min(limit)
        .min(max)
}

/// The shell tool supplies the resolved working directory *in its summary*
/// (which can differ from the workspace). Preserve every row, including
/// continuation lines and the background-job notice, for inspection.
pub fn draw_approval(
    f: &mut Frame,
    rect: Rect,
    theme: Theme,
    view: ApprovalView<'_>,
) -> ApprovalViewport {
    if rect.is_empty() {
        return ApprovalViewport::default();
    }
    let risk = risk_note(view.summary);
    let note = risk.or_else(|| {
        (view.tool == "run_command")
            .then_some("Runs directly. Some changes may be impossible to undo.")
    });
    ui::surface(f, rect, theme, ui::Role::Panel);
    let inner = ui::inset(rect, if rect.width >= 28 { 2 } else { 1 });
    let editing = view.reason_mode || view.draft.is_some();
    let reason_rows = u16::from(editing && inner.height >= 4);
    let risk_rows = u16::from(note.is_some() && inner.height >= 4 + reason_rows);
    // Denying this operation and cancelling its parent task have different
    // effects. Keep both visible even when the command needs paging.
    let escape = if view.reason_mode {
        "Esc back to choices"
    } else if inner.width >= 33 {
        theme.glyph(
            "Esc deny this · task may continue",
            "Esc deny this | task may continue",
        )
    } else {
        "Esc deny this action"
    };
    let stop = "Ctrl+C stop entire task";
    let stacked = escape.width() + 3 + stop.width() > usize::from(inner.width);
    let scope_rows = if inner.height >= 7 + reason_rows {
        1 + u16::from(stacked)
    } else {
        0
    };
    let guide_rows = u16::from(inner.height >= 6 + reason_rows + scope_rows);
    let fixed = 1 + reason_rows + risk_rows + guide_rows + scope_rows;
    let available = inner.height.saturating_sub(fixed);
    let action_rows = action_rows(&view, available).min(available.saturating_sub(1));
    let summary = sanitize_terminal(view.summary);
    let rows: Vec<_> = command_rows(&summary, inner.width.saturating_sub(2)).collect();
    let max_body = available.saturating_sub(action_rows);
    let air = max_body.saturating_sub(rows.len().min(u16::MAX as usize) as u16);
    let top = u16::from(air >= 1);
    let below = u16::from(air >= 2);
    let before_keys = u16::from(air >= 3);
    let before_command = u16::from(air >= 4) + u16::from(air >= 7);
    let before_note = u16::from(air >= 5);
    let before_guide = u16::from(air >= 6);
    let body_y = top + 1 + before_command;
    let keys_y = inner
        .height
        .saturating_sub(action_rows + below + guide_rows + scope_rows + before_guide);
    let note_y = keys_y.saturating_sub(before_keys + risk_rows + reason_rows);
    let body = ui::band(inner, body_y, note_y.saturating_sub(body_y + before_note));

    let heading = ui::row(inner, top);
    let mut context = format!("{} #{}", view.origin, view.task);
    let separator = theme.glyph("  ·  ", "  |  ");
    if view.queue > 1 {
        context.push_str(&format!("{separator}{} waiting", view.queue));
    }
    let room = usize::from(inner.width).saturating_sub(context.width() + 6);
    let question = if view.tool == "run_command" {
        if room >= 17 {
            "Run this command?".to_owned()
        } else {
            "Run?".to_owned()
        }
    } else if room >= view.tool.width() + 7 {
        format!("Allow {}?", sanitize_terminal(view.tool))
    } else {
        "Allow?".to_owned()
    };
    let tag = if inner.width >= 18 {
        ui::tag(theme, "?", theme.warn)
    } else {
        Span::default()
    };
    let title = Line::from(vec![
        tag,
        Span::styled(
            format!(" {question}"),
            theme.body().add_modifier(Modifier::BOLD),
        ),
    ]);
    let remaining = usize::from(inner.width).saturating_sub(title.width() + 1);
    f.render_widget(title, heading);
    let context = ui::fit(&context, remaining, theme.glyphs.ellipsis);
    ui::end(f, heading, &context, Style::default().fg(theme.dim));
    if body.is_empty() || action_rows == 0 {
        return ApprovalViewport::default();
    }
    let page = usize::from(body.height);
    let limit = rows.len().saturating_sub(page);
    let start = view.scroll.min(limit);
    let field = ui::band(body, 0, rows.len().min(page) as u16);
    ui::surface(f, field, theme, ui::Role::Field);
    for (n, row) in rows[start..].iter().take(page).enumerate() {
        let style = if start + n == 0 {
            theme.body().add_modifier(Modifier::BOLD)
        } else if row.starts_with("  cwd: ") {
            Style::default().fg(theme.dim)
        } else {
            theme.body()
        };
        f.render_widget(
            Line::styled(format!(" {row}"), style),
            ui::row(field, n as u16),
        );
    }
    let guide_row = ui::band(inner, keys_y + action_rows + before_guide, guide_rows);
    let mut guide_space = inner.width;
    if limit > 0 {
        let end = start + page;
        let range = format!("{}-{end}/{}", start + 1, rows.len());
        let hint = if inner.width >= 32 {
            "PgUp/PgDn scroll "
        } else {
            ""
        };
        let text = format!("{hint}{range}");
        guide_space = inner.width.saturating_sub(text.width() as u16 + 2);
        f.render_widget(Line::styled(text, theme.key_style()), guide_row);
    }
    if let Some(note) = note.filter(|_| risk_rows > 0) {
        let r = ui::row(inner, note_y);
        ui::surface(f, r, theme, ui::Role::WarnBg);
        let label = if note.width() + 3 <= usize::from(r.width) {
            format!(" {} {note}", theme.glyphs.warn_tri)
        } else if risk.is_some() {
            format!("{} {note}", theme.glyphs.warn_tri)
        } else {
            " Changes may not be reversible.".to_string()
        };
        f.render_widget(
            Line::styled(
                ui::fit(&label, r.width.into(), theme.glyphs.ellipsis),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            r,
        );
    }

    if reason_rows > 0 {
        let (label, value) = match view.draft {
            Some("") => (" Pending review", ""),
            Some(draft) => (" Draft  ", draft.lines().next_back().unwrap_or_default()),
            None if view.selection == Some('v') => (" Revise  ", view.reason),
            None => (" Reason  ", view.reason),
        };
        let value = sanitize_terminal(value).replace('\n', " ");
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
                y: inner.y + keys_y - 1,
                height: 1,
                ..inner
            },
        );
    }

    let mut viewport = ApprovalViewport {
        id: view.id,
        page,
        limit,
        ..Default::default()
    };
    let choosing = view.draft.is_none() && !view.reason_mode;
    let actions: &[(KeyCode, &str, &str)] = if view.draft.is_some() {
        &[
            (KeyCode::F(2), "F2", "review"),
            (KeyCode::Esc, "Esc", "Deny"),
        ]
    } else if view.reason_mode && view.selection == Some('v') {
        &[
            (KeyCode::Enter, "Enter", "Request revision"),
            (KeyCode::Esc, "Esc", "Back"),
        ]
    } else if view.reason_mode {
        &[
            (KeyCode::Enter, "Enter", "Deny with reason"),
            (KeyCode::Esc, "Esc", "Back"),
        ]
    } else if scoped_command(&view) {
        &[
            (KeyCode::Char('y'), "y", "Allow once"),
            (KeyCode::Char('n'), "n", "Deny"),
            (
                KeyCode::Char('t'),
                "t",
                "Allow this exact command for this task",
            ),
            (KeyCode::Char('r'), "r", "Give a reason"),
            (
                KeyCode::Char('a'),
                "a",
                "Allow this exact command for this session",
            ),
            (KeyCode::Char('v'), "v", "Request revision"),
            (KeyCode::Char('b'), "b", "Block task writes and commands"),
        ]
    } else {
        &[
            (KeyCode::Char('y'), "y", "Allow once"),
            (KeyCode::Char('n'), "n", "Deny"),
            (KeyCode::Char('r'), "r", "Give a reason"),
            (KeyCode::Char('v'), "v", "Request revision"),
            (KeyCode::Char('b'), "b", "Block task writes and commands"),
        ]
    };
    let keys = Rect {
        y: inner.y + keys_y,
        height: action_rows,
        ..inner
    };
    let per_line = actions.len().div_ceil(usize::from(action_rows));
    for (i, &(code, key, label)) in actions.iter().enumerate() {
        let remaining = actions.len() - i + i % per_line;
        let column = keys.width / per_line.min(remaining) as u16;
        let marker = if choosing && column >= 20 { 3 } else { 1 };
        let selected = choosing && view.selection.map(KeyCode::Char) == Some(code);
        let room = usize::from(column).saturating_sub(marker + key.width() + 1);
        let label = if label.width() <= room {
            label
        } else {
            match code {
                KeyCode::Char('y') => "Once",
                KeyCode::Char('t') if room >= 22 => "Same command this task",
                KeyCode::Char('t') => "Same cmd/task",
                KeyCode::Char('a') if room >= 25 => "Same command this session",
                KeyCode::Char('a') if room >= 16 => "Same cmd/session",
                KeyCode::Char('a') => "Same cmd/chat",
                KeyCode::Char('r') => "Reason",
                KeyCode::Char('v') => "Revise plan",
                KeyCode::Enter if view.selection == Some('v') => "Revise",
                KeyCode::Enter => "Deny",
                _ => label,
            }
        };
        let label = if label.width() <= room { label } else { "" };
        let mut line = Line::default();
        if choosing {
            let lead = if selected { theme.glyphs.prompt } else { " " };
            line.push_span(if marker == 3 {
                format!(" {lead} ")
            } else {
                lead.to_owned()
            });
        } else {
            line.push_span(" ");
        }
        line.push_span(Span::styled(
            key,
            if selected {
                Style::default()
            } else {
                theme.key_style()
            }
            .add_modifier(Modifier::BOLD),
        ));
        if !label.is_empty() {
            line.push_span(format!(" {label}"));
        }
        let x = keys.x + (i % per_line) as u16 * column;
        let y = keys.y + (i / per_line) as u16;
        let area = Rect::new(x, y, column, 1);
        if page > 0 && !label.is_empty() && line.width() <= usize::from(column) {
            viewport.hits[i] = Some((
                Rect::new(x + marker as u16, y, line.width() as u16 - marker as u16, 1),
                code,
            ));
        }
        let style = if selected {
            theme.selection()
        } else {
            theme.body()
        };
        f.render_widget(Paragraph::new(line).style(style), area);
    }
    if choosing {
        let guide = if theme.glyphs.prompt == ">" {
            " Up/Down select | Enter confirm "
        } else {
            " ↑/↓ select · Enter confirm "
        };
        if guide.width() <= usize::from(guide_space) {
            ui::end(f, guide_row, guide, Style::default().fg(theme.dim));
        }
    }
    if scope_rows > 0 {
        let first = ui::row(inner, keys_y + action_rows + before_guide + guide_rows);
        f.render_widget(Line::styled(escape, theme.key_style()), first);
        if stacked {
            let next = Rect {
                y: first.y + 1,
                ..first
            };
            f.render_widget(Line::styled(stop, theme.key_style()), next);
        } else {
            ui::end(f, first, stop, theme.key_style());
        }
    }
    viewport
}
