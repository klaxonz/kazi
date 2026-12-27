//! Adapter between the semantic cell grid and a Ratatui frame.
use crate::{
    kit::{Rect, Sheet},
    theme,
};
use ratatui::{
    buffer::Buffer,
    style::{Color, Style},
    widgets::Widget,
};

/// Resolve tokens once, at the boundary to the terminal. A screen smaller
/// than the requested grid is never cropped across a confirmation action.
pub struct Preview<'a> {
    pub sheet: &'a Sheet,
    pub theme: usize,
}
impl Widget for Preview<'_> {
    fn render(self, r: Rect, b: &mut Buffer) {
        let a = self.sheet.area();
        if r.width < a.width || r.height < a.height {
            return;
        }
        let px = r.x + (r.width - a.width) / 2;
        let py = r.y + (r.height - a.height) / 2;
        let palette = self.theme.min(theme::NAMES.len() - 1);
        let resolve = |c| match c {
            Color::Indexed(i) => theme::resolve(i, palette),
            c => c,
        };
        b.set_style(r, Style::new().bg(theme::resolve(0, palette)));
        for y in 0..a.height {
            for x in 0..a.width {
                let src = &self.sheet.grid[(x, y)];
                if src.fg == Color::Reset {
                    continue;
                }
                let dst = &mut b[(x + px, y + py)];
                dst.clone_from(src);
                dst.set_fg(resolve(src.fg)).set_bg(resolve(src.bg));
            }
        }
    }
}
