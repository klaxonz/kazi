//! Shared selection pages. The list always owns the cursor, while the detail
//! surface is read-only. Resizing never mutates the selected item.
use super::super::Theme;
use super::{band, bottom, inset, layout, row, rule, section, surface, Role};
use ratatui::layout::Rect;
use ratatui::Frame;

pub struct Collection {
    pub list: Rect,
    pub detail: Rect,
    pub footer: Rect,
    pub query: Rect,
    pub split: bool,
}

#[derive(Clone, Copy)]
pub struct ListSpec<'a> {
    pub title: &'a str,
    pub meta: &'a str,
    pub filter: bool,
    /// Desired compact preview height. Zero gives all rows to the list.
    pub preview: u16,
    pub footer: u16,
}

impl Collection {
    pub fn draw(f: &mut Frame, area: Rect, t: Theme, spec: ListSpec<'_>) -> Self {
        Self::with_list_width(f, area, t, spec, 0)
    }

    /// Give long identifiers the space left over after a readable detail
    /// column. The list never displaces the preview off the screen.
    pub fn with_list_width(
        f: &mut Frame,
        r: Rect,
        t: Theme,
        spec: ListSpec<'_>,
        requested: u16,
    ) -> Self {
        let tall = r.height >= 22;
        let title_h = if r.height < 7 { 1 } else { 2 };
        let footer_h = spec.footer.min(r.height.saturating_sub(title_h + 1));
        let footer = bottom(r, footer_h);
        section(f, row(r, 0), t, spec.title, spec.meta);
        // A collapsed legend gives its divider and both margins back to
        // the list, including the last clickable row of a short terminal.
        let sep = if footer_h == 0 {
            0
        } else if tall {
            3
        } else {
            u16::from(r.height >= 13)
        };
        if tall && footer_h > 0 {
            rule(f, row(r, r.height - footer_h - 2), t);
        }
        let body = band(
            r,
            title_h,
            r.height.saturating_sub(title_h + footer_h + sep),
        );
        let split = f.area().width >= layout::SPLIT
            && body.width >= 86
            && spec.preview > 0
            && body.height >= 5;
        let search = if spec.filter && body.height >= 3 {
            2
        } else {
            0
        };
        let (mut list, panel) = if split {
            let w = ((u32::from(body.width) * 48 / 100) as u16)
                .max(requested)
                .min(body.width - 39);
            (
                Rect { width: w, ..body },
                Rect::new(body.x + w + 3, body.y, body.width - w - 3, body.height),
            )
        } else {
            let h = spec.preview.min(body.height.saturating_sub(search + 4));
            let gap = u16::from(h > 0);
            (band(body, 0, body.height - h - gap), bottom(body, h))
        };
        let query = band(list, 0, u16::from(search > 0));
        list = band(list, search, list.height);
        let padding = if split {
            2
        } else {
            u16::from(panel.height >= 5)
        };
        let detail = inset(
            band(panel, padding, panel.height.saturating_sub(padding * 2)),
            2,
        );
        surface(f, panel, t, Role::Panel);
        Self {
            list,
            detail,
            footer,
            query,
            split,
        }
    }
}

/// A relaxed two-row rhythm is used only when the complete collection fits.
/// Scrolling collections get one row per item and the full viewport.
#[derive(Debug, Clone, Copy)]
pub struct Choices {
    pub area: Rect,
    pub step: u16,
    pub first: usize,
    pub shown: usize,
}

impl Choices {
    pub fn new(r: Rect, cursor: usize, count: usize, unfiltered: usize) -> Self {
        let step = if r.height >= 12 && unfiltered.max(count) <= usize::from(r.height / 2) {
            2
        } else {
            1
        };
        let (first, shown) = window(cursor, count, usize::from(r.height / step));
        let area = band(r, 0, (shown as u16).saturating_mul(step));
        Self {
            area,
            step,
            first,
            shown,
        }
    }

    pub fn row(self, index: usize) -> Rect {
        row(
            self.area,
            (index.saturating_sub(self.first) as u16).saturating_mul(self.step),
        )
    }
}

pub fn window(cursor: usize, len: usize, cap: usize) -> (usize, usize) {
    let shown = len.min(cap);
    let start = if shown == 0 {
        0
    } else {
        cursor
            .saturating_add(1)
            .saturating_sub(shown)
            .min(len - shown)
    };
    (start, shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hiding_actions_returns_the_divider_and_its_margins_to_long_lists() {
        use ratatui::{backend::TestBackend, Terminal};
        for (width, height, reclaimed) in [(60, 11, 1), (80, 20, 2), (120, 34, 4)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut layout = |footer| {
                let mut list = Rect::default();
                terminal
                    .draw(|f| {
                        list = Collection::draw(
                            f,
                            f.area(),
                            Theme::default(),
                            ListSpec {
                                title: "Models",
                                meta: "",
                                filter: true,
                                preview: if height < 13 { 0 } else { 5 },
                                footer,
                            },
                        )
                        .list;
                    })
                    .unwrap();
                Choices::new(list, 99, 100, 100)
            };
            let open = layout(1);
            let quiet = layout(0);
            assert_eq!(quiet.shown, open.shown + reclaimed);
            assert_eq!(quiet.row(99).y, open.row(99).y + reclaimed as u16);
            if width >= layout::SPLIT {
                assert_eq!(quiet.row(99).bottom(), height);
            }
        }
    }

    #[test]
    fn selecting_last_row_never_points_into_whitespace() {
        let r = Rect::new(5, 11, 43, 14);
        let short = Choices::new(r, 4, 5, 5);
        assert_eq!(short.row(4).y, 19);
        let filtered = Choices::new(r, 4, 5, 18);
        assert_eq!(filtered.row(4).y, 15);
        let long = Choices::new(r, 25, 26, 26);
        assert_eq!(long.row(25).y, r.bottom() - 1);
    }
}
