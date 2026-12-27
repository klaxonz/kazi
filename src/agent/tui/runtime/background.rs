//! Windows Terminal fills the space outside the character grid with the
//! pane's default background. Cell styles alone cannot paint that space.

use std::io::{self, IsTerminal, Write};

use ratatui::style::Color;

/// OSC 111 restores the profile background without editing settings or
/// querying the terminal (a reply would share the user's input stream).
const RESET: &[u8] = b"\x1b]111\x1b\\";

pub(super) struct PaneBackground<W: Write> {
    output: Option<W>,
    current: Option<(u8, u8, u8)>,
}

impl PaneBackground<io::Stdout> {
    pub(super) fn detect() -> Self {
        let out = io::stdout();
        // A nested terminal or multiplexer can inherit WT_SESSION.
        let direct = out.is_terminal()
            && std::env::var_os("WT_SESSION").is_some_and(|s| !s.is_empty())
            && std::env::var_os("TMUX").is_none()
            && std::env::var_os("STY").is_none()
            && std::env::var("TERM_PROGRAM").ok().is_none_or(|s| {
                s.is_empty()
                    || s.eq_ignore_ascii_case("Windows_Terminal")
                    || s.eq_ignore_ascii_case("WindowsTerminal")
            });
        Self::new(direct.then_some(out))
    }
}

impl<W: Write> PaneBackground<W> {
    fn new(output: Option<W>) -> Self {
        Self {
            output,
            current: None,
        }
    }

    pub(super) fn sync(&mut self, canvas: Color) {
        let Some(out) = &mut self.output else { return };
        let next = match canvas {
            Color::Rgb(r, g, b) => Some((r, g, b)),
            _ => None,
        };
        if next == self.current {
            return;
        }
        // Emit at most once per transition, even during streaming. The
        // terminal's normal cell rendering remains usable if OSC fails.
        self.current = next;
        if let Some((r, g, b)) = next {
            let _ = write!(out, "\x1b]11;rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\");
        } else {
            let _ = out.write_all(RESET);
        }
        let _ = out.flush();
    }
}

impl<W: Write> Drop for PaneBackground<W> {
    fn drop(&mut self) {
        self.sync(Color::Reset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::theme::{Theme, ThemeName};

    #[test]
    fn only_changes_the_pane_on_theme_transitions() {
        let mut bytes = Vec::new();
        {
            let mut pane = PaneBackground::new(Some(&mut bytes));
            for name in ThemeName::ALL {
                let canvas = Theme::for_name(name).canvas();
                pane.sync(canvas);
                pane.sync(canvas);
            }
        }
        assert_eq!(
            bytes,
            concat!(
                "\x1b]11;rgb:10/12/14\x1b\\",
                "\x1b]11;rgb:fa/fb/f8\x1b\\",
                "\x1b]11;rgb:24/2b/38\x1b\\",
                "\x1b]11;rgb:fd/f6/e3\x1b\\",
                "\x1b]111\x1b\\",
            )
            .as_bytes()
        );
    }

    #[test]
    fn restores_the_pane_after_a_return_from_mono_even_on_early_exit() {
        fn interrupted(bytes: &mut Vec<u8>) -> Result<(), &'static str> {
            let mut pane = PaneBackground::new(Some(bytes));
            pane.sync(Color::Reset);
            pane.sync(Color::Rgb(0, 5, 255));
            pane.sync(Color::Reset);
            pane.sync(Color::Reset);
            pane.sync(Color::Rgb(4, 6, 8));
            Err("interrupted")
        }
        let mut bytes = Vec::new();
        assert!(interrupted(&mut bytes).is_err());
        assert_eq!(
            bytes,
            b"\x1b]11;rgb:00/05/ff\x1b\\\x1b]111\x1b\\\x1b]11;rgb:04/06/08\x1b\\\x1b]111\x1b\\"
        );
    }

    #[test]
    fn mono_and_other_hosts_leave_the_terminal_alone() {
        let mut bytes = Vec::new();
        {
            let mut mono = PaneBackground::new(Some(&mut bytes));
            mono.sync(Theme::for_name(ThemeName::Mono).canvas());
        }
        assert!(bytes.is_empty());
        let mut other = PaneBackground::<Vec<u8>>::new(None);
        other.sync(Theme::default().canvas());
        assert_eq!(other.current, None);
    }
}
