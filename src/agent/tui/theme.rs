//! Colour + glyph palette for the TUI.
//!
//! Three bundled themes: `dark` (the default), `light` for bright terminals,
//! and `mono` which uses no colour at all (everything is text weight/dim).
//! `/theme` switches at runtime; `[ui] theme = "light"` picks the startup one.
//!
//! Keeping every colour in one place is what makes the UI look intentional:
//! widgets ask for "the accent" or "the error colour" instead of hard-coding
//! `Color::Cyan` in twenty places.

use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;

/// Named theme, as typed in `/theme` or config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeName {
    #[default]
    Dark,
    Light,
    Nord,
    Solarized,
    Mono,
}

impl ThemeName {
    /// Every theme, in `Ctrl+T` cycle order.
    pub const ALL: [ThemeName; 5] = [
        Self::Dark,
        Self::Light,
        Self::Nord,
        Self::Solarized,
        Self::Mono,
    ];

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" | "default" => Some(Self::Dark),
            "light" | "bright" => Some(Self::Light),
            "nord" | "arctic" => Some(Self::Nord),
            "solarized" | "solarised" | "solar" => Some(Self::Solarized),
            "mono" | "none" | "plain" => Some(Self::Mono),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Nord => "nord",
            Self::Solarized => "solarized",
            Self::Mono => "mono",
        }
    }

    /// Every name, for `/theme` completion and error hints.
    pub fn names() -> Vec<&'static str> {
        Self::ALL.iter().map(|t| t.as_str()).collect()
    }

    /// Next theme in the `Ctrl+T` / `/theme` cycle.
    pub fn cycle(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

/// Token classes the syntax highlighter can style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syn {
    Keyword,
    Type,
    Function,
    String,
    Comment,
    Number,
    Constant,
    Punct,
    /// JSON/TOML key, HTML tag, markdown emphasis — the "structural" colour.
    Tag,
}

/// Text glyphs, so a theme can fall back to plain ASCII on limited terminals.
#[derive(Debug, Clone, Copy)]
pub struct Glyphs {
    pub prompt: &'static str,
    pub ok: &'static str,
    pub err: &'static str,
    pub bullet: &'static str,
    pub vbar: &'static str,
    pub hbar: &'static str,
    pub ellipsis: &'static str,
    /// Closing row of a framed block (a fenced code block).
    pub block_end: &'static str,
    /// Tool card opened / folded (the card's own affordance).
    pub fold_open: &'static str,
    pub fold_closed: &'static str,
    /// Brand mark (welcome hero, session bar accent).
    pub diamond: &'static str,
    /// Status dot (permission mode, composer state).
    pub dot: &'static str,
    /// In-progress step marker (plan rail).
    pub play: &'static str,
    /// Not-started step marker (plan rail).
    pub open_circle: &'static str,
    /// Risk warning marker (approval prompt).
    pub warn_tri: &'static str,
    /// Left accent bar for user turns and blockquotes.
    pub user_bar: &'static str,
    /// Tree connector for the first output row of a tool call.
    pub tree_elbow: &'static str,
    /// Top-left corner for framed code blocks.
    pub rail_top: &'static str,
    /// Filled cell of a compact usage meter.
    pub meter_fill: &'static str,
    /// Empty cell of a compact usage meter.
    pub meter_empty: &'static str,
}

const UNICODE: Glyphs = Glyphs {
    prompt: "❯",
    ok: "✓",
    err: "✗",
    bullet: "•",
    vbar: "│",
    hbar: "─",
    ellipsis: "…",
    block_end: "╰",
    fold_open: "▾",
    fold_closed: "▸",
    diamond: "◆",
    dot: "●",
    play: "▶",
    open_circle: "○",
    warn_tri: "▲",
    user_bar: "▍",
    tree_elbow: "└",
    rail_top: "╭",
    meter_fill: "▰",
    meter_empty: "▱",
};

const ASCII: Glyphs = Glyphs {
    prompt: ">",
    ok: "+",
    err: "x",
    bullet: "-",
    vbar: "|",
    hbar: "-",
    ellipsis: "...",
    block_end: "+",
    fold_open: "v",
    fold_closed: ">",
    diamond: "*",
    dot: "o",
    play: ">",
    open_circle: "o",
    warn_tri: "^",
    user_bar: "|",
    tree_elbow: "\\",
    rail_top: "+",
    meter_fill: "#",
    meter_empty: "-",
};

const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

/// The full palette for one theme.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub name: ThemeName,
    pub glyphs: Glyphs,
    pub text: Color,
    pub dim: Color,
    pub faint: Color,
    pub accent: Color,
    pub accent_alt: Color,
    pub border: Color,
    pub border_active: Color,
    pub user: Color,
    pub tool: Color,
    pub ok: Color,
    pub err: Color,
    pub warn: Color,
    pub add: Color,
    pub del: Color,
    pub code: Color,
    pub code_bg: Color,
    pub heading: Color,
    pub link: Color,
    pub quote: Color,
    pub key: Color,
    /// Background of a highlighted row / selection.
    pub sel_bg: Color,
    pub sel_fg: Color,
    pub header_bg: Color,
    /// Elevated surface for cards (composer, sidebar, welcome card, status bar).
    pub panel_bg: Color,
    /// Dimmed scrim behind open modal overlays.
    pub backdrop_bg: Color,
    pub keyword: Color,
    pub ty: Color,
    pub func: Color,
    pub string: Color,
    pub comment: Color,
    pub number: Color,
    pub constant: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::for_name(ThemeName::Dark)
    }
}

impl Theme {
    pub fn for_name(name: ThemeName) -> Self {
        match name {
            ThemeName::Dark => Self::dark(),
            ThemeName::Light => Self::light(),
            ThemeName::Nord => Self::nord(),
            ThemeName::Solarized => Self::solarized(),
            ThemeName::Mono => Self::mono(),
        }
    }

    /// The default theme: a deep "ink" page with a teal accent.
    ///
    /// The old palette mixed a Tokyo-Night blue accent with a grey body
    /// text, which made the *chrome* (rules, borders, hints) as loud as the
    /// *content* (answers, diffs). This one keeps the chrome deliberately
    /// quiet — borders near the page colour, body text a soft blue-white —
    /// and spends its saturation on the few things that must be noticed:
    /// the brand, the live state, the selection, and the diff.
    fn dark() -> Self {
        Self {
            name: ThemeName::Dark,
            glyphs: UNICODE,
            text: Color::Rgb(0xe2, 0xe8, 0xf0),
            dim: Color::Rgb(0x94, 0xa3, 0xb8),
            faint: Color::Rgb(0x64, 0x74, 0x8b),
            accent: Color::Rgb(0x2d, 0xd4, 0xbf),
            accent_alt: Color::Rgb(0x81, 0x8c, 0xf8),
            border: Color::Rgb(0x28, 0x35, 0x48),
            border_active: Color::Rgb(0x38, 0xbd, 0xf8),
            user: Color::Rgb(0x2d, 0xd4, 0xbf),
            tool: Color::Rgb(0x7d, 0xd3, 0xfc),
            ok: Color::Rgb(0x4a, 0xde, 0x80),
            err: Color::Rgb(0xf8, 0x71, 0x71),
            warn: Color::Rgb(0xfb, 0xbf, 0x24),
            add: Color::Rgb(0x4a, 0xde, 0x80),
            del: Color::Rgb(0xf8, 0x71, 0x71),
            code: Color::Rgb(0x7d, 0xd3, 0xfc),
            code_bg: Color::Rgb(0x15, 0x1d, 0x28),
            heading: Color::Rgb(0xc4, 0xb5, 0xfd),
            link: Color::Rgb(0x38, 0xbd, 0xf8),
            quote: Color::Rgb(0x64, 0x74, 0x8b),
            key: Color::Rgb(0xfb, 0xbf, 0x24),
            sel_bg: Color::Rgb(0x19, 0x38, 0x44),
            sel_fg: Color::Rgb(0xf0, 0xfd, 0xfa),
            header_bg: Color::Rgb(0x18, 0x20, 0x2d),
            panel_bg: Color::Rgb(0x14, 0x1a, 0x24),
            backdrop_bg: Color::Rgb(0x0b, 0x0f, 0x17),
            keyword: Color::Rgb(0xc4, 0xb5, 0xfd),
            ty: Color::Rgb(0x93, 0xc5, 0xfd),
            func: Color::Rgb(0x7d, 0xd3, 0xfc),
            string: Color::Rgb(0x86, 0xef, 0xac),
            comment: Color::Rgb(0x64, 0x74, 0x8b),
            number: Color::Rgb(0xfc, 0xd3, 0x4d),
            constant: Color::Rgb(0xfc, 0xd3, 0x4d),
        }
    }

    /// The bright-terminal twin of the default theme: the same teal accent,
    /// darkened just enough to keep the same contrast on paper-white.
    fn light() -> Self {
        Self {
            name: ThemeName::Light,
            glyphs: UNICODE,
            text: Color::Rgb(0x1f, 0x27, 0x33),
            dim: Color::Rgb(0x52, 0x60, 0x75),
            faint: Color::Rgb(0x85, 0x93, 0xa8),
            accent: Color::Rgb(0x0d, 0x94, 0x88),
            accent_alt: Color::Rgb(0x63, 0x66, 0xf1),
            border: Color::Rgb(0xc9, 0xd2, 0xe0),
            border_active: Color::Rgb(0x0d, 0x94, 0x88),
            user: Color::Rgb(0x0d, 0x94, 0x88),
            tool: Color::Rgb(0x02, 0x84, 0xc7),
            ok: Color::Rgb(0x15, 0x80, 0x3d),
            err: Color::Rgb(0xdc, 0x26, 0x26),
            warn: Color::Rgb(0xb4, 0x53, 0x09),
            add: Color::Rgb(0x15, 0x80, 0x3d),
            del: Color::Rgb(0xdc, 0x26, 0x26),
            code: Color::Rgb(0x0e, 0x74, 0x90),
            code_bg: Color::Rgb(0xf1, 0xf5, 0xf9),
            heading: Color::Rgb(0x7c, 0x3a, 0xed),
            link: Color::Rgb(0x25, 0x63, 0xeb),
            quote: Color::Rgb(0x64, 0x74, 0x8b),
            key: Color::Rgb(0xb4, 0x53, 0x09),
            sel_bg: Color::Rgb(0xd6, 0xf5, 0xef),
            sel_fg: Color::Rgb(0x11, 0x3a, 0x35),
            header_bg: Color::Rgb(0xee, 0xf2, 0xf7),
            panel_bg: Color::Rgb(0xf4, 0xf7, 0xfb),
            backdrop_bg: Color::Rgb(0xe2, 0xe8, 0xf0),
            keyword: Color::Rgb(0x7c, 0x3a, 0xed),
            ty: Color::Rgb(0x25, 0x63, 0xeb),
            func: Color::Rgb(0x02, 0x84, 0xc7),
            string: Color::Rgb(0x15, 0x80, 0x3d),
            comment: Color::Rgb(0x94, 0xa3, 0xb8),
            number: Color::Rgb(0xb4, 0x53, 0x09),
            constant: Color::Rgb(0xb4, 0x53, 0x09),
        }
    }

    fn nord() -> Self {
        Self {
            name: ThemeName::Nord,
            glyphs: UNICODE,
            text: Color::Rgb(0xd8, 0xde, 0xe9),
            dim: Color::Rgb(0x7b, 0x85, 0x98),
            faint: Color::Rgb(0x61, 0x6e, 0x88),
            accent: Color::Rgb(0x88, 0xc0, 0xd0),
            accent_alt: Color::Rgb(0xb4, 0x8e, 0xad),
            border: Color::Rgb(0x43, 0x4c, 0x5e),
            border_active: Color::Rgb(0x81, 0xa1, 0xc1),
            user: Color::Rgb(0x88, 0xc0, 0xd0),
            tool: Color::Rgb(0x8f, 0xbc, 0xbb),
            ok: Color::Rgb(0xa3, 0xbe, 0x8c),
            err: Color::Rgb(0xbf, 0x61, 0x6a),
            warn: Color::Rgb(0xeb, 0xcb, 0x8b),
            add: Color::Rgb(0xa3, 0xbe, 0x8c),
            del: Color::Rgb(0xbf, 0x61, 0x6a),
            code: Color::Rgb(0x8f, 0xbc, 0xbb),
            code_bg: Color::Rgb(0x2b, 0x30, 0x3b),
            heading: Color::Rgb(0xb4, 0x8e, 0xad),
            link: Color::Rgb(0x88, 0xc0, 0xd0),
            quote: Color::Rgb(0x7b, 0x85, 0x98),
            key: Color::Rgb(0xeb, 0xcb, 0x8b),
            sel_bg: Color::Rgb(0x3b, 0x42, 0x52),
            sel_fg: Color::Rgb(0xec, 0xef, 0xf4),
            header_bg: Color::Rgb(0x23, 0x28, 0x31),
            panel_bg: Color::Rgb(0x26, 0x2b, 0x36),
            backdrop_bg: Color::Rgb(0x1e, 0x22, 0x2a),
            keyword: Color::Rgb(0xb4, 0x8e, 0xad),
            ty: Color::Rgb(0x8f, 0xbc, 0xbb),
            func: Color::Rgb(0x88, 0xc0, 0xd0),
            string: Color::Rgb(0xa3, 0xbe, 0x8c),
            comment: Color::Rgb(0x61, 0x6e, 0x88),
            number: Color::Rgb(0xd0, 0x87, 0x70),
            constant: Color::Rgb(0xd0, 0x87, 0x70),
        }
    }

    fn solarized() -> Self {
        Self {
            name: ThemeName::Solarized,
            glyphs: UNICODE,
            text: Color::Rgb(0x58, 0x6e, 0x75),
            dim: Color::Rgb(0x65, 0x7b, 0x83),
            faint: Color::Rgb(0x93, 0xa1, 0xa1),
            accent: Color::Rgb(0x26, 0x8b, 0xd2),
            accent_alt: Color::Rgb(0x6c, 0x71, 0xc4),
            border: Color::Rgb(0xd3, 0xcb, 0xb7),
            border_active: Color::Rgb(0x26, 0x8b, 0xd2),
            user: Color::Rgb(0x26, 0x8b, 0xd2),
            tool: Color::Rgb(0x2a, 0xa1, 0x98),
            ok: Color::Rgb(0x85, 0x99, 0x00),
            err: Color::Rgb(0xdc, 0x32, 0x2f),
            warn: Color::Rgb(0xb5, 0x89, 0x00),
            add: Color::Rgb(0x85, 0x99, 0x00),
            del: Color::Rgb(0xdc, 0x32, 0x2f),
            code: Color::Rgb(0x2a, 0xa1, 0x98),
            code_bg: Color::Rgb(0xee, 0xe8, 0xd5),
            heading: Color::Rgb(0x6c, 0x71, 0xc4),
            link: Color::Rgb(0x26, 0x8b, 0xd2),
            quote: Color::Rgb(0x93, 0xa1, 0xa1),
            key: Color::Rgb(0xb5, 0x89, 0x00),
            sel_bg: Color::Rgb(0xe4, 0xdd, 0xc8),
            sel_fg: Color::Rgb(0x07, 0x36, 0x42),
            header_bg: Color::Rgb(0xee, 0xe8, 0xd5),
            panel_bg: Color::Rgb(0xf5, 0xef, 0xdc),
            backdrop_bg: Color::Rgb(0xe6, 0xdf, 0xcb),
            keyword: Color::Rgb(0x6c, 0x71, 0xc4),
            ty: Color::Rgb(0x26, 0x8b, 0xd2),
            func: Color::Rgb(0x26, 0x8b, 0xd2),
            string: Color::Rgb(0x85, 0x99, 0x00),
            comment: Color::Rgb(0x93, 0xa1, 0xa1),
            number: Color::Rgb(0xb5, 0x89, 0x00),
            constant: Color::Rgb(0xcb, 0x4b, 0x16),
        }
    }

    fn mono() -> Self {
        let c = Color::Reset;
        Self {
            name: ThemeName::Mono,
            glyphs: ASCII,
            text: c,
            dim: c,
            faint: c,
            accent: c,
            accent_alt: c,
            border: c,
            border_active: c,
            user: c,
            tool: c,
            ok: c,
            err: c,
            warn: c,
            add: c,
            del: c,
            code: c,
            code_bg: c,
            heading: c,
            link: c,
            quote: c,
            key: c,
            sel_bg: c,
            sel_fg: c,
            header_bg: c,
            panel_bg: c,
            backdrop_bg: c,
            keyword: c,
            ty: c,
            func: c,
            string: c,
            comment: c,
            number: c,
            constant: c,
        }
    }

    /// Main body text style.
    pub fn body(self) -> Style {
        Style::default().fg(self.text)
    }

    pub fn heading_style(self) -> Style {
        Style::default()
            .fg(self.heading)
            .add_modifier(Modifier::BOLD)
    }

    pub fn selection(self) -> Style {
        if self.name == ThemeName::Mono {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(self.sel_fg).bg(self.sel_bg)
        }
    }

    /// Highlighted key hints (`Enter` in the footer).
    pub fn key_style(self) -> Style {
        Style::default().fg(self.key)
    }

    pub fn syn(self, class: Syn) -> Style {
        let color = match class {
            Syn::Keyword => self.keyword,
            Syn::Type => self.ty,
            Syn::Function => self.func,
            Syn::String => self.string,
            Syn::Comment => self.comment,
            Syn::Number => self.number,
            Syn::Constant => self.constant,
            Syn::Punct => self.text,
            Syn::Tag => self.key,
        };
        if self.name == ThemeName::Mono {
            return match class {
                Syn::Comment => Style::default().add_modifier(Modifier::DIM),
                Syn::Keyword | Syn::Tag => Style::default().add_modifier(Modifier::BOLD),
                _ => Style::default(),
            };
        }
        match class {
            Syn::Comment => Style::default().fg(color).add_modifier(Modifier::ITALIC),
            Syn::Keyword | Syn::Tag => Style::default().fg(color).add_modifier(Modifier::BOLD),
            _ => Style::default().fg(color),
        }
    }

    /// Diff row style: `+` rows green, `-` rows red, hunk headers accent.
    pub fn diff_style(self, line: &str) -> Style {
        if line.starts_with("@@") {
            Style::default()
                .fg(self.accent)
                .add_modifier(Modifier::BOLD)
        } else if line.starts_with('+') {
            Style::default().fg(self.add)
        } else if line.starts_with('-') {
            Style::default().fg(self.del)
        } else {
            Style::default().fg(self.dim)
        }
    }

    /// Full-row diff style with a subtle semantic background tint in colour themes.
    pub fn diff_row_style(self, line: &str) -> Style {
        let base = self.diff_style(line);
        if self.name == ThemeName::Mono {
            return base;
        }
        if line.starts_with("@@") {
            base.bg(self.surface(self.accent, 10))
        } else if line.starts_with('+') {
            base.bg(self.surface(self.add, 14))
        } else if line.starts_with('-') {
            base.bg(self.surface(self.del, 14))
        } else {
            base
        }
    }

    /// Box-drawing border set matching the active glyph mode (rounded Unicode
    /// by default, plain `+ - |` ASCII under `mono` or `KAZI_ASCII=1`).
    pub fn border_set(self) -> border::Set {
        if self.glyphs.prompt == ">" {
            ASCII_BORDER
        } else {
            border::ROUNDED
        }
    }

    /// Spinner frame (`◐`-family; ASCII fallback for mono).
    pub fn spinner(self, tick: usize) -> &'static str {
        const BRAILLE: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const PLAIN: [&str; 4] = ["-", "\\", "|", "/"];
        if self.name == ThemeName::Mono {
            PLAIN[tick % PLAIN.len()]
        } else {
            BRAILLE[tick % BRAILLE.len()]
        }
    }

    /// Context-usage colour: green while comfortable, yellow near the budget,
    /// red when auto-compaction is about to fire.
    pub fn usage_color(self, used: u64, budget: u64) -> Color {
        if budget == 0 {
            return self.ok;
        }
        let pct = used.saturating_mul(100) / budget;
        if pct >= 85 {
            self.err
        } else if pct >= 60 {
            self.warn
        } else {
            self.ok
        }
    }

    /// A tint of `base` for a band that must read as *behind* the transcript:
    /// user turns, the welcome deck, the composer's "armed" state. Pulling the
    /// accent toward the page colour keeps a 10-row tint calm instead of
    /// shouting, and mono (where every colour is `Reset`) stays weight-only.
    pub fn surface(self, base: Color, amount: u16) -> Color {
        if self.name == ThemeName::Mono {
            return Color::Reset;
        }
        let page = match self.name {
            ThemeName::Light => (0xf1, 0xf5, 0xf9),
            ThemeName::Solarized => (0xef, 0xe8, 0xd5),
            _ => (0x10, 0x16, 0x20),
        };
        match base {
            Color::Rgb(r, g, b) => {
                let mix = |c: u8, p: u8| {
                    let c = c as u32;
                    let p = p as u32;
                    ((c * amount as u32 + p * (100 - amount as u32)) / 100) as u8
                };
                Color::Rgb(mix(r, page.0), mix(g, page.1), mix(b, page.2))
            }
            other => other,
        }
    }
}

/// Whether to use the conservative ASCII glyph set (`KAZI_ASCII=1`).
pub fn ascii_requested() -> bool {
    std::env::var_os("KAZI_ASCII").is_some()
}

/// Strip terminal control sequences from untrusted text (tool output, model
/// answers) so a stray ANSI colour can never corrupt the screen. Tabs become
/// four spaces; newlines survive.
pub(crate) fn sanitize_terminal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                // CSI: ESC [ ... final byte 0x40..=0x7e
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL or ESC \
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                // lone escape: drop it
                _ => {}
            }
        } else if c == '\t' {
            out.push_str("    ");
        } else if c == '\n' {
            out.push('\n');
        } else if c.is_control() {
            // other control bytes (CR, BEL, backspace, ...) are noise
        } else {
            out.push(c);
        }
    }
    out
}

/// Resolve a theme from a config string + env override.
pub fn theme_from_config(name: Option<&str>) -> Theme {
    let mut theme = name
        .and_then(ThemeName::parse)
        .map(Theme::for_name)
        .unwrap_or_default();
    if ascii_requested() {
        theme.glyphs = ASCII;
    }
    theme
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_parse_and_cycle() {
        assert_eq!(ThemeName::parse("LIGHT"), Some(ThemeName::Light));
        assert_eq!(ThemeName::parse("plain"), Some(ThemeName::Mono));
        assert_eq!(ThemeName::parse("Nord"), Some(ThemeName::Nord));
        assert_eq!(ThemeName::parse("solarised"), Some(ThemeName::Solarized));
        assert_eq!(ThemeName::parse("neon"), None);
        assert_eq!(ThemeName::Dark.cycle(), ThemeName::Light);
        // every theme is reachable by cycling and parses back to itself
        let mut t = ThemeName::Dark;
        for _ in 0..ThemeName::ALL.len() {
            assert_eq!(ThemeName::parse(t.as_str()), Some(t));
            t = t.cycle();
        }
        assert_eq!(t, ThemeName::Dark);
        assert_eq!(ThemeName::Mono.cycle(), ThemeName::Dark);
        assert_eq!(ThemeName::names().len(), ThemeName::ALL.len());
    }

    #[test]
    fn mono_uses_ascii_and_has_no_colour() {
        let t = Theme::for_name(ThemeName::Mono);
        assert_eq!(t.glyphs.prompt, ">");
        assert_eq!(t.accent, Color::Reset);
        assert_eq!(
            t.syn(Syn::Comment),
            Style::default().add_modifier(Modifier::DIM)
        );
    }

    #[test]
    fn usage_colour_has_three_bands() {
        let t = Theme::default();
        assert_eq!(t.usage_color(0, 100), t.ok);
        assert_eq!(t.usage_color(65, 100), t.warn);
        assert_eq!(t.usage_color(90, 100), t.err);
    }

    #[test]
    fn diff_rows_are_classified() {
        let t = Theme::default();
        assert_eq!(t.diff_style("+new"), Style::default().fg(t.add));
        assert_eq!(t.diff_style("-old"), Style::default().fg(t.del));
        assert_eq!(t.diff_style(" ctx"), Style::default().fg(t.dim));
    }

    #[test]
    fn config_theme_resolution() {
        assert_eq!(theme_from_config(Some("light")).name, ThemeName::Light);
        assert_eq!(theme_from_config(Some("bogus")).name, ThemeName::Dark);
    }
}
