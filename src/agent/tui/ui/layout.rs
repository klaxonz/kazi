//! Cell geometry shared by pages, sheets, lists and the composer.
//! Every returned rectangle is a subset of the input, including during resize.

use ratatui::layout::Rect;

pub const SPLIT: u16 = 100;
pub const REVIEW: u16 = 110;
pub const SIDEBAR: u16 = 116;
pub const COMPARISON: u16 = 140;

pub fn measure(r: Rect, max: u16) -> Rect {
    let width = max.min(r.width);
    Rect::new(r.x + (r.width - width) / 2, r.y, width, r.height)
}

pub fn inset(r: Rect, n: u16) -> Rect {
    let pad = n.min(r.width / 2);
    Rect::new(r.x + pad, r.y, r.width - 2 * pad, r.height)
}

pub fn band(r: Rect, offset: u16, height: u16) -> Rect {
    let offset = offset.min(r.height);
    Rect::new(r.x, r.y + offset, r.width, height.min(r.height - offset))
}

pub fn split(r: Rect, n: u16) -> (Rect, Rect) {
    (band(r, 0, n), band(r, n, r.height))
}

pub fn row(r: Rect, offset: u16) -> Rect {
    band(r, offset, 1)
}

pub fn bottom(r: Rect, n: u16) -> Rect {
    band(r, r.height.saturating_sub(n), n)
}

/// Align navigation, transcript and editor to the terminal edges. Keep the
/// same small inset on wide screens. Very narrow splits need every cell.
pub fn workspace(screen: Rect) -> Rect {
    inset(screen, if screen.width >= 44 { 2 } else { 0 })
}

/// A single row between history and the editor. Empty in a settled chat,
/// it holds only feedback or operations for the current focus.
pub fn footer_rows(screen: Rect) -> u16 {
    u16::from(screen.height >= 9 && screen.width >= 20)
}

/// Only the contents above the shared editor change on a new session.
pub struct Welcome {
    pub signature: Rect,
    pub recent: Rect,
}

impl Welcome {
    pub fn new(body: Rect, rows: u16) -> Self {
        let body = measure(body, 112);
        if body.width >= 90 && rows >= 30 && body.height >= 13 {
            let y = (body.height - 11) / 2;
            let width = body.width * 2 / 5;
            return Self {
                signature: Rect::new(body.x, body.y + y, width, 11),
                recent: Rect::new(body.x + width + 8, body.y + y, body.width - width - 8, 11),
            };
        }
        let body = measure(body, 78);
        let list = match rows {
            0..=23 => 3,
            24..=29 => 4,
            _ => 5,
        };
        // Keep the actions reachable first, then spend any remaining space
        // on the wordmark. Extra terminal height never pushes the list down.
        let available = body.height.saturating_sub(list + 2);
        let art = match available {
            10.. if rows >= 30 => 10,
            5.. => available.min(6),
            _ => 1,
        };
        let top = body.height.saturating_sub(list + art + 1) / 2;
        let gap = u16::from(body.height > list + art);
        Self {
            signature: band(body, top, art),
            recent: band(body, top + art + gap, list),
        }
    }
}

pub fn sidebar_width(columns: u16) -> u16 {
    (columns / 4).clamp(30, 36)
}

/// Allocate the rail from the page, leaving the entire remainder to the
/// conversation. Its right edge stays on the same grid as the header.
pub fn with_sidebar(page: Rect, columns: u16) -> (Rect, Rect) {
    let width = sidebar_width(columns).min(page.width);
    let rail = Rect::new(
        page.right() - width,
        page.y,
        width,
        page.height.saturating_sub(1),
    );
    let main = Rect {
        width: page.width.saturating_sub(width + 3),
        ..page
    };
    (main, rail)
}

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub nav: Rect,
    pub rule: Rect,
    pub body: Rect,
}

impl Header {
    pub fn new(screen: Rect, home: bool) -> Self {
        let show = screen.height >= 12 && screen.width >= 24;
        let roomy = screen.height > 24;
        let start = if !show {
            0
        } else if home || screen.height < 17 {
            1
        } else if roomy {
            3
        } else {
            2
        };
        Self {
            nav: band(screen, 0, u16::from(show)),
            rule: band(screen, 1, u16::from(show && roomy && !home)),
            body: band(screen, start, screen.height),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_honours_nonzero_origins_and_tiny_screens() {
        for w in [
            0, 1, 11, 12, 31, 32, 47, 48, 60, 79, 80, 120, 160, 210, 270, 512,
        ] {
            for h in [0, 1, 4, 12, 17, 20, 24, 25, 57] {
                let r = Rect::new(5, 9, w, h);
                for home in [true, false] {
                    let Header { nav, rule, body } = Header::new(r, home);
                    assert_eq!(nav.y, r.y);
                    for rect in [nav, rule, body] {
                        assert_eq!((rect.x, rect.right()), (r.x, r.right()));
                    }
                    assert!(nav.bottom() <= body.y);
                    assert!(rule.is_empty() || rule.bottom() <= body.y);
                    for part in [nav, rule, body, bottom(body, 7), inset(body, 9)] {
                        assert!(part.x >= r.x && part.right() <= r.right());
                        assert!(part.y >= r.y && part.bottom() <= r.bottom());
                    }
                }
            }
        }
    }
}
