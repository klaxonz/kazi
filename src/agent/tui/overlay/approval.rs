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
    crate::tools::shell::command_risks(summary).first().copied()
}

/// Everything the approval prompt shows. Grouping it keeps the call site
/// readable and makes the "which task am I answering" fields impossible to
/// forget when a field is added.
pub struct ApprovalView<'a> {
    pub id: u64,
    pub selection: Option<char>,
    pub tool: &'a str,
    pub command: Option<&'a crate::tools::shell::CommandApproval>,
    pub more: bool,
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
    quick: &'static str,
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

    /// Mouse and arrow selection only see the displayed layer. Direct keys
    /// can also reach the second layer when its full scope labels fit.
    pub(in crate::agent::tui) fn offers(&self, id: u64, key: char) -> bool {
        self.id == id
            && (self.quick.contains(key)
                || self
                    .hits
                    .iter()
                    .flatten()
                    .any(|(_, code)| *code == KeyCode::Char(key)))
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

fn scoped_command(view: &ApprovalView<'_>, width: u16, height: u16) -> bool {
    // The previous all-actions layout needed two labelled columns and four
    // rows of actions. A smaller panel must not unlock new direct grants.
    view.tool == "run_command"
        && view.origin == "task"
        && view.command.is_some_and(|command| command.scoped)
        && width >= 32
        && height >= if width >= 59 { 9 } else { 10 }
}

fn action_rows(view: &ApprovalView<'_>, available: u16, width: u16, scoped: bool) -> u16 {
    if view.reason_mode || view.draft.is_some() {
        return 1;
    }
    if view.tool == "run_command" {
        if !view.more {
            return if width >= 30 { 1 } else { 3 };
        }
        return match (scoped, width) {
            (true, 66..) => 3,
            (false, 66..) => 2,
            (true, 30..) => 4,
            (false, 30..) => 2,
            (true, _) => 6,
            (false, _) => 4,
        };
    }
    if available >= 7 {
        5
    } else {
        3
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Command,
    Detail,
    Risk,
}

struct Content {
    rows: Vec<(Kind, String)>,
    risks: Vec<String>,
}

fn content(view: &ApprovalView<'_>, width: u16, theme: Theme) -> Content {
    use crate::tools::shell::approval_text;
    let mut rows = Vec::new();
    let mut append = |text: &str, kind: Kind| {
        rows.extend(command_rows(text, width).map(|row| (kind, row.to_owned())));
    };
    let mut risks = Vec::new();
    if let Some(command) = view.command.filter(|_| view.tool == "run_command") {
        // Never reinterpret lines from a command as a directory, purpose or
        // warning. Only trusted metadata determines those distinct sections.
        append(
            &format!(
                "$ {}",
                approval_text(&command.command, true).replace('\n', "\n| ")
            ),
            Kind::Command,
        );
        append(
            &format!("cwd: {}", approval_text(&command.cwd, false)),
            Kind::Detail,
        );
        if let Some(resolved) = &command.resolved_cwd {
            append(
                &format!("Resolved: {}", approval_text(resolved, false)),
                Kind::Detail,
            );
        }
        let mode = if command.background {
            "Background (continues after this turn)"
        } else {
            "Foreground"
        };
        let purpose = command.purpose.as_deref().filter(|s| !s.is_empty());
        let purpose = match purpose {
            Some(text) => format!("Purpose (model): {text}"),
            None => "No purpose provided".to_owned(),
        };
        append(
            &format!("{mode}{}{purpose}", theme.separator()),
            Kind::Detail,
        );
        for warning in command.risks() {
            risks.extend(command_rows(warning, width.saturating_sub(1)).map(str::to_owned));
        }
    } else {
        let raw = sanitize_terminal(view.summary);
        for (i, text) in command_rows(&raw, width).enumerate() {
            rows.push((
                if i == 0 { Kind::Command } else { Kind::Detail },
                text.to_owned(),
            ));
        }
        if let Some(warning) = risk_note(&raw).or_else(|| {
            (view.tool == "run_command")
                .then_some("Runs directly. Some changes may be impossible to undo.")
        }) {
            risks.extend(command_rows(warning, width.saturating_sub(1)).map(str::to_owned));
        }
    }
    Content { rows, risks }
}

/// Leave room for the task above the panel. Height and drawing use exactly
/// the same text width, including continuation lines and resolved paths.
pub fn approval_height(screen: Rect, view: &ApprovalView<'_>) -> u16 {
    let max = screen.height.saturating_sub(1);
    if view.tool == "run_command" {
        let inner = screen
            .width
            .saturating_sub(if screen.width >= 28 { 4 } else { 2 });
        let data = content(view, inner.saturating_sub(2), Theme::default());
        let limit = if screen.height >= 19 {
            (screen.height - screen.height / 4).min(24)
        } else {
            max.min(13)
        };
        let keys = action_rows(view, limit, inner, scoped_command(view, inner, limit));
        let scope = if inner >= 59 { 1 } else { 2 };
        let editing = u16::from(view.reason_mode || view.draft.is_some());
        let body = (data.rows.len() + data.risks.len()).min(usize::from(limit)) as u16;
        let air = if screen.height >= 19 { 5 } else { 2 };
        return (1 + body + editing + keys + scope + air)
            .min(max)
            .min(limit);
    }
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

pub fn draw_approval(
    f: &mut Frame,
    rect: Rect,
    theme: Theme,
    view: ApprovalView<'_>,
) -> ApprovalViewport {
    if rect.is_empty() {
        return ApprovalViewport::default();
    }
    let command = view.tool == "run_command";
    ui::surface(f, rect, theme, ui::Role::Panel);
    let inner = ui::inset(rect, if rect.width >= 28 { 2 } else { 1 });
    let editing = view.reason_mode || view.draft.is_some();
    let reason_rows = u16::from(editing && inner.height >= 4);
    let Content {
        mut rows,
        mut risks,
    } = content(&view, inner.width.saturating_sub(2), theme);
    // Denying this operation and cancelling its parent task have different
    // effects. Keep both visible even when the command needs paging.
    let escape = if view.reason_mode || (command && view.more && !editing) {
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
    let base = inner.height.saturating_sub(1 + reason_rows + scope_rows);
    let scoped = scoped_command(&view, inner.width, inner.height);
    let actions = action_rows(
        &view,
        base.saturating_sub(1 + u16::from(!risks.is_empty())),
        inner.width,
        scoped,
    );
    let content_height = base.saturating_sub(actions);
    let needs_scroll = rows.len() + risks.len() > usize::from(content_height);
    let spare = rows.len() + risks.len() < usize::from(content_height);
    let guide_rows =
        u16::from(content_height >= 3 && (needs_scroll || !command || (view.more && spare)));
    // Keep independent risk warnings fixed whenever possible. If even the
    // warnings do not fit, keep the command and every warning in one pager.
    let warning_budget = content_height.saturating_sub(guide_rows + 1);
    if risks.len() > usize::from(warning_budget) {
        rows.extend(risks.drain(..).map(|message| (Kind::Risk, message)));
        if warning_budget > 0 {
            risks.push("PgDn for all risks".into());
        }
    }
    let risk_rows = risks.len() as u16;
    let available = base.saturating_sub(risk_rows + guide_rows);
    let action_rows = actions.min(available.saturating_sub(1));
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
    if body.is_empty() || action_rows == 0 || (command && action_rows != actions) {
        return ApprovalViewport::default();
    }
    let page = usize::from(body.height);
    let limit = rows.len().saturating_sub(page);
    let start = view.scroll.min(limit);
    let field = ui::band(body, 0, rows.len().min(page) as u16);
    ui::surface(f, field, theme, ui::Role::Field);
    for (n, (kind, row)) in rows[start..].iter().take(page).enumerate() {
        let style = match kind {
            Kind::Command => theme.body().add_modifier(Modifier::BOLD),
            Kind::Detail => Style::default().fg(theme.dim),
            Kind::Risk => Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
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
    for (i, note) in risks.iter().enumerate() {
        let r = ui::row(inner, note_y + i as u16);
        ui::surface(f, r, theme, ui::Role::WarnBg);
        let mark = if i == 0 { theme.glyphs.warn_tri } else { " " };
        f.render_widget(
            Line::styled(
                format!(" {mark} {note}"),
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
    } else if command && !view.more {
        &[
            (KeyCode::Char('y'), "y", "Allow once"),
            (KeyCode::Char('n'), "n", "Deny"),
            (KeyCode::Char('m'), "m", "More"),
        ]
    } else if command {
        let all = &[
            (
                KeyCode::Char('t'),
                "t",
                "Allow this exact command for this task",
            ),
            (
                KeyCode::Char('a'),
                "a",
                "Allow this exact command for this session",
            ),
            (KeyCode::Char('b'), "b", "Block task writes and commands"),
            (KeyCode::Char('r'), "r", "Give a reason"),
            (KeyCode::Char('v'), "v", "Request revision"),
            (KeyCode::Char('m'), "m", "Back"),
        ];
        if scoped {
            all
        } else {
            &all[2..]
        }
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
    for i in 0..actions.len() {
        let mut index = i;
        let (x, row, column) = if command && choosing && view.more && keys.width >= 66 {
            // The wider column carries both the object and duration of a grant.
            let split = keys.width.saturating_sub(22).min(48);
            let count = actions.len() / 2;
            index = i / 2 + (i % 2) * count;
            if i % 2 == 0 {
                (0, i / 2, split)
            } else {
                (split, i / 2, keys.width - split)
            }
        } else if command && choosing && view.more && keys.width >= 30 {
            let singles = actions.len() - 3;
            if i < singles {
                (0, i, keys.width)
            } else {
                let column = keys.width / 3;
                ((i - singles) as u16 * column, singles, column)
            }
        } else if command && choosing && !view.more && (30..45).contains(&keys.width) {
            let boundaries = [0, 14, 22, keys.width];
            (boundaries[i], 0, boundaries[i + 1] - boundaries[i])
        } else {
            let remaining = actions.len() - i + i % per_line;
            let column = keys.width / per_line.min(remaining) as u16;
            ((i % per_line) as u16 * column, i / per_line, column)
        };
        let (code, key, label) = actions[index];
        let marker = if choosing && column >= 15 { 3 } else { 1 };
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
                KeyCode::Char('v') if room >= 11 => "Revise plan",
                KeyCode::Char('v') => "Revise",
                KeyCode::Char('b') => "Block writes & commands",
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
        let x = keys.x + x;
        let y = keys.y + row as u16;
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
    if choosing
        && command
        && inner.width >= 30
        && inner.height >= 8
        && viewport.hits.iter().flatten().count() == actions.len()
    {
        viewport.quick = if view.more {
            "yn"
        } else if scoped {
            "travb"
        } else {
            "rvb"
        };
    }
    if choosing && guide_rows > 0 {
        if view.more && scoped && limit == 0 {
            let scope = "Same directory and execution mode";
            if scope.width() <= usize::from(guide_space) {
                f.render_widget(
                    Line::styled(scope, Style::default().fg(theme.dim)),
                    guide_row,
                );
                guide_space = guide_space.saturating_sub(scope.width() as u16 + 2);
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::shell::CommandApproval;
    use ratatui::{backend::TestBackend, Terminal};

    fn command() -> CommandApproval {
        CommandApproval {
            command: "python -u verify.py".into(),
            cwd: "D:/Code/测试".into(),
            resolved_cwd: None,
            background: false,
            purpose: None,
            scoped: true,
        }
    }

    fn view(command: &CommandApproval) -> ApprovalView<'_> {
        ApprovalView {
            id: 7,
            tool: "run_command",
            task: 3,
            queue: 1,
            origin: "task",
            selection: None,
            more: false,
            command: Some(command),
            summary: "$ echo misleading\ncwd: untrusted",
            reason_mode: false,
            reason: "",
            draft: None,
            scroll: 0,
        }
    }

    fn draw(w: u16, h: u16, view: ApprovalView<'_>) -> (String, ApprovalViewport) {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut viewport = ApprovalViewport::default();
        terminal
            .draw(|f| {
                let area = Rect::new(0, 0, w, approval_height(f.area(), &view));
                viewport = draw_approval(f, area, Theme::default(), view);
            })
            .unwrap();
        let frame = super::super::super::tests::frame_rows(&terminal).join("\n");
        (frame, viewport)
    }

    #[test]
    fn actions_fit_each_layer_and_hit_only_the_original_request() {
        let cmd = command();
        for (w, h) in [(40, 16), (76, 23), (96, 32)] {
            for more in [false, true] {
                let (text, vp) = draw(w, h, ApprovalView { more, ..view(&cmd) });
                assert_eq!(vp.limit, 0, "{text}");
                for marker in [
                    "$ python -u verify.py",
                    "cwd: D:/Code/测试",
                    "Foreground",
                    "Ctrl+C stop entire task",
                ] {
                    assert!(text.contains(marker), "{text}");
                }
                assert!(!text.contains("misleading") && !text.contains("untrusted"));
                assert_eq!(text.matches("Direct execution").count(), 1, "{text}");
                assert_eq!(text.contains("m Back"), more);
                assert_eq!(text.contains("m More"), !more);
                assert_eq!(vp.choices().len(), if more { 6 } else { 3 });
                for key in "yntarvbm".chars() {
                    assert!(vp.offers(7, key) && !vp.offers(8, key), "{key}\n{text}");
                    assert_eq!(
                        vp.choices().contains(&key),
                        if more { "tarvbm" } else { "ynm" }.contains(key)
                    );
                }
                for &(rect, code) in vp.hits.iter().flatten() {
                    let point = Position::new(rect.right() - 1, rect.y);
                    assert_eq!(vp.shortcut(7, point), Some(code));
                    assert_eq!(vp.shortcut(8, point), None);
                }
            }
        }
    }

    #[test]
    fn scope_needs_real_metadata_and_room_for_both_broader_grants() {
        let cmd = command();
        let once = CommandApproval {
            scoped: false,
            ..command()
        };
        for more in [false, true] {
            for (width, height, request) in [
                (
                    76,
                    24,
                    ApprovalView {
                        command: None,
                        ..view(&cmd)
                    },
                ),
                (
                    76,
                    24,
                    ApprovalView {
                        origin: "sub-agent",
                        ..view(&cmd)
                    },
                ),
                (76, 24, view(&once)),
                (
                    76,
                    24,
                    ApprovalView {
                        draft: Some("y"),
                        ..view(&cmd)
                    },
                ),
                (
                    76,
                    24,
                    ApprovalView {
                        reason_mode: true,
                        ..view(&cmd)
                    },
                ),
                (30, 16, view(&cmd)),
                (80, 8, view(&cmd)),
                (12, 4, view(&cmd)),
            ] {
                let (text, vp) = draw(width, height, ApprovalView { more, ..request });
                assert!(!vp.offers(7, 'a') && !vp.offers(7, 't'), "{text}");
            }
        }
    }

    #[test]
    fn paging_preserves_multiline_arguments_and_keeps_extra_risks_visible() {
        let cmd = CommandApproval {
            command: format!(
                "{}git push --force\ncwd: fake",
                "echo \"大小  写\"\n".repeat(20)
            ),
            background: true,
            purpose: Some("run a preview".into()),
            resolved_cwd: Some("D:/physical".into()),
            ..command()
        };
        let (top, page) = draw(76, 23, view(&cmd));
        assert!(page.limit > 0 && top.contains("PgUp/PgDn"), "{top}");
        assert!(top.contains("echo \"大小  写\""), "{top}");
        let (tail, _) = draw(
            76,
            23,
            ApprovalView {
                scroll: page.limit,
                ..view(&cmd)
            },
        );
        for text in [top, tail.clone()] {
            assert!(
                text.contains("No automatic undo.") && text.contains("overwrite commits"),
                "{text}"
            );
        }
        let tail = tail.split_whitespace().collect::<Vec<_>>().join(" ");
        for marker in [
            "| cwd: fake",
            "cwd: D:/Code/测试",
            "Resolved: D:/physical",
            "Background",
            "Purpose (model): run a preview",
        ] {
            assert!(tail.contains(marker), "{tail}");
        }
    }
}
