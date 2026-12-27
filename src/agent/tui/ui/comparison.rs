//! A two-column projection of the *same* source rows used by the unified
//! reader. Pair logical lines first, then their wrapped fragments. Neither
//! source order nor byte offsets change when the terminal crosses a breakpoint.

use super::super::Theme;
use super::{end, layout, row, surface, Role};
use ratatui::{layout::Rect, style::Style, Frame};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Old,
    New,
    Both,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pair {
    Full(usize),
    Split(Option<usize>, Option<usize>),
}

#[derive(Clone, Debug, Default)]
pub struct Projection {
    rows: Vec<Pair>,
    /// Index into the projected rows for each wrapped unified row.
    positions: Vec<usize>,
}

impl Projection {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn position(&self, source: usize) -> usize {
        self.positions.get(source).copied().unwrap_or(0)
    }

    pub fn anchor(&self, index: usize) -> Option<usize> {
        match *self.rows.get(index)? {
            Pair::Full(i) => Some(i),
            Pair::Split(a, b) => a.or(b),
        }
    }

    /// Input is (logical source line, kind) for each wrapped fragment.
    pub fn new(count: usize, at: impl Fn(usize) -> (usize, Side)) -> Self {
        let mut result = Self {
            rows: Vec::with_capacity(count),
            positions: vec![0; count],
        };
        let mut i = 0;
        let mut old = Vec::new();
        let mut new = Vec::new();
        while i < count {
            match at(i).1 {
                Side::Full => {
                    result.positions[i] = result.rows.len();
                    result.rows.push(Pair::Full(i));
                    i += 1;
                }
                Side::Both => {
                    result.positions[i] = result.rows.len();
                    result.rows.push(Pair::Split(Some(i), Some(i)));
                    i += 1;
                }
                Side::Old | Side::New => {
                    old.clear();
                    new.clear();
                    for (kind, group) in [(Side::Old, &mut old), (Side::New, &mut new)] {
                        while i < count && at(i).1 == kind {
                            let start = i;
                            let number = at(i).0;
                            i += 1;
                            while i < count && at(i).0 == number {
                                i += 1;
                            }
                            group.push(start..i);
                        }
                    }
                    for n in 0..old.len().max(new.len()) {
                        let a = old.get(n);
                        let b = new.get(n);
                        let height = a.map_or(0, |r| r.len()).max(b.map_or(0, |r| r.len()));
                        for k in 0..height {
                            let left = a.filter(|r| k < r.len()).map(|r| r.start + k);
                            let right = b.filter(|r| k < r.len()).map(|r| r.start + k);
                            for index in [left, right].into_iter().flatten() {
                                result.positions[index] = result.rows.len();
                            }
                            result.rows.push(Pair::Split(left, right));
                        }
                    }
                }
            }
        }
        result
    }

    pub fn paint(&self, area: Rect, top: usize, mut cell: impl FnMut(Rect, usize, Side)) {
        for (i, pair) in self
            .rows
            .iter()
            .skip(top)
            .take(area.height.into())
            .enumerate()
        {
            let r = row(area, i as u16);
            match *pair {
                Pair::Full(idx) => cell(r, idx, Side::Full),
                Pair::Split(a, b) => {
                    let (left, right) = halves(r);
                    if let Some(idx) = a {
                        cell(left, idx, Side::Old);
                    }
                    if let Some(idx) = b {
                        cell(right, idx, Side::New);
                    }
                }
            }
        }
    }
}

fn halves(r: Rect) -> (Rect, Rect) {
    let w = r.width.saturating_sub(1) / 2;
    (
        Rect { width: w, ..r },
        Rect::new(r.right() - w, r.y, w, r.height),
    )
}

pub fn enabled(terminal: Rect, r: Rect) -> bool {
    terminal.width >= layout::COMPARISON && r.width >= 76 && r.height >= 5
}

pub fn content_width(width: u16, dual: bool, gutter: usize) -> usize {
    let inner = if dual {
        width.saturating_sub(1) / 2
    } else {
        width
    };
    usize::from(inner).saturating_sub(gutter).max(1)
}

pub fn header(f: &mut Frame, r: Rect, t: Theme) {
    let (left, right) = halves(r);
    for (area, name, color) in [(left, "Before  ", t.del), (right, "After  ", t.add)] {
        surface(f, area, t, Role::Field);
        let label = Rect {
            x: area.x + 2,
            width: name.len() as u16,
            ..area
        };
        end(f, label, name, Style::default().fg(color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_align_before_wrapping_and_all_anchors_round_trip() {
        use Side::*;
        let source = [
            (0, Full),
            (1, Both),
            (2, Old),
            (2, Old),
            (3, Old),
            (4, New),
            (5, New),
            (5, New),
            (6, New),
            (7, Both),
        ];
        let p = Projection::new(source.len(), |i| source[i]);
        assert_eq!(p.positions, [0, 1, 2, 3, 4, 2, 4, 5, 6, 7]);
        assert_eq!(p.len(), 8);
        for n in 0..p.len() {
            assert_eq!(p.position(p.anchor(n).unwrap()), n);
        }
        let mut seen = [0; 10];
        p.paint(Rect::new(5, 3, 99, 8), 0, |r, i, side| {
            assert_eq!(r.y as usize, 3 + p.position(i));
            assert!(r.x >= 5 && r.right() <= 104);
            if side == Old {
                assert!(r.right() <= 54);
            }
            if side == New {
                assert!(r.x >= 55);
            }
            seen[i] += 1;
        });
        assert_eq!(seen, [1, 2, 1, 1, 1, 1, 1, 1, 1, 2]);
    }
}
