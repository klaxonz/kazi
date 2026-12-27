use super::theme::ThemeName;
use super::transcript::Level;
use super::{theme_named, Overlay, Screen, SessionState};
use crate::tools::{Permission, PermissionMode};

pub(super) enum Preference {
    Theme(ThemeName),
    ToolOutput(bool),
    Sidebar(bool),
    Bell(bool),
}

impl Screen {
    pub(super) fn set_preference(&mut self, sess: &mut SessionState, preference: Preference) {
        let (key, value) = match preference {
            Preference::Theme(name) => {
                self.theme = theme_named(name);
                sess.cfg.ui.theme = Some(name.as_str().to_string());
                ("theme", format!("\"{}\"", name.as_str()))
            }
            Preference::ToolOutput(on) => {
                self.transcript.set_details(on);
                sess.cfg.ui.details = Some(on);
                ("details", on.to_string())
            }
            Preference::Sidebar(on) => {
                self.sidebar = on;
                sess.cfg.ui.sidebar = Some(on);
                ("sidebar", on.to_string())
            }
            Preference::Bell(on) => {
                self.bell = on;
                sess.cfg.ui.bell = Some(on);
                ("bell", on.to_string())
            }
        };
        if let Some(path) = &sess.config_file {
            if let Err(error) = crate::config::set_ui_setting(path, key, &value) {
                if let Some(Overlay::Settings(panel)) = &mut self.overlay {
                    panel.set_feedback("Not saved. Session only. See chat for details.".into());
                }
                self.push_notice(
                    Level::Warn,
                    format!("Could not save {key}. Applied for this session only. {error}"),
                );
            }
        }
    }

    pub(super) fn set_permission(&mut self, permission: &Permission, mode: PermissionMode) {
        permission.set(mode);
        self.mode = mode;
    }
}
