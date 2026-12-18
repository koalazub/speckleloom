#[path = "../tools/appkit-bridge/rust/display_contract.rs"]
mod display_contract;

pub const MAX_DISPLAY_FPS: u16 = 240;
const DEFAULT_DISPLAY_FPS: u16 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayCapabilities {
    pub max_fps: u16,
    pub native_width: u32,
    pub native_height: u32,
    pub visible_width: u32,
    pub visible_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayUnavailable {
    Unavailable,
    NotMainThread,
    Unknown(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayProbe {
    Available { width: u32, height: u32 },
    Unavailable(DisplayUnavailable),
}

impl DisplayProbe {
    fn from_bridge(status: i32, width: u32, height: u32) -> Self {
        match status {
            display_contract::DISPLAY_OK => Self::Available { width, height },
            display_contract::DISPLAY_UNAVAILABLE => {
                Self::Unavailable(DisplayUnavailable::Unavailable)
            }
            display_contract::DISPLAY_NOT_MAIN_THREAD => {
                Self::Unavailable(DisplayUnavailable::NotMainThread)
            }
            other => Self::Unavailable(DisplayUnavailable::Unknown(other)),
        }
    }

    fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Available { width, height } => (width, height),
            Self::Unavailable(_) => (0, 0),
        }
    }
}

unsafe extern "C" {
    fn prophesee_appkit_main_display_max_fps() -> u32;
    fn prophesee_appkit_main_display_native_size(width: *mut u32, height: *mut u32) -> i32;
    fn prophesee_appkit_main_display_visible_points(width: *mut u32, height: *mut u32) -> i32;
}

fn bounded_display_fps(reported: u32) -> u16 {
    let fps = match u16::try_from(reported) {
        Ok(fps) if fps > 0 => fps,
        Ok(_) | Err(_) => DEFAULT_DISPLAY_FPS,
    };
    fps.min(MAX_DISPLAY_FPS)
}

fn assemble_display(
    reported_fps: u32,
    native: DisplayProbe,
    visible: DisplayProbe,
) -> DisplayCapabilities {
    let (native_width, native_height) = native.dimensions();
    let (visible_width, visible_height) = visible.dimensions();
    DisplayCapabilities {
        max_fps: bounded_display_fps(reported_fps),
        native_width,
        native_height,
        visible_width,
        visible_height,
    }
}

pub fn main_display() -> DisplayCapabilities {
    let mut width = 0_u32;
    let mut height = 0_u32;
    let size_status = unsafe { prophesee_appkit_main_display_native_size(&mut width, &mut height) };
    let mut visible_width = 0_u32;
    let mut visible_height = 0_u32;
    let visible_status = unsafe {
        prophesee_appkit_main_display_visible_points(&mut visible_width, &mut visible_height)
    };
    let reported_fps = unsafe { prophesee_appkit_main_display_max_fps() };
    assemble_display(
        reported_fps,
        DisplayProbe::from_bridge(size_status, width, height),
        DisplayProbe::from_bridge(visible_status, visible_width, visible_height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_display_reports_bounded_capabilities() {
        let capabilities = main_display();
        eprintln!("DISPLAY_CAPABILITIES {capabilities:?}");
        assert!(capabilities.max_fps > 0);
        assert!(capabilities.max_fps <= MAX_DISPLAY_FPS);
    }

    #[test]
    fn main_display_reports_the_bounded_fallback_on_a_worker_thread() {
        let capabilities = std::thread::spawn(main_display)
            .join()
            .expect("display capability test operation");
        assert_eq!(
            capabilities,
            DisplayCapabilities {
                max_fps: DEFAULT_DISPLAY_FPS,
                native_width: 0,
                native_height: 0,
                visible_width: 0,
                visible_height: 0,
            }
        );
    }

    #[test]
    fn pure_display_assembly_bounds_fps_and_preserves_unknown_probes() {
        let available = DisplayProbe::Available {
            width: 3_456,
            height: 2_234,
        };
        let assembled = assemble_display(480, available, available);
        assert_eq!(assembled.max_fps, MAX_DISPLAY_FPS);
        assert_eq!(
            (assembled.native_width, assembled.native_height),
            (3_456, 2_234)
        );
        assert_eq!(
            (assembled.visible_width, assembled.visible_height),
            (3_456, 2_234)
        );
        let fallback = assemble_display(
            0,
            DisplayProbe::Unavailable(DisplayUnavailable::Unavailable),
            available,
        );
        assert_eq!(fallback.max_fps, DEFAULT_DISPLAY_FPS);
        assert_eq!((fallback.native_width, fallback.native_height), (0, 0));
        assert_eq!(
            DisplayProbe::from_bridge(super::display_contract::DISPLAY_UNAVAILABLE, 10, 20),
            DisplayProbe::Unavailable(DisplayUnavailable::Unavailable)
        );
        assert_eq!(
            DisplayProbe::from_bridge(super::display_contract::DISPLAY_NOT_MAIN_THREAD, 10, 20),
            DisplayProbe::Unavailable(DisplayUnavailable::NotMainThread)
        );
        assert_eq!(
            DisplayProbe::from_bridge(9, 10, 20),
            DisplayProbe::Unavailable(DisplayUnavailable::Unknown(9))
        );
        assert_eq!(bounded_display_fps(120), 120);
    }
}
