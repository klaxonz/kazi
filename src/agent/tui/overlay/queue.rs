use std::cell::Cell;
use std::collections::VecDeque;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::input::Input;
use super::super::mentions::{self, Mentions};
use super::super::state::FollowUp;
use super::super::state::Progress;
use super::super::theme::sanitize_terminal;
use super::super::ui;
use super::super::Screen;
use super::{draw_shortcuts, Hit};

#[derive(Clone, Debug, Default)]
pub struct Queue {
    pub cursor: usize,
    pub editor: Option<Input>,
    pub budget: Cell<usize>,
    pub(in crate::agent::tui) files: Mentions,
    pub(in crate::agent::tui) file_index: Cell<usize>,
    pub(in crate::agent::tui) files_hidden: bool,
    pub(in crate::agent::tui) file_hit: Cell<Option<(Rect, usize)>>,
    pub removed: Vec<(usize, FollowUp)>,
}

impl Queue {
    pub(in crate::agent::tui) fn editing_item(index: usize, item: &FollowUp) -> Self {
        let mut editor = Input::default();
        editor.text.clone_from(&item.text);
        editor.attachments = item.attachments.clone();
        editor.cursor = editor.chars_len();
        Self {
            cursor: index,
            editor: Some(editor),
            ..Default::default()
        }
    }

    fn choices(&self) -> Option<&[String]> {
        if self.files_hidden {
            return None;
        }
        self.files.choices(self.editor.as_ref()?)
    }

    pub(in crate::agent::tui) fn choosing_file(&self) -> bool {
        self.choices().is_some()
    }

    fn choose_file(&mut self, key: KeyEvent) -> bool {
        let Some(rows) = self.choices() else {
            return false;
        };
        let count = rows.len();
        let current = self.file_index.get().min(count - 1);
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Esc if plain => {
                self.files_hidden = true;
                self.file_hit.set(None);
                return true;
            }
            KeyCode::Enter if plain => {}
            KeyCode::Right
                if plain
                    && self
                        .editor
                        .as_ref()
                        .is_some_and(|e| e.cursor == e.chars_len()) => {}
            KeyCode::Tab if plain && count == 1 => {}
            KeyCode::Tab | KeyCode::Down if plain => {
                self.file_index.set((current + 1) % count);
                return true;
            }
            _ if (plain && key.code == KeyCode::Up) || super::super::shortcuts::backtab(key) => {
                self.file_index.set((current + count - 1) % count);
                return true;
            }
            _ => return false,
        }
        if key.kind == KeyEventKind::Press {
            let row = rows[current].clone();
            if let Some(editor) = &mut self.editor {
                editor.insert_mention(&row);
            }
        }
        self.file_index.set(0);
        self.file_hit.set(None);
        true
    }

    // Drawing and mouse hit testing must use the same actions, including
    // boundaries where only one direction of movement is possible.
    fn actions(&self, screen: &Screen) -> Vec<&'static str> {
        if let Some(input) = &self.editor {
            if self.choosing_file() {
                return vec!["Enter insert · Tab next · Esc hide"];
            }
            let mut actions = vec![if input.text.trim().is_empty()
                && input.attachments.shots.is_empty()
            {
                "Ctrl+J new line · Esc cancel"
            } else {
                "Enter save · Ctrl+J new line · Esc cancel"
            }];
            if let Some(folded) = input.folded() {
                actions.push(if folded {
                    "F8 show paste · F7 expand"
                } else if input.expanded {
                    "F8 fold paste · F7 shrink"
                } else {
                    "F8 fold paste · F7 expand"
                });
            } else if input.expanded {
                actions.push("F7 shrink");
            } else if screen.menu_keys || input.text.contains('@') {
                actions.push("F7 expand · Tab complete path");
            }
            return actions;
        }
        let Some(item) = screen.queued.get(self.cursor) else {
            return vec![if self.removed.is_empty() {
                "Esc close"
            } else {
                "Ctrl+Z undo removal · Esc close"
            }];
        };
        let current = screen.target();
        let changed = |item: &FollowUp| item.target.as_ref().is_some_and(|t| t != &current);
        let head = &screen.queued[0];
        let first = if !screen.queue_paused {
            "p pause · Enter edit · Delete remove · Esc close"
        } else if self.cursor != 0 && (changed(head) || head.progress != Progress::Pending) {
            "p review #1 · Enter edit · Delete remove · Esc close"
        } else if changed(head) {
            "Enter edit · Delete remove · Esc close"
        } else if head.progress != Progress::Pending {
            "p retry #1 · Enter edit · Delete remove · Esc close"
        } else {
            "p resume · Enter edit · Delete remove · Esc close"
        };
        let mut rows = vec![first];
        if !self.removed.is_empty() {
            rows.push("Ctrl+Z undo removal");
        }
        if changed(item) {
            rows.push("t use current settings for this message");
        }
        if screen.queued.len() > 1 {
            rows.push(if self.cursor == 0 {
                "Down next · Shift+Down move down"
            } else if self.cursor + 1 == screen.queued.len() {
                "Up previous · Shift+Up move up"
            } else {
                "Shift+Up move up · Shift+Down move down"
            });
        }
        rows
    }

    pub fn shortcut(&self, hit: Hit, position: Position, screen: &Screen) -> Option<KeyEvent> {
        if let Some((area, start)) = self
            .file_hit
            .get()
            .filter(|(area, _)| area.contains(position))
        {
            let index = start + usize::from(position.y - area.y);
            self.choices()?.get(index)?;
            self.file_index.set(index);
            return Some(KeyCode::Enter.into());
        }
        ui::shortcut_event(
            hit.footer,
            screen.theme,
            &self.actions(screen).join("\n"),
            position,
        )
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
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if self.choose_file(key) {
            return false;
        }
        if let Some(input) = self.editor.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    // A subsequent Esc only closes the panel. Never let a
                    // cancelled edit start the old version implicitly.
                    *paused = true;
                    self.editor = None;
                }
                code if super::super::input::is_newline(code, key.modifiers) => input.newline(),
                KeyCode::Enter
                    if key.kind == KeyEventKind::Press
                        && key.modifiers.is_empty()
                        && (!input.text.trim().is_empty()
                            || !input.attachments.shots.is_empty()) =>
                {
                    let Some(item) = tasks.get_mut(self.cursor) else {
                        return false;
                    };
                    if input.text.trim().is_empty() {
                        input.text = "See attached images.".into();
                    }
                    let shots = &input.attachments.shots;
                    let changed = item.screenshots != shots.len()
                        || item
                            .attachments
                            .shots
                            .iter()
                            .zip(shots)
                            .any(|(a, b)| !std::sync::Arc::ptr_eq(a, b));
                    item.attachments = input.attachments.clone();
                    item.screenshots = item.attachments.shots.len();
                    if changed || item.text != input.text {
                        item.text = std::mem::take(&mut input.text);
                        item.progress = Progress::Pending;
                        item.edited_from = item.last_attempt.take().or(item.edited_from);
                    }
                    self.editor = None;
                }
                KeyCode::F(7) if key.kind == KeyEventKind::Press => input.toggle_expanded(),
                KeyCode::F(8) if key.kind == KeyEventKind::Press => {
                    input.toggle_fold();
                }
                KeyCode::Tab if key.modifiers.is_empty() => self.files_hidden = false,
                _ => input.edit_key(key, self.budget.get().max(1), false),
            }
            if self.editor.is_none() {
                self.files = Mentions::default();
                self.files_hidden = false;
                self.file_index.set(0);
                self.file_hit.set(None);
            }
            return false;
        }
        match key.code {
            KeyCode::Esc => return true,
            KeyCode::Char('z')
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::CONTROL =>
            {
                if let Some((index, item)) = self.removed.pop() {
                    self.cursor = index.min(tasks.len());
                    tasks.insert(self.cursor, item);
                    *paused = true;
                }
            }
            _ if tasks.is_empty() => {}
            KeyCode::Up | KeyCode::Down => {
                let previous = self.cursor;
                self.step(if key.code == KeyCode::Up { -1 } else { 1 }, tasks.len());
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    tasks.swap(previous, self.cursor);
                }
            }
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                self.editor = Self::editing_item(self.cursor, &tasks[self.cursor]).editor;
            }
            KeyCode::Delete if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                if let Some(item) = tasks.remove(self.cursor) {
                    self.removed.push((self.cursor, item));
                }
                self.step(0, tasks.len());
                if tasks.is_empty() {
                    *paused = false;
                }
            }
            KeyCode::Char('p') if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                if *paused && self.cursor != 0 && tasks[0].progress != Progress::Pending {
                    self.cursor = 0;
                    return false;
                }
                *paused = !*paused;
                return !*paused;
            }
            _ => {}
        }
        if tasks
            .front()
            .is_some_and(|item| item.progress != Progress::Pending)
        {
            *paused = true;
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
    panel.key(key(KeyCode::Enter), &mut tasks, &mut paused);
    panel.key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
        &mut tasks,
        &mut paused,
    );
    assert_eq!(panel.editor.as_ref().unwrap().text, "first\n好\n");
    assert_eq!(tasks[1].text, "first\n好");
    panel.key(key(KeyCode::Esc), &mut tasks, &mut paused);
    assert!(
        paused,
        "cancelling an edit holds the queue until explicit resume"
    );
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

pub(super) fn draw(frame: &mut Frame, area: Rect, screen: &Screen, panel: &Queue) -> Option<Hit> {
    panel.file_hit.set(None);
    let theme = screen.theme;
    let count = screen.queued.len();
    if area.width < 12 || area.height < 4 {
        return None;
    }
    let actions = if screen.menu_keys || panel.editor.is_some() || !panel.removed.is_empty() {
        panel.actions(screen)
    } else {
        Vec::new()
    };
    let current = screen.target();
    let target = screen
        .queued
        .get(panel.cursor)
        .and_then(|q| q.target.as_ref())
        .unwrap_or(&current);
    let changed = count > 0 && target != &current;
    let state = if count == 0 {
        ""
    } else if screen.queue_paused {
        "Paused"
    } else if screen
        .queued
        .front()
        .and_then(|item| item.target.as_ref())
        .is_some_and(|t| t != &current)
    {
        "Check message 1"
    } else if screen.busy {
        "After current task"
    } else {
        "Starts on close"
    };
    let title = if panel.editor.is_some() {
        format!("Edit message {} of {count}", panel.cursor + 1)
    } else if count == 0 {
        "Queue".into()
    } else {
        format!("Queue ({count})")
    };
    let page = ui::Collection::draw(
        frame,
        area,
        theme,
        ui::ListSpec {
            title: &title,
            meta: state,
            filter: false,
            preview: if count == 0 || panel.editor.as_ref().is_some_and(|e| e.expanded) {
                0
            } else if changed {
                8
            } else {
                5
            },
            footer: actions.len() as u16,
        },
    );
    let mut list = page.list;
    if let Some(files) = panel.choices().filter(|_| list.height >= 3) {
        let height = (files.len() as u16).min(6).min(list.height - 2);
        let area = ui::bottom(list, height + 1);
        list.height -= area.height;
        let index = panel.file_index.get().min(files.len() - 1);
        let (first, shown) = ui::window(index, files.len(), height as usize);
        let count = format!("{} / {}", index + 1, files.len());
        ui::section(
            frame,
            ui::inset(ui::row(area, 0), 1),
            theme,
            "Files",
            &count,
        );
        let choices = ui::band(area, 1, shown as u16);
        let width = usize::from(choices.width);
        let room = width.saturating_sub(4);
        for (offset, file) in files.iter().skip(first).take(shown).enumerate() {
            let label = mentions::label(file, files, room, theme.glyphs.ellipsis);
            let line = ui::list_row(&label, "", room, first + offset == index, width, theme);
            frame.render_widget(line, ui::row(choices, offset as u16));
        }
        panel.file_hit.set(Some((choices, first)));
    }
    let width = page.detail.width.max(6);
    let editor = panel.editor.as_ref().map(|input| {
        let budget = usize::from(list.width.saturating_sub(5)).max(1);
        panel.budget.set(budget);
        input.visual_rows(budget)
    });
    let ascii = theme.glyphs.prompt == ">";
    let sep = if ascii { " | " } else { " · " };
    let mut details = Vec::new();
    if count > 0 {
        if editor.is_none() && panel.cursor == 0 && screen.queued[0].progress != Progress::Pending {
            details.push((
                "Retrying #1 may repeat work. Only #1 will run.".into(),
                theme.warn,
            ));
        }
        if target == &current {
            let settings =
                sanitize_terminal(&format!("{}{sep}{}", target.effort, target.permission));
            let room = usize::from(width).saturating_sub(settings.width() + sep.width());
            let model = super::list::clip_middle(
                &sanitize_terminal(&target.model),
                room,
                theme.glyphs.ellipsis,
            );
            details.push((format!("{model}{sep}{settings}"), theme.dim));
        } else {
            // Retargeting can change permissions. Show both values before t.
            details.push(("Queued settings -> current settings".into(), theme.warn));
            for (field, old, new) in [
                ("Model", &target.model, &current.model),
                ("Reasoning", &target.effort, &current.effort),
                ("Output", &target.output, &current.output),
                ("Permission", &target.permission, &current.permission),
                ("Folder", &target.cwd, &current.cwd),
            ] {
                if old != new {
                    let budget = usize::from(width.saturating_sub(16));
                    let clip = |value: &str, room| {
                        super::list::clip_middle(
                            &sanitize_terminal(value),
                            room,
                            theme.glyphs.ellipsis,
                        )
                    };
                    let old = clip(old, (budget / 2).max(budget.saturating_sub(new.width())));
                    let new = clip(new, budget.saturating_sub(old.width()));
                    details.push((format!("{field:<12}{old} -> {new}"), theme.text));
                }
            }
        }
    }
    let mut detail = page.detail;
    if !detail.is_empty() && page.split {
        let heading = format!("Message {} of {count}", panel.cursor + 1);
        frame.render_widget(
            Line::styled(heading, theme.heading_style()),
            ui::row(detail, 0),
        );
        detail = ui::band(detail, 2, detail.height);
    }
    let notes = details.len() as u16;
    for (index, (text, color)) in details.into_iter().enumerate() {
        frame.render_widget(
            Line::styled(text, Style::default().fg(color)),
            ui::row(detail, index as u16),
        );
    }
    if let Some(item) = screen
        .queued
        .get(panel.cursor)
        .filter(|_| page.split && editor.is_none())
    {
        let text = sanitize_terminal(&item.text);
        let target = ui::band(detail, notes + 1, detail.height);
        frame.render_widget(
            Paragraph::new(text).wrap(ratatui::widgets::Wrap { trim: false }),
            target,
        );
    }
    let footer = page.footer;
    for (i, text) in actions.iter().enumerate() {
        draw_shortcuts(frame, ui::row(footer, i as u16), theme, text);
    }
    let hit = Hit {
        area: Rect::default(),
        step: 1,
        start: 0,
        shown: 0,
        feedback: None,
        footer,
    };
    if list.is_empty() {
        return Some(hit);
    }
    if let Some((lines, caret, column)) = editor {
        ui::surface(frame, list, theme, ui::Role::Field);
        ui::rail(frame, list, theme, theme.accent);
        let inner = ui::inset(list, 2);
        let first = (caret + 1).saturating_sub(usize::from(inner.height));
        if panel
            .editor
            .as_ref()
            .is_some_and(|input| input.text.is_empty())
        {
            frame.render_widget(
                Line::styled(" Type a message", Style::default().fg(theme.faint)),
                ui::row(inner, 0),
            );
        }
        for (index, line) in lines
            .iter()
            .skip(first)
            .take(inner.height as usize)
            .enumerate()
        {
            if !line.is_empty() {
                frame.render_widget(
                    Line::styled(line.as_str(), theme.body()),
                    ui::row(inner, index as u16),
                );
            }
        }
        frame.set_cursor_position(Position::new(
            inner.x + (column as u16).min(inner.width.saturating_sub(1)),
            inner.y + (caret - first) as u16,
        ));
        return Some(Hit {
            area: inner,
            start: first,
            shown: lines
                .len()
                .saturating_sub(first)
                .min(usize::from(inner.height)),
            ..hit
        });
    }
    if count == 0 {
        frame.render_widget(Line::styled(" Queue empty", theme.body()), ui::row(list, 0));
        return Some(hit);
    }
    let window = ui::Choices::new(list, panel.cursor, count, count);
    for (index, task) in screen
        .queued
        .iter()
        .enumerate()
        .skip(window.first)
        .take(window.shown)
    {
        let selected = index == panel.cursor;
        let text = sanitize_terminal(&task.text).replace('\n', " / ");
        let status = task.progress.label().unwrap_or_default();
        let label = format!("{}. {text}", index + 1);
        let w = usize::from(list.width);
        let left = w.saturating_sub(if status.is_empty() {
            4
        } else {
            status.width() + 6
        });
        frame.render_widget(
            ui::list_row(&label, status, left, selected, w, theme),
            window.row(index),
        );
    }
    Some(Hit::choices(window, footer, None))
}

#[test]
fn editing_a_failed_item_only_resets_the_attempt_after_a_real_change() {
    let mut screen = crate::agent::tui::tests::test_screen();
    screen.enqueue("first".into());
    screen.enqueue("second".into());
    let item = &mut screen.queued[1];
    item.progress = Progress::Failed;
    item.last_attempt = Some(7);
    let target = item.target.clone();
    let mut queue = Queue::editing_item(1, item);
    let mut paused = true;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    queue.key(key(KeyCode::Enter), &mut screen.queued, &mut paused);
    assert_eq!(screen.queued[1].last_attempt, Some(7));
    assert_eq!(screen.queued[1].progress, Progress::Failed);
    queue.key(key(KeyCode::Enter), &mut screen.queued, &mut paused);
    queue.key(
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        &mut screen.queued,
        &mut paused,
    );
    queue.key(key(KeyCode::Enter), &mut screen.queued, &mut paused);
    assert!(queue.editor.is_some());
    assert_eq!(screen.queued[1].text, "second");
    queue.key(key(KeyCode::Char('p')), &mut screen.queued, &mut paused);
    queue.key(key(KeyCode::Enter), &mut screen.queued, &mut paused);
    assert_eq!(screen.queued[0].text, "first");
    assert_eq!(screen.queued[1].text, "p");
    assert_eq!(screen.queued[1].target, target);
    assert_eq!(screen.queued[1].progress, Progress::Pending);
    assert_eq!(screen.queued[1].last_attempt, None);
    assert!(paused);
}

#[test]
fn queue_file_chooser_uses_the_clicked_path_and_does_not_save_on_selection() {
    use crate::agent::tui::tests::{frame_rows, test_screen};
    use ratatui::{backend::TestBackend, Terminal};

    for (width, height) in [(40, 16), (80, 24), (120, 34)] {
        let mut screen = test_screen();
        screen.enqueue("检查 @settings".into());
        let mut panel = Queue::editing_item(0, &screen.queued[0]);
        panel.files.sample(
            panel.editor.as_ref().unwrap(),
            &["a/settings.rs", "测试 文件/settings.rs"],
        );
        let press = |panel: &mut Queue, screen: &mut Screen, code| {
            panel.key(
                KeyEvent::new(code, KeyModifiers::NONE),
                &mut screen.queued,
                &mut screen.queue_paused,
            );
        };
        press(&mut panel, &mut screen, KeyCode::Down);
        assert_eq!(panel.file_index.get(), 1);
        press(&mut panel, &mut screen, KeyCode::Esc);
        assert!(!panel.choosing_file() && panel.editor.is_some());
        press(&mut panel, &mut screen, KeyCode::Tab);
        assert!(panel.choosing_file());
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut hit = None;
        terminal
            .draw(|frame| {
                hit = draw(frame, frame.area(), &screen, &panel);
            })
            .unwrap();
        let rows = frame_rows(&terminal);
        let y = rows
            .iter()
            .position(|r| r.contains("测试 文件/settings.rs"))
            .unwrap();
        let x = rows[y][..rows[y].find("测试").unwrap()].width();
        let click = panel
            .shortcut(hit.unwrap(), Position::new(x as u16, y as u16), &screen)
            .unwrap();
        assert_eq!(click.code, KeyCode::Enter);
        panel.key(click, &mut screen.queued, &mut screen.queue_paused);
        let expected = "检查 @\"测试 文件/settings.rs\" ";
        assert_eq!(panel.editor.as_ref().unwrap().text, expected);
        assert_eq!(screen.queued[0].text, "检查 @settings");
        press(&mut panel, &mut screen, KeyCode::Enter);
        assert!(panel.editor.is_none());
        assert_eq!(screen.queued[0].text, expected);
    }
}

#[test]
fn queue_saves_attachment_changes_independently_of_text() {
    let mut queue = VecDeque::from([FollowUp::from("Review")]);
    queue[0].attachments.restore(2);
    queue[0].screenshots = 2;
    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let mut paused = true;
    let mut panel = Queue::editing_item(0, &queue[0]);
    let input = panel.editor.as_mut().unwrap();
    input.attachments.shots.remove(0);
    assert_eq!(queue[0].attachments.shots.len(), 2);
    panel.key(key, &mut queue, &mut paused);
    assert_eq!(queue[0].screenshots, 1);
    assert_eq!(queue[0].attachments.shots.len(), 1);
    panel.key(key, &mut queue, &mut paused);
    panel.editor.as_mut().unwrap().set_text(String::new());
    panel.key(key, &mut queue, &mut paused);
    assert_eq!(queue[0].text, "See attached images.");
    assert_eq!(queue[0].screenshots, 1);
}

#[test]
fn short_queues_fit_their_content_and_click_the_actions_they_show() {
    use crate::agent::tui::tests::{frame_rows, test_screen};
    use ratatui::{backend::TestBackend, Terminal};

    for (width, height) in [(60, 20), (210, 57)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut render = |screen: &Screen, panel: &Queue, label: &str, expected: KeyEvent| {
            let mut hit = None;
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    hit = draw(frame, area, screen, panel);
                })
                .unwrap();
            let rows = frame_rows(&terminal);
            let (y, line) = rows
                .iter()
                .enumerate()
                .find(|(_, row)| row.contains(label))
                .unwrap();
            let x = line[..line.find(label).unwrap()].width() + label.width() - 1;
            let click = Position::new(x as u16, y as u16);
            assert_eq!(panel.shortcut(hit.unwrap(), click, screen), Some(expected));
            rows.join("\n")
        };
        let mut screen = test_screen();
        screen.menu_keys = true;
        screen.enqueue("first".into());
        let mut panel = Queue::default();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let one = render(&screen, &panel, "p pause", key(KeyCode::Char('p')));
        assert!(!one.contains("Shift+") && !one.contains("use current"));
        assert!(one.lines().filter(|line| !line.trim().is_empty()).count() <= 7);
        screen.enqueue("second".into());
        screen.queue_paused = true;
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT);
        let two = render(&screen, &panel, "move down", down);
        assert!(two.contains("p resume") && !two.contains("move up"));
        assert!(two.lines().filter(|line| !line.trim().is_empty()).count() <= 9);
        panel.key(down, &mut screen.queued, &mut screen.queue_paused);
        let last = render(&screen, &panel, "remove", key(KeyCode::Delete));
        assert!(last.contains("move up") && !last.contains("move down"));
        let p = key(KeyCode::Char('p'));
        screen.queued[0].progress = Progress::Interrupted;
        render(&screen, &panel, "review #1", p);
        assert!(!panel.key(p, &mut screen.queued, &mut screen.queue_paused));
        assert!(screen.queue_paused && panel.cursor == 0);
        let retry = render(&screen, &panel, "retry #1", p);
        assert!(retry.contains("may repeat work") && !retry.contains("p resume"));
        assert!(panel.key(p, &mut screen.queued, &mut screen.queue_paused));
        assert!(!screen.queue_paused);
        screen.queue_paused = true;
        screen.queued[0].progress = Progress::Pending;
        panel.select(1);
        screen.queued[0].target.as_mut().unwrap().permission = "different".into();
        render(&screen, &panel, "review #1", key(KeyCode::Char('p')));
        panel.select(0);
        let mismatch = render(
            &screen,
            &panel,
            "use current settings",
            key(KeyCode::Char('t')),
        );
        assert!(mismatch.contains("Permission  different ->") && !mismatch.contains("p resume"));
        panel.key(
            key(KeyCode::Enter),
            &mut screen.queued,
            &mut screen.queue_paused,
        );
        let editing = render(
            &screen,
            &panel,
            "new line",
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        );
        assert!(editing.contains("Enter save") && !editing.contains("Delete remove"));
    }
}

#[test]
fn cancel_twice_never_runs_the_old_message_and_undo_restores_full_item() {
    let mut s = crate::agent::tui::tests::test_screen();
    s.enqueue("B".into());
    s.enqueue("D".into());
    s.queued[0].last_attempt = Some(7);
    s.queued[0].target.as_mut().unwrap().model = "other".into();
    let original = serde_json::to_value(&s.queued).unwrap();
    let mut panel = Queue::default();
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for code in [
        KeyCode::Enter,
        KeyCode::Char('C'),
        KeyCode::Esc,
        KeyCode::Esc,
    ] {
        panel.key(press(code), &mut s.queued, &mut s.queue_paused);
    }
    assert!(s.queue_paused && s.next_queued_task().is_none());
    for _ in 0..2 {
        panel.key(press(KeyCode::Delete), &mut s.queued, &mut s.queue_paused);
    }
    assert!(s.queued.is_empty());
    for _ in 0..2 {
        panel.key(
            KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL),
            &mut s.queued,
            &mut s.queue_paused,
        );
    }
    assert_eq!(serde_json::to_value(&s.queued).unwrap(), original);
    assert!(s.queue_paused);
}
