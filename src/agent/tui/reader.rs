//! Navigation between the transcript, search results and document readers.
//! Only an explicit jump moves the transcript. Opening details keeps the
//! parent overlay (including its query, cursor and scroll position) intact.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::input::accepted_char;
use super::overlay::{DiffView, OutputView, Overlay, ReaderAction, ReaderKind, Search};
use super::transcript::{self, ToolView};
use super::Screen;
use crate::agent::session::catalog::Query;

impl Screen {
    fn query(&self) -> &str {
        match &self.overlay {
            Some(Overlay::Search(search)) => &search.query,
            Some(Overlay::Diff(diff)) => diff.reader.query(),
            Some(Overlay::Receipt(panel)) => panel.reader.query(),
            Some(Overlay::Output(view)) => view.query(),
            _ => &self.search.query,
        }
    }

    pub(super) fn open_reader(&mut self, mut overlay: Overlay) {
        if let Some(view) = overlay.reader_mut() {
            let _ = view.search(self.query());
        }
        self.push_overlay(overlay);
    }

    pub(super) fn toggle_tools(&mut self, index: usize) {
        if self.transcript.toggle_group(index) {
            let owner = self.transcript.visible_owner(index);
            if self.browse.get() {
                self.focus.set(Some(owner));
            }
            self.scroll_to_entry(owner);
        }
    }

    pub(super) fn activate_entry(&mut self, index: usize) {
        if matches!(
            self.transcript.tool_view(index),
            ToolView::GroupHead { folded: true }
        ) {
            self.toggle_tools(index);
        } else {
            self.activate_result(index);
        }
    }

    pub(super) fn activate_result(&mut self, index: usize) {
        if !self.transcript.toggle_output(index) {
            self.open_transcript_entry(index);
            return;
        }
        self.highlight.set(None);
        if self.browse.get() {
            self.focus.set(Some(index));
        }
        // Keep the card under the pointer unless its last row would be below
        // the viewport. Reconstruct the top from the card even at the live tail.
        let row = self
            .hit_owner
            .borrow()
            .iter()
            .position(|&i| i == index)
            .unwrap_or(0);
        let height = usize::from(self.body_area.get().height);
        let rows = self
            .transcript
            .entry_rows(self.theme, self.body_width.get().max(10), index);
        self.position_entry(index, row.min(height.saturating_sub(rows)));
    }

    pub(super) fn open_transcript_entry(&mut self, index: usize) {
        if let Some(receipt) = self.transcript.task_receipt_at(index) {
            let id = receipt.id;
            let diagnostic_hit = receipt.status.failure().is_some_and(|failure| {
                let query = self.query().trim();
                !query.is_empty()
                    && Query::new(query, false).is_ok_and(|q| {
                        q.matches(&failure.diagnostic())
                            && !q.matches(&receipt.goal)
                            && !q.matches(&failure.reason)
                            && !q.matches(receipt.outcome())
                    })
            });
            if diagnostic_hit {
                self.open_failure_details(id);
            } else {
                self.open_task_receipt(Some(id));
            }
        } else if let Some(card) = self.transcript.tool_at(index) {
            let title = format!("{} {}", transcript::tool_label(&card.name), card.summary);
            let query = self.query().trim();
            let output_hit = !query.is_empty()
                && Query::new(query, false).is_ok_and(|q| q.matches(&card.output));
            if let Some(diff) = card.diff.as_ref().filter(|_| !output_hit) {
                let mut view = DiffView::new(title.clone(), diff.clone());
                if !card.output.is_empty() {
                    view.output = Some((title, card.output.clone()));
                }
                self.open_reader(Overlay::Diff(view));
            } else {
                self.open_tool_output(title, card.output.clone());
            }
        } else if let Some(text) = self.transcript.assistant_at(index) {
            self.open_reader(Overlay::Output(OutputView::document(
                "Answer".into(),
                text.to_owned(),
                ReaderKind::Answer,
            )));
        } else if let Some(text) = self.transcript.entry_text(index) {
            self.report("Message", text);
        }
    }

    pub(super) fn code_action(&self, entry: usize, block: usize, copy: bool) -> ReaderAction {
        let Some(text) = self
            .transcript
            .resolve_entry(entry)
            .and_then(|i| self.transcript.assistant_at(i))
        else {
            return ReaderAction::Pass;
        };
        let clean = super::theme::clipboard_text(text);
        let blocks = super::markdown::fenced_blocks(&clean);
        let Some(&(lang, code)) = blocks.get(block) else {
            return ReaderAction::Pass;
        };
        if copy {
            ReaderAction::Copy(code.to_owned())
        } else {
            ReaderAction::Code(Box::new(OutputView::code(lang, code, block, blocks.len())))
        }
    }

    pub(super) fn reader_key(&mut self, key: KeyEvent) -> bool {
        let Some(reader) = self.overlay.as_mut().and_then(Overlay::reader_mut) else {
            return false;
        };
        let action = reader.key(key);
        self.apply_reader_action(action)
    }

    pub(super) fn apply_reader_action(&mut self, action: ReaderAction) -> bool {
        match action {
            ReaderAction::Handled => {}
            ReaderAction::Pass => return false,
            ReaderAction::Close => {
                if let Some(Overlay::Sessions(browser)) = &mut self.overlay {
                    browser.expanded = None;
                } else {
                    self.close_overlay();
                }
            }
            ReaderAction::Copy(text) => super::clipboard::copy_text(self, &text),
            ReaderAction::Feedback(text) => self.flash(text),
            ReaderAction::Code(code) => self.push_overlay(Overlay::Output(*code)),
        }
        true
    }

    pub(super) fn open_search(&mut self) {
        let mut search = Search {
            query: self.search.query.clone(),
            cursor: self.search.cursor,
            hits: Vec::new(),
        };
        search.refresh(&self.transcript);
        self.overlay = Some(Overlay::Search(search));
    }

    pub(super) fn search_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Search(search)) = &mut self.overlay else {
            return;
        };
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Up => search.move_cursor(-1),
            KeyCode::Down => search.move_cursor(1),
            KeyCode::Esc => self.close_overlay(),
            KeyCode::Char('e') if ctrl => {
                if let Some(index) = search.selected_entry(&self.transcript) {
                    self.open_transcript_entry(index);
                } else {
                    self.flash("No matches");
                }
            }
            KeyCode::Enter => {
                let index = search.selected_entry(&self.transcript);
                self.search = std::mem::take(search);
                self.close_overlay();
                if let Some(index) = index {
                    self.jump_to_hit(index);
                } else {
                    self.flash("No matches");
                }
            }
            code => {
                match code {
                    KeyCode::Backspace => search.pop(),
                    KeyCode::Char('u') if ctrl => {
                        search.query.clear();
                        search.cursor = 0;
                    }
                    _ => {
                        if let Some(ch) = accepted_char(&code, key.modifiers) {
                            search.push(ch);
                        } else {
                            return;
                        }
                    }
                }
                search.refresh(&self.transcript);
            }
        }
    }

    pub(super) fn step_search(&mut self, delta: isize) -> Option<usize> {
        let len = self.search.hits.len();
        for _ in 0..len {
            self.search.cursor =
                (self.search.cursor as isize + delta).rem_euclid(len as isize) as usize;
            if let Some(index) = self.search.selected_entry(&self.transcript) {
                return Some(index);
            }
        }
        None
    }

    fn jump_to_hit(&mut self, index: usize) {
        let owner = self.transcript.visible_owner(index);
        self.scroll_to_entry(owner);
        self.highlight.set(Some(owner));
        if self.browse.get() {
            self.focus.set(Some(owner));
        }
    }

    pub(super) fn repeat_search(&mut self, backwards: bool) {
        if let Some(index) = self.step_search(if backwards { -1 } else { 1 }) {
            self.jump_to_hit(index);
        } else {
            self.open_search();
        }
    }

    pub(super) fn selected_hit(&self) -> Option<usize> {
        let owner = self.highlight.get()?;
        self.search
            .selected_entry(&self.transcript)
            .filter(|&index| self.transcript.visible_owner(index) == owner)
    }
}

impl Search {
    pub(super) fn refresh(&mut self, transcript: &transcript::Transcript) {
        self.hits = transcript.search(&self.query);
        self.cursor = self.cursor.min(self.hits.len().saturating_sub(1));
    }

    fn selected_entry(&self, transcript: &transcript::Transcript) -> Option<usize> {
        transcript.resolve_hit(self.hits.get(self.cursor)?)
    }
}
