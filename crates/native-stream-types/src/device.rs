use std::time::Instant;

use crate::geometry::{
    FrameGeometry, FrameGeometryError, SensorGeometry, SensorGeometryError, UINT16_SENSOR_BOUNDS,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDeviceInfo {
    pub name: String,
    pub serial: String,
    pub width: u32,
    pub height: u32,
}

impl NativeDeviceInfo {
    pub fn sensor_geometry(&self) -> Result<SensorGeometry, SensorGeometryError> {
        SensorGeometry::new_bounded(self.width, self.height, UINT16_SENSOR_BOUNDS)
    }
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

impl NativePreviewFrame {
    pub fn frame_geometry(&self) -> Result<FrameGeometry, FrameGeometryError> {
        FrameGeometry::new(
            self.width,
            self.height,
            self.sensor_width,
            self.sensor_height,
        )
    }
}
