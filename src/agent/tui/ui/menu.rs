//! Completion and search share the same geometry. The editor and the
//! conversation have their own hit maps; neither extends through the menu.
use super::super::Theme;
use super::{band, bottom, row, surface, Role};
use ratatui::layout::Rect;
use ratatui::Frame;

#[derive(Debug, Clone, Copy)]
pub struct Menu {
    pub history: Rect,
    pub panel: Rect,
    pub query: Rect,
    pub choices: Rect,
}

impl Menu {
    /// A filter owns a stable number of rows while typing. Inline completion
    /// takes just the rows it needs because its caret stays in the editor.
    pub fn new(available: Rect, inline: Option<usize>) -> Self {
        let filtered = inline.is_none();
        let space = available.height;
        let header = u16::from(space >= 3 || (filtered && space > 0));
        let air = u16::from(space >= 17);
        let capacity = if filtered {
            (space / 3).clamp(2, 6)
        } else {
            (space / 3).clamp(4, 12)
        };
        let height = inline.unwrap_or(usize::MAX).min(usize::from(capacity)) as u16;
        let n = height.min(space.saturating_sub(header + air));
        let panel = bottom(available, header + n + air);
        let query = band(panel, 0, header);
        let choices = band(panel, header + air, n);
        let above = space - panel.height;
        let history = band(available, 0, above.saturating_sub(u16::from(above >= 4)));
        Self {
            history,
            panel,
            query,
            choices,
        }
    }

    pub fn paint(self, f: &mut Frame, t: Theme) {
        surface(f, self.panel, t, Role::Panel);
        if !self.query.is_empty() {
            surface(f, row(self.query, 0), t, Role::Field);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_rows_never_overlap_history_or_editor() {
        for h in 0..80 {
            let r = Rect::new(17, 5, 92, h);
            for n in [None, Some(1), Some(42)] {
                let m = Menu::new(r, n);
                assert!(m.history.bottom() <= m.panel.y);
                assert!(m.query.bottom() <= m.choices.y);
                assert_eq!(m.choices.bottom(), r.bottom());
                assert_eq!(m.panel.bottom(), r.bottom());
                if h >= 8 {
                    assert!(m.choices.height > 0 && m.history.height > 0);
                }
            }
        }
    }
}
