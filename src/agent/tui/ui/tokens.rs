//! Shared, ordered colour roles for the terminal and the design reference.
use ratatui::style::Color;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Base,
    Panel,
    Field,
    Selected,
    Rule,
    Text,
    Sub,
    Muted,
    Focus,
    Info,
    Good,
    Warn,
    Bad,
    AddBg,
    DelBg,
    WarnBg,
    OnFocus,
    ArtLow,
    ArtMid,
    ArtHigh,
}
pub const ROLES: [&str; 20] = [
    "base", "panel", "field", "selected", "rule", "text", "sub", "muted", "focus", "info", "good",
    "warn", "bad", "addBg", "delBg", "warnBg", "onFocus", "artLow", "artMid", "artHigh",
];
pub const NAMES: [&str; 5] = ["dark", "light", "nord", "solarized", "mono"];
pub const THEMES: [[u32; ROLES.len()]; NAMES.len()] = [
    [
        0x101214, 0x181b1e, 0x23272b, 0x2a3426, 0x3c4248, 0xeff2f1, 0xc3cace, 0xa1acb5, 0xc0f876,
        0x9bc4ff, 0x73e5b0, 0xffce81, 0xff9995, 0x162e28, 0x371f26, 0x342916, 0x17200e, 0x324538,
        0x508669, 0x84ce91,
    ],
    [
        0xfafbf8, 0xf0f2ef, 0xe6eae5, 0xd9eac6, 0xbfc9c2, 0x151c1b, 0x37423d, 0x4c5a52, 0x31620e,
        0x225ba1, 0x056245, 0x794300, 0xa22934, 0xe0f4e6, 0xffe8e6, 0xffefcd, 0xffffff, 0xb3c6b7,
        0x72977e, 0x44794b,
    ],
    [
        0x242b38, 0x2c3443, 0x323d50, 0x324559, 0x505e72, 0xf2f6ff, 0xd2deec, 0xb4c4d4, 0x94e8fc,
        0xc7baff, 0xa8e6b0, 0xffdc9a, 0xffafae, 0x233e38, 0x432b3c, 0x403624, 0x142837, 0x405466,
        0x587e9f, 0x7bc2d6,
    ],
    [
        0xfdf6e3, 0xf4ecd6, 0xeee6cf, 0xe4dfc6, 0xc2bda8, 0x002b36, 0x284b54, 0x435755, 0x005d72,
        0x384da0, 0x0d5f43, 0x7b4200, 0x9e2735, 0xe3eed4, 0xfbe2cf, 0xf7e4b4, 0xffffff, 0xc6c7aa,
        0x80a692, 0x388881,
    ],
    [
        0x101010, 0x101010, 0x101010, 0x101010, 0xeeeeee, 0xeeeeee, 0xeeeeee, 0xeeeeee, 0xeeeeee,
        0xeeeeee, 0xeeeeee, 0xeeeeee, 0xeeeeee, 0x101010, 0x101010, 0x101010, 0x101010, 0xeeeeee,
        0xeeeeee, 0xeeeeee,
    ],
];
pub fn resolve(id: u8, theme: usize) -> Color {
    let v = THEMES[theme][id as usize];
    Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}
