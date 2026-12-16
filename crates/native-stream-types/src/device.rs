use std::time::Instant;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDeviceInfo {
    pub name: String,
    pub serial: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug)]
pub struct NativePreviewFrame {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub received_at: Instant,
    pub pixels: Vec<u8>,
}
