//! A monitor belongs to a project and a session, including while that view is
//! parked. Only inert reports go on disk. Session replay never spawns work.
use super::{
    monitors::{Action, Panel},
    transcript::Level,
    Screen,
};
use crate::agent::{
    monitor::{Monitor, Snapshot, Spec},
    session, Agent,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_ACTIVE: usize = 8;
const KEEP: usize = 64;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    version: u8,
    cwd: String,
    checks: Vec<Snapshot>,
}

struct Group {
    name: String,
    cwd: String,
    workers: Vec<Monitor>,
    past: Vec<Snapshot>,
    pending: VecDeque<String>,
    persistent: bool,
    baseline: Option<Vec<u8>>,
    dirty: bool,
}

fn path(name: &str) -> Result<PathBuf, String> {
    let dir = session::state_dir(name).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        return Err("Invalid session state folder".into());
    }
    Ok(dir.join("checks.json"))
}
fn read(file: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::symlink_metadata(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Ok(meta) if meta.is_file() && meta.len() <= 8 * 1024 * 1024 => {
            fs::read(file).map(Some).map_err(|e| e.to_string())
        }
        _ => Err("Cannot safely read checks.json · existing file preserved".into()),
    }
}

impl Group {
    fn open(name: &str, cwd: &str, persistent: bool) -> Result<Self, String> {
        let baseline = if persistent {
            read(&path(name)?)?
        } else {
            None
        };
        let mut past = vec![];
        if let Some(bytes) = &baseline {
            let report: Report =
                serde_json::from_slice(bytes).map_err(|_| "Unreadable checks.json · preserved")?;
            if report.version != 1 || !session::same_project(Path::new(&report.cwd), Path::new(cwd))
            {
                return Err("Check history belongs to another project or version".into());
            }
            past = report.checks;
            for row in &mut past {
                if row.state != "Stopped" {
                    row.state = "Stopped".into();
                    row.next = "—".into();
                    row.reason = "previous process ended · not restarted".into();
                }
            }
        }
        Ok(Self {
            name: name.into(),
            cwd: cwd.into(),
            workers: vec![],
            past,
            pending: VecDeque::new(),
            persistent,
            baseline,
            dirty: false,
        })
    }

    fn rows(&self) -> Vec<Snapshot> {
        // Keep every active worker addressable even after many short checks.
        let mut rows: Vec<_> = self.workers.iter().map(Monitor::snapshot).collect();
        rows.extend(
            self.past
                .iter()
                .take(KEEP.saturating_sub(rows.len()))
                .cloned(),
        );
        rows.sort_by_key(|r| r.id);
        rows
    }

    fn save(&mut self) -> Result<(), String> {
        if !self.persistent || !self.dirty {
            return Ok(());
        }
        let mut checks = self.rows();
        // Do not rewrite the session for each second of a long countdown.
        // Remaining time is meaningful only in the live panel.
        for check in &mut checks {
            if check.state == "Running" && check.next.starts_with("in ") {
                check.next = "scheduled".into();
            }
        }
        let report = Report {
            version: 1,
            cwd: self.cwd.clone(),
            checks,
        };
        let bytes = serde_json::to_vec(&report).map_err(|e| e.to_string())?;
        if self.baseline.as_ref() == Some(&bytes) {
            return Ok(());
        }
        let _lock = session::lock().map_err(|e| e.to_string())?;
        let file = path(&self.name)?;
        if read(&file)? != self.baseline
            || !session::sessions_dir()
                .map_err(|e| e.to_string())?
                .join(format!("{}.json", self.name))
                .is_file()
        {
            return Err("Session or checks changed elsewhere · existing records preserved".into());
        }
        if bytes.len() > 8 * 1024 * 1024 {
            return Err("Check history exceeds 8 MiB".into());
        }
        session::commit(&self.name, vec![(file, bytes.clone())])?;
        self.baseline = Some(bytes);
        Ok(())
    }

    fn collect(&mut self) {
        for worker in &self.workers {
            let rows = worker.notices();
            if !rows.is_empty() {
                let id = worker.snapshot().id;
                for notice in rows {
                    if self.pending.len() >= KEEP {
                        self.pending.pop_front();
                    }
                    self.pending.push_back(format!("Check #{id} · {notice}"));
                }
            }
        }
        self.workers.retain(|worker| {
            let row = worker.snapshot();
            if row.state != "Stopped" {
                return true;
            }
            // Snapshot after completion and drain any last racing notice.
            for notice in worker.notices() {
                self.pending
                    .push_back(format!("Check #{} · {notice}", row.id));
            }
            self.past.push(row);
            false
        });
        self.past.sort_by_key(|r| std::cmp::Reverse(r.id));
        self.past.truncate(KEEP);
        if let Err(e) = self.save() {
            self.persistent = false;
            self.pending
                .push_back(format!("Checks now in memory only · {e}"));
        }
    }
}

#[derive(Default)]
pub(super) struct Checks {
    groups: Vec<Group>,
    pub(super) panel: Option<Panel>,
    last: Option<Instant>,
}
impl Checks {
    fn group(&mut self, name: &str, cwd: &str, persistent: bool) -> Result<&mut Group, String> {
        if let Some(index) = self
            .groups
            .iter()
            .position(|g| g.name == name && g.cwd == cwd)
        {
            return Ok(&mut self.groups[index]);
        }
        self.groups.push(Group::open(name, cwd, persistent)?);
        Ok(self.groups.last_mut().unwrap())
    }
    pub(super) fn ticking(&self) -> bool {
        self.groups.iter().any(|g| !g.workers.is_empty())
    }
    pub(super) async fn shutdown(&mut self) {
        for g in &mut self.groups {
            for worker in &g.workers {
                worker.shutdown().await;
            }
            g.collect();
        }
    }
}

impl Screen {
    pub(super) fn active_checks(&self) -> usize {
        self.checks
            .groups
            .iter()
            .filter(|g| g.name == self.session_name && g.cwd == self.cwd)
            .map(|g| g.workers.len())
            .sum()
    }

    pub(super) fn show_checks(&mut self, verb: &str, args: &str) {
        let group = match self
            .checks
            .group(&self.session_name, &self.cwd, self.state.enabled)
        {
            Ok(group) => group,
            Err(e) => {
                self.push_notice(Level::Warn, e);
                return;
            }
        };
        self.checks.panel = Some(Panel::open(
            &self.cwd,
            &self.session_name,
            verb,
            args,
            group.rows(),
        ));
    }

    fn start_check(&mut self, agent: &Agent, spec: Spec) -> Result<u64, String> {
        if self.state.enabled && self.state.snapshot.is_none() {
            self.save_now(agent)?;
        }
        let group = self
            .checks
            .group(&self.session_name, &self.cwd, self.state.enabled)?;
        if group.workers.len() >= MAX_ACTIVE {
            return Err("8 checks active · stop one first".into());
        }
        let id = group
            .rows()
            .iter()
            .map(|row| row.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("Check ID limit")?;
        let worker = Monitor::start(id, spec, agent.ctx.clone())?;
        group.workers.push(worker);
        group.dirty = true;
        Ok(id)
    }

    pub(super) fn check_event(
        &mut self,
        event: &ratatui::crossterm::event::Event,
        agent: Option<&Agent>,
    ) {
        let Some(mut panel) = self.checks.panel.take() else {
            return;
        };
        match panel.event(event) {
            Action::Stay => {
                self.checks.panel = Some(panel);
                return;
            }
            Action::Close => return,
            Action::Start(spec) => {
                match agent
                    .ok_or_else(|| "Wait for the current task to finish".to_string())
                    .and_then(|agent| self.start_check(agent, spec))
                {
                    Ok(id) => panel.started(id),
                    Err(e) => panel.fail(e),
                }
            }
            Action::Control(id, op) => {
                let worker = self
                    .checks
                    .groups
                    .iter()
                    .find(|g| g.name == self.session_name && g.cwd == self.cwd)
                    .and_then(|g| g.workers.iter().find(|w| w.snapshot().id == id));
                if let Some(w) = worker {
                    w.control(op);
                } else {
                    panel.fail("Already stopped · create a new check to run again".into())
                }
            }
        }
        self.checks.last = None;
        self.checks.panel = Some(panel);
    }

    pub(super) fn poll_checks(&mut self) {
        if self.checks.groups.is_empty() {
            return;
        }
        let tick = self
            .checks
            .last
            .is_none_or(|at| at.elapsed() >= Duration::from_millis(250));
        if tick {
            self.checks.last = Some(Instant::now());
        }
        let mut notices = vec![];
        for group in &mut self.checks.groups {
            if tick && !group.workers.is_empty() {
                group.collect();
            }
            if group.name == self.session_name && group.cwd == self.cwd {
                if tick {
                    if let Some(panel) = &mut self.checks.panel {
                        panel.refresh(group.rows());
                    }
                }
                notices.extend(group.pending.drain(..));
            }
        }
        for message in notices {
            self.push_notice(Level::Info, super::theme::sanitize_terminal(&message));
        }
    }
}
