mod centre;
mod commands;
mod keys;
mod layout;
mod model;
mod notifications;
mod palette;
mod rename;
mod style;
mod view;

pub use centre::*;
pub use commands::*;
pub use keys::{
    PaletteKey, on_key, open_palette_shortcut, palette_key, playback_shortcut_from_key,
};
pub use layout::*;
pub use model::*;
pub use notifications::*;
pub use palette::*;
pub use rename::*;
pub use style::Ui;
pub use view::view;

#[cfg(test)]
mod tests;
