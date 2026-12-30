//! Goal controls share the worker's state. Only an explicit start or resume
//! returns a prompt. Inspecting progress never consumes the current draft.
use std::sync::{Arc, Mutex};

use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::{theme::sanitize_terminal, Screen};
use crate::agent::goal::{Goal, State};
use crate::tools::PermissionMode;

pub(super) enum GoalCommand {
    Launch(String),
    Changed,
    Handled,
}

impl Screen {
    pub(super) fn goal_running(&self) -> bool {
        self.goal.as_ref().is_some_and(|goal| {
            goal.lock().unwrap_or_else(|e| e.into_inner()).state == State::Running
        })
    }

    pub(super) fn goal_heading(&self, room: usize) -> Option<Line<'static>> {
        if room < 4 {
            return None;
        }
        let goal = self
            .goal
            .as_ref()?
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let t = self.theme;
        let (status, color) = match goal.state {
            State::Running => ("running", t.accent),
            State::Paused => ("paused", t.warn),
            State::Stopped => ("stopped", t.dim),
            State::Complete => ("complete", t.ok),
        };
        let summary = sanitize_terminal(&goal.summary()).replace('\n', " ");
        // The title still identifies this chat when several are running.
        let budget = room.saturating_sub(10).max(room.min(16));
        let counts = summary.trim_end_matches(" · /goal");
        let short = format!("Goal {status} · R{}", goal.rounds);
        let title = format!("Goal {status}");
        let label = [summary.as_str(), counts, &short, &title, "Goal"]
            .into_iter()
            .find(|label| label.width() <= budget)?
            .replace(" · ", t.separator());
        Some(Line::styled(
            label,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ))
    }

    fn show_goal(&mut self) {
        let Some(shared) = self.goal.clone() else {
            let usage = crate::agent::console::help_for("goal").unwrap_or_default();
            self.report(
                "Goal details",
                format!("No goal in this session.\n\n{usage}"),
            );
            return;
        };
        // Keep the view a coherent snapshot, including during a tool result.
        let report = {
            let goal = shared.lock().unwrap_or_else(|e| e.into_inner());
            let controls = match goal.state {
                State::Running => "/goal pause   /goal add <text>   /goal stop",
                State::Paused => "/goal resume   /goal add <text>   /goal stop",
                State::Complete => {
                    "/goal add <text> to verify again   /goal <objective> to start another"
                }
                State::Stopped => "/goal <objective> to start a new goal",
            };
            format!("{}\n\n{controls}", goal.report())
        };
        self.report("Goal details", report);
    }

    pub(super) fn goal_command(&mut self, arg: &str) -> GoalCommand {
        use GoalCommand::*;
        let arg = arg.trim();
        let (verb, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
        let rest = rest.trim_start();
        let verb = verb.to_ascii_lowercase();
        if arg.is_empty() || (verb == "status" && rest.is_empty()) {
            self.show_goal();
            return Handled;
        }
        if (matches!(verb.as_str(), "pause" | "resume" | "stop" | "status") && !rest.is_empty())
            || (verb == "add" && rest.is_empty())
        {
            self.flash("Use /goal status, pause, resume, add <text> or stop");
            return Handled;
        }
        let new = !matches!(verb.as_str(), "pause" | "stop" | "resume" | "add");
        if new || verb == "resume" {
            if self.busy {
                self.flash("Task running · /goal for details");
                return Handled;
            }
            if self.mode == PermissionMode::Plan || self.planning.book.active {
                self.flash("Finish plan review or use /plan off first");
                return Handled;
            }
            if self.rewind_conflict {
                self.flash("Resolve the session conflict before starting a goal");
                return Handled;
            }
        }
        if new {
            if self.goal.as_ref().is_some_and(|shared| {
                matches!(
                    shared.lock().unwrap_or_else(|e| e.into_inner()).state,
                    State::Running | State::Paused
                )
            }) {
                self.flash("Goal still active · /goal add <text> or /goal stop");
                return Handled;
            }
            self.goal = Some(Arc::new(Mutex::new(Goal::new(arg))));
            self.goal_launch = true;
            return Launch(arg.into());
        }

        let Some(shared) = self.goal.clone() else {
            self.flash("No goal · /goal <objective> to start");
            return Handled;
        };
        let mut goal = shared.lock().unwrap_or_else(|e| e.into_inner());
        if goal.state == State::Stopped || (goal.state == State::Complete && verb != "add") {
            self.flash("Goal ended · /goal <objective> to start another");
            return Handled;
        }
        match verb.as_str() {
            "pause" if goal.state == State::Running => goal.pause("Paused by user"),
            "pause" => {
                self.flash("Already paused · /goal for details");
                return Handled;
            }
            "stop" => goal.stop(),
            "add" => {
                goal.amend(rest);
                goal.pause("Requirements changed · review and resume");
            }
            "resume" if goal.state == State::Paused => {
                goal.resume();
                self.goal_launch = true;
                return Launch(
                    "Continue this goal from the recorded progress. Do not repeat effects.".into(),
                );
            }
            _ => {
                self.flash("Goal is already running");
                return Handled;
            }
        }
        // An active goal gets a receipt as soon as cancellation completes.
        if !self.goal_active {
            self.flash(goal.summary());
        }
        self.goal_interrupt = self.goal_active;
        Changed
    }
}

#[cfg(test)]
mod tests {
    use super::super::composer::ComposerAction;
    use super::super::overlay::Overlay;
    use super::super::tests::{frame_rows, test_screen};
    use super::{GoalCommand::*, *};
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;
    use ratatui::Terminal;

    #[test]
    fn only_explicit_start_and_resume_can_launch_and_keep_the_budget() {
        let mut s = test_screen();
        assert!(matches!(s.goal_command("resume"), Handled));
        s.mode = PermissionMode::Plan;
        assert!(matches!(s.goal_command("fix sync"), Handled));
        assert!(!s.goal_launch && s.goal.is_none());
        s.mode = PermissionMode::ReadOnly;
        assert!(matches!(s.goal_command("fix sync"), Launch(text) if text=="fix sync"));
        assert!(std::mem::take(&mut s.goal_launch));
        let shared = s.goal.clone().unwrap();
        {
            let mut g = shared.lock().unwrap();
            g.rounds = 3;
            g.spent = 0.25;
        }
        s.busy = true;
        s.goal_active = true;
        assert!(matches!(s.goal_command("fix something else"), Handled));
        assert!(!s.goal_interrupt);
        assert!(matches!(s.goal_command("add keep tests intact"), Changed));
        assert!(std::mem::take(&mut s.goal_interrupt));
        s.goal_active = false;
        assert!(!s.goal_running());
        assert!(matches!(s.goal_command("resume"), Handled));
        s.busy = false;
        assert!(matches!(s.goal_command("fix something else"), Handled));
        assert!(matches!(s.goal_command("resume"), Launch(_)));
        assert!(std::mem::take(&mut s.goal_launch));
        {
            let g = shared.lock().unwrap();
            assert_eq!(g.state, State::Running);
            assert_eq!((g.rounds, g.spent), (3, 0.25));
            assert_eq!(g.original, "fix sync");
            assert!(g.report().contains("keep tests intact"));
        }
        assert!(matches!(s.goal_command("pause"), Changed));
        s.busy = true; // An unrelated task owns the agent.
        assert!(matches!(s.goal_command("stop"), Changed));
        assert!(!s.goal_interrupt);
        s.busy = false;
        assert!(matches!(s.goal_command("resume"), Handled));
        assert!(matches!(s.goal_command("add do more"), Handled));
        assert_eq!(shared.lock().unwrap().state, State::Stopped);
        assert!(!s.goal_launch);
        assert!(matches!(s.goal_command("new objective"), Launch(_)));
        assert_eq!(s.mode, PermissionMode::ReadOnly);
    }

    #[test]
    fn goal_details_are_clickable_and_do_not_disturb_a_draft() {
        let mut s = test_screen();
        assert!(matches!(s.goal_command("修复重试"), Launch(_)));
        s.goal_launch = false;
        s.busy = true;
        s.input.set_text("保留这段话".into());
        for width in [40, 80, 120] {
            let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
            term.draw(|frame| s.draw(frame)).unwrap();
            let rows = frame_rows(&term);
            let (prefix, _) = rows[0]
                .split_once("Goal")
                .unwrap_or_else(|| panic!("{rows:?}"));
            let x = prefix.width() as u16;
            assert_eq!(
                s.composer_hits.borrow().at(Position::new(x, 0)),
                Some(ComposerAction::Command("goal"))
            );
            assert!(rows[0].contains("F1"));
        }
        assert!(matches!(s.goal_command("status"), Handled));
        let Some(Overlay::Output(reader)) = &s.overlay else {
            panic!()
        };
        assert!(reader.raw().contains("修复重试") && reader.raw().contains("/goal pause"));
        s.close_overlay();
        assert!(s.goal_running() && !s.goal_launch);
        assert_eq!(s.input.text, "保留这段话");

        s.transcript.push_user("修复重试");
        s.transcript.append_delta(&"Checking sync.\n\n".repeat(60));
        for width in [40, 80, 120] {
            let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
            term.draw(|frame| s.draw(frame)).unwrap();
            let header = &frame_rows(&term)[0];
            assert!(
                header.contains("Turn 1") && header.contains("F1"),
                "{header}"
            );
            for (label, action) in [
                ("Goal running", ComposerAction::Command("goal")),
                ("Alt+P", ComposerAction::OriginalQuestion(0)),
            ] {
                let (prefix, _) = header
                    .split_once(label)
                    .unwrap_or_else(|| panic!("{header}"));
                let x = prefix.width() as u16;
                assert_eq!(
                    s.composer_hits.borrow().at(Position::new(x, 0)),
                    Some(action)
                );
            }
        }
    }
}
