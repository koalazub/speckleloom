use std::time::Duration;

use native_stream_types::{NativeEvent, NativeTrigger};
use rerun::{
    Color, LineStrips2D, LineStrips3D, Points2D, Points3D, Radius, RecordingStream, TextLog,
    TimeColumn,
};

use crate::observation_scan::{BatchKind, BatchSummary};
use crate::viewer_control::{SENSOR_MICROSECONDS, SENSOR_TIMELINE};
use crate::visuals::{DEFAULT_VISUAL_SOFT_BUDGET_BYTES, EventVisualizer, VisualClock, VisualPlan};
use crate::{DeviceGeometry, ScanContext, SensorRecord};

use super::blueprint::{
    log_space_time_transforms, relative_ms, send_blueprint, sensor_frame_2d, sensor_frame_3d,
};
use super::coverage::DisplayCoverage;
use super::display;
use super::kinematics;
use super::roi;
use super::{
    BATCH_ROWS, FIRST_FLUSH_SPAN_US, MAX_DISPLAYED_EVENTS_PER_POLARITY,
    MAX_DISPLAYED_TRIGGER_EDGES, SPACE_TIME_FRAME_STEP_US,
};

pub(crate) fn times(events: impl IntoIterator<Item = u64>) -> Result<Vec<TimeColumn>, String> {
    let micros = events
        .into_iter()
        .map(i64::try_from)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            format!("Sensor microseconds exceed the exact integer timeline: {error}")
        })?;
    let nanos = micros
        .iter()
        .map(|time| {
            time.checked_mul(1000)
                .ok_or_else(|| "Sensor time exceeds the duration timeline.".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(vec![
        TimeColumn::new_duration_nanos(SENSOR_TIMELINE, nanos),
        TimeColumn::new_sequence(SENSOR_MICROSECONDS, micros),
    ])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlueprintState {
    Pending,
    Sent { has_sensor_timeline: bool },
}

impl BlueprintState {
    pub(super) fn is_sent(self) -> bool {
        matches!(self, Self::Sent { .. })
    }

    pub(super) fn mark_sent(&mut self, has_sensor_timeline: bool) -> bool {
        match self {
            Self::Pending => {
                *self = Self::Sent {
                    has_sensor_timeline,
                };
                true
            }
            Self::Sent { .. } => false,
        }
    }
}

pub(super) struct ObservationWriter {
    pub(super) rec: RecordingStream,
    pub(super) coverage: DisplayCoverage,
    pub(super) events: Vec<NativeEvent>,
    pub(super) first_buffered_event_us: Option<u64>,
    pub(super) last_space_time_frame_us: Option<u64>,
    pub(super) last_space_time_transform_us: Option<u64>,
    pub(super) triggers: Vec<NativeTrigger>,
    pub(super) seen: u64,
    pub(super) polarity_seen: [u64; 2],
    pub(super) polarity_displayed: [u64; 2],
    pub(super) polarity_buffered: [u64; 2],
    pub(super) displayed: u64,
    pub(super) trigger_count: u64,
    pub(super) triggers_displayed: u64,
    pub(super) origin_us: Option<u64>,
    pub(super) last_us: Option<u64>,
    pub(super) geometry: Option<DeviceGeometry>,
    pub(super) blueprint: BlueprintState,
    pub(super) sensor_timeline_logged: bool,
    pub(super) first_flushed: bool,
    pub(super) visual_duration_us: u64,
    pub(super) visuals: Option<EventVisualizer>,
    pub(super) visuals_attempted: bool,
    pub(super) descriptive: display::DescriptiveViews,
    pub(super) roi_session: roi::RoiSession,
    pub(super) kinematics: kinematics::KinematicsSession,
}

impl ObservationWriter {
    pub(super) fn skip(&mut self, summary: &BatchSummary) {
        self.origin_us = self.origin_us.or(summary.times.first_us);
        match summary.kind {
            BatchKind::Events => {
                self.seen += summary.times.count;
                for (seen, count) in self.polarity_seen.iter_mut().zip(summary.polarity_counts) {
                    *seen += count;
                }
            }
            BatchKind::Triggers => self.trigger_count += summary.times.count,
        }
    }

    pub(super) fn receive(
        &mut self,
        record: SensorRecord,
        context: ScanContext,
    ) -> Result<(), String> {
        self.ensure_geometry(context.geometry)?;
        match &record {
            SensorRecord::Event(event) => {
                if self.coverage.contains(event.t_us) {
                    self.last_us = Some(
                        self.last_us
                            .map_or(event.t_us, |previous| previous.max(event.t_us)),
                    );
                }
            }
            SensorRecord::Trigger(trigger) => {
                if self.coverage.contains(trigger.t_us) {
                    self.last_us = Some(
                        self.last_us
                            .map_or(trigger.t_us, |previous| previous.max(trigger.t_us)),
                    );
                }
            }
        }
        match record {
            SensorRecord::Event(event) => {
                self.descriptive
                    .receive(&self.rec, event, context.geometry)?;
                if self.coverage.contains(event.t_us) {
                    self.sensor_timeline_logged = true;
                    self.kinematics.receive_event(&self.rec, event)?;
                    if let Some(visuals) = self.visuals.as_mut() {
                        visuals.receive_event(&self.rec, event)?;
                    }
                }
                self.origin_us.get_or_insert(event.t_us);
                let polarity = usize::from(event.on);
                let seen = self
                    .polarity_seen
                    .get_mut(polarity)
                    .ok_or_else(|| "Recorded event polarity counter is unavailable.".to_owned())?;
                let index = *seen;
                *seen += 1;
                self.seen += 1;
                if self.roi_session.filters_primary_raw_stream() {
                    if self.coverage.contains(event.t_us)
                        && self.roi_session.receive_event(&self.rec, event)?
                    {
                        let first_buffered =
                            *self.first_buffered_event_us.get_or_insert(event.t_us);
                        let buffered_slot =
                            self.polarity_buffered.get_mut(polarity).ok_or_else(|| {
                                "Recorded event polarity counter is unavailable.".to_owned()
                            })?;
                        *buffered_slot += 1;
                        self.events.push(event);
                        if self.events.len() >= BATCH_ROWS
                            || (!self.first_flushed
                                && event.t_us.saturating_sub(first_buffered) >= FIRST_FLUSH_SPAN_US)
                        {
                            self.flush_events()?;
                        }
                    }
                } else {
                    if self.coverage.contains(event.t_us) {
                        self.roi_session.receive_event(&self.rec, event)?;
                    }
                    if self.coverage.contains(event.t_us)
                        && index.is_multiple_of(self.coverage.stride)
                    {
                        let displayed_count = self
                            .polarity_displayed
                            .get(polarity)
                            .copied()
                            .ok_or_else(|| {
                                "Recorded event polarity counter is unavailable.".to_owned()
                            })?;
                        let buffered_count = self
                            .polarity_buffered
                            .get(polarity)
                            .copied()
                            .ok_or_else(|| {
                                "Recorded event polarity counter is unavailable.".to_owned()
                            })?;
                        if displayed_count + buffered_count >= MAX_DISPLAYED_EVENTS_PER_POLARITY {
                            return Err(format!(
                                "Displayed coverage exceeds the {MAX_DISPLAYED_EVENTS_PER_POLARITY}-event capacity per polarity at stride {}. Increase the stride or narrow the interval; the original MCAP is unchanged and this observation is incomplete.",
                                self.coverage.stride
                            ));
                        }
                        let first_buffered =
                            *self.first_buffered_event_us.get_or_insert(event.t_us);
                        let buffered_slot =
                            self.polarity_buffered.get_mut(polarity).ok_or_else(|| {
                                "Recorded event polarity counter is unavailable.".to_owned()
                            })?;
                        *buffered_slot += 1;
                        self.events.push(event);
                        if self.events.len() >= BATCH_ROWS
                            || (!self.first_flushed
                                && event.t_us.saturating_sub(first_buffered) >= FIRST_FLUSH_SPAN_US)
                        {
                            self.flush_events()?;
                        }
                    }
                }
            }
            SensorRecord::Trigger(trigger) => {
                self.origin_us.get_or_insert(trigger.t_us);
                self.trigger_count += 1;
                if self.coverage.contains(trigger.t_us) {
                    self.kinematics.receive_trigger(trigger)?;
                    self.roi_session.receive_trigger(&self.rec, trigger)?;
                    if let Some(visuals) = self.visuals.as_mut() {
                        visuals.receive_trigger(
                            &self.rec,
                            trigger.t_us,
                            trigger.id,
                            trigger.rising,
                        )?;
                    }
                    if self.triggers_displayed + self.triggers.len() as u64
                        >= MAX_DISPLAYED_TRIGGER_EDGES
                    {
                        return Err(format!(
                            "Displayed coverage exceeds the {MAX_DISPLAYED_TRIGGER_EDGES}-edge trigger capacity. Narrow the interval; the original MCAP is unchanged and this observation is incomplete."
                        ));
                    }
                    self.triggers.push(trigger);
                    if !self.first_flushed || self.triggers.len() >= BATCH_ROWS {
                        self.flush_triggers()?;
                    }
                }
            }
        }
        Ok(())
    }

    fn ensure_geometry(&mut self, geometry: Option<DeviceGeometry>) -> Result<(), String> {
        let Some(geometry) = geometry else {
            return Ok(());
        };
        if self.geometry.is_none() && geometry.width > 0 && geometry.height > 0 {
            self.roi_session.ensure_geometry(&self.rec, geometry)?;
            self.kinematics.ensure_geometry(&self.rec, geometry)?;
            self.geometry = Some(geometry);
            self.rec
                .log_static(
                    "events/raw/plane/sensor_frame",
                    &LineStrips2D::new([sensor_frame_2d(geometry)])
                        .with_colors([Color::from_rgb(96, 108, 128)])
                        .with_radii([Radius::new_ui_points(1.0)]),
                )
                .map_err(|error| format!("Cannot log 2D sensor frame: {error}"))?;
            self.rec
                .log_static(
                    "events/raw/cursor_frame",
                    &LineStrips3D::new([sensor_frame_3d(geometry, 0.0)])
                        .with_colors([Color::from_rgb(220, 228, 240)])
                        .with_radii([Radius::new_ui_points(1.5)]),
                )
                .map_err(|error| format!("Cannot log 3D cursor sensor frame: {error}"))?;
        }
        self.ensure_visuals(Some(geometry))
    }

    fn ensure_visuals(&mut self, geometry: Option<DeviceGeometry>) -> Result<(), String> {
        if self.visuals.is_some() || self.visuals_attempted {
            return Ok(());
        }
        let Some(geometry) = geometry else {
            return Ok(());
        };
        self.visuals_attempted = true;
        let plan = match VisualPlan::new(
            geometry,
            self.visual_duration_us,
            DEFAULT_VISUAL_SOFT_BUDGET_BYTES,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                self.rec
                    .log_static(
                        "events/visuals/status",
                        &TextLog::new(format!(
                            "UNAVAILABLE: {error}. Bounded neuromorphic images, surfaces, voxel views, maps and trigger windows were not produced; raw coordinates, point views, counts and rates remain inspectable."
                        )),
                    )
                    .map_err(|error| format!("Cannot report unavailable visualization plan: {error}"))?;
                return Ok(());
            }
        };
        let visuals = match EventVisualizer::new(
            geometry,
            plan,
            VisualClock::SensorMicros {
                sequence: SENSOR_MICROSECONDS,
                duration: SENSOR_TIMELINE,
            },
            None,
        ) {
            Ok(visuals) => visuals,
            Err(error) => {
                self.rec
                    .log_static(
                        "events/visuals/status",
                        &TextLog::new(format!(
                            "UNAVAILABLE: {error}. Bounded neuromorphic images, surfaces, voxel views, maps and trigger windows were not produced; raw coordinates, point views, counts and rates remain inspectable."
                        )),
                    )
                    .map_err(|error| format!("Cannot report unavailable visualizer: {error}"))?;
                return Ok(());
            }
        };
        visuals.log_static_info(&self.rec, "the original MCAP observation")?;
        self.visuals = Some(visuals);
        Ok(())
    }

    pub(super) fn flush_events(&mut self) -> Result<(), String> {
        self.roi_session.flush(&self.rec)?;
        if self.events.is_empty() {
            self.first_buffered_event_us = None;
            return Ok(());
        }
        let origin = self.origin_us.unwrap_or(0);
        for on in [true, false] {
            let events = self
                .events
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
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.5), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode spatial events: {error}"))?;
            self.rec
                .send_columns(
                    format!("events/raw/plane/{suffix}"),
                    times(events.iter().map(|event| event.t_us))?,
                    plane,
                )
                .map_err(|error| format!("Cannot stream spatial events: {error}"))?;
            let space_time = Points3D::update_fields()
                .with_positions(events.iter().map(|event| {
                    [
                        f32::from(event.x),
                        f32::from(event.y),
                        relative_ms(origin, event.t_us),
                    ]
                }))
                .with_colors(std::iter::repeat_n(color, count))
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(2.0), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode spatiotemporal events: {error}"))?;
            self.rec
                .send_columns(
                    format!("events/raw/xy_time/{suffix}"),
                    times(events.iter().map(|event| event.t_us))?,
                    space_time,
                )
                .map_err(|error| format!("Cannot stream spatiotemporal events: {error}"))?;
            let displayed_counter = self
                .polarity_displayed
                .get_mut(usize::from(on))
                .ok_or_else(|| "Recorded event polarity counter is unavailable.".to_owned())?;
            *displayed_counter += count as u64;
        }
        log_space_time_transforms(
            &self.rec,
            &mut self.last_space_time_transform_us,
            origin,
            self.events.iter().map(|event| event.t_us),
        )?;
        if let Some(geometry) = self.geometry {
            let mut frame_times = Vec::new();
            let mut strips = Vec::new();
            for event in &self.events {
                if self
                    .last_space_time_frame_us
                    .is_none_or(|last| event.t_us.saturating_sub(last) >= SPACE_TIME_FRAME_STEP_US)
                {
                    self.last_space_time_frame_us = Some(event.t_us);
                    frame_times.push(event.t_us);
                    strips.push(sensor_frame_3d(geometry, relative_ms(origin, event.t_us)));
                }
            }
            if !frame_times.is_empty() {
                let count = frame_times.len();
                let frames = LineStrips3D::update_fields()
                    .with_strips(strips)
                    .with_colors(std::iter::repeat_n(Color::from_rgb(96, 108, 128), count))
                    .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.0), count))
                    .columns_of_unit_batches()
                    .map_err(|error| format!("Cannot encode 3D sensor frames: {error}"))?;
                self.rec
                    .send_columns(
                        "events/raw/xy_time/sensor_frame",
                        times(frame_times)?,
                        frames,
                    )
                    .map_err(|error| format!("Cannot stream 3D sensor frames: {error}"))?;
            }
        }
        self.displayed += self.events.len() as u64;
        self.polarity_buffered = [0; 2];
        self.events.clear();
        self.first_buffered_event_us = None;
        self.sensor_timeline_logged = true;
        self.flush_first()
    }

    pub(super) fn flush_triggers(&mut self) -> Result<(), String> {
        if self.triggers.is_empty() {
            return Ok(());
        }
        let origin = self.origin_us.unwrap_or(0);
        let trigger_times = self
            .triggers
            .iter()
            .map(|edge| edge.t_us)
            .collect::<Vec<_>>();
        let columns = TextLog::update_fields()
            .with_many_text(self.triggers.iter().map(|edge| {
                format!(
                    "sensor_time_us={} id={} rising={}",
                    edge.t_us, edge.id, edge.rising
                )
            }))
            .columns_of_unit_batches()
            .map_err(|error| format!("Cannot encode recorded trigger edges: {error}"))?;
        self.rec
            .send_columns(
                "triggers/raw/edges",
                times(trigger_times.iter().copied())?,
                columns,
            )
            .map_err(|error| format!("Cannot stream recorded trigger edges: {error}"))?;
        log_space_time_transforms(
            &self.rec,
            &mut self.last_space_time_transform_us,
            origin,
            trigger_times.iter().copied(),
        )?;
        if let Some(geometry) = self.geometry {
            let count = trigger_times.len();
            let planes = LineStrips3D::update_fields()
                .with_strips(
                    trigger_times
                        .iter()
                        .map(|time_us| sensor_frame_3d(geometry, relative_ms(origin, *time_us))),
                )
                .with_colors(std::iter::repeat_n(Color::from_rgb(255, 235, 120), count))
                .with_radii(std::iter::repeat_n(Radius::new_ui_points(1.5), count))
                .columns_of_unit_batches()
                .map_err(|error| format!("Cannot encode 3D trigger planes: {error}"))?;
            self.rec
                .send_columns(
                    "events/raw/xy_time/trigger_planes",
                    times(trigger_times)?,
                    planes,
                )
                .map_err(|error| format!("Cannot stream 3D trigger planes: {error}"))?;
        }
        self.triggers_displayed += self.triggers.len() as u64;
        self.triggers.clear();
        self.sensor_timeline_logged = true;
        self.flush_first()
    }

    pub(super) fn ensure_blueprint_sent(
        &mut self,
        has_sensor_timeline: bool,
    ) -> Result<(), String> {
        if !self.blueprint.mark_sent(has_sensor_timeline) {
            return Ok(());
        }
        let roi_context = self.roi_session.blueprint_info();
        let kinematics_context = self.kinematics.blueprint_info();
        send_blueprint(
            &self.rec,
            has_sensor_timeline,
            self.geometry,
            roi_context,
            kinematics_context,
        )?;
        self.rec
            .flush_with_timeout(Duration::from_secs(5))
            .map_err(|error| format!("Cannot flush observation blueprint: {error}"))?;
        Ok(())
    }

    fn flush_first(&mut self) -> Result<(), String> {
        if !self.first_flushed {
            self.rec
                .flush_with_timeout(Duration::from_secs(5))
                .map_err(|error| format!("Cannot flush initial observations: {error}"))?;
            self.first_flushed = true;
            self.ensure_blueprint_sent(self.sensor_timeline_logged)?;
        }
        Ok(())
    }
}
