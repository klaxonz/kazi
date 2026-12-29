//! Colour + glyph palette for the TUI.
//!
//! Five themes, including `mono` for terminals without colour.
//! `/theme` switches at runtime; `[ui] theme = "light"` picks the startup one.
//!
//! Keeping every colour in one place is what makes the UI look intentional:
//! widgets ask for "the accent" or "the error colour" instead of hard-coding
//! `Color::Cyan` in twenty places.

use super::ui::tokens::{self, Role};
use ratatui::style::{Color, Modifier, Style};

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
    /// Every theme in picker order.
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
        tokens::NAMES[self as usize]
    }

    /// Every name, for `/theme` completion and error hints.
    pub fn names() -> Vec<&'static str> {
        Self::ALL.iter().map(|t| t.as_str()).collect()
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
    /// Opens a separate view for the selected item.
    pub open: &'static str,
    /// In-progress step marker (plan rail).
    pub play: &'static str,
    /// Not-started step marker (plan rail).
    pub open_circle: &'static str,
    /// Risk warning marker (approval prompt).
    pub warn_tri: &'static str,
    /// Left accent bar for user turns and blockquotes.
    pub user_bar: &'static str,
    /// Top-left corner for framed code blocks.
    pub rail_top: &'static str,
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
    open: "›",
    play: "▶",
    open_circle: "○",
    warn_tri: "▲",
    user_bar: "▎",
    rail_top: "╭",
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
    open: ">",
    play: ">",
    open_circle: "o",
    warn_tri: "^",
    user_bar: "|",
    rail_top: "+",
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
    /// Elevated surface for messages, sidebars and previews.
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
        use Role::*;
        let ink = |role: Role| {
            if name == ThemeName::Mono {
                Color::Reset
            } else {
                tokens::resolve(role as u8, name as usize)
            }
        };
        Self {
            name,
            glyphs: if name == ThemeName::Mono {
                ASCII
            } else {
                UNICODE
            },
            text: ink(Text),
            dim: ink(Sub),
            faint: ink(Muted),
            accent: ink(Focus),
            accent_alt: ink(Info),
            border: ink(Rule),
            border_active: ink(Focus),
            user: ink(Sub),
            tool: ink(Info),
            ok: ink(Good),
            err: ink(Bad),
            warn: ink(Warn),
            add: ink(Good),
            del: ink(Bad),
            code: ink(Warn),
            code_bg: ink(Panel),
            heading: ink(Focus),
            link: ink(Info),
            quote: ink(Muted),
            key: ink(Focus),
            sel_bg: ink(Selected),
            sel_fg: ink(Text),
            header_bg: ink(Field),
            panel_bg: ink(Panel),
            backdrop_bg: ink(Base),
            keyword: ink(Focus),
            ty: ink(Info),
            func: ink(Info),
            string: ink(Good),
            comment: ink(Muted),
            number: ink(Warn),
            constant: ink(Warn),
        }
    }

    pub fn color(self, role: Role) -> Color {
        if self.name == ThemeName::Mono {
            Color::Reset
        } else {
            tokens::resolve(role as u8, self.name as usize)
        }
    }

    pub fn ascii(self) -> bool {
        self.glyphs.prompt == ">"
    }

    pub fn glyph(self, normal: &'static str, ascii: &'static str) -> &'static str {
        if self.ascii() {
            ascii
        } else {
            normal
        }
    }

    /// Keep display punctuation separate from paths, pasted text and reports.
    pub fn separator(self) -> &'static str {
        self.glyph(" · ", " | ")
    }

    pub fn clip(self, text: &str, width: usize) -> String {
        super::ui::fit(text, width, self.glyphs.ellipsis)
    }

    /// Main body text style.
    pub fn body(self) -> Style {
        Style::default().fg(self.text)
    }

    /// Shared by inline emphasis and table headings in both answer views.
    pub fn markdown_header(self) -> Style {
        Style::default()
            .fg(self.color(Role::Info))
            .add_modifier(Modifier::BOLD)
    }

    pub fn markdown_marker(self) -> Style {
        Style::default()
            .fg(self.color(Role::Good))
            .add_modifier(Modifier::BOLD)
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
            return match line.as_bytes().first() {
                Some(b'+') => base.add_modifier(Modifier::BOLD),
                Some(b'-') => base.add_modifier(Modifier::DIM),
                _ => base,
            };
        }
        if line.starts_with("@@") {
            base.bg(self.sel_bg)
        } else if line.starts_with('+') {
            base.bg(self.color(Role::AddBg))
        } else if line.starts_with('-') {
            base.bg(self.color(Role::DelBg))
        } else {
            base
        }
    }

    /// Spinner frame (`◐`-family; ASCII fallback for mono).
    pub fn spinner(self, tick: usize) -> &'static str {
        const BRAILLE: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const PLAIN: [&str; 4] = ["-", "\\", "|", "/"];
        if self.glyphs.prompt == ">" {
            PLAIN[tick % PLAIN.len()]
        } else {
            BRAILLE[tick % BRAILLE.len()]
        }
    }

    /// As usage moves from 75% to 95% of the active trigger, blend
    /// the accent into the warning colour. Manual-only mode uses the budget.
    pub fn usage_color(self, used: u64, trigger: u64) -> Color {
        if trigger == 0 {
            return self.accent;
        }
        if used >= trigger {
            return self.err;
        }
        let ratio = u128::from(used) * 100 / u128::from(trigger);
        let weight = ratio.saturating_sub(75).min(20) as u16;
        Self::blend(self.accent, self.warn, weight * 5)
    }

    pub(super) fn blend(from: Color, to: Color, percent: u16) -> Color {
        let weight = percent.min(100);
        match (from, to) {
            (Color::Rgb(r, g, b), Color::Rgb(x, y, z)) => {
                let mix = |a: u8, b: u8| {
                    ((u16::from(a) * (100 - weight) + u16::from(b) * weight) / 100) as u8
                };
                Color::Rgb(mix(r, x), mix(g, y), mix(b, z))
            }
            _ if weight >= 50 => to,
            _ => from,
        }
    }

    pub fn canvas(self) -> Color {
        self.color(Role::Base)
    }

    pub fn surface(self, base: Color, amount: u16) -> Color {
        let Color::Rgb(red, green, blue) = self.canvas() else {
            return Color::Reset;
        };
        match base {
            Color::Rgb(r, g, b) => {
                let mix = |c: u8, p: u8| {
                    let c = c as u32;
                    let p = p as u32;
                    ((c * amount as u32 + p * (100 - amount as u32)) / 100) as u8
                };
                Color::Rgb(mix(r, red), mix(g, green), mix(b, blue))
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
    strip_controls(text, "    ")
}

pub(super) fn clipboard_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t' | '\r'))
    {
        strip_controls(text, "\t").into()
    } else {
        text.into()
    }
}

fn strip_controls(text: &str, tab: &str) -> String {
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
            out.push_str(tab);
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
    fn names_parse_and_round_trip() {
        assert_eq!(ThemeName::parse("LIGHT"), Some(ThemeName::Light));
        assert_eq!(ThemeName::parse("plain"), Some(ThemeName::Mono));
        assert_eq!(ThemeName::parse("Nord"), Some(ThemeName::Nord));
        assert_eq!(ThemeName::parse("solarised"), Some(ThemeName::Solarized));
        assert_eq!(ThemeName::parse("neon"), None);
        for t in ThemeName::ALL {
            assert_eq!(ThemeName::parse(t.as_str()), Some(t));
        }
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
    fn labels_and_results_stay_legible_on_their_surfaces() {
        fn luminance(color: Color) -> f64 {
            let Color::Rgb(r, g, b) = color else {
                panic!("expected RGB")
            };
            let linear = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        }
        for name in ThemeName::ALL.into_iter().filter(|n| *n != ThemeName::Mono) {
            let t = Theme::for_name(name);
            let check = |ink, paper| {
                let (a, b) = (luminance(ink), luminance(paper));
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(ratio >= 4.5, "{name:?} {ink:?} on {paper:?}: {ratio:.2}");
            };
            for bg in [t.canvas(), t.panel_bg, t.header_bg, t.code_bg] {
                for ink in [
                    t.text, t.dim, t.faint, t.key, t.heading, t.accent, t.ok, t.warn, t.err,
                    t.comment,
                ] {
                    check(ink, bg);
                }
            }
            check(t.sel_fg, t.sel_bg);
            check(t.text, t.panel_bg);
            check(t.color(Role::OnFocus), t.accent);
            check(t.warn, t.color(Role::WarnBg));
            check(t.err, t.color(Role::DelBg));
            check(t.add, t.color(Role::AddBg));
            check(t.del, t.color(Role::DelBg));
        }
    }

    #[test]
    fn usage_colour_tracks_the_active_threshold() {
        let t = Theme::default();
        assert_eq!(t.usage_color(0, 80), t.accent);
        assert_eq!(t.usage_color(60, 80), t.accent);
        assert_ne!(t.usage_color(68, 80), t.accent);
        assert_ne!(t.usage_color(68, 80), t.warn);
        assert_eq!(t.usage_color(76, 80), t.warn);
        assert_eq!(t.usage_color(80, 80), t.err);
        assert_eq!(t.usage_color(u64::MAX - 1, u64::MAX), t.warn);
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
