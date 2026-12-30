//! One physical terminal, one input owner. Each session has its own complete
//! TUI future and agent channels. Only bounded previews cross that boundary.
use super::*;
use crate::agent::{
    session as store,
    tui::{
        dashboard::{Action as Command, Approval, Dashboard, NewTask, Row, State},
        worktree,
    },
};
use crate::tools::Decision;
use futures::{channel::mpsc as input, stream::FuturesUnordered, FutureExt};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

type Physical = Terminal<CrosstermBackend<Stdout>>;
type Key = std::io::Result<CtEvent>;
type Save = Option<Result<(), String>>;

pub(super) struct Start {
    pub agent: Agent,
    pub sess: SessionState,
    pub local_storage: bool,
    pub initial: Option<crate::agent::tui::session::Switch>,
    pub approvals: UnboundedReceiver<ApprovalAsk>,
    pub review_rx: UnboundedReceiver<ChangesetAsk>,
    pub prompt: String,
}
pub(super) struct Finished {
    pub id: u64,
    pub code: u8,
    pub saved: Save,
    pub sess: SessionState,
}

type Dispatch = (u64, Request, Option<(usize, String)>);

enum Request {
    Show,
    New(String),
    Resume(String),
}

#[derive(Default)]
pub(in crate::agent::tui) struct View {
    pub(in crate::agent::tui) project: String,
    pub(in crate::agent::tui) names: Vec<String>,
    request: Option<Request>,
    pub(super) search: Option<(usize, String)>,
    busy: usize,
    waiting: usize,
}
impl View {
    pub(in crate::agent::tui) fn dashboard(&mut self) {
        self.request = Some(Request::Show);
    }
    pub(in crate::agent::tui) fn create(&mut self, title: &str) {
        self.request = Some(Request::New(title.into()));
    }
    pub(in crate::agent::tui) fn resume(&mut self, name: &str) {
        self.request = Some(Request::Resume(name.into()));
    }
    pub(super) fn opening(&self) -> bool {
        matches!(self.request, Some(Request::Resume(_)))
    }
    pub(in crate::agent::tui) fn enabled(&self) -> bool {
        !self.names.is_empty()
    }
    pub(in crate::agent::tui) fn multiple(&self) -> bool {
        self.names.len() > 1
    }
    pub(in crate::agent::tui) fn contains(&self, name: &str) -> bool {
        self.names.iter().any(|s| s == name)
    }
    pub(in crate::agent::tui) fn exit_note(&self) -> Option<String> {
        self.multiple().then(|| {
            format!(
                "Quit all {} sessions? {} active will stop. Unsaved drafts may be lost.",
                self.names.len(),
                self.busy + self.waiting
            )
        })
    }
    pub(in crate::agent::tui) fn counts(&self, width: u16) -> String {
        if width < 76 {
            format!("{} chats · {}!", self.names.len(), self.waiting)
        } else {
            format!(
                "{} chats · {} waiting · {} running",
                self.names.len(),
                self.waiting,
                self.busy
            )
        }
    }
}

pub(super) enum Control {
    Focus,
    Refresh,
    Notice(String),
    Stop,
    Close,
    Retry,
    Reply(String),
    Rename(String),
    Approve(u64, Decision),
    Match(usize, String),
}
struct Client {
    id: u64,
    name: String,
    row: Option<Row>,
    send: UnboundedSender<Control>,
    input: input::UnboundedSender<Key>,
    closing: bool,
    diagnosing: bool,
}
struct Desk {
    projects: crate::agent::tui::project_label::Projects,
    terminal: Physical,
    pane: background::PaneBackground<Stdout>,
    clients: Vec<Client>,
    active: u64,
    overview: bool,
    dashboard: Dashboard,
    theme: theme::Theme,
    next_id: u64,
    cfg: crate::config::Config,
    config_file: Option<PathBuf>,
    local: bool,
}
pub(super) struct Port {
    pub id: u64,
    desk: Rc<RefCell<Desk>>,
    events: Option<input::UnboundedReceiver<Key>>,
    pub controls: UnboundedReceiver<Control>,
    requests: UnboundedSender<Dispatch>,
}

fn recent(s: &str) -> String {
    let mut tail = s.chars().rev().take(440).collect::<Vec<_>>();
    tail.reverse();
    theme::sanitize_terminal(&tail.into_iter().collect::<String>())
}

fn snapshot(id: u64, screen: &Screen, pinned: bool) -> Row {
    let t = &screen.transcript;
    let receipt = t.last_task_receipt();
    let cwd = PathBuf::from(&screen.cwd);
    let approval = screen
        .front_approval()
        .filter(|p| !p.ask.reply.is_closed() && !screen.cancelling)
        .map(|p| Approval {
            id: p.ask.id,
            tool: p.ask.tool.clone(),
            summary: p
                .ask
                .command
                .as_ref()
                .map_or_else(|| p.ask.summary.clone(), |cmd| cmd.review_text()),
            origin: format!("{} #{} · once", p.ask.origin.label(), p.ask.task),
            // The actual target is not a line in the model's command text.
            cwd: p.ask.command.as_ref().map_or_else(
                || cwd.clone(),
                |cmd| PathBuf::from(crate::tools::shell::approval_text(&cmd.cwd, false)),
            ),
        });
    let state = if approval.is_some()
        || screen.changeset_reply.is_some()
        || screen.question.is_some()
        || screen.planning.review.is_some()
    {
        State::Waiting
    } else if screen.shell.running()
        || screen.busy
        || screen.jobs_running > 0
        || screen.active_checks() > 0
    {
        State::Running
    } else if let Some(r) = receipt {
        match r.status {
            TaskStatus::Completed => State::Completed,
            TaskStatus::Cancelled => State::Stopped,
            TaskStatus::Failed(_) => State::Failed,
        }
    } else if t.last_assistant().is_some() {
        State::Completed
    } else {
        State::Idle
    };
    let elapsed = screen
        .started
        .get()
        .filter(|_| screen.busy)
        .map(|s| s.elapsed())
        .or_else(|| receipt.map(|r| r.elapsed))
        .map(|d| format!("{}s", d.as_secs()))
        .unwrap_or_default();
    let name = screen
        .state
        .title
        .as_deref()
        .unwrap_or(&screen.session_name);
    let title = if screen.state.title.is_none() && screen.has_generated_name() {
        crate::tools::clip_line(screen.last_task.as_deref().unwrap_or(name), 56)
    } else {
        name.to_string()
    };
    let last = t.last_assistant().unwrap_or("");
    let mut preview = recent(if t.streaming().is_empty() {
        last
    } else {
        t.streaming()
    });
    let mut activity = if screen.shell.running() {
        "Running user command".into()
    } else if let Some(question) = &screen.question {
        format!("Question · {}", question.title())
    } else if screen.planning.review.is_some() {
        format!("Review plan v{} in chat", screen.planning.book.latest())
    } else if let Some(request) = &approval {
        request.summary.clone()
    } else if screen.changeset_reply.is_some() {
        "Review changes in chat".into()
    } else if screen.cancelling {
        "Stopping".into()
    } else if !screen.active_tools.is_empty() {
        let card = (0..t.entries_len())
            .rev()
            .filter_map(|i| t.tool_at(i))
            .find(|card| screen.active_tools.contains_key(&card.id));
        if let Some(card) = card {
            if let Some(output) = card.activity_tail() {
                preview = recent(output);
            }
            format!("{} {}", card.name, card.summary)
        } else {
            "Running tools".into()
        }
    } else if screen.busy && t.streaming().is_empty() {
        screen.theme.glyph("Thinking…", "Thinking...").into()
    } else if screen.jobs_running > 0 {
        format!("{} background jobs", screen.jobs_running)
    } else if screen.active_checks() > 0 {
        format!("{} active checks · /jobs checks", screen.active_checks())
    } else if let Some(TaskStatus::Failed(error)) = receipt.map(|r| &r.status) {
        error.reason.clone()
    } else if state == State::Stopped {
        "Stopped".into()
    } else if !preview.is_empty() {
        crate::tools::clip_line(&preview, 110)
    } else {
        screen.last_task.clone().unwrap_or_else(|| "Ready".into())
    };
    if !screen.queued.is_empty() {
        activity = format!("{} queued · {activity}", screen.queued.len());
    }
    Row {
        id,
        title,
        cwd,
        branch: screen.git_branch.clone().unwrap_or_default(),
        model: screen
            .active_model_id()
            .unwrap_or_else(|| screen.provider_model.clone()),
        mode: screen.mode,
        state,
        activity,
        preview,
        elapsed,
        pinned,
        approval,
    }
}

impl Port {
    pub(super) fn submit(&self, text: String) {
        self.desk.borrow().send(self.id, Control::Reply(text));
    }
    pub(super) fn feedback(&self, text: impl Into<String>) {
        self.desk.borrow_mut().feedback(text);
    }
    pub(super) fn take_events(&mut self) -> input::UnboundedReceiver<Key> {
        self.events.take().unwrap()
    }
    pub(super) fn paint(&mut self, screen: &mut Screen, sess: &SessionState) -> anyhow::Result<()> {
        let mut d = self.desk.borrow_mut();
        let active = d.active == self.id;
        let Some(tab) = d.clients.iter_mut().find(|c| c.id == self.id) else {
            return Ok(());
        };
        if tab.closing {
            return Ok(());
        }
        tab.diagnosing = screen.doctor.is_some();
        let prior = tab.row.as_ref();
        let row = snapshot(self.id, screen, prior.is_some_and(|r| r.pinned));
        let changed = prior.is_none_or(|r| r.state != row.state);
        let moved = prior.is_none_or(|r| r.cwd != row.cwd);
        let notify = !active
            && prior.is_some()
            && changed
            && matches!(
                row.state,
                State::Waiting | State::Stopped | State::Completed | State::Failed
            );
        let note = notify.then(|| format!("{} · {:?} · F11", row.title, row.state));
        tab.name.clone_from(&screen.session_name);
        tab.row = Some(row);
        if moved {
            d.projects.remember(&screen.cwd);
        }
        if active {
            d.theme = screen.theme;
            d.cfg.ui = sess.cfg.ui.clone();
        }
        if (changed || moved) && !active {
            d.send(d.active, note.map_or(Control::Refresh, Control::Notice));
        }
        if let Some(request) = screen.workspace.request.take() {
            let _ = self
                .requests
                .send((self.id, request, screen.workspace.search.take()));
        }
        if active {
            let view = &mut screen.workspace;
            view.project = d.projects.label(&screen.cwd).to_owned();
            view.names = d
                .clients
                .iter()
                .filter(|c| !c.closing)
                .map(|c| c.name.clone())
                .collect();
            view.busy = d
                .clients
                .iter()
                .filter(|c| c.row.as_ref().is_some_and(|r| r.state == State::Running))
                .count();
            view.waiting = d
                .clients
                .iter()
                .filter(|c| c.row.as_ref().is_some_and(|r| r.state == State::Waiting))
                .count();
        }
        if d.overview {
            d.draw_dashboard()?;
        } else if active {
            d.pane.sync(screen.theme.canvas());
            d.terminal.draw(|f| screen.draw(f))?;
        }
        Ok(())
    }
}

impl Desk {
    fn attach(
        desk: &Rc<RefCell<Self>>,
        start: &Start,
        requests: UnboundedSender<Dispatch>,
    ) -> Port {
        let mut d = desk.borrow_mut();
        let id = d.next_id;
        d.next_id += 1;
        let (send, controls) = unbounded_channel();
        let (input, events) = input::unbounded();
        d.clients.push(Client {
            id,
            name: start.sess.session_name.clone(),
            row: None,
            send,
            input,
            closing: false,
            diagnosing: false,
        });
        Port {
            id,
            desk: Rc::clone(desk),
            events: Some(events),
            controls,
            requests,
        }
    }
    fn send(&self, id: u64, control: Control) {
        if let Some(c) = self.clients.iter().find(|c| c.id == id && !c.closing) {
            let _ = c.send.send(control);
        }
    }
    fn feedback(&mut self, message: impl Into<String>) {
        if self.overview {
            self.dashboard.feedback(message);
        } else {
            self.send(self.active, Control::Notice(message.into()));
        }
    }
    fn rows(&self) -> Vec<Row> {
        self.clients
            .iter()
            .filter(|c| !c.closing)
            .filter_map(|c| c.row.clone())
            .collect()
    }
    fn draw_dashboard(&mut self) -> std::io::Result<()> {
        let rows = self.rows();
        self.terminal
            .draw(|f| self.dashboard.draw(f, self.theme, &rows, self.active))?;
        Ok(())
    }
    fn enter(&mut self, id: u64) {
        if self.clients.iter().any(|c| c.id == id && !c.closing) {
            self.overview = false;
            self.active = id;
            self.dashboard.select(id);
            self.send(id, Control::Focus);
        }
    }
    fn change(&mut self, forward: bool) {
        let list: Vec<_> = self
            .clients
            .iter()
            .filter(|c| !c.closing)
            .map(|c| c.id)
            .collect();
        if let Some(n) = list.iter().position(|&id| id == self.active) {
            self.enter(list[(n + if forward { 1 } else { list.len() - 1 }) % list.len()]);
        }
    }
    fn close(&mut self, id: u64) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id && !c.closing) {
            c.closing = true;
            let _ = c.send.send(Control::Close);
            if id == self.active {
                if let Some(next) = self.clients.iter().find(|c| !c.closing) {
                    self.active = next.id;
                }
            }
        }
    }
    fn quit(&mut self) {
        for c in &mut self.clients {
            c.closing = true;
            let _ = c.send.send(Control::Close);
        }
    }
    fn show(&mut self) {
        self.overview = true;
        self.dashboard.select(self.active);
    }
    fn input(&mut self, ev: CtEvent) -> Command {
        if let CtEvent::Key(k) = ev {
            if k.kind == KeyEventKind::Release {
                return Command::None;
            }
            let diagnosing = !self.overview
                && self
                    .clients
                    .iter()
                    .any(|tab| tab.id == self.active && tab.diagnosing);
            if !diagnosing && (!self.overview || !self.dashboard.is_editing()) {
                if k.modifiers == KeyModifiers::ALT
                    && matches!(k.code, KeyCode::Left | KeyCode::Right)
                {
                    self.change(k.code == KeyCode::Right);
                    return Command::None;
                }
                if k.modifiers.is_empty() && k.code == KeyCode::F(11) {
                    if self.overview {
                        self.enter(self.active);
                    } else {
                        self.show();
                    }
                    return Command::None;
                }
            }
        }
        if self.overview {
            if !self.dashboard.is_editing()
                && matches!(ev,CtEvent::Key(k) if k.code==KeyCode::Char('c')&&k.modifiers==KeyModifiers::CONTROL)
            {
                self.dashboard.confirm_quit(&self.rows());
                return Command::None;
            }
            return self.dashboard.event(ev);
        }
        if let Some(c) = self
            .clients
            .iter()
            .find(|c| c.id == self.active && !c.closing)
        {
            let _ = c.input.unbounded_send(Ok(ev));
        }
        Command::None
    }
    fn issue(&mut self, action: Command) -> Option<NewTask> {
        match action {
            Command::None => {}
            Command::New(task) => return Some(task),
            Command::Back => self.enter(self.active),
            Command::Open(id) => self.enter(id),
            Command::Pin(id) => {
                if let Some(row) = self
                    .clients
                    .iter_mut()
                    .find(|c| c.id == id)
                    .and_then(|c| c.row.as_mut())
                {
                    row.pinned = !row.pinned;
                }
            }
            Command::Quit => self.quit(),
            Command::Close(id) => self.close(id),
            Command::Stop(id) => self.send(id, Control::Stop),
            Command::Retry(id) => self.send(id, Control::Retry),
            Command::Approve(id, ask, decision) => {
                if matches!(decision, Decision::Allow | Decision::Deny(_)) {
                    self.send(id, Control::Approve(ask, decision));
                }
            }
            Command::Rename(id, name) => {
                self.send(id, Control::Rename(name));
                self.dashboard.clear_editor();
            }
            Command::Reply(id, text) => {
                self.send(id, Control::Reply(text));
                self.dashboard.clear_editor();
            }
        }
        None
    }

    fn launch(&mut self, mut task: NewTask, resume: Option<String>) -> Result<Start, String> {
        if !self.local {
            return Err("New sessions require a configured local provider".into());
        }
        let source = self
            .clients
            .iter()
            .find(|c| c.id == self.active)
            .and_then(|c| c.row.as_ref())
            .ok_or("Current session unavailable")?;
        let cfg = self.cfg.clone();
        let saved = resume
            .as_ref()
            .map(|name| store::load(name).map_err(|e| e.to_string()))
            .transpose()?;
        if let Some(file) = &saved {
            let project = store::session_cwd(file)
                .ok_or("Unknown project. Open this session from an idle chat.")?;
            if !store::same_project(std::path::Path::new(&project), &source.cwd) {
                return Err(
                    "Different project. Create a session there or open it from an idle chat."
                        .into(),
                );
            }
        }
        let name = if let Some(name) = resume {
            name
        } else {
            let base = if task.title.trim().is_empty() {
                store::default_name()
            } else {
                crate::agent::console::slugify(&task.title)
            };
            if base.is_empty() {
                return Err("Enter a task name".into());
            }
            let mut name = base.clone();
            let mut i = 2;
            while self.clients.iter().any(|c| c.name == name)
                || crate::agent::tui::session::name_taken(&name)
            {
                name = format!("{base}-{i}");
                i += 1;
            }
            name
        };
        let (provider, model) = task
            .model
            .split_once('/')
            .ok_or("Use provider/model for the model")?;
        let (ask, approvals) = unbounded_channel();
        let (review, review_rx) = unbounded_channel();
        let mut agent = Agent::local_cli_with_approver(
            &cfg,
            Some(provider),
            Some(model),
            Arc::new(TuiApprover::new(ask)),
            task.mode,
        )
        .map_err(|e| e.to_string())?;
        agent.ctx.reviewer = Some(Arc::new(TuiReviewer::new(review)));
        if task.cwd.is_relative() {
            task.cwd = source.cwd.join(&task.cwd);
        }
        let cwd = if task.worktree {
            worktree::create(&source.cwd, &task.cwd, cfg.tools.sandbox_root.as_deref())?
        } else {
            std::path::absolute(&task.cwd)
                .map_err(|e| format!("Cannot open {} · {e}", task.cwd.display()))?
        };
        let mut agent = agent.for_project(&cfg, &cwd).map_err(|e| e.to_string())?;
        agent.configure_routing(&cfg);
        if let Some(cp) = &agent.ctx.checkpointing {
            cp.identify(&name);
        }
        if let Some(file) = saved {
            agent.resume_context(&file);
            agent.history.msgs = file.messages;
        }
        let sess = SessionState {
            cfg,
            provider: Some(provider.into()),
            model: Some(model.into()),
            session_name: name,
            config_file: self.config_file.clone(),
            jobs: agent.ctx.jobs.clone(),
        };
        Ok(Start {
            agent,
            sess,
            local_storage: true,
            initial: None,
            approvals,
            review_rx,
            prompt: task.prompt,
        })
    }
}

pub(super) async fn run(
    terminal: Physical,
    first: Start,
    save: &impl Fn(&str, &Agent) -> Result<(), String>,
) -> anyhow::Result<(u8, Save, SessionState)> {
    #[cfg(windows)]
    let mut events = windows_input::events()?;
    #[cfg(not(windows))]
    let mut events = crossterm::event::EventStream::new();
    let desk = Rc::new(RefCell::new(Desk {
        projects: Default::default(),
        terminal,
        pane: background::PaneBackground::detect(),
        clients: Vec::new(),
        active: 1,
        overview: false,
        dashboard: Dashboard::default(),
        theme: theme::Theme::default(),
        next_id: 1,
        cfg: first.sess.cfg.clone(),
        config_file: first.sess.config_file.clone(),
        local: first.local_storage,
    }));
    let (send, mut requests) = unbounded_channel();
    let sessions = FuturesUnordered::new();
    let port = Desk::attach(&desk, &first, send.clone());
    // Include saved sessions once, off the rendering path. New workspace
    // directories are added as their corresponding clients first paint.
    let local = first.local_storage;
    let saved_projects = async move {
        if !local {
            return None;
        }
        tokio::task::spawn_blocking(|| {
            store::list_summaries()
                .into_iter()
                .filter_map(|s| s.cwd)
                .collect::<Vec<_>>()
        })
        .await
        .ok()
    }
    .fuse();
    futures::pin_mut!(saved_projects);
    sessions.push(run_session(first, port, save).boxed_local());
    let mut sessions = sessions;
    let mut final_state = None;
    let mut failure = None;
    let mut eof = false;
    while !sessions.is_empty() {
        let mut resume = None;
        let mut search = None;
        let new = tokio::select! {
            biased;
            Some(paths) = &mut saved_projects => {
                let mut d = desk.borrow_mut();
                for path in paths {
                    d.projects.remember(&path);
                }
                d.send(d.active, Control::Refresh);
                continue;
            }
            Some(result)=sessions.next()=>{
                let done=result?;
                let mut d=desk.borrow_mut();
                let closed=d.clients.iter().find(|c|c.id==done.id).is_some_and(|c|c.closing);
                d.clients.retain(|c|c.id!=done.id);
                if !closed {d.quit();}
                if let Some(Err(e))=&done.saved{failure=Some(format!("{} · {e}",done.sess.session_name));}
                if done.id==d.active||final_state.is_none(){final_state=Some((done.code,done.saved,done.sess));}
                if d.overview&&!d.clients.is_empty(){d.draw_dashboard()?;}
                continue;
            }
            Some((from,request,found))=requests.recv()=>{
                let mut d=desk.borrow_mut();
                if d.active!=from{continue}
                match request{
                    Request::Show=>{d.show();d.draw_dashboard()?;continue}
                    Request::Resume(ref name)=>{
                        if let Some(id)=d.clients.iter().find(|c|&c.name==name&&!c.closing).map(|c|c.id){
                            d.enter(id);
                            if let Some((turn,term))=found{d.send(id,Control::Match(turn,term));}
                            continue;
                        }
                        resume=Some(name.clone());
                        search=found;
                    }
                    Request::New(_)=>{}
                }
                let Some(row)=d.clients.iter().find(|c|c.id==from).and_then(|c|c.row.as_ref()) else{continue};
                let title=if let Request::New(s)=request{s}else{String::new()};
                Some(NewTask{title,cwd:row.cwd.clone(),worktree:false,model:row.model.clone(),
                    mode:if row.mode==PermissionMode::Yolo{Agent::initial_mode(&d.cfg,false)}else{row.mode},prompt:String::new(),enter:true})
            }
            input=events.next(),if !eof=>{
                let mut d=desk.borrow_mut();
                let Some(ev)=input else{eof=true;d.quit();continue};
                let action=d.input(ev?);
                let new=d.issue(action);
                if d.overview { d.draw_dashboard()?; }
                new
            }
        };
        if let Some(task) = new {
            let enter = task.enter;
            let title = task.title.clone();
            let launched = desk.borrow_mut().launch(task, resume);
            match launched {
                Ok(start) => {
                    let port = Desk::attach(&desk, &start, send.clone());
                    let mut d = desk.borrow_mut();
                    d.dashboard.clear_editor();
                    if enter {
                        d.enter(port.id);
                    } else {
                        d.dashboard.select(port.id);
                    }
                    if !title.trim().is_empty() && start.sess.session_name != title {
                        d.send(port.id, Control::Rename(title));
                    }
                    if let Some((turn, term)) = search {
                        d.send(port.id, Control::Match(turn, term));
                    }
                    sessions.push(run_session(start, port, save).boxed_local());
                }
                Err(error) => {
                    let mut d = desk.borrow_mut();
                    d.feedback(error);
                    if d.overview {
                        d.draw_dashboard()?;
                    }
                }
            }
        }
    }
    let (code, saved, sess) = final_state.expect("initial session");
    Ok((code, failure.map(Err).or(saved), sess))
}
