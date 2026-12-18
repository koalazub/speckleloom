use std::collections::VecDeque;

use native_stream_types::NativeEvent;
use rerun::{RecordingStream, TextLog, ViewCoordinates};

use crate::DeviceGeometry;

mod frames;
mod plan;
#[cfg(test)]
mod tests;

use frames::TriggerWindow;
pub use plan::{DEFAULT_VISUAL_SOFT_BUDGET_BYTES, VisualClock, VisualPlan, retained_budget_bytes};
use plan::{
    MAX_EVENT_FRAMES, MAX_MAP_FRAMES, MAX_SURFACE_FRAMES, MAX_TRIGGER_HISTORY_EVENTS,
    MAX_VOXEL_FRAMES, VisualSummary,
};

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
        let width = match usize::try_from(geometry.width) {
            Ok(width) => width,
            Err(error) => {
                return Err(format!(
                    "visualization pixel count overflows usize: {error}"
                ));
            }
        };
        let height = match usize::try_from(geometry.height) {
            Ok(height) => height,
            Err(error) => {
                return Err(format!(
                    "visualization pixel count overflows usize: {error}"
                ));
            }
        };
        let pixels = width
            .checked_mul(height)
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
            let (Some(count), Some(last)) = (
                self.on_counts.get_mut(index),
                self.last_on_us.get_mut(index),
            ) else {
                return Err("event coordinate exceeds visualization buffers".to_string());
            };
            *count = count
                .checked_add(1)
                .ok_or_else(|| "ON accumulation count exceeds uint32".to_string())?;
            *last = event.t_us;
        } else {
            let (Some(count), Some(last)) = (
                self.off_counts.get_mut(index),
                self.last_off_us.get_mut(index),
            ) else {
                return Err("event coordinate exceeds visualization buffers".to_string());
            };
            *count = count
                .checked_add(1)
                .ok_or_else(|| "OFF accumulation count exceeds uint32".to_string())?;
            *last = event.t_us;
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
            let count = self.voxel_on.get_mut(slot).ok_or_else(|| {
                "event coordinate exceeds visualization voxel buffers".to_string()
            })?;
            *count = count
                .checked_add(1)
                .ok_or_else(|| "ON voxel count exceeds uint32".to_string())?;
        } else {
            let count = self.voxel_off.get_mut(slot).ok_or_else(|| {
                "event coordinate exceeds visualization voxel buffers".to_string()
            })?;
            *count = count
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
