use std::time::Duration;

use native_stream_types::NativeEvent;
use rerun::RecordingStream;

use crate::DeviceGeometry;

pub const DEFAULT_VISUAL_SOFT_BUDGET_BYTES: u64 = 96 * 1024 * 1024;
pub const MAX_VISUAL_PIXELS: u64 = 1_000_000;
pub const MAX_EVENT_FRAMES: u64 = 32;
pub const MAX_SURFACE_FRAMES: u64 = 32;
pub const MAX_MAP_FRAMES: u64 = 24;
pub const MAX_VOXEL_FRAMES: u64 = 24;
pub const MIN_FRAME_CADENCE_US: u64 = 10_000;
pub const VOXEL_BINS: usize = 8;
pub const MAX_VOXEL_WIDTH: u32 = 160;
pub const MAX_VOXEL_HEIGHT: u32 = 90;
pub const MAX_VOXELS_PER_FRAME: usize = 24_000;
pub const MAX_MAP_WIDTH: u32 = 640;
pub const MAX_MAP_HEIGHT: u32 = 360;
pub const MAX_TRIGGER_WINDOWS: usize = 8;
pub const MAX_TRIGGER_POINTS: usize = 8192;
pub const MAX_TRIGGER_HISTORY_EVENTS: usize = 8192;
pub(super) const ESTIMATED_VOXEL_BYTES: u64 = 32;
pub(super) const ESTIMATED_POINT_BYTES: u64 = 24;
pub(super) const TRIGGER_MONTAGE_GAP_PIXELS: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualClock {
    RelativeSequence(&'static str),
    SensorMicros {
        sequence: &'static str,
        duration: &'static str,
    },
}

impl VisualClock {
    pub(super) fn set(
        self,
        rec: &RecordingStream,
        origin_us: u64,
        time_us: u64,
    ) -> Result<(), String> {
        match self {
            Self::RelativeSequence(name) => {
                let relative = time_us.checked_sub(origin_us).ok_or_else(|| {
                    "visualization timestamp precedes the analysis origin".to_string()
                })?;
                let sequence = i64::try_from(relative).map_err(|_| {
                    format!(
                        "visualization relative time {relative} µs exceeds the pinned Rerun sequence range"
                    )
                })?;
                rec.set_time_sequence(name, sequence);
            }
            Self::SensorMicros { sequence, duration } => {
                let time = i64::try_from(time_us).map_err(|_| {
                    format!(
                        "visualization sensor time {time_us} µs exceeds the pinned Rerun sequence range"
                    )
                })?;
                rec.set_time_sequence(sequence, time);
                rec.set_time(duration, Duration::from_micros(time_us));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualPlan {
    pub cadence_us: u64,
    pub frames_planned_max: u64,
    pub surface_tau_us: u64,
    pub voxel_bins: usize,
    pub voxel_cell_size: u32,
    pub voxel_width: u32,
    pub voxel_height: u32,
    pub map_cell_size: u32,
    pub map_width: u32,
    pub map_height: u32,
    pub trigger_half_us: u64,
    pub max_trigger_windows: usize,
    pub max_trigger_points: usize,
    pub soft_budget_bytes: u64,
}

impl VisualPlan {
    pub fn new(
        geometry: DeviceGeometry,
        duration_us: u64,
        soft_budget_bytes: u64,
    ) -> Result<Self, String> {
        if geometry.width == 0 || geometry.height == 0 {
            return Err("visualization geometry is empty".into());
        }
        let pixels = u64::from(geometry.width)
            .checked_mul(u64::from(geometry.height))
            .ok_or_else(|| "visualization geometry overflows uint64 pixels".to_string())?;
        if pixels > MAX_VISUAL_PIXELS {
            return Err(format!(
                "visualization geometry {}×{} has {pixels} pixels; bounded limit is {MAX_VISUAL_PIXELS}",
                geometry.width, geometry.height
            ));
        }
        if soft_budget_bytes == 0 {
            return Err("visualization soft budget must be positive bytes".into());
        }
        let intervals = MAX_EVENT_FRAMES.saturating_sub(1).max(1);
        let cadence_us = MIN_FRAME_CADENCE_US
            .max(duration_us.div_ceil(intervals))
            .max(1);
        let frames_planned_max = if duration_us == 0 {
            0
        } else {
            duration_us.div_ceil(cadence_us) + 1
        };
        let surface_tau_us = (cadence_us / 2).clamp(10_000, 100_000);
        let voxel_cell_size = geometry
            .width
            .div_ceil(MAX_VOXEL_WIDTH)
            .max(geometry.height.div_ceil(MAX_VOXEL_HEIGHT))
            .max(1);
        let voxel_width = geometry.width.div_ceil(voxel_cell_size);
        let voxel_height = geometry.height.div_ceil(voxel_cell_size);
        let map_cell_size = geometry
            .width
            .div_ceil(MAX_MAP_WIDTH)
            .max(geometry.height.div_ceil(MAX_MAP_HEIGHT))
            .max(1);
        let map_width = geometry.width.div_ceil(map_cell_size);
        let map_height = geometry.height.div_ceil(map_cell_size);
        Ok(Self {
            cadence_us,
            frames_planned_max,
            surface_tau_us,
            voxel_bins: VOXEL_BINS,
            voxel_cell_size,
            voxel_width,
            voxel_height,
            map_cell_size,
            map_width,
            map_height,
            trigger_half_us: cadence_us.clamp(10_000, 100_000),
            max_trigger_windows: MAX_TRIGGER_WINDOWS,
            max_trigger_points: MAX_TRIGGER_POINTS,
            soft_budget_bytes,
        })
    }

    pub fn voxel_cells(&self) -> usize {
        (self.voxel_width as usize).saturating_mul(self.voxel_height as usize)
    }

    pub fn map_cells(&self) -> usize {
        (self.map_width as usize).saturating_mul(self.map_height as usize)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VisualSummary {
    pub frames_logged: u64,
    pub empty_intervals_skipped: u64,
    pub surface_frames_logged: u64,
    pub combined_surface_frames_logged: u64,
    pub map_frames_logged: u64,
    pub voxel_frames_logged: u64,
    pub trigger_windows_logged: u64,
    pub trigger_windows_skipped: u64,
    pub trigger_points_logged: u64,
    pub trigger_history_truncated: u64,
    pub estimated_bytes: u64,
    pub cutoff: Option<String>,
}

pub fn retained_budget_bytes(pixels: usize) -> u64 {
    let voxel_cells = (MAX_VOXEL_WIDTH as usize).saturating_mul(MAX_VOXEL_HEIGHT as usize);
    let voxel_slots = voxel_cells.saturating_mul(VOXEL_BINS);
    let trigger_windows = MAX_TRIGGER_WINDOWS
        .saturating_mul(MAX_TRIGGER_POINTS)
        .saturating_mul(std::mem::size_of::<NativeEvent>());
    pixels
        .saturating_mul(std::mem::size_of::<u32>() * 2 + std::mem::size_of::<u64>() * 2)
        .saturating_add(pixels.saturating_mul(10))
        .saturating_add(voxel_slots.saturating_mul(std::mem::size_of::<u32>() * 2))
        .saturating_add(trigger_windows)
        .saturating_add(
            MAX_TRIGGER_HISTORY_EVENTS.saturating_mul(std::mem::size_of::<NativeEvent>()),
        ) as u64
}
