use std::{
    collections::{BTreeMap, VecDeque},
    mem::size_of,
    path::{Path, PathBuf},
    time::Instant,
};

use native_stream_types::recording_provenance::{ProvenanceStatus, SnapshotMissingReason};
use rerun::{
    Color, Points2D, RecordingStream, RecordingStreamBuilder, ViewCoordinates,
    log::ChunkBatcherConfig,
};

use crate::kymograph::KymographAccumulator;
use crate::rrd_output::RrdOutput;
use crate::signals::SignalAccumulator;
use crate::signals_view::log_signal_static;
use crate::visuals::{EventVisualizer, VisualClock, VisualPlan};
use crate::{
    Cancellation, DeviceGeometry, NativeEvent, RecordingStats, ScanContext, ScanResult,
    SensorRecord,
};

use super::blueprint::make_blueprint;
use super::config::{
    ANALYSIS_FLUSH_TIMEOUT, AnalysisConfig, AnalysisSummary, MAX_ANALYSIS_PIXELS,
    MAX_PENDING_ANALYSIS_BYTES, MAX_PENDING_ANALYSIS_RECORDS, MAX_RRD_BYTES, MAX_WINDOW_EVENTS,
    RERUN_PIPELINE_BYTES, SPATIAL_ESTIMATED_POINT_BYTES, TIMELINE,
};
use super::logging::{
    boundary_at_or_after, log_scalar, mark_incomplete_status, relative_time, status_text,
};
use super::spatial::{CellAge, CellIndexSet, SpatialPlan, retained_budget_bytes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AnalysisMode {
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

    pub(super) fn temporal_output_enabled(self) -> bool {
        matches!(self, Self::File)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveDataState {
    Awaiting,
    Flushed,
}

impl LiveDataState {
    pub(super) fn is_flushed(self) -> bool {
        matches!(self, Self::Flushed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SignalPublication {
    AwaitingCompleteWindow,
    Started,
}

impl SignalPublication {
    pub(super) fn started(self) -> bool {
        matches!(self, Self::Started)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChannelExpectation {
    Absent,
    Expected,
}

impl ChannelExpectation {
    pub(super) fn from_present(present: bool) -> Self {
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

pub(super) struct AnalysisEngine {
    pub(super) rec: Option<RecordingStream>,
    pub(super) reservation: Option<RrdOutput>,
    pub(super) visuals: Option<EventVisualizer>,
    pub(super) kymograph: Option<KymographAccumulator>,
    pub(super) primary_mcap: PathBuf,
    pub(super) config: AnalysisConfig,
    pub(super) spatial_plan: SpatialPlan,
    pub(super) geometry: DeviceGeometry,
    pub(super) pixels: usize,
    pub(super) mode: AnalysisMode,
    pub(super) event_channel: ChannelExpectation,
    pub(super) trigger_channel: ChannelExpectation,
    pub(super) event_first_us: Option<u64>,
    pub(super) trigger_first_us: Option<u64>,
    pub(super) live_data: LiveDataState,
    pub(super) origin_us: Option<u64>,
    pub(super) final_sensor_us: Option<u64>,
    pub(super) event_watermark: Option<u64>,
    pub(super) trigger_watermark: Option<u64>,
    pub(super) pending: BTreeMap<u64, Vec<SensorRecord>>,
    pub(super) pending_records: usize,
    pub(super) pending_bytes: usize,
    pub(super) next_boundary_us: Option<u64>,
    pub(super) last_boundary_us: Option<u64>,
    pub(super) window_events: VecDeque<NativeEvent>,
    pub(super) window_on: Vec<u32>,
    pub(super) window_off: Vec<u32>,
    pub(super) window_on_cells: CellIndexSet,
    pub(super) window_off_cells: CellIndexSet,
    pub(super) seen_on_cells: CellIndexSet,
    pub(super) seen_off_cells: CellIndexSet,
    pub(super) window_on_count: u64,
    pub(super) window_off_count: u64,
    pub(super) signals: SignalAccumulator,
    pub(super) signal_last_log_us: Option<u64>,
    pub(super) signal_frames_logged: u64,
    pub(super) signal_frames_incomplete: u64,
    pub(super) signal_publication: SignalPublication,
    pub(super) last_event: Vec<CellAge>,
    pub(super) next_spatial_us: Option<u64>,
    pub(super) last_spatial_us: Option<u64>,
    pub(super) spatial_frames_logged: u64,
    pub(super) spatial_frames_omitted: u64,
    pub(super) spatial_temporal_windows_coalesced: u64,
    pub(super) spatial_points_logged: u64,
    pub(super) spatial_last_observed_rrd_bytes: u64,
    pub(super) spatial_cutoff_reason: Option<String>,
    pub(super) xy_anchor: Option<(u64, bool)>,
    pub(super) xy_final_anchor: Option<(u64, bool)>,
    pub(super) xy_start_us: Option<u64>,
    pub(super) xy_end_us: Option<u64>,
    pub(super) xy_sample: BTreeMap<(u64, u64), NativeEvent>,
    pub(super) xy_raw_events: u64,
    pub(super) xy_sample_ordinal: u64,
    pub(super) trailing_partial_on: u64,
    pub(super) trailing_partial_off: u64,
    pub(super) logged_windows: u64,
    pub(super) skipped_empty_windows: u64,
    pub(super) partial_windows: u64,
    pub(super) age_on_fresh: u64,
    pub(super) age_on_stale: u64,
    pub(super) age_on_unseen: u64,
    pub(super) age_off_fresh: u64,
    pub(super) age_off_stale: u64,
    pub(super) age_off_unseen: u64,
    pub(super) first_sdk_log_ms: Option<u128>,
    pub(super) warm_log_ms: Option<u128>,
    pub(super) first_log_started: Instant,
    pub(super) flush_started: Instant,
}

impl AnalysisEngine {
    pub(super) fn stream(&self) -> Result<&RecordingStream, String> {
        self.rec
            .as_ref()
            .ok_or_else(|| "Rerun stream is unavailable".to_string())
    }

    pub(super) fn stream_cloned(&self) -> Result<RecordingStream, String> {
        Ok(self.stream()?.clone())
    }

    pub(super) fn new(
        input: &Path,
        output: &Path,
        stats: &RecordingStats,
        config: AnalysisConfig,
        source_sha256: &str,
    ) -> Result<Self, String> {
        let geometry = stats
            .geometry
            .ok_or_else(|| "MCAP sensor geometry is unavailable".to_string())?;
        let width = match usize::try_from(geometry.width) {
            Ok(width) => width,
            Err(error) => {
                return Err(format!(
                    "sensor geometry pixel count overflows usize: {error}"
                ));
            }
        };
        let height = match usize::try_from(geometry.height) {
            Ok(height) => height,
            Err(error) => {
                return Err(format!(
                    "sensor geometry pixel count overflows usize: {error}"
                ));
            }
        };
        let pixels = width
            .checked_mul(height)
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
        let rec = engine.stream()?;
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
            let sha256 = evidence.sha256.as_deref().unwrap_or_else(|| {
                if evidence.status == ProvenanceStatus::Unavailable {
                    "unavailable"
                } else {
                    "not_declared"
                }
            });
            let missing_reason = evidence
                .missing_reason
                .unwrap_or(SnapshotMissingReason::NotDeclared)
                .as_str();
            let attachment = match evidence.status {
                ProvenanceStatus::Available => "verified media_type=application/x-flatbuffers",
                ProvenanceStatus::Unavailable => "absent",
                ProvenanceStatus::LegacyUnknown => "not_declared_legacy_unknown",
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
                provenance
                    .configuration_acknowledged_application_status
                    .as_str()
            ),
        )?;
        status_text(
            rec,
            "analysis/provenance",
            relative,
            format!(
                "recording_provenance.declaration={}",
                provenance.declaration.as_str()
            ),
        )?;
        let visualizer = EventVisualizer::new(
            geometry,
            visual_plan,
            VisualClock::RelativeSequence(TIMELINE),
            origin_us,
        )?;
        visualizer.log_static_info(engine.stream()?, &input.display().to_string())?;
        engine.visuals = Some(visualizer);
        engine.first_sdk_log_ms = Some(engine.first_log_started.elapsed().as_millis());
        Ok(engine)
    }

    pub(super) fn new_live(
        input: &Path,
        config: AnalysisConfig,
        context: ScanContext,
        rec: RecordingStream,
    ) -> Result<Self, String> {
        let geometry = context
            .geometry
            .ok_or_else(|| "MCAP sensor geometry is unavailable".to_string())?;
        let width = match usize::try_from(geometry.width) {
            Ok(width) => width,
            Err(error) => {
                return Err(format!(
                    "sensor geometry pixel count overflows usize: {error}"
                ));
            }
        };
        let height = match usize::try_from(geometry.height) {
            Ok(height) => height,
            Err(error) => {
                return Err(format!(
                    "sensor geometry pixel count overflows usize: {error}"
                ));
            }
        };
        let pixels = width
            .checked_mul(height)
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
        let rec = engine.stream()?;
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

    pub(super) fn prepare_final_replay(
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
        visualizer.log_static_info(self.stream()?, &self.primary_mcap.display().to_string())?;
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
            self.stream()?,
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

    pub(super) fn receive(&mut self, record: SensorRecord) -> Result<(), String> {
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
                let rec = self.stream()?;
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
                rec.flush_with_timeout(ANALYSIS_FLUSH_TIMEOUT)
                    .map_err(|error| {
                        format!(
                            "Rerun receiver did not acknowledge first validated MCAP sensor data within {} seconds: {error}",
                            ANALYSIS_FLUSH_TIMEOUT.as_secs()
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
            let Some(records) = self.pending.remove(&timestamp) else {
                break;
            };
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

    pub(super) fn drain_final(&mut self) -> Result<(), String> {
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
            status_text(
                self.stream()?,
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
                let rec = self.stream_cloned()?;
                if let Some(visuals) = self.visuals.as_mut() {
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
        let rec = self.stream_cloned()?;
        if let Some(visuals) = self.visuals.as_mut() {
            visuals.receive_event(&rec, event)?;
        }
        let index = usize::from(event.y)
            .checked_mul(self.geometry.width as usize)
            .and_then(|row| row.checked_add(usize::from(event.x)))
            .filter(|index| *index < self.pixels)
            .ok_or_else(|| "decoded event coordinate exceeds analysis geometry".to_string())?;
        let counts = (if event.on {
            self.window_on.get_mut(index)
        } else {
            self.window_off.get_mut(index)
        })
        .ok_or_else(|| "decoded event coordinate exceeds analysis geometry".to_string())?;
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
            let last_event = self
                .last_event
                .get_mut(index)
                .ok_or_else(|| "decoded event coordinate exceeds analysis geometry".to_string())?;
            last_event.last_on_us = event.t_us;
            self.trailing_partial_on = self
                .trailing_partial_on
                .checked_add(1)
                .ok_or_else(|| "partial ON count exceeds uint64".to_string())?;
        } else {
            self.window_off_count += 1;
            self.seen_off_cells.insert(index)?;
            let last_event = self
                .last_event
                .get_mut(index)
                .ok_or_else(|| "decoded event coordinate exceeds analysis geometry".to_string())?;
            last_event.last_off_us = event.t_us;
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
            self.evict_window(boundary)?;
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

    pub(super) fn evict_window(&mut self, boundary_us: u64) -> Result<(), String> {
        if boundary_us >= self.config.window_us {
            let cutoff = boundary_us - self.config.window_us;
            while self
                .window_events
                .front()
                .is_some_and(|event| event.t_us <= cutoff)
            {
                let Some(event) = self.window_events.pop_front() else {
                    break;
                };
                let index = usize::from(event.y)
                    .checked_mul(self.geometry.width as usize)
                    .and_then(|row| row.checked_add(usize::from(event.x)))
                    .filter(|index| *index < self.pixels)
                    .ok_or_else(|| {
                        "decoded event coordinate exceeds analysis geometry".to_string()
                    })?;
                if event.on {
                    let count = self.window_on.get_mut(index).ok_or_else(|| {
                        "decoded event coordinate exceeds analysis geometry".to_string()
                    })?;
                    *count = (*count)
                        .checked_sub(1)
                        .ok_or_else(|| "analysis window ON count underflow".to_string())?;
                    self.window_on_count -= 1;
                    if *count == 0 {
                        self.window_on_cells.remove(index)?;
                    }
                } else {
                    let count = self.window_off.get_mut(index).ok_or_else(|| {
                        "decoded event coordinate exceeds analysis geometry".to_string()
                    })?;
                    *count = (*count)
                        .checked_sub(1)
                        .ok_or_else(|| "analysis window OFF count underflow".to_string())?;
                    self.window_off_count -= 1;
                    if *count == 0 {
                        self.window_off_cells.remove(index)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn flush_if_needed(&mut self) -> Result<(), String> {
        if self.logged_windows == 0 || self.logged_windows % 128 != 0 {
            return Ok(());
        }
        self.stream()?
            .flush_with_timeout(ANALYSIS_FLUSH_TIMEOUT)
            .map_err(|error| {
                format!(
                    "Rerun stream did not flush within {} seconds: {error}",
                    ANALYSIS_FLUSH_TIMEOUT.as_secs()
                )
            })?;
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

    pub(super) fn mark_incomplete(&self, cause: &str) -> Result<(), String> {
        let Some(rec) = self.rec.as_ref() else {
            return Ok(());
        };
        mark_incomplete_status(
            rec,
            format!("INCOMPLETE: {cause}; validated completion was not reached"),
        )
    }

    pub(super) fn finish(
        &mut self,
        first_pass: ScanResult,
        cancellation: Cancellation<'_>,
    ) -> Result<AnalysisSummary, String> {
        let result = self.finish_inner(first_pass, cancellation);
        if let Err(error) = &result
            && let Err(status_error) = self.mark_incomplete(error)
        {
            return Err(format!(
                "{error}; cannot report incomplete analysis status: {status_error}"
            ));
        }
        result
    }

    fn finish_inner(
        &mut self,
        first_pass: ScanResult,
        cancellation: Cancellation<'_>,
    ) -> Result<AnalysisSummary, String> {
        cancellation.check()?;
        self.drain_final()?;
        let end = self.final_sensor_us;
        if let Some(end_us) = end
            && self.last_spatial_us != Some(end_us)
            && self.spatial_cutoff_reason.is_none()
            && self.spatial_frames_logged < self.spatial_plan.frames_planned_max
        {
            self.evict_window(end_us)?;
            self.log_spatial(
                end_us,
                relative_time(self.origin_us.unwrap_or(end_us), end_us)?,
            )?;
            self.spatial_frames_logged += 1;
            self.last_spatial_us = Some(end_us);
        }
        let rec = self.stream_cloned()?;
        let visual_summary = match self.visuals.as_mut() {
            Some(visuals) => Some(visuals.finish(&rec, end, None)?),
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
            self.stream()?,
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
                super::config::SPATIAL_POINT_FANOUT,
                SPATIAL_ESTIMATED_POINT_BYTES
            ),
        )?;
        status_text(
            self.stream()?,
            "analysis/spatial/cutoff",
            summary_relative,
            cutoff_text.to_owned(),
        )?;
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
            status_text(
                self.stream()?,
                "analysis/spatial/status",
                summary_relative,
                detail,
            )?;
        }
        if spatial_cutoff.is_some() {
            status_text(
                self.stream()?,
                "analysis/spatial/cutoff",
                summary_relative,
                format!(
                    "spatial soft watermark reached after {} sampled frames",
                    self.spatial_frames_logged
                ),
            )?;
            status_text(
                self.stream()?,
                "analysis/spatial/cutoff",
                summary_relative,
                format!(
                    "{} planned spatial frames omitted; exact temporal analysis retained",
                    self.spatial_frames_omitted
                ),
            )?;
        }
        status_text(
            self.stream()?,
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
            self.stream()?,
            "analysis/provenance",
            summary_relative,
            format!(
                "Native analysis finalized · source SHA-256 {} · exact uint64 sensor origin {} µs · final sensor time {} µs · event records {} · trigger records {} · window {} µs · XY-time status {} · visual frames {} surfaces {} maps {} voxel {} trigger_windows {} visual_estimated_bytes {} visual_cutoff {} · retained-memory budget {} bytes · output policy: {}",
                crate::hex_digest(&first_pass.source_sha256),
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
            self.stream()?,
            "analysis/integrity/status",
            summary_relative,
            format!(
                "VALIDATED: both complete MCAP traversals passed incremental record/checksum validation; final source identity is unchanged; SHA-256 {}. {}",
                crate::hex_digest(&first_pass.source_sha256),
                first_pass.stats.recording_completion.description()
            ),
        )?;
        self.stream()?
            .flush_with_timeout(ANALYSIS_FLUSH_TIMEOUT)
            .map_err(|error| format!("Rerun stream did not flush before finalization: {error}"))?;
        let visual_observed_bytes = self
            .reservation
            .as_ref()
            .map(RrdOutput::check_budget)
            .transpose()
            .map_err(|error| error.to_string())?;
        if let Some(observed_bytes) = visual_observed_bytes {
            status_text(
                self.stream()?,
                "events/visuals/status",
                summary_relative,
                format!(
                    "observed finalized output bytes={observed_bytes} visual_estimated_bytes={} hard_rrd_cap_bytes={MAX_RRD_BYTES} soft_budget_bytes={}",
                    visual_summary.estimated_bytes, self.config.visual_soft_budget_bytes
                ),
            )?;
            self.stream()?
                .flush_with_timeout(ANALYSIS_FLUSH_TIMEOUT)
                .map_err(|error| format!("Rerun stream did not flush visual status: {error}"))?;
        }
        if let Some(kymograph) = &self.kymograph {
            kymograph.log(self.stream()?, TIMELINE, summary_relative)?;
            self.stream()?
                .flush_with_timeout(ANALYSIS_FLUSH_TIMEOUT)
                .map_err(|error| format!("Rerun stream did not flush kymograph: {error}"))?;
        }
        cancellation.check()?;
        let warm_log_ms = self
            .warm_log_ms
            .or_else(|| Some(self.flush_started.elapsed().as_millis()));
        drop(self.rec.take());
        cancellation.check()?;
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
            source_sha256: crate::hex_digest(&first_pass.source_sha256),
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
