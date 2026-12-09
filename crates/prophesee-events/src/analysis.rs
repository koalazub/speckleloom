use std::{
    collections::{BTreeMap, BinaryHeap, VecDeque},
    fs::File,
    io::Write,
    mem::size_of,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rerun::{
    Color, LineStrips3D, Points2D, Points3D, RecordingStream, RecordingStreamBuilder, Scalars,
    TextLog, ViewCoordinates,
    blueprint::{
        Blueprint, ContainerLike, Horizontal, Spatial2DView, Spatial3DView, Tabs, TensorView,
        TextLogView, TimeSeriesView, Vertical,
    },
    log::ChunkBatcherConfig,
    sink::GrpcSink,
};

use super::rrd_output::RrdOutput;
use super::signals::{SignalAccumulator, SignalConfig};
use super::signals_view::{log_signal_frame, log_signal_static};
use super::visuals::{
    DEFAULT_VISUAL_SOFT_BUDGET_BYTES, EventVisualizer, VisualClock, VisualPlan,
    retained_budget_bytes as visual_retained_budget_bytes,
};
use super::{
    DeviceGeometry, NativeEvent, RecordingStats, ScanContext, ScanResult, SensorRecord,
    file_identity, report_progress, scan_mcap_with_context, scan_mcap_with_progress,
    verify_input_unchanged,
};
use crate::kymograph::{KymographAccumulator, STATUS_ENTITY, X_ENTITY, Y_ENTITY};

const DEFAULT_WINDOW_US: u64 = 10_000;
const DEFAULT_XY_SLAB_US: u64 = 400_000;
const MAX_ANALYSIS_PIXELS: usize = 1_000_000;
const MAX_WINDOW_EVENTS: usize = 200_000;
const MAX_PENDING_ANALYSIS_RECORDS: usize = 400_000;
const MAX_PENDING_ANALYSIS_BYTES: usize = 64 * 1024 * 1024;
const MAX_CELL_POINTS: usize = 4096;
const MAX_XY_POINTS: usize = 4096;
const MAX_SNAPSHOTS: u64 = 250_000;
pub const MAX_RRD_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_SPATIAL_SOFT_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SPATIAL_FRAMES: u64 = 120;
const MIN_SPATIAL_CADENCE_US: u64 = 250_000;
const MAX_SPATIAL_POINTS_PER_RECORDING: u64 = 2_000_000;
const SPATIAL_POINT_FANOUT: u64 = 8;
const SPATIAL_ESTIMATED_POINT_BYTES: u64 = 96;
const SPATIAL_WATERMARK_CHECK_FRAMES: u64 = 8;
const SPATIAL_SCRATCH_BYTES: u64 = 2 * 1024 * 1024;
const RRD_FINALIZATION_RESERVE_BYTES: u64 = 32 * 1024 * 1024;
const NO_CELL_SLOT: u32 = u32::MAX;
const RERUN_PIPELINE_BYTES: u64 = 16 * 1024 * 1024;
const TIMELINE: &str = "sensor_time_rel_us";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalysisConfig {
    pub window_us: u64,
    pub xy_time_enabled: bool,
    pub xy_slab_us: u64,
    pub spatial_soft_budget_bytes: u64,
    pub visual_soft_budget_bytes: u64,
    pub signal: SignalConfig,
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
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalysisSummary {
    pub recording_completion_status: &'static str,
    pub output: Option<PathBuf>,
    pub source_sha256: String,
    pub origin_sensor_us: Option<u64>,
    pub final_sensor_us: Option<u64>,
    pub event_count: u64,
    pub trigger_count: u64,
    pub logged_windows: u64,
    pub skipped_empty_windows: u64,
    pub partial_windows: u64,
    pub spatial_cadence_us: u64,
    pub spatial_frames_planned_max: u64,
    pub spatial_frames_logged: u64,
    pub spatial_frames_omitted: u64,
    pub spatial_temporal_windows_coalesced: u64,
    pub spatial_points_per_polarity_view: usize,
    pub spatial_points_logged: u64,
    pub spatial_cutoff: Option<String>,
    pub visual_frames_logged: u64,
    pub visual_empty_intervals_skipped: u64,
    pub visual_surface_frames_logged: u64,
    pub visual_map_frames_logged: u64,
    pub visual_voxel_frames_logged: u64,
    pub visual_trigger_windows_logged: u64,
    pub visual_trigger_windows_skipped: u64,
    pub visual_estimated_bytes: u64,
    pub visual_cutoff: Option<String>,
    pub xy_status: String,
    pub xy_raw_events: Option<u64>,
    pub xy_sampled_events: Option<usize>,
    pub output_bytes: u64,
    pub retained_budget_bytes: u64,
    pub first_sdk_log_ms: Option<u128>,
    pub warm_log_ms: Option<u128>,
}

#[derive(Clone, Copy, Debug, Default)]
struct CellAge {
    last_on_us: u64,
    last_off_us: u64,
}

#[derive(Clone, Copy, Debug)]
struct SpatialPlan {
    cadence_us: u64,
    frames_planned_max: u64,
    points_per_polarity_view: usize,
}

impl SpatialPlan {
    fn new(
        origin_us: Option<u64>,
        final_sensor_us: Option<u64>,
        soft_budget_bytes: u64,
    ) -> Result<Self, String> {
        let duration_us = match (origin_us, final_sensor_us) {
            (Some(origin), Some(end)) => end.checked_sub(origin).ok_or_else(|| {
                "final sensor timestamp precedes the exact recording origin".to_string()
            })?,
            _ => 0,
        };
        let max_intervals = MAX_SPATIAL_FRAMES.saturating_sub(1).max(1);
        let duration_cadence_us = duration_us.div_ceil(max_intervals);
        let cadence_us = MIN_SPATIAL_CADENCE_US.max(duration_cadence_us).max(1);
        let frames_planned_max = if origin_us.is_some() && final_sensor_us.is_some() {
            duration_us.div_ceil(cadence_us) + 1
        } else {
            0
        };
        let frames_for_budget = frames_planned_max.max(1);
        let point_byte_budget = (soft_budget_bytes
            / frames_for_budget
            / SPATIAL_POINT_FANOUT
            / SPATIAL_ESTIMATED_POINT_BYTES)
            .max(1);
        let cumulative_point_budget =
            (MAX_SPATIAL_POINTS_PER_RECORDING / frames_for_budget / SPATIAL_POINT_FANOUT).max(1);
        let points_per_polarity_view = usize::try_from(
            point_byte_budget
                .min(cumulative_point_budget)
                .min((MAX_CELL_POINTS / 2) as u64),
        )
        .unwrap_or(MAX_CELL_POINTS / 2);
        Ok(Self {
            cadence_us,
            frames_planned_max,
            points_per_polarity_view,
        })
    }
}

struct CellIndexSet {
    slots: Vec<u32>,
    indices: Vec<u32>,
}

impl CellIndexSet {
    fn new(pixels: usize) -> Self {
        Self {
            slots: vec![NO_CELL_SLOT; pixels],
            indices: Vec::with_capacity(pixels),
        }
    }

    fn insert(&mut self, index: usize) -> Result<(), String> {
        if self.slots[index] != NO_CELL_SLOT {
            return Ok(());
        }
        let index_u32 = u32::try_from(index)
            .map_err(|error| format!("sensor cell index exceeds uint32: {error}"))?;
        let slot = u32::try_from(self.indices.len())
            .map_err(|error| format!("sensor cell index set exceeds uint32: {error}"))?;
        self.indices.push(index_u32);
        self.slots[index] = slot;
        Ok(())
    }

    fn remove(&mut self, index: usize) {
        let slot = self.slots[index];
        if slot == NO_CELL_SLOT {
            return;
        }
        let slot = slot as usize;
        let last = self.indices.pop().expect("active cell index exists");
        self.slots[index] = NO_CELL_SLOT;
        if slot < self.indices.len() {
            self.indices[slot] = last;
            self.slots[last as usize] = slot as u32;
        }
    }

    fn len(&self) -> usize {
        self.indices.len()
    }
}

fn sample_cell_indices(
    cells: &CellIndexSet,
    geometry: DeviceGeometry,
    boundary_us: u64,
    on: bool,
    limit: usize,
) -> Vec<usize> {
    let width = geometry.width as usize;
    let mut selected = BinaryHeap::<(u64, u32)>::with_capacity(limit);
    for &index in &cells.indices {
        let index_usize = index as usize;
        let event = NativeEvent {
            t_us: boundary_us,
            x: (index_usize % width) as u16,
            y: (index_usize / width) as u16,
            on,
        };
        let candidate = (sample_priority(event, u64::from(index)), index);
        if selected.len() < limit {
            selected.push(candidate);
        } else if selected.peek().is_some_and(|last| candidate < *last) {
            selected.pop();
            selected.push(candidate);
        }
    }
    let mut indices = selected
        .into_iter()
        .map(|(_, index)| index as usize)
        .collect::<Vec<_>>();
    indices.sort_unstable();
    indices
}

fn make_blueprint(signal_config: SignalConfig, include_kymograph: bool) -> Blueprint {
    let overview = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("ON / OFF activity counts")
                .with_origin("events/activity")
                .into(),
            Spatial2DView::new("Last ON / OFF age; status distinguishes fresh, stale and unseen")
                .with_origin("events/age")
                .into(),
        ])
        .with_name("Activity and event age")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Sensor-time rates; only complete windows publish rates")
                .with_origin("events/temporal/rates")
                .with_contents(["events/temporal/rates/**"])
                .into(),
            TextLogView::new("Window completeness and unavailable-state status")
                .with_origin("events/window/status")
                .into(),
        ])
        .with_name("Rates and coverage")
        .into(),
    ])
    .with_name("Overview");

    let polarity = Horizontal::new([
        Spatial2DView::new("ON events · orange")
            .with_origin("events/activity_on")
            .into(),
        Spatial2DView::new("OFF events · cyan")
            .with_origin("events/activity_off")
            .into(),
    ])
    .with_name("Polarity");

    let age = Horizontal::new([
        Vertical::new([
            Spatial2DView::new("ON last-event age (ms)")
                .with_origin("events/age_on_ms")
                .into(),
            TextLogView::new("ON age coverage: fresh, stale and unseen cells")
                .with_origin("events/age_on_ms/status")
                .into(),
        ])
        .with_name("ON age")
        .into(),
        Vertical::new([
            Spatial2DView::new("OFF last-event age (ms)")
                .with_origin("events/age_off_ms")
                .into(),
            TextLogView::new("OFF age coverage: fresh, stale and unseen cells")
                .with_origin("events/age_off_ms/status")
                .into(),
        ])
        .with_name("OFF age")
        .into(),
    ])
    .with_name("Age");

    let temporal = Vertical::new([
        TimeSeriesView::new("Total / ON / OFF sensor-time event rates (Hz)")
            .with_origin("events/temporal/rates")
            .with_contents(["events/temporal/rates/**"])
            .into(),
        Horizontal::new([
            TimeSeriesView::new("ON / OFF events per window")
                .with_origin("events/window")
                .with_contents(["events/window/on_events", "events/window/off_events"])
                .into(),
            TimeSeriesView::new("Polarity balance: -1 OFF, 0 balanced, +1 ON")
                .with_origin("events/temporal/polarity_balance")
                .into(),
        ])
        .with_name("Counts and polarity balance")
        .into(),
        TextLogView::new("Exact origin, anchors, coverage and partial-window counts")
            .with_origin("analysis/provenance")
            .into(),
    ])
    .with_name("Temporal");

    let signal = Vertical::new([
        Horizontal::new([
            Spatial2DView::new(format!(
                "Polarity balance · {} · {} cells · ON magenta / OFF cyan",
                signal_config.window_text(),
                signal_config.grid_text()
            ))
            .with_origin("signals/field")
            .with_contents(["signals/field/**"])
            .into(),
            Spatial2DView::new("ON−OFF dipole · sensor pixel compass · +x right · +y down")
                .with_origin("signals/dipole")
                .with_contents(["signals/dipole/**"])
                .into(),
        ])
        .with_name("Polarity field and dipole")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Dipole magnitude and angle (px, deg)")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/dipole_magnitude_px",
                    "signals/temporal/dipole_angle_deg",
                ])
                .into(),
            TimeSeriesView::new("Polarity balance (−1 OFF to +1 ON)")
                .with_origin("signals/temporal")
                .with_contents(["signals/temporal/balance"])
                .into(),
            TimeSeriesView::new("Event-cloud centroid, axis and anisotropy")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/centroid_x_px",
                    "signals/temporal/centroid_y_px",
                    "signals/temporal/axis_deg",
                    "signals/temporal/anisotropy",
                ])
                .into(),
        ])
        .with_column_shares([1.0, 0.8, 1.2])
        .with_name("Dipole, balance and shape")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Coverage: complete windows and observed bins")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/coverage_complete",
                    "signals/temporal/observed_bins",
                ])
                .into(),
            TimeSeriesView::new("Polarity-gradient mean (balance per cell)")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/gradient_mean_magnitude",
                    "signals/temporal/gradient_mean_angle_deg",
                ])
                .into(),
        ])
        .with_column_shares([1.0, 1.0])
        .with_name("Coverage and gradient mean")
        .into(),
        TextLogView::new("Signal definitions, coverage and limits")
            .with_origin("signals")
            .with_contents(["signals/info", "signals/status"])
            .into(),
    ])
    .with_name("Signal");

    let xyt = Vertical::new([
        Spatial3DView::new(
            "Trigger-aligned XY-time sample; z is relative milliseconds; ON/OFF split and trigger plane",
        )
        .with_origin("events/xy_time")
        .into(),
        TextLogView::new("XY-time state, trigger anchor and sampling coverage")
            .with_origin("events/xy_time/status")
            .into(),
    ])
    .with_name("XY-time");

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
            Spatial3DView::new("Spatiotemporal voxel volume · x, y px · z ms")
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

    let kymograph = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("x–t event density · columns x · rows time")
                .with_origin(X_ENTITY)
                .into(),
            Spatial2DView::new("y–t event density · columns y · rows time")
                .with_origin(Y_ENTITY)
                .into(),
        ])
        .with_name("x–t and y–t")
        .into(),
        TextLogView::new("Kymograph binning, coverage and limits")
            .with_origin(STATUS_ENTITY)
            .into(),
    ])
    .with_name("Kymograph");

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
        TextLogView::new("Spatial sampling and cutoff status")
            .with_origin("analysis/spatial/status")
            .into(),
    ])
    .with_name("Limits")
    .into();

    let mut detail_tabs: Vec<ContainerLike> =
        vec![signal.into(), polarity.into(), age.into(), temporal.into()];
    if include_kymograph {
        detail_tabs.push(kymograph.into());
    }
    detail_tabs.extend([
        xyt.into(),
        frames.into(),
        surface.into(),
        voxel.into(),
        maps.into(),
        triggers.into(),
        limits,
    ]);
    let details_name = if include_kymograph {
        "Signal / Polarity / Age / Temporal / Kymograph / XY-time / Frames / Surface / Voxel / Maps / Triggers / Limits"
    } else {
        "Signal / Polarity / Age / Temporal / XY-time / Frames / Surface / Voxel / Maps / Triggers / Limits"
    };
    let details = Tabs::new(detail_tabs).with_name(details_name);

    Blueprint::new(Tabs::new([overview.into(), details.into()]).with_name("Event analysis"))
        .with_auto_layout(false)
        .with_auto_views(false)
}

fn status_text(
    rec: &RecordingStream,
    path: &str,
    time_us: i64,
    text: String,
) -> Result<(), String> {
    rec.set_time_sequence(TIMELINE, time_us);
    rec.log(path, &TextLog::new(text))
        .map_err(|error| format!("cannot log Rerun status {path}: {error}"))
}

fn log_scalar(rec: &RecordingStream, path: &str, time_us: i64, value: f64) -> Result<(), String> {
    rec.set_time_sequence(TIMELINE, time_us);
    rec.log(path, &Scalars::new([value]))
        .map_err(|error| format!("cannot log Rerun scalar {path}: {error}"))
}

fn clear_scalar(rec: &RecordingStream, path: &str, time_us: i64) -> Result<(), String> {
    rec.set_time_sequence(TIMELINE, time_us);
    rec.log(path, &Scalars::clear_fields())
        .map_err(|error| format!("cannot clear Rerun scalar {path}: {error}"))
}

fn relative_time(origin_us: u64, sensor_time_us: u64) -> Result<i64, String> {
    let relative = sensor_time_us
        .checked_sub(origin_us)
        .ok_or_else(|| "sensor timestamp precedes the exact recording origin".to_string())?;
    i64::try_from(relative).map_err(|_| {
        format!("relative viewer time {relative} µs exceeds the pinned Rerun sequence range")
    })
}

fn boundary_at_or_after(origin_us: u64, window_us: u64) -> Result<u64, String> {
    let remainder = origin_us % window_us;
    if remainder == 0 {
        Ok(origin_us)
    } else {
        origin_us
            .checked_add(window_us - remainder)
            .ok_or_else(|| "next analysis window exceeds uint64 sensor time".into())
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnalysisMode {
    File,
    LivePreview,
}

impl AnalysisMode {
    fn is_live(self) -> bool {
        matches!(self, Self::LivePreview)
    }

    fn preview_only(self) -> bool {
        matches!(self, Self::LivePreview)
    }

    fn temporal_output_enabled(self) -> bool {
        matches!(self, Self::File)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveDataState {
    Awaiting,
    Flushed,
}

impl LiveDataState {
    fn is_flushed(self) -> bool {
        matches!(self, Self::Flushed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignalPublication {
    AwaitingCompleteWindow,
    Started,
}

impl SignalPublication {
    fn started(self) -> bool {
        matches!(self, Self::Started)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelExpectation {
    Absent,
    Expected,
}

impl ChannelExpectation {
    fn from_present(present: bool) -> Self {
        if present {
            Self::Expected
        } else {
            Self::Absent
        }
    }

    fn expected(self) -> bool {
        matches!(self, Self::Expected)
    }
}

struct AnalysisEngine {
    rec: Option<RecordingStream>,
    reservation: Option<RrdOutput>,
    visuals: Option<EventVisualizer>,
    kymograph: Option<KymographAccumulator>,
    primary_mcap: PathBuf,
    config: AnalysisConfig,
    spatial_plan: SpatialPlan,
    geometry: DeviceGeometry,
    pixels: usize,
    mode: AnalysisMode,
    event_channel: ChannelExpectation,
    trigger_channel: ChannelExpectation,
    event_first_us: Option<u64>,
    trigger_first_us: Option<u64>,
    live_data: LiveDataState,
    origin_us: Option<u64>,
    final_sensor_us: Option<u64>,
    event_watermark: Option<u64>,
    trigger_watermark: Option<u64>,
    pending: BTreeMap<u64, Vec<SensorRecord>>,
    pending_records: usize,
    pending_bytes: usize,
    next_boundary_us: Option<u64>,
    last_boundary_us: Option<u64>,
    window_events: VecDeque<NativeEvent>,
    window_on: Vec<u32>,
    window_off: Vec<u32>,
    window_on_cells: CellIndexSet,
    window_off_cells: CellIndexSet,
    seen_on_cells: CellIndexSet,
    seen_off_cells: CellIndexSet,
    window_on_count: u64,
    window_off_count: u64,
    signals: SignalAccumulator,
    signal_last_log_us: Option<u64>,
    signal_frames_logged: u64,
    signal_frames_incomplete: u64,
    signal_publication: SignalPublication,
    last_event: Vec<CellAge>,
    next_spatial_us: Option<u64>,
    last_spatial_us: Option<u64>,
    spatial_frames_logged: u64,
    spatial_frames_omitted: u64,
    spatial_temporal_windows_coalesced: u64,
    spatial_points_logged: u64,
    spatial_last_observed_rrd_bytes: u64,
    spatial_cutoff_reason: Option<String>,
    xy_anchor: Option<(u64, bool)>,
    xy_final_anchor: Option<(u64, bool)>,
    xy_start_us: Option<u64>,
    xy_end_us: Option<u64>,
    xy_sample: BTreeMap<(u64, u64), NativeEvent>,
    xy_raw_events: u64,
    xy_sample_ordinal: u64,
    trailing_partial_on: u64,
    trailing_partial_off: u64,
    logged_windows: u64,
    skipped_empty_windows: u64,
    partial_windows: u64,
    age_on_fresh: u64,
    age_on_stale: u64,
    age_on_unseen: u64,
    age_off_fresh: u64,
    age_off_stale: u64,
    age_off_unseen: u64,
    first_sdk_log_ms: Option<u128>,
    warm_log_ms: Option<u128>,
    first_log_started: Instant,
    flush_started: Instant,
}

impl AnalysisEngine {
    fn new(
        input: &Path,
        output: &Path,
        stats: &RecordingStats,
        config: AnalysisConfig,
        source_sha256: &str,
    ) -> Result<Self, String> {
        let geometry = stats
            .geometry
            .ok_or_else(|| "MCAP sensor geometry is unavailable".to_string())?;
        let pixels = usize::try_from(geometry.width)
            .ok()
            .and_then(|width| {
                usize::try_from(geometry.height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .ok_or_else(|| "sensor geometry pixel count overflows usize".to_string())?;
        if pixels == 0 || pixels > MAX_ANALYSIS_PIXELS {
            return Err(format!(
                "analysis geometry {}×{} has {pixels} cells; bounded analysis limit is {MAX_ANALYSIS_PIXELS}",
                geometry.width, geometry.height
            ));
        }
        let origin_us = stats
            .events
            .first_us
            .into_iter()
            .chain(stats.triggers.first_us)
            .min();
        let final_sensor_us = stats
            .events
            .last_us
            .into_iter()
            .chain(stats.triggers.last_us)
            .max();
        let kymograph = match (origin_us, final_sensor_us) {
            (Some(origin), Some(final_us)) => Some(KymographAccumulator::new(
                origin,
                final_us,
                geometry.width,
                geometry.height,
            )?),
            _ => None,
        };
        let spatial_plan =
            SpatialPlan::new(origin_us, final_sensor_us, config.spatial_soft_budget_bytes)?;
        let visual_duration_us = match (origin_us, final_sensor_us) {
            (Some(origin), Some(end)) => end.checked_sub(origin).ok_or_else(|| {
                "final sensor timestamp precedes the exact recording origin".to_string()
            })?,
            _ => 0,
        };
        let visual_plan = VisualPlan::new(
            geometry,
            visual_duration_us,
            config.visual_soft_budget_bytes,
        )?;
        let reservation =
            RrdOutput::create(output, MAX_RRD_BYTES).map_err(|error| error.to_string())?;
        let batcher = ChunkBatcherConfig {
            flush_num_bytes: 1024 * 1024,
            max_bytes_in_flight: RERUN_PIPELINE_BYTES,
            ..ChunkBatcherConfig::DEFAULT
        };
        let rec = RecordingStreamBuilder::new("prophesee_event_analysis")
            .with_blueprint(make_blueprint(config.signal, true))
            .batcher_config(batcher)
            .save(reservation.path())
            .map_err(|error| format!("cannot create Rerun FileSink: {error}"))?;
        let next_boundary_us = origin_us
            .map(|origin| boundary_at_or_after(origin, config.window_us))
            .transpose()?;
        let signal = config.signal;
        let mut engine = Self {
            rec: Some(rec),
            reservation: Some(reservation),
            visuals: None,
            kymograph,
            primary_mcap: input.to_path_buf(),
            config,
            spatial_plan,
            geometry,
            pixels,
            mode: AnalysisMode::File,
            event_channel: ChannelExpectation::from_present(stats.events.count > 0),
            trigger_channel: ChannelExpectation::from_present(stats.triggers.count > 0),
            event_first_us: stats.events.first_us,
            trigger_first_us: stats.triggers.first_us,
            live_data: LiveDataState::Flushed,
            origin_us,
            final_sensor_us,
            event_watermark: None,
            trigger_watermark: None,
            pending: BTreeMap::new(),
            pending_records: 0,
            pending_bytes: 0,
            next_boundary_us,
            last_boundary_us: None,
            window_events: VecDeque::new(),
            window_on: vec![0; pixels],
            window_off: vec![0; pixels],
            window_on_cells: CellIndexSet::new(pixels),
            window_off_cells: CellIndexSet::new(pixels),
            seen_on_cells: CellIndexSet::new(pixels),
            seen_off_cells: CellIndexSet::new(pixels),
            window_on_count: 0,
            window_off_count: 0,
            signals: SignalAccumulator::new(geometry.width, geometry.height, signal)?,
            signal_last_log_us: None,
            signal_frames_logged: 0,
            signal_frames_incomplete: 0,
            signal_publication: SignalPublication::AwaitingCompleteWindow,
            last_event: vec![CellAge::default(); pixels],
            next_spatial_us: origin_us,
            last_spatial_us: None,
            spatial_frames_logged: 0,
            spatial_frames_omitted: 0,
            spatial_temporal_windows_coalesced: 0,
            spatial_points_logged: 0,
            spatial_last_observed_rrd_bytes: 0,
            spatial_cutoff_reason: None,
            xy_anchor: None,
            xy_final_anchor: None,
            xy_start_us: None,
            xy_end_us: None,
            xy_sample: BTreeMap::new(),
            xy_raw_events: 0,
            xy_sample_ordinal: 0,
            trailing_partial_on: 0,
            trailing_partial_off: 0,
            logged_windows: 0,
            skipped_empty_windows: 0,
            partial_windows: 0,
            age_on_fresh: 0,
            age_on_stale: 0,
            age_on_unseen: 0,
            age_off_fresh: 0,
            age_off_stale: 0,
            age_off_unseen: 0,
            first_sdk_log_ms: None,
            warm_log_ms: None,
            first_log_started: Instant::now(),
            flush_started: Instant::now(),
        };
        let relative = origin_us.map_or(Ok(0), |origin| relative_time(origin, origin))?;
        let rec = engine.rec.as_ref().expect("Rerun stream initialized");
        log_signal_static(rec, engine.config.signal)?;
        rec.log_static("events/xy_time", &ViewCoordinates::RDF())
            .map_err(|error| format!("cannot set XY-time 3D view coordinates: {error}"))?;
        status_text(
            rec,
            "analysis/provenance",
            relative,
            format!(
                "Native Rust MCAP analysis · primary MCAP {} is read-only · source SHA-256 {source_sha256} · exact uint64 sensor origin {} µs · geometry {}×{} · viewer timeline {TIMELINE} uses relative microseconds · exact temporal window {} µs · derived signal layer {} window in {} bins of {} on a {} grid · derived spatial views sampled every {} µs, at most {} planned frames and {} points per polarity/view/frame · deterministic priority sampling · temporal windows coalesced into spatial cadence · spatial output soft watermark {} bytes ({}-byte point estimate) · hard RRD cap {} bytes",
                input.display(),
                origin_us.map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
                geometry.width,
                geometry.height,
                engine.config.window_us,
                engine.config.signal.window_text(),
                engine.config.signal.bins_per_window(),
                engine.config.signal.bin_text(),
                engine.config.signal.grid_text(),
                engine.spatial_plan.cadence_us,
                engine.spatial_plan.frames_planned_max,
                engine.spatial_plan.points_per_polarity_view,
                engine.config.spatial_soft_budget_bytes,
                SPATIAL_ESTIMATED_POINT_BYTES,
                MAX_RRD_BYTES
            ),
        )?;
        let provenance = &stats.recording_provenance;
        for (label, evidence) in [
            ("configuration_state", &provenance.configuration_state),
            ("device_capabilities", &provenance.device_capabilities),
        ] {
            let sha256 =
                evidence
                    .sha256
                    .as_deref()
                    .unwrap_or(if evidence.status == "unavailable" {
                        "unavailable"
                    } else {
                        "not_declared"
                    });
            let missing_reason = evidence.missing_reason.as_deref().unwrap_or("not_declared");
            let attachment = match evidence.status.as_str() {
                "available" => "verified media_type=application/x-flatbuffers",
                "unavailable" => "absent",
                _ => "not_declared_legacy_unknown",
            };
            for (field, value) in [
                ("status", evidence.status.as_str()),
                ("sha256", sha256),
                ("missing_reason", missing_reason),
                ("attachment", attachment),
            ] {
                status_text(
                    rec,
                    "analysis/provenance",
                    relative,
                    format!("{label}.{field}={value}"),
                )?;
            }
        }
        status_text(
            rec,
            "analysis/provenance",
            relative,
            format!(
                "configuration_acknowledged_application_status={}",
                provenance.configuration_acknowledged_application_status
            ),
        )?;
        status_text(
            rec,
            "analysis/provenance",
            relative,
            format!(
                "recording_provenance.declaration={}",
                provenance.declaration
            ),
        )?;
        let visualizer = EventVisualizer::new(
            geometry,
            visual_plan,
            VisualClock::RelativeSequence(TIMELINE),
            origin_us,
        )?;
        visualizer.log_static_info(
            engine.rec.as_ref().expect("Rerun stream initialized"),
            &input.display().to_string(),
        )?;
        engine.visuals = Some(visualizer);
        engine.first_sdk_log_ms = Some(engine.first_log_started.elapsed().as_millis());
        Ok(engine)
    }

    fn new_live(
        input: &Path,
        config: AnalysisConfig,
        context: ScanContext,
        rec: RecordingStream,
    ) -> Result<Self, String> {
        let geometry = context
            .geometry
            .ok_or_else(|| "MCAP sensor geometry is unavailable".to_string())?;
        let pixels = usize::try_from(geometry.width)
            .ok()
            .and_then(|width| {
                usize::try_from(geometry.height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .ok_or_else(|| "sensor geometry pixel count overflows usize".to_string())?;
        if pixels == 0 || pixels > MAX_ANALYSIS_PIXELS {
            return Err(format!(
                "analysis geometry {}×{} has {pixels} cells; bounded analysis limit is {MAX_ANALYSIS_PIXELS}",
                geometry.width, geometry.height
            ));
        }
        let spatial_plan = SpatialPlan::new(None, None, config.spatial_soft_budget_bytes)?;
        let signal = config.signal;
        let mut engine = Self {
            rec: Some(rec),
            reservation: None,
            visuals: None,
            kymograph: None,
            primary_mcap: input.to_path_buf(),
            config,
            spatial_plan,
            geometry,
            pixels,
            mode: AnalysisMode::LivePreview,
            event_channel: ChannelExpectation::from_present(context.event_channel_declared),
            trigger_channel: ChannelExpectation::from_present(context.trigger_channel_declared),
            event_first_us: None,
            trigger_first_us: None,
            live_data: LiveDataState::Awaiting,
            origin_us: None,
            final_sensor_us: None,
            event_watermark: None,
            trigger_watermark: None,
            pending: BTreeMap::new(),
            pending_records: 0,
            pending_bytes: 0,
            next_boundary_us: None,
            last_boundary_us: None,
            window_events: VecDeque::new(),
            window_on: vec![0; pixels],
            window_off: vec![0; pixels],
            window_on_cells: CellIndexSet::new(pixels),
            window_off_cells: CellIndexSet::new(pixels),
            seen_on_cells: CellIndexSet::new(pixels),
            seen_off_cells: CellIndexSet::new(pixels),
            window_on_count: 0,
            window_off_count: 0,
            signals: SignalAccumulator::new(geometry.width, geometry.height, signal)?,
            signal_last_log_us: None,
            signal_frames_logged: 0,
            signal_frames_incomplete: 0,
            signal_publication: SignalPublication::AwaitingCompleteWindow,
            last_event: vec![CellAge::default(); pixels],
            next_spatial_us: None,
            last_spatial_us: None,
            spatial_frames_logged: 0,
            spatial_frames_omitted: 0,
            spatial_temporal_windows_coalesced: 0,
            spatial_points_logged: 0,
            spatial_last_observed_rrd_bytes: 0,
            spatial_cutoff_reason: None,
            xy_anchor: None,
            xy_final_anchor: None,
            xy_start_us: None,
            xy_end_us: None,
            xy_sample: BTreeMap::new(),
            xy_raw_events: 0,
            xy_sample_ordinal: 0,
            trailing_partial_on: 0,
            trailing_partial_off: 0,
            logged_windows: 0,
            skipped_empty_windows: 0,
            partial_windows: 0,
            age_on_fresh: 0,
            age_on_stale: 0,
            age_on_unseen: 0,
            age_off_fresh: 0,
            age_off_stale: 0,
            age_off_unseen: 0,
            first_sdk_log_ms: None,
            warm_log_ms: None,
            first_log_started: Instant::now(),
            flush_started: Instant::now(),
        };
        let rec = engine.rec.as_ref().expect("Rerun stream initialized");
        log_signal_static(rec, engine.config.signal)?;
        rec.log_static("events/xy_time", &ViewCoordinates::RDF())
            .map_err(|error| format!("cannot set XY-time 3D view coordinates: {error}"))?;
        status_text(
            rec,
            "analysis/provenance",
            0,
            format!(
                "Native Rust MCAP analysis streaming to the live Rerun receiver · no RRD archive is written · primary MCAP {} remains read-only · MCAP validation continues through EOF · source SHA-256 provisional until EOF and source recheck · origin and final sensor time provisional · final rising-trigger XY anchor pending · derived signal layer {} window in {} bins of {} on a {} grid · spatial cadence provisional at {} µs with at most {} sampled frames",
                input.display(),
                engine.config.signal.window_text(),
                engine.config.signal.bins_per_window(),
                engine.config.signal.bin_text(),
                engine.config.signal.grid_text(),
                engine.spatial_plan.cadence_us,
                engine.spatial_plan.frames_planned_max
            ),
        )?;
        status_text(
            rec,
            "analysis/integrity/status",
            0,
            "PROVISIONAL: incremental MCAP record validation is in progress; EOF, checksums, source digest, and source identity are not yet finalized".into(),
        )?;

        engine.first_sdk_log_ms = Some(engine.first_log_started.elapsed().as_millis());
        Ok(engine)
    }

    fn prepare_final_replay(
        &mut self,
        stats: &RecordingStats,
        source_sha256: &str,
        final_anchor: Option<(u64, bool)>,
    ) -> Result<(), String> {
        self.origin_us = stats
            .events
            .first_us
            .into_iter()
            .chain(stats.triggers.first_us)
            .min();
        self.final_sensor_us = stats
            .events
            .last_us
            .into_iter()
            .chain(stats.triggers.last_us)
            .max();
        self.spatial_plan = SpatialPlan::new(
            self.origin_us,
            self.final_sensor_us,
            self.config.spatial_soft_budget_bytes,
        )?;
        let visual_duration_us = match (self.origin_us, self.final_sensor_us) {
            (Some(origin), Some(end)) => end.checked_sub(origin).ok_or_else(|| {
                "final sensor timestamp precedes the exact recording origin".to_string()
            })?,
            _ => 0,
        };
        let visual_plan = VisualPlan::new(
            self.geometry,
            visual_duration_us,
            self.config.visual_soft_budget_bytes,
        )?;
        let visualizer = EventVisualizer::new(
            self.geometry,
            visual_plan,
            VisualClock::RelativeSequence(TIMELINE),
            self.origin_us,
        )?;
        visualizer.log_static_info(
            self.rec.as_ref().expect("Rerun stream is open"),
            &self.primary_mcap.display().to_string(),
        )?;
        self.visuals = Some(visualizer);
        self.event_channel = ChannelExpectation::from_present(stats.events.count > 0);
        self.trigger_channel = ChannelExpectation::from_present(stats.triggers.count > 0);
        self.event_first_us = stats.events.first_us;
        self.trigger_first_us = stats.triggers.first_us;
        self.next_boundary_us = self
            .origin_us
            .map(|origin| boundary_at_or_after(origin, self.config.window_us))
            .transpose()?;
        self.next_spatial_us = self.origin_us;
        self.xy_final_anchor = final_anchor;
        if let Some((anchor_us, _)) = final_anchor {
            let origin = self.origin_us.unwrap_or(anchor_us);
            let half = self.config.xy_slab_us / 2;
            self.xy_start_us = Some(anchor_us.saturating_sub(half).max(origin));
            self.xy_end_us = Some(anchor_us.saturating_add(half));
        }
        self.mode = AnalysisMode::File;
        self.live_data = LiveDataState::Flushed;
        status_text(
            self.rec.as_ref().expect("Rerun stream is open"),
            "analysis/integrity/status",
            0,
            format!(
                "PROVISIONAL: first full MCAP traversal reached EOF and validated checksums; source SHA-256 {source_sha256} and source identity still require an independent final traversal/recheck before completion"
            ),
        )?;
        Ok(())
    }

    fn watermark(&self) -> Option<u64> {
        match (
            self.event_channel.expected(),
            self.trigger_channel.expected(),
        ) {
            (true, _) => self.event_watermark,
            (false, true) => self.trigger_watermark,
            (false, false) => None,
        }
    }

    fn receive(&mut self, record: SensorRecord) -> Result<(), String> {
        if self.mode.is_live() {
            if !self.live_data.is_flushed() {
                let message = match &record {
                    SensorRecord::Event(event) => format!(
                        "PROVISIONAL: first validated MCAP event received by the live Rerun stream · exact sensor_time_us={} · x={} · y={} · polarity={}",
                        event.t_us,
                        event.x,
                        event.y,
                        if event.on { "ON" } else { "OFF" }
                    ),
                    SensorRecord::Trigger(trigger) => format!(
                        "PROVISIONAL: first validated MCAP trigger received by the live Rerun stream · exact sensor_time_us={} · id={} · edge={}",
                        trigger.t_us,
                        trigger.id,
                        if trigger.rising { "rising" } else { "falling" }
                    ),
                };
                let rec = self.rec.as_ref().expect("Rerun stream is open");
                match &record {
                    SensorRecord::Event(event) => {
                        rec.set_time_sequence(TIMELINE, 0);
                        let color = if event.on {
                            Color::from_rgb(255, 165, 0)
                        } else {
                            Color::from_rgb(0, 210, 255)
                        };
                        rec.log(
                            "events/activity",
                            &Points2D::new(vec![[f32::from(event.x), f32::from(event.y)]])
                                .with_colors(vec![color])
                                .with_radii(vec![1.0]),
                        )
                        .map_err(|error| format!("cannot log first live event point: {error}"))?;
                    }
                    SensorRecord::Trigger(trigger) => {
                        log_scalar(rec, "events/live/trigger_id", 0, f64::from(trigger.id))?;
                    }
                }
                status_text(rec, "events/window/status", 0, message)?;
                rec.flush_with_timeout(Duration::from_secs(15))
                    .map_err(|error| {
                        format!(
                            "Rerun receiver did not acknowledge first validated MCAP sensor data within 15 seconds: {error}"
                        )
                    })?;
                self.live_data = LiveDataState::Flushed;
            }
            match &record {
                SensorRecord::Event(event) => {
                    self.event_first_us.get_or_insert(event.t_us);
                    self.final_sensor_us = Some(
                        self.final_sensor_us
                            .map_or(event.t_us, |old| old.max(event.t_us)),
                    );
                }
                SensorRecord::Trigger(trigger) => {
                    self.trigger_first_us.get_or_insert(trigger.t_us);
                    self.final_sensor_us = Some(
                        self.final_sensor_us
                            .map_or(trigger.t_us, |old| old.max(trigger.t_us)),
                    );
                }
            }
            let event_origin_known =
                !self.event_channel.expected() || self.event_first_us.is_some();
            let trigger_origin_known =
                !self.trigger_channel.expected() || self.trigger_first_us.is_some();
            if self.origin_us.is_none() && event_origin_known && trigger_origin_known {
                self.origin_us = self
                    .event_first_us
                    .into_iter()
                    .chain(self.trigger_first_us)
                    .min();
                if let Some(origin) = self.origin_us {
                    self.next_boundary_us =
                        Some(boundary_at_or_after(origin, self.config.window_us)?);
                    self.next_spatial_us = Some(origin);
                }
            }
        }
        if self.mode.preview_only() {
            if let SensorRecord::Trigger(trigger) = &record
                && trigger.rising
            {
                self.xy_anchor = Some((trigger.t_us, true));
            }
            return Ok(());
        }
        if let SensorRecord::Trigger(trigger) = record {
            self.trigger_watermark = Some(trigger.t_us);
            self.process_record(record)?;
            if !self.event_channel.expected() {
                self.advance_through(trigger.t_us)?;
            }
            return Ok(());
        }
        let timestamp = match &record {
            SensorRecord::Event(event) => {
                self.event_watermark = Some(
                    self.event_watermark
                        .map_or(event.t_us, |old| old.max(event.t_us)),
                );
                event.t_us
            }
            SensorRecord::Trigger(trigger) => {
                self.trigger_watermark = Some(
                    self.trigger_watermark
                        .map_or(trigger.t_us, |old| old.max(trigger.t_us)),
                );
                trigger.t_us
            }
        };
        let weight = size_of::<SensorRecord>().saturating_add(96);
        self.pending_records = self
            .pending_records
            .checked_add(1)
            .ok_or_else(|| "pending analysis record count overflows usize".to_string())?;
        self.pending_bytes = self
            .pending_bytes
            .checked_add(weight)
            .ok_or_else(|| "pending analysis byte count overflows usize".to_string())?;
        if self.pending_records > MAX_PENDING_ANALYSIS_RECORDS
            || self.pending_bytes > MAX_PENDING_ANALYSIS_BYTES
        {
            return Err(format!(
                "dual-stream sensor-time watermark lag exceeded bounded analysis capacity: records={} bytes={}",
                self.pending_records, self.pending_bytes
            ));
        }
        self.pending.entry(timestamp).or_default().push(record);
        if let Some(watermark) = self.watermark() {
            self.drain_before(watermark)?;
        }
        Ok(())
    }

    fn drain_before(&mut self, watermark_us: u64) -> Result<(), String> {
        while let Some((&timestamp, _)) = self.pending.first_key_value() {
            if timestamp >= watermark_us {
                break;
            }
            self.advance_before(timestamp)?;
            let records = self.pending.remove(&timestamp).expect("pending key exists");
            self.pending_records = self.pending_records.saturating_sub(records.len());
            self.pending_bytes = self.pending_bytes.saturating_sub(
                records
                    .len()
                    .saturating_mul(size_of::<SensorRecord>().saturating_add(96)),
            );
            for record in records {
                self.process_record(record)?;
            }
            self.advance_through(timestamp)?;
        }
        self.advance_before(watermark_us)
    }

    fn drain_final(&mut self) -> Result<(), String> {
        while let Some((timestamp, records)) = self.pending.pop_first() {
            self.advance_before(timestamp)?;
            self.pending_records = self.pending_records.saturating_sub(records.len());
            self.pending_bytes = self.pending_bytes.saturating_sub(
                records
                    .len()
                    .saturating_mul(size_of::<SensorRecord>().saturating_add(96)),
            );
            for record in records {
                self.process_record(record)?;
            }
            self.advance_through(timestamp)?;
        }
        if let Some(end) = self.final_sensor_us {
            self.advance_through(end)?;
            if self.last_boundary_us != Some(end) {
                self.log_partial_tail(end)?;
            }
        } else {
            let rec = self.rec.as_ref().expect("Rerun stream is open");
            status_text(
                rec,
                "events/window/status",
                0,
                "no sensor timestamps observed; no rate window is available".into(),
            )?;
        }
        Ok(())
    }

    fn process_record(&mut self, record: SensorRecord) -> Result<(), String> {
        match record {
            SensorRecord::Event(event) => self.add_event(event),
            SensorRecord::Trigger(trigger) => {
                if trigger.rising {
                    self.xy_anchor = Some((trigger.t_us, true));
                }
                if let Some(visuals) = self.visuals.as_mut() {
                    let rec = self.rec.as_ref().expect("Rerun stream is open").clone();
                    visuals.receive_trigger(&rec, trigger.t_us, trigger.id, trigger.rising)?;
                }
                Ok(())
            }
        }
    }

    fn add_event(&mut self, event: NativeEvent) -> Result<(), String> {
        if self.window_events.len() >= MAX_WINDOW_EVENTS {
            return Err(format!(
                "sensor-time window exceeded the bounded {MAX_WINDOW_EVENTS}-event retention limit"
            ));
        }
        self.signals.observe(event)?;
        if let Some(kymograph) = &mut self.kymograph {
            kymograph.push(event)?;
        }
        if let Some(visuals) = self.visuals.as_mut() {
            let rec = self.rec.as_ref().expect("Rerun stream is open").clone();
            visuals.receive_event(&rec, event)?;
        }
        let index = usize::from(event.y)
            .checked_mul(self.geometry.width as usize)
            .and_then(|row| row.checked_add(usize::from(event.x)))
            .filter(|index| *index < self.pixels)
            .ok_or_else(|| "decoded event coordinate exceeds analysis geometry".to_string())?;
        let counts = if event.on {
            &mut self.window_on[index]
        } else {
            &mut self.window_off[index]
        };
        if *counts == 0 {
            if event.on {
                self.window_on_cells.insert(index)?;
            } else {
                self.window_off_cells.insert(index)?;
            }
        }
        *counts = counts
            .checked_add(1)
            .ok_or_else(|| "per-cell polarity count exceeds uint32".to_string())?;
        if event.on {
            self.window_on_count += 1;
            self.seen_on_cells.insert(index)?;
            self.last_event[index].last_on_us = event.t_us;
            self.trailing_partial_on = self
                .trailing_partial_on
                .checked_add(1)
                .ok_or_else(|| "partial ON count exceeds uint64".to_string())?;
        } else {
            self.window_off_count += 1;
            self.seen_off_cells.insert(index)?;
            self.last_event[index].last_off_us = event.t_us;
            self.trailing_partial_off = self
                .trailing_partial_off
                .checked_add(1)
                .ok_or_else(|| "partial OFF count exceeds uint64".to_string())?;
        }
        self.window_events.push_back(event);
        if !self.mode.is_live()
            && self.config.xy_time_enabled
            && self.xy_start_us.is_some_and(|start| event.t_us >= start)
            && self.xy_end_us.is_some_and(|end| event.t_us <= end)
        {
            self.sample_xy(event)?;
        }
        Ok(())
    }

    fn sample_xy(&mut self, event: NativeEvent) -> Result<(), String> {
        self.xy_raw_events = self
            .xy_raw_events
            .checked_add(1)
            .ok_or_else(|| "XY-time raw event count exceeds uint64".to_string())?;
        let ordinal = self.xy_sample_ordinal;
        self.xy_sample_ordinal = self
            .xy_sample_ordinal
            .checked_add(1)
            .ok_or_else(|| "XY-time source ordinal exceeds uint64".to_string())?;
        let key = (sample_priority(event, ordinal), ordinal);
        if self.xy_sample.len() < MAX_XY_POINTS {
            self.xy_sample.insert(key, event);
        } else if self
            .xy_sample
            .last_key_value()
            .is_some_and(|(last, _)| key < *last)
        {
            let last = *self
                .xy_sample
                .last_key_value()
                .expect("full sample has a last key")
                .0;
            self.xy_sample.remove(&last);
            self.xy_sample.insert(key, event);
        }
        Ok(())
    }

    fn advance_before(&mut self, exclusive_us: u64) -> Result<(), String> {
        self.advance_to(exclusive_us, false)
    }

    fn advance_through(&mut self, inclusive_us: u64) -> Result<(), String> {
        self.advance_to(inclusive_us, true)
    }

    fn advance_to(&mut self, limit_us: u64, inclusive: bool) -> Result<(), String> {
        let Some(mut boundary) = self.next_boundary_us else {
            return Ok(());
        };
        loop {
            let eligible = if inclusive {
                boundary <= limit_us
            } else {
                boundary < limit_us
            };
            if !eligible {
                break;
            }
            self.evict_window(boundary);
            if self.window_events.is_empty() {
                let horizon = if inclusive {
                    limit_us
                } else {
                    limit_us.saturating_sub(1)
                };
                let last_empty = horizon - horizon % self.config.window_us;
                if last_empty > boundary {
                    let logical_windows = (last_empty - boundary) / self.config.window_us + 1;
                    self.emit_snapshot(boundary, 0)?;
                    if logical_windows > 1 {
                        self.skipped_empty_windows = self
                            .skipped_empty_windows
                            .saturating_add(logical_windows.saturating_sub(2));
                        self.next_boundary_us = Some(last_empty);
                        self.emit_snapshot(last_empty, logical_windows.saturating_sub(2))?;
                    }
                    boundary = last_empty
                        .checked_add(self.config.window_us)
                        .ok_or_else(|| {
                            "analysis boundary exceeds uint64 sensor time".to_string()
                        })?;
                    self.next_boundary_us = Some(boundary);
                    continue;
                }
            }
            self.emit_snapshot(boundary, 0)?;
            boundary = boundary
                .checked_add(self.config.window_us)
                .ok_or_else(|| "analysis boundary exceeds uint64 sensor time".to_string())?;
            self.next_boundary_us = Some(boundary);
        }
        Ok(())
    }

    fn evict_window(&mut self, boundary_us: u64) {
        if boundary_us >= self.config.window_us {
            let cutoff = boundary_us - self.config.window_us;
            while self
                .window_events
                .front()
                .is_some_and(|event| event.t_us <= cutoff)
            {
                let event = self.window_events.pop_front().expect("front event exists");
                let index =
                    usize::from(event.y) * self.geometry.width as usize + usize::from(event.x);
                if event.on {
                    self.window_on[index] -= 1;
                    self.window_on_count -= 1;
                    if self.window_on[index] == 0 {
                        self.window_on_cells.remove(index);
                    }
                } else {
                    self.window_off[index] -= 1;
                    self.window_off_count -= 1;
                    if self.window_off[index] == 0 {
                        self.window_off_cells.remove(index);
                    }
                }
            }
        }
    }

    fn emit_snapshot(
        &mut self,
        boundary_us: u64,
        skipped_empty_windows: u64,
    ) -> Result<(), String> {
        self.evict_window(boundary_us);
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
        let rec = self.rec.as_ref().expect("Rerun stream is open");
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
        let rec = self.rec.as_ref().expect("Rerun stream is open");
        status_text(rec, "events/window/status", relative_us, status)?;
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
        let rec = self.rec.as_ref().expect("Rerun stream is open");
        let logged = log_signal_frame(
            rec,
            &frame,
            relative_us,
            self.geometry.width,
            self.geometry.height,
        )?;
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
                .expect("Rerun stream is open")
                .flush_with_timeout(Duration::from_secs(15))
                .map_err(|error| {
                    format!("Rerun stream did not flush for spatial budget check: {error}")
                })?;
            let Some(observed_bytes) = self.reservation.as_ref().map(RrdOutput::check_budget)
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
                    self.rec.as_ref().expect("Rerun stream is open"),
                    "analysis/spatial/cutoff",
                    relative_us,
                    self.spatial_cutoff_reason
                        .as_ref()
                        .expect("spatial cutoff recorded")
                        .clone(),
                )?;
            }
        }
        Ok(())
    }

    fn log_spatial(&mut self, boundary_us: u64, relative_us: i64) -> Result<(), String> {
        let rec = self.rec.as_ref().expect("Rerun stream is open");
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
            let age_us = boundary_us.saturating_sub(self.last_event[index as usize].last_on_us);
            if age_us <= self.config.window_us {
                self.age_on_fresh = self.age_on_fresh.saturating_add(1);
            } else {
                self.age_on_stale = self.age_on_stale.saturating_add(1);
            }
        }
        for &index in &self.seen_off_cells.indices {
            let age_us = boundary_us.saturating_sub(self.last_event[index as usize].last_off_us);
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
            let radius = (self.window_on[index] as f32).sqrt().max(1.0);
            on_positions.push(position);
            on_colors.push(color);
            on_radii.push(radius);
            on_labels.push(format!("ON {}", self.window_on[index]));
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
            let radius = (self.window_off[index] as f32).sqrt().max(1.0);
            off_positions.push(position);
            off_colors.push(color);
            off_radii.push(radius);
            off_labels.push(format!("OFF {}", self.window_off[index]));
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
            let age_us = boundary_us.saturating_sub(self.last_event[index].last_on_us);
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
            let age_us = boundary_us.saturating_sub(self.last_event[index].last_off_us);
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

    fn log_partial_tail(&mut self, end_us: u64) -> Result<(), String> {
        if self.last_boundary_us == Some(end_us) {
            return Ok(());
        }
        if !self.mode.temporal_output_enabled() {
            self.partial_windows = self.partial_windows.saturating_add(1);
            return Ok(());
        }
        let origin = self.origin_us.unwrap_or(end_us);
        let relative_us = relative_time(origin, end_us)?;
        let rec = self.rec.as_ref().expect("Rerun stream is open");
        let elapsed = end_us.saturating_sub(self.last_boundary_us.unwrap_or(origin));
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
        status_text(
            rec,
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

    fn finish_xy(&mut self, end_us: Option<u64>) -> Result<String, String> {
        let rec = self.rec.as_ref().expect("Rerun stream is open");
        let origin = self.origin_us.unwrap_or(0);
        let time_us = end_us.unwrap_or(origin);
        let relative = relative_time(origin, time_us)?;
        rec.set_time_sequence(TIMELINE, relative);
        if !self.config.xy_time_enabled {
            status_text(
                rec,
                "events/xy_time/status",
                relative,
                "disabled / omitted by request; source event count is unchanged".into(),
            )?;
            return Ok("disabled".into());
        }
        let Some((anchor_us, rising_trigger)) = self.xy_final_anchor else {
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
                .map_err(|error| format!("cannot log XY-time polarity points {path}: {error}"))?;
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
        Ok(state.to_owned())
    }

    fn mark_incomplete(&self, cause: &str) {
        let Some(rec) = self.rec.as_ref() else {
            return;
        };
        let _ = status_text(
            rec,
            "analysis/integrity/status",
            0,
            format!("INCOMPLETE: {cause}; validated completion was not reached"),
        );
        let _ = rec.flush_with_timeout(Duration::from_secs(15));
    }

    fn flush_if_needed(&mut self) -> Result<(), String> {
        if self.logged_windows == 0 || self.logged_windows % 128 != 0 {
            return Ok(());
        }
        self.rec
            .as_ref()
            .expect("Rerun stream is open")
            .flush_with_timeout(Duration::from_secs(15))
            .map_err(|error| format!("Rerun stream did not flush within 15 seconds: {error}"))?;
        if let Some(reservation) = self.reservation.as_ref() {
            reservation
                .check_budget()
                .map_err(|error| error.to_string())?;
        }
        if self.warm_log_ms.is_none() {
            self.warm_log_ms = Some(self.flush_started.elapsed().as_millis());
        }
        self.flush_started = Instant::now();
        Ok(())
    }

    fn finish(&mut self, first_pass: ScanResult) -> Result<AnalysisSummary, String> {
        let result = self.finish_inner(first_pass);
        if let Err(error) = &result {
            self.mark_incomplete(error);
        }
        result
    }

    fn finish_inner(&mut self, first_pass: ScanResult) -> Result<AnalysisSummary, String> {
        super::check_interrupted()?;
        self.drain_final()?;
        let end = self.final_sensor_us;
        if let Some(end_us) = end
            && self.last_spatial_us != Some(end_us)
            && self.spatial_cutoff_reason.is_none()
            && self.spatial_frames_logged < self.spatial_plan.frames_planned_max
        {
            self.evict_window(end_us);
            self.log_spatial(
                end_us,
                relative_time(self.origin_us.unwrap_or(end_us), end_us)?,
            )?;
            self.spatial_frames_logged += 1;
            self.last_spatial_us = Some(end_us);
        }
        let visual_summary = match self.visuals.as_mut() {
            Some(visuals) => {
                let rec = self.rec.as_ref().expect("Rerun stream is open").clone();
                Some(visuals.finish(&rec, end, None)?)
            }
            None => None,
        };
        let xy_status = self.finish_xy(end)?;
        let origin = self.origin_us;
        let summary_relative = match (origin, end) {
            (Some(origin), Some(end)) => relative_time(origin, end)?,
            _ => 0,
        };
        let origin_text =
            origin.map_or_else(|| "unavailable".to_owned(), |value| value.to_string());
        let retained_bytes = retained_budget_bytes(self.pixels, self.config.signal).saturating_add(
            self.kymograph
                .as_ref()
                .map_or(0, |value| value.retained_bytes() as u64),
        );
        self.spatial_temporal_windows_coalesced = self
            .logged_windows
            .saturating_add(self.skipped_empty_windows)
            .saturating_sub(self.spatial_frames_logged);
        let spatial_cutoff = self.spatial_cutoff_reason.clone();
        let visual_summary = visual_summary.unwrap_or_default();
        let visual_cutoff = visual_summary.cutoff.clone();
        let visual_cutoff_text = visual_cutoff
            .as_deref()
            .unwrap_or("not reached; every visual frame within the configured bounds was logged");
        let output_policy = if self.mode.is_live() {
            format!("live_sdk_queue_budget_bytes={RERUN_PIPELINE_BYTES}; no RRD archive is written")
        } else {
            format!(
                "soft_watermark_bytes={} last_observed_rrd_bytes={} hard_rrd_cap_bytes={MAX_RRD_BYTES}",
                self.config.spatial_soft_budget_bytes, self.spatial_last_observed_rrd_bytes
            )
        };
        let omitted_frames_label = if self.mode.is_live() {
            "frames_omitted_by_live_stream"
        } else {
            "frames_omitted_by_soft_watermark"
        };
        let cutoff_text = if self.mode.is_live() {
            "not applicable; live receiver stream is bounded by the SDK queue"
        } else {
            spatial_cutoff
                .as_deref()
                .unwrap_or("not reached; no spatial samples were omitted by the soft watermark")
        };
        status_text(
            self.rec.as_ref().expect("Rerun stream is open"),
            "analysis/spatial/status",
            summary_relative,
            format!(
                "final spatial policy · primary MCAP {} remains unchanged · cadence_us={} · planned_frames_max={} · frames_logged={} · {omitted_frames_label}={} · temporal_windows_coalesced={} · max_points_per_polarity_view_frame={} · spatial_point_records_logged={} · point_fanout_estimate={} · estimated_point_bytes={} · {output_policy} · cutoff={cutoff_text} · spatial points are deterministic samples, not complete event data",
                self.primary_mcap.display(),
                self.spatial_plan.cadence_us,
                self.spatial_plan.frames_planned_max,
                self.spatial_frames_logged,
                self.spatial_frames_omitted,
                self.spatial_temporal_windows_coalesced,
                self.spatial_plan.points_per_polarity_view,
                self.spatial_points_logged,
                SPATIAL_POINT_FANOUT,
                SPATIAL_ESTIMATED_POINT_BYTES
            ),
        )?;
        status_text(
            self.rec.as_ref().expect("Rerun stream is open"),
            "analysis/spatial/cutoff",
            summary_relative,
            cutoff_text.to_owned(),
        )?;
        let rec = self.rec.as_ref().expect("Rerun stream is open");
        for detail in [
            format!(
                "planned_frames_max={} frames_logged={} frames_omitted_by_soft_watermark={}",
                self.spatial_plan.frames_planned_max,
                self.spatial_frames_logged,
                self.spatial_frames_omitted
            ),
            format!(
                "cadence_us={} temporal_windows_coalesced={}",
                self.spatial_plan.cadence_us, self.spatial_temporal_windows_coalesced
            ),
            output_policy.clone(),
            format!(
                "max_points_per_polarity_view_frame={} spatial_point_records_logged={}",
                self.spatial_plan.points_per_polarity_view, self.spatial_points_logged
            ),
            "spatial points are deterministic samples, not complete event data".into(),
        ] {
            status_text(rec, "analysis/spatial/status", summary_relative, detail)?;
        }
        if spatial_cutoff.is_some() {
            status_text(
                rec,
                "analysis/spatial/cutoff",
                summary_relative,
                format!(
                    "spatial soft watermark reached after {} sampled frames",
                    self.spatial_frames_logged
                ),
            )?;
            status_text(
                rec,
                "analysis/spatial/cutoff",
                summary_relative,
                format!(
                    "{} planned spatial frames omitted; exact temporal analysis retained",
                    self.spatial_frames_omitted
                ),
            )?;
        }
        status_text(
            self.rec.as_ref().expect("Rerun stream is open"),
            "events/visuals/status",
            summary_relative,
            format!(
                "visual policy · frames_logged={} empty_intervals_skipped={} surface_frames={} combined_surface_frames={} map_frames={} voxel_frames={} trigger_windows={} trigger_windows_skipped={} trigger_points={} trigger_history_truncated={} estimated_bytes={} soft_budget_bytes={} cadence_us={} planned_frames_max={} cutoff={visual_cutoff_text} · full-resolution event frames and time surfaces, bounded maps and voxel volume; derived samples are not the full event record",
                visual_summary.frames_logged,
                visual_summary.empty_intervals_skipped,
                visual_summary.surface_frames_logged,
                visual_summary.combined_surface_frames_logged,
                visual_summary.map_frames_logged,
                visual_summary.voxel_frames_logged,
                visual_summary.trigger_windows_logged,
                visual_summary.trigger_windows_skipped,
                visual_summary.trigger_points_logged,
                visual_summary.trigger_history_truncated,
                visual_summary.estimated_bytes,
                self.config.visual_soft_budget_bytes,
                self.visuals
                    .as_ref()
                    .map_or(0, |visuals| visuals.plan().cadence_us),
                self.visuals
                    .as_ref()
                    .map_or(0, |visuals| visuals.plan().frames_planned_max)
            ),
        )?;
        status_text(
            self.rec.as_ref().expect("Rerun stream is open"),
            "analysis/provenance",
            summary_relative,
            format!(
                "Native analysis finalized · source SHA-256 {} · exact uint64 sensor origin {} µs · final sensor time {} µs · event records {} · trigger records {} · window {} µs · XY-time status {} · visual frames {} surfaces {} maps {} voxel {} trigger_windows {} visual_estimated_bytes {} visual_cutoff {} · retained-memory budget {} bytes · output policy: {}",
                super::hex_digest(&first_pass.source_sha256),
                origin_text,
                end.map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
                first_pass.stats.events.count,
                first_pass.stats.triggers.count,
                self.config.window_us,
                xy_status,
                visual_summary.frames_logged,
                visual_summary.surface_frames_logged,
                visual_summary.map_frames_logged,
                visual_summary.voxel_frames_logged,
                visual_summary.trigger_windows_logged,
                visual_summary.estimated_bytes,
                visual_cutoff_text,
                retained_bytes,
                output_policy
            ),
        )?;
        status_text(
            self.rec.as_ref().expect("Rerun stream is open"),
            "analysis/integrity/status",
            summary_relative,
            format!(
                "VALIDATED: both complete MCAP traversals passed incremental record/checksum validation; final source identity is unchanged; SHA-256 {}. {}",
                super::hex_digest(&first_pass.source_sha256),
                first_pass.stats.recording_completion.description()
            ),
        )?;
        self.rec
            .as_ref()
            .expect("Rerun stream is open")
            .flush_with_timeout(Duration::from_secs(15))
            .map_err(|error| format!("Rerun stream did not flush before finalization: {error}"))?;
        let visual_observed_bytes = self
            .reservation
            .as_ref()
            .map(RrdOutput::check_budget)
            .transpose()
            .map_err(|error| error.to_string())?;
        if let Some(observed_bytes) = visual_observed_bytes {
            status_text(
                self.rec.as_ref().expect("Rerun stream is open"),
                "events/visuals/status",
                summary_relative,
                format!(
                    "observed finalized output bytes={observed_bytes} visual_estimated_bytes={} hard_rrd_cap_bytes={MAX_RRD_BYTES} soft_budget_bytes={}",
                    visual_summary.estimated_bytes, self.config.visual_soft_budget_bytes
                ),
            )?;
            self.rec
                .as_ref()
                .expect("Rerun stream is open")
                .flush_with_timeout(Duration::from_secs(15))
                .map_err(|error| format!("Rerun stream did not flush visual status: {error}"))?;
        }
        if let Some(kymograph) = &self.kymograph {
            kymograph.log(
                self.rec.as_ref().expect("Rerun stream is open"),
                TIMELINE,
                summary_relative,
            )?;
            self.rec
                .as_ref()
                .expect("Rerun stream is open")
                .flush_with_timeout(Duration::from_secs(15))
                .map_err(|error| format!("Rerun stream did not flush kymograph: {error}"))?;
        }
        super::check_interrupted()?;
        let warm_log_ms = self
            .warm_log_ms
            .or_else(|| Some(self.flush_started.elapsed().as_millis()));
        drop(self.rec.take());
        super::check_interrupted()?;
        let output = self
            .reservation
            .as_ref()
            .map(|reservation| reservation.destination().to_path_buf());
        let output_bytes = self
            .reservation
            .as_mut()
            .map_or(Ok(0), RrdOutput::commit)
            .map_err(|error| error.to_string())?;
        Ok(AnalysisSummary {
            recording_completion_status: first_pass.stats.recording_completion.status(),
            output,
            source_sha256: super::hex_digest(&first_pass.source_sha256),
            origin_sensor_us: origin,
            final_sensor_us: end,
            event_count: first_pass.stats.events.count,
            trigger_count: first_pass.stats.triggers.count,
            logged_windows: self.logged_windows,
            skipped_empty_windows: self.skipped_empty_windows,
            partial_windows: self.partial_windows,
            spatial_cadence_us: self.spatial_plan.cadence_us,
            spatial_frames_planned_max: self.spatial_plan.frames_planned_max,
            spatial_frames_logged: self.spatial_frames_logged,
            spatial_frames_omitted: self.spatial_frames_omitted,
            spatial_temporal_windows_coalesced: self.spatial_temporal_windows_coalesced,
            spatial_points_per_polarity_view: self.spatial_plan.points_per_polarity_view,
            spatial_points_logged: self.spatial_points_logged,
            spatial_cutoff,
            visual_frames_logged: visual_summary.frames_logged,
            visual_empty_intervals_skipped: visual_summary.empty_intervals_skipped,
            visual_surface_frames_logged: visual_summary.surface_frames_logged,
            visual_map_frames_logged: visual_summary.map_frames_logged,
            visual_voxel_frames_logged: visual_summary.voxel_frames_logged,
            visual_trigger_windows_logged: visual_summary.trigger_windows_logged,
            visual_trigger_windows_skipped: visual_summary.trigger_windows_skipped,
            visual_estimated_bytes: visual_summary.estimated_bytes,
            visual_cutoff,
            xy_status,
            xy_raw_events: self.config.xy_time_enabled.then_some(self.xy_raw_events),
            xy_sampled_events: self.config.xy_time_enabled.then_some(self.xy_sample.len()),
            output_bytes,
            retained_budget_bytes: retained_bytes,
            first_sdk_log_ms: self.first_sdk_log_ms,
            warm_log_ms,
        })
    }
}

fn retained_budget_bytes(pixels: usize, signal: SignalConfig) -> u64 {
    (pixels
        .saturating_mul(size_of::<u32>() * 10 + size_of::<CellAge>())
        .saturating_add(MAX_WINDOW_EVENTS.saturating_mul(size_of::<NativeEvent>()))
        .saturating_add(MAX_PENDING_ANALYSIS_BYTES)
        .saturating_add(
            MAX_XY_POINTS.saturating_mul(size_of::<NativeEvent>() + size_of::<(u64, u64)>()),
        )
        .saturating_add(RERUN_PIPELINE_BYTES as usize)
        .saturating_add(SPATIAL_SCRATCH_BYTES as usize)
        .saturating_add(signal.retained_bytes()) as u64)
        .saturating_add(visual_retained_budget_bytes(pixels))
}

struct LiveRecordingStream {
    rec: Option<RecordingStream>,
    port: u16,
    viewer: OwnedViewer,
}

struct OwnedViewer {
    pid: u32,
    cleanup_on_drop: bool,
    keep: bool,
}

impl OwnedViewer {
    fn keep_open(&mut self) {
        self.keep = true;
    }
}

impl Drop for OwnedViewer {
    fn drop(&mut self) {
        if self.keep || !self.cleanup_on_drop {
            return;
        }
        #[cfg(unix)]
        unsafe {
            let process_group = -(self.pid as i32);
            libc::kill(process_group, libc::SIGTERM);
            let mut status = 0;
            loop {
                let result = libc::waitpid(self.pid as i32, &mut status, 0);
                if result == self.pid as i32
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    break;
                }
            }
        }
    }
}

fn live_recording_stream(
    viewer_executable: &Path,
    spawn_options: &rerun::SpawnOptions,
    signal: SignalConfig,
) -> Result<LiveRecordingStream, String> {
    if !viewer_executable.is_file() {
        return Err(format!(
            "Packaged Rerun viewer executable is missing at {}",
            viewer_executable.display()
        ));
    }
    let spawn_info = rerun::spawn(spawn_options)
        .map_err(|error| format!("could not launch packaged Rerun viewer: {error}"))?;
    let viewer_pid = spawn_info
        .child_pid
        .ok_or_else(|| "Rerun viewer spawn did not return an owned child process".to_string())?;
    let viewer = OwnedViewer {
        pid: viewer_pid,
        cleanup_on_drop: spawn_options
            .extra_args
            .iter()
            .any(|argument| argument == "--test-receive"),
        keep: false,
    };
    let url = format!("rerun+http://127.0.0.1:{}/proxy", spawn_info.port);
    let batcher = ChunkBatcherConfig {
        max_bytes_in_flight: RERUN_PIPELINE_BYTES,
        ..ChunkBatcherConfig::LOW_LATENCY
    };
    let grpc_sink = url
        .parse::<rerun::external::re_uri::ProxyUri>()
        .map(GrpcSink::new)
        .map_err(|error| format!("invalid Rerun gRPC receiver URL: {error}"))?;
    let rec = RecordingStreamBuilder::new("prophesee_event_analysis")
        .with_blueprint(make_blueprint(signal, false))
        .batcher_config(batcher)
        .set_sinks((grpc_sink,))
        .map_err(|error| format!("cannot create live Rerun stream: {error}"))?;
    Ok(LiveRecordingStream {
        rec: Some(rec),
        port: spawn_info.port,
        viewer,
    })
}

fn validate_config(config: &AnalysisConfig) -> Result<(), String> {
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

pub fn run_live(
    input: &Path,
    viewer_app: &Path,
    config: AnalysisConfig,
) -> Result<AnalysisSummary, String> {
    let viewer_executable = viewer_app.join("Contents/MacOS/Rerun");
    let mut spawn_options = rerun::SpawnOptions {
        executable_path: Some(viewer_executable.to_string_lossy().into_owned()),
        new: true,
        wait_for_bind: false,
        hide_welcome_screen: true,
        ..Default::default()
    };
    spawn_options.extra_args.push("--detach-process".into());
    run_live_with_options(
        input,
        &viewer_executable,
        config,
        &spawn_options,
        &mut |_record| {
            println!("{}", crate::child_progress::LIVE_DATA_LINE);
            std::io::stdout()
                .flush()
                .map_err(|error| format!("cannot report live Rerun data receipt: {error}"))
        },
    )
}

fn run_live_with_options<F>(
    input: &Path,
    viewer_executable: &Path,
    config: AnalysisConfig,
    spawn_options: &rerun::SpawnOptions,
    on_first_data: &mut F,
) -> Result<AnalysisSummary, String>
where
    F: FnMut(&SensorRecord) -> Result<(), String>,
{
    let started = Instant::now();
    validate_config(&config)?;
    super::verify_recording_completion_markers(input)?;
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let mut recording = live_recording_stream(viewer_executable, spawn_options, config.signal)?;
    println!(
        "{}{}",
        crate::child_progress::VIEWER_READY_PREFIX,
        recording.port
    );
    std::io::stdout()
        .flush()
        .map_err(|error| format!("cannot report packaged Rerun viewer readiness: {error}"))?;

    let mut engine = None;
    let first_pass_result = scan_mcap_with_context(
        &mut file,
        &mut |record, context| {
            if engine.is_none() {
                let rec = recording.rec.take().ok_or_else(|| {
                    "live Rerun recording stream was already consumed".to_string()
                })?;
                engine = Some(AnalysisEngine::new_live(
                    input,
                    config.clone(),
                    context,
                    rec,
                )?);
            }
            let engine = engine.as_mut().expect("live engine initialized");
            let had_live_data = engine.live_data.is_flushed();
            engine.receive(record)?;
            if !had_live_data && engine.live_data.is_flushed() {
                on_first_data(&record)?;
            }
            Ok(())
        },
        "analyze",
    );
    let first_pass = match first_pass_result {
        Ok(result) => result,
        Err(error) => {
            if let Some(engine) = engine.as_ref() {
                engine.mark_incomplete(&error);
            } else if let Some(rec) = recording.rec.as_ref() {
                let _ = status_text(
                    rec,
                    "analysis/integrity/status",
                    0,
                    format!("INCOMPLETE: {error}; no sensor record was validated"),
                );
                let _ = rec.flush_with_timeout(Duration::from_secs(15));
            }
            return Err(error);
        }
    };

    if engine.is_none() {
        let rec = recording
            .rec
            .take()
            .ok_or_else(|| "live Rerun recording stream was already consumed".to_string())?;
        engine = Some(AnalysisEngine::new_live(
            input,
            config.clone(),
            first_pass.context,
            rec,
        )?);
    }
    let mut engine = engine.take().expect("live engine initialized");
    if let Err(error) = verify_input_unchanged(input, &file, &identity) {
        engine.mark_incomplete(&error);
        return Err(error);
    }
    engine.origin_us = first_pass
        .stats
        .events
        .first_us
        .into_iter()
        .chain(first_pass.stats.triggers.first_us)
        .min();
    engine.final_sensor_us = first_pass
        .stats
        .events
        .last_us
        .into_iter()
        .chain(first_pass.stats.triggers.last_us)
        .max();
    engine.event_channel = ChannelExpectation::from_present(first_pass.stats.events.count > 0);
    engine.trigger_channel = ChannelExpectation::from_present(first_pass.stats.triggers.count > 0);
    engine.event_first_us = first_pass.stats.events.first_us;
    engine.trigger_first_us = first_pass.stats.triggers.first_us;
    engine.next_boundary_us = engine
        .origin_us
        .map(|origin| boundary_at_or_after(origin, config.window_us))
        .transpose()?;
    if let Err(error) = engine.drain_final() {
        engine.mark_incomplete(&error);
        return Err(error);
    }
    let final_anchor = engine
        .xy_anchor
        .map(|(time, _)| (time, true))
        .or_else(|| first_pass.stats.events.last_us.map(|time| (time, false)))
        .or_else(|| engine.final_sensor_us.map(|time| (time, false)));
    let first_sdk_log_ms = engine.first_sdk_log_ms;
    let warm_log_ms = engine.warm_log_ms;
    let rec = engine
        .rec
        .take()
        .ok_or_else(|| "live Rerun recording stream was already consumed".to_string())?;
    drop(engine);

    let mut final_engine =
        AnalysisEngine::new_live(input, config.clone(), first_pass.context, rec)?;
    final_engine.first_sdk_log_ms = first_sdk_log_ms;
    final_engine.warm_log_ms = warm_log_ms;
    if let Err(error) = final_engine.prepare_final_replay(
        &first_pass.stats,
        &super::hex_digest(&first_pass.source_sha256),
        final_anchor,
    ) {
        final_engine.mark_incomplete(&error);
        return Err(error);
    }

    let second_pass = match scan_mcap_with_progress(
        &mut file,
        &mut |record| final_engine.receive(record),
        "spatial",
    ) {
        Ok(result) => result,
        Err(error) => {
            final_engine.mark_incomplete(&error);
            return Err(error);
        }
    };
    if second_pass.stats != first_pass.stats
        || second_pass.source_sha256 != first_pass.source_sha256
    {
        let error =
            "MCAP statistics or source bytes changed between live analysis and final spatial pass";
        final_engine.mark_incomplete(error);
        return Err(error.into());
    }
    if let Err(error) = verify_input_unchanged(input, &file, &identity) {
        final_engine.mark_incomplete(&error);
        return Err(error);
    }
    report_progress("finalize", 0, 0);
    let summary = match final_engine.finish(first_pass) {
        Ok(summary) => summary,
        Err(error) => {
            final_engine.mark_incomplete(&error);
            return Err(error);
        }
    };
    if !recording.viewer.cleanup_on_drop {
        recording.viewer.keep_open();
    }
    println!(
        "Native Rerun live analysis finalized: {} events, {} triggers, origin={} µs, windows={} ({} partial, {} skipped empty), spatial_frames={}/{}, visual_frames={} visual_surfaces={} visual_voxel={} visual_maps={} visual_trigger_windows={} visual_cutoff={}, XY-time={}, live receiver; no RRD archive written, SHA-256={} recording_completion.status={}",
        summary.event_count,
        summary.trigger_count,
        summary
            .origin_sensor_us
            .map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
        summary.logged_windows,
        summary.partial_windows,
        summary.skipped_empty_windows,
        summary.spatial_frames_logged,
        summary.spatial_frames_planned_max,
        summary.visual_frames_logged,
        summary.visual_surface_frames_logged,
        summary.visual_voxel_frames_logged,
        summary.visual_map_frames_logged,
        summary.visual_trigger_windows_logged,
        summary.visual_cutoff.as_deref().unwrap_or("not_reached"),
        summary.xy_status,
        summary.source_sha256,
        summary.recording_completion_status
    );
    eprintln!(
        "analysis_stage_ms first_sdk_log={} warm_flush={} retained_budget_bytes={} total_ms={}",
        summary
            .first_sdk_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary
            .warm_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary.retained_budget_bytes,
        started.elapsed().as_millis()
    );
    Ok(summary)
}

pub fn run(input: &Path, output: &Path, config: AnalysisConfig) -> Result<AnalysisSummary, String> {
    let started = Instant::now();
    validate_config(&config)?;
    super::verify_recording_completion_markers(input)?;
    if input == output {
        return Err("Rerun output must not replace the source MCAP".into());
    }
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let mut latest_rising_trigger = None;
    let mut latest_event = None;
    let first_pass = scan_mcap_with_progress(
        &mut file,
        &mut |record| {
            match record {
                SensorRecord::Event(event) => latest_event = Some(event.t_us),
                SensorRecord::Trigger(trigger) if trigger.rising => {
                    latest_rising_trigger = Some(trigger.t_us)
                }
                SensorRecord::Trigger(_) => {}
            }
            Ok(())
        },
        "validate",
    )?;
    verify_input_unchanged(input, &file, &identity)?;
    let origin_us = first_pass
        .stats
        .events
        .first_us
        .into_iter()
        .chain(first_pass.stats.triggers.first_us)
        .min();
    let final_sensor_us = first_pass
        .stats
        .events
        .last_us
        .into_iter()
        .chain(first_pass.stats.triggers.last_us)
        .max();
    let anchor = latest_rising_trigger
        .map(|time| (time, true))
        .or_else(|| latest_event.map(|time| (time, false)))
        .or_else(|| final_sensor_us.map(|time| (time, false)));
    let xy_bounds = anchor.map(|(time, _)| {
        let half = config.xy_slab_us / 2;
        let start = time.saturating_sub(half).max(origin_us.unwrap_or(time));
        let end = time.saturating_add(half);
        (start, end)
    });
    let mut engine = AnalysisEngine::new(
        input,
        output,
        &first_pass.stats,
        config,
        &super::hex_digest(&first_pass.source_sha256),
    )?;
    engine.origin_us = origin_us;
    engine.final_sensor_us = final_sensor_us;
    engine.xy_final_anchor = anchor;
    if let Some((start, end)) = xy_bounds {
        engine.xy_start_us = Some(start);
        engine.xy_end_us = Some(end);
    }
    let second_pass =
        scan_mcap_with_progress(&mut file, &mut |record| engine.receive(record), "analyze")?;
    if second_pass.stats != first_pass.stats
        || second_pass.source_sha256 != first_pass.source_sha256
    {
        return Err("MCAP statistics or source bytes changed between analysis passes".into());
    }
    verify_input_unchanged(input, &file, &identity)?;
    report_progress("finalize", 0, 0);
    let output_string = output.display().to_string();
    let signal = engine.config.signal;
    let summary = engine.finish(first_pass)?;
    println!(
        "Native Rerun analysis finalized: {} events, {} triggers, origin={} µs, windows={} ({} partial, {} skipped empty), signal_window_us={} signal_bin_us={} signal_grid={}x{}, spatial_frames={}/{}, spatial_omitted={}, spatial_cadence_us={}, spatial_points={} ({} per polarity/view/frame), soft_cutoff={}, XY-time={} raw={} sampled={}, visual_frames={} visual_surfaces={} visual_voxel={} visual_maps={} visual_trigger_windows={} visual_cutoff={}, output={} bytes={} SHA-256={} recording_completion.status={}",
        summary.event_count,
        summary.trigger_count,
        summary
            .origin_sensor_us
            .map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
        summary.logged_windows,
        summary.partial_windows,
        summary.skipped_empty_windows,
        signal.window_us,
        signal.bin_us,
        signal.columns,
        signal.rows,
        summary.spatial_frames_logged,
        summary.spatial_frames_planned_max,
        summary.spatial_frames_omitted,
        summary.spatial_cadence_us,
        summary.spatial_points_logged,
        summary.spatial_points_per_polarity_view,
        summary.spatial_cutoff.as_deref().unwrap_or("not reached"),
        summary.xy_status,
        summary
            .xy_raw_events
            .map_or_else(|| "omitted".to_owned(), |value| value.to_string()),
        summary
            .xy_sampled_events
            .map_or_else(|| "omitted".to_owned(), |value| value.to_string()),
        summary.visual_frames_logged,
        summary.visual_surface_frames_logged,
        summary.visual_voxel_frames_logged,
        summary.visual_map_frames_logged,
        summary.visual_trigger_windows_logged,
        summary.visual_cutoff.as_deref().unwrap_or("not_reached"),
        output_string,
        summary.output_bytes,
        summary.source_sha256,
        summary.recording_completion_status
    );
    eprintln!(
        "analysis_stage_ms first_sdk_log={} warm_flush={} retained_budget_bytes={} total_ms={}",
        summary
            .first_sdk_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary
            .warm_log_ms
            .map_or_else(|| "not_applicable".to_owned(), |value| value.to_string()),
        summary.retained_budget_bytes,
        started.elapsed().as_millis()
    );
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::{AnalysisConfig, SensorRecord, run_live_with_options};
    use native_recording::NativeRecorder;
    use native_stream_types::{
        MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger,
    };
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        path::PathBuf,
        sync::mpsc::{self, TryRecvError},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    struct ViewerSpawnGuard {
        _file: fs::File,
    }

    impl ViewerSpawnGuard {
        fn acquire() -> Self {
            let path = std::env::temp_dir().join("prophesee-rerun-test-viewer.lock");
            let file = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(path)
                .expect("open cross-process viewer lock");
            file.lock().expect("lock cross-process viewer");
            Self { _file: file }
        }
    }

    struct ScratchDirectory(PathBuf);

    impl ScratchDirectory {
        fn new() -> Self {
            let sequence = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "prophesee-live-analysis-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create live-analysis fixture directory");
            Self(path)
        }
    }

    impl Drop for ScratchDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rerun_app() -> PathBuf {
        std::env::var_os("PROPHESEE_RERUN_APP")
            .map(PathBuf::from)
            .expect("PROPHESEE_RERUN_APP must point at the pinned Rerun application")
    }

    #[test]
    fn live_analysis_flushes_real_first_event_to_receiver_before_eof() {
        let _viewer_guard = ViewerSpawnGuard::acquire();
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("barrier-held.mcap");
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "real-rerun-receiver-test".into(),
                width: 8,
                height: 8,
            },
            None,
        )
        .expect("start the production native MCAP writer");
        let events = vec![
            NativeEvent {
                t_us: 100,
                x: 1,
                y: 2,
                on: true,
            },
            NativeEvent {
                t_us: 10_100,
                x: 2,
                y: 3,
                on: false,
            },
            NativeEvent {
                t_us: 20_100,
                x: 3,
                y: 4,
                on: true,
            },
            NativeEvent {
                t_us: 30_100,
                x: 4,
                y: 5,
                on: false,
            },
        ];
        let triggers = vec![
            NativeTrigger {
                t_us: 50,
                id: 3,
                rising: true,
            },
            NativeTrigger {
                t_us: 25_050,
                id: 4,
                rising: false,
            },
            NativeTrigger {
                t_us: 35_050,
                id: 5,
                rising: true,
            },
        ];
        recorder
            .submit(std::sync::Arc::new(NativeBatch {
                events,
                triggers,
                sensor_clock_us: 35_050,
                received_at: Instant::now(),
                health: None,
            }))
            .expect("submit the production event/trigger message");
        let receipt = recorder.finish().expect("finalize the test-owned MCAP");
        assert_eq!(receipt.events_written, 4);
        assert_eq!(receipt.triggers_written, 3);
        let source_before = fs::read(&source).expect("preserve original MCAP bytes");

        let viewer_executable = rerun_app().join("Contents/MacOS/Rerun");
        assert!(
            viewer_executable.is_file(),
            "missing pinned viewer at {}",
            viewer_executable.display()
        );
        let mut spawn_options = rerun::SpawnOptions {
            executable_path: Some(viewer_executable.to_string_lossy().into_owned()),
            new: true,
            wait_for_bind: true,
            detach_process: false,
            headless: true,
            ..Default::default()
        };
        spawn_options.extra_args.push("--test-receive".into());

        let (received_tx, received_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let analysis_config = AnalysisConfig {
            window_us: 10_000,
            ..AnalysisConfig::default()
        };
        let worker_source = source.clone();
        let worker = thread::spawn(move || {
            let result = run_live_with_options(
                &worker_source,
                &viewer_executable,
                analysis_config,
                &spawn_options,
                &mut |record| {
                    let data = match record {
                        SensorRecord::Event(event) => format!(
                            "event:{}:{}:{}:{}",
                            event.t_us,
                            event.x,
                            event.y,
                            if event.on { "ON" } else { "OFF" }
                        ),
                        SensorRecord::Trigger(trigger) => format!(
                            "trigger:{}:{}:{}",
                            trigger.t_us,
                            trigger.id,
                            if trigger.rising { "rising" } else { "falling" }
                        ),
                    };
                    received_tx
                        .send(data)
                        .map_err(|error| format!("receiver barrier closed: {error}"))?;
                    resume_rx
                        .recv()
                        .map_err(|error| format!("scan release barrier closed: {error}"))?;
                    Ok(())
                },
            );
            done_tx.send(result).expect("return live analysis result");
        });

        let first_received = received_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("actual pinned Rerun receiver acknowledged first event before scan EOF");
        assert_eq!(first_received, "event:100:1:2:ON");
        assert!(matches!(done_rx.try_recv(), Err(TryRecvError::Empty)));
        assert_eq!(
            fs::read(&source).expect("source remains read-only at barrier"),
            source_before
        );
        resume_tx
            .send(())
            .expect("release MCAP scanner after receiver receipt");
        let summary = done_rx
            .recv_timeout(Duration::from_secs(120))
            .expect("live analysis finalized after barrier release")
            .expect("live analysis and final source verification succeed");
        worker.join().expect("join live analysis thread");

        assert!(summary.output.is_none());
        assert_eq!(summary.output_bytes, 0);
        assert_eq!(summary.event_count, 4);
        assert_eq!(summary.trigger_count, 3);
        assert_eq!(summary.origin_sensor_us, Some(50));
        assert_eq!(summary.final_sensor_us, Some(35_050));
        assert_eq!(summary.logged_windows, 3);
        assert_eq!(summary.xy_raw_events, Some(4));
        assert_eq!(summary.xy_sampled_events, Some(4));
        assert!(summary.first_sdk_log_ms.is_some());
        assert!(summary.warm_log_ms.is_some());
        let source_digest: [u8; 32] = Sha256::digest(&source_before).into();
        assert_eq!(
            summary.source_sha256,
            super::super::hex_digest(&source_digest)
        );
        assert_eq!(
            fs::read(&source).expect("source remains unchanged after finalization"),
            source_before
        );
        assert!(
            fs::read_dir(&scratch.0)
                .expect("inspect live-analysis fixture directory")
                .filter_map(Result::ok)
                .all(|entry| entry
                    .path()
                    .extension()
                    .is_none_or(|extension| extension != "rrd")),
            "live analysis unexpectedly created an RRD archive"
        );
    }

    #[test]
    fn live_analysis_bounds_preview_when_registered_trigger_channel_is_empty() {
        let _viewer_guard = ViewerSpawnGuard::acquire();
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("dense-empty-trigger.mcap");
        let base_us = 1_000_000_u64;
        let event_count = 400_001_usize;
        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "synthetic-labeled-fixture".into(),
                serial: "dense-empty-trigger-test".into(),
                width: 8,
                height: 8,
            },
            None,
        )
        .expect("start dense native MCAP with registered event and trigger channels");
        for start in (0..event_count).step_by(MAX_NATIVE_BATCH_EVENTS) {
            let end = start
                .saturating_add(MAX_NATIVE_BATCH_EVENTS)
                .min(event_count);
            let events = (start..end)
                .map(|index| NativeEvent {
                    t_us: base_us + index as u64 * 10,
                    x: (index % 8) as u16,
                    y: ((index / 8) % 8) as u16,
                    on: index % 2 == 0,
                })
                .collect::<Vec<_>>();
            let sensor_clock_us = events.last().expect("nonempty event batch").t_us;
            recorder
                .submit(std::sync::Arc::new(NativeBatch {
                    events,
                    triggers: Vec::new(),
                    sensor_clock_us,
                    received_at: Instant::now(),
                    health: None,
                }))
                .expect("submit a bounded native event batch");
        }
        let receipt = recorder.finish().expect("finalize dense native MCAP");
        assert_eq!(receipt.events_written, event_count as u64);
        assert_eq!(receipt.triggers_written, 0);
        let source_before = fs::read(&source).expect("preserve original dense MCAP bytes");

        let viewer_executable = rerun_app().join("Contents/MacOS/Rerun");
        assert!(
            viewer_executable.is_file(),
            "missing pinned viewer at {}",
            viewer_executable.display()
        );
        let mut spawn_options = rerun::SpawnOptions {
            executable_path: Some(viewer_executable.to_string_lossy().into_owned()),
            new: true,
            wait_for_bind: true,
            detach_process: false,
            headless: true,
            ..Default::default()
        };
        spawn_options.extra_args.push("--test-receive".into());
        let analysis_config = AnalysisConfig {
            window_us: 10_000,
            ..AnalysisConfig::default()
        };
        let mut first_data_seen = false;
        let summary = run_live_with_options(
            &source,
            &viewer_executable,
            analysis_config,
            &spawn_options,
            &mut |_record| {
                first_data_seen = true;
                Ok(())
            },
        )
        .expect("live analysis completes with no trigger messages");

        assert!(first_data_seen, "Rerun received no useful data before EOF");
        assert_eq!(summary.event_count, event_count as u64);
        assert_eq!(summary.trigger_count, 0);
        assert_eq!(summary.origin_sensor_us, Some(base_us));
        assert_eq!(
            summary.final_sensor_us,
            Some(base_us + (event_count as u64 - 1) * 10)
        );
        assert_eq!(
            summary.source_sha256,
            super::super::hex_digest(&Sha256::digest(&source_before).into())
        );
        assert_eq!(
            fs::read(&source).expect("source remains unchanged after dense analysis"),
            source_before
        );
        println!(
            "live_dense_empty_trigger=events={} triggers={} origin_us={} final_sensor_us={} source_bytes={}",
            summary.event_count,
            summary.trigger_count,
            summary.origin_sensor_us.expect("event origin is present"),
            summary.final_sensor_us.expect("event end is present"),
            source_before.len()
        );
    }
}
