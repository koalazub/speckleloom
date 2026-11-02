use std::{
    ffi::OsString,
    fs::{self, File},
    io::Read,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rerun::{
    Color, Points2D, Points3D, RecordingStream, RecordingStreamBuilder, TextLog, TimeColumn,
    blueprint::{
        Blueprint, ContainerLike, Horizontal, Spatial2DView, Spatial3DView, Tabs, TextLogView,
        TimePanel, TimeSeriesView, Vertical,
    },
    external::re_log_types::{EntityPath, LogMsg},
    log::ChunkBatcherConfig,
};
use sha2::{Digest, Sha256};

use super::viewer_control::{SENSOR_MICROSECONDS, SENSOR_TIMELINE, ViewerConnection};
use super::{
    NativeEvent, NativeTrigger, ScanContext, SensorRecord, file_identity, scan_mcap_with_context,
    verify_input_unchanged,
};

mod display;

const BATCH_ROWS: usize = 2048;
const PIPELINE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_DISPLAYED_EVENTS_PER_POLARITY: u64 = 1_000_000;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceSummary {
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
    triggers: Vec<NativeTrigger>,
    seen: u64,
    polarity_seen: [u64; 2],
    polarity_displayed: [u64; 2],
    polarity_buffered: [u64; 2],
    displayed: u64,
    trigger_count: u64,
    triggers_displayed: u64,
    origin_us: Option<u64>,
    first_flushed: bool,
    descriptive: display::DescriptiveViews,
}

impl ObservationWriter {
    fn receive(&mut self, record: SensorRecord, context: ScanContext) -> Result<(), String> {
        match record {
            SensorRecord::Event(event) => {
                self.descriptive
                    .receive(&self.rec, event, context.geometry)?;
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
                    self.polarity_buffered[polarity] += 1;
                    self.events.push(event);
                    if !self.first_flushed || self.events.len() >= BATCH_ROWS {
                        self.flush_events()?;
                    }
                }
            }
            SensorRecord::Trigger(trigger) => {
                self.origin_us.get_or_insert(trigger.t_us);
                self.trigger_count += 1;
                if self.coverage.contains(trigger.t_us) {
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

    fn flush_events(&mut self) -> Result<(), String> {
        if self.events.is_empty() {
            return Ok(());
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
            let origin = self.origin_us.unwrap_or(0);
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
    use rerun::datatypes::{TimeInt, TimeRange, TimeRangeBoundary};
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
    let raw = Horizontal::new([plane, space_time]).with_name("Raw events");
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
    let details = TextLogView::new("Recording details")
        .with_origin("recording")
        .with_contents(["recording/**"]);
    let blueprint = Blueprint::new(Tabs::new([
        overview.into(),
        raw.into(),
        polarity.into(),
        timing.into(),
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
            start: TimeRangeBoundary::CursorRelative(TimeInt::from(
                -(display::WINDOW_US as i64) * 1000,
            )),
            end: TimeRangeBoundary::CursorRelative(TimeInt::from(0)),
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

fn stream_source_while(
    input: &Path,
    rec: RecordingStream,
    coverage: DisplayCoverage,
    mut viewer_alive: impl FnMut() -> bool,
) -> Result<SourceSummary, String> {
    let coverage = coverage.validate()?;
    let mut file =
        File::open(input).map_err(|error| format!("Cannot open original MCAP: {error}"))?;
    let identity = file_identity(
        &file
            .metadata()
            .map_err(|error| format!("Cannot inspect original MCAP: {error}"))?,
    );
    send_blueprint(&rec)?;
    display::DescriptiveViews::configure(&rec)?;
    rec.log_static("recording/source", &TextLog::new(format!(
        "Original MCAP: {}\nViewer-owned incremental importer. No Capture preview stream or intermediate recording. Display interval [{}, {}), event stride {} per polarity. Stride 1 is exact selected coverage; larger strides sample uniformly across the whole interval, never an initial prefix. Displayed rows are capped at {MAX_DISPLAYED_EVENTS_PER_POLARITY} events per polarity and {MAX_DISPLAYED_TRIGGER_EDGES} trigger edges; exceeding capacity fails visibly and requires a narrower interval or larger stride. ON is orange, OFF is cyan. Both views share absolute sensor_time in seconds and exact sensor_time_us. Spatial trails use a display-only 50 ms cursor window that selects logged event-time rows; it does not sum snapshots. X/Y/time z is relative milliseconds, not depth. The Viewer has a 512 MB display-memory limit and may evict older displayed data; the original source remains complete. Trigger records are never inferred or joined with events. Integrity is provisional until EOF. Physical loading and calibration remain unknown unless present in the original record.", input.display(), coverage.start_us, coverage.end_us_exclusive, coverage.stride)))
        .map_err(|error| format!("Cannot log source provenance: {error}"))?;
    rec.flush_with_timeout(Duration::from_secs(5))
        .map_err(|error| format!("Cannot flush initial source information: {error}"))?;
    let mut writer = ObservationWriter {
        rec,
        coverage,
        events: Vec::with_capacity(BATCH_ROWS),
        triggers: Vec::with_capacity(BATCH_ROWS),
        seen: 0,
        polarity_seen: [0; 2],
        polarity_displayed: [0; 2],
        polarity_buffered: [0; 2],
        displayed: 0,
        trigger_count: 0,
        triggers_displayed: 0,
        origin_us: None,
        first_flushed: false,
        descriptive: display::DescriptiveViews::new(coverage),
    };
    let mut remaining_before_owner_check = 0;
    let result = scan_mcap_with_context(
        &mut file,
        &mut |record, context| {
            if remaining_before_owner_check == 0 {
                if !viewer_alive() {
                    return Err("The owning Rerun Viewer closed; source decoding stopped.".into());
                }
                remaining_before_owner_check = BATCH_ROWS;
            }
            remaining_before_owner_check -= 1;
            writer.receive(record, context)
        },
        "observe",
    );
    writer.flush_events()?;
    writer.flush_triggers()?;
    writer.descriptive.finish(&writer.rec)?;
    let confirmation = result.and_then(|scan| {
        verify_input_unchanged(input, &file, &identity)?;
        Ok(scan)
    });
    let status = match &confirmation {
        Ok(scan) => {
            let geometry = scan.context.geometry.map_or_else(
                || "unknown".to_owned(),
                |geometry| format!("{}×{}", geometry.width, geometry.height),
            );
            format!(
                "Complete source scan. {} original events; {} displayed. {} recorded trigger edges; {} displayed. Trigger channel declared: {}. Geometry: {geometry}. Source SHA-256: {}. Original MCAP unchanged. Available CRCs checked; absent CRCs are not verification.",
                scan.stats.events.count,
                writer.displayed,
                scan.stats.triggers.count,
                writer.triggers_displayed,
                scan.context.trigger_channel_declared,
                super::hex_digest(&scan.source_sha256)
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
    confirmation.map(|scan| SourceSummary {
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
                Ok(state)
                    if state.recordings.iter().any(|recording| {
                        recording.store_id.as_ref().is_some_and(|store| {
                            store
                                .application_id
                                .as_ref()
                                .is_some_and(|application| application.id == source_id)
                        })
                    }) =>
                {
                    break Ok(());
                }
                Ok(_) => {}
                Err(_) => connection = None,
            }
        }
        if Instant::now() >= deadline {
            break Err("Rerun did not acknowledge the original source within its startup deadline. No event-view or playback-link success is claimed.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if let Err(error) = ready {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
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
        super::rrd_output::RrdOutput::create(output, super::analysis::MAX_RRD_BYTES)?;
    let rec = RecordingStreamBuilder::new("prophesee_observation")
        .batcher_config(ChunkBatcherConfig {
            flush_num_bytes: 1024 * 1024,
            max_bytes_in_flight: PIPELINE_BYTES,
            ..ChunkBatcherConfig::DEFAULT
        })
        .save(reservation.path())
        .map_err(|error| format!("Cannot create observation RRD: {error}"))?;
    let summary = stream_source(input, rec, coverage)?;
    reservation.commit()?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_recording::NativeRecorder;
    use native_stream_types::{NativeBatch, NativeDeviceInfo};
    use std::{
        fs,
        io::BufReader,
        sync::Arc,
        time::{Instant, SystemTime, UNIX_EPOCH},
    };

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root =
                PathBuf::from(std::env::var_os("TMPDIR").expect("session scratch directory"));
            let path = root.join(format!(
                "prophesee-importer-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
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
            .chunks_exact(8)
            .map(|bytes| u64::from_ne_bytes(bytes.try_into().unwrap()))
            .collect::<Vec<_>>();
        let mut expected = vec![0_u64; 12];
        let mut last = [None; 12];
        for index in 0..display::WINDOW_US {
            let cell = (index % 3 * 4 + index % 4) as usize;
            expected[cell] += 1;
            last[cell] = Some(index);
        }
        assert_eq!(actual, expected);
        let ages = images(&chunks, "events/inspection/age_ms");
        let age_pixels = &ages
            .iter()
            .find(|row| row.0 == first_complete_time)
            .unwrap()
            .1;
        let actual_age = age_pixels
            .chunks_exact(4)
            .map(|bytes| f32::from_ne_bytes(bytes.try_into().unwrap()))
            .collect::<Vec<_>>();
        let expected_age =
            last.map(|index| (display::WINDOW_US - 1 - index.unwrap()) as f32 / 1000.0);
        assert_eq!(actual_age, expected_age);
        assert!(text(&chunks, "recording/display").contains("Counts include every decoded event"));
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
            .chunks_exact(4)
            .map(|bytes| f32::from_ne_bytes(bytes.try_into().unwrap()))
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
            .map(|chunk| chunk.num_rows())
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
        use rerun::datatypes::{TimeInt, TimeRangeBoundary};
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
            assert_eq!(
                ranges[0].0.range.start,
                TimeRangeBoundary::CursorRelative(TimeInt::from(-50_000_000))
            );
            assert_eq!(
                ranges[0].0.range.end,
                TimeRangeBoundary::CursorRelative(TimeInt::from(0))
            );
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
        assert_eq!(
            points(&chunks, "events/raw/plane/on").len()
                + points(&chunks, "events/raw/plane/off").len(),
            BATCH_ROWS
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
        assert_eq!(MAX_DISPLAYED_EVENTS_PER_POLARITY, 1_000_000);
        assert_eq!(MAX_DISPLAYED_TRIGGER_EDGES, 100_000);
        assert_eq!(OVERVIEW_STRIDE, 256);
        assert!(BATCH_ROWS * std::mem::size_of::<NativeEvent>() <= 64 * 1024);
        assert!(BATCH_ROWS * std::mem::size_of::<NativeTrigger>() <= 64 * 1024);
    }
}
