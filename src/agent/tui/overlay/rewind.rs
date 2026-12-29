//! A question is the boundary: its zero-based index is the number of turns
//! retained. The caller resolves checkpoints only after the user picks one.
use std::cell::Cell;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::{source_rows, theme::sanitize_terminal, ui};
use super::{centred, clear_block, draw_shortcuts, Hit, Theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Chat,
    Files,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Close,
    Review(usize),
    Apply(usize, Scope),
}

const SCOPES: [(Scope, &str, &str); 3] = [
    (Scope::Chat, "Chat only", "Keep files unchanged"),
    (Scope::Files, "Files only", "Keep the whole chat"),
    (Scope::Both, "Files and chat", "Restore both to this point"),
];

#[derive(Debug, Clone)]
struct Review {
    paths: Vec<(String, bool)>,
    diffs: Vec<String>,
    chat_disabled: Option<String>,
    files_disabled: Option<String>,
    cursor: usize,
    offset: Cell<usize>,
    limit: Cell<usize>,
}

impl Review {
    fn disabled(&self, scope: Scope) -> Option<&str> {
        match scope {
            Scope::Chat => self.chat_disabled.as_deref(),
            Scope::Files => self.files_disabled.as_deref(),
            Scope::Both => self
                .chat_disabled
                .as_deref()
                .or(self.files_disabled.as_deref()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Rewind {
    session: String,
    questions: Vec<String>,
    query: String,
    visible: Vec<usize>,
    changes: Vec<Option<(usize, bool)>>,
    cursor: usize,
    review: Option<Review>,
    page: Cell<usize>,
    ready: Cell<bool>,
    pub error: Option<String>,
}

fn plain(text: &str) -> String {
    sanitize_terminal(text).replace('\n', " ")
}

impl Rewind {
    pub fn new(session: String, questions: Vec<String>) -> Self {
        Self {
            session: plain(&session),
            cursor: questions.len().saturating_sub(1),
            query: String::new(),
            visible: (0..questions.len()).collect(),
            questions,
            changes: Vec::new(),
            review: None,
            page: Cell::new(1),
            ready: Cell::new(false),
            error: None,
        }
    }

    /// Hints describe writes recorded at the time of each question. Only
    /// the next step checks what can still be restored on disk.
    pub fn set_changes(&mut self, changes: Vec<Option<(usize, bool)>>) {
        self.changes = changes;
    }

    /// Paths are display labels. A true flag means the path will be removed.
    pub fn set_review(
        &mut self,
        paths: Vec<(String, bool)>,
        chat_disabled: Option<String>,
        files_disabled: Option<String>,
    ) {
        if self.visible.is_empty() {
            return;
        }
        let files_disabled = files_disabled.or_else(|| {
            paths
                .is_empty()
                .then(|| "No file changes to restore.".into())
        });
        self.review = Some(Review {
            diffs: Vec::new(),
            paths: paths
                .into_iter()
                .map(|(path, remove)| (sanitize_terminal(&path).replace('\n', "\\n"), remove))
                .collect(),
            chat_disabled: chat_disabled.map(|text| plain(&text)),
            files_disabled: files_disabled.map(|text| plain(&text)),
            cursor: 0,
            offset: Cell::default(),
            limit: Cell::default(),
        });
        self.ready.set(false);
        self.error = None;
    }

    pub fn set_diffs(&mut self, diffs: Vec<String>) {
        if let Some(r) = &mut self.review {
            r.diffs = diffs;
        }
    }
    pub fn select(&mut self, index: usize) {
        if let Some(review) = &mut self.review {
            review.cursor = index.min(SCOPES.len() - 1);
            review.offset.set(0);
            self.ready.set(false);
        } else {
            self.cursor = index.min(self.visible.len().saturating_sub(1));
            self.error = None;
        }
    }

    /// The wheel moves through prompts first, and scrolls the file preview
    /// on the second step without changing the selected restoration scope.
    pub fn step(&mut self, delta: isize) {
        if let Some(review) = &self.review {
            review.offset.set(
                review
                    .offset
                    .get()
                    .saturating_add_signed(delta)
                    .min(review.limit.get()),
            );
        } else {
            self.select(self.cursor.saturating_add_signed(delta));
        }
    }

    // The cursor moves through filtered rows. Checkpoints always use the
    // original conversation index, even when the result list has one row.
    fn refilter(&mut self) {
        let selected = self.visible.get(self.cursor).copied();
        let q = self.query.to_lowercase();
        self.visible = (0..self.questions.len())
            .filter(|&i| q.is_empty() || self.question(i).to_lowercase().contains(&q))
            .collect();
        self.cursor = selected
            .and_then(|id| self.visible.binary_search(&id).ok())
            .unwrap_or_else(|| self.visible.len().saturating_sub(1));
        self.error = None;
    }

    pub fn key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        if self.review.is_none() && (key.modifiers - KeyModifiers::SHIFT).is_empty() {
            match key.code {
                KeyCode::Char(c) if !c.is_control() => {
                    self.query.push(c);
                    self.refilter();
                    return Action::None;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.refilter();
                    return Action::None;
                }
                KeyCode::Esc if !self.query.is_empty() && key.kind == KeyEventKind::Press => {
                    self.query.clear();
                    self.refilter();
                    return Action::None;
                }
                _ => {}
            }
        }
        if !key.modifiers.is_empty() {
            return Action::None;
        }
        let cursor = self.review.as_ref().map_or(self.cursor, |r| r.cursor);
        match key.code {
            KeyCode::Esc if key.kind == KeyEventKind::Press => {
                if self.review.take().is_none() {
                    return Action::Close;
                }
                self.error = None;
                self.ready.set(false);
            }
            KeyCode::Up => self.select(cursor.saturating_sub(1)),
            KeyCode::Down => self.select(cursor.saturating_add(1)),
            KeyCode::Home => self.step(isize::MIN),
            KeyCode::End => self.step(isize::MAX),
            KeyCode::PageUp => self.step(-(self.page.get() as isize)),
            KeyCode::PageDown => self.step(self.page.get() as isize),
            KeyCode::Enter if key.kind == KeyEventKind::Press && !self.visible.is_empty() => {
                let Some(review) = &self.review else {
                    return Action::Review(self.visible[self.cursor]);
                };
                let scope = SCOPES[review.cursor].0;
                if self.ready.replace(false)
                    && review.disabled(scope).is_none()
                    && self.error.is_none()
                {
                    return Action::Apply(self.visible[self.cursor], scope);
                }
            }
            _ => {}
        }
        Action::None
    }

    pub(super) fn reviewing(&self) -> bool {
        self.review.is_some()
    }

    fn keys(&self, width: u16) -> &'static str {
        if self.review.is_none() {
            if self.visible.is_empty() {
                "Esc clear filter"
            } else if !self.query.is_empty() {
                "Enter review · Esc clear filter"
            } else if width < 26 {
                "Enter · Esc"
            } else if width < 52 {
                "Enter review · Esc cancel"
            } else {
                "Up previous · Down next · Enter review · Esc cancel"
            }
        } else if !self.ready.get() || self.error.is_some() {
            if width < 37 || self.page.get() == 0 {
                "Esc back"
            } else {
                "Up previous · Down next · Esc back"
            }
        } else if width < 50 {
            "Enter rewind · Esc back"
        } else {
            "Up previous · Down next · Enter rewind · Esc back"
        }
    }

    pub fn shortcut(&self, hit: Hit, position: Position, theme: Theme) -> Option<KeyEvent> {
        let keys = self.keys(hit.footer.width);
        ui::shortcut_event(
            hit.footer,
            theme,
            &format!("{keys}\n{SCROLL_KEYS}"),
            position,
        )
    }

    fn question(&self, index: usize) -> String {
        let text = plain(&self.questions[index]);
        if text.trim().is_empty() {
            "[Attachment]".into()
        } else {
            text.trim().to_owned()
        }
    }

    fn kept(&self) -> String {
        match self.visible[self.cursor] {
            0 => "Start with an empty chat".into(),
            1 => "Keep the first turn".into(),
            count => format!("Keep the first {count} turns"),
        }
    }
}

const SCROLL_KEYS: &str = "PgUp earlier · PgDn later";
const WIDTH: u16 = 96;

fn choice(f: &mut Frame, area: Rect, theme: Theme, selected: bool, enabled: bool, text: &str) {
    let marker = if selected { theme.glyphs.prompt } else { " " };
    let mut style = if selected {
        theme.selection()
    } else {
        theme.body()
    };
    if !enabled && !selected {
        style = style.fg(theme.dim);
    }
    if selected {
        f.buffer_mut().set_style(area, style);
    }
    f.render_widget(
        Line::styled(
            theme.clip(&format!("{marker} {text}"), area.width as usize),
            style,
        ),
        area,
    );
}

pub(super) fn draw(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    panel: &Rewind,
    keys: bool,
) -> Option<Hit> {
    panel.ready.set(false);
    if screen.width < 26 || screen.height < 9 {
        return None;
    }
    let width = super::modal_width(screen, WIDTH).saturating_sub(4);
    let title = format!(
        "Rewind{}{}",
        theme.separator(),
        super::list::clip_middle(
            &panel.session,
            usize::from(width.saturating_sub(25)),
            theme.glyphs.ellipsis
        )
    );
    if let Some(review) = &panel.review {
        return draw_review(f, screen, theme, panel, review, &title);
    }

    let count = panel.visible.len();
    let page = ui::Collection::draw(
        f,
        screen,
        theme,
        ui::ListSpec {
            title: &title,
            meta: "Step 1 of 2",
            filter: true,
            preview: 5,
            footer: u16::from(keys),
        },
    );
    ui::draw_field(
        f,
        page.query,
        theme,
        "Filter",
        &panel.query,
        "Choose a question",
    );
    let width = page.list.width;
    let choices = ui::Choices::new(page.list, panel.cursor, count, panel.questions.len());
    let (start, shown) = (choices.first, choices.shown);
    panel.page.set(shown.max(1));
    if count == 0 {
        f.render_widget(
            Line::styled("No matching questions", theme.body()),
            ui::row(page.list, 0),
        );
    }
    for slot in start..start + shown {
        let i = panel.visible[slot];
        let hint = match panel.changes.get(i) {
            Some(Some((_, true))) => "   Files reverted".to_string(),
            Some(Some((1, false))) => "   1 file changed".to_string(),
            Some(Some((n, false))) if *n > 1 => format!("   {n} files changed"),
            _ => String::new(),
        };
        let prompt = theme.clip(
            &panel.question(i),
            (width as usize).saturating_sub(6 + hint.width()),
        );
        let pad = (width as usize).saturating_sub(6 + hint.width() + prompt.width());
        choice(
            f,
            choices.row(slot),
            theme,
            slot == panel.cursor,
            true,
            &format!("{:>2}  {prompt}{}{hint}", i + 1, " ".repeat(pad)),
        );
    }
    if count > 0 {
        let (hint, style) = if let Some(error) = &panel.error {
            (plain(error), Style::default().fg(theme.err))
        } else {
            (
                format!(
                    "Before #{} {} {} when restoring the chat",
                    panel.visible[panel.cursor] + 1,
                    theme.separator(),
                    panel.kept()
                ),
                theme.heading_style(),
            )
        };
        let mut detail = vec![Line::styled(hint, style)];
        if page.split {
            detail.push(Line::default());
            detail.push(Line::styled(
                panel.question(panel.visible[panel.cursor]),
                theme.body(),
            ));
        }
        f.render_widget(
            ratatui::widgets::Paragraph::new(detail).wrap(ratatui::widgets::Wrap { trim: false }),
            page.detail,
        );
    }
    draw_shortcuts(f, page.footer, theme, panel.keys(page.footer.width));
    Some(Hit::choices(choices, page.footer, None))
}

fn draw_review(
    f: &mut Frame,
    screen: Rect,
    theme: Theme,
    panel: &Rewind,
    review: &Review,
    title: &str,
) -> Option<Hit> {
    if screen.height < 13 || screen.width < 34 {
        panel.page.set(0);
        let rect = centred(screen, WIDTH, 5);
        clear_block(f, rect, theme, "Rewind", Some("Step 2 of 2"));
        let area = Rect::new(rect.x + 2, rect.y + 1, rect.width - 4, 1);
        f.render_widget(Line::styled("Enlarge to review.", theme.body()), area);
        let footer = Rect {
            y: area.y + 2,
            ..area
        };
        draw_shortcuts(f, footer, theme, panel.keys(footer.width));
        return Some(Hit {
            step: 1,
            area: Rect::default(),
            start: 0,
            shown: 0,
            feedback: None,
            footer,
        });
    }
    let width = usize::from(super::modal_width(screen, WIDTH) - 4);
    let scope = SCOPES[review.cursor].0;
    let disabled = review.disabled(scope);
    let dim = Style::default().fg(theme.dim);
    let warning = Style::default().fg(theme.warn);
    let mut details = Vec::new();
    if let Some(error) = &panel.error {
        details.extend(
            source_rows(&plain(error), width)
                .map(|text| Line::styled(text.to_owned(), Style::default().fg(theme.err))),
        );
    } else if let Some(reason) = disabled {
        details
            .extend(source_rows(reason, width).map(|text| Line::styled(text.to_owned(), warning)));
    }
    let applies_files = scope != Scope::Chat && disabled.is_none() && panel.error.is_none();
    for (index, (path, remove)) in review
        .paths
        .iter()
        .filter(|_| panel.error.is_none() && disabled.is_none())
        .enumerate()
    {
        let style = if !applies_files {
            dim
        } else if *remove {
            warning
        } else {
            theme.body()
        };
        for (i, text) in source_rows(path, width - 9).enumerate() {
            let action = if i != 0 {
                ""
            } else if !applies_files {
                "Keep"
            } else if *remove {
                "Remove"
            } else {
                "Restore"
            };
            details.push(Line::styled(format!("{action:<9}{text}"), style));
        }
        if applies_files {
            if let Some(diff) = review.diffs.get(index) {
                for line in diff.lines() {
                    let style = if line.starts_with('-') || line.starts_with("Later edit") {
                        warning
                    } else {
                        dim
                    };
                    details.extend(
                        source_rows(&plain(line), width)
                            .map(|s| Line::styled(s.to_string(), style)),
                    );
                }
            }
        }
    }
    let question = format!(
        "Before #{}  {}",
        panel.visible[panel.cursor] + 1,
        panel.question(panel.visible[panel.cursor])
    );
    if !title.ends_with(&panel.session) {
        details.extend(
            source_rows(&panel.session, width).map(|value| Line::styled(value.to_owned(), dim)),
        );
    }
    if question.width() > width {
        details
            .extend(source_rows(&question, width).map(|value| Line::styled(value.to_owned(), dim)));
    }
    let spacious = screen.height >= 17;
    let space = usize::from(spacious);
    let fixed = 10 + 2 * space;
    let room = usize::from(screen.height).saturating_sub(fixed + 1);
    let scroll = details.len() > room;
    let shown = details.len().min(room.saturating_sub(usize::from(scroll)));
    let limit = details.len() - shown;
    let offset = review.offset.get().min(limit);
    review.limit.set(limit);
    review.offset.set(offset);
    panel.page.set(shown.max(1));
    let rect = centred(screen, WIDTH, (fixed + shown + usize::from(scroll)) as u16);
    let row = |y: usize| Rect::new(rect.x + 2, rect.y + y as u16, width as u16, 1);
    clear_block(f, rect, theme, title, Some("Step 2 of 2"));
    f.render_widget(
        Line::styled(theme.clip(&question, width), theme.heading_style()),
        row(1),
    );
    let top = 2 + space;
    for (idx, &(value, label, description)) in SCOPES.iter().enumerate() {
        let reason = review.disabled(value);
        let info = if reason.is_some() {
            "Unavailable"
        } else {
            description
        };
        choice(
            f,
            row(top + idx),
            theme,
            idx == review.cursor,
            reason.is_none(),
            &format!("{label:<16}{info}"),
        );
    }
    let summary = top + SCOPES.len() + space;
    let (keep, backup) = if panel.error.is_some() {
        ("Rewind stopped".into(), "Esc to go back")
    } else if disabled.is_some() {
        (
            "This option is unavailable".into(),
            "Choose another option or go back",
        )
    } else if scope == Scope::Files {
        let count = panel.questions.len();
        (
            if count == 1 {
                "Keep the entire chat".to_owned()
            } else {
                format!("Keep all {count} chat turns")
            },
            "Later edits will be replaced · /undo restore for backup",
        )
    } else {
        (panel.kept(), "The original chat will be backed up")
    };
    f.render_widget(Line::styled(keep, theme.body()), row(summary));
    f.render_widget(Line::styled(backup, dim), row(summary + 1));
    let files = review.paths.len();
    let paths = if files == 1 {
        "1 file".to_string()
    } else {
        format!("{files} files")
    };
    let header = if panel.error.is_some() || disabled.is_some() {
        String::new()
    } else if applies_files && scope == Scope::Both {
        format!(
            "{paths}{}Later edits will be replaced · /undo restore for backup",
            theme.separator()
        )
    } else if applies_files {
        format!("{paths} to revert")
    } else if let Some(reason) = &review.files_disabled {
        reason.clone()
    } else {
        format!("{paths} will stay as is")
    };
    let range = if scroll {
        format!("  {}-{}/{}", offset + 1, offset + shown, details.len())
    } else {
        String::new()
    };
    let header = theme.clip(&header, width.saturating_sub(range.width()));
    f.render_widget(
        Line::styled(
            format!("{header}{range}"),
            if applies_files { warning } else { dim },
        ),
        row(summary + 2),
    );
    let paths_top = summary + 3;
    for (i, line) in details.into_iter().skip(offset).take(shown).enumerate() {
        f.render_widget(line, row(paths_top + i));
    }
    let footer = Rect {
        height: 1 + u16::from(scroll),
        ..row(paths_top + shown)
    };
    panel
        .ready
        .set(disabled.is_none() && panel.error.is_none() && footer.bottom() < rect.bottom());
    if panel.ready.get()
        && !ui::shows_shortcut(footer, theme, panel.keys(footer.width), KeyCode::Enter)
    {
        panel.ready.set(false);
    }
    draw_shortcuts(f, row(paths_top + shown), theme, panel.keys(width as u16));
    if scroll {
        draw_shortcuts(f, row(paths_top + shown + 1), theme, SCROLL_KEYS);
    }
    Some(Hit {
        step: 1,
        area: Rect {
            height: 3,
            ..row(top)
        },
        start: 0,
        shown: 3,
        feedback: Some(Rect {
            height: shown as u16,
            ..row(paths_top)
        }),
        footer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::frame_rows;
    use ratatui::{backend::TestBackend, Terminal};

    fn sample() -> Rewind {
        Rewind::new(
            "demo-session".into(),
            vec![
                "Initial question".into(),
                "Fix the build".into(),
                "Add tests".into(),
            ],
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn render(panel: &Rewind, width: u16, height: u16) -> (Hit, Vec<String>) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut hit = None;
        terminal
            .draw(|f| {
                let area = f.area();
                hit = draw(f, area, Theme::default(), panel, true);
            })
            .unwrap();
        (hit.unwrap(), frame_rows(&terminal))
    }

    fn click(panel: &Rewind, hit: Hit, rows: &[String], label: &str) -> KeyEvent {
        let (y, line) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains(label))
            .unwrap_or_else(|| panic!("missing {label} in {}", rows.join("\n")));
        let col = line[..line.find(label).unwrap()].width() + label.width() - 1;
        panel
            .shortcut(hit, Position::new(col as u16, y as u16), Theme::default())
            .unwrap()
    }

    #[test]
    fn choose_question_review_default_chat_then_return_or_apply() {
        for width in [60, 100, 210] {
            let mut panel = sample();
            panel.key(key(KeyCode::Home));
            assert_eq!(panel.key(key(KeyCode::Enter)), Action::Review(0));
            panel.key(key(KeyCode::End));
            let (hit, rows) = render(&panel, width, 20);
            assert!(rows.join("\n").contains("Keep the first 2 turns"));
            assert_eq!(hit.shown, 3);
            panel.select(hit.start + 1);
            let (hit, rows) = render(&panel, width, 20);
            let enter = click(&panel, hit, &rows, "Enter review");
            assert_eq!(panel.key(enter), Action::Review(1));
            panel.set_review(
                vec![("old.rs".into(), false), ("new.rs".into(), true)],
                None,
                None,
            );
            assert_eq!(panel.key(enter), Action::None);
            let (hit, rows) = render(&panel, width, 20);
            let view = rows.join("\n");
            for label in [
                "demo-session",
                "Fix the build",
                "Chat only",
                "Files only",
                "Files and chat",
                "backed up",
                "Keep     old.rs",
                "Keep     new.rs",
            ] {
                assert!(view.contains(label), "missing {label} in {view}");
            }
            assert_eq!(
                panel.key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat
                )),
                Action::None
            );
            assert!(!view.contains("Remove   new.rs"));
            let apply = click(&panel, hit, &rows, "Enter rewind");
            assert_eq!(panel.key(apply), Action::Apply(1, Scope::Chat));
            assert_eq!(panel.key(apply), Action::None);
            assert_eq!(panel.key(key(KeyCode::Esc)), Action::None);
            assert_eq!(panel.key(enter), Action::Review(1));
            assert_eq!(panel.key(key(KeyCode::Esc)), Action::Close);
        }
    }

    #[test]
    fn filter_preserves_original_boundary_through_review_and_cancel() {
        let mut panel = sample();
        for ch in "BuIlD".chars() {
            panel.key(key(KeyCode::Char(ch)));
        }
        let (hit, rows) = render(&panel, 210, 57);
        assert_eq!(hit.shown, 1);
        assert!(rows.join("\n").contains("Before #2"));
        let enter = key(KeyCode::Enter);
        assert_eq!(panel.key(enter), Action::Review(1));
        panel.set_review(Vec::new(), None, None);
        render(&panel, 210, 57);
        assert_eq!(panel.key(enter), Action::Apply(1, Scope::Chat));
        panel.key(key(KeyCode::Esc));
        panel.key(key(KeyCode::Char('x')));
        assert_eq!(render(&panel, 210, 57).0.shown, 0);
        assert_eq!(panel.key(enter), Action::None);
        panel.key(key(KeyCode::Esc));
        assert_eq!(render(&panel, 210, 57).0.shown, 3);
    }

    #[test]
    fn disabled_scopes_and_unreadable_previews_never_apply() {
        let mut panel = sample();
        panel.set_review(
            vec![],
            None,
            Some("Checkpoint belongs to another session.".into()),
        );
        panel.key(key(KeyCode::Down));
        for index in [1, 2] {
            panel.select(index);
            let view = render(&panel, 60, 20).1.join("\n");
            assert!(
                view.contains("another session") && !view.contains("Enter rewind"),
                "{view}"
            );
            assert_eq!(panel.key(key(KeyCode::Enter)), Action::None);
        }
        panel.set_review(
            vec![("src/lib.rs".into(), false)],
            Some("No chat backup available.".into()),
            None,
        );
        render(&panel, 60, 20);
        assert_eq!(panel.key(key(KeyCode::Enter)), Action::None);
        panel.key(key(KeyCode::Down));
        render(&panel, 60, 10);
        assert_eq!(panel.key(key(KeyCode::Enter)), Action::None);
        render(&panel, 60, 20);
        assert_eq!(
            panel.key(key(KeyCode::Enter)),
            Action::Apply(2, Scope::Files)
        );
    }

    #[test]
    fn mouse_and_page_keys_show_full_paths_without_changing_scope() {
        let mut panel = sample();
        let long = format!("start/{}last-file.rs", "项目/".repeat(140));
        panel.set_review(vec![(long.clone(), true)], None, None);
        let (hit, _) = render(&panel, 60, 20);
        panel.select(hit.start + 2);
        let mut seen = String::new();
        let mut consumed = 0;
        loop {
            let (hit, rows) = render(&panel, 60, 20);
            let area = hit.feedback.unwrap();
            let review = panel.review.as_ref().unwrap();
            let first = usize::from(area.y) + consumed - review.offset.get();
            for line in &rows[first..area.bottom() as usize] {
                let path = line.chars().skip(area.x as usize + 9).collect::<String>();
                seen.push_str(path.trim_end().trim_end_matches('│').trim_end());
            }
            if review.offset.get() == review.limit.get() {
                break;
            }
            consumed = review.offset.get() + usize::from(area.height);
            let next = click(&panel, hit, &rows, "PgDn later");
            assert_eq!(panel.key(next), Action::None);
            assert!(
                panel.review.as_ref().unwrap().offset.get() + usize::from(area.height) > consumed
            );
        }
        assert_eq!(seen, long);
        panel.step(isize::MIN);
        let view = render(&panel, 60, 20).1.join("\n");
        assert!(view.contains("Remove   start/"), "{view}");
        assert_eq!(
            panel.key(key(KeyCode::Enter)),
            Action::Apply(2, Scope::Both)
        );
    }
}
