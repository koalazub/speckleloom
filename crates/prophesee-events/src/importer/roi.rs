use std::{collections::BTreeMap, fs::File, path::Path, time::Duration};

use rerun::{
    Boxes2D, Color, Image, LineStrips2D, LineStrips3D, Points2D, Points3D, Radius, RecordingStream,
    Scalars, SeriesLines, TextLog, Transform3D, ViewCoordinates,
};

use super::super::observation_scan::{BatchSummary, ScanVisitor};
use super::super::{
    DeviceGeometry, NativeEvent, NativeTrigger, ScanContext, SensorRecord, file_identity,
    scan_mcap_visiting, verify_input_unchanged, verify_recording_completion_markers,
};
use super::{MAX_DISPLAYED_EVENTS_PER_POLARITY, SENSOR_MICROSECONDS, SENSOR_TIMELINE, times};
use crate::cancellation::Cancellation;
use native_stream_types::{RERUN_PROJECTION_MAX_PIXELS, SensorGeometry, SensorGeometryBounds};

const RERUN_PROJECTION_DEVICE_BOUNDS: SensorGeometryBounds =
    SensorGeometryBounds::new(u32::MAX, RERUN_PROJECTION_MAX_PIXELS);
const MAX_KYMOGRAPH_TIME_BINS: usize = 512;
const MIN_KYMOGRAPH_BIN_US: u64 = 250;
const MAX_KYMOGRAPH_BYTES: usize = 16 * 1024 * 1024;
const MAX_CURSOR_STEPS: u64 = 512;
const MAX_CUBE_TRANSFORM_STEPS: u64 = 2_000;
const MIN_CURSOR_STEP_US: u64 = 250;
const MAX_RASTER_PIXELS: usize = 64;
const MAX_RASTER_EVENTS: usize = (MAX_DISPLAYED_EVENTS_PER_POLARITY as usize) * 2;
const FLUSH_BATCH_EVENTS: usize = 2048;
const AUTO_ROI_MIN_SENSOR_DIM: u32 = 64;
const AUTO_ROI_DEFAULT_SIZE_PX: u16 = 32;
const STATIONARY_CUBE_MAX_SPAN_US: u64 = 1_500_000;
const SLIDING_CUBE_HALF_WINDOW_NS: i64 = 250_000_000;
const SLIDING_CUBE_RING_STEP_US: u64 = 50_000;
const WHOLE_RECORDING_BEAM_CONCENTRATION_PER_POLARITY: u64 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpatialRoi {
    pub x_min: u16,
    pub y_min: u16,
    pub x_max_exclusive: u16,
    pub y_max_exclusive: u16,
}

impl SpatialRoi {
    pub fn new(
        x_min: u16,
        y_min: u16,
        x_max_exclusive: u16,
        y_max_exclusive: u16,
    ) -> Result<Self, String> {
        if x_min >= x_max_exclusive || y_min >= y_max_exclusive {
            return Err(format!(
                "Spatial ROI requires x_min < x_max and y_min < y_max (got [{x_min}, {x_max_exclusive}) x [{y_min}, {y_max_exclusive}))."
            ));
        }
        Ok(Self {
            x_min,
            y_min,
            x_max_exclusive,
            y_max_exclusive,
        })
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let parts = raw.split(',').map(str::trim).collect::<Vec<_>>();
        let [x_min, y_min, x_max, y_max] = parts.as_slice() else {
            return Err(format!(
                "Spatial ROI must have four comma-separated pixel bounds x_min,y_min,x_max,y_max (got {raw:?})."
            ));
        };
        let parse_coord = |text: &str, label: &str| {
            text.parse::<u16>()
                .map_err(|error| format!("Invalid ROI {label} coordinate {text:?}: {error}"))
        };
        Self::new(
            parse_coord(x_min, "x_min")?,
            parse_coord(y_min, "y_min")?,
            parse_coord(x_max, "x_max")?,
            parse_coord(y_max, "y_max")?,
        )
    }

    pub fn format_compact(self) -> String {
        format!(
            "{},{},{},{}",
            self.x_min, self.y_min, self.x_max_exclusive, self.y_max_exclusive
        )
    }

    pub(crate) fn validate_against(self, geometry: DeviceGeometry) -> Result<(), String> {
        if u32::from(self.x_max_exclusive) > geometry.width
            || u32::from(self.y_max_exclusive) > geometry.height
        {
            return Err(format!(
                "Spatial ROI [{}, {}) x [{}, {}) exceeds recorded sensor geometry {}x{}.",
                self.x_min,
                self.x_max_exclusive,
                self.y_min,
                self.y_max_exclusive,
                geometry.width,
                geometry.height
            ));
        }
        Ok(())
    }

    pub fn width_px(self) -> u32 {
        u32::from(self.x_max_exclusive - self.x_min)
    }

    pub fn height_px(self) -> u32 {
        u32::from(self.y_max_exclusive - self.y_min)
    }

    pub fn area_px(self) -> u64 {
        u64::from(self.width_px()) * u64::from(self.height_px())
    }

    pub fn contains(self, x: u16, y: u16) -> bool {
        x >= self.x_min && x < self.x_max_exclusive && y >= self.y_min && y < self.y_max_exclusive
    }

    pub fn frame_2d(self) -> [[f32; 2]; 5] {
        let min_x = f32::from(self.x_min) - 0.5;
        let min_y = f32::from(self.y_min) - 0.5;
        let max_x = f32::from(self.x_max_exclusive) - 0.5;
        let max_y = f32::from(self.y_max_exclusive) - 0.5;
        [
            [min_x, min_y],
            [max_x, min_y],
            [max_x, max_y],
            [min_x, max_y],
            [min_x, min_y],
        ]
    }

    pub fn frame_3d(self, z: f32) -> [[f32; 3]; 5] {
        let min_x = f32::from(self.x_min) - 0.5;
        let min_y = f32::from(self.y_min) - 0.5;
        let max_x = f32::from(self.x_max_exclusive) - 0.5;
        let max_y = f32::from(self.y_max_exclusive) - 0.5;
        [
            [min_x, min_y, z],
            [max_x, min_y, z],
            [max_x, max_y, z],
            [min_x, max_y, z],
            [min_x, min_y, z],
        ]
    }

    pub fn corners_2d(self) -> [[f32; 2]; 4] {
        let min_x = f32::from(self.x_min) - 0.5;
        let min_y = f32::from(self.y_min) - 0.5;
        let max_x = f32::from(self.x_max_exclusive) - 0.5;
        let max_y = f32::from(self.y_max_exclusive) - 0.5;
        [
            [min_x, min_y],
            [max_x, min_y],
            [max_x, max_y],
            [min_x, max_y],
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriggerEdgeFilter {
    #[default]
    Any,
    Rising,
    Falling,
}

impl TriggerEdgeFilter {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "any" => Ok(Self::Any),
            "rising" => Ok(Self::Rising),
            "falling" => Ok(Self::Falling),
            _ => Err(format!(
                "Invalid trigger edge filter {raw:?}; expected any, rising or falling."
            )),
        }
    }

    pub fn matches(self, rising: bool) -> bool {
        match self {
            Self::Any => true,
            Self::Rising => rising,
            Self::Falling => !rising,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Rising => "rising",
            Self::Falling => "falling",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerWindowSpec {
    pub index: usize,
    pub edge: TriggerEdgeFilter,
    pub pre_us: u64,
    pub post_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedTriggerWindow {
    pub trigger: NativeTrigger,
    pub matching_triggers_total: usize,
    pub start_us: u64,
    pub end_us_exclusive: u128,
    pub anchor_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerInventory {
    pub origin_us: Option<u64>,
    pub geometry_px: Option<(u32, u32)>,
    pub triggers: Vec<NativeTrigger>,
    pub recording_completion_status: &'static str,
}

struct TriggerScanVisitor {
    origin_us: Option<u64>,
    triggers: Vec<NativeTrigger>,
}

impl ScanVisitor for TriggerScanVisitor {
    fn record(&mut self, record: SensorRecord, _context: ScanContext) -> Result<(), String> {
        match record {
            SensorRecord::Event(event) => {
                self.origin_us.get_or_insert(event.t_us);
            }
            SensorRecord::Trigger(trigger) => {
                self.origin_us.get_or_insert(trigger.t_us);
                self.triggers.push(trigger);
            }
        }
        Ok(())
    }

    fn skipped(&mut self, summary: &BatchSummary) -> Result<(), String> {
        self.origin_us = self.origin_us.or(summary.times.first_us);
        Ok(())
    }
}

pub fn list_triggers(input: &Path) -> Result<TriggerInventory, String> {
    verify_recording_completion_markers(input)?;
    let mut file =
        File::open(input).map_err(|error| format!("Cannot open original MCAP: {error}"))?;
    let identity = file_identity(
        &file
            .metadata()
            .map_err(|error| format!("Cannot inspect original MCAP: {error}"))?,
    );
    verify_input_unchanged(input, &file, &identity)?;
    let mut visitor = TriggerScanVisitor {
        origin_us: None,
        triggers: Vec::new(),
    };
    let scan = scan_mcap_visiting(
        &mut file,
        &mut visitor,
        "triggers",
        None,
        Cancellation::none(),
    )?;
    verify_input_unchanged(input, &file, &identity)?;
    Ok(TriggerInventory {
        origin_us: visitor.origin_us,
        geometry_px: scan
            .context
            .geometry
            .map(|geometry| (geometry.width, geometry.height)),
        triggers: visitor.triggers,
        recording_completion_status: scan.stats.recording_completion.status(),
    })
}

pub fn resolve_trigger_window(
    input: &Path,
    spec: TriggerWindowSpec,
) -> Result<ResolvedTriggerWindow, String> {
    if spec.pre_us == 0 && spec.post_us == 0 {
        return Err("Trigger window requires a positive pre or post duration.".into());
    }
    let inventory = list_triggers(input)?;
    let matching = inventory
        .triggers
        .into_iter()
        .filter(|edge| spec.edge.matches(edge.rising))
        .collect::<Vec<_>>();
    let matching_triggers_total = matching.len();
    let Some(&trigger) = matching.get(spec.index) else {
        return Err(format!(
            "Trigger index {} (edge={}) is out of range; source has {} matching recorded /triggers edges.",
            spec.index,
            spec.edge.label(),
            matching_triggers_total
        ));
    };
    let start_us = trigger.t_us.saturating_sub(spec.pre_us);
    let end_us_exclusive = u128::from(trigger.t_us)
        .checked_add(u128::from(spec.post_us))
        .ok_or_else(|| "Trigger window end exceeds sensor-time bounds.".to_owned())?
        .min(u128::from(u64::MAX) + 1);
    if end_us_exclusive <= u128::from(start_us) {
        return Err("Resolved trigger window is empty.".into());
    }
    Ok(ResolvedTriggerWindow {
        trigger,
        matching_triggers_total,
        start_us,
        end_us_exclusive,
        anchor_us: trigger.t_us,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CubeMode {
    StationaryFullInterval,
    SlidingWindow { half_window_ns: i64 },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ImpulseTiming {
    pub(super) start_us: u64,
    pub(super) end_us_exclusive: u128,
    pub(super) anchor_us: Option<u64>,
    pub(super) cube_mode: CubeMode,
    pub(super) z_units_per_ms: f32,
    pub(super) tick_step_us: u64,
    pub(super) raw_slice_trail_ns: i64,
    pub(super) cursor_step_us: u64,
    pub(super) rate_bin_us: u64,
    pub(super) kymograph_bin_us: u64,
    pub(super) kymograph_bins: usize,
}

impl ImpulseTiming {
    pub(super) fn new(
        primary: SpatialRoi,
        start_us: u64,
        end_us_exclusive: u128,
        anchor_us: Option<u64>,
        fallback_duration_us: u64,
    ) -> Self {
        let bounded = end_us_exclusive <= u128::from(u64::MAX);
        let bounded_span_us = if bounded {
            u64::try_from(end_us_exclusive.saturating_sub(u128::from(start_us))).unwrap_or(0)
        } else if fallback_duration_us > 0 {
            fallback_duration_us
        } else {
            5_000_000
        };
        let span_us = bounded_span_us.max(1_000);
        let resolved_anchor = anchor_us.or_else(|| (bounded || start_us > 0).then_some(start_us));
        let cube_mode = if bounded && span_us <= STATIONARY_CUBE_MAX_SPAN_US {
            CubeMode::StationaryFullInterval
        } else {
            CubeMode::SlidingWindow {
                half_window_ns: SLIDING_CUBE_HALF_WINDOW_NS,
            }
        };
        let extent_px = primary.width_px().max(primary.height_px()) as f32;
        let target_depth = (extent_px * 1.8).max(32.0);
        let reference_window_ms = match cube_mode {
            CubeMode::StationaryFullInterval => (span_us as f64 / 1_000.0).max(0.5) as f32,
            CubeMode::SlidingWindow { half_window_ns } => {
                (half_window_ns as f64 * 2.0 / 1_000_000.0) as f32
            }
        };
        let z_units_per_ms = target_depth / reference_window_ms;
        let tick_step_us = choose_step(
            span_us,
            24,
            &[
                500, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000, 100_000, 250_000, 500_000,
                1_000_000,
            ],
        );
        let raw_slice_trail_ns = if span_us <= 100_000 {
            1_000_000
        } else if span_us <= 500_000 {
            2_000_000
        } else if span_us <= 2_000_000 {
            5_000_000
        } else {
            10_000_000
        };
        let cursor_step_us = span_us.div_ceil(MAX_CURSOR_STEPS).max(MIN_CURSOR_STEP_US);
        let rate_bin_us = choose_step(
            span_us,
            600,
            &[500, 1_000, 2_000, 5_000, 10_000, 25_000, 50_000],
        );
        let kymograph_bin_us = span_us
            .div_ceil(MAX_KYMOGRAPH_TIME_BINS as u64)
            .max(MIN_KYMOGRAPH_BIN_US);
        let kymograph_bins = usize::try_from(span_us.div_ceil(kymograph_bin_us))
            .unwrap_or(MAX_KYMOGRAPH_TIME_BINS)
            .clamp(1, MAX_KYMOGRAPH_TIME_BINS);
        Self {
            start_us,
            end_us_exclusive,
            anchor_us: resolved_anchor,
            cube_mode,
            z_units_per_ms,
            tick_step_us,
            raw_slice_trail_ns,
            cursor_step_us,
            rate_bin_us,
            kymograph_bin_us,
            kymograph_bins,
        }
    }

    pub(super) fn ensure_anchor(&mut self, first_us: u64) -> u64 {
        *self.anchor_us.get_or_insert(first_us)
    }

    pub(super) fn effective_anchor(self) -> u64 {
        self.anchor_us.unwrap_or(self.start_us)
    }

    pub(super) fn delta_ms(self, time_us: u64) -> f32 {
        ((i128::from(time_us) - i128::from(self.effective_anchor())) as f64 / 1_000.0) as f32
    }

    pub(super) fn z_coord(self, time_us: u64) -> f32 {
        self.delta_ms(time_us) * self.z_units_per_ms
    }

    pub(super) fn raw_slice_label_ms(self) -> u64 {
        (self.raw_slice_trail_ns / 1_000_000) as u64
    }
}

fn choose_step(span_us: u64, max_steps: u64, candidates: &[u64]) -> u64 {
    for &step in candidates {
        if span_us.div_ceil(step) <= max_steps {
            return step;
        }
    }
    *candidates.last().unwrap_or(&50_000)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoiRole {
    Primary,
    Compare,
}

impl RoiRole {
    fn prefix(self) -> &'static str {
        match self {
            Self::Primary => "roi/primary",
            Self::Compare => "roi/compare",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Primary => "ROI",
            Self::Compare => "Compare ROI",
        }
    }

    fn box_color(self) -> Color {
        match self {
            Self::Primary => Color::from_rgb(255, 210, 60),
            Self::Compare => Color::from_rgb(230, 110, 255),
        }
    }
}

struct RoiKymograph {
    roi: SpatialRoi,
    bins: usize,
    bin_us: u64,
    x_on: Vec<u32>,
    x_off: Vec<u32>,
    y_on: Vec<u32>,
    y_off: Vec<u32>,
    origin_us: Option<u64>,
}

impl RoiKymograph {
    fn new(roi: SpatialRoi, timing: ImpulseTiming) -> Option<Self> {
        let width = roi.width_px() as usize;
        let height = roi.height_px() as usize;
        let mut bins = timing.kymograph_bins;
        let mut bin_us = timing.kymograph_bin_us;
        while bins > 1 {
            let bytes = bins
                .saturating_mul(width.saturating_add(height))
                .saturating_mul(2 * std::mem::size_of::<u32>());
            if bytes <= MAX_KYMOGRAPH_BYTES {
                break;
            }
            bins = bins.div_ceil(2);
            bin_us = bin_us.saturating_mul(2);
        }
        let bytes = bins
            .saturating_mul(width.saturating_add(height))
            .saturating_mul(2 * std::mem::size_of::<u32>());
        if bytes > MAX_KYMOGRAPH_BYTES {
            return None;
        }
        Some(Self {
            roi,
            bins,
            bin_us,
            x_on: vec![0; width.saturating_mul(bins)],
            x_off: vec![0; width.saturating_mul(bins)],
            y_on: vec![0; height.saturating_mul(bins)],
            y_off: vec![0; height.saturating_mul(bins)],
            origin_us: None,
        })
    }

    fn push(&mut self, event: NativeEvent, fallback_origin_us: u64) -> Result<(), String> {
        let origin = *self.origin_us.get_or_insert(fallback_origin_us);
        let col = usize::try_from(event.t_us.saturating_sub(origin) / self.bin_us)
            .unwrap_or(self.bins.saturating_sub(1))
            .min(self.bins.saturating_sub(1));
        let rx = usize::from(event.x - self.roi.x_min);
        let ry = usize::from(event.y - self.roi.y_min);
        let x_idx = rx
            .checked_mul(self.bins)
            .and_then(|row| row.checked_add(col))
            .ok_or_else(|| "ROI kymograph x index overflows time-bin storage.".to_owned())?;
        let y_idx = ry
            .checked_mul(self.bins)
            .and_then(|row| row.checked_add(col))
            .ok_or_else(|| "ROI kymograph y index overflows time-bin storage.".to_owned())?;
        if event.on {
            let x = self
                .x_on
                .get_mut(x_idx)
                .ok_or_else(|| "ROI kymograph x index exceeds time-bin storage.".to_owned())?;
            *x = x.saturating_add(1);
            let y = self
                .y_on
                .get_mut(y_idx)
                .ok_or_else(|| "ROI kymograph y index exceeds time-bin storage.".to_owned())?;
            *y = y.saturating_add(1);
        } else {
            let x = self
                .x_off
                .get_mut(x_idx)
                .ok_or_else(|| "ROI kymograph x index exceeds time-bin storage.".to_owned())?;
            *x = x.saturating_add(1);
            let y = self
                .y_off
                .get_mut(y_idx)
                .ok_or_else(|| "ROI kymograph y index exceeds time-bin storage.".to_owned())?;
            *y = y.saturating_add(1);
        }
        Ok(())
    }

    fn render_polarity_rgb(on: &[u32], off: &[u32]) -> Vec<u8> {
        let max_count = on
            .iter()
            .zip(off)
            .map(|(a, b)| (*a).max(*b))
            .max()
            .unwrap_or(0);
        let denom = (f64::from(max_count) + 1.0).ln();
        let mut rgb = Vec::with_capacity(on.len().saturating_mul(3));
        for (&on_count, &off_count) in on.iter().zip(off) {
            if on_count == 0 && off_count == 0 {
                rgb.extend_from_slice(&[14, 20, 30]);
                continue;
            }
            let on_norm = if denom > 0.0 {
                ((f64::from(on_count) + 1.0).ln() / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let off_norm = if denom > 0.0 {
                ((f64::from(off_count) + 1.0).ln() / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let r = (14.0 + 241.0 * on_norm).clamp(0.0, 255.0) as u8;
            let g = (20.0 + 145.0 * on_norm + 200.0 * off_norm).clamp(0.0, 255.0) as u8;
            let b = (30.0 + 200.0 * off_norm).clamp(0.0, 255.0) as u8;
            rgb.extend_from_slice(&[r, g, b]);
        }
        rgb
    }

    fn log(
        &self,
        rec: &RecordingStream,
        prefix: &str,
        origin_us: u64,
        triggers: &[NativeTrigger],
    ) -> Result<(), String> {
        let time_cols = match u32::try_from(self.bins) {
            Ok(time_cols) => time_cols,
            Err(error) => {
                return Err(format!("ROI kymograph time bins exceed u32: {error}"));
            }
        };
        let x_rgb = Self::render_polarity_rgb(&self.x_on, &self.x_off);
        let y_rgb = Self::render_polarity_rgb(&self.y_on, &self.y_off);
        rec.log_static(
            format!("{prefix}/kymograph/x_time/image"),
            &Image::from_rgb24(x_rgb, [time_cols, self.roi.width_px()]).with_draw_order(0.0),
        )
        .map_err(|error| format!("Cannot log ROI x-time kymograph: {error}"))?;
        rec.log_static(
            format!("{prefix}/kymograph/y_time/image"),
            &Image::from_rgb24(y_rgb, [time_cols, self.roi.height_px()]).with_draw_order(0.0),
        )
        .map_err(|error| format!("Cannot log ROI y-time kymograph: {error}"))?;
        if !triggers.is_empty() {
            let x_strips = triggers
                .iter()
                .map(|edge| {
                    let tx = (edge.t_us.saturating_sub(origin_us) as f64 / self.bin_us as f64)
                        .clamp(0.0, self.bins as f64) as f32;
                    [[tx, 0.0], [tx, self.roi.width_px() as f32]]
                })
                .collect::<Vec<_>>();
            let y_strips = triggers
                .iter()
                .map(|edge| {
                    let tx = (edge.t_us.saturating_sub(origin_us) as f64 / self.bin_us as f64)
                        .clamp(0.0, self.bins as f64) as f32;
                    [[tx, 0.0], [tx, self.roi.height_px() as f32]]
                })
                .collect::<Vec<_>>();
            rec.log_static(
                format!("{prefix}/kymograph/x_time/triggers"),
                &LineStrips2D::new(x_strips)
                    .with_colors([Color::from_rgb(255, 235, 120)])
                    .with_radii([Radius::new_ui_points(1.5)])
                    .with_draw_order(10.0),
            )
            .map_err(|error| format!("Cannot log ROI x-time kymograph triggers: {error}"))?;
            rec.log_static(
                format!("{prefix}/kymograph/y_time/triggers"),
                &LineStrips2D::new(y_strips)
                    .with_colors([Color::from_rgb(255, 235, 120)])
                    .with_radii([Radius::new_ui_points(1.5)])
                    .with_draw_order(10.0),
            )
            .map_err(|error| format!("Cannot log ROI y-time kymograph triggers: {error}"))?;
        }
        rec.log_static(
            format!("{prefix}/kymograph/status"),
            &TextLog::new(format!(
                "ROI kymographs · x=[{}, {}) ({} px) · y=[{}, {}) ({} px) · bin_us={} · time_bins={} · horizontal axis is time from {} us · ON orange, OFF cyan · descriptive only",
                self.roi.x_min,
                self.roi.x_max_exclusive,
                self.roi.width_px(),
                self.roi.y_min,
                self.roi.y_max_exclusive,
                self.roi.height_px(),
                self.bin_us,
                self.bins,
                origin_us
            )),
        )
        .map_err(|error| format!("Cannot log ROI kymograph status: {error}"))
    }
}

struct RoiRateAccumulator {
    prefix: &'static str,
    bin_us: u64,
    start_bound_us: u64,
    end_bound_us: u128,
    first_us: Option<u64>,
    last_us: Option<u64>,
    bin_start_us: Option<u64>,
    on: u64,
    off: u64,
}

impl RoiRateAccumulator {
    fn new(prefix: &'static str, timing: ImpulseTiming) -> Self {
        Self {
            prefix,
            bin_us: timing.rate_bin_us,
            start_bound_us: timing.start_us,
            end_bound_us: timing.end_us_exclusive,
            first_us: None,
            last_us: None,
            bin_start_us: None,
            on: 0,
            off: 0,
        }
    }

    fn receive(&mut self, rec: &RecordingStream, event: NativeEvent) -> Result<(), String> {
        let bin_start = event.t_us / self.bin_us * self.bin_us;
        if let Some(previous) = self.bin_start_us
            && bin_start != previous
        {
            let end_us = previous
                .checked_add(self.bin_us)
                .ok_or_else(|| "ROI rate bin exceeds sensor-time bounds.".to_owned())?;
            self.publish(rec, end_us - 1, true)?;
            self.on = 0;
            self.off = 0;
            if bin_start > end_us {
                self.bin_start_us = Some(end_us);
                self.publish(rec, end_us + self.bin_us - 1, true)?;
            }
        }
        self.bin_start_us = Some(bin_start);
        self.first_us.get_or_insert(event.t_us);
        self.last_us = Some(event.t_us);
        if event.on {
            self.on += 1;
        } else {
            self.off += 1;
        }
        Ok(())
    }

    fn publish(&self, rec: &RecordingStream, time_us: u64, closed: bool) -> Result<(), String> {
        let micros = match i64::try_from(time_us) {
            Ok(micros) => micros,
            Err(error) => {
                return Err(format!("ROI rate time exceeds integer timeline: {error}"));
            }
        };
        micros
            .checked_mul(1000)
            .ok_or_else(|| "ROI rate time exceeds duration timeline.".to_owned())?;
        rec.set_time_sequence(SENSOR_MICROSECONDS, micros);
        rec.set_time(SENSOR_TIMELINE, Duration::from_micros(time_us));
        let start_us = self.bin_start_us.unwrap_or(time_us);
        let complete = closed
            && self.first_us.is_some_and(|first| first <= start_us)
            && start_us >= self.start_bound_us
            && u128::from(start_us) + u128::from(self.bin_us) <= self.end_bound_us;
        let total = self.on + self.off;
        for (name, count) in [("total", total), ("on", self.on), ("off", self.off)] {
            let rate = if complete {
                Scalars::new([count as f64 * 1_000_000.0 / self.bin_us as f64])
            } else {
                Scalars::clear_fields()
            };
            rec.log(format!("{}/rates/{name}", self.prefix), &rate)
                .map_err(|error| format!("Cannot log ROI rate series: {error}"))?;
        }
        let balance = if total > 0 {
            Scalars::new([(self.on as f64 - self.off as f64) / total as f64])
        } else {
            Scalars::clear_fields()
        };
        rec.log(format!("{}/polarity_balance", self.prefix), &balance)
            .map_err(|error| format!("Cannot log ROI polarity balance: {error}"))?;
        Ok(())
    }

    fn finish(&self, rec: &RecordingStream) -> Result<(), String> {
        if let Some(last_us) = self.last_us {
            self.publish(rec, last_us, false)?;
        }
        Ok(())
    }
}

struct RoiChannel {
    role: RoiRole,
    roi: SpatialRoi,
    stride: u64,
    seen: u64,
    polarity_seen: [u64; 2],
    polarity_displayed: [u64; 2],
    polarity_buffered: [u64; 2],
    displayed: u64,
    buffered_events: Vec<NativeEvent>,
    raster_events: Vec<NativeEvent>,
    raster_truncated: bool,
    kymograph: Option<RoiKymograph>,
    rates: RoiRateAccumulator,
}

impl RoiChannel {
    fn new(role: RoiRole, roi: SpatialRoi, stride: u64, timing: ImpulseTiming) -> Self {
        Self {
            role,
            roi,
            stride,
            seen: 0,
            polarity_seen: [0; 2],
            polarity_displayed: [0; 2],
            polarity_buffered: [0; 2],
            displayed: 0,
            buffered_events: Vec::with_capacity(FLUSH_BATCH_EVENTS),
            raster_events: Vec::new(),
            raster_truncated: false,
            kymograph: RoiKymograph::new(roi, timing),
            rates: RoiRateAccumulator::new(role.prefix(), timing),
        }
    }

    fn configure(&self, rec: &RecordingStream) -> Result<(), String> {
        let prefix = self.role.prefix();
        rec.log_static(format!("{prefix}/cube"), &ViewCoordinates::RDF())
            .map_err(|error| format!("Cannot configure ROI 3D cube coordinates: {error}"))?;
        rec.log_static(
            format!("{prefix}/plane/roi_frame"),
            &LineStrips2D::new([self.roi.frame_2d()])
                .with_colors([self.role.box_color()])
                .with_radii([Radius::new_ui_points(1.5)])
                .with_draw_order(15.0),
        )
        .map_err(|error| format!("Cannot log ROI 2D frame: {error}"))?;
        rec.log_static(
            format!("{prefix}/cube/cursor_plane/frame"),
            &LineStrips3D::new([self.roi.frame_3d(0.0)])
                .with_colors([Color::from_rgb(245, 248, 255)])
                .with_radii([Radius::new_ui_points(2.0)]),
        )
        .map_err(|error| format!("Cannot log ROI 3D cursor plane: {error}"))?;
        for (name, color) in [
            ("total", self.role.box_color()),
            ("on", Color::from_rgb(255, 165, 0)),
            ("off", Color::from_rgb(0, 220, 230)),
        ] {
            let series_name = if self.role == RoiRole::Compare && name == "total" {
                "compare total"
            } else {
                name
            };
            rec.log_static(
                format!("{prefix}/rates/{name}"),
                &SeriesLines::new()
                    .with_colors([color])
                    .with_names([series_name]),
            )
            .map_err(|error| format!("Cannot configure ROI rate series: {error}"))?;
        }
        Ok(())
    }

    fn receive(
        &mut self,
        rec: &RecordingStream,
        event: NativeEvent,
        timing: ImpulseTiming,
        kymograph_origin_us: u64,
    ) -> Result<bool, String> {
        if !self.roi.contains(event.x, event.y) {
            return Ok(false);
        }
        self.rates.receive(rec, event)?;
        if let Some(kymograph) = &mut self.kymograph {
            kymograph.push(event, kymograph_origin_us)?;
        }
        let polarity = usize::from(event.on);
        let seen = self
            .polarity_seen
            .get_mut(polarity)
            .ok_or_else(|| "ROI event polarity counter is unavailable.".to_owned())?;
        let index = *seen;
        *seen += 1;
        self.seen += 1;
        if index.is_multiple_of(self.stride) {
            let displayed_count = self
                .polarity_displayed
                .get(polarity)
                .copied()
                .ok_or_else(|| "ROI event polarity counter is unavailable.".to_owned())?;
            let buffered_count = self
                .polarity_buffered
                .get(polarity)
                .copied()
                .ok_or_else(|| "ROI event polarity counter is unavailable.".to_owned())?;
            if displayed_count + buffered_count >= MAX_DISPLAYED_EVENTS_PER_POLARITY {
                return Err(format!(
                    "{} coverage exceeds the {MAX_DISPLAYED_EVENTS_PER_POLARITY}-event capacity per polarity at stride {}. Narrow the ROI, narrow the impulse interval, or increase the stride; the original MCAP is unchanged.",
                    self.role.label(),
                    self.stride
                ));
            }
            let buffered_slot = self
                .polarity_buffered
                .get_mut(polarity)
                .ok_or_else(|| "ROI event polarity counter is unavailable.".to_owned())?;
            *buffered_slot += 1;
            self.buffered_events.push(event);
            if self.raster_events.len() < MAX_RASTER_EVENTS {
                self.raster_events.push(event);
            } else {
                self.raster_truncated = true;
            }
            if self.buffered_events.len() >= FLUSH_BATCH_EVENTS {
                self.flush(rec, timing)?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn flush(&mut self, rec: &RecordingStream, timing: ImpulseTiming) -> Result<(), String> {
        if self.buffered_events.is_empty() {
            return Ok(());
        }
        let prefix = self.role.prefix();
        for on in [true, false] {
            let events = self
                .buffered_events
                .iter()
                .filter(|event| event.on == on)
                .collect::<Vec<_>>();
            if events.is_empty() {
                continue;
            }
            let color = if on {
                Color::from_rgb(255, 165, 0)
            } else {
                Color::from_rgb(0, 220, 230)
            };
            let suffix = if on { "on" } else { "off" };
            let count = events.len();
            let plane = Points2D::update_fields()
                .with_positions(
                    events
                        .iter()
                        .map(|event| [f32::from(event.x), f32::from(event.y)]),
                )
                .with_colors(std::iter::repeat_n(color, count))
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(2.5), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode ROI 2D slice events: {error}"))?;
            rec.send_columns(
                format!("{prefix}/plane/{suffix}"),
                times(events.iter().map(|event| event.t_us))?,
                plane,
            )
            .map_err(|error| format!("Cannot stream ROI 2D slice events: {error}"))?;
            let cube = Points3D::update_fields()
                .with_positions(events.iter().map(|event| {
                    [
                        f32::from(event.x),
                        f32::from(event.y),
                        timing.z_coord(event.t_us),
                    ]
                }))
                .with_colors(std::iter::repeat_n(color, count))
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(2.5), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode ROI 3D cube events: {error}"))?;
            rec.send_columns(
                format!("{prefix}/cube/events/{suffix}"),
                times(events.iter().map(|event| event.t_us))?,
                cube,
            )
            .map_err(|error| format!("Cannot stream ROI 3D cube events: {error}"))?;
            let displayed_slot = self
                .polarity_displayed
                .get_mut(usize::from(on))
                .ok_or_else(|| "ROI event polarity counter is unavailable.".to_owned())?;
            *displayed_slot += count as u64;
        }
        self.displayed += self.buffered_events.len() as u64;
        self.polarity_buffered = [0; 2];
        self.buffered_events.clear();
        Ok(())
    }

    fn finish(
        &mut self,
        rec: &RecordingStream,
        timing: ImpulseTiming,
        interval_start_us: u64,
        interval_end_us: u64,
        triggers: &[NativeTrigger],
        cursor_times: &[u64],
    ) -> Result<(), String> {
        self.flush(rec, timing)?;
        self.rates.finish(rec)?;
        let prefix = self.role.prefix();
        self.log_cube_axes_and_triggers(rec, timing, interval_start_us, interval_end_us, triggers)?;
        if let Some(kymograph) = &self.kymograph {
            kymograph.log(rec, prefix, interval_start_us, triggers)?;
        }
        let (track_count, row_pitch) =
            self.log_spike_raster(rec, timing, interval_start_us, interval_end_us, triggers)?;
        self.log_cursors(
            rec,
            timing,
            interval_start_us,
            interval_end_us,
            cursor_times,
            track_count,
            row_pitch,
        )?;
        Ok(())
    }

    fn log_cube_axes_and_triggers(
        &self,
        rec: &RecordingStream,
        timing: ImpulseTiming,
        interval_start_us: u64,
        interval_end_us: u64,
        triggers: &[NativeTrigger],
    ) -> Result<(), String> {
        let prefix = self.role.prefix();
        match timing.cube_mode {
            CubeMode::StationaryFullInterval => {
                let z_start = timing.z_coord(interval_start_us);
                let z_end = timing.z_coord(interval_end_us.max(interval_start_us + 1));
                let mut strips: Vec<Vec<[f32; 3]>> = Vec::new();
                let mut colors = Vec::new();
                for [cx, cy] in self.roi.corners_2d() {
                    strips.push(vec![[cx, cy, z_start], [cx, cy, z_end]]);
                    colors.push(Color::from_rgb(84, 96, 116));
                }
                strips.push(self.roi.frame_3d(z_start).to_vec());
                colors.push(self.role.box_color());
                strips.push(self.roi.frame_3d(z_end).to_vec());
                colors.push(self.role.box_color());
                let first_tick = interval_start_us
                    .saturating_add(timing.tick_step_us)
                    .div_ceil(timing.tick_step_us)
                    * timing.tick_step_us;
                let mut tick = first_tick;
                while tick < interval_end_us {
                    strips.push(self.roi.frame_3d(timing.z_coord(tick)).to_vec());
                    colors.push(Color::from_rgb(76, 88, 108));
                    let Some(next) = tick.checked_add(timing.tick_step_us) else {
                        break;
                    };
                    tick = next;
                }
                let anchor_us = timing.effective_anchor();
                if anchor_us >= interval_start_us && anchor_us <= interval_end_us {
                    strips.push(self.roi.frame_3d(timing.z_coord(anchor_us)).to_vec());
                    colors.push(Color::from_rgb(120, 235, 190));
                }
                rec.log_static(
                    format!("{prefix}/cube/axes_box"),
                    &LineStrips3D::new(strips)
                        .with_colors(colors)
                        .with_radii([Radius::new_ui_points(1.2)]),
                )
                .map_err(|error| format!("Cannot log ROI 3D axes prism: {error}"))?;
                if !triggers.is_empty() {
                    let trigger_strips = triggers
                        .iter()
                        .map(|edge| self.roi.frame_3d(timing.z_coord(edge.t_us)))
                        .collect::<Vec<_>>();
                    rec.log_static(
                        format!("{prefix}/cube/trigger_planes"),
                        &LineStrips3D::new(trigger_strips)
                            .with_colors([Color::from_rgb(255, 235, 120)])
                            .with_radii([Radius::new_ui_points(1.8)]),
                    )
                    .map_err(|error| format!("Cannot log ROI 3D trigger planes: {error}"))?;
                }
            }
            CubeMode::SlidingWindow { .. } => {
                let ring_times = build_cursor_times(
                    interval_start_us,
                    interval_end_us,
                    SLIDING_CUBE_RING_STEP_US,
                );
                if !ring_times.is_empty() {
                    let count = ring_times.len();
                    let ring_strips = ring_times
                        .iter()
                        .map(|&time_us| self.roi.frame_3d(timing.z_coord(time_us)))
                        .collect::<Vec<_>>();
                    let rings = LineStrips3D::update_fields()
                        .with_strips(ring_strips)
                        .with_colors(std::iter::repeat_n(Color::from_rgb(76, 88, 108), count))
                        .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.0), count))
                        .columns_of_unit_batches()
                        .map_err(|error| format!("Cannot encode ROI 3D time rings: {error}"))?;
                    rec.send_columns(
                        format!("{prefix}/cube/events/time_rings"),
                        times(ring_times)?,
                        rings,
                    )
                    .map_err(|error| format!("Cannot stream ROI 3D time rings: {error}"))?;
                }
                if !triggers.is_empty() {
                    let count = triggers.len();
                    let trigger_strips = triggers
                        .iter()
                        .map(|edge| self.roi.frame_3d(timing.z_coord(edge.t_us)))
                        .collect::<Vec<_>>();
                    let planes = LineStrips3D::update_fields()
                        .with_strips(trigger_strips)
                        .with_colors(std::iter::repeat_n(Color::from_rgb(255, 235, 120), count))
                        .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.8), count))
                        .columns_of_unit_batches()
                        .map_err(|error| format!("Cannot encode ROI 3D trigger planes: {error}"))?;
                    rec.send_columns(
                        format!("{prefix}/cube/events/trigger_planes"),
                        times(triggers.iter().map(|edge| edge.t_us))?,
                        planes,
                    )
                    .map_err(|error| format!("Cannot stream ROI 3D trigger planes: {error}"))?;
                }
            }
        }
        Ok(())
    }

    fn log_spike_raster(
        &self,
        rec: &RecordingStream,
        timing: ImpulseTiming,
        interval_start_us: u64,
        interval_end_us: u64,
        triggers: &[NativeTrigger],
    ) -> Result<(usize, f32), String> {
        let prefix = self.role.prefix();
        let mut counts = BTreeMap::<(u16, u16), u32>::new();
        for event in &self.raster_events {
            let entry = counts.entry((event.x, event.y)).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        let mut ranked = counts.into_iter().collect::<Vec<_>>();
        ranked.sort_by(|(coord_a, count_a), (coord_b, count_b)| {
            count_b
                .cmp(count_a)
                .then_with(|| coord_a.1.cmp(&coord_b.1))
                .then_with(|| coord_a.0.cmp(&coord_b.0))
        });
        let total_active_pixels = ranked.len();
        ranked.truncate(MAX_RASTER_PIXELS);
        ranked.sort_by_key(|&((x, y), _)| (y, x));
        let track_map = ranked
            .iter()
            .enumerate()
            .map(|(row, &(coord, _))| (coord, row))
            .collect::<BTreeMap<_, _>>();
        let track_count = ranked.len();
        let t_start_ms = timing.delta_ms(interval_start_us);
        let t_end_ms = timing.delta_ms(interval_end_us.max(interval_start_us + 1));
        let span_ms = (t_end_ms - t_start_ms).abs().max(1.0);
        let row_pitch = if track_count > 0 {
            (span_ms / (track_count as f32 * 2.5)).max(1.0)
        } else {
            1.0
        };
        if track_count > 0 {
            let guides = (0..track_count)
                .map(|row| {
                    let y = row as f32 * row_pitch;
                    [[t_start_ms, y], [t_end_ms, y]]
                })
                .collect::<Vec<_>>();
            rec.log_static(
                format!("{prefix}/raster/guides"),
                &LineStrips2D::new(guides)
                    .with_colors([Color::from_rgb(44, 52, 66)])
                    .with_radii([Radius::new_ui_points(0.75)])
                    .with_draw_order(1.0),
            )
            .map_err(|error| format!("Cannot log ROI spike raster guides: {error}"))?;
            let mut on_positions = Vec::new();
            let mut off_positions = Vec::new();
            for event in &self.raster_events {
                if let Some(&row) = track_map.get(&(event.x, event.y)) {
                    let point = [timing.delta_ms(event.t_us), row as f32 * row_pitch];
                    if event.on {
                        on_positions.push(point);
                    } else {
                        off_positions.push(point);
                    }
                }
            }
            if !on_positions.is_empty() {
                rec.log_static(
                    format!("{prefix}/raster/on"),
                    &Points2D::new(on_positions)
                        .with_colors([Color::from_rgb(255, 165, 0)])
                        .with_radii([Radius::new_ui_points(2.0)])
                        .with_draw_order(10.0),
                )
                .map_err(|error| format!("Cannot log ROI ON spike raster: {error}"))?;
            }
            if !off_positions.is_empty() {
                rec.log_static(
                    format!("{prefix}/raster/off"),
                    &Points2D::new(off_positions)
                        .with_colors([Color::from_rgb(0, 220, 230)])
                        .with_radii([Radius::new_ui_points(2.0)])
                        .with_draw_order(10.0),
                )
                .map_err(|error| format!("Cannot log ROI OFF spike raster: {error}"))?;
            }
            if !triggers.is_empty() {
                let bottom = -0.5 * row_pitch;
                let top = ((track_count as f32 - 0.5) * row_pitch).max(0.5 * row_pitch);
                let trigger_lines = triggers
                    .iter()
                    .map(|edge| {
                        let tx = timing.delta_ms(edge.t_us);
                        [[tx, bottom], [tx, top]]
                    })
                    .collect::<Vec<_>>();
                rec.log_static(
                    format!("{prefix}/raster/triggers"),
                    &LineStrips2D::new(trigger_lines)
                        .with_colors([Color::from_rgb(255, 235, 120)])
                        .with_radii([Radius::new_ui_points(1.5)])
                        .with_draw_order(5.0),
                )
                .map_err(|error| format!("Cannot log ROI raster triggers: {error}"))?;
            }
        }
        let track_summary = ranked
            .iter()
            .enumerate()
            .take(16)
            .map(|(row, ((x, y), count))| format!("r{row}=({x},{y}):{count}"))
            .collect::<Vec<_>>()
            .join(", ");
        rec.log_static(
            format!("{prefix}/raster/status"),
            &TextLog::new(format!(
                "{} spike raster · {} tracks shown of {} active pixels (max {MAX_RASTER_PIXELS}) · horizontal axis Δt ms relative to {} us · ON orange, OFF cyan · truncated={} · sample tracks: {track_summary}",
                self.role.label(),
                track_count,
                total_active_pixels,
                timing.effective_anchor(),
                self.raster_truncated
            )),
        )
        .map_err(|error| format!("Cannot log ROI raster status: {error}"))?;
        Ok((track_count, row_pitch))
    }

    #[allow(clippy::too_many_arguments)]
    fn log_cursors(
        &self,
        rec: &RecordingStream,
        timing: ImpulseTiming,
        interval_start_us: u64,
        interval_end_us: u64,
        cursor_times: &[u64],
        track_count: usize,
        row_pitch: f32,
    ) -> Result<(), String> {
        if cursor_times.is_empty() {
            return Ok(());
        }
        let prefix = self.role.prefix();
        let (transform_entity, sign, transform_times) = match timing.cube_mode {
            CubeMode::StationaryFullInterval => (
                format!("{prefix}/cube/cursor_plane"),
                1.0_f32,
                cursor_times.to_vec(),
            ),
            CubeMode::SlidingWindow { .. } => {
                let span_us = interval_end_us.saturating_sub(interval_start_us);
                let step_us = span_us
                    .div_ceil(MAX_CUBE_TRANSFORM_STEPS)
                    .max(MIN_CURSOR_STEP_US);
                (
                    format!("{prefix}/cube/events"),
                    -1.0_f32,
                    build_cursor_times(interval_start_us, interval_end_us, step_us),
                )
            }
        };
        let transforms = Transform3D::update_fields()
            .with_many_translation(
                transform_times
                    .iter()
                    .map(|&time_us| [0.0_f32, 0.0_f32, sign * timing.z_coord(time_us)]),
            )
            .columns_of_unit_batches()
            .map_err(|error| format!("Cannot encode ROI 3D cursor plane transforms: {error}"))?;
        rec.send_columns(
            transform_entity,
            times(transform_times.iter().copied())?,
            transforms,
        )
        .map_err(|error| format!("Cannot stream ROI 3D cursor plane transforms: {error}"))?;
        if let Some(kymograph) = &self.kymograph {
            let count = cursor_times.len();
            let x_strips = cursor_times
                .iter()
                .map(|&time_us| {
                    let tx = (time_us.saturating_sub(interval_start_us) as f64
                        / kymograph.bin_us as f64)
                        .clamp(0.0, kymograph.bins as f64) as f32;
                    [[tx, 0.0], [tx, self.roi.width_px() as f32]]
                })
                .collect::<Vec<_>>();
            rec.log_static(
                format!("{prefix}/kymograph/x_time/cursor"),
                &LineStrips2D::update_fields().with_draw_order(20.0),
            )
            .map_err(|error| {
                format!("Cannot configure ROI x-time kymograph cursor order: {error}")
            })?;
            let x_cursor = LineStrips2D::update_fields()
                .with_strips(x_strips)
                .with_colors(std::iter::repeat_n(Color::from_rgb(245, 248, 255), count))
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.5), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode ROI x-time kymograph cursor: {error}"))?;
            rec.send_columns(
                format!("{prefix}/kymograph/x_time/cursor"),
                times(cursor_times.iter().copied())?,
                x_cursor,
            )
            .map_err(|error| format!("Cannot stream ROI x-time kymograph cursor: {error}"))?;
            let y_strips = cursor_times
                .iter()
                .map(|&time_us| {
                    let tx = (time_us.saturating_sub(interval_start_us) as f64
                        / kymograph.bin_us as f64)
                        .clamp(0.0, kymograph.bins as f64) as f32;
                    [[tx, 0.0], [tx, self.roi.height_px() as f32]]
                })
                .collect::<Vec<_>>();
            rec.log_static(
                format!("{prefix}/kymograph/y_time/cursor"),
                &LineStrips2D::update_fields().with_draw_order(20.0),
            )
            .map_err(|error| {
                format!("Cannot configure ROI y-time kymograph cursor order: {error}")
            })?;
            let y_cursor = LineStrips2D::update_fields()
                .with_strips(y_strips)
                .with_colors(std::iter::repeat_n(Color::from_rgb(245, 248, 255), count))
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.5), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode ROI y-time kymograph cursor: {error}"))?;
            rec.send_columns(
                format!("{prefix}/kymograph/y_time/cursor"),
                times(cursor_times.iter().copied())?,
                y_cursor,
            )
            .map_err(|error| format!("Cannot stream ROI y-time kymograph cursor: {error}"))?;
        }
        if track_count > 0 {
            let count = cursor_times.len();
            let bottom = -0.5 * row_pitch;
            let top = ((track_count as f32 - 0.5) * row_pitch).max(0.5 * row_pitch);
            let raster_strips = cursor_times
                .iter()
                .map(|&time_us| {
                    let tx = timing.delta_ms(time_us);
                    [[tx, bottom], [tx, top]]
                })
                .collect::<Vec<_>>();
            rec.log_static(
                format!("{prefix}/raster/cursor"),
                &LineStrips2D::update_fields().with_draw_order(20.0),
            )
            .map_err(|error| format!("Cannot configure ROI raster cursor order: {error}"))?;
            let raster_cursor = LineStrips2D::update_fields()
                .with_strips(raster_strips)
                .with_colors(std::iter::repeat_n(Color::from_rgb(245, 248, 255), count))
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.5), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode ROI raster cursor: {error}"))?;
            rec.send_columns(
                format!("{prefix}/raster/cursor"),
                times(cursor_times.iter().copied())?,
                raster_cursor,
            )
            .map_err(|error| format!("Cannot stream ROI raster cursor: {error}"))?;
        }
        Ok(())
    }
}

pub(super) struct ContextMinimap {
    geometry: SensorGeometry,
    on: Vec<u32>,
    off: Vec<u32>,
}

impl ContextMinimap {
    fn new(geometry: DeviceGeometry) -> Option<Self> {
        let sensor = SensorGeometry::new_bounded(
            geometry.width,
            geometry.height,
            RERUN_PROJECTION_DEVICE_BOUNDS,
        )
        .ok()?;
        let pixels = sensor.pixel_count_usize().ok()?;
        Some(Self {
            geometry: sensor,
            on: vec![0; pixels],
            off: vec![0; pixels],
        })
    }

    fn push(&mut self, event: NativeEvent) -> Result<(), String> {
        if !self.geometry.contains(event.x, event.y) {
            return Ok(());
        }
        let idx = usize::from(event.y)
            .checked_mul(self.geometry.width() as usize)
            .and_then(|row| row.checked_add(usize::from(event.x)))
            .ok_or_else(|| "Context minimap coordinate overflows pixel storage.".to_owned())?;
        let counts = if event.on {
            &mut self.on
        } else {
            &mut self.off
        };
        let count = counts
            .get_mut(idx)
            .ok_or_else(|| "Context minimap coordinate exceeds pixel storage.".to_owned())?;
        *count = count.saturating_add(1);
        Ok(())
    }

    fn log(
        &self,
        rec: &RecordingStream,
        primary: SpatialRoi,
        compare: Option<SpatialRoi>,
    ) -> Result<(), String> {
        let rgb = RoiKymograph::render_polarity_rgb(&self.on, &self.off);
        rec.log_static(
            "roi/context/activity",
            &Image::from_rgb24(rgb, [self.geometry.width(), self.geometry.height()])
                .with_draw_order(0.0),
        )
        .map_err(|error| format!("Cannot log full-sensor ROI context minimap: {error}"))?;
        let mut mins = vec![[f32::from(primary.x_min), f32::from(primary.y_min)]];
        let mut sizes = vec![[primary.width_px() as f32, primary.height_px() as f32]];
        let mut colors = vec![RoiRole::Primary.box_color()];
        let mut labels = vec![format!(
            "ROI {}x{} @ ({},{})",
            primary.width_px(),
            primary.height_px(),
            primary.x_min,
            primary.y_min
        )];
        if let Some(compare) = compare {
            mins.push([f32::from(compare.x_min), f32::from(compare.y_min)]);
            sizes.push([compare.width_px() as f32, compare.height_px() as f32]);
            colors.push(RoiRole::Compare.box_color());
            labels.push(format!(
                "Compare {}x{} @ ({},{})",
                compare.width_px(),
                compare.height_px(),
                compare.x_min,
                compare.y_min
            ));
        }
        rec.log_static(
            "roi/context/boxes",
            &Boxes2D::from_mins_and_sizes(mins, sizes)
                .with_colors(colors)
                .with_labels(labels)
                .with_radii([Radius::new_ui_points(2.0)])
                .with_draw_order(20.0),
        )
        .map_err(|error| format!("Cannot log ROI context boxes: {error}"))
    }
}

pub(super) struct RoiImpulseWriter {
    pub(super) timing: ImpulseTiming,
    primary: RoiChannel,
    compare: Option<RoiChannel>,
    minimap: Option<ContextMinimap>,
    triggers: Vec<NativeTrigger>,
    first_in_interval_us: Option<u64>,
    last_in_interval_us: Option<u64>,
    configured: bool,
}

impl RoiImpulseWriter {
    pub(super) fn new(
        primary: SpatialRoi,
        compare: Option<SpatialRoi>,
        stride: u64,
        start_us: u64,
        end_us_exclusive: u128,
        anchor_us: Option<u64>,
        fallback_duration_us: u64,
    ) -> Self {
        let timing = ImpulseTiming::new(
            primary,
            start_us,
            end_us_exclusive,
            anchor_us,
            fallback_duration_us,
        );
        Self {
            timing,
            primary: RoiChannel::new(RoiRole::Primary, primary, stride, timing),
            compare: compare.map(|roi| RoiChannel::new(RoiRole::Compare, roi, stride, timing)),
            minimap: None,
            triggers: Vec::new(),
            first_in_interval_us: None,
            last_in_interval_us: None,
            configured: false,
        }
    }

    pub(super) fn ensure_geometry(
        &mut self,
        rec: &RecordingStream,
        geometry: DeviceGeometry,
    ) -> Result<(), String> {
        self.primary.roi.validate_against(geometry)?;
        if let Some(compare) = &self.compare {
            compare.roi.validate_against(geometry)?;
        }
        if !self.configured {
            self.configured = true;
            self.minimap = ContextMinimap::new(geometry);
            self.primary.configure(rec)?;
            if let Some(compare) = &self.compare {
                compare.configure(rec)?;
            }
        }
        Ok(())
    }

    pub(super) fn receive_event(
        &mut self,
        rec: &RecordingStream,
        event: NativeEvent,
    ) -> Result<bool, String> {
        self.timing.ensure_anchor(event.t_us);
        let interval_origin = self.effective_interval_start(event.t_us);
        self.first_in_interval_us.get_or_insert(event.t_us);
        self.last_in_interval_us = Some(
            self.last_in_interval_us
                .map_or(event.t_us, |prev| prev.max(event.t_us)),
        );
        if let Some(minimap) = &mut self.minimap {
            minimap.push(event)?;
        }
        let primary_kept = self
            .primary
            .receive(rec, event, self.timing, interval_origin)?;
        if let Some(compare) = &mut self.compare {
            compare.receive(rec, event, self.timing, interval_origin)?;
        }
        Ok(primary_kept)
    }

    pub(super) fn receive_trigger(&mut self, trigger: NativeTrigger) {
        self.timing.ensure_anchor(trigger.t_us);
        self.first_in_interval_us.get_or_insert(trigger.t_us);
        self.last_in_interval_us = Some(
            self.last_in_interval_us
                .map_or(trigger.t_us, |prev| prev.max(trigger.t_us)),
        );
        self.triggers.push(trigger);
    }

    pub(super) fn flush(&mut self, rec: &RecordingStream) -> Result<(), String> {
        self.primary.flush(rec, self.timing)?;
        if let Some(compare) = &mut self.compare {
            compare.flush(rec, self.timing)?;
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, rec: &RecordingStream) -> Result<bool, String> {
        let Some(first_us) = self.first_in_interval_us else {
            rec.log_static(
                "roi/status",
                &TextLog::new(format!(
                    "Single-impulse ROI {} ({}x{} px) · no events or triggers found in interval [{}, {}). Original MCAP unchanged.",
                    self.primary.roi.format_compact(),
                    self.primary.roi.width_px(),
                    self.primary.roi.height_px(),
                    self.timing.start_us,
                    self.timing.end_us_exclusive
                )),
            )
            .map_err(|error| format!("Cannot log empty ROI summary: {error}"))?;
            return Ok(false);
        };
        let interval_start_us = if self.timing.end_us_exclusive <= u128::from(u64::MAX) {
            self.timing.start_us
        } else {
            first_us
        };
        let interval_end_us = if self.timing.end_us_exclusive <= u128::from(u64::MAX) {
            u64::try_from(self.timing.end_us_exclusive.saturating_sub(1)).unwrap_or(first_us)
        } else {
            self.last_in_interval_us.unwrap_or(first_us)
        }
        .max(interval_start_us);
        let cursor_times = build_cursor_times(
            interval_start_us,
            interval_end_us,
            self.timing.cursor_step_us,
        );
        if let Some(minimap) = &self.minimap {
            minimap.log(
                rec,
                self.primary.roi,
                self.compare.as_ref().map(|channel| channel.roi),
            )?;
        }
        self.primary.finish(
            rec,
            self.timing,
            interval_start_us,
            interval_end_us,
            &self.triggers,
            &cursor_times,
        )?;
        if let Some(compare) = &mut self.compare {
            compare.finish(
                rec,
                self.timing,
                interval_start_us,
                interval_end_us,
                &self.triggers,
                &cursor_times,
            )?;
        }
        let compare_note = self.compare.as_ref().map_or_else(
            || "none".to_owned(),
            |channel| {
                format!(
                    "{} ({}x{} px, seen={}, displayed={})",
                    channel.roi.format_compact(),
                    channel.roi.width_px(),
                    channel.roi.height_px(),
                    channel.seen,
                    channel.displayed
                )
            },
        );
        let interval_note = if self.timing.end_us_exclusive <= u128::from(u64::MAX) {
            format!(
                "interval=[{}, {}) us",
                self.timing.start_us, self.timing.end_us_exclusive
            )
        } else {
            format!(
                "full_timeline=[{}, {}] us",
                interval_start_us, interval_end_us
            )
        };
        let cube_mode_note = match self.timing.cube_mode {
            CubeMode::StationaryFullInterval => "stationary_cube".to_owned(),
            CubeMode::SlidingWindow { half_window_ns } => {
                format!("sliding_cube_pm_{}ms", half_window_ns / 1_000_000)
            }
        };
        rec.log_static(
            "roi/status",
            &TextLog::new(format!(
                "Single-impulse ROI inspection · primary={} ({}x{} px, area={} px, seen={}, displayed={}, stride={}) · compare={} · {interval_note} · mode={cube_mode_note} · anchor={} us (descriptive time reference, not calibrated contact onset) · cube z_scale={:.3} units/ms · tick_step_us={} · rate_bin_us={} · raw_2d_trail_ms={} · triggers_in_interval={} · original MCAP unchanged.",
                self.primary.roi.format_compact(),
                self.primary.roi.width_px(),
                self.primary.roi.height_px(),
                self.primary.roi.area_px(),
                self.primary.seen,
                self.primary.displayed,
                self.primary.stride,
                compare_note,
                self.timing.effective_anchor(),
                self.timing.z_units_per_ms,
                self.timing.tick_step_us,
                self.timing.rate_bin_us,
                self.timing.raw_slice_label_ms(),
                self.triggers.len()
            )),
        )
        .map_err(|error| format!("Cannot log ROI inspection summary: {error}"))?;
        Ok(!cursor_times.is_empty())
    }

    pub(super) fn primary_roi(&self) -> SpatialRoi {
        self.primary.roi
    }

    pub(super) fn compare_roi(&self) -> Option<SpatialRoi> {
        self.compare.as_ref().map(|channel| channel.roi)
    }

    fn effective_interval_start(&self, event_us: u64) -> u64 {
        if self.timing.end_us_exclusive <= u128::from(u64::MAX) {
            self.timing.start_us
        } else {
            self.first_in_interval_us.unwrap_or(event_us)
        }
    }
}

pub(super) fn default_primary_roi(geometry: DeviceGeometry) -> Option<SpatialRoi> {
    if geometry.width < AUTO_ROI_MIN_SENSOR_DIM || geometry.height < AUTO_ROI_MIN_SENSOR_DIM {
        return None;
    }
    let width = u16::try_from(geometry.width).ok()?;
    let height = u16::try_from(geometry.height).ok()?;
    let size = AUTO_ROI_DEFAULT_SIZE_PX
        .min(width / 2)
        .min(height / 2)
        .max(8);
    let x_min = (width - size) / 2;
    let y_min = (height - size) / 2;
    SpatialRoi::new(x_min, y_min, x_min + size, y_min + size).ok()
}

pub(super) fn default_compare_roi(
    geometry: DeviceGeometry,
    primary: SpatialRoi,
) -> Option<SpatialRoi> {
    let width = u16::try_from(geometry.width).ok()?;
    let height = u16::try_from(geometry.height).ok()?;
    let w = primary.width_px() as u16;
    let h = primary.height_px() as u16;
    if w == 0 || h == 0 || w > width || h > height {
        return None;
    }
    let candidates = [
        (width / 10, height / 10),
        (
            width.saturating_sub(w).saturating_sub(width / 10),
            height / 10,
        ),
        (
            width / 10,
            height.saturating_sub(h).saturating_sub(height / 10),
        ),
        (0, 0),
    ];
    for (cx, cy) in candidates {
        let x_max = cx.saturating_add(w);
        let y_max = cy.saturating_add(h);
        if x_max > width || y_max > height {
            continue;
        }
        let overlaps = cx < primary.x_max_exclusive
            && x_max > primary.x_min
            && cy < primary.y_max_exclusive
            && y_max > primary.y_min;
        if !overlaps {
            return SpatialRoi::new(cx, cy, x_max, y_max).ok();
        }
    }
    None
}

fn capacity_safe_roi_stride(
    events_total_estimate: Option<u64>,
    roi: SpatialRoi,
    geometry: DeviceGeometry,
) -> u64 {
    let Some(events_total) = events_total_estimate else {
        return 1;
    };
    let sensor_area = u64::from(geometry.width)
        .saturating_mul(u64::from(geometry.height))
        .max(1);
    let uniform_roi_total = (u128::from(events_total)
        .saturating_mul(u128::from(roi.area_px()))
        .div_ceil(u128::from(sensor_area))) as u64;
    let concentrated_per_polarity =
        uniform_roi_total.saturating_mul(WHOLE_RECORDING_BEAM_CONCENTRATION_PER_POLARITY);
    concentrated_per_polarity
        .div_ceil(MAX_DISPLAYED_EVENTS_PER_POLARITY)
        .max(1)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RoiBlueprintInfo {
    pub(super) primary: SpatialRoi,
    pub(super) compare: Option<SpatialRoi>,
    pub(super) timing: ImpulseTiming,
    pub(super) stride: u64,
    pub(super) automatic: bool,
}

#[allow(clippy::large_enum_variant)]
pub(super) enum RoiSession {
    Pending {
        explicit_primary: Option<SpatialRoi>,
        explicit_compare: Option<SpatialRoi>,
        explicit_stride: u64,
        bounded: bool,
        start_us: u64,
        end_us_exclusive: u128,
        anchor_us: Option<u64>,
        duration_us: u64,
        events_total_estimate: Option<u64>,
    },
    Active {
        filters_raw_stream: bool,
        explicit_roi: bool,
        writer: RoiImpulseWriter,
    },
    Unavailable(String),
    Disabled,
}

impl RoiSession {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        roi: Option<SpatialRoi>,
        compare_roi: Option<SpatialRoi>,
        stride: u64,
        start_us: u64,
        end_us_exclusive: u128,
        anchor_us: Option<u64>,
        duration_us: u64,
        events_total_estimate: Option<u64>,
    ) -> Self {
        Self::Pending {
            explicit_primary: roi,
            explicit_compare: compare_roi,
            explicit_stride: stride,
            bounded: end_us_exclusive <= u128::from(u64::MAX),
            start_us,
            end_us_exclusive,
            anchor_us,
            duration_us,
            events_total_estimate,
        }
    }

    pub(super) fn filters_primary_raw_stream(&self) -> bool {
        matches!(
            self,
            Self::Active {
                filters_raw_stream: true,
                ..
            }
        )
    }

    pub(super) fn blueprint_info(&self) -> Option<RoiBlueprintInfo> {
        match self {
            Self::Active {
                explicit_roi,
                writer,
                ..
            } => Some(RoiBlueprintInfo {
                primary: writer.primary_roi(),
                compare: writer.compare_roi(),
                timing: writer.timing,
                stride: writer.primary.stride,
                automatic: !explicit_roi,
            }),
            Self::Pending { .. } | Self::Unavailable(_) | Self::Disabled => None,
        }
    }

    pub(super) fn ensure_geometry(
        &mut self,
        rec: &RecordingStream,
        geometry: DeviceGeometry,
    ) -> Result<(), String> {
        match self {
            Self::Pending {
                explicit_primary,
                explicit_compare,
                explicit_stride,
                bounded,
                start_us,
                end_us_exclusive,
                anchor_us,
                duration_us,
                events_total_estimate,
            } => {
                let explicit_roi = explicit_primary.is_some();
                let primary = if let Some(roi) = *explicit_primary {
                    roi.validate_against(geometry)?;
                    roi
                } else if let Some(roi) = default_primary_roi(geometry) {
                    roi
                } else {
                    *self = Self::Disabled;
                    return Ok(());
                };
                let compare = if let Some(cmp) = *explicit_compare {
                    cmp.validate_against(geometry)?;
                    Some(cmp)
                } else if !explicit_roi || !*bounded {
                    default_compare_roi(geometry, primary)
                } else {
                    None
                };
                let stride = if *bounded {
                    if explicit_roi { *explicit_stride } else { 1 }
                } else {
                    capacity_safe_roi_stride(*events_total_estimate, primary, geometry)
                };
                let mut writer = RoiImpulseWriter::new(
                    primary,
                    compare,
                    stride,
                    *start_us,
                    *end_us_exclusive,
                    *anchor_us,
                    *duration_us,
                );
                writer.ensure_geometry(rec, geometry)?;
                *self = Self::Active {
                    filters_raw_stream: explicit_roi && *bounded,
                    explicit_roi,
                    writer,
                };
                Ok(())
            }
            Self::Active { writer, .. } => writer.ensure_geometry(rec, geometry),
            Self::Unavailable(_) | Self::Disabled => Ok(()),
        }
    }

    pub(super) fn receive_event(
        &mut self,
        rec: &RecordingStream,
        event: NativeEvent,
    ) -> Result<bool, String> {
        let mut unavailable = None;
        let kept = match self {
            Self::Active {
                filters_raw_stream,
                writer,
                ..
            } => match writer.receive_event(rec, event) {
                Ok(kept) => kept,
                Err(error) if *filters_raw_stream => return Err(error),
                Err(error) => {
                    unavailable = Some(error);
                    false
                }
            },
            Self::Pending { .. } | Self::Unavailable(_) | Self::Disabled => false,
        };
        if let Some(error) = unavailable {
            *self = Self::Unavailable(error);
        }
        Ok(kept)
    }

    pub(super) fn receive_trigger(
        &mut self,
        _rec: &RecordingStream,
        trigger: NativeTrigger,
    ) -> Result<(), String> {
        if let Self::Active { writer, .. } = self {
            writer.receive_trigger(trigger);
        }
        Ok(())
    }

    pub(super) fn flush(&mut self, rec: &RecordingStream) -> Result<(), String> {
        if let Self::Active { writer, .. } = self {
            writer.flush(rec)?;
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, rec: &RecordingStream) -> Result<bool, String> {
        match self {
            Self::Active { writer, .. } => writer.finish(rec),
            Self::Unavailable(reason) => {
                rec.log_static(
                    "roi/status",
                    &TextLog::new(format!(
                        "UNAVAILABLE: {reason} Select a narrower Spatial ROI or time interval in Capture and reopen Rerun."
                    )),
                )
                .map_err(|error| format!("Cannot log unavailable ROI status: {error}"))?;
                Ok(false)
            }
            Self::Pending {
                explicit_primary: Some(roi),
                start_us,
                end_us_exclusive,
                ..
            } => {
                rec.log_static(
                    "roi/status",
                    &TextLog::new(format!(
                        "Single-impulse ROI {} ({}x{} px) · no events or triggers found in interval [{}, {}). Original MCAP unchanged.",
                        roi.format_compact(),
                        roi.width_px(),
                        roi.height_px(),
                        start_us,
                        end_us_exclusive
                    )),
                )
                .map_err(|error| format!("Cannot log empty ROI summary: {error}"))?;
                Ok(false)
            }
            Self::Pending { .. } | Self::Disabled => Ok(false),
        }
    }
}

fn build_cursor_times(start_us: u64, end_us: u64, step_us: u64) -> Vec<u64> {
    let step = step_us.max(1);
    let mut times = Vec::new();
    let mut current = start_us;
    loop {
        times.push(current);
        if current >= end_us {
            break;
        }
        let next = current.saturating_add(step).min(end_us);
        if next == current {
            break;
        }
        current = next;
    }
    times
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_minimap_enforces_shared_rerun_projection_pixel_budget() {
        let exact = ContextMinimap::new(DeviceGeometry {
            width: 1920,
            height: 1080,
        })
        .expect("exact projection pixel budget must be accepted");
        assert_eq!(exact.geometry.pixel_count(), RERUN_PROJECTION_MAX_PIXELS);
        assert!(
            ContextMinimap::new(DeviceGeometry {
                width: 1920,
                height: 1081,
            })
            .is_none()
        );
        assert!(
            ContextMinimap::new(DeviceGeometry {
                width: 2_073_600,
                height: 1,
            })
            .is_some()
        );
        assert!(
            ContextMinimap::new(DeviceGeometry {
                width: 2_073_601,
                height: 1,
            })
            .is_none()
        );
        assert!(
            ContextMinimap::new(DeviceGeometry {
                width: 0,
                height: 1080,
            })
            .is_none()
        );
    }
}
