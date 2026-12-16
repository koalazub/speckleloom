use super::tokens::{MIN_SHELL_VIEWPORT_HEIGHT, MIN_SHELL_VIEWPORT_WIDTH};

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_layout_stacks_below_the_supported_rail_width() {
        assert!(!shell_layout(640.0, 480.0).rails);
        assert!(!shell_layout(739.0, 900.0).rails);
        assert!(shell_layout(740.0, 900.0).rails);
        assert!(shell_layout(1200.0, 600.0).rails);
    }
}
