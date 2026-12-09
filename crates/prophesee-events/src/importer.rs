use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mcap::{
    parse_record,
    records::Record,
    sans_io::{SummaryReadEvent, SummaryReader, SummaryReaderOptions},
};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, PiezoSample};
use rerun::{
    Color, LineStrips2D, LineStrips3D, Points2D, Points3D, Radius, RecordingStream,
    RecordingStreamBuilder, Scalars, TextLog, TimeColumn, Transform3D, ViewCoordinates,
    blueprint::{
        Blueprint, ContainerLike, Horizontal, Spatial2DView, Spatial3DView, Tabs, TensorView,
        TextLogView, TimePanel, TimeSeriesView, Vertical,
    },
    log::{ChunkBatcherConfig, LogMsg},
};
use sha2::{Digest, Sha256};

use super::observation_scan::{BatchCache, BatchKind, BatchSummary, ScanVisitor, SensorInterval};
use super::viewer_control::{SENSOR_MICROSECONDS, SENSOR_TIMELINE, ViewerConnection};
use super::visuals::{DEFAULT_VISUAL_SOFT_BUDGET_BYTES, EventVisualizer, VisualClock, VisualPlan};
use super::{
    DeviceGeometry, NativeEvent, NativeTrigger, ScanContext, SensorRecord, file_identity,
    scan_mcap_visiting, verify_input_unchanged,
};

mod display;
mod kinematics;
mod roi;

pub use roi::{
    ResolvedTriggerWindow, SpatialRoi, TriggerEdgeFilter, TriggerInventory, TriggerWindowSpec,
    list_triggers, resolve_trigger_window,
};

const BATCH_ROWS: usize = 2048;
const FIRST_FLUSH_SPAN_US: u64 = 50_000;
const RAW_PLANE_TRAIL_NS: i64 = 50_000_000;
const SPACE_TIME_HALF_WINDOW_NS: i64 = 250_000_000;
const SPACE_TIME_FRAME_STEP_US: u64 = 100_000;
const SPACE_TIME_TRANSFORM_STEP_US: u64 = 10_000;
const PIPELINE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_DISPLAYED_EVENTS_PER_POLARITY: u64 = 100_000;
pub const MAX_DISPLAYED_TRIGGER_EDGES: u64 = 100_000;
pub const OVERVIEW_STRIDE: u64 = 256;

struct SourceReference(PathBuf);

impl SourceReference {
    fn new(input: &Path) -> Result<Self, String> {
        let source = input
            .canonicalize()
            .map_err(|error| format!("Cannot resolve original MCAP: {error}"))?;
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("Cannot allocate a source reference: {error}"))?
            .as_nanos();
        let reference = std::env::temp_dir().join(format!(
            "prophesee-source-{}-{unique}.prophesee",
            std::process::id()
        ));
        std::os::unix::fs::symlink(source, &reference)
            .map_err(|error| format!("Cannot reference original MCAP for Rerun: {error}"))?;
        Ok(Self(reference))
    }
}

impl Drop for SourceReference {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayCoverage {
    pub start_us: u64,
    pub end_us_exclusive: u128,
    pub stride: u64,
    pub roi: Option<SpatialRoi>,
    pub compare_roi: Option<SpatialRoi>,
    pub anchor_us: Option<u64>,
}

impl DisplayCoverage {
    pub const DEFAULT: Self = Self {
        start_us: 0,
        end_us_exclusive: (u64::MAX as u128) + 1,
        stride: OVERVIEW_STRIDE,
        roi: None,
        compare_roi: None,
        anchor_us: None,
    };
}

impl Default for DisplayCoverage {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl DisplayCoverage {
    pub fn validate(self) -> Result<Self, String> {
        if self.stride == 0
            || self.end_us_exclusive <= u128::from(self.start_us)
            || self.end_us_exclusive > u128::from(u64::MAX) + 1
        {
            return Err("Display coverage requires a positive stride and a nonempty half-open sensor-time interval.".into());
        }
        if let Some(roi) = self.roi {
            SpatialRoi::new(
                roi.x_min,
                roi.y_min,
                roi.x_max_exclusive,
                roi.y_max_exclusive,
            )?;
        }
        if let Some(compare) = self.compare_roi {
            if self.roi.is_none() {
                return Err("Compare spatial ROI requires a primary --roi.".into());
            }
            SpatialRoi::new(
                compare.x_min,
                compare.y_min,
                compare.x_max_exclusive,
                compare.y_max_exclusive,
            )?;
        }
        Ok(self)
    }

    pub fn is_bounded(self) -> bool {
        self.end_us_exclusive <= u128::from(u64::MAX)
    }

    fn contains(self, time_us: u64) -> bool {
        time_us >= self.start_us && u128::from(time_us) < self.end_us_exclusive
    }
}

struct SourceStatistics {
    metadata: Option<BTreeMap<String, String>>,
    event_upper_bound: u64,
    trigger_messages: u64,
    duration_us: Option<u64>,
}

fn coverage_duration_us(coverage: DisplayCoverage) -> Option<u64> {
    if coverage.end_us_exclusive > u128::from(u64::MAX) {
        return None;
    }
    u64::try_from(coverage.end_us_exclusive - u128::from(coverage.start_us)).ok()
}

fn image_interval_us(duration_us: u64) -> u64 {
    const MAX_IMAGE_FRAMES: u64 = 32;
    duration_us
        .div_ceil(MAX_IMAGE_FRAMES)
        .max(display::WINDOW_US)
        .div_ceil(display::WINDOW_US)
        * display::WINDOW_US
}

pub fn capacity_safe_overview(input: &Path, coverage: DisplayCoverage) -> DisplayCoverage {
    let open_ended = coverage.end_us_exclusive > u128::from(u64::MAX);
    if coverage.stride != OVERVIEW_STRIDE || !open_ended {
        return coverage;
    }
    let Some(statistics) = source_statistics(input) else {
        return coverage;
    };
    let events_total = statistics
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("events_total"))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(statistics.event_upper_bound);
    if events_total == 0 {
        return coverage;
    }
    DisplayCoverage {
        stride: capacity_safe_stride(events_total),
        ..coverage
    }
}

fn capacity_safe_stride(events_total: u64) -> u64 {
    OVERVIEW_STRIDE.max(events_total.div_ceil(MAX_DISPLAYED_EVENTS_PER_POLARITY))
}

fn source_statistics(input: &Path) -> Option<SourceStatistics> {
    let mut file = File::open(input).ok()?;
    let size = file.metadata().ok()?.len();
    let mut reader = SummaryReader::new_with_options(
        SummaryReaderOptions::default()
            .with_file_size(size)
            .with_record_length_limit(super::MAX_MCAP_RECORD_BYTES),
    );
    while let Some(event) = reader.next_event() {
        match event.ok()? {
            SummaryReadEvent::ReadRequest(count) => {
                let read = file.read(reader.insert(count)).ok()?;
                reader.notify_read(read);
            }
            SummaryReadEvent::SeekRequest(position) => {
                let position = file.seek(position).ok()?;
                reader.notify_seeked(position);
            }
        }
    }
    let summary = reader.finish()?;
    let event_messages = summary.stats.as_ref().map_or(0, |statistics| {
        summary
            .channels
            .iter()
            .filter(|(_, channel)| channel.topic == "/events")
            .filter_map(|(id, _)| statistics.channel_message_counts.get(id).copied())
            .sum::<u64>()
    });
    let trigger_messages = summary.stats.as_ref().map_or(0, |statistics| {
        summary
            .channels
            .iter()
            .filter(|(_, channel)| channel.topic == "/triggers")
            .filter_map(|(id, _)| statistics.channel_message_counts.get(id).copied())
            .sum::<u64>()
    });
    let event_upper_bound = event_messages.saturating_mul(MAX_NATIVE_BATCH_EVENTS as u64);
    let duration_us = summary
        .stats
        .as_ref()
        .and_then(|statistics| {
            statistics
                .message_end_time
                .checked_sub(statistics.message_start_time)
        })
        .map(|nanoseconds| nanoseconds / 1_000);
    let metadata = summary
        .metadata_indexes
        .iter()
        .find(|index| index.name == "run_stats")
        .and_then(|index| {
            let length = usize::try_from(index.length).ok()?;
            if !(9..=super::MAX_MCAP_RECORD_BYTES).contains(&length) {
                return None;
            }
            file.seek(SeekFrom::Start(index.offset)).ok()?;
            let mut record = vec![0_u8; length];
            file.read_exact(&mut record).ok()?;
            match parse_record(record[0], &record[9..]).ok()? {
                Record::Metadata(metadata) => Some(metadata.metadata),
                _ => None,
            }
        });
    Some(SourceStatistics {
        metadata,
        event_upper_bound,
        trigger_messages,
        duration_us,
    })
}

fn expects_sensor_timeline(input: &Path) -> bool {
    let Some(statistics) = source_statistics(input) else {
        return true;
    };
    let events_total = statistics
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("events_total"))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(statistics.event_upper_bound);
    events_total > 0 || statistics.trigger_messages > 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceSummary {
    pub recording_completion_status: &'static str,
    pub events_seen: u64,
    pub events_displayed: u64,
    pub triggers_seen: u64,
    pub triggers_displayed: u64,
}

pub fn source_application_id(input: &Path) -> Result<String, String> {
    let canonical = input
        .canonicalize()
        .map_err(|error| format!("Cannot resolve MCAP source: {error}"))?;
    let metadata = canonical
        .metadata()
        .map_err(|error| format!("Cannot identify MCAP source: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP source must be a regular file.".into());
    }
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_os_str().as_encoded_bytes());
    hasher.update(format!("{:?}", file_identity(&metadata)).as_bytes());
    Ok(format!(
        "prophesee-source-{}",
        super::hex_digest(&hasher.finalize().into())
    ))
}

fn times(events: impl IntoIterator<Item = u64>) -> Result<Vec<TimeColumn>, String> {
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
enum BlueprintState {
    Pending,
    Sent { has_sensor_timeline: bool },
}

impl BlueprintState {
    fn is_sent(self) -> bool {
        matches!(self, Self::Sent { .. })
    }

    fn mark_sent(&mut self, has_sensor_timeline: bool) -> bool {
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

fn sensor_frame_2d(geometry: DeviceGeometry) -> [[f32; 2]; 5] {
    let max_x = geometry.width as f32 - 0.5;
    let max_y = geometry.height as f32 - 0.5;
    [
        [-0.5, -0.5],
        [max_x, -0.5],
        [max_x, max_y],
        [-0.5, max_y],
        [-0.5, -0.5],
    ]
}

fn sensor_frame_3d(geometry: DeviceGeometry, z_ms: f32) -> [[f32; 3]; 5] {
    let max_x = geometry.width as f32 - 0.5;
    let max_y = geometry.height as f32 - 0.5;
    [
        [-0.5, -0.5, z_ms],
        [max_x, -0.5, z_ms],
        [max_x, max_y, z_ms],
        [-0.5, max_y, z_ms],
        [-0.5, -0.5, z_ms],
    ]
}

fn relative_ms(origin_us: u64, time_us: u64) -> f32 {
    ((i128::from(time_us) - i128::from(origin_us)) as f64 / 1000.0) as f32
}

struct ObservationWriter {
    rec: RecordingStream,
    coverage: DisplayCoverage,
    events: Vec<NativeEvent>,
    first_buffered_event_us: Option<u64>,
    last_space_time_frame_us: Option<u64>,
    last_space_time_transform_us: Option<u64>,
    triggers: Vec<NativeTrigger>,
    seen: u64,
    polarity_seen: [u64; 2],
    polarity_displayed: [u64; 2],
    polarity_buffered: [u64; 2],
    displayed: u64,
    trigger_count: u64,
    triggers_displayed: u64,
    origin_us: Option<u64>,
    last_us: Option<u64>,
    geometry: Option<DeviceGeometry>,
    blueprint: BlueprintState,
    sensor_timeline_logged: bool,
    first_flushed: bool,
    visual_duration_us: u64,
    visuals: Option<EventVisualizer>,
    visuals_attempted: bool,
    descriptive: display::DescriptiveViews,
    roi_session: roi::RoiSession,
    kinematics: kinematics::KinematicsSession,
}

impl ObservationWriter {
    fn skip(&mut self, summary: &BatchSummary) {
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

    fn receive(&mut self, record: SensorRecord, context: ScanContext) -> Result<(), String> {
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
                let index = self.polarity_seen[polarity];
                self.polarity_seen[polarity] += 1;
                self.seen += 1;
                if self.roi_session.filters_primary_raw_stream() {
                    if self.coverage.contains(event.t_us)
                        && self.roi_session.receive_event(&self.rec, event)?
                    {
                        let first_buffered =
                            *self.first_buffered_event_us.get_or_insert(event.t_us);
                        self.polarity_buffered[polarity] += 1;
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
                        let _ = self.roi_session.receive_event(&self.rec, event)?;
                    }
                    if self.coverage.contains(event.t_us)
                        && index.is_multiple_of(self.coverage.stride)
                    {
                        if self.polarity_displayed[polarity] + self.polarity_buffered[polarity]
                            >= MAX_DISPLAYED_EVENTS_PER_POLARITY
                        {
                            return Err(format!(
                                "Displayed coverage exceeds the {MAX_DISPLAYED_EVENTS_PER_POLARITY}-event capacity per polarity at stride {}. Increase the stride or narrow the interval; the original MCAP is unchanged and this observation is incomplete.",
                                self.coverage.stride
                            ));
                        }
                        let first_buffered =
                            *self.first_buffered_event_us.get_or_insert(event.t_us);
                        self.polarity_buffered[polarity] += 1;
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

    fn flush_events(&mut self) -> Result<(), String> {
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
            self.polarity_displayed[usize::from(on)] += count as u64;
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

    fn flush_triggers(&mut self) -> Result<(), String> {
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

    fn ensure_blueprint_sent(&mut self, has_sensor_timeline: bool) -> Result<(), String> {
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

fn log_space_time_transforms(
    rec: &RecordingStream,
    last_transform_us: &mut Option<u64>,
    origin: u64,
    timestamps: impl IntoIterator<Item = u64>,
) -> Result<(), String> {
    let mut transform_times = Vec::new();
    let mut translations = Vec::new();
    let mut last_seen = None;
    for time_us in timestamps {
        last_seen = Some(time_us);
        if last_transform_us
            .is_none_or(|last| time_us.saturating_sub(last) >= SPACE_TIME_TRANSFORM_STEP_US)
        {
            *last_transform_us = Some(time_us);
            transform_times.push(time_us);
            translations.push([0.0_f32, 0.0_f32, -relative_ms(origin, time_us)]);
        }
    }
    if let Some(last_us) = last_seen
        && last_transform_us.is_none_or(|last| last_us > last)
    {
        *last_transform_us = Some(last_us);
        transform_times.push(last_us);
        translations.push([0.0_f32, 0.0_f32, -relative_ms(origin, last_us)]);
    }
    if transform_times.is_empty() {
        return Ok(());
    }
    let transforms = Transform3D::update_fields()
        .with_many_translation(translations)
        .columns_of_unit_batches()
        .map_err(|error| format!("Cannot encode 3D space-time cursor transforms: {error}"))?;
    rec.send_columns("events/raw/xy_time", times(transform_times)?, transforms)
        .map_err(|error| format!("Cannot stream 3D space-time cursor transforms: {error}"))
}

fn send_blueprint(
    rec: &RecordingStream,
    has_sensor_timeline: bool,
    geometry: Option<DeviceGeometry>,
    roi_context: Option<roi::RoiBlueprintInfo>,
    kinematics_context: Option<kinematics::KinematicsBlueprintInfo>,
) -> Result<(), String> {
    use rerun::datatypes::{Range1D, Range2D, TimeInt, TimeRange, TimeRangeBoundary};
    use rerun::external::re_sdk_types::blueprint::{
        archetypes::{SpatialInformation, VisibleTimeRanges, VisualBounds2D},
        components::VisibleTimeRange,
    };
    let application_id = rec
        .store_info()
        .ok_or_else(|| "Observation recording is unavailable for its blueprint.".to_owned())?
        .application_id()
        .clone();
    let blueprint_path = |view: &ContainerLike| match view {
        ContainerLike::View(view) => view.blueprint_path(),
        _ => unreachable!(),
    };
    let overview_space_time: ContainerLike =
        Spatial3DView::new("Space-time · x, y px · z ms (±250 ms)")
            .with_origin("events/raw")
            .with_contents(["events/raw/xy_time/**", "events/raw/cursor_frame"])
            .into();
    let overview_space_time_path = blueprint_path(&overview_space_time);
    let plane: ContainerLike = Spatial2DView::new("Raw events · ON orange · OFF cyan (last 50 ms)")
        .with_origin("events/raw/plane")
        .with_contents(["events/raw/plane/**"])
        .into();
    let plane_path = blueprint_path(&plane);
    let space_time: ContainerLike = Spatial3DView::new("Space-time · x, y px · z ms (±250 ms)")
        .with_origin("events/raw")
        .with_contents(["events/raw/xy_time/**", "events/raw/cursor_frame"])
        .into();
    let space_time_path = blueprint_path(&space_time);
    let overview = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Activity · events/cell/50 ms")
                .with_origin("events/inspection/activity")
                .into(),
            Spatial2DView::new("Last-event age · ms")
                .with_origin("events/inspection/age_ms")
                .into(),
            overview_space_time,
        ])
        .with_name("Spatial activity and space-time")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Event rate · events/s")
                .with_origin("events/inspection/rates")
                .with_contents(["events/inspection/rates/**"])
                .into(),
            TimeSeriesView::new("Window counts · events/50 ms")
                .with_origin("events/inspection/counts")
                .with_contents(["events/inspection/counts/**"])
                .into(),
        ])
        .with_name("Temporal rates and counts")
        .into(),
    ])
    .with_name("Overview");
    let raw = Vertical::new([
        Horizontal::new([plane, space_time])
            .with_name("Plane and space-time")
            .into(),
        TextLogView::new("XY-time interpretation and limits")
            .with_origin("events/visuals/xy_time_status")
            .into(),
    ])
    .with_name("Raw events");
    let polarity = Horizontal::new([
        Spatial2DView::new("ON activity · events/cell/50 ms")
            .with_origin("events/inspection/on")
            .into(),
        Spatial2DView::new("OFF activity · events/cell/50 ms")
            .with_origin("events/inspection/off")
            .into(),
    ])
    .with_name("Polarity");
    let timing = Vertical::new([
        TimeSeriesView::new("Polarity balance · −1 OFF to +1 ON")
            .with_origin("events/inspection/polarity_balance")
            .into(),
        TextLogView::new("Recorded trigger edges")
            .with_origin("triggers/raw/edges")
            .into(),
    ])
    .with_name("Timing");
    let contact = Vertical::new([
        TimeSeriesView::new("Piezo pin voltage · mV (device clock)")
            .with_origin("piezo/voltage_mv")
            .with_contents(["piezo/voltage_mv"])
            .into(),
        TextLogView::new("Piezo status and onset candidates")
            .with_origin("piezo")
            .with_contents(["piezo/status", "piezo/onsets"])
            .into(),
    ])
    .with_row_shares([2.0, 1.0])
    .with_name("Contact");
    let frames = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Full-resolution ON event frame · log1p intensity")
                .with_origin("events/frames/on")
                .into(),
            Spatial2DView::new("Full-resolution OFF event frame · log1p intensity")
                .with_origin("events/frames/off")
                .into(),
        ])
        .with_name("Polarity-separated accumulation")
        .into(),
        Spatial2DView::new("Full-resolution polarity frame · ON orange · OFF cyan")
            .with_origin("events/frames/polarity")
            .into(),
        TextLogView::new("Accumulation interval, counts and sampling limits")
            .with_origin("events/frames")
            .into(),
    ])
    .with_name("Event frames");
    let surface = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Exponential time surface · ON")
                .with_origin("events/surface/on")
                .into(),
            Spatial2DView::new("Exponential time surface · OFF")
                .with_origin("events/surface/off")
                .into(),
        ])
        .with_name("SAE / exponential decay")
        .into(),
        Spatial2DView::new("Combined time surface · ON orange · OFF cyan")
            .with_origin("events/surface/combined")
            .into(),
        TextLogView::new("Surface decay constant and sampling limits")
            .with_origin("events/surface/status")
            .into(),
    ])
    .with_name("Time surface");
    let voxel_map: ContainerLike =
        Spatial3DView::new("Spatiotemporal voxel volume · x, y px · z ms")
            .with_origin("events/voxel/map")
            .into();
    let voxel_map_path = blueprint_path(&voxel_map);
    let voxel = Vertical::new([
        Horizontal::new([
            voxel_map,
            TensorView::new("Voxel tensor · bins × height × width")
                .with_origin("events/voxel/tensor")
                .into(),
        ])
        .with_name("Volume and tensor")
        .into(),
        TextLogView::new("Voxel bins, grid, stride, tensor shape and limits")
            .with_origin("events/voxel/status")
            .into(),
    ])
    .with_name("Voxel volume");
    let maps = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Event age · bright recent · black unseen")
                .with_origin("events/maps/age_ms")
                .into(),
            Spatial2DView::new("Event density · log-scaled counts")
                .with_origin("events/maps/density")
                .into(),
            Spatial2DView::new("Event rate · Hz")
                .with_origin("events/maps/rate_hz")
                .into(),
        ])
        .with_name("Age, density and rate")
        .into(),
        TextLogView::new("Map scales, clipping and sampling limits")
            .with_origin("events/maps/status")
            .into(),
    ])
    .with_name("Age / density / rate");
    let trigger_windows_view: ContainerLike =
        Spatial3DView::new("Trigger-aligned XY-time windows · montage separated along +Y")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into();
    let trigger_windows_path = blueprint_path(&trigger_windows_view);
    let triggers = Vertical::new([
        trigger_windows_view,
        TextLogView::new("Trigger window completeness, clipping and montage offset")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into(),
    ])
    .with_name("Trigger windows");
    let mut limit_views: Vec<ContainerLike> = vec![
        TextLogView::new("Visual entity layout, formulas and sampling limits")
            .with_origin("events/visuals/info")
            .into(),
        TextLogView::new("Visual sampling, budgets, omissions and final status")
            .with_origin("events/visuals/status")
            .into(),
        TextLogView::new("Descriptive display and inspection limits")
            .with_origin("recording/display")
            .into(),
    ];
    let mut roi_cube_paths = Vec::new();
    let mut kinematics_surface_paths = Vec::new();
    let mut kinematics_patch_paths = Vec::new();
    let mut kinematics_collapse_path = None;
    let mut tabs: Vec<ContainerLike> = Vec::new();
    if let Some(kctx) = kinematics_context {
        let bin_label = if kctx.bin_us == 1_000 {
            "1 ms".to_owned()
        } else if kctx.bin_us.is_multiple_of(1_000) {
            format!("{} ms", kctx.bin_us / 1_000)
        } else {
            format!("{} µs", kctx.bin_us)
        };
        let flow_field: ContainerLike = Spatial2DView::new(format!(
            "Event-native speckle flow · {}×{} px · SAE + velocity vectors ({bin_label})",
            kctx.analysis_region.width_px(),
            kctx.analysis_region.height_px(),
        ))
        .with_origin("kinematics/flow_field")
        .with_contents(["kinematics/flow_field/**"])
        .into();
        kinematics_surface_paths.push(blueprint_path(&flow_field));
        let spatial_dist: ContainerLike =
            Spatial2DView::new("Spatial distribution · beam-normalised coherence & 2σ footprint")
                .with_origin("kinematics/spatial")
                .with_contents(["kinematics/spatial/**"])
                .into();
        kinematics_surface_paths.push(blueprint_path(&spatial_dist));
        let speckle_flow_tab = Vertical::new([
            Horizontal::new([flow_field, spatial_dist])
                .with_column_shares([1.25, 1.0])
                .with_name("Event-native flow field and spatial distribution")
                .into(),
            Horizontal::new([
                TimeSeriesView::new(format!(
                    "{bin_label} event & coherent flow rate · kEvents/s"
                ))
                .with_origin("kinematics/rates")
                .with_contents(["kinematics/rates/**"])
                .into(),
                Vertical::new([
                    TimeSeriesView::new(format!(
                        "{bin_label} speckle rate derivative · d(same-pol)/dt"
                    ))
                    .with_origin("kinematics/derivatives")
                    .with_contents(["kinematics/derivatives/**"])
                    .into(),
                    TimeSeriesView::new(format!(
                        "{bin_label} flow acceleration & boiling rate · |dv/dt| & d(boil)/dt"
                    ))
                    .with_origin("kinematics/kinematic_deriv")
                    .with_contents(["kinematics/kinematic_deriv/**"])
                    .into(),
                ])
                .with_name("Speckle change derivatives")
                .into(),
                TimeSeriesView::new(format!(
                    "{bin_label} speckle velocity · SAE vs ZNCC (px/ms)"
                ))
                .with_origin("kinematics/velocity")
                .with_contents(["kinematics/velocity/**"])
                .into(),
            ])
            .with_column_shares([1.0, 1.15, 1.0])
            .with_name("Millisecond flow, derivatives and velocity")
            .into(),
        ])
        .with_row_shares([1.15, 1.0])
        .with_name(format!("Speckle Flow ({bin_label})"));
        tabs.push(speckle_flow_tab.into());

        let patch_dim = format!(
            "{}×{} px",
            kctx.patch_roi.width_px(),
            kctx.patch_roi.height_px()
        );
        let fps30_view: ContainerLike = Spatial2DView::new(format!(
            "Simulated 30 fps (33.3 ms) · {patch_dim} · motion-blurred"
        ))
        .with_origin("kinematics/frames_vs_events/fps30")
        .into();
        kinematics_patch_paths.push(blueprint_path(&fps30_view));
        let fps100_view: ContainerLike = Spatial2DView::new(format!(
            "Simulated 100 fps (10 ms) · {patch_dim} · past grain ceiling"
        ))
        .with_origin("kinematics/frames_vs_events/fps100")
        .into();
        kinematics_patch_paths.push(blueprint_path(&fps100_view));
        let event_native_view: ContainerLike = Spatial2DView::new(format!(
            "Event-native moving speckles · {patch_dim} · SAE + flow arrows"
        ))
        .with_origin("kinematics/frames_vs_events/event_native")
        .with_contents(["kinematics/frames_vs_events/event_native/**"])
        .into();
        kinematics_patch_paths.push(blueprint_path(&event_native_view));
        let mut compare_top = vec![fps30_view, fps100_view, event_native_view];
        if let Some(ctx) = roi_context {
            let window_note = match ctx.timing.cube_mode {
                roi::CubeMode::StationaryFullInterval => {
                    format!("full interval · stride {}", ctx.stride)
                }
                roi::CubeMode::SlidingWindow { half_window_ns } => {
                    format!(
                        "±{} ms sliding · stride {}",
                        half_window_ns / 1_000_000,
                        ctx.stride
                    )
                }
            };
            let region_note = if ctx.automatic {
                format!(
                    "{}×{} px (default center)",
                    ctx.primary.width_px(),
                    ctx.primary.height_px()
                )
            } else {
                format!("{}×{} px", ctx.primary.width_px(), ctx.primary.height_px())
            };
            let roi_cube: ContainerLike = Spatial3DView::new(format!(
                "Moving speckle ribbons (x, y, t) · {region_note} · {window_note}",
            ))
            .with_origin("roi/primary/cube")
            .with_contents(["roi/primary/cube/**"])
            .into();
            roi_cube_paths.push(blueprint_path(&roi_cube));
            compare_top.push(roi_cube);
        }
        let collapse_view: ContainerLike =
            Spatial2DView::new("Inter-slice correlation collapse · r(Δt) across 1–33 ms")
                .with_origin("kinematics/frames_vs_events/collapse")
                .with_contents(["kinematics/frames_vs_events/collapse/**"])
                .into();
        kinematics_collapse_path = Some(blueprint_path(&collapse_view));
        let why_not_frames_tab = Vertical::new([
            Horizontal::new(compare_top)
                .with_name("Frame cameras vs event-native moving speckles")
                .into(),
            Horizontal::new([
                collapse_view,
                TextLogView::new("Why frames fail · correlation, continuity & bandwidth")
                    .with_origin("kinematics/frames_vs_events/summary")
                    .into(),
            ])
            .with_column_shares([1.2, 1.0])
            .with_name("Quantitative frame collapse and bandwidth proof")
            .into(),
        ])
        .with_row_shares([1.25, 1.0])
        .with_name("Why Not Frames?");
        tabs.push(why_not_frames_tab.into());

        let nyq = kctx.nyquist_hz;
        let motion_tab = Vertical::new([
            Horizontal::new([
                Spatial2DView::new(format!(
                    "Unsigned rate spectrogram · 0–{nyq:.0} Hz (2f₀ speed peaks)"
                ))
                .with_origin("kinematics/spectrum/unsigned")
                .with_contents(["kinematics/spectrum/unsigned/**"])
                .into(),
                Spatial2DView::new(format!(
                    "Signed velocity spectrogram · 0–{nyq:.0} Hz (true f₀)"
                ))
                .with_origin("kinematics/spectrum/signed")
                .with_contents(["kinematics/spectrum/signed/**"])
                .into(),
            ])
            .with_name("Vibration spectrograms (unsigned vs signed flow)")
            .into(),
            Horizontal::new([
                TimeSeriesView::new("Instantaneous frequency · signed f₀ vs unsigned 2f₀ (Hz)")
                    .with_origin("kinematics/motion/frequency")
                    .with_contents(["kinematics/motion/frequency/**"])
                    .into(),
                TimeSeriesView::new("Optical kinematic amplitude · integrated displacement (px)")
                    .with_origin("kinematics/motion/amplitude")
                    .with_contents(["kinematics/motion/amplitude/**"])
                    .into(),
            ])
            .with_name("Vibration frequency and optical amplitude")
            .into(),
            Horizontal::new([
                Vertical::new([
                    TimeSeriesView::new(
                        "Spatial motion mode · coherence R, boiling, vibration share",
                    )
                    .with_origin("kinematics/motion/modes")
                    .with_contents(["kinematics/motion/modes/**"])
                    .into(),
                    TimeSeriesView::new("Field operators · divergence & curl (1/ms)")
                        .with_origin("kinematics/motion/field_ops")
                        .with_contents(["kinematics/motion/field_ops/**"])
                        .into(),
                ])
                .with_name("Spatial motion mode decomposition")
                .into(),
                TextLogView::new("Motion, vibration & spatial summary")
                    .with_origin("kinematics/motion/summary")
                    .into(),
            ])
            .with_column_shares([1.3, 1.0])
            .with_name("Motion modes and evidence boundary")
            .into(),
        ])
        .with_row_shares([1.15, 0.9, 1.0])
        .with_name("Motion & Vibrations");
        tabs.push(motion_tab.into());
    }
    if let Some(ctx) = roi_context {
        limit_views.insert(
            0,
            TextLogView::new("Single-impulse ROI summary, kymograph and raster tracks")
                .with_origin("roi")
                .with_contents([
                    "roi/status",
                    "roi/primary/kymograph/status",
                    "roi/primary/raster/status",
                ])
                .into(),
        );
        if let Some(compare) = ctx.compare {
            let primary_cmp_cube: ContainerLike = Spatial3DView::new(format!(
                "Primary ROI · {}×{} @ ({},{})",
                ctx.primary.width_px(),
                ctx.primary.height_px(),
                ctx.primary.x_min,
                ctx.primary.y_min
            ))
            .with_origin("roi/primary/cube")
            .with_contents(["roi/primary/cube/**"])
            .into();
            roi_cube_paths.push(blueprint_path(&primary_cmp_cube));
            let compare_cmp_cube: ContainerLike = Spatial3DView::new(format!(
                "Compare ROI · {}×{} @ ({},{})",
                compare.width_px(),
                compare.height_px(),
                compare.x_min,
                compare.y_min
            ))
            .with_origin("roi/compare/cube")
            .with_contents(["roi/compare/cube/**"])
            .into();
            roi_cube_paths.push(blueprint_path(&compare_cmp_cube));
            let compare_tab = Vertical::new([
                Horizontal::new([primary_cmp_cube, compare_cmp_cube])
                    .with_name("Primary vs Compare 3D impulse cubes")
                    .into(),
                Horizontal::new([
                    Spatial2DView::new("Primary X–time kymograph")
                        .with_origin("roi/primary/kymograph/x_time")
                        .with_contents(["roi/primary/kymograph/x_time/**"])
                        .into(),
                    Spatial2DView::new("Compare X–time kymograph")
                        .with_origin("roi/compare/kymograph/x_time")
                        .with_contents(["roi/compare/kymograph/x_time/**"])
                        .into(),
                ])
                .with_name("Primary vs Compare kymographs")
                .into(),
                Horizontal::new([
                    TimeSeriesView::new("Primary vs Compare total rate · events/s")
                        .with_origin("roi")
                        .with_contents(["roi/primary/rates/total", "roi/compare/rates/total"])
                        .into(),
                    TextLogView::new("ROI comparison summary")
                        .with_origin("roi/status")
                        .into(),
                ])
                .with_name("Rate comparison and summary")
                .into(),
            ])
            .with_name("ROI vs Compare");
            tabs.push(compare_tab.into());
        }
    }
    let limits: ContainerLike = Vertical::new(limit_views).with_name("Limits").into();
    let details = TextLogView::new("Recording details")
        .with_origin("recording")
        .with_contents(["recording/**"]);
    tabs.extend([
        overview.into(),
        raw.into(),
        polarity.into(),
        timing.into(),
        contact.into(),
        frames.into(),
        surface.into(),
        voxel.into(),
        maps.into(),
        triggers.into(),
        limits,
        details.into(),
    ]);
    let mut blueprint = Blueprint::new(Tabs::new(tabs))
        .with_auto_layout(false)
        .with_auto_views(false);
    if has_sensor_timeline {
        blueprint = blueprint.with_time_panel(TimePanel::new().with_timeline(SENSOR_TIMELINE));
    }
    let (collector, storage) = RecordingStreamBuilder::new(application_id.clone())
        .memory()
        .map_err(|error| format!("Cannot initialise observation blueprint: {error}"))?;
    blueprint
        .send(&collector, Default::default())
        .map_err(|error| format!("Cannot encode observation blueprint: {error}"))?;
    let messages = storage.take();
    let activation = messages
        .iter()
        .find_map(|message| match message {
            LogMsg::BlueprintActivationCommand(command) => Some(command.clone()),
            _ => None,
        })
        .ok_or_else(|| "Observation blueprint has no activation command.".to_owned())?;
    for message in messages.into_iter().filter(|message| {
        message.store_id() == &activation.blueprint_id
            && !matches!(message, LogMsg::BlueprintActivationCommand(_))
    }) {
        rec.record_msg(message);
    }
    let (properties, storage) = RecordingStreamBuilder::new(application_id)
        .blueprint()
        .memory()
        .map_err(|error| format!("Cannot initialise temporal view properties: {error}"))?;
    if has_sensor_timeline {
        let plane_range =
            VisibleTimeRanges::new([VisibleTimeRange(rerun::datatypes::VisibleTimeRange {
                timeline: SENSOR_TIMELINE.into(),
                range: TimeRange {
                    start: TimeRangeBoundary::CursorRelative(TimeInt(-RAW_PLANE_TRAIL_NS)),
                    end: TimeRangeBoundary::CursorRelative(TimeInt(0)),
                },
            })]);
        properties
            .log_static(format!("{plane_path}/VisibleTimeRanges"), &plane_range)
            .map_err(|error| format!("Cannot set 2D temporal range: {error}"))?;
        let space_time_range =
            VisibleTimeRanges::new([VisibleTimeRange(rerun::datatypes::VisibleTimeRange {
                timeline: SENSOR_TIMELINE.into(),
                range: TimeRange {
                    start: TimeRangeBoundary::CursorRelative(TimeInt(-SPACE_TIME_HALF_WINDOW_NS)),
                    end: TimeRangeBoundary::CursorRelative(TimeInt(SPACE_TIME_HALF_WINDOW_NS)),
                },
            })]);
        for path in [&overview_space_time_path, &space_time_path] {
            properties
                .log_static(format!("{path}/VisibleTimeRanges"), &space_time_range)
                .map_err(|error| format!("Cannot set 3D space-time temporal range: {error}"))?;
        }
        if let Some(ctx) = roi_context {
            let roi_cube_range =
                VisibleTimeRanges::new([VisibleTimeRange(rerun::datatypes::VisibleTimeRange {
                    timeline: SENSOR_TIMELINE.into(),
                    range: match ctx.timing.cube_mode {
                        roi::CubeMode::StationaryFullInterval => TimeRange {
                            start: TimeRangeBoundary::Infinite,
                            end: TimeRangeBoundary::Infinite,
                        },
                        roi::CubeMode::SlidingWindow { half_window_ns } => TimeRange {
                            start: TimeRangeBoundary::CursorRelative(TimeInt(-half_window_ns)),
                            end: TimeRangeBoundary::CursorRelative(TimeInt(half_window_ns)),
                        },
                    },
                })]);
            for path in &roi_cube_paths {
                properties
                    .log_static(format!("{path}/VisibleTimeRanges"), &roi_cube_range)
                    .map_err(|error| format!("Cannot set ROI 3D cube temporal range: {error}"))?;
            }
        }
    }
    if let Some(geometry) = geometry
        && geometry.width > 0
        && geometry.height > 0
    {
        let bounds = VisualBounds2D::new(Range2D {
            x_range: Range1D([-0.5, f64::from(geometry.width) - 0.5]),
            y_range: Range1D([-0.5, f64::from(geometry.height) - 0.5]),
        });
        properties
            .log_static(format!("{plane_path}/VisualBounds2D"), &bounds)
            .map_err(|error| format!("Cannot set 2D sensor visual bounds: {error}"))?;
    }
    if let Some(kctx) = kinematics_context {
        let surface_bounds = VisualBounds2D::new(Range2D {
            x_range: Range1D([-0.5, f64::from(kctx.surface_width) - 0.5]),
            y_range: Range1D([-0.5, f64::from(kctx.surface_height) - 0.5]),
        });
        for path in &kinematics_surface_paths {
            properties
                .log_static(format!("{path}/VisualBounds2D"), &surface_bounds)
                .map_err(|error| format!("Cannot set kinematics surface visual bounds: {error}"))?;
        }
        let patch_bounds = VisualBounds2D::new(Range2D {
            x_range: Range1D([-0.5, f64::from(kctx.patch_roi.width_px()) - 0.5]),
            y_range: Range1D([-0.5, f64::from(kctx.patch_roi.height_px()) - 0.5]),
        });
        for path in &kinematics_patch_paths {
            properties
                .log_static(format!("{path}/VisualBounds2D"), &patch_bounds)
                .map_err(|error| format!("Cannot set kinematics patch visual bounds: {error}"))?;
        }
        if let Some(collapse_path) = &kinematics_collapse_path {
            let collapse_bounds = VisualBounds2D::new(Range2D {
                x_range: Range1D([-6.0, 68.0]),
                y_range: Range1D([-42.0, 42.0]),
            });
            properties
                .log_static(format!("{collapse_path}/VisualBounds2D"), &collapse_bounds)
                .map_err(|error| format!("Cannot set frame collapse visual bounds: {error}"))?;
        }
    }
    let spatial_info = SpatialInformation::update_fields().with_show_axes(true);
    for path in [
        &overview_space_time_path,
        &space_time_path,
        &voxel_map_path,
        &trigger_windows_path,
    ]
    .into_iter()
    .chain(roi_cube_paths.iter())
    {
        properties
            .log_static(format!("{path}/SpatialInformation"), &spatial_info)
            .map_err(|error| format!("Cannot set 3D spatial axes visibility: {error}"))?;
    }
    for mut message in storage.take() {
        if let LogMsg::ArrowMsg(store, _) = &mut message {
            *store = activation.blueprint_id.clone();
            rec.record_msg(message);
        }
    }
    rec.record_msg(LogMsg::BlueprintActivationCommand(activation));
    Ok(())
}

pub fn stream_source(
    input: &Path,
    rec: RecordingStream,
    coverage: DisplayCoverage,
) -> Result<SourceSummary, String> {
    stream_source_while(input, rec, coverage, || true)
}

struct ObservationVisitor<'a, F> {
    input: &'a Path,
    writer: &'a mut ObservationWriter,
    viewer_alive: F,
    remaining_before_owner_check: usize,
}

impl<F: FnMut() -> bool> ScanVisitor for ObservationVisitor<'_, F> {
    fn record(&mut self, record: SensorRecord, context: ScanContext) -> Result<(), String> {
        if self.remaining_before_owner_check == 0 {
            self.checkpoint()?;
            self.remaining_before_owner_check = BATCH_ROWS;
        }
        self.remaining_before_owner_check -= 1;
        self.writer.receive(record, context)
    }

    fn interval(&self) -> Option<SensorInterval> {
        Some(SensorInterval {
            start_us: self.writer.coverage.start_us,
            end_us_exclusive: self.writer.coverage.end_us_exclusive,
        })
    }

    fn skipped(&mut self, summary: &BatchSummary) -> Result<(), String> {
        self.checkpoint()?;
        self.writer.skip(summary);
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<(), String> {
        super::check_interrupted()?;
        super::verify_recording_completion_markers(self.input)?;
        if !(self.viewer_alive)() {
            return Err("The owning Rerun Viewer closed; source decoding stopped.".into());
        }
        Ok(())
    }
}

fn stream_source_while(
    input: &Path,
    rec: RecordingStream,
    coverage: DisplayCoverage,
    viewer_alive: impl FnMut() -> bool,
) -> Result<SourceSummary, String> {
    let coverage = coverage.validate()?;
    super::verify_recording_completion_markers(input)?;
    let mut file =
        File::open(input).map_err(|error| format!("Cannot open original MCAP: {error}"))?;
    let identity = file_identity(
        &file
            .metadata()
            .map_err(|error| format!("Cannot inspect original MCAP: {error}"))?,
    );
    verify_input_unchanged(input, &file, &identity)?;
    let stats = source_statistics(input);
    let visual_duration_us = coverage_duration_us(coverage)
        .or_else(|| stats.as_ref().and_then(|value| value.duration_us))
        .unwrap_or(0);
    let events_total_estimate = stats.as_ref().map(|statistics| {
        statistics
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("events_total"))
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(statistics.event_upper_bound)
    });
    display::DescriptiveViews::configure(&rec)?;
    rec.log_static("events/raw", &ViewCoordinates::RDF())
        .map_err(|error| format!("Cannot set 3D space-time origin coordinates: {error}"))?;
    rec.log_static("events/raw/xy_time", &ViewCoordinates::RDF())
        .map_err(|error| format!("Cannot set 3D space-time view coordinates: {error}"))?;
    rec.log_static("recording/source", &TextLog::new(format!(
        "Original MCAP: {}\nViewer-owned incremental importer. No Capture preview stream or intermediate recording. Display interval [{}, {}), event stride {} per polarity. Stride 1 is exact selected coverage; larger strides sample uniformly across the whole interval, never an initial prefix. The default whole-recording stride increases above 256 when the validated event total would exceed the display capacity. Displayed rows are capped at {MAX_DISPLAYED_EVENTS_PER_POLARITY} events per polarity and {MAX_DISPLAYED_TRIGGER_EDGES} trigger edges; exceeding capacity fails visibly and requires a narrower interval or larger stride. ON is orange, OFF is cyan. Both views share absolute sensor_time in seconds and exact sensor_time_us. Raw 2D event plane trails the cursor over the last 50 ms within the sensor frame; the 3D space-time view uses RDF coordinates (+x right, +y down in sensor pixels, +z forward in milliseconds relative to the recording's first sensor timestamp) and defaults to a ±250 ms (500 ms total) cursor-centered slab with 100 ms sensor-frame rings and trigger planes. The activity map is log-scaled grayscale for display; exact per-window counts remain in events/inspection/counts. Inspection images use a bounded frame cadence so long recordings keep a bounded number of image chunks. The Viewer has a 512 MB display-memory limit and may evict older displayed data; the original source remains unchanged. Trigger records are never inferred or joined with events. Integrity is provisional until EOF. Acquisition completion is unknown until completion.pcapmsg is validated; a missing attachment remains legacy_unknown. Physical loading and calibration remain unknown unless present in the original record.", input.display(), coverage.start_us, coverage.end_us_exclusive, coverage.stride)))
        .map_err(|error| format!("Cannot log source provenance: {error}"))?;
    rec.log_static(
        "events/visuals/xy_time_status",
        &TextLog::new(
            "XY-time interpretation: RDF coordinates with +x right and +y down in sensor pixels (matching 2D sensor views) and +z forward in milliseconds relative to the recording's first sensor timestamp. ON is orange, OFF is cyan. Default view shows a cursor-centered ±250 ms (500 ms) sliding slab with 100 ms gray sensor-frame rings and yellow trigger planes at recorded trigger timestamps; widen VisibleTimeRanges in the Blueprint panel to view more of the interval. Trigger-aligned windows are a separate bounded montage under events/trigger_windows. This view is a derived display sample, not the primary event record.",
        ),
    )
    .map_err(|error| format!("Cannot describe raw XY-time view: {error}"))?;
    let roi_session = roi::RoiSession::new(
        coverage.roi,
        coverage.compare_roi,
        coverage.stride,
        coverage.start_us,
        coverage.end_us_exclusive,
        coverage.anchor_us,
        visual_duration_us,
        events_total_estimate,
    );
    let kinematics =
        kinematics::KinematicsSession::new(coverage.roi, visual_duration_us, events_total_estimate);
    let mut writer = ObservationWriter {
        rec,
        coverage,
        events: Vec::with_capacity(BATCH_ROWS),
        first_buffered_event_us: None,
        last_space_time_frame_us: None,
        last_space_time_transform_us: None,
        triggers: Vec::with_capacity(BATCH_ROWS),
        seen: 0,
        polarity_seen: [0; 2],
        polarity_displayed: [0; 2],
        polarity_buffered: [0; 2],
        displayed: 0,
        trigger_count: 0,
        triggers_displayed: 0,
        origin_us: None,
        last_us: None,
        geometry: None,
        blueprint: BlueprintState::Pending,
        sensor_timeline_logged: false,
        first_flushed: false,
        visual_duration_us,
        visuals: None,
        visuals_attempted: false,
        descriptive: display::DescriptiveViews::new(
            coverage,
            image_interval_us(visual_duration_us),
        ),
        roi_session,
        kinematics,
    };
    let mut cache = BatchCache::open(identity.clone());
    let result = scan_mcap_visiting(
        &mut file,
        &mut ObservationVisitor {
            input,
            writer: &mut writer,
            viewer_alive,
            remaining_before_owner_check: 0,
        },
        "observe",
        Some(&mut cache),
    );
    writer.flush_events()?;
    writer.flush_triggers()?;
    let display_rec = writer.rec.clone();
    if writer.kinematics.finish(&display_rec)? {
        writer.sensor_timeline_logged = true;
    }
    if writer.roi_session.finish(&display_rec)? {
        writer.sensor_timeline_logged = true;
    }
    writer.descriptive.finish(&display_rec)?;
    if let Some(visuals) = writer.visuals.as_mut() {
        visuals.finish(&display_rec, writer.last_us, None)?;
    } else {
        display_rec
            .log_static(
                "events/visuals/status",
                &TextLog::new(
                    "UNAVAILABLE: sensor geometry was not available, so bounded neuromorphic images, surfaces, voxel views, maps and trigger windows were not produced. Raw coordinates, point views, counts and rates remain inspectable.",
                ),
            )
            .map_err(|error| format!("Cannot report unavailable visualization geometry: {error}"))?;
    }
    if result.is_ok() {
        match native_replay::read_piezo_samples(input) {
            Ok(samples) if !samples.is_empty() => {
                log_piezo_offline(&display_rec, &samples)?;
            }
            Ok(_) => {
                display_rec
                    .log_static(
                        "piezo/status",
                        &TextLog::new(
                            "No piezo samples recorded in this MCAP (/piezo/samples channel absent or empty).",
                        ),
                    )
                    .map_err(|error| format!("Cannot log piezo absence: {error}"))?;
            }
            Err(error) => {
                display_rec
                    .log_static(
                        "piezo/status",
                        &TextLog::new(format!("Piezo scan unavailable: {error}")),
                    )
                    .map_err(|error| format!("Cannot log piezo scan failure: {error}"))?;
            }
        }
    }
    if writer.sensor_timeline_logged && !writer.blueprint.is_sent() {
        writer
            .rec
            .flush_with_timeout(Duration::from_secs(5))
            .map_err(|error| format!("Cannot flush sensor timeline observations: {error}"))?;
    }
    writer.ensure_blueprint_sent(writer.sensor_timeline_logged)?;
    let confirmation = result.and_then(|scan| {
        verify_input_unchanged(input, &file, &identity)?;
        Ok(scan)
    });
    writer.rec.log_static("recording/inspection_reader", &TextLog::new(format!(
        "Full sequential MCAP traversal with bounded process-local validated batch summaries. {} out-of-interval batches reused provisionally after identity, position, kind, size and geometry checks; {} batches decoded. Reuse requires the complete source SHA-256 to match at EOF before integrity is confirmed. Every traversal checks available CRCs, schemas, provenance and completion. Cache holds at most 16384 batch summaries from one source and is discarded on failure. New importer processes begin uncached; no source index or sidecar is written.",
        cache.reused_batches, cache.decoded_batches
    ))).map_err(|error| format!("Cannot log inspection reader coverage: {error}"))?;
    let status = match &confirmation {
        Ok(scan) => {
            let geometry = scan.context.geometry.map_or_else(
                || "unknown".to_owned(),
                |geometry| format!("{}×{}", geometry.width, geometry.height),
            );
            format!(
                "Complete source scan. {} original events; {} displayed. {} recorded trigger edges; {} displayed. Trigger channel declared: {}. Geometry: {geometry}. Source SHA-256: {}. Original MCAP unchanged. Available CRCs checked; absent CRCs are not verification. {}",
                scan.stats.events.count,
                writer.displayed,
                scan.stats.triggers.count,
                writer.triggers_displayed,
                scan.context.trigger_channel_declared,
                super::hex_digest(&scan.source_sha256),
                scan.stats.recording_completion.description()
            )
        }
        Err(error) => format!(
            "INCOMPLETE: {error}. Source MCAP unchanged; partial observations are provisional."
        ),
    };
    writer
        .rec
        .log_static("recording/integrity", &TextLog::new(status))
        .map_err(|error| format!("Cannot log integrity state: {error}"))?;
    writer
        .rec
        .flush_with_timeout(Duration::from_secs(5))
        .map_err(|error| format!("Cannot flush observation completion: {error}"))?;
    if confirmation.is_ok() {
        cache.commit();
    }
    confirmation.map(|scan| SourceSummary {
        recording_completion_status: scan.stats.recording_completion.status(),
        events_seen: scan.stats.events.count,
        events_displayed: writer.displayed,
        triggers_seen: scan.stats.triggers.count,
        triggers_displayed: writer.triggers_displayed,
    })
}

fn piezo_onset_device_us(samples: &[PiezoSample]) -> Vec<u64> {
    if samples.len() < 3 {
        return Vec::new();
    }
    let values: Vec<f64> = samples
        .iter()
        .map(|sample| f64::from(sample.raw) / 65_535.0 * 3_300.0)
        .collect();
    let median = |input: &[f64]| -> f64 {
        let mut sorted = input.to_vec();
        sorted.sort_by(|left, right| left.total_cmp(right));
        let middle = sorted.len() / 2;
        if sorted.len().is_multiple_of(2) {
            (sorted[middle - 1] + sorted[middle]) / 2.0
        } else {
            sorted[middle]
        }
    };
    let center = median(&values);
    let deviations: Vec<f64> = values.iter().map(|value| (value - center).abs()).collect();
    let threshold = 6.0 * 1.4826 * median(&deviations);
    if threshold <= 0.0 {
        return Vec::new();
    }
    let rearm_threshold = 2.0 * 1.4826 * median(&deviations);
    let first_us = samples.first().map_or(0, |sample| sample.device_us);
    let mut onsets = Vec::new();
    let mut run_start: Option<usize> = None;
    let mut armed = true;
    for (index, sample) in samples.iter().enumerate() {
        if sample.device_us.saturating_sub(first_us) < 200_000 {
            run_start = None;
            continue;
        }
        let deviation = (values[index] - center).abs();
        if deviation > threshold {
            if armed {
                if run_start.is_none() {
                    run_start = Some(index);
                }
                if index - run_start.unwrap() + 1 >= 3 {
                    onsets.push(samples[run_start.unwrap()].device_us);
                    run_start = None;
                    armed = false;
                }
            }
        } else if deviation < rearm_threshold {
            armed = true;
            run_start = None;
        } else {
            run_start = None;
        }
    }
    onsets
}

fn log_piezo_offline(rec: &RecordingStream, samples: &[PiezoSample]) -> Result<(), String> {
    for sample in samples {
        let sequence = i64::try_from(sample.device_us).map_err(|error| {
            format!("piezo device time exceeds the pinned Rerun sequence range: {error}")
        })?;
        rec.set_time_sequence("piezo_device_time_us", sequence);
        rec.set_time("piezo_device_time", Duration::from_micros(sample.device_us));
        let pin_mv = f32::from(sample.raw) / 65_535.0 * 3_300.0;
        rec.log("piezo/voltage_mv", &Scalars::new([pin_mv]))
            .map_err(|error| format!("Cannot log piezo voltage: {error}"))?;
    }
    let onsets = piezo_onset_device_us(samples);
    let onset_text = if onsets.is_empty() {
        "No onset candidates (6 robust sigma, 3 consecutive samples, first 200 ms excluded)."
            .to_owned()
    } else {
        let shown: Vec<String> = onsets.iter().take(100).map(u64::to_string).collect();
        format!(
            "{} onset candidate(s) at piezo device_us: {}",
            onsets.len(),
            shown.join(", ")
        )
    };
    rec.log_static("piezo/onsets", &TextLog::new(onset_text))
        .map_err(|error| format!("Cannot log piezo onsets: {error}"))?;
    rec.log_static(
        "piezo/status",
        &TextLog::new(format!(
            "{} piezo samples; device_us {}..{}; host_mono_ns {}..{}; timeline piezo_device_time_us is the piezo device clock and is not aligned to sensor_time. Pin voltage assumes a 3300 mV ADC reference with no divider applied. MCAP /piezo/samples remains authoritative.",
            samples.len(),
            samples.first().map_or(0, |sample| sample.device_us),
            samples.last().map_or(0, |sample| sample.device_us),
            samples.first().map_or(0, |sample| sample.host_mono_ns),
            samples.last().map_or(0, |sample| sample.host_mono_ns),
        )),
    )
    .map_err(|error| format!("Cannot log piezo status: {error}"))?;
    Ok(())
}

fn inherited_coverage(input: &Path) -> Result<DisplayCoverage, String> {
    if std::env::var("PROPHESEE_RERUN_SOURCE").ok().as_deref()
        != Some(source_application_id(input)?.as_str())
    {
        return Ok(DisplayCoverage::default());
    }
    let mut coverage = DisplayCoverage::default();
    for (key, value) in [
        ("PROPHESEE_RERUN_START_US", &mut coverage.start_us),
        ("PROPHESEE_RERUN_STRIDE", &mut coverage.stride),
    ] {
        if let Ok(raw) = std::env::var(key) {
            *value = raw
                .parse()
                .map_err(|error| format!("Invalid {key}: {error}"))?;
        }
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_END_US") {
        coverage.end_us_exclusive = raw
            .parse()
            .map_err(|error| format!("Invalid display endpoint: {error}"))?;
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_ROI")
        && !raw.is_empty()
    {
        coverage.roi = Some(SpatialRoi::parse(&raw)?);
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_COMPARE_ROI")
        && !raw.is_empty()
    {
        coverage.compare_roi = Some(SpatialRoi::parse(&raw)?);
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_ANCHOR_US")
        && !raw.is_empty()
    {
        coverage.anchor_us = Some(
            raw.parse()
                .map_err(|error| format!("Invalid PROPHESEE_RERUN_ANCHOR_US: {error}"))?,
        );
    }
    coverage.validate()
}

pub fn run_importer(arguments: impl IntoIterator<Item = OsString>) -> ExitCode {
    let viewer_pid = importer_parent_pid();
    let mut args = arguments.into_iter();
    let Some(input) = args.next().map(PathBuf::from) else {
        return ExitCode::from(66);
    };
    if input
        .extension()
        .is_none_or(|extension| extension != "mcap" && extension != "prophesee")
    {
        return ExitCode::from(66);
    }
    let input = match input.canonicalize() {
        Ok(input) => input,
        Err(error) => {
            eprintln!("prophesee-importer: Cannot resolve original source: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut recording_id = None;
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--recording-id") => {
                recording_id = args.next().and_then(|value| value.into_string().ok())
            }
            Some(
                "--application-id"
                | "--opened-application-id"
                | "--opened-recording-id"
                | "--entity-path-prefix"
                | "--time_sequence"
                | "--time_duration_nanos"
                | "--time_timestamp_nanos"
                | "--sequence"
                | "--time",
            ) => {
                let _ = args.next();
            }
            Some("--static" | "--timeless") => {}
            _ => {
                eprintln!("Unsupported importer option: {}", option.to_string_lossy());
                return ExitCode::FAILURE;
            }
        }
    }
    let result = (|| {
        let mut header = [0_u8; 8];
        File::open(&input)
            .and_then(|mut file| file.read_exact(&mut header))
            .map_err(|error| format!("Cannot read MCAP header: {error}"))?;
        if header != *b"\x89MCAP0\r\n" {
            return Err("Input does not have MCAP magic.".into());
        }
        let application_id = rerun::ApplicationId::try_new(source_application_id(&input)?)
            .map_err(|error| format!("Cannot identify imported recording: {error}"))?;
        let mut builder =
            RecordingStreamBuilder::new(application_id).batcher_config(ChunkBatcherConfig {
                max_bytes_in_flight: PIPELINE_BYTES,
                ..ChunkBatcherConfig::LOW_LATENCY
            });
        if let Some(recording_id) = recording_id {
            builder = builder.recording_id(recording_id);
        }
        let rec = builder
            .stdout()
            .map_err(|error| format!("Cannot open viewer-owned importer output: {error}"))?;
        stream_source_while(&input, rec, inherited_coverage(&input)?, || {
            viewer_pid > 1 && importer_parent_pid() == viewer_pid
        })
        .map(|_| ())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("prophesee-importer: {error}");
            ExitCode::FAILURE
        }
    }
}

fn importer_parent_pid() -> libc::pid_t {
    unsafe { libc::getppid() }
}

pub fn open_viewer(
    input: &Path,
    application: &Path,
    importer: &Path,
    coverage: DisplayCoverage,
    headless: bool,
) -> Result<u16, String> {
    let coverage = coverage.validate()?;
    let source_id = source_application_id(input)?;
    let expects_timeline = expects_sensor_timeline(input);
    let executable = application.join("Contents/MacOS/Rerun");
    if !executable.is_file() {
        return Err(format!(
            "Packaged Rerun viewer executable is missing at {}",
            executable.display()
        ));
    }
    if !importer.is_file() {
        return Err(format!(
            "Packaged native Rerun importer is missing at {}",
            importer.display()
        ));
    }
    let address = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("Cannot reserve a local playback endpoint: {error}"))?;
    let port = address
        .local_addr()
        .map_err(|error| format!("Cannot identify local playback endpoint: {error}"))?
        .port();
    drop(address);
    let parent = importer
        .parent()
        .ok_or_else(|| "Importer has no executable directory.".to_owned())?;
    let paths = std::iter::once(parent.to_path_buf()).chain(
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>()),
    );
    let path = std::env::join_paths(paths)
        .map_err(|error| format!("Cannot register the packaged importer: {error}"))?;
    let reference = SourceReference::new(input)?;
    let mut command = Command::new(executable);
    command
        .arg(&reference.0)
        .args([
            "--port",
            &port.to_string(),
            "--memory-limit",
            "512MB",
            "--hide-welcome-screen",
            "--bind",
            "127.0.0.1",
        ])
        .env("PATH", path)
        .env("PROPHESEE_RERUN_SOURCE", &source_id)
        .env("PROPHESEE_RERUN_START_US", coverage.start_us.to_string())
        .env(
            "PROPHESEE_RERUN_END_US",
            coverage.end_us_exclusive.to_string(),
        )
        .env("PROPHESEE_RERUN_STRIDE", coverage.stride.to_string())
        .env_remove("PROPHESEE_RERUN_ROI")
        .env_remove("PROPHESEE_RERUN_COMPARE_ROI")
        .env_remove("PROPHESEE_RERUN_ANCHOR_US")
        .env_remove("PROPHESEE_EVENTS_PROGRESS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(roi) = coverage.roi {
        command.env("PROPHESEE_RERUN_ROI", roi.format_compact());
    }
    if let Some(compare_roi) = coverage.compare_roi {
        command.env("PROPHESEE_RERUN_COMPARE_ROI", compare_roi.format_compact());
    }
    if let Some(anchor_us) = coverage.anchor_us {
        command.env("PROPHESEE_RERUN_ANCHOR_US", anchor_us.to_string());
    }
    if headless {
        command.arg("--headless");
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("Cannot open independent Rerun viewer: {error}"))?;
    let endpoint = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut connection = None;
    let mut source_seen = false;
    let ready = loop {
        if let Err(error) = super::check_interrupted() {
            break Err(error);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                break Err(format!(
                    "Rerun exited before opening the original source: {status}"
                ));
            }
            Ok(None) => {}
            Err(error) => break Err(format!("Cannot inspect Rerun startup: {error}")),
        }
        if connection.is_none() {
            connection = ViewerConnection::connect(&endpoint).ok();
        }
        if let Some(viewer) = connection.as_mut() {
            match viewer.state() {
                Ok(state) => {
                    if let Some(recording) =
                        super::viewer_control::source_recording(&state, &source_id)
                    {
                        source_seen = true;
                        if !expects_timeline
                            || super::viewer_control::sensor_timeline_range(recording).is_some()
                        {
                            break Ok(());
                        }
                    }
                }
                Err(_) => connection = None,
            }
        }
        if Instant::now() >= deadline {
            break Err(if source_seen {
                "Rerun opened the source but did not acknowledge any sensor-time event or trigger rows within its startup deadline. The recording is not reported as loaded.".to_owned()
            } else {
                "Rerun did not acknowledge the original source within its startup deadline. No event-view or playback-link success is claimed.".to_owned()
            });
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if let Err(error) = ready {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    if let Some(mut viewer) = connection
        && let Err(error) = viewer.seek_source_start_when_ready(input, coverage.start_us)
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
            "Rerun opened the source but did not move to its first sensor frame: {error}. The original MCAP was not changed; reopen it in Rerun or choose the recording again."
        ));
    }
    Ok(port)
}

pub fn run_to_rrd(
    input: &Path,
    output: &Path,
    coverage: DisplayCoverage,
) -> Result<SourceSummary, String> {
    let coverage = coverage.validate()?;
    let mut reservation =
        super::rrd_output::RrdOutput::create(output, super::analysis::MAX_RRD_BYTES)
            .map_err(|error| error.to_string())?;
    let rec = RecordingStreamBuilder::new("prophesee_observation")
        .batcher_config(ChunkBatcherConfig {
            flush_num_bytes: 1024 * 1024,
            max_bytes_in_flight: PIPELINE_BYTES,
            ..ChunkBatcherConfig::DEFAULT
        })
        .save(reservation.path())
        .map_err(|error| format!("Cannot create observation RRD: {error}"))?;
    let summary = stream_source(input, rec, coverage)?;
    reservation.commit().map_err(|error| error.to_string())?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcap::{WriteOptions, Writer as McapWriter, records::Metadata};
    use native_recording::NativeRecorder;
    use native_stream_types::{NativeBatch, NativeDeviceInfo};
    use rerun::external::re_log_types::EntityPath;
    use std::{
        fs,
        io::BufReader,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        time::{Instant, SystemTime, UNIX_EPOCH},
    };

    static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root =
                PathBuf::from(std::env::var_os("TMPDIR").expect("session scratch directory"));
            let path = root.join(format!(
                "prophesee-importer-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn statistics_fixture(path: &Path, events_total: &str) {
        let mut writer =
            McapWriter::with_options(fs::File::create(path).unwrap(), WriteOptions::new()).unwrap();
        writer
            .write_metadata(&Metadata {
                name: "run_stats".into(),
                metadata: BTreeMap::from([("events_total".into(), events_total.into())]),
            })
            .unwrap();
        writer.finish().unwrap();
    }

    fn fixture(path: &Path, count: u64, triggers: bool) {
        fixture_with_spacing(path, count, triggers, 1);
    }

    fn fixture_with_spacing(path: &Path, count: u64, triggers: bool, spacing_us: u64) {
        let mut recorder = NativeRecorder::start(
            path,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "importer-tests".into(),
                width: 4,
                height: 3,
            },
            None,
        )
        .unwrap();
        let mut start = 0;
        while start < count {
            let end = (start + 100_000).min(count);
            let events = (start..end)
                .map(|index| NativeEvent {
                    t_us: 1_000_000 + index * spacing_us,
                    x: (index % 4) as u16,
                    y: (index % 3) as u16,
                    on: index % 2 == 0,
                })
                .collect();
            let edges = if triggers && start == 0 {
                vec![NativeTrigger {
                    t_us: 1_000_000 + spacing_us,
                    id: 7,
                    rising: true,
                }]
            } else if triggers && end == count {
                vec![NativeTrigger {
                    t_us: 1_000_000 + (end - 1) * spacing_us,
                    id: 7,
                    rising: false,
                }]
            } else {
                vec![]
            };
            recorder
                .submit(Arc::new(NativeBatch {
                    events,
                    triggers: edges,
                    sensor_clock_us: 1_000_000 + end * spacing_us,
                    received_at: Instant::now(),
                    health: None,
                }))
                .unwrap();
            start = end;
        }
        let receipt = recorder.finish().unwrap();
        assert_eq!(receipt.events_written, count);
    }

    fn decode_messages(path: &Path) -> Vec<LogMsg> {
        rerun::external::re_log_encoding::Decoder::<LogMsg>::decode_eager(BufReader::new(
            File::open(path).unwrap(),
        ))
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn decode(path: &Path) -> Vec<rerun::log::Chunk> {
        decode_messages(path)
            .into_iter()
            .filter_map(|message| match message {
                LogMsg::ArrowMsg(_, arrow) => {
                    Some(rerun::log::Chunk::from_arrow_msg(&arrow).unwrap())
                }
                _ => None,
            })
            .collect()
    }

    fn points(chunks: &[rerun::log::Chunk], path: &str) -> Vec<(i64, [f32; 2])> {
        let entity = EntityPath::from(path);
        let mut rows = Vec::new();
        for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
            let micros = chunk
                .timelines()
                .values()
                .find(|column| column.name() == SENSOR_MICROSECONDS)
                .unwrap();
            let nanos = chunk
                .timelines()
                .values()
                .find(|column| column.name() == SENSOR_TIMELINE)
                .unwrap();
            for (row, timestamp) in micros.times_raw().iter().copied().enumerate() {
                assert_eq!(nanos.times_raw()[row], timestamp * 1000);
                for position in chunk
                    .component_batch::<rerun::components::Position2D>(
                        Points2D::descriptor_positions().component,
                        row,
                    )
                    .unwrap()
                    .unwrap()
                {
                    rows.push((timestamp, position.0.0));
                }
            }
        }
        rows.sort_by_key(|row| row.0);
        rows
    }

    fn text(chunks: &[rerun::log::Chunk], path: &str) -> String {
        let entity = EntityPath::from(path);
        let mut output = String::new();
        for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
            for row in 0..chunk.num_rows() {
                for value in chunk
                    .component_batch::<rerun::components::Text>(
                        TextLog::descriptor_text().component,
                        row,
                    )
                    .unwrap()
                    .unwrap()
                {
                    output.push_str(&format!("{value:?}"));
                }
            }
        }
        output
    }

    fn scalars(chunks: &[rerun::log::Chunk], path: &str) -> Vec<(i64, Option<f64>)> {
        let entity = EntityPath::from(path);
        let mut rows = Vec::new();
        for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
            let Some(timeline) = chunk
                .timelines()
                .values()
                .find(|column| column.name() == SENSOR_MICROSECONDS)
            else {
                continue;
            };
            for (row, time) in timeline.times_raw().iter().copied().enumerate() {
                let values = chunk
                    .component_batch::<rerun::components::Scalar>(
                        rerun::Scalars::descriptor_scalars().component,
                        row,
                    )
                    .unwrap()
                    .unwrap();
                rows.push((time, values.first().map(|value| value.0.0)));
            }
        }
        rows.sort_by_key(|row| row.0);
        rows
    }

    fn images(chunks: &[rerun::log::Chunk], path: &str) -> Vec<(i64, Vec<u8>)> {
        let entity = EntityPath::from(path);
        let mut rows = Vec::new();
        for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
            let timeline = chunk
                .timelines()
                .values()
                .find(|column| column.name() == SENSOR_MICROSECONDS)
                .unwrap();
            for (row, time) in timeline.times_raw().iter().copied().enumerate() {
                let buffers = chunk
                    .component_batch::<rerun::components::ImageBuffer>(
                        rerun::Image::descriptor_buffer().component,
                        row,
                    )
                    .unwrap()
                    .unwrap();
                for buffer in buffers {
                    rows.push((time, buffer.0.0.to_vec()));
                }
            }
        }
        rows.sort_by_key(|row| row.0);
        rows
    }

    #[test]
    fn importer_cancels_between_batches_when_the_selected_interval_has_no_records() {
        let scratch = Scratch::new();
        let source = scratch.0.join("cancel-empty-selection.mcap");
        fixture(&source, 200_001, true);
        let before = Sha256::digest(fs::read(&source).unwrap());
        let coverage = DisplayCoverage {
            start_us: 9_000_000,
            end_us_exclusive: 9_000_100,
            stride: 1,
            ..DisplayCoverage::default()
        };
        let (rec, _storage) = RecordingStreamBuilder::new("prime-cancellation-cache")
            .memory()
            .unwrap();
        stream_source(&source, rec, coverage).unwrap();
        let (rec, storage) = RecordingStreamBuilder::new("cancel-empty-selection")
            .memory()
            .unwrap();
        let mut checkpoints = 0;
        let error = stream_source_while(&source, rec, coverage, || {
            checkpoints += 1;
            checkpoints < 4
        })
        .unwrap_err();
        assert!(error.contains("owning Rerun Viewer closed"), "{error}");
        assert_eq!(checkpoints, 4);
        let chunks = storage
            .take()
            .into_iter()
            .filter_map(|message| match message {
                LogMsg::ArrowMsg(_, arrow) => {
                    Some(rerun::log::Chunk::from_arrow_msg(&arrow).unwrap())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
        assert!(!text(&chunks, "recording/integrity").contains("Complete source scan"));
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    }

    #[test]
    fn importer_descriptive_views_count_unsampled_events_and_preserve_recency_values() {
        let scratch = Scratch::new();
        let source = scratch.0.join("inspection.mcap");
        let output = scratch.0.join("inspection.rrd");
        fixture(&source, display::WINDOW_US * 2 + 2, false);
        let before = Sha256::digest(fs::read(&source).unwrap());
        let rec = RecordingStreamBuilder::new("descriptive-inspection-test")
            .save(&output)
            .unwrap();
        stream_source(&source, rec, DisplayCoverage::default()).unwrap();
        let chunks = decode(&output);
        let first_complete_time = 1_000_000 + display::WINDOW_US as i64 - 1;
        let total = scalars(&chunks, "events/inspection/counts/total");
        assert!(total.contains(&(first_complete_time, Some(display::WINDOW_US as f64))));
        assert!(
            scalars(&chunks, "events/inspection/rates/total")
                .contains(&(first_complete_time, Some(1_000_000.0)))
        );
        for polarity in ["on", "off"] {
            assert!(
                scalars(&chunks, &format!("events/inspection/counts/{polarity}"))
                    .contains(&(first_complete_time, Some((display::WINDOW_US / 2) as f64)))
            );
        }
        assert!(
            scalars(&chunks, "events/inspection/window_complete")
                .contains(&(first_complete_time, Some(1.0)))
        );
        let activity_images = images(&chunks, "events/inspection/activity");
        let pixels = &activity_images
            .iter()
            .find(|row| row.0 == first_complete_time)
            .unwrap()
            .1;
        let actual = pixels
            .as_chunks::<1>()
            .0
            .iter()
            .map(|bytes| u8::from_ne_bytes(*bytes))
            .collect::<Vec<_>>();
        let mut expected = vec![0_u64; 12];
        let mut last = [None; 12];
        for index in 0..display::WINDOW_US {
            let cell = (index % 3 * 4 + index % 4) as usize;
            expected[cell] += 1;
            last[cell] = Some(index);
        }
        assert_eq!(
            actual.iter().filter(|value| **value > 0).count(),
            expected.iter().filter(|value| **value > 0).count()
        );
        for (actual, expected) in actual.iter().zip(&expected) {
            assert_eq!(*actual > 0, *expected > 0);
        }
        assert!(actual.contains(&255));
        let ages = images(&chunks, "events/inspection/age_ms");
        let age_pixels = &ages
            .iter()
            .find(|row| row.0 == first_complete_time)
            .unwrap()
            .1;
        let actual_age = age_pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_ne_bytes(*bytes))
            .collect::<Vec<_>>();
        let expected_age =
            last.map(|index| (display::WINDOW_US - 1 - index.unwrap()) as f32 / 1000.0);
        assert_eq!(actual_age, expected_age);
        assert!(text(&chunks, "recording/display").contains("Counts include every decoded event"));
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    }

    #[test]
    fn importer_logs_bounded_full_resolution_event_frames_surfaces_voxels_maps_and_trigger_windows()
    {
        let scratch = Scratch::new();
        let source = scratch.0.join("neuromorphic-visuals.mcap");
        let output = scratch.0.join("neuromorphic-visuals.rrd");
        fixture(&source, 5, true);
        let before = Sha256::digest(fs::read(&source).unwrap());
        let rec = RecordingStreamBuilder::new("neuromorphic-visuals-test")
            .save(&output)
            .unwrap();
        stream_source(&source, rec, DisplayCoverage::default()).unwrap();
        let chunks = decode(&output);
        let on = images(&chunks, "events/frames/on");
        assert!(!on.is_empty());
        assert!(on.iter().all(|(_, buffer)| buffer.len() == 12));
        let polarity = images(&chunks, "events/frames/polarity");
        assert!(!polarity.is_empty());
        assert!(polarity.iter().all(|(_, buffer)| buffer.len() == 36));
        for path in [
            "events/frames/off",
            "events/surface/on",
            "events/surface/off",
            "events/surface/combined",
            "events/voxel/map",
            "events/voxel/tensor",
            "events/maps/age_ms",
            "events/maps/density",
            "events/maps/rate_hz",
            "events/trigger_windows/000/xy_time",
        ] {
            assert!(
                chunks
                    .iter()
                    .any(|chunk| chunk.entity_path().to_string() == format!("/{path}")),
                "missing importer visualization entity {path}"
            );
        }
        let frame_status = text(&chunks, "events/frames");
        assert!(
            frame_status.contains("full_resolution=true"),
            "{frame_status}"
        );
        let voxel_status = text(&chunks, "events/voxel/status");
        assert!(voxel_status.contains("bins=8"), "{voxel_status}");
        assert!(
            voxel_status.contains("tensor_shape=8×3×4"),
            "{voxel_status}"
        );
        let trigger_status = text(&chunks, "events/trigger_windows/000/status");
        assert!(
            trigger_status.contains("trigger_sensor_time_us=1000001"),
            "{trigger_status}"
        );
        let final_status = text(&chunks, "events/visuals/status");
        assert!(final_status.contains("FINAL"), "{final_status}");
        assert!(
            final_status.contains("soft_budget_bytes="),
            "{final_status}"
        );
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    }

    #[test]
    fn importer_selected_partial_bins_do_not_publish_complete_rates_or_zero_unseen_age() {
        let scratch = Scratch::new();
        let source = scratch.0.join("selected.mcap");
        let output = scratch.0.join("selected.rrd");
        fixture_with_spacing(&source, 4, false, display::WINDOW_US / 2);
        let rec = RecordingStreamBuilder::new("partial-inspection-test")
            .save(&output)
            .unwrap();
        let start_us = 1_000_000 + display::WINDOW_US / 2;
        let end_us = start_us + display::WINDOW_US;
        stream_source(
            &source,
            rec,
            DisplayCoverage {
                start_us,
                end_us_exclusive: u128::from(end_us),
                stride: 1,
                ..DisplayCoverage::default()
            },
        )
        .unwrap();
        let chunks = decode(&output);
        let rates = scalars(&chunks, "events/inspection/rates/total");
        assert!(!rates.is_empty());
        assert!(rates.iter().all(|(_, value)| value.is_none()));
        assert!(
            scalars(&chunks, "events/inspection/window_complete")
                .iter()
                .all(|(_, value)| *value == Some(0.0))
        );
        assert!(
            scalars(&chunks, "events/inspection/counts/total")
                .contains(&((start_us + display::WINDOW_US / 2) as i64, Some(1.0)))
        );
        let age = images(&chunks, "events/inspection/age_ms");
        let first = &age.iter().find(|row| row.0 == start_us as i64).unwrap().1;
        let values = first
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_ne_bytes(*bytes))
            .collect::<Vec<_>>();
        assert_eq!(values.iter().filter(|age| age.is_nan()).count(), 11);
        assert_eq!(values.iter().filter(|age| **age == 0.0).count(), 1);
        let raw = points(&chunks, "events/raw/plane/on").len()
            + points(&chunks, "events/raw/plane/off").len();
        assert_eq!(raw, 2);
    }

    #[test]
    fn importer_source_reference_preserves_identity_and_cleans_up_without_copying() {
        use std::os::unix::fs::MetadataExt;

        let scratch = Scratch::new();
        let source = scratch.0.join("original.mcap");
        fixture(&source, 5, true);
        let original = fs::read(&source).unwrap();
        let reference = SourceReference::new(&source).unwrap();
        let path = reference.0.clone();
        assert_eq!(path.extension().unwrap(), "prophesee");
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(
            fs::read_link(&path).unwrap(),
            source.canonicalize().unwrap()
        );
        assert_eq!(
            fs::metadata(&path).unwrap().ino(),
            fs::metadata(&source).unwrap().ino()
        );
        assert_eq!(
            source_application_id(&path).unwrap(),
            source_application_id(&source).unwrap()
        );
        drop(reference);
        assert!(!path.exists());
        assert_eq!(fs::read(&source).unwrap(), original);
    }

    #[test]
    fn importer_source_reference_missing_input_does_not_create_a_link() {
        let scratch = Scratch::new();
        assert!(SourceReference::new(&scratch.0.join("missing.mcap")).is_err());
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
    }

    #[test]
    fn importer_exact_selected_window_preserves_clock_coordinates_polarity_and_triggers() {
        let scratch = Scratch::new();
        let source = scratch.0.join("source.mcap");
        let output = scratch.0.join("observations.rrd");
        fixture(&source, 5, true);
        let before = Sha256::digest(fs::read(&source).unwrap());
        let rec = RecordingStreamBuilder::new(
            rerun::ApplicationId::try_new(source_application_id(&source).unwrap()).unwrap(),
        )
        .save(&output)
        .unwrap();
        stream_source(
            &source,
            rec,
            DisplayCoverage {
                start_us: 1_000_001,
                end_us_exclusive: 1_000_005,
                stride: 1,
                ..DisplayCoverage::default()
            },
        )
        .unwrap();
        let activations = decode_messages(&output)
            .into_iter()
            .filter_map(|message| match message {
                LogMsg::BlueprintActivationCommand(command) => Some(command),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(activations.len(), 1);
        assert_eq!(
            activations[0].blueprint_id.application_id().to_string(),
            source_application_id(&source).unwrap()
        );
        let chunks = decode(&output);
        assert_eq!(
            points(&chunks, "events/raw/plane/on"),
            vec![(1_000_002, [2.0, 2.0]), (1_000_004, [0.0, 1.0])]
        );
        assert_eq!(
            points(&chunks, "events/raw/plane/off"),
            vec![(1_000_001, [1.0, 1.0]), (1_000_003, [3.0, 0.0])]
        );
        let xy = chunks
            .iter()
            .filter(|chunk| {
                let path = chunk.entity_path().to_string();
                path == "/events/raw/xy_time/on" || path == "/events/raw/xy_time/off"
            })
            .map(|chunk| {
                (0..chunk.num_rows())
                    .map(|row| {
                        chunk
                            .component_batch::<rerun::components::Position3D>(
                                Points3D::descriptor_positions().component,
                                row,
                            )
                            .and_then(Result::ok)
                            .map_or(0, |positions| positions.len())
                    })
                    .sum::<usize>()
            })
            .sum::<usize>();
        assert_eq!(xy, 4);
        let entity = EntityPath::from("events/raw/xy_time/on");
        let mut spatial_rows = Vec::new();
        for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
            let timeline = chunk
                .timelines()
                .values()
                .find(|column| column.name() == SENSOR_MICROSECONDS)
                .unwrap();
            for (row, timestamp) in timeline.times_raw().iter().copied().enumerate() {
                for point in chunk
                    .component_batch::<rerun::components::Position3D>(
                        Points3D::descriptor_positions().component,
                        row,
                    )
                    .unwrap()
                    .unwrap()
                {
                    spatial_rows.push((timestamp, point.0.0));
                }
            }
        }
        spatial_rows.sort_by_key(|row| row.0);
        assert_eq!(
            spatial_rows,
            vec![
                (1_000_002, [2.0, 2.0, 0.002]),
                (1_000_004, [0.0, 1.0, 0.004])
            ]
        );
        let has_rdf = chunks
            .iter()
            .filter(|chunk| chunk.entity_path() == &EntityPath::from("events/raw/xy_time"))
            .any(|chunk| {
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
        assert!(has_rdf, "missing RDF ViewCoordinates on events/raw/xy_time");
        assert!(
            chunks.iter().any(|chunk| {
                chunk.entity_path() == &EntityPath::from("events/raw/plane/sensor_frame")
            }),
            "missing 2D sensor frame outline"
        );
        assert!(
            chunks.iter().any(|chunk| {
                chunk.entity_path() == &EntityPath::from("events/raw/xy_time/sensor_frame")
            }),
            "missing 3D sensor frame rings"
        );
        assert!(
            chunks.iter().any(|chunk| {
                chunk.entity_path() == &EntityPath::from("events/raw/cursor_frame")
            }),
            "missing 3D cursor sensor frame at z=0"
        );
        let has_cursor_transform = chunks
            .iter()
            .filter(|chunk| chunk.entity_path() == &EntityPath::from("events/raw/xy_time"))
            .any(|chunk| {
                chunk
                    .components()
                    .get(Transform3D::descriptor_translation().component)
                    .is_some()
            });
        assert!(
            has_cursor_transform,
            "missing cursor-centering Transform3D on events/raw/xy_time"
        );
        assert!(
            chunks.iter().any(|chunk| {
                chunk.entity_path() == &EntityPath::from("events/raw/xy_time/trigger_planes")
            }),
            "missing 3D trigger planes"
        );
        let min_sensor_us = chunks
            .iter()
            .filter_map(|chunk| {
                chunk
                    .timelines()
                    .values()
                    .find(|column| column.name() == SENSOR_MICROSECONDS)
                    .and_then(|column| column.times_raw().iter().copied().min())
            })
            .min()
            .unwrap();
        assert_eq!(min_sensor_us, 1_000_001);
        let messages = decode_messages(&output);
        let first_sensor_chunk_index = messages
            .iter()
            .position(|message| match message {
                LogMsg::ArrowMsg(_, arrow) => rerun::log::Chunk::from_arrow_msg(arrow)
                    .ok()
                    .is_some_and(|chunk| {
                        chunk
                            .timelines()
                            .values()
                            .any(|column| column.name() == SENSOR_TIMELINE)
                    }),
                _ => false,
            })
            .expect("sensor_time chunk must be present");
        let activation_index = messages
            .iter()
            .position(|message| matches!(message, LogMsg::BlueprintActivationCommand(_)))
            .expect("blueprint activation must be present");
        assert!(
            first_sensor_chunk_index < activation_index,
            "first sensor_time chunk ({first_sensor_chunk_index}) must precede blueprint activation ({activation_index})"
        );
        use rerun::datatypes::{TimeInt, TimeRangeBoundary};
        use rerun::external::re_sdk_types::blueprint::{
            archetypes::VisibleTimeRanges, components::VisibleTimeRange,
        };
        let mut visible_ranges = Vec::new();
        for chunk in chunks.iter().filter(|chunk| {
            chunk
                .entity_path()
                .to_string()
                .ends_with("/VisibleTimeRanges")
        }) {
            let ranges = chunk
                .component_batch::<VisibleTimeRange>(
                    VisibleTimeRanges::descriptor_ranges().component,
                    0,
                )
                .unwrap()
                .unwrap();
            assert_eq!(ranges.len(), 1);
            assert_eq!(ranges[0].0.timeline.as_str(), SENSOR_TIMELINE);
            visible_ranges.push((ranges[0].0.range.start, ranges[0].0.range.end));
        }
        assert_eq!(visible_ranges.len(), 3);
        assert_eq!(
            visible_ranges
                .iter()
                .filter(|&&(start, end)| {
                    start == TimeRangeBoundary::CursorRelative(TimeInt(-RAW_PLANE_TRAIL_NS))
                        && end == TimeRangeBoundary::CursorRelative(TimeInt(0))
                })
                .count(),
            1
        );
        assert_eq!(
            visible_ranges
                .iter()
                .filter(|&&(start, end)| {
                    start == TimeRangeBoundary::CursorRelative(TimeInt(-SPACE_TIME_HALF_WINDOW_NS))
                        && end
                            == TimeRangeBoundary::CursorRelative(TimeInt(SPACE_TIME_HALF_WINDOW_NS))
                })
                .count(),
            2
        );
        assert!(
            text(&chunks, "triggers/raw/edges").contains("sensor_time_us=1000001 id=7 rising=true")
        );
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
        assert!(text(&chunks, "recording/integrity").contains("Complete source scan"));
    }

    #[test]
    fn importer_empty_interval_blueprint_omits_missing_sensor_timeline() {
        let scratch = Scratch::new();
        let source = scratch.0.join("empty-interval.mcap");
        let output = scratch.0.join("empty-interval.rrd");
        fixture(&source, 5, true);
        let rec = RecordingStreamBuilder::new("empty-interval-test")
            .save(&output)
            .unwrap();
        stream_source(
            &source,
            rec,
            DisplayCoverage {
                start_us: 1,
                end_us_exclusive: 2,
                stride: 1,
                ..DisplayCoverage::default()
            },
        )
        .unwrap();
        let chunks = decode(&output);
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| chunk
                    .entity_path()
                    .to_string()
                    .ends_with("/VisibleTimeRanges"))
                .count(),
            0
        );
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| chunk.entity_path() == &EntityPath::from("time_panel"))
                .count(),
            0
        );
        let activations = decode_messages(&output)
            .into_iter()
            .filter(|message| matches!(message, LogMsg::BlueprintActivationCommand(_)))
            .count();
        assert_eq!(activations, 1);
    }

    #[test]
    fn importer_late_selected_interval_is_exact_and_never_blends_with_earlier_events() {
        let scratch = Scratch::new();
        let source = scratch.0.join("late-selection.mcap");
        let output = scratch.0.join("late-selection.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "late-selection".into(),
                width: 1280,
                height: 720,
            },
            None,
        )
        .unwrap();
        let mut events = (0..30_000_u64)
            .map(|index| NativeEvent {
                t_us: index,
                x: 1,
                y: 2,
                on: true,
            })
            .collect::<Vec<_>>();
        events.extend([
            NativeEvent {
                t_us: 10_000_000,
                x: 11,
                y: 22,
                on: true,
            },
            NativeEvent {
                t_us: 10_000_005,
                x: 33,
                y: 44,
                on: false,
            },
            NativeEvent {
                t_us: 10_000_010,
                x: 55,
                y: 66,
                on: true,
            },
        ]);
        recorder
            .submit(Arc::new(NativeBatch {
                events,
                triggers: vec![
                    NativeTrigger {
                        t_us: 10,
                        id: 1,
                        rising: true,
                    },
                    NativeTrigger {
                        t_us: 10_000_001,
                        id: 7,
                        rising: true,
                    },
                ],
                sensor_clock_us: 10_000_011,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();
        let before = Sha256::digest(fs::read(&source).unwrap());
        let rec = RecordingStreamBuilder::new("late-selection-test")
            .save(&output)
            .unwrap();
        let summary = stream_source(
            &source,
            rec,
            DisplayCoverage {
                start_us: 10_000_000,
                end_us_exclusive: 10_000_010,
                stride: 1,
                ..DisplayCoverage::default()
            },
        )
        .unwrap();
        assert_eq!(summary.events_seen, 30_003);
        assert_eq!(summary.events_displayed, 2);
        assert_eq!(summary.triggers_seen, 2);
        assert_eq!(summary.triggers_displayed, 1);
        let chunks = decode(&output);
        assert_eq!(
            points(&chunks, "events/raw/plane/on"),
            vec![(10_000_000, [11.0, 22.0])]
        );
        assert_eq!(
            points(&chunks, "events/raw/plane/off"),
            vec![(10_000_005, [33.0, 44.0])]
        );
        let edges = text(&chunks, "triggers/raw/edges");
        assert!(edges.contains("sensor_time_us=10000001 id=7 rising=true"));
        assert!(!edges.contains("sensor_time_us=10 id=1"));
        assert!(
            text(&chunks, "recording/source").contains("Display interval [10000000, 10000010)")
        );
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    }

    #[test]
    fn importer_owner_exit_stops_decoding_and_preserves_source() {
        let scratch = Scratch::new();
        let source = scratch.0.join("owner-exit.mcap");
        let output = scratch.0.join("partial.rrd");
        fixture(&source, BATCH_ROWS as u64 * 4, false);
        let before = Sha256::digest(fs::read(&source).unwrap());
        let rec = RecordingStreamBuilder::new("owner-exit-test")
            .save(&output)
            .unwrap();
        let mut checks = 0;
        let result = stream_source_while(
            &source,
            rec,
            DisplayCoverage {
                stride: 1,
                ..DisplayCoverage::default()
            },
            || {
                checks += 1;
                checks == 1
            },
        );
        assert!(result.unwrap_err().contains("owning Rerun Viewer closed"));
        assert_eq!(checks, 2);
        let chunks = decode(&output);
        assert!(
            points(&chunks, "events/raw/plane/on").len()
                + points(&chunks, "events/raw/plane/off").len()
                <= BATCH_ROWS
        );
        assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    }

    #[test]
    fn importer_dense_empty_trigger_channel_has_late_coverage_without_watermark_queue() {
        let scratch = Scratch::new();
        let source = scratch.0.join("dense.mcap");
        let output = scratch.0.join("dense.rrd");
        let count = 600_001;
        fixture(&source, count, false);
        let rec = RecordingStreamBuilder::new("dense-importer-test")
            .save(&output)
            .unwrap();
        let summary = stream_source(&source, rec, DisplayCoverage::default()).unwrap();
        let chunks = decode(&output);
        let rows = points(&chunks, "events/raw/plane/on");
        let on_count = count.div_ceil(2);
        assert_eq!(summary.events_seen, count);
        assert_eq!(
            summary.events_displayed,
            2 * ((on_count - 1) / OVERVIEW_STRIDE + 1)
        );
        assert_eq!(summary.triggers_seen, 0);
        assert_eq!(summary.triggers_displayed, 0);
        assert_eq!(rows.len() as u64, (on_count - 1) / OVERVIEW_STRIDE + 1);
        assert_eq!(
            rows.last().unwrap().0 as u64,
            1_000_000 + (on_count - 1) / OVERVIEW_STRIDE * OVERVIEW_STRIDE * 2
        );
        assert!(!points(&chunks, "events/raw/plane/off").is_empty());
        assert!(rows.last().unwrap().0 > 1_400_000);
        assert!(text(&chunks, "recording/integrity").contains("0 recorded trigger edges"));
    }

    #[test]
    fn importer_sparse_dual_stream_does_not_join_or_stall_and_empty_source_finishes() {
        let scratch = Scratch::new();
        for count in [0, 400_003] {
            let source = scratch.0.join(format!("{count}.mcap"));
            let output = scratch.0.join(format!("{count}.rrd"));
            fixture(&source, count, true);
            let rec = RecordingStreamBuilder::new("sparse-importer-test")
                .save(&output)
                .unwrap();
            stream_source(&source, rec, DisplayCoverage::default()).unwrap();
            let chunks = decode(&output);
            assert!(
                text(&chunks, "recording/integrity").contains(&format!("{count} original events"))
            );
            if count > 0 {
                assert!(text(&chunks, "triggers/raw/edges").contains("rising=false"));
            }
        }
    }

    #[test]
    fn importer_emits_useful_points_before_footer_validation_and_marks_incomplete() {
        let scratch = Scratch::new();
        let source = scratch.0.join("truncated.mcap");
        let output = scratch.0.join("partial.rrd");
        fixture(&source, 4, false);
        let mut bytes = fs::read(&source).unwrap();
        bytes.truncate(bytes.len() - 8);
        fs::write(&source, &bytes).unwrap();
        let rec = RecordingStreamBuilder::new("incomplete-importer-test")
            .save(&output)
            .unwrap();
        assert!(
            stream_source(
                &source,
                rec,
                DisplayCoverage {
                    stride: 1,
                    ..DisplayCoverage::default()
                }
            )
            .is_err()
        );
        let chunks = decode(&output);
        assert!(!points(&chunks, "events/raw/plane/on").is_empty());
        assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }

    #[test]
    fn importer_trigger_only_keeps_exact_edges_without_fabricating_events() {
        let scratch = Scratch::new();
        let source = scratch.0.join("trigger-only.mcap");
        let output = scratch.0.join("trigger-only.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "trigger-only".into(),
                width: 4,
                height: 3,
            },
            None,
        )
        .unwrap();
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![],
                triggers: vec![
                    NativeTrigger {
                        t_us: 1_000_100,
                        id: 3,
                        rising: true,
                    },
                    NativeTrigger {
                        t_us: 1_000_200,
                        id: 3,
                        rising: false,
                    },
                ],
                sensor_clock_us: 1_000_200,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();
        let rec = RecordingStreamBuilder::new("trigger-only-importer-test")
            .save(&output)
            .unwrap();
        stream_source(&source, rec, DisplayCoverage::default()).unwrap();
        let chunks = decode(&output);
        assert!(points(&chunks, "events/raw/plane/on").is_empty());
        let edges = text(&chunks, "triggers/raw/edges");
        assert!(edges.contains("sensor_time_us=1000100 id=3 rising=true"));
        assert!(edges.contains("sensor_time_us=1000200 id=3 rising=false"));
        assert!(
            text(&chunks, "recording/integrity")
                .contains("0 original events; 0 displayed. 2 recorded trigger edges")
        );
    }

    #[test]
    fn importer_trigger_only_edges_survive_invalid_footer_and_mark_incomplete() {
        let scratch = Scratch::new();
        let source = scratch.0.join("trigger-only-truncated.mcap");
        let output = scratch.0.join("trigger-only-truncated.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "trigger-only-truncated".into(),
                width: 4,
                height: 3,
            },
            None,
        )
        .unwrap();
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![],
                triggers: vec![
                    NativeTrigger {
                        t_us: 1_000_100,
                        id: 3,
                        rising: true,
                    },
                    NativeTrigger {
                        t_us: 1_000_200,
                        id: 3,
                        rising: false,
                    },
                ],
                sensor_clock_us: 1_000_200,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();
        let mut bytes = fs::read(&source).unwrap();
        bytes.truncate(bytes.len() - 8);
        fs::write(&source, &bytes).unwrap();
        let rec = RecordingStreamBuilder::new("trigger-only-truncated-test")
            .save(&output)
            .unwrap();
        assert!(
            stream_source(&source, rec, DisplayCoverage::default()).is_err(),
            "truncated footer must fail EOF validation"
        );
        let chunks = decode(&output);
        let edges = text(&chunks, "triggers/raw/edges");
        assert!(edges.contains("sensor_time_us=1000100 id=3 rising=true"));
        assert!(edges.contains("sensor_time_us=1000200 id=3 rising=false"));
        assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }

    #[test]
    fn importer_headless_rrd_readback_preserves_selected_rows_and_source() {
        let scratch = Scratch::new();
        let source = scratch.0.join("headless.mcap");
        let output = scratch.0.join("headless.rrd");
        fixture(&source, 5, true);
        let before = Sha256::digest(fs::read(&source).unwrap());
        let summary = run_to_rrd(
            &source,
            &output,
            DisplayCoverage {
                start_us: 1_000_001,
                end_us_exclusive: 1_000_005,
                stride: 1,
                ..DisplayCoverage::default()
            },
        )
        .expect("write headless observation RRD");
        assert_eq!(summary.events_seen, 5);
        assert_eq!(summary.events_displayed, 4);
        assert_eq!(summary.triggers_seen, 1);
        assert_eq!(summary.triggers_displayed, 1);
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
        let chunks = decode(&output);
        assert_eq!(
            points(&chunks, "events/raw/plane/on"),
            vec![(1_000_002, [2.0, 2.0]), (1_000_004, [0.0, 1.0])]
        );
        assert_eq!(
            points(&chunks, "events/raw/plane/off"),
            vec![(1_000_001, [1.0, 1.0]), (1_000_003, [3.0, 0.0])]
        );
        assert!(
            text(&chunks, "triggers/raw/edges").contains("sensor_time_us=1000001 id=7 rising=true")
        );
        assert!(text(&chunks, "recording/source").contains("Display interval [1000001, 1000005)"));
        assert!(text(&chunks, "recording/source").contains(&format!(
            "{MAX_DISPLAYED_EVENTS_PER_POLARITY} events per polarity"
        )));
        assert!(text(&chunks, "recording/integrity").contains("Complete source scan"));
    }

    #[test]
    fn piezo_samples_reach_offline_rrd_on_device_timeline() {
        use native_stream_types::{PiezoBatch, PiezoSample};

        let scratch = Scratch::new();
        let source = scratch.0.join("piezo-offline.mcap");
        let output = scratch.0.join("piezo-offline.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "importer-tests".into(),
                width: 4,
                height: 3,
            },
            None,
        )
        .unwrap();
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![NativeEvent {
                    t_us: 1_000_000,
                    x: 1,
                    y: 1,
                    on: true,
                }],
                triggers: Vec::new(),
                sensor_clock_us: 1_000_000,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        let mut samples = Vec::new();
        for index in 0..300u64 {
            let raw = if (150..153).contains(&index) {
                18_356
            } else if index % 2 == 0 {
                400
            } else {
                401
            };
            samples.push(PiezoSample {
                device_us: 500_000 + index * 10_000,
                raw,
                host_mono_ns: 9_000_000_000 + index * 10_000_000,
            });
        }
        recorder
            .submit_piezo(Arc::new(PiezoBatch {
                samples: samples.clone(),
            }))
            .unwrap();
        let receipt = recorder.finish().unwrap();
        assert_eq!(receipt.piezo_samples_written, 300);
        run_to_rrd(&source, &output, DisplayCoverage::default())
            .expect("write observation RRD with piezo channel");
        let chunks = decode(&output);
        let entity = EntityPath::from("piezo/voltage_mv");
        let mut rows: Vec<(i64, f64)> = Vec::new();
        for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
            let timeline = chunk
                .timelines()
                .values()
                .find(|column| column.name() == "piezo_device_time_us")
                .expect("piezo timeline");
            for (row, time) in timeline.times_raw().iter().copied().enumerate() {
                let values = chunk
                    .component_batch::<rerun::components::Scalar>(
                        rerun::Scalars::descriptor_scalars().component,
                        row,
                    )
                    .unwrap()
                    .unwrap();
                rows.push((time, values.first().map_or(0.0, |value| value.0.0)));
            }
        }
        rows.sort_by_key(|row| row.0);
        assert_eq!(rows.len(), 300);
        assert_eq!(rows[0].0, 500_000);
        assert!((rows[0].1 - 20.149).abs() < 0.01);
        assert!((rows[150].1 - 924.31).abs() < 0.1);
        assert!(text(&chunks, "piezo/status").contains("300 piezo samples"));
        assert!(text(&chunks, "piezo/onsets").contains("2000000"));
    }

    #[test]
    fn inspection_image_interval_bounds_frames_for_long_recordings() {
        assert_eq!(
            image_interval_us(display::WINDOW_US * 2 + 2),
            display::WINDOW_US
        );
        assert_eq!(image_interval_us(45_600_000), 1_450_000);
        let interval = image_interval_us(600_000_000);
        assert!(interval >= 600_000_000 / 32);
        assert!(600_000_000 / interval <= 32);
    }

    #[test]
    fn overview_stride_grows_only_when_the_recording_exceeds_display_capacity() {
        assert_eq!(capacity_safe_stride(1_000), OVERVIEW_STRIDE);
        assert_eq!(
            capacity_safe_stride(MAX_DISPLAYED_EVENTS_PER_POLARITY * OVERVIEW_STRIDE),
            OVERVIEW_STRIDE
        );
        assert_eq!(
            capacity_safe_stride(MAX_DISPLAYED_EVENTS_PER_POLARITY * OVERVIEW_STRIDE + 1),
            OVERVIEW_STRIDE + 1
        );
        assert_eq!(
            capacity_safe_stride(MAX_DISPLAYED_EVENTS_PER_POLARITY * 1_000),
            1_000
        );
        let scratch = Scratch::new();
        let source = scratch.0.join("overview-stats.mcap");
        fixture(&source, 1_001, false);
        assert_eq!(
            source_statistics(&source)
                .and_then(|statistics| statistics.metadata)
                .and_then(|metadata| metadata.get("events_total").cloned()),
            Some("1001".into())
        );
        assert!(
            source_statistics(&source)
                .map(|statistics| statistics.event_upper_bound)
                .unwrap_or(0)
                >= 1_001
        );
        assert_eq!(
            capacity_safe_overview(&source, DisplayCoverage::default()).stride,
            OVERVIEW_STRIDE
        );
        let selected = DisplayCoverage {
            start_us: 1_000_000,
            end_us_exclusive: 1_000_100,
            stride: 1,
            ..DisplayCoverage::default()
        };
        assert_eq!(capacity_safe_overview(&source, selected), selected);
    }

    #[test]
    fn cursor_positioned_overview_uses_validated_total_to_bound_capacity() {
        let scratch = Scratch::new();
        let source = scratch.0.join("cursor-overview.mcap");
        let events_total = MAX_DISPLAYED_EVENTS_PER_POLARITY * OVERVIEW_STRIDE + 1;
        statistics_fixture(&source, &events_total.to_string());
        let cursor = DisplayCoverage {
            start_us: 14_239_330,
            end_us_exclusive: u128::from(u64::MAX) + 1,
            stride: OVERVIEW_STRIDE,
            ..DisplayCoverage::default()
        };
        let adjusted = capacity_safe_overview(&source, cursor);
        assert_eq!(adjusted.start_us, cursor.start_us);
        assert_eq!(adjusted.end_us_exclusive, cursor.end_us_exclusive);
        assert_eq!(adjusted.stride, OVERVIEW_STRIDE + 1);
        assert!(
            events_total.div_ceil(adjusted.stride) <= MAX_DISPLAYED_EVENTS_PER_POLARITY,
            "automatic overview stride must stay inside the display capacity"
        );
        assert!(expects_sensor_timeline(&source));
        let selected = DisplayCoverage {
            start_us: 1_000_000,
            end_us_exclusive: 2_000_000,
            stride: 1,
            ..DisplayCoverage::default()
        };
        assert_eq!(capacity_safe_overview(&source, selected), selected);
        let bounded_overview = DisplayCoverage {
            start_us: 1_000_000,
            end_us_exclusive: 2_000_000,
            stride: OVERVIEW_STRIDE,
            ..DisplayCoverage::default()
        };
        assert_eq!(
            capacity_safe_overview(&source, bounded_overview),
            bounded_overview
        );

        let empty = scratch.0.join("empty-statistics.mcap");
        statistics_fixture(&empty, "0");
        assert!(!expects_sensor_timeline(&empty));
        assert_eq!(
            capacity_safe_overview(&empty, DisplayCoverage::default()).stride,
            OVERVIEW_STRIDE
        );
    }

    #[test]
    fn importer_headless_rrd_refuses_to_overwrite_an_existing_output() {
        let scratch = Scratch::new();
        let source = scratch.0.join("existing-output.mcap");
        let output = scratch.0.join("existing-output.rrd");
        fixture(&source, 2, false);
        fs::write(&output, b"keep").unwrap();
        let error = run_to_rrd(&source, &output, DisplayCoverage::default())
            .expect_err("existing output must be refused");
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(fs::read(&output).unwrap(), b"keep");
    }

    #[test]
    fn importer_trigger_capacity_fails_visibly_instead_of_silent_prefix_success() {
        let scratch = Scratch::new();
        let source = scratch.0.join("trigger-capacity.mcap");
        let output = scratch.0.join("trigger-capacity.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "trigger-capacity".into(),
                width: 4,
                height: 3,
            },
            None,
        )
        .unwrap();
        let edges = (0..=MAX_DISPLAYED_TRIGGER_EDGES)
            .map(|index| NativeTrigger {
                t_us: 1_000_000 + index,
                id: 1,
                rising: true,
            })
            .collect::<Vec<_>>();
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![],
                triggers: edges,
                sensor_clock_us: 1_000_000 + MAX_DISPLAYED_TRIGGER_EDGES + 1,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();
        let before = Sha256::digest(fs::read(&source).unwrap());
        let rec = RecordingStreamBuilder::new("trigger-capacity-test")
            .save(&output)
            .unwrap();
        let error = stream_source(
            &source,
            rec,
            DisplayCoverage {
                start_us: 1_000_000,
                end_us_exclusive: u128::from(1_000_000 + MAX_DISPLAYED_TRIGGER_EDGES + 1),
                stride: 1,
                ..DisplayCoverage::default()
            },
        )
        .expect_err("trigger capacity overflow must fail");
        assert!(error.contains("trigger capacity"), "{error}");
        assert!(error.contains("increase") || error.contains("Narrow"));
        let chunks = decode(&output);
        let displayed = chunks
            .iter()
            .filter(|chunk| chunk.entity_path() == &EntityPath::from("triggers/raw/edges"))
            .map(|chunk| chunk.num_rows() as u64)
            .sum::<u64>();
        assert_eq!(displayed, MAX_DISPLAYED_TRIGGER_EDGES);
        assert!(text(&chunks, "recording/integrity").contains("INCOMPLETE"));
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    }

    #[test]
    fn importer_display_capacities_bound_sampling_and_buffers() {
        assert_eq!(MAX_DISPLAYED_EVENTS_PER_POLARITY, 100_000);
        assert_eq!(MAX_DISPLAYED_TRIGGER_EDGES, 100_000);
        assert_eq!(OVERVIEW_STRIDE, 256);
        assert!(BATCH_ROWS * std::mem::size_of::<NativeEvent>() <= 64 * 1024);
        assert!(BATCH_ROWS * std::mem::size_of::<NativeTrigger>() <= 64 * 1024);
    }

    #[test]
    fn spatial_roi_parse_and_validation_rules() {
        let roi = SpatialRoi::parse("100, 50, 164, 114").unwrap();
        assert_eq!(roi.width_px(), 64);
        assert_eq!(roi.height_px(), 64);
        assert_eq!(roi.area_px(), 4096);
        assert_eq!(roi.format_compact(), "100,50,164,114");
        assert!(roi.contains(100, 50));
        assert!(roi.contains(163, 113));
        assert!(!roi.contains(164, 50));
        assert!(!roi.contains(100, 114));
        assert!(SpatialRoi::parse("100,50,100,114").is_err());
        assert!(SpatialRoi::parse("100,50,80,114").is_err());
        assert!(SpatialRoi::parse("100,50,164").is_err());
        assert!(
            DisplayCoverage {
                compare_roi: Some(roi),
                ..DisplayCoverage::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn trigger_window_resolution_filters_edges_and_rejects_out_of_range() {
        let scratch = Scratch::new();
        let source = scratch.0.join("triggers-window.mcap");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                serial: "TEST".into(),
                name: "EVK4".into(),
                width: 64,
                height: 64,
            },
            None,
        )
        .unwrap();
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![NativeEvent {
                    t_us: 1_000_000,
                    x: 10,
                    y: 10,
                    on: true,
                }],
                triggers: vec![
                    NativeTrigger {
                        t_us: 1_100_000,
                        id: 0,
                        rising: false,
                    },
                    NativeTrigger {
                        t_us: 2_100_000,
                        id: 0,
                        rising: true,
                    },
                    NativeTrigger {
                        t_us: 3_100_000,
                        id: 0,
                        rising: false,
                    },
                ],
                sensor_clock_us: 3_200_000,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();

        let inventory = list_triggers(&source).unwrap();
        assert_eq!(inventory.triggers.len(), 3);
        assert_eq!(inventory.geometry_px, Some((64, 64)));

        let falling_second = resolve_trigger_window(
            &source,
            TriggerWindowSpec {
                index: 1,
                edge: TriggerEdgeFilter::Falling,
                pre_us: 50_000,
                post_us: 450_000,
            },
        )
        .unwrap();
        assert_eq!(falling_second.anchor_us, 3_100_000);
        assert_eq!(falling_second.start_us, 3_050_000);
        assert_eq!(falling_second.end_us_exclusive, 3_550_000);
        assert_eq!(falling_second.matching_triggers_total, 2);

        let rising_first = resolve_trigger_window(
            &source,
            TriggerWindowSpec {
                index: 0,
                edge: TriggerEdgeFilter::Rising,
                pre_us: 25_000,
                post_us: 175_000,
            },
        )
        .unwrap();
        assert_eq!(rising_first.anchor_us, 2_100_000);
        assert_eq!(rising_first.start_us, 2_075_000);
        assert_eq!(rising_first.end_us_exclusive, 2_275_000);

        let out_of_range = resolve_trigger_window(
            &source,
            TriggerWindowSpec {
                index: 1,
                edge: TriggerEdgeFilter::Rising,
                pre_us: 10_000,
                post_us: 10_000,
            },
        )
        .unwrap_err();
        assert!(out_of_range.contains("out of range"), "{out_of_range}");
    }

    #[test]
    fn roi_single_impulse_logs_lossless_cube_slice_minimap_kymographs_raster_rates_and_compare() {
        let scratch = Scratch::new();
        let source = scratch.0.join("roi-impulse.mcap");
        let output = scratch.0.join("roi-impulse.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                serial: "TEST".into(),
                name: "EVK4".into(),
                width: 128,
                height: 96,
            },
            None,
        )
        .unwrap();
        let primary = SpatialRoi::new(32, 24, 64, 56).unwrap();
        let compare = SpatialRoi::new(80, 24, 112, 56).unwrap();
        let mut events = Vec::new();
        let mut expected_primary = 0_u64;
        for step in 0_u64..400 {
            let t_us = 2_000_000 + step * 500;
            events.push(NativeEvent {
                t_us,
                x: (step % 24) as u16,
                y: (step % 20) as u16,
                on: step % 2 == 0,
            });
            if step % 2 == 0 {
                events.push(NativeEvent {
                    t_us: t_us + 100,
                    x: 32 + ((step / 2) % 32) as u16,
                    y: 24 + ((step / 4) % 32) as u16,
                    on: step % 4 == 0,
                });
                expected_primary += 1;
            }
            if step % 5 == 0 {
                events.push(NativeEvent {
                    t_us: t_us + 200,
                    x: 80 + ((step / 5) % 32) as u16,
                    y: 24 + ((step / 10) % 32) as u16,
                    on: step % 10 == 0,
                });
            }
        }
        recorder
            .submit(Arc::new(NativeBatch {
                events,
                triggers: vec![NativeTrigger {
                    t_us: 2_050_000,
                    id: 0,
                    rising: false,
                }],
                sensor_clock_us: 2_200_000,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();

        let before = Sha256::digest(fs::read(&source).unwrap());
        let coverage = DisplayCoverage {
            start_us: 2_000_000,
            end_us_exclusive: 2_200_000,
            stride: 1,
            roi: Some(primary),
            compare_roi: Some(compare),
            anchor_us: Some(2_050_000),
        };
        let summary = run_to_rrd(&source, &output, coverage).unwrap();
        assert_eq!(summary.events_displayed, expected_primary);
        assert_eq!(summary.triggers_displayed, 1);

        let chunks = decode(&output);
        for entity in [
            "/roi/context/activity",
            "/roi/context/boxes",
            "/roi/status",
            "/roi/primary/cube/events/on",
            "/roi/primary/cube/events/off",
            "/roi/primary/cube/axes_box",
            "/roi/primary/cube/trigger_planes",
            "/roi/primary/cube/cursor_plane",
            "/roi/primary/cube/cursor_plane/frame",
            "/roi/primary/plane/on",
            "/roi/primary/plane/off",
            "/roi/primary/plane/roi_frame",
            "/roi/primary/kymograph/x_time/image",
            "/roi/primary/kymograph/x_time/cursor",
            "/roi/primary/kymograph/x_time/triggers",
            "/roi/primary/kymograph/y_time/image",
            "/roi/primary/kymograph/y_time/cursor",
            "/roi/primary/kymograph/y_time/triggers",
            "/roi/primary/raster/on",
            "/roi/primary/raster/off",
            "/roi/primary/raster/guides",
            "/roi/primary/raster/triggers",
            "/roi/primary/raster/cursor",
            "/roi/primary/raster/status",
            "/roi/primary/rates/total",
            "/roi/primary/polarity_balance",
            "/roi/compare/cube/events/on",
            "/roi/compare/cube/events/off",
            "/roi/compare/kymograph/x_time/image",
            "/roi/compare/rates/total",
        ] {
            assert!(
                chunks
                    .iter()
                    .any(|chunk| chunk.entity_path().to_string() == entity),
                "missing ROI entity {entity}"
            );
        }

        let roi_status = text(&chunks, "roi/status");
        assert!(roi_status.contains("primary=32,24,64,56"), "{roi_status}");
        assert!(roi_status.contains("compare=80,24,112,56"), "{roi_status}");
        assert!(roi_status.contains("stride=1"), "{roi_status}");
        assert!(
            roi_status.contains("not calibrated contact onset"),
            "{roi_status}"
        );

        let decoder = rerun::external::re_log_encoding::Decoder::decode_eager(BufReader::new(
            fs::File::open(&output).unwrap(),
        ))
        .unwrap();
        let messages = decoder.collect::<Result<Vec<_>, _>>().unwrap();
        let first_sensor_chunk = messages
            .iter()
            .position(|message| {
                let LogMsg::ArrowMsg(_, arrow) = message else {
                    return false;
                };
                rerun::log::Chunk::from_arrow_msg(arrow)
                    .map(|chunk| chunk.timelines().contains_key(&SENSOR_TIMELINE.into()))
                    .unwrap_or(false)
            })
            .expect("expected sensor_time chunk");
        let blueprint_activation = messages
            .iter()
            .position(|message| matches!(message, LogMsg::BlueprintActivationCommand(_)))
            .expect("expected blueprint activation");
        assert!(first_sensor_chunk < blueprint_activation);

        let blueprint_text = messages
            .iter()
            .filter_map(|message| match message {
                LogMsg::ArrowMsg(_, arrow) => Some(format!("{arrow:?}")),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(blueprint_text.contains("Speckle Flow (1 ms)"));
        assert!(blueprint_text.contains("Why Not Frames?"));
        assert!(blueprint_text.contains("Motion & Vibrations"));
        assert!(blueprint_text.contains("ROI vs Compare"));
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
    }

    #[test]
    fn speckle_kinematics_logs_1ms_flow_derivatives_frame_comparison_and_vibration_suite() {
        let scratch = Scratch::new();
        let source = scratch.0.join("speckle-kinematics.mcap");
        let output = scratch.0.join("speckle-kinematics.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                serial: "TEST".into(),
                name: "EVK4".into(),
                width: 128,
                height: 96,
            },
            None,
        )
        .unwrap();
        let mut events = Vec::new();
        for ms in 0_u64..320 {
            let phase = 2.0 * std::f64::consts::PI * 20.0 * (ms as f64 / 1000.0);
            let dir = if phase.cos() >= 0.0 { 1_i32 } else { -1_i32 };
            let base_x = 44 + ((phase.sin() * 8.0).round() as i32);
            for step in 0_i32..4 {
                let t_us = 1_000_000 + ms * 1_000 + (step as u64) * 200;
                for dy in 0_i32..24 {
                    let x = (base_x + step * dir).clamp(2, 125) as u16;
                    let y = (36 + dy) as u16;
                    events.push(NativeEvent {
                        t_us,
                        x,
                        y,
                        on: (dy + step) % 2 == 0,
                    });
                }
            }
        }
        recorder
            .submit(Arc::new(NativeBatch {
                events,
                triggers: vec![NativeTrigger {
                    t_us: 1_120_000,
                    id: 0,
                    rising: false,
                }],
                sensor_clock_us: 1_320_000,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();

        let summary = run_to_rrd(&source, &output, DisplayCoverage::default()).unwrap();
        assert!(summary.events_seen > 10_000);
        let chunks = decode(&output);
        for entity in [
            "/kinematics/flow_field/surface",
            "/kinematics/flow_field/vectors",
            "/kinematics/flow_field/roi_box",
            "/kinematics/spatial/distribution",
            "/kinematics/spatial/roi_box",
            "/kinematics/rates/total_khz",
            "/kinematics/rates/same_pol_khz",
            "/kinematics/velocity/speed_px_per_ms",
            "/kinematics/velocity/signed_axis_px_per_ms",
            "/kinematics/derivatives/rate_deriv_khz_per_ms",
            "/kinematics/kinematic_deriv/flow_accel_px_per_ms2",
            "/kinematics/kinematic_deriv/boiling_rate_per_ms",
            "/kinematics/frames_vs_events/fps30",
            "/kinematics/frames_vs_events/fps100",
            "/kinematics/frames_vs_events/event_native/surface",
            "/kinematics/frames_vs_events/collapse/axes",
            "/kinematics/frames_vs_events/collapse/points",
            "/kinematics/frames_vs_events/summary",
            "/kinematics/spectrum/unsigned/image",
            "/kinematics/spectrum/unsigned/cursor",
            "/kinematics/spectrum/unsigned/triggers",
            "/kinematics/spectrum/signed/image",
            "/kinematics/spectrum/signed/cursor",
            "/kinematics/spectrum/signed/triggers",
            "/kinematics/motion/frequency/signed_f0_hz",
            "/kinematics/motion/frequency/unsigned_f_hz",
            "/kinematics/motion/amplitude/displacement_px",
            "/kinematics/motion/amplitude/displacement_env_px",
            "/kinematics/motion/modes/coherence_r",
            "/kinematics/motion/modes/boiling_index",
            "/kinematics/motion/modes/vibration_ratio",
            "/kinematics/motion/field_ops/divergence_per_ms",
            "/kinematics/motion/field_ops/curl_per_ms",
            "/kinematics/motion/summary",
        ] {
            assert!(
                chunks
                    .iter()
                    .any(|chunk| chunk.entity_path().to_string() == entity),
                "missing kinematics entity {entity}"
            );
        }
        let motion_summary = text(&chunks, "kinematics/motion/summary");
        assert!(motion_summary.contains("bin=1000 us"), "{motion_summary}");
        assert!(motion_summary.contains("triggers=1"), "{motion_summary}");
        assert!(
            motion_summary.contains("Evidence boundary: optical speckle kinematics only"),
            "{motion_summary}"
        );
        let frames_summary = text(&chunks, "kinematics/frames_vs_events/summary");
        assert!(frames_summary.contains("1ms="), "{frames_summary}");
        assert!(frames_summary.contains("33ms="), "{frames_summary}");
    }

    #[test]
    fn roi_out_of_bounds_fails_visibly_and_empty_roi_interval_omits_sensor_timeline() {
        let scratch = Scratch::new();
        let source = scratch.0.join("roi-bounds.mcap");
        fixture(&source, 8, false);

        let out_of_bounds = run_to_rrd(
            &source,
            &scratch.0.join("oob.rrd"),
            DisplayCoverage {
                start_us: 1_000_000,
                end_us_exclusive: 1_000_100,
                stride: 1,
                roi: Some(SpatialRoi::new(0, 0, 5, 3).unwrap()),
                compare_roi: None,
                anchor_us: None,
            },
        )
        .unwrap_err();
        assert!(
            out_of_bounds.contains("exceeds recorded sensor geometry"),
            "{out_of_bounds}"
        );

        let empty_output = scratch.0.join("empty-roi.rrd");
        let summary = run_to_rrd(
            &source,
            &empty_output,
            DisplayCoverage {
                start_us: 1,
                end_us_exclusive: 2,
                stride: 1,
                roi: Some(SpatialRoi::new(0, 0, 2, 2).unwrap()),
                compare_roi: None,
                anchor_us: None,
            },
        )
        .unwrap();
        assert_eq!(summary.events_displayed, 0);
        let chunks = decode(&empty_output);
        assert!(text(&chunks, "roi/status").contains("no events or triggers"));
        assert!(
            !chunks
                .iter()
                .any(|chunk| chunk.timelines().contains_key(&SENSOR_TIMELINE.into()))
        );
    }

    #[test]
    fn default_open_in_rerun_populates_roi_across_entire_recording_timeline() {
        let scratch = Scratch::new();
        let source = scratch.0.join("auto-roi-full-timeline.mcap");
        let output = scratch.0.join("auto-roi-full-timeline.rrd");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                serial: "TEST".into(),
                name: "EVK4".into(),
                width: 128,
                height: 96,
            },
            None,
        )
        .unwrap();
        let mut events = Vec::new();
        for step in 0_u64..400 {
            let t_us = 1_000_000 + step * 7_500;
            events.push(NativeEvent {
                t_us,
                x: 48 + (step % 32) as u16,
                y: 32 + ((step / 2) % 32) as u16,
                on: step % 2 == 0,
            });
            events.push(NativeEvent {
                t_us: t_us + 500,
                x: 12 + (step % 32) as u16,
                y: 9 + ((step / 2) % 32) as u16,
                on: step % 3 == 0,
            });
        }
        recorder
            .submit(Arc::new(NativeBatch {
                events,
                triggers: vec![
                    NativeTrigger {
                        t_us: 1_200_000,
                        id: 0,
                        rising: false,
                    },
                    NativeTrigger {
                        t_us: 3_500_000,
                        id: 0,
                        rising: true,
                    },
                ],
                sensor_clock_us: 4_000_000,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();

        let summary = run_to_rrd(&source, &output, DisplayCoverage::default()).unwrap();
        assert!(summary.events_displayed > 0);
        let chunks = decode(&output);
        for entity in [
            "/roi/context/activity",
            "/roi/context/boxes",
            "/roi/status",
            "/roi/primary/cube/events",
            "/roi/primary/cube/events/on",
            "/roi/primary/cube/events/off",
            "/roi/primary/cube/events/time_rings",
            "/roi/primary/cube/events/trigger_planes",
            "/roi/primary/cube/cursor_plane/frame",
            "/roi/primary/kymograph/x_time/image",
            "/roi/primary/raster/on",
            "/roi/primary/rates/total",
            "/roi/compare/cube/events/on",
            "/roi/compare/kymograph/x_time/image",
            "/roi/compare/rates/total",
        ] {
            assert!(
                chunks
                    .iter()
                    .any(|chunk| chunk.entity_path().to_string() == entity),
                "missing full-timeline auto-ROI entity {entity}"
            );
        }
        let status = text(&chunks, "roi/status");
        assert!(status.contains("seen=400, displayed=400"), "{status}");
        assert!(status.contains("triggers_in_interval=2"), "{status}");
        assert!(status.contains("stride=1"), "{status}");
    }
}
