use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// One undo step: the whole buffer plus caret. A task is normally short, so
/// cloning the text is cheaper (and far less bug-prone) than an op log.
#[derive(Debug, Clone)]
struct Snapshot {
    text: String,
    cursor: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Type,
    Delete,
    Other,
}

/// Multi-line editor state: text + a char-indexed caret + recallable history
/// (↑/↓), with readline-style shortcuts (Ctrl+A/E/U/K/W), word-wise motions
/// (Ctrl+←/→), and an undo stack (Ctrl+Z / Ctrl+Y).
#[derive(Debug, Clone, Default)]
pub(super) struct Input {
    pub(super) text: String,
    /// caret position in CHARS (not bytes); always <= char count
    pub(super) cursor: usize,
    history: Vec<String>,
    /// A palette command temporarily borrows the editor from an unsent draft.
    parked: Option<Box<Self>>,
    /// `Some(i)` while browsing history; the live draft is stashed meanwhile.
    hist_pos: Option<usize>,
    draft: String,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// Timestamp/kind of the last snapshot, so a run of keystrokes undoes as
    /// one step instead of one character at a time.
    last_edit: Option<(std::time::Instant, EditKind)>,
}

impl Input {
    pub(super) fn with_history(history: Vec<String>) -> Self {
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
        let now = std::time::Instant::now();
        let coalesce = self
            .last_edit
            .map(|(at, prev)| prev == kind && now.duration_since(at) <= Self::COALESCE)
            .unwrap_or(false);
        self.last_edit = Some((now, kind));
        if coalesce {
            return;
        }
        self.undo.push(Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
        });
        if self.undo.len() > Self::UNDO_CAP {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Movement ends the current typing run, so the next edit is its own step.
    fn break_group(&mut self) {
        self.last_edit = None;
    }

    fn insert_raw(&mut self, ch: char) {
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
        self.checkpoint(EditKind::Type);
        let mut after_cr = false;
        for ch in text.chars() {
            match ch {
                '\r' => {
                    self.insert_raw('\n');
                    after_cr = true;
                }
                '\n' if after_cr => after_cr = false,
                c => {
                    self.insert_raw(c);
                    after_cr = false;
                }
            }
        }
    }

    pub(super) fn set_text(&mut self, text: String) {
        self.checkpoint(EditKind::Other);
        self.text = text;
        self.cursor = self.chars_len();
        self.hist_pos = None;
        self.break_group();
    }

    /// Replace just the active reference. Preserve the suffix and keep the
    /// caret next to the inserted file, even in a multi-line draft.
    pub(super) fn insert_mention(&mut self, path: &str) {
        let end = self.byte_of(self.cursor);
        let start = self.text[..end]
            .trim_end_matches(|c: char| !c.is_whitespace())
            .len();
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
        if self.parked.is_none()
            && !self.text.is_empty()
            && !self.text.trim_start().starts_with('/')
        {
            let previous = std::mem::take(self);
            self.parked = Some(Box::new(previous));
        }
        self.set_text(format!("{command} "));
    }

    pub(super) fn has_parked_draft(&self) -> bool {
        self.parked.is_some()
    }

    pub(super) fn saved_draft(&self) -> (&str, usize) {
        let draft = self.parked.as_deref().unwrap_or(self);
        (&draft.text, draft.cursor)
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
        self.parked = None;
        self.text.clear();
        self.cursor = 0;
        self.hist_pos = None;
        self.draft.clear();
        self.undo.clear();
        self.redo.clear();
        self.break_group();
    }

    pub(super) fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.checkpoint(EditKind::Delete);
        let b = self.byte_of(self.cursor - 1);
        self.text.remove(b);
        self.cursor -= 1;
    }

    pub(super) fn delete(&mut self) {
        if self.cursor >= self.chars_len() {
            return;
        }
        self.checkpoint(EditKind::Delete);
        let b = self.byte_of(self.cursor);
        self.text.remove(b);
    }

    pub(super) fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
        self.break_group();
    }

    pub(super) fn right(&mut self) {
        if self.cursor < self.chars_len() {
            self.cursor += 1;
        }
        self.break_group();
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
        self.cursor = i;
        self.break_group();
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
        self.cursor = i;
        self.break_group();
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
        self.text.drain(..b);
        self.cursor = 0;
        self.break_group();
    }

    pub(super) fn kill_to_end(&mut self) {
        self.checkpoint(EditKind::Other);
        let b = self.byte_of(self.cursor);
        self.text.truncate(b);
        self.break_group();
    }

    /// Delete the word before the caret (Ctrl+W).
    pub(super) fn delete_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.checkpoint(EditKind::Delete);
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let (bs, be) = (self.byte_of(i), self.byte_of(self.cursor));
        self.text.replace_range(bs..be, "");
        self.cursor = i;
    }

    /// Delete the word after the caret (Ctrl+Delete).
    pub(super) fn delete_word_forward(&mut self) {
        if self.cursor >= self.chars_len() {
            return;
        }
        self.checkpoint(EditKind::Delete);
        let chars: Vec<char> = self.text.chars().collect();
        let mut end = self.cursor.min(chars.len());
        while end < chars.len() && !Self::is_word(chars[end]) {
            end += 1;
        }
        while end < chars.len() && Self::is_word(chars[end]) {
            end += 1;
        }
        let (bs, be) = (self.byte_of(self.cursor), self.byte_of(end));
        self.text.replace_range(bs..be, "");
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
            text: self.text.clone(),
            cursor: self.cursor,
        });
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
            text: self.text.clone(),
            cursor: self.cursor,
        });
        self.text = snap.text;
        self.cursor = snap.cursor.min(self.chars_len());
        self.hist_pos = None;
        self.break_group();
        true
    }

    pub(super) fn line_count(&self) -> usize {
        self.text.matches('\n').count() + 1
    }

    /// Soft-wrap the buffer for the input box: `(rows, caret_row, caret_col)`.
    /// A long task wraps instead of scrolling horizontally, so the whole thing
    /// stays readable while it is being typed.
    pub(super) fn visual_rows(&self, budget: usize) -> (Vec<String>, usize, usize) {
        let budget = budget.max(1);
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
                let text: String = lchars[start..end].iter().collect();
                rows.push(text);
                if let Some(cl) = caret_local {
                    if cl >= start && cl <= end {
                        let col = lchars[start..cl]
                            .iter()
                            .map(|c| UnicodeWidthChar::width(*c).unwrap_or(0))
                            .sum();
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
        let mut row = 0usize;
        let mut base = 0usize;
        for line in self.text.split('\n') {
            let lchars: Vec<char> = line.chars().collect();
            for &(start, end) in &wrap_ranges(&lchars, budget) {
                if row == target_row {
                    let mut idx = start;
                    let mut width = 0usize;
                    while idx < end {
                        let cw = UnicodeWidthChar::width(lchars[idx]).unwrap_or(0);
                        if width + cw > col {
                            break;
                        }
                        width += cw;
                        idx += 1;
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
        self.hist_pos = None;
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

    pub(super) fn up(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let cur = self.cursor.min(chars.len());
        let start = chars[..cur]
            .iter()
            .rposition(|c| *c == '\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        if start == 0 {
            return;
        }
        let col = cur - start;
        let prev_start = chars[..start - 1]
            .iter()
            .rposition(|c| *c == '\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let prev_len = (start - 1) - prev_start;
        self.cursor = prev_start + col.min(prev_len);
    }

    pub(super) fn down(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let cur = self.cursor.min(chars.len());
        let line_start = chars[..cur]
            .iter()
            .rposition(|c| *c == '\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let line_end = chars[cur..]
            .iter()
            .position(|c| *c == '\n')
            .map(|i| cur + i)
            .unwrap_or(chars.len());
        if line_end >= chars.len() {
            return;
        }
        let col = cur - line_start;
        let next_start = line_end + 1;
        let next_len = chars[next_start..]
            .iter()
            .position(|c| *c == '\n')
            .unwrap_or(chars.len() - next_start);
        self.cursor = next_start + col.min(next_len);
    }

    pub(super) fn home_line(&mut self) {
        let (start, _) = self.caret_line();
        self.cursor = start;
    }

    pub(super) fn end_line(&mut self) {
        let (_, end) = self.caret_line();
        self.cursor = end;
    }

    /// Trimmed submission; empty input clears without pushing history.
    pub(super) fn submit(&mut self) -> Option<String> {
        let t = self.text.trim().to_string();
        if !self.restore_draft() {
            self.clear();
        }
        if !t.is_empty() {
            self.history.push(t.clone());
        }
        if t.is_empty() {
            None
        } else {
            Some(t)
        }
    }

    pub(super) fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let pos = match self.hist_pos {
            None => {
                self.draft = self.text.clone();
                self.history.len() - 1
            }
            Some(0) => return,
            Some(p) => p - 1,
        };
        self.hist_pos = Some(pos);
        self.text = self.history[pos].clone();
        self.end();
    }

    pub(super) fn history_next(&mut self) {
        let Some(p) = self.hist_pos else { return };
        if p + 1 >= self.history.len() {
            self.hist_pos = None;
            self.text = std::mem::take(&mut self.draft);
        } else {
            self.hist_pos = Some(p + 1);
            self.text = self.history[p + 1].clone();
        }
        self.end();
    }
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
            let cw = UnicodeWidthChar::width(chars[end]).unwrap_or(0);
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
