//! Session task browser. Keep only task IDs in the list so nested readers
//! can update the original receipt (for example, after a confirmed undo).
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::input::accepted_char;
use super::super::theme::{sanitize_terminal, Theme};
use super::super::transcript::{TaskReceipt, TaskStatus, Transcript};
use super::super::Screen;
use super::{
    centred, clear_block, clip, draw_shortcuts, list::draw_filter_bar, window, Hit, Overlay,
};

#[derive(Clone, Debug, Default)]
pub struct Tasks {
    query: String,
    editing: bool,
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
        let code = if hit.feedback.is_some_and(|r| r.contains(pos)) {
            return Some(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        } else if hit.footer.contains(pos) {
            match super::shortcut_at(hit.footer, screen.theme, &self.keys(screen), pos.x)?.as_str()
            {
                "Esc" => KeyCode::Esc,
                "Enter" => KeyCode::Enter,
                "Ctrl+U" => return Some(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
                key => KeyCode::Char(key.chars().next()?),
            }
        } else {
            return None;
        };
        Some(KeyEvent::new(code, KeyModifiers::NONE))
    }
}

fn task_row(receipt: &TaskReceipt, theme: Theme, selected: bool, width: usize) -> Line<'static> {
    let g = theme.glyphs;
    let (icon, color) = match &receipt.status {
        TaskStatus::Cancelled => (g.open_circle, theme.warn),
        TaskStatus::Failed(_) => (g.err, theme.err),
        TaskStatus::Completed if receipt.check_failed() => (g.err, theme.err),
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
        TaskStatus::Failed(_) => "failed".into(),
        TaskStatus::Cancelled => "cancelled".into(),
        _ if receipt.undone => "reverted".into(),
        _ if receipt.check_failed() => "check failed".into(),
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
    let goal = clip(&one_line(&receipt.goal), room);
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
        None => ("Check not run", theme.faint),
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
    let height = (screen.transcript.task_receipts().take(14).count().max(4) + 8) as u16;
    let rect = centred(area, 96, height);
    let badge = if count == 0 {
        "0".to_owned()
    } else {
        format!("{} / {count}", panel.cursor + 1)
    };
    clear_block(frame, rect, theme, "Tasks", Some(&badge));
    let inner = rect.inner(Margin::new(1, 1));
    if inner.is_empty() {
        return None;
    }
    let row = |y| Rect {
        y,
        height: 1,
        ..inner
    };
    let filter = if inner.height >= 4 { 2 } else { 0 };
    let preview = if inner.height >= 8 { 3 } else { 0 };
    if filter > 0 {
        if panel.editing {
            draw_filter_bar(
                frame,
                inner,
                theme,
                "Filter",
                &panel.query,
                "Task goal or #number",
            );
        } else {
            let hint = if panel.query.is_empty() {
                "/ Filter by goal or #number"
            } else {
                &panel.query
            };
            frame.render_widget(
                Paragraph::new(format!(" {hint}"))
                    .style(Style::default().fg(theme.dim).bg(theme.header_bg)),
                row(inner.y),
            );
        }
    }
    let footer = row(inner.bottom() - 1);
    let list = Rect {
        y: inner.y + filter,
        height: inner.height - 1 - filter - preview,
        ..inner
    };
    let (start, shown) = window(panel.cursor, count, list.height as usize);
    if count == 0 && list.height > 0 {
        let msg = if screen.transcript.last_task_receipt().is_none() {
            " No finished tasks in this session"
        } else {
            " No matching tasks"
        };
        frame.render_widget(Paragraph::new(msg).style(theme.body()), row(list.y));
    }
    for (offset, id) in panel.ids.iter().skip(start).take(shown).enumerate() {
        if let Some(receipt) = screen.transcript.task_receipt(*id) {
            let line = task_row(
                receipt,
                theme,
                start + offset == panel.cursor,
                inner.width as usize,
            );
            frame.render_widget(Paragraph::new(line), row(list.y + offset as u16));
        }
    }
    if let Some(receipt) = panel.selected(&screen.transcript).filter(|_| preview > 0) {
        let rule = theme.glyphs.hbar.repeat(inner.width as usize);
        frame.render_widget(
            Paragraph::new(rule).style(Style::default().fg(theme.border)),
            row(list.bottom()),
        );
        let title = format!(" {}   {}", receipt.outcome(), one_line(&receipt.goal));
        frame.render_widget(
            Paragraph::new(clip(&title, inner.width as usize))
                .style(theme.body().add_modifier(Modifier::BOLD)),
            row(list.bottom() + 1),
        );
        frame.render_widget(
            Paragraph::new(summary(receipt, theme)),
            row(list.bottom() + 2),
        );
    }
    draw_shortcuts(frame, footer, theme, &panel.keys(screen));
    Some(Hit {
        area: list,
        start,
        shown,
        feedback: (filter > 0).then(|| row(inner.y)),
        footer,
    })
}
