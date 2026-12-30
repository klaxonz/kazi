use crate::agent::console::HistoryEntry;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// One undo step: the whole buffer plus caret. A task is normally short, so
/// cloning the text is cheaper (and far less bug-prone) than an op log.
#[derive(Debug, Clone)]
struct Snapshot {
    paste: Option<Block>,
    text: String,
    cursor: usize,
}

/// Character offsets always address the original buffer, never the label.
#[derive(Debug, Clone)]
struct Block {
    start: usize,
    end: usize,
    lines: usize,
    folded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Type,
    Delete,
    Other,
}

/// Multi-line editor state: text + a char-indexed caret + recallable history
/// (↑/↓), with readline-style shortcuts (Ctrl+A/E/U/X/W), word-wise motions
/// (Ctrl+←/→), and an undo stack (Ctrl+Z / Ctrl+Y).
#[derive(Debug, Clone, Default)]
pub(super) struct Input {
    imported: bool,
    pub(super) attachments: super::attach::Review,
    pub(super) text: String,
    /// caret position in CHARS (not bytes); always <= char count
    pub(super) cursor: usize,
    pub(super) history: Vec<HistoryEntry>,
    /// A palette command temporarily borrows the editor from an unsent draft.
    parked: Option<Box<Self>>,
    pub(super) retry_id: Option<u64>,
    /// `Some(i)` while browsing history; the live draft is stashed meanwhile.
    hist_pos: Option<usize>,
    original: Option<Box<Self>>,
    pub(super) stash: Option<Box<Self>>,
    block: Option<Block>,
    pub(super) expanded: bool,
    // Display width and desired column for consecutive vertical movements.
    goal: Option<(usize, usize)>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// Timestamp/kind of the last snapshot, so a run of keystrokes undoes as
    /// one step instead of one character at a time.
    last_edit: Option<(std::time::Instant, EditKind)>,
}

impl Input {
    pub(super) fn with_history(history: Vec<HistoryEntry>) -> Self {
        Self {
            history,
            ..Self::default()
        }
    }

    const UNDO_CAP: usize = 200;
    const COALESCE: std::time::Duration = std::time::Duration::from_millis(600);

    pub(super) fn byte_of(&self, ci: usize) -> usize {
        self.text
            .char_indices()
            .nth(ci)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    pub(super) fn chars_len(&self) -> usize {
        self.text.chars().count()
    }

    /// Snapshot the buffer before a mutation. Consecutive edits of the same
    /// kind within [`Self::COALESCE`] share the previous snapshot, so typing a
    /// sentence (or holding backspace) is one undo step.
    fn checkpoint(&mut self, kind: EditKind) {
        self.goal = None;
        // Editing a preview adopts it. Undo can still recover both the
        // unedited entry and the draft from before browsing.
        if let Some(original) = self.original.take() {
            self.hist_pos = None;
            self.stash = original.stash;
            self.undo = original.undo;
            self.undo.push(Snapshot {
                paste: original.block,
                text: original.text,
                cursor: original.cursor,
            });
        }
        let now = std::time::Instant::now();
        let coalesce = self
            .last_edit
            .map(|(at, prev)| {
                kind != EditKind::Other && prev == kind && now.duration_since(at) <= Self::COALESCE
            })
            .unwrap_or(false);
        self.last_edit = Some((now, kind));
        if coalesce {
            return;
        }
        self.undo.push(Snapshot {
            paste: self.block.clone(),
            text: self.text.clone(),
            cursor: self.cursor,
        });
        self.undo
            .drain(..self.undo.len().saturating_sub(Self::UNDO_CAP));
        self.redo.clear();
    }

    /// Movement ends the current typing run, so the next edit is its own step.
    fn break_group(&mut self) {
        self.goal = None;
        self.last_edit = None;
    }

    // Keep a fold attached to its original text as the user edits either
    // side. Editing inside it retires the fold, never the underlying text.
    fn adjust_block(&mut self, start: usize, end: usize, inserted: usize) {
        if let Some(block) = &mut self.block {
            if end <= block.start {
                block.start = block.start - (end - start) + inserted;
                block.end = block.end - (end - start) + inserted;
            } else if start < block.end {
                self.block = None;
            }
        }
    }

    fn insert_raw(&mut self, ch: char) {
        self.adjust_block(self.cursor, self.cursor, 1);
        let b = self.byte_of(self.cursor);
        self.text.insert(b, ch);
        self.cursor += 1;
    }

    pub(super) fn insert(&mut self, ch: char) {
        self.checkpoint(EditKind::Type);
        self.insert_raw(ch);
    }

    /// Insert a pasted block at the caret; CRLF/CR normalize to `\n` so a
    /// multi-line paste lands as ONE task.
    pub(super) fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.checkpoint(EditKind::Other);
        self.imported = true;
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let at = self.byte_of(self.cursor);
        self.text.insert_str(at, &normalized);
        let count = normalized.chars().count();
        self.adjust_block(self.cursor, self.cursor, count);
        self.cursor += count;
        self.break_group();
    }

    pub(super) fn paste(&mut self, text: &str) {
        let start = self.cursor;
        self.insert_str(text);
        let lines = 1 + self.text[self.byte_of(start)..self.byte_of(self.cursor)]
            .matches('\n')
            .count();
        if foldable_paste(lines, self.cursor - start) {
            self.block = Some(Block {
                start,
                end: self.cursor,
                lines,
                folded: !self.expanded,
            });
        }
    }

    pub(super) fn toggle_expanded(&mut self) {
        self.expanded = !self.expanded;
        if self.expanded {
            if let Some(block) = &mut self.block {
                block.folded = false;
            }
        }
        self.break_group();
    }

    pub(super) fn folded(&self) -> Option<bool> {
        self.block.as_ref().map(|block| block.folded)
    }

    pub(super) fn toggle_fold(&mut self) -> bool {
        let Some(block) = &mut self.block else {
            return false;
        };
        block.folded = !block.folded;
        if block.folded && self.cursor > block.start && self.cursor < block.end {
            self.cursor = block.end;
        }
        self.break_group();
        true
    }

    fn folded_block(&self) -> Option<&Block> {
        self.block
            .as_ref()
            .filter(|b| b.folded && (self.cursor <= b.start || self.cursor >= b.end))
    }

    fn projection(&self) -> Option<(Self, usize, usize)> {
        let b = self.folded_block()?;
        let label = format!("[Paste · {} lines · {} chars]", b.lines, b.end - b.start);
        let after = b.start + label.chars().count();
        let text = format!(
            "{}{label}{}",
            &self.text[..self.byte_of(b.start)],
            &self.text[self.byte_of(b.end)..]
        );
        let cursor = if self.cursor <= b.start {
            self.cursor
        } else {
            after + (self.cursor - b.end)
        };
        Some((
            Self {
                text,
                cursor,
                ..Self::default()
            },
            b.start,
            after,
        ))
    }

    pub(super) fn set_text(&mut self, text: String) {
        self.checkpoint(EditKind::Other);
        self.block = None;
        self.imported = !text.is_empty();
        self.text = text;
        self.cursor = self.chars_len();
        self.hist_pos = None;
        self.break_group();
    }

    /// Replace just the active reference. Preserve the suffix and keep the
    /// caret next to the inserted file, even in a multi-line draft.
    pub(super) fn insert_mention(&mut self, path: &str) {
        let end = self.byte_of(self.cursor);
        let Some(raw) = super::mentions::token(self) else {
            return;
        };
        let start = end - raw.len();
        let tail = &self.text[end..];
        let skip = tail.chars().next().is_some_and(char::is_whitespace);
        let space = !path.ends_with(['/', '\\']) && tail.is_empty();
        let caret = self.text[..start].chars().count()
            + path.chars().count()
            + usize::from(space || (skip && !path.ends_with(['/', '\\'])));
        self.set_text(format!(
            "{}{path}{}{tail}",
            &self.text[..start],
            if space { " " } else { "" }
        ));
        self.cursor = caret;
    }

    pub(super) fn stage_command(&mut self, command: &str) {
        self.cancel_history();
        if self.parked.is_none() {
            let previous = std::mem::take(self);
            self.parked = Some(Box::new(previous));
        }
        self.set_text(format!("{command} "));
    }

    pub(super) fn edit_retry(&mut self, id: u64, task: String) {
        self.stage_command("");
        self.set_text(task);
        self.undo.clear();
        self.retry_id = Some(id);
    }

    pub(super) fn has_parked_draft(&self) -> bool {
        self.parked.is_some()
    }

    pub(super) fn original_draft(&self) -> &Self {
        self.parked
            .as_deref()
            .or(self.original.as_deref())
            .unwrap_or(self)
    }

    pub(super) fn saved_draft(&self) -> (&str, usize) {
        let draft = self.original_draft();
        (&draft.text, draft.cursor)
    }

    pub(super) fn stashed_draft(&self) -> Option<(&str, usize)> {
        self.original_draft()
            .stash
            .as_deref()
            .map(Self::saved_draft)
    }

    pub(super) fn has_unsent(&self) -> bool {
        !self.original_draft().attachments.shots.is_empty()
            || !self.saved_draft().0.is_empty()
            || self.stashed_draft().is_some()
    }

    pub(super) fn load_stash(&mut self, saved: Option<(String, usize)>) {
        self.stash = saved.map(|(text, cursor)| {
            let cursor = cursor.min(text.chars().count());
            Box::new(Self {
                text,
                cursor,
                ..Self::default()
            })
        });
    }

    pub(super) fn swap_draft(&mut self) -> Result<(), &'static str> {
        if self.has_parked_draft() || self.previewing() {
            return Err("Press Esc to restore the draft first");
        }
        if self.text.is_empty() && self.attachments.shots.is_empty() && self.stash.is_none() {
            return Err("No draft to stash");
        }
        let mut other = self.stash.take().unwrap_or_default();
        std::mem::swap(&mut self.history, &mut other.history);
        std::mem::swap(self, &mut other);
        if !other.text.is_empty() || !other.attachments.shots.is_empty() {
            self.stash = Some(other);
        }
        self.break_group();
        Ok(())
    }

    pub(super) fn restore_draft(&mut self) -> bool {
        let Some(previous) = self.parked.take() else {
            return false;
        };
        *self = *previous;
        self.break_group();
        true
    }

    pub(super) fn clear(&mut self) {
        self.imported = false;
        self.attachments = Default::default();
        self.parked = None;
        self.retry_id = None;
        self.text.clear();
        self.block = None;
        self.expanded = false;
        self.cursor = 0;
        self.hist_pos = None;
        self.original = None;
        self.undo.clear();
        self.redo.clear();
        self.break_group();
    }

    pub(super) fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self
            .folded_block()
            .filter(|b| self.cursor == b.end)
            .map_or(self.cursor - 1, |b| b.start);
        self.remove_range(start, self.cursor);
    }

    pub(super) fn delete(&mut self) {
        if self.cursor >= self.chars_len() {
            return;
        }
        let end = self
            .folded_block()
            .filter(|b| self.cursor == b.start)
            .map_or(self.cursor + 1, |b| b.end);
        self.remove_range(self.cursor, end);
    }

    fn remove_range(&mut self, start: usize, end: usize) {
        if start == end {
            return;
        }
        self.checkpoint(if end - start == 1 {
            EditKind::Delete
        } else {
            EditKind::Other
        });
        self.adjust_block(start, end, 0);
        let range = self.byte_of(start)..self.byte_of(end);
        self.text.replace_range(range, "");
        self.cursor = start;
    }

    pub(super) fn left(&mut self) {
        self.set_cursor(self.cursor.saturating_sub(1));
    }

    pub(super) fn right(&mut self) {
        self.set_cursor(self.cursor + 1);
    }

    fn is_word(ch: char) -> bool {
        ch.is_alphanumeric() || ch == '_'
    }

    /// Move to the start of the previous word (Ctrl+←).
    pub(super) fn word_left(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && !Self::is_word(chars[i - 1]) {
            i -= 1;
        }
        while i > 0 && Self::is_word(chars[i - 1]) {
            i -= 1;
        }
        self.set_cursor(i);
    }

    /// Move to the start of the next word (Ctrl+→).
    pub(super) fn word_right(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i < chars.len() && Self::is_word(chars[i]) {
            i += 1;
        }
        while i < chars.len() && !Self::is_word(chars[i]) {
            i += 1;
        }
        self.set_cursor(i);
    }

    pub(super) fn home(&mut self) {
        self.cursor = 0;
        self.break_group();
    }

    pub(super) fn end(&mut self) {
        self.cursor = self.chars_len();
        self.break_group();
    }

    pub(super) fn kill_to_start(&mut self) {
        self.checkpoint(EditKind::Other);
        let b = self.byte_of(self.cursor);
        self.adjust_block(0, self.cursor, 0);
        self.text.drain(..b);
        self.cursor = 0;
        self.break_group();
    }

    pub(super) fn kill_to_end(&mut self) {
        self.checkpoint(EditKind::Other);
        let b = self.byte_of(self.cursor);
        self.adjust_block(self.cursor, self.chars_len(), 0);
        self.text.truncate(b);
        self.break_group();
    }

    /// Delete the word before the caret (Ctrl+W).
    pub(super) fn delete_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        self.remove_range(i, self.cursor);
    }

    /// Delete the word after the caret (Ctrl+Delete).
    pub(super) fn delete_word_forward(&mut self) {
        if self.cursor >= self.chars_len() {
            return;
        }
        let chars: Vec<char> = self.text.chars().collect();
        let mut end = self.cursor.min(chars.len());
        while end < chars.len() && !Self::is_word(chars[end]) {
            end += 1;
        }
        while end < chars.len() && Self::is_word(chars[end]) {
            end += 1;
        }
        self.remove_range(self.cursor, end);
    }

    pub(super) fn newline(&mut self) {
        self.checkpoint(EditKind::Other);
        self.insert_raw('\n');
        self.break_group();
    }

    pub(super) fn undo(&mut self) -> bool {
        let Some(snap) = self.undo.pop() else {
            return false;
        };
        self.redo.push(Snapshot {
            paste: self.block.clone(),
            text: self.text.clone(),
            cursor: self.cursor,
        });
        self.block = snap.paste;
        self.text = snap.text;
        self.cursor = snap.cursor.min(self.chars_len());
        self.hist_pos = None;
        self.break_group();
        true
    }

    pub(super) fn redo(&mut self) -> bool {
        let Some(snap) = self.redo.pop() else {
            return false;
        };
        self.undo.push(Snapshot {
            paste: self.block.clone(),
            text: self.text.clone(),
            cursor: self.cursor,
        });
        self.block = snap.paste;
        self.text = snap.text;
        self.cursor = snap.cursor.min(self.chars_len());
        self.hist_pos = None;
        self.break_group();
        true
    }

    #[cfg(test)]
    pub(super) fn line_count(&self) -> usize {
        self.text.matches('\n').count() + 1
    }

    /// Soft-wrap the buffer for the input box: `(rows, caret_row, caret_col)`.
    /// A long task wraps instead of scrolling horizontally, so the whole thing
    /// stays readable while it is being typed.
    pub(super) fn visual_rows(&self, budget: usize) -> (Vec<String>, usize, usize) {
        let budget = budget.max(1);
        if let Some((display, _, _)) = self.projection() {
            return display.visual_rows(budget);
        }
        let mut rows: Vec<String> = Vec::new();
        let mut caret = (0usize, 0usize);
        let mut base = 0usize; // char index where this logical line starts
        for line in self.text.split('\n') {
            let lchars: Vec<char> = line.chars().collect();
            let caret_local = if self.cursor >= base && self.cursor <= base + lchars.len() {
                Some(self.cursor - base)
            } else {
                None
            };
            let ranges = wrap_ranges(&lchars, budget);
            for &(start, end) in &ranges {
                let mut text = String::new();
                for &ch in &lchars[start..end] {
                    match ch {
                        '\t' => text.push_str("    "),
                        c if c.is_control() => text.push('�'),
                        c => text.push(c),
                    }
                }
                rows.push(text);
                if let Some(cl) = caret_local {
                    if cl >= start && cl <= end {
                        let col = lchars[start..cl].iter().map(|c| cell_width(*c)).sum();
                        caret = (rows.len() - 1, col);
                    }
                }
            }
            // a caret after trailing spaces belongs to the end of the last row
            if caret_local == Some(lchars.len()) {
                if let Some(last) = rows.last() {
                    caret = (rows.len() - 1, UnicodeWidthStr::width(last.as_str()));
                }
            }
            base += lchars.len() + 1;
        }
        if rows.is_empty() {
            rows.push(String::new());
        }
        (rows, caret.0, caret.1)
    }

    /// Char index under a clicked visual `(row, column)`, using the same wrap
    /// rules as [`Self::visual_rows`]. Columns past the end of a row land on
    /// its last character.
    pub(super) fn caret_at_visual(
        &self,
        target_row: usize,
        col: usize,
        budget: usize,
    ) -> Option<usize> {
        let budget = budget.max(1);
        if let Some((display, start, after)) = self.projection() {
            let pos = display.caret_at_visual(target_row, col, budget)?;
            let block = self.folded_block()?;
            return Some(if pos <= start {
                pos
            } else if pos >= after {
                block.end + (pos - after)
            } else {
                block.start + 1
            });
        }
        let mut row = 0usize;
        let mut base = 0usize;
        for line in self.text.split('\n') {
            let lchars: Vec<char> = line.chars().collect();
            for &(start, end) in &wrap_ranges(&lchars, budget) {
                if row == target_row {
                    let mut idx = start;
                    let mut width = 0usize;
                    while idx < end {
                        let cw = cell_width(lchars[idx]);
                        if width + cw > col {
                            break;
                        }
                        width += cw;
                        idx += 1;
                    }
                    // A hard wrap shares a boundary with the next row.
                    // Its end index would put the caret on that row again.
                    if idx == end && end < lchars.len() && lchars[end] != ' ' {
                        idx = idx.saturating_sub(1);
                    }
                    return Some(base + idx);
                }
                row += 1;
            }
            base += lchars.len() + 1;
        }
        None
    }

    pub(super) fn set_cursor(&mut self, idx: usize) {
        self.cursor = idx.min(self.chars_len());
        if let Some(block) = &mut self.block {
            if self.cursor > block.start && self.cursor < block.end {
                block.folded = false;
            }
        }
        self.break_group();
    }

    /// (first char, one-past-last char) of the caret's display line.
    fn caret_line(&self) -> (usize, usize) {
        let chars: Vec<char> = self.text.chars().collect();
        let cur = self.cursor.min(chars.len());
        let start = chars[..cur]
            .iter()
            .rposition(|c| *c == '\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let end = chars[cur..]
            .iter()
            .position(|c| *c == '\n')
            .map(|i| cur + i)
            .unwrap_or(chars.len());
        (start, end)
    }

    pub(super) fn vertical(&mut self, up: bool, budget: usize, recall: bool) {
        let (_, row, col) = self.visual_rows(budget);
        let goal = self
            .goal
            .filter(|&(width, _)| width == budget)
            .map_or(col, |(_, x)| x);
        let next = if up {
            row.checked_sub(1)
        } else {
            Some(row + 1)
        };
        if let Some(index) = next.and_then(|r| self.caret_at_visual(r, goal, budget)) {
            self.set_cursor(index);
            self.goal = Some((budget, goal));
        } else if recall {
            if up {
                self.history_prev();
            } else {
                self.history_next();
            }
        }
    }

    pub(super) fn home_line(&mut self) {
        let (start, _) = self.caret_line();
        self.set_cursor(start);
    }

    pub(super) fn end_line(&mut self) {
        let (_, end) = self.caret_line();
        self.set_cursor(end);
    }

    /// Only direct, single-line requests can offer a preview. External data
    /// and recalled drafts always take the ordinary message path.
    pub(super) fn remember_request(&self) -> Option<&str> {
        let text = self.text.trim();
        if self.imported
            || self.hist_pos.is_some()
            || self.retry_id.is_some()
            || self.has_parked_draft()
            || self.attachments.len() > 0
            || self.attachments.literal
            || text.contains(['\n', '@'])
            || text.ends_with(['?', '？'])
        {
            return None;
        }
        let body = text
            .strip_prefix("请记住")
            .or_else(|| text.strip_prefix("记住"))
            .or_else(|| {
                text.get(..9)
                    .filter(|p| p.eq_ignore_ascii_case("remember "))
                    .map(|_| &text[9..])
            })
            .or_else(|| {
                text.get(..16)
                    .filter(|p| p.eq_ignore_ascii_case("please remember "))
                    .map(|_| &text[16..])
            })?;
        let body = body.trim_start_matches([' ', '：', ':', '，', ',']);
        (!body.is_empty()).then_some(body)
    }

    pub(super) fn is_command(&self) -> bool {
        self.retry_id.is_none()
            && !self.attachments.literal
            && !self.text.contains('\n')
            && self.text.trim_start().starts_with('/')
    }

    pub(super) fn submit(&mut self) -> Option<String> {
        if self.text.trim().is_empty() && !self.attachments.shots.is_empty() {
            self.text = "See attached images.".into();
        }
        if self.text.trim().is_empty() {
            return None;
        }
        let text = if self.is_command() {
            self.text.trim().to_owned()
        } else {
            std::mem::take(&mut self.text)
        };
        if !self.cancel_history() && !self.restore_draft() {
            self.clear();
        }
        Some(text)
    }

    pub(super) fn remember(&mut self, entry: impl Into<HistoryEntry>) {
        let input = match &mut self.parked {
            Some(parked) => parked.as_mut(),
            None => self,
        };
        let entry = entry.into();
        if input.history.last() != Some(&entry) {
            input.history.push(entry);
        }
    }

    pub(super) fn previewing(&self) -> bool {
        self.hist_pos.is_some()
    }

    pub(super) fn cancel_history(&mut self) -> bool {
        let Some(mut original) = self.original.take() else {
            return false;
        };
        original.history = std::mem::take(&mut self.history);
        *self = *original;
        self.break_group();
        true
    }

    pub(super) fn history_prev(&mut self) {
        let Some(pos) = self.hist_pos.unwrap_or(self.history.len()).checked_sub(1) else {
            return;
        };
        if self.original.is_none() {
            let history = std::mem::take(&mut self.history);
            let draft = std::mem::replace(self, Self::with_history(history));
            self.original = Some(Box::new(draft));
        }
        self.hist_pos = Some(pos);
        self.text.clone_from(&self.history[pos].text);
        self.end();
    }

    pub(super) fn history_next(&mut self) {
        let Some(p) = self.hist_pos else { return };
        if p + 1 >= self.history.len() {
            self.cancel_history();
        } else {
            self.hist_pos = Some(p + 1);
            self.text.clone_from(&self.history[p + 1].text);
            self.end();
        }
    }

    pub(super) fn edit_key(&mut self, key: KeyEvent, budget: usize, recall: bool) {
        use KeyCode::*;
        let mods = key.modifiers;
        match key.code {
            code if is_newline(code, mods) => self.newline(),
            Char('z' | 'Z') if mods - KeyModifiers::SHIFT == KeyModifiers::CONTROL => {
                if mods.contains(KeyModifiers::SHIFT) {
                    self.redo();
                } else {
                    self.undo();
                }
            }
            Char('y') if mods == KeyModifiers::CONTROL => {
                self.redo();
            }
            Left if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => self.word_left(),
            Right if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                self.word_right()
            }
            Delete if mods == KeyModifiers::CONTROL => self.delete_word_forward(),
            Backspace if mods == KeyModifiers::CONTROL => self.delete_word(),
            Backspace => self.backspace(),
            Delete => self.delete(),
            Left => self.left(),
            Right => self.right(),
            Home => self.home_line(),
            End => self.end_line(),
            Up | Down if matches!(mods, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                self.vertical(key.code == Up, budget, recall && mods.is_empty());
            }
            Char(c) if mods == KeyModifiers::CONTROL => match c {
                'a' => self.home(),
                'e' => self.end(),
                'u' => self.kill_to_start(),
                'x' => self.kill_to_end(),
                'w' => self.delete_word(),
                _ => {}
            },
            code => {
                if let Some(ch) = accepted_char(&code, mods) {
                    self.insert(ch);
                }
            }
        }
    }
}

fn cell_width(c: char) -> usize {
    if c == '\t' {
        4
    } else {
        UnicodeWidthChar::width(c).unwrap_or(1)
    }
}

/// Keep composer and transcript folding independent of terminal width.
pub(super) fn foldable_paste(lines: usize, chars: usize) -> bool {
    lines > 6 || chars >= 600
}

/// Split one logical line into display rows `(start, end)` char ranges, using
/// the composer's wrap rule: break at the last space that fits, drop the space
/// that caused the break. An empty line yields one empty range.
pub(super) fn wrap_ranges(chars: &[char], budget: usize) -> Vec<(usize, usize)> {
    let budget = budget.max(1);
    if chars.is_empty() {
        return vec![(0, 0)];
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let mut end = i;
        let mut width = 0usize;
        while end < chars.len() {
            let cw = cell_width(chars[end]);
            if width + cw > budget {
                break;
            }
            width += cw;
            end += 1;
        }
        if end == i {
            end = i + 1; // one glyph wider than the box still gets a row
        }
        let break_at = if end < chars.len() && chars[end] != ' ' {
            (i + 1..end).rev().find(|&k| chars[k] == ' ').unwrap_or(end)
        } else {
            end
        };
        out.push((i, break_at));
        i = if break_at < chars.len() && chars[break_at] == ' ' {
            break_at + 1
        } else {
            break_at
        };
    }
    out
}

/// A terminal can encode Ctrl+J as LF, which Windows ConPTY may expose as
/// Ctrl+Enter. In text editors both events must insert a line, never submit.
pub(super) fn is_newline(code: KeyCode, mods: KeyModifiers) -> bool {
    matches!(
        (code, mods),
        (KeyCode::Char('j'), KeyModifiers::CONTROL)
            | (KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT)
    )
}

/// The character a key event produces, if any. Modifiers that mean "command"
/// (Ctrl/Alt) never become text — except AltGr, which terminals report as
/// Ctrl+Alt and which must keep typing `@`, `{`, `\` on many layouts.
pub(super) fn accepted_char(code: &KeyCode, mods: KeyModifiers) -> Option<char> {
    let KeyCode::Char(c) = code else { return None };
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    if ctrl && alt {
        return Some(*c); // AltGr
    }
    if ctrl || alt || mods.contains(KeyModifiers::SUPER) {
        return None;
    }
    Some(*c)
}

#[cfg(test)]
mod tests;
