//! A side question belongs to this screen, never to the agent's history or
//! cancellation token. Each launch has its own channel, discarded on close.
use std::cell::{Cell, Ref, RefCell};
use std::sync::Arc;
use std::time::Duration;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;
use tokio::sync::oneshot;

use super::input::{is_newline, Input};
use super::theme::{sanitize_terminal, Theme};
use super::transcript::Transcript;
use super::ui::{self, ActionRow, Targets};
use super::Screen;
use crate::agent::{context::estimate_msg_tokens, Agent};
use crate::llm::{LlmRequest, Message, Provider, Role};

const DEADLINE: Duration = Duration::from_secs(30);
const SYSTEM:&str="Answer the user's final side question briefly in their language, using the visible conversation for context. You cannot call tools, perform actions, change the main task, or access files. Do not claim to do so.";

fn request(chat: &Transcript, question: &str, budget: u64) -> Result<LlmRequest, String> {
    let system = Message::system(SYSTEM);
    let question = Message::user(question);
    let mut room = budget
        .checked_sub(estimate_msg_tokens(&system) + estimate_msg_tokens(&question))
        .ok_or("Question too long. Shorten it and try again.")?;
    // Do not clone the agent history: attached files, private instructions,
    // tool payloads, notices, summaries and the draft never go over the wire.
    let turns = chat
        .chat_turns()
        .map(|(_, role, text)| (role, text))
        .chain((!chat.streaming().is_empty()).then_some((Role::Assistant, chat.streaming())));
    let mut recent = Vec::new();
    for (role, text) in turns.rev() {
        let message = match role {
            Role::Assistant => Message::assistant(text),
            Role::User => Message::user(text),
            _ => continue,
        };
        let Some(left) = room.checked_sub(estimate_msg_tokens(&message)) else {
            break;
        };
        room = left;
        recent.push(message);
    }
    // Endpoints which require a leading user message can reject an orphaned
    // answer at the budget boundary.
    while recent.last().is_some_and(|msg| msg.role == Role::Assistant) {
        recent.pop();
    }
    let messages = std::iter::once(system)
        .chain(recent.into_iter().rev())
        .chain([question])
        .collect();
    Ok(LlmRequest {
        messages,
        tools: Vec::new(),
    })
}

struct Pending {
    worker: tokio::task::JoinHandle<()>,
    rx: oneshot::Receiver<Result<String, String>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Pending {
    fn start(provider: Arc<dyn Provider>, request: LlmRequest, deadline: Duration) -> Self {
        let (tx, rx) = oneshot::channel();
        let worker = tokio::spawn(async move {
            let response = match tokio::time::timeout(deadline, provider.complete(request)).await {
                Err(_) => Err("Timed out. The main task was not interrupted.".into()),
                Ok(Err(error)) => Err(sanitize_terminal(&error.to_string())),
                Ok(Ok(reply)) if reply.has_tool_calls() => {
                    Err("Tool use unavailable for side questions. Nothing was executed.".into())
                }
                Ok(Ok(reply)) => reply
                    .content
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "No answer returned.".into()),
            };
            let _ = tx.send(response);
        });
        Self { worker, rx }
    }
}

#[derive(Default)]
enum State {
    #[default]
    Closed,
    Edit(Box<Input>),
    Asking(Pending),
    Answer(String),
    Error(String),
}

#[derive(Default)]
pub(super) struct Btw {
    provider: Option<Arc<dyn Provider>>,
    budget: u64,
    question: String,
    state: State,
    offset: Cell<usize>,
    page: Cell<usize>,
    width: Cell<usize>,
    hits: RefCell<Targets<Action>>,
    // Polling the main stream can repaint at every token. Wrap a finished
    // side answer once per width, shared by measurement and painting.
    wrapped: RefCell<(usize, Vec<Line<'static>>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Edit(KeyEvent),
    Submit,
    Copy,
    Add,
    Close,
    Scroll(bool),
    Ignore,
}

impl Btw {
    pub(super) fn help_keys(&self) -> &'static str {
        match &self.state {
            State::Edit(_) => "Enter ask aside · Ctrl+J new line · Esc close",
            State::Answer(_) => "Alt+C copy answer · Alt+A add to conversation · Alt+PgUp/PgDn scroll · Esc close · Alt+X close",
            _ => "Esc close · Alt+X close",
        }
    }

    pub(super) fn bind(&mut self, agent: &Agent) {
        self.provider = Some(Arc::clone(&agent.provider));
        self.budget = agent.max_context_tokens();
    }

    pub(super) fn open(&self) -> bool {
        !matches!(self.state, State::Closed)
    }
    pub(super) fn editing(&self) -> bool {
        matches!(self.state, State::Edit(_))
    }
    pub(super) fn pending(&self) -> bool {
        matches!(self.state, State::Asking(_))
    }

    pub(super) fn close(&mut self) {
        self.state = State::Closed;
        self.question.clear();
        self.offset.set(0);
        self.hits.take();
        self.wrapped.take();
    }

    fn ask(&mut self, chat: &Transcript, text: &str) {
        self.close();
        if text.trim().is_empty() {
            self.state = State::Edit(Box::default());
            return;
        }
        self.question = text.to_owned();
        let Some(provider) = &self.provider else {
            self.state = State::Error("No model available. Select a model first.".into());
            return;
        };
        self.state = match request(chat, text, self.budget) {
            Ok(req) => State::Asking(Pending::start(Arc::clone(provider), req, DEADLINE)),
            Err(reason) => State::Error(reason),
        };
    }

    pub(super) fn poll(&mut self) {
        let State::Asking(pending) = &mut self.state else {
            return;
        };
        self.state = match pending.rx.try_recv() {
            Ok(Ok(answer)) => State::Answer(answer),
            Ok(Err(error)) => State::Error(error),
            Err(oneshot::error::TryRecvError::Empty) => return,
            Err(oneshot::error::TryRecvError::Closed) => {
                State::Error("Side request interrupted.".into())
            }
        };
        self.hits.take();
    }

    pub(super) fn paste(&mut self, value: &str) -> bool {
        let State::Edit(input) = &mut self.state else {
            return false;
        };
        input.insert_str(&sanitize_terminal(value));
        true
    }

    pub(super) fn click(&self, position: Position) -> Option<Action> {
        self.hits.borrow().at(position)
    }

    pub(super) fn key(&self, key: KeyEvent) -> Option<Action> {
        if matches!(self.state, State::Closed) || key.kind == KeyEventKind::Release {
            return None;
        }
        let press = key.kind == KeyEventKind::Press;
        if key.modifiers == KeyModifiers::ALT {
            let action = match key.code {
                KeyCode::Char('x') => Action::Close,
                KeyCode::Char('c') if matches!(self.state, State::Answer(_)) => Action::Copy,
                KeyCode::Char('a') if matches!(self.state, State::Answer(_)) => Action::Add,
                KeyCode::PageDown => Action::Scroll(true),
                KeyCode::PageUp => Action::Scroll(false),
                _ => return None,
            };
            return Some(if press { action } else { Action::Ignore });
        }
        if !self.editing() {
            return None;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => Some(Action::Close),
            (KeyCode::Enter, KeyModifiers::NONE) => Some(if press {
                Action::Submit
            } else {
                Action::Ignore
            }),
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => None,
            _ => Some(Action::Edit(key)),
        }
    }
}

impl Screen {
    pub(super) fn ask_btw(&mut self, text: &str) {
        if self.btw.editing() && text.trim().is_empty() {
            return;
        }
        self.btw.ask(&self.transcript, text);
    }

    /// Only an explicit Add returns a message to the regular send path.
    pub(super) fn handle_btw(&mut self, action: Action) -> Option<String> {
        match action {
            Action::Edit(key) => {
                if let State::Edit(input) = &mut self.btw.state {
                    if is_newline(key.code, key.modifiers) {
                        input.newline();
                    } else {
                        input.edit_key(key, self.btw.width.get().max(1), false);
                    }
                }
            }
            Action::Submit => {
                if let State::Edit(input) = &self.btw.state {
                    let text = input.text.clone();
                    if !text.trim().is_empty() {
                        self.ask_btw(&text);
                    }
                }
            }
            Action::Copy => {
                if let State::Answer(answer) = &self.btw.state {
                    let answer = answer.clone();
                    super::clipboard::copy_text(self, &answer);
                }
            }
            Action::Add => {
                if let State::Answer(answer) = &self.btw.state {
                    let text = format!(
                        "BTW question:\n{}\n\nBTW answer:\n{}",
                        self.btw.question, answer
                    );
                    self.btw.close();
                    return Some(text);
                }
            }
            Action::Close => self.btw.close(),
            Action::Scroll(forward) => {
                let offset = self.btw.offset.get();
                let step = self.btw.page.get().max(1);
                self.btw.offset.set(if forward {
                    offset.saturating_add(step)
                } else {
                    offset.saturating_sub(step)
                });
            }
            Action::Ignore => {}
        }
        None
    }
}

impl Btw {
    fn answer_lines(&self, text: &str, width: usize) -> Ref<'_, Vec<Line<'static>>> {
        let width = width.max(1);
        if self.wrapped.borrow().0 != width {
            let mut lines = Vec::new();
            for line in sanitize_terminal(text).trim().split('\n') {
                lines.extend(super::markdown::wrap_spans(
                    vec![Span::raw(line.to_owned())],
                    width,
                    vec![],
                    vec![],
                ));
            }
            self.wrapped.replace((width, lines));
        }
        Ref::map(self.wrapped.borrow(), |cache| &cache.1)
    }

    pub(super) fn height(&self, width: u16) -> u16 {
        let room = usize::from(width.saturating_sub(4).max(1));
        match &self.state {
            State::Closed => 0,
            State::Asking(_) => 1,
            State::Edit(input) => {
                1 + input.visual_rows(room.saturating_sub(1)).0.len().min(3) as u16
            }
            State::Answer(text) | State::Error(text) => {
                2 + self.answer_lines(text, room).len().min(5) as u16
            }
        }
    }

    pub(super) fn draw(&self, f: &mut Frame, area: Rect, t: Theme) {
        let hits = &mut *self.hits.borrow_mut();
        *hits = Targets::default();
        if area.is_empty() || matches!(self.state, State::Closed) {
            return;
        }
        ui::surface(f, area, t, ui::Role::Panel);
        let area = ui::inset(area, 2);
        let width = usize::from(area.width);
        let mut header = ActionRow::new(f, ui::row(area, 0), t, hits);
        header.gap(2);
        let title = match self.state {
            State::Edit(_) => "BTW",
            State::Asking(_) => "BTW  Asking",
            State::Error(_) => "BTW  Failed",
            _ => "BTW",
        };
        header.place(
            Line::styled(title, t.key_style().add_modifier(Modifier::BOLD)),
            None,
            false,
        );
        if let State::Edit(input) = &self.state {
            header.shortcut("Esc", "Close", Action::Close, true);
            header.shortcut("Enter", "Ask", Action::Submit, true);
            header.place(
                Line::styled("Side question only", Style::default().fg(t.dim)),
                None,
                false,
            );
            let body = ui::band(area, 1, area.height);
            if body.is_empty() {
                return;
            }
            let budget = width.saturating_sub(1).max(1);
            self.width.set(budget);
            let (lines, y, x) = input.visual_rows(budget);
            let start = (y + 1).saturating_sub(body.height as usize);
            if input.text.is_empty() {
                let hint = "Ask without changing the main task";
                f.render_widget(
                    Line::styled(t.clip(hint, width), Style::default().fg(t.dim)),
                    ui::row(body, 0),
                );
            } else {
                for (i, line) in lines
                    .iter()
                    .skip(start)
                    .take(body.height as usize)
                    .enumerate()
                {
                    f.render_widget(
                        Line::styled(line.as_str(), t.body()),
                        ui::row(body, i as u16),
                    );
                }
            }
            f.set_cursor_position(Position::new(
                body.x + (x as u16).min(body.width - 1),
                body.y + (y - start) as u16,
            ));
            return;
        }
        header.shortcut("Alt+X", "Close", Action::Close, true);
        let question = sanitize_terminal(&self.question).replace('\n', " ");
        header.place(
            Line::styled(
                t.clip(&question, header.room(false)),
                Style::default().fg(t.dim),
            ),
            None,
            false,
        );
        let (text, style) = match &self.state {
            State::Answer(answer) => (answer, t.body()),
            State::Error(error) => (error, Style::default().fg(t.warn)),
            _ => return,
        };
        if area.height < 2 {
            return;
        }
        let lines = self.answer_lines(text, width);
        let body = ui::band(area, 1, area.height - 2);
        let page = usize::from(body.height);
        let start = self.offset.get().min(lines.len().saturating_sub(page));
        self.offset.set(start);
        self.page.set(page);
        let more = start + page < lines.len();
        for (i, row) in lines.iter().skip(start).take(page).cloned().enumerate() {
            f.render_widget(row.style(style), ui::row(body, i as u16));
        }
        let mut footer = ActionRow::new(f, ui::bottom(area, 1), t, hits);
        footer.gap(2);
        if matches!(self.state, State::Answer(_)) {
            footer.shortcut("Alt+C", "Copy", Action::Copy, false);
            footer.shortcut(
                "Alt+A",
                if width >= 58 { "Add to chat" } else { "Add" },
                Action::Add,
                false,
            );
        } else {
            footer.place(
                Line::styled("Main task unchanged", Style::default().fg(t.dim)),
                None,
                false,
            );
        }
        if more {
            footer.shortcut(
                "Alt+PgDn",
                if width >= 54 { "More" } else { "" },
                Action::Scroll(true),
                true,
            );
        }
        if start > 0 {
            footer.shortcut(
                "Alt+PgUp",
                if width >= 62 { "Back" } else { "" },
                Action::Scroll(false),
                true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::{
        tests::{frame_rows, test_screen},
        theme::ThemeName,
    };
    use crate::llm::{LlmError, LlmResponse, StreamEvent, ToolCall};
    use ratatui::{backend::TestBackend, Terminal};
    use tokio::sync::mpsc;

    #[test]
    fn only_visible_conversation_and_the_question_go_to_the_provider() {
        let mut t = Transcript::new();
        t.push_user("原问题");
        t.summary_delta("not a message");
        t.start_tool("f", "read_file", "secret.txt");
        t.finish_tool("f", "read_file", false, "private tool payload", None, 0);
        t.push_assistant("配置位于项目根目录。");
        t.push_user("检查超时");
        t.append_delta("已读到 15 秒");
        let req = request(&t, "为什么？", 4_000).unwrap();
        assert!(req.tools.is_empty());
        assert_eq!(
            req.messages
                .iter()
                .map(|m| (m.role, m.text()))
                .collect::<Vec<_>>(),
            [
                (Role::System, SYSTEM),
                (Role::User, "原问题"),
                (Role::Assistant, "配置位于项目根目录。"),
                (Role::User, "检查超时"),
                (Role::Assistant, "已读到 15 秒"),
                (Role::User, "为什么？")
            ]
        );
        assert!(req
            .messages
            .iter()
            .all(|m| m.tool_calls.is_empty() && m.images.is_empty()));
        let budget = req.messages.iter().map(estimate_msg_tokens).sum::<u64>() - 1;
        let small = request(&t, "为什么？", budget).unwrap();
        assert_eq!(
            small.messages.iter().map(Message::text).collect::<Vec<_>>(),
            [SYSTEM, "检查超时", "已读到 15 秒", "为什么？"]
        );
        assert!(request(&t, &"long".repeat(50), 50).is_err());
        assert_eq!(t.last_assistant(), Some("配置位于项目根目录。"));
        assert_eq!(t.streaming(), "已读到 15 秒");
    }

    struct Mock(mpsc::UnboundedSender<(LlmRequest, oneshot::Sender<LlmResponse>)>);
    #[async_trait::async_trait]
    impl Provider for Mock {
        fn describe(&self) -> String {
            "mock".into()
        }
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let (tx, rx) = oneshot::channel();
            self.0.send((req, tx)).unwrap();
            Ok(rx.await.unwrap())
        }
        async fn complete_stream(
            &self,
            _: LlmRequest,
            _: mpsc::Sender<StreamEvent>,
        ) -> Result<LlmResponse, LlmError> {
            panic!("a side question must not use the main event stream")
        }
    }

    async fn finish(btw: &mut Btw) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while btw.pending() {
                tokio::task::yield_now().await;
                btw.poll();
            }
        })
        .await
        .unwrap();
    }

    fn answer(text: &str) -> LlmResponse {
        LlmResponse {
            content: Some(text.into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn close_replace_and_timeout_drop_each_earlier_channel() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let provider = Arc::new(Mock(tx));
        let t = Transcript::new();
        let mut b = Btw {
            provider: Some(provider.clone()),
            budget: 2000,
            ..Default::default()
        };
        b.ask(&t, "first");
        let (_, first) = rx.recv().await.unwrap();
        b.close();
        let _ = first.send(answer("too late"));
        b.poll();
        assert_eq!(b.height(80), 0);
        b.ask(&t, "second");
        let (_, second) = rx.recv().await.unwrap();
        second.send(answer("stale")).unwrap();
        tokio::task::yield_now().await;
        b.ask(&t, "third");
        let (_, third) = rx.recv().await.unwrap();
        b.poll();
        assert!(b.pending());
        third.send(answer("only this")).unwrap();
        finish(&mut b).await;
        assert!(matches!(&b.state,State::Answer(v) if v=="only this"));
        b.state = State::Asking(Pending::start(
            provider,
            request(&t, "timeout", 2000).unwrap(),
            Duration::from_millis(10),
        ));
        let (_, late) = rx.recv().await.unwrap();
        finish(&mut b).await;
        assert!(matches!(&b.state,State::Error(v) if v.contains("Timed out")));
        assert!(late.send(answer("ignored")).is_err());
        b.poll();
        assert!(matches!(b.state, State::Error(_)));
    }

    #[tokio::test]
    async fn side_question_has_its_own_editor_and_only_add_returns_a_message() {
        let mut s = test_screen();
        s.busy = true;
        s.input.set_text("保留草稿".into());
        s.input.left();
        let draft = (s.input.text.clone(), s.input.cursor);
        let (tx, mut rx) = mpsc::unbounded_channel();
        s.btw.provider = Some(Arc::new(Mock(tx)));
        s.btw.budget = 4000;
        s.ask_btw("");
        assert!(s.btw.paste("临时提问"));
        let key = s.btw.key(KeyCode::Enter.into()).unwrap();
        assert_eq!(s.handle_btw(key), None);
        let (req, reply) = rx.recv().await.unwrap();
        assert_eq!(req.messages.last().unwrap().text(), "临时提问");
        assert!(!s.btw.paste("later"));
        reply.send(answer("独立回答")).unwrap();
        finish(&mut s.btw).await;
        assert_eq!(s.btw.key(KeyCode::Char('a').into()), None);
        let key = s
            .btw
            .key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT))
            .unwrap();
        let added = s.handle_btw(key).unwrap();
        assert_eq!(added, "BTW question:\n临时提问\n\nBTW answer:\n独立回答");
        assert_eq!(s.handle_btw(key), None);
        assert!(s.busy && s.queued.is_empty());
        assert_eq!(s.transcript.entries_len(), 0);
        assert_eq!((s.input.text.clone(), s.input.cursor), draft);
        s.ask_btw("A call?");
        let (_, reply) = rx.recv().await.unwrap();
        reply
            .send(LlmResponse {
                tool_calls: vec![ToolCall {
                    id: "1".into(),
                    name: "write_file".into(),
                    arguments: serde_json::json!({}),
                }],
                ..Default::default()
            })
            .unwrap();
        finish(&mut s.btw).await;
        assert!(matches!(s.btw.state, State::Error(_)));
        assert_eq!(s.handle_btw(Action::Add), None);
    }

    #[test]
    fn side_answer_is_bounded_scrollable_and_uses_only_painted_mouse_targets() {
        for (w, h, name) in [
            (40, 16, ThemeName::Mono),
            (80, 24, ThemeName::Dark),
            (120, 34, ThemeName::Light),
        ] {
            let mut s = test_screen();
            let t = Theme::for_name(name);
            s.btw.question = "解释超时".into();
            s.btw.state = State::Answer(format!("第一行\n{}\n最后一行", "下一行\n".repeat(30)));
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            let draw = |s: &Screen, term: &mut Terminal<TestBackend>| {
                term.draw(|f| {
                    let area = ui::bottom(f.area(), s.btw.height(w));
                    s.btw.draw(f, area, t);
                })
                .unwrap();
                frame_rows(term).join("\n")
            };
            let start = draw(&s, &mut term);
            assert!(s.btw.height(w) <= 7);
            for label in [
                "BTW",
                "第一行",
                "Alt+C Copy",
                "Alt+A Add",
                "Alt+X Close",
                "Alt+PgDn",
            ] {
                assert!(start.contains(label), "{label} missing from {start}");
            }
            let click = |s: &Screen, action: Action| {
                let target = s
                    .btw
                    .hits
                    .borrow()
                    .regions()
                    .find(|r| s.btw.click(Position::new(r.x, r.y)) == Some(action))
                    .unwrap();
                Position::new(target.x, target.y)
            };
            let more = click(&s, Action::Scroll(true));
            let action = s.btw.click(more).unwrap();
            for _ in 0..9 {
                s.handle_btw(action);
            }
            let end = draw(&s, &mut term);
            assert!(end.contains("最后一行") && !end.contains("第一行"), "{end}");
            let close = click(&s, Action::Close);
            s.handle_btw(s.btw.click(close).unwrap());
            assert_eq!(s.btw.click(close), None);
        }
    }
}
