//! Layout and mouse hit testing share a single source of truth. A hidden
//! shortcut has no hit region. Keys continue to be dispatched by the caller.

use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use super::super::Theme;

pub struct Targets<A>(Vec<(Rect, A)>);

impl<A> Default for Targets<A> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<A> Targets<A> {
    pub fn add(&mut self, area: Rect, action: A) {
        if !area.is_empty() {
            self.0.push((area, action));
        }
    }

    pub fn find(&self, position: Position) -> Option<(Rect, &A)> {
        self.0
            .iter()
            .find_map(|(area, action)| area.contains(position).then_some((*area, action)))
    }

    pub fn at(&self, position: Position) -> Option<A>
    where
        A: Clone,
    {
        self.find(position).map(|(_, action)| action.clone())
    }

    #[cfg(test)]
    pub fn regions(&self) -> impl Iterator<Item = Rect> + '_ {
        self.0.iter().map(|(area, _)| *area)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

pub fn shortcut<'a>(theme: Theme, key: &'a str, label: &str) -> Line<'a> {
    let mut line = Line::from(Span::styled(
        key,
        theme.key_style().add_modifier(Modifier::BOLD),
    ));
    if !label.is_empty() {
        line.push_span(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.dim),
        ));
    }
    line
}

/// Pack complete controls from either edge in priority order. Gaps are inert.
pub struct ActionRow<'a, 'b, A> {
    pub frame: &'a mut Frame<'b>,
    pub area: Rect,
    theme: Theme,
    pub hits: &'a mut Targets<A>,
    gap: u16,
    started: [bool; 2],
}

impl<'a, 'b, A> ActionRow<'a, 'b, A> {
    pub fn new(
        frame: &'a mut Frame<'b>,
        area: Rect,
        theme: Theme,
        hits: &'a mut Targets<A>,
    ) -> Self {
        Self {
            frame,
            area,
            theme,
            hits,
            gap: if area.width >= 74 { 4 } else { 2 },
            started: [false; 2],
        }
    }

    pub fn gap(&mut self, cells: u16) {
        self.gap = cells;
    }

    pub fn room(&self, right: bool) -> usize {
        let edge = self.started[right as usize];
        let other = self.started[(!right) as usize];
        let gap = if edge { self.gap } else { 0 };
        usize::from(
            self.area
                .width
                .saturating_sub(gap)
                .saturating_sub(if other { 2 } else { 0 }),
        )
    }

    pub fn shortcut(&mut self, key: &str, label: &str, action: A, right: bool) {
        self.place(shortcut(self.theme, key, label), Some(action), right);
    }

    pub fn place(&mut self, line: Line<'_>, action: Option<A>, right: bool) {
        let width = line.width();
        if self.area.is_empty() || width == 0 || width > self.room(right) {
            return;
        }
        let width = width as u16;
        let started = &mut self.started[right as usize];
        let gap = if *started { self.gap } else { 0 };
        let x = if right {
            self.area.right() - width - gap
        } else {
            self.area.x + gap
        };
        let area = Rect::new(x, self.area.y, width, 1);
        self.frame.render_widget(line, area);
        if let Some(action) = action {
            self.hits.add(area, action);
        }
        *started = true;
        self.area.width -= width + gap;
        if !right {
            self.area.x += width + gap;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn unpainted_controls_and_gaps_are_not_clickable() {
        let mut terminal = Terminal::new(TestBackend::new(18, 2)).unwrap();
        let mut hits = Targets::default();
        terminal
            .draw(|frame| {
                let mut bar =
                    ActionRow::new(frame, Rect::new(2, 1, 15, 1), Theme::default(), &mut hits);
                bar.shortcut("F1", "帮助", 1, false);
                bar.shortcut("Esc", "Up", 2, true);
                bar.shortcut("x", "hidden", 3, false);
            })
            .unwrap();
        for x in 0..18 {
            assert_eq!(
                hits.at(Position::new(x, 1)),
                match x {
                    2..=8 => Some(1),
                    11..=16 => Some(2),
                    _ => None,
                }
            );
        }
    }
}
