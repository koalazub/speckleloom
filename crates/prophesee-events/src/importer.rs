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
use native_stream_types::MAX_NATIVE_BATCH_EVENTS;
use rerun::{
    Color, Points2D, Points3D, RecordingStream, RecordingStreamBuilder, TextLog, TimeColumn,
    blueprint::{
        Blueprint, ContainerLike, Horizontal, Spatial2DView, Spatial3DView, Tabs, TensorView,
        TextLogView, TimePanel, TimeSeriesView, Vertical,
    },
    external::re_log_types::{EntityPath, TimeCell},
    log::{ChunkBatcherConfig, LogMsg},
};
use sha2::{Digest, Sha256};

use super::observation_scan::{BatchCache, BatchKind, BatchSummary, ScanVisitor, SensorInterval};
use super::viewer_control::{SENSOR_MICROSECONDS, SENSOR_TIMELINE, ViewerConnection};
use super::visuals::{DEFAULT_VISUAL_SOFT_BUDGET_BYTES, EventVisualizer, VisualClock, VisualPlan};
use super::{
    NativeEvent, NativeTrigger, ScanContext, SensorRecord, file_identity, scan_mcap_visiting,
    verify_input_unchanged,
};

mod display;

const BATCH_ROWS: usize = 2048;
const EVENT_BATCH_ROWS: usize = 8192;
const RAW_EVENT_BIN_US: u64 = 5_000;
const MAX_RAW_POINTS_PER_BIN: usize = 8192;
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
}

impl Default for DisplayCoverage {
    fn default() -> Self {
        Self {
            start_us: 0,
            end_us_exclusive: u128::from(u64::MAX) + 1,
            stride: OVERVIEW_STRIDE,
        }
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
        Ok(self)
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

struct ObservationWriter {
    rec: RecordingStream,
    coverage: DisplayCoverage,
    events: Vec<NativeEvent>,
    raw_bin_index: Option<u64>,
    raw_bin_clipped: bool,
    raw_bins_clipped: u64,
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
    first_flushed: bool,
    visual_duration_us: u64,
    visuals: Option<EventVisualizer>,
    visuals_attempted: bool,
    descriptive: display::DescriptiveViews,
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
        self.ensure_visuals(context.geometry)?;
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
                if self.coverage.contains(event.t_us)
                    && let Some(visuals) = self.visuals.as_mut()
                {
                    visuals.receive_event(&self.rec, event)?;
                }
                self.origin_us.get_or_insert(event.t_us);
                let polarity = usize::from(event.on);
                let index = self.polarity_seen[polarity];
                self.polarity_seen[polarity] += 1;
                self.seen += 1;
                if self.coverage.contains(event.t_us) && index.is_multiple_of(self.coverage.stride)
                {
                    if self.polarity_displayed[polarity] + self.polarity_buffered[polarity]
                        >= MAX_DISPLAYED_EVENTS_PER_POLARITY
                    {
                        return Err(format!(
                            "Displayed coverage exceeds the {MAX_DISPLAYED_EVENTS_PER_POLARITY}-event capacity per polarity at stride {}. Increase the stride or narrow the interval; the original MCAP is unchanged and this observation is incomplete.",
                            self.coverage.stride
                        ));
                    }
                    let bin = event.t_us / RAW_EVENT_BIN_US;
                    if self.raw_bin_index.is_some_and(|current| current != bin) {
                        self.flush_events()?;
                    }
                    self.raw_bin_index = Some(bin);
                    if self.events.len() < MAX_RAW_POINTS_PER_BIN {
                        self.polarity_buffered[polarity] += 1;
                        self.events.push(event);
                    } else {
                        self.raw_bin_clipped = true;
                    }
                }
            }
            SensorRecord::Trigger(trigger) => {
                self.origin_us.get_or_insert(trigger.t_us);
                self.trigger_count += 1;
                if self.coverage.contains(trigger.t_us) {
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

    fn ensure_visuals(&mut self, geometry: Option<super::DeviceGeometry>) -> Result<(), String> {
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
        if self.events.is_empty() {
            self.raw_bin_index = None;
            return Ok(());
        }
        let bin_index = self
            .raw_bin_index
            .take()
            .unwrap_or(self.events[0].t_us / RAW_EVENT_BIN_US);
        let bin_start = bin_index.saturating_mul(RAW_EVENT_BIN_US);
        let clear_time = bin_start.saturating_sub(1);
        let origin = self.origin_us.unwrap_or(0);
        let clear_time_micros = i64::try_from(clear_time)
            .map_err(|error| format!("Sensor bin clear exceeds timeline range: {error}"))?;
        let clear_time_nanos = clear_time_micros
            .checked_mul(1000)
            .ok_or_else(|| "Sensor bin clear exceeds duration timeline range".to_owned())?;
        self.rec.set_time(
            SENSOR_MICROSECONDS,
            TimeCell::from_sequence(clear_time_micros),
        );
        self.rec.set_time(
            SENSOR_TIMELINE,
            TimeCell::from_duration_nanos(clear_time_nanos),
        );
        for suffix in ["on", "off"] {
            self.rec
                .log(
                    format!("events/raw/plane/{suffix}"),
                    &Points2D::clear_fields(),
                )
                .map_err(|error| format!("Cannot clear spatial events: {error}"))?;
            self.rec
                .log(
                    format!("events/raw/xy_time/{suffix}"),
                    &Points3D::clear_fields(),
                )
                .map_err(|error| format!("Cannot clear spatiotemporal events: {error}"))?;
        }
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
                .with_radii(std::iter::repeat_n(1.0_f32, count))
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
                        ((i128::from(event.t_us) - i128::from(origin)) as f64 / 1000.0) as f32,
                    ]
                }))
                .with_colors(std::iter::repeat_n(color, count))
                .with_radii(std::iter::repeat_n(1.0_f32, count))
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
        self.displayed += self.events.len() as u64;
        self.polarity_buffered = [0; 2];
        self.events.clear();
        if self.raw_bin_clipped {
            self.raw_bins_clipped = self.raw_bins_clipped.saturating_add(1);
            self.raw_bin_clipped = false;
        }
        self.flush_first()
    }

    fn flush_triggers(&mut self) -> Result<(), String> {
        if self.triggers.is_empty() {
            return Ok(());
        }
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
                times(self.triggers.iter().map(|edge| edge.t_us))?,
                columns,
            )
            .map_err(|error| format!("Cannot stream recorded trigger edges: {error}"))?;
        self.triggers_displayed += self.triggers.len() as u64;
        self.triggers.clear();
        self.flush_first()
    }

    fn flush_first(&mut self) -> Result<(), String> {
        if !self.first_flushed {
            self.rec
                .flush_with_timeout(Duration::from_secs(5))
                .map_err(|error| format!("Cannot flush initial observations: {error}"))?;
            self.first_flushed = true;
        }
        Ok(())
    }
}

fn send_blueprint(rec: &RecordingStream) -> Result<(), String> {
    use rerun::datatypes::{TimeRange, TimeRangeBoundary};
    use rerun::external::re_sdk_types::blueprint::{
        archetypes::VisibleTimeRanges, components::VisibleTimeRange,
    };
    let application_id = rec
        .store_info()
        .ok_or_else(|| "Observation recording is unavailable for its blueprint.".to_owned())?
        .application_id()
        .clone();
    let plane: ContainerLike = Spatial2DView::new("Raw events · ON orange · OFF cyan")
        .with_origin("events/raw/plane")
        .with_contents(["events/raw/plane/**"])
        .into();
    let space_time: ContainerLike = Spatial3DView::new("Space-time · z in milliseconds")
        .with_origin("events/raw/xy_time")
        .with_contents(["events/raw/xy_time/**"])
        .into();
    let paths: [EntityPath; 2] = [&plane, &space_time].map(|view| match view {
        ContainerLike::View(view) => view.blueprint_path(),
        _ => unreachable!(),
    });
    let overview = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Activity · events/cell/50 ms")
                .with_origin("events/inspection/activity")
                .into(),
            Spatial2DView::new("Last-event age · ms")
                .with_origin("events/inspection/age_ms")
                .into(),
        ])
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
    let voxel = Vertical::new([
        Horizontal::new([
            Spatial3DView::new("Spatiotemporal voxel volume · z is time-bin index")
                .with_origin("events/voxel/map")
                .into(),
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
    let triggers = Vertical::new([
        Spatial3DView::new("Trigger-aligned XY-time windows · montage separated along Y")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into(),
        TextLogView::new("Trigger window completeness, clipping and montage offset")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into(),
    ])
    .with_name("Trigger windows");
    let limits: ContainerLike = Vertical::new([
        TextLogView::new("Visual entity layout, formulas and sampling limits")
            .with_origin("events/visuals/info")
            .into(),
        TextLogView::new("Visual sampling, budgets, omissions and final status")
            .with_origin("events/visuals/status")
            .into(),
        TextLogView::new("Descriptive display and inspection limits")
            .with_origin("recording/display")
            .into(),
    ])
    .with_name("Limits")
    .into();
    let details = TextLogView::new("Recording details")
        .with_origin("recording")
        .with_contents(["recording/**"]);
    let blueprint = Blueprint::new(Tabs::new([
        overview.into(),
        raw.into(),
        polarity.into(),
        timing.into(),
        frames.into(),
        surface.into(),
        voxel.into(),
        maps.into(),
        triggers.into(),
        limits,
        details.into(),
    ]))
    .with_auto_layout(false)
    .with_auto_views(false)
    .with_time_panel(TimePanel::new().with_timeline(SENSOR_TIMELINE));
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
    let range = VisibleTimeRanges::new([VisibleTimeRange(rerun::datatypes::VisibleTimeRange {
        timeline: SENSOR_TIMELINE.into(),
        range: TimeRange {
            start: TimeRangeBoundary::Infinite,
            end: TimeRangeBoundary::Infinite,
        },
    })]);
    for path in paths {
        properties
            .log_static(format!("{path}/VisibleTimeRanges"), &range)
            .map_err(|error| format!("Cannot set coordinated temporal queries: {error}"))?;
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
    let visual_duration_us = coverage_duration_us(coverage)
        .or_else(|| source_statistics(input).and_then(|value| value.duration_us))
        .unwrap_or(0);
    send_blueprint(&rec)?;
    display::DescriptiveViews::configure(&rec)?;
    rec.log_static("recording/source", &TextLog::new(format!(
        "Original MCAP: {}\nViewer-owned incremental importer. No Capture preview stream or intermediate recording. Display interval [{}, {}), event stride {} per polarity. Stride 1 is exact selected coverage; larger strides sample uniformly across the whole interval, never an initial prefix. The default whole-recording stride increases above 256 when the validated event total would exceed the display capacity. Displayed rows are capped at {MAX_DISPLAYED_EVENTS_PER_POLARITY} events per polarity and {MAX_DISPLAYED_TRIGGER_EDGES} trigger edges; exceeding capacity fails visibly and requires a narrower interval or larger stride. ON is orange, OFF is cyan. Both views share absolute sensor_time in seconds and exact sensor_time_us. Raw event plane and space-time views are logged as {RAW_EVENT_BIN_US} µs time bins spanning the full validated display interval; each bin contains its sampled points under the selected stride; inspection images remain cursor-selected. The activity map is log-scaled grayscale for display; exact per-window counts remain in events/inspection/counts. Inspection images use a bounded frame cadence so long recordings keep a bounded number of image chunks. X/Y/time z is relative milliseconds, not depth. The Viewer has a 512 MB display-memory limit and may evict older displayed data; the original source remains unchanged. Trigger records are never inferred or joined with events. Integrity is provisional until EOF. Acquisition completion is unknown until completion.pcapmsg is validated; a missing attachment remains legacy_unknown. Physical loading and calibration remain unknown unless present in the original record.", input.display(), coverage.start_us, coverage.end_us_exclusive, coverage.stride)))
        .map_err(|error| format!("Cannot log source provenance: {error}"))?;
    rec.log_static(
        "events/visuals/xy_time_status",
        &TextLog::new(
            "XY-time interpretation: x and y are sensor pixels; z is sensor time relative to the first displayed event in milliseconds. ON is orange, OFF is cyan. The raw plane and space-time views show the full validated display interval under the selected stride; trigger-aligned windows are a separate bounded montage under events/trigger_windows. This view is a derived display sample, not the primary event record.",
        ),
    )
    .map_err(|error| format!("Cannot describe raw XY-time view: {error}"))?;
    rec.flush_with_timeout(Duration::from_secs(5))
        .map_err(|error| format!("Cannot flush initial source information: {error}"))?;
    let mut writer = ObservationWriter {
        rec,
        coverage,
        events: Vec::with_capacity(EVENT_BATCH_ROWS),
        raw_bin_index: None,
        raw_bin_clipped: false,
        raw_bins_clipped: 0,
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
        first_flushed: false,
        visual_duration_us,
        visuals: None,
        visuals_attempted: false,
        descriptive: display::DescriptiveViews::new(
            coverage,
            image_interval_us(visual_duration_us),
        ),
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
                "Complete source scan. {} original events; {} displayed. {} recorded trigger edges; {} displayed. Trigger channel declared: {}. Geometry: {geometry}. Source SHA-256: {}. Original MCAP unchanged. Available CRCs checked; absent CRCs are not verification. Raw point views use {RAW_EVENT_BIN_US} µs time bins; {} bins exceeded the {MAX_RAW_POINTS_PER_BIN}-point cap. {}",
                scan.stats.events.count,
                writer.displayed,
                scan.stats.triggers.count,
                writer.triggers_displayed,
                scan.context.trigger_channel_declared,
                super::hex_digest(&scan.source_sha256),
                writer.raw_bins_clipped,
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
        .env_remove("PROPHESEE_EVENTS_PROGRESS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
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
                chunk
                    .entity_path()
                    .to_string()
                    .starts_with("/events/raw/xy_time/")
            })
            .map(|chunk| {
                (0..chunk.num_rows())
                    .map(|row| {
                        chunk
                            .component_batch::<rerun::components::Position3D>(
                                Points3D::descriptor_positions().component,
                                row,
                            )
                            .unwrap()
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
        use rerun::datatypes::TimeRangeBoundary;
        use rerun::external::re_sdk_types::blueprint::{
            archetypes::VisibleTimeRanges, components::VisibleTimeRange,
        };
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
            assert_eq!(ranges[0].0.range.start, TimeRangeBoundary::Infinite);
            assert_eq!(ranges[0].0.range.end, TimeRangeBoundary::Infinite);
        }
        assert!(
            text(&chunks, "triggers/raw/edges").contains("sensor_time_us=1000001 id=7 rising=true")
        );
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
        assert!(text(&chunks, "recording/integrity").contains("Complete source scan"));
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| chunk
                    .entity_path()
                    .to_string()
                    .ends_with("/VisibleTimeRanges"))
                .count(),
            2
        );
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
        };
        assert_eq!(capacity_safe_overview(&source, selected), selected);
        let bounded_overview = DisplayCoverage {
            start_us: 1_000_000,
            end_us_exclusive: 2_000_000,
            stride: OVERVIEW_STRIDE,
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
}
