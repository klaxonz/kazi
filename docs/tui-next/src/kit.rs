//! Components use terminal cells. Every interactive region is recorded where it
//! is painted, so the HTML study and the terminal share the same targets.
pub use crate::theme::Role::{self, *};
use ratatui::buffer::Buffer;
pub use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

pub fn cols(s: &str) -> u16 {
    s.width() as u16
}
pub fn fit(s: &str, w: u16, ascii: bool) -> String {
    if cols(s) <= w {
        return s.into();
    }
    let mut out = String::new();
    if w == 0 {
        return out;
    }
    for c in s.chars() {
        if cols(&out) + cols(&c.to_string()) >= w {
            break;
        }
        out.push(c);
    }
    out.push(if ascii { '.' } else { '…' });
    out
}
pub fn fallback(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '│' | '▎' | '▏' | '▕' | '▌' | '▐' => '|',
            '─' | '━' | '−' | '–' => '-',
            '·' | '•' | '…' | '⋅' => '.',
            '❯' | '›' | '▸' | '→' | '▶' => '>',
            '←' | '‹' => '<',
            '↓' | '▾' => 'v',
            '↑' => '^',
            '↵' => '<',
            '✓' => '+',
            '×' | '✕' | '✗' => 'x',
            '○' => 'o',
            '●' | '◆' | '▪' | '★' => '*',
            '◉' => '@',
            '◈' => '#',
            '▲' | '!' => '!',
            '░' | '┄' => '-',
            '█' | '▰' => '#',
            '▱' => '-',
            '⌁' => '~',
            '└' | '┌' | '├' | '╰' | '╭' | '╮' | '╯' => '+',
            '⑂' => '#',
            '↳' => '\\',
            '⠋' | '⠙' => '*',
            '▚' => 'K',
            '◌' => 'o',
            '⎋' => '^',
            '↗' => '/',
            _ => c,
        })
        .collect()
}

pub type Action<'a> = (&'a str, &'a str, &'a str);
#[derive(Debug, Clone)]
pub struct Target {
    pub area: Rect,
    pub action: String,
}
pub struct Sheet {
    pub grid: Buffer,
    pub ascii: bool,
    pub hits: Vec<Target>,
    pub parts: Vec<Target>,
    pub keys: Vec<(String, String)>,
    pub legend: Option<crate::dock::Legend>,
}
impl Sheet {
    pub fn new(w: u16, h: u16, ascii: bool) -> Self {
        let area = Rect::new(0, 0, w, h);
        let mut s = Self {
            grid: Buffer::empty(area),
            ascii,
            hits: vec![],
            keys: vec![],
            legend: None,
            parts: vec![],
        };
        s.fill(area, Base);
        s
    }
    pub fn area(&self) -> Rect {
        self.grid.area
    }
    pub fn fill(&mut self, r: Rect, bg: Role) {
        assert!(self.area().intersection(r) == r, "outside surface {r:?}");
        self.grid
            .set_style(r, Style::new().bg(bg.token()).fg(Text.token()));
    }
    fn run(&mut self, x: u16, y: u16, fg: Role, value: &str, m: Modifier) -> u16 {
        let w = cols(value);
        assert!(
            x + w <= self.area().width && y < self.area().height,
            "overflow at {x},{y}: {value}"
        );
        for i in x..x + w {
            assert!(
                self.grid[(i, y)].symbol() == " ",
                "collision at {i},{y} in {:?}: {} under {value}",
                self.area(),
                self.grid[(i, y)].symbol()
            );
        }
        let style = Style::new().fg(fg.token()).add_modifier(m);
        if self.ascii && !value.is_ascii() {
            let v = fallback(value);
            assert_eq!(cols(&v), w, "ASCII width for {value}");
            self.grid.set_string(x, y, v, style)
        } else {
            self.grid.set_string(x, y, value, style)
        }
        x + w
    }
    pub fn text(&mut self, x: u16, y: u16, c: Role, v: &str) -> u16 {
        self.run(x, y, c, v, Modifier::empty())
    }
    pub fn bold(&mut self, x: u16, y: u16, c: Role, v: &str) -> u16 {
        self.run(x, y, c, v, Modifier::BOLD)
    }
    pub fn mark(&mut self, x: u16, y: u16, c: Role, v: &str) -> u16 {
        self.run(x, y, c, v, Modifier::BOLD | Modifier::UNDERLINED)
    }
    /// Apply the search style to an existing run without inserting another
    /// copy of the match between two messages.
    pub fn highlight(&mut self, area: Rect) {
        self.grid.set_style(
            area,
            Style::new()
                .fg(Focus.token())
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        );
    }
    pub fn end(&mut self, r: Rect, y: u16, c: Role, v: &str) -> u16 {
        let x = r.right() - cols(v);
        self.text(x, y, c, v);
        x
    }
    pub fn rule(&mut self, r: Rect, y: u16) {
        self.text(r.x, y, Rule, &"─".repeat(r.width.into()));
    }
    pub fn rail(&mut self, r: Rect, c: Role) {
        for y in r.y..r.bottom() {
            self.text(r.x, y, c, "▎");
        }
    }
    pub fn hit(&mut self, r: Rect, action: &str) {
        if action.is_empty() {
            return;
        }
        assert!(
            self.area().intersection(r) == r && !r.is_empty(),
            "{r:?} {action}"
        );
        self.hits.push(Target {
            area: r,
            action: action.to_owned(),
        });
    }
    pub fn key(&mut self, key: &str, action: &str) {
        if !key.is_empty() && !action.is_empty() {
            self.keys.retain(|(k, _)| k != key);
            self.keys.push((key.to_owned(), action.to_owned()));
        }
    }
    /// One cursor model drives keyboard focus, row style and submission.
    pub fn cursor(&mut self, id: &str, states: &[&str]) -> usize {
        let i = states
            .iter()
            .position(|&state| state == id)
            .expect("missing cursor state");
        self.key("Up", states[(i + states.len() - 1) % states.len()]);
        self.key("Down", states[(i + 1) % states.len()]);
        i
    }
    pub fn part(&mut self, r: Rect, name: &str) {
        assert!(self.area().intersection(r) == r, "{name}: {r:?}");
        self.parts.push(Target {
            area: r,
            action: name.to_owned(),
        });
    }
    pub fn link(&mut self, x: u16, y: u16, c: Role, v: &str, a: &str) -> u16 {
        self.hit(Rect::new(x, y, cols(v), 1), a);
        self.bold(x, y, c, v)
    }
    pub fn tag(&mut self, x: u16, y: u16, c: Role, bg: Role, v: &str) -> u16 {
        let r = Rect::new(x, y, cols(v) + 2, 1);
        self.fill(r, bg);
        self.bold(x + 1, y, c, v);
        r.right()
    }
    pub fn bar(&mut self, x: u16, y: u16, w: u16, n: u16, total: u16, c: Role) {
        let on = if total == 0 {
            0
        } else {
            (u32::from(n.min(total)) * u32::from(w) / u32::from(total)) as u16
        };
        self.text(x, y, c, &"━".repeat(on.into()));
        self.text(x + on, y, Rule, &"─".repeat((w - on).into()));
    }
    /// Ordered by priority. Shortcuts stay live after the legend runs out of room.
    pub fn actions(&mut self, r: Rect, y: u16, items: &[Action]) {
        let mut x = r.x;
        let mut full = false;
        for &(key, label, action) in items {
            self.key(key, action);
            let len = cols(key) + 1 + cols(label);
            full |= x + len > r.right();
            if full {
                continue;
            }
            self.hit(Rect::new(x, y, len, 1), action);
            let primary = x == r.x && !matches!(key, "Esc" | "Ctrl+C" | "o");
            x = self.bold(x, y, if primary { Focus } else { Sub }, key) + 1;
            x = self.text(x, y, if primary { Text } else { Muted }, label)
                + if r.width >= 78 { 4 } else { 2 };
        }
        self.part(row(r, y), "KeyStrip");
    }
    pub fn option(&mut self, r: Rect, y: u16, selected: bool, item: Action) {
        let (title, meta, id) = item;
        let a = r.x + 3;
        if selected {
            self.fill(row(r, y), Selected);
            self.bold(r.x + 1, y, Focus, "›");
        }
        let limit = if meta.is_empty() {
            r.right() - 1
        } else {
            self.end(inset(r, 1), y, if selected { Focus } else { Muted }, meta) - 2
        };
        let title = fit(title, limit - a, self.ascii);
        if selected {
            self.bold(a, y, Text, &title);
        } else {
            self.text(a, y, Sub, &title);
        }
        self.hit(row(r, y), id);
    }
}
pub fn row(r: Rect, y: u16) -> Rect {
    Rect::new(r.x, y, r.width, 1)
}
pub fn band(r: Rect, y: u16, h: u16) -> Rect {
    Rect::new(r.x, y, r.width, h)
}
pub fn inset(r: Rect, n: u16) -> Rect {
    Rect::new(r.x + n, r.y, r.width - 2 * n, r.height)
}
pub fn measure(r: Rect, max: u16) -> Rect {
    let w = r.width.min(max);
    Rect::new(r.x + (r.width - w) / 2, r.y, w, r.height)
}
pub fn center(r: Rect, w: u16, h: u16) -> Rect {
    band(measure(r, w), r.y + (r.height - h) / 2, h)
}
