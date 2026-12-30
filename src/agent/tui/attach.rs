//! An editor owns its attachments. Background workers fill one immutable slot
//! apiece, never an index which might since have moved to a different draft.
use super::{
    clipboard::{paste_image, preview_image, ImagePreview},
    runtime::BackgroundEvent,
    Input, Overlay, Screen,
};
use crate::{
    agent::attachments::{format_reference, load_reference, references, Loaded, Reference},
    llm::ImagePart,
};
use ratatui::{
    crossterm::event::{
        Event, KeyCode as K, KeyEventKind, KeyModifiers as M, MouseButton, MouseEventKind,
    },
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
    Frame,
};
use std::{
    cell::RefCell,
    path::Path,
    sync::{Arc, OnceLock},
};
use tokio::sync::mpsc::UnboundedSender;
type Tx = UnboundedSender<BackgroundEvent>;
type Slot<T> = Arc<OnceLock<Result<T, String>>>;
fn pending<T: Send + Sync + 'static>(
    tx: &Tx,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Slot<T> {
    let slot = Arc::new(OnceLock::new());
    let dest = slot.clone();
    let tx = tx.clone();
    tokio::task::spawn_blocking(move || {
        if Arc::strong_count(&dest) > 1 {
            let _ = dest.set(f());
            let _ = tx.send(BackgroundEvent::AttachmentReady);
        }
    });
    slot
}
fn read<T>(slot: &Slot<T>) -> Result<&T, String> {
    slot.get()
        .ok_or("Loading · wait before sending")?
        .as_ref()
        .map_err(Clone::clone)
}
type Picture = (ImagePart, ImagePreview);
type File = (Loaded, Option<ImagePreview>);
#[derive(Clone)]
struct Item {
    r: Reference,
    slot: Slot<File>,
}
#[derive(Default, Clone)]
pub(super) struct Review {
    pub(super) literal: bool,
    pub(super) shots: Vec<Slot<Picture>>,
    files: Vec<Item>,
    source: String,
    root: String,
    invalid: Option<String>,
}
impl std::fmt::Debug for Review {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Review")
            .field("files", &self.files.len())
            .field("screenshots", &self.shots.len())
            .finish()
    }
}
fn screenshot(tx: &Tx) -> Slot<Picture> {
    pending(tx, || {
        let image = paste_image()?;
        let preview = preview_image(&image)?;
        Ok((image, preview))
    })
}
fn load(cwd: &str, r: &Reference, tx: &Tx) -> Slot<File> {
    let cwd = cwd.to_owned();
    let r = r.clone();
    pending(tx, move || {
        let file = load_reference(Path::new(&cwd), &r)?;
        let preview = file.image.as_ref().map(preview_image).transpose()?;
        Ok((file, preview))
    })
}
fn same(a: &Reference, b: &Reference) -> bool {
    a.path == b.path && a.lines == b.lines
}
impl Review {
    pub(super) fn restore(&mut self, count: usize) {
        for _ in 0..count.min(16) {
            self.shots.push(Arc::new(OnceLock::from(Err(
                "Clipboard image expired · paste again or remove".into(),
            ))));
        }
    }
    pub(super) fn len(&self) -> usize {
        self.files.len() + self.shots.len() + usize::from(self.invalid.is_some())
    }
    fn sync(&mut self, root: &str, text: &str, tx: &Tx) {
        let text = if text.contains('@') { text } else { "" };
        if self.source == text && self.root == root {
            return;
        }
        if self.root != root {
            self.files.clear();
            self.root = root.into()
        }
        self.source = text.into();
        self.invalid = None;
        let old = std::mem::take(&mut self.files);
        match references(text) {
            Ok(refs) => {
                for r in refs {
                    if self.files.iter().any(|i| same(&r, &i.r)) {
                        continue;
                    }
                    if self.files.len() >= 32 {
                        self.invalid =
                            Some("More than 32 file references · split this message".into());
                        break;
                    }
                    let slot = old
                        .iter()
                        .find(|i| same(&i.r, &r))
                        .map(|i| i.slot.clone())
                        .unwrap_or_else(|| load(root, &r, tx));
                    self.files.push(Item { r, slot })
                }
            }
            Err(e) => self.invalid = Some(e),
        }
    }
    fn is_text(&self, i: usize) -> bool {
        self.files
            .get(i)
            .is_some_and(|item| crate::agent::image_media_type(&item.r.path).is_none())
    }
    fn label(&self, i: usize) -> String {
        if let Some(f) = self.files.get(i) {
            format_reference(&f.r.path, f.r.lines)
        } else if i < self.files.len() + self.shots.len() {
            format!("Image {}", 1 + i - self.files.len())
        } else {
            "Reference".into()
        }
    }
    fn preview(&self, i: usize) -> Result<Option<&ImagePreview>, String> {
        if let Some(f) = self.files.get(i) {
            Ok(read(&f.slot)?.1.as_ref())
        } else if let Some(s) = self.shots.get(i - self.files.len()) {
            Ok(Some(&read(s)?.1))
        } else {
            Err(self.invalid.clone().unwrap_or_default())
        }
    }
    pub(super) fn check(&self, vision: Option<bool>) -> Result<(), String> {
        if let Some(e) = &self.invalid {
            return Err(e.clone());
        }
        for i in 0..self.len() {
            let name = self.label(i);
            if self
                .preview(i)
                .map_err(|e| format!("{name} · {e}"))?
                .is_some()
                && vision == Some(false)
            {
                return Err(format!("{name} · model does not support images"));
            }
        }
        Ok(())
    }
    fn package(
        &self,
        text: &str,
        root: &Path,
        vision: Option<bool>,
    ) -> Result<(String, Vec<ImagePart>), String> {
        self.check(vision)?;
        let mut answer = text.to_owned();
        let mut images = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut refs = Vec::new();
        for r in references(if self.literal { "" } else { text })? {
            if refs.iter().any(|p| same(p, &r)) {
                continue;
            }
            let file = load_reference(root, &r)?;
            if let Some(prev) = self.files.iter().find(|i| same(&i.r, &r)) {
                if read(&prev.slot)?.0 != file {
                    return Err(format!(
                        "{} changed · Alt+I then r to reload",
                        format_reference(&r.path, r.lines)
                    ));
                }
            } else if let Some(image) = &file.image {
                preview_image(image)?;
            }
            if seen.insert((file.stamp.path, r.lines)) {
                answer.push_str("\n\n");
                answer.push_str(&file.text);
                if let Some(image) = file.image {
                    images.push(image)
                }
            }
            refs.push(r);
        }
        for (index, shot) in self.shots.iter().enumerate() {
            let (image, preview) = read(shot)?;
            images.push(image.clone());
            answer.push_str(&format!(
                "\n\n[Clipboard image {} · {}x{}]",
                index + 1,
                preview.width,
                preview.height
            ));
        }
        if !images.is_empty() && vision == Some(false) {
            return Err("Model does not support images".into());
        }
        Ok((answer, images))
    }
}
#[derive(Default)]
pub(super) struct Panel {
    pub vision: Option<bool>,
    pub direct_images: usize,
    pub outgoing: Review,
    pub cursor: usize,
    pub open: bool,
    index: usize,
    offset: usize,
    range: Option<String>,
    message: Option<String>,
    hits: RefCell<Vec<(Rect, Action)>>,
}
#[derive(Clone, Copy)]
enum Action {
    Open,
    Choose(usize),
    Line(usize),
    Key(K),
}
impl Screen {
    fn current_editor(&self) -> Option<&Input> {
        if self.has_approval() && !self.approval_draft_focus
            || self.question.is_some()
            || self.planning.review.is_some()
            || self.exit_pending()
            || self.doctor.is_some()
        {
            return None;
        }
        match &self.overlay {
            None => Some(&self.input),
            Some(Overlay::Queue(p)) => p.editor.as_ref(),
            _ => None,
        }
    }
    pub(super) fn refresh_attachments(&mut self, tx: &Tx) {
        let input = match &mut self.overlay {
            None => &mut self.input,
            Some(Overlay::Queue(p)) => {
                let Some(i) = p.editor.as_mut() else { return };
                i
            }
            _ => return,
        };
        if input.text.is_empty() {
            input.attachments.literal = false
        }
        let text = if input.is_command() || input.attachments.literal {
            ""
        } else {
            &input.text
        };
        input.attachments.sync(&self.cwd, text, tx);
        if input.attachments.len() == 0 {
            self.attach.open = false
        }
        self.attach.index = self
            .attach
            .index
            .min(input.attachments.len().saturating_sub(1));
    }
    pub(super) fn submit_draft(&mut self) -> Option<String> {
        let review = &self.input.attachments;
        if review.len() > 0 || review.literal {
            if let Err(e) = review.check(self.attach.vision) {
                self.flash(e);
                return None;
            }
            if self.input.is_command()
                || ((self.busy || self.delivery.choice.is_some())
                    && !matches!(self.send_mode(), super::delivery::Mode::Queue))
            {
                self.flash("Attachments require a regular message or Queue · Alt+I to review");
                return None;
            }
            self.attach.cursor = self.input.cursor;
            self.attach.outgoing = review.clone();
        } else {
            self.attach.outgoing = Review::default()
        }
        self.input.submit()
    }
    pub(super) async fn package_draft(
        &mut self,
        task: &str,
        vision: Option<bool>,
    ) -> Result<(String, Vec<ImagePart>), String> {
        let mut review = std::mem::take(&mut self.attach.outgoing);
        if let Some(item) = &self.state.inflight {
            review = item.attachments.clone();
            if item.screenshots > review.shots.len() {
                return Err("Clipboard image expired · edit /queue before sending".into());
            }
        }
        if review.len() == 0 && !task.contains('@') {
            return Ok((task.into(), vec![]));
        }
        let cwd = self.cwd.clone();
        let text = task.to_owned();
        tokio::task::spawn_blocking(move || review.package(&text, Path::new(&cwd), vision))
            .await
            .map_err(|e| e.to_string())?
    }
}

impl Screen {
    fn edit_files(&mut self) -> &mut Input {
        if let Some(Overlay::Queue(panel)) = &mut self.overlay {
            return panel.editor.as_mut().expect("active editor");
        }
        &mut self.input
    }
    fn replace_reference(&mut self, r: &Reference, replacement: &str) {
        let input = self.edit_files();
        let mut text = input.text.clone();
        let mut cursor = input.byte_of(input.cursor);
        let spans = references(&text).unwrap_or_default();
        for item in spans.into_iter().rev().filter(|t| same(t, r)) {
            let span = item.span;
            if cursor >= span.end {
                cursor = cursor - span.len() + replacement.len()
            } else if cursor > span.start {
                cursor = span.start + replacement.len()
            }
            text.replace_range(span, replacement)
        }
        let caret = text[..cursor].chars().count();
        input.set_text(text);
        input.set_cursor(caret);
        self.hints_hidden = true;
    }
    fn apply_range(&mut self, tx: &Tx) {
        let i = self.attach.index;
        let Some(item) = self.edit_files().attachments.files.get(i) else {
            return;
        };
        let r = item.r.clone();
        let raw = self.attach.range.as_deref().unwrap_or("").trim();
        let (a, b) = raw.split_once('-').unwrap_or((raw, raw));
        let lines = match (a.parse(), b.parse()) {
            (Ok(a), Ok(b)) if a > 0 && b >= a => Some((a, b)),
            _ if raw.is_empty() => None,
            _ => {
                self.attach.message = Some("Use first-last, e.g. 2-3".into());
                return;
            }
        };
        self.replace_reference(&r, &format_reference(&r.path, lines));
        self.attach.range = None;
        self.attach.offset = 0;
        self.refresh_attachments(tx)
    }
    pub(super) fn attachment_event(&mut self, event: &Event, tx: &Tx) -> bool {
        self.attachment_input(event, tx, screenshot)
    }
    fn attachment_input(
        &mut self,
        event: &Event,
        tx: &Tx,
        paste: impl Fn(&Tx) -> Slot<Picture>,
    ) -> bool {
        let Some(input) = self.current_editor() else {
            self.attach.open = false;
            return false;
        };
        let n = input.attachments.len();
        let open = self.attach.open && n > 0;
        let action = match event {
            Event::Key(k)
                if k.kind == KeyEventKind::Press
                    && k.modifiers == M::ALT
                    && k.code == K::Char('i') =>
            {
                Action::Open
            }
            Event::Key(k)
                if k.kind == KeyEventKind::Press
                    && k.modifiers == M::CONTROL
                    && k.code == K::Char('v')
                    && !open =>
            {
                if self.browse.get() && self.overlay.is_none() {
                    return false;
                }
                if input.is_command() {
                    self.flash("Paste images into a message");
                    return true;
                }
                if input.attachments.shots.len() >= 16 {
                    self.flash("Limit 16 screenshots per message");
                    return true;
                }
                let editor = self.edit_files();
                editor.attachments.shots.push(paste(tx));
                self.attach.index = editor.attachments.len() - 1;
                self.draft_changed();
                return true;
            }
            Event::Key(k) if k.code == K::Char('c') && k.modifiers == M::CONTROL => {
                self.attach.open = false;
                return false;
            }
            Event::Key(k) if open && k.kind != KeyEventKind::Release => Action::Key(k.code),
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let Some(a) = self
                    .attach
                    .hits
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(Position::new(m.column, m.row)))
                    .map(|(_, a)| *a)
                else {
                    return open;
                };
                a
            }
            Event::Mouse(m) if open && m.kind == MouseEventKind::ScrollDown => {
                Action::Key(K::PageDown)
            }
            Event::Mouse(m) if open && m.kind == MouseEventKind::ScrollUp => Action::Key(K::PageUp),
            Event::Paste(s) if open => {
                if let Some(r) = &mut self.attach.range {
                    r.extend(
                        s.chars()
                            .filter(|c| c.is_ascii_digit() || *c == '-')
                            .take(20),
                    )
                }
                return true;
            }
            _ => return open && matches!(event, Event::Key(_) | Event::Mouse(_)),
        };
        self.attach.message = None;
        let i = self.attach.index;
        match action {
            Action::Open => {
                if n == 0 {
                    self.flash("Type @ to find files · Ctrl+V paste image");
                    return true;
                }
                self.attach.open = !open;
                self.attach.range = None;
                self.attach.offset = 0;
                self.contextual_keys = false;
            }
            Action::Choose(j) if j < n => {
                self.attach.index = j;
                self.attach.range = None;
                self.attach.offset = 0
            }
            Action::Line(line) => {
                if let Some(start) = self
                    .attach
                    .range
                    .as_deref()
                    .and_then(|s| s.trim_end_matches('-').parse::<usize>().ok())
                {
                    self.attach.range = Some(format!("{}-{}", line.min(start), line.max(start)));
                    self.apply_range(tx)
                } else {
                    self.attach.range = Some(format!("{line}-"))
                }
            }
            Action::Key(code) if open => {
                if let Some(range) = &mut self.attach.range {
                    match code {
                        K::Esc => self.attach.range = None,
                        K::Char(c) if (c.is_ascii_digit() || c == '-') && range.len() < 21 => {
                            range.push(c)
                        }
                        K::Backspace => {
                            range.pop();
                        }
                        K::Enter => self.apply_range(tx),
                        K::PageDown => self.attach.offset += 6,
                        K::PageUp => self.attach.offset = self.attach.offset.saturating_sub(6),
                        _ => {}
                    }
                } else {
                    let input = self.current_editor().unwrap();
                    let files = input.attachments.files.len();
                    match code {
                        K::Esc | K::Enter => self.attach.open = false,
                        K::Down | K::Right | K::Tab | K::Up | K::Left => {
                            self.attach.index = if matches!(code, K::Up | K::Left) {
                                (i + n - 1) % n
                            } else {
                                (i + 1) % n
                            };
                            self.attach.offset = 0;
                        }
                        K::PageDown => self.attach.offset += 6,
                        K::PageUp => self.attach.offset = self.attach.offset.saturating_sub(6),
                        K::Char('s') if input.attachments.is_text(i) => {
                            self.attach.range = Some(String::new())
                        }
                        K::Char('r') => {
                            let root = self.cwd.clone();
                            let review = &mut self.edit_files().attachments;
                            if let Some(f) = review.files.get_mut(i) {
                                f.slot = load(&root, &f.r, tx)
                            } else if let Some(s) = review.shots.get_mut(i - files) {
                                *s = paste(tx)
                            }
                        }
                        K::Delete | K::Char('d') => {
                            if let Some(f) = input.attachments.files.get(i) {
                                let r = f.r.clone();
                                self.replace_reference(&r, "")
                            } else if i - files < input.attachments.shots.len() {
                                self.edit_files().attachments.shots.remove(i - files);
                            } else {
                                self.attach.open = false
                            }
                            self.attach.offset = 0;
                            self.refresh_attachments(tx)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        self.draft_changed();
        true
    }
}
impl Review {
    fn summary(&self, i: usize) -> String {
        let status = match self.preview(i) {
            Ok(Some(p)) => format!("{}x{} Ready", p.width, p.height),
            Ok(None) => {
                if read(&self.files[i].slot).is_ok_and(|f| f.0.truncated) {
                    "Truncated · 64 KiB".into()
                } else {
                    "Ready".into()
                }
            }
            Err(e) if e.starts_with(&self.label(i)) => {
                return super::theme::sanitize_terminal(&e).replace('\n', " ")
            }
            Err(e) => e,
        };
        super::theme::sanitize_terminal(&format!("{}  {status}", self.label(i))).replace('\n', " ")
    }
}
impl Screen {
    pub(super) fn draw_attachments(&self, f: &mut Frame) {
        use super::{theme::sanitize_terminal, ui};
        let mut hits = self.attach.hits.borrow_mut();
        hits.clear();
        let Some(editor) = self.current_editor() else {
            return;
        };
        let review = &editor.attachments;
        let n = review.len();
        let area = f.area();
        if n == 0 || area.height < 5 || area.width < 12 {
            return;
        }
        let t = self.theme;
        let a = &self.attach;
        let index = a.index.min(n - 1);
        let style = t.body();
        let key = t.key_style();
        if !a.open {
            if !self.hints_hidden && self.mentions.choices(editor).is_some()
                || matches!(&self.overlay,Some(Overlay::Queue(q)) if q.choosing_file())
            {
                return;
            }
            let summary = (0..n)
                .map(|i| review.summary(i))
                .collect::<Vec<_>>()
                .join("  ·  ");
            let row = ui::row(area, 0);
            f.render_widget(ratatui::widgets::Clear, row);
            let label = format!("  Alt+I  {n}  ");
            let text = ui::fit(
                &summary,
                usize::from(area.width).saturating_sub(label.len()),
                t.glyphs.ellipsis,
            );
            f.render_widget(
                Line::from(vec![Span::styled(label, key), Span::styled(text, style)]),
                row,
            );
            hits.push((row, Action::Open));
            return;
        }
        f.render_widget(ratatui::widgets::Clear, area);
        // Keep the composer caret out of the review.
        f.set_cursor_position(Position::new(area.x, area.bottom() - 1));
        let inner = ui::inset(area, 2);
        let w = usize::from(inner.width);
        let row = |i| ui::row(inner, i);
        let fit = |s: &str| ui::fit(s, w, t.glyphs.ellipsis);
        f.render_widget(
            Line::styled(
                format!("Attachments   {} / {}   ↑ ↓ select", index + 1, n),
                key,
            ),
            row(0),
        );
        let count = n
            .min(usize::from(inner.height.saturating_sub(7)))
            .clamp(1, 4);
        let start = index.saturating_sub(count - 1);
        for (j, i) in (start..n).take(count).enumerate() {
            let r = row(1 + j as u16);
            let selected = i == index;
            let title = format!(
                "{} {}  {}",
                if selected { ">" } else { " " },
                i + 1,
                review.summary(i)
            );
            f.render_widget(
                Line::styled(fit(&title), if selected { t.selection() } else { style }),
                r,
            );
            hits.push((r, Action::Choose(i)))
        }
        let mut y = count as u16 + 2;
        let foot = inner.height - 1;
        let body_end = foot.saturating_sub(1);
        let mut detail = None;
        let text_file = review.is_text(index);
        match review.preview(index) {
            Err(error) => detail = Some(error),
            Ok(Some(image)) => {
                let height =
                    usize::from(body_end.saturating_sub(y)).min(image.pixels.len().div_ceil(2));
                let width = w.min(image.pixels.first().map_or(0, Vec::len));
                for j in 0..height {
                    let mut line = Line::default();
                    for x in 0..width {
                        let px = |k: usize| {
                            image.pixels[k * image.pixels.len() / (2 * height)]
                                [x * image.pixels[0].len() / width]
                        };
                        line.push_span(Span::styled(
                            "▀",
                            Style::default().fg(px(j * 2)).bg(px(j * 2 + 1)),
                        ));
                    }
                    f.render_widget(line, row(y));
                    y += 1
                }
                if a.vision == Some(false) {
                    detail = Some("This model does not support images".into())
                }
            }
            Ok(None) => {
                let file = &review.files[index];
                let loaded = &read(&file.slot).unwrap().0;
                let first = file.r.lines.map_or(1, |r| r.0);
                let body = loaded.text.split_once('\n').map_or("", |(_, body)| body);
                let raw = sanitize_terminal(body);
                let mut lines = Vec::new();
                for (j, line) in raw.lines().enumerate() {
                    let number = first + j;
                    for (k, part) in
                        super::split_rows(line, w.saturating_sub(8).max(1), true).enumerate()
                    {
                        lines.push((
                            number,
                            if k == 0 {
                                format!("{number:>6}  {part}")
                            } else {
                                format!("        {part}")
                            },
                        ))
                    }
                }
                let offset = a.offset.min(lines.len().saturating_sub(1));
                for (number, line) in lines.iter().skip(offset) {
                    if y >= body_end {
                        break;
                    }
                    let r = row(y);
                    f.render_widget(Line::styled(line.as_str(), style), r);
                    hits.push((r, Action::Line(*number)));
                    y += 1;
                }
                if loaded.truncated {
                    detail =
                        Some("Truncated at 64 KiB · select lines for a different excerpt".into())
                } else if lines.len() > usize::from(body_end.saturating_sub(count as u16 + 2)) {
                    detail = Some(format!("PgUp/PgDn · row {} of {}", offset + 1, lines.len()))
                }
            }
        }
        if let Some(msg) = a.message.as_ref().or(detail.as_ref()) {
            f.render_widget(
                Line::styled(fit(&sanitize_terminal(msg)), Style::default().fg(t.warn)),
                row(foot - 1),
            );
        }
        if let Some(range) = &a.range {
            f.render_widget(
                Line::styled(
                    fit(&format!("Lines  {range}▏   Enter apply · Esc cancel")),
                    key,
                ),
                row(foot),
            );
            hits.push((row(foot), Action::Key(K::Enter)));
        } else {
            let mut x = inner.x;
            for (label, k) in [
                ("s Lines", K::Char('s')),
                ("r Reload", K::Char('r')),
                ("d Remove", K::Char('d')),
                ("Enter Done", K::Enter),
            ] {
                if k == K::Char('s') && !text_file {
                    continue;
                }
                let r = Rect::new(x, inner.y + foot, label.len() as u16, 1).intersection(inner);
                f.render_widget(Line::styled(label, key), r);
                hits.push((r, Action::Key(k)));
                x += label.len() as u16 + 3;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_screen;
    use super::*;
    use ratatui::crossterm::event::KeyEvent;

    fn event(code: K, modifiers: M) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }
    fn test_paste(id: u8) -> Slot<Picture> {
        let mut bytes = std::io::Cursor::new(vec![]);
        image::RgbaImage::from_pixel(4, 3, image::Rgba([id, 4, 5, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let image = ImagePart::new("image/png", bytes.get_ref());
        let preview = preview_image(&image).unwrap();
        Arc::new(OnceLock::from(Ok((image, preview))))
    }
    #[tokio::test]
    async fn paste_remove_and_send_preserves_editor_and_only_the_second_photo() {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let mut s = test_screen();
        s.input.set_text("前文 后文".into());
        s.input.set_cursor(2);
        for i in 1..=2 {
            assert!(s.attachment_input(&event(K::Char('v'), M::CONTROL), &tx, |_| test_paste(i)));
            assert_eq!(s.input.cursor, 2);
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        s.attachment_event(&event(K::Char('i'), M::ALT), &tx);
        terminal.draw(|f| s.draw(f)).unwrap();
        assert!(s.attach.open);
        assert_eq!(s.attach.index, 1);
        s.attachment_event(&event(K::Up, M::NONE), &tx);
        s.attachment_event(&event(K::Char('d'), M::NONE), &tx);
        s.attachment_event(&event(K::Esc, M::NONE), &tx);
        assert_eq!(s.input.cursor, 2);
        assert_eq!(s.input.text, "前文 后文");
        s.attach.vision = Some(false);
        assert!(s.submit_draft().is_none());
        assert_eq!(s.input.attachments.shots.len(), 1);
        s.attach.vision = Some(true);
        let prompt = s.submit_draft().unwrap();
        let (text, images) = s.package_draft(&prompt, Some(true)).await.unwrap();
        assert!(text.starts_with("前文 后文\n\n[Clipboard image 1 · 4x3]"));
        assert_eq!(images, [read(&test_paste(2)).unwrap().0.clone()]);
        assert_eq!(s.input.attachments.len(), 0);
        assert_eq!(s.attach.outgoing.len(), 0);
    }
    #[tokio::test]
    async fn pending_or_expired_image_never_degrades_to_text_and_queue_owns_its_photo() {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let mut s = test_screen();
        s.input.set_text("keep".into());
        let slot = Slot::default();
        s.attachment_input(&event(K::Char('v'), M::CONTROL), &tx, |_| slot.clone());
        assert!(s.submit_draft().is_none());
        assert_eq!(s.input.text, "keep");
        slot.set(read(&test_paste(7)).cloned()).unwrap();
        let task = s.submit_draft().unwrap();
        s.enqueue(task.clone());
        let entry = s.queued.front().unwrap();
        let json = serde_json::to_string(entry).unwrap();
        assert!(!json.contains("base64") && !json.contains("iVBOR"));
        assert_eq!(entry.screenshots, 1);
        assert_eq!(s.input.attachments.len(), 0);
        let expired = serde_json::from_str(&json).unwrap();
        s.state.inflight = Some(expired);
        assert!(s.package_draft(&task, None).await.is_err());
        s.state.inflight = s.queued.pop_front();
        let (_, photos) = s.package_draft(&task, None).await.unwrap();
        assert_eq!(photos, [read(&test_paste(7)).unwrap().0.clone()]);
    }
}
