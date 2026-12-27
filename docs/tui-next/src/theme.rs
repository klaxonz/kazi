//! Indexed colours are transport IDs for the preview, never an ANSI palette.
pub use crate::tokens::*;
use ratatui::style::Color;

impl Role {
    pub fn token(self) -> Color {
        Color::Indexed(self as u8)
    }
}
