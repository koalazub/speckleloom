pub const DEFAULT_WIDTH: f32 = 1100.0;
pub const DEFAULT_HEIGHT: f32 = 800.0;
pub const MIN_WIDTH: f32 = 640.0;
pub const MIN_HEIGHT: f32 = 480.0;
pub const MIN_SHELL_VIEWPORT_WIDTH: f32 = 740.0;
pub const MIN_SHELL_VIEWPORT_HEIGHT: f32 = 460.0;
pub const MIN_REM: f32 = 14.0;
pub const MAX_REM: f32 = 16.0;

pub fn rem_size_for_width(viewport_width: f32) -> f32 {
    (viewport_width / 75.0).clamp(MIN_REM, MAX_REM)
}

pub fn rem(units: f32, rem_size: f32) -> f32 {
    units * rem_size
}
