//! Kazi's terminal components. These draw into caller-owned rectangles.
//! They never read files, dispatch an action, or own application state.
mod actions;
mod choices;
mod collection;
pub mod comparison;
mod keys;
pub mod layout;
mod menu;
pub mod patch;
pub mod signature;
mod surfaces;
pub mod tokens;

pub use actions::{ActionRow, Targets};
pub use choices::{clip_middle, draw_field, list_row, name_column};
pub use collection::{window, Choices, Collection, ListSpec};
pub use keys::{draw_shortcuts, shortcut_event, shows_shortcut};
pub use layout::{band, bottom, inset, measure, row, Header};
pub use menu::Menu;
pub use surfaces::{end, fit, progress, rail, rule, section, sheet, surface, tag};
pub use tokens::Role;
