#[path = "../ui_design/format.rs"]
pub mod format;
#[path = "../ui_design/layout.rs"]
pub mod layout;
#[path = "../rune_ui/tokens.rs"]
pub mod tokens;

pub use format::*;
pub use layout::*;

pub const MIN_WIDTH: f32 = 640.0;
pub const MIN_HEIGHT: f32 = 480.0;
pub const REPLAY_COMPACT_VIEWPORT_HEIGHT: f32 = 820.0;
pub const NEEDLE_PLOT_PAD_REM: f32 = 0.75;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraHardwareState {
    Unknown,
    Searching,
    Detected,
    Unsupported,
    NotFound,
    Failed,
}

impl CameraHardwareState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "○ Camera hardware not checked",
            Self::Searching => "◌ Checking for camera…",
            Self::Detected => "● Camera detected",
            Self::Unsupported => "○ Unsupported camera",
            Self::NotFound => "○ No camera detected",
            Self::Failed => "! Camera check failed",
        }
    }
}
