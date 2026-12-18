use crate::rune_ui::tokens::{MIN_SHELL_VIEWPORT_HEIGHT, MIN_SHELL_VIEWPORT_WIDTH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellLayout {
    pub rails: bool,
}

pub fn shell_layout(viewport_width: f32, viewport_height: f32) -> ShellLayout {
    ShellLayout {
        rails: viewport_width >= MIN_SHELL_VIEWPORT_WIDTH
            && viewport_height > MIN_SHELL_VIEWPORT_HEIGHT,
    }
}

pub fn is_wide(width: f32) -> bool {
    width >= MIN_SHELL_VIEWPORT_WIDTH
}
