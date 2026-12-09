use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use native_stream_types::NativeEvent;
use rerun::{
    Color, Image, LineStrips3D, Points3D, RecordingStream, Tensor, TextLog, Transform3D,
    ViewCoordinates, VoxelGridMap,
    datatypes::{TensorBuffer, TensorData},
};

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
const ESTIMATED_VOXEL_BYTES: u64 = 32;
const ESTIMATED_POINT_BYTES: u64 = 24;
const TRIGGER_MONTAGE_GAP_PIXELS: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualClock {
    RelativeSequence(&'static str),
    SensorMicros {
        sequence: &'static str,
        duration: &'static str,
    },
}

impl VisualClock {
    fn set(self, rec: &RecordingStream, origin_us: u64, time_us: u64) -> Result<(), String> {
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

struct TriggerWindow {
    sequence: usize,
    trigger_us: u64,
    id: u8,
    seen: u64,
    ordinal: u64,
    samples: BTreeMap<(u64, u64), NativeEvent>,
}

impl TriggerWindow {
    fn new(sequence: usize, trigger_us: u64, id: u8) -> Self {
        Self {
            sequence,
            trigger_us,
            id,
            seen: 0,
            ordinal: 0,
            samples: BTreeMap::new(),
        }
    }

    fn push(&mut self, event: NativeEvent, limit: usize) {
        self.seen = self.seen.saturating_add(1);
        let ordinal = self.ordinal;
        self.ordinal = self.ordinal.saturating_add(1);
        let key = (sample_priority(event, ordinal), ordinal);
        if self.samples.len() < limit {
            self.samples.insert(key, event);
        } else if self
            .samples
            .last_key_value()
            .is_some_and(|(last, _)| key < *last)
        {
            let last = *self
                .samples
                .last_key_value()
                .expect("full trigger sample has a last key")
                .0;
            self.samples.remove(&last);
            self.samples.insert(key, event);
        }
    }
}

pub struct EventVisualizer {
    geometry: DeviceGeometry,
    plan: VisualPlan,
    clock: VisualClock,
    origin_us: Option<u64>,
    frame_start_us: Option<u64>,
    next_frame_us: Option<u64>,
    last_event_us: Option<u64>,
    last_sample_us: Option<u64>,
    on_counts: Vec<u32>,
    off_counts: Vec<u32>,
    last_on_us: Vec<u64>,
    last_off_us: Vec<u64>,
    voxel_on: Vec<u32>,
    voxel_off: Vec<u32>,
    history: VecDeque<NativeEvent>,
    active_windows: Vec<TriggerWindow>,
    next_window_sequence: usize,
    frames_logged: u64,
    empty_intervals_skipped: u64,
    surface_frames_logged: u64,
    combined_surface_frames_logged: u64,
    map_frames_logged: u64,
    voxel_frames_logged: u64,
    trigger_windows_logged: u64,
    trigger_windows_skipped: u64,
    trigger_points_logged: u64,
    trigger_history_truncated: u64,
    estimated_bytes: u64,
    cutoff_reason: Option<String>,
    finished: bool,
}

impl EventVisualizer {
    pub fn new(
        geometry: DeviceGeometry,
        plan: VisualPlan,
        clock: VisualClock,
        origin_us: Option<u64>,
    ) -> Result<Self, String> {
        let pixels = usize::try_from(geometry.width)
            .ok()
            .and_then(|width| {
                usize::try_from(geometry.height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .ok_or_else(|| "visualization pixel count overflows usize".to_string())?;
        if plan.voxel_width != geometry.width.div_ceil(plan.voxel_cell_size.max(1))
            || plan.voxel_height != geometry.height.div_ceil(plan.voxel_cell_size.max(1))
            || plan.map_width != geometry.width.div_ceil(plan.map_cell_size.max(1))
            || plan.map_height != geometry.height.div_ceil(plan.map_cell_size.max(1))
        {
            return Err("visualization plan does not match sensor geometry".into());
        }
        let voxel_cells = plan.voxel_cells();
        let voxel_slots = plan
            .voxel_bins
            .checked_mul(voxel_cells)
            .ok_or_else(|| "visualization voxel slot count overflows usize".to_string())?;
        let mut visualizer = Self {
            geometry,
            plan,
            clock,
            origin_us,
            frame_start_us: origin_us,
            next_frame_us: None,
            last_event_us: None,
            last_sample_us: None,
            on_counts: vec![0; pixels],
            off_counts: vec![0; pixels],
            last_on_us: vec![u64::MAX; pixels],
            last_off_us: vec![u64::MAX; pixels],
            voxel_on: vec![0; voxel_slots],
            voxel_off: vec![0; voxel_slots],
            history: VecDeque::with_capacity(MAX_TRIGGER_HISTORY_EVENTS.min(4096)),
            active_windows: Vec::new(),
            next_window_sequence: 0,
            frames_logged: 0,
            empty_intervals_skipped: 0,
            surface_frames_logged: 0,
            combined_surface_frames_logged: 0,
            map_frames_logged: 0,
            voxel_frames_logged: 0,
            trigger_windows_logged: 0,
            trigger_windows_skipped: 0,
            trigger_points_logged: 0,
            trigger_history_truncated: 0,
            estimated_bytes: 0,
            cutoff_reason: None,
            finished: false,
        };
        if let Some(origin) = origin_us {
            visualizer.frame_start_us = Some(origin);
            visualizer.next_frame_us = Some(
                origin
                    .checked_add(visualizer.plan.cadence_us)
                    .ok_or_else(|| "visualization frame cadence exceeds sensor time".to_string())?,
            );
        }
        Ok(visualizer)
    }

    pub fn plan(&self) -> VisualPlan {
        self.plan
    }

    pub fn summary(&self) -> VisualSummary {
        VisualSummary {
            frames_logged: self.frames_logged,
            empty_intervals_skipped: self.empty_intervals_skipped,
            surface_frames_logged: self.surface_frames_logged,
            combined_surface_frames_logged: self.combined_surface_frames_logged,
            map_frames_logged: self.map_frames_logged,
            voxel_frames_logged: self.voxel_frames_logged,
            trigger_windows_logged: self.trigger_windows_logged,
            trigger_windows_skipped: self.trigger_windows_skipped,
            trigger_points_logged: self.trigger_points_logged,
            trigger_history_truncated: self.trigger_history_truncated,
            estimated_bytes: self.estimated_bytes,
            cutoff: self.cutoff_reason.clone(),
        }
    }

    pub fn log_static_info(&self, rec: &RecordingStream, source: &str) -> Result<(), String> {
        for path in ["events/voxel/map", "events/trigger_windows"] {
            rec.log_static(path, &ViewCoordinates::RDF())
                .map_err(|error| format!("cannot set 3D view coordinates on {path}: {error}"))?;
        }
        rec.log_static(
            "events/visuals/info",
            &TextLog::new(format!(
                "Bounded neuromorphic visualization for {source}. Entity layout: events/frames/on and events/frames/off are full-resolution per-interval polarity event accumulations with log1p intensity; events/frames/polarity is the same interval as an RGB frame with ON orange and OFF cyan. events/surface/on and events/surface/off are exponential time surfaces S=exp(-(t-T_last)/tau) with tau={} µs, unseen pixels zero; events/surface/combined is the RGB combination logged every second surface sample. events/voxel/map is a sparse multi-bin spatiotemporal volume and events/voxel/tensor is its dense bins×height×width combined count tensor; both use {} bins over the accumulation interval in RDF view coordinates (+x right, +y down in sensor pixels, +z forward in milliseconds), not physical millimetres. events/maps/age_ms is a freshness colormap (bright recent, black unseen), events/maps/density is log-scaled per-cell counts, and events/maps/rate_hz is events per second. events/trigger_windows contains static trigger-aligned XY-time windows in RDF view coordinates separated along +Y. Sampling: cadence {} µs, at most {} planned accumulation frames, full-resolution event and surface images, voxel grid {}×{} cells of {} px, map grid {}×{} cells of {} px, trigger half-window {} µs with at most {} windows and {} sampled points per window, visual soft budget {} bytes. Values are derived from every decoded event in the selected coverage, independent of point stride; they are not the primary event record and do not establish contact timing or calibration.",
                self.plan.surface_tau_us,
                self.plan.voxel_bins,
                self.plan.cadence_us,
                self.plan.frames_planned_max,
                self.plan.voxel_width,
                self.plan.voxel_height,
                self.plan.voxel_cell_size,
                self.plan.map_width,
                self.plan.map_height,
                self.plan.map_cell_size,
                self.plan.trigger_half_us,
                self.plan.max_trigger_windows,
                self.plan.max_trigger_points,
                self.plan.soft_budget_bytes
            )),
        )
        .map_err(|error| format!("cannot log visualization description: {error}"))
    }

    pub fn receive_event(
        &mut self,
        rec: &RecordingStream,
        event: NativeEvent,
    ) -> Result<(), String> {
        self.validate_event(event)?;
        if self.cutoff_reason.is_some() {
            self.last_event_us = Some(
                self.last_event_us
                    .map_or(event.t_us, |previous| previous.max(event.t_us)),
            );
            return Ok(());
        }
        self.ensure_origin(event.t_us)?;
        self.finish_due_windows(rec, event.t_us)?;
        self.advance_to(rec, event.t_us)?;
        self.accumulate(event)?;
        self.remember(event);
        self.add_to_windows(event);
        Ok(())
    }

    pub fn receive_trigger(
        &mut self,
        rec: &RecordingStream,
        trigger_us: u64,
        id: u8,
        rising: bool,
    ) -> Result<(), String> {
        if !rising {
            return Ok(());
        }
        if self.cutoff_reason.is_some() {
            self.trigger_windows_skipped = self.trigger_windows_skipped.saturating_add(1);
            return Ok(());
        }
        self.ensure_origin(trigger_us)?;
        self.finish_due_windows(rec, trigger_us)?;
        if self.trigger_windows_logged + self.active_windows.len() as u64
            >= self.plan.max_trigger_windows as u64
        {
            self.trigger_windows_skipped = self.trigger_windows_skipped.saturating_add(1);
            return Ok(());
        }
        let sequence = self.next_window_sequence;
        self.next_window_sequence = self.next_window_sequence.saturating_add(1);
        let mut window = TriggerWindow::new(sequence, trigger_us, id);
        let window_start = trigger_us.saturating_sub(self.plan.trigger_half_us);
        let window_end = trigger_us.saturating_add(self.plan.trigger_half_us);
        for event in &self.history {
            if event.t_us >= window_start && event.t_us <= window_end {
                window.push(*event, self.plan.max_trigger_points);
            }
        }
        self.active_windows.push(window);
        Ok(())
    }

    pub fn finish(
        &mut self,
        rec: &RecordingStream,
        end_us: Option<u64>,
        observed_bytes: Option<u64>,
    ) -> Result<VisualSummary, String> {
        if self.finished {
            return Ok(self.summary());
        }
        let end = end_us.or(self.last_event_us);
        if let Some(end_us) = end {
            self.finish_due_windows(rec, end_us.saturating_add(1))?;
            if self.cutoff_reason.is_none() {
                self.advance_to(rec, end_us)?;
            }
            if self.cutoff_reason.is_none()
                && let Some(frame_start) = self.frame_start_us
            {
                let has_counts = self.frame_on_count() > 0 || self.frame_off_count() > 0;
                if has_counts || self.last_event_us.is_some_and(|last| last > frame_start) {
                    let terminal_end = end_us.max(frame_start.saturating_add(1));
                    self.flush_frame(rec, terminal_end, true)?;
                }
            }
        }
        if self.cutoff_reason.is_none() {
            let due = std::mem::take(&mut self.active_windows);
            for window in due {
                self.log_trigger_window(rec, window, false)?;
            }
        } else {
            self.trigger_windows_skipped = self
                .trigger_windows_skipped
                .saturating_add(self.active_windows.len() as u64);
            self.active_windows.clear();
        }
        let summary = self.summary();
        let cutoff = summary
            .cutoff
            .as_deref()
            .unwrap_or("not reached; every visual frame within the configured bounds was logged");
        rec.log_static(
            "events/visuals/status",
            &TextLog::new(format!(
                "FINAL · last_sample_us={} frames_logged={} empty_intervals_skipped={} surface_frames={} combined_surface_frames={} map_frames={} voxel_frames={} trigger_windows={} trigger_windows_skipped={} trigger_points={} trigger_history_truncated={} estimated_bytes={} observed_rrd_bytes={} soft_budget_bytes={} cutoff={cutoff} · frame_cap_reached={} surface_cap_reached={} map_cap_reached={} voxel_cap_reached={} · cadence_us={} planned_frames_max={} voxel_bins={} voxel_grid={}×{} map_grid={}×{} trigger_half_us={} · values are bounded derived samples, not the full event record",
                self.last_sample_us
                    .map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
                summary.frames_logged,
                summary.empty_intervals_skipped,
                summary.surface_frames_logged,
                summary.combined_surface_frames_logged,
                summary.map_frames_logged,
                summary.voxel_frames_logged,
                summary.trigger_windows_logged,
                summary.trigger_windows_skipped,
                summary.trigger_points_logged,
                summary.trigger_history_truncated,
                summary.estimated_bytes,
                observed_bytes.map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
                self.plan.soft_budget_bytes,
                summary.frames_logged >= MAX_EVENT_FRAMES,
                summary.surface_frames_logged >= MAX_SURFACE_FRAMES,
                summary.map_frames_logged >= MAX_MAP_FRAMES,
                summary.voxel_frames_logged >= MAX_VOXEL_FRAMES,
                self.plan.cadence_us,
                self.plan.frames_planned_max,
                self.plan.voxel_bins,
                self.plan.voxel_width,
                self.plan.voxel_height,
                self.plan.map_width,
                self.plan.map_height,
                self.plan.trigger_half_us
            )),
        )
        .map_err(|error| format!("cannot log final visualization status: {error}"))?;
        self.finished = true;
        Ok(summary)
    }

    fn validate_event(&self, event: NativeEvent) -> Result<(), String> {
        if u32::from(event.x) >= self.geometry.width || u32::from(event.y) >= self.geometry.height {
            return Err(format!(
                "event ({}, {}) exceeds visualization geometry {}×{}",
                event.x, event.y, self.geometry.width, self.geometry.height
            ));
        }
        Ok(())
    }

    fn ensure_origin(&mut self, time_us: u64) -> Result<(), String> {
        if self.origin_us.is_none() {
            self.origin_us = Some(time_us);
            self.frame_start_us = Some(time_us);
            self.next_frame_us =
                Some(time_us.checked_add(self.plan.cadence_us).ok_or_else(|| {
                    "visualization frame cadence exceeds sensor time".to_string()
                })?);
        }
        Ok(())
    }

    fn frame_on_count(&self) -> u64 {
        self.on_counts.iter().map(|count| u64::from(*count)).sum()
    }

    fn frame_off_count(&self) -> u64 {
        self.off_counts.iter().map(|count| u64::from(*count)).sum()
    }

    fn accumulate(&mut self, event: NativeEvent) -> Result<(), String> {
        let index = usize::from(event.y)
            .checked_mul(self.geometry.width as usize)
            .and_then(|row| row.checked_add(usize::from(event.x)))
            .ok_or_else(|| "event coordinate overflows visualization index".to_string())?;
        if event.on {
            self.on_counts[index] = self.on_counts[index]
                .checked_add(1)
                .ok_or_else(|| "ON accumulation count exceeds uint32".to_string())?;
            self.last_on_us[index] = event.t_us;
        } else {
            self.off_counts[index] = self.off_counts[index]
                .checked_add(1)
                .ok_or_else(|| "OFF accumulation count exceeds uint32".to_string())?;
            self.last_off_us[index] = event.t_us;
        }
        self.last_event_us = Some(
            self.last_event_us
                .map_or(event.t_us, |previous| previous.max(event.t_us)),
        );
        let frame_start = self
            .frame_start_us
            .ok_or_else(|| "visualization frame start is unavailable".to_string())?;
        let bins = self.plan.voxel_bins.max(1);
        let elapsed = u128::from(event.t_us.saturating_sub(frame_start));
        let cadence = u128::from(self.plan.cadence_us.max(1));
        let bin = usize::try_from(elapsed.saturating_mul(bins as u128) / cadence)
            .unwrap_or(usize::MAX)
            .min(bins.saturating_sub(1));
        let cell_size = self.plan.voxel_cell_size.max(1);
        let cell_x = (u32::from(event.x) / cell_size) as usize;
        let cell_y = (u32::from(event.y) / cell_size) as usize;
        let cell = cell_y
            .checked_mul(self.plan.voxel_width as usize)
            .and_then(|row| row.checked_add(cell_x))
            .filter(|cell| *cell < self.plan.voxel_cells())
            .ok_or_else(|| "event coordinate overflows visualization voxel index".to_string())?;
        let slot = bin
            .checked_mul(self.plan.voxel_cells())
            .and_then(|offset| offset.checked_add(cell))
            .ok_or_else(|| "event coordinate overflows visualization voxel slot".to_string())?;
        if event.on {
            self.voxel_on[slot] = self.voxel_on[slot]
                .checked_add(1)
                .ok_or_else(|| "ON voxel count exceeds uint32".to_string())?;
        } else {
            self.voxel_off[slot] = self.voxel_off[slot]
                .checked_add(1)
                .ok_or_else(|| "OFF voxel count exceeds uint32".to_string())?;
        }
        Ok(())
    }

    fn remember(&mut self, event: NativeEvent) {
        self.history.push_back(event);
        let horizon = self
            .plan
            .trigger_half_us
            .saturating_mul(2)
            .max(self.plan.cadence_us);
        while self
            .history
            .front()
            .is_some_and(|oldest| event.t_us.saturating_sub(oldest.t_us) > horizon)
        {
            self.history.pop_front();
        }
        while self.history.len() > MAX_TRIGGER_HISTORY_EVENTS {
            self.history.pop_front();
            self.trigger_history_truncated = self.trigger_history_truncated.saturating_add(1);
        }
    }

    fn add_to_windows(&mut self, event: NativeEvent) {
        for window in &mut self.active_windows {
            let start = window.trigger_us.saturating_sub(self.plan.trigger_half_us);
            let end = window.trigger_us.saturating_add(self.plan.trigger_half_us);
            if event.t_us >= start && event.t_us <= end {
                window.push(event, self.plan.max_trigger_points);
            }
        }
    }

    fn finish_due_windows(&mut self, rec: &RecordingStream, current_us: u64) -> Result<(), String> {
        let mut due = Vec::new();
        let mut active = Vec::new();
        for window in std::mem::take(&mut self.active_windows) {
            if window.trigger_us.saturating_add(self.plan.trigger_half_us) < current_us {
                due.push(window);
            } else {
                active.push(window);
            }
        }
        self.active_windows = active;
        for window in due {
            self.log_trigger_window(rec, window, true)?;
        }
        Ok(())
    }

    fn advance_to(&mut self, rec: &RecordingStream, time_us: u64) -> Result<(), String> {
        loop {
            let Some(boundary) = self.next_frame_us else {
                return Ok(());
            };
            if boundary > time_us {
                return Ok(());
            }
            self.flush_frame(rec, boundary, false)?;
            if self.cutoff_reason.is_some() {
                return Ok(());
            }
            self.frame_start_us = Some(boundary);
            self.next_frame_us =
                Some(boundary.checked_add(self.plan.cadence_us).ok_or_else(|| {
                    "visualization frame cadence exceeds sensor time".to_string()
                })?);
        }
    }

    fn flush_frame(
        &mut self,
        rec: &RecordingStream,
        boundary_us: u64,
        terminal: bool,
    ) -> Result<(), String> {
        let frame_start = self.frame_start_us.unwrap_or(boundary_us);
        let interval_us = boundary_us.saturating_sub(frame_start).max(1);
        if self.cutoff_reason.is_some() {
            self.on_counts.fill(0);
            self.off_counts.fill(0);
            self.voxel_on.fill(0);
            self.voxel_off.fill(0);
            self.last_sample_us = Some(boundary_us);
            return Ok(());
        }
        let has_events = self.frame_on_count() > 0 || self.frame_off_count() > 0;
        let origin = self.origin_us.unwrap_or(boundary_us);
        self.clock.set(rec, origin, boundary_us)?;
        if has_events {
            self.log_event_frames(rec, frame_start, boundary_us, terminal)?;
            if self.cutoff_reason.is_none() {
                self.log_voxel(rec, frame_start, boundary_us, terminal)?;
            }
        } else {
            self.empty_intervals_skipped = self.empty_intervals_skipped.saturating_add(1);
        }
        if self.cutoff_reason.is_none() && self.last_event_us.is_some() {
            self.log_surface(rec, boundary_us, terminal)?;
        }
        if self.cutoff_reason.is_none() && self.last_event_us.is_some() {
            self.log_maps(
                rec,
                frame_start,
                boundary_us,
                interval_us,
                has_events,
                terminal,
            )?;
        }
        self.on_counts.fill(0);
        self.off_counts.fill(0);
        self.voxel_on.fill(0);
        self.voxel_off.fill(0);
        self.last_sample_us = Some(boundary_us);
        Ok(())
    }

    fn log_event_frames(
        &mut self,
        rec: &RecordingStream,
        frame_start_us: u64,
        boundary_us: u64,
        terminal: bool,
    ) -> Result<(), String> {
        if self.frames_logged >= MAX_EVENT_FRAMES {
            return Ok(());
        }
        let on_count = self.frame_on_count();
        let off_count = self.frame_off_count();
        if on_count == 0 && off_count == 0 {
            return Ok(());
        }
        let pixels = self.on_counts.len();
        let on_max = self.on_counts.iter().copied().max().unwrap_or(0);
        let off_max = self.off_counts.iter().copied().max().unwrap_or(0);
        let mut on_image = vec![0_u8; pixels];
        let mut off_image = vec![0_u8; pixels];
        let mut polarity_image = vec![0_u8; pixels.saturating_mul(3)];
        for index in 0..pixels {
            let on = log_scaled(self.on_counts[index], on_max);
            let off = log_scaled(self.off_counts[index], off_max);
            on_image[index] = on;
            off_image[index] = off;
            let red = on;
            let green = ((u32::from(on) * 165 + u32::from(off) * 220) / 255) as u8;
            let blue = off;
            let offset = index.saturating_mul(3);
            polarity_image[offset] = red;
            polarity_image[offset + 1] = green;
            polarity_image[offset + 2] = blue;
        }
        let resolution = [self.geometry.width, self.geometry.height];
        rec.log(
            "events/frames/on",
            &Image::from_elements(&on_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log ON event frame: {error}"))?;
        rec.log(
            "events/frames/off",
            &Image::from_elements(&off_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log OFF event frame: {error}"))?;
        rec.log(
            "events/frames/polarity",
            &Image::from_rgb24(polarity_image, resolution),
        )
        .map_err(|error| format!("cannot log polarity event frame: {error}"))?;
        self.frames_logged = self.frames_logged.saturating_add(1);
        let charge = u64::try_from(pixels).unwrap_or(u64::MAX).saturating_mul(5);
        let state = if terminal {
            "terminal partial interval"
        } else {
            "interval"
        };
        rec.log(
            "events/frames",
            &TextLog::new(format!(
                "frame={} {state} start_us={} end_us={} interval_us={} ON={} OFF={} total={} max_on_cell={} max_off_cell={} image={}×{} full_resolution=true intensity=log1p ON=orange OFF=cyan estimated_bytes={}",
                self.frames_logged,
                frame_start_us,
                boundary_us,
                boundary_us.saturating_sub(frame_start_us),
                on_count,
                off_count,
                on_count.saturating_add(off_count),
                on_max,
                off_max,
                self.geometry.width,
                self.geometry.height,
                charge
            )),
        )
        .map_err(|error| format!("cannot log event frame status: {error}"))?;
        self.charge(charge, "event frame")
    }

    fn log_surface(
        &mut self,
        rec: &RecordingStream,
        sample_us: u64,
        terminal: bool,
    ) -> Result<(), String> {
        if self.surface_frames_logged >= MAX_SURFACE_FRAMES {
            return Ok(());
        }
        let pixels = self.on_counts.len();
        let tau = self.plan.surface_tau_us.max(1) as f32;
        let mut on_image = vec![0_u8; pixels];
        let mut off_image = vec![0_u8; pixels];
        let mut combined = vec![0_u8; pixels.saturating_mul(3)];
        let mut active_on = 0_u64;
        let mut active_off = 0_u64;
        for index in 0..pixels {
            let on = surface_value(sample_us, self.last_on_us[index], tau);
            let off = surface_value(sample_us, self.last_off_us[index], tau);
            if self.last_on_us[index] != u64::MAX {
                active_on = active_on.saturating_add(1);
            }
            if self.last_off_us[index] != u64::MAX {
                active_off = active_off.saturating_add(1);
            }
            on_image[index] = on;
            off_image[index] = off;
            let offset = index.saturating_mul(3);
            combined[offset] = on;
            combined[offset + 1] = ((u32::from(on) * 165 + u32::from(off) * 220) / 255) as u8;
            combined[offset + 2] = off;
        }
        let resolution = [self.geometry.width, self.geometry.height];
        rec.log(
            "events/surface/on",
            &Image::from_elements(&on_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log ON time surface: {error}"))?;
        rec.log(
            "events/surface/off",
            &Image::from_elements(&off_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log OFF time surface: {error}"))?;
        let combined_logged = self.surface_frames_logged.is_multiple_of(2);
        if combined_logged {
            rec.log(
                "events/surface/combined",
                &Image::from_rgb24(combined, resolution),
            )
            .map_err(|error| format!("cannot log combined time surface: {error}"))?;
            self.combined_surface_frames_logged =
                self.combined_surface_frames_logged.saturating_add(1);
        }
        self.surface_frames_logged = self.surface_frames_logged.saturating_add(1);
        let charge = u64::try_from(pixels)
            .unwrap_or(u64::MAX)
            .saturating_mul(if combined_logged { 5 } else { 2 });
        rec.log(
            "events/surface/status",
            &TextLog::new(format!(
                "surface={} sample_us={} terminal_partial={} tau_us={} formula=exp(-(t-last_event)/tau) seen_on_cells={} seen_off_cells={} unseen=0 image={}×{} full_resolution=true combined_every=2 estimated_bytes={}",
                self.surface_frames_logged,
                sample_us,
                terminal,
                self.plan.surface_tau_us,
                active_on,
                active_off,
                self.geometry.width,
                self.geometry.height,
                charge
            )),
        )
        .map_err(|error| format!("cannot log time surface status: {error}"))?;
        self.charge(charge, "time surface")
    }

    fn log_maps(
        &mut self,
        rec: &RecordingStream,
        frame_start_us: u64,
        sample_us: u64,
        interval_us: u64,
        has_events: bool,
        terminal: bool,
    ) -> Result<(), String> {
        if self.map_frames_logged >= MAX_MAP_FRAMES {
            return Ok(());
        }
        let map_width = self.plan.map_width;
        let map_height = self.plan.map_height;
        let cell_size = self.plan.map_cell_size.max(1);
        let cells = self.plan.map_cells();
        let mut density = vec![0_u32; cells];
        let mut last_any = vec![u64::MAX; cells];
        let width = self.geometry.width as usize;
        for y in 0..self.geometry.height {
            let map_y = (y / cell_size) as usize;
            for x in 0..self.geometry.width {
                let index = (y as usize)
                    .saturating_mul(width)
                    .saturating_add(x as usize);
                let map_x = (x / cell_size) as usize;
                let map_index = map_y
                    .saturating_mul(map_width as usize)
                    .saturating_add(map_x);
                let last = match (self.last_on_us[index], self.last_off_us[index]) {
                    (u64::MAX, u64::MAX) => u64::MAX,
                    (u64::MAX, off) => off,
                    (on, u64::MAX) => on,
                    (on, off) => on.max(off),
                };
                if last != u64::MAX {
                    last_any[map_index] = if last_any[map_index] == u64::MAX {
                        last
                    } else {
                        last_any[map_index].max(last)
                    };
                }
                let count = self.on_counts[index].saturating_add(self.off_counts[index]);
                if count == 0 {
                    continue;
                }
                density[map_index] = density[map_index].saturating_add(count);
            }
        }
        let density_max = density.iter().copied().max().unwrap_or(0);
        let age_scale_us = self
            .plan
            .surface_tau_us
            .saturating_mul(4)
            .max(self.plan.cadence_us)
            .min(1_000_000);
        let mut age_image = vec![0_u8; cells.saturating_mul(3)];
        let mut clipped = 0_u64;
        for (index, last) in last_any.iter().copied().enumerate() {
            if last == u64::MAX {
                continue;
            }
            let age = sample_us.saturating_sub(last);
            if age > age_scale_us {
                clipped = clipped.saturating_add(1);
            }
            let freshness = 1.0 - (age as f32 / age_scale_us.max(1) as f32).min(1.0);
            let color = freshness_color(freshness);
            let offset = index.saturating_mul(3);
            age_image[offset] = color[0];
            age_image[offset + 1] = color[1];
            age_image[offset + 2] = color[2];
        }
        let resolution = [map_width, map_height];
        rec.log(
            "events/maps/age_ms",
            &Image::from_rgb24(age_image, resolution),
        )
        .map_err(|error| format!("cannot log age map: {error}"))?;
        let mut charge = u64::try_from(cells).unwrap_or(u64::MAX).saturating_mul(3);
        let mut rate_max_hz = 0.0_f32;
        if has_events {
            let mut density_image = vec![0_u8; cells];
            let mut rate = vec![0.0_f32; cells];
            let seconds = interval_us.max(1) as f32 / 1_000_000.0;
            for index in 0..cells {
                density_image[index] = log_scaled(density[index], density_max);
                let value = density[index] as f32 / seconds;
                rate[index] = value;
                rate_max_hz = rate_max_hz.max(value);
            }
            rec.log(
                "events/maps/density",
                &Image::from_elements(&density_image, resolution, rerun::datatypes::ColorModel::L),
            )
            .map_err(|error| format!("cannot log density map: {error}"))?;
            rec.log(
                "events/maps/rate_hz",
                &Image::from_elements(&rate, resolution, rerun::datatypes::ColorModel::L),
            )
            .map_err(|error| format!("cannot log rate map: {error}"))?;
            charge = charge
                .saturating_add(u64::try_from(cells).unwrap_or(u64::MAX))
                .saturating_add(u64::try_from(cells).unwrap_or(u64::MAX).saturating_mul(4));
        } else {
            rec.log("events/maps/density", &Image::clear_fields())
                .map_err(|error| format!("cannot clear empty density map: {error}"))?;
            rec.log("events/maps/rate_hz", &Image::clear_fields())
                .map_err(|error| format!("cannot clear empty rate map: {error}"))?;
        }
        self.map_frames_logged = self.map_frames_logged.saturating_add(1);
        rec.log(
            "events/maps/status",
            &TextLog::new(format!(
                "map={} interval=[{}, {}) interval_us={} terminal_partial={} grid={}×{} cell_px={} age_scale_us={} age_clipped_cells={} age_unseen=black age_bright=recent density_max_events={} density_scale=log1p rate_max_hz={:.6} density_and_rate_logged={} estimated_bytes={}",
                self.map_frames_logged,
                frame_start_us,
                sample_us,
                interval_us,
                terminal,
                map_width,
                map_height,
                cell_size,
                age_scale_us,
                clipped,
                density_max,
                rate_max_hz,
                has_events,
                charge
            )),
        )
        .map_err(|error| format!("cannot log map status: {error}"))?;
        self.charge(charge, "map frame")
    }

    fn log_voxel(
        &mut self,
        rec: &RecordingStream,
        frame_start_us: u64,
        boundary_us: u64,
        terminal: bool,
    ) -> Result<(), String> {
        if self.voxel_frames_logged >= MAX_VOXEL_FRAMES {
            return Ok(());
        }
        let cells = self.plan.voxel_cells();
        let bins = self.plan.voxel_bins;
        let mut indices = Vec::new();
        let mut values = Vec::new();
        let mut colors = Vec::new();
        let mut combined = vec![0_u32; bins.saturating_mul(cells)];
        let mut maximum = 0_u32;
        for slot in 0..bins.saturating_mul(cells) {
            let total = self.voxel_on[slot].saturating_add(self.voxel_off[slot]);
            maximum = maximum.max(total);
        }
        for slot in 0..bins.saturating_mul(cells) {
            let on = self.voxel_on[slot];
            let off = self.voxel_off[slot];
            if on == 0 && off == 0 {
                continue;
            }
            let total = on.saturating_add(off);
            combined[slot] = total;
            let bin = slot / cells;
            let cell = slot % cells;
            let cell_x = (cell % self.plan.voxel_width as usize) as i32;
            let cell_y = (cell / self.plan.voxel_width as usize) as i32;
            indices.push([cell_x, cell_y, bin as i32]);
            values.push(total as f32);
            let on_fraction = on as f32 / total as f32;
            let off_fraction = off as f32 / total as f32;
            let brightness =
                ((total as f32 + 1.0).ln() / ((maximum.max(1) as f32) + 1.0).ln()).clamp(0.0, 1.0);
            let red = (255.0 * on_fraction * brightness).clamp(0.0, 255.0) as u8;
            let green =
                ((165.0 * on_fraction + 220.0 * off_fraction) * brightness).clamp(0.0, 255.0) as u8;
            let blue = (230.0 * off_fraction * brightness).clamp(0.0, 255.0) as u8;
            colors.push(Color::from_rgb(red, green, blue));
        }
        let total_voxels = indices.len();
        let stride = total_voxels.div_ceil(MAX_VOXELS_PER_FRAME).max(1);
        if stride > 1 {
            let filtered_indices = indices.iter().copied().step_by(stride).collect::<Vec<_>>();
            let filtered_values = values.iter().copied().step_by(stride).collect::<Vec<_>>();
            let filtered_colors = colors.iter().copied().step_by(stride).collect::<Vec<_>>();
            indices = filtered_indices;
            values = filtered_values;
            colors = filtered_colors;
        }
        let logged_voxels = indices.len();
        let max_value = maximum.max(1) as f32;
        let normalized = values
            .iter()
            .map(|value| (value / max_value).clamp(0.0, 1.0))
            .collect::<Vec<_>>();
        let bin_width_us = self.plan.cadence_us.max(1) as f32 / bins.max(1) as f32;
        let cell_size = self.plan.voxel_cell_size.max(1) as f32;
        let bin_width_ms = (bin_width_us / 1000.0).max(0.001);
        let voxel_size = [cell_size, cell_size, bin_width_ms];
        if logged_voxels == 0 {
            rec.log("events/voxel/map", &VoxelGridMap::clear_fields())
                .map_err(|error| format!("cannot clear empty voxel map: {error}"))?;
        } else {
            rec.log(
                "events/voxel/map",
                &VoxelGridMap::new(indices, voxel_size)
                    .with_values(normalized)
                    .with_colors(colors)
                    .with_value_range([0.0_f64, 1.0_f64]),
            )
            .map_err(|error| format!("cannot log voxel map: {error}"))?;
        }
        let tensor_values = combined
            .iter()
            .map(|value| (*value).min(u32::from(u16::MAX)) as u16)
            .collect::<Vec<_>>();
        let tensor = Tensor::new(TensorData::new(
            vec![
                bins as u64,
                self.plan.voxel_height as u64,
                self.plan.voxel_width as u64,
            ],
            TensorBuffer::U16(tensor_values.into()),
        ))
        .with_dim_names(["time_bin", "height", "width"]);
        rec.log("events/voxel/tensor", &tensor)
            .map_err(|error| format!("cannot log voxel tensor: {error}"))?;
        self.voxel_frames_logged = self.voxel_frames_logged.saturating_add(1);
        let charge = u64::try_from(logged_voxels)
            .unwrap_or(u64::MAX)
            .saturating_mul(ESTIMATED_VOXEL_BYTES)
            .saturating_add(
                u64::try_from(combined.len())
                    .unwrap_or(u64::MAX)
                    .saturating_mul(2),
            );
        rec.log(
            "events/voxel/status",
            &TextLog::new(format!(
                "voxel={} interval=[{}, {}) terminal_partial={} bins={} bin_width_us={:.3} grid={}×{} cell_px={} voxel_size_units=sensor_px,sensor_px,ms voxels_total={} voxels_logged={} voxel_stride={} max_counts_per_voxel={} polarity=on_orange/off_cyan tensor_shape={}×{}×{} tensor_values=combined_counts estimated_bytes={}",
                self.voxel_frames_logged,
                frame_start_us,
                boundary_us,
                terminal,
                bins,
                bin_width_us,
                self.plan.voxel_width,
                self.plan.voxel_height,
                self.plan.voxel_cell_size,
                total_voxels,
                logged_voxels,
                stride,
                maximum,
                bins,
                self.plan.voxel_height,
                self.plan.voxel_width,
                charge
            )),
        )
        .map_err(|error| format!("cannot log voxel status: {error}"))?;
        self.charge(charge, "voxel frame")
    }

    fn log_trigger_window(
        &mut self,
        rec: &RecordingStream,
        window: TriggerWindow,
        complete: bool,
    ) -> Result<(), String> {
        if self.cutoff_reason.is_some() {
            self.trigger_windows_skipped = self.trigger_windows_skipped.saturating_add(1);
            return Ok(());
        }
        self.trigger_windows_logged = self.trigger_windows_logged.saturating_add(1);
        let base = format!("events/trigger_windows/{:03}", window.sequence);
        let offset_y =
            window.sequence as f32 * (self.geometry.height as f32 + TRIGGER_MONTAGE_GAP_PIXELS);
        rec.log_static(
            base.as_str(),
            &Transform3D::from_translation([0.0, offset_y, 0.0]),
        )
        .map_err(|error| {
            format!(
                "cannot position trigger window {}: {error}",
                window.sequence
            )
        })?;
        let mut samples = window.samples.values().copied().collect::<Vec<_>>();
        samples.sort_by_key(|event| event.t_us);
        let points = samples
            .iter()
            .map(|event| {
                [
                    f32::from(event.x),
                    f32::from(event.y),
                    (i128::from(event.t_us) - i128::from(window.trigger_us)) as f32 / 1000.0,
                ]
            })
            .collect::<Vec<_>>();
        let colors = samples
            .iter()
            .map(|event| {
                if event.on {
                    Color::from_rgb(255, 165, 0)
                } else {
                    Color::from_rgb(0, 220, 230)
                }
            })
            .collect::<Vec<_>>();
        if points.is_empty() {
            rec.log_static(format!("{base}/xy_time"), &Points3D::clear_fields())
                .map_err(|error| format!("cannot clear empty trigger window: {error}"))?;
        } else {
            rec.log_static(
                format!("{base}/xy_time"),
                &Points3D::new(points)
                    .with_colors(colors)
                    .with_radii(std::iter::repeat_n(0.9_f32, samples.len())),
            )
            .map_err(|error| format!("cannot log trigger window {}: {error}", window.sequence))?;
        }
        let width = self.geometry.width as f32;
        let height = self.geometry.height as f32;
        let plane = vec![
            [-0.5, -0.5, 0.0],
            [width - 0.5, -0.5, 0.0],
            [width - 0.5, height - 0.5, 0.0],
            [-0.5, height - 0.5, 0.0],
            [-0.5, -0.5, 0.0],
        ];
        rec.log_static(
            format!("{base}/trigger_plane"),
            &LineStrips3D::new([plane])
                .with_colors([Color::from_rgb(255, 235, 120)])
                .with_radii([0.6_f32]),
        )
        .map_err(|error| format!("cannot log trigger plane {}: {error}", window.sequence))?;
        let clipped = window.seen > samples.len() as u64;
        let partial = !complete;
        rec.log_static(
            format!("{base}/status"),
            &TextLog::new(format!(
                "trigger_window={} id={} trigger_sensor_time_us={} half_window_us={} observed={} sampled_points={} clipped={} partial={} montage_offset_y={:.3} z=relative_ms polarity=on_orange/off_cyan entity={base}/xy_time",
                window.sequence,
                window.id,
                window.trigger_us,
                self.plan.trigger_half_us,
                window.seen,
                samples.len(),
                clipped,
                partial,
                offset_y
            )),
        )
        .map_err(|error| format!("cannot log trigger window status: {error}"))?;
        self.trigger_points_logged = self
            .trigger_points_logged
            .saturating_add(samples.len() as u64);
        let charge = u64::try_from(samples.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(ESTIMATED_POINT_BYTES)
            .saturating_add(256);
        self.charge(charge, "trigger window")
    }

    fn charge(&mut self, bytes: u64, label: &str) -> Result<(), String> {
        self.estimated_bytes = self.estimated_bytes.saturating_add(bytes);
        if self.estimated_bytes >= self.plan.soft_budget_bytes && self.cutoff_reason.is_none() {
            self.cutoff_reason = Some(format!(
                "visual soft budget reached after {label}: estimated_bytes={} budget_bytes={}",
                self.estimated_bytes, self.plan.soft_budget_bytes
            ));
        }
        Ok(())
    }
}

fn log_scaled(value: u32, maximum: u32) -> u8 {
    if value == 0 || maximum == 0 {
        return 0;
    }
    let scaled = (value as f32 + 1.0).ln() / (maximum as f32 + 1.0).ln() * 255.0;
    scaled.round().clamp(0.0, 255.0) as u8
}

fn surface_value(sample_us: u64, last_us: u64, tau_us: f32) -> u8 {
    if last_us == u64::MAX || sample_us < last_us {
        return 0;
    }
    let age = sample_us.saturating_sub(last_us) as f32;
    let value = (-age / tau_us.max(1.0)).exp() * 255.0;
    value.round().clamp(0.0, 255.0) as u8
}

fn freshness_color(freshness: f32) -> [u8; 3] {
    const STOPS: [(f32, [f32; 3]); 5] = [
        (0.0, [8.0, 2.0, 24.0]),
        (0.25, [86.0, 18.0, 160.0]),
        (0.5, [200.0, 50.0, 60.0]),
        (0.75, [250.0, 170.0, 20.0]),
        (1.0, [255.0, 255.0, 220.0]),
    ];
    let value = freshness.clamp(0.0, 1.0);
    for pair in STOPS.windows(2) {
        let (start, start_color) = pair[0];
        let (end, end_color) = pair[1];
        if value <= end {
            let fraction = (value - start) / (end - start).max(f32::EPSILON);
            return [
                (start_color[0] + (end_color[0] - start_color[0]) * fraction) as u8,
                (start_color[1] + (end_color[1] - start_color[1]) * fraction) as u8,
                (start_color[2] + (end_color[2] - start_color[2]) * fraction) as u8,
            ];
        }
    }
    [255, 255, 220]
}

fn sample_priority(event: NativeEvent, ordinal: u64) -> u64 {
    let seed = event.t_us
        ^ (u64::from(event.x) << 17)
        ^ (u64::from(event.y) << 33)
        ^ (if event.on { 1_u64 } else { 0 }) << 63
        ^ ordinal.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut value = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry(width: u32, height: u32) -> DeviceGeometry {
        DeviceGeometry { width, height }
    }

    #[test]
    fn plan_bounds_long_recordings_and_spatial_grids() {
        let plan = VisualPlan::new(geometry(1280, 720), 3_600_000_000, 64 * 1024 * 1024).unwrap();
        assert!(plan.cadence_us >= MIN_FRAME_CADENCE_US);
        assert!(plan.frames_planned_max <= MAX_EVENT_FRAMES);
        assert_eq!(plan.voxel_width, 160);
        assert_eq!(plan.voxel_height, 90);
        assert_eq!(plan.map_width, 640);
        assert_eq!(plan.map_height, 360);
        assert!(plan.surface_tau_us >= 10_000 && plan.surface_tau_us <= 100_000);
    }

    #[test]
    fn plan_rejects_oversized_geometry_and_zero_budget() {
        assert!(VisualPlan::new(geometry(2000, 1000), 1, 1).is_err());
        assert!(VisualPlan::new(geometry(4, 3), 1, 0).is_err());
    }

    #[test]
    fn log_scaling_and_time_surface_are_monotonic_and_bounded() {
        assert_eq!(log_scaled(0, 10), 0);
        assert_eq!(log_scaled(10, 10), 255);
        assert!(log_scaled(1, 10) < log_scaled(5, 10));
        assert_eq!(surface_value(1_000, u64::MAX, 10_000.0), 0);
        assert_eq!(surface_value(1_000, 1_000, 10_000.0), 255);
        let decayed = surface_value(11_000, 1_000, 10_000.0);
        assert!(decayed > 0 && decayed < 255);
    }

    #[test]
    fn trigger_sampling_respects_the_point_limit() {
        let mut window = TriggerWindow::new(0, 1_000, 7);
        for index in 0..20_000_u64 {
            window.push(
                NativeEvent {
                    t_us: 1_000 + index,
                    x: (index % 4) as u16,
                    y: (index % 3) as u16,
                    on: index % 2 == 0,
                },
                512,
            );
        }
        assert_eq!(window.samples.len(), 512);
        assert_eq!(window.seen, 20_000);
    }

    #[test]
    fn retained_budget_tracks_full_resolution_and_voxel_state() {
        let small = retained_budget_bytes(12);
        let large = retained_budget_bytes(1_000_000);
        assert!(large > small);
        assert!(large < 128 * 1024 * 1024);
    }

    fn decoded_chunks(storage: rerun::sink::MemorySinkStorage) -> Vec<rerun::log::Chunk> {
        storage
            .take()
            .into_iter()
            .filter_map(|message| match message {
                rerun::log::LogMsg::ArrowMsg(_, arrow) => {
                    Some(rerun::log::Chunk::from_arrow_msg(&arrow).unwrap())
                }
                _ => None,
            })
            .collect()
    }

    fn entity_chunks<'a>(
        chunks: &'a [rerun::log::Chunk],
        path: &str,
    ) -> Vec<&'a rerun::log::Chunk> {
        let entity = rerun::external::re_log_types::EntityPath::from(path);
        chunks
            .iter()
            .filter(|chunk| chunk.entity_path() == &entity)
            .collect()
    }

    fn text_rows(chunks: &[rerun::log::Chunk], path: &str) -> String {
        let mut text = String::new();
        for chunk in entity_chunks(chunks, path) {
            for row in 0..chunk.num_rows() {
                for value in chunk
                    .component_batch::<rerun::components::Text>(
                        rerun::TextLog::descriptor_text().component,
                        row,
                    )
                    .unwrap()
                    .unwrap()
                {
                    text.push_str(&value.0);
                    text.push('\n');
                }
            }
        }
        text
    }

    fn image_buffer_lengths(chunks: &[rerun::log::Chunk], path: &str) -> Vec<usize> {
        let mut lengths = Vec::new();
        for chunk in entity_chunks(chunks, path) {
            for row in 0..chunk.num_rows() {
                for buffer in chunk
                    .component_batch::<rerun::components::ImageBuffer>(
                        rerun::Image::descriptor_buffer().component,
                        row,
                    )
                    .unwrap()
                    .unwrap()
                {
                    lengths.push(buffer.0.0.len());
                }
            }
        }
        lengths
    }

    fn point_rows(chunks: &[rerun::log::Chunk], path: &str) -> usize {
        entity_chunks(chunks, path)
            .iter()
            .map(|chunk| chunk.num_rows())
            .sum()
    }

    #[test]
    fn visualizer_logs_the_full_contract_and_finishes_with_limits() {
        let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-contract")
            .memory()
            .unwrap();
        let geometry = geometry(4, 2);
        let plan = VisualPlan::new(geometry, 40_000, 64 * 1024 * 1024).unwrap();
        let mut visuals = EventVisualizer::new(
            geometry,
            plan,
            VisualClock::RelativeSequence("sensor_time_rel_us"),
            Some(0),
        )
        .unwrap();
        visuals.log_static_info(&rec, "unit fixture").unwrap();
        for event in [
            NativeEvent {
                t_us: 1_000,
                x: 0,
                y: 0,
                on: true,
            },
            NativeEvent {
                t_us: 5_000,
                x: 1,
                y: 0,
                on: false,
            },
            NativeEvent {
                t_us: 15_000,
                x: 2,
                y: 1,
                on: true,
            },
        ] {
            visuals.receive_event(&rec, event).unwrap();
            if event.t_us == 5_000 {
                visuals.receive_trigger(&rec, 12_000, 7, true).unwrap();
            }
        }
        let summary = visuals.finish(&rec, Some(25_000), None).unwrap();
        assert_eq!(summary.frames_logged, 2);
        assert_eq!(summary.voxel_frames_logged, 2);
        assert_eq!(summary.trigger_windows_logged, 1);
        assert_eq!(summary.trigger_points_logged, 2);
        assert_eq!(summary.cutoff, None);
        let chunks = decoded_chunks(storage);
        for path in [
            "events/frames/on",
            "events/frames/off",
            "events/frames/polarity",
            "events/surface/on",
            "events/surface/off",
            "events/surface/combined",
            "events/voxel/map",
            "events/voxel/tensor",
            "events/maps/age_ms",
            "events/maps/density",
            "events/maps/rate_hz",
            "events/trigger_windows/000/xy_time",
            "events/trigger_windows/000/trigger_plane",
            "events/visuals/status",
        ] {
            assert!(
                !entity_chunks(&chunks, path).is_empty(),
                "missing visualization entity {path}"
            );
        }
        assert_eq!(
            image_buffer_lengths(&chunks, "events/frames/on"),
            vec![8, 8]
        );
        assert_eq!(
            image_buffer_lengths(&chunks, "events/frames/polarity"),
            vec![24, 24]
        );
        assert!(point_rows(&chunks, "events/trigger_windows/000/xy_time") >= 1);
        let status = text_rows(&chunks, "events/visuals/status");
        assert!(status.contains("FINAL"), "{status}");
        assert!(status.contains("cutoff=not reached"), "{status}");
        let frame_status = text_rows(&chunks, "events/frames");
        assert!(
            frame_status.contains("full_resolution=true"),
            "{frame_status}"
        );
        let trigger_status = text_rows(&chunks, "events/trigger_windows/000/status");
        assert!(
            trigger_status.contains("trigger_sensor_time_us=12000"),
            "{trigger_status}"
        );
        assert!(trigger_status.contains("partial=false"), "{trigger_status}");
    }

    #[test]
    fn sensor_time_zero_is_treated_as_an_observed_event() {
        let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-time-zero")
            .memory()
            .unwrap();
        let geometry = geometry(1, 1);
        let plan = VisualPlan::new(geometry, 10_000, 64 * 1024 * 1024).unwrap();
        let mut visuals = EventVisualizer::new(
            geometry,
            plan,
            VisualClock::RelativeSequence("sensor_time_rel_us"),
            None,
        )
        .unwrap();
        visuals
            .receive_event(
                &rec,
                NativeEvent {
                    t_us: 0,
                    x: 0,
                    y: 0,
                    on: true,
                },
            )
            .unwrap();
        let summary = visuals.finish(&rec, Some(1_000), None).unwrap();
        assert_eq!(summary.frames_logged, 1);
        assert_eq!(summary.surface_frames_logged, 1);
        let chunks = decoded_chunks(storage);
        let surfaces = image_buffer_lengths(&chunks, "events/surface/on");
        assert_eq!(surfaces, vec![1]);
        let mut surface_value = 0_u8;
        for chunk in entity_chunks(&chunks, "events/surface/on") {
            let buffer = chunk
                .component_batch::<rerun::components::ImageBuffer>(
                    rerun::Image::descriptor_buffer().component,
                    0,
                )
                .unwrap()
                .unwrap();
            surface_value = buffer[0].0.0[0];
        }
        assert!(surface_value > 0, "surface value was {surface_value}");
    }

    #[test]
    fn visualizer_budget_cutoff_stops_further_image_generation() {
        let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-cutoff")
            .memory()
            .unwrap();
        let geometry = geometry(4, 2);
        let plan = VisualPlan::new(geometry, 40_000, 1).unwrap();
        let mut visuals = EventVisualizer::new(
            geometry,
            plan,
            VisualClock::RelativeSequence("sensor_time_rel_us"),
            Some(0),
        )
        .unwrap();
        for index in 0..100_u64 {
            visuals
                .receive_event(
                    &rec,
                    NativeEvent {
                        t_us: 1_000 + index * 100,
                        x: (index % 4) as u16,
                        y: (index % 2) as u16,
                        on: index.is_multiple_of(2),
                    },
                )
                .unwrap();
        }
        let summary = visuals.finish(&rec, Some(20_000), None).unwrap();
        assert!(summary.cutoff.is_some());
        assert_eq!(summary.frames_logged, 1);
        assert_eq!(summary.voxel_frames_logged, 0);
        assert_eq!(summary.surface_frames_logged, 0);
        assert_eq!(summary.map_frames_logged, 0);
        let chunks = decoded_chunks(storage);
        let status = text_rows(&chunks, "events/visuals/status");
        assert!(
            status.contains("cutoff=visual soft budget reached"),
            "{status}"
        );
        assert!(entity_chunks(&chunks, "events/voxel/map").is_empty());
    }

    #[test]
    fn visualizer_trigger_window_clips_dense_events_and_reports_it() {
        let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-trigger-clip")
            .memory()
            .unwrap();
        let geometry = geometry(4, 2);
        let plan = VisualPlan {
            max_trigger_points: 64,
            ..VisualPlan::new(geometry, 40_000, 64 * 1024 * 1024).unwrap()
        };
        let mut visuals = EventVisualizer::new(
            geometry,
            plan,
            VisualClock::RelativeSequence("sensor_time_rel_us"),
            Some(0),
        )
        .unwrap();
        visuals.receive_trigger(&rec, 10_000, 3, true).unwrap();
        for index in 0..1_000_u64 {
            visuals
                .receive_event(
                    &rec,
                    NativeEvent {
                        t_us: 9_000 + index,
                        x: (index % 4) as u16,
                        y: (index % 2) as u16,
                        on: index.is_multiple_of(2),
                    },
                )
                .unwrap();
        }
        let summary = visuals.finish(&rec, Some(20_000), None).unwrap();
        assert_eq!(summary.trigger_windows_logged, 1);
        assert_eq!(summary.trigger_points_logged, 64);
        let chunks = decoded_chunks(storage);
        let status = text_rows(&chunks, "events/trigger_windows/000/status");
        assert!(status.contains("clipped=true"), "{status}");
        assert!(status.contains("sampled_points=64"), "{status}");
    }

    #[test]
    fn voxel_volume_populates_all_time_bins_and_sets_rdf_view_coordinates() {
        let (rec, storage) = rerun::RecordingStreamBuilder::new("visuals-voxel-bins")
            .memory()
            .unwrap();
        let geometry = geometry(1280, 720);
        let plan = VisualPlan::new(geometry, 40_000, 64 * 1024 * 1024).unwrap();
        let mut visuals = EventVisualizer::new(
            geometry,
            plan,
            VisualClock::RelativeSequence("sensor_time_rel_us"),
            Some(0),
        )
        .unwrap();
        visuals.log_static_info(&rec, "voxel-bins-fixture").unwrap();
        for bin in 0..VOXEL_BINS {
            let t_us = (bin as u64) * (plan.cadence_us / VOXEL_BINS as u64) + 100;
            visuals
                .receive_event(
                    &rec,
                    NativeEvent {
                        t_us,
                        x: (bin as u16) * 16,
                        y: (bin as u16) * 8,
                        on: bin % 2 == 0,
                    },
                )
                .unwrap();
        }
        visuals.finish(&rec, Some(plan.cadence_us), None).unwrap();
        let chunks = decoded_chunks(storage);
        let mut z_bins = std::collections::BTreeSet::new();
        let mut voxel_sizes = Vec::new();
        for chunk in entity_chunks(&chunks, "events/voxel/map") {
            if let Some(Ok(indices)) = chunk.component_batch::<rerun::components::VoxelIndex>(
                VoxelGridMap::descriptor_voxel_indices().component,
                0,
            ) {
                for index in indices {
                    z_bins.insert(index.0.0[2]);
                }
            }
            if let Some(Ok(sizes)) = chunk.component_batch::<rerun::components::VoxelSize>(
                VoxelGridMap::descriptor_voxel_size().component,
                0,
            ) {
                for size in sizes {
                    voxel_sizes.push(size.0.0);
                }
            }
        }
        let expected_bins: std::collections::BTreeSet<i32> = (0..VOXEL_BINS as i32).collect();
        assert_eq!(z_bins, expected_bins);
        assert_eq!(voxel_sizes.len(), 1);
        assert_eq!(voxel_sizes[0][0], plan.voxel_cell_size as f32);
        assert_eq!(voxel_sizes[0][1], plan.voxel_cell_size as f32);
        assert!(
            (voxel_sizes[0][2] - (plan.cadence_us as f32 / VOXEL_BINS as f32 / 1000.0)).abs()
                < 1e-4
        );
        let mut tensor_checked = false;
        for chunk in entity_chunks(&chunks, "events/voxel/tensor") {
            if let Some(Ok(tensors)) = chunk.component_batch::<rerun::components::TensorData>(
                Tensor::descriptor_data().component,
                0,
            ) {
                for tensor in tensors {
                    assert_eq!(
                        tensor.0.shape,
                        vec![
                            VOXEL_BINS as u64,
                            plan.voxel_height as u64,
                            plan.voxel_width as u64,
                        ]
                    );
                    assert_eq!(
                        tensor.0.names,
                        Some(vec!["time_bin".into(), "height".into(), "width".into()])
                    );
                    let TensorBuffer::U16(values) = &tensor.0.buffer else {
                        panic!("expected u16 voxel tensor");
                    };
                    let cells = plan.voxel_cells();
                    for bin in 0..VOXEL_BINS {
                        let slice = &values[bin * cells..(bin + 1) * cells];
                        assert!(
                            slice.iter().any(|&count| count > 0),
                            "voxel tensor time_bin {bin} was empty"
                        );
                    }
                    tensor_checked = true;
                }
            }
        }
        assert!(tensor_checked, "missing events/voxel/tensor data");
        for path in ["events/voxel/map", "events/trigger_windows"] {
            let has_rdf = entity_chunks(&chunks, path).into_iter().any(|chunk| {
                chunk
                    .component_batch::<rerun::components::ViewCoordinates>(
                        ViewCoordinates::descriptor_xyz().component,
                        0,
                    )
                    .and_then(Result::ok)
                    .is_some_and(|coords| {
                        coords.first().copied() == Some(rerun::components::ViewCoordinates::RDF)
                    })
            });
            assert!(has_rdf, "missing RDF ViewCoordinates on {path}");
        }
    }
}
