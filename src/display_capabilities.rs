use crate::native_termination::appkit_contract;
use std::sync::OnceLock;

pub const MAX_DISPLAY_FPS: u16 = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayCapabilities {
    pub max_fps: u16,
    pub native_width: u32,
    pub native_height: u32,
    pub visible_width: u32,
    pub visible_height: u32,
}

unsafe extern "C" {
    fn prophesee_appkit_main_display_max_fps() -> u32;
    fn prophesee_appkit_main_display_native_size(width: *mut u32, height: *mut u32) -> i32;
    fn prophesee_appkit_main_display_visible_points(width: *mut u32, height: *mut u32) -> i32;
}

pub fn main_display() -> DisplayCapabilities {
    static CAPABILITIES: OnceLock<DisplayCapabilities> = OnceLock::new();
    *CAPABILITIES.get_or_init(|| {
        let mut width = 0_u32;
        let mut height = 0_u32;
        let size_status =
            unsafe { prophesee_appkit_main_display_native_size(&mut width, &mut height) };
        let mut visible_width = 0_u32;
        let mut visible_height = 0_u32;
        let visible_status = unsafe {
            prophesee_appkit_main_display_visible_points(&mut visible_width, &mut visible_height)
        };
        let fps = unsafe { prophesee_appkit_main_display_max_fps() };
        let max_fps = u16::try_from(fps)
            .ok()
            .filter(|fps| *fps > 0)
            .unwrap_or(60)
            .min(MAX_DISPLAY_FPS);
        let (native_width, native_height) = if size_status == appkit_contract::DISPLAY_OK {
            (width, height)
        } else {
            (0, 0)
        };
        let (visible_width, visible_height) = if visible_status == appkit_contract::DISPLAY_OK {
            (visible_width, visible_height)
        } else {
            (0, 0)
        };
        DisplayCapabilities {
            max_fps,
            native_width,
            native_height,
            visible_width,
            visible_height,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::appkit_contract;
    use super::*;

    #[test]
    fn main_display_reports_bounded_capabilities() {
        let capabilities = main_display();
        eprintln!("DISPLAY_CAPABILITIES {capabilities:?}");
        assert!(capabilities.max_fps > 0);
        assert!(capabilities.max_fps <= MAX_DISPLAY_FPS);
    }

    #[test]
    fn display_status_matches_the_swift_bridge_contract() {
        assert_eq!(appkit_contract::DISPLAY_OK, 0);
    }
}
