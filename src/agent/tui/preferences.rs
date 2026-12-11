use super::commands::mode_note;
use super::session::persist_note;
use super::theme::ThemeName;
use super::{theme_named, Screen, SessionState};
use crate::tools::{Permission, PermissionMode};

pub(super) enum Preference {
    Theme(ThemeName),
    ToolOutput(bool),
    Sidebar(bool),
    Bell(bool),
}

impl Screen {
    pub(super) fn set_preference(
        &mut self,
        sess: &mut SessionState,
        preference: Preference,
    ) -> String {
        let (key, value, label) = match preference {
            Preference::Theme(name) => {
                self.theme = theme_named(name);
                sess.cfg.ui.theme = Some(name.as_str().to_string());
                (
                    "theme",
                    format!("\"{}\"", name.as_str()),
                    format!("theme -> {}", name.as_str()),
                )
            }
            Preference::ToolOutput(on) => {
                self.transcript.set_details(on);
                sess.cfg.ui.details = Some(on);
                (
                    "details",
                    on.to_string(),
                    format!(
                        "tool previews -> {}",
                        if on { "detailed" } else { "compact" }
                    ),
                )
            }
            Preference::Sidebar(on) => {
                self.sidebar = on;
                sess.cfg.ui.sidebar = Some(on);
                (
                    "sidebar",
                    on.to_string(),
                    format!("sidebar -> {}", if on { "shown" } else { "hidden" }),
                )
            }
            Preference::Bell(on) => {
                self.bell = on;
                sess.cfg.ui.bell = Some(on);
                (
                    "bell",
                    on.to_string(),
                    format!("bell -> {}", if on { "on" } else { "off" }),
                )
            }
        };
        let persistence = persist_note(sess, key, &value);
        format!("{label}{persistence}")
    }

    pub(super) fn set_permission(
        &mut self,
        permission: &Permission,
        mode: PermissionMode,
    ) -> String {
        permission.set(mode);
        self.mode = mode;
        format!("permission mode -> {} ({})", mode.as_str(), mode_note(mode))
    }
}
