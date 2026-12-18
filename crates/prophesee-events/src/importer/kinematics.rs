use std::f64::consts::PI;
use std::time::Duration;

use rerun::{
    Arrows2D, Color, Image, LineStrips2D, Points2D, Radius, RecordingStream, Scalars, SeriesLines,
    TextLog,
};

use super::super::{DeviceGeometry, NativeEvent, NativeTrigger};
use super::roi::SpatialRoi;
use super::{SENSOR_MICROSECONDS, SENSOR_TIMELINE, times};
use native_stream_types::{RERUN_PROJECTION_MAX_PIXELS, SensorGeometry, SensorGeometryBounds};

const RERUN_PROJECTION_DEVICE_BOUNDS: SensorGeometryBounds =
    SensorGeometryBounds::new(u32::MAX, RERUN_PROJECTION_MAX_PIXELS);
const BASE_BIN_US: u64 = 1_000;
const FALLBACK_SPAN_US: u64 = 5_000_000;
const MAX_KINEMATIC_BINS: u64 = 60_000;
const SAE_MAX_AGE_US: u64 = 25_000;
const SAE_MIN_NEIGHBORS: usize = 5;
const SAE_TRIMMED_NEIGHBORS: usize = 6;
const SAE_MIN_R2: f64 = 0.65;
const SAE_TRIMMED_MIN_R2: f64 = 0.72;
const SAE_MIN_SPEED_PX_PER_MS: f64 = 0.005;
const SAE_MAX_SPEED_PX_PER_MS: f64 = 12.0;
const SAME_POL_MAX_GAP_US: u64 = 50_000;
const SURFACE_TARGET_MAX_DIM: u32 = 320;
const MAX_FLOW_FRAMES: u64 = 240;
const MAX_COMPARISON_FRAMES: u64 = 240;
const PATCH_MAX_DIM: u16 = 48;
const ZNCC_SHIFT_RADIUS: i32 = 3;
const ZNCC_MIN_ACTIVE_PIXELS: usize = 16;
const ZNCC_STEP_BINS: u64 = 2;
const FRAME_WINDOWS_MS: [u64; 6] = [1, 2, 5, 10, 17, 33];
const SPECTROGRAM_MAX_COLS: usize = 256;
const MAINS_FREQS_HZ: [f64; 4] = [50.0, 100.0, 150.0, 200.0];
const VIBRATION_LOW_CUTOFF_HZ: f64 = 15.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct KinematicsBlueprintInfo {
    pub(super) bin_us: u64,
    pub(super) analysis_region: SpatialRoi,
    pub(super) patch_roi: SpatialRoi,
    pub(super) surface_width: u32,
    pub(super) surface_height: u32,
    pub(super) nyquist_hz: f64,
}

#[derive(Clone, Copy, Default)]
struct TileAccum {
    vx_sum: f64,
    vy_sum: f64,
    speed_sum: f64,
    flow_count: u32,
}

#[derive(Clone, Copy, Default)]
struct TileVector {
    vx: f64,
    vy: f64,
    count: u32,
}

#[derive(Clone, Copy, Default)]
struct KinematicBin {
    end_us: u64,
    total_events: u64,
    same_pol: u64,
    vx_px_ms: f64,
    vy_px_ms: f64,
    speed_px_ms: f64,
    flow_samples: u64,
    coherence_r: f64,
    divergence_per_ms: f64,
    curl_per_ms: f64,
    zncc_c_max: Option<f64>,
    zncc_speed_px_ms: Option<f64>,
}

enum WindowHistory {
    First,
    HasPrevious(Vec<i32>),
}

struct ScaleCorrelationTracker {
    window_ms: u64,
    bins_per_window: u64,
    bins_in_current: u64,
    current: Vec<i32>,
    history: WindowHistory,
    corr_sum: f64,
    corr_count: u64,
    active_corr_sum: f64,
    active_corr_count: u64,
}

impl ScaleCorrelationTracker {
    fn new(window_ms: u64, bin_us: u64, patch_len: usize) -> Self {
        let bins_per_window = (window_ms.saturating_mul(1_000))
            .div_ceil(bin_us.max(1))
            .max(1);
        Self {
            window_ms,
            bins_per_window,
            bins_in_current: 0,
            current: vec![0; patch_len],
            history: WindowHistory::First,
            corr_sum: 0.0,
            corr_count: 0,
            active_corr_sum: 0.0,
            active_corr_count: 0,
        }
    }

    fn absorb_bin(&mut self, bin_signed: &[i16]) {
        for (dst, &src) in self.current.iter_mut().zip(bin_signed.iter()) {
            *dst = dst.saturating_add(i32::from(src));
        }
        self.bins_in_current += 1;
        if self.bins_in_current >= self.bins_per_window {
            self.close_window();
        }
    }

    fn close_window(&mut self) {
        match &mut self.history {
            WindowHistory::First => {
                let mut next = vec![0; self.current.len()];
                std::mem::swap(&mut next, &mut self.current);
                self.history = WindowHistory::HasPrevious(next);
            }
            WindowHistory::HasPrevious(previous) => {
                let active_curr = self.current.iter().filter(|&&v| v != 0).count();
                let active_prev = previous.iter().filter(|&&v| v != 0).count();
                if active_curr >= ZNCC_MIN_ACTIVE_PIXELS
                    && active_prev >= ZNCC_MIN_ACTIVE_PIXELS
                    && let Some(r) = zero_lag_zncc_i32(previous, &self.current)
                {
                    self.corr_sum += r;
                    self.corr_count += 1;
                    if active_curr >= ZNCC_MIN_ACTIVE_PIXELS * 3
                        && active_prev >= ZNCC_MIN_ACTIVE_PIXELS * 3
                    {
                        self.active_corr_sum += r;
                        self.active_corr_count += 1;
                    }
                }
                std::mem::swap(previous, &mut self.current);
                self.current.fill(0);
            }
        }
        self.bins_in_current = 0;
    }

    fn mean_r(&self) -> Option<f64> {
        if self.active_corr_count >= 3 {
            Some(self.active_corr_sum / self.active_corr_count as f64)
        } else if self.corr_count > 0 {
            Some(self.corr_sum / self.corr_count as f64)
        } else {
            None
        }
    }
}

struct FrameAccumulator {
    window_us: u64,
    next_emit_us: Option<u64>,
    min_stride_us: u64,
    last_logged_us: Option<u64>,
    emitted: u64,
    width: usize,
    height: usize,
    on_counts: Vec<u32>,
    off_counts: Vec<u32>,
}

impl FrameAccumulator {
    fn new(width: usize, height: usize, window_us: u64, min_stride_us: u64) -> Self {
        Self {
            window_us: window_us.max(1_000),
            next_emit_us: None,
            min_stride_us: min_stride_us.max(window_us),
            last_logged_us: None,
            emitted: 0,
            width,
            height,
            on_counts: vec![0; width * height],
            off_counts: vec![0; width * height],
        }
    }

    fn push(&mut self, rx: usize, ry: usize, on: bool, t_us: u64) -> Result<(), String> {
        if self.next_emit_us.is_none() {
            self.next_emit_us = Some(t_us.saturating_add(self.window_us));
        }
        let idx = ry
            .checked_mul(self.width)
            .and_then(|row| row.checked_add(rx))
            .ok_or_else(|| "Patch coordinate overflows frame accumulator storage.".to_owned())?;
        let counts = if on {
            &mut self.on_counts
        } else {
            &mut self.off_counts
        };
        let count = counts
            .get_mut(idx)
            .ok_or_else(|| "Patch coordinate exceeds frame accumulator storage.".to_owned())?;
        *count = count.saturating_add(1);
        Ok(())
    }

    fn maybe_flush(
        &mut self,
        rec: &RecordingStream,
        entity: &str,
        t_us: u64,
        grayscale_frame: bool,
    ) -> Result<(), String> {
        let Some(next_emit) = self.next_emit_us else {
            return Ok(());
        };
        if t_us < next_emit {
            return Ok(());
        }
        let should_log = self.emitted < MAX_COMPARISON_FRAMES * 2
            && self
                .last_logged_us
                .is_none_or(|last| next_emit.saturating_sub(last) >= self.min_stride_us);
        if should_log {
            let rgb = if grayscale_frame {
                render_blurred_frame_rgb(&self.on_counts, &self.off_counts)
            } else {
                render_signed_slice_rgb(&self.on_counts, &self.off_counts)
            };
            log_timed_image(
                rec,
                entity,
                next_emit,
                rgb,
                [self.width as u32, self.height as u32],
                0.0,
            )?;
            self.last_logged_us = Some(next_emit);
            self.emitted += 1;
        }
        self.on_counts.fill(0);
        self.off_counts.fill(0);
        let steps = (t_us.saturating_sub(next_emit) / self.window_us).saturating_add(1);
        let new_start = next_emit.saturating_add(steps.saturating_sub(1) * self.window_us);
        self.next_emit_us = Some(new_start.saturating_add(self.window_us));
        Ok(())
    }
}

pub(super) struct KinematicsEngine {
    geometry: SensorGeometry,
    analysis_region: SpatialRoi,
    patch_roi: SpatialRoi,
    bin_us: u64,
    surface_scale: u32,
    surface_w: usize,
    surface_h: usize,
    tile_cols: usize,
    tile_rows: usize,
    tile_w_px: f64,
    tile_h_px: f64,
    last_t_on: Vec<u64>,
    last_t_off: Vec<u64>,
    last_t_any: Vec<u64>,
    last_pol: Vec<u8>,
    surface_last_on: Vec<u64>,
    surface_last_off: Vec<u64>,
    surface_same: Vec<u32>,
    surface_opp: Vec<u32>,
    surface_total: Vec<u32>,
    current_tiles: Vec<TileAccum>,
    frame_tiles: Vec<TileAccum>,
    flow_frame_cadence_us: u64,
    next_flow_frame_us: Option<u64>,
    flow_frames_emitted: u64,
    current_bin_index: Option<u64>,
    origin_us: Option<u64>,
    last_us: Option<u64>,
    current_bin_total: u64,
    current_bin_same_pol: u64,
    patch_bin_signed: Vec<i16>,
    zncc_curr_signed: Vec<i32>,
    zncc_history: WindowHistory,
    zncc_bins_accum: u64,
    last_zncc: Option<(f64, f64)>,
    scale_trackers: Vec<ScaleCorrelationTracker>,
    frame_30fps: FrameAccumulator,
    frame_100fps: FrameAccumulator,
    bins: Vec<KinematicBin>,
    triggers: Vec<NativeTrigger>,
    total_events_in_region: u64,
    total_same_pol: u64,
    total_opp_pol: u64,
    sae_flow_subsample: u64,
    sae_event_counter: u64,
}

impl KinematicsEngine {
    fn new(
        geometry: DeviceGeometry,
        explicit_roi: Option<SpatialRoi>,
        duration_us: u64,
        events_total_estimate: Option<u64>,
    ) -> Result<Option<Self>, String> {
        let sensor = match SensorGeometry::new_bounded(
            geometry.width,
            geometry.height,
            RERUN_PROJECTION_DEVICE_BOUNDS,
        ) {
            Ok(sensor) => sensor,
            Err(_) => return Ok(None),
        };
        if sensor.width() < 4 || sensor.height() < 4 {
            return Ok(None);
        }
        let pixels = sensor
            .pixel_count_usize()
            .map_err(|error| error.to_string())?;
        let Ok(sensor_width) = u16::try_from(sensor.width()) else {
            return Err("Sensor width exceeds u16.".to_owned());
        };
        let Ok(sensor_height) = u16::try_from(sensor.height()) else {
            return Err("Sensor height exceeds u16.".to_owned());
        };
        let full_region = SpatialRoi::new(0, 0, sensor_width, sensor_height)?;
        let analysis_region = if let Some(roi) = explicit_roi {
            roi.validate_against(geometry)?;
            roi
        } else {
            full_region
        };
        let patch_roi = choose_patch_roi(analysis_region);
        let span_us = if duration_us == 0 {
            FALLBACK_SPAN_US
        } else {
            duration_us.max(1_000)
        };
        let bin_us = choose_bin_us(span_us);
        let region_w = analysis_region.width_px();
        let region_h = analysis_region.height_px();
        let surface_scale = region_w
            .max(region_h)
            .div_ceil(SURFACE_TARGET_MAX_DIM)
            .max(1);
        let surface_w = region_w.div_ceil(surface_scale).max(1) as usize;
        let surface_h = region_h.div_ceil(surface_scale).max(1) as usize;
        let (tile_cols, tile_rows) = choose_tile_grid(region_w, region_h);
        let tile_w_px = f64::from(region_w) / tile_cols as f64;
        let tile_h_px = f64::from(region_h) / tile_rows as f64;
        let flow_frame_cadence_us = span_us.div_ceil(MAX_FLOW_FRAMES).max(bin_us);
        let cmp_min_stride_us = span_us.div_ceil(MAX_COMPARISON_FRAMES).max(10_000);
        let patch_w = patch_roi.width_px() as usize;
        let patch_h = patch_roi.height_px() as usize;
        let patch_len = patch_w * patch_h;
        let scale_trackers = FRAME_WINDOWS_MS
            .iter()
            .map(|&w_ms| ScaleCorrelationTracker::new(w_ms, bin_us, patch_len))
            .collect();
        let sae_flow_subsample = match events_total_estimate {
            Some(total) if total > 30_000_000 => 4,
            Some(total) if total > 15_000_000 => 2,
            _ => 1,
        };
        let tile_count = tile_cols * tile_rows;
        Ok(Some(Self {
            geometry: sensor,
            analysis_region,
            patch_roi,
            bin_us,
            surface_scale,
            surface_w,
            surface_h,
            tile_cols,
            tile_rows,
            tile_w_px,
            tile_h_px,
            last_t_on: vec![0; pixels],
            last_t_off: vec![0; pixels],
            last_t_any: vec![0; pixels],
            last_pol: vec![0; pixels],
            surface_last_on: vec![0; surface_w * surface_h],
            surface_last_off: vec![0; surface_w * surface_h],
            surface_same: vec![0; surface_w * surface_h],
            surface_opp: vec![0; surface_w * surface_h],
            surface_total: vec![0; surface_w * surface_h],
            current_tiles: vec![TileAccum::default(); tile_count],
            frame_tiles: vec![TileAccum::default(); tile_count],
            flow_frame_cadence_us,
            next_flow_frame_us: None,
            flow_frames_emitted: 0,
            current_bin_index: None,
            origin_us: None,
            last_us: None,
            current_bin_total: 0,
            current_bin_same_pol: 0,
            patch_bin_signed: vec![0; patch_len],
            zncc_curr_signed: vec![0; patch_len],
            zncc_history: WindowHistory::First,
            zncc_bins_accum: 0,
            last_zncc: None,
            scale_trackers,
            frame_30fps: FrameAccumulator::new(patch_w, patch_h, 33_333, cmp_min_stride_us),
            frame_100fps: FrameAccumulator::new(patch_w, patch_h, 10_000, cmp_min_stride_us),
            bins: Vec::with_capacity((span_us / bin_us).min(MAX_KINEMATIC_BINS) as usize + 16),
            triggers: Vec::new(),
            total_events_in_region: 0,
            total_same_pol: 0,
            total_opp_pol: 0,
            sae_flow_subsample,
            sae_event_counter: 0,
        }))
    }

    fn blueprint_info(&self) -> KinematicsBlueprintInfo {
        KinematicsBlueprintInfo {
            bin_us: self.bin_us,
            analysis_region: self.analysis_region,
            patch_roi: self.patch_roi,
            surface_width: self.surface_w as u32,
            surface_height: self.surface_h as u32,
            nyquist_hz: 500_000.0 / self.bin_us as f64,
        }
    }

    fn configure(&self, rec: &RecordingStream) -> Result<(), String> {
        let roi_strip = self.patch_frame_in_surface_coords();
        for entity in [
            "kinematics/flow_field/roi_box",
            "kinematics/spatial/roi_box",
        ] {
            rec.log_static(
                entity,
                &LineStrips2D::new([roi_strip])
                    .with_colors([Color::from_rgb(255, 210, 60)])
                    .with_radii([Radius::new_ui_points(1.8)])
                    .with_draw_order(25.0),
            )
            .map_err(|error| format!("Cannot log kinematics ROI frame: {error}"))?;
        }
        for (entity, name, color) in [
            (
                "kinematics/rates/total_khz",
                "total kEvents/s",
                Color::from_rgb(185, 200, 220),
            ),
            (
                "kinematics/rates/same_pol_khz",
                "same-polarity kEvents/s",
                Color::from_rgb(255, 185, 48),
            ),
            (
                "kinematics/velocity/speed_px_per_ms",
                "SAE speed px/ms",
                Color::from_rgb(72, 228, 180),
            ),
            (
                "kinematics/velocity/signed_axis_px_per_ms",
                "signed axis velocity px/ms",
                Color::from_rgb(80, 195, 255),
            ),
            (
                "kinematics/velocity/zncc_speed_px_per_ms",
                "ZNCC cross-check px/ms",
                Color::from_rgb(235, 145, 255),
            ),
            (
                "kinematics/derivatives/rate_deriv_khz_per_ms",
                "d(same-pol rate)/dt (kEv/s/ms)",
                Color::from_rgb(255, 130, 70),
            ),
            (
                "kinematics/kinematic_deriv/flow_accel_px_per_ms2",
                "|dv/dt| flow acceleration (px/ms^2)",
                Color::from_rgb(80, 235, 165),
            ),
            (
                "kinematics/kinematic_deriv/boiling_rate_per_ms",
                "d(boiling)/dt (1/ms)",
                Color::from_rgb(245, 105, 195),
            ),
            (
                "kinematics/motion/frequency/signed_f0_hz",
                "signed flow f0 (Hz)",
                Color::from_rgb(70, 215, 255),
            ),
            (
                "kinematics/motion/frequency/unsigned_f_hz",
                "unsigned rate peak (Hz, 2f0)",
                Color::from_rgb(255, 180, 60),
            ),
            (
                "kinematics/motion/amplitude/displacement_px",
                "integrated displacement (px)",
                Color::from_rgb(90, 235, 160),
            ),
            (
                "kinematics/motion/amplitude/displacement_env_px",
                "displacement magnitude (px)",
                Color::from_rgb(255, 210, 80),
            ),
            (
                "kinematics/motion/modes/coherence_r",
                "directional coherence R (0..1)",
                Color::from_rgb(255, 205, 65),
            ),
            (
                "kinematics/motion/modes/boiling_index",
                "boiling index 1 - c_max (0..1)",
                Color::from_rgb(240, 100, 210),
            ),
            (
                "kinematics/motion/modes/vibration_ratio",
                "15-500 Hz vibration share (0..1)",
                Color::from_rgb(95, 205, 255),
            ),
            (
                "kinematics/motion/field_ops/divergence_per_ms",
                "divergence div(v) (1/ms)",
                Color::from_rgb(100, 235, 150),
            ),
            (
                "kinematics/motion/field_ops/curl_per_ms",
                "curl curl(v) (1/ms)",
                Color::from_rgb(255, 130, 105),
            ),
        ] {
            rec.log_static(
                entity,
                &SeriesLines::new().with_colors([color]).with_names([name]),
            )
            .map_err(|error| format!("Cannot configure kinematics series {entity}: {error}"))?;
        }
        Ok(())
    }

    fn patch_frame_in_surface_coords(&self) -> [[f32; 2]; 5] {
        let scale = self.surface_scale as f32;
        let x0 = f32::from(self.patch_roi.x_min - self.analysis_region.x_min) / scale - 0.5;
        let y0 = f32::from(self.patch_roi.y_min - self.analysis_region.y_min) / scale - 0.5;
        let x1 =
            f32::from(self.patch_roi.x_max_exclusive - self.analysis_region.x_min) / scale - 0.5;
        let y1 =
            f32::from(self.patch_roi.y_max_exclusive - self.analysis_region.y_min) / scale - 0.5;
        [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]
    }

    fn receive_event(&mut self, rec: &RecordingStream, event: NativeEvent) -> Result<(), String> {
        let x = u32::from(event.x);
        let y = u32::from(event.y);
        if x >= self.geometry.width() || y >= self.geometry.height() {
            return Ok(());
        }
        if !self.analysis_region.contains(event.x, event.y) {
            return Ok(());
        }
        let origin = *self.origin_us.get_or_insert(event.t_us);
        self.last_us = Some(self.last_us.map_or(event.t_us, |prev| prev.max(event.t_us)));
        if self.next_flow_frame_us.is_none() {
            self.next_flow_frame_us = Some(origin.saturating_add(self.flow_frame_cadence_us));
        }

        let bin_index = event.t_us.saturating_sub(origin) / self.bin_us;
        match self.current_bin_index {
            None => self.current_bin_index = Some(bin_index),
            Some(curr) if bin_index > curr => {
                self.advance_bins(curr, bin_index, origin)?;
                self.current_bin_index = Some(bin_index);
            }
            Some(_) => {}
        }

        if let Some(next_frame) = self.next_flow_frame_us
            && event.t_us >= next_frame
        {
            if self.flow_frames_emitted < MAX_FLOW_FRAMES * 2 {
                self.emit_flow_frame(rec, next_frame)?;
                self.flow_frames_emitted += 1;
            }
            let steps = (event.t_us.saturating_sub(next_frame) / self.flow_frame_cadence_us)
                .saturating_add(1);
            self.next_flow_frame_us =
                Some(next_frame.saturating_add(steps * self.flow_frame_cadence_us));
        }

        self.frame_30fps
            .maybe_flush(rec, "kinematics/frames_vs_events/fps30", event.t_us, true)?;
        self.frame_100fps.maybe_flush(
            rec,
            "kinematics/frames_vs_events/fps100",
            event.t_us,
            false,
        )?;

        let w = self.geometry.width() as usize;
        let pix_idx = usize::from(event.y)
            .checked_mul(w)
            .and_then(|row| row.checked_add(usize::from(event.x)))
            .ok_or_else(|| "Event coordinate overflows kinematics pixel storage.".to_owned())?;
        let pol_code = if event.on { 2_u8 } else { 1_u8 };
        let prev_pol = *self
            .last_pol
            .get(pix_idx)
            .ok_or_else(|| "Event coordinate exceeds kinematics pixel storage.".to_owned())?;
        let prev_t = *self
            .last_t_any
            .get(pix_idx)
            .ok_or_else(|| "Event coordinate exceeds kinematics pixel storage.".to_owned())?;
        let mut is_same_pol = false;
        let mut is_opp_pol = false;
        if prev_pol != 0 && event.t_us.saturating_sub(prev_t) <= SAME_POL_MAX_GAP_US {
            if prev_pol == pol_code {
                is_same_pol = true;
                self.current_bin_same_pol += 1;
                self.total_same_pol += 1;
            } else {
                is_opp_pol = true;
                self.total_opp_pol += 1;
            }
        }
        let last_pol = self
            .last_pol
            .get_mut(pix_idx)
            .ok_or_else(|| "Event coordinate exceeds kinematics pixel storage.".to_owned())?;
        *last_pol = pol_code;
        let last_t_any = self
            .last_t_any
            .get_mut(pix_idx)
            .ok_or_else(|| "Event coordinate exceeds kinematics pixel storage.".to_owned())?;
        *last_t_any = event.t_us;
        let stamp_t = event.t_us.max(1);
        if event.on {
            let last_t = self.last_t_on.get_mut(pix_idx).ok_or_else(|| {
                "Event coordinate exceeds kinematics timestamp storage.".to_owned()
            })?;
            *last_t = stamp_t;
        } else {
            let last_t = self.last_t_off.get_mut(pix_idx).ok_or_else(|| {
                "Event coordinate exceeds kinematics timestamp storage.".to_owned()
            })?;
            *last_t = stamp_t;
        }
        self.current_bin_total += 1;
        self.total_events_in_region += 1;

        let rel_x = usize::from(event.x - self.analysis_region.x_min);
        let rel_y = usize::from(event.y - self.analysis_region.y_min);
        let sx = (rel_x / self.surface_scale as usize).min(self.surface_w - 1);
        let sy = (rel_y / self.surface_scale as usize).min(self.surface_h - 1);
        let sidx = sy
            .checked_mul(self.surface_w)
            .and_then(|row| row.checked_add(sx))
            .ok_or_else(|| "Event coordinate overflows kinematics surface storage.".to_owned())?;
        if event.on {
            let surface = self.surface_last_on.get_mut(sidx).ok_or_else(|| {
                "Event coordinate exceeds kinematics surface timestamp storage.".to_owned()
            })?;
            *surface = stamp_t;
        } else {
            let surface = self.surface_last_off.get_mut(sidx).ok_or_else(|| {
                "Event coordinate exceeds kinematics surface timestamp storage.".to_owned()
            })?;
            *surface = stamp_t;
        }
        let surface_total = self.surface_total.get_mut(sidx).ok_or_else(|| {
            "Event coordinate exceeds kinematics surface count storage.".to_owned()
        })?;
        *surface_total = surface_total.saturating_add(1);
        if is_same_pol {
            let surface_same = self.surface_same.get_mut(sidx).ok_or_else(|| {
                "Event coordinate exceeds kinematics surface count storage.".to_owned()
            })?;
            *surface_same = surface_same.saturating_add(1);
        } else if is_opp_pol {
            let surface_opp = self.surface_opp.get_mut(sidx).ok_or_else(|| {
                "Event coordinate exceeds kinematics surface count storage.".to_owned()
            })?;
            *surface_opp = surface_opp.saturating_add(1);
        }

        let tx = ((rel_x as f64 / self.tile_w_px) as usize).min(self.tile_cols - 1);
        let ty = ((rel_y as f64 / self.tile_h_px) as usize).min(self.tile_rows - 1);
        let tidx = ty
            .checked_mul(self.tile_cols)
            .and_then(|row| row.checked_add(tx))
            .ok_or_else(|| "Event coordinate overflows kinematics tile storage.".to_owned())?;

        self.sae_event_counter += 1;
        if self
            .sae_event_counter
            .is_multiple_of(self.sae_flow_subsample)
        {
            let sae = if event.on {
                &self.last_t_on
            } else {
                &self.last_t_off
            };
            if let Some((vx, vy)) = estimate_sae_local_flow(
                sae,
                w,
                self.geometry.height() as usize,
                x as usize,
                y as usize,
                stamp_t,
            ) {
                let speed = vx.hypot(vy);
                let current_tile = self.current_tiles.get_mut(tidx).ok_or_else(|| {
                    "Event coordinate exceeds kinematics tile storage.".to_owned()
                })?;
                let frame_tile = self.frame_tiles.get_mut(tidx).ok_or_else(|| {
                    "Event coordinate exceeds kinematics tile storage.".to_owned()
                })?;
                for tile in [current_tile, frame_tile] {
                    tile.vx_sum += vx;
                    tile.vy_sum += vy;
                    tile.speed_sum += speed;
                    tile.flow_count = tile.flow_count.saturating_add(1);
                }
            }
        }

        if self.patch_roi.contains(event.x, event.y) {
            let px = usize::from(event.x - self.patch_roi.x_min);
            let py = usize::from(event.y - self.patch_roi.y_min);
            let pw = self.patch_roi.width_px() as usize;
            let pidx = py
                .checked_mul(pw)
                .and_then(|row| row.checked_add(px))
                .ok_or_else(|| "Patch coordinate overflows kinematics patch storage.".to_owned())?;
            let delta = if event.on { 1_i16 } else { -1_i16 };
            let patch = self.patch_bin_signed.get_mut(pidx).ok_or_else(|| {
                "Patch coordinate exceeds kinematics patch storage.".to_owned()
            })?;
            *patch = patch.saturating_add(delta);
            self.frame_30fps.push(px, py, event.on, event.t_us)?;
            self.frame_100fps.push(px, py, event.on, event.t_us)?;
        }

        Ok(())
    }

    fn receive_trigger(&mut self, trigger: NativeTrigger) {
        self.triggers.push(trigger);
    }

    fn advance_bins(&mut self, from_bin: u64, to_bin: u64, origin_us: u64) -> Result<(), String> {
        self.close_current_bin(from_bin, origin_us);
        let gap = to_bin.saturating_sub(from_bin + 1);
        let empty_bins = gap.min(MAX_KINEMATIC_BINS.saturating_sub(self.bins.len() as u64));
        for offset in 0..empty_bins {
            let bin_idx = from_bin + 1 + offset;
            self.close_current_bin(bin_idx, origin_us);
        }
        Ok(())
    }

    fn close_current_bin(&mut self, bin_index: u64, origin_us: u64) {
        let end_us = origin_us.saturating_add((bin_index + 1).saturating_mul(self.bin_us));

        for tracker in &mut self.scale_trackers {
            tracker.absorb_bin(&self.patch_bin_signed);
        }
        for (dst, &src) in self
            .zncc_curr_signed
            .iter_mut()
            .zip(self.patch_bin_signed.iter())
        {
            *dst = dst.saturating_add(i32::from(src));
        }
        self.zncc_bins_accum += 1;
        if self.zncc_bins_accum >= ZNCC_STEP_BINS {
            let pw = self.patch_roi.width_px() as usize;
            let ph = self.patch_roi.height_px() as usize;
            let dt_ms = (ZNCC_STEP_BINS * self.bin_us) as f64 / 1_000.0;
            match &mut self.zncc_history {
                WindowHistory::First => {
                    let mut next = vec![0; self.zncc_curr_signed.len()];
                    std::mem::swap(&mut next, &mut self.zncc_curr_signed);
                    self.zncc_history = WindowHistory::HasPrevious(next);
                }
                WindowHistory::HasPrevious(previous) => {
                    self.last_zncc =
                        compute_patch_zncc(previous, &self.zncc_curr_signed, pw, ph, dt_ms);
                    std::mem::swap(previous, &mut self.zncc_curr_signed);
                    self.zncc_curr_signed.fill(0);
                }
            }
            self.zncc_bins_accum = 0;
        }
        self.patch_bin_signed.fill(0);

        let mut tile_vectors = Vec::with_capacity(self.tile_cols * self.tile_rows);
        let mut sum_vx = 0.0;
        let mut sum_vy = 0.0;
        let mut sum_speed = 0.0;
        let mut flow_samples = 0_u64;
        let mut tile_vec_sum_x = 0.0;
        let mut tile_vec_sum_y = 0.0;
        let mut tile_mag_sum = 0.0;

        for tile in &mut self.current_tiles {
            let vector = if tile.flow_count > 0 {
                let n = f64::from(tile.flow_count);
                let vx = tile.vx_sum / n;
                let vy = tile.vy_sum / n;
                sum_vx += tile.vx_sum;
                sum_vy += tile.vy_sum;
                sum_speed += tile.speed_sum;
                flow_samples += u64::from(tile.flow_count);
                tile_vec_sum_x += vx;
                tile_vec_sum_y += vy;
                tile_mag_sum += vx.hypot(vy);
                TileVector {
                    vx,
                    vy,
                    count: tile.flow_count,
                }
            } else {
                TileVector::default()
            };
            tile_vectors.push(vector);
            *tile = TileAccum::default();
        }

        let (vx_px_ms, vy_px_ms, speed_px_ms) = if flow_samples > 0 {
            let n = flow_samples as f64;
            (sum_vx / n, sum_vy / n, sum_speed / n)
        } else {
            (0.0, 0.0, 0.0)
        };
        let coherence_r = if tile_mag_sum > 1e-9 {
            (tile_vec_sum_x.hypot(tile_vec_sum_y) / tile_mag_sum).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (divergence_per_ms, curl_per_ms) = compute_field_div_curl(
            &tile_vectors,
            self.tile_cols,
            self.tile_rows,
            self.tile_w_px,
            self.tile_h_px,
        );

        let (zncc_c_max, zncc_speed_px_ms) = match self.last_zncc {
            Some((c_max, speed)) => (Some(c_max), Some(speed)),
            None => (None, None),
        };

        if (self.bins.len() as u64) < MAX_KINEMATIC_BINS {
            self.bins.push(KinematicBin {
                end_us,
                total_events: self.current_bin_total,
                same_pol: self.current_bin_same_pol,
                vx_px_ms,
                vy_px_ms,
                speed_px_ms,
                flow_samples,
                coherence_r,
                divergence_per_ms,
                curl_per_ms,
                zncc_c_max,
                zncc_speed_px_ms,
            });
        }
        self.current_bin_total = 0;
        self.current_bin_same_pol = 0;
    }

    fn emit_flow_frame(&mut self, rec: &RecordingStream, time_us: u64) -> Result<(), String> {
        let surface_rgb = render_time_surface_rgb(
            &self.surface_last_on,
            &self.surface_last_off,
            time_us,
            25_000.0,
        );
        log_timed_image(
            rec,
            "kinematics/flow_field/surface",
            time_us,
            surface_rgb,
            [self.surface_w as u32, self.surface_h as u32],
            0.0,
        )?;

        let mut origins = Vec::new();
        let mut vectors = Vec::new();
        let mut colors = Vec::new();
        let arrow_scale = (self.tile_w_px.min(self.tile_h_px) as f32 / self.surface_scale as f32)
            .clamp(6.0, 28.0);
        let max_len = arrow_scale * 1.35;

        for row in 0..self.tile_rows {
            for col in 0..self.tile_cols {
                let tile_index = row
                    .checked_mul(self.tile_cols)
                    .and_then(|base| base.checked_add(col))
                    .ok_or_else(|| {
                        "Flow tile coordinate overflows kinematics tile storage.".to_owned()
                    })?;
                let tile = self.frame_tiles.get_mut(tile_index).ok_or_else(|| {
                    "Flow tile coordinate exceeds kinematics tile storage.".to_owned()
                })?;
                if tile.flow_count >= 3 {
                    let n = f64::from(tile.flow_count);
                    let vx = (tile.vx_sum / n) as f32;
                    let vy = (tile.vy_sum / n) as f32;
                    let mag = vx.hypot(vy);
                    if mag >= 0.015 {
                        let ox = ((col as f64 + 0.5) * self.tile_w_px
                            / f64::from(self.surface_scale))
                            as f32;
                        let oy = ((row as f64 + 0.5) * self.tile_h_px
                            / f64::from(self.surface_scale))
                            as f32;
                        let mut dx = vx * arrow_scale;
                        let mut dy = vy * arrow_scale;
                        let len = dx.hypot(dy);
                        if len > max_len {
                            let clamp = max_len / len;
                            dx *= clamp;
                            dy *= clamp;
                        }
                        origins.push([ox, oy]);
                        vectors.push([dx, dy]);
                        colors.push(direction_color(vy.atan2(vx)));
                    }
                }
                *tile = TileAccum::default();
            }
        }
        set_sensor_time(rec, time_us)?;
        if vectors.is_empty() {
            rec.log("kinematics/flow_field/vectors", &Arrows2D::clear_fields())
                .map_err(|error| format!("Cannot clear speckle flow arrows: {error}"))?;
        } else {
            rec.log(
                "kinematics/flow_field/vectors",
                &Arrows2D::from_vectors(vectors)
                    .with_origins(origins)
                    .with_colors(colors)
                    .with_radii([Radius::new_ui_points(1.6)])
                    .with_draw_order(20.0),
            )
            .map_err(|error| format!("Cannot log speckle flow arrows: {error}"))?;
        }

        let pw = self.patch_roi.width_px() as usize;
        let ph = self.patch_roi.height_px() as usize;
        let w = self.geometry.width() as usize;
        let mut patch_on = vec![0_u64; pw * ph];
        let mut patch_off = vec![0_u64; pw * ph];
        for py in 0..ph {
            let sy = usize::from(self.patch_roi.y_min) + py;
            for px in 0..pw {
                let sx = usize::from(self.patch_roi.x_min) + px;
                let gidx = sy
                    .checked_mul(w)
                    .and_then(|row| row.checked_add(sx))
                    .ok_or_else(|| {
                        "Patch pixel overflows kinematics timestamp storage.".to_owned()
                    })?;
                let pidx = py
                    .checked_mul(pw)
                    .and_then(|row| row.checked_add(px))
                    .ok_or_else(|| "Patch pixel overflows patch frame storage.".to_owned())?;
                let t_on = *self.last_t_on.get(gidx).ok_or_else(|| {
                    "Patch pixel exceeds kinematics timestamp storage.".to_owned()
                })?;
                let t_off = *self.last_t_off.get(gidx).ok_or_else(|| {
                    "Patch pixel exceeds kinematics timestamp storage.".to_owned()
                })?;
                let on_slot = patch_on.get_mut(pidx).ok_or_else(|| {
                    "Patch pixel exceeds patch frame storage.".to_owned()
                })?;
                *on_slot = t_on;
                let off_slot = patch_off.get_mut(pidx).ok_or_else(|| {
                    "Patch pixel exceeds patch frame storage.".to_owned()
                })?;
                *off_slot = t_off;
            }
        }
        let patch_rgb = render_time_surface_rgb(&patch_on, &patch_off, time_us, 4_000.0);
        log_timed_image(
            rec,
            "kinematics/frames_vs_events/event_native/surface",
            time_us,
            patch_rgb,
            [pw as u32, ph as u32],
            0.0,
        )?;
        let mut p_origins = Vec::new();
        let mut p_vectors = Vec::new();
        let mut p_colors = Vec::new();
        let cell = 8_usize.min(pw.min(ph)).max(4);
        let p_cols = pw / cell;
        let p_rows = ph / cell;
        for pr in 0..p_rows {
            for pc in 0..p_cols {
                let mut vx_sum = 0.0;
                let mut vy_sum = 0.0;
                let mut cnt = 0_u32;
                for dy in 0..cell {
                    let sy = usize::from(self.patch_roi.y_min) + pr * cell + dy;
                    for dx in 0..cell {
                        let sx = usize::from(self.patch_roi.x_min) + pc * cell + dx;
                        let gidx = sy
                            .checked_mul(w)
                            .and_then(|row| row.checked_add(sx))
                            .ok_or_else(|| {
                                "Patch cell overflows kinematics timestamp storage.".to_owned()
                            })?;
                        let t_on = *self.last_t_on.get(gidx).ok_or_else(|| {
                            "Patch cell exceeds kinematics timestamp storage.".to_owned()
                        })?;
                        let t_off = *self.last_t_off.get(gidx).ok_or_else(|| {
                            "Patch cell exceeds kinematics timestamp storage.".to_owned()
                        })?;
                        let (sae, stamp) = if t_on >= t_off {
                            (&self.last_t_on, t_on)
                        } else {
                            (&self.last_t_off, t_off)
                        };
                        if stamp > 0
                            && time_us.saturating_sub(stamp) <= 4_000
                            && let Some((vx, vy)) = estimate_sae_local_flow(
                                sae,
                                w,
                                self.geometry.height() as usize,
                                sx,
                                sy,
                                stamp,
                            )
                        {
                            vx_sum += vx;
                            vy_sum += vy;
                            cnt += 1;
                        }
                    }
                }
                if cnt >= 2 {
                    let vx = (vx_sum / f64::from(cnt)) as f32;
                    let vy = (vy_sum / f64::from(cnt)) as f32;
                    if vx.hypot(vy) >= 0.015 {
                        let mut dx = vx * (cell as f32 * 0.9);
                        let mut dy = vy * (cell as f32 * 0.9);
                        let len = dx.hypot(dy);
                        let cap = cell as f32 * 1.1;
                        if len > cap {
                            dx *= cap / len;
                            dy *= cap / len;
                        }
                        p_origins.push([
                            (pc * cell) as f32 + cell as f32 * 0.5,
                            (pr * cell) as f32 + cell as f32 * 0.5,
                        ]);
                        p_vectors.push([dx, dy]);
                        p_colors.push(direction_color(vy.atan2(vx)));
                    }
                }
            }
        }
        set_sensor_time(rec, time_us)?;
        if p_vectors.is_empty() {
            rec.log(
                "kinematics/frames_vs_events/event_native/vectors",
                &Arrows2D::clear_fields(),
            )
            .map_err(|error| format!("Cannot clear patch flow arrows: {error}"))?;
        } else {
            rec.log(
                "kinematics/frames_vs_events/event_native/vectors",
                &Arrows2D::from_vectors(p_vectors)
                    .with_origins(p_origins)
                    .with_colors(p_colors)
                    .with_radii([Radius::new_ui_points(1.5)])
                    .with_draw_order(20.0),
            )
            .map_err(|error| format!("Cannot log patch flow arrows: {error}"))?;
        }

        Ok(())
    }

    fn finish(&mut self, rec: &RecordingStream) -> Result<bool, String> {
        let Some(origin_us) = self.origin_us else {
            return Ok(false);
        };
        if let Some(bin_idx) = self.current_bin_index.take() {
            self.close_current_bin(bin_idx, origin_us);
        }
        if let Some(last_us) = self.last_us {
            self.emit_flow_frame(rec, last_us)?;
            self.frame_30fps.maybe_flush(
                rec,
                "kinematics/frames_vs_events/fps30",
                last_us.saturating_add(40_000),
                true,
            )?;
            self.frame_100fps.maybe_flush(
                rec,
                "kinematics/frames_vs_events/fps100",
                last_us.saturating_add(15_000),
                false,
            )?;
        }
        if self.bins.is_empty() {
            return Ok(false);
        }

        let dt_ms = self.bin_us as f64 / 1_000.0;
        let dt_s = self.bin_us as f64 / 1_000_000.0;
        let n = self.bins.len();
        let bin_times = self.bins.iter().map(|b| b.end_us).collect::<Vec<_>>();

        let total_khz = self
            .bins
            .iter()
            .map(|b| b.total_events as f64 / dt_s / 1_000.0)
            .collect::<Vec<_>>();
        let same_pol_khz = self
            .bins
            .iter()
            .map(|b| b.same_pol as f64 / dt_s / 1_000.0)
            .collect::<Vec<_>>();
        let speed_px_ms = self.bins.iter().map(|b| b.speed_px_ms).collect::<Vec<_>>();
        let vx_series = self.bins.iter().map(|b| b.vx_px_ms).collect::<Vec<_>>();
        let vy_series = self.bins.iter().map(|b| b.vy_px_ms).collect::<Vec<_>>();

        let (axis_ux, axis_uy) = dominant_motion_axis(&vx_series, &vy_series);
        let signed_axis_v = vx_series
            .iter()
            .zip(&vy_series)
            .map(|(&vx, &vy)| vx * axis_ux + vy * axis_uy)
            .collect::<Vec<_>>();

        let rate_deriv_khz_per_ms = savitzky_golay_derivative(&same_pol_khz, dt_ms);
        let dvx = savitzky_golay_derivative(&vx_series, dt_ms);
        let dvy = savitzky_golay_derivative(&vy_series, dt_ms);
        let flow_accel_px_per_ms2 = dvx
            .iter()
            .zip(&dvy)
            .map(|(&ax, &ay)| ax.hypot(ay))
            .collect::<Vec<_>>();

        let boiling_series = self
            .bins
            .iter()
            .map(|b| b.zncc_c_max.map_or(0.0, |c| 1.0 - c.clamp(0.0, 1.0)))
            .collect::<Vec<_>>();
        let boiling_rate_per_ms = savitzky_golay_derivative(&boiling_series, dt_ms);

        let mean_signed_v = signed_axis_v.iter().sum::<f64>() / n as f64;
        let mut displacement_px = Vec::with_capacity(n);
        let mut disp_acc = 0.0;
        for &v in &signed_axis_v {
            disp_acc += (v - mean_signed_v) * dt_ms;
            displacement_px.push(disp_acc);
        }
        let disp_mean = displacement_px.iter().sum::<f64>() / n as f64;
        for d in &mut displacement_px {
            *d -= disp_mean;
        }
        let displacement_env_px = displacement_px.iter().map(|d| d.abs()).collect::<Vec<_>>();

        let coherence_r = self.bins.iter().map(|b| b.coherence_r).collect::<Vec<_>>();
        let divergence = self
            .bins
            .iter()
            .map(|b| b.divergence_per_ms)
            .collect::<Vec<_>>();
        let curl = self.bins.iter().map(|b| b.curl_per_ms).collect::<Vec<_>>();

        log_scalar_column(rec, "kinematics/rates/total_khz", &bin_times, &total_khz)?;
        log_scalar_column(
            rec,
            "kinematics/rates/same_pol_khz",
            &bin_times,
            &same_pol_khz,
        )?;
        log_scalar_column(
            rec,
            "kinematics/velocity/speed_px_per_ms",
            &bin_times,
            &speed_px_ms,
        )?;
        log_scalar_column(
            rec,
            "kinematics/velocity/signed_axis_px_per_ms",
            &bin_times,
            &signed_axis_v,
        )?;
        let (zncc_times, zncc_speeds): (Vec<u64>, Vec<f64>) = self
            .bins
            .iter()
            .filter_map(|b| b.zncc_speed_px_ms.map(|s| (b.end_us, s)))
            .unzip();
        if !zncc_times.is_empty() {
            log_scalar_column(
                rec,
                "kinematics/velocity/zncc_speed_px_per_ms",
                &zncc_times,
                &zncc_speeds,
            )?;
        }
        log_scalar_column(
            rec,
            "kinematics/derivatives/rate_deriv_khz_per_ms",
            &bin_times,
            &rate_deriv_khz_per_ms,
        )?;
        log_scalar_column(
            rec,
            "kinematics/kinematic_deriv/flow_accel_px_per_ms2",
            &bin_times,
            &flow_accel_px_per_ms2,
        )?;
        log_scalar_column(
            rec,
            "kinematics/kinematic_deriv/boiling_rate_per_ms",
            &bin_times,
            &boiling_rate_per_ms,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/amplitude/displacement_px",
            &bin_times,
            &displacement_px,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/amplitude/displacement_env_px",
            &bin_times,
            &displacement_env_px,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/modes/coherence_r",
            &bin_times,
            &coherence_r,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/modes/boiling_index",
            &bin_times,
            &boiling_series,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/field_ops/divergence_per_ms",
            &bin_times,
            &divergence,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/field_ops/curl_per_ms",
            &bin_times,
            &curl,
        )?;

        let spatial_summary = self.log_spatial_distribution(rec, axis_ux, axis_uy)?;
        let collapse_summary = self.log_frame_collapse_plot(rec, origin_us)?;
        let spectral_summary =
            self.log_spectrograms_and_frequency(rec, &bin_times, &total_khz, &signed_axis_v, dt_s)?;

        let peak_speed = speed_px_ms.iter().copied().fold(0.0_f64, f64::max);
        let peak_accel = flow_accel_px_per_ms2
            .iter()
            .copied()
            .fold(0.0_f64, f64::max);
        let peak_disp_px = displacement_env_px.iter().copied().fold(0.0_f64, f64::max);
        let rms_disp_px = (displacement_px.iter().map(|d| d * d).sum::<f64>() / n as f64).sqrt();
        let active_bins = self
            .bins
            .iter()
            .filter(|b| b.flow_samples >= 8)
            .collect::<Vec<_>>();
        let mean_coherence = if active_bins.is_empty() {
            0.0
        } else {
            active_bins.iter().map(|b| b.coherence_r).sum::<f64>() / active_bins.len() as f64
        };
        let active_zncc = self
            .bins
            .iter()
            .filter_map(|b| b.zncc_c_max)
            .collect::<Vec<_>>();
        let mean_c_max = if active_zncc.is_empty() {
            None
        } else {
            Some(active_zncc.iter().sum::<f64>() / active_zncc.len() as f64)
        };
        let mean_boiling = mean_c_max.map(|c| 1.0 - c.clamp(0.0, 1.0));
        let mean_abs_div = if active_bins.is_empty() {
            0.0
        } else {
            active_bins
                .iter()
                .map(|b| b.divergence_per_ms.abs())
                .sum::<f64>()
                / active_bins.len() as f64
        };
        let mean_abs_curl = if active_bins.is_empty() {
            0.0
        } else {
            active_bins.iter().map(|b| b.curl_per_ms.abs()).sum::<f64>() / active_bins.len() as f64
        };
        let same_pol_pct = if self.total_same_pol + self.total_opp_pol > 0 {
            100.0 * self.total_same_pol as f64 / (self.total_same_pol + self.total_opp_pol) as f64
        } else {
            0.0
        };
        let axis_deg = axis_uy.atan2(axis_ux).to_degrees();
        let boiling_text = mean_boiling.map_or_else(
            || "unavailable (insufficient active patch density)".to_owned(),
            |b| format!("{b:.3} (mean ZNCC c_max={:.3})", 1.0 - b),
        );

        rec.log_static(
            "kinematics/motion/summary",
            &TextLog::new(format!(
                "Speckle Kinematics & Motion Summary · bin={} us ({n} bins, fs={:.0} Hz, Nyquist={:.0} Hz) · region={} · patch={} · events={} · triggers={} · same-polarity continuity={:.1}% · dominant flow axis={:.1} deg · peak speed={:.3} px/ms · peak flow accel={:.4} px/ms^2 · optical displacement peak={:.2} px (RMS={:.2} px) · directional coherence R={:.3} · boiling index={boiling_text} · mean |div|={:.5}/ms · mean |curl|={:.5}/ms · {spectral_summary} · {spatial_summary} · {collapse_summary} · Evidence boundary: optical speckle kinematics only; calibrated force in Newtons requires synchronized force/torque ground truth, and oblique opposite-side camera viewing projects axial normal bulging into parallel shift. Original MCAP unchanged.",
                self.bin_us,
                1.0 / dt_s,
                0.5 / dt_s,
                self.analysis_region.format_compact(),
                self.patch_roi.format_compact(),
                self.total_events_in_region,
                self.triggers.len(),
                same_pol_pct,
                axis_deg,
                peak_speed,
                peak_accel,
                peak_disp_px,
                rms_disp_px,
                mean_coherence,
                mean_abs_div,
                mean_abs_curl,
            )),
        )
        .map_err(|error| format!("Cannot log kinematics motion summary: {error}"))?;
        Ok(true)
    }

    fn log_spatial_distribution(
        &self,
        rec: &RecordingStream,
        axis_ux: f64,
        axis_uy: f64,
    ) -> Result<String, String> {
        let len = self.surface_w * self.surface_h;
        let max_same = self.surface_same.iter().copied().max().unwrap_or(0);
        let denom = (f64::from(max_same) + 1.0).ln();
        let mut rgb = Vec::with_capacity(len * 3);
        let mut w_sum = 0.0;
        let mut sx = 0.0;
        let mut sy = 0.0;
        let mut sxx = 0.0;
        let mut syy = 0.0;
        let mut sxy = 0.0;

        for y in 0..self.surface_h {
            for x in 0..self.surface_w {
                let idx = y
                    .checked_mul(self.surface_w)
                    .and_then(|row| row.checked_add(x))
                    .ok_or_else(|| {
                        "Spatial cell overflows kinematics surface storage.".to_owned()
                    })?;
                let same = *self.surface_same.get(idx).ok_or_else(|| {
                    "Spatial cell exceeds kinematics surface storage.".to_owned()
                })?;
                let opp = *self.surface_opp.get(idx).ok_or_else(|| {
                    "Spatial cell exceeds kinematics surface storage.".to_owned()
                })?;
                let trans = u64::from(same) + u64::from(opp);
                let total = *self.surface_total.get(idx).ok_or_else(|| {
                    "Spatial cell exceeds kinematics surface storage.".to_owned()
                })?;
                if total == 0 {
                    rgb.extend_from_slice(&[12, 16, 24]);
                    continue;
                }
                let p_same = if trans >= 4 {
                    f64::from(same) / trans as f64
                } else {
                    0.0
                };
                let intensity = if denom > 0.0 {
                    ((f64::from(same) + 1.0).ln() / denom).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let coherent_weight = ((p_same - 0.18).max(0.0) / 0.62).clamp(0.0, 1.0);
                let val = (0.25 * intensity + 0.75 * intensity * coherent_weight).clamp(0.0, 1.0);
                let [r, g, b] = thermal_palette(val);
                rgb.extend_from_slice(&[r, g, b]);

                let weight = f64::from(same) * coherent_weight;
                if weight > 0.0 {
                    let fx = x as f64;
                    let fy = y as f64;
                    w_sum += weight;
                    sx += weight * fx;
                    sy += weight * fy;
                    sxx += weight * fx * fx;
                    syy += weight * fy * fy;
                    sxy += weight * fx * fy;
                }
            }
        }
        rec.log_static(
            "kinematics/spatial/distribution",
            &Image::from_rgb24(rgb, [self.surface_w as u32, self.surface_h as u32])
                .with_draw_order(0.0),
        )
        .map_err(|error| format!("Cannot log kinematics spatial distribution: {error}"))?;

        if w_sum > 10.0 {
            let cx = sx / w_sum;
            let cy = sy / w_sum;
            let var_x = (sxx / w_sum - cx * cx).max(0.25);
            let var_y = (syy / w_sum - cy * cy).max(0.25);
            let cov_xy = sxy / w_sum - cx * cy;
            let trace = var_x + var_y;
            let diff = ((var_x - var_y) * (var_x - var_y) + 4.0 * cov_xy * cov_xy).sqrt();
            let lam1 = ((trace + diff) * 0.5).max(0.25);
            let lam2 = ((trace - diff) * 0.5).max(0.25);
            let theta = 0.5 * (2.0 * cov_xy).atan2(var_x - var_y);
            let rx = 2.0 * lam1.sqrt();
            let ry = 2.0 * lam2.sqrt();
            let ct = theta.cos();
            let st = theta.sin();
            let mut ellipse = Vec::with_capacity(49);
            for step in 0..=48 {
                let phi = 2.0 * PI * step as f64 / 48.0;
                let ex = rx * phi.cos();
                let ey = ry * phi.sin();
                ellipse.push([
                    (cx + ex * ct - ey * st) as f32,
                    (cy + ex * st + ey * ct) as f32,
                ]);
            }
            let axis_len = rx
                .max(12.0)
                .min((self.surface_w.min(self.surface_h) as f64) * 0.45);
            let axis_line = vec![
                [
                    (cx - axis_ux * axis_len) as f32,
                    (cy - axis_uy * axis_len) as f32,
                ],
                [
                    (cx + axis_ux * axis_len) as f32,
                    (cy + axis_uy * axis_len) as f32,
                ],
            ];
            rec.log_static(
                "kinematics/spatial/ellipse",
                &LineStrips2D::new([ellipse, axis_line])
                    .with_colors([
                        Color::from_rgb(90, 235, 195),
                        Color::from_rgb(255, 240, 120),
                    ])
                    .with_radii([Radius::new_ui_points(1.8)])
                    .with_draw_order(20.0),
            )
            .map_err(|error| format!("Cannot log spatial footprint ellipse: {error}"))?;
            let sensor_cx =
                f64::from(self.analysis_region.x_min) + cx * f64::from(self.surface_scale);
            let sensor_cy =
                f64::from(self.analysis_region.y_min) + cy * f64::from(self.surface_scale);
            let spread_major_px = lam1.sqrt() * f64::from(self.surface_scale);
            let spread_minor_px = lam2.sqrt() * f64::from(self.surface_scale);
            let anisotropy = (lam1 - lam2) / (lam1 + lam2);
            return Ok(format!(
                "beam-normalised coherent footprint centroid=({sensor_cx:.1},{sensor_cy:.1}) px spread=({spread_major_px:.1}x{spread_minor_px:.1} px, anisotropy={anisotropy:.2})"
            ));
        }
        Ok("spatial footprint unavailable (insufficient coherent events)".to_owned())
    }

    fn log_frame_collapse_plot(
        &self,
        rec: &RecordingStream,
        origin_us: u64,
    ) -> Result<String, String> {
        let mut strips: Vec<Vec<[f32; 2]>> = Vec::new();
        let mut strip_colors: Vec<Color> = Vec::new();
        strips.push(vec![[0.0, 0.0], [65.0, 0.0]]);
        strip_colors.push(Color::from_rgb(120, 132, 152));
        strips.push(vec![[0.0, -17.5], [65.0, -17.5]]);
        strip_colors.push(Color::from_rgb(56, 68, 86));
        strips.push(vec![[0.0, 17.5], [65.0, 17.5]]);
        strip_colors.push(Color::from_rgb(56, 68, 86));
        strips.push(vec![[0.0, -40.0], [0.0, 40.0]]);
        strip_colors.push(Color::from_rgb(90, 100, 118));

        let mut points = vec![[-1.5, -35.0], [-1.5, 0.0], [-1.5, 35.0]];
        let mut point_colors = vec![
            Color::from_rgb(130, 145, 165),
            Color::from_rgb(130, 145, 165),
            Color::from_rgb(130, 145, 165),
        ];
        let mut labels = vec!["r=+1".to_owned(), "r=0".to_owned(), "r=-1".to_owned()];
        let mut curve = Vec::new();
        let mut summary_parts = Vec::new();

        for (index, tracker) in self.scale_trackers.iter().enumerate() {
            let x = 6.0 + index as f32 * 10.0;
            if let Some(r) = tracker.mean_r() {
                let y = -(r.clamp(-1.0, 1.0) as f32) * 35.0;
                let color = if r >= 0.05 {
                    Color::from_rgb(72, 228, 175)
                } else if r <= -0.05 {
                    Color::from_rgb(255, 110, 85)
                } else {
                    Color::from_rgb(255, 200, 75)
                };
                strips.push(vec![[x, 0.0], [x, y]]);
                strip_colors.push(color);
                curve.push([x, y]);
                points.push([x, y]);
                point_colors.push(color);
                labels.push(format!("{}ms: {:+.2}", tracker.window_ms, r));
                summary_parts.push(format!("{}ms={:+.3}", tracker.window_ms, r));
            } else {
                points.push([x, 0.0]);
                point_colors.push(Color::from_rgb(110, 120, 136));
                labels.push(format!("{}ms: n/a", tracker.window_ms));
                summary_parts.push(format!("{}ms=n/a", tracker.window_ms));
            }
        }
        if curve.len() >= 2 {
            strips.push(curve);
            strip_colors.push(Color::from_rgb(160, 210, 255));
        }

        rec.log_static(
            "kinematics/frames_vs_events/collapse/axes",
            &LineStrips2D::new(strips)
                .with_colors(strip_colors)
                .with_radii([Radius::new_ui_points(2.0)])
                .with_draw_order(5.0),
        )
        .map_err(|error| format!("Cannot log frame collapse plot axes: {error}"))?;
        rec.log_static(
            "kinematics/frames_vs_events/collapse/points",
            &Points2D::new(points)
                .with_colors(point_colors)
                .with_labels(labels)
                .with_radii([Radius::new_ui_points(4.5)])
                .with_draw_order(15.0),
        )
        .map_err(|error| format!("Cannot log frame collapse points: {error}"))?;

        let duration_s = self
            .last_us
            .unwrap_or(origin_us)
            .saturating_sub(origin_us)
            .max(1) as f64
            / 1_000_000.0;
        let evs_rate_mevs = self.total_events_in_region as f64 / duration_s / 1_000_000.0;
        let evs_raw_mb_s = evs_rate_mevs * 4.0;
        let frame_1000fps_mb_s =
            f64::from(self.geometry.width()) * f64::from(self.geometry.height()) * 1000.0
                / 1_000_000.0;
        let bw_ratio = if evs_raw_mb_s > 1e-6 {
            frame_1000fps_mb_s / evs_raw_mb_s
        } else {
            0.0
        };
        let same_pol_pct = if self.total_same_pol + self.total_opp_pol > 0 {
            100.0 * self.total_same_pol as f64 / (self.total_same_pol + self.total_opp_pol) as f64
        } else {
            0.0
        };
        let table = summary_parts.join(", ");
        rec.log_static(
            "kinematics/frames_vs_events/summary",
            &TextLog::new(format!(
                "Why Not Frames? · Inter-slice zero-lag correlation r(Δt) on {}x{} patch {}: {table} · Positive r (green, upward) means speckle grains still overlap between consecutive windows; r <= 0 (coral, downward) means grains travelled past their diameter within one frame window and washed out/inverted. · Same-polarity continuity={same_pol_pct:.1}% (static shot noise ~13%, coherent moving speckles >40%). · Bandwidth: EVK4 stream {:.2} Mev/s (~{evs_raw_mb_s:.1} MB/s raw 4B/ev) vs 1000 fps full-frame {}x{} grayscale ({frame_1000fps_mb_s:.1} MB/s -> {:.1}x denser) while preserving microsecond event timing and zero motion blur.",
                self.patch_roi.width_px(),
                self.patch_roi.height_px(),
                self.patch_roi.format_compact(),
                evs_rate_mevs,
                self.geometry.width(),
                self.geometry.height(),
                bw_ratio
            )),
        )
        .map_err(|error| format!("Cannot log frames-vs-events summary: {error}"))?;
        Ok(format!("frame collapse r(Δt)=[{table}]"))
    }

    fn log_spectrograms_and_frequency(
        &self,
        rec: &RecordingStream,
        bin_times: &[u64],
        unsigned_series: &[f64],
        signed_series: &[f64],
        dt_s: f64,
    ) -> Result<String, String> {
        let n = unsigned_series.len();
        let n_fft = choose_fft_len(n);
        if n_fft == 0 {
            return Ok("spectral analysis unavailable (interval too short)".to_owned());
        }
        let fs_hz = 1.0 / dt_s;
        let freq_bins = n_fft / 2;
        let cols = n.clamp(1, SPECTROGRAM_MAX_COLS);
        let col_centers = (0..cols)
            .map(|c| {
                if cols <= 1 {
                    0
                } else {
                    c * (n - 1) / (cols - 1)
                }
            })
            .collect::<Vec<_>>();

        let unsigned_stft = compute_stft(unsigned_series, &col_centers, n_fft, fs_hz)?;
        let signed_stft = compute_stft(signed_series, &col_centers, n_fft, fs_hz)?;

        let last_bin = bin_times.len().saturating_sub(1);
        let col_times = col_centers
            .iter()
            .map(|&center| {
                bin_times
                    .get(center.min(last_bin))
                    .copied()
                    .ok_or_else(|| {
                        "Spectrogram column center exceeds kinematic bin storage.".to_owned()
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;

        log_spectrogram_entity(
            rec,
            "kinematics/spectrum/unsigned",
            &unsigned_stft.power_grid,
            cols,
            freq_bins,
            fs_hz,
            &col_times,
            &self.triggers,
        )?;
        log_spectrogram_entity(
            rec,
            "kinematics/spectrum/signed",
            &signed_stft.power_grid,
            cols,
            freq_bins,
            fs_hz,
            &col_times,
            &self.triggers,
        )?;

        log_scalar_column(
            rec,
            "kinematics/motion/frequency/unsigned_f_hz",
            &col_times,
            &unsigned_stft.dominant_hz,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/frequency/signed_f0_hz",
            &col_times,
            &signed_stft.dominant_hz,
        )?;
        log_scalar_column(
            rec,
            "kinematics/motion/modes/vibration_ratio",
            &col_times,
            &signed_stft.vibration_ratio,
        )?;

        let global_unsigned = global_spectrum_stats(unsigned_series, fs_hz);
        let global_signed = global_spectrum_stats(signed_series, fs_hz);
        let mean_vib_ratio = signed_stft.vibration_ratio.iter().sum::<f64>()
            / signed_stft.vibration_ratio.len().max(1) as f64;
        let mains_snrs = MAINS_FREQS_HZ
            .iter()
            .map(|&f| {
                let snr = band_snr(&global_unsigned, f, 2.0);
                format!("{f:.0}Hz:{snr:.1}x")
            })
            .collect::<Vec<_>>()
            .join(" ");

        Ok(format!(
            "global spectral peak signed_f0={:.2} Hz vs unsigned_peak={:.2} Hz (expect 2*f0 for oscillating stroke) · vibration_15_500Hz_share={:.1}% · mains_SNR=[{mains_snrs}]",
            global_signed.peak_hz,
            global_unsigned.peak_hz,
            mean_vib_ratio * 100.0
        ))
    }
}

pub(super) enum KinematicsSession {
    Pending {
        explicit_roi: Option<SpatialRoi>,
        duration_us: u64,
        events_total_estimate: Option<u64>,
    },
    Active(Box<KinematicsEngine>),
    Disabled,
    Finished(Option<KinematicsBlueprintInfo>),
}

impl KinematicsSession {
    pub(super) fn new(
        explicit_roi: Option<SpatialRoi>,
        duration_us: u64,
        events_total_estimate: Option<u64>,
    ) -> Self {
        Self::Pending {
            explicit_roi,
            duration_us,
            events_total_estimate,
        }
    }

    pub(super) fn ensure_geometry(
        &mut self,
        rec: &RecordingStream,
        geometry: DeviceGeometry,
    ) -> Result<(), String> {
        match self {
            Self::Pending {
                explicit_roi,
                duration_us,
                events_total_estimate,
            } => {
                match KinematicsEngine::new(
                    geometry,
                    *explicit_roi,
                    *duration_us,
                    *events_total_estimate,
                )? {
                    Some(engine) => {
                        engine.configure(rec)?;
                        *self = Self::Active(Box::new(engine));
                    }
                    None => {
                        *self = Self::Disabled;
                    }
                }
                Ok(())
            }
            Self::Active(_) | Self::Disabled => Ok(()),
            Self::Finished(_) => {
                Err("Kinematics session already finished before geometry setup.".into())
            }
        }
    }

    pub(super) fn blueprint_info(&self) -> Option<KinematicsBlueprintInfo> {
        match self {
            Self::Active(engine) => Some(engine.blueprint_info()),
            Self::Finished(info) => *info,
            Self::Pending { .. } | Self::Disabled => None,
        }
    }

    pub(super) fn receive_event(
        &mut self,
        rec: &RecordingStream,
        event: NativeEvent,
    ) -> Result<(), String> {
        match self {
            Self::Active(engine) => engine.receive_event(rec, event),
            Self::Pending { .. } | Self::Disabled => Ok(()),
            Self::Finished(_) => {
                Err("Cannot feed events into a finished kinematics session.".into())
            }
        }
    }

    pub(super) fn receive_trigger(&mut self, trigger: NativeTrigger) -> Result<(), String> {
        match self {
            Self::Active(engine) => {
                engine.receive_trigger(trigger);
                Ok(())
            }
            Self::Pending { .. } | Self::Disabled => Ok(()),
            Self::Finished(_) => {
                Err("Cannot feed triggers into a finished kinematics session.".into())
            }
        }
    }

    pub(super) fn finish(&mut self, rec: &RecordingStream) -> Result<bool, String> {
        let info = self.blueprint_info();
        match std::mem::replace(self, Self::Finished(info)) {
            Self::Active(mut engine) => engine.finish(rec),
            Self::Pending { .. } | Self::Disabled => Ok(false),
            Self::Finished(_) => Err("Kinematics session cannot be finished twice.".into()),
        }
    }
}

fn choose_bin_us(span_us: u64) -> u64 {
    if span_us <= MAX_KINEMATIC_BINS * BASE_BIN_US {
        return BASE_BIN_US;
    }
    for candidate in [2_000_u64, 5_000, 10_000, 20_000, 50_000] {
        if span_us / candidate <= MAX_KINEMATIC_BINS {
            return candidate;
        }
    }
    span_us.div_ceil(MAX_KINEMATIC_BINS).max(BASE_BIN_US)
}

fn choose_patch_roi(region: SpatialRoi) -> SpatialRoi {
    let rw = region.width_px() as u16;
    let rh = region.height_px() as u16;
    let pw = rw.min(PATCH_MAX_DIM);
    let ph = rh.min(PATCH_MAX_DIM);
    let x0 = region.x_min + (rw - pw) / 2;
    let y0 = region.y_min + (rh - ph) / 2;
    SpatialRoi::new(x0, y0, x0 + pw, y0 + ph).unwrap_or(region)
}

fn choose_tile_grid(width: u32, height: u32) -> (usize, usize) {
    let cols = if width >= 640 {
        16
    } else if width >= 128 {
        8
    } else {
        (width as usize / 8).clamp(2, 8)
    };
    let rows = if height >= 360 {
        9
    } else if height >= 96 {
        6
    } else {
        (height as usize / 8).clamp(2, 8)
    };
    (cols, rows)
}

fn fit_sae_plane(samples: &[(u64, f64, f64)], min_r2: f64) -> Option<(f64, f64, f64)> {
    let count = samples.len();
    if count < SAE_MIN_NEIGHBORS {
        return None;
    }
    let mut any_older = false;
    let mut sx = 0.0;
    let mut sy = 0.0;
    let mut st = 0.0;
    for &(age_us, dx, dy) in samples {
        if age_us > 0 {
            any_older = true;
        }
        sx += dx;
        sy += dy;
        st += -(age_us as f64) / 1_000.0;
    }
    if !any_older {
        return None;
    }
    let inv_n = 1.0 / count as f64;
    let mx = sx * inv_n;
    let my = sy * inv_n;
    let mt = st * inv_n;

    let mut sxx = 0.0;
    let mut syy = 0.0;
    let mut sxy = 0.0;
    let mut sxt = 0.0;
    let mut syt = 0.0;
    let mut sst = 0.0;
    for &(age_us, x, y) in samples {
        let dx = x - mx;
        let dy = y - my;
        let dt = -(age_us as f64) / 1_000.0 - mt;
        sxx += dx * dx;
        syy += dy * dy;
        sxy += dx * dy;
        sxt += dx * dt;
        syt += dy * dt;
        sst += dt * dt;
    }
    if sst <= 1e-12 {
        return None;
    }
    let det = sxx * syy - sxy * sxy;
    if det.abs() <= 1e-9 {
        return None;
    }
    let a = (syy * sxt - sxy * syt) / det;
    let b = (sxx * syt - sxy * sxt) / det;

    let mut ss_res = 0.0;
    for &(age_us, x, y) in samples {
        let t = -(age_us as f64) / 1_000.0;
        let pred = mt + a * (x - mx) + b * (y - my);
        let err = t - pred;
        ss_res += err * err;
    }
    let r2 = 1.0 - ss_res / sst;
    if r2 < min_r2 {
        return None;
    }
    let g2 = a * a + b * b;
    if g2 <= 1e-10 {
        return None;
    }
    let vx = a / g2;
    let vy = b / g2;
    let speed = vx.hypot(vy);
    if !(SAE_MIN_SPEED_PX_PER_MS..=SAE_MAX_SPEED_PX_PER_MS).contains(&speed) {
        return None;
    }
    Some((vx, vy, r2))
}

fn estimate_sae_local_flow(
    sae: &[u64],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    t_us: u64,
) -> Option<(f64, f64)> {
    if x == 0 || y == 0 || x + 1 >= width || y + 1 >= height {
        return None;
    }
    let mut samples = [(0_u64, 0.0_f64, 0.0_f64); 9];
    let mut count = 0_usize;

    for dy in -1_isize..=1 {
        let ny = (y as isize + dy) as usize;
        let row = ny * width;
        for dx in -1_isize..=1 {
            let nx = (x as isize + dx) as usize;
            let stamp = *sae.get(row + nx)?;
            if stamp == 0 || stamp > t_us {
                continue;
            }
            let age = t_us - stamp;
            if age > SAE_MAX_AGE_US {
                continue;
            }
            let slot = samples.get_mut(count)?;
            *slot = (age, dx as f64, dy as f64);
            count += 1;
        }
    }
    if count < SAE_MIN_NEIGHBORS {
        return None;
    }
    let sample_slice = samples.get(..count)?;
    let full = fit_sae_plane(sample_slice, SAE_MIN_R2);
    if let Some((vx, vy, r2)) = full
        && (r2 >= 0.80 || count <= SAE_TRIMMED_NEIGHBORS)
    {
        return Some((vx, vy));
    }
    if count > SAE_TRIMMED_NEIGHBORS {
        let sort_slice = samples.get_mut(..count)?;
        sort_slice.sort_by_key(|sample| sample.0);
        let trimmed_slice = samples.get(..SAE_TRIMMED_NEIGHBORS)?;
        let trimmed = fit_sae_plane(trimmed_slice, SAE_TRIMMED_MIN_R2);
        return match (full, trimmed) {
            (Some((fvx, fvy, fr2)), Some((tvx, tvy, tr2))) => {
                if tr2 > fr2 {
                    Some((tvx, tvy))
                } else {
                    Some((fvx, fvy))
                }
            }
            (Some((vx, vy, _)), None) | (None, Some((vx, vy, _))) => Some((vx, vy)),
            (None, None) => None,
        };
    }
    full.map(|(vx, vy, _)| (vx, vy))
}

fn zero_lag_zncc_i32(a: &[i32], b: &[i32]) -> Option<f64> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let n = a.len() as f64;
    let mean_a = a.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    let mean_b = b.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    let mut num = 0.0;
    let mut da2 = 0.0;
    let mut db2 = 0.0;
    for (&va, &vb) in a.iter().zip(b.iter()) {
        let da = f64::from(va) - mean_a;
        let db = f64::from(vb) - mean_b;
        num += da * db;
        da2 += da * da;
        db2 += db * db;
    }
    let denom = (da2 * db2).sqrt();
    if denom <= 1e-9 {
        return None;
    }
    Some((num / denom).clamp(-1.0, 1.0))
}

fn compute_patch_zncc(
    prev: &[i32],
    curr: &[i32],
    width: usize,
    height: usize,
    dt_ms: f64,
) -> Option<(f64, f64)> {
    let active_prev = prev.iter().filter(|&&v| v != 0).count();
    let active_curr = curr.iter().filter(|&&v| v != 0).count();
    if active_prev < ZNCC_MIN_ACTIVE_PIXELS || active_curr < ZNCC_MIN_ACTIVE_PIXELS {
        return None;
    }
    let rad = ZNCC_SHIFT_RADIUS
        .min((width as i32 / 4).max(1))
        .min((height as i32 / 4).max(1));
    let mut best_c = f64::NEG_INFINITY;
    let mut best_dx = 0_i32;
    let mut best_dy = 0_i32;

    for dy in -rad..=rad {
        for dx in -rad..=rad {
            let x0 = (-dx).max(0) as usize;
            let x1 = (width as i32 - dx).min(width as i32) as usize;
            let y0 = (-dy).max(0) as usize;
            let y1 = (height as i32 - dy).min(height as i32) as usize;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let count = ((x1 - x0) * (y1 - y0)) as f64;
            let mut sum_a = 0_i64;
            let mut sum_b = 0_i64;
            let mut sum_aa = 0_i64;
            let mut sum_bb = 0_i64;
            let mut sum_ab = 0_i64;
            for y in y0..y1 {
                let py = y * width;
                let cy = (y as i32 + dy) as usize * width;
                for x in x0..x1 {
                    let va = i64::from(*prev.get(py + x)?);
                    let vb = i64::from(*curr.get(cy + (x as i32 + dx) as usize)?);
                    sum_a += va;
                    sum_b += vb;
                    sum_aa += va * va;
                    sum_bb += vb * vb;
                    sum_ab += va * vb;
                }
            }
            let sa = sum_a as f64;
            let sb = sum_b as f64;
            let num = sum_ab as f64 - sa * sb / count;
            let var_a = (sum_aa as f64 - sa * sa / count).max(0.0);
            let var_b = (sum_bb as f64 - sb * sb / count).max(0.0);
            let denom = (var_a * var_b).sqrt();
            if denom <= 1e-9 {
                continue;
            }
            let c = (num / denom).clamp(-1.0, 1.0);
            if c > best_c {
                best_c = c;
                best_dx = dx;
                best_dy = dy;
            }
        }
    }
    if !best_c.is_finite() {
        return None;
    }
    let vx = f64::from(best_dx) / dt_ms.max(0.1);
    let vy = f64::from(best_dy) / dt_ms.max(0.1);
    Some((best_c, vx.hypot(vy)))
}

fn compute_field_div_curl(
    tiles: &[TileVector],
    cols: usize,
    rows: usize,
    tile_w_px: f64,
    tile_h_px: f64,
) -> (f64, f64) {
    if cols < 3 || rows < 3 {
        return (0.0, 0.0);
    }
    let mut div_sum = 0.0;
    let mut curl_sum = 0.0;
    let mut count = 0_u64;
    let inv_2dx = 0.5 / tile_w_px.max(1.0);
    let inv_2dy = 0.5 / tile_h_px.max(1.0);
    for r in 1..(rows - 1) {
        for c in 1..(cols - 1) {
            let (Some(left), Some(right), Some(up), Some(down)) = (
                tiles.get(r * cols + (c - 1)),
                tiles.get(r * cols + (c + 1)),
                tiles.get((r - 1) * cols + c),
                tiles.get((r + 1) * cols + c),
            ) else {
                continue;
            };
            if left.count > 0 && right.count > 0 && up.count > 0 && down.count > 0 {
                let dvx_dx = (right.vx - left.vx) * inv_2dx;
                let dvy_dy = (down.vy - up.vy) * inv_2dy;
                let dvy_dx = (right.vy - left.vy) * inv_2dx;
                let dvx_dy = (down.vx - up.vx) * inv_2dy;
                div_sum += dvx_dx + dvy_dy;
                curl_sum += dvy_dx - dvx_dy;
                count += 1;
            }
        }
    }
    if count == 0 {
        (0.0, 0.0)
    } else {
        (div_sum / count as f64, curl_sum / count as f64)
    }
}

fn dominant_motion_axis(vx: &[f64], vy: &[f64]) -> (f64, f64) {
    let mut sxx = 0.0;
    let mut syy = 0.0;
    let mut sxy = 0.0;
    for (&x, &y) in vx.iter().zip(vy.iter()) {
        sxx += x * x;
        syy += y * y;
        sxy += x * y;
    }
    if sxx + syy <= 1e-12 {
        return (1.0, 0.0);
    }
    let theta = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    (theta.cos(), theta.sin())
}

fn savitzky_golay_derivative(series: &[f64], dt_ms: f64) -> Vec<f64> {
    let n = series.len();
    let mut out = vec![0.0; n];
    if n < 2 || dt_ms <= 0.0 {
        return out;
    }
    if n < 5 {
        let Some(&first) = series.first() else {
            return Vec::new();
        };
        let Some(&last) = series.last() else {
            return Vec::new();
        };
        let previous_values = std::iter::once(first).chain(series.iter().copied().take(n - 1));
        let next_values = series.iter().copied().skip(1).chain(std::iter::once(last));
        for (i, (slot, (previous, next))) in out
            .iter_mut()
            .zip(previous_values.zip(next_values))
            .enumerate()
        {
            let span = if i == 0 || i + 1 == n {
                dt_ms
            } else {
                2.0 * dt_ms
            };
            *slot = (next - previous) / span;
        }
        return out;
    }
    let scale = 1.0 / (10.0 * dt_ms);
    let Some(&first) = series.first() else {
        return Vec::new();
    };
    let Some(&second) = series.get(1) else {
        return Vec::new();
    };
    let Some(&third) = series.get(2) else {
        return Vec::new();
    };
    let Some(first_out) = out.first_mut() else {
        return Vec::new();
    };
    *first_out = (second - first) / dt_ms;
    let Some(second_out) = out.get_mut(1) else {
        return Vec::new();
    };
    *second_out = (third - first) / (2.0 * dt_ms);
    for (window, slot) in series.windows(5).zip(out.iter_mut().skip(2).take(n - 4)) {
        let (Some(&s0), Some(&s1), Some(&s3), Some(&s4)) = (
            window.first(),
            window.get(1),
            window.get(3),
            window.get(4),
        ) else {
            return Vec::new();
        };
        *slot = (-2.0 * s0 - s1 + s3 + 2.0 * s4) * scale;
    }
    let Some(&last) = series.get(n - 1) else {
        return Vec::new();
    };
    let Some(&before_last) = series.get(n - 2) else {
        return Vec::new();
    };
    let Some(&third_last) = series.get(n - 3) else {
        return Vec::new();
    };
    let Some(second_last_out) = out.get_mut(n - 2) else {
        return Vec::new();
    };
    *second_last_out = (last - third_last) / (2.0 * dt_ms);
    let Some(last_out) = out.get_mut(n - 1) else {
        return Vec::new();
    };
    *last_out = (last - before_last) / dt_ms;
    out
}

fn choose_fft_len(n: usize) -> usize {
    for &candidate in &[256_usize, 128, 64, 32, 16] {
        if n >= candidate {
            return candidate;
        }
    }
    0
}

fn fft_radix2(buf: &mut [(f64, f64)]) {
    let n = buf.len();
    if n <= 1 || !n.is_power_of_two() {
        return;
    }
    let mut j = 0_usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            buf.swap(i, j);
        }
    }
    let mut len = 2_usize;
    while len <= n {
        let half = len >> 1;
        let angle = -2.0 * PI / len as f64;
        let wlen = (angle.cos(), angle.sin());
        for block in buf.chunks_exact_mut(len) {
            let Some((left, right)) = block.split_at_mut_checked(half) else {
                return;
            };
            let mut w = (1.0_f64, 0.0_f64);
            for (u_slot, t_slot) in left.iter_mut().zip(right.iter_mut()) {
                let u = *u_slot;
                let t = *t_slot;
                let v = (t.0 * w.0 - t.1 * w.1, t.0 * w.1 + t.1 * w.0);
                *u_slot = (u.0 + v.0, u.1 + v.1);
                *t_slot = (u.0 - v.0, u.1 - v.1);
                w = (w.0 * wlen.0 - w.1 * wlen.1, w.0 * wlen.1 + w.1 * wlen.0);
            }
        }
        len <<= 1;
    }
}

struct StftOutput {
    power_grid: Vec<f64>,
    dominant_hz: Vec<f64>,
    vibration_ratio: Vec<f64>,
}

fn compute_stft(
    series: &[f64],
    col_centers: &[usize],
    n_fft: usize,
    fs_hz: f64,
) -> Result<StftOutput, String> {
    let freq_bins = n_fft / 2;
    let cols = col_centers.len();
    let half = (n_fft / 2) as isize;
    let mut power_grid = vec![0.0_f64; freq_bins * cols];
    let mut dominant_hz = Vec::with_capacity(cols);
    let mut vibration_ratio = Vec::with_capacity(cols);
    let window = (0..n_fft)
        .map(|k| 0.5 * (1.0 - (2.0 * PI * k as f64 / n_fft as f64).cos()))
        .collect::<Vec<_>>();
    let mut buf = vec![(0.0_f64, 0.0_f64); n_fft];
    let df = fs_hz / n_fft as f64;

    for (col, &center) in col_centers.iter().enumerate() {
        let lo = center.saturating_sub(n_fft / 2);
        let hi = (center + n_fft / 2).min(series.len());
        let slice_len = hi.saturating_sub(lo);
        let mean = series
            .iter()
            .skip(lo)
            .take(slice_len)
            .sum::<f64>()
            / slice_len.max(1) as f64;
        for (k, slot) in buf.iter_mut().enumerate() {
            let idx = center as isize + k as isize - half;
            let sample = if idx >= 0 {
                series
                    .get(idx as usize)
                    .copied()
                    .map_or(0.0, |value| value - mean)
            } else {
                0.0
            };
            let window_value = *window
                .get(k)
                .ok_or_else(|| "Spectrogram FFT window exceeds its coefficients.".to_owned())?;
            *slot = (sample * window_value, 0.0);
        }
        fft_radix2(&mut buf);
        let mut peak_bin = 0_usize;
        let mut peak_power = 0.0_f64;
        let mut total_ac_power = 0.0_f64;
        let mut vib_power = 0.0_f64;
        for (f_bin, &(re, im)) in buf.iter().enumerate().take(freq_bins) {
            let pwr = re * re + im * im;
            let row = freq_bins - 1 - f_bin;
            let index = row
                .checked_mul(cols)
                .and_then(|base| base.checked_add(col))
                .ok_or_else(|| "Spectrogram power index overflows grid storage.".to_owned())?;
            let slot = power_grid.get_mut(index).ok_or_else(|| {
                "Spectrogram power index exceeds grid storage.".to_owned()
            })?;
            *slot = pwr;
            if f_bin >= 1 {
                total_ac_power += pwr;
                let freq = f_bin as f64 * df;
                if freq >= VIBRATION_LOW_CUTOFF_HZ {
                    vib_power += pwr;
                }
                if pwr > peak_power {
                    peak_power = pwr;
                    peak_bin = f_bin;
                }
            }
        }
        if total_ac_power > 1e-12 && peak_bin > 0 {
            dominant_hz.push(peak_bin as f64 * df);
            vibration_ratio.push((vib_power / total_ac_power).clamp(0.0, 1.0));
        } else {
            dominant_hz.push(0.0);
            vibration_ratio.push(0.0);
        }
    }

    Ok(StftOutput {
        power_grid,
        dominant_hz,
        vibration_ratio,
    })
}

struct GlobalSpectrum {
    df_hz: f64,
    powers: Vec<f64>,
    median_power: f64,
    peak_hz: f64,
}

fn global_spectrum_stats(series: &[f64], fs_hz: f64) -> GlobalSpectrum {
    let mut n_fft = 1_usize;
    while n_fft < series.len() && n_fft < 16_384 {
        n_fft <<= 1;
    }
    let used = series.len().min(n_fft);
    let mean = series.iter().take(used).sum::<f64>() / used.max(1) as f64;
    let mut buf = vec![(0.0_f64, 0.0_f64); n_fft];
    for ((k, &value), slot) in series.iter().take(used).enumerate().zip(buf.iter_mut()) {
        let w = 0.5 * (1.0 - (2.0 * PI * k as f64 / used as f64).cos());
        *slot = ((value - mean) * w, 0.0);
    }
    fft_radix2(&mut buf);
    let half = n_fft / 2;
    let df_hz = fs_hz / n_fft as f64;
    let mut powers = Vec::with_capacity(half);
    let mut peak_bin = 0_usize;
    let mut peak_val = 0.0_f64;
    for (k, &(re, im)) in buf.iter().take(half).enumerate() {
        let p = re * re + im * im;
        powers.push(p);
        if k >= 1 && p > peak_val {
            peak_val = p;
            peak_bin = k;
        }
    }
    let mut sorted = powers.iter().skip(1).copied().collect::<Vec<_>>();
    sorted.sort_by(f64::total_cmp);
    let median_power = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    GlobalSpectrum {
        df_hz,
        powers,
        median_power,
        peak_hz: peak_bin as f64 * df_hz,
    }
}

fn band_snr(spec: &GlobalSpectrum, center_hz: f64, half_width_hz: f64) -> f64 {
    if spec.median_power <= 1e-18 || spec.df_hz <= 0.0 {
        return 0.0;
    }
    let lo = ((center_hz - half_width_hz).max(spec.df_hz) / spec.df_hz).floor() as usize;
    let hi = ((center_hz + half_width_hz) / spec.df_hz).ceil() as usize;
    let peak = spec
        .powers
        .iter()
        .enumerate()
        .skip(lo.max(1))
        .take(hi.saturating_sub(lo).saturating_add(1))
        .map(|(_, &p)| p)
        .fold(0.0_f64, f64::max);
    peak / spec.median_power
}

#[allow(clippy::too_many_arguments)]
fn log_spectrogram_entity(
    rec: &RecordingStream,
    prefix: &str,
    power_grid: &[f64],
    cols: usize,
    freq_bins: usize,
    fs_hz: f64,
    col_times: &[u64],
    triggers: &[NativeTrigger],
) -> Result<(), String> {
    let max_power = power_grid.iter().copied().fold(0.0_f64, f64::max);
    let mut rgb = Vec::with_capacity(power_grid.len() * 3);
    for &p in power_grid {
        let norm = if max_power > 1e-18 {
            let ratio = (p / max_power).max(1e-5);
            ((ratio.log10() + 4.5) / 4.5).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let [r, g, b] = thermal_palette(norm);
        rgb.extend_from_slice(&[r, g, b]);
    }
    rec.log_static(
        format!("{prefix}/image"),
        &Image::from_rgb24(rgb, [cols as u32, freq_bins as u32]).with_draw_order(0.0),
    )
    .map_err(|error| format!("Cannot log spectrogram image {prefix}: {error}"))?;

    let nyquist = fs_hz * 0.5;
    let mut mains_strips = Vec::new();
    let mut mains_labels_pos = vec![
        [2.0_f32, (freq_bins as f32 - 2.0).max(0.0)],
        [2.0_f32, 2.0_f32],
    ];
    let mut mains_labels = vec!["0Hz".to_owned(), format!("{nyquist:.0}Hz")];
    for &freq in &MAINS_FREQS_HZ {
        if freq < nyquist {
            let y = (1.0 - freq / nyquist) * freq_bins as f64;
            mains_strips.push(vec![[0.0_f32, y as f32], [cols as f32, y as f32]]);
            mains_labels_pos.push([2.0_f32, y as f32]);
            mains_labels.push(format!("{freq:.0}Hz"));
        }
    }
    if !mains_strips.is_empty() {
        rec.log_static(
            format!("{prefix}/mains_guides"),
            &LineStrips2D::new(mains_strips)
                .with_colors([Color::from_rgb(255, 220, 90)])
                .with_radii([Radius::new_ui_points(0.8)])
                .with_draw_order(10.0),
        )
        .map_err(|error| format!("Cannot log spectrogram mains guides: {error}"))?;
    }
    rec.log_static(
        format!("{prefix}/mains_labels"),
        &Points2D::new(mains_labels_pos)
            .with_colors([Color::from_rgb(255, 230, 120)])
            .with_labels(mains_labels)
            .with_radii([Radius::new_ui_points(1.5)])
            .with_draw_order(12.0),
    )
    .map_err(|error| format!("Cannot log spectrogram mains labels: {error}"))?;

    if !triggers.is_empty() && col_times.len() >= 2 {
        let (Some(&t_first), Some(&t_last)) = (col_times.first(), col_times.last()) else {
            return Ok(());
        };
        let span = t_last.saturating_sub(t_first).max(1) as f64;
        let trig_strips = triggers
            .iter()
            .filter_map(|trig| {
                if trig.t_us < t_first || trig.t_us > t_last {
                    return None;
                }
                let frac = (trig.t_us - t_first) as f64 / span;
                let x = (frac * (cols.saturating_sub(1)) as f64) as f32 + 0.5;
                Some([[x, 0.0_f32], [x, freq_bins as f32]])
            })
            .collect::<Vec<_>>();
        if !trig_strips.is_empty() {
            rec.log_static(
                format!("{prefix}/triggers"),
                &LineStrips2D::new(trig_strips)
                    .with_colors([Color::from_rgb(255, 235, 110)])
                    .with_radii([Radius::new_ui_points(1.2)])
                    .with_draw_order(15.0),
            )
            .map_err(|error| format!("Cannot log spectrogram trigger guides: {error}"))?;
        }
    }

    if !col_times.is_empty() {
        rec.log_static(
            format!("{prefix}/cursor"),
            &LineStrips2D::update_fields().with_draw_order(20.0),
        )
        .map_err(|error| format!("Cannot configure spectrogram cursor order: {error}"))?;
        let cursor_strips = (0..col_times.len())
            .map(|col| {
                [
                    [col as f32 + 0.5, 0.0],
                    [col as f32 + 0.5, freq_bins as f32],
                ]
            })
            .collect::<Vec<_>>();
        let count = cursor_strips.len();
        let columns = LineStrips2D::update_fields()
            .with_strips(cursor_strips)
            .with_colors(std::iter::repeat_n(Color::from_rgb(245, 248, 255), count))
            .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.5), count))
            .columns_of_unit_batches()
            .map_err(|error| format!("Cannot encode spectrogram cursor: {error}"))?;
        rec.send_columns(
            format!("{prefix}/cursor"),
            times(col_times.iter().copied())?,
            columns,
        )
        .map_err(|error| format!("Cannot stream spectrogram cursor: {error}"))?;
    }
    Ok(())
}

fn log_scalar_column(
    rec: &RecordingStream,
    entity: &str,
    timestamps: &[u64],
    values: &[f64],
) -> Result<(), String> {
    if timestamps.is_empty() || values.is_empty() {
        return Ok(());
    }
    let columns = Scalars::update_fields()
        .with_scalars(values.iter().copied())
        .columns_of_unit_batches()
        .map_err(|error| format!("Cannot encode scalar column {entity}: {error}"))?;
    rec.send_columns(entity, times(timestamps.iter().copied())?, columns)
        .map_err(|error| format!("Cannot stream scalar column {entity}: {error}"))
}

fn set_sensor_time(rec: &RecordingStream, time_us: u64) -> Result<(), String> {
    let micros = match i64::try_from(time_us) {
        Ok(micros) => micros,
        Err(error) => {
            return Err(format!("Kinematics timestamp exceeds i64: {error}"));
        }
    };
    micros
        .checked_mul(1_000)
        .ok_or_else(|| "Kinematics timestamp exceeds duration timeline.".to_owned())?;
    rec.set_time_sequence(SENSOR_MICROSECONDS, micros);
    rec.set_time(SENSOR_TIMELINE, Duration::from_micros(time_us));
    Ok(())
}

fn log_timed_image(
    rec: &RecordingStream,
    entity: &str,
    time_us: u64,
    rgb: Vec<u8>,
    resolution: [u32; 2],
    draw_order: f32,
) -> Result<(), String> {
    set_sensor_time(rec, time_us)?;
    rec.log(
        entity,
        &Image::from_rgb24(rgb, resolution).with_draw_order(draw_order),
    )
    .map_err(|error| format!("Cannot log timed image {entity}: {error}"))
}

fn render_time_surface_rgb(last_on: &[u64], last_off: &[u64], now_us: u64, tau_us: f64) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(last_on.len() * 3);
    for (&ton, &toff) in last_on.iter().zip(last_off.iter()) {
        let on_v = if ton > 0 && ton <= now_us {
            (-((now_us - ton) as f64) / tau_us).exp()
        } else {
            0.0
        };
        let off_v = if toff > 0 && toff <= now_us {
            (-((now_us - toff) as f64) / tau_us).exp()
        } else {
            0.0
        };
        let r = (12.0 + 235.0 * on_v).clamp(0.0, 255.0) as u8;
        let g = (16.0 + 140.0 * on_v + 185.0 * off_v).clamp(0.0, 255.0) as u8;
        let b = (24.0 + 215.0 * off_v).clamp(0.0, 255.0) as u8;
        rgb.extend_from_slice(&[r, g, b]);
    }
    rgb
}

fn render_blurred_frame_rgb(on: &[u32], off: &[u32]) -> Vec<u8> {
    let max_sum = on
        .iter()
        .zip(off.iter())
        .map(|(&a, &b)| a.saturating_add(b))
        .max()
        .unwrap_or(0);
    let denom = (f64::from(max_sum) + 1.0).ln();
    let mut rgb = Vec::with_capacity(on.len() * 3);
    for (&a, &b) in on.iter().zip(off.iter()) {
        let total = a.saturating_add(b);
        let gray = if total > 0 && denom > 0.0 {
            (28.0 + 215.0 * ((f64::from(total) + 1.0).ln() / denom)).clamp(0.0, 255.0) as u8
        } else {
            20
        };
        rgb.extend_from_slice(&[gray, gray, gray]);
    }
    rgb
}

fn render_signed_slice_rgb(on: &[u32], off: &[u32]) -> Vec<u8> {
    let max_val = on
        .iter()
        .zip(off.iter())
        .map(|(&a, &b)| a.max(b))
        .max()
        .unwrap_or(0);
    let denom = (f64::from(max_val) + 1.0).ln();
    let mut rgb = Vec::with_capacity(on.len() * 3);
    for (&a, &b) in on.iter().zip(off.iter()) {
        if a == 0 && b == 0 {
            rgb.extend_from_slice(&[14, 18, 28]);
            continue;
        }
        let on_n = if denom > 0.0 {
            ((f64::from(a) + 1.0).ln() / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let off_n = if denom > 0.0 {
            ((f64::from(b) + 1.0).ln() / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let r = (14.0 + 240.0 * on_n).clamp(0.0, 255.0) as u8;
        let g = (18.0 + 145.0 * on_n + 200.0 * off_n).clamp(0.0, 255.0) as u8;
        let b = (28.0 + 210.0 * off_n).clamp(0.0, 255.0) as u8;
        rgb.extend_from_slice(&[r, g, b]);
    }
    rgb
}

fn direction_color(angle_rad: f32) -> Color {
    let hue = ((angle_rad / (2.0 * std::f32::consts::PI)).rem_euclid(1.0)) * 6.0;
    let sector = hue.floor() as i32;
    let f = hue - hue.floor();
    let (r, g, b) = match sector {
        0 => (1.0, f, 0.25),
        1 => (1.0 - f, 1.0, 0.25),
        2 => (0.25, 1.0, f),
        3 => (0.25, 1.0 - f, 1.0),
        4 => (f, 0.35, 1.0),
        _ => (1.0, 0.35, 1.0 - f),
    };
    Color::from_rgb(
        (70.0 + 185.0 * r) as u8,
        (70.0 + 185.0 * g) as u8,
        (70.0 + 185.0 * b) as u8,
    )
}

fn thermal_palette(v: f64) -> [u8; 3] {
    let t = v.clamp(0.0, 1.0);
    if t < 0.33 {
        let u = t / 0.33;
        [
            (12.0 + 88.0 * u) as u8,
            (16.0 + 28.0 * u) as u8,
            (28.0 + 110.0 * u) as u8,
        ]
    } else if t < 0.66 {
        let u = (t - 0.33) / 0.33;
        [
            (100.0 + 135.0 * u) as u8,
            (44.0 + 96.0 * u) as u8,
            (138.0 - 78.0 * u) as u8,
        ]
    } else {
        let u = (t - 0.66) / 0.34;
        [
            (235.0 + 20.0 * u) as u8,
            (140.0 + 110.0 * u) as u8,
            (60.0 + 145.0 * u) as u8,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sae_local_flow_recovers_rightward_speckle_velocity_and_sign() {
        let w = 16_usize;
        let h = 16_usize;
        let mut sae = vec![0_u64; w * h];
        let speed_px_per_ms = 0.5_f64;
        let t_now = 100_000_u64;
        for y in 6..=10 {
            for x in 6..=8 {
                let dx_from_front = 8 - x;
                let age_us = (dx_from_front as f64 / speed_px_per_ms * 1_000.0).round() as u64;
                sae[y * w + x] = t_now - age_us;
            }
        }
        let (vx, vy) = estimate_sae_local_flow(&sae, w, h, 8, 8, t_now).expect("valid plane flow");
        assert!((vx - speed_px_per_ms).abs() < 0.05, "vx={vx}");
        assert!(vy.abs() < 0.05, "vy={vy}");

        for y in 6..=10 {
            sae[y * w + 9] = t_now - 9_000;
        }
        let (vx_train, vy_train) =
            estimate_sae_local_flow(&sae, w, h, 8, 8, t_now).expect("wavefront with prior speckle");
        assert!(
            (vx_train - speed_px_per_ms).abs() < 0.05,
            "vx_train={vx_train}"
        );
        assert!(vy_train.abs() < 0.05, "vy_train={vy_train}");
    }

    #[test]
    fn kinematics_session_rejects_invalid_post_finish_transitions() {
        let (rec, _storage) = rerun::RecordingStreamBuilder::new("kinematics_lifecycle_test")
            .memory()
            .unwrap();
        let mut session = KinematicsSession::new(None, 1_000_000, None);
        session
            .ensure_geometry(
                &rec,
                DeviceGeometry {
                    width: 64,
                    height: 64,
                },
            )
            .unwrap();
        assert!(session.blueprint_info().is_some());
        assert!(!session.finish(&rec).unwrap());
        assert!(session.blueprint_info().is_some());
        assert!(
            session
                .ensure_geometry(
                    &rec,
                    DeviceGeometry {
                        width: 64,
                        height: 64,
                    },
                )
                .is_err()
        );
        assert!(
            session
                .receive_event(
                    &rec,
                    NativeEvent {
                        t_us: 1_000,
                        x: 10,
                        y: 10,
                        on: true,
                    },
                )
                .is_err()
        );
        assert!(
            session
                .receive_trigger(NativeTrigger {
                    t_us: 1_000,
                    id: 0,
                    rising: true,
                })
                .is_err()
        );
        assert!(session.finish(&rec).is_err());
    }

    #[test]
    fn fft_distinguishes_signed_fundamental_from_unsigned_double_frequency() {
        let n = 512_usize;
        let fs_hz = 1000.0_f64;
        let f0 = 25.0_f64;
        let signed = (0..n)
            .map(|k| (2.0 * PI * f0 * k as f64 / fs_hz).sin())
            .collect::<Vec<_>>();
        let unsigned = signed.iter().map(|v| v.abs()).collect::<Vec<_>>();
        let spec_signed = global_spectrum_stats(&signed, fs_hz);
        let spec_unsigned = global_spectrum_stats(&unsigned, fs_hz);
        assert!(
            (spec_signed.peak_hz - f0).abs() < 2.5,
            "signed={}",
            spec_signed.peak_hz
        );
        assert!(
            (spec_unsigned.peak_hz - 2.0 * f0).abs() < 2.5,
            "unsigned={}",
            spec_unsigned.peak_hz
        );
    }

    #[test]
    fn field_div_and_curl_separate_radial_expansion_from_rotation() {
        let cols = 5_usize;
        let rows = 5_usize;
        let mut radial = vec![TileVector::default(); cols * rows];
        let mut swirl = vec![TileVector::default(); cols * rows];
        for r in 0..rows {
            for c in 0..cols {
                let dx = c as f64 - 2.0;
                let dy = r as f64 - 2.0;
                radial[r * cols + c] = TileVector {
                    vx: dx,
                    vy: dy,
                    count: 10,
                };
                swirl[r * cols + c] = TileVector {
                    vx: -dy,
                    vy: dx,
                    count: 10,
                };
            }
        }
        let (div_r, curl_r) = compute_field_div_curl(&radial, cols, rows, 10.0, 10.0);
        let (div_s, curl_s) = compute_field_div_curl(&swirl, cols, rows, 10.0, 10.0);
        assert!(
            div_r > 0.15 && curl_r.abs() < 1e-6,
            "radial=({div_r},{curl_r})"
        );
        assert!(
            curl_s > 0.15 && div_s.abs() < 1e-6,
            "swirl=({div_s},{curl_s})"
        );
    }

    #[test]
    fn savitzky_golay_derivative_recovers_linear_ramp_slope() {
        let dt_ms = 1.0;
        let slope = 3.5;
        let series = (0..20)
            .map(|i| slope * i as f64 * dt_ms)
            .collect::<Vec<_>>();
        let deriv = savitzky_golay_derivative(&series, dt_ms);
        for &d in &deriv {
            assert!((d - slope).abs() < 1e-9, "d={d}");
        }
    }

    #[test]
    fn kinematics_engine_enforces_shared_rerun_projection_pixel_budget() {
        let exact = KinematicsEngine::new(
            DeviceGeometry {
                width: 1920,
                height: 1080,
            },
            None,
            1_000_000,
            None,
        )
        .unwrap();
        let exact = exact.expect("exact projection pixel budget must be accepted");
        assert_eq!(exact.geometry.pixel_count(), RERUN_PROJECTION_MAX_PIXELS);
        assert!(
            KinematicsEngine::new(
                DeviceGeometry {
                    width: 1920,
                    height: 1081,
                },
                None,
                1_000_000,
                None,
            )
            .unwrap()
            .is_none()
        );
    }
}
