use std::collections::VecDeque;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::input::{accepted_char, Input};
use super::super::state::{FollowUp, Progress};
use super::super::theme::{sanitize_terminal, Theme};
use super::super::Screen;
use super::{centred, clear_block, draw_shortcuts, window, Hit};

#[derive(Clone, Debug, Default)]
pub struct Queue {
    pub cursor: usize,
    pub editor: Option<Input>,
}

impl Queue {
    fn actions(&self, paused: bool, empty: bool) -> &'static str {
        if let Some(input) = &self.editor {
            if input.text.trim().is_empty() {
                "Empty task · Esc cancel"
            } else {
                "Enter save · Ctrl+J newline · Esc cancel"
            }
        } else if empty {
            "Esc close"
        } else if paused {
            "Enter edit · p resume · t use current · Esc close"
        } else {
            "Enter edit · p pause · t use current · Esc close"
        }
    }

    pub fn shortcut(
        &self,
        hit: Hit,
        position: Position,
        theme: Theme,
        paused: bool,
        empty: bool,
    ) -> Option<KeyEvent> {
        if !hit.footer.contains(position) {
            return None;
        }
        let text = if position.y == hit.footer.y {
            self.actions(paused, empty)
        } else {
            REORDER
        };
        let key = super::shortcut_at(hit.footer, theme, text, position.x)?;
        let code = match key.as_str() {
            "Enter" => KeyCode::Enter,
            "Esc" => KeyCode::Esc,
            "p" => KeyCode::Char('p'),
            "t" => KeyCode::Char('t'),
            "Delete" => KeyCode::Delete,
            "Ctrl+J" => return Some(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            "Shift+Up" => return Some(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)),
            "Shift+Down" => return Some(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)),
            _ => return None,
        };
        Some(KeyEvent::new(code, KeyModifiers::NONE))
    }

    pub fn select(&mut self, index: usize) {
        if self.editor.is_none() {
            self.cursor = index;
        }
    }

    pub fn step(&mut self, delta: isize, count: usize) {
        self.select(
            self.cursor
                .saturating_add_signed(delta)
                .min(count.saturating_sub(1)),
        );
    }

    pub fn key(
        &mut self,
        key: KeyEvent,
        tasks: &mut VecDeque<FollowUp>,
        paused: &mut bool,
    ) -> bool {
        if let Some(input) = self.editor.as_mut() {
            match key.code {
                KeyCode::Esc => self.editor = None,
                KeyCode::Enter if !input.text.trim().is_empty() => {
                    tasks[self.cursor].text = std::mem::take(&mut input.text);
                    tasks[self.cursor].progress = Progress::Pending;
                    tasks[self.cursor].last_attempt = None;
                    self.editor = None;
                }
                KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL => input.newline(),
                KeyCode::Backspace => input.backspace(),
                KeyCode::Delete => input.delete(),
                KeyCode::Left => input.left(),
                KeyCode::Right => input.right(),
                KeyCode::Up => input.up(),
                KeyCode::Down => input.down(),
                KeyCode::Home => input.home_line(),
                KeyCode::End => input.end_line(),
                code => {
                    if let Some(ch) = accepted_char(&code, key.modifiers) {
                        input.insert(ch);
                    }
                }
            }
            return false;
        }
        match key.code {
            KeyCode::Esc => return true,
            _ if tasks.is_empty() => {}
            KeyCode::Up | KeyCode::Down => {
                let previous = self.cursor;
                self.step(if key.code == KeyCode::Up { -1 } else { 1 }, tasks.len());
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    tasks.swap(previous, self.cursor);
                }
            }
            KeyCode::Enter => {
                let mut editor = Input::default();
                editor.set_text(tasks[self.cursor].text.clone());
                self.editor = Some(editor);
            }
            KeyCode::Delete if key.kind == KeyEventKind::Press => {
                tasks.remove(self.cursor);
                self.step(0, tasks.len());
                if tasks.is_empty() {
                    *paused = false;
                }
            }
            KeyCode::Char('p') if key.kind == KeyEventKind::Press => {
                *paused = !*paused;
                return !*paused;
            }
            _ => {}
        }
        false
    }
}

#[test]
fn edit_cancel_reorder_pause_resume_and_remove() {
    let mut panel = Queue::default();
    let mut tasks = VecDeque::from([FollowUp::from("first"), FollowUp::from("second")]);
    let mut paused = false;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    panel.key(
        KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT),
        &mut tasks,
        &mut paused,
    );
    assert_eq!(tasks[0].text, "second");
    assert_eq!(panel.cursor, 1);
    panel.key(key(KeyCode::Enter), &mut tasks, &mut paused);
    panel.key(key(KeyCode::Backspace), &mut tasks, &mut paused);
    panel.key(key(KeyCode::Esc), &mut tasks, &mut paused);
    assert_eq!(tasks[1].text, "first");
    panel.key(key(KeyCode::Enter), &mut tasks, &mut paused);
    panel.key(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        &mut tasks,
        &mut paused,
    );
    panel.key(key(KeyCode::Char('好')), &mut tasks, &mut paused);
    panel.key(key(KeyCode::Enter), &mut tasks, &mut paused);
    assert_eq!(tasks[1].text, "first\n好");
    assert!(!panel.key(key(KeyCode::Char('p')), &mut tasks, &mut paused));
    assert!(paused);
    assert!(panel.key(key(KeyCode::Char('p')), &mut tasks, &mut paused));
    assert!(!paused);
    paused = true;
    panel.key(key(KeyCode::Delete), &mut tasks, &mut paused);
    assert_eq!(panel.cursor, 0);
    assert_eq!(tasks[0].text, "second");
    panel.key(key(KeyCode::Delete), &mut tasks, &mut paused);
    assert!(tasks.is_empty() && !paused);
    panel.key(key(KeyCode::Enter), &mut tasks, &mut paused);
    assert!(panel.editor.is_none());
    assert!(panel.key(key(KeyCode::Esc), &mut tasks, &mut paused));
}

const REORDER: &str = "Shift+Up earlier · Shift+Down later · Delete remove";

pub(super) fn draw(frame: &mut Frame, area: Rect, screen: &Screen, panel: &Queue) -> Option<Hit> {
    let theme = screen.theme;
    let count = screen.queued.len();
    let state = if screen.queue_paused {
        "Paused"
    } else {
        "Held while open"
    };
    let editing = panel.editor.is_some();
    let storage = if screen.state.persist_queue {
        " · saved"
    } else {
        ""
    };
    let badge = format!("{count} · {state}{storage}");
    let height = if editing {
        15
    } else {
        count.clamp(3, 12) as u16 + 7
    };
    let rect = centred(area, 92, height.min(area.height.saturating_sub(2)));
    clear_block(
        frame,
        rect,
        theme,
        if editing { "Edit follow-up" } else { "Queue" },
        Some(&badge),
    );
    if rect.height < 6 || rect.width < 10 {
        return None;
    }
    let width = rect.width - 4;
    let row = |index| Rect::new(rect.x + 2, rect.y + index, width, 1);
    let target = screen
        .queued
        .get(panel.cursor)
        .and_then(|q| q.target.as_ref());
    let model = target.map_or_else(
        || {
            screen
                .active_model_id()
                .unwrap_or_else(|| screen.provider_model.clone())
        },
        |t| {
            sanitize_terminal(&format!(
                "{} · {} · {} · {}",
                t.model, t.preset, t.permission, t.cwd
            ))
        },
    );
    let model_lines = super::wrap_identifier(&format!("To  {model}"), width as usize, 2);
    let model_rows = model_lines
        .len()
        .min(rect.height.saturating_sub(5) as usize);
    for (index, line) in model_lines.iter().take(model_rows).enumerate() {
        frame.render_widget(
            Paragraph::new(line.as_str()).style(Style::default().fg(theme.accent)),
            row(1 + index as u16),
        );
    }
    let top = 1 + model_rows as u16;
    let footer_rows = if rect.height >= 8 && !editing && count > 0 {
        2
    } else {
        1
    };
    let bottom = rect.height - 1 - footer_rows;
    let available = usize::from(bottom - top);
    let footer = Rect {
        height: footer_rows,
        ..row(bottom)
    };
    let hit = Hit {
        area: Rect::default(),
        start: 0,
        shown: 0,
        feedback: None,
        footer,
    };
    draw_shortcuts(
        frame,
        row(bottom),
        theme,
        panel.actions(screen.queue_paused, count == 0),
    );
    if footer_rows == 2 {
        draw_shortcuts(frame, row(bottom + 1), theme, REORDER);
    }
    if let Some(input) = &panel.editor {
        let (lines, caret, column) = input.visual_rows(usize::from(width - 1));
        let first = (caret + 1).saturating_sub(available);
        for (index, line) in lines.iter().skip(first).take(available).enumerate() {
            frame.render_widget(
                Paragraph::new(line.as_str()).style(theme.body()),
                row(top + index as u16),
            );
        }
        frame.set_cursor_position(Position::new(
            rect.x + 2 + (column as u16).min(width - 1),
            rect.y + top + (caret - first) as u16,
        ));
        return Some(hit);
    }
    if count == 0 {
        frame.render_widget(
            Paragraph::new("No follow-ups queued").style(theme.body()),
            row(top),
        );
        return Some(hit);
    }
    let (start, shown) = window(panel.cursor, count, available);
    for (index, task) in screen.queued.iter().enumerate().skip(start).take(shown) {
        let selected = index == panel.cursor;
        let marker = if selected { theme.glyphs.prompt } else { " " };
        let text = sanitize_terminal(&task.text).replace('\n', " / ");
        let status = match task.progress {
            Progress::Failed => "Failed · ",
            Progress::Interrupted | Progress::Running => "Interrupted · ",
            Progress::Pending => "",
        };
        let line = format!("{marker} {}. {status}{text}", index + 1);
        let style = if selected {
            theme.selection()
        } else {
            theme.body()
        };
        frame.render_widget(
            Paragraph::new(Line::styled(super::clip(&line, width as usize), style)),
            row(top + (index - start) as u16),
        );
    }
    Some(Hit {
        area: Rect {
            height: shown as u16,
            ..row(top)
        },
        start,
        shown,
        ..hit
    })
}
