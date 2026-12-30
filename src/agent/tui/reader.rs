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
            // F3 retains the last search, but explicitly navigating to a
            // turn or its answer should open that entry from the beginning.
            _ if self.browse.get() && self.selected_hit().is_none() => "",
            _ => &self.search.query,
        }
    }

    pub(super) fn open_reader(&mut self, mut overlay: Overlay) {
        if let Overlay::Diff(diff) = &mut overlay {
            diff.reader.set_project_root(&self.cwd);
        }
        if let Some(view) = overlay.reader_mut() {
            // A closed search keeps its query for F3. Only an active hit
            // or a parent reader's query should supersede a diagnostic.
            if !view.at_diagnostic()
                || self.selected_hit().is_some()
                || matches!(
                    self.overlay,
                    Some(
                        Overlay::Search(_)
                            | Overlay::Output(_)
                            | Overlay::Diff(_)
                            | Overlay::Receipt(_)
                    )
                )
            {
                let _ = view.search(self.query());
            }
        }
        self.push_overlay(overlay);
    }

    pub(super) fn toggle_turn(&mut self, index: usize) {
        let Some((start, _)) = self.transcript.turn_bounds(index) else {
            return;
        };
        let row = self
            .hit_owner
            .borrow()
            .iter()
            .position(|&i| i == start)
            .unwrap_or(0);
        if !self.transcript.reveal_turn(start) && !self.transcript.fold_turn(start) {
            self.flash("Only past turns can be folded");
            return;
        }
        self.highlight.set(None);
        self.match_query = None;
        if self.browse.get() {
            self.focus.set(Some(start));
        }
        let height = usize::from(self.body_area.get().height);
        self.position_entry(start, row.min(height.saturating_sub(2)));
    }

    pub(super) fn toggle_tools(&mut self, index: usize) {
        if self.transcript.toggle_group(index) {
            let owner = self.transcript.visible_owner(index);
            if self.browse.get() {
                self.focus.set(Some(owner));
            }
            let row = self.hit_owner.borrow().iter().position(|&i| i == owner);
            if let Some(row) = row {
                // Keep the title under the pointer, leaving room for at
                // least the first child when opening near the lower edge.
                let height = usize::from(self.body_area.get().height);
                self.position_entry(owner, row.min(height.saturating_sub(2)));
            } else {
                self.scroll_to_entry(owner);
            }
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
        if self.transcript.turn_folded(index) {
            self.toggle_turn(index);
            return;
        }
        if self.transcript.toggle_summaries(index) {
            self.keep_result_visible(self.transcript.visible_owner(index));
            return;
        }
        if self.transcript.toggle_question(index) {
            self.highlight.set(None);
            if self.browse.get() {
                self.focus.set(Some(index));
            }
            // Keep the start of a long prompt in place, even when it is
            // taller than the viewport. Leave room to see the first new row.
            let row = self
                .hit_owner
                .borrow()
                .iter()
                .position(|&i| i == index)
                .unwrap_or(0);
            let height = usize::from(self.body_area.get().height);
            self.position_entry(index, row.min(height.saturating_sub(4)));
            return;
        }
        if !self.transcript.toggle_output(index) {
            self.open_transcript_entry(index);
            return;
        }
        self.keep_result_visible(index);
    }

    pub(super) fn keep_result_visible(&mut self, index: usize) {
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

    pub(super) fn timed_title(&self, title: &str, index: usize) -> String {
        if let Some(time) = self.transcript.full_timestamp(index) {
            return format!("{title}{}{}", self.theme.separator(), time);
        }
        title.into()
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
            if let Some(record) = &card.command_record {
                return self.open_reader(Overlay::Output(OutputView::command(title, record)));
            }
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
        } else if let Some(summary) = self.transcript.summary_at(index) {
            self.report("Thinking summary", summary.text.clone());
        } else if let Some(text) = self.transcript.assistant_at(index) {
            self.open_reader(Overlay::Output(OutputView::document(
                self.timed_title("Answer", index),
                text.to_owned(),
                ReaderKind::Answer,
            )));
        } else if let Some(text) = self.transcript.prompt_at(index) {
            self.report(&self.timed_title("Question", index), text.to_owned());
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
            ReaderAction::Code(Box::new(OutputView::code_in(
                &clean,
                lang,
                code,
                block,
                blocks.len(),
            )))
        }
    }

    pub(super) fn reader_key(&mut self, key: KeyEvent) -> bool {
        let Some(reader) = self.overlay.as_mut().and_then(Overlay::reader_mut) else {
            return false;
        };
        let action = reader.key_in_theme(key, self.theme);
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
        let page = self.overlay_hit.get().map_or(1, |hit| hit.shown.max(1)) as isize;
        match key.code {
            KeyCode::Home => search.cursor = 0,
            KeyCode::End => search.cursor = search.hits.len().saturating_sub(1),
            KeyCode::PageUp => search.move_cursor(-page),
            KeyCode::PageDown => search.move_cursor(page),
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
            KeyCode::Tab if key.modifiers.is_empty() => {
                if let Some(prompt) = search.selected_prompt(&self.transcript) {
                    self.close_overlay();
                    self.focus_input();
                    self.input.insert_str(&prompt);
                    self.draft_changed();
                }
            }
            KeyCode::Enter => {
                if let Some(index) = search.selected_entry(&self.transcript) {
                    self.search = std::mem::take(search);
                    self.close_overlay();
                    self.jump_to_hit(index);
                } else if !search.hits.is_empty() {
                    search.refresh(&self.transcript);
                    self.flash("Message no longer available");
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

    pub(super) fn jump_to_session_entry(&mut self, index: usize, query: String) -> bool {
        let hits = self.transcript.search(&query);
        let Some(cursor) = hits
            .iter()
            .position(|hit| self.transcript.resolve_hit(hit) == Some(index))
        else {
            return false;
        };
        self.search = Search {
            query,
            hits,
            cursor,
        };
        self.jump_to_hit(index);
        true
    }

    fn jump_to_hit(&mut self, index: usize) {
        // Commit navigation only on Enter/F3. Merely previewing a match
        // leaves the user's folds and viewport intact.
        self.transcript.reveal_turn(index);
        self.transcript.reveal_operation(index);
        if self.transcript.tool_display() != crate::config::ToolDisplay::Hidden
            && matches!(
                self.transcript.tool_view(index),
                ToolView::Hidden | ToolView::GroupHead { folded: true }
            )
        {
            self.transcript.toggle_group(index);
        }
        let owner = self.transcript.visible_owner(index);
        self.match_query = None;
        // An empty search is the recent-prompts browser. Its selection
        // belongs to the entire question, not a zero-width text match.
        let needle = self.search.query.trim();
        if !needle.is_empty() && matches!(self.transcript.question_fold(index), Some((true, _))) {
            self.transcript.toggle_question(index);
        }
        let hit = (!needle.is_empty())
            .then(|| Query::new(needle, false).ok())
            .flatten()
            .and_then(|query| {
                let width = self.body_width.get().max(10);
                let mut row = self.transcript.match_row(self.theme, width, owner, &query);
                if row.is_none()
                    && owner == index
                    && self.transcript.reveal_search_match(index, &query)
                {
                    row = self.transcript.match_row(self.theme, width, owner, &query);
                }
                let row = row?;
                self.match_query = Some(query);
                Some(row)
            });
        if let Some(row) = hit {
            let context = usize::from(self.body_area.get().height.saturating_sub(1)).min(3);
            self.position_row(owner, row, context.min(row));
        } else {
            self.scroll_to_entry(owner);
        }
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
        self.hits = if self.query.trim().is_empty() {
            transcript.prompts()
        } else {
            transcript.search(&self.query)
        };
        self.cursor = self.cursor.min(self.hits.len().saturating_sub(1));
    }

    fn selected_prompt(&self, transcript: &transcript::Transcript) -> Option<String> {
        let hit = self.hits.get(self.cursor)?;
        let index = transcript.resolve_hit(hit)?;
        transcript.prompt_at(index).map(str::to_owned)
    }

    fn selected_entry(&self, transcript: &transcript::Transcript) -> Option<usize> {
        transcript.resolve_hit(self.hits.get(self.cursor)?)
    }
}
