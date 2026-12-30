//! A per-session clarification. Selection and edits are local to this panel;
//! only a separate review page can resolve the tool with an answer.
use std::cell::{Cell, RefCell};
use std::sync::Arc;

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::Position;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;
use tokio::sync::{mpsc, oneshot};

use super::input::{is_newline, Input};
use super::theme::{sanitize_terminal, Theme};
use super::ui::{self, ActionRow, Targets};
use crate::agent::Agent;
pub(super) use crate::tools::question::Request;
use crate::tools::question::{AskUser, Kind, Question};

pub(super) fn install(agent: &mut Agent) -> mpsc::UnboundedReceiver<Request> {
    let (tx, rx) = mpsc::unbounded_channel();
    agent.registry = std::mem::take(&mut agent.registry)
        .replace_where(|name| name == "ask_user", vec![Arc::new(AskUser(tx))]);
    rx
}

struct Answer {
    focus: usize,
    picked: Vec<bool>,
    other: String,
    conditions: String,
}

impl Answer {
    fn text(&self, q: &Question) -> String {
        let mut labels: Vec<&str> = q
            .options
            .iter()
            .zip(&self.picked)
            .filter(|(_, picked)| **picked)
            .map(|(opt, _)| opt.label.as_str())
            .collect();
        if !self.other.trim().is_empty() {
            labels.push(self.other.trim());
        }
        labels.join(", ")
    }

    fn pick(&mut self, q: &Question, i: usize) {
        self.focus = i;
        if q.kind == Kind::Single {
            self.picked.fill(false);
            self.other.clear();
        }
        self.picked[i] = !self.picked[i];
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Other,
    Conditions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Pick(usize),
    Edit(Field),
    Save,
    Back,
    Next,
    Submit,
    Cancel,
    Scroll(bool),
}

pub(super) struct Panel {
    reply: Option<oneshot::Sender<Option<String>>>,
    questions: Vec<Question>,
    answers: Vec<Answer>,
    step: usize,
    editor: Option<(Field, Input)>,
    message: Option<&'static str>,
    requirements: Option<String>,
    offset: Cell<usize>,
    reveal: Cell<bool>,
    page: Cell<usize>,
    width: Cell<usize>,
    ready: Cell<bool>,
    hits: RefCell<Targets<Action>>,
}

impl Panel {
    pub(super) fn help_keys(&self) -> &'static str {
        if self.editor.is_some() {
            if self.step > 0 {
                "Enter save answer · Tab switch field · Shift+Tab previous question · Ctrl+J new line · Esc cancel question"
            } else {
                "Enter save answer · Tab switch field · Ctrl+J new line · Esc cancel question"
            }
        } else if self.step == self.questions.len() {
            "PgUp/PgDn review answers · Left previous question · y submit after reviewing · Esc cancel question"
        } else {
            "Up/Down focus · Space choose · 1-9 choose by number · o write another answer · c add conditions · Enter next or review · Left previous question · Esc cancel question"
        }
    }

    pub(super) fn new(request: Request) -> Self {
        let answers = request
            .questions
            .iter()
            .map(|q| Answer {
                focus: q
                    .options
                    .iter()
                    .position(|o| o.recommended)
                    .unwrap_or_default(),
                picked: vec![false; q.options.len()],
                other: String::new(),
                conditions: String::new(),
            })
            .collect();
        let mut panel = Self {
            reply: Some(request.reply),
            questions: request.questions,
            answers,
            step: 0,
            editor: None,
            message: None,
            requirements: None,
            offset: Cell::default(),
            reveal: Cell::default(),
            page: Cell::new(1),
            width: Cell::new(40),
            ready: Cell::default(),
            hits: RefCell::default(),
        };
        panel.go(0);
        panel
    }

    pub(super) fn closed(&self) -> bool {
        self.reply.as_ref().is_none_or(|tx| tx.is_closed())
    }
    pub(super) fn title(&self) -> &str {
        self.questions
            .get(self.step)
            .map_or("Review answers", |q| &q.question)
    }
    pub(super) fn requirements(&self) -> Option<&str> {
        self.requirements.as_deref()
    }

    fn go(&mut self, index: usize) {
        self.hits.borrow_mut().clear();
        self.ready.set(false);
        self.step = index;
        self.offset.set(0);
        self.reveal.set(false);
        self.editor = None;
        if self
            .questions
            .get(index)
            .is_some_and(|q| q.kind == Kind::Text)
        {
            self.edit(Field::Other);
        }
    }

    fn edit(&mut self, field: Field) {
        let answer = &self.answers[self.step];
        let mut input = Input::default();
        let value = if field == Field::Other {
            &answer.other
        } else {
            &answer.conditions
        };
        input.set_text(value.clone());
        self.editor = Some((field, input));
    }

    fn save(&mut self) {
        let Some((field, input)) = self.editor.take() else {
            return;
        };
        let a = &mut self.answers[self.step];
        if field == Field::Other {
            a.other = input.text;
            if !a.other.trim().is_empty() && self.questions[self.step].kind == Kind::Single {
                a.picked.fill(false);
            }
        } else {
            a.conditions = input.text;
        }
    }

    fn record(&self, include_options: bool) -> String {
        let mut rows = Vec::new();
        for (index, (q, a)) in self.questions.iter().zip(&self.answers).enumerate() {
            if index != 0 {
                rows.push(String::new());
            }
            rows.push(format!("Question {}: {}", index + 1, q.question));
            if include_options && !q.options.is_empty() {
                rows.push("Options:".to_owned());
                for opt in &q.options {
                    let mut line = format!("- {}", opt.label);
                    if opt.recommended {
                        line.push_str(" (recommended)");
                    }
                    for detail in [&opt.description, &opt.reason] {
                        if !detail.trim().is_empty() {
                            line.push_str(" — ");
                            line.push_str(detail);
                        }
                    }
                    rows.push(line);
                }
            }
            rows.push(format!("Answer: {}", a.text(q)));
            if !a.conditions.trim().is_empty() {
                rows.push(format!("Conditions: {}", a.conditions.trim()));
            }
        }
        rows.join("\n")
    }

    fn act(&mut self, action: Action) {
        self.message = None;
        let n = self.questions.len();
        if matches!(action, Action::Next | Action::Back | Action::Edit(_)) {
            self.save();
        }
        match action {
            Action::Pick(i) if self.step < n => {
                let q = &self.questions[self.step];
                if i < q.options.len() {
                    self.answers[self.step].pick(q, i);
                    self.reveal.set(true);
                }
            }
            Action::Edit(field) if self.step < n => self.edit(field),
            Action::Save => self.save(),
            Action::Back if self.step > 0 => self.go(self.step - 1),
            Action::Next if self.step < n => {
                if self.answers[self.step]
                    .text(&self.questions[self.step])
                    .trim()
                    .is_empty()
                {
                    if self.questions[self.step].kind == Kind::Text {
                        self.edit(Field::Other);
                    }
                    self.message = Some("Choose an option or write an answer.");
                } else {
                    self.go(self.step + 1);
                }
            }
            Action::Submit if self.step == n && self.ready.get() => {
                let result = self.record(true);
                if self
                    .reply
                    .take()
                    .is_some_and(|tx| tx.send(Some(result)).is_ok())
                {
                    self.requirements = Some(self.record(false));
                }
            }
            Action::Cancel => {
                if let Some(tx) = self.reply.take() {
                    let _ = tx.send(None);
                }
            }
            Action::Scroll(down) => {
                self.reveal.set(false);
                let page = self.page.get().saturating_sub(1).max(1);
                let pos = self.offset.get();
                self.offset.set(if down {
                    pos.saturating_add(page)
                } else {
                    pos.saturating_sub(page)
                });
            }
            _ => {}
        }
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        use KeyCode::*;
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let press = key.kind == KeyEventKind::Press;
        let plain = key.modifiers.is_empty();
        if plain && press && key.code == Esc {
            return Some(Action::Cancel);
        }
        if plain && matches!(key.code, PageUp | PageDown) {
            return Some(Action::Scroll(key.code == PageDown));
        }
        if let Some((field, input)) = &mut self.editor {
            if press
                && self.step > 0
                && (key.code == BackTab
                    || (key.code == Tab && key.modifiers == KeyModifiers::SHIFT))
            {
                return Some(Action::Back);
            }
            if plain && key.code == Enter {
                return press.then_some(
                    if *field == Field::Other && self.questions[self.step].kind == Kind::Text {
                        Action::Next
                    } else {
                        Action::Save
                    },
                );
            } else if press && matches!(key.code, Tab | BackTab) {
                let next = if *field == Field::Other {
                    Field::Conditions
                } else {
                    Field::Other
                };
                self.save();
                return Some(Action::Edit(next));
            } else if is_newline(key.code, key.modifiers) {
                input.newline();
            } else {
                input.edit_key(key, self.width.get(), false);
            }
            return None;
        }
        if !plain {
            return None;
        }
        if press && matches!(key.code, Left | Backspace) {
            return Some(Action::Back);
        }
        let Some(q) = self.questions.get(self.step) else {
            return match key.code {
                Char('y') if press => Some(Action::Submit),
                Up | Down => Some(Action::Scroll(key.code == Down)),
                _ => None,
            };
        };
        let answer = &mut self.answers[self.step];
        let count = q.options.len();
        if matches!(key.code, Up | Down) {
            answer.focus = if key.code == Up {
                answer.focus.saturating_sub(1)
            } else {
                (answer.focus + 1).min(count)
            };
            self.reveal.set(true);
            return None;
        }
        if !press {
            return None;
        }
        match key.code {
            Enter | Right => Some(Action::Next),
            Char('c') | Tab => Some(Action::Edit(Field::Conditions)),
            Char('o') => Some(Action::Edit(Field::Other)),
            Char(' ') if answer.focus == count => Some(Action::Edit(Field::Other)),
            Char(' ') => Some(Action::Pick(answer.focus)),
            Char(ch @ '1'..='9') => Some(Action::Pick(ch as usize - '1' as usize)),
            _ => None,
        }
    }

    pub(super) fn event(&mut self, event: Event) -> bool {
        if self.closed() {
            return true;
        }
        let action = match event {
            Event::Key(key) => self.key(key),
            Event::Paste(value) => {
                if let Some((_, input)) = &mut self.editor {
                    input.insert_str(&sanitize_terminal(&value));
                }
                None
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => self
                    .hits
                    .borrow()
                    .at(Position::new(mouse.column, mouse.row)),
                MouseEventKind::ScrollUp => Some(Action::Scroll(false)),
                MouseEventKind::ScrollDown => Some(Action::Scroll(true)),
                _ => None,
            },
            Event::Resize(..) => {
                self.ready.set(false);
                self.hits.borrow_mut().clear();
                None
            }
            _ => None,
        };
        if let Some(action) = action {
            self.hits.borrow_mut().clear();
            self.act(action);
        }
        self.closed()
    }
}

struct Row {
    line: Line<'static>,
    target: Option<Action>,
}

fn append(
    rows: &mut Vec<Row>,
    text: &str,
    width: usize,
    style: Style,
    prefix: &str,
    target: Option<Action>,
) {
    let first = vec![Span::raw(prefix.to_owned())];
    let cont = vec![Span::raw(" ".repeat(prefix.chars().count()))];
    for line in super::transcript::wrap_plain(text, style, width, first, cont) {
        rows.push(Row { line, target });
    }
}

impl Panel {
    fn rows(&self, t: Theme, width: usize) -> (Vec<Row>, usize) {
        let mut rows = Vec::new();
        let mut focus = 0;
        let dim = Style::default().fg(t.dim);
        let bold = t.body().add_modifier(Modifier::BOLD);
        let Some(q) = self.questions.get(self.step) else {
            for (i, (q, a)) in self.questions.iter().zip(&self.answers).enumerate() {
                append(
                    &mut rows,
                    &q.question,
                    width,
                    bold,
                    &format!("{}. ", i + 1),
                    None,
                );
                append(&mut rows, &a.text(q), width, t.key_style(), "   ", None);
                if !a.conditions.trim().is_empty() {
                    append(
                        &mut rows,
                        &format!("Conditions: {}", a.conditions),
                        width,
                        dim,
                        "   ",
                        None,
                    );
                }
                append(&mut rows, "", width, dim, "", None);
            }
            rows.pop();
            return (rows, 0);
        };
        let a = &self.answers[self.step];
        append(&mut rows, &q.question, width, bold, "", None);
        append(&mut rows, "", width, dim, "", None);
        for (i, choice) in q.options.iter().enumerate() {
            let selected = a.focus == i && self.editor.is_none();
            let mark = match (q.kind, a.picked[i]) {
                (Kind::Single, true) => t.glyph("(●)", "(x)"),
                (Kind::Single, false) => "( )",
                (_, true) => t.glyph("[✓]", "[x]"),
                (_, false) => "[ ]",
            };
            let target = Some(Action::Pick(i));
            let begin = rows.len();
            let prefix = format!(
                "{} {mark} {:>2} ",
                if selected { t.glyphs.prompt } else { " " },
                i + 1
            );
            let text = if choice.recommended {
                format!("{}{}Recommended", choice.label, t.separator())
            } else {
                choice.label.clone()
            };
            append(
                &mut rows,
                &text,
                width,
                if a.picked[i] { t.key_style() } else { t.body() },
                &prefix,
                target,
            );
            for detail in [&choice.description, &choice.reason] {
                if !detail.trim().is_empty() {
                    append(&mut rows, detail, width, dim, "         ", target);
                }
            }
            if selected {
                focus = begin;
                for row in &mut rows[begin..] {
                    row.line.style = t.selection();
                }
            }
        }
        if q.kind != Kind::Text || !matches!(self.editor, Some((Field::Other, _))) {
            let name = if q.kind == Kind::Text {
                "Answer"
            } else {
                "Other"
            };
            let label = if a.other.is_empty() {
                format!("{name} (write in)")
            } else {
                format!("{name}: {}", a.other)
            };
            let selected = a.focus == q.options.len() && self.editor.is_none();
            let begin = rows.len();
            append(
                &mut rows,
                &label,
                width,
                t.body(),
                if selected {
                    t.glyph("❯ ", "> ")
                } else {
                    "  "
                },
                Some(Action::Edit(Field::Other)),
            );
            if selected {
                focus = begin;
                for row in &mut rows[begin..] {
                    row.line.style = t.selection();
                }
            }
        }
        if !a.conditions.trim().is_empty() {
            append(
                &mut rows,
                &format!("Conditions: {}", a.conditions),
                width,
                t.body(),
                "  ",
                Some(Action::Edit(Field::Conditions)),
            );
        }
        (rows, focus)
    }

    pub(super) fn draw(&self, f: &mut Frame, t: Theme) {
        let hits = &mut *self.hits.borrow_mut();
        hits.clear();
        self.ready.set(false);
        ui::surface(f, f.area(), t, ui::Role::Base);
        let area = ui::layout::workspace(ui::measure(f.area(), 108));
        if area.height < 9 || area.width < 24 {
            ui::sheet(f, area, t, "Enlarge question", "Esc");
            return;
        }
        let q = self.questions.get(self.step);
        let total = self.questions.len();
        let headline = if q.is_some() {
            format!("Question {}/{}", self.step + 1, total)
        } else {
            "Review answers".into()
        };
        let kind = match q.map(|q| q.kind) {
            Some(Kind::Single) => "Single choice",
            Some(Kind::Multiple) => "Multiple choices",
            Some(Kind::Text) => "Free text",
            None => "Confirm before sending",
        };
        ui::section(f, ui::row(area, 0), t, &headline, kind);
        let width = usize::from(area.width);
        self.width.set(width.saturating_sub(3).max(1));
        let edit_height = if self.editor.is_none() {
            0
        } else {
            (area.height / 4).clamp(2, 5)
        };
        let top = if area.height >= 14 { 2 } else { 1 };
        let cap = usize::from(area.height.saturating_sub(top + edit_height + 3).max(1));
        self.page.set(cap);
        let (rows, focus) = self.rows(t, width);
        let end = rows.len().saturating_sub(cap);
        let mut start = self.offset.get().min(end);
        if self.reveal.replace(false) {
            start = start.min(focus).max((focus + 1).saturating_sub(cap));
        }
        self.offset.set(start);
        self.ready.set(q.is_none() && start == end);
        for (i, row) in rows.into_iter().skip(start).take(cap).enumerate() {
            let rect = ui::row(area, top + i as u16);
            if let Some(action) = row.target.filter(|_| self.editor.is_none()) {
                hits.add(rect, action);
            }
            f.render_widget(row.line, rect);
        }
        let dim = Style::default().fg(t.dim);
        let footer = ui::bottom(area, 3);
        if let Some((field, input)) = &self.editor {
            let edit = ui::band(area, area.height - edit_height - 3, edit_height);
            ui::surface(f, edit, t, ui::Role::Panel);
            let label = if *field == Field::Other {
                "Your answer"
            } else {
                "Conditions"
            };
            let edit = ui::inset(edit, 1);
            ui::section(f, ui::row(edit, 0), t, label, "Shift+Enter for new line");
            let (lines, y, x) = input.visual_rows(self.width.get());
            let from = (y + 2).saturating_sub(edit.height as usize);
            for (i, text) in lines
                .iter()
                .skip(from)
                .take(edit.height as usize - 1)
                .enumerate()
            {
                f.render_widget(
                    Line::styled(text.as_str(), t.body()),
                    ui::row(edit, 1 + i as u16),
                );
            }
            f.set_cursor_position(Position::new(
                edit.x + x.min(usize::from(edit.width - 1)) as u16,
                edit.y + 1 + (y - from) as u16,
            ));
        }

        let mut extra = ActionRow::new(f, ui::row(footer, 0), t, hits);
        extra.gap(2);
        if end > start {
            extra.shortcut("PgDn", "More", Action::Scroll(true), true);
        }
        if start > 0 {
            extra.shortcut("PgUp", "Previous", Action::Scroll(false), true);
        }
        let hint = if q.is_none() {
            if self.ready.get() {
                "Answers do not grant tool permissions."
            } else {
                "Read all answers before submitting."
            }
        } else if self.editor.is_some() {
            "Edit this field only. The chat draft is preserved."
        } else if q.is_some_and(|q| q.kind == Kind::Text) {
            "Press o to edit your answer or c to add conditions."
        } else {
            "Choose with Space or a number. No answer is sent until Submit."
        };
        let (message, ink) = self
            .message
            .map_or((hint, dim), |error| (error, Style::default().fg(t.warn)));
        extra.place(
            Line::styled(t.clip(message, extra.room(false)), ink),
            None,
            false,
        );
        let mut controls = ActionRow::new(f, ui::row(footer, 1), t, hits);
        controls.gap(2);
        let next = if self.step + 1 == total {
            "Review"
        } else {
            "Next"
        };
        if let Some((field, _)) = &self.editor {
            let text = (*field == Field::Other) && q.is_some_and(|q| q.kind == Kind::Text);
            controls.shortcut(
                "Enter",
                if text { next } else { "Save" },
                if text { Action::Next } else { Action::Save },
                false,
            );
            let (label, other) = if *field == Field::Other {
                ("Conditions", Field::Conditions)
            } else {
                ("Answer", Field::Other)
            };
            controls.shortcut("Tab", label, Action::Edit(other), false);
        } else if q.is_some() {
            controls.shortcut("Enter", next, Action::Next, false);
            controls.shortcut("c", "Conditions", Action::Edit(Field::Conditions), false);
            controls.shortcut("o", "Write in", Action::Edit(Field::Other), false);
        } else if self.ready.get() {
            controls.shortcut("y", "Submit", Action::Submit, false);
        }
        let mut nav = ActionRow::new(f, ui::row(footer, 2), t, hits);
        nav.shortcut("Esc", "Cancel", Action::Cancel, true);
        if self.step > 0 {
            nav.shortcut(
                if self.editor.is_some() {
                    "Shift+Tab"
                } else {
                    t.glyph("←", "Left")
                },
                "Back",
                Action::Back,
                false,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{tests::frame_rows, theme::ThemeName};
    use super::*;
    use crate::llm::{LlmResponse, Role, ToolCall};
    use crate::tools::PermissionMode;
    use ratatui::crossterm::event::MouseEvent;
    use ratatui::{backend::TestBackend, Terminal};
    use serde_json::json;

    fn sample() -> serde_json::Value {
        json!([
            {"question":"超时后希望如何处理？","options":[
                {"label":"自动重试"},{"label":"手动重试","recommended":true,"reason":"避免重复请求。"}]},
            {"type":"multiple","question":"需要哪些提醒？","options":[
                {"label":"界面提示"},{"label":"写入日志"},{"label":"邮件提醒"}]},
            {"type":"text","question":"等待多久？"}
        ])
    }

    fn make(questions: serde_json::Value) -> (Panel, oneshot::Receiver<Option<String>>) {
        let (reply, rx) = oneshot::channel();
        let panel = Panel::new(Request {
            questions: serde_json::from_value(questions).unwrap(),
            reply,
        });
        (panel, rx)
    }
    fn paint(p: &Panel, w: u16, h: u16, name: ThemeName) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| p.draw(f, Theme::for_name(name))).unwrap();
        frame_rows(&term).join("\n")
    }
    fn press(p: &mut Panel, code: KeyCode) -> bool {
        p.event(Event::Key(code.into()))
    }

    fn click(p: &mut Panel, action: Action) -> bool {
        let hits = p.hits.borrow();
        let target = hits
            .regions()
            .find(|r| hits.at(Position::new(r.x, r.y)) == Some(action))
            .expect("visible target");
        drop(hits);
        p.event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: target.x,
            row: target.y,
            modifiers: KeyModifiers::NONE,
        }))
    }

    #[test]
    fn review_revisits_choices_and_sends_one_complete_result_only_after_confirmation() {
        use KeyCode::*;
        for (w, h, name) in [
            (40, 16, ThemeName::Mono),
            (80, 24, ThemeName::Dark),
            (120, 34, ThemeName::Light),
        ] {
            let (mut p, mut rx) = make(sample());
            let start = paint(&p, w, h, name);
            for text in ["Question 1/3", "Recommended", "避免重复请求。", "手动重试"] {
                assert!(start.contains(text), "{start}");
            }
            assert!(!press(&mut p, Enter));
            assert_eq!(p.step, 0, "recommendation is not an answer");
            press(&mut p, Char('1'));
            press(&mut p, Enter);
            press(&mut p, Char('1'));
            press(&mut p, Char('2'));
            press(&mut p, Left);
            paint(&p, w, h, name);
            click(&mut p, Action::Pick(1));
            press(&mut p, Char('c'));
            p.event(Event::Paste("只在联网时显示。".into()));
            press(&mut p, Enter);
            press(&mut p, Enter);
            assert_eq!(p.answers[1].picked, [true, true, false]);
            press(&mut p, Enter);
            p.event(Event::Paste("三十秒".into()));
            press(&mut p, BackTab);
            assert_eq!(p.step, 1);
            press(&mut p, Enter);
            press(&mut p, Enter);
            assert!(!press(&mut p, Char('y')), "no confirmation before painting");
            let review = paint(&p, w, h, name);
            assert!(review.contains("Review answers"), "{review}");
            assert!(!review.contains("自动重试"));
            assert!(rx.try_recv().is_err());
            while !p.ready.get() {
                let before = p.offset.get();
                press(&mut p, PageDown);
                paint(&p, w, h, name);
                assert!(p.offset.get() > before);
            }
            assert!(click(&mut p, Action::Submit));
            let sent = rx.try_recv().unwrap().unwrap();
            assert!(sent.contains("自动重试") && sent.contains("避免重复请求。"));
            for text in [
                "超时后希望如何处理？",
                "Answer: 手动重试",
                "Answer: 界面提示, 写入日志",
                "Answer: 三十秒",
                "Conditions: 只在联网时显示。",
            ] {
                assert!(sent.contains(text), "{sent}");
                assert!(p.requirements().unwrap().contains(text));
            }
            assert!(!p.requirements().unwrap().contains("邮件提醒"));
            assert!(press(&mut p, Char('y')));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn free_response_replaces_single_choice_and_cancel_does_not_accept_it() {
        let (mut p, mut rx) = make(sample());
        press(&mut p, KeyCode::Char('2'));
        press(&mut p, KeyCode::Char('o'));
        p.event(Event::Paste("停止重试".into()));
        press(&mut p, KeyCode::Enter);
        assert_eq!(p.answers[0].text(&p.questions[0]), "停止重试");
        assert!(press(&mut p, KeyCode::Esc));
        assert_eq!(rx.try_recv().unwrap(), None);
        assert!(p.requirements().is_none());
    }

    #[tokio::test]
    async fn clarification_serializes_multiple_prompts_and_blocks_writes_until_reconsidered() {
        use crate::agent::tests::agent_with;
        for mode in PermissionMode::ALL {
            let call = |id: &str| ToolCall {
                name: "ask_user".into(),
                id: id.into(),
                arguments: json!({"questions":[{"type":"text","question":id}]}),
            };
            let output = format!("must-not-write-{}.txt", mode.as_str());
            let mut agent = agent_with(vec![
                LlmResponse {
                    tool_calls: vec![
                        ToolCall {
                            name: "write_file".into(),
                            id: "write".into(),
                            arguments: json!({"path":output,"content":"unexpected"}),
                        },
                        call("first"),
                        call("second"),
                    ],
                    ..Default::default()
                },
                LlmResponse {
                    content: Some("done".into()),
                    ..Default::default()
                },
            ]);
            agent.ctx.permission.set(mode);
            let mut queue = install(&mut agent);
            let tools = agent.request_tools();
            let spec = tools.iter().find(|s| s.name == "ask_user").unwrap();
            assert_eq!(spec.parameters["required"], json!(["questions"]));
            let path = agent.ctx.cwd.join(output);
            let answer = async {
                for name in ["first", "second"] {
                    let mut panel = Panel::new(queue.recv().await.expect("a live form"));
                    assert_eq!(panel.title(), name);
                    assert!(queue.try_recv().is_err());
                    assert!(!path.exists());
                    if name == "first" {
                        panel.event(Event::Paste("confirmed".into()));
                        press(&mut panel, KeyCode::Enter);
                        paint(&panel, 80, 24, ThemeName::Dark);
                        assert!(press(&mut panel, KeyCode::Char('y')));
                    } else {
                        assert!(press(&mut panel, KeyCode::Esc));
                    }
                }
            };
            let run = agent.run_task("Clarify this", |_| {});
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let (result, ()) = tokio::join!(run, answer);
                assert_eq!(result.unwrap(), "done");
            })
            .await
            .unwrap();
            let results: Vec<_> = agent
                .history
                .msgs
                .iter()
                .filter(|m| m.role == Role::Tool)
                .map(|m| m.text())
                .collect();
            assert_eq!(results.len(), 3);
            assert!(results[0].contains("not started: wait for ask_user"));
            assert!(results[1].contains("Answer: confirmed"));
            assert!(results[2].contains("No answer was submitted"));
            assert_eq!(agent.ctx.permission.get(), mode);
            assert!(!path.exists());
        }
    }
}
