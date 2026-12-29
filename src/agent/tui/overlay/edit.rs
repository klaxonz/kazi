//! Single-line command arguments. Never borrow the chat draft for a dialog.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use super::super::input::{accepted_char, Input};
use super::super::theme::sanitize_terminal;
use super::super::{ui, Screen};
use super::{centred, draw_shortcuts, Hit, Theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Rename,
    Branch,
    Output,
}

#[derive(Debug, Clone)]
pub struct Editor {
    pub field: Field,
    pub input: Input,
    pub error: Option<String>,
    pub maximum: Option<u32>,
    pub target: Option<String>,
}

impl Editor {
    pub fn new(field: Field) -> Self {
        Self {
            field,
            input: Input::default(),
            error: None,
            maximum: None,
            target: None,
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.error = None;
        self.input
            .insert_str(&sanitize_terminal(text).replace(['\r', '\n', '\t'], " "));
    }

    pub fn edit(&mut self, key: KeyEvent) {
        let input = &mut self.input;
        match key.code {
            KeyCode::Tab if self.field == Field::Output => input.set_text("default".into()),
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => input.kill_to_start(),
            KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => input.delete_word(),
            KeyCode::Char('z') if key.modifiers == KeyModifiers::CONTROL => {
                input.undo();
            }
            KeyCode::Char('y') if key.modifiers == KeyModifiers::CONTROL => {
                input.redo();
            }
            KeyCode::Left => input.left(),
            KeyCode::Right => input.right(),
            KeyCode::Home => input.home(),
            KeyCode::End => input.end(),
            KeyCode::Backspace => input.backspace(),
            KeyCode::Delete => input.delete(),
            code => {
                let Some(c) = accepted_char(&code, key.modifiers).filter(|c| !c.is_control())
                else {
                    return;
                };
                input.insert(c);
            }
        }
        self.error = None;
    }

    fn keys(&self) -> &'static str {
        match self.field {
            Field::Rename => "Enter save · Esc cancel",
            Field::Branch => "Enter create · Esc back",
            Field::Output => "Enter apply · Tab default · Esc cancel",
        }
    }

    pub fn shortcut(&self, hit: Hit, position: Position, theme: Theme) -> Option<KeyEvent> {
        ui::shortcut_event(hit.footer, theme, self.keys(), position)
    }
}

pub(super) fn draw(f: &mut Frame, screen: Rect, ui: &Screen, panel: &Editor) -> Option<Hit> {
    let theme = ui.theme;
    let rect = centred(screen, 68, 9);
    if rect.width < 28 || rect.height < 9 {
        ui::sheet(f, rect, theme, "Enlarge to edit", "Esc");
        return None;
    }
    let (title, context, hint) = match panel.field {
        Field::Rename => (
            "Rename session",
            format!(
                "Session ID · {}",
                panel.target.as_ref().unwrap_or(&ui.session_name)
            ),
            "Keep this session, its checkpoints, tasks and queue.",
        ),
        Field::Branch => {
            let Some(super::Overlay::Branch(branch)) = ui.overlay_parents.last() else {
                return None;
            };
            let start = match branch.before() {
                Some((n, text)) => format!("Before question {} · {}", n + 1, text),
                None => format!("Current progress · {} messages", branch.messages.len()),
            };
            (
                "New branch",
                format!("{} · {start}", branch.project),
                "Chat only · shares the project files · no file restore.",
            )
        }
        Field::Output => {
            let max = panel
                .maximum
                .map(|n| format!("Model maximum {n}"))
                .unwrap_or_else(|| "Model maximum unknown".into());
            (
                "Output limit",
                format!("Current · {}\n{max}", ui.output_label()),
                "Enter a positive token count or press Tab for default.",
            )
        }
    };
    ui::sheet(f, rect, theme, title, "");
    ui::rail(f, rect, theme, theme.accent);
    let inner = ui::inset(rect, 2);
    let context = if panel.field == Field::Output {
        context
    } else {
        sanitize_terminal(&context).replace(['\r', '\n'], " ")
    };
    f.render_widget(
        Paragraph::new(context)
            .style(theme.body())
            .wrap(Wrap { trim: true }),
        ui::band(inner, 1, 2),
    );
    let field = ui::row(inner, 3);
    ui::surface(f, field, theme, ui::Role::Field);
    // Scroll a long value horizontally so the caret stays on the same row.
    let input = &panel.input;
    let caret = input.byte_of(input.cursor);
    let mut start = caret;
    let mut col = 0;
    for (i, ch) in input.text[..caret].char_indices().rev() {
        let width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
        if col + width > field.width - 3 {
            break;
        }
        start = i;
        col += width;
    }
    f.render_widget(
        Line::styled(
            format!("{} {}", theme.glyphs.prompt, &input.text[start..]),
            theme.key_style(),
        ),
        field,
    );
    f.set_cursor_position((field.x + 2 + col, field.y));
    let (message, color) = match &panel.error {
        Some(error) => (sanitize_terminal(error), theme.err),
        None => (hint.to_owned(), theme.dim),
    };
    f.render_widget(
        Paragraph::new(message)
            .style(Style::default().fg(color))
            .wrap(Wrap { trim: false }),
        ui::band(inner, 5, 2),
    );
    let footer = ui::bottom(inner, 1);
    draw_shortcuts(f, footer, theme, panel.keys());
    Some(Hit::footer(footer))
}
