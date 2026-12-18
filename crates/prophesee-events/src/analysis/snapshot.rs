use native_stream_types::NativeEvent;
use rerun::{Color, LineStrips3D, Points2D, Points3D, RecordingStream};

use crate::signals_view::log_signal_frame;

use super::config::{
    ANALYSIS_FLUSH_TIMEOUT, MAX_SNAPSHOTS, MAX_XY_POINTS, SPATIAL_WATERMARK_CHECK_FRAMES, TIMELINE,
};
use super::engine::{AnalysisEngine, SignalPublication};
use super::logging::{clear_scalar, log_scalar, relative_time, status_text};
use super::spatial::sample_cell_indices;

impl AnalysisEngine {
    pub(super) fn sample_xy(&mut self, event: NativeEvent) -> Result<(), String> {
        self.xy_raw_events = self
            .xy_raw_events
            .checked_add(1)
            .ok_or_else(|| "XY-time raw event count exceeds uint64".to_string())?;
        let ordinal = self.xy_sample_ordinal;
        self.xy_sample_ordinal = self
            .xy_sample_ordinal
            .checked_add(1)
            .ok_or_else(|| "XY-time source ordinal exceeds uint64".to_string())?;
        let key = (super::spatial::sample_priority(event, ordinal), ordinal);
        if self.xy_sample.len() < MAX_XY_POINTS {
            self.xy_sample.insert(key, event);
        } else if let Some(last) = self.xy_sample.last_key_value().map(|(last, _)| *last)
            && key < last
        {
            self.xy_sample.remove(&last);
            self.xy_sample.insert(key, event);
        }
        Ok(())
    }

    pub(super) fn emit_snapshot(
        &mut self,
        boundary_us: u64,
        skipped_empty_windows: u64,
    ) -> Result<(), String> {
        self.evict_window(boundary_us)?;
        if self.logged_windows >= MAX_SNAPSHOTS {
            return Err(format!(
                "analysis exceeded the bounded {MAX_SNAPSHOTS}-snapshot output budget"
            ));
        }
        let origin = self.origin_us.unwrap_or(boundary_us);
        let relative_us = relative_time(origin, boundary_us)?;
        self.log_signal(boundary_us, relative_us)?;
        let on_count = self.window_on_count;
        let off_count = self.window_off_count;
        let total_count = on_count
            .checked_add(off_count)
            .ok_or_else(|| "window total exceeds uint64".to_string())?;
        let coverage_us = boundary_us.saturating_sub(origin);
        let complete = coverage_us >= self.config.window_us;
        if !self.mode.temporal_output_enabled() {
            self.log_spatial_if_due(boundary_us, relative_us, skipped_empty_windows)?;
            self.trailing_partial_on = 0;
            self.trailing_partial_off = 0;
            self.last_boundary_us = Some(boundary_us);
            self.logged_windows = self.logged_windows.saturating_add(1);
            if !complete {
                self.partial_windows = self.partial_windows.saturating_add(1);
            }
            return self.flush_if_needed();
        }
        {
            let rec = self
                .rec
                .as_ref()
                .ok_or_else(|| "Rerun stream is unavailable".to_string())?;
            log_scalar(
                rec,
                "events/window/total_events",
                relative_us,
                total_count as f64,
            )?;
            log_scalar(rec, "events/window/on_events", relative_us, on_count as f64)?;
            log_scalar(
                rec,
                "events/window/off_events",
                relative_us,
                off_count as f64,
            )?;
            log_scalar(
                rec,
                "events/window/coverage_complete",
                relative_us,
                if complete { 1.0 } else { 0.0 },
            )?;
            if complete {
                let scale = 1_000_000.0 / self.config.window_us as f64;
                let total_rate = total_count as f64 * scale;
                let on_rate = on_count as f64 * scale;
                let off_rate = off_count as f64 * scale;
                log_scalar(
                    rec,
                    "events/temporal/rates/total_hz",
                    relative_us,
                    total_rate,
                )?;
                log_scalar(rec, "events/temporal/rates/on_hz", relative_us, on_rate)?;
                log_scalar(rec, "events/temporal/rates/off_hz", relative_us, off_rate)?;
                log_scalar(rec, "signals/rates/total_hz", relative_us, total_rate)?;
                log_scalar(rec, "signals/rates/on_hz", relative_us, on_rate)?;
                log_scalar(rec, "signals/rates/off_hz", relative_us, off_rate)?;
                if total_count > 0 {
                    let balance = (on_count as f64 - off_count as f64) / total_count as f64;
                    log_scalar(
                        rec,
                        "events/temporal/polarity_balance",
                        relative_us,
                        balance,
                    )?;
                } else {
                    clear_scalar(rec, "events/temporal/polarity_balance", relative_us)?;
                }
            } else {
                for path in [
                    "events/temporal/rates/total_hz",
                    "events/temporal/rates/on_hz",
                    "events/temporal/rates/off_hz",
                    "events/temporal/polarity_balance",
                    "signals/rates/total_hz",
                    "signals/rates/on_hz",
                    "signals/rates/off_hz",
                ] {
                    clear_scalar(rec, path, relative_us)?;
                }
            }
        }
        self.log_spatial_if_due(boundary_us, relative_us, skipped_empty_windows)?;
        let anchor_description = if self.config.xy_time_enabled {
            self.xy_anchor.map_or_else(
                || "no rising trigger observed".to_owned(),
                |(anchor_us, _)| {
                    format!(
                        "latest rising-trigger anchor_sensor_time_us={anchor_us} relative_ms={:.3}",
                        anchor_us.saturating_sub(origin) as f64 / 1000.0
                    )
                },
            )
        } else {
            "XY-time disabled / omitted".to_owned()
        };
        let status = if complete {
            if total_count == 0 {
                format!(
                    "complete empty sensor-time window · boundary={} µs · origin={} µs · coverage={} µs / {} µs · ON=0 OFF=0 total=0 · rates=0 Hz · polarity balance unavailable · {} · skipped_empty_windows={skipped_empty_windows}",
                    boundary_us, origin, coverage_us, self.config.window_us, anchor_description
                )
            } else {
                let balance = (on_count as f64 - off_count as f64) / total_count as f64;
                format!(
                    "complete sensor-time window · boundary={} µs · origin={} µs · coverage={} µs / {} µs · ON={} OFF={} total={} · rates total={:.6} ON={:.6} OFF={:.6} Hz · polarity balance={:.9} · {} · skipped_empty_windows={skipped_empty_windows}",
                    boundary_us,
                    origin,
                    coverage_us,
                    self.config.window_us,
                    on_count,
                    off_count,
                    total_count,
                    total_count as f64 * 1_000_000.0 / self.config.window_us as f64,
                    on_count as f64 * 1_000_000.0 / self.config.window_us as f64,
                    off_count as f64 * 1_000_000.0 / self.config.window_us as f64,
                    balance,
                    anchor_description
                )
            }
        } else {
            format!(
                "partial sensor-time window · boundary={} µs · exact origin={} µs · observed coverage={} µs / {} µs · ON={} OFF={} total={} · rates and polarity balance unavailable · {} · skipped_empty_windows={skipped_empty_windows}",
                boundary_us,
                origin,
                coverage_us,
                self.config.window_us,
                on_count,
                off_count,
                total_count,
                anchor_description
            )
        };
        status_text(self.stream()?, "events/window/status", relative_us, status)?;
        self.trailing_partial_on = 0;
        self.trailing_partial_off = 0;
        self.last_boundary_us = Some(boundary_us);
        self.logged_windows = self.logged_windows.saturating_add(1);
        if !complete {
            self.partial_windows = self.partial_windows.saturating_add(1);
        }
        self.flush_if_needed()
    }

    fn log_signal(&mut self, boundary_us: u64, relative_us: i64) -> Result<(), String> {
        let due = self
            .signal_last_log_us
            .is_none_or(|last| boundary_us.saturating_sub(last) >= self.config.signal.window_us);
        if !due {
            return Ok(());
        }
        self.signal_last_log_us = Some(boundary_us);
        let frame = self.signals.frame_at(boundary_us)?;
        if !frame.complete && !self.signal_publication.started() {
            return Ok(());
        }
        let logged = {
            let rec = self
                .rec
                .as_ref()
                .ok_or_else(|| "Rerun stream is unavailable".to_string())?;
            log_signal_frame(
                rec,
                &frame,
                relative_us,
                self.geometry.width,
                self.geometry.height,
            )?
        };
        if logged {
            self.signal_publication = SignalPublication::Started;
            self.signal_frames_logged = self.signal_frames_logged.saturating_add(1);
        } else {
            self.signal_frames_incomplete = self.signal_frames_incomplete.saturating_add(1);
        }
        Ok(())
    }

    fn log_spatial_if_due(
        &mut self,
        boundary_us: u64,
        relative_us: i64,
        skipped_empty_windows: u64,
    ) -> Result<(), String> {
        if self.spatial_cutoff_reason.is_some() {
            return Ok(());
        }
        let Some(next_spatial_us) = self.next_spatial_us else {
            return Ok(());
        };
        if boundary_us < next_spatial_us {
            self.spatial_temporal_windows_coalesced = self
                .spatial_temporal_windows_coalesced
                .saturating_add(skipped_empty_windows.saturating_add(1));
            return Ok(());
        }
        let cadence_us = self.spatial_plan.cadence_us;
        let scheduled_frames = (boundary_us - next_spatial_us) / cadence_us + 1;
        self.spatial_temporal_windows_coalesced = self
            .spatial_temporal_windows_coalesced
            .saturating_add(skipped_empty_windows)
            .saturating_add(scheduled_frames.saturating_sub(1));
        if self.spatial_frames_logged >= self.spatial_plan.frames_planned_max {
            self.spatial_temporal_windows_coalesced =
                self.spatial_temporal_windows_coalesced.saturating_add(1);
            return Ok(());
        }
        self.log_spatial(boundary_us, relative_us)?;
        self.spatial_frames_logged = self.spatial_frames_logged.saturating_add(1);
        self.last_spatial_us = Some(boundary_us);
        let next_offset = cadence_us.checked_mul(scheduled_frames);
        self.next_spatial_us = next_offset.and_then(|offset| next_spatial_us.checked_add(offset));
        if self
            .spatial_frames_logged
            .is_multiple_of(SPATIAL_WATERMARK_CHECK_FRAMES)
        {
            self.rec
                .as_ref()
                .ok_or_else(|| "Rerun stream is unavailable".to_string())?
                .flush_with_timeout(ANALYSIS_FLUSH_TIMEOUT)
                .map_err(|error| {
                    format!("Rerun stream did not flush for spatial budget check: {error}")
                })?;
            let Some(observed_bytes) = self
                .reservation
                .as_ref()
                .map(crate::rrd_output::RrdOutput::check_budget)
            else {
                return Ok(());
            };
            let observed_bytes = observed_bytes.map_err(|error| error.to_string())?;
            self.spatial_last_observed_rrd_bytes = observed_bytes;
            if observed_bytes >= self.config.spatial_soft_budget_bytes {
                let omitted_cadence_frames = self
                    .next_spatial_us
                    .zip(self.final_sensor_us)
                    .filter(|(next, end)| next <= end)
                    .map_or(0, |(next, end)| (end - next) / cadence_us + 1);
                let omitted_terminal_frame =
                    self.origin_us
                        .zip(self.final_sensor_us)
                        .is_some_and(|(origin, end)| {
                            (end - origin) % cadence_us != 0 && self.last_spatial_us != Some(end)
                        });
                let omitted =
                    omitted_cadence_frames.saturating_add(u64::from(omitted_terminal_frame));
                self.spatial_cutoff_reason = Some(format!(
                    "spatial soft watermark reached after {} sampled frames: output was {observed_bytes} bytes at the configured {}-byte watermark; {omitted} planned spatial frames omitted; exact temporal analysis continues and the primary MCAP is unchanged",
                    self.spatial_frames_logged, self.config.spatial_soft_budget_bytes
                ));
                self.spatial_frames_omitted = omitted;
                status_text(
                    self.stream()?,
                    "analysis/spatial/cutoff",
                    relative_us,
                    self.spatial_cutoff_reason
                        .as_ref()
                        .ok_or_else(|| "spatial cutoff reason is unavailable".to_string())?
                        .clone(),
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn log_spatial(&mut self, boundary_us: u64, relative_us: i64) -> Result<(), String> {
        let mut activity_positions = Vec::new();
        let mut activity_colors = Vec::new();
        let mut activity_radii = Vec::new();
        let mut on_positions = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut on_colors = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut on_radii = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut on_labels = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut off_positions = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut off_colors = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut off_radii = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut off_labels = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_positions = Vec::new();
        let mut age_colors = Vec::new();
        let mut age_radii = Vec::new();
        let mut age_on_positions = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_on_colors = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_on_radii = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_on_labels = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_off_positions = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_off_colors = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_off_radii = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        let mut age_off_labels = Vec::with_capacity(self.spatial_plan.points_per_polarity_view);
        self.age_on_fresh = 0;
        self.age_on_stale = 0;
        self.age_on_unseen =
            u64::try_from(self.pixels.saturating_sub(self.seen_on_cells.len())).unwrap_or(u64::MAX);
        self.age_off_fresh = 0;
        self.age_off_stale = 0;
        self.age_off_unseen = u64::try_from(self.pixels.saturating_sub(self.seen_off_cells.len()))
            .unwrap_or(u64::MAX);
        for &index in &self.seen_on_cells.indices {
            let Some(last_event) = self.last_event.get(index as usize) else {
                return Err(format!(
                    "spatial ON age cell index {index} exceeds analysis cell state"
                ));
            };
            let age_us = boundary_us.saturating_sub(last_event.last_on_us);
            if age_us <= self.config.window_us {
                self.age_on_fresh = self.age_on_fresh.saturating_add(1);
            } else {
                self.age_on_stale = self.age_on_stale.saturating_add(1);
            }
        }
        for &index in &self.seen_off_cells.indices {
            let Some(last_event) = self.last_event.get(index as usize) else {
                return Err(format!(
                    "spatial OFF age cell index {index} exceeds analysis cell state"
                ));
            };
            let age_us = boundary_us.saturating_sub(last_event.last_off_us);
            if age_us <= self.config.window_us {
                self.age_off_fresh = self.age_off_fresh.saturating_add(1);
            } else {
                self.age_off_stale = self.age_off_stale.saturating_add(1);
            }
        }
        let on_indices = sample_cell_indices(
            &self.window_on_cells,
            self.geometry,
            boundary_us,
            true,
            self.spatial_plan.points_per_polarity_view,
        );
        for index in on_indices {
            let x = (index % self.geometry.width as usize) as f32;
            let y = (index / self.geometry.width as usize) as f32;
            let position = (x, y);
            let color = Color::from_rgb(255, 165, 0);
            let Some(&count) = self.window_on.get(index) else {
                return Err(format!(
                    "spatial ON cell index {index} exceeds analysis window counts"
                ));
            };
            let radius = (count as f32).sqrt().max(1.0);
            on_positions.push(position);
            on_colors.push(color);
            on_radii.push(radius);
            on_labels.push(format!("ON {count}"));
            activity_positions.push(position);
            activity_colors.push(color);
            activity_radii.push(radius);
        }
        let off_indices = sample_cell_indices(
            &self.window_off_cells,
            self.geometry,
            boundary_us,
            false,
            self.spatial_plan.points_per_polarity_view,
        );
        for index in off_indices {
            let x = (index % self.geometry.width as usize) as f32;
            let y = (index / self.geometry.width as usize) as f32;
            let position = (x, y);
            let color = Color::from_rgb(0, 210, 255);
            let Some(&count) = self.window_off.get(index) else {
                return Err(format!(
                    "spatial OFF cell index {index} exceeds analysis window counts"
                ));
            };
            let radius = (count as f32).sqrt().max(1.0);
            off_positions.push(position);
            off_colors.push(color);
            off_radii.push(radius);
            off_labels.push(format!("OFF {count}"));
            activity_positions.push(position);
            activity_colors.push(color);
            activity_radii.push(radius);
        }
        let age_on_indices = sample_cell_indices(
            &self.seen_on_cells,
            self.geometry,
            boundary_us,
            true,
            self.spatial_plan.points_per_polarity_view,
        );
        for index in age_on_indices {
            let x = (index % self.geometry.width as usize) as f32;
            let y = (index / self.geometry.width as usize) as f32;
            let Some(last_event) = self.last_event.get(index) else {
                return Err(format!(
                    "spatial ON age cell index {index} exceeds analysis cell state"
                ));
            };
            let age_us = boundary_us.saturating_sub(last_event.last_on_us);
            let position = (x, y);
            let color = if age_us <= self.config.window_us {
                Color::from_rgb(255, 165, 0)
            } else {
                Color::from_rgb(105, 105, 105)
            };
            age_on_positions.push(position);
            age_on_colors.push(color);
            age_on_radii.push(1.0);
            age_on_labels.push(format!("ON age {:.3} ms", age_us as f64 / 1000.0));
            age_positions.push(position);
            age_colors.push(color);
            age_radii.push(1.0);
        }
        let age_off_indices = sample_cell_indices(
            &self.seen_off_cells,
            self.geometry,
            boundary_us,
            false,
            self.spatial_plan.points_per_polarity_view,
        );
        for index in age_off_indices {
            let x = (index % self.geometry.width as usize) as f32;
            let y = (index / self.geometry.width as usize) as f32;
            let Some(last_event) = self.last_event.get(index) else {
                return Err(format!(
                    "spatial OFF age cell index {index} exceeds analysis cell state"
                ));
            };
            let age_us = boundary_us.saturating_sub(last_event.last_off_us);
            let position = (x, y);
            let color = if age_us <= self.config.window_us {
                Color::from_rgb(0, 210, 255)
            } else {
                Color::from_rgb(105, 105, 105)
            };
            age_off_positions.push(position);
            age_off_colors.push(color);
            age_off_radii.push(1.0);
            age_off_labels.push(format!("OFF age {:.3} ms", age_us as f64 / 1000.0));
            age_positions.push(position);
            age_colors.push(color);
            age_radii.push(1.0);
        }
        let sampled_points = activity_positions
            .len()
            .saturating_add(on_positions.len())
            .saturating_add(off_positions.len())
            .saturating_add(age_positions.len())
            .saturating_add(age_on_positions.len())
            .saturating_add(age_off_positions.len());
        self.spatial_points_logged = self
            .spatial_points_logged
            .saturating_add(u64::try_from(sampled_points).unwrap_or(u64::MAX));
        let sampled_on = on_positions.len();
        let sampled_off = off_positions.len();
        let sampled_age_on = age_on_positions.len();
        let sampled_age_off = age_off_positions.len();
        let rec = self
            .rec
            .as_ref()
            .ok_or_else(|| "Rerun stream is unavailable".to_string())?;
        rec.set_time_sequence(TIMELINE, relative_us);
        if activity_positions.is_empty() {
            rec.log("events/activity", &Points2D::clear_fields())
                .map_err(|error| format!("cannot clear Rerun activity points: {error}"))?;
        } else {
            rec.log(
                "events/activity",
                &Points2D::new(activity_positions)
                    .with_colors(activity_colors)
                    .with_radii(activity_radii),
            )
            .map_err(|error| format!("cannot log Rerun activity points: {error}"))?;
        }
        self.log_polarity_points(
            rec,
            "events/activity_on",
            on_positions,
            on_colors,
            on_radii,
            on_labels,
        )?;
        self.log_polarity_points(
            rec,
            "events/activity_off",
            off_positions,
            off_colors,
            off_radii,
            off_labels,
        )?;
        self.log_polarity_points(
            rec,
            "events/age_on_ms",
            age_on_positions,
            age_on_colors,
            age_on_radii,
            age_on_labels,
        )?;
        self.log_polarity_points(
            rec,
            "events/age_off_ms",
            age_off_positions,
            age_off_colors,
            age_off_radii,
            age_off_labels,
        )?;
        if age_positions.is_empty() {
            rec.log("events/age", &Points2D::clear_fields())
                .map_err(|error| format!("cannot clear Rerun age points: {error}"))?;
        } else {
            rec.log(
                "events/age",
                &Points2D::new(age_positions)
                    .with_colors(age_colors)
                    .with_radii(age_radii),
            )
            .map_err(|error| format!("cannot log Rerun age points: {error}"))?;
        }
        status_text(
            rec,
            "events/age_on_ms/status",
            relative_us,
            format!(
                "ON age coverage over all seen sensor cells · fresh={} stale={} unseen={} · threshold={} µs · displayed sampled points={sampled_age_on}",
                self.age_on_fresh, self.age_on_stale, self.age_on_unseen, self.config.window_us
            ),
        )?;
        status_text(
            rec,
            "events/age_off_ms/status",
            relative_us,
            format!(
                "OFF age coverage over all seen sensor cells · fresh={} stale={} unseen={} · threshold={} µs · displayed sampled points={sampled_age_off}",
                self.age_off_fresh, self.age_off_stale, self.age_off_unseen, self.config.window_us
            ),
        )?;
        status_text(
            rec,
            "events/age/state",
            relative_us,
            format!(
                "active ON/OFF cells={}/{} · age state: 0 unseen, 1 fresh (≤{} µs), 2 stale (>{} µs) · full-sensor ON fresh/stale/unseen={}/{}/{} · OFF fresh/stale/unseen={}/{}/{} · sampled point cap={} per polarity/view/frame · displayed ON/OFF count points={sampled_on}/{sampled_off} and age points={sampled_age_on}/{sampled_age_off}",
                self.window_on_cells.len(),
                self.window_off_cells.len(),
                self.config.window_us,
                self.config.window_us,
                self.age_on_fresh,
                self.age_on_stale,
                self.age_on_unseen,
                self.age_off_fresh,
                self.age_off_stale,
                self.age_off_unseen,
                self.spatial_plan.points_per_polarity_view
            ),
        )?;
        Ok(())
    }

    fn log_polarity_points(
        &self,
        rec: &RecordingStream,
        path: &str,
        positions: Vec<(f32, f32)>,
        colors: Vec<Color>,
        radii: Vec<f32>,
        labels: Vec<String>,
    ) -> Result<(), String> {
        if positions.is_empty() {
            rec.log(path, &Points2D::clear_fields())
                .map_err(|error| format!("cannot clear Rerun points {path}: {error}"))?;
        } else {
            rec.log(
                path,
                &Points2D::new(positions)
                    .with_colors(colors)
                    .with_radii(radii)
                    .with_labels(labels),
            )
            .map_err(|error| format!("cannot log Rerun points {path}: {error}"))?;
        }
        Ok(())
    }

    pub(super) fn log_partial_tail(&mut self, end_us: u64) -> Result<(), String> {
        if self.last_boundary_us == Some(end_us) {
            return Ok(());
        }
        if !self.mode.temporal_output_enabled() {
            self.partial_windows = self.partial_windows.saturating_add(1);
            return Ok(());
        }
        let origin = self.origin_us.unwrap_or(end_us);
        let relative_us = relative_time(origin, end_us)?;
        let elapsed = end_us.saturating_sub(self.last_boundary_us.unwrap_or(origin));
        {
            let rec = self
                .rec
                .as_ref()
                .ok_or_else(|| "Rerun stream is unavailable".to_string())?;
            log_scalar(
                rec,
                "events/window/partial_on_events",
                relative_us,
                self.trailing_partial_on as f64,
            )?;
            log_scalar(
                rec,
                "events/window/partial_off_events",
                relative_us,
                self.trailing_partial_off as f64,
            )?;
            for path in [
                "events/temporal/rates/total_hz",
                "events/temporal/rates/on_hz",
                "events/temporal/rates/off_hz",
                "events/temporal/polarity_balance",
                "signals/rates/total_hz",
                "signals/rates/on_hz",
                "signals/rates/off_hz",
            ] {
                clear_scalar(rec, path, relative_us)?;
            }
        }
        status_text(
            self.stream()?,
            "events/window/status",
            relative_us,
            format!(
                "trailing partial sensor-time window · start={} µs · end={} µs · exact origin={} µs · observed duration={} µs / {} µs · exact events ON={} OFF={} · rates and polarity balance unavailable",
                self.last_boundary_us.unwrap_or(origin),
                end_us,
                origin,
                elapsed,
                self.config.window_us,
                self.trailing_partial_on,
                self.trailing_partial_off
            ),
        )?;
        self.partial_windows = self.partial_windows.saturating_add(1);
        self.flush_if_needed()
    }

    pub(super) fn finish_xy(&mut self, end_us: Option<u64>) -> Result<String, String> {
        let origin = self.origin_us.unwrap_or(0);
        let time_us = end_us.unwrap_or(origin);
        let relative = relative_time(origin, time_us)?;
        if !self.config.xy_time_enabled {
            let rec = self.stream()?;
            rec.set_time_sequence(TIMELINE, relative);
            status_text(
                rec,
                "events/xy_time/status",
                relative,
                "disabled / omitted by request; source event count is unchanged".into(),
            )?;
            return Ok("disabled".into());
        }
        let Some((anchor_us, rising_trigger)) = self.xy_final_anchor else {
            let rec = self.stream()?;
            rec.set_time_sequence(TIMELINE, relative);
            rec.log("events/xy_time", &Points3D::clear_fields())
                .map_err(|error| format!("cannot clear empty XY-time points: {error}"))?;
            status_text(
                rec,
                "events/xy_time/status",
                relative,
                "empty: no sensor timestamps".into(),
            )?;
            return Ok("empty".into());
        };
        let anchor_relative = relative_time(origin, anchor_us)?;
        let mut samples = self.xy_sample.values().copied().collect::<Vec<_>>();
        samples.sort_by_key(|event| event.t_us);
        let mut points = Vec::with_capacity(samples.len());
        let mut colors = Vec::with_capacity(samples.len());
        let mut on_points = Vec::new();
        let mut off_points = Vec::new();
        for event in &samples {
            let event_relative = relative_time(origin, event.t_us)?;
            let delta_us = event_relative
                .checked_sub(anchor_relative)
                .ok_or_else(|| "relative XY-time value exceeds signed viewer range".to_string())?;
            let point = (
                f32::from(event.x),
                f32::from(event.y),
                delta_us as f32 / 1000.0,
            );
            points.push(point);
            if event.on {
                on_points.push(point);
            } else {
                off_points.push(point);
            }
            colors.push(if event.on {
                Color::from_rgb(255, 165, 0)
            } else {
                Color::from_rgb(0, 210, 255)
            });
        }
        {
            let rec = self.stream()?;
            rec.set_time_sequence(TIMELINE, relative);
            if points.is_empty() {
                rec.log("events/xy_time", &Points3D::clear_fields())
                    .map_err(|error| format!("cannot clear empty XY-time points: {error}"))?;
            } else {
                rec.log(
                    "events/xy_time",
                    &Points3D::new(points)
                        .with_colors(colors)
                        .with_radii(std::iter::repeat_n(0.8_f32, samples.len())),
                )
                .map_err(|error| format!("cannot log XY-time points: {error}"))?;
            }
            for (path, positions) in [
                ("events/xy_time/on", on_points),
                ("events/xy_time/off", off_points),
            ] {
                if positions.is_empty() {
                    rec.log(path, &Points3D::clear_fields())
                        .map_err(|error| format!("cannot clear XY-time points {path}: {error}"))?;
                } else {
                    rec.log(
                        path,
                        &Points3D::new(positions)
                            .with_colors([if path.ends_with("/on") {
                                Color::from_rgb(255, 165, 0)
                            } else {
                                Color::from_rgb(0, 210, 255)
                            }])
                            .with_radii([0.9_f32]),
                    )
                    .map_err(|error| {
                        format!("cannot log XY-time polarity points {path}: {error}")
                    })?;
                }
            }
            if rising_trigger {
                let width = self.geometry.width as f32;
                let height = self.geometry.height as f32;
                let plane = vec![
                    [-0.5, -0.5, 0.0],
                    [width - 0.5, -0.5, 0.0],
                    [width - 0.5, height - 0.5, 0.0],
                    [-0.5, height - 0.5, 0.0],
                    [-0.5, -0.5, 0.0],
                ];
                rec.log(
                    "events/xy_time/trigger_plane",
                    &LineStrips3D::new([plane])
                        .with_colors([Color::from_rgb(255, 235, 120)])
                        .with_radii([0.6_f32]),
                )
                .map_err(|error| format!("cannot log XY-time trigger plane: {error}"))?;
            } else {
                rec.log(
                    "events/xy_time/trigger_plane",
                    &LineStrips3D::clear_fields(),
                )
                .map_err(|error| format!("cannot clear XY-time trigger plane: {error}"))?;
            }
        }
        let sampled = samples.len();
        let clipped = self.xy_raw_events > sampled as u64;
        let state = if self.xy_raw_events == 0 {
            "empty"
        } else if clipped {
            "clipped"
        } else {
            "complete"
        };
        let anchor_kind = if rising_trigger {
            "latest rising trigger"
        } else {
            "latest sensor timestamp fallback"
        };
        let anchor_text = format!(
            "{anchor_kind} · exact anchor_sensor_time_us={anchor_us} · relative_ms={:.3} · slab_start_us={} · slab_end_us={} · raw_events={} · sampled_events={} · clipped={clipped} · polarity_split=events/xy_time/on|off · trigger_plane={rising_trigger}",
            anchor_relative as f64 / 1000.0,
            self.xy_start_us.unwrap_or(anchor_us),
            self.xy_end_us.unwrap_or(anchor_us),
            self.xy_raw_events,
            sampled
        );
        {
            let rec = self.stream()?;
            status_text(
                rec,
                "events/xy_time/anchor_sensor_time_us",
                relative,
                anchor_text.clone(),
            )?;
            status_text(
                rec,
                "events/xy_time/status",
                relative,
                format!("{state} · {anchor_text}"),
            )?;
            if self.xy_raw_events <= (1_u64 << 53) {
                log_scalar(
                    rec,
                    "events/xy_time/raw_events",
                    relative,
                    self.xy_raw_events as f64,
                )?;
            } else {
                clear_scalar(rec, "events/xy_time/raw_events", relative)?;
            }
            log_scalar(
                rec,
                "events/xy_time/sampled_events",
                relative,
                sampled as f64,
            )?;
            log_scalar(
                rec,
                "events/xy_time/slab_clipped",
                relative,
                if clipped { 1.0 } else { 0.0 },
            )?;
            log_scalar(
                rec,
                "events/xy_time/anchor_is_rising_trigger",
                relative,
                if rising_trigger { 1.0 } else { 0.0 },
            )?;
            log_scalar(
                rec,
                "events/xy_time/anchor_relative_ms",
                relative,
                anchor_relative as f64 / 1000.0,
            )?;
        }
        Ok(state.to_owned())
    }
}
