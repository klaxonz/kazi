//! Active delegation batch. Tool call IDs identify workers even on the same model.
use super::{overlay::Work, Agent, Overlay, Screen};
use crate::llm::ToolCall;
use std::{sync::Arc, time::Instant};

#[derive(Debug, Clone, Default)]
pub(super) struct Workers {
    pub preparing: usize,
    pub rows: Vec<Worker>,
    task: u64,
    replacing: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Phase {
    Queued,
    Running,
    Done,
    Failed,
    Stopped,
}

#[derive(Debug, Clone)]
pub(super) struct Worker {
    id: String,
    pub title: String,
    pub model: String,
    pub effort: String,
    pub phase: Phase,
    pub events: Vec<String>,
    pub report: Arc<str>,
    started: Instant,
    elapsed: u64,
    read_only: bool,
    pub attempt: usize,
}
impl Worker {
    pub fn label(&self) -> String {
        match self.phase {
            Phase::Queued => "Queued".into(),
            Phase::Running => format!("Running {}s", self.started.elapsed().as_secs()),
            Phase::Done => format!("Done {}s", self.elapsed / 1000),
            Phase::Failed => "Failed".into(),
            Phase::Stopped => "Stopped".into(),
        }
    }
    pub fn retryable(&self) -> bool {
        self.phase == Phase::Failed && self.read_only && !self.model.is_empty()
    }
    pub fn description(&self) -> String {
        format!(
            "{} · {} · attempt {}\n{}\n{}\n\n{}",
            self.label(),
            self.effort,
            self.attempt,
            self.model,
            self.events.join("\n"),
            self.report
        )
    }
}

impl Workers {
    pub fn prepare(&mut self, count: usize, task: u64) {
        if task != self.task {
            self.rows.clear();
            self.task = task;
        }
        self.preparing = count;
    }
    pub fn queue(&mut self, id: &str, title: &str, task: u64) {
        let replace = self.replacing.take();
        if self.task != task && replace.is_none() {
            self.rows.clear();
        }
        self.task = task;
        let mut worker = Worker {
            id: id.into(),
            title: title.into(),
            model: String::new(),
            effort: "default".into(),
            phase: Phase::Queued,
            events: vec![],
            report: "".into(),
            started: Instant::now(),
            elapsed: 0,
            read_only: false,
            attempt: 1,
        };
        if let Some(old) = replace.and_then(|i| self.rows.get_mut(i)) {
            worker.attempt = old.attempt + 1;
            *old = worker;
        } else {
            self.rows.push(worker);
        }
    }
    fn find(&mut self, id: &str) -> Option<&mut Worker> {
        self.rows
            .iter_mut()
            .rev()
            .find(|r| r.id == id && matches!(r.phase, Phase::Queued | Phase::Running))
    }
    pub fn running(&mut self, id: &str) {
        if let Some(w) = self.find(id) {
            w.started = Instant::now();
            w.phase = Phase::Running;
        }
    }
    pub fn started(&mut self, id: &str, model: String, effort: Option<String>, read_only: bool) {
        if let Some(w) = self.find(id) {
            w.model = model;
            w.effort = effort.unwrap_or_else(|| "default".into());
            w.read_only = read_only;
            w.events.push("Waiting for model".into());
        }
    }
    pub fn progress(&mut self, id: &str, detail: String) {
        if let Some(w) = self.find(id) {
            if w.events.len() >= 40 {
                w.events.remove(0);
            }
            w.events.push(crate::tools::clip_line(&detail, 160));
        }
    }
    pub fn finish(&mut self, id: &str, error: bool, cancelled: bool, output: &str, elapsed: u64) {
        if let Some(w) = self.find(id) {
            w.phase = if error && cancelled {
                Phase::Stopped
            } else if error {
                Phase::Failed
            } else {
                Phase::Done
            };
            w.report = output.into();
            w.elapsed = elapsed;
        }
    }
    pub fn stop_pending(&mut self) {
        self.preparing = 0;
        self.replacing = None;
        for w in &mut self.rows {
            if matches!(w.phase, Phase::Queued | Phase::Running) {
                w.phase = Phase::Stopped;
            }
        }
    }
    pub fn retry(
        &mut self,
        index: usize,
        agent: &Agent,
        task: u64,
    ) -> Result<ToolCall, &'static str> {
        let w = self.rows.get(index).ok_or("Select a failed agent")?;
        if self.rows[index + 1..].iter().any(|other| other.id == w.id) {
            return Err("Call ID reused. Choose the latest attempt.");
        }
        if !w.retryable() {
            return Err("Retry is available for failed read-only agents only");
        }
        // Match the actual failed tool result and its originating call in history.
        // Never reconstruct a prompt from the truncated text shown on screen.
        let history = &agent.history.msgs;
        let result = history
            .iter()
            .rposition(|m| m.tool_call_id.as_deref() == Some(&w.id))
            .filter(|&i| history[i].is_error)
            .ok_or("Failed call no longer available")?;
        let mut call = history[..result]
            .iter()
            .rev()
            .find(|m| !m.tool_calls.is_empty())
            .and_then(|m| {
                m.tool_calls
                    .iter()
                    .find(|c| c.id == w.id && c.name == "delegate")
            })
            .filter(|c| crate::tools::subagent::read_only(&c.arguments) == Ok(true))
            .cloned()
            .ok_or("Original read-only request no longer available")?;
        if !agent
            .ctx
            .subagent
            .as_ref()
            .is_some_and(|r| r.models().contains(&w.model))
        {
            return Err("Original model is no longer approved");
        }
        call.arguments["model"] = serde_json::json!(w.model);
        call.id = format!("retry_{task}_{}", index + 1);
        while history
            .iter()
            .any(|m| m.tool_call_id.as_ref() == Some(&call.id))
        {
            call.id.push('_');
        }
        self.replacing = Some(index);
        Ok(call)
    }
}

impl Screen {
    pub(super) fn open_agents(&mut self) {
        self.push_overlay(Overlay::Work(Work::agents(&self.workers, self.busy)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::{frame_rows, test_screen};
    use ratatui::{backend::TestBackend, Terminal};
    #[test]
    fn same_model_workers_have_separate_live_progress_and_outcomes() {
        let mut s = test_screen();
        let workers = &mut s.workers;
        for id in ["first", "second"] {
            workers.queue(id, id, 1);
            workers.running(id);
            workers.started(id, "gateway/m".into(), None, true);
        }
        workers.progress("first", "Reading files".into());
        workers.progress("second", "Checking build".into());
        workers.finish("second", true, false, "unavailable", 20);
        assert!(workers.rows[1].retryable());
        assert!(!workers.rows[0].retryable());
        s.open_agents();
        let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
        term.draw(|f| s.draw(f)).unwrap();
        let text = frame_rows(&term).join("\n");
        assert!(
            text.contains("Reading files") && !text.contains("Checking build"),
            "{text}"
        );
        s.work_key(ratatui::crossterm::event::KeyCode::Down.into(), 1);
        term.draw(|f| s.draw(f)).unwrap();
        let text = frame_rows(&term).join("\n");
        assert!(
            text.contains("unavailable")
                && text.contains("retry this agent")
                && !text.contains("Reading files"),
            "{text}"
        );
        s.workers.stop_pending();
        assert_eq!(s.workers.rows[0].phase, Phase::Stopped);
        assert_eq!(s.workers.rows[1].phase, Phase::Failed);
    }
}
