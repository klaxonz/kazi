//! Direct skill invocations have two distinct boundaries. Menu entries are
//! hints. Opening a preview and sending both resolve the source on disk.
use std::{
    path::Path,
    time::{Duration, Instant},
};

use super::{
    overlay::{self, Overlay, Palette},
    skill,
    theme::sanitize_terminal,
    Screen,
};
use crate::agent::skills::{
    commands::{discover, resolve},
    Scope,
};

#[derive(Default)]
pub(super) struct Menu {
    rows: Vec<(String, String)>,
    pub(super) checked: Option<Instant>,
    pub(super) from_palette: bool,
    recover: Option<(String, String)>,
}

impl Screen {
    fn reload_skill_rows(&mut self) {
        self.skill_menu.rows = discover(Path::new(&self.cwd))
            .into_iter()
            .map(|item| {
                let scope = match item.scope {
                    Scope::Global => "Global",
                    Scope::Project => "Project",
                };
                let detail = if let Some(error) = item.error {
                    format!("Unavailable · {error}")
                } else {
                    item.description
                };
                let help = sanitize_terminal(&detail).replace(['\n', '\t'], " ");
                (item.command, format!("{scope} · {help}"))
            })
            .collect();
        self.skill_menu.checked = Some(Instant::now());
    }

    pub(super) fn refresh_skill_menu(&mut self) {
        if self.skill.is_some() {
            return;
        }
        let palette = matches!(self.overlay, Some(Overlay::Palette(_)));
        if !palette && crate::agent::console::pending_command(&self.input.text).is_none() {
            self.skill_menu.checked = None;
            return;
        }
        if self
            .skill_menu
            .checked
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.reload_skill_rows();
        if let Some(Overlay::Palette(p)) = &mut self.overlay {
            p.set_skills(&self.skill_menu.rows);
        }
    }

    pub(super) fn open_palette(&mut self) {
        self.reload_skill_rows();
        let mut palette = Palette::new(&self.customs);
        palette.set_skills(&self.skill_menu.rows);
        self.push_overlay(Overlay::Palette(palette));
    }

    pub(super) fn matching_commands(&self, token: &str) -> Vec<(String, String)> {
        let mut rows = overlay::command_rows(token, &self.customs);
        let needle = token.trim_start_matches('/').to_lowercase();
        rows.extend(
            self.skill_menu
                .rows
                .iter()
                .filter(|(cmd, help)| {
                    cmd.to_lowercase().contains(&needle) || help.to_lowercase().contains(&needle)
                })
                .cloned(),
        );
        rows
    }

    pub(super) fn open_skill(&mut self, cmd: &str, args: &str, palette: bool) {
        if self.busy {
            self.flash("Wait for the current task to finish before calling a skill");
            return;
        }
        let root = Path::new(&self.cwd);
        let item = match resolve(root, cmd) {
            Ok(item) => item,
            Err(error) => {
                // Keep invalid sources inspectable, with sending disabled.
                let Some(item) = discover(root)
                    .into_iter()
                    .find(|i| i.command == cmd && i.error.is_some())
                else {
                    self.skill_menu.checked = None;
                    self.push_notice(super::transcript::Level::Warn, error);
                    return;
                };
                item
            }
        };
        let recovered = self.skill_menu.recover.take();
        let args = recovered
            .as_ref()
            .filter(|(name, _)| args.is_empty() && name == &item.name)
            .map_or(args, |(_, s)| s);
        self.skill_menu.from_palette = palette;
        self.skill = Some(skill::Panel::new(item, args, &self.cwd));
    }

    pub(super) fn preview_skill_input(&mut self) -> bool {
        if !self.input.is_command() {
            return false;
        }
        let raw = self.input.text.trim_start();
        let (verb, args) = raw.split_once(char::is_whitespace).unwrap_or((raw, ""));
        if verb.starts_with("/skill:") {
            let name = verb.trim_start_matches("/skill:");
            let exact = self.skill_menu.rows.iter().any(|(cmd, _)| {
                cmd == verb || (!name.contains(':') && cmd.rsplit(':').next() == Some(name))
            });
            if exact || !args.is_empty() || self.selected_suggestion().is_none() {
                let (verb, args) = (verb.to_owned(), args.to_owned());
                self.open_skill(&verb, &args, false);
                return true;
            }
        }
        if let Some(cmd) = self
            .selected_suggestion()
            .filter(|c| c.starts_with("/skill:"))
        {
            self.open_skill(&cmd, "", false);
            return true;
        }
        false
    }

    pub(super) fn handle_skill(
        &mut self,
        event: &ratatui::crossterm::event::Event,
    ) -> Option<String> {
        let panel = self.skill.as_mut()?;
        match panel.event(event) {
            skill::Action::Stay => None,
            skill::Action::Cancel => {
                if panel.failed() {
                    self.skill_menu.recover =
                        Some((panel.candidate().name.clone(), panel.input.text.clone()));
                }
                self.skill = None;
                self.skill_menu.checked = None;
                None
            }
            skill::Action::Send(args) => {
                let selected = panel.candidate();
                match resolve(Path::new(&self.cwd), &selected.command) {
                    Ok(current) if &current == selected => Some(if args.is_empty() {
                        current.command
                    } else {
                        format!("{} {args}", current.command)
                    }),
                    Ok(_) => {
                        panel.fail("Skill changed · reselect to review it before sending".into());
                        None
                    }
                    Err(e) => {
                        panel.fail(e);
                        None
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_screen;
    use super::*;

    #[test]
    fn slash_and_palette_can_search_the_same_description_without_shadowing_builtins() {
        let mut s = test_screen();
        s.skill_menu.rows = vec![
            ("/skill:help".into(), "Project · 核对发行记录".into()),
            ("/skill:other".into(), "Global · Inspect a change".into()),
        ];
        let hits = s.matching_commands("/发行");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "/skill:help");
        s.input.set_text("/help".into());
        assert!(!s.preview_skill_input());
        let mut palette = Palette::new(&[]);
        palette.set_skills(&s.skill_menu.rows);
        palette.query = "发行".into();
        assert_eq!(palette.selected_command().as_deref(), Some("/skill:help"));
        palette.set_skills(&[]);
        assert!(palette.selected_command().is_none());
    }

    #[test]
    fn a_literal_skill_example_cannot_become_a_completion() {
        let mut s = test_screen();
        s.skill_menu.rows = vec![("/skill:demo".into(), "Global · example".into())];
        s.input.paste("/skill:dem");
        s.input.attachments.literal = true;
        assert!(s.command_hints().is_empty());
        assert!(!s.preview_skill_input());
        assert_eq!(s.input.text, "/skill:dem");
    }
}
