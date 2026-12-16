use std::{path::PathBuf, time::Duration};

use crate::signals::SignalConfig;
use crate::visuals::DEFAULT_VISUAL_SOFT_BUDGET_BYTES;

pub(super) const DEFAULT_WINDOW_US: u64 = 10_000;
pub(super) const DEFAULT_XY_SLAB_US: u64 = 400_000;
pub(super) const MAX_ANALYSIS_PIXELS: usize = 1_000_000;
pub(super) const MAX_WINDOW_EVENTS: usize = 200_000;
pub(super) const MAX_PENDING_ANALYSIS_RECORDS: usize = 400_000;
pub(super) const MAX_PENDING_ANALYSIS_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_CELL_POINTS: usize = 4096;
pub(super) const MAX_XY_POINTS: usize = 4096;
pub(super) const MAX_SNAPSHOTS: u64 = 250_000;
pub const MAX_RRD_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_SPATIAL_SOFT_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_SPATIAL_FRAMES: u64 = 120;
pub(super) const MIN_SPATIAL_CADENCE_US: u64 = 250_000;
pub(super) const MAX_SPATIAL_POINTS_PER_RECORDING: u64 = 2_000_000;
pub(super) const SPATIAL_POINT_FANOUT: u64 = 8;
pub(super) const SPATIAL_ESTIMATED_POINT_BYTES: u64 = 96;
pub(super) const SPATIAL_WATERMARK_CHECK_FRAMES: u64 = 8;
pub(super) const SPATIAL_SCRATCH_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const RRD_FINALIZATION_RESERVE_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const NO_CELL_SLOT: u32 = u32::MAX;
pub(super) const RERUN_PIPELINE_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const ANALYSIS_FLUSH_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const TIMELINE: &str = "sensor_time_rel_us";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnalysisConfig {
    pub(super) window_us: u64,
    pub(super) xy_time_enabled: bool,
    pub(super) xy_slab_us: u64,
    pub(super) spatial_soft_budget_bytes: u64,
    pub(super) visual_soft_budget_bytes: u64,
    pub(super) signal: SignalConfig,
}

impl AnalysisConfig {
    pub const DEFAULT: Self = Self {
        window_us: DEFAULT_WINDOW_US,
        xy_time_enabled: true,
        xy_slab_us: DEFAULT_XY_SLAB_US,
        spatial_soft_budget_bytes: DEFAULT_SPATIAL_SOFT_BUDGET_BYTES,
        visual_soft_budget_bytes: DEFAULT_VISUAL_SOFT_BUDGET_BYTES,
        signal: SignalConfig::DEFAULT,
    };

    pub(crate) fn set_window_us(&mut self, value: u64) {
        self.window_us = value;
    }

    pub(crate) fn set_xy_slab_us(&mut self, value: u64) {
        self.xy_slab_us = value;
    }

    pub(crate) fn set_spatial_soft_budget_bytes(&mut self, value: u64) {
        self.spatial_soft_budget_bytes = value;
    }

    pub(crate) fn set_visual_soft_budget_bytes(&mut self, value: u64) {
        self.visual_soft_budget_bytes = value;
    }

    pub(crate) fn set_xy_time_enabled(&mut self, enabled: bool) {
        self.xy_time_enabled = enabled;
    }

    pub(crate) fn set_signal_window_us(&mut self, value: u64) {
        self.signal.window_us = value;
    }

    pub(crate) fn set_signal_bin_us(&mut self, value: u64) {
        self.signal.bin_us = value;
    }

    pub(crate) fn set_signal_grid(&mut self, columns: usize, rows: usize) {
        self.signal.columns = columns;
        self.signal.rows = rows;
    }
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnalysisSummary {
    pub(crate) recording_completion_status: &'static str,
    pub(crate) output: Option<PathBuf>,
    pub(crate) source_sha256: String,
    pub(crate) origin_sensor_us: Option<u64>,
    pub(crate) final_sensor_us: Option<u64>,
    pub(crate) event_count: u64,
    pub(crate) trigger_count: u64,
    pub(crate) logged_windows: u64,
    pub(crate) skipped_empty_windows: u64,
    pub(crate) partial_windows: u64,
    pub(crate) spatial_cadence_us: u64,
    pub(crate) spatial_frames_planned_max: u64,
    pub(crate) spatial_frames_logged: u64,
    pub(crate) spatial_frames_omitted: u64,
    pub(crate) spatial_temporal_windows_coalesced: u64,
    pub(crate) spatial_points_per_polarity_view: usize,
    pub(crate) spatial_points_logged: u64,
    pub(crate) spatial_cutoff: Option<String>,
    pub(crate) visual_frames_logged: u64,
    pub(crate) visual_empty_intervals_skipped: u64,
    pub(crate) visual_surface_frames_logged: u64,
    pub(crate) visual_map_frames_logged: u64,
    pub(crate) visual_voxel_frames_logged: u64,
    pub(crate) visual_trigger_windows_logged: u64,
    pub(crate) visual_trigger_windows_skipped: u64,
    pub(crate) visual_estimated_bytes: u64,
    pub(crate) visual_cutoff: Option<String>,
    pub(crate) xy_status: String,
    pub(crate) xy_raw_events: Option<u64>,
    pub(crate) xy_sampled_events: Option<usize>,
    pub(crate) output_bytes: u64,
    pub(crate) retained_budget_bytes: u64,
    pub(crate) first_sdk_log_ms: Option<u128>,
    pub(crate) warm_log_ms: Option<u128>,
}

pub(super) fn validate_config(config: &AnalysisConfig) -> Result<(), String> {
    config
        .signal
        .validate()
        .map_err(|error| format!("invalid signal configuration: {error}"))?;
    let maximum_soft_budget = MAX_RRD_BYTES - RRD_FINALIZATION_RESERVE_BYTES - RERUN_PIPELINE_BYTES;
    if config.spatial_soft_budget_bytes == 0
        || config.spatial_soft_budget_bytes > maximum_soft_budget
    {
        return Err(format!(
            "spatial soft budget must be between 1 and {maximum_soft_budget} bytes to preserve RRD finalization headroom"
        ));
    }
    if config.window_us == 0 || config.xy_slab_us == 0 {
        return Err("analysis window and XY-time slab must be positive microseconds".into());
    }
    if config.window_us > 60_000_000 || config.xy_slab_us > 60_000_000 {
        return Err("analysis window and XY-time slab must not exceed 60 seconds".into());
    }
    let maximum_visual_budget = MAX_RRD_BYTES
        .saturating_sub(RRD_FINALIZATION_RESERVE_BYTES)
        .saturating_sub(RERUN_PIPELINE_BYTES)
        .saturating_sub(config.spatial_soft_budget_bytes);
    if config.visual_soft_budget_bytes == 0
        || config.visual_soft_budget_bytes > maximum_visual_budget
    {
        return Err(format!(
            "visual soft budget must be between 1 and {maximum_visual_budget} bytes after the spatial budget and RRD finalization headroom"
        ));
    }
    Ok(())
}
