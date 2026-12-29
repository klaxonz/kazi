//! Session task browser. Keep only task IDs in the list so nested readers
//! can update the original receipt (for example, after a confirmed undo).
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::input::accepted_char;
use super::super::theme::{sanitize_terminal, Theme};
use super::super::transcript::{TaskReceipt, TaskStatus, Transcript};
use super::super::ui;
use super::super::Screen;
use super::{draw_shortcuts, Hit, Overlay};

#[derive(Clone, Debug, Default)]
pub struct Tasks {
    query: String,
    editing: bool,
    expanded: bool,
    ids: Vec<u64>,
    cursor: usize,
}

#[derive(Debug, PartialEq)]
pub(in crate::agent::tui) enum TaskAction {
    Close,
    Details(u64),
    Patch(u64),
    Export(u64),
}

fn one_line(text: &str) -> String {
    sanitize_terminal(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Screen {
    pub(in crate::agent::tui) fn open_tasks(&mut self, query: &str) {
        let mut tasks = Tasks {
            query: one_line(query),
            ..Tasks::default()
        };
        tasks.filter(&self.transcript);
        self.push_overlay(Overlay::Tasks(tasks));
    }

    pub(in crate::agent::tui) fn apply_task_action(&mut self, action: TaskAction) {
        match action {
            TaskAction::Close => self.close_overlay(),
            TaskAction::Details(id) => self.open_task_receipt(Some(id)),
            TaskAction::Patch(id) => self.open_task_patch(id, false),
            TaskAction::Export(id) if self.input.text.is_empty() && !self.busy => {
                self.close_overlay();
                self.focus_input();
                self.input.set_text(format!("/export task {id} "));
            }
            TaskAction::Export(_) => {}
        }
    }
}

impl Tasks {
    pub(in crate::agent::tui) fn refresh(&mut self, transcript: &Transcript) {
        let selected = self.ids.get(self.cursor).copied();
        self.filter(transcript);
        self.cursor = self
            .ids
            .iter()
            .position(|id| Some(*id) == selected)
            .unwrap_or(0);
    }

    fn filter(&mut self, transcript: &Transcript) {
        let needle = self.query.trim().to_lowercase();
        self.ids = transcript
            .task_receipts()
            .filter(|r| {
                if needle.is_empty() && !self.expanded && r.audit.superseded {
                    return false;
                }
                needle.is_empty()
                    || format!("#{}", r.id) == needle
                    || one_line(&r.goal).to_lowercase().contains(&needle)
            })
            .map(|r| r.id)
            .collect();
        self.cursor = 0;
    }

    pub(in crate::agent::tui) fn select(&mut self, index: usize) {
        self.cursor = index.min(self.ids.len().saturating_sub(1));
    }

    pub(in crate::agent::tui) fn step(&mut self, delta: isize) {
        self.select(self.cursor.saturating_add_signed(delta));
    }

    fn selected<'a>(&self, transcript: &'a Transcript) -> Option<&'a TaskReceipt> {
        transcript.task_receipt(*self.ids.get(self.cursor)?)
    }

    pub(in crate::agent::tui) fn paste(&mut self, text: &str, transcript: &Transcript) {
        self.editing = true;
        self.query.push_str(&one_line(text));
        self.filter(transcript);
    }

    pub(in crate::agent::tui) fn key(
        &mut self,
        key: KeyEvent,
        page: usize,
        transcript: &Transcript,
    ) -> Option<TaskAction> {
        match key.code {
            KeyCode::F(2) if key.modifiers.is_empty() => {
                self.expanded = !self.expanded;
                self.refresh(transcript);
            }
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-(page as isize)),
            KeyCode::PageDown => self.step(page as isize),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(usize::MAX),
            KeyCode::Esc if self.editing => self.editing = false,
            KeyCode::Esc => return Some(TaskAction::Close),
            KeyCode::Enter => {
                self.editing = false;
                return self.selected(transcript).map(|r| TaskAction::Details(r.id));
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.query.clear();
                self.filter(transcript);
            }
            KeyCode::Backspace => {
                self.editing = true;
                self.query.pop();
                self.filter(transcript);
            }
            KeyCode::Char('f') if key.modifiers == KeyModifiers::CONTROL => self.editing = true,
            code if self.editing => {
                self.query.push(accepted_char(&code, key.modifiers)?);
                self.filter(transcript);
            }
            _ if !key.modifiers.is_empty() => return None,
            KeyCode::Char('/') => self.editing = true,
            KeyCode::Char('d') => {
                return self
                    .selected(transcript)
                    .filter(|r| r.changes.is_some())
                    .map(|r| TaskAction::Patch(r.id))
            }
            KeyCode::Char('e') => {
                return self.selected(transcript).map(|r| TaskAction::Export(r.id))
            }
            _ => {}
        }
        None
    }

    fn keys(&self, screen: &Screen) -> String {
        if self.editing {
            return "Enter details · Ctrl+U clear · Esc finish filter".into();
        }
        let mut keys = vec!["/ filter"];
        if screen
            .transcript
            .task_receipts()
            .any(|r| r.audit.superseded)
        {
            keys.push(if self.expanded {
                "F2 group"
            } else {
                "F2 attempts"
            });
        }
        if let Some(receipt) = self.selected(&screen.transcript) {
            keys.push("Enter details");
            if receipt.changes.is_some() {
                keys.push("d diff");
            }
            if !screen.busy && screen.input.text.is_empty() {
                keys.push("e export");
            }
        }
        keys.push("Esc back");
        keys.join(" · ")
    }

    pub(in crate::agent::tui) fn shortcut(
        &self,
        hit: Hit,
        pos: Position,
        screen: &Screen,
    ) -> Option<KeyEvent> {
        if hit.feedback.is_some_and(|r| r.contains(pos)) {
            if !self.editing
                && self.query.is_empty()
                && pos.x < hit.area.x + 18
                && screen
                    .transcript
                    .task_receipts()
                    .any(|r| r.audit.superseded)
            {
                return Some(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
            }
            return Some(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        }
        ui::shortcut_event(hit.footer, screen.theme, &self.keys(screen), pos)
    }
}

fn task_row(receipt: &TaskReceipt, theme: Theme, selected: bool, width: usize) -> Line<'static> {
    let g = theme.glyphs;
    let (icon, color) = match &receipt.status {
        _ if receipt.audit.rewound => (g.open_circle, theme.dim),
        TaskStatus::Cancelled => (g.open_circle, theme.warn),
        TaskStatus::Failed(_) => (g.err, theme.err),
        TaskStatus::Completed if receipt.check_failed() => (g.err, theme.err),
        TaskStatus::Completed if receipt.command_warning() => (g.open_circle, theme.warn),
        TaskStatus::Completed if receipt.undone => (g.open_circle, theme.dim),
        TaskStatus::Completed => (g.ok, theme.ok),
    };
    let dim = if selected {
        Style::default()
    } else {
        Style::default().fg(theme.dim)
    };
    let mut line = Line::from(vec![
        Span::raw(if selected {
            format!(" {} ", g.prompt)
        } else {
            "   ".to_owned()
        }),
        Span::styled(format!("{icon} "), Style::default().fg(color)),
        Span::styled(format!("#{:<3} ", receipt.id), dim),
    ])
    .style(if selected {
        theme.selection()
    } else {
        theme.body()
    });
    let label = match &receipt.status {
        _ if receipt.audit.rewound => "rewound".into(),
        TaskStatus::Failed(_) => "failed".into(),
        TaskStatus::Cancelled => "cancelled".into(),
        _ if receipt.undone => "reverted".into(),
        _ if receipt.check_failed() => "check failed".into(),
        _ if receipt.command_warning() => receipt.command_summary(),
        _ => receipt.changes.as_ref().map_or(String::new(), |changes| {
            let count = changes.files.len();
            format!("{count} file{}", if count == 1 { "" } else { "s" })
        }),
    };
    let suffix = if width >= 44 {
        format!(" {label:>12} {:>6.1}s ", receipt.elapsed.as_secs_f64())
    } else {
        String::new()
    };
    let room = width.saturating_sub(line.width() + suffix.width());
    let title = match receipt.audit.retry_of {
        Some(id) => format!("Retry of #{id} · {}", one_line(&receipt.goal)),
        None if receipt.audit.superseded => format!("Earlier · {}", one_line(&receipt.goal)),
        None => one_line(&receipt.goal),
    };
    let goal = theme.clip(&title, room);
    let gap = room.saturating_sub(goal.width());
    line.push_span(goal);
    line.push_span(Span::styled(format!("{}{suffix}", " ".repeat(gap)), dim));
    line
}

fn summary(receipt: &TaskReceipt, theme: Theme) -> Line<'static> {
    let mut line = Line::styled(
        format!(" {}", receipt.changes_label()),
        Style::default().fg(theme.dim),
    );
    if let Some((added, removed)) = receipt.line_counts() {
        line.push_span(Span::styled(
            format!("  +{added}"),
            Style::default().fg(theme.add),
        ));
        line.push_span(Span::styled(
            format!(" -{removed}"),
            Style::default().fg(theme.del),
        ));
    }
    let (check, color) = match &receipt.check {
        Some(c) if c.passed => ("Check passed", theme.ok),
        Some(_) => ("Check failed", theme.err),
        None if receipt.audit.check_configured => ("Check not run", theme.faint),
        None => return line,
    };
    line.push_span(Span::styled(
        format!("   {check}"),
        Style::default().fg(color),
    ));
    line
}

pub(super) fn draw(frame: &mut Frame, area: Rect, screen: &Screen, panel: &Tasks) -> Option<Hit> {
    let theme = screen.theme;
    let count = panel.ids.len();
    let badge = if count == 0 {
        "0".to_owned()
    } else {
        format!("{} / {count}", panel.cursor + 1)
    };
    let page = ui::Collection::draw(
        frame,
        area,
        theme,
        ui::ListSpec {
            title: "Tasks",
            meta: &badge,
            filter: true,
            preview: 5,
            footer: u16::from(screen.menu_keys),
        },
    );
    if panel.editing {
        ui::draw_field(
            frame,
            page.query,
            theme,
            "Filter",
            &panel.query,
            "Task goal or #number",
        );
    } else {
        let hint = if panel.query.is_empty() {
            if screen
                .transcript
                .task_receipts()
                .any(|r| r.audit.superseded)
            {
                if panel.expanded {
                    "F2 group attempts · / filter"
                } else {
                    "F2 show attempts · / filter"
                }
            } else {
                "/ Filter by goal or #number"
            }
        } else {
            &panel.query
        };
        frame.render_widget(
            Line::styled(
                format!(" {hint}"),
                Style::default().fg(theme.dim).bg(theme.header_bg),
            ),
            page.query,
        );
    }
    let choices = ui::Choices::new(
        page.list,
        panel.cursor,
        count,
        screen.transcript.task_receipts().count(),
    );
    if count == 0 {
        let msg = if screen.transcript.last_task_receipt().is_none() {
            " No finished tasks in this session"
        } else {
            " No matching tasks"
        };
        frame.render_widget(Line::styled(msg, theme.body()), ui::row(page.list, 0));
    }
    for (i, id) in panel
        .ids
        .iter()
        .enumerate()
        .skip(choices.first)
        .take(choices.shown)
    {
        if let Some(receipt) = screen.transcript.task_receipt(*id) {
            frame.render_widget(
                task_row(
                    receipt,
                    theme,
                    i == panel.cursor,
                    usize::from(page.list.width),
                ),
                choices.row(i),
            );
        }
    }
    if let Some(receipt) = panel
        .selected(&screen.transcript)
        .filter(|_| !page.detail.is_empty())
    {
        let mut lines = Vec::new();
        let w = usize::from(page.detail.width);
        let ink = match receipt.status {
            TaskStatus::Failed(_) => theme.err,
            TaskStatus::Cancelled => theme.warn,
            _ if receipt.check_failed() => theme.err,
            _ if receipt.command_warning() => theme.warn,
            _ => theme.accent,
        };
        lines.push(Line::styled(
            format!("Task #{}  {}", receipt.id, receipt.outcome()),
            Style::default().fg(ink).add_modifier(Modifier::BOLD),
        ));
        if page.split {
            lines.push(Line::default());
            for part in super::wrap_identifier(&one_line(&receipt.goal), w, 4) {
                lines.push(Line::styled(part, theme.body()));
            }
            lines.push(Line::default());
        }
        lines.push(summary(receipt, theme));
        let commands = receipt.command_summary();
        if !commands.is_empty() {
            let ink = if receipt.command_warning() {
                theme.warn
            } else {
                theme.dim
            };
            for part in super::wrap_identifier(&commands, w, 2) {
                lines.push(Line::styled(part, Style::default().fg(ink)));
            }
        }
        if let Some(failure) = receipt.status.failure() {
            for part in super::wrap_identifier(&one_line(&failure.reason), w, 3) {
                lines.push(Line::styled(part, Style::default().fg(theme.dim)));
            }
        } else if let Some(changes) = &receipt.changes {
            for file in changes.files.iter().take(5) {
                let path = one_line(&file.path.to_string_lossy());
                lines.push(Line::styled(
                    super::super::composer::directory_label(&path, w, theme.ascii()),
                    Style::default().fg(theme.dim),
                ));
            }
        }
        frame.render_widget(Paragraph::new(lines), page.detail);
    }
    draw_shortcuts(frame, page.footer, theme, &panel.keys(screen));
    Some(Hit::choices(
        choices,
        page.footer,
        (!page.query.is_empty()).then_some(page.query),
    ))
}
