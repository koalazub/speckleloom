use std::{mem::size_of, time::Instant};

pub mod mcap_contract;
pub mod pixel_profile;
pub mod recording_context;

pub use pixel_profile::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE,
    HotPixelDetectionProfile, HotPixelDetectionProfileError, HotPixelProfile, PixelMaskEncoding,
    PixelMaskProfile, PixelMaskProfileError, PixelMaskSupport,
};

pub const MAX_NATIVE_BATCH_EVENTS: usize = 200_000;
pub const MAX_NATIVE_PREVIEW_EDGE: u32 = 1280;
pub const MAX_NATIVE_RECORDING_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeEvent {
    pub t_us: u64,
    pub x: u16,
    pub y: u16,
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeTrigger {
    pub t_us: u64,
    pub id: u8,
    pub rising: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeDriverHealth {
    pub backlog_packets: u64,
    pub dropped_packets: Option<u64>,
    pub delivery_latency_ms: f64,
}

#[derive(Debug)]
pub struct NativeBatch {
    pub events: Vec<NativeEvent>,
    pub triggers: Vec<NativeTrigger>,
    pub sensor_clock_us: u64,
    pub received_at: Instant,
    pub health: Option<NativeDriverHealth>,
}

impl NativeBatch {
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(
                self.events
                    .capacity()
                    .saturating_mul(size_of::<NativeEvent>()),
            )
            .saturating_add(
                self.triggers
                    .capacity()
                    .saturating_mul(size_of::<NativeTrigger>()),
            )
    }
}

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

#[derive(Clone, Debug, Default)]
pub struct NativeRecordingConfiguration {
    pub attachments: Vec<(String, String, Vec<u8>)>,
    pub metadata: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRecordingReceipt {
    pub events_written: u64,
    pub triggers_written: u64,
    pub bytes_written: u64,
}
