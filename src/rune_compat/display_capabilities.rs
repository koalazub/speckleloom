#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayCapabilities {
    pub max_fps: u16,
    pub native_width: u32,
    pub native_height: u32,
    pub visible_width: u32,
    pub visible_height: u32,
}

impl Default for DisplayCapabilities {
    fn default() -> Self {
        Self {
            max_fps: 60,
            native_width: 0,
            native_height: 0,
            visible_width: 0,
            visible_height: 0,
        }
    }
}

pub fn main_display() -> DisplayCapabilities {
    DisplayCapabilities::default()
}
