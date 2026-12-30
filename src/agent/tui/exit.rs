//! Exit is separate from the overlay stack. Cancelling it must return to the
//! same draft, pending review or queue editor without submitting anything.
use std::cell::Cell;
use std::sync::atomic::AtomicBool;

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::{overlay, runtime, Overlay, Screen};

pub(super) struct ExitPrompt {
    losses: Vec<String>,
    footer: Cell<Rect>,
    save: Cell<bool>,
}

impl ExitPrompt {
    fn keys(&self) -> &'static str {
        if self.save.get() {
            return "Esc stay · Ctrl+S save and quit · Ctrl+C discard";
        }
        match self.footer.get().width {
            0..=12 => "Esc stay",
            13..=17 => "Esc · Ctrl+C",
            18..=29 => "Esc · Ctrl+C quit",
            _ => "Esc stay · Ctrl+C quit anyway",
        }
    }
}

impl Screen {
    pub(super) fn exit_pending(&self) -> bool {
        self.exit_prompt.is_some()
    }

    fn exit_losses(&mut self) -> Vec<String> {
        let mut losses = Vec::new();
        if self.has_unsent_delivery() {
            losses.push("Undelivered corrections or replacements will be lost.".into());
        }
        if self.busy && !self.cancelling {
            losses.push("The running task will stop.".into());
        }
        let queued = self.queued.len() + usize::from(self.state.inflight.is_some());
        let drafts = match (
            self.input.saved_draft().0.is_empty(),
            self.input.stashed_draft().is_some(),
        ) {
            (false, true) => "Both drafts",
            (true, true) => "Your stashed draft",
            (false, false) if queued == 0 => "Your unsent draft",
            (false, false) => "Your draft",
            (true, false) => "",
        };
        if self.state.persist_queue {
            // Only the explicit persistence option authorizes a local save.
            // Flush the debounce window while the user can still cancel.
            if self.persist_pending().is_err() {
                losses.push("Could not save the latest draft and queue.".into());
            }
        } else if queued > 0 {
            let noun = if queued == 1 { "message" } else { "messages" };
            let prefix = if drafts.is_empty() {
                String::new()
            } else {
                format!("{drafts} and ")
            };
            losses.push(format!("{prefix}{queued} queued {noun} will be lost."));
        } else if !drafts.is_empty() {
            losses.push(format!("{drafts} will be lost."));
        }
        if self.overlay.iter().chain(&self.overlay_parents).any(|overlay| {
            matches!(overlay, Overlay::Queue(panel) if panel.editor.as_ref().is_some_and(|editor| {
                self.queued.get(panel.cursor).is_none_or(|item| item.text != editor.text)
            }))
        }) {
            losses.push("Unsaved edits to the queued message will be lost.".into());
        }
        match self.parked.len() {
            0 => {}
            1 => losses.push("Unsent work in one other session will be lost.".into()),
            n => losses.push(format!("Unsent work in {n} other sessions will be lost.")),
        }
        if let Some(note) = self.workspace.exit_note() {
            losses.push(note);
        }
        if self.save_failed {
            losses.push("The last session save failed.".into());
        }
        losses
    }

    pub(super) fn request_exit(&mut self) {
        let losses = self.exit_losses();
        if losses.is_empty() {
            self.quit = true;
        } else {
            self.exit_prompt = Some(ExitPrompt {
                losses,
                footer: Cell::default(),
                save: Cell::default(),
            });
        }
    }

    pub(super) fn save_exit_key(&self, key: &KeyEvent) -> bool {
        key.code == KeyCode::Char('s')
            && key.modifiers == KeyModifiers::CONTROL
            && key.kind == KeyEventKind::Press
            && !self.busy
            && self.exit_prompt.as_ref().is_some_and(|p| p.save.get())
    }

    pub(super) fn save_and_exit(&mut self, agent: &super::Agent) {
        self.exit_prompt = None;
        match self
            .save_now(agent)
            .and_then(|()| self.set_persistence(true))
        {
            Ok(()) => self.request_exit(),
            Err(error) => self.push_notice(
                super::transcript::Level::Warn,
                format!("Still open · Could not save your draft and queue · {error}"),
            ),
        }
    }

    pub(super) fn handle_exit_key(&mut self, key: &KeyEvent, cancel: Option<&AtomicBool>) -> bool {
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let interrupt = ctrl && key.code == KeyCode::Char('c');
        if !interrupt && key.kind == KeyEventKind::Press {
            self.interrupted_at = None;
        }
        if let Some(prompt) = &self.exit_prompt {
            if key.kind == KeyEventKind::Press {
                if key.code == KeyCode::Esc {
                    self.exit_prompt = None;
                } else if interrupt && !prompt.footer.get().is_empty() {
                    let seen = self.exit_prompt.take().unwrap().losses;
                    let losses = self.exit_losses();
                    if losses.iter().all(|line| seen.contains(line)) {
                        self.quit = true;
                    } else {
                        self.exit_prompt = Some(ExitPrompt {
                            losses,
                            footer: Cell::default(),
                            save: Cell::default(),
                        });
                    }
                }
            }
            return true;
        }
        if interrupt {
            if key.kind == KeyEventKind::Press {
                if self.busy {
                    self.interrupted_at = Some(std::time::Instant::now());
                    runtime::stop_current_task(self, cancel);
                } else if !self
                    .interrupted_at
                    .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(400))
                {
                    // The task may have finished between two Ctrl+C events
                    // from the same key burst. Never reinterpret that as quit.
                    self.request_exit();
                }
            }
            return true;
        }
        if ctrl
            && key.code == KeyCode::Char('d')
            && self.overlay.is_none()
            && !self.has_approval()
            && !self.browse.get()
        {
            if !self.input.text.is_empty() {
                if key.kind != KeyEventKind::Release {
                    self.input.delete();
                }
            } else if key.kind == KeyEventKind::Press {
                self.request_exit();
            }
            return true;
        }
        false
    }

    pub(super) fn exit_event(&self, event: Event) -> Event {
        let Some(prompt) = &self.exit_prompt else {
            return event;
        };
        let footer = prompt.footer.get();
        match event {
            Event::Mouse(mouse)
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && footer.contains(Position::new(mouse.column, mouse.row)) =>
            {
                super::ui::shortcut_event(
                    footer,
                    self.theme,
                    prompt.keys(),
                    Position::new(mouse.column, mouse.row),
                )
                .map_or(Event::FocusGained, Event::Key)
            }
            Event::Mouse(_) | Event::Paste(_) => Event::FocusGained,
            _ => event,
        }
    }

    pub(super) fn draw_exit_prompt(&self, frame: &mut Frame) {
        let Some(prompt) = &self.exit_prompt else {
            return;
        };
        prompt.footer.set(Rect::default());
        prompt.save.set(false);
        let area = frame.area();
        overlay::dim_backdrop(frame, area, self.theme);
        let width = overlay::modal_width(area, 66).saturating_sub(4);
        if width < 10 || area.height < 4 {
            return;
        }
        let mut body = Vec::new();
        for loss in &prompt.losses {
            body.extend(overlay::wrap_identifier(loss, width as usize, 6));
        }
        let can_save = width >= 52
            && area.height >= body.len() as u16 + 6
            && self.state.enabled
            && !self.state.persist_queue
            && !self.busy
            && !self.save_failed
            && self.parked.is_empty()
            && body.len() == 1
            && (self.input.has_unsent() || !self.queued.is_empty());
        prompt.save.set(can_save);
        let sessions_hint = format!(
            "Use {} to return to sessions with unsent work.",
            self.keymap.label("chat.sessions")
        );
        let mut hint = if can_save {
            Some("Saving turns on local autosave for this chat.")
        } else if !self.parked.is_empty() {
            Some(sessions_hint.as_str())
        } else if !self.state.persist_queue
            && self.state.enabled
            && (!self.queued.is_empty() || self.input.has_unsent())
        {
            Some("Run /queue persist on to save unsent work locally.")
        } else {
            None
        };
        if hint.is_some_and(|line| line.len() > width as usize)
            || area.height < body.len() as u16 + 6
        {
            hint = None;
        }
        let fits = area.height >= body.len() as u16 + 3 && width >= 13;
        if !fits {
            body = vec!["Enlarge the window to review.".into()];
            hint = None;
        }
        let base = body.len() as u16 + 3 + u16::from(hint.is_some());
        let pad = u16::from(area.height >= base + 8);
        let rect = overlay::centred(area, 66, base + pad * 3);
        super::ui::surface(frame, rect, self.theme, super::ui::Role::Panel);
        let sheet = super::ui::band(rect, pad, rect.height);
        overlay::clear_block(frame, sheet, self.theme, "Quit Kazi?", None);
        super::ui::rail(frame, rect, self.theme, self.theme.warn);
        let row = |y| Rect::new(rect.x + 2, y, width, 1);
        for (i, text) in body.into_iter().enumerate() {
            let style = if i == 0 {
                self.theme.heading_style().fg(self.theme.warn)
            } else {
                self.theme.body()
            };
            frame.render_widget(
                Paragraph::new(text).style(style),
                row(sheet.y + 1 + pad + i as u16),
            );
        }
        let footer = row(rect.bottom() - 2);
        if let Some(text) = hint {
            frame.render_widget(
                Paragraph::new(text).style(Style::default().fg(self.theme.dim)),
                row(footer.y - 1 - pad),
            );
        }
        if fits {
            prompt.footer.set(footer);
        }
        overlay::draw_shortcuts(frame, footer, self.theme, prompt.keys());
        frame.set_cursor_position(Position::new(footer.x + 1, footer.y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::{frame_rows, stub_agent, test_screen};
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::MouseEvent;
    use ratatui::Terminal;
    use std::sync::atomic::Ordering;
    use unicode_width::UnicodeWidthStr;

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn draw(s: &Screen, width: u16, height: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        frame_rows(&term)
    }

    #[test]
    fn ctrl_d_only_deletes_the_next_character_and_leaves_panels_alone() {
        let mut s = test_screen();
        s.input.set_text("a中b".into());
        s.input.set_cursor(1);
        assert!(s.handle_exit_key(&ctrl('d'), None));
        assert_eq!(s.input.text, "ab");
        assert_eq!(s.input.cursor, 1);
        s.input.end_line();
        s.handle_exit_key(&ctrl('d'), None);
        assert!(!s.quit && !s.exit_pending());
        s.input.clear();
        s.overlay = Some(Overlay::Queue(overlay::Queue::default()));
        assert!(!s.handle_exit_key(&ctrl('d'), None));
        assert!(!s.quit);
        s.overlay = None;
        s.handle_exit_key(&ctrl('d'), None);
        assert!(s.quit);
    }

    #[test]
    fn quit_can_save_a_stash_alongside_the_active_draft() {
        let mut s = test_screen();
        s.state.enabled = true;
        s.input.set_text("first".into());
        s.input.swap_draft().unwrap();
        for (text, label) in [("", "Your stashed draft"), ("second", "Both drafts")] {
            s.input.set_text(text.into());
            s.request_exit();
            let view = draw(&s, 60, 20).join("\n");
            assert!(
                view.contains(label) && view.contains("Ctrl+S save and quit"),
                "{view}"
            );
            s.handle_exit_key(&KeyCode::Esc.into(), None);
            assert_eq!(s.input.stashed_draft(), Some(("first", 5)));
            assert!(!s.state.persist_queue);
        }
    }

    #[test]
    fn private_exit_waits_for_review_keeps_the_queue_and_restores_the_draft() {
        let mut s = test_screen();
        s.state.enabled = true;
        s.input.set_text("keep this draft".into());
        s.input.left();
        let cursor = s.input.cursor;
        s.input.stage_command("/exit");
        assert_eq!(s.input.submit().as_deref(), Some("/exit"));
        s.enqueue("do not start".into());
        s.request_exit();
        assert!(s.next_queued_task().is_none());
        s.handle_exit_key(&ctrl('c'), None);
        assert!(s.exit_pending() && !s.quit);
        let view = draw(&s, 60, 20).join("\n");
        assert!(
            view.contains("Your draft and 1 queued message")
                && view.contains("Ctrl+S save and quit"),
            "{view}"
        );
        s.handle_exit_key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), None);
        assert!(s.exit_pending() && !s.quit);
        s.handle_exit_key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), None);
        assert!(!s.exit_pending() && !s.state.persist_queue);
        assert_eq!(s.input.text, "keep this draft");
        assert_eq!(s.input.cursor, cursor);
        assert_eq!(s.queued[0].text, "do not start");
    }

    #[test]
    fn ctrl_c_interrupts_before_quitting_and_never_confirms_on_repeat() {
        let mut s = test_screen();
        s.busy = true;
        let cancel = AtomicBool::new(false);
        assert!(s.handle_exit_key(&ctrl('c'), Some(&cancel)));
        assert!(cancel.load(Ordering::Relaxed) && s.cancelling && !s.quit);
        let repeat = KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        );
        s.handle_exit_key(&repeat, Some(&cancel));
        assert!(!s.quit);
        s.handle_exit_key(&ctrl('c'), Some(&cancel));
        assert!(!s.quit && !s.exit_pending());
        s.busy = false;
        s.cancelling = false;
        s.handle_exit_key(&ctrl('c'), None);
        assert!(!s.quit);
        s.handle_exit_key(&KeyCode::Left.into(), None);
        s.handle_exit_key(&ctrl('c'), None);
        assert!(s.quit);
    }

    #[test]
    fn quitting_a_live_task_or_a_queue_edit_requires_a_visible_choice() {
        let mut s = test_screen();
        s.busy = true;
        s.handle_exit_key(&ctrl('d'), None);
        assert!(draw(&s, 60, 20).join("\n").contains("running task"));
        s.handle_exit_key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), None);
        assert!(s.busy && !s.cancelling && !s.quit);
        s.busy = false;
        s.enqueue("original".into());
        let mut panel = overlay::Queue::editing_item(0, &s.queued[0]);
        panel.editor.as_mut().unwrap().insert_str(" edited");
        s.overlay = Some(Overlay::Queue(panel));
        s.handle_exit_key(&ctrl('c'), None);
        assert!(draw(&s, 60, 20).join("\n").contains("Unsaved edits"));
        s.handle_exit_key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), None);
        let Some(Overlay::Queue(panel)) = s.overlay else {
            panic!("lost editor")
        };
        assert_eq!(panel.editor.unwrap().text, "original edited");
        assert_eq!(s.queued[0].text, "original");
    }

    #[test]
    fn parked_work_remains_protected_and_clicks_only_reach_the_exit_prompt() {
        let mut s = test_screen();
        s.input.set_text("not sent".into());
        s.change_session("another".into());
        s.handle_exit_key(&ctrl('d'), None);
        let rows = draw(&s, 120, 32);
        assert!(rows.iter().any(|row| row.contains("one other session")));
        let (row, column) = rows
            .iter()
            .enumerate()
            .find_map(|(y, line)| {
                let x = line.find("quit anyway")?;
                Some((y as u16, line[..x].width() as u16))
            })
            .unwrap();
        let click = |column, row| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert!(!matches!(s.exit_event(click(0, 0)), Event::Mouse(_)));
        let Event::Key(key) = s.exit_event(click(column, row)) else {
            panic!("missing exit shortcut")
        };
        assert_eq!(key, ctrl('c'));
        s.handle_exit_key(&key, None);
        assert!(s.quit && !s.state.persist_queue);
    }

    #[test]
    fn persisted_exit_flushes_the_last_keystroke_but_a_failed_save_needs_review() {
        let mut s = test_screen();
        s.session_name = format!("kazi-exit-{}", std::process::id());
        s.state.enabled = true;
        s.set_persistence(true).unwrap();
        s.input.set_text("last keystroke".into());
        s.enqueue("resume later".into());
        s.request_exit();
        assert!(s.quit && !s.exit_pending());
        let mut restored = test_screen();
        restored.session_name.clone_from(&s.session_name);
        restored.restore_state(&stub_agent());
        assert_eq!(restored.input.text, "last keystroke");
        assert_eq!(restored.queued[0].text, "resume later");
        assert!(restored.queue_paused);
        restored.set_persistence(false).unwrap();
        let _ = std::fs::remove_dir(crate::agent::session::state_dir(&s.session_name).unwrap());

        let mut failed = test_screen();
        failed.session_name = "invalid/name".into();
        failed.state.persist_queue = true;
        failed.input.set_text("never saved".into());
        failed.request_exit();
        assert!(failed.exit_pending() && !failed.quit);
        assert!(draw(&failed, 60, 20).join("\n").contains("Could not save"));
    }
}
